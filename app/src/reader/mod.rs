//! Only pages near the reading position stay decoded, in both modes.
//! Pages come through the extension, so its own image handling (decryption, unscrambling) applies.

mod chrome;
mod input;
mod loader;
mod panels_ocr;
mod session;
mod types;
mod viewport;

pub use types::{
    AUTO_SCROLL_SPEEDS, BRIGHTNESS_LEVELS, COLUMN_WIDTHS, Mode, PAGE_GAPS, READER_BGS,
    READER_SCALES, READER_TINTS, ReaderEvent, TAP_ZONES,
};
use types::*;

use crate::images::{self, ImageCache, Picture};
use crate::input::TextInput;
use crate::page_cache;
use crate::store::Store;
use crate::{Source, drop_images};
use gpui::{
    AppContext, Bounds, Context, Entity, EventEmitter, FocusHandle, ListAlignment, ListState, Pixels, Point,
    SharedString, Size, UniformListScrollHandle, Window, point, px,
};
use serde_json::Value;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicU8;
use std::time::{Duration, Instant};

pub struct Reader {
    pub(in crate::reader) source: Source,
    pub(in crate::reader) cache: Entity<ImageCache>,
    pub(in crate::reader) store: Entity<Store>,
    pub(in crate::reader) manga: Value,
    pub(in crate::reader) chapters: Arc<Vec<Value>>,
    pub(in crate::reader) duplicates: Vec<bool>,
    pub(in crate::reader) warmed: HashSet<usize>,
    pub(in crate::reader) warming: HashSet<usize>,
    pub(in crate::reader) held_keys: HashSet<String>,
    pub(in crate::reader) queued_ahead: HashSet<usize>,
    pub(in crate::reader) chapter: usize,
    pub(in crate::reader) pages: Vec<Value>,
    pub(in crate::reader) page: usize,
    pub(in crate::reader) mode: Mode,
    /// Paged mode turns right to left: the left arrow and left side go forward.
    pub(in crate::reader) rtl: bool,
    /// Paged mode shows two portrait pages side by side when available.
    pub(in crate::reader) double_page: bool,
    /// "", "single", "double", or "auto".
    pub(in crate::reader) page_layout: String,
    pub(in crate::reader) rotate_wide: bool,
    /// Suppresses the next tap-zone/strip click after a double-click zoom toggle or drag-pan.
    pub(in crate::reader) suppress_click_at: Option<Instant>,
    /// Active click-and-drag pan gesture: `(start_mouse, start_pan, moved_past_threshold)`.
    pub(in crate::reader) drag_pan: Option<(Point<Pixels>, Point<f32>, bool)>,
    /// Boundary page previews for adjacent chapters (chapter index -> decoded small thumbnail).
    pub(in crate::reader) adj_previews: HashMap<usize, Picture>,
    pub(in crate::reader) adj_fetching: HashSet<usize>,
    pub(in crate::reader) adj_retry_after: HashMap<usize, (Instant, u8)>,
    pub(in crate::reader) preview_gen: u64,
    pub(in crate::reader) preview_cancel: Arc<std::sync::atomic::AtomicU64>,
    /// Guided panel-by-panel reading mode (YACReader-style).
    pub(in crate::reader) panel_mode: bool,
    pub(in crate::reader) panel_idx: usize,
    pub(in crate::reader) panel_boxes: HashMap<usize, Vec<[f32; 4]>>,
    /// Header-probed source `(w, h)` keyed by page key, used to budget in-flight prefetches and detect wide spreads.
    pub(in crate::reader) raw_sizes: HashMap<String, (u32, u32)>,
    /// True while the user is actively moving backward/up through pages.
    pub(in crate::reader) reading_up: bool,
    /// Shared cancel counter mirrored from `generation` so queued decodes skip instantly when stale.
    pub(in crate::reader) cancel_gen: Arc<std::sync::atomic::AtomicU64>,
    /// On-device Windows Media OCR & Yomitan lookup drawer.
    pub(in crate::reader) ocr_open: bool,
    pub(in crate::reader) ocr_loading: bool,
    pub(in crate::reader) ocr_text: String,
    pub(in crate::reader) ocr_err: String,
    pub(in crate::reader) ocr_warning: String,
    pub(in crate::reader) ocr_used_lang: String,
    pub(in crate::reader) ocr_anki: Option<u64>,
    pub(in crate::reader) ocr_anki_checked_at: Option<Instant>,
    pub(in crate::reader) ocr_selecting: bool,
    pub(in crate::reader) ocr_drag: Option<(Point<Pixels>, Point<Pixels>)>,
    pub(in crate::reader) ocr_crop: Option<[f32; 4]>,
    pub(in crate::reader) ocr_input: Entity<TextInput>,
    pub(in crate::reader) layout_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(in crate::reader) ocr_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(in crate::reader) bar_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(in crate::reader) scrubber_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(in crate::reader) pending_touches: std::cell::RefCell<Vec<String>>,
    pub(in crate::reader) touch_flush_armed: std::cell::Cell<bool>,
    pub(in crate::reader) zoom_save_gen: u64,
    /// Double mode shows the first page alone, which moves every pair after it by one.
    pub(in crate::reader) shift_pages: bool,
    /// Space in px between side-by-side pages (double mode) and stacked pages (vertical mode).
    pub(in crate::reader) page_gap: u32,
    pub(in crate::reader) bg_mode: String,
    pub(in crate::reader) scale_mode: String,
    pub(in crate::reader) column_w: u32,
    pub(in crate::reader) crop_borders: bool,
    pub(in crate::reader) split_wide: bool,
    pub(in crate::reader) split_step: bool,
    pub(in crate::reader) side_padding: u32,
    pub(in crate::reader) warm_strength: u32,
    pub(in crate::reader) layout_tab: usize,
    pub(in crate::reader) per_series: bool,
    pub(in crate::reader) session_start: Instant,
    pub(in crate::reader) session_pages: u64,
    pub(in crate::reader) session_chapters: u64,
    pub(in crate::reader) last_page_tracked: (usize, usize),
    pub(in crate::reader) auto_bg: Option<u32>,
    pub(in crate::reader) auto_bg_page: usize,
    pub(in crate::reader) auto_scrolling: bool,
    pub(in crate::reader) auto_scroll_at: Instant,
    pub(in crate::reader) auto_scroll_acc: f32,
    pub(in crate::reader) chapter_search: Entity<TextInput>,
    pub(in crate::reader) chapter_query: String,
    pub(in crate::reader) downloaded: HashSet<String>,
    pub(in crate::reader) strip: ListState,
    pub(in crate::reader) track: Track,
    /// Decoded/measured `(w, h)` keyed by full page key so aspect ratios survive cache eviction.
    pub(in crate::reader) sizes: HashMap<String, (u32, u32)>,
    pub(in crate::reader) scrub_at: f32,
    pub(in crate::reader) inflight: HashSet<usize>,
    /// Pages that failed. They're retried when the reader moves.
    pub(in crate::reader) failed: HashSet<usize>,
    /// Pages already fetched since the reader last moved
    pub(in crate::reader) fetched: HashSet<usize>,
    /// Pages already retried once since the reader last moved.
    pub(in crate::reader) retried: HashSet<usize>,
    /// Percent of each requested page that has arrived.
    pub(in crate::reader) loading: HashMap<usize, Arc<AtomicU8>>,
    /// Bumped on chapter or mode change so late results get dropped.
    pub(in crate::reader) generation: u64,
    pub(in crate::reader) viewport: Size<Pixels>,
    pub(in crate::reader) scale: f32,
    pub(in crate::reader) status: SharedString,
    pub(in crate::reader) focus: FocusHandle,
    /// The overlay shows until `chrome_until`. `chrome_gen` cancels old hide timers.
    pub(in crate::reader) chrome: bool,
    pub(in crate::reader) chrome_hover: bool,
    pub(in crate::reader) chrome_until: Instant,
    pub(in crate::reader) chrome_gen: u64,
    pub(in crate::reader) last_clock: String,
    pub(in crate::reader) scrubbing: bool,
    pub(in crate::reader) menu: Option<Menu>,
    pub(in crate::reader) chapter_scroll: UniformListScrollHandle,
    pub(in crate::reader) glide: f32,
    pub(in crate::reader) glide_at: Instant,
    /// Mac windows can be fullscreen independently of the reader; Windows/Linux always leave on close.
    pub(in crate::reader) stay_fullscreen: bool,
    pub(in crate::reader) refit: bool,
    pub(in crate::reader) decoded_for: Size<Pixels>,
    pub(in crate::reader) resize_gen: u64,
    pub(in crate::reader) last_effective_dbl: bool,
    /// Page zoom, apart from the app's own
    pub(in crate::reader) zoom: f32,
    /// This series' remembered zoom, or `None` for the default (100%).
    pub(in crate::reader) own_zoom: Option<f32>,
    /// How far the zoomed page's centre sits from the window's centre
    pub(in crate::reader) pan: Point<f32>,
    pub(in crate::reader) shown: (usize, usize),
    /// The zoom pages are decoded for, and the ones still waiting to be redone for it
    pub(in crate::reader) decoded_zoom: f32,
    pub(in crate::reader) stale: HashSet<usize>,
    pub(in crate::reader) zoom_gen: u64,
    /// Why the browser didn't open, until the next chapter.
    pub(in crate::reader) notice: Option<SharedString>,
    /// The toolbar's right edge when last drawn.
    pub(in crate::reader) bar_right: Rc<Cell<f32>>,
    pub(in crate::reader) segments: Vec<Segment>,
    /// Chapter URLs already marked read (or confirmed read) in this session so
    /// Vertical mode's render pass doesn't call `store.update` at 60 Hz.
    pub(in crate::reader) marked_urls: HashSet<String>,
    pub(in crate::reader) strip_gen: u64,
    pub(in crate::reader) next_loading: bool,
    pub(in crate::reader) next_failed: Option<SharedString>,
    pub(in crate::reader) next_empty: bool,
    pub(in crate::reader) store_smart_scale: bool,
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
    #[allow(clippy::too_many_arguments, reason = "Reader::new keeps call site stable across L4.2.7 split")]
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

    pub(in crate::reader) fn bump_preview_gen(&mut self) -> u64 {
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

    pub(in crate::reader) fn strip_pos(&self, page_ix: usize) -> usize {
        page_to_strip_ix(&self.segments, page_ix)
    }

    pub(in crate::reader) fn page_index_of(&self, chapter_idx: usize, local_idx: usize) -> Option<usize> {
        let seg = self.segments.iter().find(|s| s.chapter == chapter_idx)?;
        (local_idx < seg.len).then_some(seg.start + local_idx)
    }


    pub fn leave_fullscreen(&self, window: &mut Window) {
        if !self.stay_fullscreen && window.is_fullscreen() {
            window.toggle_fullscreen();
        }
    }

    pub(in crate::reader) fn effective_double_page(&self) -> bool {
        effective_double_for(&self.page_layout, self.double_page, self.viewport)
    }

    pub(in crate::reader) fn effective_dbl(&self) -> bool {
        self.mode == Mode::Paged && self.effective_double_page()
    }


    pub(in crate::reader) fn base_page_key(&self, i: usize) -> String {
        let s = self.segment(i);
        let url = self.chapters.get(s.chapter).and_then(|c| c["url"].as_str()).unwrap_or_default();
        format!("page:{:?}:{}#{}", self.mode, url, i - s.start)
    }


    pub(in crate::reader) fn bump_generation(&mut self) -> u64 {
        self.generation += 1;
        self.cancel_gen.store(self.generation, std::sync::atomic::Ordering::Relaxed);
        self.generation
    }

    pub(in crate::reader) fn cancel_token(&self, generation: u64) -> images::CancelToken {
        images::CancelToken::Shared(self.cancel_gen.clone(), generation)
    }


    pub(in crate::reader) fn key(&self, i: usize) -> String {
        let s = self.segment(i);
        let url = self.chapters.get(s.chapter).and_then(|c| c["url"].as_str()).unwrap_or_default();
        let dbl = self.effective_dbl();
        let flags = page_key_flags(self.mode, dbl, self.split_wide, self.rotate_wide, self.rtl, i == self.page && self.split_step);
        format!("page:{:?}:{}#{}{flags}", self.mode, url, i - s.start)
    }

    pub(in crate::reader) fn segment(&self, i: usize) -> Segment {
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

    pub(in crate::reader) fn column_width(&self) -> f32 {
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


    /// NANO_DEMO reads forward every 700 ms and logs the image cache, to check memory stays flat.
    pub(in crate::reader) fn run_demo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
