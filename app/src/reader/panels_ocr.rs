//! Guided panel-by-panel reading and on-device OCR / AnkiConnect helpers.

use super::Reader;
use super::loader::load_raw_bytes;
use super::types::*;
use crate::images;
use crate::page_cache;
use gpui::{App, Bounds, Context, Pixels, point, px};
use std::time::{Duration, Instant};

impl Reader {
    pub(super) fn toggle_panel_mode(&mut self, cx: &mut Context<Self>) {
        self.panel_mode = !self.panel_mode;
        self.panel_idx = 0;
        self.ocr_selecting = false;
        self.ocr_drag = None;
        if self.panel_mode {
            self.ensure_panels_for(self.page, cx);
        } else {
            self.zoom = self.own_zoom.unwrap_or(1.);
            self.pan = point(0., 0.);
            self.shown = (usize::MAX, 0);
            self.schedule_zoom_sharpen(cx);
        }
        cx.notify();
    }

    pub(super) fn ensure_panels_for(&mut self, page_ix: usize, cx: &mut Context<Self>) {
        if self.panel_boxes.contains_key(&page_ix) {
            if self.panel_mode && self.page == page_ix {
                self.apply_active_panel_frame(cx);
            }
            return;
        }
        let Some(page) = self.pages.get(page_ix).cloned() else { return };
        let cache_key = page.to_string();
        let source = self.source.for_chapter(&page);
        let incognito = self.store.read(cx).prefs().incognito;
        let session = page_cache::incognito_session();
        let rtl = self.rtl;
        let generation = self.generation;
        let cancel = self.cancel_token(generation);
        let seg = self.segment(page_ix);
        let (chapter_idx, local_idx) = (seg.chapter, page_ix - seg.start);
        let known_dims = self.raw_sizes.get(&self.base_page_key(page_ix)).copied();
        cx.spawn(async move |this, cx| {
            let Ok(raw) = load_raw_bytes(page, source, incognito, session, cancel.clone(), cx).await else { return };
            let tall = images::is_tall_estimate(raw.len(), known_dims);
            let boxes = images::run_job(images::Priority::PanelOcr, cancel.clone(), tall, move || {
                match images::open_image(&raw) {
                    Ok(img) => Ok(images::detect_panels(&img, rtl)),
                    Err(e) => {
                        if images::is_corrupt_image_error(&e) {
                            page_cache::remove(&cache_key);
                        }
                        Ok(vec![[0., 0., 1., 1.]])
                    }
                }
            })
            .await;
            let Ok(boxes) = boxes else { return };
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                let Some(cur_ix) = this.page_index_of(chapter_idx, local_idx) else { return };
                this.panel_boxes.insert(cur_ix, boxes);
                if this.panel_mode && this.page == cur_ix {
                    this.apply_active_panel_frame(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn apply_active_panel_frame(&mut self, cx: &mut Context<Self>) {
        let Some(boxes) = self.panel_boxes.get(&self.page) else { return };
        let Some(&[nx, ny, nw, nh]) = boxes.get(self.panel_idx.min(boxes.len().saturating_sub(1))) else { return };
        let (locked, min_z, max_z) = self.zoom_bounds(cx);
        let (vw, vh) = (f32::from(self.viewport.width).max(1.), f32::from(self.viewport.height).max(1.));
        let page_sz = self
            .page_size(self.page, cx)
            .or_else(|| self.raw_sizes.get(&self.base_page_key(self.page)).copied())
            .unwrap_or((vw as u32, vh as u32));
        let disp_w = fit_with_scale(page_sz, self.viewport, &self.scale_mode).max(1.);
        let disp_h = (disp_w * page_sz.1 as f32 / page_sz.0.max(1) as f32).max(1.);
        let target_zoom = if locked {
            self.zoom
        } else {
            ((0.92 * vw) / (nw.max(0.18) * disp_w))
                .min((0.92 * vh) / (nh.max(0.18) * disp_h))
                .clamp(min_z.max(1.0), max_z)
        };
        self.zoom = target_zoom;
        let cx_norm = nx + nw * 0.5;
        let cy_norm = ny + nh * 0.5;
        self.pan.x = clamp_pan((0.5 - cx_norm) * disp_w * target_zoom, disp_w * target_zoom, vw);
        self.pan.y = clamp_pan((0.5 - cy_norm) * disp_h * target_zoom, disp_h * target_zoom, vh);
        self.schedule_zoom_sharpen(cx);
    }

    pub(super) fn reset_ocr(&mut self, cx: &mut Context<Self>) {
        self.ocr_open = false;
        self.ocr_loading = false;
        self.ocr_text.clear();
        self.ocr_err.clear();
        self.ocr_warning.clear();
        self.ocr_used_lang.clear();
        self.ocr_selecting = false;
        self.ocr_drag = None;
        self.ocr_crop = None;
        self.ocr_bounds.set(None);
        self.ocr_input.update(cx, |i, cx| i.set_text("", cx));
    }

    pub(super) fn close_ocr_drawer(&mut self, cx: &mut Context<Self>) {
        self.ocr_open = false;
        self.ocr_selecting = false;
        self.ocr_drag = None;
        self.ocr_bounds.set(None);
        cx.notify();
    }

    pub(super) fn refresh_anki_async(&mut self, cx: &mut Context<Self>) {
        let stale = self
            .ocr_anki_checked_at
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(15));
        if !stale {
            return;
        }
        self.ocr_anki_checked_at = Some(Instant::now());
        cx.spawn(async move |this, cx| {
            let anki = cx.background_executor().spawn(async move { crate::ocr::anki_version() }).await;
            let _ = this.update(cx, |this, cx| {
                this.ocr_anki = anki;
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn ocr_page_rect(&self, cx: &App) -> Bounds<Pixels> {
        let (vw, vh) = (f32::from(self.viewport.width), f32::from(self.viewport.height));
        let (cw, ch) = self.current_page_bounds(cx);
        let left = (vw - cw) * 0.5 + self.pan.x;
        let top = (vh - ch) * 0.5 + self.pan.y;
        Bounds::new(point(px(left), px(top)), gpui::size(px(cw.max(1.)), px(ch.max(1.))))
    }

    pub(super) fn run_ocr(&mut self, cx: &mut Context<Self>) {
        self.ocr_open = true;
        self.ocr_loading = true;
        self.ocr_selecting = false;
        self.ocr_drag = None;
        self.ocr_err.clear();
        self.ocr_warning.clear();
        self.ocr_text.clear();
        self.ocr_input.update(cx, |i, cx| i.set_text("", cx));
        // Ping AnkiConnect off the OCR critical path.
        self.refresh_anki_async(cx);
        let page_ix = self.page;
        let Some(page) = self.pages.get(page_ix).cloned() else {
            self.ocr_loading = false;
            self.ocr_err = "Page not loaded yet.".into();
            return cx.notify();
        };
        let cache_key = page.to_string();
        let source = self.source.for_chapter(&page);
        let prefs = self.store.read(cx).prefs();
        let (lang, incognito) = (prefs.ocr_lang.clone(), prefs.incognito);
        let crop = self.ocr_crop;
        let session = page_cache::incognito_session();
        let known_dims = self.raw_sizes.get(&self.base_page_key(page_ix)).copied();
        cx.notify();
        let generation = self.generation;
        let cancel = self.cancel_token(generation);
        cx.spawn(async move |this, cx| {
            let raw = match load_raw_bytes(page, source, incognito, session, cancel.clone(), cx).await {
                Ok(b) => b,
                Err(e) => {
                    let _ = this.update(cx, |this, cx| {
                        if this.generation == generation {
                            this.ocr_loading = false;
                            this.ocr_err = format!("Couldn't read page bytes: {e}");
                            cx.notify();
                        }
                    });
                    return;
                }
            };
            let tall = images::is_tall_estimate(raw.len(), known_dims);
            let res = images::run_job(images::Priority::PanelOcr, cancel, tall, move || {
                let res = crate::ocr::recognize_bytes_region(&raw, &lang, crop);
                if let Err(e) = &res
                    && let Some(inner) = e.strip_prefix("Decode image failed: ")
                    && images::is_corrupt_image_error(inner)
                {
                    page_cache::remove(&cache_key);
                }
                res
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.ocr_loading = false;
                match res {
                    Ok(out) => {
                        this.ocr_used_lang = out.used_lang;
                        this.ocr_warning = out.warning.unwrap_or_default();
                        if out.text.is_empty() {
                            this.ocr_err = "No text detected in this selection.".into();
                        } else {
                            this.ocr_input.update(cx, |i, cx| i.set_text(out.text.clone(), cx));
                            this.ocr_text = out.text;
                        }
                    }
                    Err(e) => this.ocr_err = e,
                }
                cx.notify();
            });
        })
        .detach();
    }


}
