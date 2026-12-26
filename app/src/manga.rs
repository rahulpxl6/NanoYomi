//! One series: details, then its chapters, in one scrolling list (some series have thousands).
//! Chapters can be searched and filtered by scanlator, which on multi-language sources means by language too.

use crate::scrollbar;
use crate::u;
use crate::covers::{Covers, Fetch, Folder, earliest_chapter, local_key};
use crate::images::ImageCache;
use crate::input::{InputEvent, TextInput, ime_hook};
use crate::store::{ChapterProgress, Store, default_visible, now_ms, scanlator_counts, visible_chapters};
use crate::{Source, heading, pill, theme};
use gpui::{
    Animation, AnimationExt, AnyElement, App, AppContext, Bounds, Context, Entity, EventEmitter, FocusHandle, FontWeight, InteractiveElement,
    IntoElement, KeyDownEvent, ListAlignment, ListState, ObjectFit, ParentElement, Point, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement, Styled, StyledImage, Subscription, Window, canvas, div, img, list, point, prelude::FluentBuilder,
    px, relative, rgb,
};
use serde_json::{Value, json};
use std::sync::Arc;

const DATE_W: f32 = 96.;
const PAD: f32 = crate::ui::PANEL_PAD;
/// Tags shown before the rest are folded away.
const TAGS_SHOWN: usize = 6;
/// A description longer than this is folded to DESC_FOLD_H until opened, and can be folded again.
const DESC_FOLD_CHARS: usize = 240;
const DESC_FOLD_H: f32 = 84.;
/// The series panel's width beside the grid.
pub const PANEL: f32 = 440.;

const ZOOM_IN: std::time::Duration = std::time::Duration::from_millis(340);
const ZOOM_OUT: std::time::Duration = std::time::Duration::from_millis(280);

/// The cover opened large.
struct Zoom {
    image: Arc<gpui::RenderImage>,
    /// The large copy is loaded, and is ours to free.
    full: bool,
    closing: bool,
}

pub enum MangaEvent {
    Back,
    Read { chapters: Arc<Vec<Value>>, index: usize, page: usize },
    Migrate,
    SearchQuery(String),
    SourceSettings(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ChapterFilter {
    All,
    Unread,
    Read,
    Bookmarked,
    Downloaded,
}

impl ChapterFilter {
    const ALL: [ChapterFilter; 5] = [
        ChapterFilter::All,
        ChapterFilter::Unread,
        ChapterFilter::Read,
        ChapterFilter::Bookmarked,
        ChapterFilter::Downloaded,
    ];

    fn label(self) -> &'static str {
        match self {
            ChapterFilter::All => "All",
            ChapterFilter::Unread => "Unread",
            ChapterFilter::Read => "Read",
            ChapterFilter::Bookmarked => "Bookmarked",
            ChapterFilter::Downloaded => "Downloaded",
        }
    }
}

#[derive(Clone, Copy)]
enum Item {
    Hero,
    Bar,
    Header,
    Row(usize),
    Empty,
}

pub struct MangaView {
    pub source: Source,
    cache: Entity<ImageCache>,
    store: Entity<Store>,
    covers: Covers,
    /// The cover and its blurred copy.
    backdrop: Option<(Arc<gpui::RenderImage>, Arc<gpui::RenderImage>)>,
    /// Keeps the last rendered cover visible while a metadata refresh swaps URLs or decodes.
    last_cover: Option<Arc<gpui::RenderImage>>,
    /// Extracted accent tint from the cover when adaptive_accent is on.
    adaptive_tint: Option<(Arc<gpui::RenderImage>, u32)>,
    /// Set for a series opened from Downloaded, which can borrow its cover from disk
    folder: Option<Folder>,
    zoom: Option<Zoom>,
    zoom_gen: u64,
    cover_rev: u64,
    /// Where the small cover is on screen.
    thumb_at: std::rc::Rc<std::cell::Cell<Bounds<gpui::Pixels>>>,
    pub manga: Value,
    chapters: Arc<Vec<Value>>,
    /// Shown from downloads alone, so only downloaded chapters list.
    local: bool,
    /// Hidden scanlators. Until the user picks, only the main group shows.
    hidden: Vec<String>,
    chosen: bool,
    tags_open: bool,
    desc_open: bool,
    /// Counts toggles so each one restarts the animation, and the text's full height once drawn.
    desc_moves: usize,
    desc_full: std::rc::Rc<std::cell::Cell<f32>>,
    /// `menu_closed` stops the click that closed the menu from reopening it.
    menu: bool,
    menu_closed: Option<std::time::Instant>,
    /// Chapters after the scanlator filter, and the rows left after the search.
    visible: Arc<Vec<Value>>,
    rows: Vec<usize>,
    ch_filter: ChapterFilter,
    interval: Option<i64>,
    select_mode: bool,
    selected_urls: std::collections::BTreeSet<String>,
    last_selected_row: Option<usize>,
    copied_title: bool,
    search: Entity<TextInput>,
    list: ListState,
    /// The list caches row heights, so re-measure after a zoom change.
    zoom_seen: f32,
    items: Vec<Item>,
    status: SharedString,
    updating: bool,
    /// The last update didn't load, so the site may want a sign-in.
    failed: bool,
    /// Read state of each chapter in `visible`, and the bookmarked urls, from the saved record.
    read: Vec<bool>,
    partial: Vec<Option<ChapterProgress>>,
    bookmarks: std::collections::BTreeSet<String>,
    /// Folder names of the chapters on disk.
    downloaded: std::collections::HashSet<String>,
    /// The categories menu, and when it last closed so the click that closed it doesn't reopen it.
    cat_menu: bool,
    cat_closed: Option<std::time::Instant>,
    cat_scroll: ScrollHandle,
    scan_scroll: ScrollHandle,
    cat_focus: FocusHandle,
    cat_prev: Option<FocusHandle>,
    cat_typed: Entity<TextInput>,
    /// Forgets what was typed after a pause
    cat_forget: Option<gpui::Task<()>>,
    /// The chapter whose actions menu is open, and where.
    row_menu: Option<(usize, gpui::Point<gpui::Pixels>)>,
    /// The trackers drawer, over the panel while open.
    tracking: Option<Entity<crate::tracking::Tracking>>,
    /// Bumped when the store, downloads, chapters, scanlator filter or search change. The chapter rows are only
    /// rebuilt then, since that copies every chapter.
    data_gen: u64,
    built: Option<u64>,
    series_sig: u64,
    /// The search text the rows are filtered by.
    query: String,
    groups: Vec<(String, usize)>,
    desc_blocks: Vec<crate::rich::Block>,
    dl_completed_gen: u64,
    had_active_downloads: bool,
    /// The download choices beside the chapter sort, and when they last closed
    dl_menu: bool,
    dl_closed: Option<std::time::Instant>,
    /// How far each tracker icon's colour has filled, for the ones that have been hovered
    link_fills: std::collections::HashMap<i64, Fill>,
    edit_open: bool,
    ov_title: Entity<TextInput>,
    ov_author: Entity<TextInput>,
    ov_artist: Entity<TextInput>,
    ov_genre: Entity<TextInput>,
    ov_desc: Entity<TextInput>,
    ov_cover: Entity<TextInput>,
    ov_status: Option<i64>,
    ov_notes: Entity<TextInput>,
    ov_year: Entity<TextInput>,
    ov_month: Entity<TextInput>,
    ov_day: Entity<TextInput>,
    ov_note: String,
    merge_open: bool,
    merge_search: Entity<TextInput>,
    merge_scroll: ScrollHandle,
    merge_confirm: Option<(String, String)>,
    scan_search: Entity<TextInput>,
    scan_include: std::collections::HashSet<String>,
    dl_range_from: Entity<TextInput>,
    dl_range_to: Entity<TextInput>,
    copied_share: bool,
    recs_open: bool,
    recs_loading: bool,
    recs: Option<Result<Vec<crate::recs::Rec>, String>>,
    confirm_action: Option<&'static str>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<MangaEvent> for MangaView {}

impl MangaView {
    pub fn new(source: Source, cache: Entity<ImageCache>, store: Entity<Store>, manga: Value, cx: &mut Context<Self>) -> Self {
        Self::build(source, cache, store, manga, None, cx)
    }

    /// A series shown from its downloads alone: no network, and only these chapters.
    pub fn local(source: Source, cache: Entity<ImageCache>, store: Entity<Store>, manga: Value, chapters: Vec<Value>, cx: &mut Context<Self>) -> Self {
        Self::build(source, cache, store, manga, Some(chapters), cx)
    }

    fn build(source: Source, cache: Entity<ImageCache>, store: Entity<Store>, manga: Value, local: Option<Vec<Value>>, cx: &mut Context<Self>) -> Self {
        let is_local = local.is_some();
        // Saved series show their stored chapters straight away until the update below lands.
        let saved = if is_local {
            store.read(cx).get(&source.id, manga["url"].as_str().unwrap_or_default()).cloned()
        } else {
            let url = manga["url"].as_str().unwrap_or_default().to_string();
            store.update(cx, |s, _| {
                s.ensure_chapters(&source.id, &url);
                s.get(&source.id, &url).cloned()
            })
        };
        let search = cx.new(|cx| TextInput::new("Search chapters…", cx));
        let downloads = crate::downloads::get(cx);
        let (dl_completed_gen, had_active_downloads) = {
            let dl = downloads.read(cx);
            (dl.completed_gen, dl.touches_series(&source.id, manga["title"].as_str().unwrap_or_default()))
        };
        let cat_focus = cx.focus_handle();
        let cat_typed = cx.new(|cx| TextInput::unseen(cat_focus.clone(), cx));
        let subs = vec![
            cx.observe(&cat_typed, Self::on_cat_typed),
            cx.on_release(|this, cx| {
                let backdrop = this.backdrop.take().map(|(_, blurred)| blurred);
                let large = this.zoom.take().filter(|z| z.full).map(|z| z.image);
                crate::drop_images(cx, None, backdrop.into_iter().chain(large).collect());
            }),
            cx.observe(&store, |this, _, cx| {
                let sig = this.compute_series_sig(cx);
                if sig != this.series_sig {
                    this.series_sig = sig;
                    this.changed(cx);
                } else {
                    cx.notify();
                }
            }),
            cx.subscribe(&search, |_, _, _: &InputEvent, cx| cx.notify()),
            // The input only emits on Enter, and also notifies when just the cursor moves, so compare the text.
            cx.observe(&search, |this, search, cx| {
                let query = search.read(cx).text.trim().to_lowercase();
                if query != this.query {
                    this.query = query;
                    this.changed(cx);
                }
            }),
            cx.observe(&downloads, |this, downloads, cx| this.on_downloads(downloads, cx)),
        ];
        let mut subs = subs;
        let status = if is_local {
            String::new()
        } else if !source.installed {
            format!("{} isn't installed. Showing what was saved.", source.name)
        } else {
            String::new()
        };
        let downloaded = crate::downloads::downloaded(&source, manga["title"].as_str().unwrap_or_default());
        let chapters = local.map(Arc::new).or_else(|| saved.as_ref().map(|s| s.chapters.clone())).unwrap_or_default();
        let groups = scanlator_counts(&chapters);
        let desc_blocks = manga["description"].as_str().filter(|t| !t.trim().is_empty()).map(crate::rich::parse).unwrap_or_default();
        let title = manga["title"].as_str().unwrap_or_default();
        let is_local_source = source.id == crate::local::SOURCE_ID;
        let folder = if is_local_source {
            let dir = std::path::PathBuf::from(manga["url"].as_str().unwrap_or_default());
            dir.is_dir().then(|| Folder { key: local_key(&dir), chapter: earliest_chapter(&chapters), dir })
        } else if is_local {
            crate::downloads::series_dir(&source, title).map(|dir| Folder { key: local_key(&dir), chapter: earliest_chapter(&chapters), dir })
        } else {
            None
        };
        let plain = |ph: &str, cx: &mut Context<Self>| {
            let ph = ph.to_string();
            cx.new(|cx| {
                let mut t = TextInput::new(ph, cx);
                t.icon = false;
                t
            })
        };
        let ov_title = plain("Custom title (blank = default)", cx);
        let ov_author = plain("Custom author", cx);
        let ov_artist = plain("Custom artist", cx);
        let ov_genre = plain("Custom genres (comma-separated)", cx);
        let ov_cover = plain("Local image path (blank = default)", cx);
        let ov_year = plain("Year", cx);
        let ov_month = plain("Month", cx);
        let ov_day = plain("Day", cx);
        let ov_desc = cx.new(|cx| {
            let mut t = TextInput::new("Custom description (blank = default)…", cx);
            t.icon = false;
            t.multiline = true;
            t.lines_shown = 3;
            t
        });
        let ov_notes = cx.new(|cx| {
            let mut t = TextInput::new("Personal notes (Enter for newline)…", cx);
            t.icon = false;
            t.multiline = true;
            t.lines_shown = 4;
            t
        });
        let merge_search = cx.new(|cx| TextInput::new("Filter library series to merge…", cx));
        let scan_search = cx.new(|cx| {
            let mut t = TextInput::new("Filter scanlators…", cx);
            t.compact = true;
            t
        });
        subs.push(cx.observe(&merge_search, |_, _, cx| cx.notify()));
        subs.push(cx.observe(&scan_search, |_, _, cx| cx.notify()));
        let dl_num = |ph: &'static str, cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut t = TextInput::new(ph, cx);
                t.icon = false;
                t.compact = true;
                t.decimal = true;
                t
            })
        };
        let dl_range_from = dl_num("From", cx);
        let dl_range_to = dl_num("To", cx);
        let default_filter = &store.read(cx).prefs().chapter_filter;
        let ch_filter = ChapterFilter::ALL.into_iter().find(|f| f.label() == default_filter).unwrap_or(ChapterFilter::All);
        let mut view = MangaView {
            folder,
            source,
            cache,
            store,
            covers: Covers::default(),
            backdrop: None,
            last_cover: None,
            adaptive_tint: None,
            zoom: None,
            zoom_gen: 0,
            cover_rev: 0,
            thumb_at: Default::default(),
            manga,
            chapters,
            hidden: if is_local { vec![] } else { saved.as_ref().map(|s| s.hidden_scanlators.clone()).unwrap_or_default() },
            chosen: is_local || saved.as_ref().is_some_and(|s| s.scanlators_chosen),
            tags_open: false,
            desc_open: false,
            desc_moves: 0,
            desc_full: Default::default(),
            local: is_local,
            // NANO_DEMO_MODE=series-menu opens with the scanlator menu shown (for testing).
            menu: crate::demo_mode() == "series-menu",
            menu_closed: None,
            visible: Arc::default(),
            rows: vec![],
            ch_filter,
            interval: None,
            select_mode: false,
            selected_urls: Default::default(),
            last_selected_row: None,
            copied_title: false,
            search,
            zoom_seen: 0.,
            list: ListState::new(0, ListAlignment::Top, u(800.)),
            items: vec![],
            read: vec![],
            partial: vec![],
            bookmarks: Default::default(),
            row_menu: None,
            cat_menu: false,
            cat_closed: None,
            cat_scroll: ScrollHandle::new(),
            scan_scroll: ScrollHandle::new(),
            cat_focus,
            cat_prev: None,
            cat_typed,
            cat_forget: None,
            downloaded,
            tracking: None,
            status: status.into(),
            data_gen: 0,
            built: None,
            series_sig: 0,
            query: String::new(),
            groups,
            desc_blocks,
            dl_completed_gen,
            had_active_downloads,
            dl_menu: false,
            dl_closed: None,
            link_fills: Default::default(),
            edit_open: false,
            ov_title,
            ov_author,
            ov_artist,
            ov_genre,
            ov_desc,
            ov_cover,
            ov_status: None,
            ov_notes,
            ov_year,
            ov_month,
            ov_day,
            ov_note: String::new(),
            merge_open: false,
            merge_search,
            merge_scroll: ScrollHandle::new(),
            merge_confirm: None,
            scan_search,
            scan_include: Default::default(),
            dl_range_from,
            dl_range_to,
            copied_share: false,
            recs_open: false,
            recs_loading: false,
            recs: None,
            confirm_action: None,
            updating: false,
            failed: false,
            _subs: subs,
        };
        view.update(cx);
        view
    }

    fn update(&mut self, cx: &mut Context<Self>) {
        if self.updating || self.local || !self.source.installed {
            return; // extension's gone, so show what was saved
        }
        if self.source.id == crate::local::SOURCE_ID {
            let dir = std::path::PathBuf::from(self.url());
            self.updating = true;
            cx.spawn(async move |this, cx| {
                let chs = cx.background_executor().spawn(async move { crate::local::chapters(&dir) }).await;
                let _ = this.update(cx, |this, cx| {
                    this.updating = false;
                    this.chapters = Arc::new(chs);
                    if let Some(f) = &mut this.folder
                        && f.chapter.is_none()
                    {
                        f.chapter = earliest_chapter(&this.chapters);
                    }
                    this.groups = scanlator_counts(&this.chapters);
                    this.status = "".into();
                    this.changed(cx);
                    this.save_if_known(cx);
                });
            })
            .detach();
            return;
        }
        let saved = self.store.read(cx).get(&self.source.id, self.url()).map(|s| s.manga.clone());
        let request = json!({ "manga": saved.as_ref().unwrap_or(&self.manga), "chapters": &*self.chapters });
        let source = self.source.clone();
        self.updating = true;
        self.failed = false;
        self.status = if self.chapters.is_empty() { "loading chapters…".into() } else { "".into() };
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = source.call(cx, "update", request).await;
            let _ = this.update(cx, |this, cx| {
                this.updating = false;
                match result {
                    Ok(v) => {
                        this.manga = v["manga"].clone();
                        this.desc_blocks = this.manga["description"].as_str().filter(|t| !t.trim().is_empty()).map(crate::rich::parse).unwrap_or_default();
                        let fresh = v["chapters"].as_array().cloned().unwrap_or_default();
                        this.chapters = Arc::new(crate::store::Store::merge_refreshed_chapters(&this.source.id, &this.chapters, fresh));
                        this.groups = scanlator_counts(&this.chapters);
                        this.changed(cx);
                        this.status = "".into();
                        this.save_if_known(cx);
                        if crate::demo().is_some() && !this.chapters.is_empty() && !crate::demo_mode().starts_with("series") {
                            let last = this.chapters.len() - 1;
                            let url = this.chapters[last]["url"].as_str().unwrap_or_default();
                            let preserve = this.store.read(cx).prefs().preserve_position_on_read;
                            let page = this.store.read(cx).get(&this.source.id, this.url()).map_or(0, |s| s.resume_page_with(url, preserve));
                            cx.emit(MangaEvent::Read { chapters: this.chapters.clone(), index: last, page });
                        }
                    }
                    Err(e) => {
                        this.status = e.into();
                        this.failed = true;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Opens the source's site in the app to sign in, then loads the series again.
    fn open_site(&mut self, cx: &mut Context<Self>) {
        let closed = crate::challenge::browse(cx, &self.source);
        cx.spawn(async move |this, cx| {
            if closed.await.is_ok() {
                let _ = this.update(cx, |this, cx| this.update(cx));
            }
        })
        .detach();
    }

    // Fetching details alone should never create a library record.
    fn save_if_known(&self, cx: &mut Context<Self>) {
        if self.store.read(cx).get(&self.source.id, self.url()).is_some() {
            self.save(cx, |_| {});
        }
    }

    fn save(&self, cx: &mut Context<Self>, f: impl FnOnce(&mut crate::store::Series)) {
        let (source, manga, chapters, hidden, chosen, local) =
            (self.source.clone(), self.manga.clone(), self.chapters.clone(), self.hidden.clone(), self.chosen, self.local);
        self.store.update(cx, |store, cx| {
            store.update(&source.id, &source.name, &manga, cx, |s| {
                s.manga = manga.clone();
                if !local || s.chapters.is_empty() {
                    s.chapters = chapters;
                    s.hidden_scanlators = hidden;
                    s.scanlators_chosen = chosen;
                }
                f(s);
            });
        });
    }

    fn toggle_library(&mut self, cx: &mut Context<Self>) {
        let (source, manga) = (self.source.clone(), self.manga.clone());
        if self.store.read(cx).get(&self.source.id, self.url()).is_some_and(|s| s.in_library) {
            self.save(cx, |_| {});
            let url = self.url().to_string();
            return self.store.update(cx, |store, cx| store.remove_from_library(&source.id, &url, cx));
        }
        crate::menu::request_add(source, manga, Some(cx.weak_entity()), cx);
    }

    pub(crate) fn add_confirmed(&mut self, cx: &mut Context<Self>) {
        let defaults = self.store.read(cx).default_category_ids();
        self.save(cx, |s| {
            s.in_library = true;
            s.added_at = now_ms();
            if s.categories.is_empty() && !defaults.is_empty() {
                s.categories = defaults;
            }
        });
        let auto_link = self.store.read(cx).prefs().auto_link_tracker;
        let has_track = self.store.read(cx).get(&self.source.id, self.url()).is_some_and(|s| !s.tracks.is_empty());
        if auto_link && !has_track {
            self.open_tracking(cx);
        }
    }

    fn open_edit_override(&mut self, cx: &mut Context<Self>) {
        let local_info = self.folder.as_ref().and_then(|f| crate::local::read_comic_info(&f.dir));
        let ov = self.store.read(cx).override_for(&self.source.id, self.url()).cloned().unwrap_or_default();
        let seed = |ov_val: String, xml_val: Option<&str>| {
            if !ov_val.trim().is_empty() { ov_val } else { xml_val.unwrap_or_default().to_string() }
        };
        self.ov_title.update(cx, |i, cx| i.set_text(seed(ov.title, local_info.as_ref().and_then(|x| x.title.as_deref())), cx));
        self.ov_author.update(cx, |i, cx| i.set_text(seed(ov.author, local_info.as_ref().and_then(|x| x.author.as_deref())), cx));
        self.ov_artist.update(cx, |i, cx| i.set_text(seed(ov.artist, local_info.as_ref().and_then(|x| x.artist.as_deref())), cx));
        self.ov_genre.update(cx, |i, cx| i.set_text(seed(ov.genre, local_info.as_ref().and_then(|x| x.genre.as_deref())), cx));
        self.ov_desc.update(cx, |i, cx| i.set_text(seed(ov.description, local_info.as_ref().and_then(|x| x.summary.as_deref())), cx));
        self.ov_cover.update(cx, |i, cx| i.set_text(ov.cover_path, cx));
        self.ov_status = ov.status.or_else(|| local_info.as_ref().and_then(|x| x.status));
        self.ov_notes.update(cx, |i, cx| i.set_text(ov.notes, cx));
        self.ov_note.clear();
        if let Some(parsed) = local_info {
            self.ov_year.update(cx, |i, cx| i.set_text(parsed.year.map_or_else(String::new, |v| v.to_string()), cx));
            self.ov_month.update(cx, |i, cx| i.set_text(parsed.month.map_or_else(String::new, |v| v.to_string()), cx));
            self.ov_day.update(cx, |i, cx| i.set_text(parsed.day.map_or_else(String::new, |v| v.to_string()), cx));
        } else {
            self.ov_year.update(cx, |i, cx| i.clear(cx));
            self.ov_month.update(cx, |i, cx| i.clear(cx));
            self.ov_day.update(cx, |i, cx| i.clear(cx));
        }
        self.confirm_action = None;
        self.edit_open = true;
        cx.notify();
    }

    fn pick_cover_image(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose cover image".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let _ = this.update(cx, |this, cx| {
                this.ov_cover.update(cx, |i, cx| i.set_text(path.to_string_lossy().into_owned(), cx));
                if let Some(dir) = this.folder.as_ref().map(|f| f.dir.clone()) {
                    match crate::local::save_custom_cover(&dir, &path) {
                        Ok(dest) => {
                            this.cover_rev = this.cover_rev.wrapping_add(1);
                            if let Some(f) = &mut this.folder {
                                f.key = local_key(&dir);
                            }
                            this.ov_cover.update(cx, |i, cx| i.set_text(dest.to_string_lossy().into_owned(), cx));
                            this.ov_note = format!("Saved local cover as {}", dest.file_name().unwrap_or_default().to_string_lossy());
                        }
                        Err(e) => this.ov_note = format!("Cover override set (local copy skipped: {e})"),
                    }
                } else {
                    this.ov_note = "Cover override path selected. Click Save to apply.".into();
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_local_comic_info(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.folder.as_ref().map(|f| f.dir.clone()) else { return };
        let opt_txt = |s: &Entity<TextInput>, cx: &gpui::App| {
            let t = s.read(cx).text.trim().to_string();
            (!t.is_empty()).then_some(t)
        };
        let parse_opt_num = |s: &Entity<TextInput>, label: &str, cx: &gpui::App| -> Result<Option<i64>, String> {
            let raw = s.read(cx).text.trim();
            if raw.is_empty() {
                return Ok(None);
            }
            raw.parse::<i64>()
                .map(Some)
                .map_err(|_| format!("{label} must be a whole number."))
        };
        let (year, month, day) = match (
            parse_opt_num(&self.ov_year, "Year", cx),
            parse_opt_num(&self.ov_month, "Month", cx),
            parse_opt_num(&self.ov_day, "Day", cx),
        ) {
            (Ok(y), Ok(m), Ok(d)) => (y, m, d),
            (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => {
                self.ov_note = e;
                return cx.notify();
            }
        };
        if let Err(e) = crate::local::validate_date(year, month, day) {
            self.ov_note = e;
            return cx.notify();
        }
        let info = crate::local::ComicInfo {
            title: opt_txt(&self.ov_title, cx).or_else(|| Some(self.title())),
            chapter_title: None,
            author: opt_txt(&self.ov_author, cx),
            artist: opt_txt(&self.ov_artist, cx),
            summary: opt_txt(&self.ov_desc, cx),
            genre: opt_txt(&self.ov_genre, cx),
            manga: None,
            status: self.ov_status,
            number: None,
            scanlator: None,
            year,
            month,
            day,
        };
        self.ov_note = match crate::local::write_comic_info(&dir, &info) {
            Ok(p) => format!("Saved {}", p.file_name().unwrap_or_default().to_string_lossy()),
            Err(e) => format!("Couldn't save ComicInfo.xml: {e}"),
        };
        cx.notify();
    }

    fn save_override(&mut self, cx: &mut Context<Self>) {
        let mut ov = self.store.read(cx).override_for(&self.source.id, self.url()).cloned().unwrap_or_default();
        ov.title = self.ov_title.read(cx).text.trim().to_string();
        ov.author = self.ov_author.read(cx).text.trim().to_string();
        ov.artist = self.ov_artist.read(cx).text.trim().to_string();
        ov.genre = self.ov_genre.read(cx).text.trim().to_string();
        ov.description = self.ov_desc.read(cx).text.trim().to_string();
        ov.cover_path = self.ov_cover.read(cx).text.trim().to_string();
        ov.status = self.ov_status;
        ov.notes = self.ov_notes.read(cx).text.trim().to_string();
        let (src, url) = (self.source.id.clone(), self.url().to_string());
        self.store.update(cx, |s, cx| s.set_override(&src, &url, ov, cx));
        self.cover_rev = self.cover_rev.wrapping_add(1);
        self.edit_open = false;
        self.confirm_action = None;
        cx.notify();
    }

    fn share_link(&mut self, cx: &mut Context<Self>) {
        let (source, manga, title) = (self.source.clone(), self.manga.clone(), self.title());
        let fallback_url = {
            let base = source.base_url.trim_end_matches('/');
            let rel = manga["url"].as_str().unwrap_or_default();
            if rel.starts_with("http") {
                rel.to_owned()
            } else if !base.is_empty() && !rel.is_empty() {
                format!("{base}{rel}")
            } else {
                title.clone()
            }
        };
        if source.installed && !self.local && source.id != crate::local::SOURCE_ID {
            cx.spawn(async move |this, cx| {
                let link = source
                    .call(cx, "mangaUrl", json!({ "manga": manga }))
                    .await
                    .ok()
                    .and_then(|v| v.as_str().filter(|u| u.starts_with("http")).map(str::to_owned))
                    .unwrap_or(fallback_url);
                let _ = this.update(cx, |this, cx| {
                    cx.write_clipboard(gpui::ClipboardKind::Standard, gpui::ClipboardItem::new_string(link));
                    this.copied_share = true;
                    cx.notify();
                    cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(std::time::Duration::from_secs(2)).await;
                        let _ = this.update(cx, |this, cx| {
                            if this.copied_share {
                                this.copied_share = false;
                                cx.notify();
                            }
                        });
                    })
                    .detach();
                });
            })
            .detach();
        } else {
            cx.write_clipboard(gpui::ClipboardKind::Standard, gpui::ClipboardItem::new_string(fallback_url));
            self.copied_share = true;
            cx.notify();
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(std::time::Duration::from_secs(2)).await;
                let _ = this.update(cx, |this, cx| {
                    if this.copied_share {
                        this.copied_share = false;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    fn toggle_recs(&mut self, cx: &mut Context<Self>) {
        self.recs_open = !self.recs_open;
        if self.recs_open && self.recs.is_none() && !self.recs_loading {
            let (incognito, hidden) = {
                let store = self.store.read(cx);
                let url = self.manga["url"].as_str().unwrap_or_default();
                let hidden = match store.get(&self.source.id, url) {
                    Some(s) => {
                        store.hides_series(crate::store::Area::Library, s)
                            || s.categories.iter().any(|c| store.prefs().hidden_categories.contains(c))
                    }
                    None => store.hides(crate::store::Area::Library, &self.source.id),
                };
                (store.prefs().incognito, hidden)
            };
            if let Err(msg) = crate::recs::check_privacy(incognito, hidden) {
                self.recs = Some(Err(msg));
                return cx.notify();
            }
            self.recs_loading = true;
            let title = self.title();
            cx.spawn(async move |this, cx| {
                let res = cx.background_executor().spawn(async move { crate::recs::fetch_checked(&title, incognito, hidden) }).await;
                let _ = this.update(cx, |this, cx| {
                    this.recs_loading = false;
                    this.recs = Some(res);
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    /// `None` clears both include and exclude filters; `Some(name)` cycles Off → Include (+) → Exclude (−) → Off.
    fn toggle_scanlator(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        match name {
            None => {
                self.hidden.clear();
                self.scan_include.clear();
            }
            Some(name) => {
                let inc = self.scan_include.contains(&name);
                let exc = self.hidden.contains(&name);
                if !inc && !exc {
                    self.scan_include.insert(name);
                } else if inc {
                    self.scan_include.remove(&name);
                    self.hidden.push(name);
                } else {
                    self.hidden.retain(|h| *h != name);
                }
            }
        }
        self.chosen = true;
        self.save_if_known(cx);
        self.changed(cx);
    }

    fn title(&self) -> String {
        self.manga["title"].as_str().unwrap_or_default().to_string()
    }

    /// Opens the series' page on the source's site in the default browser. The extension builds the link.
    fn open_in_browser(&mut self, cx: &mut Context<Self>) {
        let (source, manga) = (self.source.clone(), self.manga.clone());
        cx.spawn(async move |this, cx| {
            let result = source.call(cx, "mangaUrl", json!({ "manga": manga })).await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(v) if v.as_str().is_some_and(|u| u.starts_with("http")) => cx.open_url(v.as_str().unwrap_or_default()),
                Ok(_) => {
                    this.status = "The source didn't give a link for this series".into();
                    cx.notify();
                }
                Err(e) => {
                    this.status = e.into();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn refresh_downloaded(&mut self, cx: &mut Context<Self>) {
        self.downloaded = crate::downloads::downloaded(&self.source, &self.title());
        self.changed(cx);
    }

    fn on_downloads(&mut self, downloads: Entity<crate::downloads::Downloads>, cx: &mut Context<Self>) {
        let title = self.title();
        let (completed_gen, last_completed, touches) = {
            let dl = downloads.read(cx);
            (dl.completed_gen, dl.last_completed.clone(), dl.touches_series(&self.source.id, &title))
        };
        let mut notify = false;
        if completed_gen != self.dl_completed_gen {
            self.dl_completed_gen = completed_gen;
            if let Some((sid, t, ch_name)) = last_completed
                && sid == self.source.id
                && t == title
            {
                self.downloaded.insert(ch_name);
                if self.local {
                    self.data_gen += 1;
                }
                notify = true;
            }
        }
        if touches || self.had_active_downloads {
            self.had_active_downloads = touches;
            notify = true;
        }
        if notify {
            cx.notify();
        }
    }

    /// Something the chapter rows are built from changed.
    fn compute_series_sig(&self, cx: &App) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::hash::DefaultHasher::new();
        let store = self.store.read(cx);
        if let Some(s) = store.get(&self.source.id, self.url()) {
            Arc::as_ptr(&s.chapters).hash(&mut h);
            s.chapters.len().hash(&mut h);
            s.marks.hash(&mut h);
            s.bookmarks.hash(&mut h);
            s.chapter_progress.len().hash(&mut h);
            s.hidden_scanlators.hash(&mut h);
            s.scanlators_chosen.hash(&mut h);
            s.progress.as_ref().map(|p| (&p.chapter_url, p.page, p.at)).hash(&mut h);
        }
        let p = store.prefs();
        p.chapters_oldest_first.hash(&mut h);
        p.library_options.chapter_sort.hash(&mut h);
        p.chapter_numbers.hash(&mut h);
        h.finish()
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.data_gen += 1;
        cx.notify();
    }

    fn job(&self, i: usize) -> crate::downloads::Job {
        let ch = self.visible[i].clone();
        crate::downloads::Job { source: self.source.for_chapter(&ch), title: self.title(), manga: self.manga.clone(), chapter: ch }
    }

    fn is_downloaded(&self, i: usize) -> bool {
        self.downloaded.contains(&crate::downloads::chapter_name(&self.visible[i]))
    }

    fn download(&mut self, rows: Vec<usize>, cx: &mut Context<Self>) {
        let jobs = rows.into_iter().map(|i| self.job(i)).collect();
        crate::downloads::get(cx).update(cx, |d, cx| d.enqueue(jobs, cx));
        self.row_menu = None;
        cx.notify();
    }

    fn mark(&mut self, urls: &[String], read: bool, cx: &mut Context<Self>) {
        let (duplicates, del_manual) = {
            let p = self.store.read(cx).prefs();
            (p.mark_duplicates_read, p.auto_delete_on_manual_mark)
        };
        // Store::update owns track_on_mark_read pushing via track::advance + Store::push_track (token refresh + error surfacing).
        self.edit(cx, |s| s.mark_chapters(urls, read, duplicates));
        if read && del_manual {
            let src_id = self.source.id.clone();
            let manga_url = self.url().to_string();
            let title = self.title();
            let jobs: Vec<_> = self
                .visible
                .iter()
                .filter(|c| c["url"].as_str().is_some_and(|u| urls.iter().any(|k| k == u)))
                .filter(|c| {
                    let u = c["url"].as_str().unwrap_or_default();
                    self.store.read(cx).auto_delete_allowed(&src_id, &manga_url, u, true)
                })
                .map(|c| (self.source.for_chapter(c), c.clone()))
                .collect();
            if !jobs.is_empty() {
                crate::store::spawn_bg("dl-delete", move || {
                    for (src, ch) in jobs {
                        crate::downloads::delete(&src, &title, &ch);
                    }
                });
            }
        }
    }

    /// Changes the saved record, creating it if needed.
    fn edit(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut crate::store::Series)) {
        self.save(cx, f);
        self.row_menu = None;
        crate::sync::run(self.store.clone(), cx);
        cx.notify();
    }

    fn open_tracking(&mut self, cx: &mut Context<Self>) {
        let key = (self.source.id.clone(), self.url().to_string());
        let (store, cache, title) = (self.store.clone(), self.cache.clone(), self.title());
        let view = cx.new(|cx| crate::tracking::Tracking::new(store, cache, key, title, cx));
        self._subs.push(cx.subscribe(&view, |this, _, _: &crate::tracking::Close, cx| {
            this.tracking = None;
            let (src, url) = (this.source.id.clone(), this.url().to_string());
            this.store.update(cx, |s, cx| {
                s.sync_tracks_from_remote(&src, &url, cx);
                let synced = s.sync_tracks_to_local(&src, &url, cx);
                if synced > 0 {
                    cx.notify();
                }
            });
            this.changed(cx);
        }));
        self.tracking = Some(view);
        cx.notify();
    }

    pub fn close_overlay(&mut self, cx: &mut Context<Self>) -> bool {
        if self.zoom.is_some() {
            self.close_cover(cx);
            return true;
        }
        if self.edit_open {
            self.edit_open = false;
            cx.notify();
            return true;
        }
        if self.merge_open {
            self.merge_open = false;
            self.merge_confirm = None;
            cx.notify();
            return true;
        }
        if self.recs_open {
            self.recs_open = false;
            cx.notify();
            return true;
        }
        if self.cat_menu {
            self.cat_menu = false;
            cx.notify();
            return true;
        }
        if self.tracking.take().is_some() {
            cx.notify();
            return true;
        }
        if self.dl_menu {
            self.dl_menu = false;
            cx.notify();
            return true;
        }
        if self.menu {
            self.menu = false;
            cx.notify();
            return true;
        }
        if self.row_menu.take().is_some() {
            cx.notify();
            return true;
        }
        if self.select_mode {
            self.select_mode = false;
            self.selected_urls.clear();
            cx.notify();
            return true;
        }
        false
    }

    fn url_of(&self, i: usize) -> String {
        self.visible[i]["url"].as_str().unwrap_or_default().to_string()
    }

    fn open_cats(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cat_menu = true;
        self.cat_prev = window.focused(cx);
        self.cat_typed.update(cx, |t, cx| t.clear(cx));
        self.cat_scroll.set_offset(Point::default());
        window.focus(&self.cat_focus, cx);
        cx.notify();
    }

    fn close_cats(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.cat_menu {
            return;
        }
        self.cat_menu = false;
        match self.cat_prev.take() {
            Some(prev) => window.focus(&prev, cx),
            None => window.blur(cx),
        }
        cx.notify();
    }

    fn on_cat_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        let erase = k.key == "backspace" && !(k.modifiers.platform || k.modifiers.control || k.modifiers.alt);
        if erase || self.cat_typed.read(cx).is_composing() {
            self.cat_typed.update(cx, |t, cx| t.on_key(ev, window, cx));
        } else if k.key == "escape" {
            self.close_cats(window, cx);
            cx.stop_propagation();
        }
    }

    /// Scrolls to the category being typed
    fn on_cat_typed(&mut self, typed: Entity<TextInput>, cx: &mut Context<Self>) {
        let needle = typed.read(cx).text.to_lowercase();
        self.cat_forget = None;
        cx.notify();
        if needle.is_empty() {
            return;
        }
        if let Some(i) = self.store.read(cx).categories().iter().position(|c| c.name.to_lowercase().starts_with(&needle)) {
            self.cat_scroll.scroll_to_top_of_item(i);
        }
        self.cat_forget = Some(cx.spawn(async move |_, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(1500)).await;
            typed.update(cx, |t, cx| {
                if !t.is_composing() {
                    t.clear(cx);
                }
            });
        }));
    }

    /// An icon per tracker, opening the linked entry, or else a search for the title
    fn tracker_links(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tracks = self.store.read(cx).get(&self.source.id, self.url()).map(|s| s.tracks.clone()).unwrap_or_default();
        let title = self.title();
        div().w_full().flex().justify_center().gap(u(18.)).children(crate::track::TRACKERS.map(|tracker| {
            // Synced entries can come from elsewhere, so only web addresses are opened
            let entry = tracks
                .iter()
                .find(|t| t.tracker == tracker && (t.url.starts_with("https://") || t.url.starts_with("http://")))
                .map(|t| t.url.clone());
            let linked = entry.is_some();
            let url = entry.unwrap_or_else(|| crate::track::search_url(tracker, &title));
            let tip = format!("{} {}", if linked { "Open on" } else { "Search" }, crate::track::name(tracker));
            let (plain, colour) = crate::track::icons(tracker);
            let fill = self.link_fills.get(&tracker).copied();
            let layer = div().absolute().top_0().left_0().size_full();
            let colour = match fill {
                None => layer.into_any_element(),
                Some(f) if f.since.elapsed() >= FILL => layer.when(f.over, |d| d.child(ink(colour, 1.))).into_any_element(),
                Some(f) => layer
                    .with_animation(("tracker-fill", tracker as usize * 100_000 + f.moves), gpui::Animation::new(FILL).with_easing(gpui::ease_in_out), move |d, t| d.child(ink(colour, f.from + (f.target() - f.from) * t)))
                    .into_any_element(),
            };
            div()
                .id(("tracker-link", tracker as usize))
                .relative()
                .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                    let last = this.link_fills.get(&tracker).copied();
                    let next = Fill { over: *over, moves: last.map_or(0, |f| f.moves + 1), from: last.map_or(0., |f| f.now()), since: std::time::Instant::now() };
                    this.link_fills.insert(tracker, next);
                    cx.notify();
                }))
                .flex_none()
                .size(u(28.))
                .rounded(u(8.))
                .bg(rgb(theme::surface()))
                .border_1()
                .border_color(rgb(theme::line()))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .child(if plain.ends_with(".svg") {
                    gpui::svg().path(plain).size(u(22.)).text_color(rgb(theme::body())).into_any_element()
                } else {
                    img(plain).size(u(28.)).rounded(u(8.)).into_any_element()
                })
                .child(colour)
                .when(linked, |d| d.child(div().absolute().bottom(u(-3.)).right(u(-3.)).size(u(10.)).rounded(u(5.)).border_2().border_color(rgb(theme::panel_bg())).bg(rgb(self.accent_color(cx)))))
                .tooltip(move |_, cx| cx.new(|_| crate::Tip(tip.clone().into())).into())
                .on_click(move |_, _, cx| cx.open_url(&url))
        }))
    }

    fn categories_button(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let all = self.store.read(cx).categories();
        let mine = self.store.read(cx).get(&self.source.id, self.url()).map(|s| s.categories.clone()).unwrap_or_default();
        let names: Vec<String> = all.iter().filter(|c| mine.contains(&c.id)).map(|c| c.name.clone()).collect();
        let label = match names.len() {
            0 => "No category".to_string(),
            1 => names[0].clone(),
            n => format!("{} + {}", names[0], n - 1),
        };
        let button = pill("categories", label, false)
            .border_color(theme::with_alpha(self.accent_color(cx), 0x80))
            .h(u(34.))
            .px(u(10.))
            .text_size(u(12.))
            .max_w(u(114.))
            .truncate()
            .on_click(cx.listener(|this, _, window, cx| {
            let just_closed = this.cat_closed.is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(300));
            if !this.cat_menu && !just_closed {
                this.open_cats(window, cx);
            } else {
                this.close_cats(window, cx);
            }
        }));
        let fill_color = self.accent_color(cx);
        let fill_fg = theme::on(fill_color);
        let rows = all.into_iter().map(|c| {
            let on = mine.contains(&c.id);
            let id = c.id;
            div()
                .id(("category", id as usize))
                .px(u(12.))
                .py(u(8.))
                .flex()
                .items_center()
                .gap(u(10.))
                .rounded(u(6.))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(theme::hover())))
                .child(
                    div()
                        .flex_none()
                        .size(u(16.))
                        .rounded(u(4.))
                        .border_1()
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(on, |d| d.bg(rgb(fill_color)).border_color(rgb(fill_color)).child(crate::check(12., fill_fg)))
                        .when(!on, |d| d.border_color(rgb(theme::line()))),
                )
                .child(div().flex_1().min_w_0().truncate().text_size(u(13.)).child(c.name))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.edit(cx, |s| {
                        if let Some(i) = s.categories.iter().position(|o| *o == id) {
                            s.categories.remove(i);
                        } else {
                            s.categories.push(id);
                        }
                    })
                }))
        });
        let empty = self.store.read(cx).categories().is_empty();
        let bar = scrollbar("manga-cats", self.cat_scroll.clone());
        let typed = self.cat_typed.read(cx);
        let preview = typed
            .is_composing()
            .then(|| typed.composed().px(u(10.)).py(u(6.)).border_b_1().border_color(rgb(theme::rule())).text_size(u(12.5)).text_color(rgb(theme::text())));
        let panel = div()
            .id("categories-menu")
            .track_focus(&self.cat_focus)
            .on_key_down(cx.listener(Self::on_cat_key))
            .occlude()
            .w(u(240.))
            .rounded(u(10.))
            .border_1()
            .border_color(rgb(theme::line()))
            .bg(rgb(theme::surface()))
            .shadow_lg()
            .child(div().absolute().top_0().left(u(10.)).right_0().h(u(28.)).child(ime_hook(self.cat_typed.clone())))
            .children(preview)
            .child(
                div()
                    .id("categories-scroll")
                    .track_scroll(&self.cat_scroll)
                    .max_h(u(360.))
                    .overflow_y_scroll()
                    .p(u(5.))
                    .children(rows)
                    .when(empty, |d| d.child(div().p(u(10.)).text_size(u(13.)).text_color(rgb(theme::muted())).child("No categories yet. Add them in Settings."))),
            )
            .child(bar)
            .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                this.cat_closed = Some(std::time::Instant::now());
                this.close_cats(window, cx);
            }));
        div()
            .relative()
            .flex_none()
            .child(button)
            .when(self.cat_menu, |d| d.child(below_button(panel, 2)))
            .into_any_element()
    }

    /// Chapters that aren't on disk or in the queue, oldest first so they finish in reading order
    fn download_rows(&self, kind: DownloadSet, cx: &App) -> Vec<usize> {
        let states = &crate::downloads::get(cx).read(cx).states;
        kind.select(self.visible.len(), |i| {
            let url = self.visible[i]["url"].as_str().unwrap_or_default();
            (!states.contains_key(url) && !self.is_downloaded(i)).then(|| (self.read[i], self.bookmarks.contains(url)))
        })
    }

    fn download_menu(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let accent = self.accent_text_color(cx);
        let button = div()
            .id("download-chapters")
            .size(u(40.))
            .rounded(u(20.))
            .border_1()
            .border_color(rgb(theme::line()))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|s| s.bg(rgb(theme::surface())))
            .child(gpui::svg().path("icons/download.svg").size(u(15.)).text_color(rgb(accent)))
            .tooltip(|_, cx| cx.new(|_| crate::Tip("Download".into())).into())
            .on_click(cx.listener(|this, _, _, cx| {
                let just_closed = this.dl_closed.is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(300));
                this.dl_menu = !this.dl_menu && !just_closed;
                cx.notify();
            }));
        let panel = self.dl_menu.then(|| {
            let available = self.download_rows(DownloadSet::All, cx);
            let all = available.len();
            let unread = available.iter().filter(|&&i| !self.read[i]).count();
            let bookmarked = available.iter().filter(|&&i| {
                self.visible[i]["url"].as_str().is_some_and(|u| self.bookmarks.contains(u))
            }).count();
            let dl_read: Vec<usize> = (0..self.visible.len())
                .filter(|&i| self.read.get(i).copied().unwrap_or(false) && self.is_downloaded(i))
                .collect();
            let dl_row = |id: &'static str, label: &'static str, count: usize, kind: DownloadSet| {
                div()
                    .id(id)
                    .px(u(12.))
                    .py(u(7.))
                    .flex()
                    .justify_between()
                    .gap(u(12.))
                    .rounded(u(6.))
                    .text_size(u(13.))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(theme::hover())))
                    .child(label)
                    .child(mono(div()).text_color(rgb(theme::faint())).child(count.to_string()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.dl_menu = false;
                        let rows = this.download_rows(kind, cx);
                        this.download(rows, cx)
                    }))
                    .into_any_element()
            };
            let mut choices: Vec<AnyElement> = vec![];
            if unread > 0 {
                for (id, label, limit) in [
                    ("dl-next-1", "Next 1", 1), ("dl-next-5", "Next 5", 5),
                    ("dl-next-10", "Next 10", 10), ("dl-next-25", "Next 25", 25),
                ] {
                    choices.push(dl_row(id, label, unread.min(limit), DownloadSet::Next(limit)));
                }
                choices.push(dl_row("download-unread", "Unread", unread, DownloadSet::Unread));
            }
            if bookmarked > 0 {
                choices.push(dl_row("download-bookmarked", "Bookmarked", bookmarked, DownloadSet::Bookmarked));
            }
            if all > 0 {
                choices.push(dl_row("download-all", "Download all", all, DownloadSet::All));
            }
            if all > 0 {
                let from_in = self.dl_range_from.clone();
                let to_in = self.dl_range_to.clone();
                choices.push(
                    div()
                        .mt(u(4.))
                        .pt(u(8.))
                        .border_t_1()
                        .border_color(rgb(theme::rule()))
                        .px(u(6.))
                        .flex()
                        .flex_col()
                        .gap(u(6.))
                        .child(mono(div()).text_size(u(10.5)).text_color(rgb(theme::faint())).child("RANGE (CH. #)"))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(u(6.))
                                .child(div().flex_1().child(from_in))
                                .child(div().text_size(u(12.)).text_color(rgb(theme::faint())).child("–"))
                                .child(div().flex_1().child(to_in)),
                        )
                        .child(
                            crate::ui::action_button_compact("dl-range-go", "Download range", crate::ui::ButtonTone::Primary)
                                .w_full()
                                .justify_center()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let lo = this.dl_range_from.read(cx).text.trim().parse::<f64>().ok();
                                    let hi = this.dl_range_to.read(cx).text.trim().parse::<f64>().ok();
                                    let Some(lo) = lo.or(hi) else { return };
                                    let hi = hi.unwrap_or(lo).max(lo);
                                    let lo = lo.min(hi);
                                    let states = &crate::downloads::get(cx).read(cx).states;
                                    let rows: Vec<usize> = (0..this.visible.len())
                                        .filter(|&i| {
                                            let url = this.visible[i]["url"].as_str().unwrap_or_default();
                                            if states.contains_key(url) || this.is_downloaded(i) {
                                                return false;
                                            }
                                            let num = crate::chapter_num::chapter_number(&this.visible[i])
                                                .unwrap_or((this.visible.len() - i) as f64);
                                            num >= lo && num <= hi
                                        })
                                        .rev()
                                        .collect();
                                    this.dl_menu = false;
                                    if !rows.is_empty() {
                                        this.download(rows, cx);
                                    }
                                })),
                        )
                        .into_any_element(),
                );
            }
            if !dl_read.is_empty() {
                let n = dl_read.len();
                let armed = self.confirm_action == Some("dl-delete-read");
                choices.push(
                    div()
                        .id("dl-delete-read")
                        .mt(u(4.))
                        .pt(u(8.))
                        .border_t_1()
                        .border_color(rgb(theme::rule()))
                        .px(u(12.))
                        .py(u(7.))
                        .flex()
                        .justify_between()
                        .gap(u(12.))
                        .rounded(u(6.))
                        .text_size(u(13.))
                        .text_color(rgb(theme::accent_text()))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(theme::hover())))
                        .child(if armed { "Confirm delete read?" } else { "Delete read" })
                        .child(mono(div()).text_color(rgb(theme::faint())).child(n.to_string()))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this.confirm_action != Some("dl-delete-read") {
                                this.confirm_action = Some("dl-delete-read");
                                cx.notify();
                                return;
                            }
                            this.confirm_action = None;
                            this.dl_menu = false;
                            let jobs: Vec<_> = dl_read.iter().map(|&i| this.job(i)).collect();
                            cx.spawn(async move |this, cx| {
                                let (tx, rx) = futures::channel::oneshot::channel();
                                crate::store::spawn_bg("dl-delete", move || {
                                    for job in jobs {
                                        crate::downloads::delete(&job.source, &job.title, &job.chapter);
                                    }
                                    let _ = tx.send(());
                                });
                                let _ = rx.await;
                                let _ = this.update(cx, |this, cx| {
                                    crate::downloads::bump_disk_gen();
                                    this.refresh_downloaded(cx);
                                });
                            }).detach();
                        }))
                        .into_any_element(),
                );
            }
            let nothing = choices.is_empty();
            let panel = div()
                .id("download-choices")
                .occlude()
                .w(u(230.))
                .p(u(5.))
                .rounded(u(10.))
                .border_1()
                .border_color(rgb(theme::line()))
                .bg(rgb(theme::surface()))
                .shadow_lg()
                .children(choices)
                .when(nothing, |d| d.child(div().px(u(12.)).py(u(7.)).text_size(u(13.)).text_color(rgb(theme::muted())).child("Nothing left to download")))
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.dl_menu = false;
                    this.dl_closed = Some(std::time::Instant::now());
                    cx.notify();
                }));
            below_button(panel, 1)
        });
        div().flex_none().relative().child(button).children(panel).into_any_element()
    }

    fn download_badge(&self, i: usize, cx: &App) -> Option<AnyElement> {
        use crate::downloads::State;
        let state = crate::downloads::get(cx).read(cx).states.get(&self.url_of(i)).cloned();
        let text = |t: String, color: u32| mono(div()).flex_none().text_size(u(11.)).text_color(rgb(color)).child(t).into_any_element();
        match state {
            Some(State::Running(done, total)) => Some(text(format!("{done}/{total}"), self.accent_text_color(cx))),
            Some(State::Queued) => Some(text("queued".into(), theme::faint())),
            Some(State::Failed(_)) => Some(text("failed".into(), theme::accent_text())),
            None if self.is_downloaded(i) => Some(gpui::svg().path("icons/downloaded.svg").flex_none().size(u(13.)).text_color(rgb(self.accent_text_color(cx))).into_any_element()),
            None => None,
        }
    }

    fn accent_color(&self, cx: &App) -> u32 {
        if self.store.read(cx).prefs().adaptive_accent
            && let Some((_, c)) = self.adaptive_tint
        {
            return c;
        }
        theme::accent()
    }

    fn accent_text_color(&self, cx: &App) -> u32 {
        if self.store.read(cx).prefs().adaptive_accent
            && let Some((_, c)) = self.adaptive_tint
        {
            return theme::accent_text_for(c, theme::is_light());
        }
        theme::accent_text()
    }

    fn toggle_chapter_selected(&mut self, r: usize, shift: bool, cx: &mut Context<Self>) {
        let Some(&i) = self.rows.get(r) else { return };
        let url = self.url_of(i);
        if shift && let Some(prev) = self.last_selected_row {
            let (lo, hi) = (prev.min(r), prev.max(r));
            for k in lo..=hi {
                if let Some(&idx) = self.rows.get(k) {
                    self.selected_urls.insert(self.url_of(idx));
                }
            }
        } else if !self.selected_urls.remove(&url) {
            self.selected_urls.insert(url);
        }
        self.last_selected_row = Some(r);
        cx.notify();
    }

    fn selected_indices(&self) -> Vec<usize> {
        (0..self.visible.len())
            .filter(|&i| self.selected_urls.contains(&self.url_of(i)))
            .collect()
    }

    fn clear_chapter_selection(&mut self, cx: &mut Context<Self>) {
        self.select_mode = false;
        self.selected_urls.clear();
        self.last_selected_row = None;
        cx.notify();
    }

    fn chapter_bulk_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.select_mode {
            return None;
        }
        let n = self.selected_urls.len();
        let accent = self.accent_color(cx);
        Some(
            div()
                .absolute()
                .bottom(u(14.))
                .left(u(14.))
                .right(u(14.))
                .occlude()
                .px(u(10.))
                .py(u(8.))
                .rounded(u(12.))
                .border_1()
                .border_color(rgb(theme::line()))
                .bg(rgb(theme::surface()))
                .shadow_lg()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(u(6.))
                .child(mono(div()).px(u(4.)).text_size(u(11.)).text_color(rgb(theme::text())).child(format!("{n}")))
                .child(crate::catalog::small_button("ch-sel-all", "All", false).on_click(cx.listener(|this, _, _, cx| {
                    for &i in &this.rows {
                        this.selected_urls.insert(this.url_of(i));
                    }
                    cx.notify();
                })))
                .when(n > 0, |d| {
                    d.child(crate::catalog::small_button("ch-sel-read", "Read", false).on_click(cx.listener(|this, _, _, cx| {
                        let urls: Vec<String> = this.selected_urls.iter().cloned().collect();
                        this.mark(&urls, true, cx);
                        this.clear_chapter_selection(cx);
                    })))
                    .child(crate::catalog::small_button("ch-sel-unread", "Unread", false).on_click(cx.listener(|this, _, _, cx| {
                        let urls: Vec<String> = this.selected_urls.iter().cloned().collect();
                        this.mark(&urls, false, cx);
                        this.clear_chapter_selection(cx);
                    })))
                    .child(crate::catalog::small_button("ch-sel-bm", "Bookmark", false).on_click(cx.listener(|this, _, _, cx| {
                        let urls: Vec<String> = this.selected_urls.iter().cloned().collect();
                        this.edit(cx, |s| {
                            for u in &urls {
                                s.toggle_bookmark(u);
                            }
                        });
                        this.clear_chapter_selection(cx);
                    })))
                    .when(self.source.installed && !self.local, |d| {
                        d.child(crate::catalog::small_button("ch-sel-dl", "Download", true).border_color(rgb(accent)).on_click(cx.listener(|this, _, _, cx| {
                            let rows = this.selected_indices();
                            this.download(rows, cx);
                            this.clear_chapter_selection(cx);
                        })))
                    })
                    .child(crate::catalog::small_button("ch-sel-del", if self.confirm_action == Some("ch-sel-del") { "Confirm?" } else { "Delete dl" }, self.confirm_action == Some("ch-sel-del")).on_click(cx.listener(|this, _, _, cx| {
                        if this.confirm_action != Some("ch-sel-del") {
                            this.confirm_action = Some("ch-sel-del");
                            cx.notify();
                            return;
                        }
                        this.confirm_action = None;
                        let jobs: Vec<_> = this.selected_indices().into_iter().filter(|&i| this.is_downloaded(i)).map(|i| this.job(i)).collect();
                        this.clear_chapter_selection(cx);
                        if jobs.is_empty() {
                            return;
                        }
                        cx.spawn(async move |this, cx| {
                            let (tx, rx) = futures::channel::oneshot::channel();
                            crate::store::spawn_bg("dl-delete", move || {
                                for job in jobs {
                                    crate::downloads::delete(&job.source, &job.title, &job.chapter);
                                }
                                let _ = tx.send(());
                            });
                            let _ = rx.await;
                            let _ = this.update(cx, |this, cx| {
                                crate::downloads::bump_disk_gen();
                                this.refresh_downloaded(cx);
                            });
                        }).detach();
                    })))
                })
                .child(crate::catalog::small_button("ch-sel-done", "Done", false).on_click(cx.listener(|this, _, _, cx| this.clear_chapter_selection(cx))))
                .into_any_element(),
        )
    }

    fn row_menu(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (i, at) = self.row_menu?;
        let read = self.read.get(i).copied().unwrap_or(false);
        let bookmarked = self.bookmarks.contains(&self.url_of(i));
        let older = self.visible.len().saturating_sub(i + 1);
        let item = |id: &'static str, label: String| {
            div().id(id).px(u(12.)).py(u(7.)).rounded(u(6.)).text_size(u(13.)).cursor_pointer().hover(|s| s.bg(rgb(theme::hover()))).child(label)
        };
        let menu = div()
            .id("chapter-actions")
            .occlude()
            .w(u(230.))
            .p(u(5.))
            .rounded(u(10.))
            .border_1()
            .border_color(rgb(theme::line()))
            .bg(rgb(theme::surface()))
            .shadow_lg()
            .child(item("mark", if read { "Mark as unread".into() } else { "Mark as read".into() }).on_click(cx.listener(move |this, _, _, cx| {
                let url = this.url_of(i);
                this.mark(&[url], !read, cx);
            })))
            .when(older > 0, |d| {
                d.child(item("mark-older", format!("Mark the {older} before it as read")).on_click(cx.listener(move |this, _, _, cx| {
                    let urls: Vec<String> = (i + 1..this.visible.len()).map(|j| this.url_of(j)).collect();
                    this.mark(&urls, true, cx);
                })))
            })
            .child(item("bookmark", if bookmarked { "Remove bookmark".into() } else { "Bookmark".into() }).on_click(cx.listener(move |this, _, _, cx| {
                let url = this.url_of(i);
                this.edit(cx, |s| s.toggle_bookmark(&url));
            })))
            .map(|d| {
                let url = self.url_of(i);
                if crate::downloads::get(cx).read(cx).states.contains_key(&url) {
                    d.child(item("cancel-download", "Cancel download".into()).on_click(cx.listener(move |this, _, _, cx| {
                        let url = this.url_of(i);
                        crate::downloads::get(cx).update(cx, |d, cx| d.cancel(&url, cx));
                        this.row_menu = None;
                    })))
                } else if self.is_downloaded(i) {
                    d.child(item("delete-download", "Delete download".into()).on_click(cx.listener(move |this, _, _, cx| {
                        let job = this.job(i);
                        this.row_menu = None;
                        cx.spawn(async move |this, cx| {
                            let (tx, rx) = futures::channel::oneshot::channel();
                            crate::store::spawn_bg("dl-delete", move || {
                                crate::downloads::delete(&job.source, &job.title, &job.chapter);
                                let _ = tx.send(());
                            });
                            let _ = rx.await;
                            let _ = this.update(cx, |this, cx| {
                                crate::downloads::bump_disk_gen();
                                this.refresh_downloaded(cx);
                            });
                        }).detach();
                    })))
                } else if self.source.installed {
                    d.child(item("download", "Download".into()).on_click(cx.listener(move |this, _, _, cx| this.download(vec![i], cx))))
                } else {
                    d
                }
            })
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.row_menu = None;
                cx.notify();
            }));
        Some(gpui::deferred(gpui::anchored().position(at).snap_to_window_with_margin(u(8.)).child(menu)).with_priority(2).into_any_element())
    }

    fn read(&mut self, index: usize, page: usize, cx: &mut Context<Self>) {
        let page = if page > 0 {
            page
        } else {
            let url = self.visible.get(index).and_then(|c| c["url"].as_str()).unwrap_or_default();
            let preserve = self.store.read(cx).prefs().preserve_position_on_read;
            self.store.read(cx).get(&self.source.id, self.url()).map_or(0, |s| s.resume_page_with(url, preserve))
        };
        cx.emit(MangaEvent::Read { chapters: self.visible.clone(), index, page });
    }

    fn url(&self) -> &str {
        self.manga["url"].as_str().unwrap_or_default()
    }

    fn text(&self, key: &str) -> Option<SharedString> {
        self.manga[key].as_str().filter(|s| !s.is_empty()).map(|s| s.to_string().into())
    }

    fn item(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        match self.items.get(ix).copied() {
            Some(Item::Hero) => self.hero(cx),
            Some(Item::Bar) => self.bar(cx),
            Some(Item::Header) => div()
                .w_full()
                .px(u(PAD))
                .pt(u(14.))
                .child(
                    mono(div())
                        .w_full()
                        .text_size(u(11.))
                        .text_color(rgb(theme::faint()))
                        .flex()
                        .py_2()
                        .px(u(4.))
                        .gap_3()
                        .border_b_1()
                        .border_color(rgb(theme::line()))
                        .child(div().flex_1().child("CHAPTER"))
                        .child(div().w(u(DATE_W)).child("DATE"))
                        .child(div().w(u(24.))),
                )
                .into_any_element(),
            Some(Item::Row(r)) => {
                let i = self.rows[r];
                let ch = &self.visible[i];
                let ch_url = self.url_of(i);
                let number = self.store.read(cx).prefs().chapter_numbers.then(|| crate::chapter_num::chapter_number(ch)).flatten();
                let name: SharedString = number.map(|n| format!("Ch. {n}"))
                    .unwrap_or_else(|| ch["name"].as_str().unwrap_or("Chapter").to_string()).into();
                let (rel_ts, date_fmt) = {
                    let p = self.store.read(cx).prefs();
                    (p.relative_timestamps, p.date_format.clone())
                };
                let date = ch["dateUpload"]
                    .as_i64()
                    .filter(|ms| *ms > 0)
                    .map(|ms| format_date(ms, rel_ts, &date_fmt))
                    .unwrap_or_default();
                let raw_group = ch["scanlator"].as_str().unwrap_or("");
                let base_group = match self.store.read(cx).prefs().scanlator_display.as_str() {
                    "compact" => String::new(),
                    "title" => raw_group.split_once("] ").map_or(raw_group, |(_, rest)| rest).to_string(),
                    _ => raw_group.to_string(),
                };
                let group = match ch["_sourceName"].as_str() {
                    Some(src) if !src.is_empty() && base_group.is_empty() => src.to_string(),
                    Some(src) if !src.is_empty() => format!("{src} · {base_group}"),
                    _ => base_group,
                };
                let read = self.read.get(i).copied().unwrap_or(false);
                let partial = self.partial.get(i).copied().flatten().filter(|p| !read && p.partial());
                let bookmarked = ch["url"].as_str().is_some_and(|u| self.bookmarks.contains(u));
                let is_current = self
                    .store
                    .read(cx)
                    .get(&self.source.id, self.url())
                    .and_then(|s| s.progress.as_ref())
                    .is_some_and(|p| p.chapter_url == ch_url);
                let can_dl = self.source.installed && !self.local && !self.is_downloaded(i) && !crate::downloads::get(cx).read(cx).states.contains_key(&ch_url);
                let open = self.row_menu.is_some_and(|(m, _)| m == i);
                let selecting = self.select_mode;
                let picked = selecting && self.selected_urls.contains(&ch_url);
                let accent = self.accent_color(cx);
                let accent_text = self.accent_text_color(cx);
                let selection = theme::mix(theme::panel_bg(), accent, 0.14);
                let quick_icon = |id: SharedString, icon: &'static str, tint: u32, tip: &'static str| {
                    div()
                        .id(id)
                        .size(u(24.))
                        .rounded(u(6.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(rgb(theme::hover())))
                        .child(gpui::svg().path(icon).size(u(13.)).text_color(rgb(tint)))
                        .tooltip(move |_, cx| cx.new(|_| crate::Tip(tip.into())).into())
                };
                div()
                    .w_full()
                    .px(u(PAD))
                    .child(
                        div()
                            .id(("chapter", i))
                            .relative()
                            .group("chapter-row")
                            .when(open, |d| d.bg(rgb(theme::surface())))
                            .when(picked, |d| d.bg(rgb(selection)))
                            .w_full()
                            .flex()
                            .items_center()
                            .py(u(9.))
                            .pl(u(if is_current { 10. } else { 4. }))
                            .pr(u(4.))
                            .border_b_1()
                            .border_color(rgb(theme::rule()))
                            .when(is_current, |d| d.child(div().absolute().left_0().top(u(6.)).bottom(u(6.)).w(px(3.)).rounded(u(2.)).bg(rgb(accent))))
                            .hover(|s| s.bg(rgb(if picked { selection } else { theme::surface() })))
                            .cursor_pointer()
                            .gap_3()
                            .when(selecting, |d| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .size(u(16.))
                                        .rounded(u(4.))
                                        .border_1()
                                        .border_color(rgb(if picked { accent } else { theme::line() }))
                                        .when(picked, |b| b.bg(rgb(accent)).child(crate::check(11., theme::on(accent))))
                                        .flex()
                                        .items_center()
                                        .justify_center(),
                                )
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(u(6.))
                                            .when(!read, |d| d.child(div().flex_none().size(u(6.)).rounded_full().bg(rgb(accent))))
                                            .when(bookmarked, |d| d.child(gpui::svg().path("icons/bookmark.svg").flex_none().size(u(12.)).text_color(rgb(accent))))
                                            .child(div().min_w_0().truncate().font_weight(FontWeight::MEDIUM).text_color(rgb(if read { theme::faint() } else { theme::text() })).child(name)),
                                    )
                                    .when(!group.is_empty(), |d| d.child(div().truncate().text_size(u(12.)).text_color(rgb(theme::faint())).child(group)))
                                    .when_some(partial, |d, p| {
                                        let pct = ((p.fraction() * 100.).round() as usize).clamp(1, 99);
                                        d.child(
                                            div()
                                                .mt(u(4.))
                                                .flex()
                                                .items_center()
                                                .gap(u(8.))
                                                .child(
                                                    div()
                                                        .w(u(84.))
                                                        .h(u(3.))
                                                        .rounded(u(2.))
                                                        .bg(rgb(theme::line()))
                                                        .child(div().h_full().rounded(u(2.)).w(relative(p.fraction())).bg(rgb(accent))),
                                                )
                                                .child(
                                                    mono(div())
                                                        .text_size(u(11.))
                                                        .text_color(rgb(theme::faint()))
                                                        .flex()
                                                        .items_center()
                                                        .gap(u(4.))
                                                        .child(format!("p.{}/{} ·", p.page + 1, p.pages))
                                                        .child(div().text_color(rgb(accent_text)).child(format!("{pct}%"))),
                                                ),
                                        )
                                    }),
                            )
                            .children(self.download_badge(i, cx))
                            .when(!selecting, |d| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .flex()
                                        .items_center()
                                        .gap(u(2.))
                                        .invisible()
                                        .when(open, |q| q.visible())
                                        .group_hover("chapter-row", |s| s.visible())
                                        .child(
                                            quick_icon(
                                                format!("q-read-{i}").into(),
                                                "icons/check.svg",
                                                if read { accent } else { theme::muted() },
                                                if read { "Mark as unread" } else { "Mark as read" },
                                            )
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                let url = this.url_of(i);
                                                this.mark(&[url], !read, cx);
                                            })),
                                        )
                                        .child(
                                            quick_icon(
                                                format!("q-bm-{i}").into(),
                                                "icons/bookmark.svg",
                                                if bookmarked { accent } else { theme::muted() },
                                                if bookmarked { "Remove bookmark" } else { "Bookmark" },
                                            )
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                let url = this.url_of(i);
                                                this.edit(cx, |s| s.toggle_bookmark(&url));
                                            })),
                                        )
                                        .when(can_dl, |q| {
                                            q.child(
                                                quick_icon(format!("q-dl-{i}").into(), "icons/download.svg", accent_text, "Download").on_click(
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.download(vec![i], cx);
                                                    }),
                                                ),
                                            )
                                        }),
                                )
                            })
                            .child(mono(div()).flex_none().w(u(DATE_W)).text_color(rgb(if read { theme::faint() } else { theme::muted() })).child(date))
                            .child(
                                div()
                                    .id(("more", i))
                                    .flex_none()
                                    .w(u(24.))
                                    .h(u(24.))
                                    .rounded(u(6.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_color(rgb(theme::muted()))
                                    .invisible()
                                    .when(open, |d| d.visible())
                                    .group_hover("chapter-row", |s| s.visible())
                                    .hover(|s| s.bg(rgb(theme::hover())).text_color(rgb(theme::text())))
                                    .child("⋯")
                                    .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.row_menu = if this.row_menu.is_some_and(|(m, _)| m == i) { None } else { Some((i, ev.position())) };
                                        cx.notify();
                                    })),
                            )
                            .on_mouse_down(gpui::MouseButton::Right, cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                                if !this.select_mode {
                                    this.row_menu = Some((i, ev.position));
                                    cx.notify();
                                }
                            }))
                            .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, _, cx| {
                                if this.select_mode || ev.modifiers().shift {
                                    this.select_mode = true;
                                    this.toggle_chapter_selected(r, ev.modifiers().shift, cx);
                                } else {
                                    this.read(i, 0, cx);
                                }
                            })),
                    )
                    .into_any_element()
            }
            Some(Item::Empty) => div()
                .px(u(PAD))
                .py_6()
                .text_color(rgb(theme::muted()))
                .child(if self.status.is_empty() { "No chapters match." } else { "" })
                .into_any_element(),
            None => div().into_any_element(),
        }
    }

    fn bar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let note = if self.visible.len() == self.chapters.len() {
            format!("{}", self.chapters.len())
        } else {
            format!("{} of {}", self.visible.len(), self.chapters.len())
        };
        let picker = (self.groups.len() > 1).then(|| self.scanlator_menu(&self.groups.clone(), cx));
        let download = (self.source.installed && !self.local && !self.visible.is_empty()).then(|| self.download_menu(cx));
        let oldest_first = self.store.read(cx).prefs().chapters_oldest_first;
        let sort_mode = self.store.read(cx).prefs().library_options.chapter_sort;
        let sort_lbl = match sort_mode {
            1 => "Number",
            2 => "Date",
            3 => "A–Z",
            _ => "Source",
        };
        let sort_key_btn = div()
            .id("sort-chapters-key")
            .h(u(crate::ui::BTN_H))
            .px(u(10.))
            .rounded(u(crate::ui::BTN_H / 2.))
            .border_1()
            .border_color(rgb(theme::line()))
            .bg(rgb(theme::surface()))
            .flex()
            .items_center()
            .text_size(u(12.))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(theme::hover())))
            .child(sort_lbl)
            .on_click(cx.listener(move |this, _, _, cx| {
                let next = (sort_mode + 1) % 4;
                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.library_options.chapter_sort = next));
                this.changed(cx);
                this.list.remeasure();
            }));
        let sort_dir_btn = div()
            .id("sort-chapters")
            .h(u(crate::ui::BTN_H))
            .px(u(10.))
            .rounded(u(crate::ui::BTN_H / 2.))
            .border_1()
            .border_color(rgb(theme::line()))
            .bg(rgb(theme::surface()))
            .flex()
            .items_center()
            .text_size(u(12.))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(theme::hover())))
            .child(if oldest_first { "Asc ↑" } else { "Desc ↓" })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.chapters_oldest_first = !oldest_first));
                this.changed(cx);
                this.list.remeasure();
            }));
        let sort = div().flex().items_center().gap(u(4.)).child(sort_key_btn).child(sort_dir_btn);
        let select_btn = (!self.visible.is_empty()).then(|| {
            crate::ui::action_button_compact(
                "ch-select-toggle",
                if self.select_mode { "Done" } else { "Select" },
                if self.select_mode { crate::ui::ButtonTone::AccentText } else { crate::ui::ButtonTone::Secondary },
            )
            .on_click(cx.listener(|this, _, _, cx| {
                    if this.select_mode {
                        this.clear_chapter_selection(cx);
                    } else {
                        this.select_mode = true;
                        cx.notify();
                    }
                }))
        });
        let accent = self.accent_color(cx);
        let accent_text = self.accent_text_color(cx);
        let prefs = self.store.read(cx).prefs();
        let numbers = prefs.chapter_numbers;
        let saved_default = self.ch_filter.label() == prefs.chapter_filter;
        let filter_chips = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(u(8.))
            .child(
                div().w_full().flex().flex_wrap().gap(u(6.)).children(ChapterFilter::ALL.map(|f| {
                    let on = self.ch_filter == f;
                    crate::ui::filter_chip_compact(SharedString::from(format!("chf-{}", f.label())), f.label(), on)
                        .when(on, |d| d.bg(rgb(theme::mix(theme::bg(), accent, 0.2))).border_color(rgb(accent)).text_color(rgb(accent_text)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.ch_filter = f;
                            this.changed(cx);
                        }))
                })),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(u(6.))
                    .children([(false, "Source title"), (true, "Ch. number")].map(|(value, label)| {
                        crate::ui::filter_chip_compact(label, label, value == numbers)
                            .px(u(8.))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.chapter_numbers = value));
                                this.changed(cx);
                            }))
                    }))
                    .child(div().flex_1())
                    .child(crate::ui::action_button_compact("ch-default", "Set default", if saved_default { crate::ui::ButtonTone::AccentText } else { crate::ui::ButtonTone::Secondary })
                        .px(u(8.))
                        .on_click(cx.listener(|this, _, _, cx| {
                            let label = this.ch_filter.label();
                            this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.chapter_filter = label.into()));
                            this.changed(cx);
                        })))
                    .child(crate::ui::action_button_compact("ch-reset", "Reset", crate::ui::ButtonTone::Secondary)
                        .px(u(8.))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.ch_filter = ChapterFilter::All;
                            this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.chapter_filter.clear()));
                            this.changed(cx);
                        }))),
            );
        div()
            .w_full()
            .px(u(PAD))
            .pt(u(16.))
            .border_t_1()
            .border_color(rgb(theme::rule()))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(u(10.))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(div().flex_1().min_w_0().child(heading("Chapters", note)))
                            .child(div().flex().items_center().gap(u(6.)).children(download).children(select_btn).child(sort)),
                    )
                    .child(div().w_full().flex().items_center().gap(u(8.)).child(div().flex_1().min_w_0().child(self.search.clone())).children(picker))
                    .child(filter_chips),
            )
            .into_any_element()
    }

    fn scanlator_menu(&mut self, groups: &[(String, usize)], cx: &mut Context<Self>) -> AnyElement {
        let inc_n = self.scan_include.len();
        let exc_n = self.hidden.len();
        let label = match (inc_n, exc_n) {
            (0, 0) => "All scanlators".to_string(),
            (i, 0) => format!("+ {i} included"),
            (0, e) => format!("− {e} excluded"),
            (i, e) => format!("+{i} / −{e}"),
        };
        let button = div()
            .id("scanlators")
            .h(u(crate::ui::CTRL_H))
            .max_w(u(280.))
            .px(u(14.))
            .rounded(u(crate::ui::CTRL_H / 2.))
            .border_1()
            .border_color(rgb(if inc_n > 0 || exc_n > 0 { self.accent_color(cx) } else { theme::line() }))
            .flex()
            .items_center()
            .gap(u(8.))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(theme::surface())))
            .child(div().min_w_0().truncate().text_size(u(13.)).child(label))
            .child(div().flex_none().text_size(u(10.)).text_color(rgb(theme::faint())).child("▼"))
            .on_click(cx.listener(|this, _, _, cx| {
                let just_closed = this.menu_closed.is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(300));
                this.menu = !this.menu && !just_closed;
                cx.notify();
            }));
        let fill_color = self.accent_color(cx);
        let fill_fg = theme::on(fill_color);
        let sq = self.scan_search.read(cx).text.trim().to_lowercase();
        let row = |id: SharedString, state: i8, name: String, count: Option<usize>| {
            div()
                .id(id)
                .px(u(14.))
                .py(u(8.))
                .flex()
                .items_center()
                .gap(u(10.))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(theme::hover())))
                .child(
                    div()
                        .flex_none()
                        .size(u(16.))
                        .rounded(u(4.))
                        .border_1()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(u(11.))
                        .font_weight(FontWeight::BOLD)
                        .when(state > 0, |d| d.bg(rgb(fill_color)).border_color(rgb(fill_color)).text_color(rgb(fill_fg)).child("+"))
                        .when(state < 0, |d| d.bg(rgb(theme::hover())).border_color(rgb(theme::accent())).text_color(rgb(theme::accent_text())).child("−"))
                        .when(state == 0, |d| d.border_color(rgb(theme::line()))),
                )
                .child(div().flex_1().min_w_0().truncate().text_size(u(13.)).child(name))
                .children(count.map(|n| mono(div()).text_color(rgb(theme::faint())).child(n.to_string())))
        };
        let mut items = vec![
            div()
                .px(u(12.))
                .py(u(6.))
                .flex()
                .items_center()
                .justify_between()
                .gap(u(8.))
                .border_b_1()
                .border_color(rgb(theme::rule()))
                .child(div().text_size(u(11.)).text_color(rgb(theme::muted())).child("Click: + Include  →  − Exclude  →  Off"))
                .child(
                    div()
                        .id("sc-clear")
                        .px(u(6.))
                        .py(u(2.))
                        .rounded(u(5.))
                        .text_size(u(11.))
                        .text_color(rgb(theme::accent_text()))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(theme::hover())))
                        .child("Clear")
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_scanlator(None, cx))),
                )
                .into_any_element(),
        ];
        if groups.len() > 5 {
            items.push(div().px(u(10.)).py(u(6.)).child(self.scan_search.clone()).into_any_element());
        }
        for (i, (g, n)) in groups.iter().enumerate() {
            if !sq.is_empty() && !g.to_lowercase().contains(&sq) {
                continue;
            }
            let name = g.clone();
            let state = if self.scan_include.contains(g) {
                1
            } else if self.hidden.contains(g) {
                -1
            } else {
                0
            };
            items.push(
                row(format!("sc-{i}").into(), state, g.clone(), Some(*n))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_scanlator(Some(name.clone()), cx)))
                    .into_any_element(),
            );
        }
        let panel = div()
            .id("scanlator-list")
            .track_scroll(&self.scan_scroll)
            .w(u(280.))
            .max_h(u(360.))
            .overflow_y_scroll()
            .py(u(6.))
            .rounded(u(10.))
            .border_1()
            .border_color(rgb(theme::line()))
            .bg(rgb(theme::surface()))
            .shadow_lg()
            .occlude()
            .children(items)
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.menu = false;
                this.menu_closed = Some(std::time::Instant::now());
                cx.notify();
            }));
        div().flex_none().relative().child(button).when(self.menu, |d| d.child(below_button(div().child(panel).child(scrollbar("manga-scans", self.scan_scroll.clone())), 0))).into_any_element()
    }

    fn blurred_cover(&mut self, cover: Arc<gpui::RenderImage>, cx: &mut Context<Self>) -> Option<Arc<gpui::RenderImage>> {
        if !self.backdrop.as_ref().is_some_and(|(from, _)| Arc::ptr_eq(from, &cover)) {
            let blurred = crate::images::blurred(&cover)?;
            if let Some((_, old)) = self.backdrop.replace((cover, blurred)) {
                // Deferred so this window frees it too.
                cx.defer(|cx| crate::drop_images(cx, None, vec![old]));
            }
        }
        self.backdrop.as_ref().map(|(_, blurred)| blurred.clone())
    }

    fn open_cover(&mut self, thumb: Arc<gpui::RenderImage>, cx: &mut Context<Self>) {
        self.zoom_gen = self.zoom_gen.wrapping_add(1);
        let zgen = self.zoom_gen;
        let url = self.manga["thumbnailUrl"].as_str().map(str::to_string);
        let source = self.source.installed.then(|| self.source.clone());
        cx.spawn(async move |this, cx| {
            let picture = match url {
                Some(url) => crate::covers::load_full(source.as_ref(), cx, &url).await,
                None => None,
            };
            let _ = this.update(cx, |this, cx| {
                let large = picture.and_then(|p| p.first().cloned());
                let full = large.is_some();
                if this.zoom_gen != zgen {
                    if let Some(img) = large {
                        crate::drop_images(cx, None, vec![img]);
                    }
                    return;
                }
                if let Some(prev) = this.zoom.replace(Zoom { image: large.unwrap_or(thumb), full, closing: false })
                    && prev.full
                {
                    crate::drop_images(cx, None, vec![prev.image]);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn close_cover(&mut self, cx: &mut Context<Self>) {
        let Some(zoom) = self.zoom.as_mut().filter(|z| !z.closing) else { return };
        zoom.closing = true;
        self.zoom_gen = self.zoom_gen.wrapping_add(1);
        let zgen = self.zoom_gen;
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(ZOOM_OUT).await;
            let _ = this.update(cx, |this, cx| {
                if this.zoom_gen != zgen {
                    return;
                }
                if let Some(zoom) = this.zoom.take() {
                    if zoom.full {
                        crate::drop_images(cx, None, vec![zoom.image]);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The large cover, growing out of the small one.
    fn cover_overlay(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let zoom = self.zoom.as_ref()?;
        let view = crate::titlebar::viewport(window);
        let (vw, vh) = (f32::from(view.width), f32::from(view.height));
        let size = zoom.image.size(0);
        let aspect = u32::from(size.width) as f32 / u32::from(size.height).max(1) as f32;
        let h = (vh * 0.86).min(vw * 0.9 / aspect);
        let w = h * aspect;
        let (image, closing, thumb) = (zoom.image.clone(), zoom.closing, self.thumb_at.clone());
        let (name, time) = if closing { ("cover-out", ZOOM_OUT) } else { ("cover-in", ZOOM_IN) };
        let overlay = div()
            .id("cover-zoom")
            .relative()
            .w(view.width)
            .h(view.height)
            .occlude()
            .cursor_pointer()
            .on_click(cx.listener(|this, _, _, cx| this.close_cover(cx)))
            .with_animation(name, Animation::new(time), move |d, t| {
                // 0 is the small cover and 1 is fully open.
                let open = if closing { 1. - gpui::ease_in_out(t) } else { gpui::ease_in_out(t) };
                let from = thumb.get();
                let lerp = |a: f32, b: f32, p: f32| a + (b - a) * p;
                let cw = lerp(f32::from(from.size.width), w, open);
                let ch = lerp(f32::from(from.size.height), h, open);
                let x = lerp(f32::from(from.center().x), vw / 2., open) - cw / 2.;
                let y = lerp(f32::from(from.center().y), vh / 2., open) - ch / 2.;
                d.bg(gpui::rgba((open * 225.) as u32)).child(
                    div()
                        .absolute()
                        .left(px(x))
                        .top(px(y))
                        .w(px(cw))
                        .h(px(ch))
                        .child(img(image.clone()).size_full().rounded(px(lerp(4., 10., open))).object_fit(ObjectFit::Cover)),
                )
            });
        Some(gpui::deferred(gpui::anchored().position(point(px(0.), px(0.))).child(overlay)).with_priority(4).into_any_element())
    }

    fn hero(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let ov = self.store.read(cx).override_for(&self.source.id, self.url()).cloned().unwrap_or_default();
        let custom_cover = (!ov.cover_path.trim().is_empty())
            .then(|| std::path::PathBuf::from(ov.cover_path.trim()))
            .filter(|p| p.is_file());
        let cover = if let Some(path) = custom_cover {
            let key = format!("ovcover:{}:{}", path.display(), self.cover_rev);
            self.covers.get(&self.cache, Some(Fetch::File(path)), Some(&key), |m: &mut MangaView| &mut m.covers, cx)
        } else {
            let url = self.manga["thumbnailUrl"].as_str().filter(|s| !s.is_empty()).map(str::to_string);
            let fetch = self.source.installed.then(|| Fetch::Cover(self.source.clone()));
            self.covers.get_or_borrow(&self.cache, fetch, url.as_deref(), self.folder.as_ref(), |m: &mut MangaView| &mut m.covers, cx)
        };
        if let Some(c) = &cover {
            self.last_cover = Some(c.clone());
        }
        let cover = cover.or_else(|| self.last_cover.clone());
        let (has_saved, in_library, tracked, resume) = {
            let store = self.store.read(cx);
            match store.get(&self.source.id, self.url()) {
                Some(s) => {
                    let resume = s.progress.as_ref().and_then(|p| {
                        Some((self.visible.iter().position(|c| c["url"] == p.chapter_url.as_str())?, p.page, p.chapter_name.clone()))
                    });
                    (true, s.in_library, !s.tracks.is_empty(), resume)
                }
                None => (false, false, false, None),
            }
        };
        let installed = self.source.installed || self.local;
        let status = match ov.status.or_else(|| self.manga["status"].as_i64()) {
            Some(1) => "ongoing",
            Some(2) => "completed",
            Some(3) => "licensed",
            Some(4) => "publishing finished",
            Some(5) => "cancelled",
            Some(6) => "on hiatus",
            _ => "",
        };
        let updating = self.updating;
        let kicker = [self.source.name.as_str(), status, &self.status].iter().filter(|s| !s.is_empty()).map(|s| s.to_uppercase()).collect::<Vec<_>>().join(" · ");
        let people: SharedString = {
            let a = if !ov.author.is_empty() { Some(ov.author.clone()) } else { self.text("author").map(|s| s.to_string()) };
            let r = if !ov.artist.is_empty() { Some(ov.artist.clone()) } else { self.text("artist").map(|s| s.to_string()) };
            [a, r]
                .into_iter()
                .flatten()
                .fold(Vec::<String>::new(), |mut v, s| {
                    if !s.is_empty() && !v.contains(&s) {
                        v.push(s)
                    }
                    v
                })
                .join(", ")
                .into()
        };
        let desc_override_blocks = (!ov.description.trim().is_empty()).then(|| crate::rich::parse(&ov.description));
        let genre_str = if !ov.genre.is_empty() { Some(ov.genre.clone().into()) } else { self.text("genre") };
        let tags: Vec<SharedString> = genre_str
            .map(|g| g.split(',').map(|t| t.trim().to_string().into()).filter(|t: &SharedString| !t.is_empty()).collect())
            .unwrap_or_default();
        let shown = if self.tags_open { tags.len() } else { tags.len().min(TAGS_SHOWN) };
        let more = tags.len() - shown;
        let tags_open = self.tags_open;
        let title: SharedString = if !ov.title.is_empty() { ov.title.clone().into() } else { self.text("title").unwrap_or_default() };
        let notes_text = ov.notes.clone();
        let has_chapters = !self.visible.is_empty();
        let backdrop = cover.clone().filter(|_| !self.store.read(cx).prefs().hide_cover_hero).and_then(|c| self.blurred_cover(c, cx));
        if self.store.read(cx).prefs().adaptive_accent
            && let Some(c) = cover.as_ref()
            && !self.adaptive_tint.as_ref().is_some_and(|(from, _)| Arc::ptr_eq(from, c))
            && let Some(extracted) = crate::theme::cover_accent(c, theme::is_light())
        {
            self.adaptive_tint = Some((c.clone(), extracted));
            cx.notify();
        }
        let accent = self.accent_color(cx);
        let accent_text = self.accent_text_color(cx);
        let adaptive = self.store.read(cx).prefs().adaptive_accent && self.adaptive_tint.is_some();
        let outline = if adaptive { theme::mix(theme::line(), accent, 0.52) } else { theme::line() };
        let copy_title_val = title.to_string();
        let copied = self.copied_title;

        div()
            .relative()
            .w_full()
            .flex()
            .flex_col()
            .gap(u(14.))
            .px(u(PAD))
            .pt(u(22.))
            .pb(u(28.))
            // The cover, fading into the panel.
            .children(backdrop.map(|image| {
                let fade = gpui::linear_gradient(
                    180.,
                    gpui::linear_color_stop(theme::with_alpha(theme::panel_bg(), 0xD6), 0.),
                    gpui::linear_color_stop(rgb(theme::panel_bg()), 1.),
                );
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .w_full()
                    .h(u(420.))
                    .overflow_hidden()
                    .child(img(image).size_full().object_fit(ObjectFit::Cover))
                    .child(div().absolute().top_0().left_0().size_full().bg(fade))
                    .when(adaptive, |d| d.child(div().absolute().inset_0().bg(gpui::linear_gradient(
                        165.,
                        gpui::linear_color_stop(theme::with_alpha(accent, 0x34), 0.),
                        gpui::linear_color_stop(theme::with_alpha(accent, 0), 0.85),
                    ))))
            }))
            .when(updating, |d| {
                let bar = div().absolute().top_0().h_full().w(relative(0.3)).bg(rgb(accent)).with_animation(
                    "update-sweep",
                    Animation::new(std::time::Duration::from_millis(1100)).repeat(),
                    |d, t| d.left(relative(t * 1.3 - 0.3)),
                );
                d.child(div().absolute().top_0().left_0().w_full().h(u(2.)).overflow_hidden().child(bar))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(mono(div()).flex_1().min_w_0().truncate().text_size(u(11.)).text_color(rgb(accent_text)).child(kicker))
                    .child(
                        crate::catalog::small_button("copy-title", if copied { "✓ Copied" } else { "⧉ Copy" }, copied)
                            .h(u(28.))
                            .px(u(10.))
                            .rounded(u(14.))
                            .text_size(u(11.5))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.write_clipboard(gpui::ClipboardKind::Standard, gpui::ClipboardItem::new_string(copy_title_val.clone()));
                                this.copied_title = true;
                                cx.notify();
                                cx.spawn(async move |this, cx| {
                                    cx.background_executor().timer(std::time::Duration::from_secs(2)).await;
                                    let _ = this.update(cx, |this, cx| {
                                        if this.copied_title {
                                            this.copied_title = false;
                                            cx.notify();
                                        }
                                    });
                                })
                                .detach();
                            })),
                    )
                    .when(self.source.installed && !self.local, |d| {
                        let icon = gpui::svg().path("icons/refresh.svg").size(u(15.)).text_color(rgb(theme::muted())).group_hover("refresh", |s| s.text_color(rgb(theme::text())));
                        let icon = if updating {
                            icon.with_animation("refresh-spin", Animation::new(std::time::Duration::from_millis(900)).repeat(), |s, t| {
                                s.with_transformation(gpui::Transformation::rotate(gpui::radians(std::f32::consts::TAU * t)))
                            })
                            .into_any_element()
                        } else {
                            icon.into_any_element()
                        };
                        d.child(
                            div()
                                .id("refresh")
                                .group("refresh")
                                .flex_none()
                                .size(u(30.))
                                .rounded(u(15.))
                                .border_1()
                                .border_color(rgb(theme::line()))
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(!updating, |d| d.cursor_pointer().hover(|s| s.bg(rgb(theme::surface()))))
                                .child(icon)
                                .tooltip(move |_, cx| cx.new(|_| crate::Tip(if updating { "Refreshing…" } else { "Refresh" }.into())).into())
                                .on_click(cx.listener(|this, _, _, cx| this.update(cx))),
                        )
                    })
                    .child(
                        div()
                            .id("close")
                            .flex_none()
                            .size(u(30.))
                            .rounded(u(15.))
                            .border_1()
                            .border_color(rgb(theme::line()))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(rgb(theme::muted()))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(theme::surface())).text_color(rgb(theme::text())))
                            .child("✕")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(MangaEvent::Back))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap(u(16.))
                    .child(
                        div()
                            .id("cover")
                            .relative()
                            .flex_none()
                            .w(u(120.))
                            .h(u(180.))
                            .rounded(u(4.))
                            .overflow_hidden()
                            .bg(rgb(theme::surface()))
                            .border_1()
                            .border_color(rgb(theme::line()))
                            .map(|d| match cover {
                                Some(image) => {
                                    let (big, at) = (image.clone(), self.thumb_at.clone());
                                    d.cursor_pointer()
                                        .child(canvas(move |bounds, _, _| at.set(bounds), |_, _, _, _| {}).absolute().size_full())
                                        .on_click(cx.listener(move |this, _, _, cx| this.open_cover(big.clone(), cx)))
                                        .child(img(image).size_full().object_fit(ObjectFit::Cover))
                                }
                                None => {
                                    let fallback: String = title.chars().take(2).collect::<String>().to_uppercase();
                                    d.flex().items_center().justify_center().font_family(crate::fonts::display()).font_weight(FontWeight::BOLD).text_size(u(32.)).text_color(rgb(theme::faint())).child(fallback)
                                }
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(u(8.))
                            .child(
                                div()
                                    .font_family(crate::fonts::display())
                                    .font_weight(FontWeight::EXTRA_BOLD)
                                    .text_size(u(28.))
                                    .line_height(relative(1.))
                                    .line_clamp(4)
                                    .text_ellipsis()
                                    .child(title.to_uppercase()),
                            )
                            .when(!people.is_empty(), |d| {
                                let first_author = self.text("author").or_else(|| self.text("artist")).map(|s| s.to_string()).unwrap_or_default();
                                d.child(
                                    div()
                                        .id("series-author")
                                        .text_size(u(13.))
                                        .text_color(rgb(theme::muted()))
                                        .cursor_pointer()
                                        .hover(|s| s.text_color(rgb(accent_text)))
                                        .child(people)
                                        .on_click(cx.listener(move |_, _, _, cx| {
                                            if !first_author.is_empty() {
                                                cx.emit(MangaEvent::SearchQuery(first_author.clone()));
                                            }
                                        })),
                                )
                            })
                            .when(!tags.is_empty(), |d| {
                                let toggle = (more > 0 || tags_open).then(|| {
                                    let label = if tags_open { "Show less".to_string() } else { format!("+{more} more") };
                                    div()
                                        .id("tags-toggle")
                                        .px(u(9.))
                                        .py(u(2.))
                                        .rounded(u(11.))
                                        .border_1()
                                        .border_color(rgb(outline))
                                        .text_size(u(12.))
                                        .text_color(rgb(theme::muted()))
                                        .cursor_pointer()
                                        .hover(|s| s.bg(rgb(theme::hover())))
                                        .child(label)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.tags_open = !this.tags_open;
                                            cx.notify();
                                        }))
                                });
                                d.child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .gap(u(6.))
                                        .mt_1()
                                        .children(tags.into_iter().take(shown).enumerate().map(|(ti, t)| {
                                            let q = t.to_string();
                                            div()
                                                .id(("tag", ti))
                                                .px(u(9.))
                                                .py(u(2.))
                                                .rounded(u(11.))
                                                .border_1()
                                                .border_color(rgb(outline))
                                                .text_size(u(12.))
                                                .text_color(rgb(if adaptive { accent_text } else { theme::body() }))
                                                .cursor_pointer()
                                                .hover(|s| s.bg(rgb(theme::hover())).text_color(rgb(theme::text())))
                                                .child(t)
                                                .on_click(cx.listener(move |_, _, _, cx| {
                                                    cx.emit(MangaEvent::SearchQuery(q.clone()));
                                                }))
                                        }))
                                        .children(toggle),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(u(8.))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(u(6.))
                            .when(!installed, |d| d.child(pill("migrate", "Migrate to another source", true).bg(rgb(accent)).text_color(rgb(theme::on(accent))).on_click(cx.listener(|_, _, _, cx| cx.emit(MangaEvent::Migrate)))))
                            .when(installed, |d| d.map(|d| match resume {
                                Some((index, page, name)) => {
                                    let short = short_chapter_label(&name);
                                    d.child(
                                        div().id("continue").flex().items_center().justify_center().min_w(u(120.))
                                            .max_w(u(if in_library { 200. } else { 260. })).h(u(34.)).px(u(14.)).rounded_full()
                                            .cursor_pointer().text_size(u(12.5)).font_weight(FontWeight::SEMIBOLD)
                                            .bg(rgb(accent)).text_color(rgb(theme::on(accent)))
                                            .hover(move |d| d.bg(rgb(accent_text)))
                                            .child(div().min_w_0().truncate().child(format!("Continue · {short}")))
                                            .tooltip(move |_, cx| cx.new(|_| crate::Tip(name.clone().into())).into())
                                            .on_click(cx.listener(move |this, _, _, cx| this.read(index, page, cx))),
                                    )
                                },
                                None if has_chapters => d.child(pill("first", "Start reading", true).h(u(34.)).px(u(12.)).text_size(u(12.5)).bg(rgb(accent)).text_color(rgb(theme::on(accent))).on_click(cx.listener(|this, _, _, cx| {
                                    let last = this.visible.len() - 1;
                                    this.read(last, 0, cx)
                                }))),
                                None => d,
                            }))
                            .child(
                                pill("library", if in_library { "In library" } else { "+ Library" }, false)
                                    .h(u(34.))
                                    .px(u(12.))
                                    .text_size(u(12.5))
                                    .border_color(rgb(outline)).text_color(rgb(accent_text))
                                    .when(in_library, |d| d.gap_1().child(crate::check(14., accent_text)).flex_row_reverse())
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_library(cx))),
                            )
                            .when_some(self.interval, |d, n| d.child(div().text_size(u(12.)).text_color(rgb(accent_text))
                                .child(format!("≈ {n} {}", if n == 1 { "day" } else { "days" }))))
                            .when(in_library, |d| d.child(self.categories_button(cx))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(u(5.))
                            .when(installed && has_chapters, |d| d.child(crate::catalog::small_button("newest", "Latest", false).h(u(26.)).px(u(9.)).text_size(u(11.5)).on_click(cx.listener(|this, _, _, cx| this.read(0, 0, cx)))))
                            .when(in_library, |d| {
                                d.child(
                                    crate::catalog::small_button("tracking", if tracked { "✓ Tracked" } else { "Track" }, tracked)
                                        .h(u(26.)).px(u(9.)).text_size(u(11.5))
                                        .on_click(cx.listener(|this, _, _, cx| this.open_tracking(cx))),
                                )
                            })
                            .when(installed && has_saved, |d| d.child(crate::catalog::small_button("migrate", "Migrate", false).h(u(26.)).px(u(9.)).text_size(u(11.5)).on_click(cx.listener(|_, _, _, cx| cx.emit(MangaEvent::Migrate)))))
                            .when(in_library, |d| d.child(crate::catalog::small_button("merge-btn", "Merge", false).h(u(26.)).px(u(9.)).text_size(u(11.5)).on_click(cx.listener(|this, _, _, cx| {
                                this.merge_open = true;
                                this.merge_confirm = None;
                                this.merge_search.update(cx, |i, cx| i.clear(cx));
                                cx.notify();
                            }))))
                            .child(crate::catalog::small_button("edit-ov", "Edit", false).h(u(26.)).px(u(9.)).text_size(u(11.5)).on_click(cx.listener(|this, _, _, cx| this.open_edit_override(cx))))
                            .child(crate::catalog::small_button("share-link", if self.copied_share { "✓ Copied link" } else { "Share" }, self.copied_share).h(u(26.)).px(u(9.)).text_size(u(11.5)).on_click(cx.listener(|this, _, _, cx| this.share_link(cx))))
                            .when(self.source.installed && !self.local && self.source.id != crate::local::SOURCE_ID, |d| {
                                let sid = self.source.id.clone();
                                d.child(crate::catalog::small_button("src-settings", "Source settings", false).h(u(26.)).px(u(9.)).text_size(u(11.5)).on_click(cx.listener(move |_, _, _, cx| cx.emit(MangaEvent::SourceSettings(sid.clone())))))
                            })
                            .child(crate::catalog::small_button("recs-btn", "Similar", self.recs_open).h(u(26.)).px(u(9.)).text_size(u(11.5)).on_click(cx.listener(|this, _, _, cx| this.toggle_recs(cx))))
                            .when(self.failed && !self.source.base_url.is_empty(), |d| {
                                d.child(crate::catalog::small_button("open-site", "Open site", false).h(u(26.)).px(u(9.)).text_size(u(11.5)).on_click(cx.listener(|this, _, _, cx| this.open_site(cx))))
                            })
                            .when(self.source.installed && !self.local && self.source.id != crate::local::SOURCE_ID, |d| {
                                d.child(crate::catalog::small_button("browser", "Browser", false).h(u(26.)).px(u(9.)).text_size(u(11.5)).on_click(cx.listener(|this, _, _, cx| this.open_in_browser(cx))))
                            })
                            .when(self.local || self.source.id == crate::local::SOURCE_ID || !self.downloaded.is_empty(), |d| {
                                let (src, ttl, is_local_dir, local_path) = (self.source.clone(), self.title(), self.source.id == crate::local::SOURCE_ID, self.url().to_string());
                                d.child(crate::catalog::small_button("open-dir", "Folder", false).h(u(26.)).px(u(9.)).text_size(u(11.5)).on_click(move |_, _, _| {
                                    let target = if is_local_dir {
                                        let p = std::path::PathBuf::from(&local_path);
                                        if p.is_dir() { Some(p) } else { p.parent().map(|d| d.to_path_buf()) }
                                    } else {
                                        crate::downloads::series_dir(&src, &ttl)
                                    };
                                    if let Some(dir) = target {
                                        crate::open_folder(&dir);
                                    }
                                }))
                            })
                            .children(
                                self.store
                                    .read(cx)
                                    .merged_sources_for(&self.source.id, self.url())
                                    .into_iter()
                                    .enumerate()
                                    .map(|(mi, m)| {
                                        let (ps, pu) = (self.source.id.clone(), self.url().to_string());
                                        let (ss, su) = (m.source.clone(), m.url.clone());
                                        crate::catalog::small_button(
                                            SharedString::from(format!("unmerge-{mi}")),
                                            format!("+ {} ×", m.source_name),
                                            false,
                                        )
                                        .h(u(26.))
                                        .px(u(9.))
                                        .text_size(u(11.5))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.store.update(cx, |s, cx| {
                                                s.unmerge_source(&ps, &pu, &ss, &su, cx);
                                            });
                                            this.changed(cx);
                                        }))
                                    }),
                            ),
                    ),
            )
            .when(!notes_text.is_empty(), |d| {
                d.child(
                    div()
                        .w_full()
                        .p(u(10.))
                        .rounded(u(8.))
                        .bg(rgb(theme::surface()))
                        .border_1()
                        .border_color(rgb(theme::line()))
                        .flex()
                        .flex_col()
                        .gap(u(4.))
                        .child(mono(div()).text_size(u(10.5)).text_color(rgb(theme::faint())).child("NOTES"))
                        .child(div().text_size(u(13.)).text_color(rgb(theme::body())).child(notes_text)),
                )
            })
            .when(self.recs_open, |d| {
                let body: AnyElement = if self.recs_loading {
                    div().text_size(u(12.5)).text_color(rgb(theme::muted())).child("Fetching similar series from AniList…").into_any_element()
                } else {
                    match &self.recs {
                        Some(Ok(list)) if !list.is_empty() => div()
                            .flex()
                            .flex_wrap()
                            .gap(u(6.))
                            .children(list.iter().take(10).enumerate().map(|(ri, r)| {
                                let q = r.title.clone();
                                let lbl = match r.score {
                                    Some(sc) => format!("{} ({sc}%)", r.title),
                                    None => r.title.clone(),
                                };
                                crate::catalog::chip(("rec", ri), lbl, false).on_click(cx.listener(move |_, _, _, cx| {
                                    cx.emit(MangaEvent::SearchQuery(q.clone()));
                                }))
                            }))
                            .into_any_element(),
                        Some(Ok(_)) => div().text_size(u(12.5)).text_color(rgb(theme::faint())).child("No recommendations found on AniList.").into_any_element(),
                        Some(Err(e)) => div().text_size(u(12.5)).text_color(rgb(theme::accent_text())).child(e.clone()).into_any_element(),
                        None => div().into_any_element(),
                    }
                };
                d.child(
                    div()
                        .w_full()
                        .p(u(12.))
                        .rounded(u(8.))
                        .bg(rgb(theme::surface()))
                        .border_1()
                        .border_color(rgb(theme::line()))
                        .flex()
                        .flex_col()
                        .gap(u(8.))
                        .child(mono(div()).text_size(u(10.5)).text_color(rgb(theme::faint())).child("SIMILAR SERIES · ANILIST"))
                        .child(body),
                )
            })
            .child(self.tracker_links(cx))
            .when(desc_override_blocks.as_ref().is_some_and(|b| !b.is_empty()) || !self.desc_blocks.is_empty(), |d| {
                let effective_blocks = desc_override_blocks.as_deref().unwrap_or(&self.desc_blocks);
                let raw_desc = if !ov.description.trim().is_empty() {
                    Some(ov.description.as_str())
                } else {
                    self.manga["description"].as_str()
                };
                // Judged by length, since the real height isn't known until it's drawn
                let long = raw_desc.is_some_and(|t| t.chars().count() > DESC_FOLD_CHARS || t.lines().count() > 4);
                let (open, moves, full) = (self.desc_open, self.desc_moves, self.desc_full.get());
                let text = div()
                    .relative()
                    .flex_none()
                    .w_full()
                    .text_size(u(14.))
                    .line_height(relative(1.55))
                    .text_color(rgb(theme::body()))
                    .child(crate::rich::render_blocks(effective_blocks))
                    .child(measure(self.desc_full.clone()));
                if !long {
                    return d.child(text);
                }
                let fold = DESC_FOLD_H.min(if full > 0. { full } else { DESC_FOLD_H });
                let fade = || {
                    div().absolute().bottom_0().left_0().right_0().h(u(48.)).bg(gpui::linear_gradient(
                        180.,
                        gpui::linear_color_stop(theme::with_alpha(theme::panel_bg(), 0), 0.),
                        gpui::linear_color_stop(rgb(theme::panel_bg()), 1.),
                    ))
                };
                let ease = || Animation::new(std::time::Duration::from_millis(260)).with_easing(gpui::ease_out_quint());
                // Moves only once the full height is known, which it is by the first click
                let moving = moves > 0 && full > fold;
                let (from, to) = if open { (fold, full) } else { (full, fold) };
                let body = div().relative().w_full().overflow_hidden().child(text);
                let body = match (moving, open) {
                    (true, _) => body
                        .child(fade().with_animation(("desc-fade", moves), ease(), move |d, t| d.opacity(if open { 1. - t } else { t })))
                        .with_animation(("desc-fold", moves), ease(), move |d, t| d.h(u(from + (to - from) * t)))
                        .into_any_element(),
                    (false, true) => body.into_any_element(),
                    (false, false) => body.h(u(fold)).child(fade()).into_any_element(),
                };
                let arrow = gpui::svg().path("icons/chevron.svg").flex_none().size(u(14.)).text_color(rgb(theme::faint()));
                let arrow = if moving {
                    arrow
                        .with_animation(("desc-arrow", moves), ease(), move |s, t| {
                            let turn = if open { t } else { 1. - t };
                            s.with_transformation(gpui::Transformation::rotate(gpui::radians(std::f32::consts::PI * turn)))
                        })
                        .into_any_element()
                } else if open {
                    arrow.with_transformation(gpui::Transformation::rotate(gpui::radians(std::f32::consts::PI))).into_any_element()
                } else {
                    arrow.into_any_element()
                };
                let toggle = div()
                    .id("desc-more")
                    .pt(u(4.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .cursor_pointer()
                    .text_color(rgb(theme::muted()))
                    .hover(|s| s.text_color(rgb(theme::text())))
                    .child(div().text_size(u(12.)).child(if open { "Show less" } else { "Show more" }))
                    .child(arrow)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.desc_open = !this.desc_open;
                        this.desc_moves += 1;
                        cx.notify();
                    }));
                d.child(div().flex().flex_col().items_center().child(div().w_full().child(body)).child(toggle))
            })
            .into_any_element()
    }
}

#[derive(Clone, Copy)]
enum DownloadSet {
    Next(usize),
    Unread,
    Bookmarked,
    All,
}

impl DownloadSet {
    // Source order is newest first. Apply the limit after excluding queued and saved chapters.
    fn select(self, len: usize, available: impl Fn(usize) -> Option<(bool, bool)>) -> Vec<usize> {
        let limit = if let Self::Next(n) = self { n } else { usize::MAX };
        (0..len).rev().filter(|&i| available(i).is_some_and(|(read, bookmarked)| match self {
            Self::Next(_) | Self::Unread => !read,
            Self::Bookmarked => bookmarked,
            Self::All => true,
        })).take(limit).collect()
    }
}

/// Hangs a menu under a 40px header button, lined up with its right edge and kept inside the window
fn below_button(menu: impl IntoElement, priority: usize) -> impl IntoElement {
    let menu = gpui::anchored().anchor(gpui::Anchor::TopRight).snap_to_window_with_margin(u(8.)).child(menu);
    div().absolute().top(u(46.)).right_0().child(gpui::deferred(menu).with_priority(priority))
}

const FILL: std::time::Duration = std::time::Duration::from_millis(550);

/// One icon's colour on its way up or back down
#[derive(Clone, Copy)]
struct Fill {
    over: bool,
    /// Counts hover changes, so each one starts its own animation
    moves: usize,
    from: f32,
    since: std::time::Instant,
}

impl Fill {
    fn target(self) -> f32 {
        if self.over { 1. } else { 0. }
    }

    /// Where the fill is, so turning back midway carries on from there
    fn now(self) -> f32 {
        let t = (self.since.elapsed().as_secs_f32() / FILL.as_secs_f32()).min(1.);
        self.from + (self.target() - self.from) * gpui::ease_in_out(t)
    }
}

/// The colour logo seeping in from all four edges, `fill` of the way to the middle, with a faint wet edge ahead
fn ink(logo: &'static str, fill: f32) -> impl IntoElement {
    const SIZE: f32 = 28.;
    let frame = |depth: f32, strength: f32| {
        let side = SIZE - 2. * depth;
        [(0., 0., SIZE, depth), (0., SIZE - depth, SIZE, depth), (0., depth, depth, side), (SIZE - depth, depth, depth, side)].map(|(x, y, w, h)| {
            // Each strip is a window onto the whole logo, so the strips line up
            div().absolute().left(u(x)).top(u(y)).w(u(w)).h(u(h.max(0.))).overflow_hidden().opacity(strength).child(img(logo).absolute().left(u(-x)).top(u(-y)).size(u(SIZE)).rounded(u(8.)))
        })
    };
    let depth = fill * SIZE / 2.;
    let wet = (depth + 3. * (fill * 4.).min(1.)).min(SIZE / 2.);
    div().size_full().relative().when(fill > 0., |d| d.children(frame(wet, 0.35)).children(frame(depth, 1.)))
}

fn measure(into: std::rc::Rc<std::cell::Cell<f32>>) -> impl IntoElement {
    canvas(move |bounds, _, _| into.set(f32::from(bounds.size.height) / crate::zoom()), |_, _, _, _| {}).absolute().size_full()
}

fn mono(d: gpui::Div) -> gpui::Div {
    d.font_family(crate::fonts::mono()).text_size(u(12.))
}

impl Render for MangaView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.zoom_seen != crate::zoom() {
            self.zoom_seen = crate::zoom();
            self.list.remeasure();
        }
        if self.built != Some(self.data_gen) {
            let mut visible = if self.chosen {
                let mut list = visible_chapters(&self.chapters, &self.hidden);
                if !self.scan_include.is_empty() {
                    list.retain(|c| self.scan_include.contains(crate::store::scanlator(c)));
                }
                list
            } else {
                let saved = self.store.read(cx).get(&self.source.id, self.url());
                let reading = saved.and_then(|s| s.progress.as_ref()).map(|p| p.chapter_url.as_str());
                let none = Default::default();
                let list = default_visible(&self.chapters, reading, saved.map_or(&none, |s| &s.marks));
                // The menu ticks the groups that made the list
                let shown: std::collections::HashSet<&str> = list.iter().map(crate::store::scanlator).collect();
                self.hidden = self.groups.iter().map(|(g, _)| g).filter(|g| !shown.contains(g.as_str())).cloned().collect();
                list
            };
            if self.local {
                visible.retain(|c| self.downloaded.contains(&crate::downloads::chapter_name(c)));
            }
            self.interval = crate::library::forecast::predict(&self.manga, &visible,
                crate::store::now_ms() / crate::library::forecast::DAY).map(|f| f.interval);
            self.visible = Arc::new(visible);
            let saved = self.store.read(cx).get(&self.source.id, self.url());
            self.read = saved.map_or_else(|| vec![false; self.visible.len()], |s| s.read_flags(&self.visible));
            self.partial = saved.map_or_else(
                || vec![None; self.visible.len()],
                |s| self.visible.iter().map(|c| s.chapter_progress.get(c["url"].as_str().unwrap_or_default()).copied()).collect(),
            );
            self.bookmarks = saved.map(|s| s.bookmarks.clone()).unwrap_or_default();
            self.rows = (0..self.visible.len())
                .filter(|&i| self.query.is_empty() || self.visible[i]["name"].as_str().unwrap_or("").to_lowercase().contains(&self.query))
                .filter(|&i| match self.ch_filter {
                    ChapterFilter::All => true,
                    ChapterFilter::Unread => !self.read.get(i).copied().unwrap_or(false),
                    ChapterFilter::Read => self.read.get(i).copied().unwrap_or(false),
                    ChapterFilter::Bookmarked => self.visible[i]["url"].as_str().is_some_and(|u| self.bookmarks.contains(u)),
                    ChapterFilter::Downloaded => self.is_downloaded(i),
                })
                .collect();
            let sort_mode = self.store.read(cx).prefs().library_options.chapter_sort;
            let asc = self.store.read(cx).prefs().chapters_oldest_first;
            match sort_mode {
                1 => self.rows.sort_by(|&a, &b| {
                    let na = crate::chapter_num::chapter_number(&self.visible[a]).unwrap_or(-1.0);
                    let nb = crate::chapter_num::chapter_number(&self.visible[b]).unwrap_or(-1.0);
                    nb.total_cmp(&na).then_with(|| a.cmp(&b))
                }),
                2 => self.rows.sort_by(|&a, &b| {
                    let da = self.visible[a]["dateUpload"].as_i64().unwrap_or(0);
                    let db = self.visible[b]["dateUpload"].as_i64().unwrap_or(0);
                    db.cmp(&da).then_with(|| a.cmp(&b))
                }),
                3 => self.rows.sort_by(|&a, &b| {
                    let sa = self.visible[a]["name"].as_str().unwrap_or("");
                    let sb = self.visible[b]["name"].as_str().unwrap_or("");
                    crate::chapter_num::natural_cmp(sb, sa)
                }),
                _ => {}
            }
            if asc {
                self.rows.reverse();
            }
            self.built = Some(self.data_gen);
        }
        let mut items = vec![Item::Hero, Item::Bar, Item::Header];
        if self.rows.is_empty() {
            items.push(Item::Empty);
        }
        items.extend((0..self.rows.len()).map(Item::Row));
        let old = self.list.item_count();
        if old == 0 {
            self.list.reset_with_uniform_height(items.len(), u(56.));
        } else if items.len() != old {
            // Only the rows changed, so keep the scroll position.
            self.list.splice(3..old, items.len() - 3);
            // A guess for rows not drawn yet, so the scrollbar knows how long the list is
            self.list = self.list.clone().with_uniform_item_height(u(56.));
        }
        self.list.remeasure_items(0..3.min(items.len()));
        self.items = items;
        let this = cx.entity();
        let menu = self.row_menu(cx);
        let bulk_bar = self.chapter_bulk_bar(cx);
        let big_cover = self.cover_overlay(window, cx);
        let edit_modal = self.edit_open.then(|| {
            let status_opts = [
                (None, "Default"),
                (Some(1), "Ongoing"),
                (Some(2), "Completed"),
                (Some(3), "Licensed"),
                (Some(4), "Finished"),
                (Some(5), "Cancelled"),
                (Some(6), "Hiatus"),
            ];
            let field_lbl = |t: &'static str| mono(div()).text_size(u(10.5)).text_color(rgb(theme::faint())).child(t);
            div()
                .id("edit-ov-modal")
                .absolute()
                .inset_0()
                .bg(theme::scrim(0x88))
                .flex()
                .items_center()
                .justify_center()
                .p(u(20.))
                .occlude()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.edit_open = false;
                    this.confirm_action = None;
                    cx.notify();
                }))
                .child(
                    div()
                        .id("edit-ov-box")
                        .w_full()
                        .max_w(u(420.))
                        .max_h(u(640.))
                        .overflow_y_scroll()
                        .p(u(18.))
                        .rounded(u(12.))
                        .bg(rgb(theme::surface()))
                        .border_1()
                        .border_color(rgb(theme::line()))
                        .shadow_lg()
                        .flex()
                        .flex_col()
                        .gap(u(8.))
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(div().text_size(u(16.)).font_weight(FontWeight::SEMIBOLD).child("Edit series info & notes"))
                        .child(field_lbl("TITLE"))
                        .child(self.ov_title.clone())
                        .child(field_lbl("AUTHOR & ARTIST"))
                        .child(div().flex().gap(u(6.)).child(div().flex_1().child(self.ov_author.clone())).child(div().flex_1().child(self.ov_artist.clone())))
                        .child(field_lbl("GENRES"))
                        .child(self.ov_genre.clone())
                        .child(field_lbl("STATUS"))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(u(4.))
                                .children(status_opts.into_iter().enumerate().map(|(si, (val, lbl))| {
                                    crate::ui::filter_chip_compact(("ov-st", si), lbl, self.ov_status == val).on_click(cx.listener(move |this, _, _, cx| {
                                        this.ov_status = val;
                                        cx.notify();
                                    }))
                                })),
                        )
                        .child(field_lbl("CUSTOM COVER IMAGE PATH"))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(u(6.))
                                .child(div().flex_1().min_w_0().child(self.ov_cover.clone()))
                                .child(crate::catalog::small_button("ov-cover-pick", "Choose…", false).on_click(cx.listener(|this, _, _, cx| {
                                    this.pick_cover_image(cx);
                                })))
                                .child(crate::catalog::small_button("ov-cover-clear", "Clear", false).on_click(cx.listener(|this, _, _, cx| {
                                    this.ov_cover.update(cx, |i, cx| i.clear(cx));
                                }))),
                        )
                        .when(self.folder.is_some(), |d| {
                            d.child(field_lbl("LOCAL COMICINFO.XML DATE (YEAR / MONTH / DAY)"))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(u(6.))
                                        .child(div().flex_1().child(self.ov_year.clone()))
                                        .child(div().flex_1().child(self.ov_month.clone()))
                                        .child(div().flex_1().child(self.ov_day.clone()))
                                        .child(crate::catalog::small_button("ov-comicinfo-save", "Save XML", false).on_click(cx.listener(|this, _, _, cx| {
                                            this.save_local_comic_info(cx);
                                        }))),
                                )
                        })
                        .when(!self.ov_note.is_empty(), |d| {
                            d.child(div().text_size(u(11.5)).text_color(rgb(theme::accent_text())).child(self.ov_note.clone()))
                        })
                        .child(field_lbl("DESCRIPTION"))
                        .child(self.ov_desc.clone())
                        .child(field_lbl("NOTES"))
                        .child(self.ov_notes.clone())
                        .child(
                            div()
                                .pt(u(4.))
                                .flex()
                                .justify_between()
                                .gap(u(8.))
                                .child(crate::catalog::small_button("ov-reset", if self.confirm_action == Some("ov-reset") { "Confirm reset?" } else { "Reset" }, self.confirm_action == Some("ov-reset")).on_click(cx.listener(|this, _, _, cx| {
                                    if this.confirm_action != Some("ov-reset") {
                                        this.confirm_action = Some("ov-reset");
                                        cx.notify();
                                        return;
                                    }
                                    this.confirm_action = None;
                                    let (src, url) = (this.source.id.clone(), this.url().to_string());
                                    this.store.update(cx, |s, cx| s.set_override(&src, &url, crate::store::SeriesOverride::default(), cx));
                                    this.edit_open = false;
                                    cx.notify();
                                })))
                                .child(
                                    div()
                                        .flex()
                                        .gap(u(6.))
                                        .child(crate::catalog::small_button("ov-cancel", "Cancel", false).on_click(cx.listener(|this, _, _, cx| {
                                            this.edit_open = false;
                                            this.confirm_action = None;
                                            cx.notify();
                                        })))
                                        .child(crate::catalog::small_button("ov-save", "Save", true).on_click(cx.listener(|this, _, _, cx| this.save_override(cx)))),
                                ),
                        ),
                )
        });
        let merge_modal = self.merge_open.then(|| {
            let (ps, pu) = (self.source.id.clone(), self.url().to_string());
            let my_key = crate::store::Series::title_key(&self.title());
            let my_tracks: std::collections::HashSet<(i64, i64)> = self.store.read(cx)
                .get(&ps, &pu)
                .map(|s| s.tracks.iter().filter(|t| t.tracker > 0 && t.media_id > 0).map(|t| (t.tracker, t.media_id)).collect())
                .unwrap_or_default();
            let mq = self.merge_search.read(cx).text.trim().to_lowercase();
            let mut candidates: Vec<(bool, String, String, String, String, usize)> = {
                let store = self.store.read(cx);
                store
                    .library()
                    .into_iter()
                    .filter(|s| !(s.source == ps && s.url() == pu))
                    .filter(|s| store.is_visible(crate::store::Area::Library, s, false))
                    .filter(|s| mq.is_empty() || s.title().to_lowercase().contains(&mq) || s.source_name.to_lowercase().contains(&mq))
                    .map(|s| {
                        let is_match = (!my_key.is_empty() && crate::store::Series::title_key(s.title()) == my_key)
                            || s.tracks.iter().any(|t| t.tracker > 0 && t.media_id > 0 && my_tracks.contains(&(t.tracker, t.media_id)));
                        (is_match, s.source.clone(), s.url().to_string(), s.title().to_string(), s.source_name.clone(), s.chapters.len())
                    })
                    .collect()
            };
            candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.3.to_lowercase().cmp(&b.3.to_lowercase())));
            div()
                .id("merge-modal")
                .absolute()
                .inset_0()
                .bg(theme::scrim(0x88))
                .flex()
                .items_center()
                .justify_center()
                .p(u(20.))
                .occlude()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.merge_open = false;
                    this.merge_confirm = None;
                    cx.notify();
                }))
                .child(
                    div()
                        .id("merge-box")
                        .w_full()
                        .max_w(u(420.))
                        .max_h(u(540.))
                        .p(u(18.))
                        .rounded(u(12.))
                        .bg(rgb(theme::surface()))
                        .border_1()
                        .border_color(rgb(theme::line()))
                        .shadow_lg()
                        .flex()
                        .flex_col()
                        .gap(u(10.))
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(div().text_size(u(16.)).font_weight(FontWeight::SEMIBOLD).child("Merge another series"))
                                .child(crate::catalog::small_button("merge-close", "Close", false).on_click(cx.listener(|this, _, _, cx| {
                                    this.merge_open = false;
                                    this.merge_confirm = None;
                                    cx.notify();
                                }))),
                        )
                        .child(div().text_size(u(12.)).text_color(rgb(theme::muted())).child("Combines chapters from another library entry into this series."))
                        .child(self.merge_search.clone())
                        .child(
                            div()
                                .id("merge-list")
                                .track_scroll(&self.merge_scroll)
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .flex()
                                .flex_col()
                                .gap(u(4.))
                                .children(candidates.into_iter().take(60).enumerate().map(|(ci, (is_match, src, url, ttl, src_name, ch_n))| {
                                    let key = (src.clone(), url.clone());
                                    let armed = self.merge_confirm.as_ref() == Some(&key);
                                    div()
                                        .id(("merge-cand", ci))
                                        .p(u(8.))
                                        .rounded(u(8.))
                                        .bg(rgb(if armed { theme::wash() } else { theme::bg() }))
                                        .border_1()
                                        .border_color(rgb(if armed { theme::accent() } else { theme::rule() }))
                                        .flex()
                                        .items_center()
                                        .gap(u(8.))
                                        .cursor_pointer()
                                        .hover(|s| s.bg(rgb(theme::hover())))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .child(div().text_size(u(13.)).font_weight(FontWeight::MEDIUM).truncate().child(ttl))
                                                .child(mono(div()).text_size(u(11.)).text_color(rgb(theme::faint())).child(format!("{src_name} · {ch_n} ch"))),
                                        )
                                        .when(is_match && !armed, |d| d.child(crate::ui::badge_count("Match", true)))
                                        .when(armed, |d| d.child(crate::ui::badge_count("Click to merge", true)))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if this.merge_confirm.as_ref() != Some(&key) {
                                                this.merge_confirm = Some(key.clone());
                                                cx.notify();
                                                return;
                                            }
                                            let (ps, pu) = (this.source.id.clone(), this.url().to_string());
                                            this.store.update(cx, |s, cx| {
                                                s.merge_series(&ps, &pu, std::slice::from_ref(&key), cx);
                                            });
                                            this.merge_open = false;
                                            this.merge_confirm = None;
                                            this.changed(cx);
                                        }))
                                })),
                        ),
                )
        });
        div()
            .relative()
            .size_full()
            .pb(u(if self.select_mode { 76. } else { 24. }))
            .child(list(self.list.clone(), move |ix, _, cx| this.update(cx, |this, cx| this.item(ix, cx))).size_full())
            .child(crate::scrollbar::tinted("manga-chapters", self.list.clone(), if self.store.read(cx).prefs().adaptive_accent {
                self.accent_color(cx)
            } else {
                theme::faint()
            }))
            .children(menu)
            .children(bulk_bar)
            .children(self.tracking.clone())
            .children(edit_modal)
            .children(merge_modal)
            .children(big_cover)
    }
}

/// Converts UTC epoch ms to local civil (year, month, day, hour, minute).
#[cfg(windows)]
fn local_parts(ms: i64) -> (i64, i64, i64, i64, i64) {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    // Unix epoch (1970-01-01) in Windows FILETIME 100ns ticks since 1601-01-01.
    let ticks = ms.saturating_mul(10_000).saturating_add(116_444_736_000_000_000);
    if ticks >= 0 {
        let ticks = ticks as u64;
        let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
        let mut utc = SYSTEMTIME::default();
        let mut loc = SYSTEMTIME::default();
        unsafe {
            if FileTimeToSystemTime(&ft, &mut utc).is_ok()
                && SystemTimeToTzSpecificLocalTime(None, &utc, &mut loc).is_ok()
            {
                return (loc.wYear as i64, loc.wMonth as i64, loc.wDay as i64, loc.wHour as i64, loc.wMinute as i64);
            }
        }
    }
    utc_parts(ms)
}

#[cfg(not(windows))]
fn local_parts(ms: i64) -> (i64, i64, i64, i64, i64) {
    utc_parts(ms)
}

fn utc_parts(ms: i64) -> (i64, i64, i64, i64, i64) {
    let z = ms.div_euclid(86_400_000) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let secs = ms.div_euclid(1000).rem_euclid(86_400);
    (y, m, d, secs / 3600, (secs % 3600) / 60)
}

/// Epoch milliseconds to YYYY-MM-DD in UTC (for tracker API dates and deterministic formatting).
pub fn ymd_utc(ms: i64) -> String {
    let (y, m, d, _, _) = utc_parts(ms);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Epoch milliseconds to YYYY-MM-DD in the user's local timezone (DST-aware on Windows).
pub fn ymd(ms: i64) -> String {
    let (y, m, d, _, _) = local_parts(ms);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Local civil day index since 1970-01-01 (Howard Hinnant's days_from_civil).
pub fn local_day(ms: i64) -> i64 {
    let (y, m, d, _, _) = local_parts(ms);
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn format_iso_date(iso: &str, fmt: &str) -> String {
    if iso.len() < 10 || !iso.is_ascii() || iso.as_bytes()[4] != b'-' || iso.as_bytes()[7] != b'-' {
        return iso.to_owned();
    }
    let (y, m, d) = (&iso[..4], &iso[5..7], &iso[8..10]);
    match fmt {
        "dmy" => format!("{d}/{m}/{y}"),
        "mdy" => format!("{m}/{d}/{y}"),
        "short" => {
            const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
            let name = MONTHS[m.parse::<usize>().unwrap_or(1).clamp(1, 12) - 1];
            let day = d.trim_start_matches('0');
            format!("{} {name} {y}", if day.is_empty() { d } else { day })
        }
        _ => iso.to_owned(),
    }
}

/// Formats a Unix millisecond timestamp in local time, respecting relative-timestamp and date-format prefs.
pub fn format_date(ms: i64, relative: bool, fmt: &str) -> String {
    if relative {
        let now = crate::store::now_ms();
        let diff = now.saturating_sub(ms);
        if (0..30 * 86_400_000).contains(&diff) {
            return crate::store::ago(ms, now);
        }
    }
    format_iso_date(&ymd(ms), fmt)
}

/// Formats local clock time in 12h or 24h style.
pub fn format_clock(ms: i64, mode: &str) -> String {
    let (_, _, _, h, m) = local_parts(ms);
    if mode == "12h" {
        let suffix = if h < 12 { "AM" } else { "PM" };
        let h12 = match h % 12 { 0 => 12, x => x };
        format!("{h12}:{m:02} {suffix}")
    } else {
        format!("{h:02}:{m:02}")
    }
}

/// Shortens chapter names for compact pill buttons while tooltips keep the full title.
fn short_chapter_label(name: &str) -> String {
    let trimmed = name.trim();
    let rest = trimmed
        .strip_prefix("Chapter ")
        .or_else(|| trimmed.strip_prefix("chapter "))
        .or_else(|| trimmed.strip_prefix("Ch. "))
        .or_else(|| trimmed.strip_prefix("ch. "));
    let Some(rest) = rest else {
        return trimmed.to_string();
    };
    let head = rest
        .split_once(" - ")
        .or_else(|| rest.split_once(": "))
        .or_else(|| rest.split_once(" — "))
        .map_or(rest, |(n, _)| n)
        .trim();
    if head.is_empty() {
        trimmed.to_string()
    } else {
        format!("Ch. {head}")
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn downloads_limit_available_unread_rows_in_reading_order() {
        use super::DownloadSet::*;
        let available = |i| (i != 28 && i != 26).then_some((i == 29, i >= 27));
        for limit in [1, 5, 10, 25] {
            let rows = Next(limit).select(30, available);
            assert_eq!(rows.len(), limit);
            assert_eq!(rows[0], 27);
            assert!(!rows.contains(&26));
        }
        assert_eq!(Bookmarked.select(30, available), [29, 27]);
        assert_eq!(Unread.select(30, available).len(), 27);
        assert_eq!(All.select(30, available).len(), 28);
        assert_eq!(Next(25).select(2, available), [1, 0]);
    }

    #[test]
    fn formats_dates() {
        assert_eq!(super::ymd_utc(0), "1970-01-01");
        assert_eq!(super::ymd_utc(951_782_400_000), "2000-02-29");
        assert_eq!(super::ymd_utc(1_763_337_600_000), "2025-11-17");
        assert_eq!(super::format_iso_date("2025-11-17", ""), "2025-11-17");
        assert_eq!(super::format_iso_date("2025-11-17", "dmy"), "17/11/2025");
        assert_eq!(super::format_iso_date("2025-11-17", "mdy"), "11/17/2025");
        assert_eq!(super::format_iso_date("2025-11-17", "short"), "17 Nov 2025");
        assert_eq!(super::format_iso_date("2025-11", "dmy"), "2025-11");
        assert_eq!(super::format_iso_date("今日は", "short"), "今日は");
        assert_eq!(super::format_iso_date("2025-01-00", "short"), "00 Jan 2025");
        assert_eq!(super::ymd(1_763_337_600_000).len(), 10);
    }

    #[test]
    fn shortens_chapter_button_labels() {
        assert_eq!(super::short_chapter_label("Chapter 27 - Questions and Answers"), "Ch. 27");
        assert_eq!(super::short_chapter_label("Ch. 431: First Clash"), "Ch. 431");
        assert_eq!(super::short_chapter_label("Chapter 12.5 — Side Story"), "Ch. 12.5");
        assert_eq!(super::short_chapter_label("Prologue"), "Prologue");
        assert_eq!(super::short_chapter_label("Episode 4"), "Episode 4");
    }
}
