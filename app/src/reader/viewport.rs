//! Vertical Marathon strip rendering, tile snapping, and `Render for Reader`.

use super::Reader;
use super::chrome::*;
use super::types::*;
use crate::images::{self, Picture, picture_size};
use crate::store::now_ms;
use crate::{pill, theme};
use gpui::{
    AnyElement, AppContext, Context, DispatchPhase, InteractiveElement, IntoElement, ListOffset,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, ParentElement, Render,
    ScrollEvent, SharedString, StatefulInteractiveElement, Styled, StyledImage, Window, canvas,
    div, img, list, point, prelude::FluentBuilder, px, relative, rgb,
};
use std::time::{Duration, Instant};

impl Reader {
    pub(super) fn ratio(&self, i: usize) -> f32 {
        if let Some(&(w, h)) = self.sizes.get(&self.key(i)) {
            return h as f32 / w.max(1) as f32;
        }
        if let Some(&raw) = self.raw_sizes.get(&self.base_page_key(i)) {
            let dbl = self.effective_dbl();
            let vp = (f32::from(self.viewport.width), f32::from(self.viewport.height));
            return vertical_raw_ratio(raw, self.split_wide, self.rotate_wide && !dbl && !self.split_wide, vp);
        }
        PAGE_RATIO
    }

    pub(super) fn landing(&self, i: usize, part: f32) -> f32 {
        let seg = self.segment(i);
        let tall = self.ratio(i) * self.column_width() * self.zoom;
        let p = part.clamp(0., 1.);
        if i + 1 == seg.start + seg.len {
            let most = (tall - f32::from(self.viewport.height)).max(0.);
            p * most
        } else {
            p * tall
        }
    }

    /// Holds the reading position still when a page entered from below or jumped to by the slider grows after header/decode measurement.
    pub(super) fn track_strip(&mut self) {
        let col = (self.column_width() * self.zoom).max(1.);
        if (self.track.col - col).abs() > 0.01 {
            self.track.col = col;
            return;
        }
        let at = self.strip.logical_scroll_top();
        let StripEntry::Page(top_page) = strip_entry(&self.segments, at.item_ix) else {
            return;
        };
        let slack = f32::from(self.viewport.height) / 4. / col;
        self.track.follow(top_page, f32::from(at.offset_in_item) / col, slack);
        self.reading_up = self.track.up;
        let ratio = self.ratio(top_page);
        if self.track.laid.get(&top_page).is_none_or(|laid| (*laid - ratio).abs() < 0.001) {
            return;
        }
        let offset = match self.track.landed {
            Some(part) => self.landing(top_page, part) / col,
            None => (self.track.offset + self.track.hold(ratio)).max(0.),
        };
        if (offset - self.track.offset).abs() > 0.001 {
            self.track.offset = offset;
            self.track.laid.insert(top_page, ratio);
            self.strip.scroll_to(ListOffset { item_ix: self.strip_pos(top_page), offset_in_item: px(offset * col) });
        }
    }

    pub(super) fn vertical_progress(&self) -> f32 {
        let seg = self.segment(self.page);
        if seg.len == 0 {
            return 0.;
        }
        if self.scrubbing {
            return self.scrub_at.clamp(0., 1.);
        }
        let view = f32::from(self.strip.viewport_bounds().size.height);
        let end = seg.start + seg.len;
        let at = self.strip.logical_scroll_top();
        let top_page = strip_to_page_ix(&self.segments, at.item_ix);
        let first = top_page.clamp(seg.start, end - 1);
        let col = (self.column_width() * self.zoom).max(1.);
        let height = |i: usize| {
            self.strip
                .bounds_for_item(self.strip_pos(i))
                .map_or_else(|| self.ratio(i) * col, |b| f32::from(b.size.height))
        };
        let mut bottom = if matches!(strip_entry(&self.segments, at.item_ix), StripEntry::Page(p) if p == first) {
            -f32::from(at.offset_in_item)
        } else {
            0.
        };
        let spans: Vec<(f32, f32)> = (first..end)
            .map(|i| {
                let top = bottom;
                bottom += height(i);
                (top, bottom)
            })
            .take_while(|(top, _)| *top < 2. * view.max(1.))
            .collect();
        let p = (first - seg.start) as f32 + pages_past(&spans, first + 1 >= end, view);
        (p / seg.len as f32).clamp(0., 1.)
    }


    pub(super) fn strip_item(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let col = self.column_width() * self.zoom;
        match strip_entry(&self.segments, ix) {
            StripEntry::Footer => {
                let last_chapter = self.segments.last().map_or(self.chapter, |s| s.chapter);
                let prev = self.adjacent(self.chapter, false, cx);
                let next = self.adjacent(last_chapter, true, cx);
                if let Some(pi) = prev {
                    self.request_adj_preview(pi, true, cx);
                }
                if let Some(ni) = next {
                    self.request_adj_preview(ni, false, cx);
                }
                let preview_card = |id: &'static str, caption: &'static str, idx: usize, open_end: bool, this: &Self| {
                    let title = this.chapters.get(idx).and_then(|c| c["name"].as_str()).unwrap_or("Chapter").to_string();
                    let pic = this.adj_previews.get(&idx).cloned();
                    div()
                        .id(id)
                        .w(crate::u(200.))
                        .p(crate::u(10.))
                        .rounded(crate::u(12.))
                        .bg(rgb(theme::surface()))
                        .border_1()
                        .border_color(rgb(theme::line()))
                        .flex()
                        .items_center()
                        .gap(crate::u(10.))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(theme::hover())).border_color(rgb(theme::accent())))
                        .child(
                            div()
                                .flex_none()
                                .w(crate::u(46.))
                                .h(crate::u(66.))
                                .rounded(crate::u(6.))
                                .overflow_hidden()
                                .bg(rgb(theme::bg()))
                                .flex()
                                .items_center()
                                .justify_center()
                                .map(|d| match pic {
                                    Some(p) => d.child(picture_element(&p, f32::from(crate::u(46.)), this.scale)),
                                    None => d.child(div().font_family(crate::fonts::mono()).text_size(crate::u(10.)).text_color(rgb(theme::faint())).child("…")),
                                }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(crate::u(3.))
                                .child(div().font_family(crate::fonts::mono()).text_size(crate::u(10.)).text_color(rgb(theme::faint())).child(caption))
                                .child(div().text_size(crate::u(12.5)).font_weight(gpui::FontWeight::SEMIBOLD).line_clamp(2).text_color(rgb(theme::text())).child(title)),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_chapter(idx, if open_end { usize::MAX } else { 0 }, cx);
                        }))
                };
                let label: SharedString = if self.next_loading {
                    "Loading next chapter…".into()
                } else if next.is_some() {
                    "Load next chapter →".into()
                } else {
                    "You're on the latest chapter".into()
                };
                div()
                    .w_full()
                    .pt_12()
                    .pb(crate::u(120.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(crate::u(14.))
                    .when(prev.is_some() || next.is_some(), |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .justify_center()
                                .gap(crate::u(12.))
                                .when_some(prev, |d, pi| d.child(preview_card("prev-preview", "PREVIOUS CHAPTER", pi, true, self)))
                                .when_some(next, |d, ni| d.child(preview_card("next-preview", "NEXT CHAPTER", ni, false, self))),
                        )
                    })
                    .when_some(self.next_failed.clone(), |d, err| {
                        let skip_to = next.filter(|_| self.next_empty).and_then(|i| self.adjacent(i, true, cx));
                        d.child(div().text_size(crate::u(12.)).text_color(rgb(theme::accent_text())).child(err))
                            .child(
                                div()
                                    .flex()
                                    .gap(crate::u(12.))
                                    .child(pill("retry-next-chapter", "Retry", false).on_click(cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.next_failed = None;
                                        this.next_empty = false;
                                        this.append_next_chapter(cx);
                                        cx.notify();
                                    })))
                                    .when_some(skip_to, |d, target| {
                                        d.child(pill("skip-next-chapter", "Skip chapter →", true).on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.open_chapter(target, 0, cx);
                                        })))
                                    }),
                            )
                    })
                    .child(
                        div()
                            .flex()
                            .justify_center()
                            .gap(crate::u(12.))
                            .when(prev.is_some(), |d| {
                                d.child(pill("prev-chapter", "← Previous chapter", false).on_click(cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.prev_chapter(cx)
                                })))
                            })
                            .when(self.next_failed.is_none(), |d| {
                                d.child(pill("next-chapter", label, next.is_some()).on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    if let Some(ni) = next {
                                        this.next_failed = None;
                                        if this.store.read(cx).prefs().reader_always_transition {
                                            this.open_chapter(ni, 0, cx);
                                        } else {
                                            this.append_next_chapter(cx);
                                        }
                                        cx.notify();
                                    }
                                })))
                            }),
                    )
                    .into_any_element()
            }
            StripEntry::Divider(seg_idx) => {
                let seg = self.segments.get(seg_idx).copied().unwrap_or(Segment { chapter: self.chapter, start: 0, len: 0 });
                let name = self.chapters.get(seg.chapter).and_then(|c| c["name"].as_str()).unwrap_or("Chapter").to_string();
                div()
                    .id(("chapter-divider", seg.chapter))
                    .w_full()
                    .py(crate::u(48.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(crate::u(16.))
                    .child(div().w(px((col * 0.25).min(180.))).h(px(1.)).bg(rgb(theme::line())))
                    .child(
                        div()
                            .text_size(crate::u(14.))
                            .text_color(rgb(theme::muted()))
                            .font_family(crate::fonts::mono())
                            .child(name),
                    )
                    .child(div().w(px((col * 0.25).min(180.))).h(px(1.)).bg(rgb(theme::line())))
                    .into_any_element()
            }
            StripEntry::Page(page_ix) => {
                let ratio = self.ratio(page_ix);
                self.track.laid.insert(page_ix, ratio);
                let seg = self.segment(page_ix);
                let body = match self.peek_page(&self.key(page_ix), cx) {
                    Some(picture) => picture_element(&picture, col, self.scale).into_any_element(),
                    None => {
                        let local_page = page_ix.saturating_sub(seg.start);
                        let failed = self.failed.contains(&page_ix);
                        let slot = self.inflight.contains(&page_ix).then(|| self.loading.get(&page_ix).cloned()).flatten();
                        let tall = col * ratio;
                        // Tall strips repeat the spinner/retry so feedback stays visible anywhere inside the placeholder.
                        let notes = if ratio > 3. { (tall / f32::from(self.viewport.height).max(1.)).ceil().clamp(1., 12.) as usize } else { 1 };
                        let note = |n: usize| {
                            let anim_id = page_ix.wrapping_mul(16).wrapping_add(n);
                            div()
                                .id(("page-note", anim_id))
                                .flex_1()
                                .flex()
                                .flex_col()
                                .gap(crate::u(12.))
                                .items_center()
                                .justify_center()
                                .child(if failed {
                                    div().child(format!("Couldn't load page {}", local_page + 1)).into_any_element()
                                } else {
                                    spinner_at(anim_id, local_page, slot.clone())
                                })
                                .when(failed, |d| {
                                    let retry_id = SharedString::from(format!("retry-{page_ix}-{n}"));
                                    d.child(
                                        div()
                                            .id(retry_id)
                                            .h(crate::u(crate::ui::PILL_H))
                                            .px(crate::u(20.))
                                            .rounded(crate::u(crate::ui::PILL_H / 2.))
                                            .border_1()
                                            .border_color(rgb(theme::line()))
                                            .text_color(rgb(theme::text()))
                                            .flex()
                                            .items_center()
                                            .cursor_pointer()
                                            .hover(|s| s.bg(rgb(theme::hover())))
                                            .child("Retry")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.retry_page(page_ix, cx)
                                            })),
                                    )
                                })
                        };
                        div()
                            .id(("page-wait", page_ix))
                            .w(px(col))
                            .h(px(tall))
                            .flex()
                            .flex_col()
                            .text_color(rgb(theme::muted()))
                            .children((0..notes).map(note))
                            .into_any_element()
                    }
                };
                let gap = if page_ix + 1 < seg.start + seg.len { self.page_gap as f32 * self.zoom } else { 0. };
                div()
                    .w_full()
                    .when(gap > 0., |d| d.pb(px(gap)))
                    .flex()
                    .justify_center()
                    .child(div().relative().flex_none().left(px(self.pan.x)).child(body))
                    .into_any_element()
            }
        }
    }

}

/// Renders tiles with `ObjectFit::Fill`, device-pixel snapped edges, and 1px opaque gutter overlap
/// so bilinear scaling and sub-pixel rounding never leave hairline seams between tiles.
pub(super) fn picture_element(picture: &Picture, width: f32, dev_scale: f32) -> impl IntoElement {
    let ds = dev_scale.max(1.);
    let snap = |v: f32| (v * ds).round() / ds;
    div().flex().flex_col().children(picture.bands.iter().map(|band| {
        let bw = band.width.max(1) as f32;
        let bh = band.height.max(1) as f32;
        let draw_w = snap(width).max(1. / ds);
        let draw_h = snap(width * bh / bw).max(1. / ds);
        let sx = draw_w / bw;
        let sy = draw_h / bh;
        div().relative().flex_none().w(px(draw_w)).h(px(draw_h)).children(band.tiles.iter().enumerate().map(|(i, tile)| {
            let rect = band.rects.get(i).copied().unwrap_or_else(|| {
                let s = tile.size(0);
                images::TileRect { x: 0, y: 0, w: s.width.0.max(0) as u32, h: s.height.0.max(0) as u32, tex_w: s.width.0.max(0) as u32, tex_h: s.height.0.max(0) as u32 }
            });
            let (x0, y0, tw, th) = snap_tile_bounds(rect, sx, sy, ds);
            img(tile.clone())
                .object_fit(ObjectFit::Fill)
                .absolute()
                .left(px(x0))
                .top(px(y0))
                .w(px(tw))
                .h(px(th))
        }))
    }))
}


impl Render for Reader {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let new_vp = crate::titlebar::viewport(window);
        let new_scale = window.scale_factor();
        let dpi_changed = (new_scale - self.scale).abs() > 0.01;
        self.viewport = new_vp;
        self.scale = new_scale;
        if self.menu != Some(Menu::Layout) {
            self.layout_bounds.set(None);
        }
        if !self.ocr_open {
            self.ocr_bounds.set(None);
        }
        if !self.chrome {
            self.bar_bounds.set(None);
            self.scrubber_bounds.set(None);
        }
        let len = self.pages.len();

        if dpi_changed {
            self.decoded_for = new_vp;
            self.refit = false;
            cx.spawn(async move |this, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.trigger_refit(None, cx);
                });
            })
            .detach();
        }

        if self.glide != 0. {
            let now = Instant::now();
            let step = glide_step(self.glide, now.duration_since(self.glide_at).as_secs_f32());
            self.glide_at = now;
            self.strip.scroll_by(px(step));
            self.glide -= step;
            if self.glide.abs() < 0.5 {
                self.glide = 0.;
            } else {
                window.request_animation_frame();
            }
        }
        let footer_ix = strip_len(&self.segments).saturating_sub(1);
        let at_end = self.mode == Mode::Vertical
            && len > 0
            && self.strip.bounds_for_item(footer_ix).is_some_and(|b| b.bottom() <= self.strip.viewport_bounds().bottom() + px(1.));
        if self.auto_scrolling && self.mode == Mode::Vertical && len > 0 {
            let paused = self.menu.is_some() || self.scrubbing || self.chrome_hover || self.ocr_open;
            if paused {
                self.auto_scroll_at = Instant::now();
            } else {
                let last_chapter = self.segments.last().map_or(self.chapter, |s| s.chapter);
                let stop_here = at_end
                    && !self.next_loading
                    && (self.next_failed.is_some()
                        || self.store.read(cx).prefs().reader_always_transition
                        || self.adjacent(last_chapter, true, cx).is_none());
                if stop_here {
                    self.auto_scrolling = false;
                    self.auto_scroll_acc = 0.;
                } else {
                    let now = Instant::now();
                    let dt = now.duration_since(self.auto_scroll_at).as_secs_f32().min(0.05);
                    self.auto_scroll_at = now;
                    let speed = resolved_scroll_speed(self.store.read(cx).prefs().auto_scroll_speed);
                    self.auto_scroll_acc += speed * dt;
                    if self.auto_scroll_acc >= 0.5 {
                        let delta = self.auto_scroll_acc;
                        self.auto_scroll_acc = 0.;
                        self.strip.scroll_by(px(delta));
                    }
                    window.request_animation_frame();
                }
            }
        }
        if self.bg_mode == "auto" && self.auto_bg_page != self.page && len > 0
            && let Some(pic) = self.peek_page(&self.key(self.page), cx)
            && let Some(first) = pic.first()
        {
            self.auto_bg = theme::edge_color(first);
            self.auto_bg_page = self.page;
        }

        // Pages decode to fit the window; defer refits out of `render()` (immediately on fullscreen change, debounced on resize).
        if !dpi_changed && self.viewport != self.decoded_for {
            if self.refit {
                self.refit = false;
                self.decoded_for = self.viewport;
                cx.spawn(async move |this, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.trigger_refit(None, cx);
                    });
                })
                .detach();
            } else {
                self.resize_gen += 1;
                let rgen = self.resize_gen;
                let target_vp = self.viewport;
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(Duration::from_millis(180)).await;
                    let _ = this.update(cx, |this, cx| {
                        if this.resize_gen == rgen && this.viewport == target_vp && this.viewport != this.decoded_for {
                            this.decoded_for = this.viewport;
                            let dbl_now = this.effective_dbl();
                            if dbl_now != this.last_effective_dbl {
                                this.split_step = false;
                            }
                            this.trigger_refit(None, cx);
                        }
                    });
                })
                .detach();
            }
        }

        // A newly turned page starts at its top, center, or fit position depending on zoom_start.
        if !self.panel_mode && self.shown != (self.chapter, self.page) {
            self.shown = (self.chapter, self.page);
            let zs = self.store.read(cx).prefs().reader_zoom_start.clone();
            self.pan.y = zoom_start_pan_y(&zs, self.zoom);
        }
        if self.mode == Mode::Vertical {
            self.pan.x = clamp_pan(self.pan.x, self.column_width() * self.zoom, f32::from(self.viewport.width));
        }

        // In vertical mode the reading position is the page at the top.
        if self.mode == Mode::Vertical && len > 0 {
            self.track_strip();
            let viewport_bottom = self.strip.viewport_bounds().bottom() + px(1.);
            let top = if at_end { len - 1 } else { strip_to_page_ix(&self.segments, self.strip.logical_scroll_top().item_ix).min(len - 1) };
            let mut last_on_screen = top;
            for seg in &self.segments {
                if seg.len == 0 {
                    continue;
                }
                let last_ix = seg.start + seg.len - 1;
                if self.strip.bounds_for_item(self.strip_pos(last_ix)).is_some_and(|b| b.bottom() <= viewport_bottom)
                    && self.cache.read(cx).contains(&self.key(last_ix))
                {
                    last_on_screen = last_on_screen.max(last_ix);
                }
            }
            if top + 3 >= len && !self.store.read(cx).prefs().reader_always_transition {
                self.append_next_chapter(cx);
            }
            if top != self.page {
                self.page = top;
                let seg = self.segment(top);
                if seg.chapter != self.chapter {
                    self.reset_ocr(cx);
                    self.chapter = seg.chapter;
                    let dropped = self.evict_old_segments(Some(window), cx);
                    last_on_screen = last_on_screen.saturating_sub(dropped);
                    self.download_ahead(cx);
                }
                self.sync(Some(window), cx);
            }
            let clamped_last = last_on_screen.min(self.pages.len().saturating_sub(1));
            self.mark_finished(clamped_last, cx);
        }

        let body: AnyElement = match self.mode {
            Mode::Paged => {
                let first = if len == 0 { None } else { self.peek_page(&self.key(self.page), cx) };
                let second = if first.is_some() && self.showing_pair(cx) {
                    self.peek_page(&self.key(self.page + 1), cx)
                } else {
                    None
                };
                match (first, second) {
                    (Some(a), Some(b)) => {
                        let (invert_double, center_margin) = {
                            let p = self.store.read(cx).prefs();
                            (p.reader_invert_double, p.reader_center_margin)
                        };
                        let swap = self.rtl ^ invert_double;
                        let (left_pic, right_pic) = if swap { (b, a) } else { (a, b) };
                        let base_gap = if center_margin > 0 { center_margin as f32 } else { self.page_gap as f32 };
                        let (lw, rw, h) = fit_pair(picture_size(&left_pic), picture_size(&right_pic), base_gap, self.viewport);
                        let (lw, rw, h, gap) = (lw * self.zoom, rw * self.zoom, h * self.zoom, base_gap * self.zoom);
                        self.pan.x = clamp_pan(self.pan.x, lw + rw + gap, f32::from(self.viewport.width));
                        self.pan.y = clamp_pan(self.pan.y, h, f32::from(self.viewport.height));
                        div()
                            .size_full()
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .relative()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .when(gap > 0., |d| d.gap(px(gap)))
                                    .left(px(self.pan.x))
                                    .top(px(self.pan.y))
                                    .child(picture_element(&left_pic, lw, self.scale))
                                    .child(picture_element(&right_pic, rw, self.scale)),
                            )
                            .into_any_element()
                    }
                    (Some(picture), None) => {
                        let (w, h) = picture_size(&picture);
                        let width = fit_with_scale((w, h), self.viewport, &self.scale_mode) * self.zoom;
                        self.pan.x = clamp_pan(self.pan.x, width, f32::from(self.viewport.width));
                        self.pan.y = clamp_pan(self.pan.y, width * h as f32 / w.max(1) as f32, f32::from(self.viewport.height));
                        div()
                            .size_full()
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(div().relative().flex_none().left(px(self.pan.x)).top(px(self.pan.y)).child(picture_element(&picture, width, self.scale)))
                            .into_any_element()
                    }
                    _ => {
                        let page = self.page;
                        let failed = self.failed.contains(&page);
                        let slot = self.inflight.contains(&page).then(|| self.loading.get(&page).cloned()).flatten();
                        div()
                            .size_full()
                            .flex()
                            .flex_col()
                            .gap(crate::u(16.))
                            .items_center()
                            .justify_center()
                            .text_color(rgb(theme::muted()))
                            .child(if len > 0 && !failed { spinner(page, slot) } else { div().child(self.status.clone()).into_any_element() })
                            .when(len > 0 && failed, |d| {
                                d.child(pill("retry", "Retry", false).on_click(cx.listener(move |this, _, _, cx| this.retry_page(page, cx))))
                            })
                            .into_any_element()
                    }
                }
            }
            Mode::Vertical if len == 0 => div()
                .size_full()
                .flex()
                .flex_col()
                .gap(crate::u(14.))
                .items_center()
                .justify_center()
                .text_color(rgb(theme::muted()))
                .child(if self.status.starts_with("Loading") { spinner(0, None) } else { div().child(self.status.clone()).into_any_element() })
                .when(!self.status.starts_with("Loading") && !self.chapters.is_empty(), |d| {
                    let ch = self.chapter;
                    d.child(pill("retry-ch", "Retry", false).on_click(cx.listener(move |this, _, _, cx| this.open_chapter(ch, 0, cx))))
                })
                .into_any_element(),
            Mode::Vertical => {
                let this = cx.entity();
                div()
                    .id("strip")
                    .size_full()
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.should_suppress_click() {
                            return;
                        }
                        this.toggle_chrome(cx)
                    }))
                    .child(list(self.strip.clone(), move |ix, _window, cx| this.update(cx, |this, cx| this.strip_item(ix, cx))).size_full())
                    .into_any_element()
            }
        };

        let chapter: SharedString = self.chapters.get(self.chapter).and_then(|c| c["name"].as_str()).unwrap_or("Chapter").to_string().into();
        let last_shown = self.last_visible(cx);
        let seg = self.segment(self.page);
        let local_page = self.page.saturating_sub(seg.start);
        let last_local = last_shown.saturating_sub(seg.start).min(seg.len.saturating_sub(1));
        let position = if seg.len == 0 {
            String::new()
        } else if last_local > local_page {
            format!("{}–{} / {}", local_page + 1, last_local + 1, seg.len)
        } else {
            format!("{} / {}", local_page + 1, seg.len)
        };
        let entity = cx.entity().downgrade();
        let wheel = canvas(|_, _, _| (), move |bounds, _, window, _| {
            let e = entity.clone();
            window.on_mouse_event(move |ev: &ScrollEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture
                    && bounds.contains(&ev.position)
                    && e.read_with(cx, |r, _| {
                        r.menu != Some(Menu::Chapters)
                            && r.layout_bounds.get().is_none_or(|b| !b.contains(&ev.position))
                            && r.ocr_bounds.get().is_none_or(|b| !b.contains(&ev.position))
                    })
                    .unwrap_or(false)
                {
                    let _ = e.update(cx, |r, cx| r.on_wheel(ev, cx));
                }
            });
            let e = entity.clone();
            window.on_mouse_event(move |ev: &MouseDownEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture
                    && ev.button == MouseButton::Left
                    && ev.click_count == 1
                    && bounds.contains(&ev.position)
                {
                    let _ = e.update(cx, |r, cx| {
                        if r.ocr_selecting && !r.point_in_chrome(ev.position) {
                            r.ocr_drag = Some((ev.position, ev.position));
                            cx.notify();
                            return;
                        }
                        let (cw, ch) = r.current_page_bounds(cx);
                        let (vw, vh) = (f32::from(r.viewport.width), f32::from(r.viewport.height));
                        let overflows = cw > vw + 1. || (r.mode == Mode::Paged && ch > vh + 1.);
                        let can_pan = !r.scrubbing
                            && !r.chrome_hover
                            && r.menu.is_none()
                            && !r.ocr_open
                            && overflows
                            && !r.point_in_chrome(ev.position);
                        if can_pan {
                            r.drag_pan = Some((ev.position, r.pan, false));
                        }
                    });
                }
            });
            let e = entity.clone();
            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture {
                    let _ = e.update(cx, |r, cx| {
                        if let Some((start_pos, _)) = r.ocr_drag {
                            if ev.pressed_button != Some(MouseButton::Left) {
                                r.ocr_drag = None;
                                r.ocr_selecting = false;
                            } else {
                                r.ocr_drag = Some((start_pos, ev.position));
                            }
                            cx.notify();
                            return;
                        }
                        let Some((start_pos, start_pan, moved)) = r.drag_pan else { return };
                        if ev.pressed_button != Some(MouseButton::Left) {
                            r.drag_pan = None;
                            return;
                        }
                        let dx = f32::from(ev.position.x - start_pos.x);
                        let dy = f32::from(ev.position.y - start_pos.y);
                        let past = moved || dx.hypot(dy) > 5.0;
                        if past {
                            let (cw, ch) = r.current_page_bounds(cx);
                            let (vw, vh) = (f32::from(r.viewport.width), f32::from(r.viewport.height));
                            r.pan.x = clamp_pan(start_pan.x + dx, cw, vw);
                            if r.mode == Mode::Paged {
                                r.pan.y = clamp_pan(start_pan.y + dy, ch, vh);
                                r.drag_pan = Some((start_pos, start_pan, true));
                            } else {
                                r.auto_scrolling = false;
                                r.strip.scroll_by(px(-dy));
                                r.drag_pan = Some((point(start_pos.x, ev.position.y), start_pan, true));
                            }
                            cx.notify();
                        }
                    });
                }
            });
            window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture && ev.button == MouseButton::Left {
                    let _ = entity.update(cx, |r, cx| {
                        if let Some((p0, _)) = r.ocr_drag.take() {
                            let page_rect = r.ocr_page_rect(cx);
                            r.ocr_selecting = false;
                            r.suppress_click_at = Some(Instant::now());
                            if let Some(norm) = ocr_screen_rect_to_norm(p0, ev.position, page_rect) {
                                r.ocr_crop = Some(norm);
                                r.run_ocr(cx);
                            } else {
                                cx.notify();
                            }
                            return;
                        }
                        if let Some((_, _, moved)) = r.drag_pan.take()
                            && moved
                        {
                            r.suppress_click_at = (!r.point_in_chrome(ev.position)).then(Instant::now);
                        }
                    });
                }
            });
        })
        .absolute()
        .top_0()
        .left_0()
        .size_full();

        let reader_bg = bg_from_pref(&self.bg_mode, self.auto_bg);
        let reader_fg = theme::on(reader_bg);
        let prefs = self.store.read(cx).prefs();
        let dim_alpha = match prefs.reader_brightness {
            85 => 0x26u8,
            70 => 0x4Du8,
            55 => 0x73u8,
            _ => 0,
        };
        let warm_tint = prefs.reader_tint == "warm";
        let warm_alpha = if self.warm_strength == 0 { 28u32 } else { self.warm_strength }.clamp(10, 80);
        let (show_hud, show_tap_zones, tap_zones, v_tap_zones, tap_invert, tap_smaller, always_transition) = {
            let p = self.store.read(cx).prefs();
            (
                p.reader_hud,
                p.reader_show_tap_zones,
                p.reader_tap_zones.clone(),
                p.reader_vertical_tap_zones.clone(),
                p.reader_tap_invert,
                p.reader_tap_smaller,
                p.reader_always_transition,
            )
        };
        let active_preset = if self.mode == Mode::Paged { tap_zones.as_str() } else { v_tap_zones.as_str() };
        let active_zones = tap_zone_rects(self.mode, active_preset, tap_invert, tap_smaller, self.rtl);
        self.store_smart_scale = self.store.read(cx).prefs().reader_smart_scale;
        let bookmarked = self.current_bookmarked(cx);

        let mut root = div()
            .id("reader")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                crate::note_activity();
                if ev.click_count == 2 && !this.ocr_selecting && !this.chrome_hover && !this.point_in_chrome(ev.position) && this.menu.is_none() {
                    this.drag_pan = None;
                    this.suppress_click_at = Some(Instant::now());
                    this.toggle_double_tap_zoom(ev.position, cx);
                    cx.stop_propagation();
                }
            }))
            // The app's zoom shortcuts stop here while reading, so only the page changes size
            .on_action(cx.listener(|this, _: &crate::ZoomIn, _, cx| this.set_zoom(this.zoom + ZOOM_STEP, cx)))
            .on_action(cx.listener(|this, _: &crate::ZoomOut, _, cx| this.set_zoom(this.zoom - ZOOM_STEP, cx)))
            .on_action(cx.listener(|this, _: &crate::ZoomReset, _, cx| this.reset_zoom(cx)))
            .on_pinch(cx.listener(|this, ev: &gpui::PinchEvent, _, cx| this.set_zoom_at(this.zoom * (1. + ev.delta), Some(ev.position), cx)))
            .size_full()
            .relative()
            .bg(rgb(reader_bg))
            .text_color(rgb(reader_fg))
            .child(body)
            .when(warm_tint, |d| d.child(div().absolute().inset_0().bg(gpui::rgba(0xE8A85000 | warm_alpha))))
            .when(dim_alpha > 0, |d| d.child(div().absolute().inset_0().bg(theme::with_alpha(0x000000, dim_alpha))))
            .when(show_tap_zones && active_preset != "none" && !active_preset.is_empty() || (self.mode == Mode::Paged && show_tap_zones && active_preset != "none"), |d| {
                d.child(
                    div().absolute().inset_0().children(active_zones.iter().map(|z| {
                        let (lbl, col) = match z.action {
                            TapAction::Prev => ("Prev", 0x3366FFu32),
                            TapAction::Menu => ("Menu", 0xFF8800u32),
                            TapAction::Next => ("Next", 0x00AA66u32),
                        };
                        div()
                            .absolute()
                            .left(relative(z.x))
                            .top(relative(z.y))
                            .w(relative(z.w))
                            .h(relative(z.h))
                            .border_1()
                            .border_color(theme::with_alpha(col, 0x55))
                            .bg(theme::with_alpha(col, 0x10))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(crate::u(14.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme::with_alpha(0xFFFFFF, 0x99))
                            .child(lbl)
                    })),
                )
            })
            .child(wheel);
        if self.mode == Mode::Paged || !v_tap_zones.is_empty() {
            for (zi, z) in active_zones.iter().copied().enumerate() {
                let action = z.action;
                root = root.child(
                    div()
                        .id(("tap-zone", zi))
                        .absolute()
                        .left(relative(z.x))
                        .top(relative(z.y))
                        .w(relative(z.w))
                        .h(relative(z.h))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if this.ocr_selecting || this.should_suppress_click() {
                                return;
                            }
                            match (this.mode, action) {
                                (_, TapAction::Menu) => this.toggle_chrome(cx),
                                (Mode::Paged, TapAction::Prev) => this.go(-1, window, cx),
                                (Mode::Paged, TapAction::Next) => this.go(1, window, cx),
                                (Mode::Vertical, TapAction::Prev) => this.glide_by(-f32::from(this.viewport.height) * 0.85, cx),
                                (Mode::Vertical, TapAction::Next) => this.glide_by(f32::from(this.viewport.height) * 0.85, cx),
                            }
                        })),
                );
            }
        }
        // In paged mode, show a subtle transition pill with adjacent chapter preview at chapter boundaries.
        let at_start = self.mode == Mode::Paged && len > 0 && self.page == 0;
        let at_end = self.mode == Mode::Paged && len > 0 && last_shown + 1 >= len;
        if always_transition && (at_start || at_end) && !self.scrubbing && self.menu.is_none() {
            let target = if at_end { self.adjacent(self.chapter, true, cx) } else { self.adjacent(self.chapter, false, cx) };
            if let Some(ti) = target {
                self.request_adj_preview(ti, at_start, cx);
                let title = self.chapters.get(ti).and_then(|c| c["name"].as_str()).unwrap_or("Chapter").to_string();
                let pic = self.adj_previews.get(&ti).cloned();
                let caption = if at_end { "NEXT CHAPTER" } else { "PREVIOUS CHAPTER" };
                root = root.child(
                    div()
                        .id("paged-transition")
                        .absolute()
                        .right(crate::u(24.))
                        .bottom(crate::u(if self.chrome { 132. } else { 24. }))
                        .p(crate::u(8.))
                        .rounded(crate::u(12.))
                        .bg(theme::with_alpha(theme::surface(), 0xE6))
                        .border_1()
                        .border_color(rgb(theme::line()))
                        .flex()
                        .items_center()
                        .gap(crate::u(10.))
                        .cursor_pointer()
                        .hover(|s| s.border_color(rgb(theme::accent())))
                        .child(
                            div()
                                .flex_none()
                                .w(crate::u(34.))
                                .h(crate::u(50.))
                                .rounded(crate::u(5.))
                                .overflow_hidden()
                                .bg(rgb(theme::bg()))
                                .flex()
                                .items_center()
                                .justify_center()
                                .map(|d| match pic {
                                    Some(p) => d.child(picture_element(&p, f32::from(crate::u(34.)), self.scale)),
                                    None => d.child(div().font_family(crate::fonts::mono()).text_size(crate::u(9.)).text_color(rgb(theme::faint())).child("…")),
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(crate::u(2.))
                                .max_w(crate::u(180.))
                                .child(div().font_family(crate::fonts::mono()).text_size(crate::u(9.5)).text_color(rgb(theme::faint())).child(caption))
                                .child(div().text_size(crate::u(12.)).font_weight(gpui::FontWeight::SEMIBOLD).truncate().text_color(rgb(theme::text())).child(title)),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_chapter(ti, if at_start { usize::MAX } else { 0 }, cx);
                        })),
                );
            }
        }
        if self.store.read(cx).prefs().incognito {
            root = root.child(
                div()
                    .absolute()
                    .top(crate::u(18.))
                    .right(crate::u(24.))
                    .flex()
                    .items_center()
                    .gap(crate::u(7.))
                    .px(crate::u(10.))
                    .py(crate::u(5.))
                    .rounded(crate::u(7.))
                    .bg(rgb(theme::wash()))
                    .text_size(crate::u(12.))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(rgb(theme::text()))
                    .child(crate::sidebar::spy(true, 1., rgb(theme::accent_text()), 16.))
                    .child("Incognito"),
            );
        }
        if !self.chrome && !self.scrubbing && self.menu.is_none() {
            if show_hud && seg.len > 0 {
                let frac = ((last_local + 1) as f32 / seg.len as f32).clamp(0., 1.);
                let pct = (frac * 100.).round() as usize;
                let time_fmt = self.store.read(cx).prefs().time_format.clone();
                let clock = crate::manga::format_clock(now_ms(), if time_fmt.is_empty() { "24h" } else { &time_fmt });
                self.last_clock = clock.clone();
                let panel_note = if self.panel_mode {
                    self.panel_boxes
                        .get(&self.page)
                        .filter(|b| b.len() > 1)
                        .map(|b| format!(" · PANEL {}/{}", self.panel_idx.min(b.len() - 1) + 1, b.len()))
                        .unwrap_or_else(|| " · PANEL".into())
                } else {
                    String::new()
                };
                root = root
                    .child(
                        div()
                            .absolute()
                            .bottom_0()
                            .left_0()
                            .right_0()
                            .h(px(3.))
                            .bg(theme::with_alpha(theme::bg(), 0x80))
                            .child(div().h_full().w(gpui::relative(frac)).bg(rgb(theme::accent()))),
                    )
                    .child(
                        div()
                            .absolute()
                            .bottom(crate::u(14.))
                            .left(crate::u(18.))
                            .px(crate::u(10.))
                            .py(crate::u(4.))
                            .rounded(crate::u(12.))
                            .bg(theme::with_alpha(theme::surface(), 0xB8))
                            .border_1()
                            .border_color(theme::with_alpha(theme::line(), 0xA0))
                            .font_family(crate::fonts::mono())
                            .text_size(crate::u(11.))
                            .text_color(rgb(theme::text()))
                            .child(format!("{chapter} · {position} · {pct}%{panel_note} · {clock}")),
                    );
            }
            return root;
        }
        let paged = self.mode == Mode::Paged;
        let slider = match self.menu {
            None => true,
            Some(Menu::Chapters) => false,
            Some(Menu::Layout) => !paged,
            Some(Menu::Keys) => paged,
        };
        let show_scrubber = len > 1 || (self.mode == Mode::Vertical && len == 1 && self.ratio(0) * self.column_width() * self.zoom > f32::from(self.viewport.height) * 1.05);
        let root = root.when(show_scrubber && slider, |r| r.child(self.scrubber(cx)));
        let root = match self.menu {
            Some(Menu::Chapters) => root.child(self.chapter_list(cx)),
            Some(Menu::Layout) => root.child(self.layout_panel(cx)),
            Some(Menu::Keys) => root.child(self.keys_panel()),
            None => root,
        };
        let (has_prev, has_next) = (self.adjacent(self.chapter, false, cx).is_some(), self.adjacent(self.chapter, true, cx).is_some());
        let hover = |this: &mut Self, hovered: &bool, _: &mut Window, cx: &mut Context<Self>| {
            this.chrome_hover = *hovered;
            if *hovered {
                this.extend_chrome(cx);
            } else {
                this.auto_scroll_at = Instant::now();
            }
        };
        let button = |id: &'static str, on: bool| choice(id, on).h(crate::u(36.)).px(crate::u(12.));
        let divider = || div().w(px(1.)).h(crate::u(20.)).mx(crate::u(3.)).bg(rgb(theme::line()));
        let keys_fit = window.viewport_size().width - px(self.bar_right.get()) >= crate::u(28. + 38. + 12.);
        let scrolling = self.auto_scrolling;
        root.children(self.notice.clone().map(|n| {
            div()
                .absolute()
                .bottom(crate::u(28.))
                .left(crate::u(28.))
                .max_w(crate::u(320.))
                .px_2()
                .py_1()
                .rounded(crate::u(4.))
                .bg(rgb(theme::surface()))
                .text_size(crate::u(12.))
                .text_color(rgb(theme::accent_text()))
                .child(n)
        }))
            .when(keys_fit, |d| {
                d.child(
                    choice("keys", self.menu == Some(Menu::Keys))
                        .on_hover(cx.listener(hover))
                        .absolute()
                        .right(crate::u(28.))
                        .bottom(crate::u(28.))
                        .size(crate::u(38.))
                        .justify_center()
                        .border_1()
                        .border_color(rgb(theme::line()))
                        .when(self.menu != Some(Menu::Keys), |d| d.bg(rgb(theme::surface())))
                        .child("?")
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_menu(Menu::Keys, cx)
                        })),
                )
            })
            .child(
                div().absolute().bottom(crate::u(24.)).left_0().right_0().flex().justify_center().child(
                    div()
                        .id("bar")
                        .relative()
                        .child({
                            let bar_right = self.bar_right.clone();
                            let bar_bounds = self.bar_bounds.clone();
                            canvas(
                                move |b, window, _| {
                                    bar_bounds.set(Some(b));
                                    let right = f32::from(b.origin.x + b.size.width);
                                    if bar_right.replace(right) != right {
                                        window.on_next_frame(|window, _| window.refresh());
                                    }
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full()
                        })
                        .on_hover(cx.listener(hover))
                        .flex()
                        .items_center()
                        .gap_1()
                        .p_1()
                        .rounded(crate::u(24.))
                        .bg(rgb(theme::surface()))
                        .border_1()
                        .border_color(rgb(theme::line()))
                        .child(button("prev-ch", false).text_color(rgb(theme::text())).child("‹").when(!has_prev, |d| d.opacity(0.35)).on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.prev_chapter(cx)
                        })))
                        .child({
                            let on = self.menu == Some(Menu::Chapters);
                            button("chapters", on)
                                .gap(crate::u(8.))
                                .when(!on, |d| d.text_color(rgb(theme::text())).font_weight(gpui::FontWeight::MEDIUM))
                                .child(div().max_w(crate::u(180.)).truncate().child(chapter))
                                .child(
                                    gpui::svg()
                                        .path("icons/chevron.svg")
                                        .flex_none()
                                        .size(crate::u(12.))
                                        .text_color(rgb(if on { theme::bg() } else { theme::text() }))
                                        .with_transformation(gpui::Transformation::rotate(gpui::radians(std::f32::consts::PI))),
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_menu(Menu::Chapters, cx)
                                }))
                        })
                        .child(button("next-ch", false).text_color(rgb(theme::text())).child("›").when(!has_next, |d| d.opacity(0.35)).on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            if this.chapter > 0 {
                                this.next_chapter(cx)
                            }
                        })))
                        .when(!self.store.read(cx).prefs().reader_hidden_buttons.iter().any(|b| b == "bookmark"), |d| {
                            d.child(
                                button("bookmark-ch", false)
                                    .px(crate::u(10.))
                                    .child(gpui::svg().path("icons/bookmark.svg").flex_none().size(crate::u(14.)).text_color(rgb(if bookmarked { theme::accent() } else { theme::muted() })))
                                    .tooltip(move |_, cx| cx.new(|_| crate::Tip(if bookmarked { "Remove bookmark (M)" } else { "Bookmark chapter (M)" }.into())).into())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.toggle_bookmark_chapter(cx)
                                    })),
                            )
                        })
                        .when(!paged && !self.store.read(cx).prefs().reader_hidden_buttons.iter().any(|b| b == "auto_scroll"), |d| {
                            d.child(
                                button("auto-scroll", scrolling)
                                    .child(if scrolling { "Pause" } else { "Auto" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.toggle_auto_scroll(cx)
                                    })),
                            )
                        })
                        .when(!self.store.read(cx).prefs().reader_hidden_buttons.iter().any(|b| b == "zoom"), |d| {
                            let (zoom_locked, min_z, max_z) = self.zoom_bounds(cx);
                            d.child(divider())
                                .child(button("zoom-out", false).child("−").when(zoom_locked || self.zoom <= min_z, |d| d.opacity(0.3)).on_click(cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.set_zoom(this.zoom - ZOOM_STEP, cx)
                                })))
                                .child(button("zoom-reset", false).min_w(crate::u(56.)).justify_center().when(zoom_locked, |d| d.opacity(0.3)).child(format!("{:.0}%", self.zoom * 100.)).on_click(cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.reset_zoom(cx)
                                })))
                                .child(button("zoom-in", false).child("+").when(zoom_locked || self.zoom >= max_z, |d| d.opacity(0.3)).on_click(cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.set_zoom(this.zoom + ZOOM_STEP, cx)
                                })))
                        })
                        .child(divider())
                        .child(
                            div()
                                .min_w(crate::u(70.))
                                .px(crate::u(8.))
                                .flex()
                                .justify_center()
                                .whitespace_nowrap()
                                .font_family(crate::fonts::mono())
                                .text_size(crate::u(12.))
                                .text_color(rgb(theme::text()))
                                .child(position),
                        )
                        .child(divider())
                        .child({
                            let on = self.menu == Some(Menu::Layout);
                            button("layout", on)
                                .gap(crate::u(8.))
                                .child(gpui::svg().path("icons/layout.svg").flex_none().size(crate::u(16.)).text_color(rgb(if on { theme::bg() } else { theme::body() })))
                                .child("Layout")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_menu(Menu::Layout, cx)
                                }))
                        })
                        .when(!self.store.read(cx).prefs().reader_hidden_buttons.iter().any(|b| b == "ocr"), |d| {
                            d.child(divider()).child(button("ocr-btn", self.ocr_open).child("OCR").on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                if this.ocr_open {
                                    this.close_ocr_drawer(cx);
                                } else {
                                    this.run_ocr(cx);
                                }
                            })))
                        })
                        .child(divider())
                        .child(button("close", false).child("Close").on_click(cx.listener(|_, _, _, cx| cx.emit(ReaderEvent::Close)))),
                ),
            )
            .when_some(self.ocr_drag, |r, (p0, p1)| {
                let left = p0.x.min(p1.x);
                let top = p0.y.min(p1.y);
                let w = (p1.x - p0.x).abs().max(px(1.));
                let h = (p1.y - p0.y).abs().max(px(1.));
                r.child(
                    div()
                        .absolute()
                        .left(left)
                        .top(top)
                        .w(w)
                        .h(h)
                        .border_2()
                        .border_color(rgb(theme::accent()))
                        .bg(theme::with_alpha(theme::accent(), 0x26)),
                )
            })
            .when(self.ocr_open, |r| {
                let text = self.ocr_text.clone();
                let copy_text = text.clone();
                let jisho = crate::ocr::jisho_url(&text);
                let naver = crate::ocr::naver_url(&text);
                let mdbg = crate::ocr::mdbg_url(&text);
                let anki_label = match self.ocr_anki {
                    Some(v) => format!("AnkiConnect v{v} online"),
                    None => "Yomitan / AnkiConnect offline".into(),
                };
                let lang_badge = if self.ocr_used_lang.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", self.ocr_used_lang)
                };
                let can_region = self.mode == Mode::Paged
                    && !self.showing_pair_ro(cx)
                    && !self.crop_borders
                    && !self.split_wide
                    && !self.rotate_wide;
                let region_hint = if self.mode != Mode::Paged {
                    "Switch to Paged mode (V) to crop a region."
                } else {
                    "Region crop requires a single uncropped/unrotated page."
                };
                let has_crop = self.ocr_crop.is_some();
                let ocr_bounds = self.ocr_bounds.clone();
                r.child(
                    div()
                        .id("ocr-panel")
                        .occlude()
                        .child(
                            canvas(
                                move |b, _, _| {
                                    ocr_bounds.set(Some(b));
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full(),
                        )
                        .absolute()
                        .top(crate::u(20.))
                        .left(crate::u(20.))
                        .w(crate::u(390.))
                        .max_h(self.viewport.height * 0.65)
                        .p(crate::u(14.))
                        .rounded(crate::u(12.))
                        .bg(theme::with_alpha(theme::surface(), 0xF2))
                        .border_1()
                        .border_color(rgb(theme::line()))
                        .shadow_lg()
                        .flex()
                        .flex_col()
                        .gap(crate::u(10.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(crate::u(8.))
                                .child(
                                    div()
                                        .font_family(crate::fonts::mono())
                                        .text_size(crate::u(11.))
                                        .text_color(rgb(theme::faint()))
                                        .child(format!("OCR & DICTIONARY LOOKUP{lang_badge}")),
                                )
                                .child(
                                    div()
                                        .id("ocr-close")
                                        .cursor_pointer()
                                        .text_color(rgb(theme::muted()))
                                        .hover(|s| s.text_color(rgb(theme::text())))
                                        .child("×")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.close_ocr_drawer(cx);
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(crate::u(6.))
                                .child(
                                    crate::ui::action_button_compact(
                                        "ocr-region",
                                        if self.ocr_selecting { "Drag on page…" } else { "Select region" },
                                        if self.ocr_selecting { crate::ui::ButtonTone::Primary } else { crate::ui::ButtonTone::Secondary },
                                    )
                                    .when(!can_region, |d| d.opacity(0.45))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        if !can_region {
                                            this.ocr_err.clear();
                                            this.ocr_warning = region_hint.into();
                                            return cx.notify();
                                        }
                                        this.ocr_selecting = !this.ocr_selecting;
                                        this.ocr_drag = None;
                                        cx.notify();
                                    })),
                                )
                                .when(has_crop, |d| {
                                    d.child(
                                        crate::ui::action_button_compact("ocr-clear-crop", "Full page", crate::ui::ButtonTone::Secondary).on_click(
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.ocr_crop = None;
                                                this.run_ocr(cx);
                                            }),
                                        ),
                                    )
                                }),
                        )
                        .when(!self.ocr_warning.is_empty(), |d| {
                            d.child(
                                div()
                                    .p(crate::u(8.))
                                    .rounded(crate::u(8.))
                                    .bg(theme::with_alpha(theme::accent(), 0x22))
                                    .text_size(crate::u(11.5))
                                    .text_color(rgb(theme::accent_text()))
                                    .child(self.ocr_warning.clone()),
                            )
                        })
                        .child(
                            if !self.ocr_loading && self.ocr_err.is_empty() && !text.is_empty() {
                                self.ocr_input.clone().into_any_element()
                            } else {
                                div()
                                    .id("ocr-text-scroll")
                                    .max_h(crate::u(220.))
                                    .overflow_y_scroll()
                                    .p(crate::u(8.))
                                    .rounded(crate::u(8.))
                                    .bg(rgb(theme::bg()))
                                    .text_size(crate::u(13.))
                                    .text_color(rgb(if self.ocr_err.is_empty() { theme::text() } else { theme::accent_text() }))
                                    .child(if self.ocr_loading {
                                        "Running Windows Media OCR…".to_string()
                                    } else {
                                        self.ocr_err.clone()
                                    })
                                    .into_any_element()
                            },
                        )
                        .when(!self.ocr_loading && !text.is_empty(), |d| {
                            d.child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(crate::u(6.))
                                    .child(crate::ui::action_button_compact("ocr-copy", "Copy", crate::ui::ButtonTone::Primary).on_click(move |_, _, cx| {
                                        cx.write_clipboard(gpui::ClipboardKind::Standard, gpui::ClipboardItem::new_string(copy_text.clone()));
                                    }))
                                    .child(crate::ui::action_button_compact("ocr-jisho", "Jisho", crate::ui::ButtonTone::Secondary).on_click(move |_, _, cx| cx.open_url(&jisho)))
                                    .child(crate::ui::action_button_compact("ocr-naver", "Naver Dict", crate::ui::ButtonTone::Secondary).on_click(move |_, _, cx| cx.open_url(&naver)))
                                    .child(crate::ui::action_button_compact("ocr-mdbg", "MDBG", crate::ui::ButtonTone::Secondary).on_click(move |_, _, cx| cx.open_url(&mdbg))),
                            )
                        })
                        .child(div().font_family(crate::fonts::mono()).text_size(crate::u(10.)).text_color(rgb(theme::faint())).child(anki_label)),
                )
            })
    }
}

