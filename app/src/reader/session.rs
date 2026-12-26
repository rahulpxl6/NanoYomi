//! Chapter navigation, preference persistence, progress tracking, bookmarks, and downloads.

use super::Reader;
use super::types::*;
use crate::images;
use crate::store::{Progress, ReaderPrefs, now_ms};
use gpui::{App, Context, ListOffset, Window, point, px};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::{Duration, Instant};

impl Reader {
    pub(super) fn persist_series_zoom(&self, zoom: Option<f32>, cx: &mut Context<Self>) {
        let (source, manga, chapters) = (self.source.clone(), self.manga.clone(), self.chapters.clone());
        let url = manga["url"].as_str().unwrap_or_default();
        // Never turn a transient browse/non-library series into a permanent DB entry just from zooming.
        let in_library = self.store.read(cx).get(&source.id, url).is_some_and(|s| s.in_library);
        if !in_library {
            return;
        }
        self.store.update(cx, |store, cx| {
            store.update(&source.id, &source.name, &manga, cx, |s| {
                if s.chapters.is_empty() {
                    s.chapters = chapters;
                }
                if let Some(z) = zoom {
                    s.reader.get_or_insert_with(ReaderPrefs::default).zoom = Some(z);
                } else if let Some(r) = s.reader.as_mut() {
                    r.zoom = None;
                    if r.is_empty() {
                        s.reader = None;
                    }
                }
            });
        });
    }

    pub(super) fn schedule_persist_series_zoom(&mut self, zoom: Option<f32>, cx: &mut Context<Self>) {
        self.zoom_save_gen += 1;
        let zgen = self.zoom_save_gen;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(300)).await;
            let _ = this.update(cx, |this, cx| {
                if this.zoom_save_gen == zgen {
                    this.persist_series_zoom(zoom, cx);
                }
            });
        })
        .detach();
    }


    pub(super) fn save_layout_pref(&self, cx: &mut Context<Self>, global: impl FnOnce(&mut crate::store::Prefs), local: impl FnOnce(&mut ReaderPrefs)) {
        if self.per_series {
            let (source, manga, chapters) = (self.source.clone(), self.manga.clone(), self.chapters.clone());
            self.store.update(cx, |store, cx| {
                store.update(&source.id, &source.name, &manga, cx, |s| {
                    if s.chapters.is_empty() {
                        s.chapters = chapters;
                    }
                    let rp = s.reader.get_or_insert_with(ReaderPrefs::default);
                    local(rp);
                });
            });
        } else {
            self.store.update(cx, |s, cx| s.edit_prefs(cx, global));
        }
    }

    pub(super) fn toggle_per_series(&mut self, cx: &mut Context<Self>) {
        let on = !self.per_series;
        self.per_series = on;
        let (source, manga, chapters) = (self.source.clone(), self.manga.clone(), self.chapters.clone());
        let zoom = self.own_zoom;
        let snapshot = if on {
            Some(ReaderPrefs {
                mode: match (self.mode, self.rtl) {
                    (Mode::Vertical, _) => "vertical".into(),
                    (Mode::Paged, true) => "rtl".into(),
                    (Mode::Paged, false) => "ltr".into(),
                },
                double_page: Some(self.double_page),
                shift_pages: Some(self.shift_pages),
                page_gap: Some(self.page_gap),
                bg: self.bg_mode.clone(),
                scale: self.scale_mode.clone(),
                column_w: Some(self.column_w),
                crop_borders: Some(self.crop_borders),
                split_wide: Some(self.split_wide),
                side_padding: Some(self.side_padding),
                warm_strength: Some(self.warm_strength),
                page_layout: self.page_layout.clone(),
                rotate_wide: Some(self.rotate_wide),
                zoom,
            })
        } else {
            zoom.map(|z| ReaderPrefs { zoom: Some(z), ..ReaderPrefs::default() })
        };
        self.store.update(cx, |store, cx| {
            store.update(&source.id, &source.name, &manga, cx, |s| {
                if s.chapters.is_empty() {
                    s.chapters = chapters;
                }
                s.reader = snapshot;
            });
        });
        cx.notify();
    }

    pub(super) fn set_bg_mode(&mut self, bg: &str, cx: &mut Context<Self>) {
        self.bg_mode = bg.to_string();
        self.auto_bg_page = usize::MAX;
        let (p_val, r_val) = (self.bg_mode.clone(), self.bg_mode.clone());
        self.save_layout_pref(cx, move |p| p.reader_bg = p_val, move |r| r.bg = r_val);
        cx.notify();
    }

    pub(super) fn set_scale_mode(&mut self, scale: &str, cx: &mut Context<Self>) {
        self.scale_mode = scale.to_string();
        let (p_val, r_val) = (self.scale_mode.clone(), self.scale_mode.clone());
        self.save_layout_pref(cx, move |p| p.reader_scale = p_val, move |r| r.scale = r_val);
        cx.notify();
    }

    pub(super) fn set_column_w(&mut self, w: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.column_w = w;
        self.save_layout_pref(cx, |p| p.reader_column_w = w, |r| r.column_w = Some(w));
        if self.mode == Mode::Vertical {
            self.release_all(Some(window), cx);
            self.inflight.clear();
            self.bump_generation();
            self.strip.remeasure();
            self.sync(Some(window), cx);
        }
        cx.notify();
    }

    pub(super) fn set_tint(&mut self, tint: &str, window: &mut Window, cx: &mut Context<Self>) {
        let old = self.store.read(cx).prefs().reader_tint.clone();
        let val = tint.to_string();
        self.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_tint = val));
        if images::Filter::from_pref(&old) != images::Filter::from_pref(tint) && !self.pages.is_empty() {
            self.release_all(Some(window), cx);
            self.inflight.clear();
            self.bump_generation();
            self.sync(Some(window), cx);
        }
        cx.notify();
    }

    pub(super) fn toggle_auto_scroll(&mut self, cx: &mut Context<Self>) {
        if self.mode != Mode::Vertical {
            return;
        }
        self.auto_scrolling = !self.auto_scrolling;
        self.auto_scroll_at = Instant::now();
        self.auto_scroll_acc = 0.;
        cx.notify();
    }

    pub(super) fn toggle_bookmark_chapter(&mut self, cx: &mut Context<Self>) {
        let Some(url) = self.chapters.get(self.chapter).and_then(|c| c["url"].as_str()).filter(|u| !u.is_empty()).map(str::to_string) else { return };
        let (source, manga, chapters) = (self.source.clone(), self.manga.clone(), self.chapters.clone());
        let added = self.store.update(cx, |store, cx| {
            store.update(&source.id, &source.name, &manga, cx, |s| {
                if s.chapters.is_empty() {
                    s.chapters = chapters;
                }
                s.toggle_bookmark(&url);
                s.bookmarks.contains(&url)
            })
        });
        self.notice = Some(if added { "Bookmarked chapter" } else { "Bookmark removed" }.into());
        self.show_chrome(Duration::from_secs(2), cx);
    }

    pub(super) fn current_bookmarked(&self, cx: &App) -> bool {
        let Some(ch_url) = self.chapters.get(self.chapter).and_then(|c| c["url"].as_str()) else { return false };
        self.store
            .read(cx)
            .get(&self.source.id, self.manga["url"].as_str().unwrap_or_default())
            .is_some_and(|s| s.bookmarks.contains(ch_url))
    }

    pub fn flush_session(&mut self, cx: &mut Context<Self>) {
        let secs = self.session_start.elapsed().as_secs();
        self.session_start = Instant::now();
        let pages = std::mem::take(&mut self.session_pages);
        let chs = std::mem::take(&mut self.session_chapters);
        let (src, url) = (self.source.id.clone(), self.manga["url"].as_str().unwrap_or_default().to_string());
        self.store.update(cx, |store, _| {
            store.flush_read_event();
            store.record_session(&src, &url, secs, pages, chs);
        });
    }

    pub(super) fn set_crop_borders(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.crop_borders = on;
        self.sizes.clear();
        self.panel_boxes.clear();
        self.panel_idx = 0;
        self.ocr_selecting = false;
        self.ocr_drag = None;
        self.ocr_crop = None;
        self.save_layout_pref(cx, |p| p.reader_crop_borders = on, |r| r.crop_borders = Some(on));
        if !self.pages.is_empty() {
            self.release_all(Some(window), cx);
            self.inflight.clear();
            self.bump_generation();
            if self.mode == Mode::Vertical {
                self.strip.remeasure();
            }
            self.sync(Some(window), cx);
        }
        cx.notify();
    }

    pub(super) fn set_split_wide(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.split_wide = on;
        self.split_step = false;
        self.panel_boxes.clear();
        self.panel_idx = 0;
        self.ocr_selecting = false;
        self.ocr_drag = None;
        self.ocr_crop = None;
        self.save_layout_pref(cx, |p| p.reader_split_wide = on, |r| r.split_wide = Some(on));
        if !self.pages.is_empty() {
            self.release_all(Some(window), cx);
            self.inflight.clear();
            self.bump_generation();
            if self.mode == Mode::Vertical {
                self.strip.remeasure();
            }
            self.sync(Some(window), cx);
        }
        cx.notify();
    }

    pub(super) fn set_rotate_wide(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.rotate_wide = on;
        self.panel_boxes.clear();
        self.panel_idx = 0;
        self.ocr_selecting = false;
        self.ocr_drag = None;
        self.ocr_crop = None;
        self.save_layout_pref(cx, |p| p.reader_rotate_wide = on, |r| r.rotate_wide = Some(on));
        if !self.pages.is_empty() {
            self.release_all(Some(window), cx);
            self.inflight.clear();
            self.bump_generation();
            if self.mode == Mode::Vertical {
                self.strip.remeasure();
            }
            self.sync(Some(window), cx);
        }
        cx.notify();
    }

    pub(super) fn set_page_layout(&mut self, layout: &str, window: &mut Window, cx: &mut Context<Self>) {
        match layout {
            "auto" => {
                self.page_layout = "auto".into();
                self.save_layout_pref(cx, |p| p.reader_page_layout = "auto".into(), |r| r.page_layout = "auto".into());
            }
            "double" => {
                self.page_layout = String::new();
                self.double_page = true;
                self.save_layout_pref(
                    cx,
                    |p| {
                        p.reader_page_layout.clear();
                        p.double_page = true;
                    },
                    |r| {
                        r.page_layout = "double".into();
                        r.double_page = Some(true);
                    },
                );
            }
            _ => {
                self.page_layout = String::new();
                self.double_page = false;
                self.save_layout_pref(
                    cx,
                    |p| {
                        p.reader_page_layout.clear();
                        p.double_page = false;
                    },
                    |r| {
                        r.page_layout = "single".into();
                        r.double_page = Some(false);
                    },
                );
            }
        }
        self.split_step = false;
        self.ocr_selecting = false;
        self.ocr_drag = None;
        self.ocr_crop = None;
        self.panel_boxes.clear();
        self.panel_idx = 0;
        self.trigger_refit(Some(window), cx);
    }

    pub(super) fn set_side_padding(&mut self, pad: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.side_padding = pad;
        self.save_layout_pref(cx, |p| p.reader_side_padding = pad, |r| r.side_padding = Some(pad));
        if self.mode == Mode::Vertical {
            self.release_all(Some(window), cx);
            self.inflight.clear();
            self.bump_generation();
            self.strip.remeasure();
            self.sync(Some(window), cx);
        }
        cx.notify();
    }

    pub(super) fn set_warm_strength(&mut self, val: u32, cx: &mut Context<Self>) {
        self.warm_strength = val;
        self.save_layout_pref(cx, |p| p.reader_warm_strength = val, |r| r.warm_strength = Some(val));
        cx.notify();
    }

    /// `usize::MAX` opens the chapter at its last page.
    pub(super) fn open_chapter(&mut self, index: usize, start: usize, cx: &mut Context<Self>) {
        if self.store.read(cx).prefs().incognito {
            crate::discord::clear();
        }
        if self.chapter != index {
            self.flush_session(cx);
        }
        self.notice = None;
        self.reset_ocr(cx);
        self.release_all(None, cx);
        self.release_previews(None, cx);
        self.chapter = index;
        self.duplicates = skipped_releases(&self.chapters, index, self.store.read(cx).prefs().reader_skip_duplicates);
        {
            let (dl_source, dl_title) = (self.source.clone(), self.manga["title"].as_str().unwrap_or_default().to_string());
            cx.spawn(async move |this, cx| {
                let dl = cx.background_executor().spawn(async move { crate::downloads::downloaded(&dl_source, &dl_title) }).await;
                let _ = this.update(cx, |this, cx| {
                    this.downloaded = dl;
                    cx.notify();
                });
            })
            .detach();
        }
        self.split_step = false;
        if !self.store.read(cx).prefs().reader_keep_zoom {
            let next_zoom = self.own_zoom.unwrap_or(1.);
            self.zoom = next_zoom;
            self.decoded_zoom = next_zoom.max(1.);
        }
        self.auto_bg_page = usize::MAX;
        self.warmed.clear();
        self.warming.clear();
        self.pages.clear();
        self.page = 0;
        self.segments.clear();
        self.marked_urls.clear();
        self.strip_gen += 1;
        self.next_loading = false;
        self.next_failed = None;
        self.next_empty = false;
        self.raw_sizes.clear();
        self.sizes.clear();
        self.track = Track::default();
        self.scrub_at = 0.;
        self.panel_idx = 0;
        self.panel_boxes.clear();
        self.reading_up = false;
        self.stale.clear();
        self.inflight.clear();
        self.loading.clear();
        self.bump_generation();
        self.glide = 0.;
        self.strip.reset(0);
        self.status = "Loading chapter…".into();
        cx.notify();
        let generation = self.generation;
        let source = self.source.clone();
        let Some(chapter) = self.chapters.get(index).cloned() else {
            self.status = "No chapters".into();
            cx.notify();
            return;
        };
        let title = self.manga["title"].as_str().unwrap_or_default().to_string();
        let url = chapter["url"].as_str().unwrap_or_default();
        let start = start_page(
            self.store.read(cx).get(&self.source.id, self.manga["url"].as_str().unwrap_or_default()),
            url,
            start,
        );
        cx.spawn(async move |this, cx| {
            // Local source reads archives/folders directly; downloaded chapters read from disk.
            let result = if source.id == crate::local::SOURCE_ID {
                let path = PathBuf::from(chapter["url"].as_str().unwrap_or_default());
                let pages = cx.background_executor().spawn(async move {
                    crate::local::page_files(&path)
                        .into_iter()
                        .map(|entry| json!({ "local_archive": path.to_string_lossy().to_string(), "entry": entry }))
                        .collect::<Vec<_>>()
                }).await;
                Ok(Value::Array(pages))
            } else {
                let local = { let (source, chapter) = (source.clone(), chapter.clone()); cx.background_executor().spawn(async move { crate::downloads::local_pages(&source, &title, &chapter) }).await };
                match local {
                    Some(files) => Ok(Value::Array(files.into_iter().map(|f| json!({ "local": f })).collect())),
                    None => source.for_chapter(&chapter).call(cx, "pages", json!({ "chapter": chapter })).await,
                }
            };
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                match result {
                    Ok(v) => {
                        this.pages = v.as_array().cloned().unwrap_or_default();
                        this.segments = vec![Segment {
                            chapter: index,
                            start: 0,
                            len: this.pages.len(),
                        }];
                        if this.pages.is_empty() {
                            this.status = "This chapter has no pages".into();
                        } else {
                            // Turning back into a chapter lands on the same pair as reading forward
                            this.page = if start == usize::MAX && this.mode == Mode::Paged && this.effective_double_page() {
                                last_lead(this.pages.len(), this.shift_pages)
                            } else {
                                start.min(this.pages.len() - 1)
                            };
                            this.strip.reset(strip_len(&this.segments));
                            if this.page > 0 {
                                this.strip.scroll_to(ListOffset { item_ix: this.strip_pos(this.page), offset_in_item: px(0.) });
                            }
                            this.status = "Loading page…".into();
                            this.sync(None, cx);
                            this.download_ahead(cx);
                        }
                    }
                    Err(e) => this.status = e.into(),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn adjacent(&self, from: usize, newer: bool, cx: &App) -> Option<usize> {
        let store = self.store.read(cx);
        let prefs = store.prefs();
        let saved = if prefs.reader_skip_read || prefs.reader_skip_filtered {
            store.get(&self.source.id, self.manga["url"].as_str().unwrap_or_default())
        } else {
            None
        };
        let hidden_scanlators = saved
            .filter(|s| prefs.reader_skip_filtered && s.scanlators_chosen)
            .map(|s| s.hidden_scanlators.as_slice());
        let eligible = |&i: &usize| {
            let Some(ch) = self.chapters.get(i) else { return false };
            let ch_url = ch["url"].as_str().unwrap_or_default();
            let skip_read = prefs.reader_skip_read && saved.is_some_and(|s| s.marks.get(ch_url) == Some(&true));
            let skip_filtered = hidden_scanlators.is_some_and(|hidden| {
                ch["scanlator"].as_str().is_some_and(|sc| !sc.is_empty() && hidden.iter().any(|h| h == sc))
            });
            !self.duplicates.get(i).copied().unwrap_or(false) && !skip_read && !skip_filtered
        };
        if newer {
            (0..from.min(self.chapters.len())).rev().find(eligible)
        } else {
            (from.saturating_add(1)..self.chapters.len()).find(eligible)
        }
    }

    pub(super) fn download_ahead(&mut self, cx: &mut Context<Self>) {
        let prefs = self.store.read(cx).prefs();
        if prefs.incognito || prefs.download_ahead == 0 || !self.source.installed || self.source.id == crate::local::SOURCE_ID {
            return;
        }
        let mut jobs = Vec::new();
        let mut from = self.chapter;
        for _ in 0..prefs.download_ahead.min(5) {
            let Some(i) = self.adjacent(from, true, cx) else { break };
            from = i;
            let Some(chapter) = self.chapters.get(i) else { break };
            if !self.queued_ahead.insert(i) || self.downloaded.contains(&crate::downloads::chapter_name(chapter)) {
                continue;
            }
            jobs.push(crate::downloads::Job {
                source: self.source.for_chapter(chapter),
                title: self.manga["title"].as_str().unwrap_or_default().into(),
                manga: self.manga.clone(),
                chapter: chapter.clone(),
            });
        }
        if !jobs.is_empty() {
            crate::downloads::get(cx).update(cx, |d, cx| d.enqueue(jobs, cx));
        }
    }

    pub(super) fn prev_chapter(&mut self, cx: &mut Context<Self>) {
        if let Some(i) = self.adjacent(self.chapter, false, cx) {
            self.open_chapter(i, 0, cx);
        }
    }

    /// Opens this chapter's page on the source's site, for its comments. The extension builds the link.
    pub(super) fn open_in_browser(&mut self, cx: &mut Context<Self>) {
        // A removed extension can't build the link, and a downloaded-only chapter may have no url to build it from.
        let chapter = self.chapters.get(self.chapter).filter(|c| c["url"].as_str().is_some_and(|u| !u.is_empty())).cloned();
        let Some(chapter) = chapter.filter(|_| self.source.installed) else {
            self.notice = Some("No link for this chapter".into());
            self.show_chrome(Duration::from_secs(5), cx);
            cx.notify();
            return;
        };
        let source = self.source.for_chapter(&chapter);
        cx.spawn(async move |this, cx| {
            let result = source.call(cx, "chapterUrl", json!({ "chapter": chapter })).await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(v) if v.as_str().is_some_and(|u| u.starts_with("https://") || u.starts_with("http://")) => {
                        this.notice = None;
                        return cx.open_url(v.as_str().unwrap_or_default());
                    }
                    Ok(_) => this.notice = Some("No link for this chapter".into()),
                    Err(e) => this.notice = Some(format!("Couldn't open in browser: {e}").into()),
                }
                this.show_chrome(Duration::from_secs(5), cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn next_chapter(&mut self, cx: &mut Context<Self>) {
        if let Some(i) = self.adjacent(self.chapter, true, cx) {
            return self.open_chapter(i, 0, cx);
        }
        self.status = "You're on the latest chapter".into();
        cx.notify();
    }

    pub(super) fn append_next_chapter(&mut self, cx: &mut Context<Self>) {
        let Some(last) = self.segments.last().copied() else { return };
        if self.mode != Mode::Vertical || last.chapter == 0 || self.next_loading || self.next_failed.is_some() {
            return;
        }
        let Some(next_idx) = self.adjacent(last.chapter, true, cx) else { return };
        self.next_loading = true;
        cx.notify();
        let strip_gen = self.strip_gen;
        let source = self.source.clone();
        let Some(chapter) = self.chapters.get(next_idx).cloned() else {
            self.next_loading = false;
            return;
        };
        let title = self.manga["title"].as_str().unwrap_or_default().to_string();
        cx.spawn(async move |this, cx| {
            let result = if source.id == crate::local::SOURCE_ID {
                let path = PathBuf::from(chapter["url"].as_str().unwrap_or_default());
                let pages = cx.background_executor().spawn(async move {
                    crate::local::page_files(&path)
                        .into_iter()
                        .map(|entry| json!({ "local_archive": path.to_string_lossy().to_string(), "entry": entry }))
                        .collect::<Vec<_>>()
                }).await;
                Ok(Value::Array(pages))
            } else {
                let local = {
                    let (source, chapter) = (source.clone(), chapter.clone());
                    cx.background_executor().spawn(async move { crate::downloads::local_pages(&source, &title, &chapter) }).await
                };
                match local {
                    Some(files) => Ok(Value::Array(files.into_iter().map(|f| json!({ "local": f })).collect())),
                    None => source.for_chapter(&chapter).call(cx, "pages", json!({ "chapter": chapter })).await,
                }
            };
            let _ = this.update(cx, |this, cx| {
                if this.strip_gen != strip_gen {
                    return;
                }
                this.next_loading = false;
                match result {
                    Ok(v) => {
                        let new_pages = v.as_array().cloned().unwrap_or_default();
                        if new_pages.is_empty() {
                            this.next_failed = Some("This chapter has no pages".into());
                            this.next_empty = true;
                        } else {
                            this.next_empty = false;
                            let start = this.pages.len();
                            let added = new_pages.len();
                            let insert_at = start + this.segments.len().saturating_sub(1);
                            this.segments.push(Segment { chapter: next_idx, start, len: added });
                            this.pages.extend(new_pages);
                            this.strip.splice(insert_at..insert_at, added + 1);
                            this.load_next(cx);
                        }
                    }
                    Err(e) => {
                        this.next_empty = false;
                        this.next_failed = Some(e.into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }


    /// Moves the pairing by one page, or moves it back.
    pub(super) fn toggle_shift(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let on = !self.shift_pages;
        let paired = self.showing_pair(cx);
        self.shift_pages = on;
        self.save_layout_pref(cx, |p| p.shift_pages = on, |r| r.shift_pages = Some(on));
        // A wide spread is always alone and a loading page may be one, so both stay put
        if self.page_size(self.page, cx).is_some_and(|s| !is_wide(s)) {
            self.page = shifted_page(self.page, on, paired, self.pages.len());
        }
        self.sync(Some(window), cx);
        cx.notify();
    }

    pub(super) fn set_page_gap(&mut self, gap: u32, cx: &mut Context<Self>) {
        if self.page_gap == gap {
            return;
        }
        self.page_gap = gap;
        self.save_layout_pref(cx, |p| p.page_gap = gap, |r| r.page_gap = Some(gap));
        if self.mode == Mode::Vertical {
            self.strip.remeasure();
        }
        self.chrome = true;
        self.chrome_until = self.chrome_until.max(Instant::now() + Duration::from_secs(2));
        self.schedule_hide(cx);
    }

    pub(super) fn cycle_page_gap(&mut self, cx: &mut Context<Self>) {
        self.set_page_gap(next_page_gap(self.page_gap), cx);
    }

    /// Paged, left to right or right to left.
    pub(super) fn set_direction(&mut self, rtl: bool, window: &mut Window, cx: &mut Context<Self>) {
        let switched_mode = self.mode == Mode::Vertical;
        if switched_mode {
            // Set `rtl` first so `toggle_mode` saves, bumps generation, and fetches once with the new direction.
            self.rtl = rtl;
            self.panel_idx = 0;
            self.panel_boxes.clear();
            self.toggle_mode(window, cx);
            let mode_str = if rtl { "rtl" } else { "ltr" };
            self.save_layout_pref(cx, |p| p.right_to_left = rtl, |r| r.mode = mode_str.into());
            if self.panel_mode && !self.pages.is_empty() {
                self.ensure_panels_for(self.page, cx);
            }
        } else if self.rtl != rtl {
            self.rtl = rtl;
            self.split_step = false;
            self.panel_idx = 0;
            self.panel_boxes.clear();
            let mode_str = if rtl { "rtl" } else { "ltr" };
            self.save_layout_pref(cx, |p| p.right_to_left = rtl, |r| r.mode = mode_str.into());
            self.trigger_refit(Some(window), cx);
            if self.panel_mode && !self.pages.is_empty() {
                self.ensure_panels_for(self.page, cx);
            }
        } else {
            let mode_str = if rtl { "rtl" } else { "ltr" };
            self.save_layout_pref(cx, |p| p.right_to_left = rtl, |r| r.mode = mode_str.into());
            cx.notify();
        }
    }

    pub(super) fn toggle_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.release_all(Some(window), cx);
        self.auto_scrolling = false;
        self.mode = if self.mode == Mode::Paged { Mode::Vertical } else { Mode::Paged };
        self.strip_gen += 1;
        self.next_loading = false;
        self.next_failed = None;
        self.split_step = false;
        self.panel_idx = 0;
        self.panel_boxes.clear();
        self.auto_bg_page = usize::MAX;
        if self.panel_mode && self.mode == Mode::Vertical {
            self.zoom = self.own_zoom.unwrap_or(1.);
            self.pan = point(0., 0.);
        }
        self.ocr_selecting = false;
        self.ocr_drag = None;
        self.ocr_crop = None;
        if self.mode == Mode::Paged && !self.pages.is_empty() {
            let seg = self.segment(self.page);
            let local_page = self.page.saturating_sub(seg.start);
            self.warmed.clear();
            self.warming.clear();
            self.pages = self.pages.drain(seg.start..seg.start + seg.len).collect();
            self.segments = vec![Segment { chapter: seg.chapter, start: 0, len: self.pages.len() }];
            if seg.chapter != self.chapter {
                self.reset_ocr(cx);
            }
            self.chapter = seg.chapter;
            self.page = local_page;
        }
        let vertical = self.mode == Mode::Vertical;
        let mode_str = if vertical { "vertical" } else if self.rtl { "rtl" } else { "ltr" };
        self.save_layout_pref(cx, |p| p.vertical_reader = vertical, |r| r.mode = mode_str.into());
        self.last_effective_dbl = self.effective_dbl();
        self.stale.clear();
        self.inflight.clear();
        self.warming.clear();
        self.loading.clear();
        self.bump_generation();
        self.glide = 0.;
        self.track = Track::default();
        self.scrub_at = 0.;
        if !self.pages.is_empty() {
            self.strip.reset(strip_len(&self.segments));
            self.strip.scroll_to(ListOffset { item_ix: self.strip_pos(self.page), offset_in_item: px(0.) });
        }
        self.sync(Some(window), cx);
        cx.notify();
    }


    /// Saving the position also puts the series in History.
    pub(super) fn save_progress(&mut self, cx: &mut Context<Self>) {
        if self.store.read(cx).prefs().incognito {
            crate::discord::clear();
            return;
        }
        let seg = self.segment(self.page);
        let Some(ch) = self.chapters.get(seg.chapter).cloned() else { return };
        let local_page = self.page.saturating_sub(seg.start);
        if self.last_page_tracked != (seg.chapter, local_page) {
            self.last_page_tracked = (seg.chapter, local_page);
            self.session_pages += 1;
        }
        let last_local = self.last_visible(cx).saturating_sub(seg.start).min(seg.len.saturating_sub(1));
        let (mark_pct, preserve_pos, discord_on, discord_id, incognito) = {
            let p = self.store.read(cx).prefs();
            (effective_mark_read_pct(p.reader_mark_read_pct), p.preserve_position_on_read, p.discord_rpc, p.discord_client_id.clone(), p.incognito)
        };
        let finished = seg.len > 0 && (last_local + 1) * 100 >= seg.len * mark_pct;
        if !incognito {
            let title = self.manga["title"].as_str().unwrap_or(crate::ui::APP_NAME).to_string();
            let ch_name = ch["name"].as_str().unwrap_or("Chapter").to_string();
            crate::discord::update(discord_on, &discord_id, &title, &ch_name);
        }
        let ch_url = ch["url"].as_str().unwrap_or_default().to_string();
        let progress = Progress {
            chapter_url: ch_url.clone(),
            chapter_name: ch["name"].as_str().unwrap_or("Chapter").to_string(),
            page: local_page,
            pages: seg.len,
            at: now_ms(),
        };
        let (source, manga, chapters) = (self.source.clone(), self.manga.clone(), self.chapters.clone());
        let (newly_finished, allow_delete) = self.store.update(cx, |store, cx| {
            let duplicates = store.prefs().mark_duplicates_read;
            let url = manga["url"].as_str().unwrap_or_default();
            let was_read = store
                .get(&source.id, url)
                .is_some_and(|s| s.marks.get(&ch_url) == Some(&true));
            let can_del = store.auto_delete_allowed(&source.id, url, &ch_url, false);
            store.update(&source.id, &source.name, &manga, cx, |s| {
                if s.chapters.is_empty() {
                    s.chapters = chapters;
                }
                if finished && !was_read && !progress.chapter_url.is_empty() {
                    s.mark_chapters(std::slice::from_ref(&progress.chapter_url), true, duplicates);
                }
                if preserve_pos && was_read {
                    s.chapter_progress.insert(
                        progress.chapter_url.clone(),
                        crate::store::ChapterProgress { page: local_page, pages: seg.len },
                    );
                }
                s.progress = Some(progress);
            });
            (finished && !was_read, can_del)
        });
        if newly_finished {
            if !ch_url.is_empty() {
                self.marked_urls.insert(ch_url);
            }
            self.session_chapters += 1;
            if allow_delete {
                let title = manga["title"].as_str().unwrap_or_default().to_string();
                let src = source.for_chapter(&ch);
                crate::store::spawn_bg("dl-delete", move || crate::downloads::delete(&src, &title, &ch));
            }
        }
    }

    pub(super) fn mark_finished(&mut self, last_on_screen: usize, cx: &mut Context<Self>) {
        let (incognito, mark_pct) = {
            let p = self.store.read(cx).prefs();
            (p.incognito, effective_mark_read_pct(p.reader_mark_read_pct))
        };
        if incognito {
            return;
        }
        let mut done = finished_chapters(&self.segments, self.page, last_on_screen);
        // Also count the active vertical segment once the user has scrolled past `mark_pct`.
        if mark_pct < 100
            && let Some(seg) = self.segments.iter().rev().find(|s| last_on_screen >= s.start)
            && seg.len > 0
            && !done.contains(&seg.chapter)
        {
            let seen = (last_on_screen - seg.start + 1).min(seg.len);
            if seen * 100 >= seg.len * mark_pct {
                done.push(seg.chapter);
            }
        }
        let urls = pending_mark_urls(done, &self.chapters, &self.marked_urls);
        if urls.is_empty() {
            return;
        }
        let series_url = self.manga["url"].as_str().unwrap_or_default().to_string();
        let unmarked: Vec<String> = {
            let store = self.store.read(cx);
            match store.get(&self.source.id, &series_url) {
                Some(s) => urls.iter().filter(|u| s.marks.get(*u) != Some(&true)).cloned().collect(),
                None => urls.clone(),
            }
        };
        self.marked_urls.extend(urls);
        if unmarked.is_empty() {
            return;
        }
        let (source, manga, chapters) = (self.source.clone(), self.manga.clone(), self.chapters.clone());
        let to_delete: Vec<(crate::Source, Value)> = self.store.update(cx, |store, cx| {
            let duplicates = store.prefs().mark_duplicates_read;
            let url = manga["url"].as_str().unwrap_or_default();
            let del_list: Vec<(crate::Source, Value)> = unmarked
                .iter()
                .filter(|u| store.auto_delete_allowed(&source.id, url, u, false))
                .filter_map(|u| chapters.iter().find(|c| c["url"].as_str() == Some(u.as_str())).cloned())
                .map(|c| (source.for_chapter(&c), c))
                .collect();
            store.update(&source.id, &source.name, &manga, cx, |s| {
                if s.chapters.is_empty() {
                    s.chapters = chapters;
                }
                s.mark_chapters(&unmarked, true, duplicates);
            });
            del_list
        });
        if !to_delete.is_empty() {
            let title = manga["title"].as_str().unwrap_or_default().to_string();
            crate::store::spawn_bg("dl-delete", move || {
                for (src, ch) in to_delete {
                    crate::downloads::delete(&src, &title, &ch);
                }
            });
        }
    }


    pub(super) fn filtered_chapters(&self) -> Vec<usize> {
        let q = &self.chapter_query;
        (0..self.chapters.len())
            .filter(|&i| q.is_empty() || self.chapters[i]["name"].as_str().unwrap_or("").to_lowercase().contains(q.as_str()))
            .collect()
    }


}
