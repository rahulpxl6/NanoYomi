//! Only pages near the reading position stay decoded, in both modes.
//! Pages come through the extension, so its own image handling (decryption, unscrambling) applies.

use crate::images::{self, ImageCache, Picture, picture_size};
use crate::input::TextInput;
use crate::page_cache;
use crate::store::{Progress, ReaderPrefs, Store, now_ms};
use crate::{Source, drop_images, pill, theme};
use gpui::{
    Animation, AnimationExt, AnyElement, App, AppContext, Bounds, Context, DispatchPhase, Entity, EventEmitter, FocusHandle, InteractiveElement, IntoElement,
    KeyDownEvent, ListAlignment, ListOffset, ListState, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ObjectFit, ParentElement, Pixels, Point, Render, ScrollEvent, ScrollStrategy, SharedString, Size, StatefulInteractiveElement, Styled, StyledImage,
    UniformListScrollHandle, Window, canvas, div, img, list, point, prelude::FluentBuilder, px, relative, rgb,
    uniform_list, LineCap, PathBuilder, PathStyle, StrokeOptions,
};
use serde_json::{Value, json};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

/// Webtoons read better as a column than stretched across a wide window.
const COLUMN_MAX: f32 = 900.;
const KEY_STEP: f32 = 120.;
const WHEEL_STEP: f32 = 80.;
const ZOOM_MIN: f32 = 0.5;
const ZOOM_MAX: f32 = 3.;
const ZOOM_STEP: f32 = 0.25;
/// A page's height divided by its width until its header or pixels are measured.
const PAGE_RATIO: f32 = 1.42;
/// How long one page may take before it's given up on.
const PAGE_TIMEOUT: Duration = Duration::from_secs(45);
/// How many pages download at once.
const PARALLEL: usize = 3;
const RETRY_AFTER: Duration = Duration::from_secs(3);
/// Held until the host reports progress.
const NO_PROGRESS: u8 = u8::MAX;
pub const PAGE_GAPS: [(u32, &str); 4] = [(0, "None"), (8, "Small"), (16, "Medium"), (24, "Large")];
pub const READER_BGS: [(&str, &str); 6] = [("", "Theme"), ("black", "Black"), ("dark", "Dark"), ("white", "White"), ("paper", "Paper"), ("auto", "Auto")];
pub const READER_SCALES: [(&str, &str); 4] = [("", "Screen"), ("width", "Width"), ("height", "Height"), ("original", "100%")];
pub const COLUMN_WIDTHS: [(u32, &str); 5] = [(700, "700"), (0, "900"), (1100, "1100"), (1400, "1400"), (9999, "Full")];
pub const BRIGHTNESS_LEVELS: [(u32, &str); 4] = [(0, "100%"), (85, "85%"), (70, "70%"), (55, "55%")];
pub const READER_TINTS: [(&str, &str); 4] = [("", "None"), ("warm", "Warm"), ("grayscale", "Gray"), ("invert", "Invert")];
pub const TAP_ZONES: [(&str, &str); 3] = [("", "Standard"), ("kindle", "Kindle"), ("none", "Off")];
pub const AUTO_SCROLL_SPEEDS: [(u32, &str); 4] = [(35, "Slow"), (0, "Normal"), (110, "Fast"), (170, "Faster")];

fn resolved_column_w(pref: u32) -> f32 {
    match pref {
        0 => COLUMN_MAX,
        9999 => 100_000.,
        n => n as f32,
    }
}

fn resolved_scroll_speed(pref: u32) -> f32 {
    if pref == 0 { 65. } else { pref as f32 }
}

fn bg_from_pref(pref: &str, auto_bg: Option<u32>) -> u32 {
    match pref {
        "black" => 0x000000,
        "dark" => 0x1F1F22,
        "white" => 0xFFFFFF,
        "paper" => 0xF4ECD8,
        "auto" => auto_bg.unwrap_or_else(theme::bg),
        _ => theme::bg(),
    }
}

fn fit_with_scale((w, h): (u32, u32), viewport: Size<Pixels>, scale: &str) -> f32 {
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
enum Menu {
    Chapters,
    Layout,
    Keys,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Segment {
    chapter: usize,
    start: usize,
    len: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StripEntry {
    Page(usize),
    Divider(usize),
    Footer,
}

fn strip_len(segments: &[Segment]) -> usize {
    let total_pages: usize = segments.iter().map(|s| s.len).sum();
    if total_pages == 0 && segments.is_empty() {
        return 0;
    }
    total_pages + segments.len().saturating_sub(1) + 1
}

fn strip_entry(segments: &[Segment], item_ix: usize) -> StripEntry {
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

fn page_to_strip_ix(segments: &[Segment], page_ix: usize) -> usize {
    for (k, seg) in segments.iter().enumerate() {
        if page_ix >= seg.start && page_ix < seg.start + seg.len {
            return page_ix + k;
        }
    }
    page_ix + segments.len().saturating_sub(1)
}

fn strip_to_page_ix(segments: &[Segment], item_ix: usize) -> usize {
    let total_pages: usize = segments.iter().map(|s| s.len).sum();
    match strip_entry(segments, item_ix) {
        StripEntry::Page(p) => p,
        StripEntry::Divider(k) => segments[k].start,
        StripEntry::Footer => total_pages.saturating_sub(1),
    }
}

/// How the vertical strip moves, tracked in page indices and column-width units.
#[derive(Default)]
struct Track {
    top: usize,
    offset: f32,
    /// Current rendered column width in logical px, so zoom/resize isn't mistaken for scrolling.
    col: f32,
    back: f32,
    /// The top page was entered from its end while scrolling up.
    from_below: bool,
    /// How far down the top page the scrubber landed (0..=1), held while that page finishes loading.
    landed: Option<f32>,
    /// True after scrolling up past slack.
    up: bool,
    /// Ratio each page was last laid out with.
    laid: HashMap<usize, f32>,
}

impl Track {
    fn follow(&mut self, top: usize, offset: f32, slack: f32) {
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

    fn land(&mut self, top: usize, offset: f32, slack: f32, part: f32, ratio: f32) {
        self.follow(top, offset, slack);
        self.from_below = false;
        self.landed = Some(part.clamp(0., 1.));
        self.laid.insert(top, ratio);
    }

    /// How far to shift the scroll offset to keep a page's bottom edge in place when it grows.
    fn hold(&self, ratio: f32) -> f32 {
        let laid = self.laid.get(&self.top).copied().unwrap_or(ratio);
        if self.from_below { ratio - laid } else { 0. }
    }

    fn shift_front(&mut self, drop_pages: usize) {
        self.top = self.top.saturating_sub(drop_pages);
        shift_map(&mut self.laid, drop_pages);
    }
}

fn shift_set(set: &mut HashSet<usize>, drop: usize) {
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

fn shift_map<V>(map: &mut HashMap<usize, V>, drop: usize) {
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

fn vertical_raw_ratio((w, h): (u32, u32), split_wide: bool, rotate_wide: bool, viewport: (f32, f32)) -> f32 {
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
fn pages_past(spans: &[(f32, f32)], last: bool, view: f32) -> f32 {
    let Some(&(top, bottom)) = spans.first() else { return 0. };
    if last && spans.len() == 1 {
        let max_scroll = (bottom - top - view).max(0.);
        return if max_scroll <= 1. { 1. } else { (-top / max_scroll).clamp(0., 1.) };
    }
    let h = (bottom - top).max(1.);
    (-top / h).clamp(0., 1.)
}

/// Device-pixel snaps a tile rect and adds at least 1 device pixel of opaque gutter overlap when upscaling.
fn snap_tile_bounds(r: images::TileRect, sx: f32, sy: f32, dev_scale: f32) -> (f32, f32, f32, f32) {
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

pub struct Reader {
    source: Source,
    cache: Entity<ImageCache>,
    store: Entity<Store>,
    manga: Value,
    chapters: Arc<Vec<Value>>,
    duplicates: Vec<bool>,
    warmed: HashSet<usize>,
    warming: HashSet<usize>,
    held_keys: HashSet<String>,
    queued_ahead: HashSet<usize>,
    chapter: usize,
    pages: Vec<Value>,
    page: usize,
    mode: Mode,
    /// Paged mode turns right to left: the left arrow and left side go forward.
    rtl: bool,
    /// Paged mode shows two portrait pages side by side when available.
    double_page: bool,
    /// "", "single", "double", or "auto".
    page_layout: String,
    rotate_wide: bool,
    /// Suppresses the next tap-zone/strip click after a double-click zoom toggle or drag-pan.
    suppress_click_at: Option<Instant>,
    /// Active click-and-drag pan gesture: `(start_mouse, start_pan, moved_past_threshold)`.
    drag_pan: Option<(Point<Pixels>, Point<f32>, bool)>,
    /// Boundary page previews for adjacent chapters (chapter index -> decoded small thumbnail).
    adj_previews: HashMap<usize, Picture>,
    adj_fetching: HashSet<usize>,
    adj_retry_after: HashMap<usize, (Instant, u8)>,
    preview_gen: u64,
    preview_cancel: Arc<std::sync::atomic::AtomicU64>,
    /// Guided panel-by-panel reading mode (YACReader-style).
    panel_mode: bool,
    panel_idx: usize,
    panel_boxes: HashMap<usize, Vec<[f32; 4]>>,
    /// Header-probed source `(w, h)` keyed by page key, used to budget in-flight prefetches and detect wide spreads.
    raw_sizes: HashMap<String, (u32, u32)>,
    /// True while the user is actively moving backward/up through pages.
    reading_up: bool,
    /// Shared cancel counter mirrored from `generation` so queued decodes skip instantly when stale.
    cancel_gen: Arc<std::sync::atomic::AtomicU64>,
    /// On-device Windows Media OCR & Yomitan lookup drawer.
    ocr_open: bool,
    ocr_loading: bool,
    ocr_text: String,
    ocr_err: String,
    ocr_warning: String,
    ocr_used_lang: String,
    ocr_anki: Option<u64>,
    ocr_anki_checked_at: Option<Instant>,
    ocr_selecting: bool,
    ocr_drag: Option<(Point<Pixels>, Point<Pixels>)>,
    ocr_crop: Option<[f32; 4]>,
    ocr_input: Entity<TextInput>,
    layout_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    ocr_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    bar_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    scrubber_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pending_touches: std::cell::RefCell<Vec<String>>,
    touch_flush_armed: std::cell::Cell<bool>,
    zoom_save_gen: u64,
    /// Double mode shows the first page alone, which moves every pair after it by one.
    shift_pages: bool,
    /// Space in px between side-by-side pages (double mode) and stacked pages (vertical mode).
    page_gap: u32,
    bg_mode: String,
    scale_mode: String,
    column_w: u32,
    crop_borders: bool,
    split_wide: bool,
    split_step: bool,
    side_padding: u32,
    warm_strength: u32,
    layout_tab: usize,
    per_series: bool,
    session_start: Instant,
    session_pages: u64,
    session_chapters: u64,
    last_page_tracked: (usize, usize),
    auto_bg: Option<u32>,
    auto_bg_page: usize,
    auto_scrolling: bool,
    auto_scroll_at: Instant,
    auto_scroll_acc: f32,
    chapter_search: Entity<TextInput>,
    chapter_query: String,
    downloaded: HashSet<String>,
    strip: ListState,
    track: Track,
    /// Decoded/measured `(w, h)` keyed by full page key so aspect ratios survive cache eviction.
    sizes: HashMap<String, (u32, u32)>,
    scrub_at: f32,
    inflight: HashSet<usize>,
    /// Pages that failed. They're retried when the reader moves.
    failed: HashSet<usize>,
    /// Pages already fetched since the reader last moved
    fetched: HashSet<usize>,
    /// Pages already retried once since the reader last moved.
    retried: HashSet<usize>,
    /// Percent of each requested page that has arrived.
    loading: HashMap<usize, Arc<AtomicU8>>,
    /// Bumped on chapter or mode change so late results get dropped.
    generation: u64,
    viewport: Size<Pixels>,
    scale: f32,
    status: SharedString,
    focus: FocusHandle,
    /// The overlay shows until `chrome_until`. `chrome_gen` cancels old hide timers.
    chrome: bool,
    chrome_hover: bool,
    chrome_until: Instant,
    chrome_gen: u64,
    last_clock: String,
    scrubbing: bool,
    menu: Option<Menu>,
    chapter_scroll: UniformListScrollHandle,
    glide: f32,
    glide_at: Instant,
    /// Mac windows can be fullscreen independently of the reader; Windows/Linux always leave on close.
    stay_fullscreen: bool,
    refit: bool,
    decoded_for: Size<Pixels>,
    resize_gen: u64,
    last_effective_dbl: bool,
    /// Page zoom, apart from the app's own
    zoom: f32,
    /// This series' remembered zoom, or `None` for the default (100%).
    own_zoom: Option<f32>,
    /// How far the zoomed page's centre sits from the window's centre
    pan: Point<f32>,
    shown: (usize, usize),
    /// The zoom pages are decoded for, and the ones still waiting to be redone for it
    decoded_zoom: f32,
    stale: HashSet<usize>,
    zoom_gen: u64,
    /// Why the browser didn't open, until the next chapter.
    notice: Option<SharedString>,
    /// The toolbar's right edge when last drawn.
    bar_right: Rc<Cell<f32>>,
    segments: Vec<Segment>,
    /// Chapter URLs already marked read (or confirmed read) in this session so
    /// Vertical mode's render pass doesn't call `store.update` at 60 Hz.
    marked_urls: HashSet<String>,
    strip_gen: u64,
    next_loading: bool,
    next_failed: Option<SharedString>,
    next_empty: bool,
    store_smart_scale: bool,
}

impl EventEmitter<ReaderEvent> for Reader {}

impl Drop for Reader {
    fn drop(&mut self) {
        self.cancel_gen.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.preview_cancel.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let previews: Vec<_> = self.adj_previews.drain().flat_map(|(_, p)| p.to_vec()).collect();
        crate::queue_drop_images(previews);
        page_cache::clear_incognito();
        crate::discord::clear();
    }
}

impl Reader {
    #[allow(clippy::too_many_arguments, reason = "Reader::new decomposition is tracked in L4.2.7")]
    pub fn new(
        source: Source,
        cache: Entity<ImageCache>,
        store: Entity<Store>,
        manga: Value,
        chapters: Arc<Vec<Value>>,
        index: usize,
        page: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let prefs = store.read(cx).prefs().clone();
        let override_p = store
            .read(cx)
            .get(&source.id, manga["url"].as_str().unwrap_or_default())
            .and_then(|s| s.reader.clone())
            .filter(|r| !r.is_empty());
        let per_series = override_p.as_ref().is_some_and(|r| !r.layout_is_empty());
        let ov = override_p.unwrap_or_default();
        let own_zoom = ov.zoom.filter(|z| z.is_finite()).map(|z| z.clamp(ZOOM_MIN, ZOOM_MAX));
        let zoom = own_zoom.unwrap_or(1.);
        let mode = if crate::demo_mode() == "vertical" {
            Mode::Vertical
        } else {
            match ov.mode.as_str() {
                "vertical" => Mode::Vertical,
                "ltr" | "rtl" => Mode::Paged,
                _ if prefs.auto_webtoon && is_webtoon(&manga) => Mode::Vertical,
                _ if prefs.vertical_reader => Mode::Vertical,
                _ => Mode::Paged,
            }
        };
        let rtl = match ov.mode.as_str() {
            "rtl" => true,
            "ltr" => false,
            _ => prefs.right_to_left,
        };
        let double_page = ov.double_page.unwrap_or(prefs.double_page);
        let page_layout = if !ov.page_layout.is_empty() {
            ov.page_layout.clone()
        } else if ov.double_page.is_some() {
            if double_page { "double".into() } else { "single".into() }
        } else {
            prefs.reader_page_layout.clone()
        };
        let rotate_wide = ov.rotate_wide.unwrap_or(prefs.reader_rotate_wide);
        let shift_pages = ov.shift_pages.unwrap_or(prefs.shift_pages);
        let page_gap = ov.page_gap.unwrap_or(prefs.page_gap);
        let bg_mode = if ov.bg.is_empty() { prefs.reader_bg } else { ov.bg };
        let scale_mode = if ov.scale.is_empty() { prefs.reader_scale } else { ov.scale };
        let column_w = ov.column_w.unwrap_or(prefs.reader_column_w);
        let crop_borders = ov.crop_borders.unwrap_or(prefs.reader_crop_borders);
        let split_wide = ov.split_wide.unwrap_or(prefs.reader_split_wide);
        let side_padding = ov.side_padding.unwrap_or(prefs.reader_side_padding);
        let warm_strength = ov.warm_strength.unwrap_or(prefs.reader_warm_strength);
        let downloaded = crate::downloads::downloaded(&source, manga["title"].as_str().unwrap_or_default());
        let chapter_search = cx.new(|cx| TextInput::new("Search chapters…", cx));
        let ocr_input = cx.new(|cx| {
            let mut t = TextInput::new("No text detected yet.", cx);
            t.icon = false;
            t.multiline = true;
            t.lines_shown = 6;
            t.read_only = true;
            t
        });
        cx.observe(&chapter_search, |this, input, cx| {
            let q = input.read(cx).text.trim().to_lowercase();
            if q != this.chapter_query {
                this.chapter_query = q;
                cx.notify();
            }
        })
        .detach();
        let initial_vp = crate::titlebar::viewport(window);
        let last_effective_dbl = mode == Mode::Paged && effective_double_for(&page_layout, double_page, initial_vp);
        let mut this = Reader {
            source,
            cache,
            store,
            manga,
            warmed: HashSet::new(),
            warming: HashSet::new(),
            held_keys: HashSet::new(),
            queued_ahead: HashSet::new(),
            duplicates: skipped_releases(&chapters, index, prefs.reader_skip_duplicates),
            chapters,
            chapter: index,
            pages: vec![],
            page: 0,
            mode,
            rtl,
            double_page,
            page_layout,
            rotate_wide,
            suppress_click_at: None,
            drag_pan: None,
            adj_previews: HashMap::new(),
            adj_fetching: HashSet::new(),
            adj_retry_after: HashMap::new(),
            preview_gen: 0,
            preview_cancel: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            panel_mode: false,
            panel_idx: 0,
            panel_boxes: HashMap::new(),
            raw_sizes: HashMap::new(),
            reading_up: false,
            cancel_gen: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            ocr_open: false,
            ocr_loading: false,
            ocr_text: String::new(),
            ocr_err: String::new(),
            ocr_warning: String::new(),
            ocr_used_lang: String::new(),
            ocr_anki: None,
            ocr_anki_checked_at: None,
            ocr_selecting: false,
            ocr_drag: None,
            ocr_crop: None,
            ocr_input,
            layout_bounds: Rc::default(),
            ocr_bounds: Rc::default(),
            bar_bounds: Rc::default(),
            scrubber_bounds: Rc::default(),
            pending_touches: std::cell::RefCell::new(Vec::new()),
            touch_flush_armed: std::cell::Cell::new(false),
            zoom_save_gen: 0,
            shift_pages,
            page_gap,
            bg_mode,
            scale_mode,
            column_w,
            crop_borders,
            split_wide,
            split_step: false,
            side_padding,
            warm_strength,
            layout_tab: 0,
            per_series,
            session_start: Instant::now(),
            session_pages: 0,
            session_chapters: 0,
            last_page_tracked: (index, page),
            auto_bg: None,
            auto_bg_page: usize::MAX,
            auto_scrolling: false,
            auto_scroll_at: Instant::now(),
            auto_scroll_acc: 0.,
            chapter_search,
            chapter_query: String::new(),
            downloaded,
            segments: vec![],
            marked_urls: HashSet::new(),
            strip_gen: 0,
            next_loading: false,
            next_failed: None,
            next_empty: false,
            store_smart_scale: prefs.reader_smart_scale,
            strip: ListState::new(0, ListAlignment::Top, px(1500.)),
            track: Track::default(),
            sizes: HashMap::new(),
            scrub_at: 0.,
            inflight: HashSet::new(),
            failed: HashSet::new(),
            fetched: HashSet::new(),
            retried: HashSet::new(),
            loading: HashMap::new(),
            generation: 0,
            viewport: initial_vp,
            scale: window.scale_factor(),
            status: "".into(),
            notice: None,
            bar_right: Rc::default(),
            focus,
            chrome: false,
            chrome_hover: false,
            chrome_until: Instant::now(),
            chrome_gen: 0,
            last_clock: String::new(),
            scrubbing: false,
            menu: None,
            chapter_scroll: UniformListScrollHandle::new(),
            glide: 0.,
            glide_at: Instant::now(),
            stay_fullscreen: cfg!(target_os = "macos") && window.is_fullscreen(),
            refit: false,
            decoded_for: initial_vp,
            resize_gen: 0,
            last_effective_dbl,
            zoom,
            own_zoom,
            pan: point(0., 0.),
            shown: (usize::MAX, 0),
            decoded_zoom: zoom.max(1.),
            stale: HashSet::new(),
            zoom_gen: 0,
        };
        if this.store.read(cx).prefs().reader_fullscreen && !window.is_fullscreen() {
            window.toggle_fullscreen();
            this.refit = true;
        }
        this.start_hud_clock_timer(cx);
        this.show_chrome(Duration::from_secs(1), cx);
        this.open_chapter(index, page, cx);
        if crate::demo().is_some() {
            this.run_demo(window, cx);
        }
        this
    }

    fn show_chrome(&mut self, for_: Duration, cx: &mut Context<Self>) {
        self.chrome = true;
        self.chrome_until = Instant::now() + for_;
        self.schedule_hide(cx);
    }

    pub fn window_title(&self) -> String {
        let manga = self.manga["title"].as_str().unwrap_or_default().trim();
        let chapter = self.chapters.get(self.chapter).and_then(|c| c["name"].as_str()).unwrap_or_default().trim();
        match (manga.is_empty(), chapter.is_empty()) {
            (false, false) => format!("{manga} — {chapter}"),
            (false, true) => manga.to_string(),
            (true, false) => chapter.to_string(),
            (true, true) => String::new(),
        }
    }

    fn bump_preview_gen(&mut self) -> u64 {
        self.preview_gen += 1;
        self.preview_cancel.store(self.preview_gen, std::sync::atomic::Ordering::Relaxed);
        self.preview_gen
    }

    pub fn release_previews(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        self.bump_preview_gen();
        self.adj_fetching.clear();
        self.adj_retry_after.clear();
        let old: Vec<_> = self.adj_previews.drain().flat_map(|(_, p)| p.to_vec()).collect();
        drop_images(cx, window, old);
    }

    fn strip_pos(&self, page_ix: usize) -> usize {
        page_to_strip_ix(&self.segments, page_ix)
    }

    fn page_index_of(&self, chapter_idx: usize, local_idx: usize) -> Option<usize> {
        let seg = self.segments.iter().find(|s| s.chapter == chapter_idx)?;
        (local_idx < seg.len).then_some(seg.start + local_idx)
    }

    fn set_raw_size(&mut self, i: usize, size: (u32, u32), cx: &mut Context<Self>) {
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

    fn set_size(&mut self, i: usize, size: (u32, u32), cx: &mut Context<Self>) {
        if i >= self.pages.len() {
            return;
        }
        if self.sizes.insert(self.key(i), size) != Some(size) && self.mode == Mode::Vertical {
            let sx = self.strip_pos(i);
            self.strip.remeasure_items(sx..sx + 1);
            cx.notify();
        }
    }

    fn ratio(&self, i: usize) -> f32 {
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

    fn landing(&self, i: usize, part: f32) -> f32 {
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
    fn track_strip(&mut self) {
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

    fn vertical_progress(&self) -> f32 {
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

    /// Keeps only `prev 1 + active + next 1` segments in Vertical mode so long marathons stay bounded in RAM and `ListState`.
    /// Returns the number of pages dropped from the front so callers can shift cached page indices.
    fn evict_old_segments(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) -> usize {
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

    pub fn leave_fullscreen(&self, window: &mut Window) {
        if !self.stay_fullscreen && window.is_fullscreen() {
            window.toggle_fullscreen();
        }
    }

    fn effective_double_page(&self) -> bool {
        effective_double_for(&self.page_layout, self.double_page, self.viewport)
    }

    fn effective_dbl(&self) -> bool {
        self.mode == Mode::Paged && self.effective_double_page()
    }

    fn zoom_bounds(&self, cx: &App) -> (bool, f32, f32) {
        let prefs = self.store.read(cx).prefs();
        if self.mode == Mode::Vertical && prefs.reader_disable_vertical_zoom {
            return (true, 1., 1.);
        }
        let min_z = if prefs.reader_disable_zoom_out { 1. } else { ZOOM_MIN };
        let max_z = if prefs.reader_disable_zoom_in { 1. } else { ZOOM_MAX };
        (prefs.reader_disable_zoom_in && prefs.reader_disable_zoom_out, min_z, max_z)
    }

    fn should_suppress_click(&mut self) -> bool {
        self.suppress_click_at
            .take()
            .is_some_and(|at| at.elapsed() < Duration::from_millis(450))
    }

    fn persist_series_zoom(&self, zoom: Option<f32>, cx: &mut Context<Self>) {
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

    fn schedule_persist_series_zoom(&mut self, zoom: Option<f32>, cx: &mut Context<Self>) {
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

    fn schedule_zoom_sharpen(&mut self, cx: &mut Context<Self>) {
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

    fn apply_zoom(&mut self, zoom: f32, anchor: Option<Point<Pixels>>, cx: &mut Context<Self>) {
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

    fn set_zoom(&mut self, zoom: f32, cx: &mut Context<Self>) {
        self.set_zoom_at(zoom, None, cx);
    }

    fn set_zoom_at(&mut self, zoom: f32, anchor: Option<Point<Pixels>>, cx: &mut Context<Self>) {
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

    fn reset_zoom(&mut self, cx: &mut Context<Self>) {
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

    fn trigger_refit(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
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

    fn start_hud_clock_timer(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(15)).await;
                let keep_going = this.update(cx, |this, cx| {
                    let prefs = this.store.read(cx).prefs();
                    if !prefs.reader_hud || this.chrome || this.menu.is_some() || this.scrubbing {
                        return;
                    }
                    let fmt = if prefs.time_format.is_empty() { "24h" } else { prefs.time_format.as_str() };
                    let now_clock = crate::manga::format_clock(now_ms(), fmt);
                    if now_clock != this.last_clock {
                        this.last_clock = now_clock;
                        cx.notify();
                    }
                });
                if keep_going.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn base_page_key(&self, i: usize) -> String {
        let s = self.segment(i);
        let url = self.chapters.get(s.chapter).and_then(|c| c["url"].as_str()).unwrap_or_default();
        format!("page:{:?}:{}#{}", self.mode, url, i - s.start)
    }

    fn peek_page(&self, key: &str, cx: &mut Context<Self>) -> Option<Picture> {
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

    fn current_page_bounds(&self, cx: &App) -> (f32, f32) {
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

    fn showing_pair_ro(&self, cx: &App) -> bool {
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

    fn point_in_chrome(&self, pos: Point<Pixels>) -> bool {
        self.bar_bounds.get().is_some_and(|b| b.contains(&pos))
            || self.scrubber_bounds.get().is_some_and(|b| b.contains(&pos))
            || self.layout_bounds.get().is_some_and(|b| b.contains(&pos))
            || self.ocr_bounds.get().is_some_and(|b| b.contains(&pos))
    }

    /// Cmd or Ctrl with the wheel zooms around the cursor, and otherwise the wheel moves around a zoomed page.
    fn on_wheel(&mut self, ev: &ScrollEvent, cx: &mut Context<Self>) {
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

    fn glide_by(&mut self, dy: f32, cx: &mut Context<Self>) {
        let now = Instant::now();
        if self.glide == 0. || now.duration_since(self.glide_at) > crate::glide::LOST {
            self.glide = 0.;
            self.glide_at = now;
        }
        self.glide = crate::glide::add(self.glide, dy);
        cx.notify();
    }

    fn extend_chrome(&mut self, cx: &mut Context<Self>) {
        if self.chrome {
            self.chrome_until = self.chrome_until.max(Instant::now()) + Duration::from_secs(5);
            self.schedule_hide(cx);
        }
    }

    fn toggle_chrome(&mut self, cx: &mut Context<Self>) {
        if let Some(menu) = self.menu {
            self.toggle_menu(menu, cx);
        } else if self.chrome {
            self.chrome = false;
            self.chrome_gen += 1;
            cx.notify();
        } else {
            self.show_chrome(Duration::from_secs(5), cx);
        }
    }

    fn schedule_hide(&mut self, cx: &mut Context<Self>) {
        self.chrome_gen += 1;
        let (generation, until) = (self.chrome_gen, self.chrome_until);
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(until.saturating_duration_since(Instant::now())).await;
            let _ = this.update(cx, |this, cx| {
                if this.chrome_gen == generation {
                    this.chrome = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn bump_generation(&mut self) -> u64 {
        self.generation += 1;
        self.cancel_gen.store(self.generation, std::sync::atomic::Ordering::Relaxed);
        self.generation
    }

    fn cancel_token(&self, generation: u64) -> images::CancelToken {
        images::CancelToken::Shared(self.cancel_gen.clone(), generation)
    }

    fn next_up(&self) -> usize {
        if self.reading_up && self.page > 0 {
            self.page - 1
        } else {
            self.page + 1
        }
    }

    fn key(&self, i: usize) -> String {
        let s = self.segment(i);
        let url = self.chapters.get(s.chapter).and_then(|c| c["url"].as_str()).unwrap_or_default();
        let dbl = self.effective_dbl();
        let flags = page_key_flags(self.mode, dbl, self.split_wide, self.rotate_wide, self.rtl, i == self.page && self.split_step);
        format!("page:{:?}:{}#{}{flags}", self.mode, url, i - s.start)
    }

    fn segment(&self, i: usize) -> Segment {
        self.segments
            .iter()
            .rev()
            .find(|s| i >= s.start)
            .copied()
            .unwrap_or(Segment {
                chapter: self.chapter,
                start: 0,
                len: self.pages.len(),
            })
    }

    fn column_width(&self) -> f32 {
        let vw = f32::from(self.viewport.width);
        let pad_factor = 1.0 - (self.side_padding.min(20) as f32 * 2.0 / 100.0);
        let capped = (vw * pad_factor).min(resolved_column_w(self.column_w));
        if self.store_smart_scale && vw > 1280. {
            // Keep ultra-wide vertical manhwa columns balanced instead of stretching edge-to-edge.
            capped.min((vw * 0.62).clamp(780., 1180.))
        } else {
            capped
        }
    }

    fn save_layout_pref(&self, cx: &mut Context<Self>, global: impl FnOnce(&mut crate::store::Prefs), local: impl FnOnce(&mut ReaderPrefs)) {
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

    fn toggle_per_series(&mut self, cx: &mut Context<Self>) {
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

    fn set_bg_mode(&mut self, bg: &str, cx: &mut Context<Self>) {
        self.bg_mode = bg.to_string();
        self.auto_bg_page = usize::MAX;
        let (p_val, r_val) = (self.bg_mode.clone(), self.bg_mode.clone());
        self.save_layout_pref(cx, move |p| p.reader_bg = p_val, move |r| r.bg = r_val);
        cx.notify();
    }

    fn set_scale_mode(&mut self, scale: &str, cx: &mut Context<Self>) {
        self.scale_mode = scale.to_string();
        let (p_val, r_val) = (self.scale_mode.clone(), self.scale_mode.clone());
        self.save_layout_pref(cx, move |p| p.reader_scale = p_val, move |r| r.scale = r_val);
        cx.notify();
    }

    fn set_column_w(&mut self, w: u32, window: &mut Window, cx: &mut Context<Self>) {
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

    fn set_tint(&mut self, tint: &str, window: &mut Window, cx: &mut Context<Self>) {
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

    fn toggle_auto_scroll(&mut self, cx: &mut Context<Self>) {
        if self.mode != Mode::Vertical {
            return;
        }
        self.auto_scrolling = !self.auto_scrolling;
        self.auto_scroll_at = Instant::now();
        self.auto_scroll_acc = 0.;
        cx.notify();
    }

    fn toggle_bookmark_chapter(&mut self, cx: &mut Context<Self>) {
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

    fn current_bookmarked(&self, cx: &App) -> bool {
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

    fn set_crop_borders(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.crop_borders = on;
        self.sizes.clear();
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

    fn set_split_wide(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.split_wide = on;
        self.split_step = false;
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

    fn set_rotate_wide(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.rotate_wide = on;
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

    fn set_page_layout(&mut self, layout: &str, window: &mut Window, cx: &mut Context<Self>) {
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
        self.trigger_refit(Some(window), cx);
    }

    fn set_side_padding(&mut self, pad: u32, window: &mut Window, cx: &mut Context<Self>) {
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

    fn set_warm_strength(&mut self, val: u32, cx: &mut Context<Self>) {
        self.warm_strength = val;
        self.save_layout_pref(cx, |p| p.reader_warm_strength = val, |r| r.warm_strength = Some(val));
        cx.notify();
    }

    /// `usize::MAX` opens the chapter at its last page.
    fn open_chapter(&mut self, index: usize, start: usize, cx: &mut Context<Self>) {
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

    fn adjacent(&self, from: usize, newer: bool, cx: &App) -> Option<usize> {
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

    fn download_ahead(&mut self, cx: &mut Context<Self>) {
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

    fn prev_chapter(&mut self, cx: &mut Context<Self>) {
        if let Some(i) = self.adjacent(self.chapter, false, cx) {
            self.open_chapter(i, 0, cx);
        }
    }

    /// Opens this chapter's page on the source's site, for its comments. The extension builds the link.
    fn open_in_browser(&mut self, cx: &mut Context<Self>) {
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
                    Ok(v) if v.as_str().is_some_and(|u| u.starts_with("http")) => {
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

    fn next_chapter(&mut self, cx: &mut Context<Self>) {
        if let Some(i) = self.adjacent(self.chapter, true, cx) {
            return self.open_chapter(i, 0, cx);
        }
        self.status = "You're on the latest chapter".into();
        cx.notify();
    }

    fn append_next_chapter(&mut self, cx: &mut Context<Self>) {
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

    fn window(&self) -> (usize, usize) {
        match self.mode {
            Mode::Paged if self.effective_double_page() => (2, 5),
            Mode::Paged => (1, 3),
            Mode::Vertical => (2, 5), // strips are shorter than pages and scroll faster
        }
    }

    fn window_for(&self, preload: u32) -> (usize, usize) {
        let ahead = if preload == 0 {
            self.window().1
        } else {
            preload as usize
        };
        (self.window().0, ahead)
    }

    fn page_size(&self, i: usize, cx: &Context<Self>) -> Option<(u32, u32)> {
        if i >= self.pages.len() {
            return None;
        }
        self.cache.read(cx).size_of(&self.key(i))
    }

    /// Whether `self.page` is paired side by side with `self.page + 1`.
    fn showing_pair(&self, cx: &Context<Self>) -> bool {
        self.mode == Mode::Paged
            && self.effective_double_page()
            && self.page + 1 < self.pages.len()
            && leads_pair(self.page, self.shift_pages, self.page_size(self.page, cx), self.page_size(self.page + 1, cx))
    }

    fn last_visible(&self, cx: &Context<Self>) -> usize {
        if self.showing_pair(cx) { self.page + 1 } else { self.page }
    }

    fn step_single(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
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
                self.split_step = true;
                self.pan = point(0., 0.);
                self.shown = (usize::MAX, 0);
                self.sync(Some(window), cx);
                return cx.notify();
            } else if delta < 0 && self.split_step {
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

    fn toggle_panel_mode(&mut self, cx: &mut Context<Self>) {
        self.panel_mode = !self.panel_mode;
        self.panel_idx = 0;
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

    fn ensure_panels_for(&mut self, page_ix: usize, cx: &mut Context<Self>) {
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
                        if e != "cancelled" {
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

    fn apply_active_panel_frame(&mut self, cx: &mut Context<Self>) {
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

    fn reset_ocr(&mut self, cx: &mut Context<Self>) {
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

    fn close_ocr_drawer(&mut self, cx: &mut Context<Self>) {
        self.ocr_open = false;
        self.ocr_selecting = false;
        self.ocr_drag = None;
        self.ocr_bounds.set(None);
        cx.notify();
    }

    fn refresh_anki_async(&mut self, cx: &mut Context<Self>) {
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

    fn ocr_page_rect(&self, cx: &App) -> Bounds<Pixels> {
        let (vw, vh) = (f32::from(self.viewport.width), f32::from(self.viewport.height));
        let (cw, ch) = self.current_page_bounds(cx);
        let left = (vw - cw) * 0.5 + self.pan.x;
        let top = (vh - ch) * 0.5 + self.pan.y;
        Bounds::new(point(px(left), px(top)), gpui::size(px(cw.max(1.)), px(ch.max(1.))))
    }

    fn run_ocr(&mut self, cx: &mut Context<Self>) {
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
                if let Err(e) = &res && e.starts_with("Decode image failed:") {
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

    fn go(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.pages.is_empty() {
            return;
        }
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

    /// Moves the pairing by one page, or moves it back.
    fn toggle_shift(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    fn set_page_gap(&mut self, gap: u32, cx: &mut Context<Self>) {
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

    fn cycle_page_gap(&mut self, cx: &mut Context<Self>) {
        self.set_page_gap(next_page_gap(self.page_gap), cx);
    }

    /// Which way the right arrow and the right side of the page turn.
    fn forward(&self) -> isize {
        if self.rtl { -1 } else { 1 }
    }

    /// Paged, left to right or right to left.
    fn set_direction(&mut self, rtl: bool, window: &mut Window, cx: &mut Context<Self>) {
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

    fn toggle_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    fn sync(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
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
    fn load_next(&mut self, cx: &mut Context<Self>) {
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

    /// Saving the position also puts the series in History.
    fn save_progress(&mut self, cx: &mut Context<Self>) {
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

    fn mark_finished(&mut self, last_on_screen: usize, cx: &mut Context<Self>) {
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

    fn decode_pixel_budget(&self) -> (f32, f32) {
        let scale = self.scale * self.decoded_zoom;
        match self.mode {
            Mode::Paged => (f32::from(self.viewport.width) * scale, f32::from(self.viewport.height) * scale),
            Mode::Vertical => (self.column_width() * scale, f32::INFINITY),
        }
    }

    fn decoded_bytes_for(&self, cache: &ImageCache, i: usize, (max_w, max_h): (f32, f32)) -> Option<usize> {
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

    fn fetch_page(&mut self, i: usize, cache_only: bool, cx: &mut Context<Self>) {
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
                if let Err(e) = &res && e != "cancelled" && e != "decode queue busy" {
                    page_cache::remove(&cache_key); // an error page, not an image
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
    fn retry_later(&mut self, i: usize, cx: &mut Context<Self>) {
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
    fn retry_page(&mut self, i: usize, cx: &mut Context<Self>) {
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

    fn request_adj_preview(&mut self, chapter_idx: usize, last_page: bool, cx: &mut Context<Self>) {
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

    fn toggle_double_tap_zoom(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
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

    fn scrub_to(&mut self, pos: Point<Pixels>, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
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

    fn scrubber(&self, cx: &mut Context<Self>) -> AnyElement {
        let seg = self.segment(self.page);
        let n = seg.len.max(1);
        let local_page = self.page.saturating_sub(seg.start);
        let vertical = self.mode == Mode::Vertical && !self.store.read(cx).prefs().reader_force_horizontal_seekbar;
        let is_v_mode = self.mode == Mode::Vertical;
        let (vw, vh) = (f32::from(self.viewport.width), f32::from(self.viewport.height));
        let length = if vertical { vh - f32::from(crate::u(72. + 112.)) } else { (vw * 0.6).min(f32::from(crate::u(640.))) };
        let step = dot_step(length, n);
        let flip = self.rtl && self.mode == Mode::Paged;
        let at_frac = |f: f32| relative(if flip { 1. - f.clamp(0., 1.) } else { f.clamp(0., 1.) });
        let at = |i: usize| at_frac(if n > 1 { i as f32 / (n - 1) as f32 } else { 0. });
        let active_frac = if is_v_mode {
            self.vertical_progress()
        } else if n > 1 {
            local_page as f32 / (n - 1) as f32
        } else {
            0.
        };
        let dot_at = |frac: f32, size: f32, color: u32| {
            let d = div().absolute().size(crate::u(size)).rounded_full().bg(rgb(color));
            let half = crate::u(-size / 2.);
            if vertical { d.top(at_frac(frac)).mt(half).left(relative(0.5)).ml(half) } else { d.left(at_frac(frac)).ml(half).top(relative(0.5)).mt(half) }
        };
        let rail = div().absolute().bg(rgb(theme::line()));
        let rail = if vertical { rail.top_0().bottom_0().left(relative(0.5)).w(px(2.)).ml(px(-1.)) } else { rail.left_0().right_0().top(relative(0.5)).h(px(2.)).mt(px(-1.)) };
        let fill_track = div().absolute().bg(rgb(theme::accent()));
        let fill_track = if vertical {
            fill_track.top_0().h(relative(active_frac)).left(relative(0.5)).w(px(2.)).ml(px(-1.))
        } else if flip {
            fill_track.right_0().w(relative(active_frac)).top(relative(0.5)).h(px(2.)).mt(px(-1.))
        } else {
            fill_track.left_0().w(relative(active_frac)).top(relative(0.5)).h(px(2.)).mt(px(-1.))
        };
        let last_shown = self.last_visible(cx).saturating_sub(seg.start).min(n.saturating_sub(1));
        let dots = (0..n).filter(|i| n > 1 && (i % step == 0 || *i == n - 1)).map(|i| {
            let f = i as f32 / (n - 1) as f32;
            let done = if is_v_mode { f <= active_frac + 0.001 } else { i <= last_shown };
            dot_at(f, 5., if done { theme::muted() } else { theme::line() })
        });
        let label = self.scrubbing.then(|| {
            let text = if is_v_mode {
                let target_local = ((self.scrub_at * n as f32).floor() as usize).min(n - 1);
                format!("{} / {} · {}%", target_local + 1, n, (self.scrub_at * 100.).round() as usize)
            } else if last_shown > local_page {
                format!("{}–{}", local_page + 1, last_shown + 1)
            } else {
                format!("{}", local_page + 1)
            };
            let l = div().absolute().font_family(crate::fonts::mono()).text_size(crate::u(12.)).text_color(rgb(theme::text())).bg(rgb(theme::surface())).px_1().rounded(crate::u(4.)).whitespace_nowrap().child(text);
            if vertical { l.right(crate::u(30.)).top(at_frac(active_frac)).mt(crate::u(-9.)) } else { l.bottom(crate::u(22.)).left(if is_v_mode { at_frac(active_frac) } else { at(local_page) }).ml(crate::u(-12.)) }
        });

        // Listening on the whole window keeps a drag going when the pointer leaves the bar.
        let entity = cx.entity().downgrade();
        let hit = canvas(|_, _, _| (), move |bounds, _, window, _| {
            let e = entity.clone();
            window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture && ev.button == MouseButton::Left && bounds.contains(&ev.position) {
                    crate::note_activity();
                    cx.stop_propagation(); // not a tap on the page underneath
                    let _ = e.update(cx, |r, cx| {
                        r.scrubbing = true;
                        r.scrub_to(ev.position, bounds, window, cx);
                    });
                }
            });
            let e = entity.clone();
            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture {
                    let _ = e.update(cx, |r, cx| {
                        if !r.scrubbing {
                            return;
                        }
                        if ev.pressed_button == Some(MouseButton::Left) {
                            r.scrub_to(ev.position, bounds, window, cx);
                        } else {
                            r.scrubbing = false;
                            r.show_chrome(Duration::from_secs(3), cx);
                        }
                    });
                }
            });
            window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture && ev.button == MouseButton::Left {
                    let _ = entity.update(cx, |r, cx| {
                        if r.scrubbing {
                            r.scrubbing = false;
                            cx.stop_propagation();
                            r.show_chrome(Duration::from_secs(3), cx);
                        }
                    });
                }
            });
        })
        .absolute()
        .size_full();

        let track = div().relative().child(rail).child(fill_track).children(dots).child(dot_at(active_frac, 13., theme::text())).children(label).child(hit);
        let track = if vertical { track.w(crate::u(20.)).h_full() } else { track.h(crate::u(20.)).w(px(length)) };
        let pad = crate::u(10.);
        let hover = cx.listener(|this, hovered: &bool, _, cx| {
            this.chrome_hover = *hovered;
            if *hovered {
                this.extend_chrome(cx);
            } else {
                this.auto_scroll_at = Instant::now();
            }
        });
        let scrubber_bounds = self.scrubber_bounds.clone();
        let bar = div()
            .id("scrubber")
            .relative()
            .child(
                canvas(
                    move |b, _, _| {
                        scrubber_bounds.set(Some(b));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .on_hover(hover)
            .flex()
            .p(pad)
            .rounded(crate::u(20.))
            .bg(theme::with_alpha(theme::surface(), 0xD8))
            .child(track);
        if vertical {
            bar.absolute().right(crate::u(16.)).top(crate::u(72.) - pad).bottom(crate::u(112.) - pad).into_any_element()
        } else {
            div().absolute().bottom(crate::u(84.)).left_0().right_0().flex().justify_center().child(bar).into_any_element()
        }
    }

    fn filtered_chapters(&self) -> Vec<usize> {
        let q = &self.chapter_query;
        (0..self.chapters.len())
            .filter(|&i| q.is_empty() || self.chapters[i]["name"].as_str().unwrap_or("").to_lowercase().contains(q.as_str()))
            .collect()
    }

    fn toggle_menu(&mut self, menu: Menu, cx: &mut Context<Self>) {
        self.menu = if self.menu == Some(menu) { None } else { Some(menu) };
        if self.menu != Some(Menu::Layout) {
            self.layout_bounds.set(None);
        }
        match self.menu {
            Some(Menu::Chapters) => {
                if let Some(pos) = self.filtered_chapters().iter().position(|&i| i == self.chapter) {
                    self.chapter_scroll.scroll_to_item(pos, ScrollStrategy::Center);
                }
            }
            Some(_) => {}
            None => self.show_chrome(Duration::from_secs(3), cx),
        }
        cx.notify();
    }

    fn layout_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let paged = self.mode == Mode::Paged;
        let prefs = self.store.read(cx).prefs();
        let options = || div().flex().flex_wrap().flex_none().gap(crate::u(2.));
        let reading = options()
            .child(option("ltr", "LTR", paged && !self.rtl).on_click(cx.listener(|this, _, window, cx| this.set_direction(false, window, cx))))
            .child(option("rtl", "RTL", paged && self.rtl).on_click(cx.listener(|this, _, window, cx| this.set_direction(true, window, cx))))
            .child(option("vertical", "Vertical", !paged).on_click(cx.listener(|this, _, window, cx| {
                if this.mode != Mode::Vertical {
                    this.toggle_mode(window, cx)
                }
            })));
        let dbl = self.effective_double_page();
        let auto_layout = self.page_layout == "auto";
        let pages = paged.then(|| {
            options()
                .child(option("single", "One", !auto_layout && !self.double_page).on_click(cx.listener(|this, _, window, cx| this.set_page_layout("single", window, cx))))
                .child(option("double", "Two", !auto_layout && self.double_page).on_click(cx.listener(|this, _, window, cx| this.set_page_layout("double", window, cx))))
                .child(option("auto", "Auto", auto_layout).on_click(cx.listener(|this, _, window, cx| this.set_page_layout("auto", window, cx))))
        });
        let gaps = (!paged || dbl).then(|| {
            options().children(PAGE_GAPS.map(|(gap, label)| option(label, label, self.page_gap == gap).on_click(cx.listener(move |this, _, _, cx| this.set_page_gap(gap, cx)))))
        });
        let shift = (paged && dbl).then(|| {
            let pick = |on: bool| {
                cx.listener(move |this, _: &gpui::ClickEvent, window, cx| {
                    if this.shift_pages != on {
                        this.toggle_shift(window, cx)
                    }
                })
            };
            options()
                .child(option("shift-off", "Off", !self.shift_pages).on_click(pick(false)))
                .child(option("shift-on", "On", self.shift_pages).on_click(pick(true)))
        });
        let scale = paged.then(|| {
            options().children(READER_SCALES.map(|(val, label)| {
                option(SharedString::from(format!("scale-{label}")), label, self.scale_mode == val).on_click(cx.listener(move |this, _, _, cx| this.set_scale_mode(val, cx)))
            }))
        });
        let col_w = (!paged).then(|| {
            options().children(COLUMN_WIDTHS.map(|(val, label)| {
                option(SharedString::from(format!("cw-{label}")), label, self.column_w == val).on_click(cx.listener(move |this, _, window, cx| this.set_column_w(val, window, cx)))
            }))
        });
        let bg_opts = options().children(READER_BGS.map(|(val, label)| {
            option(SharedString::from(format!("rbg-{label}")), label, self.bg_mode == val).on_click(cx.listener(move |this, _, _, cx| this.set_bg_mode(val, cx)))
        }));
        let bright_now = prefs.reader_brightness;
        let brightness = options().children(BRIGHTNESS_LEVELS.map(|(val, label)| {
            option(SharedString::from(format!("rb-{label}")), label, bright_now == val).on_click(cx.listener(move |this, _, _, cx| {
                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_brightness = val));
                cx.notify();
            }))
        }));
        let tint_now = prefs.reader_tint.clone();
        let tints = options().children(READER_TINTS.map(|(val, label)| {
            option(SharedString::from(format!("rt-{label}")), label, tint_now == val).on_click(cx.listener(move |this, _, window, cx| this.set_tint(val, window, cx)))
        }));
        let hud_on = prefs.reader_hud;
        let hud_opts = options()
            .child(option("hud-off", "Off", !hud_on).on_click(cx.listener(|this, _, _, cx| {
                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_hud = false));
                cx.notify();
            })))
            .child(option("hud-on", "On", hud_on).on_click(cx.listener(|this, _, _, cx| {
                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_hud = true));
                cx.notify();
            })));
        let speed_now = prefs.auto_scroll_speed;
        let scroll_speed = (!paged).then(|| {
            options().children(AUTO_SCROLL_SPEEDS.map(|(val, label)| {
                option(SharedString::from(format!("as-{label}")), label, speed_now == val).on_click(cx.listener(move |this, _, _, cx| {
                    this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.auto_scroll_speed = val));
                    cx.notify();
                }))
            }))
        });
        let per_series_opts = options()
            .child(option("ps-off", "Global", !self.per_series).on_click(cx.listener(|this, _, _, cx| {
                if this.per_series {
                    this.toggle_per_series(cx);
                }
            })))
            .child(option("ps-on", "This series", self.per_series).on_click(cx.listener(|this, _, _, cx| {
                if !this.per_series {
                    this.toggle_per_series(cx);
                }
            })));
        let row = |label: &'static str, key: &'static str, options: gpui::Div| {
            let badge = (!key.is_empty()).then(|| {
                div()
                    .px(crate::u(5.))
                    .rounded(crate::u(4.))
                    .border_1()
                    .border_color(rgb(theme::line()))
                    .font_family(crate::fonts::mono())
                    .text_size(crate::u(10.5))
                    .text_color(rgb(theme::muted()))
                    .child(key)
            });
            div()
                .min_h(crate::u(32.))
                .flex()
                .items_center()
                .justify_between()
                .gap(crate::u(14.))
                .child(div().flex().items_center().gap(crate::u(6.)).child(label).children(badge))
                .child(options)
        };
        let tab = self.layout_tab;
        let tabs = div()
            .flex()
            .gap(crate::u(4.))
            .p(crate::u(3.))
            .rounded(crate::u(9.))
            .bg(theme::with_alpha(theme::bg(), 0x80))
            .children(["Layout", "Colour", "Controls"].into_iter().enumerate().map(|(ti, lbl)| {
                let on = tab == ti;
                div()
                    .id(SharedString::from(format!("ltab-{ti}")))
                    .flex_1()
                    .py(crate::u(5.))
                    .rounded(crate::u(7.))
                    .flex()
                    .justify_center()
                    .text_size(crate::u(12.))
                    .font_weight(if on { gpui::FontWeight::SEMIBOLD } else { gpui::FontWeight::MEDIUM })
                    .cursor_pointer()
                    .when(on, |d| d.bg(rgb(theme::surface())).text_color(rgb(theme::text())))
                    .when(!on, |d| d.text_color(rgb(theme::muted())).hover(|s| s.text_color(rgb(theme::text()))))
                    .child(lbl)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.layout_tab = ti;
                        cx.notify();
                    }))
            }));
        let crop_opts = options()
            .child(option("crop-off", "Off", !self.crop_borders).on_click(cx.listener(|this, _, window, cx| this.set_crop_borders(false, window, cx))))
            .child(option("crop-on", "On", self.crop_borders).on_click(cx.listener(|this, _, window, cx| this.set_crop_borders(true, window, cx))));
        let split_opts = (!paged || !dbl).then(|| {
            options()
                .child(option("sw-off", "Off", !self.split_wide).on_click(cx.listener(|this, _, window, cx| this.set_split_wide(false, window, cx))))
                .child(option("sw-on", "On", self.split_wide).on_click(cx.listener(|this, _, window, cx| this.set_split_wide(true, window, cx))))
        });
        let rotate_opts = (!self.split_wide && (!paged || !dbl)).then(|| {
            options()
                .child(option("rw-off", "Off", !self.rotate_wide).on_click(cx.listener(|this, _, window, cx| this.set_rotate_wide(false, window, cx))))
                .child(option("rw-on", "On", self.rotate_wide).on_click(cx.listener(|this, _, window, cx| this.set_rotate_wide(true, window, cx))))
        });
        let pad_opts = (!paged).then(|| {
            options().children([(0u32, "0%"), (5, "5%"), (10, "10%"), (15, "15%"), (20, "20%")].map(|(p, lbl)| {
                option(SharedString::from(format!("sp-{p}")), lbl, self.side_padding == p).on_click(cx.listener(move |this, _, window, cx| this.set_side_padding(p, window, cx)))
            }))
        });
        let warm_opts = (tint_now == "warm").then(|| {
            let eff = if self.warm_strength == 0 { 28 } else { self.warm_strength };
            options().children([(18u32, "Light"), (28, "Soft"), (40, "Med"), (52, "Strong")].map(|(v, lbl)| {
                option(SharedString::from(format!("ws-{v}")), lbl, eff == v).on_click(cx.listener(move |this, _, _, cx| this.set_warm_strength(v, cx)))
            }))
        });
        let zones_now = prefs.reader_tap_zones.clone();
        let v_zones_now = prefs.reader_vertical_tap_zones.clone();
        let tap_invert = prefs.reader_tap_invert;
        let tap_smaller = prefs.reader_tap_smaller;
        let always_trans = prefs.reader_always_transition;
        let force_h_seek = prefs.reader_force_horizontal_seekbar;
        let zone_opts = options().children(TAP_ZONES.map(|(val, lbl)| {
            option(SharedString::from(format!("tz-{lbl}")), lbl, zones_now == val).on_click(cx.listener(move |this, _, _, cx| {
                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_tap_zones = val.to_string()));
                cx.notify();
            }))
        }));
        let v_zone_opts = options().children([("", "Off"), ("standard", "Standard"), ("kindle", "Kindle")].map(|(val, lbl)| {
            option(SharedString::from(format!("vtz-{lbl}")), lbl, v_zones_now == val).on_click(cx.listener(move |this, _, _, cx| {
                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_vertical_tap_zones = val.to_string()));
                cx.notify();
            }))
        }));
        let tap_mod_opts = options()
            .child(option("tz-inv", "Invert", tap_invert).on_click(cx.listener(|this, _, _, cx| {
                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_tap_invert = !p.reader_tap_invert));
                cx.notify();
            })))
            .child(option("tz-sml", "Smaller", tap_smaller).on_click(cx.listener(|this, _, _, cx| {
                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_tap_smaller = !p.reader_tap_smaller));
                cx.notify();
            })));
        let trans_opts = options()
            .child(option("tr-off", "Off", !always_trans).on_click(cx.listener(|this, _, _, cx| {
                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_always_transition = false));
                cx.notify();
            })))
            .child(option("tr-on", "On", always_trans).on_click(cx.listener(|this, _, _, cx| {
                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_always_transition = true));
                cx.notify();
            })));
        let seek_opts = options()
            .child(option("hs-off", "Auto", !force_h_seek).on_click(cx.listener(|this, _, _, cx| {
                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_force_horizontal_seekbar = false));
                cx.notify();
            })))
            .child(option("hs-on", "Horiz", force_h_seek).on_click(cx.listener(|this, _, _, cx| {
                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_force_horizontal_seekbar = true));
                cx.notify();
            })));
        let zone_preview = {
            let active_rects = tap_zone_rects(
                self.mode,
                if paged { &zones_now } else { &v_zones_now },
                tap_invert,
                tap_smaller,
                self.rtl,
            );
            div()
                .relative()
                .w_full()
                .h(crate::u(42.))
                .rounded(crate::u(5.))
                .overflow_hidden()
                .border_1()
                .border_color(rgb(theme::line()))
                .children(active_rects.into_iter().map(|z| {
                    let (lbl, col) = match z.action {
                        TapAction::Prev => ("PREV", 0x3366FFu32),
                        TapAction::Menu => ("MENU", 0xFF8800u32),
                        TapAction::Next => ("NEXT", 0x00AA66u32),
                    };
                    div()
                        .absolute()
                        .left(relative(z.x))
                        .top(relative(z.y))
                        .w(relative(z.w))
                        .h(relative(z.h))
                        .border_1()
                        .border_color(theme::with_alpha(col, 0x88))
                        .bg(theme::with_alpha(col, 0x26))
                        .flex()
                        .items_center()
                        .justify_center()
                        .font_family(crate::fonts::mono())
                        .text_size(crate::u(9.5))
                        .text_color(rgb(theme::text()))
                        .child(lbl)
                }))
        };
        let content: Vec<AnyElement> = match tab {
            1 => vec![
                row("Background", "", bg_opts).into_any_element(),
                row("Brightness", "", brightness).into_any_element(),
                row("Colour filter", "", tints).into_any_element(),
            ]
            .into_iter()
            .chain(warm_opts.map(|o| row("Warm strength", "", o).into_any_element()))
            .collect(),
            2 => {
                let mut rows = vec![
                    row(if paged { "Tap zones" } else { "Vertical taps" }, "", if paged { zone_opts } else { v_zone_opts }).into_any_element(),
                    row("Zone options", "", tap_mod_opts).into_any_element(),
                    zone_preview.into_any_element(),
                    row("Transition card", "", trans_opts).into_any_element(),
                    row("Seekbar", "", seek_opts).into_any_element(),
                    row("Corner HUD", "H", hud_opts).into_any_element(),
                ];
                if let Some(o) = scroll_speed {
                    rows.push(row("Scroll speed", "A", o).into_any_element());
                }
                rows
            }
            _ => {
                let mut rows = vec![row("Save to", "", per_series_opts).into_any_element(), row("Reading", "V", reading).into_any_element()];
                if let Some(o) = pages {
                    rows.push(row("Pages", "D", o).into_any_element());
                    let pm_on = self.panel_mode;
                    let pm_opts = options()
                        .child(option("pm-off", "Off", !pm_on).on_click(cx.listener(|this, _, _, cx| {
                            if this.panel_mode { this.toggle_panel_mode(cx); }
                        })))
                        .child(option("pm-on", "On", pm_on).on_click(cx.listener(|this, _, _, cx| {
                            if !this.panel_mode { this.toggle_panel_mode(cx); }
                        })));
                    rows.push(row("Guided panels", "P", pm_opts).into_any_element());
                }
                if let Some(o) = scale {
                    rows.push(row("Scale", "", o).into_any_element());
                }
                if let Some(o) = col_w {
                    rows.push(row("Width", "", o).into_any_element());
                }
                if let Some(o) = pad_opts {
                    rows.push(row("Side pad", "", o).into_any_element());
                }
                if let Some(o) = gaps {
                    rows.push(row("Gap", "G", o).into_any_element());
                }
                if let Some(o) = shift {
                    rows.push(row("Offset", "O", o).into_any_element());
                }
                if let Some(o) = split_opts {
                    rows.push(row("Split wide", "", o).into_any_element());
                }
                if let Some(o) = rotate_opts {
                    rows.push(row("Rotate wide", "", o).into_any_element());
                }
                rows.push(row("Crop borders", "", crop_opts).into_any_element());
                rows
            }
        };
        let layout_bounds = self.layout_bounds.clone();
        let panel = panel("layout-menu")
            .bg(theme::with_alpha(theme::surface(), 0xEE))
            .w(crate::u(410.))
            .max_w(self.viewport.width - crate::u(32.))
            .max_h(self.viewport.height * 0.65)
            .overflow_y_scroll()
            .px(crate::u(14.))
            .py(crate::u(12.))
            .flex()
            .flex_col()
            .gap(crate::u(8.))
            .text_size(crate::u(13.))
            .child(tabs)
            .child(div().h(px(1.)).bg(rgb(theme::rule())))
            .children(content);
        // Track `layout_bounds` on the outer non-scrolling container so scrolling content never shrinks hit testing.
        div()
            .absolute()
            .right(crate::u(if paged { 28. } else { 72. }))
            .bottom(crate::u(84.))
            .child(
                div()
                    .relative()
                    .child(panel)
                    .child(
                        canvas(
                            move |b, _, _| {
                                layout_bounds.set(Some(b));
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    ),
            )
            .into_any_element()
    }

    fn keys_panel(&self) -> AnyElement {
        let moves: &[(&str, &str)] = match self.mode {
            Mode::Paged => &[
                ("Turn the page", "← →"),
                ("Single page step", "Shift+←/→"),
                ("Double page", "D"),
                ("Shift pair offset", "O"),
            ],
            Mode::Vertical => &[("Scroll", "↑ ↓ / W S"), ("Auto-scroll", "A"), ("Change chapter", "← →")],
        };
        let rest = [
            ("Toggle vertical / paged", "V"),
            ("Cycle page gap", "G"),
            ("First / last page", "Home / End"),
            ("Guided panels", "P"),
            ("OCR / Dictionary", "T"),
            ("Bookmark chapter", "M"),
            ("Corner HUD", "H"),
            ("Zoom", "+ −"),
            ("Reset zoom", "0"),
            ("Full screen", "F / F11"),
            ("Open in browser", "B"),
            ("Close", "esc"),
        ];
        panel("keys-menu")
            .absolute()
            .right(crate::u(28.))
            .bottom(crate::u(84.))
            .w(crate::u(250.))
            .px(crate::u(16.))
            .py(crate::u(14.))
            .flex()
            .flex_col()
            .gap(crate::u(8.))
            .text_size(crate::u(13.))
            .text_color(rgb(theme::body()))
            .children(moves.iter().copied().chain(rest).map(|(label, key)| {
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(label)
                    .child(div().font_family(crate::fonts::mono()).text_size(crate::u(12.)).text_color(rgb(theme::muted())).child(key))
            }))
            .into_any_element()
    }

    fn chapter_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let current = self.chapter;
        let filtered = self.filtered_chapters();
        let (read_urls, bookmarks): (HashSet<String>, std::collections::BTreeSet<String>) = self
            .store
            .read(cx)
            .get(&self.source.id, self.manga["url"].as_str().unwrap_or_default())
            .map(|s| {
                let flags = s.read_flags(&self.chapters);
                let read = self
                    .chapters
                    .iter()
                    .zip(flags)
                    .filter(|(_, r)| *r)
                    .filter_map(|(c, _)| c["url"].as_str().map(str::to_string))
                    .collect();
                (read, s.bookmarks.clone())
            })
            .unwrap_or_default();
        let filtered_arc = Arc::new(filtered);
        let len = filtered_arc.len();
        let list = uniform_list(
            "reader-chapters",
            len,
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|pos| {
                        let i = filtered_arc[pos];
                        let ch = &this.chapters[i];
                        let name = ch["name"].as_str().unwrap_or("Chapter").to_string();
                        let ch_url = ch["url"].as_str().unwrap_or_default();
                        let on = i == current;
                        let is_read = read_urls.contains(ch_url);
                        let is_bm = bookmarks.contains(ch_url);
                        let is_dl = this.downloaded.contains(&crate::downloads::chapter_name(ch));
                        let can_dl = this.source.installed && this.source.id != crate::local::SOURCE_ID && !is_dl;
                        div()
                            .id(("reader-ch", i))
                            .w_full()
                            .h(crate::u(36.))
                            .px(crate::u(12.))
                            .flex()
                            .items_center()
                            .gap(crate::u(8.))
                            .rounded(crate::u(6.))
                            .cursor_pointer()
                            .text_size(crate::u(13.))
                            .when(on, |d| d.bg(rgb(theme::hover())).text_color(rgb(theme::text())).font_weight(gpui::FontWeight::SEMIBOLD))
                            .when(!on, |d| d.text_color(rgb(if is_read { theme::faint() } else { theme::body() })).hover(|s| s.bg(rgb(theme::hover())).text_color(rgb(theme::text()))))
                            .when(is_bm, |d| d.child(gpui::svg().path("icons/bookmark.svg").flex_none().size(crate::u(11.)).text_color(rgb(theme::accent()))))
                            .child(div().flex_1().min_w_0().truncate().child(name))
                            .when(is_dl, |d| d.child(gpui::svg().path("icons/downloaded.svg").flex_none().size(crate::u(12.)).text_color(rgb(theme::faint()))))
                            .when(can_dl, |d| {
                                d.child(
                                    div()
                                        .id(("reader-ch-dl", i))
                                        .flex_none()
                                        .size(crate::u(24.))
                                        .rounded_full()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .hover(|s| s.bg(rgb(theme::surface())))
                                        .child(gpui::svg().path("icons/downloaded.svg").size(crate::u(12.)).text_color(rgb(theme::muted())))
                                        .tooltip(|_, cx| cx.new(|_| crate::Tip("Download chapter".into())).into())
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            let chapter = this.chapters[i].clone();
                                            let job = crate::downloads::Job {
                                                source: this.source.for_chapter(&chapter),
                                                title: this.manga["title"].as_str().unwrap_or_default().into(),
                                                manga: this.manga.clone(),
                                                chapter: chapter.clone(),
                                            };
                                            this.downloaded.insert(crate::downloads::chapter_name(&chapter));
                                            crate::downloads::get(cx).update(cx, |d, cx| d.enqueue(vec![job], cx));
                                            cx.notify();
                                        })),
                                )
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.menu = None;
                                let url = this.chapters[i]["url"].as_str().unwrap_or_default();
                                let preserve = this.store.read(cx).prefs().preserve_position_on_read;
                                let page = this
                                    .store
                                    .read(cx)
                                    .get(&this.source.id, this.manga["url"].as_str().unwrap_or_default())
                                    .map_or(0, |s| s.resume_page_with(url, preserve));
                                this.open_chapter(i, page, cx);
                                this.show_chrome(Duration::from_secs(3), cx);
                            }))
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.chapter_scroll)
        .size_full();
        let panel = panel("chapter-menu")
            .w(crate::u(420.))
            .h(crate::u(420.).min(self.viewport.height * 0.65))
            .p(crate::u(8.))
            .flex()
            .flex_col()
            .gap(crate::u(6.))
            .child(self.chapter_search.clone())
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .when(len == 0, |d| d.child(div().p(crate::u(16.)).text_size(crate::u(13.)).text_color(rgb(theme::muted())).child("No chapters match.")))
                    .when(len > 0, |d| d.child(list).child(crate::scrollbar("reader-chapters", self.chapter_scroll.clone()))),
            );
        above_bar(panel)
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let screen = f32::from(self.viewport.height) * 0.85;
        match (self.mode, ev.keystroke.key.as_str()) {
            (_, "=" | "+") => self.set_zoom(self.zoom + ZOOM_STEP, cx),
            (_, "-") => self.set_zoom(self.zoom - ZOOM_STEP, cx),
            (_, "0") => self.reset_zoom(cx),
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
            (_, "v") => self.toggle_mode(window, cx),
            (_, "g") if self.mode == Mode::Vertical || self.effective_double_page() => self.cycle_page_gap(cx),
            (_, "f" | "f11") => window.toggle_fullscreen(),
            (_, "b") => self.open_in_browser(cx),
            (_, "m") => self.toggle_bookmark_chapter(cx),
            (_, "h") => {
                self.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_hud = !p.reader_hud));
                cx.notify();
            }
            (Mode::Paged, "p") if !ev.is_held => self.toggle_panel_mode(cx),
            (_, "t") if !ev.is_held => {
                if self.ocr_open {
                    self.close_ocr_drawer(cx);
                } else {
                    self.run_ocr(cx);
                }
            }
            (Mode::Vertical, "a") if !ev.is_held => self.toggle_auto_scroll(cx),
            (Mode::Paged, "d") => self.set_page_layout(if self.effective_double_page() { "single" } else { "double" }, window, cx),
            (Mode::Paged, "o") if self.effective_double_page() => self.toggle_shift(window, cx),
            (Mode::Paged, "right") if ev.keystroke.modifiers.shift => self.step_single(self.forward(), window, cx),
            (Mode::Paged, "left") if ev.keystroke.modifiers.shift => self.step_single(-self.forward(), window, cx),
            (Mode::Paged, "right") => self.go(self.forward(), window, cx),
            (Mode::Paged, "left") => self.go(-self.forward(), window, cx),
            (Mode::Paged, "space" | "pagedown" | "down") => self.go(1, window, cx),
            (Mode::Paged, "pageup" | "up") => self.go(-1, window, cx),
            (Mode::Paged, "home") => {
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
            (Mode::Paged, "end") if !self.pages.is_empty() => {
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
            (Mode::Vertical, "home") => {
                self.reading_up = true;
                self.strip.scroll_to_reveal_item(0);
                cx.notify();
            }
            (Mode::Vertical, "end") if !self.pages.is_empty() => {
                self.reading_up = false;
                let last = self.pages.len() - 1;
                self.strip.scroll_to_reveal_item(self.strip_pos(last));
                cx.notify();
            }
            (Mode::Vertical, "left") if !ev.is_held => self.prev_chapter(cx),
            (Mode::Vertical, "right") if !ev.is_held => self.next_chapter(cx),
            (Mode::Vertical, "down" | "s") => self.glide_by(KEY_STEP, cx),
            (Mode::Vertical, "up" | "w") => self.glide_by(-KEY_STEP, cx),
            (Mode::Vertical, "space" | "pagedown") => self.glide_by(screen, cx),
            (Mode::Vertical, "pageup") => self.glide_by(-screen, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn strip_item(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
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

    /// NANO_DEMO reads forward every 700 ms and logs the image cache, to check memory stays flat.
    fn run_demo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            for step in 0..60 {
                cx.background_executor().timer(std::time::Duration::from_millis(700)).await;
                let Ok(()) = this.update_in(cx, |this, window, cx| {
                    let mb = this.cache.read(cx).used_bytes() as f64 / 1_048_576.;
                    tracing::debug!(
                        target: "reader",
                        "demo step {step:2}: {:?} chapter {} page {}/{}  cache {mb:.1} MB",
                        this.mode,
                        this.chapter,
                        this.page + 1,
                        this.pages.len()
                    );
                    match this.mode {
                        Mode::Paged => this.go(1, window, cx),
                        Mode::Vertical => {
                            this.strip.scroll_by(px(f32::from(this.viewport.height) * 0.85));
                            cx.notify();
                        }
                    }
                }) else {
                    return;
                };
            }
            tracing::debug!(target: "reader", "demo done");
        })
        .detach();
    }
}

fn is_webtoon(manga: &Value) -> bool {
    let matches = |tag: &str| matches!(tag.trim().to_ascii_lowercase().as_str(),
        "webtoon" | "webtoons" | "long strip" | "longstrip" | "manhwa" | "manhua" | "vertical strip");
    match &manga["genre"] {
        Value::String(tags) => tags.split([',', ';']).any(matches),
        Value::Array(tags) => tags.iter().filter_map(Value::as_str).any(matches),
        _ => false,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TapAction {
    Prev,
    Menu,
    Next,
}

#[derive(Clone, Copy, Debug)]
struct TapZone {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    action: TapAction,
}

fn effective_double_for(layout: &str, manual: bool, viewport: Size<Pixels>) -> bool {
    if layout == "auto" {
        f32::from(viewport.width) > f32::from(viewport.height) * 1.15
    } else {
        manual
    }
}

fn tap_zone_rects(mode: Mode, preset: &str, invert: bool, smaller: bool, rtl: bool) -> Vec<TapZone> {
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

fn start_page(series: Option<&crate::store::Series>, url: &str, start: usize) -> usize {
    let reset = series.is_some_and(|s| s.marks.get(url) == Some(&false) && !s.chapter_progress.contains_key(url));
    if reset { 0 } else { start }
}

// Rebuild only on an explicit selection, so both directions follow the same releases.
fn skipped_releases(chapters: &[Value], index: usize, enabled: bool) -> Vec<bool> {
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

fn finished_chapters(segments: &[Segment], current_page: usize, last_on_screen: usize) -> Vec<usize> {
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

fn glide_step(remaining: f32, dt: f32) -> f32 {
    remaining * (1. - (-dt.min(0.05) / 0.09).exp())
}

fn scrub_index(t: f32, n: usize) -> usize {
    if n == 0 { 0 } else { (t.clamp(0., 1.) * (n - 1) as f32).round() as usize }
}

fn dot_step(length: f32, n: usize) -> usize {
    let gap = length / (n.max(2) - 1) as f32;
    [1, 2, 5, 10, 20, 50, 100].into_iter().find(|k| *k as f32 * gap >= 7.).unwrap_or(100)
}

/// Keeps a page that's bigger than the window from being dragged past its edges, and centres a smaller one
fn clamp_pan(pan: f32, content: f32, view: f32) -> f32 {
    let room = ((content - view) / 2.).max(0.);
    pan.clamp(-room, room)
}

/// The next page to fetch: current page first, then `next_up` (direction-aware), then ahead/behind
/// while estimated decoded sizes (including in-flight pages) fit within `budget`.
fn next_fetch(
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
fn all_fit(sizes: &[Option<usize>], budget: usize) -> bool {
    let biggest = sizes.iter().flatten().max().copied().unwrap_or(0);
    let total = sizes.iter().fold(0usize, |acc, s| acc.saturating_add(s.unwrap_or(biggest)));
    total <= budget
}

/// One choice in the layout panel.
fn option(id: impl Into<gpui::ElementId>, label: &'static str, on: bool) -> gpui::Stateful<gpui::Div> {
    choice(id, on).h(crate::u(30.)).px(crate::u(10.)).child(label)
}

fn choice(id: impl Into<gpui::ElementId>, on: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .rounded_full()
        .flex()
        .items_center()
        .text_size(crate::u(12.5))
        .whitespace_nowrap()
        .cursor_pointer()
        .when(on, |d| d.bg(rgb(theme::text())).text_color(rgb(theme::bg())).font_weight(gpui::FontWeight::SEMIBOLD))
        .when(!on, |d| d.text_color(rgb(theme::body())).hover(|s| s.bg(rgb(theme::hover()))))
}

fn panel(id: &'static str) -> gpui::Stateful<gpui::Div> {
    div().id(id).occlude().rounded(crate::u(12.)).bg(rgb(theme::surface())).border_1().border_color(rgb(theme::line()))
}

fn above_bar(panel: gpui::Stateful<gpui::Div>) -> AnyElement {
    div().absolute().bottom(crate::u(84.)).left_0().right_0().flex().justify_center().child(panel).into_any_element()
}

fn spinner(ix: usize, slot: Option<Arc<AtomicU8>>) -> AnyElement {
    spinner_at(ix, ix, slot)
}

/// A ring that spins, then fills as the page arrives, with its local page number below and a unique animation ID.
fn spinner_at(anim_id: usize, display_ix: usize, slot: Option<Arc<AtomicU8>>) -> AnyElement {
    let ring = div()
        .flex_none()
        .size(crate::u(40.))
        .with_animation(("page-spinner", anim_id), Animation::new(Duration::from_millis(900)).repeat(), move |d, t| {
            let pct = slot.as_ref().map_or(NO_PROGRESS, |s| s.load(Ordering::Relaxed));
            d.child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        let width = f32::from(crate::u(3.));
                        let r = f32::from(bounds.size.width) / 2. - width / 2.;
                        let top = -std::f32::consts::FRAC_PI_2;
                        arc(window, bounds.center(), r, width, top, std::f32::consts::TAU, theme::line());
                        let (from, sweep) = match pct {
                            NO_PROGRESS => (top + std::f32::consts::TAU * t, std::f32::consts::FRAC_PI_2),
                            p => (top, std::f32::consts::TAU * f32::from(p.max(3)) / 100.),
                        };
                        arc(window, bounds.center(), r, width, from, sweep, theme::muted());
                    },
                )
                .size_full(),
            )
        });
    div().flex().flex_col().items_center().gap(crate::u(12.)).child(ring).child(format!("Page {}", display_ix + 1)).into_any_element()
}

/// Strokes `sweep` radians of a circle from angle `from`, clockwise.
fn arc(window: &mut Window, center: Point<Pixels>, r: f32, width: f32, from: f32, sweep: f32, color: u32) {
    let at = |a: f32| point(center.x + px(r * a.cos()), center.y + px(r * a.sin()));
    let mut path = PathBuilder::stroke(px(width)).with_style(PathStyle::Stroke(StrokeOptions { line_width: width, line_cap: LineCap::Round, ..Default::default() }));
    path.move_to(at(from));
    // One arc command can't draw a full circle, so go in quarters.
    let steps = (sweep / std::f32::consts::FRAC_PI_2).ceil().max(1.) as usize;
    for k in 1..=steps {
        path.arc_to(point(px(r), px(r)), px(0.), false, true, at(from + sweep * k as f32 / steps as f32));
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, rgb(color));
    }
}

/// Gives up on `work` once `limit` is up.
async fn within<T>(limit: impl Future<Output = ()>, work: impl Future<Output = Result<T, String>>) -> Result<T, String> {
    futures::pin_mut!(work, limit);
    match futures::future::select(work, limit).await {
        futures::future::Either::Left((result, _)) => result,
        futures::future::Either::Right(_) => Err("Took too long to load".into()),
    }
}

fn is_wide((w, h): (u32, u32)) -> bool {
    w > h
}

/// Two pages pair side by side only when both are decoded and neither is a landscape spread.
fn can_pair(first: Option<(u32, u32)>, second: Option<(u32, u32)>) -> bool {
    matches!((first, second), (Some(a), Some(b)) if !is_wide(a) && !is_wide(b))
}

/// Whether page `i` shows beside the one after it in double-page mode.
fn leads_pair(i: usize, shifted: bool, first: Option<(u32, u32)>, second: Option<(u32, u32)>) -> bool {
    !(shifted && i == 0) && can_pair(first, second)
}

/// The page to show after the shift is switched, given whether a pair was showing.
fn shifted_page(page: usize, shifted: bool, paired: bool, len: usize) -> usize {
    if page == 0 {
        0
    } else if shifted && paired && page + 1 < len {
        page + 1
    } else {
        page - 1
    }
}

/// The page that turning back into a chapter opens on, assuming it has no wide spreads.
fn last_lead(len: usize, shifted: bool) -> usize {
    let (last, first) = (len.saturating_sub(1), usize::from(shifted));
    if last > first && (last - first) % 2 == 1 { last - 1 } else { last }
}

/// Which page turning backward lands on in double-page mode, without skipping a solo wide spread.
fn double_step_back(page: usize, shifted: bool, prev: Option<(u32, u32)>, prev2: Option<(u32, u32)>) -> usize {
    if page <= 1 {
        0
    } else if leads_pair(page - 2, shifted, prev2, prev) {
        page - 2
    } else {
        page - 1
    }
}

fn fit_width((w, h): (u32, u32), viewport: Size<Pixels>) -> f32 {
    let (vw, vh) = (f32::from(viewport.width), f32::from(viewport.height));
    w as f32 * (vw / w.max(1) as f32).min(vh / h.max(1) as f32)
}

fn next_page_gap(current: u32) -> u32 {
    PAGE_GAPS.iter().map(|(g, _)| *g).find(|&g| g > current).unwrap_or(0)
}

/// Fits two pages side by side with `gap` px between them at a shared height inside `viewport`. Returns `(left_w, right_w, height)`.
fn fit_pair((lw, lh): (u32, u32), (rw, rh): (u32, u32), gap: f32, viewport: Size<Pixels>) -> (f32, f32, f32) {
    let (vw, vh) = (f32::from(viewport.width), f32::from(viewport.height));
    let lr = lw as f32 / lh.max(1) as f32;
    let rr = rw as f32 / rh.max(1) as f32;
    let avail_w = (vw - gap.max(0.)).max(1.);
    let h = vh.min(avail_w / (lr + rr).max(1e-4));
    (h * lr, h * rr, h)
}

/// Renders tiles with `ObjectFit::Fill`, device-pixel snapped edges, and 1px opaque gutter overlap
/// so bilinear scaling and sub-pixel rounding never leave hairline seams between tiles.
fn picture_element(picture: &Picture, width: f32, dev_scale: f32) -> impl IntoElement {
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

fn ocr_screen_rect_to_norm(p0: Point<Pixels>, p1: Point<Pixels>, page_rect: Bounds<Pixels>) -> Option<[f32; 4]> {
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

fn effective_mark_read_pct(raw: u32) -> usize {
    if raw == 0 { 100 } else { raw.clamp(1, 100) as usize }
}

fn page_key_flags(mode: Mode, effective_dbl: bool, split_wide: bool, rotate_wide: bool, rtl: bool, split_second: bool) -> &'static str {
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

fn zoom_start_pan_y(pref: &str, zoom: f32) -> f32 {
    match pref {
        "center" => 0.,
        "" | "fit" if zoom <= 1.001 => 0.,
        _ => 1e9,
    }
}

fn cursor_anchor_pan(pan: Point<f32>, ratio: f32, anchor: Option<(f32, f32)>, (vw, vh): (f32, f32), vertical: bool) -> Point<f32> {
    let (cx_off, cy_off) = match anchor {
        Some((ax, ay)) => (ax - vw * 0.5, ay - vh * 0.5),
        None => (0., 0.),
    };
    point(
        pan.x * ratio + cx_off * (1. - ratio),
        if vertical { pan.y } else { pan.y * ratio + cy_off * (1. - ratio) },
    )
}

async fn load_raw_bytes(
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

fn pending_mark_urls(done: Vec<usize>, chapters: &[Value], marked: &HashSet<String>) -> Vec<String> {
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
        let stuck = futures::executor::block_on(super::within(ready(()), pending::<Result<u8, String>>()));
        assert_eq!(stuck, Err("Took too long to load".into()));
        let done = futures::executor::block_on(super::within(pending::<()>(), ready(Ok::<u8, String>(7))));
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
