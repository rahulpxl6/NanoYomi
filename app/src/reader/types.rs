//! Reader constants, option tables, strip/track layout state, pure geometry helpers, and unit tests.

use crate::{images, theme};
use gpui::{Bounds, Pixels, Point, Size, point};
use serde_json::Value;
#[cfg(test)]
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::ops::RangeInclusive;
use std::time::Duration;

/// Webtoons read better as a column than stretched across a wide window.
pub(super) const COLUMN_MAX: f32 = 900.;
pub(super) const KEY_STEP: f32 = 120.;
pub(super) const WHEEL_STEP: f32 = 80.;
pub(super) const ZOOM_MIN: f32 = 0.5;
pub(super) const ZOOM_MAX: f32 = 3.;
pub(super) const ZOOM_STEP: f32 = 0.25;
/// A page's height divided by its width until its header or pixels are measured.
pub(super) const PAGE_RATIO: f32 = 1.42;
/// How long one page may take before it's given up on.
pub(super) const PAGE_TIMEOUT: Duration = Duration::from_secs(45);
/// How many pages download at once.
pub(super) const PARALLEL: usize = 3;
pub(super) const RETRY_AFTER: Duration = Duration::from_secs(3);
/// Held until the host reports progress.
pub(super) const NO_PROGRESS: u8 = u8::MAX;
pub const PAGE_GAPS: [(u32, &str); 4] = [(0, "None"), (8, "Small"), (16, "Medium"), (24, "Large")];
pub const READER_BGS: [(&str, &str); 6] = [("", "Theme"), ("black", "Black"), ("dark", "Dark"), ("white", "White"), ("paper", "Paper"), ("auto", "Auto")];
pub const READER_SCALES: [(&str, &str); 4] = [("", "Screen"), ("width", "Width"), ("height", "Height"), ("original", "100%")];
pub const COLUMN_WIDTHS: [(u32, &str); 5] = [(700, "700"), (0, "900"), (1100, "1100"), (1400, "1400"), (9999, "Full")];
pub const BRIGHTNESS_LEVELS: [(u32, &str); 4] = [(0, "100%"), (85, "85%"), (70, "70%"), (55, "55%")];
pub const READER_TINTS: [(&str, &str); 4] = [("", "None"), ("warm", "Warm"), ("grayscale", "Gray"), ("invert", "Invert")];
pub const TAP_ZONES: [(&str, &str); 3] = [("", "Standard"), ("kindle", "Kindle"), ("none", "Off")];
pub const AUTO_SCROLL_SPEEDS: [(u32, &str); 4] = [(35, "Slow"), (0, "Normal"), (110, "Fast"), (170, "Faster")];

pub(super) fn resolved_column_w(pref: u32) -> f32 {
    match pref {
        0 => COLUMN_MAX,
        9999 => 100_000.,
        n => n as f32,
    }
}

pub(super) fn resolved_scroll_speed(pref: u32) -> f32 {
    if pref == 0 { 65. } else { pref as f32 }
}

pub(super) fn bg_from_pref(pref: &str, auto_bg: Option<u32>) -> u32 {
    match pref {
        "black" => 0x000000,
        "dark" => 0x1F1F22,
        "white" => 0xFFFFFF,
        "paper" => 0xF4ECD8,
        "auto" => auto_bg.unwrap_or_else(theme::bg),
        _ => theme::bg(),
    }
}

pub(super) fn fit_with_scale((w, h): (u32, u32), viewport: Size<Pixels>, scale: &str) -> f32 {
    let (vw, vh) = (f32::from(viewport.width), f32::from(viewport.height));
    match scale {
        "width" => vw,
        "height" => w as f32 * (vh / h.max(1) as f32),
        "original" => w as f32,
        _ => fit_width((w, h), viewport),
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    Paged,
    Vertical,
}

pub enum ReaderEvent {
    Close,
}

/// The panel open above the toolbar.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Menu {
    Chapters,
    Layout,
    Keys,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Segment {
    pub(super) chapter: usize,
    pub(super) start: usize,
    pub(super) len: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StripEntry {
    Page(usize),
    Divider(usize),
    Footer,
}

pub(super) fn strip_len(segments: &[Segment]) -> usize {
    let total_pages: usize = segments.iter().map(|s| s.len).sum();
    if total_pages == 0 && segments.is_empty() {
        return 0;
    }
    total_pages + segments.len().saturating_sub(1) + 1
}

pub(super) fn strip_entry(segments: &[Segment], item_ix: usize) -> StripEntry {
    let mut cursor = 0usize;
    for (k, seg) in segments.iter().enumerate() {
        if k > 0 {
            if item_ix == cursor {
                return StripEntry::Divider(k);
            }
            cursor += 1;
        }
        if item_ix < cursor + seg.len {
            return StripEntry::Page(seg.start + (item_ix - cursor));
        }
        cursor += seg.len;
    }
    StripEntry::Footer
}

pub(super) fn page_to_strip_ix(segments: &[Segment], page_ix: usize) -> usize {
    for (k, seg) in segments.iter().enumerate() {
        if page_ix >= seg.start && page_ix < seg.start + seg.len {
            return page_ix + k;
        }
    }
    page_ix + segments.len().saturating_sub(1)
}

pub(super) fn strip_to_page_ix(segments: &[Segment], item_ix: usize) -> usize {
    let total_pages: usize = segments.iter().map(|s| s.len).sum();
    match strip_entry(segments, item_ix) {
        StripEntry::Page(p) => p,
        StripEntry::Divider(k) => segments[k].start,
        StripEntry::Footer => total_pages.saturating_sub(1),
    }
}

/// How the vertical strip moves, tracked in page indices and column-width units.
#[derive(Default)]
pub(super) struct Track {
    pub(super) top: usize,
    pub(super) offset: f32,
    /// Current rendered column width in logical px, so zoom/resize isn't mistaken for scrolling.
    pub(super) col: f32,
    pub(super) back: f32,
    /// The top page was entered from its end while scrolling up.
    pub(super) from_below: bool,
    /// How far down the top page the scrubber landed (0..=1), held while that page finishes loading.
    pub(super) landed: Option<f32>,
    /// True after scrolling up past slack.
    pub(super) up: bool,
    /// Ratio each page was last laid out with.
    pub(super) laid: HashMap<usize, f32>,
}

impl Track {
    pub(super) fn follow(&mut self, top: usize, offset: f32, slack: f32) {
        let moved = match top.cmp(&self.top) {
            std::cmp::Ordering::Less => f32::NEG_INFINITY,
            std::cmp::Ordering::Equal => offset - self.offset,
            std::cmp::Ordering::Greater => f32::INFINITY,
        };
        if top != self.top {
            self.from_below = top < self.top;
            self.landed = None;
        } else if let (Some(part), Some(laid)) = (&mut self.landed, self.laid.get(&top))
            && *laid > 0.
        {
            *part = (*part + moved / laid).clamp(0., 1.);
        }
        (self.top, self.offset) = (top, offset);
        if moved == 0. {
            return;
        }
        let up = moved < 0.;
        if up == self.up {
            self.back = 0.;
        } else {
            self.back += moved.abs();
            if self.back > slack {
                self.up = up;
                self.back = 0.;
            }
        }
    }

    pub(super) fn land(&mut self, top: usize, offset: f32, slack: f32, part: f32, ratio: f32) {
        self.follow(top, offset, slack);
        self.from_below = false;
        self.landed = Some(part.clamp(0., 1.));
        self.laid.insert(top, ratio);
    }

    /// How far to shift the scroll offset to keep a page's bottom edge in place when it grows.
    pub(super) fn hold(&self, ratio: f32) -> f32 {
        let laid = self.laid.get(&self.top).copied().unwrap_or(ratio);
        if self.from_below { ratio - laid } else { 0. }
    }

    pub(super) fn shift_front(&mut self, drop_pages: usize) {
        self.top = self.top.saturating_sub(drop_pages);
        shift_map(&mut self.laid, drop_pages);
    }
}

pub(super) fn shift_set(set: &mut HashSet<usize>, drop: usize) {
    if drop == 0 {
        return;
    }
    let old = std::mem::take(set);
    for i in old {
        if i >= drop {
            set.insert(i - drop);
        }
    }
}

pub(super) fn shift_map<V>(map: &mut HashMap<usize, V>, drop: usize) {
    if drop == 0 {
        return;
    }
    let old = std::mem::take(map);
    for (k, v) in old {
        if k >= drop {
            map.insert(k - drop, v);
        }
    }
}

pub(super) fn vertical_raw_ratio((w, h): (u32, u32), split_wide: bool, rotate_wide: bool, viewport: (f32, f32)) -> f32 {
    if w == 0 || h == 0 {
        return PAGE_RATIO;
    }
    if split_wide && w > h {
        let half = (w / 2).max(1) as f32;
        let other = (w - w / 2).max(1) as f32;
        (h as f32 / half) + (h as f32 / other)
    } else if rotate_wide && images::should_rotate_wide((w, h), viewport) {
        w as f32 / h as f32
    } else {
        h as f32 / w as f32
    }
}

/// Computes continuous fractional pages scrolled past `first` inside the active chapter segment.
pub(super) fn pages_past(spans: &[(f32, f32)], last: bool, view: f32) -> f32 {
    let Some(&(top, bottom)) = spans.first() else { return 0. };
    if last && spans.len() == 1 {
        let max_scroll = (bottom - top - view).max(0.);
        return if max_scroll <= 1. { 1. } else { (-top / max_scroll).clamp(0., 1.) };
    }
    let h = (bottom - top).max(1.);
    (-top / h).clamp(0., 1.)
}

/// Device-pixel snaps a tile rect and adds at least 1 device pixel of opaque gutter overlap when upscaling.
pub(super) fn snap_tile_bounds(r: images::TileRect, sx: f32, sy: f32, dev_scale: f32) -> (f32, f32, f32, f32) {
    let ds = dev_scale.max(1.);
    let snap = |v: f32| (v * ds).round() / ds;
    let x0 = snap(r.x as f32 * sx);
    let y0 = snap(r.y as f32 * sy);
    let x1 = snap((r.x + r.w) as f32 * sx);
    let y1 = snap((r.y + r.h) as f32 * sy);
    let w = if r.tex_w > r.w {
        let padded = snap((r.x + r.tex_w) as f32 * sx) - x0;
        if sx >= 1. { padded.max((x1 - x0) + 1. / ds) } else { padded.max(x1 - x0) }
    } else {
        (x1 - x0).max(1. / ds)
    };
    let h = if r.tex_h > r.h {
        let padded = snap((r.y + r.tex_h) as f32 * sy) - y0;
        if sy >= 1. { padded.max((y1 - y0) + 1. / ds) } else { padded.max(y1 - y0) }
    } else {
        (y1 - y0).max(1. / ds)
    };
    (x0, y0, w, h)
}



pub(super) fn is_webtoon(manga: &Value) -> bool {
    let matches = |tag: &str| matches!(tag.trim().to_ascii_lowercase().as_str(),
        "webtoon" | "webtoons" | "long strip" | "longstrip" | "manhwa" | "manhua" | "vertical strip");
    match &manga["genre"] {
        Value::String(tags) => tags.split([',', ';']).any(matches),
        Value::Array(tags) => tags.iter().filter_map(Value::as_str).any(matches),
        _ => false,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum TapAction {
    Prev,
    Menu,
    Next,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct TapZone {
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) w: f32,
    pub(super) h: f32,
    pub(super) action: TapAction,
}

pub(super) fn effective_double_for(layout: &str, manual: bool, viewport: Size<Pixels>) -> bool {
    if layout == "auto" {
        f32::from(viewport.width) > f32::from(viewport.height) * 1.15
    } else {
        manual
    }
}

pub(super) fn tap_zone_rects(mode: Mode, preset: &str, invert: bool, smaller: bool, rtl: bool) -> Vec<TapZone> {
    if preset == "none" || (mode == Mode::Vertical && preset.is_empty()) {
        return vec![TapZone { x: 0., y: 0., w: 1., h: 1., action: TapAction::Menu }];
    }
    let flip = |a: TapAction| match (a, invert ^ (mode == Mode::Paged && rtl)) {
        (TapAction::Prev, true) => TapAction::Next,
        (TapAction::Next, true) => TapAction::Prev,
        (other, _) => other,
    };
    match (mode, preset) {
        (Mode::Vertical, "kindle") => {
            let side = if smaller { 0.16 } else { 0.25 };
            let top_h = if smaller { 0.42 } else { 0.25 };
            vec![
                TapZone { x: 0., y: 0., w: side, h: 1., action: flip(TapAction::Prev) },
                TapZone { x: side, y: 0., w: 1. - side, h: top_h, action: TapAction::Menu },
                TapZone { x: side, y: top_h, w: 1. - side, h: 1. - top_h, action: flip(TapAction::Next) },
            ]
        }
        (Mode::Vertical, _) => {
            let edge = if smaller { 0.20 } else { 0.30 };
            let mid = 1. - edge * 2.;
            vec![
                TapZone { x: 0., y: 0., w: 1., h: edge, action: flip(TapAction::Prev) },
                TapZone { x: 0., y: edge, w: 1., h: mid, action: TapAction::Menu },
                TapZone { x: 0., y: edge + mid, w: 1., h: edge, action: flip(TapAction::Next) },
            ]
        }
        (Mode::Paged, "kindle") => {
            let side = if smaller { 0.16 } else { 0.25 };
            let top_h = if smaller { 0.42 } else { 0.25 };
            vec![
                TapZone { x: 0., y: 0., w: side, h: 1., action: flip(TapAction::Prev) },
                TapZone { x: side, y: 0., w: 1. - side, h: top_h, action: TapAction::Menu },
                TapZone { x: side, y: top_h, w: 1. - side, h: 1. - top_h, action: flip(TapAction::Next) },
            ]
        }
        (Mode::Paged, _) => {
            let edge = if smaller { 0.20 } else { 1. / 3. };
            let mid = 1. - edge * 2.;
            vec![
                TapZone { x: 0., y: 0., w: edge, h: 1., action: flip(TapAction::Prev) },
                TapZone { x: edge, y: 0., w: mid, h: 1., action: TapAction::Menu },
                TapZone { x: edge + mid, y: 0., w: edge, h: 1., action: flip(TapAction::Next) },
            ]
        }
    }
}

#[test]
fn detects_webtoons_from_source_tags() {
    assert!(is_webtoon(&json!({"genre":"Action, Long Strip"})));
    assert!(is_webtoon(&json!({"genre":["Webtoon"]})));
    assert!(is_webtoon(&json!({"genre":"Martial Arts, Manhua"})));
    assert!(!is_webtoon(&json!({"genre":"Adventure"})));
}

pub(super) fn start_page(series: Option<&crate::store::Series>, url: &str, start: usize) -> usize {
    let reset = series.is_some_and(|s| s.marks.get(url) == Some(&false) && !s.chapter_progress.contains_key(url));
    if reset { 0 } else { start }
}

// Rebuild only on an explicit selection, so both directions follow the same releases.
pub(super) fn skipped_releases(chapters: &[Value], index: usize, enabled: bool) -> Vec<bool> {
    if !enabled || index >= chapters.len() {
        return vec![];
    }
    let preferred = crate::store::scanlator(&chapters[index]);
    let mut skip = vec![false; chapters.len()];
    for group in crate::store::duplicate_chapters(chapters) {
        let keep = group.iter().copied().find(|&i| crate::store::scanlator(&chapters[i]) == preferred).unwrap_or(group[0]);
        for i in group {
            skip[i] = i != keep;
        }
    }
    skip
}

pub(super) fn finished_chapters(segments: &[Segment], current_page: usize, last_on_screen: usize) -> Vec<usize> {
    let current_seg = segments.iter().rev().find(|s| current_page >= s.start).copied();
    segments
        .iter()
        .filter(|s| {
            s.len > 0
                && (current_seg.is_some_and(|c| s.start < c.start)
                    || last_on_screen >= s.start + s.len - 1)
        })
        .map(|s| s.chapter)
        .collect()
}

pub(super) fn glide_step(remaining: f32, dt: f32) -> f32 {
    remaining * (1. - (-dt.min(0.05) / 0.09).exp())
}

pub(super) fn scrub_index(t: f32, n: usize) -> usize {
    if n == 0 { 0 } else { (t.clamp(0., 1.) * (n - 1) as f32).round() as usize }
}

pub(super) fn dot_step(length: f32, n: usize) -> usize {
    let gap = length / (n.max(2) - 1) as f32;
    [1, 2, 5, 10, 20, 50, 100].into_iter().find(|k| *k as f32 * gap >= 7.).unwrap_or(100)
}

/// Keeps a page that's bigger than the window from being dragged past its edges, and centres a smaller one
pub(super) fn clamp_pan(pan: f32, content: f32, view: f32) -> f32 {
    let room = ((content - view) / 2.).max(0.);
    pan.clamp(-room, room)
}

/// The next page to fetch: current page first, then `next_up` (direction-aware), then ahead/behind
/// while estimated decoded sizes (including in-flight pages) fit within `budget`.
pub(super) fn next_fetch(
    page: usize,
    next_up: usize,
    window: RangeInclusive<usize>,
    wanted: impl Fn(usize) -> bool,
    mut fits: impl FnMut(usize) -> bool,
) -> Option<usize> {
    let mut order = Vec::with_capacity(window.end().saturating_sub(*window.start()) + 1);
    order.push(page);
    if next_up != page && window.contains(&next_up) {
        order.push(next_up);
    }
    if next_up < page {
        order.extend((*window.start()..page).rev());
        order.extend(page + 1..=*window.end());
    } else {
        order.extend(page + 1..=*window.end());
        order.extend((*window.start()..page).rev());
    }
    order.into_iter().find(|&i| wanted(i) && (i == page || i == next_up || fits(i)))
}

/// An unknown size counts as the biggest known one (so unknown tall strips don't overcommit RAM).
pub(super) fn all_fit(sizes: &[Option<usize>], budget: usize) -> bool {
    let biggest = sizes.iter().flatten().max().copied().unwrap_or(0);
    let total = sizes.iter().fold(0usize, |acc, s| acc.saturating_add(s.unwrap_or(biggest)));
    total <= budget
}

pub(super) fn is_wide((w, h): (u32, u32)) -> bool {
    w > h
}

/// Two pages pair side by side only when both are decoded and neither is a landscape spread.
pub(super) fn can_pair(first: Option<(u32, u32)>, second: Option<(u32, u32)>) -> bool {
    matches!((first, second), (Some(a), Some(b)) if !is_wide(a) && !is_wide(b))
}

/// Whether page `i` shows beside the one after it in double-page mode.
pub(super) fn leads_pair(i: usize, shifted: bool, first: Option<(u32, u32)>, second: Option<(u32, u32)>) -> bool {
    !(shifted && i == 0) && can_pair(first, second)
}

/// The page to show after the shift is switched, given whether a pair was showing.
pub(super) fn shifted_page(page: usize, shifted: bool, paired: bool, len: usize) -> usize {
    if page == 0 {
        0
    } else if shifted && paired && page + 1 < len {
        page + 1
    } else {
        page - 1
    }
}

/// The page that turning back into a chapter opens on, assuming it has no wide spreads.
pub(super) fn last_lead(len: usize, shifted: bool) -> usize {
    let (last, first) = (len.saturating_sub(1), usize::from(shifted));
    if last > first && (last - first) % 2 == 1 { last - 1 } else { last }
}

/// Which page turning backward lands on in double-page mode, without skipping a solo wide spread.
pub(super) fn double_step_back(page: usize, shifted: bool, prev: Option<(u32, u32)>, prev2: Option<(u32, u32)>) -> usize {
    if page <= 1 {
        0
    } else if leads_pair(page - 2, shifted, prev2, prev) {
        page - 2
    } else {
        page - 1
    }
}

pub(super) fn fit_width((w, h): (u32, u32), viewport: Size<Pixels>) -> f32 {
    let (vw, vh) = (f32::from(viewport.width), f32::from(viewport.height));
    w as f32 * (vw / w.max(1) as f32).min(vh / h.max(1) as f32)
}

pub(super) fn next_page_gap(current: u32) -> u32 {
    PAGE_GAPS.iter().map(|(g, _)| *g).find(|&g| g > current).unwrap_or(0)
}

/// Fits two pages side by side with `gap` px between them at a shared height inside `viewport`. Returns `(left_w, right_w, height)`.
pub(super) fn fit_pair((lw, lh): (u32, u32), (rw, rh): (u32, u32), gap: f32, viewport: Size<Pixels>) -> (f32, f32, f32) {
    let (vw, vh) = (f32::from(viewport.width), f32::from(viewport.height));
    let lr = lw as f32 / lh.max(1) as f32;
    let rr = rw as f32 / rh.max(1) as f32;
    let avail_w = (vw - gap.max(0.)).max(1.);
    let h = vh.min(avail_w / (lr + rr).max(1e-4));
    (h * lr, h * rr, h)
}

pub(super) fn ocr_screen_rect_to_norm(p0: Point<Pixels>, p1: Point<Pixels>, page_rect: Bounds<Pixels>) -> Option<[f32; 4]> {
    let pw = f32::from(page_rect.size.width);
    let ph = f32::from(page_rect.size.height);
    if pw < 1. || ph < 1. {
        return None;
    }
    let x0 = f32::from(p0.x.min(p1.x));
    let y0 = f32::from(p0.y.min(p1.y));
    let x1 = f32::from(p0.x.max(p1.x));
    let y1 = f32::from(p0.y.max(p1.y));
    if (x1 - x0) < 8. || (y1 - y0) < 8. {
        return None;
    }
    let pl = f32::from(page_rect.origin.x);
    let pt = f32::from(page_rect.origin.y);
    let nx0 = ((x0 - pl) / pw).clamp(0., 1.);
    let ny0 = ((y0 - pt) / ph).clamp(0., 1.);
    let nx1 = ((x1 - pl) / pw).clamp(0., 1.);
    let ny1 = ((y1 - pt) / ph).clamp(0., 1.);
    let nw = nx1 - nx0;
    let nh = ny1 - ny0;
    (nw > 0.01 && nh > 0.01).then_some([nx0, ny0, nw, nh])
}

pub(super) fn effective_mark_read_pct(raw: u32) -> usize {
    if raw == 0 { 100 } else { raw.clamp(1, 100) as usize }
}

pub(super) fn page_key_flags(mode: Mode, effective_dbl: bool, split_wide: bool, rotate_wide: bool, rtl: bool, split_second: bool) -> &'static str {
    if mode == Mode::Paged && !effective_dbl && split_wide {
        match (split_second, rtl) {
            (false, false) => ":al",
            (false, true) => ":ar",
            (true, false) => ":bl",
            (true, true) => ":br",
        }
    } else if mode == Mode::Vertical && split_wide {
        if rtl { ":vswr" } else { ":vswl" }
    } else if rotate_wide && !effective_dbl && !split_wide {
        ":rot"
    } else {
        ""
    }
}

pub(super) fn zoom_start_pan_y(pref: &str, zoom: f32) -> f32 {
    match pref {
        "center" => 0.,
        "" | "fit" if zoom <= 1.001 => 0.,
        _ => 1e9,
    }
}

pub(super) fn cursor_anchor_pan(pan: Point<f32>, ratio: f32, anchor: Option<(f32, f32)>, (vw, vh): (f32, f32), vertical: bool) -> Point<f32> {
    let (cx_off, cy_off) = match anchor {
        Some((ax, ay)) => (ax - vw * 0.5, ay - vh * 0.5),
        None => (0., 0.),
    };
    point(
        pan.x * ratio + cx_off * (1. - ratio),
        if vertical { pan.y } else { pan.y * ratio + cy_off * (1. - ratio) },
    )
}


pub(super) fn pending_mark_urls(done: Vec<usize>, chapters: &[Value], marked: &HashSet<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    done.into_iter()
        .filter_map(|i| chapters.get(i))
        .filter_map(|c| c["url"].as_str().filter(|u| !u.is_empty()))
        .filter(|u| !marked.contains(*u) && seen.insert(*u))
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use gpui::{px, size};

    #[test]
    fn duplicate_navigation_keeps_the_selected_group_and_fills_gaps() {
        let chapter = |url, group, n| serde_json::json!({"url":url, "scanlator":group, "chapterNumber":n});
        let chapters = [
            chapter("a3", "A", 3), chapter("a2", "A", 2), chapter("b3", "B", 3),
            chapter("b1", "B", 1), chapter("a1", "A", 1),
        ];
        assert!(super::skipped_releases(&chapters, 0, false).is_empty());
        assert_eq!(super::skipped_releases(&chapters, 3, true), [true, false, false, false, true]);
        assert_eq!(super::skipped_releases(&chapters, 0, true), [false, false, true, true, false]);
    }

    #[test]
    fn a_stuck_request_is_given_up_on() {
        use futures::future::{pending, ready};
        let stuck = futures::executor::block_on(crate::reader::loader::within(ready(()), pending::<Result<u8, String>>()));
        assert_eq!(stuck, Err("Took too long to load".into()));
        let done = futures::executor::block_on(crate::reader::loader::within(pending::<()>(), ready(Ok::<u8, String>(7))));
        assert_eq!(done, Ok(7));
    }

    #[test]
    fn start_page_resets_unstarted_unread_mark_but_resumes_in_progress() {
        let mut s = crate::store::Series::new("1".into(), "S".into(), serde_json::json!({ "url": "/m" }));
        s.set_progress(crate::store::Progress {
            chapter_url: "/c1".into(),
            chapter_name: "Ch.1".into(),
            page: 9,
            pages: 20,
            at: 100,
        });

        // Marked unread: chapter_progress is cleared, while s.progress still points to /c1 at page 9.
        s.mark(&["/c1".into()], false);
        assert_eq!(super::start_page(Some(&s), "/c1", 9), 0);

        // Partially read after being marked unread: marks["/c1"] is still false, but chapter_progress is set.
        s.set_progress(crate::store::Progress {
            chapter_url: "/c1".into(),
            chapter_name: "Ch.1".into(),
            page: 5,
            pages: 20,
            at: 200,
        });
        assert_eq!(super::start_page(Some(&s), "/c1", 5), 5);
    }

    #[test]
    fn mark_read_pct_clamps_and_pending_urls_dedup_marked_chapters() {
        assert_eq!(super::effective_mark_read_pct(0), 100);
        assert_eq!(super::effective_mark_read_pct(75), 75);
        assert_eq!(super::effective_mark_read_pct(150), 100);
        assert_eq!(super::effective_mark_read_pct(u32::MAX), 100);

        let chapters = [
            serde_json::json!({ "url": "/c1" }),
            serde_json::json!({ "url": "" }),
            serde_json::json!({ "url": "/c2" }),
        ];
        let mut marked = std::collections::HashSet::new();
        marked.insert("/c1".to_string());
        assert_eq!(super::pending_mark_urls(vec![0, 1, 2, 2, 9], &chapters, &marked), vec!["/c2"]);
        marked.insert("/c2".to_string());
        assert!(super::pending_mark_urls(vec![0, 1, 2], &chapters, &marked).is_empty());
    }

    #[test]
    fn glide_eats_a_share_and_settles() {
        assert_eq!(super::glide_step(100., 0.), 0.);
        let (mut left, mut frames) = (-100f32, 0);
        while left.abs() >= 0.5 {
            left -= super::glide_step(left, 1. / 60.);
            frames += 1;
        }
        assert!(left <= 0. && frames < 60);
    }

    #[test]
    fn zoomed_pages_pan_only_as_far_as_their_edges() {
        assert_eq!(super::clamp_pan(500., 800., 1000.), 0.);
        assert_eq!(super::clamp_pan(500., 1600., 1000.), 300.);
        assert_eq!(super::clamp_pan(-1e9, 1600., 1000.), -300.);
        assert_eq!(super::clamp_pan(100., 1600., 1000.), 100.);
    }

    #[test]
    fn scrubber_maps_and_spaces_pages() {
        assert_eq!(super::scrub_index(-1., 10), 0);
        assert_eq!(super::scrub_index(0.5, 11), 5);
        assert_eq!(super::scrub_index(2., 10), 9);
        assert_eq!(super::scrub_index(0.5, 0), 0);
        assert!(super::skipped_releases(&[], 0, true).is_empty());
        assert_eq!(super::dot_step(600., 30), 1);
        assert_eq!(super::dot_step(600., 200), 5);
    }

    #[test]
    fn pages_fit_inside_the_window() {
        let window = size(px(1280.), px(800.));
        let w = super::fit_width((1000, 3000), window);
        assert!((w - 266.666).abs() < 0.01 && w * 3. <= 800.01);
        assert_eq!(super::fit_width((3000, 1000), window), 1280.);
        assert!((super::fit_width((400, 600), window) * 1.5 - 800.).abs() < 0.01);
    }

    #[test]
    fn preloading_stops_when_the_window_does_not_fit_the_cache() {
        let mut held = Vec::<usize>::new();
        while let Some(i) = super::next_fetch(2, 3, 0..=7, |i| !held.contains(&i), |_| {
            super::all_fit(&vec![Some(400); held.len() + 1], 5 * 400)
        }) {
            held.push(i);
        }
        assert_eq!(held, vec![2, 3, 4, 5, 6]);
    }

    #[test]
    fn direction_aware_prefetch_prioritizes_previous_page_and_counts_unknown_sizes() {
        let mut held = Vec::<usize>::new();
        while let Some(i) = super::next_fetch(3, 2, 0..=7, |i| !held.contains(&i), |_| {
            super::all_fit(&vec![Some(400); held.len() + 1], 2 * 400)
        }) {
            held.push(i);
        }
        assert_eq!(held, vec![3, 2]);
        let mb = 1 << 20;
        let tall = Some(46 * mb);
        assert!(super::all_fit(&[tall, tall], 128 * mb));
        assert!(!super::all_fit(&[tall, tall, tall], 128 * mb));
        assert!(!super::all_fit(&[tall, None, None], 128 * mb), "unknown sizes count as largest known");
        assert!(super::all_fit(&[None, None, None], 128 * mb));
    }

    #[test]
    fn double_pages_pair_fit_and_step_around_wide_spreads() {
        let portrait = Some((1000, 1500));
        let wide = Some((2000, 1400));
        assert!(super::can_pair(portrait, portrait));
        assert!(!super::can_pair(wide, portrait));
        assert!(!super::can_pair(portrait, wide));
        assert!(!super::can_pair(portrait, None));

        // Stepping backward skips two portrait pages, or lands on a solo wide spread.
        assert_eq!(super::double_step_back(4, false, portrait, portrait), 2);
        assert_eq!(super::double_step_back(3, false, wide, portrait), 2);
        assert_eq!(super::double_step_back(3, false, portrait, wide), 2);
        assert_eq!(super::double_step_back(1, false, portrait, None), 0);
        // A page that isn't decoded yet could be wide, so only one page back.
        assert_eq!(super::double_step_back(4, false, None, portrait), 3);
        assert_eq!(super::double_step_back(4, false, portrait, None), 3);

        // Height-constrained pair on a wide window: both share full height.
        let (lw, rw, h) = super::fit_pair((1000, 1500), (1000, 1500), 0., size(px(1440.), px(900.)));
        assert!((h - 900.).abs() < 0.01 && (lw - 600.).abs() < 0.01 && (rw - 600.).abs() < 0.01);

        // Width-constrained pair on a narrow window: combined width equals viewport width.
        let (lw, rw, h) = super::fit_pair((1000, 1500), (1000, 1500), 0., size(px(1000.), px(900.)));
        assert!((lw + rw - 1000.).abs() < 0.01 && (h - 750.).abs() < 0.01);

        // Width-constrained pair with a 20px gap: pages + gap fit inside the viewport width.
        let (lw, rw, h) = super::fit_pair((1000, 1500), (1000, 1500), 20., size(px(1000.), px(900.)));
        assert!((lw + rw + 20. - 1000.).abs() < 0.01 && (h - 735.).abs() < 0.01);

        // Page gap cycles through presets and wraps back to 0.
        assert_eq!(super::next_page_gap(0), 8);
        assert_eq!(super::next_page_gap(8), 16);
        assert_eq!(super::next_page_gap(16), 24);
        assert_eq!(super::next_page_gap(24), 0);
    }

    #[test]
    fn shifting_pairs_moves_every_spread_by_one_page() {
        let portrait = Some((1000, 1500));
        // The pages that lead each spread when reading a chapter from the start
        let spreads = |len: usize, shifted: bool| {
            let mut leads = vec![0];
            loop {
                let i = leads[leads.len() - 1];
                let size = |i: usize| portrait.filter(|_| i < len);
                let next = i + if super::leads_pair(i, shifted, size(i), size(i + 1)) { 2 } else { 1 };
                if next >= len {
                    return leads;
                }
                leads.push(next);
            }
        };
        assert_eq!(spreads(6, false), [0, 2, 4]);
        assert_eq!(spreads(6, true), [0, 1, 3, 5]);

        // Stepping back and turning back into the chapter land on the same spreads
        for (len, shifted) in [(1, false), (1, true), (2, false), (2, true), (6, false), (6, true), (7, false), (7, true)] {
            let leads = spreads(len, shifted);
            assert_eq!(super::last_lead(len, shifted), leads[leads.len() - 1], "{len} pages, shifted {shifted}");
            for step in leads.windows(2) {
                assert_eq!(super::double_step_back(step[1], shifted, portrait, portrait.filter(|_| step[1] >= 2)), step[0]);
            }
        }

        // Switching it on moves a pair forward a page, and switching it off moves back
        assert_eq!(super::shifted_page(4, true, true, 10), 5);
        assert_eq!(super::shifted_page(5, false, true, 10), 4);
        assert_eq!(super::shifted_page(9, true, false, 10), 8);
        assert_eq!(super::shifted_page(0, true, true, 10), 0);
    }

    #[test]
    fn finished_chapters_marks_visible_end_and_scrolled_past() {
        let segments = vec![
            super::Segment { chapter: 2, start: 0, len: 5 },
            super::Segment { chapter: 1, start: 5, len: 4 },
            super::Segment { chapter: 0, start: 9, len: 3 },
        ];
        // Still reading middle of first chapter
        assert_eq!(super::finished_chapters(&segments, 1, 2), Vec::<usize>::new());
        // Bottom of chapter 2's last page (index 4) is on screen, even while top is still page 2
        assert_eq!(super::finished_chapters(&segments, 2, 4), vec![2]);
        // Scrolled past chapter 2 into chapter 1 (fast scroll skipped page 4)
        assert_eq!(super::finished_chapters(&segments, 6, 7), vec![2]);
        // Scrolled past chapter 2 and finished chapter 1
        assert_eq!(super::finished_chapters(&segments, 6, 8), vec![2, 1]);
    }

    #[test]
    fn scale_column_speed_and_bg_helpers() {
        let vp = size(px(1200.), px(800.));
        assert_eq!(super::fit_with_scale((600, 1200), vp, "width"), 1200.);
        assert!((super::fit_with_scale((600, 1200), vp, "height") - 400.).abs() < 0.01);
        assert_eq!(super::fit_with_scale((600, 1200), vp, "original"), 600.);
        assert_eq!(super::resolved_column_w(0), super::COLUMN_MAX);
        assert!(super::resolved_column_w(9999) > 10_000.);
        assert_eq!(super::resolved_scroll_speed(0), 65.);
        assert_eq!(super::bg_from_pref("black", None), 0x000000);
        assert_eq!(super::bg_from_pref("white", None), 0xFFFFFF);
        assert_eq!(super::bg_from_pref("auto", Some(0x123456)), 0x123456);
    }

    #[test]
    fn auto_layout_and_tap_zones_match_modes_and_modifiers() {
        assert!(super::effective_double_for("auto", false, size(px(1600.), px(900.))));
        assert!(!super::effective_double_for("auto", true, size(px(800.), px(1200.))));
        assert!(super::effective_double_for("", true, size(px(800.), px(1200.))));

        let std_ltr = super::tap_zone_rects(super::Mode::Paged, "", false, false, false);
        assert_eq!(std_ltr[0].action, super::TapAction::Prev);
        assert_eq!(std_ltr[2].action, super::TapAction::Next);

        let inv_ltr = super::tap_zone_rects(super::Mode::Paged, "", true, false, false);
        assert_eq!(inv_ltr[0].action, super::TapAction::Next);
        assert_eq!(inv_ltr[2].action, super::TapAction::Prev);

        let small = super::tap_zone_rects(super::Mode::Paged, "", false, true, false);
        assert!((small[0].w - 0.20).abs() < 1e-4 && (small[1].w - 0.60).abs() < 1e-4);

        let kindle = super::tap_zone_rects(super::Mode::Paged, "kindle", false, false, false);
        assert!((kindle[0].w - 0.25).abs() < 1e-4 && (kindle[2].h - 0.75).abs() < 1e-4);

        let v_std = super::tap_zone_rects(super::Mode::Vertical, "standard", false, false, false);
        assert_eq!(v_std.len(), 3);
        assert_eq!(v_std[0].action, super::TapAction::Prev);
        assert_eq!(v_std[2].action, super::TapAction::Next);
        assert!(v_std[2].y > 0.6);

        let v_off = super::tap_zone_rects(super::Mode::Vertical, "", false, false, false);
        assert_eq!(v_off.len(), 1);
        assert_eq!(v_off[0].action, super::TapAction::Menu);
    }

    #[test]
    fn split_wide_keys_zoom_start_and_cursor_anchor_pan() {
        assert_eq!(super::page_key_flags(super::Mode::Paged, false, true, false, false, false), ":al");
        assert_eq!(super::page_key_flags(super::Mode::Paged, false, true, false, false, true), ":bl");
        assert_eq!(super::page_key_flags(super::Mode::Paged, false, true, false, true, false), ":ar");
        assert_eq!(super::page_key_flags(super::Mode::Paged, false, true, false, true, true), ":br");
        assert_eq!(super::page_key_flags(super::Mode::Vertical, false, false, true, false, false), ":rot");
        assert_eq!(super::page_key_flags(super::Mode::Paged, true, false, true, false, false), "");

        assert_eq!(super::zoom_start_pan_y("", 1.0), 0.);
        assert_eq!(super::zoom_start_pan_y("fit", 1.0), 0.);
        assert_eq!(super::zoom_start_pan_y("", 2.0), 1e9);
        assert_eq!(super::zoom_start_pan_y("top", 1.0), 1e9);
        assert_eq!(super::zoom_start_pan_y("center", 2.0), 0.);

        // Zooming 1 -> 2 anchored at right edge (1000, 300) in 1000x600 shifts pan.x to -500.
        let p = super::cursor_anchor_pan(gpui::point(0., 0.), 2.0, Some((1000., 300.)), (1000., 600.), false);
        assert!((p.x - (-500.)).abs() < 0.01 && p.y.abs() < 0.01);
        // Vertical mode leaves pan.y untouched during zoom.
        let pv = super::cursor_anchor_pan(gpui::point(10., 42.), 2.0, Some((1000., 0.)), (1000., 600.), true);
        assert!((pv.y - 42.).abs() < 0.01);
    }

    #[test]
    fn strip_layout_maps_dividers_pages_and_footer_cleanly() {
        let segs = [
            super::Segment { chapter: 10, start: 0, len: 3 },
            super::Segment { chapter: 9, start: 3, len: 2 },
            super::Segment { chapter: 8, start: 5, len: 4 },
        ];
        assert_eq!(super::strip_len(&segs), 12); // 9 pages + 2 dividers + 1 footer
        assert_eq!(super::strip_entry(&segs, 0), super::StripEntry::Page(0));
        assert_eq!(super::strip_entry(&segs, 2), super::StripEntry::Page(2));
        assert_eq!(super::strip_entry(&segs, 3), super::StripEntry::Divider(1));
        assert_eq!(super::strip_entry(&segs, 4), super::StripEntry::Page(3));
        assert_eq!(super::strip_entry(&segs, 5), super::StripEntry::Page(4));
        assert_eq!(super::strip_entry(&segs, 6), super::StripEntry::Divider(2));
        assert_eq!(super::strip_entry(&segs, 7), super::StripEntry::Page(5));
        assert_eq!(super::strip_entry(&segs, 10), super::StripEntry::Page(8));
        assert_eq!(super::strip_entry(&segs, 11), super::StripEntry::Footer);
        assert_eq!(super::page_to_strip_ix(&segs, 0), 0);
        assert_eq!(super::page_to_strip_ix(&segs, 3), 4);
        assert_eq!(super::page_to_strip_ix(&segs, 8), 10);
        assert_eq!(super::strip_to_page_ix(&segs, 3), 3);
        assert_eq!(super::strip_to_page_ix(&segs, 6), 5);
        assert_eq!(super::strip_to_page_ix(&segs, 11), 8);
    }

    #[test]
    fn track_holds_bottom_on_scroll_up_and_preserves_slider_landing() {
        let mut t = super::Track::default();
        t.follow(5, 0., 0.25);
        t.laid.insert(4, 1.42);
        t.laid.insert(6, 1.42);
        t.follow(4, 1.4, 0.25);
        assert_eq!(t.hold(15.), 15. - 1.42);
        assert_eq!(t.hold(1.42), 0.);
        t.follow(6, 0., 0.25);
        assert_eq!(t.hold(15.), 0.);
        t.land(4, 1., 0.25, 0.5, 2.);
        t.follow(4, 1.5, 0.25);
        assert_eq!(t.landed, Some(0.75));
        t.follow(3, 1., 0.25);
        assert_eq!((t.landed, t.from_below), (None, true));
        t.shift_front(2);
        assert_eq!(t.top, 1);
        assert_eq!(t.laid.get(&2), Some(&2.));
        assert_eq!(t.laid.get(&4), Some(&1.42));
    }

    #[test]
    fn tile_snap_and_pages_past_avoid_seams_and_track_tall_strips() {
        let r0 = super::images::TileRect { x: 0, y: 0, w: 720, h: 1535, tex_w: 720, tex_h: 1536 };
        let r1 = super::images::TileRect { x: 0, y: 1535, w: 720, h: 1535, tex_w: 720, tex_h: 1535 };
        let (_, y0, _, h0) = super::snap_tile_bounds(r0, 1.25, 1.25, 1.5);
        let (_, y1, _, _) = super::snap_tile_bounds(r1, 1.25, 1.25, 1.5);
        assert!(y0 + h0 >= y1 + (1. / 1.5) - 1e-4, "interior seam overlaps by >= 1 device px");
        assert!((super::pages_past(&[(-200., 1800.)], true, 800.) - (200. / 1200.)).abs() < 0.001);
        assert!((super::pages_past(&[(-1200., 800.)], true, 800.) - 1.0).abs() < 0.001);
        assert_eq!(super::pages_past(&[(0., 600.)], true, 800.), 1.0);
        assert!((super::vertical_raw_ratio((1600, 800), true, false, (1280., 800.)) - 2.0).abs() < 0.001);
        assert!((super::vertical_raw_ratio((1600, 800), false, true, (600., 1200.)) - 2.0).abs() < 0.001);
    }

    #[test]
    fn ocr_screen_rect_maps_and_clamps_to_page_bounds() {
        let page = gpui::Bounds::new(gpui::point(gpui::px(100.), gpui::px(50.)), gpui::size(gpui::px(400.), gpui::px(600.)));
        assert_eq!(super::ocr_screen_rect_to_norm(gpui::point(gpui::px(100.), gpui::px(50.)), gpui::point(gpui::px(104.), gpui::px(54.)), page), None);
        let r = super::ocr_screen_rect_to_norm(gpui::point(gpui::px(200.), gpui::px(200.)), gpui::point(gpui::px(600.), gpui::px(500.)), page).unwrap();
        assert!((r[0] - 0.25).abs() < 0.001);
        assert!((r[1] - 0.25).abs() < 0.001);
        assert!((r[2] - 0.75).abs() < 0.001);
        assert!((r[3] - 0.5).abs() < 0.001);
    }
}

