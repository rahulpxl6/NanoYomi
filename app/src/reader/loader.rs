//! Page cache lookup, prefetch scheduling, eviction, retries, adjacent previews, and raw loading.

use super::Reader;
use super::types::*;
use crate::images::{self, ImageCache, Picture, picture_size};
use crate::page_cache;
use crate::{Source, drop_images};
use gpui::{Context, Window};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU8;
use std::time::{Duration, Instant};

impl Reader {
    pub(super) fn set_raw_size(&mut self, i: usize, size: (u32, u32), cx: &mut Context<Self>) {
        if i >= self.pages.len() {
            return;
        }
        let base_key = self.base_page_key(i);
        if self.raw_sizes.insert(base_key, size) != Some(size) {
            if self.raw_sizes.len() > 256 {
                let keep_keys: HashSet<String> = (0..self.pages.len()).map(|idx| self.base_page_key(idx)).collect();
                self.raw_sizes.retain(|k, _| keep_keys.contains(k));
            }
            if self.mode == Mode::Vertical && !self.sizes.contains_key(&self.key(i)) {
                let sx = self.strip_pos(i);
                self.strip.remeasure_items(sx..sx + 1);
                cx.notify();
            }
        }
    }

    pub(super) fn set_size(&mut self, i: usize, size: (u32, u32), cx: &mut Context<Self>) {
        if i >= self.pages.len() {
            return;
        }
        if self.sizes.insert(self.key(i), size) != Some(size) && self.mode == Mode::Vertical {
            let sx = self.strip_pos(i);
            self.strip.remeasure_items(sx..sx + 1);
            cx.notify();
        }
    }


    /// Keeps only `prev 1 + active + next 1` segments in Vertical mode so long marathons stay bounded in RAM and `ListState`.
    /// Returns the number of pages dropped from the front so callers can shift cached page indices.
    pub(super) fn evict_old_segments(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) -> usize {
        if self.mode != Mode::Vertical || self.scrubbing || self.segments.is_empty() {
            return 0;
        }
        let Some(active_idx) = self.segments.iter().position(|s| self.page >= s.start && self.page < s.start + s.len) else {
            return 0;
        };
        let mut released_imgs = Vec::new();
        let mut evicted_chapters = HashSet::new();
        let mut dropped_front = 0usize;

        // Trim front segments older than `prev 1`.
        if active_idx >= 2 {
            let drop_segs = active_idx - 1;
            let drop_pages = self.segments[drop_segs].start;
            let drop_strip_items = drop_pages + drop_segs;
            dropped_front = drop_pages;
            for seg in &self.segments[..drop_segs] {
                evicted_chapters.insert(seg.chapter);
            }
            for i in 0..drop_pages {
                let k = self.key(i);
                self.held_keys.remove(&k);
                self.sizes.remove(&k);
                self.raw_sizes.remove(&self.base_page_key(i));
                if let Some(p) = self.cache.update(cx, |c, _| c.remove(&k)) {
                    released_imgs.extend(p.to_vec());
                }
            }
            self.pages.drain(0..drop_pages);
            self.segments.drain(0..drop_segs);
            for seg in &mut self.segments {
                seg.start -= drop_pages;
            }
            self.page -= drop_pages;
            self.auto_bg_page = if self.auto_bg_page == usize::MAX || self.auto_bg_page < drop_pages {
                usize::MAX
            } else {
                self.auto_bg_page - drop_pages
            };
            self.shown = if self.shown.1 >= drop_pages { (self.shown.0, self.shown.1 - drop_pages) } else { (usize::MAX, 0) };
            shift_set(&mut self.inflight, drop_pages);
            shift_set(&mut self.failed, drop_pages);
            shift_set(&mut self.fetched, drop_pages);
            shift_set(&mut self.retried, drop_pages);
            shift_map(&mut self.loading, drop_pages);
            shift_set(&mut self.warmed, drop_pages);
            shift_set(&mut self.warming, drop_pages);
            shift_set(&mut self.stale, drop_pages);
            shift_map(&mut self.panel_boxes, drop_pages);
            self.track.shift_front(drop_pages);
            self.strip.splice(0..drop_strip_items, 0);
        }

        // Trim trailing segments beyond `next 1` (if user scrolled back after reading ahead).
        let active_idx = self.segments.iter().position(|s| self.page >= s.start && self.page < s.start + s.len).unwrap_or(0);
        if !self.next_loading && self.segments.len() > active_idx + 2 {
            let keep_segs = active_idx + 2;
            let cut_pages = self.segments[keep_segs].start;
            let old_footer = strip_len(&self.segments).saturating_sub(1);
            let cut_strip = cut_pages + keep_segs.saturating_sub(1);
            for seg in &self.segments[keep_segs..] {
                evicted_chapters.insert(seg.chapter);
            }
            for i in cut_pages..self.pages.len() {
                let k = self.key(i);
                self.held_keys.remove(&k);
                self.sizes.remove(&k);
                self.raw_sizes.remove(&self.base_page_key(i));
                if let Some(p) = self.cache.update(cx, |c, _| c.remove(&k)) {
                    released_imgs.extend(p.to_vec());
                }
            }
            self.pages.truncate(cut_pages);
            self.segments.truncate(keep_segs);
            self.inflight.retain(|&i| i < cut_pages);
            self.failed.retain(|&i| i < cut_pages);
            self.fetched.retain(|&i| i < cut_pages);
            self.retried.retain(|&i| i < cut_pages);
            self.loading.retain(|&i, _| i < cut_pages);
            self.warmed.retain(|&i| i < cut_pages);
            self.warming.retain(|&i| i < cut_pages);
            self.stale.retain(|&i| i < cut_pages);
            self.panel_boxes.retain(|&i, _| i < cut_pages);
            self.track.laid.retain(|&i, _| i < cut_pages);
            self.next_failed = None;
            self.next_empty = false;
            if old_footer > cut_strip {
                self.strip.splice(cut_strip..old_footer, 0);
            }
        }

        if !evicted_chapters.is_empty() {
            let first_ch = self.segments.first().map_or(self.chapter, |s| s.chapter);
            let last_ch = self.segments.last().map_or(self.chapter, |s| s.chapter);
            let mut keep_preview = HashSet::new();
            if let Some(p) = self.adjacent(first_ch, false, cx) {
                keep_preview.insert(p);
            }
            if let Some(n) = self.adjacent(last_ch, true, cx) {
                keep_preview.insert(n);
            }
            let stale_previews: Vec<usize> = self.adj_previews.keys().copied().filter(|k| !keep_preview.contains(k)).collect();
            for ch in stale_previews {
                if let Some(pic) = self.adj_previews.remove(&ch) {
                    released_imgs.extend(pic.to_vec());
                }
                self.adj_retry_after.remove(&ch);
            }
        }
        drop_images(cx, window, released_imgs);
        dropped_front
    }


    pub(super) fn peek_page(&self, key: &str, cx: &mut Context<Self>) -> Option<Picture> {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0u64, |d| d.as_millis() as u64);
        let (pic, stale) = self.cache.read(cx).peek_stale(key, now_ms, 2_000)?;
        if stale {
            self.pending_touches.borrow_mut().push(key.to_string());
            if !self.touch_flush_armed.replace(true) {
                cx.spawn(async move |this, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.touch_flush_armed.set(false);
                        let keys: Vec<String> = this.pending_touches.borrow_mut().drain(..).collect();
                        if !keys.is_empty() {
                            let ts = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map_or(0u64, |d| d.as_millis() as u64);
                            this.cache.update(cx, |c, _| {
                                for k in keys {
                                    c.touch(&k, ts);
                                }
                            });
                        }
                    });
                })
                .detach();
            }
        }
        Some(pic)
    }


    pub(super) fn next_up(&self) -> usize {
        if self.reading_up && self.page > 0 {
            self.page - 1
        } else {
            self.page + 1
        }
    }


    pub(super) fn window(&self) -> (usize, usize) {
        match self.mode {
            Mode::Paged if self.effective_double_page() => (2, 5),
            Mode::Paged => (1, 3),
            Mode::Vertical => (2, 5), // strips are shorter than pages and scroll faster
        }
    }

    pub(super) fn window_for(&self, preload: u32) -> (usize, usize) {
        let ahead = if preload == 0 {
            self.window().1
        } else {
            preload as usize
        };
        (self.window().0, ahead)
    }

    pub(super) fn page_size(&self, i: usize, cx: &Context<Self>) -> Option<(u32, u32)> {
        if i >= self.pages.len() {
            return None;
        }
        self.cache.read(cx).size_of(&self.key(i))
    }

    pub(super) fn sync(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let len = self.pages.len();
        if len == 0 {
            return;
        }
        self.save_progress(cx);
        let preload = self.store.read(cx).prefs().reader_preload;
        let (behind, ahead) = self.window_for(preload);
        let lo = self.page.saturating_sub(behind);
        let hi = (self.page + ahead).min(len - 1);
        let keep: HashSet<String> = (lo..=hi).map(|i| self.key(i)).collect();
        let outside: Vec<String> = (0..len)
            .filter(|i| *i < lo || *i > hi)
            .map(|i| self.key(i))
            .chain(self.held_keys.iter().filter(|k| !keep.contains(*k)).cloned())
            .collect();
        for k in &outside {
            self.held_keys.remove(k);
        }
        let released: Vec<_> =
            self.cache.update(cx, |c, _| outside.iter().filter_map(|k| c.remove(k)).flat_map(|p| p.to_vec()).collect());
        drop_images(cx, window, released);

        self.failed.clear();
        self.fetched.clear();
        self.retried.clear();
        self.load_next(cx);
    }

    /// Fills the download slots, current page first.
    pub(super) fn load_next(&mut self, cx: &mut Context<Self>) {
        let len = self.pages.len();
        if len == 0 {
            return;
        }
        let preload = self.store.read(cx).prefs().reader_preload;
        let (behind, ahead) = self.window_for(preload);
        let lo = self.page.saturating_sub(behind);
        let hi = (self.page + ahead).min(len - 1);
        let next_up = self.next_up().min(len - 1);
        let max_size = self.decode_pixel_budget();
        while self.inflight.len() < PARALLEL {
            // Only the page on screen is fetched twice, so pages pushing each other out can't loop forever.
            let skip = |i: usize| self.failed.contains(&i) || self.inflight.contains(&i) || (i != self.page && self.fetched.contains(&i));
            let cache = self.cache.read(cx);
            let mut active_sizes: Vec<Option<usize>> = (lo..=hi)
                .filter(|&i| (!self.stale.contains(&i) && cache.contains(&self.key(i))) || self.inflight.contains(&i))
                .map(|i| self.decoded_bytes_for(cache, i, max_size))
                .collect();
            let budget = cache.budget();
            let Some(i) = next_fetch(
                self.page,
                next_up,
                lo..=hi,
                |i| !skip(i) && (self.stale.contains(&i) || !cache.contains(&self.key(i))),
                |i| {
                    let est = self.decoded_bytes_for(cache, i, max_size);
                    active_sizes.push(est);
                    let fits = all_fit(&active_sizes, budget);
                    active_sizes.pop();
                    fits
                },
            ) else {
                break;
            };
            self.inflight.insert(i);
            self.fetched.insert(i);
            self.fetch_page(i, false, cx);
        }
        // Use a single idle slot for compressed pages. Never decode a whole chapter into GPU memory.
        let prefs = self.store.read(cx).prefs();
        if self.inflight.is_empty() && prefs.aggressive_pages && !prefs.incognito {
            let seg = self.segment(self.page);
            let end = seg.start + seg.len;
            let next = (self.page..end).chain(seg.start..self.page).find(|&i| {
                !self.warmed.contains(&i)
                    && !self.warming.contains(&i)
                    && self.pages[i]["local"].is_null()
                    && self.pages[i]["local_archive"].is_null()
            });
            if let Some(i) = next {
                self.inflight.insert(i);
                self.warming.insert(i);
                self.fetch_page(i, true, cx);
            }
        }
    }

    pub(super) fn decode_pixel_budget(&self) -> (f32, f32) {
        let scale = self.scale * self.decoded_zoom;
        match self.mode {
            Mode::Paged => (f32::from(self.viewport.width) * scale, f32::from(self.viewport.height) * scale),
            Mode::Vertical => (self.column_width() * scale, f32::INFINITY),
        }
    }

    pub(super) fn decoded_bytes_for(&self, cache: &ImageCache, i: usize, (max_w, max_h): (f32, f32)) -> Option<usize> {
        let key = self.key(i);
        if let Some(bytes) = cache.bytes_of(&key) {
            return Some(bytes);
        }
        let base_key = self.base_page_key(i);
        let &(w, h) = self.raw_sizes.get(&base_key)?;
        let (wf, hf) = (w as f32, h as f32);
        let scale = (max_w / wf.max(1.)).min(max_h / hf.max(1.)).min(1.);
        Some((wf * hf * scale * scale * 4.) as usize)
    }

    pub(super) fn fetch_page(&mut self, i: usize, cache_only: bool, cx: &mut Context<Self>) {
        let page = self.pages[i].clone();
        let seg = self.segment(i);
        let (chapter_idx, local_idx) = (seg.chapter, i - seg.start);
        let source = self.source.for_chapter(&page);
        let key = self.key(i);
        let mode = self.mode;
        let (w, h) = match mode {
            Mode::Paged => (f32::from(self.viewport.width) * self.scale * self.decoded_zoom, f32::from(self.viewport.height) * self.scale * self.decoded_zoom),
            Mode::Vertical => (self.column_width() * self.scale * self.decoded_zoom, 0.),
        };
        let generation = self.generation;
        let cancel = self.cancel_token(generation);
        let pair_on = self.showing_pair(cx);
        let priority = if i == self.page || (pair_on && i == self.page + 1) {
            images::Priority::Current
        } else if i == self.next_up() || (pair_on && i == self.page + 2) {
            images::Priority::Adjacent
        } else {
            images::Priority::Preload
        };
        let tile_cap = images::max_tile_dim();
        let slot = Arc::new(AtomicU8::new(NO_PROGRESS));
        if !cache_only { self.loading.insert(i, slot.clone()); }
        let split_tall = self.store.read(cx).prefs().split_tall;
        let incognito = self.store.read(cx).prefs().incognito;
        let filter = images::Filter::from_pref(&self.store.read(cx).prefs().reader_tint);
        let crop = self.crop_borders;
        let dbl = self.effective_dbl();
        let split_half = (mode == Mode::Paged && !dbl && self.split_wide)
            .then_some({
                let second = i == self.page && self.split_step;
                if self.rtl { second } else { !second }
            });
        let v_split_wide = self.split_wide;
        let v_rtl = self.rtl;
        let rotate_wide = self.rotate_wide && !dbl && !self.split_wide;
        let vp = (f32::from(self.viewport.width), f32::from(self.viewport.height));
        let session = page_cache::incognito_session();
        cx.spawn(async move |this, cx| {
            type PageLoadResult = Result<Option<(Picture, Option<(u32, u32)>)>, String>;
            let result: PageLoadResult = async {
                let cache_key = page.to_string();
                let k = cache_key.clone();
                let local_file = page["local"].as_str().map(PathBuf::from);
                let local_arc = page["local_archive"].as_str().map(|p| (PathBuf::from(p), page["entry"].as_str().unwrap_or_default().to_string()));
                let cached = cx.background_executor().spawn(async move {
                    if let Some((archive, entry)) = local_arc {
                        crate::local::read_page_bytes(&archive, &entry).ok()
                    } else {
                        match local_file {
                            Some(file) => std::fs::read(file).ok(),
                            None => if incognito { page_cache::get_incognito(&k) } else { page_cache::get(&k) },
                        }
                    }
                }).await;
                let bytes = match cached {
                    Some(bytes) => bytes,
                    None => {
                        let timer = cx.background_executor().timer(PAGE_TIMEOUT);
                        let token = source.host.watch(slot);
                        let path = within(timer, source.call(cx, "download", json!({ "page": page, "progress": token }))).await;
                        source.host.unwatch(token);
                        let path = path?;
                        let path = PathBuf::from(path.as_str().ok_or("no file from host")?);
                        let k = cache_key.clone();
                        cx.background_executor()
                            .spawn(async move {
                                let kept = if incognito { page_cache::put_incognito(&k, path.clone(), session) } else { page_cache::put(&k, path.clone()) };
                                let bytes = std::fs::read(&kept).map_err(|e| format!("{}: {e}", kept.display()));
                                if kept == path {
                                    let _ = std::fs::remove_file(&path); // not cached, so don't leave it behind
                                }
                                bytes
                            })
                            .await?
                    }
                };
                if cache_only { return Ok(None) }
                let dims = images::image_dimensions(&bytes);
                if let Some(d) = dims {
                    let _ = this.update(cx, |this, cx| {
                        if this.generation == generation
                            && let Some(cur_i) = this.page_index_of(chapter_idx, local_idx)
                        {
                            this.set_raw_size(cur_i, d, cx);
                        }
                    });
                }
                let res = match mode {
                    Mode::Paged => {
                        images::decode_bytes_with_priority_and_dims(
                            bytes,
                            dims,
                            priority,
                            cancel,
                            images::fit_transformed_tiled(w.max(1.) as u32, h.max(1.) as u32, filter, crop, split_half, rotate_wide),
                        )
                        .await
                    }
                    Mode::Vertical => {
                        images::decode_bytes_with_priority_and_dims(
                            bytes,
                            dims,
                            priority,
                            cancel,
                            images::fit_width_tiled(w.max(1.) as u32, filter, crop, split_tall, v_split_wide, v_rtl, rotate_wide, vp, tile_cap),
                        )
                        .await
                    }
                };
                if let Err(e) = &res && !matches!(e.as_str(), "cancelled" | "decode queue busy" | "decode worker failed") {
                    // Only reached after page bytes were loaded; safe to evict corrupt cached entries.
                    page_cache::remove(&cache_key);
                }
                res.map(|pic| Some((pic, dims)))
            }
            .await;
            if crate::demo().is_some() {
                tracing::debug!(target: "reader", "loaded page {i}: {}", if result.is_ok() { "ok" } else { "failed" });
            }
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return; // the chapter or mode changed, so this page was never shown
                }
                let Some(cur_i) = this.page_index_of(chapter_idx, local_idx) else {
                    if let Ok(Some((pic, _))) = result {
                        drop_images(cx, None, pic.to_vec());
                    }
                    return;
                };
                this.inflight.remove(&cur_i);
                if cache_only {
                    this.warming.remove(&cur_i);
                    if result.is_ok() {
                        this.warmed.insert(cur_i);
                    }
                    this.load_next(cx);
                    return;
                }
                let (behind, ahead) = this.window_for(this.store.read(cx).prefs().reader_preload);
                match result {
                    Ok(Some((picture, dims))) if cur_i + behind >= this.page && cur_i <= this.page + ahead => {
                        this.warmed.insert(cur_i);
                        this.stale.remove(&cur_i);
                        if let Some(d) = dims {
                            this.set_raw_size(cur_i, d, cx);
                        }
                        let pic_sz = picture_size(&picture);
                        this.held_keys.insert(key.clone());
                        let evicted = this.cache.update(cx, |c, _| c.insert(key, picture));
                        drop_images(cx, None, evicted);
                        this.set_size(cur_i, pic_sz, cx);
                        if this.panel_mode && (cur_i == this.page || cur_i == this.page + 1) {
                            this.ensure_panels_for(cur_i, cx);
                        }
                        if this.mode == Mode::Vertical {
                            let sx = this.strip_pos(cur_i);
                            this.strip.remeasure_items(sx..sx + 1);
                        } else if this.effective_double_page() && cur_i == this.page + 1 && this.last_visible(cx) + 1 >= this.pages.len() {
                            this.save_progress(cx);
                        }
                    }
                    Ok(_) => {}
                    Err(e) => {
                        this.failed.insert(cur_i);
                        if cur_i == this.page {
                            this.status = format!("Couldn't load this page: {e}").into();
                        } else {
                            tracing::warn!(target: "reader", "page {cur_i}: {e}");
                        }
                        if this.retried.insert(cur_i) {
                            this.retry_later(cur_i, cx);
                        }
                    }
                }
                this.load_next(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Tries a failed page once more shortly after.
    pub(super) fn retry_later(&mut self, i: usize, cx: &mut Context<Self>) {
        let generation = self.generation;
        let seg = self.segment(i);
        let (chapter_idx, local_idx) = (seg.chapter, i - seg.start);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(RETRY_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                if this.generation == generation
                    && let Some(cur_i) = this.page_index_of(chapter_idx, local_idx)
                    && this.failed.remove(&cur_i)
                {
                    this.fetched.remove(&cur_i);
                    this.load_next(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Retry on the person's say-so. Gives up on requests in flight when every slot is taken.
    pub(super) fn retry_page(&mut self, i: usize, cx: &mut Context<Self>) {
        self.failed.remove(&i);
        self.fetched.remove(&i);
        if self.inflight.len() >= PARALLEL {
            self.inflight.clear();
            self.fetched.clear();
            self.bump_generation();
        }
        self.status = "Loading page…".into();
        self.load_next(cx);
        cx.notify();
    }

    pub fn release_all(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let mut keys: HashSet<String> = std::mem::take(&mut self.held_keys);
        for i in 0..self.pages.len() {
            keys.insert(self.key(i));
        }
        let released: Vec<_> =
            self.cache.update(cx, |c, _| keys.iter().filter_map(|k| c.remove(k)).flat_map(|p| p.to_vec()).collect());
        drop_images(cx, window, released);
    }

    pub(super) fn request_adj_preview(&mut self, chapter_idx: usize, last_page: bool, cx: &mut Context<Self>) {
        if self.adj_previews.contains_key(&chapter_idx)
            || self.adj_retry_after.get(&chapter_idx).is_some_and(|(at, tries)| *tries >= 3 || Instant::now() < *at)
            || !self.adj_fetching.insert(chapter_idx)
        {
            return;
        }
        let Some(chapter) = self.chapters.get(chapter_idx).cloned() else {
            self.adj_fetching.remove(&chapter_idx);
            return;
        };
        let source = self.source.clone();
        let title = self.manga["title"].as_str().unwrap_or_default().to_string();
        let incognito = self.store.read(cx).prefs().incognito;
        let session = page_cache::incognito_session();
        let preview_gen = self.preview_gen;
        let cancel = images::CancelToken::Shared(self.preview_cancel.clone(), preview_gen);
        cx.spawn(async move |this, cx| {
            let pages: Result<Vec<Value>, String> = if source.id == crate::local::SOURCE_ID {
                let path = PathBuf::from(chapter["url"].as_str().unwrap_or_default());
                let list = cx.background_executor().spawn(async move {
                    crate::local::page_files(&path)
                        .into_iter()
                        .map(|entry| json!({ "local_archive": path.to_string_lossy().to_string(), "entry": entry }))
                        .collect::<Vec<_>>()
                }).await;
                Ok(list)
            } else {
                let local = {
                    let (source, chapter) = (source.clone(), chapter.clone());
                    cx.background_executor().spawn(async move { crate::downloads::local_pages(&source, &title, &chapter) }).await
                };
                match local {
                    Some(files) => Ok(files.into_iter().map(|f| json!({ "local": f })).collect()),
                    None => source.for_chapter(&chapter).call(cx, "pages", json!({ "chapter": chapter })).await.map(|v| v.as_array().cloned().unwrap_or_default()),
                }
            };
            let pic: Option<Picture> = match pages.ok().and_then(|mut p| if last_page { p.pop() } else { p.into_iter().next() }) {
                Some(page) => {
                    let psrc = source.for_chapter(&page);
                    let cache_key = page.to_string();
                    let k = cache_key.clone();
                    let local_file = page["local"].as_str().map(PathBuf::from);
                    let local_arc = page["local_archive"].as_str().map(|p| (PathBuf::from(p), page["entry"].as_str().unwrap_or_default().to_string()));
                    let cached = cx.background_executor().spawn(async move {
                        if let Some((archive, entry)) = local_arc {
                            crate::local::read_page_bytes(&archive, &entry).ok()
                        } else {
                            match local_file {
                                Some(file) => std::fs::read(file).ok(),
                                None => if incognito { page_cache::get_incognito(&k) } else { page_cache::get(&k) },
                            }
                        }
                    }).await;
                    let bytes = match cached {
                        Some(b) => Some(b),
                        None => {
                            let timer = cx.background_executor().timer(Duration::from_secs(12));
                            match within(timer, psrc.call(cx, "download", json!({ "page": page }))).await {
                                Ok(val) => {
                                    if let Some(path) = val.as_str().map(PathBuf::from) {
                                        let k = cache_key.clone();
                                        cx.background_executor()
                                            .spawn(async move {
                                                let kept = if incognito {
                                                    page_cache::put_incognito(&k, path.clone(), session)
                                                } else {
                                                    page_cache::put(&k, path.clone())
                                                };
                                                let b = std::fs::read(&kept).ok();
                                                if kept == path {
                                                    let _ = std::fs::remove_file(&path);
                                                }
                                                b
                                            })
                                            .await
                                    } else {
                                        None
                                    }
                                }
                                Err(_) => None,
                            }
                        }
                    };
                    match bytes {
                        Some(b) => images::decode_bytes_with_priority_and_dims(b, None, images::Priority::Preload, cancel, move |img| {
                            let frames = images::fit(160, 220)(img);
                            let bands = frames.into_iter().map(|f| images::tile_band(f, images::max_tile_dim(), images::max_tile_dim())).collect();
                            images::PictureData::from_bands(bands)
                        }).await.ok(),
                        None => None,
                    }
                }
                None => None,
            };
            let _ = this.update(cx, |this, cx| {
                this.adj_fetching.remove(&chapter_idx);
                if this.preview_gen != preview_gen {
                    if let Some(p) = pic {
                        crate::drop_images(cx, None, p.to_vec());
                    }
                    return;
                }
                let first_ch = this.segments.first().map_or(this.chapter, |s| s.chapter);
                let last_ch = this.segments.last().map_or(this.chapter, |s| s.chapter);
                let still_adjacent = this.adjacent(first_ch, false, cx) == Some(chapter_idx)
                    || this.adjacent(last_ch, true, cx) == Some(chapter_idx);
                if !still_adjacent {
                    if let Some(p) = pic {
                        crate::drop_images(cx, None, p.to_vec());
                    }
                    return;
                }
                match pic {
                    Some(p) => {
                        this.adj_retry_after.remove(&chapter_idx);
                        this.adj_previews.insert(chapter_idx, p);
                    }
                    None => {
                        let tries = this.adj_retry_after.get(&chapter_idx).map_or(1, |(_, n)| n.saturating_add(1));
                        let delay = Duration::from_secs(5 * 3u64.pow(u32::from(tries.saturating_sub(1)).min(2)));
                        this.adj_retry_after.insert(chapter_idx, (Instant::now() + delay, tries));
                        if tries < 3 {
                            cx.spawn(async move |this, cx| {
                                cx.background_executor().timer(delay).await;
                                let _ = this.update(cx, |this, cx| {
                                    if this.preview_gen == preview_gen {
                                        cx.notify();
                                    }
                                });
                            })
                            .detach();
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }


}

/// Gives up on `work` once `limit` is up.
pub(super) async fn within<T>(limit: impl Future<Output = ()>, work: impl Future<Output = Result<T, String>>) -> Result<T, String> {
    futures::pin_mut!(work, limit);
    match futures::future::select(work, limit).await {
        futures::future::Either::Left((result, _)) => result,
        futures::future::Either::Right(_) => Err("Took too long to load".into()),
    }
}


pub(super) async fn load_raw_bytes(
    page: Value,
    source: Source,
    incognito: bool,
    session: u64,
    cancel: images::CancelToken,
    cx: &mut gpui::AsyncApp,
) -> Result<Vec<u8>, String> {
    if cancel.is_cancelled() {
        return Err("cancelled".into());
    }
    let cache_key = page.to_string();
    let k = cache_key.clone();
    let local_file = page["local"].as_str().map(PathBuf::from);
    let local_arc = page["local_archive"].as_str().map(|p| (PathBuf::from(p), page["entry"].as_str().unwrap_or_default().to_string()));
    let cached = cx.background_executor().spawn(async move {
        if let Some((archive, entry)) = local_arc {
            crate::local::read_page_bytes(&archive, &entry).ok()
        } else {
            match local_file {
                Some(file) => std::fs::read(file).ok(),
                None => if incognito { page_cache::get_incognito(&k) } else { page_cache::get(&k) },
            }
        }
    }).await;
    if let Some(bytes) = cached {
        return Ok(bytes);
    }
    if cancel.is_cancelled() {
        return Err("cancelled".into());
    }
    let timer = cx.background_executor().timer(PAGE_TIMEOUT);
    let path = within(timer, source.call(cx, "download", json!({ "page": page }))).await?;
    let path = PathBuf::from(path.as_str().ok_or("no file from host")?);
    if cancel.is_cancelled() {
        cx.background_executor().spawn(async move { let _ = std::fs::remove_file(&path); }).detach();
        return Err("cancelled".into());
    }
    cx.background_executor()
        .spawn(async move {
            let kept = if incognito { page_cache::put_incognito(&cache_key, path.clone(), session) } else { page_cache::put(&cache_key, path.clone()) };
            let bytes = std::fs::read(&kept).map_err(|e| format!("{}: {e}", kept.display()));
            if kept == path {
                let _ = std::fs::remove_file(&path);
            }
            bytes
        })
        .await
}

