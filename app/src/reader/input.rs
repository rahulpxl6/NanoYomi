//! Keyboard, wheel, glide, zoom, double-tap, scrub, and spread-navigation handlers.

use super::Reader;
use super::types::*;
use gpui::{
    App, Bounds, Context, KeyDownEvent, ListOffset, Pixels, Point, ScrollEvent, Window, point, px,
};
use std::time::{Duration, Instant};

impl Reader {
    pub(super) fn zoom_bounds(&self, cx: &App) -> (bool, f32, f32) {
        let prefs = self.store.read(cx).prefs();
        if self.mode == Mode::Vertical && prefs.reader_disable_vertical_zoom {
            return (true, 1., 1.);
        }
        let min_z = if prefs.reader_disable_zoom_out { 1. } else { ZOOM_MIN };
        let max_z = if prefs.reader_disable_zoom_in { 1. } else { ZOOM_MAX };
        (prefs.reader_disable_zoom_in && prefs.reader_disable_zoom_out, min_z, max_z)
    }

    pub(super) fn should_suppress_click(&mut self) -> bool {
        self.suppress_click_at
            .take()
            .is_some_and(|at| at.elapsed() < Duration::from_millis(450))
    }


    pub(super) fn schedule_zoom_sharpen(&mut self, cx: &mut Context<Self>) {
        // Sharpen once the zoom settles, keeping the old pictures up until the new ones arrive.
        self.zoom_gen += 1;
        let generation = self.zoom_gen;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(300)).await;
            let _ = this.update(cx, |this, cx| {
                if this.zoom_gen == generation && this.zoom.max(1.) != this.decoded_zoom {
                    this.decoded_zoom = this.zoom.max(1.);
                    if !this.pages.is_empty() {
                        this.stale = (0..this.pages.len()).collect();
                        this.inflight.clear();
                        this.bump_generation();
                        this.sync(None, cx);
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn apply_zoom(&mut self, zoom: f32, anchor: Option<Point<Pixels>>, cx: &mut Context<Self>) {
        let (locked, min_z, max_z) = self.zoom_bounds(cx);
        if locked {
            return;
        }
        let target = zoom.clamp(min_z, max_z);
        // Never clamp a directional zoom request in the opposite direction (e.g. zoom-out pushing <1.0 up to 1.0).
        if (zoom > self.zoom && target < self.zoom) || (zoom < self.zoom && target > self.zoom) {
            return;
        }
        let ratio = target / self.zoom;
        if (ratio - 1.).abs() < 1e-5 {
            return;
        }
        let (vw, vh) = (f32::from(self.viewport.width), f32::from(self.viewport.height));
        let new_pan = cursor_anchor_pan(self.pan, ratio, anchor.map(|p| (f32::from(p.x), f32::from(p.y))), (vw, vh), self.mode == Mode::Vertical);
        self.ocr_selecting = false;
        self.ocr_drag = None;
        self.zoom = target;
        self.pan = new_pan;
        if self.mode == Mode::Vertical {
            self.strip.remeasure();
        }
        self.chrome = true;
        self.chrome_until = self.chrome_until.max(Instant::now() + Duration::from_secs(2));
        self.schedule_hide(cx);
        self.schedule_zoom_sharpen(cx);
    }

    pub(super) fn set_zoom(&mut self, zoom: f32, cx: &mut Context<Self>) {
        self.set_zoom_at(zoom, None, cx);
    }

    pub(super) fn set_zoom_at(&mut self, zoom: f32, anchor: Option<Point<Pixels>>, cx: &mut Context<Self>) {
        let (locked, min_z, max_z) = self.zoom_bounds(cx);
        if locked {
            return;
        }
        let clamped = zoom.clamp(min_z, max_z);
        if (zoom > self.zoom && clamped < self.zoom) || (zoom < self.zoom && clamped > self.zoom) {
            return;
        }
        if (clamped - self.zoom).abs() < 1e-4 {
            return;
        }
        let saved = if (clamped - 1.0).abs() < 1e-4 { None } else { Some(clamped) };
        self.own_zoom = saved;
        self.schedule_persist_series_zoom(saved, cx);
        self.apply_zoom(clamped, anchor, cx);
    }

    pub(super) fn reset_zoom(&mut self, cx: &mut Context<Self>) {
        let (locked, _, _) = self.zoom_bounds(cx);
        if locked {
            return;
        }
        self.own_zoom = None;
        self.schedule_persist_series_zoom(None, cx);
        self.apply_zoom(1., None, cx);
        self.pan = point(0., 0.);
        cx.notify();
    }

    pub(super) fn trigger_refit(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let dbl_now = self.effective_dbl();
        if dbl_now != self.last_effective_dbl {
            self.split_step = false;
        }
        self.last_effective_dbl = dbl_now;
        if self.rotate_wide {
            self.sizes.clear();
        }
        if !self.pages.is_empty() {
            self.release_all(window, cx);
            self.inflight.clear();
            self.loading.clear();
            self.bump_generation();
            if self.mode == Mode::Vertical {
                self.strip.remeasure();
            }
            self.sync(None, cx);
        }
        cx.notify();
    }


    pub(super) fn current_page_bounds(&self, cx: &App) -> (f32, f32) {
        let (vw, vh) = (f32::from(self.viewport.width), f32::from(self.viewport.height));
        if self.mode == Mode::Vertical {
            return (self.column_width() * self.zoom, vh);
        }
        if let Some(sz) = self.cache.read(cx).size_of(&self.key(self.page)) {
            if self.showing_pair_ro(cx)
                && let Some(sz2) = self.cache.read(cx).size_of(&self.key(self.page + 1))
            {
                let swap = self.rtl ^ self.store.read(cx).prefs().reader_invert_double;
                let (l, r) = if swap { (sz2, sz) } else { (sz, sz2) };
                let cm = self.store.read(cx).prefs().reader_center_margin;
                let base_gap = if cm > 0 { cm as f32 } else { self.page_gap as f32 };
                let (lw, rw, h) = fit_pair(l, r, base_gap, self.viewport);
                return ((lw + rw + base_gap) * self.zoom, h * self.zoom);
            }
            let w = fit_with_scale(sz, self.viewport, &self.scale_mode) * self.zoom;
            return (w, w * sz.1 as f32 / sz.0.max(1) as f32);
        }
        (vw * self.zoom, vh * self.zoom)
    }

    pub(super) fn showing_pair_ro(&self, cx: &App) -> bool {
        self.mode == Mode::Paged
            && self.effective_double_page()
            && self.page + 1 < self.pages.len()
            && leads_pair(
                self.page,
                self.shift_pages,
                self.cache.read(cx).size_of(&self.key(self.page)),
                self.cache.read(cx).size_of(&self.key(self.page + 1)),
            )
    }

    pub(super) fn point_in_chrome(&self, pos: Point<Pixels>) -> bool {
        self.bar_bounds.get().is_some_and(|b| b.contains(&pos))
            || self.scrubber_bounds.get().is_some_and(|b| b.contains(&pos))
            || self.layout_bounds.get().is_some_and(|b| b.contains(&pos))
            || self.ocr_bounds.get().is_some_and(|b| b.contains(&pos))
    }

    /// Cmd or Ctrl with the wheel zooms around the cursor, and otherwise the wheel moves around a zoomed page.
    pub(super) fn on_wheel(&mut self, ev: &ScrollEvent, cx: &mut Context<Self>) {
        crate::note_activity();
        let delta = ev.delta.pixel_delta(px(WHEEL_STEP), self.viewport);
                        if ev.modifiers.secondary(cx) {
            self.ocr_drag = None;
            cx.stop_propagation();
            self.set_zoom_at(self.zoom * (f32::from(delta.y) / 600.).exp(), Some(ev.position), cx);
            return;
        }
        self.pan.x += f32::from(delta.x);
        match self.mode {
            Mode::Paged => self.pan.y += f32::from(delta.y),
            // GPUI scrolls 20 px per wheel notch, so notches glide and trackpads stay native
            Mode::Vertical if !ev.delta.precise() => {
                self.auto_scrolling = false;
                cx.stop_propagation();
                self.glide_by(-f32::from(delta.y), cx);
            }
            Mode::Vertical => {
                if delta.y != px(0.) {
                    self.auto_scrolling = false;
                }
            }
        }
        cx.notify();
    }

    pub(super) fn glide_by(&mut self, dy: f32, cx: &mut Context<Self>) {
        let now = Instant::now();
        if self.glide == 0. || now.duration_since(self.glide_at) > crate::glide::LOST {
            self.glide = 0.;
            self.glide_at = now;
        }
        self.glide = crate::glide::add(self.glide, dy);
        cx.notify();
    }


    /// Whether `self.page` is paired side by side with `self.page + 1`.
    pub(super) fn showing_pair(&self, cx: &Context<Self>) -> bool {
        self.mode == Mode::Paged
            && self.effective_double_page()
            && self.page + 1 < self.pages.len()
            && leads_pair(self.page, self.shift_pages, self.page_size(self.page, cx), self.page_size(self.page + 1, cx))
    }

    pub(super) fn last_visible(&self, cx: &Context<Self>) -> usize {
        if self.showing_pair(cx) { self.page + 1 } else { self.page }
    }

    pub(super) fn step_single(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.pages.is_empty() {
            return;
        }
        // In single-page mode with split wide spreads enabled, step across both halves first.
        // Check base-key `raw_sizes` first so stepping back before `:b` decodes still detects wide spreads.
        if self.mode == Mode::Paged
            && self.split_wide
            && !self.effective_dbl()
            && self
                .raw_sizes
                .get(&self.base_page_key(self.page))
                .copied()
                .or_else(|| self.page_size(self.page, cx))
                .is_some_and(is_wide)
        {
            if delta > 0 && !self.split_step {
                self.ocr_selecting = false;
                self.ocr_drag = None;
                self.ocr_crop = None;
                self.split_step = true;
                self.pan = point(0., 0.);
                self.shown = (usize::MAX, 0);
                self.sync(Some(window), cx);
                return cx.notify();
            } else if delta < 0 && self.split_step {
                self.ocr_selecting = false;
                self.ocr_drag = None;
                self.ocr_crop = None;
                self.split_step = false;
                self.pan = point(0., 0.);
                self.shown = (usize::MAX, 0);
                self.sync(Some(window), cx);
                return cx.notify();
            }
        }
        let next = self.page as isize + delta;
        if next < 0 {
            if let Some(i) = self.adjacent(self.chapter, false, cx) {
                self.open_chapter(i, usize::MAX, cx);
            }
        } else if next as usize >= self.pages.len() {
            self.next_chapter(cx);
        } else {
            self.ocr_selecting = false;
            self.ocr_drag = None;
            self.ocr_crop = None;
            self.reading_up = delta < 0;
            self.page = next as usize;
            self.split_step = false;
            self.status = "Loading page…".into();
            self.sync(Some(window), cx);
            if self.panel_mode {
                self.ensure_panels_for(self.page, cx);
            }
            cx.notify();
        }
    }


    pub(super) fn go(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.pages.is_empty() {
            return;
        }
        self.ocr_selecting = false;
        self.ocr_drag = None;
        self.ocr_crop = None;
        if self.mode == Mode::Paged && self.panel_mode {
            if let Some(boxes) = self.panel_boxes.get(&self.page)
                && boxes.len() > 1
            {
                let next_p = self.panel_idx as isize + delta;
                if next_p >= 0 && (next_p as usize) < boxes.len() {
                    self.panel_idx = next_p as usize;
                    self.apply_active_panel_frame(cx);
                    cx.notify();
                    return;
                }
            }
            self.panel_idx = 0;
        }
        if self.mode != Mode::Paged || !self.effective_double_page() {
            self.step_single(delta, window, cx);
            return;
        }
        if delta > 0 {
            self.reading_up = false;
            let step = if self.showing_pair(cx) { 2 } else { 1 };
            let next = self.page + step;
            if next >= self.pages.len() {
                self.next_chapter(cx);
            } else {
                self.page = next;
                self.status = "Loading page…".into();
                self.sync(Some(window), cx);
                if self.panel_mode {
                    self.ensure_panels_for(self.page, cx);
                }
                cx.notify();
            }
        } else if delta < 0 {
            self.reading_up = true;
            if self.page == 0 {
                if let Some(i) = self.adjacent(self.chapter, false, cx) {
                    self.open_chapter(i, usize::MAX, cx);
                }
            } else {
                let prev = self.page_size(self.page - 1, cx);
                let prev2 = self.page.checked_sub(2).and_then(|i| self.page_size(i, cx));
                self.page = double_step_back(self.page, self.shift_pages, prev, prev2);
                self.status = "Loading page…".into();
                self.sync(Some(window), cx);
                if self.panel_mode {
                    self.ensure_panels_for(self.page, cx);
                }
                cx.notify();
            }
        }
    }

    /// Which way the right arrow and the right side of the page turn.
    pub(super) fn forward(&self) -> isize {
        if self.rtl { -1 } else { 1 }
    }

    pub(super) fn toggle_double_tap_zoom(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let (locked, min_z, max_z) = self.zoom_bounds(cx);
        if locked {
            return;
        }
        let target: f32 = if self.zoom > 1.05 { 1. } else { 2. };
        let clamped = target.clamp(min_z, max_z);
        if (clamped - self.zoom).abs() < 0.01 {
            return;
        }
        // Double-tap zoom is transient (does not overwrite saved per-series zoom) and anchored at click position.
        self.apply_zoom(clamped, (clamped > 1.05).then_some(pos), cx);
        if clamped <= 1.05 {
            self.pan = point(0., 0.);
        }
    }

    pub(super) fn scrub_to(&mut self, pos: Point<Pixels>, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let seg = self.segment(self.page);
        let n = seg.len;
        if n == 0 {
            return;
        }
        let vertical = self.mode == Mode::Vertical && !self.store.read(cx).prefs().reader_force_horizontal_seekbar;
        let t = (if vertical {
            f32::from(pos.y - bounds.origin.y) / f32::from(bounds.size.height).max(1.)
        } else if self.rtl && self.mode == Mode::Paged {
            f32::from(bounds.origin.x + bounds.size.width - pos.x) / f32::from(bounds.size.width).max(1.)
        } else {
            f32::from(pos.x - bounds.origin.x) / f32::from(bounds.size.width).max(1.)
        })
        .clamp(0., 1.);
        match self.mode {
            Mode::Paged => {
                if n < 2 {
                    return;
                }
                let i = seg.start + scrub_index(t, n);
                if i == self.page {
                    return;
                }
                self.ocr_selecting = false;
                self.ocr_drag = None;
                self.ocr_crop = None;
                self.reading_up = i < self.page;
                self.page = i;
                self.split_step = false;
                self.status = "Loading page…".into();
                self.sync(Some(window), cx);
                if self.panel_mode {
                    self.ensure_panels_for(self.page, cx);
                }
            }
            Mode::Vertical => {
                self.glide = 0.;
                self.auto_scrolling = false;
                self.scrub_at = t;
                let part_total = t * n as f32;
                let local_i = (part_total.floor() as usize).min(n - 1);
                let part = (part_total - local_i as f32).clamp(0., 1.);
                let target = seg.start + local_i;
                let col = (self.column_width() * self.zoom).max(1.);
                let slack = f32::from(self.viewport.height) / 4. / col;
                let into = self.landing(target, part);
                self.track.land(target, into / col, slack, part, self.ratio(target));
                self.reading_up = target < self.page;
                self.strip.scroll_to(ListOffset { item_ix: self.strip_pos(target), offset_in_item: px(into) });
            }
        }
        cx.notify();
    }


    pub(super) fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let screen = f32::from(self.viewport.height) * 0.85;
        let mods = &ev.keystroke.modifiers;
        let no_cmd = !mods.control && !mods.alt && !mods.platform;
        match (self.mode, ev.keystroke.key.as_str()) {
            (_, "=" | "+") if no_cmd => self.set_zoom(self.zoom + ZOOM_STEP, cx),
            (_, "-") if no_cmd => self.set_zoom(self.zoom - ZOOM_STEP, cx),
            (_, "0") if no_cmd => self.reset_zoom(cx),
            (_, "escape") => {
                if self.ocr_selecting {
                    self.ocr_selecting = false;
                    self.ocr_drag = None;
                    cx.notify();
                } else if self.ocr_open {
                    self.close_ocr_drawer(cx);
                } else if self.auto_scrolling {
                    self.auto_scrolling = false;
                    cx.notify();
                } else if let Some(menu) = self.menu {
                    self.toggle_menu(menu, cx);
                } else {
                    cx.emit(ReaderEvent::Close);
                }
            }
            (_, "v") if no_cmd => self.toggle_mode(window, cx),
            (_, "g") if no_cmd && (self.mode == Mode::Vertical || self.effective_double_page()) => self.cycle_page_gap(cx),
            (_, "f") if no_cmd => window.toggle_fullscreen(),
            (_, "f11") => window.toggle_fullscreen(),
            (_, "b") if no_cmd => self.open_in_browser(cx),
            (_, "m") if no_cmd => self.toggle_bookmark_chapter(cx),
            (_, "h") if no_cmd => {
                self.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_hud = !p.reader_hud));
                cx.notify();
            }
            (Mode::Paged, "p") if no_cmd && !ev.is_held => self.toggle_panel_mode(cx),
            (_, "t") if no_cmd && !ev.is_held => {
                if self.ocr_open {
                    self.close_ocr_drawer(cx);
                } else {
                    self.run_ocr(cx);
                }
            }
            (Mode::Vertical, "a") if no_cmd && !ev.is_held => self.toggle_auto_scroll(cx),
            (Mode::Paged, "d") if no_cmd => self.set_page_layout(if self.effective_double_page() { "single" } else { "double" }, window, cx),
            (Mode::Paged, "o") if no_cmd && self.effective_double_page() => self.toggle_shift(window, cx),
            (Mode::Paged, "right") if no_cmd && mods.shift => self.step_single(self.forward(), window, cx),
            (Mode::Paged, "left") if no_cmd && mods.shift => self.step_single(-self.forward(), window, cx),
            (Mode::Paged, "right") if no_cmd => self.go(self.forward(), window, cx),
            (Mode::Paged, "left") if no_cmd => self.go(-self.forward(), window, cx),
            (Mode::Paged, "space" | "pagedown" | "down") if no_cmd => self.go(1, window, cx),
            (Mode::Paged, "pageup" | "up") if no_cmd => self.go(-1, window, cx),
            (Mode::Paged, "home") if no_cmd => {
                self.ocr_selecting = false;
                self.ocr_drag = None;
                self.ocr_crop = None;
                self.reading_up = false;
                self.page = 0;
                self.split_step = false;
                self.pan = point(0., 0.);
                self.sync(Some(window), cx);
                if self.panel_mode {
                    self.ensure_panels_for(self.page, cx);
                }
                cx.notify();
            }
            (Mode::Paged, "end") if no_cmd && !self.pages.is_empty() => {
                self.ocr_selecting = false;
                self.ocr_drag = None;
                self.ocr_crop = None;
                self.reading_up = false;
                self.split_step = false;
                self.page = if self.effective_double_page() { last_lead(self.pages.len(), self.shift_pages) } else { self.pages.len() - 1 };
                self.pan = point(0., 0.);
                self.sync(Some(window), cx);
                if self.panel_mode {
                    self.ensure_panels_for(self.page, cx);
                }
                cx.notify();
            }
            (Mode::Vertical, "home") if no_cmd => {
                self.reading_up = true;
                self.strip.scroll_to_reveal_item(0);
                cx.notify();
            }
            (Mode::Vertical, "end") if no_cmd && !self.pages.is_empty() => {
                self.reading_up = false;
                let last = self.pages.len() - 1;
                self.strip.scroll_to_reveal_item(self.strip_pos(last));
                cx.notify();
            }
            (Mode::Vertical, "left") if no_cmd && !ev.is_held => self.prev_chapter(cx),
            (Mode::Vertical, "right") if no_cmd && !ev.is_held => self.next_chapter(cx),
            (Mode::Vertical, "down" | "s") if no_cmd => self.glide_by(KEY_STEP, cx),
            (Mode::Vertical, "up" | "w") if no_cmd => self.glide_by(-KEY_STEP, cx),
            (Mode::Vertical, "space" | "pagedown") if no_cmd => self.glide_by(screen, cx),
            (Mode::Vertical, "pageup") if no_cmd => self.glide_by(-screen, cx),
            _ => return,
        }
        cx.stop_propagation();
    }


}
