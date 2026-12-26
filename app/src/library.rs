//! The library screen: continue reading, saved series with rich filters/display modes/bulk actions, and Updates.

mod options;
mod panels;
pub mod forecast;
use options::{Filters, Group, autocomplete_library_query, matches_smart_query_ov, series_genres, tag_priority_score};
use crate::store::LibraryOptions;
use crate::browse::OpenManga;
use crate::catalog::{chip, small_button};
use crate::covers::{CARD_H, CARD_W, Covers, Fetch, cover, cover_with_downloads, download_icon, grid};
use crate::images::ImageCache;
use crate::input::{InputEvent, TextInput};
use crate::registry::Registry;
use crate::segmented::Segmented;
use crate::store::{Series, Store, ago, now_ms};
use crate::{heading, pill, theme, u};
use gpui::{
    Animation, AnimationExt, AnyElement, App, AppContext, ClickEvent, Context, Div, Entity, EventEmitter,
    FontWeight, InteractiveElement, IntoElement, ListAlignment, ListState, MouseButton, MouseDownEvent,
    ParentElement, Pixels, Point, Render, ScrollHandle, SharedString, StatefulInteractiveElement, Styled, StyledImage,
    Subscription, Task, Window, div, list, point, prelude::FluentBuilder, px, relative, rgb,
};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

const PAD: f32 = crate::ui::PAGE_PAD;
const GAP: f32 = 20.;
/// Cap the combined feed after counting all releases today.
const UPDATES: usize = 500;
const CONTINUE_READING_SIZE: usize = 10;

pub struct Resume {
    pub source: Source,
    pub manga: Value,
    pub chapters: Arc<Vec<Value>>,
    pub index: usize,
    pub page: usize,
}

use crate::Source;

pub struct GoBrowse;

pub struct BulkMigrate(pub Vec<Series>);

#[derive(Clone)]
enum Item {
    Heading,
    Shelf,
    Controls,
    Empty,
    NoMatch,
    Row(usize),
    Line(usize),
    Day(usize),
    Drops(Vec<usize>),
    UpdateRow(usize),
    GroupedDrop(usize),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Filter {
    All,
    New,
    Unread,
    Started,
    Done,
    Downloaded,
    Tracked,
    Ongoing,
    Bookmarked,
    Categorized,
    Mature,
    Completed,
}

impl Filter {
    const ALL: [Filter; 12] = [
        Filter::All,
        Filter::New,
        Filter::Unread,
        Filter::Started,
        Filter::Done,
        Filter::Downloaded,
        Filter::Tracked,
        Filter::Ongoing,
        Filter::Bookmarked,
        Filter::Categorized,
        Filter::Mature,
        Filter::Completed,
    ];

    fn key(self) -> &'static str {
        match self {
            Filter::All => "",
            Filter::New => "new",
            Filter::Unread => "unread",
            Filter::Started => "started",
            Filter::Done => "done",
            Filter::Downloaded => "downloaded",
            Filter::Tracked => "tracked",
            Filter::Ongoing => "ongoing",
            Filter::Bookmarked => "bookmarked",
            Filter::Categorized => "categorized",
            Filter::Mature => "mature",
            Filter::Completed => "completed",
        }
    }

    fn from_key(s: &str) -> Self {
        match s {
            "new" => Filter::New,
            "unread" => Filter::Unread,
            "started" => Filter::Started,
            "done" => Filter::Done,
            "downloaded" => Filter::Downloaded,
            "tracked" => Filter::Tracked,
            "ongoing" => Filter::Ongoing,
            "bookmarked" => Filter::Bookmarked,
            "categorized" => Filter::Categorized,
            "mature" => Filter::Mature,
            "completed" => Filter::Completed,
            _ => Filter::All,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Filter::All => "All",
            Filter::New => "New",
            Filter::Unread => "Unread",
            Filter::Started => "Started",
            Filter::Done => "Caught up",
            Filter::Downloaded => "Downloaded",
            Filter::Tracked => "Tracked",
            Filter::Ongoing => "Ongoing",
            Filter::Bookmarked => "Bookmarked",
            Filter::Categorized => "In a category",
            Filter::Mature => "Mature",
            Filter::Completed => "Completed",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum UpdatesFilter {
    All,
    Unread,
    Started,
    Downloaded,
    Bookmarked,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum UpdatesView {
    Compact,
    Cards,
    Grouped,
    Panorama,
}

impl UpdatesView {
    fn from_key(s: &str) -> Self {
        match s {
            "cards" => UpdatesView::Cards,
            "grouped" => UpdatesView::Grouped,
            "panorama" => UpdatesView::Panorama,
            _ => UpdatesView::Compact,
        }
    }

    fn key(self) -> &'static str {
        match self {
            UpdatesView::Compact => "",
            UpdatesView::Cards => "cards",
            UpdatesView::Grouped => "grouped",
            UpdatesView::Panorama => "panorama",
        }
    }

    fn index(self) -> usize {
        match self {
            UpdatesView::Compact => 0,
            UpdatesView::Cards => 1,
            UpdatesView::Grouped => 2,
            UpdatesView::Panorama => 3,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Display {
    Comfortable,
    Compact,
    Cover,
    Panorama,
    List,
}

impl Display {
    const ALL: [Display; 5] = [Display::Comfortable, Display::Compact, Display::Cover, Display::Panorama, Display::List];

    fn key(self) -> &'static str {
        match self {
            Display::Comfortable => "",
            Display::Compact => "compact",
            Display::Cover => "cover",
            Display::Panorama => "panorama",
            Display::List => "list",
        }
    }

    fn from_key(s: &str) -> Self {
        match s {
            "compact" => Display::Compact,
            "cover" => Display::Cover,
            "panorama" => Display::Panorama,
            "list" => Display::List,
            _ => Display::Comfortable,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Display::Comfortable => "Comfortable",
            Display::Compact => "Compact",
            Display::Cover => "Cover only",
            Display::Panorama => "Panorama",
            Display::List => "List",
        }
    }

    fn aspect(self) -> f32 {
        if self == Display::Panorama { 0.65 } else { CARD_H / CARD_W }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CardSize {
    Small,
    Normal,
    Large,
}

impl CardSize {
    const ALL: [CardSize; 3] = [CardSize::Small, CardSize::Normal, CardSize::Large];

    fn key(self) -> &'static str {
        match self {
            CardSize::Small => "small",
            CardSize::Normal => "",
            CardSize::Large => "large",
        }
    }

    fn from_key(s: &str) -> Self {
        match s {
            "small" => CardSize::Small,
            "large" => CardSize::Large,
            _ => CardSize::Normal,
        }
    }

    fn label(self) -> &'static str {
        match self {
            CardSize::Small => "Small",
            CardSize::Normal => "Normal",
            CardSize::Large => "Large",
        }
    }

    fn width(self) -> f32 {
        match self {
            CardSize::Small => 136.,
            CardSize::Normal => CARD_W,
            CardSize::Large => 206.,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Sort {
    LastRead,
    LatestChapter,
    DateAdded,
    MostNew,
    Unread,
    Title,
    Total,
    Checked,
    Fetched,
    TagPriority,
    Random,
}

impl Sort {
    fn key(self) -> &'static str {
        match self {
            Sort::LastRead => "",
            Sort::LatestChapter => "latest",
            Sort::DateAdded => "added",
            Sort::MostNew => "new",
            Sort::Unread => "unread",
            Sort::Total => "total",
            Sort::Checked => "checked",
            Sort::Fetched => "fetched",
            Sort::TagPriority => "tags",
            Sort::Random => "random",
            Sort::Title => "title",
        }
    }

    fn from_key(s: &str) -> Self {
        match s {
            "latest" => Sort::LatestChapter,
            "added" => Sort::DateAdded,
            "new" => Sort::MostNew,
            "unread" => Sort::Unread,
            "total" => Sort::Total,
            "checked" => Sort::Checked,
            "fetched" => Sort::Fetched,
            "tags" => Sort::TagPriority,
            "random" => Sort::Random,
            "title" => Sort::Title,
            _ => Sort::LastRead,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Sort::LastRead => "Last read",
            Sort::LatestChapter => "Latest chapter",
            Sort::DateAdded => "Date added",
            Sort::MostNew => "New chapters",
            Sort::Unread => "Unread count",
            Sort::Total => "Total chapters",
            Sort::Checked => "Last checked",
            Sort::Fetched => "Fetch date",
            Sort::TagPriority => "Tag priority",
            Sort::Random => "Random",
            Sort::Title => "Title",
        }
    }

    fn directions(self) -> [&'static str; 2] {
        match self {
            Sort::LastRead | Sort::LatestChapter | Sort::DateAdded | Sort::Checked | Sort::Fetched => ["Newest ↓", "Oldest ↑"],
            Sort::MostNew | Sort::Unread | Sort::Total | Sort::TagPriority => ["Most ↓", "Fewest ↑"],
            Sort::Random => ["Shuffle", "Reverse"],
            Sort::Title => ["A–Z ↑", "Z–A ↓"],
        }
    }

    const ALL: [Sort; 11] = [
        Sort::LastRead,
        Sort::LatestChapter,
        Sort::DateAdded,
        Sort::MostNew,
        Sort::Unread,
        Sort::Total,
        Sort::Checked,
        Sort::Fetched,
        Sort::TagPriority,
        Sort::Random,
        Sort::Title,
    ];
}

/// One series' chapters that came out on the same day.
struct Drop {
    at: i64,
    day: String,
    series: usize,
    chapters: Vec<usize>,
}

type UpdateTarget = (Source, Value, Arc<Vec<Value>>);
type SeriesKey = (String, String);

#[derive(Default)]
struct UpdateErrors {
    messages: HashMap<SeriesKey, String>,
    open: bool,
}

impl UpdateErrors {
    fn begin(&mut self, only: Option<&BTreeSet<SeriesKey>>) {
        if let Some(keys) = only {
            self.messages.retain(|key, _| !keys.contains(key));
        } else {
            self.messages.clear();
        }
    }
}

pub struct Library {
    panels: panels::Panels,
    errors: UpdateErrors,
    error_rows: Arc<Vec<usize>>,
    errors_dirty: bool,
    pub updates_page: bool,
    page_seen: bool,
    store: Entity<Store>,
    registry: Entity<Registry>,
    cache: Entity<ImageCache>,
    covers: Covers,
    list: ListState,
    zoom_seen: f32,
    items: Vec<Item>,
    cols: usize,
    card_w: f32,
    width: f32,
    series: Vec<Series>,
    library_len: usize,
    updates: Vec<(usize, usize)>,
    drops: Vec<Drop>,
    grouped_drops: Vec<(usize, Vec<usize>, i64)>,
    updates_filter: UpdatesFilter,
    updates_view: UpdatesView,
    updates_switch: Segmented,
    updates_view_switch: Segmented,
    drop_w: f32,
    checking: Option<(usize, usize)>,
    cancel_update: Arc<std::sync::atomic::AtomicBool>,
    update_menu_open: bool,
    filter: Filters,
    group: Group,
    group_key: String,
    cards: crate::store::CardOptions,
    view_id: Option<i64>,
    shuffle: i64,
    sort: Sort,
    reversed: bool,
    display: Display,
    card_size: CardSize,
    search: Entity<TextInput>,
    query: String,
    relayout: bool,
    shelves: Vec<crate::store::Category>,
    category: Option<i64>,
    dynamic_cat: Option<i64>,
    smart_open: bool,
    smart_name: Entity<TextInput>,
    smart_query: Entity<TextInput>,
    smart_err: String,
    show_hidden_cats: bool,
    pin_open: bool,
    pin_input: Entity<TextInput>,
    pin_err: String,
    show_dupes: bool,
    dupes_open: bool,
    dupes_keep: HashMap<String, (String, String)>,
    dupes_scroll: ScrollHandle,
    dupes_note: String,
    dial: Entity<crate::dial::Dial>,
    dial_labels: Option<(Vec<String>, usize)>,
    cat_scroll: ScrollHandle,
    sort_open: bool,
    sort_closed: Option<Instant>,
    display_open: bool,
    display_closed: Option<Instant>,
    filter_open: bool,
    filter_closed: Option<Instant>,
    bulk_mode: bool,
    selected: BTreeSet<(String, String)>,
    last_selected: Option<(String, String)>,
    bulk_cat_open: bool,
    bulk_confirm: Option<&'static str>,
    kept: usize,
    shown: Vec<usize>,
    shelf: Vec<usize>,
    shelf_dirty: bool,
    today_count: usize,
    shelf_scroll: ScrollHandle,
    shelf_anim: Option<Task<()>>,
    shelf_shape: (bool, bool),
    undo_count: usize,
    data_gen: u64,
    store_gen_seen: u64,
    stats: Vec<crate::store::Stats>,
    built_data: Option<(u64, bool, bool)>,
    on_disk: HashMap<(String, String), HashSet<String>>,
    disk_scan: Option<Task<()>>,
    disk_dirty: bool,
    read_flags: HashMap<usize, Vec<bool>>,
    disk_seen: u64,
    built_view: Option<ViewKey>,
    fresh_total: usize,
    library_new_total: usize,
    dupe_count: usize,
    _subs: Vec<Subscription>,
}

type ViewKey = (Option<i64>, Option<i64>, Filters, bool, Vec<i64>, Sort, bool, String, UpdatesFilter, UpdatesView, bool, bool);

impl EventEmitter<OpenManga> for Library {}
impl EventEmitter<Resume> for Library {}
impl EventEmitter<GoBrowse> for Library {}
impl EventEmitter<BulkMigrate> for Library {}

/// Slides a sideways row of cards by one card. Dropping the task stops the slide.
pub(crate) fn page_shelf<V: 'static>(handle: ScrollHandle, dir: i32, cx: &mut Context<V>) -> Option<Task<()>> {
    const EPS: f32 = 1.0;
    const ANIMATION_DURATION: u64 = 16;

    let from = handle.offset().x;
    let max_x = handle.max_offset().x;
    let viewport_left = handle.bounds().left();
    let scrolled = -f32::from(from);
    let lefts = (0..handle.children_count())
        .filter_map(|ix| handle.bounds_for_item(ix))
        .map(|b| f32::from(b.left() - viewport_left));

    let target = if dir > 0 {
        lefts.clone().find(|l| *l > scrolled + EPS)
    } else {
        lefts.filter(|l| *l < scrolled - EPS).max_by(f32::total_cmp)
    };

    let target = target?;
    let to = px(-target).clamp(-max_x, px(0.));
    if f32::from(to - from).abs() < 0.5 {
        return None;
    }

    let y = handle.offset().y;
    let start = Instant::now();
    let duration = Duration::from_millis(280);

    Some(cx.spawn(async move |this, cx| {
        loop {
            let t = (start.elapsed().as_secs_f32() / duration.as_secs_f32()).min(1.);
            let eased = 1. - (1. - t).powi(3);
            let x = from + (to - from) * eased;
            let alive = this
                .update(cx, |_, cx| {
                    handle.set_offset(point(x, y));
                    cx.notify();
                })
                .is_ok();
            if !alive || t >= 1. {
                break;
            }
            cx.background_executor()
                .timer(Duration::from_millis(ANIMATION_DURATION))
                .await;
        }
    }))
}

/// The arrow at one end of a sideways row, shown while the pointer is over the row's group.
pub(crate) fn shelf_arrow(
    id: impl Into<gpui::ElementId>,
    glyph: &'static str,
    left: bool,
    group: impl Into<SharedString>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    div()
        .absolute()
        .when(left, |d| d.left(u(7.)))
        .when(!left, |d| d.right(u(7.)))
        .top_0()
        .bottom(u(6.))
        .flex()
        .flex_col()
        .justify_center()
        .child(
            div()
                .id(id)
                .size(u(28.))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .invisible()
                .group_hover(group, |s| s.visible())
                .hover(|s| s.bg(rgb(theme::surface())))
                .child(div().text_size(u(22.)).text_color(rgb(theme::text())).child(glyph))
                .on_click(on_click),
        )
}

impl Library {
    pub fn new(store: Entity<Store>, registry: Entity<Registry>, cache: Entity<ImageCache>, cx: &mut Context<Self>) -> Self {
        let dial = gpui::AppContext::new(cx, crate::dial::Dial::new);
        let downloads = crate::downloads::get(cx);
        let search = cx.new(|cx| {
            let mut t = TextInput::new("Filter library…", cx);
            t.accept_tab = true;
            t
        });
        let subs = vec![
            cx.observe(&downloads, |this, _, cx| {
                if this.disk_seen != crate::downloads::disk_gen() {
                    cx.notify();
                }
            }),
            cx.subscribe(&dial, |this, _, p: &crate::dial::Picked, cx| {
                this.category = if p.0 == 0 { None } else { this.shelves.get(p.0 - 1).map(|c| c.id) };
                this.shelf_dirty = true;
                this.shelf_anim = None;
                this.shelf_scroll.set_offset(Default::default());
                this.relayout = true;
                cx.notify();
            }),
            cx.observe(&store, |this, store, cx| {
                let g = store.read(cx).library_gen();
                if g != this.store_gen_seen {
                    this.store_gen_seen = g;
                    this.data_gen += 1;
                }
                cx.notify();
            }),
            cx.observe(&registry, |this, _, cx| {
                this.invalidate_downloads();
                cx.notify();
            }),
            cx.subscribe(&search, |_, _, _: &InputEvent, cx| cx.notify()),
            cx.subscribe(&search, |this, input, _: &crate::input::TabComplete, cx| {
                let raw = input.read(cx).text.clone();
                let (sources, genres) = {
                    let mut srcs = Vec::new();
                    let mut gset = std::collections::BTreeSet::new();
                    let store = this.store.read(cx);
                    for s in &this.series[..this.library_len] {
                        if !srcs.contains(&s.source_name) {
                            srcs.push(s.source_name.clone());
                        }
                        let ov_g = store.override_for(&s.source, s.url()).map(|o| o.genre.as_str());
                        for g in series_genres(s, ov_g) {
                            gset.insert(g);
                        }
                    }
                    srcs.sort();
                    (srcs, gset.into_iter().collect::<Vec<_>>())
                };
                if let Some(next) = autocomplete_library_query(&raw, &sources, &genres) {
                    input.update(cx, |i, cx| i.set_text(next, cx));
                }
            }),
            cx.observe(&search, |this, input, cx| {
                let q = input.read(cx).text.trim().to_lowercase();
                if q != this.query {
                    this.query = q;
                    this.relayout = true;
                    cx.notify();
                }
            }),
        ];
        let prefs = store.read(cx).prefs();
        let display = if cfg!(debug_assertions) && std::env::var("NANO_LIBRARY").as_deref() == Ok("list") {
            Display::List
        } else {
            Display::from_key(&prefs.library_display)
        };
        let filter = Filters::parse(&prefs.library_filter);
        let sort = Sort::from_key(&prefs.library_sort);
        let reversed = prefs.library_reversed;
        let card_size = CardSize::from_key(&prefs.library_card_size);
        let updates_view = UpdatesView::from_key(&prefs.updates_view);
        let start_on = prefs.start_on.parse().ok();
        let group = if start_on.is_some() { Group::Categories } else { Group::parse(&prefs.library_options.group) };
        let cards = prefs.library_options.cards.clone();
        let pin_input = cx.new(|cx| {
            let mut i = TextInput::new("Enter privacy PIN", cx);
            i.secret = true;
            i.icon = false;
            i
        });
        cx.subscribe(&pin_input, |this, _, _: &InputEvent, cx| this.submit_pin(cx)).detach();
        let smart_name = cx.new(|cx| {
            let mut i = TextInput::new("e.g. Ongoing Manhwa", cx);
            i.icon = false;
            i
        });
        let smart_query = cx.new(|cx| {
            let mut i = TextInput::new("e.g. genre:action && status:ongoing", cx);
            i.icon = false;
            i
        });
        Library {
            shelves: vec![],
            category: start_on,
            dynamic_cat: None,
            smart_open: false,
            smart_name,
            smart_query,
            smart_err: String::new(),
            group,
            group_key: String::new(),
            cards,
            view_id: None,
            shuffle: now_ms(),
            show_hidden_cats: false,
            pin_open: false,
            pin_input,
            pin_err: String::new(),
            show_dupes: false,
            dupes_open: false,
            dupes_keep: HashMap::new(),
            dupes_scroll: ScrollHandle::new(),
            dupes_note: String::new(),
            dial,
            dial_labels: None,
            cat_scroll: ScrollHandle::new(),
            updates_page: false,
            page_seen: false,
            store,
            registry,
            cache,
            covers: Covers::default(),
            zoom_seen: 0.,
            list: ListState::new(0, ListAlignment::Top, u(800.)),
            items: vec![],
            cols: 1,
            card_w: card_size.width(),
            width: 0.,
            series: vec![],
            library_len: 0,
            updates: vec![],
            drops: vec![],
            grouped_drops: vec![],
            updates_filter: UpdatesFilter::All,
            updates_view,
            updates_switch: Segmented::new(&["All", "Unread", "Started", "Downloaded", "Bookmarked"], 0),
            updates_view_switch: Segmented::new(&["Compact", "Cards", "Grouped", "Panorama"], updates_view.index()),
            drop_w: 0.,
            checking: None,
            cancel_update: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            update_menu_open: false,
            panels: panels::Panels::default(),
            errors: UpdateErrors::default(),
            error_rows: Default::default(),
            errors_dirty: true,
            filter,
            sort,
            reversed,
            display,
            card_size,
            search,
            query: String::new(),
            relayout: false,
            sort_open: false,
            sort_closed: None,
            display_open: false,
            display_closed: None,
            filter_open: false,
            filter_closed: None,
            bulk_mode: false,
            selected: BTreeSet::new(),
            last_selected: None,
            bulk_cat_open: false,
            bulk_confirm: None,
            kept: 0,
            shown: vec![],
            shelf: vec![],
            shelf_dirty: true,
            today_count: 0,
            shelf_scroll: ScrollHandle::new(),
            shelf_anim: None,
            shelf_shape: (false, false),
            undo_count: 0,
            data_gen: 0,
            store_gen_seen: 0,
            stats: vec![],
            built_data: None,
            on_disk: Default::default(),
            disk_scan: None,
            disk_dirty: true,
            read_flags: Default::default(),
            disk_seen: 0,
            built_view: None,
            fresh_total: 0,
            library_new_total: 0,
            dupe_count: 0,
            _subs: subs,
        }
    }

    pub fn new_total(&self) -> usize {
        self.library_new_total
    }

    fn key_of(&self, i: usize) -> (String, String) {
        let s = &self.series[i];
        (s.source.clone(), s.url().to_string())
    }

    fn is_selected(&self, i: usize) -> bool {
        let s = &self.series[i];
        self.selected.contains(&(s.source.clone(), s.url().to_string()))
    }

    fn toggle_selected(&mut self, i: usize, shift: bool, cx: &mut Context<Self>) {
        let key = self.key_of(i);
        if shift
            && let Some(anchor) = &self.last_selected
            && let Some(a_pos) = self.shown.iter().position(|&idx| self.key_of(idx) == *anchor)
            && let Some(b_pos) = self.shown.iter().position(|&idx| idx == i)
        {
            let (lo, hi) = (a_pos.min(b_pos), a_pos.max(b_pos));
            for &idx in &self.shown[lo..=hi] {
                self.selected.insert(self.key_of(idx));
            }
            self.last_selected = Some(key);
            cx.notify();
            return;
        }
        if !self.selected.remove(&key) {
            self.selected.insert(key.clone());
        }
        self.last_selected = Some(key);
        cx.notify();
    }

    fn clear_bulk(&mut self, cx: &mut Context<Self>) {
        self.bulk_mode = false;
        self.selected.clear();
        self.last_selected = None;
        self.bulk_cat_open = false;
        self.bulk_confirm = None;
        cx.notify();
    }

    fn bulk_delete_downloads(&mut self, cx: &mut Context<Self>) {
        let keys = self.selected.clone();
        let jobs: Vec<(Source, String, Value)> = {
            let store = self.store.read(cx);
            let reg = self.registry.read(cx);
            let mut out = Vec::new();
            for s in store.all_series() {
                if !keys.contains(&(s.source.clone(), s.url().to_string())) {
                    continue;
                }
                let src = reg.source_or_saved(&s.source, &s.source_name);
                let title = s.title().to_string();
                for ch in s.chapters.iter() {
                    out.push((src.for_chapter(ch), title.clone(), ch.clone()));
                }
            }
            out
        };
        self.clear_bulk(cx);
        if jobs.is_empty() {
            return;
        }
        crate::store::spawn_bg("dl-delete", move || {
            for (src, title, ch) in jobs {
                crate::downloads::delete(&src, &title, &ch);
            }
            crate::downloads::bump_disk_gen();
        });
    }

    fn bulk_reset_info(&mut self, cx: &mut Context<Self>) {
        let keys: Vec<(String, String)> = self.selected.iter().cloned().collect();
        self.store.update(cx, |store, cx| {
            for (src, url) in keys {
                store.set_override(&src, &url, crate::store::SeriesOverride::default(), cx);
            }
        });
        self.clear_bulk(cx);
    }

    fn bulk_mark(&mut self, read: bool, cx: &mut Context<Self>) {
        let keys = self.selected.clone();
        let mut to_delete: Vec<(Source, String, Value)> = Vec::new();
        if read && self.store.read(cx).prefs().auto_delete_on_manual_mark {
            let store = self.store.read(cx);
            let reg = self.registry.read(cx);
            for s in store.all_series() {
                let key = (s.source.clone(), s.url().to_string());
                if !keys.contains(&key) { continue }
                let title = s.title().to_string();
                for ch in s.visible().iter() {
                    let u = ch["url"].as_str().unwrap_or_default();
                    if store.auto_delete_allowed(&s.source, s.url(), u, true) {
                        let src = reg.source_or_saved(&s.source, &s.source_name).for_chapter(ch);
                        to_delete.push((src, title.clone(), ch.clone()));
                    }
                }
            }
        }
        self.store.update(cx, |store, cx| {
            let duplicates = store.prefs().mark_duplicates_read;
            store.edit_series(cx, |series| {
                for s in series {
                    if keys.contains(&(s.source.clone(), s.url().to_string())) {
                        let urls: Vec<String> = s
                            .visible()
                            .iter()
                            .filter_map(|c| c["url"].as_str().map(str::to_string))
                            .collect();
                        s.mark_chapters(&urls, read, duplicates);
                    }
                }
            });
        });
        if !to_delete.is_empty() {
            crate::store::spawn_bg("dl-delete", move || {
                for (src, title, ch) in to_delete {
                    crate::downloads::delete(&src, &title, &ch);
                }
            });
        }
        crate::sync::run(self.store.clone(), cx);
        self.clear_bulk(cx);
    }

    fn bulk_merge(&mut self, cx: &mut Context<Self>) {
        let ordered: Vec<(String, String)> = self
            .shown
            .iter()
            .map(|&i| self.key_of(i))
            .filter(|k| self.selected.contains(k))
            .collect();
        if ordered.len() < 2 {
            return;
        }
        let primary = ordered[0].clone();
        let secondaries = ordered[1..].to_vec();
        self.store.update(cx, |store, cx| {
            store.merge_series(&primary.0, &primary.1, &secondaries, cx);
        });
        self.clear_bulk(cx);
    }

    fn bulk_toggle_category(&mut self, cat_id: i64, cx: &mut Context<Self>) {
        let keys = self.selected.clone();
        self.store.update(cx, |store, cx| {
            let all_have = store
                .all_series()
                .iter()
                .filter(|s| keys.contains(&(s.source.clone(), s.url().to_string())))
                .all(|s| s.categories.contains(&cat_id));
            store.edit_series(cx, |series| {
                for s in series {
                    if keys.contains(&(s.source.clone(), s.url().to_string())) {
                        if all_have {
                            s.categories.retain(|c| *c != cat_id);
                        } else if !s.categories.contains(&cat_id) {
                            s.categories.push(cat_id);
                        }
                    }
                }
            });
        });
        crate::sync::run(self.store.clone(), cx);
        cx.notify();
    }

    fn submit_pin(&mut self, cx: &mut Context<Self>) {
        if self.pin_err == "Verifying…" {
            return;
        }
        let entered = self.pin_input.read(cx).text.clone();
        let expected = self.store.read(cx).prefs().privacy_pin_hash.clone();
        self.pin_err = "Verifying…".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (ok, upgraded) = cx
                .background_executor()
                .spawn(async move {
                    let (ok, needs_rehash) = crate::store::verify_pin(&entered, &expected);
                    let upgraded = (ok && needs_rehash).then(|| crate::security::try_pin_hash(&entered).ok()).flatten();
                    (ok, upgraded)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !this.pin_open {
                    return;
                }
                if ok {
                    if let Some(hash) = upgraded {
                        this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.privacy_pin_hash = hash));
                    }
                    this.pin_open = false;
                    this.pin_err.clear();
                    this.pin_input.update(cx, |i, cx| i.clear(cx));
                    this.show_hidden_cats = true;
                    this.data_gen += 1;
                    this.relayout = true;
                } else {
                    this.pin_err = "Incorrect PIN.".into();
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn unlock_hidden_with_hello(&mut self, hwnd: Option<isize>, cx: &mut Context<Self>) {
        self.pin_err = "Waiting for Windows Hello…".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    crate::security::verify_windows_hello("Unlock hidden categories in KuroYomi", hwnd)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match res {
                    crate::security::HelloResult::Verified => {
                        this.pin_open = false;
                        this.pin_err.clear();
                        this.pin_input.update(cx, |i, cx| i.clear(cx));
                        this.show_hidden_cats = true;
                        this.data_gen += 1;
                        this.relayout = true;
                    }
                    crate::security::HelloResult::Cancelled => this.pin_err.clear(),
                    crate::security::HelloResult::Failed(msg) => this.pin_err = msg,
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle_hidden_cats(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        if self.show_hidden_cats {
            self.show_hidden_cats = false;
            self.selected.clear();
            self.bulk_mode = false;
            self.data_gen += 1;
            self.relayout = true;
            return cx.notify();
        }
        if !self.store.read(cx).prefs().privacy_pin_hash.is_empty() {
            self.pin_open = true;
            self.pin_err.clear();
            if let Some(w) = window {
                self.pin_input.update(cx, |i, cx| i.focus(w, cx));
            }
            cx.notify();
        } else {
            self.show_hidden_cats = true;
            self.data_gen += 1;
            self.relayout = true;
            cx.notify();
        }
    }

    fn bulk_download(&mut self, cx: &mut Context<Self>) {
        let keys = self.selected.clone();
        let jobs: Vec<crate::downloads::Job> = {
            let registry = self.registry.read(cx);
            let store = self.store.read(cx);
            store
                .library()
                .into_iter()
                .filter(|s| {
                    keys.contains(&(s.source.clone(), s.url().to_string()))
                        && store.is_visible(crate::store::Area::Library, s, self.show_hidden_cats)
                })
                .filter_map(|s| {
                    let source = registry.source(&s.source)?;
                    let list = s.visible();
                    let flags = s.read_flags(&list);
                    let title = s.title().to_string();
                    Some(
                        list.into_iter()
                            .zip(flags)
                            .filter(|(_, read)| !*read)
                            .rev()
                            .map(move |(chapter, _)| crate::downloads::Job {
                                source: source.clone(),
                                title: title.clone(),
                                manga: s.manga.clone(),
                                chapter,
                            }),
                    )
                })
                .flatten()
                .collect()
        };
        if !jobs.is_empty() {
            crate::downloads::get(cx).update(cx, |d, cx| d.enqueue(jobs, cx));
        }
        self.clear_bulk(cx);
    }

    fn bulk_update(&mut self, cx: &mut Context<Self>) {
        let keys = self.selected.clone();
        self.clear_bulk(cx);
        self.check_targets(Some(keys), cx);
    }

    fn bulk_migrate(&mut self, cx: &mut Context<Self>) {
        let keys = self.selected.clone();
        let list: Vec<Series> = self
            .store
            .read(cx)
            .library()
            .into_iter()
            .filter(|s| keys.contains(&(s.source.clone(), s.url().to_string())))
            .cloned()
            .collect();
        self.clear_bulk(cx);
        if !list.is_empty() {
            cx.emit(BulkMigrate(list));
        }
    }

    fn bulk_remove(&mut self, cx: &mut Context<Self>) {
        let keys: Vec<(String, String)> = self.selected.iter().cloned().collect();
        self.store.update(cx, |store, cx| {
            for (src, url) in keys {
                store.remove_from_library(&src, &url, cx);
            }
        });
        crate::sync::run(self.store.clone(), cx);
        self.clear_bulk(cx);
    }

    fn open_random(&mut self, cx: &mut Context<Self>) {
        if self.shown.is_empty() {
            return;
        }
        let mut buf = [0u8; 8];
        let _ = getrandom::fill(&mut buf);
        let pick = self.shown[(u64::from_le_bytes(buf) as usize) % self.shown.len()];
        self.open(pick, cx);
    }

    fn set_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        let key = self.filter.cycle(filter);
        self.relayout = true;
        self.store.update(cx, |s, cx| s.edit_view(cx, |p| p.library_filter = key));
        cx.notify();
    }

    fn set_sort(&mut self, sort: Sort, cx: &mut Context<Self>) {
        self.reversed &= self.sort == sort;
        self.sort = sort;
        self.sort_open = false;
        self.relayout = true;
        if sort == Sort::Random {
            self.shuffle = now_ms();
            self.built_view = None;
        }
        self.save_view(cx);
    }

    fn set_display(&mut self, display: Display, cx: &mut Context<Self>) {
        self.display = display;
        self.save_view(cx);
    }

    fn set_card_size(&mut self, size: CardSize, cx: &mut Context<Self>) {
        self.card_size = size;
        self.cards.columns = 0;
        self.save_view(cx);
    }

    pub fn refresh_all(&mut self, cx: &mut Context<Self>) {
        self.run_check(None, true, cx);
    }

    pub fn checking(&self) -> Option<(usize, usize)> {
        self.checking
    }

    pub fn stop_updating(&mut self, cx: &mut Context<Self>) {
        self.cancel_updates(cx);
    }

    pub fn cancel_updates(&mut self, cx: &mut Context<Self>) {
        self.cancel_update.store(true, std::sync::atomic::Ordering::Relaxed);
        cx.notify();
    }

    fn update_category(&mut self, cat_id: i64, cx: &mut Context<Self>) {
        self.update_menu_open = false;
        let keys: BTreeSet<SeriesKey> = self.series[..self.library_len]
            .iter()
            .filter(|s| s.categories.contains(&cat_id) && s.source != crate::local::SOURCE_ID)
            .map(|s| (s.source.clone(), s.url().to_string()))
            .collect();
        if !keys.is_empty() {
            self.check_targets(Some(keys), cx);
        } else {
            cx.notify();
        }
    }

    fn update_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.checking.is_some();
        let open = self.update_menu_open;
        let cats: Vec<(i64, String, usize)> = self
            .shelves
            .iter()
            .map(|c| {
                let n = self.series[..self.library_len]
                    .iter()
                    .filter(|s| s.categories.contains(&c.id) && s.source != crate::local::SOURCE_ID)
                    .count();
                (c.id, c.name.clone(), n)
            })
            .collect();
        let total = self.series[..self.library_len]
            .iter()
            .filter(|s| s.source != crate::local::SOURCE_ID)
            .count();
        let menu = open.then(|| {
            div()
                .id("update-picker-menu")
                .occlude()
                .w(u(240.))
                .max_h(u(320.))
                .overflow_y_scroll()
                .p(u(6.))
                .rounded(u(10.))
                .border_1()
                .border_color(rgb(theme::line()))
                .bg(rgb(theme::surface()))
                .shadow_lg()
                .flex()
                .flex_col()
                .gap(u(2.))
                .child(
                    div()
                        .id("upd-full")
                        .px(u(10.))
                        .py(u(8.))
                        .rounded(u(6.))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_size(u(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .hover(|s| s.bg(rgb(theme::hover())))
                        .child("Full library")
                        .child(div().text_size(u(11.5)).text_color(rgb(theme::muted())).child(total.to_string()))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.update_menu_open = false;
                            this.check_for_updates(cx);
                        })),
                )
                .when(!cats.is_empty(), |d| d.child(div().my(u(4.)).h(px(1.)).bg(rgb(theme::rule()))))
                .children(cats.into_iter().map(|(id, name, n)| {
                    div()
                        .id(("upd-cat", id as usize))
                        .px(u(10.))
                        .py(u(7.))
                        .rounded(u(6.))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_size(u(13.))
                        .hover(|s| s.bg(rgb(theme::hover())))
                        .child(div().truncate().child(name))
                        .child(div().text_size(u(11.5)).text_color(rgb(theme::muted())).child(n.to_string()))
                        .on_click(cx.listener(move |this, _, _, cx| this.update_category(id, cx)))
                }))
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.update_menu_open = false;
                    cx.notify();
                }))
        });
        div()
            .relative()
            .flex()
            .items_center()
            .gap(u(6.))
            .when(busy, |d| {
                d.child(
                    small_button("upd-stop", "Stop", true)
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_updates(cx))),
                )
            })
            .when(!busy, |d| {
                d.child(
                    small_button("upd-menu-btn", "Update ▾", open)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.update_menu_open = !this.update_menu_open;
                            cx.notify();
                        })),
                )
                .children(menu.map(|m| {
                    let panel = gpui::anchored().anchor(gpui::Anchor::TopLeft).snap_to_window_with_margin(u(8.)).child(m);
                    div().absolute().left_0().top(u(36.)).child(gpui::deferred(panel).with_priority(3))
                }))
            })
            .into_any_element()
    }

    pub fn check_for_updates(&mut self, cx: &mut Context<Self>) {
        self.check_targets(None, cx);
    }

    fn check_targets(&mut self, only: Option<BTreeSet<(String, String)>>, cx: &mut Context<Self>) {
        self.run_check(only, false, cx);
    }

    fn run_check(&mut self, only: Option<BTreeSet<SeriesKey>>, automatic: bool, cx: &mut Context<Self>) {
        if self.checking.is_some() {
            return;
        }
        self.errors.begin(only.as_ref());
        self.errors_dirty = true;
        cx.notify();
        let today = now_ms() / forecast::DAY;
        let full = only.is_none();
        let targets: Vec<UpdateTarget> = {
            let registry = self.registry.read(cx);
            let store = self.store.read(cx);
            store
                .all_series()
                .iter()
                .filter(|s| s.in_library && s.source != crate::local::SOURCE_ID)
                .filter(|s| match &only {
                    Some(keys) => keys.contains(&(s.source.clone(), s.url().to_string())),
                    None => store.is_visible(crate::store::Area::Library, s, self.show_hidden_cats) && store.should_update_series(s),
                })
                .filter(|s| !automatic || !store.prefs().smart_updates
                    || forecast::predict(&s.manga, &s.visible(), today).is_none_or(|f| f.due <= today))
                .map(|s| (registry.source_or_saved(&s.source, &s.source_name), s.manga.clone(), s.chapters.clone()))
                .collect()
        };
        if targets.is_empty() {
            return;
        }
        let total = targets.len();
        self.cancel_update.store(false, std::sync::atomic::Ordering::Relaxed);
        let cancel_flag = self.cancel_update.clone();
        self.checking = Some((0, total));
        cx.notify();
        // Run up to 4 sources in parallel while keeping each individual source strictly sequential.
        let mut by_source: HashMap<String, Vec<UpdateTarget>> = std::collections::HashMap::new();
        for t in targets {
            by_source.entry(t.0.id.clone()).or_default().push(t);
        }
        // Start with the largest sources first (Mihon v0.21.3) so long queues finish sooner.
        let mut batches: Vec<Vec<UpdateTarget>> = by_source.into_values().collect();
        batches.sort_by_key(|b| std::cmp::Reverse(b.len()));
        let queues: Arc<std::sync::Mutex<std::collections::VecDeque<Vec<UpdateTarget>>>> =
            Arc::new(std::sync::Mutex::new(batches.into()));
        let done_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let last_notify = Arc::new(std::sync::Mutex::new(Instant::now()));
        let checked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let workers = queues.lock().unwrap_or_else(|e| e.into_inner()).len().clamp(1, 4);
        cx.spawn(async move |this, cx| {
            let mut tasks = Vec::with_capacity(workers);
            for _ in 0..workers {
                let (this, queues, done_count, last_notify) = (this.clone(), queues.clone(), done_count.clone(), last_notify.clone());
                let mut cx = cx.clone();
                let checked = checked.clone();
                let cancel_flag = cancel_flag.clone();
                tasks.push(async move {
                    loop {
                        if cancel_flag.load(std::sync::atomic::Ordering::Relaxed) {
                            break;
                        }
                        let batch = queues.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
                        let Some(batch) = batch else { break };
                        for (idx_in_batch, (source, manga, existing_chapters)) in batch.into_iter().enumerate() {
                            if cancel_flag.load(std::sync::atomic::Ordering::Relaxed) {
                                break;
                            }
                            if idx_in_batch > 0 && source.id != crate::local::SOURCE_ID {
                                cx.background_executor().timer(Duration::from_millis(200)).await;
                            }
                            let result = if source.installed {
                                source.call(&mut cx, "update", json!({
                                    "manga": manga, "chapters": existing_chapters.as_slice(), "needsDetails": false
                                })).await.and_then(|mut v| match v["chapters"].take() {
                                    Value::Array(chapters) => Ok(chapters),
                                    _ => Err("Source returned no chapter list".into()),
                                })
                            } else {
                                Err("Source unavailable. Install its extension or migrate this series.".into())
                            };
                            let done = done_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                            let should_notify = {
                                let mut prev = last_notify.lock().unwrap_or_else(|e| e.into_inner());
                                if done == total || prev.elapsed() >= Duration::from_millis(250) {
                                    *prev = Instant::now();
                                    true
                                } else {
                                    false
                                }
                            };
                            if let Ok(chapters) = result {
                                checked.lock().unwrap_or_else(|e| e.into_inner()).push(LibraryOptions::series_key(&source.id, manga["url"].as_str().unwrap_or_default()));
                                let unchanged = chapters.len() == existing_chapters.len()
                                    && chapters.iter().zip(existing_chapters.iter()).all(|(a, b)| {
                                        a["url"] == b["url"] && a["name"] == b["name"] && a["dateUpload"] == b["dateUpload"]
                                    });
                                let _ = this.update(&mut cx, |this, cx| {
                                    this.checking = Some((done, total));
                                    if should_notify {
                                        cx.notify();
                                    }
                                    if !unchanged {
                                        let new = this.store.update(cx, |store, cx| {
                                            if store.get(&source.id, manga["url"].as_str().unwrap_or_default()).is_none() {
                                                return vec![];
                                            }
                                            let auto = store.prefs().auto_download;
                                            store.update(&source.id, &source.name, &manga, cx, |s| {
                                                let known: HashSet<(String, String)> = s
                                                    .chapters
                                                    .iter()
                                                    .filter_map(|c| {
                                                        let u = c["url"].as_str()?;
                                                        let src = c["_sourceId"].as_str().filter(|x| !x.is_empty()).unwrap_or(&source.id);
                                                        Some((src.to_string(), u.to_string()))
                                                    })
                                                    .collect();
                                                let fresh = if auto && s.in_library && !known.is_empty() {
                                                    chapters
                                                        .iter()
                                                        .filter(|c| {
                                                            c["url"].as_str().is_some_and(|u| {
                                                                !known.contains(&(source.id.clone(), u.to_string()))
                                                            })
                                                        })
                                                        .cloned()
                                                        .collect()
                                                } else {
                                                    vec![]
                                                };
                                                let merged = crate::store::Store::merge_refreshed_chapters(&source.id, &s.chapters, chapters);
                                                s.chapters = Arc::new(merged);
                                                if fresh.is_empty() {
                                                    return vec![];
                                                }
                                                let visible = s.visible();
                                                fresh
                                                    .into_iter()
                                                    .filter(|c: &Value| {
                                                        visible.iter().any(|v| {
                                                            v["url"] == c["url"]
                                                                && v["_sourceId"].as_str().filter(|x| !x.is_empty()).unwrap_or(&source.id) == source.id
                                                        })
                                                    })
                                                    .rev()
                                                    .collect::<Vec<Value>>()
                                            })
                                        });
                                        if !new.is_empty() {
                                            let title = manga["title"].as_str().unwrap_or_default().to_string();
                                            let jobs = new.into_iter().map(|chapter| crate::downloads::Job { source: source.clone(), title: title.clone(), manga: manga.clone(), chapter }).collect();
                                            crate::downloads::get(cx).update(cx, |d, cx| d.enqueue(jobs, cx));
                                        }
                                    }
                                });
                            } else if let Err(message) = result {
                                let _ = this.update(&mut cx, |this, cx| {
                                    this.checking = Some((done, total));
                                    let url = manga["url"].as_str().unwrap_or_default();
                                    if this.store.read(cx).in_library(&source.id, url) {
                                        this.errors.messages.insert((source.id, url.into()), message.chars().take(512).collect());
                                        this.errors_dirty = true;
                                    }
                                    if should_notify {
                                        cx.notify();
                                    }
                                });
                            }
                        }
                    }
                });
            }
            futures::future::join_all(tasks).await;
            let _ = this.update(cx, |this, cx| {
                let keys = std::mem::take(&mut *checked.lock().unwrap_or_else(|e| e.into_inner()));
                let cancelled = cancel_flag.load(std::sync::atomic::Ordering::Relaxed);
                let now = now_ms();
                if !keys.is_empty() {
                    this.store.update(cx, |store, cx| store.edit_prefs(cx, |p| {
                        if full && !cancelled { p.library_options.updated_at = now }
                        for key in keys {
                            p.library_options.times.entry(key).or_default().checked = now;
                        }
                    }));
                }
                this.checking = None;
                this.cancel_update.store(false, std::sync::atomic::Ordering::Relaxed);
                cx.notify();
            });
        })
        .detach();
    }

    fn resume(&mut self, ix: usize, chapter: Option<usize>, cx: &mut Context<Self>) {
        let s = &self.series[ix];
        let source = self.registry.read(cx).source_or_saved(&s.source, &s.source_name);
        let target = match chapter {
            Some(c) => Some((c, 0)),
            None => self.store.read(cx).get(&s.source, s.url()).and_then(|full| full.resume_at(&s.chapters)),
        };
        let Some((index, page)) = target.filter(|_| !s.chapters.is_empty() && source.installed) else {
            return cx.emit(OpenManga { source, manga: s.manga.clone() });
        };
        cx.emit(Resume { source, manga: s.manga.clone(), chapters: s.chapters.clone(), index, page });
    }

    fn open(&mut self, ix: usize, cx: &mut Context<Self>) {
        let s = &self.series[ix];
        let source = self.registry.read(cx).source_or_saved(&s.source, &s.source_name);
        cx.emit(OpenManga { source, manga: s.manga.clone() });
    }

    fn menu(&self, ix: usize, at: Point<Pixels>, cx: &mut Context<Self>) {
        let s = &self.series[ix];
        let source = self.registry.read(cx).source_or_saved(&s.source, &s.source_name);
        crate::menu::show(source, s.manga.clone(), None, at, cx);
    }

    fn cover_of(&mut self, ix: usize, cx: &mut Context<Self>) -> Option<Arc<gpui::RenderImage>> {
        let s = &self.series[ix];
        let custom_cover = self.store.read(cx).override_for(&s.source, s.url())
            .map(|o| o.cover_path.trim())
            .filter(|p| !p.is_empty())
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_file());
        if let Some(path) = custom_cover {
            let key = format!("ovcover:{}", path.display());
            return self.covers.get(&self.cache, Some(Fetch::File(path)), Some(&key), |l: &mut Library| &mut l.covers, cx);
        }
        let source = self.registry.read(cx).source(&s.source);
        let url = s.manga["thumbnailUrl"].as_str().map(str::to_string);
        self.covers.get(&self.cache, source.map(Fetch::Cover), url.as_deref(), |l: &mut Library| &mut l.covers, cx)
    }

    pub fn dial_open(&self, cx: &App) -> bool {
        self.dial.read(cx).is_open()
    }

    pub fn close_errors(&mut self, cx: &mut Context<Self>) -> bool {
        if self.smart_open {
            self.smart_open = false;
            self.smart_err.clear();
            cx.notify();
            return true;
        }
        if self.dupes_open {
            self.dupes_open = false;
            self.dupes_note.clear();
            cx.notify();
            return true;
        }
        if self.pin_open {
            self.pin_open = false;
            self.pin_err.clear();
            cx.notify();
            return true;
        }
        if self.sort_open || self.display_open || self.filter_open || self.update_menu_open || self.bulk_cat_open {
            self.sort_open = false;
            self.display_open = false;
            self.filter_open = false;
            self.update_menu_open = false;
            self.bulk_cat_open = false;
            cx.notify();
            return true;
        }
        if self.bulk_mode {
            self.bulk_mode = false;
            self.selected.clear();
            cx.notify();
            return true;
        }
        if !self.panels.close() && !self.errors.open {
            return false;
        }
        self.errors.open = false;
        cx.notify();
        true
    }

    /// Groups duplicates using union-find over normalized title keys AND shared tracker IDs.
    fn duplicate_groups(&self) -> Vec<(String, String, Vec<usize>)> {
        let n = self.library_len;
        let groups = duplicate_indices_union(&self.series[..n]);
        let mut out: Vec<(String, String, Vec<usize>)> = groups
            .into_iter()
            .map(|indices| {
                let reason = duplicate_reason(&self.series[..n], &indices);
                let key = Series::title_key(self.series[indices[0]].title());
                let key = if key.is_empty() {
                    format!("id:{}:{}", self.series[indices[0]].source, self.series[indices[0]].url())
                } else {
                    format!("{key}:{}:{}", self.series[indices[0]].source, self.series[indices[0]].url())
                };
                (key, reason, indices)
            })
            .collect();
        out.sort_by(|a, b| {
            b.2.len()
                .cmp(&a.2.len())
                .then_with(|| self.series[a.2[0]].title().to_lowercase().cmp(&self.series[b.2[0]].title().to_lowercase()))
        });
        out
    }

    fn dupes_modal(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.dupes_open {
            return None;
        }
        let groups = self.duplicate_groups();
        let total_entries: usize = groups.iter().map(|(_, _, v)| v.len()).sum();
        let cat_names: HashMap<i64, String> = {
            let store = self.store.read(cx);
            let hidden = &store.prefs().hidden_categories;
            store
                .categories()
                .into_iter()
                .filter(|c| !store.hides_category(c.id) && (self.show_hidden_cats || !hidden.contains(&c.id)))
                .map(|c| (c.id, c.name))
                .collect()
        };
        let mut cards: Vec<AnyElement> = Vec::with_capacity(groups.len());
        for (gi, (norm_key, reason, indices)) in groups.iter().enumerate() {
            let entries: Vec<Series> = indices.iter().map(|&i| self.series[i].clone()).collect();
            let dl_counts: Vec<usize> = indices.iter().map(|&i| self.downloads_of(i)).collect();
            let installed_flags: Vec<bool> = {
                let reg = self.registry.read(cx);
                entries.iter().map(|s| reg.source_or_saved(&s.source, &s.source_name).installed).collect()
            };
            let best_idx = Store::best_duplicate_index(&entries, &|src_id| {
                entries.iter().position(|e| e.source == src_id).is_some_and(|p| installed_flags[p])
            }, &dl_counts);
            let default_keep = (entries[best_idx].source.clone(), entries[best_idx].url().to_string());
            let chosen_keep = self
                .dupes_keep
                .get(norm_key)
                .filter(|k| entries.iter().any(|e| e.source == k.0 && e.url() == k.1))
                .cloned()
                .unwrap_or(default_keep);
            let group_title = entries[best_idx].title().to_string();
            let all_keys: Vec<(String, String)> = entries.iter().map(|e| (e.source.clone(), e.url().to_string())).collect();
            let keep_for_merge = chosen_keep.clone();
            let title_for_merge = group_title.clone();
            let mut rows = Vec::with_capacity(entries.len());
            for (ei, &si) in indices.iter().enumerate() {
                let s = &entries[ei];
                let key = (s.source.clone(), s.url().to_string());
                let is_kept = key == chosen_keep;
                let is_best = ei == best_idx;
                let is_installed = installed_flags[ei];
                let dl = dl_counts[ei];
                let read_n = s.chapters.iter().filter(|c| c["url"].as_str().is_some_and(|u| s.marks.get(u) == Some(&true))).count();
                let ch_n = s.chapters.len();
                let track_n = s.tracks.len();
                let cats_txt = if s.categories.is_empty() {
                    "No category".to_string()
                } else {
                    s.categories.iter().filter_map(|id| cat_names.get(id).cloned()).collect::<Vec<_>>().join(", ")
                };
                let thumb = self.cover_of(si, cx);
                let norm_pick = norm_key.clone();
                let pick_key = key.clone();
                let stats_line = format!(
                    "{ch_n} ch · {read_n} read · {dl} dl · {track_n} tracked · {cats_txt}"
                );
                rows.push(
                    div()
                        .id(SharedString::from(format!("dupe-row-{gi}-{ei}")))
                        .p(u(8.))
                        .rounded(u(8.))
                        .bg(rgb(if is_kept { theme::hover() } else { theme::bg() }))
                        .border_1()
                        .border_color(rgb(if is_kept { theme::accent() } else { theme::rule() }))
                        .flex()
                        .items_center()
                        .gap(u(10.))
                        .cursor_pointer()
                        .hover(|st| st.border_color(rgb(if is_kept { theme::accent() } else { theme::line() })))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.dupes_keep.insert(norm_pick.clone(), pick_key.clone());
                            cx.notify();
                        }))
                        .child(
                            div()
                                .flex_none()
                                .size(u(16.))
                                .rounded(u(8.))
                                .border_1()
                                .border_color(rgb(if is_kept { theme::accent() } else { theme::line() }))
                                .bg(rgb(if is_kept { theme::accent() } else { theme::surface() }))
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(is_kept, |d| d.child(div().size(u(6.)).rounded(u(3.)).bg(rgb(theme::on(theme::accent()))))),
                        )
                        .child(crate::covers::cover(thumb, s.title(), 32., 44., 0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(u(2.))
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(u(6.))
                                        .child(div().text_size(u(13.)).font_weight(FontWeight::MEDIUM).text_color(rgb(theme::text())).truncate().child(s.source_name.clone()))
                                        .when(is_best, |d| d.child(crate::ui::badge_count("Best", true)))
                                        .when(!is_installed, |d| d.child(crate::ui::badge_count("Uninstalled", false))),
                                )
                                .child(div().text_size(u(12.)).text_color(rgb(theme::muted())).truncate().child(s.title().to_string()))
                                .child(div().font_family(crate::fonts::mono()).text_size(u(11.)).text_color(rgb(theme::faint())).truncate().child(stats_line)),
                        )
                        .child(
                            crate::ui::action_button_compact(SharedString::from(format!("dupe-open-{gi}-{ei}")), "Open", crate::ui::ButtonTone::Secondary)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.open(si, cx);
                                })),
                        ),
                );
            }
            cards.push(
                div()
                    .p(u(12.))
                    .rounded(u(10.))
                    .bg(rgb(theme::surface()))
                    .border_1()
                    .border_color(rgb(theme::rule()))
                    .flex()
                    .flex_col()
                    .gap(u(8.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(u(8.))
                            .child(div().flex_1().min_w_0().text_size(u(14.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(theme::text())).truncate().child(group_title))
                            .child(crate::ui::badge_count(reason.clone(), false))
                            .child(crate::ui::badge_count(format!("{} entries", entries.len()), false))
                            .child(
                                crate::ui::action_button_compact(SharedString::from(format!("dupe-merge-{gi}")), "Merge & keep", crate::ui::ButtonTone::Primary)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let count = this.store.update(cx, |s, cx| s.merge_duplicate_group(&keep_for_merge, &all_keys, cx));
                                        this.dupes_note = format!("Merged {count} duplicate(s) into kept entry for \"{title_for_merge}\". Downloads were untouched.");
                                        this.relayout = true;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .children(rows)
                    .into_any_element(),
            );
        }

        Some(
            div()
                .id("dupes-modal")
                .absolute()
                .inset_0()
                .bg(theme::scrim(0x90))
                .flex()
                .items_center()
                .justify_center()
                .occlude()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.dupes_open = false;
                    this.dupes_note.clear();
                    cx.notify();
                }))
                .child(
                    div()
                        .id("dupes-panel")
                        .w_full()
                        .max_w(u(780.))
                        .max_h(u(680.))
                        .mx(u(24.))
                        .p(u(20.))
                        .rounded(u(14.))
                        .bg(rgb(theme::bg()))
                        .border_1()
                        .border_color(rgb(theme::line()))
                        .shadow_lg()
                        .flex()
                        .flex_col()
                        .gap(u(12.))
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(u(10.))
                                .child(
                                    div()
                                        .font_family(crate::fonts::display())
                                        .font_weight(FontWeight::EXTRA_BOLD)
                                        .text_size(u(22.))
                                        .text_color(rgb(theme::text()))
                                        .child("DUPLICATES"),
                                )
                                .child(
                                    div()
                                        .font_family(crate::fonts::mono())
                                        .text_size(u(12.))
                                        .text_color(rgb(theme::muted()))
                                        .child(format!("{} groups · {total_entries} entries", groups.len())),
                                )
                                .child(
                                    div()
                                        .id("dupes-close")
                                        .ml_auto()
                                        .cursor_pointer()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.dupes_open = false;
                                            this.dupes_note.clear();
                                            cx.notify();
                                        }))
                                        .child(crate::ui::kbd("Esc")),
                                ),
                        )
                        .child(
                            div()
                                .text_size(u(12.5))
                                .text_color(rgb(theme::muted()))
                                .child("Pick the entry to keep in each group. Read marks, bookmarks, categories, trackers, and newer progress merge by chapter number. Downloads on disk are never deleted."),
                        )
                        .when(!self.dupes_note.is_empty(), |d| {
                            d.child(
                                div()
                                    .px(u(10.))
                                    .py(u(7.))
                                    .rounded(u(8.))
                                    .bg(rgb(theme::surface()))
                                    .border_1()
                                    .border_color(rgb(theme::accent()))
                                    .text_size(u(12.))
                                    .text_color(rgb(theme::accent_text()))
                                    .child(self.dupes_note.clone()),
                            )
                        })
                        .child(
                            div()
                                .id("dupes-scroll")
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .track_scroll(&self.dupes_scroll)
                                .flex()
                                .flex_col()
                                .gap(u(10.))
                                .when(cards.is_empty(), |d| {
                                    d.child(crate::ui::empty_state(
                                        "icons/icon-folder.svg",
                                        "No duplicate titles left",
                                        "Every library entry has a unique normalized title and tracker ID.",
                                        None,
                                    ))
                                })
                                .children(cards),
                        ),
                )
                .into_any_element(),
        )
    }

    fn error_row(&self, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let key = self.key_of(i);
        let s = &self.series[i];
        let message = self.errors.messages.get(&key).cloned().unwrap_or_default();
        let retry_key = key.clone();
        let busy = self.checking.is_some();
        div().h(u(142.)).py(u(10.)).border_b_1().border_color(rgb(theme::rule()))
            .flex().flex_col().gap(u(4.))
            .child(div().truncate().font_weight(FontWeight::SEMIBOLD).child(s.title().to_string()))
            .child(div().truncate().text_size(u(12.)).text_color(rgb(theme::muted())).child(s.source_name.clone()))
            .child(div().id(("failure", i)).text_size(u(13.)).line_height(u(17.)).line_clamp(2)
                .child(message.clone()).tooltip(move |_, cx| cx.new(|_| crate::Tip(message.clone().into())).into()))
            .child(div().mt_auto().flex().gap(u(6.))
                .child(small_button(("retry-update", i), "Retry", true).when(busy, |d| d.opacity(0.45))
                    .on_click(cx.listener(move |this, _, _, cx| this.check_targets(Some([retry_key.clone()].into()), cx))))
                .child(small_button(("move-update", i), "Migrate", false).on_click(cx.listener(move |this, _, _, cx| {
                    this.close_errors(cx);
                    if let Some(series) = this.store.read(cx).get(&key.0, &key.1).cloned() {
                        cx.emit(BulkMigrate(vec![series]));
                    }
                })))
                .child(small_button(("open-update", i), "Open", false).on_click(cx.listener(move |this, _, _, cx| {
                    this.close_errors(cx);
                    this.open(i, cx);
                })))
                .child(small_button(("clear-update", i), "Clear", false).on_click(cx.listener(move |this, _, _, cx| {
                    this.errors.messages.remove(&this.key_of(i));
                    this.errors_dirty = true;
                    cx.notify();
                }))))
            .into_any_element()
    }

    fn error_drawer(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.updates_page || !self.errors.open {
            return None;
        }
        let rows = self.error_rows.clone();
        let empty = rows.is_empty();
        let busy = self.checking.is_some();
        let drawer = div().id("error-drawer").w(u(460.)).max_w_full().h_full().bg(rgb(theme::surface()))
            .shadow_lg().p(u(20.)).flex().flex_col().gap(u(16.))
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(div().flex().items_center().justify_between()
                .child(div().font_weight(FontWeight::SEMIBOLD).text_size(u(18.)).child("Library update errors"))
                .child(small_button("close-errors", "Close", false).on_click(cx.listener(|this, _, _, cx| {
                    this.close_errors(cx);
                }))))
            .when(!empty, |d| d.child(div().flex().gap(u(8.))
                .child(small_button("retry-errors", "Retry all", true).when(busy, |d| d.opacity(0.45))
                    .on_click(cx.listener(|this, _, _, cx| {
                        let keys = this.error_rows.iter().map(|&i| this.key_of(i)).collect();
                        this.check_targets(Some(keys), cx);
                    })))
                .child(small_button("clear-errors", "Clear all", false).on_click(cx.listener(|this, _, _, cx| {
                    this.errors.messages.clear();
                    this.errors_dirty = true;
                    cx.notify();
                })))))
            .when(empty, |d| d.child(if busy { "Checking for updates…" } else { "No errors to show." }))
            .when(!empty, |d| d.child(gpui::uniform_list("update-failures", rows.len(),
                cx.processor(move |this, range: std::ops::Range<usize>, _, cx| range.map(|r| this.error_row(rows[r], cx)).collect::<Vec<_>>())
            ).flex_1()));
        Some(div().id("errors-overlay").absolute().inset_0().occlude().bg(theme::scrim(0x70))
            .flex().justify_end().on_click(cx.listener(|this, _, _, cx| { this.close_errors(cx); }))
            .child(drawer).into_any_element())
    }

    fn refresh_button(&self, id: &'static str, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.checking.is_some();
        let icon = gpui::svg()
            .path("icons/refresh.svg")
            .size(u(15.))
            .text_color(rgb(theme::muted()))
            .group_hover(id, |s| s.text_color(rgb(theme::text())));
        let icon = if busy {
            icon.with_animation("lib-refresh-spin", Animation::new(Duration::from_millis(900)).repeat(), |s, t| {
                s.with_transformation(gpui::Transformation::rotate(gpui::radians(std::f32::consts::TAU * t)))
            })
            .into_any_element()
        } else {
            icon.into_any_element()
        };
        div()
            .id(id)
            .group(id)
            .flex_none()
            .size(u(34.))
            .rounded(u(17.))
            .border_1()
            .border_color(rgb(theme::line()))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|s| s.bg(rgb(theme::surface())))
            .child(icon)
            .tooltip(move |_, cx| cx.new(|_| crate::Tip(if busy { "Stop checking updates" } else { "Update library" }.into())).into())
            .on_click(cx.listener(move |this, _, _, cx| {
                if busy {
                    this.cancel_updates(cx);
                } else {
                    this.check_for_updates(cx);
                }
            }))
            .into_any_element()
    }

    fn item(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        match self.items.get(ix).cloned() {
            Some(Item::Heading) => {
                if self.updates_page {
                    let note = match self.checking {
                        Some((done, total)) => format!("CHECKING {done}/{total}"),
                        None => format!("{} NEW · {} UNREAD", self.library_new_total, self.fresh_total),
                    };
                    let p = self.store.read(cx).prefs();
                    let last = p.library_options.updated_at;
                    let count = self.today_count;
                    let when = if last > 0 { ago(last, now_ms()) } else { "never".into() };
                    let note = format!("{note} · Library last updated {when}");
                    let exclude = !p.show_excluded_updates;
                    return div()
                        .px(u(PAD))
                        .pt(u(crate::ui::TOP_PAD))
                        .pb(u(6.))
                        .flex()
                        .flex_col()
                        .gap(u(12.))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(u(10.))
                                .child(div().flex_1().min_w(u(200.)).child(heading("Updates", note)))
                                .child(crate::ui::badge_count(format!("Today {count}"), count > 0))
                                .child(self.upcoming(cx))
                                .when(!self.error_rows.is_empty(), |d| d.child(
                                    crate::ui::action_button("update-errors", format!("Errors · {}", self.error_rows.len()), crate::ui::ButtonTone::Primary)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.errors.open = true;
                                            cx.notify();
                                        }))
                                ))
                                .child(self.update_picker(cx)),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(u(10.))
                                .child(self.updates_view_switch.render("updates-view", cx.listener(|this, i: &usize, _, cx| {
                                    this.updates_view_switch.pick(*i);
                                    let v = [UpdatesView::Compact, UpdatesView::Cards, UpdatesView::Grouped, UpdatesView::Panorama][*i];
                                    this.updates_view = v;
                                    this.relayout = true;
                                    this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.updates_view = v.key().into()));
                                    cx.notify();
                                })))
                                .child(div().w(px(1.)).h(u(20.)).bg(rgb(theme::rule())))
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(u(6.))
                                        .children([
                                            (UpdatesFilter::All, "All"),
                                            (UpdatesFilter::Unread, "Unread"),
                                            (UpdatesFilter::Started, "Started"),
                                            (UpdatesFilter::Downloaded, "Downloaded"),
                                            (UpdatesFilter::Bookmarked, "Bookmarked"),
                                        ].into_iter().enumerate().map(|(i, (f, label))| {
                                            chip(SharedString::from(format!("upd-f-{label}")), label, self.updates_filter == f).on_click(cx.listener(move |this, _, _, cx| {
                                                this.updates_switch.pick(i);
                                                this.updates_filter = f;
                                                this.relayout = true;
                                                cx.notify();
                                            }))
                                        })),
                                )
                                .child(div().flex_1())
                                .child(
                                    crate::ui::toggle_switch("exclude-groups", exclude, Some("Filter excluded scanlators".into()))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.show_excluded_updates = exclude));
                                            this.relayout = true;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .into_any_element();
                }
                let (series, new) = (0..self.library_len)
                    .filter(|&i| {
                        let s = &self.series[i];
                        !self.is_hidden(s, cx) && self.category.is_none_or(|c| s.categories.contains(&c))
                            && self.group.matches(&self.group_key, s)
                    })
                    .fold((0, 0), |(series, new), i| (series + 1, new + self.stats[i].unread));
                let note = match self.checking {
                    Some((done, total)) => format!("{series} SERIES · CHECKING {done}/{total}"),
                    None => format!("{series} SERIES · {new} NEW"),
                };
                div()
                    .px(u(PAD))
                    .pt(u(crate::ui::TOP_PAD))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(u(12.))
                    .child(div().flex_1().min_w(u(200.)).child(heading("Library", note)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(u(8.))
                            .child(div().w(u(220.)).max_w_full().child(self.search.clone()))
                            .when(!self.shown.is_empty(), |d| {
                                d.child(small_button("lib-random", "Random", false).on_click(cx.listener(|this, _, _, cx| this.open_random(cx))))
                            })
                            .when(self.library_len > 0, |d| {
                                d.child(
                                    small_button("lib-select", if self.bulk_mode { "Done" } else { "Select" }, self.bulk_mode)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if this.bulk_mode {
                                                this.clear_bulk(cx);
                                            } else {
                                                this.bulk_mode = true;
                                                cx.notify();
                                            }
                                        })),
                                )
                            })
                            .child(self.refresh_button("lib-refresh", cx)),
                    )
                    .into_any_element()
            }
            Some(Item::Shelf) => self.shelf(cx),
            Some(Item::Controls) => self.controls(cx),
            Some(Item::NoMatch) => {
                let text = if self.updates_page {
                    if self.updates_filter == UpdatesFilter::All {
                        "No new chapters yet. Series you add to your library show up here when they update."
                    } else {
                        "No updates match this filter."
                    }
                } else {
                    "Nothing here with this filter."
                };
                div()
                    .mx(u(PAD))
                    .mt(u(24.))
                    .p(u(40.))
                    .rounded(u(12.))
                    .border_1()
                    .border_color(rgb(theme::line()))
                    .flex()
                    .justify_center()
                    .text_color(rgb(theme::muted()))
                    .child(text)
                    .into_any_element()
            }
            Some(Item::Line(row)) => self.line(row, cx),
            Some(Item::Empty) => div()
                .px(u(PAD))
                .pt(u(24.))
                .flex()
                .flex_col()
                .items_start()
                .gap_4()
                .child(div().text_color(rgb(theme::muted())).child("Nothing saved yet. Open a series in Browse and add it to your library."))
                .child(pill("go-browse", "Browse sources", true).on_click(cx.listener(|_, _, _, cx| cx.emit(GoBrowse))))
                .into_any_element(),
            Some(Item::Row(row)) => {
                let start = row * self.cols;
                let end = (start + self.cols).min(self.shown.len());
                let cards: Vec<AnyElement> = (start..end).map(|i| self.card(self.shown[i], cx)).collect();
                div().flex().gap(u(GAP)).px(u(PAD)).pt(u(22.)).children(cards).into_any_element()
            }
            Some(Item::Day(i)) => {
                let day = &self.drops[i].day;
                let now = now_ms();
                let label = if *day == crate::manga::ymd(now) {
                    "TODAY".to_string()
                } else if *day == crate::manga::ymd(now - 86_400_000) {
                    "YESTERDAY".to_string()
                } else {
                    day_label(self.drops[i].at)
                };
                div()
                    .px(u(PAD))
                    .pt(u(28.))
                    .pb(u(10.))
                    .font_family(crate::fonts::mono())
                    .text_size(u(11.))
                    .text_color(rgb(theme::faint()))
                    .child(label)
                    .into_any_element()
            }
            Some(Item::Drops(indices)) => {
                let w = self.drop_w;
                let pano = self.updates_view == UpdatesView::Panorama;
                let cards: Vec<AnyElement> = indices
                    .into_iter()
                    .map(|i| {
                        let card = if pano { self.panorama_drop_card(i, w, cx) } else { self.drop_card(i, cx) };
                        div().w(u(w)).flex_none().child(card).into_any_element()
                    })
                    .collect();
                div().w_full().px(u(PAD)).pb(u(12.)).flex().gap(u(12.)).children(cards).into_any_element()
            }
            Some(Item::UpdateRow(u_ix)) => self.update_row(u_ix, cx),
            Some(Item::GroupedDrop(di)) => self.grouped_drop_row(di, cx),
            None => div().into_any_element(),
        }
    }

    fn section_title(text: &'static str) -> impl IntoElement {
        div().font_family(crate::fonts::mono()).text_size(u(13.)).font_weight(FontWeight::MEDIUM).text_color(rgb(theme::muted())).child(text)
    }

    fn page_continue_read(&mut self, dir: i32, cx: &mut Context<Self>) {
        if let Some(slide) = page_shelf(self.shelf_scroll.clone(), dir, cx) {
            self.shelf_anim = Some(slide);
        }
    }

    fn shelf(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let avail = self.width / crate::zoom() - 2. * PAD;
        let n = ((avail + 14.) / 390.).floor().clamp(1., 3.) as usize;
        let w = (avail - 14. * (n - 1) as f32) / n as f32;
        let cards: Vec<AnyElement> = self
            .shelf
            .clone()
            .into_iter()
            .take(CONTINUE_READING_SIZE)
            .map(|ix| {
                let image = self.cover_of(ix, cx);
                let s = &self.series[ix];
                let p = s.progress.clone().unwrap_or_else(|| unreachable!());
                let page = if p.pages == 0 { 0. } else { ((p.page + 1) as f32 / p.pages as f32).min(1.) };
                div()
                    .id(("shelf", ix))
                    .on_mouse_down(MouseButton::Right, cx.listener(move |this, ev: &MouseDownEvent, _, cx| this.menu(ix, ev.position, cx)))
                    .group("shelf-card")
                    .w(u(w))
                    .flex_none()
                    .flex()
                    .gap(u(14.))
                    .p(u(12.))
                    .rounded(u(12.))
                    .border_1()
                    .border_color(rgb(theme::line()))
                    .bg(rgb(theme::surface()))
                    .cursor_pointer()
                    .hover(|d| d.bg(rgb(theme::hover())))
                    .child(
                        div()
                            .id(("shelf-cover", ix))
                            .flex_none()
                            .child(cover(image, s.title(), 74., 106., 0))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open(ix, cx);
                                cx.stop_propagation();
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(u(5.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(u(6.))
                                    .child(
                                        div().flex_1().min_w_0().child(
                                            div()
                                                .id(("shelf-title", ix))
                                                .self_start()
                                                .max_w_full()
                                                .text_size(u(15.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .truncate()
                                                .child(s.title().to_string())
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.open(ix, cx);
                                                    cx.stop_propagation();
                                                })),
                                        ),
                                    )
                                    .child(
                                        crate::remove_history_button(("shelf-rm", ix), "shelf-card", false).on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            let (source, url) = {
                                                let s = &this.series[ix];
                                                (s.source.clone(), s.url().to_string())
                                            };
                                            this.store.update(cx, |store, cx| {
                                                store.remove_from_history(&source, &url, cx);
                                            });
                                        })),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(u(13.))
                                    .text_color(rgb(theme::muted()))
                                    .truncate()
                                    .child(if p.pages > 0 {
                                        format!("{} · page {} of {}", p.chapter_name, p.page + 1, p.pages)
                                    } else {
                                        format!("{} · page {}", p.chapter_name, p.page + 1)
                                    }),
                            )
                            .child(div().flex_1())
                            .child(
                                div().h(u(3.)).rounded(u(2.)).bg(rgb(theme::line())).child(
                                    div().h_full().rounded(u(2.)).w(relative(page)).bg(rgb(theme::accent())),
                                ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .justify_between()
                                    .gap_2()
                                    .font_family(crate::fonts::mono())
                                    .text_size(u(11.))
                                    .text_color(rgb(theme::faint()))
                                    .child(div().truncate().child(s.source_name.clone()))
                                    .child(div().flex_none().child(ago(p.at, now_ms()))),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.resume(ix, None, cx)))
                    .into_any_element()
            })
            .collect();

        let undo_count = self.undo_count;

        let overflows = cards.len() > n;
        div()
            .w_full()
            .px(u(PAD))
            .pt(u(18.))
            .flex()
            .flex_col()
            .gap(u(10.))
            .when(!cards.is_empty(), |d| {
                d.child(Self::section_title("CONTINUE READING")).child(
                    div()
                        .w_full()
                        .relative()
                        .flex()
                        .flex_row()
                        .group("continue-reading")
                        .child(
                            div()
                                .id("continue-reading-scroll")
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .gap(u(14.))
                                .pb(u(6.))
                                .overflow_x_scroll()
                                .restrict_scroll_to_axis()
                                .track_scroll(&self.shelf_scroll)
                                .children(cards),
                        )
                        .when(overflows, |d| {
                            d.child(shelf_arrow(
                                "continue-reading-prev",
                                "‹",
                                true,
                                "continue-reading",
                                cx.listener(move |this, _, _, cx| {
                                    this.page_continue_read(-1, cx);
                                    cx.notify();
                                    cx.stop_propagation();
                                }),
                            ))
                            .child(shelf_arrow(
                                "continue-reading-next",
                                "›",
                                false,
                                "continue-reading",
                                cx.listener(move |this, _, _, cx| {
                                    this.page_continue_read(1, cx);
                                    cx.notify();
                                    cx.stop_propagation();
                                }),
                            ))
                        }),
                )
            })
            .when(undo_count > 0, |d| d.child(crate::history_undo_banner("lib", self.store.clone(), undo_count)))
            .into_any_element()
    }

    fn category_tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut counts: HashMap<i64, usize> = HashMap::new();
        for s in &self.series[..self.library_len] {
            for &id in &s.categories {
                *counts.entry(id).or_default() += 1;
            }
        }
        let all_on = self.category.is_none() && self.dynamic_cat.is_none();
        let all_chip = crate::ui::scope_tab("cat-tab-all", "All", Some(self.library_len), all_on)
            .on_click(cx.listener(|this, _, _, cx| {
                this.category = None;
                this.dynamic_cat = None;
                this.shelf_dirty = true;
                this.relayout = true;
                cx.notify();
            }));
        let show_empty = self.store.read(cx).prefs().show_empty_categories;
        let filtering = !self.query.is_empty() || self.filter.active().next().is_some();
        let tabs = self.shelves.iter().enumerate().filter_map(|(i, c)| {
            let id = c.id;
            let on = self.category == Some(id) && self.dynamic_cat.is_none();
            let n = counts.get(&id).copied().unwrap_or(0);
            if filtering && !show_empty && n == 0 && !on {
                return None;
            }
            Some(crate::ui::scope_tab(SharedString::from(format!("cat-tab-{i}")), c.name.clone(), Some(n), on)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.category = Some(id);
                    this.dynamic_cat = None;
                    this.shelf_dirty = true;
                    this.relayout = true;
                    cx.notify();
                })))
        });
        let smart_cats = self.store.read(cx).prefs().library_options.dynamic_categories.clone();
        let smart_tabs: Vec<AnyElement> = {
            let store = self.store.read(cx);
            smart_cats.into_iter().enumerate().map(|(i, dc)| {
                let on = self.dynamic_cat == Some(dc.id);
                let n = self.series[..self.library_len]
                    .iter()
                    .filter(|s| {
                        let ov = store.override_for(&s.source, s.url());
                        matches_smart_query_ov(s, ov, &dc.query.to_lowercase())
                    })
                    .count();
                let dc_id = dc.id;
                crate::ui::scope_tab(SharedString::from(format!("smart-tab-{i}")), format!("✦ {}", dc.name), Some(n), on)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.category = None;
                        this.dynamic_cat = if on { None } else { Some(dc_id) };
                        this.shelf_dirty = true;
                        this.relayout = true;
                        cx.notify();
                    }))
                    .into_any_element()
            }).collect()
        };
        let has_hidden = !self.store.read(cx).prefs().hidden_categories.is_empty();
        div()
            .id("cat-tabs")
            .w_full()
            .flex()
            .items_center()
            .gap(u(6.))
            .overflow_x_scroll()
            .restrict_scroll_to_axis()
            .track_scroll(&self.cat_scroll)
            .child(all_chip)
            .children(tabs)
            .children(smart_tabs)
            .child(
                chip("cat-smart-add", "+ Smart", self.smart_open)
                    .h(u(30.))
                    .rounded(u(15.))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.smart_err.clear();
                        this.smart_open = true;
                        cx.notify();
                    })),
            )
            .when(has_hidden, |d| {
                d.child(
                    chip("cat-hidden-toggle", if self.show_hidden_cats { "Hide hidden" } else { "Show hidden" }, self.show_hidden_cats)
                        .h(u(30.))
                        .rounded(u(15.))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_hidden_cats(Some(window), cx);
                        })),
                )
            })
            .into_any_element()
    }

    fn controls(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let show_tabs = self.group == Group::Categories && !self.shelves.is_empty();
        let has_hidden = !self.store.read(cx).prefs().hidden_categories.is_empty();
        let top = if show_tabs { Some(self.category_tabs(cx)) } else { None };
        let picker = if show_tabs || self.group != Group::Categories {
            div().into_any_element()
        } else if self.shelves.is_empty() {
            Self::section_title("EVERYTHING").into_any_element()
        } else {
            if let Some((labels, at)) = self.dial_labels.take() {
                self.dial.update(cx, |d, _| d.set(labels, at));
            }
            let hidden_btn = has_hidden.then(|| {
                chip("cat-hidden-dial", if self.show_hidden_cats { "Hidden: shown" } else { "Hidden" }, self.show_hidden_cats)
                    .h(u(32.))
                    .rounded(u(16.))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_hidden_cats(Some(window), cx)))
            });
            div().flex().items_center().gap(u(8.)).child(self.dial.clone()).children(hidden_btn).into_any_element()
        };
        let quick = [Filter::All, Filter::New, Filter::Done].map(|f| {
            let on = self.filter.state(f) != 0;
            chip(SharedString::from(format!("qf-{}", f.key())), self.filter.label(f), on)
                .on_click(cx.listener(move |this, _, _, cx| this.set_filter(f, cx)))
        });
        let dupe_count = self.dupe_count;
        let dupe_chip = (dupe_count > 0 || self.show_dupes).then(|| {
            chip("qf-dupes", format!("Duplicates · {dupe_count}"), self.show_dupes)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.show_dupes = !this.show_dupes;
                    this.relayout = true;
                    cx.notify();
                }))
        });
        div()
            .w_full()
            .px(u(PAD))
            .pt(u(16.))
            .flex()
            .flex_col()
            .gap(u(10.))
            .child(div().flex().flex_wrap().items_center().gap(u(8.))
                .child(div().flex_1().min_w(u(280.)).child(self.group_bar(cx)))
                .when(self.category.is_some(), |d| {
                    d.child(small_button("update-shelf", "Update shelf", false).on_click(cx.listener(|this, _, _, cx| {
                        let Some(cat) = this.category else { return };
                        let keys: BTreeSet<SeriesKey> = this.series[..this.library_len]
                            .iter()
                            .filter(|s| s.categories.contains(&cat) && s.source != crate::local::SOURCE_ID)
                            .map(|s| (s.source.clone(), s.url().to_string()))
                            .collect();
                        if !keys.is_empty() {
                            this.check_targets(Some(keys), cx);
                        }
                    })))
                })
                .child(self.upcoming(cx))
                .child(small_button("batch-add", "Batch add", false).on_click(cx.listener(|this, _, window, cx| {
                    this.open_batch_add(window, cx);
                })))
                .child(small_button("by-source", "Migrate", false).on_click(cx.listener(|this, _, _, cx| {
                    this.panels.migration = true;
                    cx.notify();
                }))))
            .children(top)
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(u(8.))
                    .child(picker)
                    .children(quick)
                    .children(dupe_chip)
                    .child(self.filter_menu(cx))
                    .when(self.filter.active().next().is_some() || !self.query.is_empty(), |d| {
                        d.child(small_button("lib-reset-filters", "Reset", false).h(u(crate::ui::CHIP_H)).on_click(cx.listener(|this, _, _, cx| {
                            this.filter = Filters::parse("");
                            this.query.clear();
                            this.search.update(cx, |i, cx| i.clear(cx));
                            this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.library_filter.clear()));
                            this.relayout = true;
                            cx.notify();
                        })))
                    })
                    .child(
                        div()
                            .ml_auto()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(u(8.))
                            .child(self.direction_button(cx))
                            .child(self.sort_menu(cx))
                            .child(self.display_menu(cx)),
                    ),
            )
            .when(self.show_dupes && dupe_count > 0, |d| {
                let gcount = self.duplicate_groups().len();
                d.child(
                    div()
                        .w_full()
                        .px(u(12.))
                        .py(u(8.))
                        .rounded(u(10.))
                        .bg(rgb(theme::surface()))
                        .border_1()
                        .border_color(rgb(theme::line()))
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(u(10.))
                        .child(
                            div()
                                .text_size(u(12.5))
                                .text_color(rgb(theme::body()))
                                .child(format!("{gcount} duplicate title groups across {dupe_count} library entries.")),
                        )
                        .child(
                            crate::ui::action_button_compact("dupes-compare-btn", "Compare & merge", crate::ui::ButtonTone::Primary)
                                .ml_auto()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.dupes_open = true;
                                    this.dupes_note.clear();
                                    cx.notify();
                                })),
                        ),
                )
            })
            .into_any_element()
    }

    fn filter_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let open = self.filter_open;
        let tracker_statuses = self.store.read(cx).prefs().library_options.tracker_statuses.clone();
        let count = self.filter.active().count() + tracker_statuses.len();
        let filter_or = self.store.read(cx).prefs().library_options.filter_or;
        let extra_on = count > 0 || filter_or;
        let label = match (count > 0, filter_or) {
            (true, true) => format!("Filters (OR) · {count}"),
            (true, false) => format!("Filters · {count}"),
            (false, true) => "Filters (OR)".into(),
            (false, false) => "More filters".into(),
        };
        let button = div()
            .id("lib-filter-btn")
            .h(u(crate::ui::CHIP_H))
            .px(u(12.))
            .rounded(u(crate::ui::CHIP_H / 2.))
            .border_1()
            .border_color(rgb(if extra_on { theme::accent() } else { theme::line() }))
            .flex()
            .items_center()
            .gap(u(6.))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(theme::surface())))
            .text_size(u(12.5))
            .text_color(rgb(if extra_on { theme::accent_text() } else { theme::body() }))
            .child(label)
            .child(
                gpui::svg()
                    .path("icons/chevron.svg")
                    .flex_none()
                    .size(u(12.))
                    .text_color(rgb(theme::muted()))
                    .when(open, |d| d.with_transformation(gpui::Transformation::rotate(gpui::radians(std::f32::consts::PI)))),
            )
            .on_click(cx.listener(|this, _, _, cx| {
                let just_closed = this.filter_closed.is_some_and(|t| t.elapsed() < Duration::from_millis(300));
                this.filter_open = !this.filter_open && !just_closed;
                this.sort_open = false;
                this.display_open = false;
                cx.notify();
            }));
        let current = self.filter;
        let items = Filter::ALL.map(|f| {
            let on = current.state(f) != 0;
            div()
                .id(SharedString::from(format!("mf-{}", f.key())))
                .px(u(12.))
                .py(u(7.))
                .rounded(u(7.))
                .text_size(u(13.))
                .cursor_pointer()
                .text_color(rgb(if on { theme::accent_text() } else { theme::body() }))
                .when(on, |d| d.bg(rgb(theme::hover())))
                .hover(|d| d.bg(rgb(theme::hover())).text_color(rgb(if on { theme::accent_text() } else { theme::text() })))
                .child(current.label(f))
                .on_click(cx.listener(move |this, _, _, cx| this.set_filter(f, cx)))
        });
        let panel = div()
            .id("lib-filter-menu")
            .max_h(u(465.))
            .overflow_y_scroll()
            .mt(u(6.))
            .w(u(196.))
            .p(u(6.))
            .rounded(u(10.))
            .border_1()
            .border_color(rgb(theme::line()))
            .bg(rgb(theme::surface()))
            .shadow_lg()
            .occlude()
            .child(
                div()
                    .px(u(6.))
                    .pb(u(6.))
                    .mb(u(4.))
                    .border_b_1()
                    .border_color(rgb(theme::rule()))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(u(6.))
                    .child(
                        div()
                            .flex()
                            .gap(u(4.))
                            .child(crate::ui::filter_chip_compact("flt-and", "AND", !filter_or).on_click(cx.listener(|this, _, _, cx| {
                                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.library_options.filter_or = false));
                                this.relayout = true;
                                cx.notify();
                            })))
                            .child(crate::ui::filter_chip_compact("flt-or", "OR", filter_or).on_click(cx.listener(|this, _, _, cx| {
                                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.library_options.filter_or = true));
                                this.relayout = true;
                                cx.notify();
                            }))),
                    )
                    .child(
                        div()
                            .id("flt-reset")
                            .px(u(6.))
                            .py(u(3.))
                            .rounded(u(5.))
                            .text_size(u(11.))
                            .text_color(rgb(theme::accent_text()))
                            .cursor_pointer()
                            .hover(|d| d.bg(rgb(theme::hover())))
                            .child("Reset")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.filter = Filters::parse("");
                                this.query.clear();
                                this.search.update(cx, |i, cx| i.clear(cx));
                                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| {
                                    p.library_filter.clear();
                                    p.library_options.filter_or = false;
                                    p.library_options.tracker_statuses.clear();
                                }));
                                this.relayout = true;
                                cx.notify();
                            })),
                    ),
            )
            .child(div().px(u(10.)).py(u(5.)).text_size(u(11.)).text_color(rgb(theme::muted())).child("+ Include   − Exclude"))
            .children(items)
            .child(
                div()
                    .mt(u(6.))
                    .pt(u(6.))
                    .px(u(6.))
                    .border_t_1()
                    .border_color(rgb(theme::rule()))
                    .flex()
                    .flex_col()
                    .gap(u(5.))
                    .child(div().px(u(4.)).text_size(u(10.5)).font_family(crate::fonts::mono()).text_color(rgb(theme::faint())).child("TRACKER STATUS"))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(u(4.))
                            .children([
                                (1i64, "Reading"),
                                (5, "Plan to read"),
                                (2, "Completed"),
                                (3, "On hold"),
                                (4, "Dropped"),
                            ].into_iter().map(|(bucket, lbl)| {
                                let on = tracker_statuses.contains(&bucket);
                                crate::ui::filter_chip_compact(SharedString::from(format!("tr-st-{bucket}")), lbl, on)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.store.update(cx, |s, cx| {
                                            s.edit_prefs(cx, |p| {
                                                let list = &mut p.library_options.tracker_statuses;
                                                if let Some(pos) = list.iter().position(|x| *x == bucket) {
                                                    list.remove(pos);
                                                } else {
                                                    list.push(bucket);
                                                    list.sort();
                                                }
                                            });
                                        });
                                        this.relayout = true;
                                        cx.notify();
                                    }))
                            })),
                    ),
            )
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.filter_open = false;
                this.filter_closed = Some(Instant::now());
                cx.notify();
            }));
        div()
            .flex_none()
            .relative()
            .child(button)
            .when(open, |d| {
                let panel = gpui::anchored().anchor(gpui::Anchor::TopLeft).snap_to_window_with_margin(u(8.)).child(panel);
                d.child(div().absolute().left_0().top(u(36.)).child(gpui::deferred(panel).with_priority(2)))
            })
            .into_any_element()
    }

    fn direction_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("sort-direction")
            .h(u(crate::ui::CHIP_H))
            .px(u(12.))
            .flex_none()
            .rounded(u(crate::ui::CHIP_H / 2.))
            .border_1()
            .border_color(rgb(theme::line()))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|s| s.bg(rgb(theme::surface())))
            .text_size(u(12.5))
            .text_color(rgb(theme::body()))
            .child(self.sort.directions()[usize::from(self.reversed)])
            .on_click(cx.listener(|this, _, _, cx| {
                this.reversed = !this.reversed;
                this.relayout = true;
                this.save_view(cx);
            }))
    }

    fn sort_menu(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let open = self.sort_open;
        let button = div()
            .id("sort")
            .h(u(crate::ui::CHIP_H))
            .w(u(148.))
            .px(u(12.))
            .rounded(u(crate::ui::CHIP_H / 2.))
            .border_1()
            .border_color(rgb(theme::line()))
            .flex()
            .items_center()
            .gap(u(8.))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(theme::surface())))
            .child(div().flex_1().min_w_0().truncate().text_size(u(12.5)).text_color(rgb(theme::body())).child(self.sort.label()))
            .child(
                gpui::svg()
                    .path("icons/chevron.svg")
                    .flex_none()
                    .size(u(12.))
                    .text_color(rgb(theme::muted()))
                    .when(open, |d| d.with_transformation(gpui::Transformation::rotate(gpui::radians(std::f32::consts::PI)))),
            )
            .on_click(cx.listener(|this, _, _, cx| {
                let just_closed = this.sort_closed.is_some_and(|t| t.elapsed() < Duration::from_millis(300));
                this.sort_open = !this.sort_open && !just_closed;
                this.display_open = false;
                this.filter_open = false;
                cx.notify();
            }));
        let current = self.sort;
        let items = Sort::ALL.map(|sort| {
            let on = sort == current;
            div()
                .id(sort.label())
                .px(u(12.))
                .py(u(7.))
                .rounded(u(7.))
                .text_size(u(13.))
                .cursor_pointer()
                .text_color(rgb(if on { theme::accent_text() } else { theme::body() }))
                .when(on, |d| d.bg(rgb(theme::hover())))
                .hover(|d| d.bg(rgb(theme::hover())).text_color(rgb(if on { theme::accent_text() } else { theme::text() })))
                .child(sort.label())
                .on_click(cx.listener(move |this, _, _, cx| this.set_sort(sort, cx)))
        });
        let panel = div()
            .id("sort-menu")
            .mt(u(6.))
            .w(u(156.))
            .p(u(5.))
            .rounded(u(10.))
            .border_1()
            .border_color(rgb(theme::line()))
            .bg(rgb(theme::surface()))
            .shadow_lg()
            .occlude()
            .children(items)
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.sort_open = false;
                this.sort_closed = Some(Instant::now());
                cx.notify();
            }));
        div()
            .flex_none()
            .relative()
            .child(button)
            .when(open, |d| {
                let panel = gpui::anchored().anchor(gpui::Anchor::TopRight).snap_to_window_with_margin(u(8.)).child(panel);
                d.child(div().absolute().right_0().top(u(36.)).child(gpui::deferred(panel).with_priority(2)))
            })
            .into_any_element()
    }

    fn display_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let open = self.display_open;
        let button = div()
            .id("display-btn")
            .h(u(crate::ui::CHIP_H))
            .px(u(12.))
            .rounded(u(crate::ui::CHIP_H / 2.))
            .border_1()
            .border_color(rgb(theme::line()))
            .flex()
            .items_center()
            .gap(u(6.))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(theme::surface())))
            .child(gpui::svg().path("icons/layout.svg").size(u(14.)).text_color(rgb(theme::muted())))
            .child(div().text_size(u(12.5)).text_color(rgb(theme::body())).child(self.display.label()))
            .on_click(cx.listener(|this, _, _, cx| {
                let just_closed = this.display_closed.is_some_and(|t| t.elapsed() < Duration::from_millis(300));
                this.display_open = !this.display_open && !just_closed;
                this.sort_open = false;
                this.filter_open = false;
                cx.notify();
            }));
        let current = self.display;
        let size_now = self.card_size;
        let (unread_badge, lang_badge, status_badge, src_badge, dl_badge) = {
            let p = self.store.read(cx).prefs();
            (!p.hide_unread_badge, p.show_lang_badge, p.show_status_badge, p.show_source_badge, p.download_badge)
        };
        let panel = div()
            .id("display-menu")
            .mt(u(4.))
            .w(u(268.))
            .max_h(u(382.))
            .overflow_y_scroll()
            .p(u(10.))
            .rounded(u(10.))
            .border_1()
            .border_color(rgb(theme::line()))
            .bg(rgb(theme::surface()))
            .shadow_lg()
            .occlude()
            .flex()
            .flex_col()
            .gap(u(4.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(u(4.))
                    .child(div().font_family(crate::fonts::mono()).text_size(u(10.5)).text_color(rgb(theme::faint())).child("LAYOUT"))
                    .child(
                        div().flex().flex_wrap().gap(u(4.)).children(Display::ALL.map(|d| {
                            chip(SharedString::from(format!("disp-{}", d.key())), d.label(), d == current)
                                .on_click(cx.listener(move |this, _, _, cx| this.set_display(d, cx)))
                        })),
                    ),
            )
            .when(current != Display::List, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(u(4.))
                        .child(div().font_family(crate::fonts::mono()).text_size(u(10.5)).text_color(rgb(theme::faint())).child("CARD SIZE"))
                        .child(
                            div().flex().flex_wrap().gap(u(4.)).children(CardSize::ALL.map(|sz| {
                                chip(SharedString::from(format!("cs-{}", sz.key())), sz.label(), sz == size_now)
                                    .on_click(cx.listener(move |this, _, _, cx| this.set_card_size(sz, cx)))
                            })),
                        ),
                )
            })
            .child(
                div()
                    .pt(u(6.))
                    .border_t_1()
                    .border_color(rgb(theme::rule()))
                    .flex()
                    .flex_col()
                    .gap(u(4.))
                    .child(div().font_family(crate::fonts::mono()).text_size(u(10.5)).text_color(rgb(theme::faint())).child("COVER BADGES"))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(u(4.))
                            .child(chip("opt-unread-badge", if unread_badge { "✓ Unread" } else { "Unread" }, unread_badge).on_click(cx.listener(|this, _, _, cx| {
                                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.hide_unread_badge = !p.hide_unread_badge));
                                cx.notify();
                            })))
                            .child(chip("opt-dl-badge", if dl_badge { "✓ Downloads" } else { "Downloads" }, dl_badge).on_click(cx.listener(|this, _, _, cx| {
                                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.download_badge = !p.download_badge));
                                cx.notify();
                            })))
                            .child(chip("opt-src-badge", if src_badge { "✓ Source" } else { "Source" }, src_badge).on_click(cx.listener(|this, _, _, cx| {
                                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.show_source_badge = !p.show_source_badge));
                                cx.notify();
                            })))
                            .child(chip("opt-lang-badge", if lang_badge { "✓ Lang" } else { "Lang" }, lang_badge).on_click(cx.listener(|this, _, _, cx| {
                                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.show_lang_badge = !p.show_lang_badge));
                                cx.notify();
                            })))
                            .child(chip("opt-status-badge", if status_badge { "✓ Status" } else { "Status" }, status_badge).on_click(cx.listener(|this, _, _, cx| {
                                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.show_status_badge = !p.show_status_badge));
                                cx.notify();
                            }))),
                    ),
            )
            .child(self.card_options(cx))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.display_open = false;
                this.display_closed = Some(Instant::now());
                cx.notify();
            }));
        div()
            .flex_none()
            .relative()
            .child(button)
            .when(open, |d| {
                let panel = gpui::anchored().anchor(gpui::Anchor::TopRight).snap_to_window_with_margin(u(8.)).child(panel);
                d.child(div().absolute().right_0().top(u(36.)).child(gpui::deferred(panel).with_priority(2)))
            })
            .into_any_element()
    }

    fn bulk_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.bulk_mode {
            return None;
        }
        let n = self.selected.len();
        let all_cats = self.store.read(cx).categories();
        let cat_menu = self.bulk_cat_open.then(|| {
            let rows = all_cats.into_iter().map(|c| {
                let id = c.id;
                div()
                    .id(("bulk-cat", id as usize))
                    .px(u(12.))
                    .py(u(7.))
                    .rounded(u(6.))
                    .text_size(u(13.))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(theme::hover())))
                    .child(c.name)
                    .on_click(cx.listener(move |this, _, _, cx| this.bulk_toggle_category(id, cx)))
            });
            div()
                .id("bulk-cat-panel")
                .occlude()
                .absolute()
                .bottom(u(54.))
                .left(u(160.))
                .w(u(220.))
                .max_h(u(280.))
                .overflow_y_scroll()
                .p(u(5.))
                .rounded(u(10.))
                .border_1()
                .border_color(rgb(theme::line()))
                .bg(rgb(theme::surface()))
                .shadow_lg()
                .children(rows)
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.bulk_cat_open = false;
                    cx.notify();
                }))
        });
        let has_sel = n > 0;
        let has_cats = !self.store.read(cx).categories().is_empty();
        Some(
            div()
                .absolute()
                .bottom(u(22.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    div()
                        .id("bulk-bar")
                        .relative()
                        .occlude()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(u(8.))
                        .px(u(14.))
                        .py(u(10.))
                        .rounded(u(26.))
                        .border_1()
                        .border_color(rgb(theme::line()))
                        .bg(rgb(theme::surface()))
                        .shadow_lg()
                        .child(div().px(u(6.)).font_family(crate::fonts::mono()).text_size(u(12.)).text_color(rgb(theme::text())).child(format!("{n} selected")))
                        .child(small_button("bulk-all", "Select all", false).on_click(cx.listener(|this, _, _, cx| {
                            for i in this.shown.clone() {
                                this.selected.insert(this.key_of(i));
                            }
                            cx.notify();
                        })))
                        .child(small_button("bulk-invert", "Invert", false).on_click(cx.listener(|this, _, _, cx| {
                            for i in this.shown.clone() {
                                let k = this.key_of(i);
                                if !this.selected.remove(&k) {
                                    this.selected.insert(k);
                                }
                            }
                            cx.notify();
                        })))
                        .when(has_sel, |d| {
                            d.child(small_button("bulk-read", "Mark read", false).on_click(cx.listener(|this, _, _, cx| this.bulk_mark(true, cx))))
                                .child(small_button("bulk-unread", "Mark unread", false).on_click(cx.listener(|this, _, _, cx| this.bulk_mark(false, cx))))
                                .child(small_button("bulk-dl", "Download", false).on_click(cx.listener(|this, _, _, cx| this.bulk_download(cx))))
                                .child({
                                    let armed = self.bulk_confirm == Some("del-dl");
                                    small_button("bulk-del-dl", if armed { "Confirm del dl?" } else { "Delete dl" }, armed).on_click(cx.listener(|this, _, _, cx| {
                                        if this.bulk_confirm != Some("del-dl") {
                                            this.bulk_confirm = Some("del-dl");
                                            cx.notify();
                                            return;
                                        }
                                        this.bulk_confirm = None;
                                        this.bulk_delete_downloads(cx);
                                    }))
                                })
                                .child({
                                    let armed = self.bulk_confirm == Some("reset-info");
                                    small_button("bulk-reset-info", if armed { "Confirm reset?" } else { "Reset info" }, armed).on_click(cx.listener(|this, _, _, cx| {
                                        if this.bulk_confirm != Some("reset-info") {
                                            this.bulk_confirm = Some("reset-info");
                                            cx.notify();
                                            return;
                                        }
                                        this.bulk_confirm = None;
                                        this.bulk_reset_info(cx);
                                    }))
                                })
                                .child(small_button("bulk-upd", "Update", false).on_click(cx.listener(|this, _, _, cx| this.bulk_update(cx))))
                                .child(small_button("bulk-mig", "Migrate", false).on_click(cx.listener(|this, _, _, cx| this.bulk_migrate(cx))))
                                .when(n >= 2, |d| {
                                    let armed = self.bulk_confirm == Some("merge");
                                    d.child(small_button("bulk-merge", if armed { "Confirm merge?" } else { "Merge" }, armed).on_click(cx.listener(|this, _, _, cx| {
                                        if this.bulk_confirm != Some("merge") {
                                            this.bulk_confirm = Some("merge");
                                            cx.notify();
                                            return;
                                        }
                                        this.bulk_confirm = None;
                                        this.bulk_merge(cx);
                                    })))
                                })
                                .when(has_cats, |d| {
                                    d.child(small_button("bulk-cats", "Categories", self.bulk_cat_open).on_click(cx.listener(|this, _, _, cx| {
                                        this.bulk_cat_open = !this.bulk_cat_open;
                                        cx.notify();
                                    })))
                                })
                                .child({
                                    let armed = self.bulk_confirm == Some("remove");
                                    small_button("bulk-rm", if armed { "Confirm remove?" } else { "Remove" }, true).on_click(cx.listener(|this, _, _, cx| {
                                        if this.bulk_confirm != Some("remove") {
                                            this.bulk_confirm = Some("remove");
                                            cx.notify();
                                            return;
                                        }
                                        this.bulk_confirm = None;
                                        this.bulk_remove(cx);
                                    }))
                                })
                        })
                        .child(small_button("bulk-cancel", "Done", false).on_click(cx.listener(|this, _, _, cx| this.clear_bulk(cx))))
                        .children(cat_menu),
                )
                .into_any_element(),
        )
    }

    fn line(&mut self, row: usize, cx: &mut Context<Self>) -> AnyElement {
        let i = self.shown[row];
        let image = self.cover_of(i, cx);
        let badge_on = self.store.read(cx).prefs().download_badge;
        let on_disk = self.downloads_of(i);
        let selected = self.is_selected(i);
        let bulk = self.bulk_mode;
        let s = &self.series[i];
        let chapter = s.progress.as_ref().map_or_else(|| format!("{} chapters", s.chapters.len()), |p| p.chapter_name.clone());
        let when = s.progress.as_ref().map_or(String::new(), |p| ago(p.at, now_ms()));
        let (count, word) = self.count_of(i);
        let row = div()
            .id(("line", i))
            .px(u(8.))
            .py(u(8.))
            .flex()
            .items_center()
            .gap(u(14.))
            .border_b_1()
            .border_color(rgb(theme::rule()))
            .when(selected, |d| d.bg(rgb(theme::wash())))
            .cursor_pointer()
            .hover(|d| d.bg(rgb(if selected { theme::wash() } else { theme::surface() })))
            .when(bulk, |d| d.child(select_box(selected)))
            .child(div().flex_none().child(cover(image, "", 40., 56., 0)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(div().font_weight(FontWeight::MEDIUM).truncate().child(s.title().to_string()))
                    .when(!self.cards.hide_subtitle, |d| d.child(div().text_size(u(13.)).text_color(rgb(theme::muted())).truncate().child(chapter))),
            )
            .child(div().w(u(150.)).flex_none().truncate().text_size(u(13.)).text_color(rgb(theme::muted())).child(s.source_name.clone()))
            .child(div().w(u(105.)).flex_none().text_size(u(13.)).text_color(rgb(theme::muted())).child(when))
            .children(badge_on.then(|| {
                let column = div().w(u(56.)).flex_none().flex().items_center().justify_end().gap(u(4.)).font_family(crate::fonts::mono()).text_size(u(12.)).text_color(rgb(theme::muted()));
                column.when(on_disk > 0, |d| d.child(download_icon(theme::muted())).child(on_disk.to_string()))
            }))
            .child(
                div()
                    .w(u(86.))
                    .flex_none()
                    .flex()
                    .justify_end()
                    .font_family(crate::fonts::mono())
                    .text_size(u(12.))
                    .text_color(rgb(theme::accent_text()))
                    .map(|d| if count > 0 { d.child(format!("{count} {word}")) } else { d.child(crate::check(16., theme::accent_text())) }),
            )
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                if !this.bulk_mode {
                    this.menu(i, ev.position, cx);
                }
            }))
            .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, _, cx| {
                if this.bulk_mode {
                    this.toggle_selected(i, ev.modifiers().shift, cx);
                } else {
                    this.open(i, cx);
                }
            }));
        div().w_full().px(u(PAD)).child(row).into_any_element()
    }

    fn count_of(&self, i: usize) -> (usize, &'static str) {
        match self.sort {
            Sort::Unread => (self.stats[i].not_read, "unread"),
            _ => (self.stats[i].unread, "new"),
        }
    }

    pub fn invalidate_downloads(&mut self) {
        self.disk_scan = None;
        self.disk_dirty = true;
        self.on_disk.clear();
        self.built_view = None;
    }

    fn scan_downloads(&mut self, cx: &mut Context<Self>) {
        if !self.disk_dirty || self.disk_scan.is_some() { return }
        let needed = if self.updates_page {
            self.updates_filter == UpdatesFilter::Downloaded
        } else {
            self.filter.state(Filter::Downloaded) != 0 || self.store.read(cx).prefs().download_badge
        };
        if !needed { return }
        self.disk_dirty = false;
        let registry = self.registry.read(cx);
        let pending: Vec<_> = self.series[..self.library_len].iter().filter_map(|s| {
            let key = (s.source.clone(), s.title().to_owned());
            (!self.on_disk.contains_key(&key)).then(|| (key, registry.source_or_saved(&s.source, &s.source_name)))
        }).collect();
        if pending.is_empty() { return }
        self.disk_scan = Some(cx.spawn(async move |this, cx| {
            let entries = cx.background_executor().spawn(async move {
                pending.into_iter().map(|(key, source)| {
                    let files = crate::downloads::downloaded(&source, &key.1);
                    (key, files)
                }).collect::<Vec<_>>()
            }).await;
            let _ = this.update(cx, |this, cx| {
                this.on_disk.extend(entries);
                this.disk_scan = None;
                this.built_view = None;
                this.relayout = true;
                cx.notify();
            });
        }));
    }

    fn downloads_of(&self, i: usize) -> usize {
        let s = &self.series[i];
        self.on_disk.get(&(s.source.clone(), s.title().into())).map_or(0, HashSet::len)
    }

    fn on_disk(&self, s: &Series, ci: usize) -> bool {
        self.on_disk.get(&(s.source.clone(), s.title().into()))
            .is_some_and(|files| files.contains(&crate::downloads::chapter_name(&s.chapters[ci])))
    }

    fn source_badge(&mut self, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let s = &self.series[i];
        let registry = self.registry.read(cx);
        let url = registry.sources.iter().find(|src| src.id == s.source).and_then(|src| registry.icon_url(&src.pkg)).map(str::to_string);
        let name = s.source_name.clone();
        let icon = self.covers.get(&self.cache, Some(Fetch::Icon), url.as_deref(), |l: &mut Library| &mut l.covers, cx);
        div().id(("source-icon", i)).absolute().top(u(8.)).right(u(8.)).size(u(26.))
            .rounded_full().overflow_hidden().bg(rgb(theme::surface())).shadow_sm()
            .border_1().border_color(theme::with_alpha(theme::text(), 0x28))
            .flex().items_center().justify_center()
            .map(|d| match icon {
                Some(image) => d.child(gpui::img(image).size(u(20.)).object_fit(gpui::ObjectFit::Contain)),
                None => d.text_size(u(12.)).font_weight(FontWeight::BOLD).text_color(rgb(theme::accent_text()))
                    .child(name.chars().next().unwrap_or('?').to_uppercase().to_string()),
            })
            .tooltip(move |_, cx| cx.new(|_| crate::Tip(name.clone().into())).into())
            .into_any_element()
    }

    fn card(&mut self, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let image = self.cover_of(i, cx);
        let (badge_on, show_source, hide_unread, show_lang, show_status) = {
            let p = self.store.read(cx).prefs();
            (p.download_badge, p.show_source_badge, p.hide_unread_badge, p.show_lang_badge, p.show_status_badge)
        };
        let on_disk = if badge_on { self.downloads_of(i) } else { 0 };
        let (count, word) = self.count_of(i);
        let icon = show_source.then(|| self.source_badge(i, cx));
        let cover_badge = if hide_unread { 0 } else { count };
        let selected = self.is_selected(i);
        let bulk = self.bulk_mode;
        let display = self.display;
        let s = &self.series[i];
        let st = self.stats[i];
        let title = self.store.read(cx).display_title(&s.source, s.url(), s.title()).to_string();
        let source_name = s.source_name.clone();
        let lang_code = self.registry.read(cx).source_lang(&s.source).filter(|l| !l.is_empty() && *l != "all" && *l != "local").map(str::to_string);
        let status_lbl = match s.manga["status"].as_i64() {
            Some(1) => Some("ONGOING"),
            Some(2) => Some("DONE"),
            Some(5) => Some("CANCEL"),
            Some(6) => Some("HIATUS"),
            _ => None,
        };
        let sub = match count {
            _ if st.caught_up => format!("Caught up · {source_name}"),
            0 => source_name.clone(),
            n => format!("{n} {word} · {source_name}"),
        };
        let card_h = self.card_w * display.aspect();
        let base_cover = cover_with_downloads(image, &title, self.card_w, card_h, cover_badge, on_disk, show_source);
        let art = div()
            .relative()
            .rounded(u(4.))
            .overflow_hidden()
            .when(selected, |d| d.border_2().border_color(rgb(theme::accent())))
            .child(card_cover(base_cover, st.read_fraction, st.caught_up, display == Display::Cover, show_source && (cover_badge > 0 || on_disk > 0)))
            .children(icon)
            .when(((show_lang && lang_code.is_some()) || (show_status && status_lbl.is_some())) && display != Display::Cover, |d| {
                d.child(
                    div()
                        .absolute()
                        .bottom(u(if display == Display::Compact { 32. } else { 8. }))
                        .left(u(8.))
                        .right(u(8.))
                        .flex()
                        .flex_wrap()
                        .gap(u(4.))
                        .when_some(show_lang.then_some(lang_code).flatten(), |d, l| {
                            d.child(div().px(u(5.)).py(u(2.)).rounded(u(4.)).bg(theme::with_alpha(theme::surface(), 0xDD)).font_family(crate::fonts::mono()).text_size(u(9.5)).text_color(rgb(theme::accent_text())).child(l.to_uppercase()))
                        })
                        .when_some(show_status.then_some(status_lbl).flatten(), |d, st_l| {
                            d.child(div().px(u(5.)).py(u(2.)).rounded(u(4.)).bg(theme::with_alpha(theme::surface(), 0xDD)).font_family(crate::fonts::mono()).text_size(u(9.)).text_color(rgb(theme::muted())).child(st_l))
                        }),
                )
            })
            .when(display == Display::Compact, |d| {
                let grad = gpui::linear_gradient(
                    180.,
                    gpui::linear_color_stop(gpui::rgba(0x00000000), 0.),
                    gpui::linear_color_stop(gpui::rgba(0x000000DC), 1.),
                );
                d.child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .h(u(72.))
                        .bg(grad)
                        .flex()
                        .items_end()
                        .p(u(8.))
                        .child(div().w_full().text_size(u(12.5)).font_weight(FontWeight::SEMIBOLD).line_clamp(2).text_color(rgb(0xFAF7F2)).child(title.clone())),
                )
            })
            .when(self.cards.resume_button && !bulk && !s.chapters.is_empty(), |d| {
                d.child(div().absolute().right(u(6.)).bottom(u(if display == Display::Compact { 52. } else { 8. }))
                    .child(div().id(("resume-cover", i)).size(u(30.)).rounded_full().flex().items_center().justify_center()
                        .bg(rgb(theme::accent())).text_color(rgb(theme::on(theme::accent()))).child("▶")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.resume(i, None, cx);
                        }))))
            })
            .when(bulk, |d| {
                d.child(div().absolute().bottom(u(8.)).right(u(8.)).child(select_box(selected)))
            });
        div()
            .id(("lib", i))
            .w(u(self.card_w))
            .flex()
            .flex_col()
            .gap_2()
            .cursor_pointer()
            .child(art)
            .when(display == Display::Comfortable, |d| {
                d.child(div().h(u(36.)).text_size(u(13.5)).line_height(u(18.)).font_weight(FontWeight::MEDIUM).line_clamp(2).text_ellipsis().child(title))
                    .when(!self.cards.hide_subtitle, |d| d.child(div().mt(u(-4.)).text_size(u(12.)).text_color(rgb(theme::faint())).truncate().child(sub)))
            })
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                if !this.bulk_mode {
                    this.menu(i, ev.position, cx);
                }
            }))
            .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, _, cx| {
                if this.bulk_mode {
                    this.toggle_selected(i, ev.modifiers().shift, cx);
                } else {
                    this.open(i, cx);
                }
            }))
            .into_any_element()
    }

    fn mark_update(&self, src: &str, name: &str, manga: &Value, urls: &[String], cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| {
            let duplicates = store.prefs().mark_duplicates_read;
            store.update(src, name, manga, cx, |s| s.mark_chapters(urls, true, duplicates));
        });
    }

    fn update_row(&mut self, u_ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let (si, ci) = self.updates[u_ix];
        let image = self.cover_of(si, cx);
        let s = &self.series[si];
        let read = self.read_flags[&si][ci];
        let ch = &s.chapters[ci];
        let ch_name = ch["name"].as_str().unwrap_or("Chapter").to_string();
        let ch_url = ch["url"].as_str().unwrap_or_default().to_string();
        let when = ch["dateUpload"].as_i64().filter(|d| *d > 0).map(|d| ago(d, now_ms())).unwrap_or_default();
        let title = self.store.read(cx).display_title(&s.source, s.url(), s.title()).to_string();
        let source_name = s.source_name.clone();
        let source_installed = self.registry.read(cx).source(&s.source).is_some();
        div()
            .w_full()
            .px(u(PAD))
            .child(
                div()
                    .id(("upd-row", u_ix))
                    .h(u(48.))
                    .px(u(10.))
                    .flex()
                    .items_center()
                    .gap(u(12.))
                    .border_b_1()
                    .border_color(rgb(theme::rule()))
                    .when(read, |d| d.opacity(0.55))
                    .cursor_pointer()
                    .hover(|d| d.bg(rgb(theme::surface())))
                    .on_mouse_down(MouseButton::Right, cx.listener(move |this, ev: &MouseDownEvent, _, cx| this.menu(si, ev.position, cx)))
                    .child(div().flex_none().size(u(6.)).rounded(u(3.)).bg(rgb(if read { theme::line() } else { theme::accent() })))
                    .child(div().flex_none().child(cover(image, "", 28., 40., 0)))
                    .child(div().w(u(220.)).flex_none().truncate().text_size(u(13.5)).font_weight(FontWeight::SEMIBOLD).child(title))
                    .child(div().flex_1().min_w_0().truncate().text_size(u(13.)).text_color(rgb(theme::body())).child(ch_name))
                    .child(div().w(u(120.)).flex_none().truncate().text_size(u(12.)).text_color(rgb(theme::faint())).child(source_name))
                    .child(div().w(u(84.)).flex_none().font_family(crate::fonts::mono()).text_size(u(11.)).text_color(rgb(theme::faint())).child(when))
                    .when(!read, |d| {
                        let ch_url = ch_url.clone();
                        d.child(small_button(SharedString::from(format!("upd-mk-{u_ix}")), "Read", false).on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            let s = &this.series[si];
                            let (src, sname, manga) = (s.source.clone(), s.source_name.clone(), s.manga.clone());
                            let urls = vec![ch_url.clone()];
                            this.mark_update(&src, &sname, &manga, &urls, cx);
                        })))
                    })
                    .when(source_installed, |d| {
                        d.child(small_button(SharedString::from(format!("upd-dl-{u_ix}")), "↓", false).on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            let s = &this.series[si];
                            let Some(source) = this.registry.read(cx).source(&s.source) else { return };
                            let job = crate::downloads::Job { source, title: s.title().to_string(), manga: s.manga.clone(), chapter: s.chapters[ci].clone() };
                            crate::downloads::get(cx).update(cx, |d, cx| d.enqueue(vec![job], cx));
                        })))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.resume(si, Some(ci), cx))),
            )
            .into_any_element()
    }

    fn grouped_drop_row(&mut self, gi: usize, cx: &mut Context<Self>) -> AnyElement {
        let (si, chapters, latest_at) = self.grouped_drops[gi].clone();
        let image = self.cover_of(si, cx);
        let s = &self.series[si];
        let read = &self.read_flags[&si];
        let fresh: Vec<usize> = chapters.iter().copied().filter(|&ci| !read[ci]).collect();
        let latest = chapters.iter().copied().max_by_key(|&ci| s.chapters[ci]["dateUpload"].as_i64().unwrap_or(0));
        let latest_name = latest.and_then(|ci| s.chapters[ci]["name"].as_str()).unwrap_or("Chapter").to_string();
        let title = self.store.read(cx).display_title(&s.source, s.url(), s.title()).to_string();
        let source_name = s.source_name.clone();
        let date_str = if latest_at > 0 { day_label(latest_at) } else { String::new() };
        let sub = if date_str.is_empty() {
            format!("Latest: {latest_name} · {source_name}")
        } else {
            format!("Latest: {latest_name} · {source_name} · {date_str}")
        };
        let total = chapters.len();
        let fresh_n = fresh.len();
        let dl_chapters = chapters.clone();
        let mark_chapters = fresh.clone();
        let source_installed = self.registry.read(cx).source(&s.source).is_some();
        div()
            .w_full()
            .px(u(PAD))
            .child(
                div()
                    .id(("gdrop", gi))
                    .group("gdrop-row")
                    .h(u(62.))
                    .px(u(12.))
                    .flex()
                    .items_center()
                    .gap(u(14.))
                    .border_b_1()
                    .border_color(rgb(theme::rule()))
                    .when(fresh_n == 0, |d| d.opacity(0.6))
                    .cursor_pointer()
                    .hover(|d| d.bg(rgb(theme::surface())))
                    .on_mouse_down(MouseButton::Right, cx.listener(move |this, ev: &MouseDownEvent, _, cx| this.menu(si, ev.position, cx)))
                    .child(div().flex_none().child(cover(image, "", 36., 50., 0)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(div().font_weight(FontWeight::SEMIBOLD).truncate().child(title))
                            .child(div().text_size(u(12.5)).text_color(rgb(theme::muted())).truncate().child(sub)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(u(6.))
                            .invisible()
                            .group_hover("gdrop-row", |s| s.visible())
                            .when(!mark_chapters.is_empty(), |d| {
                                d.child(small_button(SharedString::from(format!("gd-mk-{gi}")), "Mark read", false).on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    let s = &this.series[si];
                                    let urls: Vec<String> = mark_chapters.iter().filter_map(|&ci| s.chapters[ci]["url"].as_str().map(str::to_string)).collect();
                                    let (src, sname, manga) = (s.source.clone(), s.source_name.clone(), s.manga.clone());
                                    this.mark_update(&src, &sname, &manga, &urls, cx);
                                })))
                            })
                            .when(source_installed, |d| {
                                d.child(small_button(SharedString::from(format!("gd-dl-{gi}")), "Download all", false).on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    let s = &this.series[si];
                                    let Some(source) = this.registry.read(cx).source(&s.source) else { return };
                                    let jobs = dl_chapters.iter().rev().map(|&ci| crate::downloads::Job { source: source.clone(), title: s.title().to_string(), manga: s.manga.clone(), chapter: s.chapters[ci].clone() }).collect();
                                    crate::downloads::get(cx).update(cx, |d, cx| d.enqueue(jobs, cx));
                                })))
                            }),
                    )
                    .child(
                        div()
                            .flex_none()
                            .px(u(9.))
                            .py(u(3.))
                            .rounded(u(10.))
                            .bg(rgb(if fresh_n > 0 { theme::accent() } else { theme::hover() }))
                            .font_family(crate::fonts::mono())
                            .text_size(u(11.))
                            .text_color(rgb(if fresh_n > 0 { theme::on(theme::accent()) } else { theme::muted() }))
                            .child(if fresh_n > 0 { format!("{fresh_n}/{total} unread") } else { format!("{total} read") }),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.open(si, cx))),
            )
            .into_any_element()
    }

    fn panorama_drop_card(&mut self, i: usize, w: f32, cx: &mut Context<Self>) -> AnyElement {
        let si = self.drops[i].series;
        let chapters = self.drops[i].chapters.clone();
        let image = self.cover_of(si, cx);
        let s = &self.series[si];
        let read = &self.read_flags[&si];
        let fresh: Vec<usize> = chapters.iter().copied().filter(|&ci| !read[ci]).collect();
        let open = fresh.iter().max().or(chapters.iter().max()).copied();
        let latest_ch = open.map(|ci| s.chapters[ci]["name"].as_str().unwrap_or("Chapter").to_string()).unwrap_or_default();
        let extra = chapters.len().saturating_sub(1);
        let dl_chapters = chapters.clone();
        let mark_chapters = fresh.clone();
        let source_installed = self.registry.read(cx).source(&s.source).is_some();
        let title = s.title().to_string();
        let src_name = s.source_name.clone();
        let banner_h = (w * 0.56).clamp(130., 210.);
        div()
            .id(("pdrop", i))
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, ev: &MouseDownEvent, _, cx| this.menu(si, ev.position, cx)))
            .flex()
            .flex_col()
            .rounded(u(12.))
            .overflow_hidden()
            .border_1()
            .border_color(rgb(theme::rule()))
            .bg(rgb(theme::surface()))
            .cursor_pointer()
            .hover(|d| d.border_color(rgb(theme::line())))
            .when(fresh.is_empty(), |d| d.opacity(0.68))
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(u(banner_h))
                    .overflow_hidden()
                    .bg(rgb(theme::bg()))
                    .when_some(image, |d, img_data| d.child(gpui::img(img_data).size_full().object_fit(gpui::ObjectFit::Cover)))
                    .child(div().absolute().inset_0().bg(gpui::rgba(0x00000028)))
                    .child(
                        div()
                            .absolute()
                            .top(u(8.))
                            .right(u(8.))
                            .h(u(22.))
                            .px(u(9.))
                            .rounded(u(11.))
                            .flex()
                            .items_center()
                            .bg(rgb(if fresh.is_empty() { theme::surface() } else { theme::accent() }))
                            .font_family(crate::fonts::mono())
                            .text_size(u(10.5))
                            .text_color(rgb(if fresh.is_empty() { theme::faint() } else { theme::on(theme::accent()) }))
                            .child(if fresh.is_empty() { "READ".into() } else { format!("{} NEW", fresh.len()) }),
                    )
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .bottom_0()
                            .px(u(12.))
                            .pt(u(16.))
                            .pb(u(10.))
                            .bg(gpui::rgba(0x0B0B0CCC))
                            .flex()
                            .flex_col()
                            .gap(u(2.))
                            .child(div().truncate().text_size(u(15.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(0xFFFFFF)).child(title))
                            .child(div().truncate().text_size(u(11.5)).text_color(gpui::rgba(0xFFFFFFDD)).child(src_name)),
                    ),
            )
            .child(
                div()
                    .px(u(12.))
                    .py(u(10.))
                    .flex()
                    .items_center()
                    .gap(u(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(u(12.5))
                            .text_color(rgb(theme::body()))
                            .child(if extra > 0 { format!("{latest_ch}  +{extra} more") } else { latest_ch }),
                    )
                    .when(!mark_chapters.is_empty(), |d| {
                        d.child(crate::ui::action_button_compact(SharedString::from(format!("pdrop-mk-{i}")), "Read", crate::ui::ButtonTone::Secondary).on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            let s = &this.series[si];
                            let urls: Vec<String> = mark_chapters.iter().filter_map(|&ci| s.chapters[ci]["url"].as_str().map(str::to_string)).collect();
                            let (src, sn, manga) = (s.source.clone(), s.source_name.clone(), s.manga.clone());
                            this.mark_update(&src, &sn, &manga, &urls, cx);
                        })))
                    })
                    .when(source_installed, |d| {
                        d.child(crate::ui::action_button_compact(SharedString::from(format!("pdrop-dl-{i}")), "DL", crate::ui::ButtonTone::Secondary).on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            let s = &this.series[si];
                            let Some(source) = this.registry.read(cx).source(&s.source) else { return };
                            let jobs = dl_chapters.iter().rev().map(|&ci| crate::downloads::Job {
                                source: source.clone(),
                                title: s.title().to_string(),
                                manga: s.manga.clone(),
                                chapter: s.chapters[ci].clone(),
                            }).collect();
                            crate::downloads::get(cx).update(cx, |d, cx| d.enqueue(jobs, cx));
                        })))
                    }),
            )
            .when_some(open, |d, ci| d.on_click(cx.listener(move |this, _, _, cx| this.resume(si, Some(ci), cx))))
            .into_any_element()
    }

    fn drop_card(&mut self, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let si = self.drops[i].series;
        let chapters = self.drops[i].chapters.clone();
        let image = self.cover_of(si, cx);
        let s = &self.series[si];
        let read = &self.read_flags[&si];
        let is_new = |ci: usize| !read[ci];
        let fresh: Vec<usize> = chapters.iter().copied().filter(|&ci| is_new(ci)).collect();
        let open = fresh.iter().max().or(chapters.iter().max()).copied();
        let shown = 3;
        let lines: Vec<AnyElement> = chapters
            .iter()
            .take(shown)
            .map(|&ci| {
                let new = is_new(ci);
                div()
                    .flex()
                    .items_center()
                    .gap(u(8.))
                    .text_size(u(13.5))
                    .text_color(rgb(if new { theme::body() } else { theme::faint() }))
                    .child(div().flex_none().size(u(5.)).rounded(u(3.)).bg(rgb(if new { theme::accent() } else { theme::line() })))
                    .child(div().min_w_0().truncate().child(s.chapters[ci]["name"].as_str().unwrap_or("Chapter").to_string()))
                    .into_any_element()
            })
            .collect();
        let more = chapters.len().saturating_sub(shown);
        let badge = if fresh.is_empty() {
            div().font_family(crate::fonts::mono()).text_size(u(11.)).text_color(rgb(theme::faint())).child("READ")
        } else {
            div()
                .h(u(22.))
                .px(u(9.))
                .rounded(u(11.))
                .flex()
                .items_center()
                .bg(rgb(theme::accent()))
                .font_family(crate::fonts::mono())
                .text_size(u(11.))
                .text_color(rgb(theme::on(theme::accent())))
                .child(format!("{} NEW", fresh.len()))
        };
        let dl_chapters = chapters.clone();
        let mark_chapters = fresh.clone();
        let source_installed = self.registry.read(cx).source(&s.source).is_some();
        let action_btn = |id: SharedString, icon: &'static str, tip: &'static str| {
            div()
                .id(id)
                .size(u(26.))
                .rounded(u(13.))
                .border_1()
                .border_color(rgb(theme::line()))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|s| s.bg(rgb(theme::hover())))
                .child(gpui::svg().path(icon).size(u(13.)).text_color(rgb(theme::muted())))
                .tooltip(move |_, cx| cx.new(|_| crate::Tip(tip.into())).into())
        };
        let card = div()
            .id(("drop", i))
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, ev: &MouseDownEvent, _, cx| this.menu(si, ev.position, cx)))
            .flex()
            .gap(u(16.))
            .p(u(12.))
            .rounded(u(12.))
            .border_1()
            .border_color(rgb(theme::rule()))
            .cursor_pointer()
            .hover(|d| d.bg(rgb(theme::surface())))
            .when(fresh.is_empty(), |d| d.opacity(0.65))
            .child(div().flex_none().child(cover(image, "", 52., 74., 0)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(u(5.))
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap(u(10.))
                            .child(div().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(s.title().to_string()))
                            .child(div().flex_none().text_size(u(12.)).text_color(rgb(theme::faint())).child(s.source_name.clone())),
                    )
                    .children(lines)
                    .when(more > 0, |d| d.child(div().pl(u(13.)).text_size(u(12.5)).text_color(rgb(theme::faint())).child(format!("+{more} more")))),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .items_end()
                    .gap(u(8.))
                    .child(badge)
                    .child(
                        div()
                            .flex()
                            .gap(u(4.))
                            .when(!mark_chapters.is_empty(), |d| {
                                d.child(action_btn(format!("drop-mark-{i}").into(), "icons/check.svg", "Mark read").on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    let s = &this.series[si];
                                    let urls: Vec<String> = mark_chapters.iter().filter_map(|&ci| s.chapters[ci]["url"].as_str().map(str::to_string)).collect();
                                    let (src, url, manga) = (s.source.clone(), s.source_name.clone(), s.manga.clone());
                                    this.mark_update(&src, &url, &manga, &urls, cx);
                                })))
                            })
                            .when(source_installed, |d| {
                                d.child(action_btn(format!("drop-dl-{i}").into(), "icons/download.svg", "Download").on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    let s = &this.series[si];
                                    let Some(source) = this.registry.read(cx).source(&s.source) else { return };
                                    let title = s.title().to_string();
                                    let jobs = dl_chapters
                                        .iter()
                                        .rev()
                                        .map(|&ci| crate::downloads::Job {
                                            source: source.clone(),
                                            title: title.clone(),
                                            manga: s.manga.clone(),
                                            chapter: s.chapters[ci].clone(),
                                        })
                                        .collect();
                                    crate::downloads::get(cx).update(cx, |d, cx| d.enqueue(jobs, cx));
                                })))
                            }),
                    ),
            )
            .when_some(open, |d, ci| d.on_click(cx.listener(move |this, _, _, cx| this.resume(si, Some(ci), cx))));
        card.h_full().into_any_element()
    }
}

fn select_box(on: bool) -> impl IntoElement {
    div()
        .flex_none()
        .size(u(20.))
        .rounded(u(5.))
        .border_1()
        .border_color(rgb(if on { theme::accent() } else { theme::line() }))
        .bg(rgb(if on { theme::accent() } else { theme::surface() }))
        .flex()
        .items_center()
        .justify_center()
        .when(on, |d| d.child(crate::check(12., theme::on(theme::accent()))))
}

/// "SUN 16 NOV" for a date in milliseconds (local timezone).
pub(crate) fn day_label(ms: i64) -> String {
    day_label_from_ymd(&crate::manga::ymd(ms), crate::manga::local_day(ms))
}

fn day_label_from_ymd(ymd: &str, local_day: i64) -> String {
    const DAYS: [&str; 7] = ["THU", "FRI", "SAT", "SUN", "MON", "TUE", "WED"];
    const MONTHS: [&str; 12] = ["JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC"];
    let mut parts = ymd.rsplitn(3, '-');
    let day = parts.next().unwrap_or("").trim_start_matches('0');
    let month = parts.next().unwrap_or("1").parse::<usize>().unwrap_or(1).clamp(1, 12);
    let idx = local_day.rem_euclid(7) as usize;
    format!("{} {day} {}", DAYS[idx], MONTHS[month - 1])
}

/// A cover with a READING or CAUGHT UP label and a thin progress line along the bottom.
fn card_cover(cover: AnyElement, read: Option<f32>, caught_up: bool, minimal: bool, below_counts: bool) -> impl IntoElement {
    div().relative().child(cover).when_some(read.or(caught_up.then_some(1.)), |d, f| {
        let label = if caught_up { "✓ CAUGHT UP" } else { "READING" };
        let pill_bg = if caught_up { theme::with_alpha(theme::surface(), 0xCC) } else { rgb(theme::accent()) };
        let pill_fg = if caught_up { theme::muted() } else { theme::on(theme::accent()) };
        d.when(caught_up, |d| d.child(div().absolute().inset_0().rounded(u(4.)).bg(theme::with_alpha(theme::bg(), 0x44))))
            .when(!minimal, |d| {
                d.child(
                    div()
                        .absolute()
                        .top(u(if below_counts { 38. } else { 8. }))
                        .left(u(8.))
                        .h(u(22.))
                        .px(u(8.))
                        .rounded(u(11.))
                        .flex()
                        .items_center()
                        .bg(pill_bg)
                        .when(caught_up, |b| b.border_1().border_color(theme::with_alpha(theme::line(), 0xAA)))
                        .font_family(crate::fonts::mono())
                        .text_size(u(9.5))
                        .text_color(rgb(pill_fg))
                        .child(label),
                )
            })
            .child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .h(u(3.))
                    .rounded_b(u(4.))
                    .bg(theme::with_alpha(theme::bg(), 0x80))
                    .child(div().h_full().w(relative(f)).bg(rgb(theme::accent()))),
            )
    })
}

impl Render for Library {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.zoom_seen != crate::zoom() {
            self.zoom_seen = crate::zoom();
            self.list.remeasure();
        }
        let width = crate::content_width(window);
        let (was_width, was_cols) = (self.width, self.cols);
        self.width = width;
        let undo_count = self.store.read(cx).history_undo_count();
        self.undo_count = undo_count;
        let data_key = (self.data_gen, self.updates_page, self.show_hidden_cats);
        let disk = crate::downloads::disk_gen();
        if self.disk_seen != disk {
            self.disk_seen = disk;
            self.invalidate_downloads();
        }
        if self.built_data != Some(data_key) {
            let store = self.store.read(cx);
            let area = if self.updates_page { crate::store::Area::Updates } else { crate::store::Area::Library };
            let hidden_cats = &store.prefs().hidden_categories;
            (self.series, self.stats) = store
                .library()
                .into_iter()
                .filter(|s| store.is_visible(area, s, self.show_hidden_cats))
                .cloned()
                .map(|mut s| {
                    let (stats, visible) = s.stats_and_visible();
                    if !self.updates_page || !store.prefs().show_excluded_updates {
                        s.chapters = Arc::new(visible);
                    }
                    s.hidden_scanlators.clear();
                    s.scanlators_chosen = true;
                    (s, stats)
                })
                .unzip();
            self.library_len = self.series.len();
            // Always compute the Library sidebar badge under Area::Library so viewing Updates never leaks NSFW counts.
            self.library_new_total = if self.updates_page {
                store
                    .library()
                    .into_iter()
                    .filter(|s| store.is_visible(crate::store::Area::Library, s, self.show_hidden_cats))
                    .map(|s| s.stats().unread)
                    .sum()
            } else {
                self.stats.iter().map(|st| st.unread).sum()
            };
            self.dupe_count = duplicate_indices_union(&self.series[..self.library_len])
                .iter()
                .map(Vec::len)
                .sum();
            self.shelves = store
                .categories()
                .into_iter()
                .filter(|c| !store.hides_category(c.id) && (self.show_hidden_cats || !hidden_cats.contains(&c.id)))
                .collect();
            if self.category.is_some_and(|id| !self.shelves.iter().any(|c| c.id == id)) {
                self.category = None;
            }
            if self.updates_page {
                let mut updates: Vec<(usize, usize, i64)> = self
                    .series
                    .iter()
                    .enumerate()
                    .flat_map(|(si, s)| {
                        s.chapters
                            .iter()
                            .enumerate()
                            .filter_map(move |(ci, c)| Some((si, ci, c["dateUpload"].as_i64().filter(|d| *d > 0)?)))
                    })
                    .collect();
                let today = crate::manga::local_day(now_ms());
                self.today_count = updates.iter().filter(|u| crate::manga::local_day(u.2) == today).count();
                if updates.len() > UPDATES {
                    updates.select_nth_unstable_by_key(UPDATES, |u| (-u.2, u.0, u.1));
                    updates.truncate(UPDATES);
                }
                updates.sort_by_key(|u| (-u.2, u.0, u.1));
                self.updates = updates.iter().map(|&(s, c, _)| (s, c)).collect();
                let mut flags_cache: HashMap<usize, Vec<bool>> = HashMap::new();
                self.fresh_total = self
                    .updates
                    .iter()
                    .filter(|(si, ci)| {
                        let flags = flags_cache.entry(*si).or_insert_with(|| self.series[*si].read_flags(&self.series[*si].chapters));
                        !flags[*ci]
                    })
                    .count();
                self.read_flags = flags_cache;
                let mut drops: Vec<Drop> = vec![];
                for (si, ci, at) in updates {
                    let day = crate::manga::ymd(at);
                    match drops.iter_mut().find(|d| d.day == day && d.series == si) {
                        Some(d) => d.chapters.push(ci),
                        None => drops.push(Drop { at, day, series: si, chapters: vec![ci] }),
                    }
                }
                drops.iter_mut().for_each(|d| d.chapters.sort());
                self.drops = drops;
            } else {
                self.read_flags.clear();
                self.updates.clear();
                self.drops.clear();
                self.fresh_total = 0;
            }
            self.shelf_dirty = true;
            self.disk_dirty = true;
            self.predict_releases(cx);
            self.built_data = Some(data_key);
            self.errors_dirty = true;
            self.built_view = None;
        }
        if self.errors_dirty && self.updates_page {
            let count = if self.errors.messages.is_empty() { 0 } else { self.library_len };
            self.error_rows = Arc::new((0..count).filter(|&i| {
                self.errors.messages.contains_key(&self.key_of(i))
            }).collect());
            self.errors_dirty = false;
        }
        if self.shelf_dirty && !self.updates_page {
            self.shelf_dirty = false;
            self.series.truncate(self.library_len);
            let store = self.store.read(cx);
            let reading: Vec<_> = store.history().into_iter()
                .filter(|s| store.is_visible(crate::store::Area::History, s, self.show_hidden_cats))
                .take(CONTINUE_READING_SIZE).collect();
            self.shelf = reading.into_iter().map(|r| {
                self.series.iter().position(|s| s.source == r.source && s.url() == r.url()).unwrap_or_else(|| {
                    let mut extra = r.clone();
                    if !extra.chapters_loaded {
                        extra.chapters = store.chapters_of(r);
                        extra.chapters_loaded = true;
                    }
                    extra.chapters = Arc::new(extra.visible());
                    extra.hidden_scanlators.clear();
                    extra.scanlators_chosen = true;
                    self.series.push(extra);
                    self.series.len() - 1
                })
            }).collect();
        }
        self.scan_downloads(cx);
        self.restore_view(cx);
        let cols = self.cards.columns.min(10);
        (self.cols, self.card_w) = if cols == 0 {
            grid(width, PAD, GAP, self.card_size.width())
        } else {
            let inner = width / crate::zoom() - 2. * PAD - GAP * (cols - 1) as f32;
            (cols, (inner / cols as f32).max(1.))
        };
        let (filter_or, tracker_statuses, smart_query_active) = {
            let opts = &self.store.read(cx).prefs().library_options;
            let sq = self.dynamic_cat.and_then(|id| opts.dynamic_categories.iter().find(|d| d.id == id).map(|d| d.query.to_lowercase()));
            (opts.filter_or, opts.tracker_statuses.clone(), sq)
        };
        let view_key = (self.category, self.dynamic_cat, self.filter, filter_or, tracker_statuses.clone(), self.sort, self.reversed, self.query.clone(), self.updates_filter, self.updates_view, self.show_hidden_cats, self.show_dupes);
        if self.built_view.as_ref() != Some(&view_key) {
            let labels: Vec<String> = std::iter::once("All".to_string()).chain(self.shelves.iter().map(|c| c.name.clone())).collect();
            let at = self.category.and_then(|id| self.shelves.iter().position(|c| c.id == id)).map_or(0, |p| p + 1);
            self.dial_labels = Some((labels, at));
            let q = &self.query;
            let dupe_set: Option<HashSet<usize>> = self.show_dupes.then(|| {
                duplicate_indices_union(&self.series[..self.library_len])
                    .into_iter()
                    .flatten()
                    .collect()
            });
            let mut shown: Vec<usize> = (0..self.library_len)
                .filter(|&i| dupe_set.as_ref().is_none_or(|set| set.contains(&i)))
                .filter(|&i| {
                    let s = &self.series[i];
                    self.category.is_none_or(|o| s.categories.contains(&o)) && self.group.matches(&self.group_key, s)
                })
                .filter(|&i| {
                    let s = &self.series[i];
                    let ov = self.store.read(cx).override_for(&s.source, s.url());
                    smart_query_active.as_deref().is_none_or(|sq| matches_smart_query_ov(s, ov, sq))
                        && matches_smart_query_ov(s, ov, q)
                })
                .filter(|&i| {
                    let active: Vec<_> = self.filter.active().collect();
                    let tr_active = !tracker_statuses.is_empty();
                    if active.is_empty() && !tr_active {
                        return true;
                    }
                    let check = |(f, include): &(Filter, bool)| *include == match f {
                        Filter::All => true,
                        Filter::New => self.stats[i].unread > 0,
                        Filter::Unread => self.stats[i].not_read > 0,
                        Filter::Started => self.series[i].progress.is_some() || self.series[i].marks.values().any(|&read| read),
                        Filter::Done => self.stats[i].caught_up,
                        Filter::Downloaded => self.downloads_of(i) > 0,
                        Filter::Tracked => !self.series[i].tracks.is_empty(),
                        Filter::Ongoing => self.series[i].manga["status"].as_i64() == Some(1),
                        Filter::Bookmarked => !self.series[i].bookmarks.is_empty(),
                        Filter::Categorized => !self.series[i].categories.is_empty(),
                        Filter::Mature => {
                            let prefs = self.store.read(cx).prefs();
                            let series = &self.series[i];
                            prefs.nsfw_sources.contains(&series.source)
                                || series.categories.iter().any(|id| prefs.nsfw_categories.contains(id))
                        },
                        Filter::Completed => matches!(self.series[i].manga["status"].as_i64(), Some(2 | 4)),
                    };
                    let tr_match = self.series[i]
                        .tracks
                        .iter()
                        .filter_map(|t| crate::track::status_bucket(t.tracker, t.status))
                        .any(|b| tracker_statuses.contains(&b));
                    if filter_or {
                        active.iter().any(check) || (tr_active && tr_match)
                    } else {
                        active.iter().all(check) && (!tr_active || tr_match)
                    }
                })
                .collect();
            let latest = |i: usize| self.series[i].chapters.iter().filter_map(|c| c["dateUpload"].as_i64()).max().unwrap_or(0);
            match self.sort {
                Sort::LastRead => {}
                Sort::Total => shown.sort_by_key(|&i| std::cmp::Reverse(self.series[i].chapters.len())),
                Sort::Checked | Sort::Fetched => {
                    let times = &self.store.read(cx).prefs().library_options.times;
                    shown.sort_by_cached_key(|&i| {
                        let s = &self.series[i];
                        let t = times.get(&LibraryOptions::series_key(&s.source, s.url()));
                        std::cmp::Reverse(t.map_or(0, |t| if self.sort == Sort::Checked { t.checked } else { t.fetched }))
                    });
                }
                Sort::TagPriority => {
                    let tags: Vec<String> = self
                        .store
                        .read(cx)
                        .prefs()
                        .tag_sort_tags
                        .split(',')
                        .map(|t| t.trim().to_lowercase())
                        .filter(|t| !t.is_empty())
                        .collect();
                    shown.sort_by_cached_key(|&i| {
                        let s = &self.series[i];
                        let ov_genre = self.store.read(cx).override_for(&s.source, s.url()).map(|o| o.genre.as_str());
                        let score = tag_priority_score(s, ov_genre, &tags);
                        (std::cmp::Reverse(score), s.title().to_lowercase())
                    });
                }
                Sort::Random => shown.sort_by_cached_key(|&i| {
                    let s = &self.series[i];
                    crate::fnv(&format!("{}:{}:{}", s.source, s.url(), self.shuffle))
                }),
                Sort::LatestChapter => shown.sort_by_cached_key(|&i| std::cmp::Reverse(latest(i))),
                Sort::DateAdded => shown.sort_by_key(|&i| std::cmp::Reverse(self.series[i].added_at)),
                Sort::MostNew => shown.sort_by_key(|&i| std::cmp::Reverse(self.stats[i].unread)),
                Sort::Unread => shown.sort_by_key(|&i| std::cmp::Reverse(self.stats[i].not_read)),
                Sort::Title => shown.sort_by_cached_key(|&i| self.series[i].title().to_lowercase()),
            }
            if self.reversed {
                shown.reverse();
                if self.sort == Sort::LatestChapter {
                    shown.sort_by_cached_key(|&i| latest(i) <= 0);
                }
            }
            self.shown = shown;
            self.built_view = Some(view_key);
        }

        let mut items = vec![Item::Heading];
        if self.updates_page {
            if self.updates_view == UpdatesView::Compact {
                let matching: Vec<usize> = (0..self.updates.len())
                    .filter(|&ui| {
                        let (si, ci) = self.updates[ui];
                        let s = &self.series[si];
                        match self.updates_filter {
                            UpdatesFilter::All => true,
                            UpdatesFilter::Unread => !self.read_flags[&si][ci],
                            UpdatesFilter::Started => s.progress.is_some() || s.marks.values().any(|&r| r),
                            UpdatesFilter::Downloaded => self.on_disk(s, ci),
                            UpdatesFilter::Bookmarked => s.chapters[ci]["url"].as_str().is_some_and(|u| s.bookmarks.contains(u)),
                        }
                    })
                    .collect();
                if matching.is_empty() {
                    items.push(Item::NoMatch);
                } else {
                    items.extend(matching.into_iter().map(Item::UpdateRow));
                }
            } else {
                let filtered_drop_indices: Vec<usize> = (0..self.drops.len())
                    .filter(|&i| {
                        let drop = &self.drops[i];
                        let s = &self.series[drop.series];
                        match self.updates_filter {
                            UpdatesFilter::All => true,
                            UpdatesFilter::Unread => {
                                let flags = &self.read_flags[&drop.series];
                                drop.chapters.iter().any(|&ci| !flags[ci])
                            }
                            UpdatesFilter::Started => s.progress.is_some() || s.marks.values().any(|&r| r),
                            UpdatesFilter::Downloaded => drop.chapters.iter().any(|&ci| self.on_disk(s, ci)),
                            UpdatesFilter::Bookmarked => drop.chapters.iter().any(|&ci| {
                                s.chapters[ci]["url"].as_str().is_some_and(|u| s.bookmarks.contains(u))
                            }),
                        }
                    })
                    .collect();
                if filtered_drop_indices.is_empty() {
                    items.push(Item::NoMatch);
                } else if self.updates_view == UpdatesView::Grouped {
                    // Merge all matching drops for the same series so unread/total counts reflect every recent chapter.
                    self.grouped_drops.clear();
                    let mut pos_by_series: HashMap<usize, usize> = HashMap::new();
                    for di in filtered_drop_indices {
                        let drop = &self.drops[di];
                        let entry_pos = *pos_by_series.entry(drop.series).or_insert_with(|| {
                            let idx = self.grouped_drops.len();
                            self.grouped_drops.push((drop.series, vec![], drop.at));
                            idx
                        });
                        let (_, ref mut chs, ref mut latest_at) = self.grouped_drops[entry_pos];
                        if drop.at > *latest_at {
                            *latest_at = drop.at;
                        }
                        for &ci in &drop.chapters {
                            if !chs.contains(&ci) {
                                chs.push(ci);
                            }
                        }
                    }
                    self.grouped_drops.sort_by_key(|&(_, _, at)| std::cmp::Reverse(at));
                    for gi in 0..self.grouped_drops.len() {
                        items.push(Item::GroupedDrop(gi));
                    }
                } else {
                    let avail = self.width / crate::zoom() - 2. * PAD;
                    let cols = ((avail + 12.) / 380.).floor().max(1.) as usize;
                    self.drop_w = (avail - 12. * (cols - 1) as f32) / cols as f32;
                    let mut pos = 0;
                    while pos < filtered_drop_indices.len() {
                        let first = filtered_drop_indices[pos];
                        let day = &self.drops[first].day;
                        let end = pos + filtered_drop_indices[pos..].iter().take_while(|&&di| &self.drops[di].day == day).count();
                        items.push(Item::Day(first));
                        for chunk in filtered_drop_indices[pos..end].chunks(cols) {
                            items.push(Item::Drops(chunk.to_vec()));
                        }
                        pos = end;
                    }
                }
            }
        } else {
            let shape = (!self.shelf.is_empty(), undo_count > 0);
            if self.shelf_shape != shape {
                self.shelf_shape = shape;
                self.list.remeasure();
            }
            if shape.0 || shape.1 {
                items.push(Item::Shelf);
            }
            if self.library_len == 0 {
                items.push(Item::Empty);
            } else {
                items.push(Item::Controls);
                if self.shown.is_empty() {
                    items.push(Item::NoMatch);
                } else if self.display == Display::List {
                    items.extend((0..self.shown.len()).map(Item::Line));
                } else {
                    items.extend((0..self.shown.len().div_ceil(self.cols)).map(Item::Row));
                }
            }
        }
        let keep = items.iter().position(|i| matches!(i, Item::Controls)).map_or(0, |c| c + 1);
        let tall = u(if self.updates_page || self.display == Display::List {
            72.
        } else if matches!(self.display, Display::Comfortable | Display::Panorama) {
            self.card_w * self.display.aspect() + 90.
        } else {
            self.card_w * self.display.aspect() + 24.
        });
        if self.page_seen != self.updates_page {
            self.page_seen = self.updates_page;
            self.list.reset_with_uniform_height(items.len(), tall);
            self.kept = keep;
        }
        if keep > 0 && self.kept > 0 && keep != self.kept {
            self.list.splice(1..self.kept - 1, keep - 2);
            self.kept = keep;
            self.relayout = true;
        }
        let old = self.list.item_count();
        if self.relayout || items.len() != old {
            self.relayout = false;
            let top = self.list.logical_scroll_top();
            if keep == self.kept && keep <= old {
                self.list.splice(keep..old, items.len() - keep);
                self.list = self.list.clone().with_uniform_item_height(tall);
            } else {
                self.list.reset_with_uniform_height(items.len(), tall);
            }
            self.kept = keep;
            if was_width != width && was_width > 0. {
                let mut item_ix = top.item_ix;
                if !self.updates_page && self.display != Display::List && item_ix > keep {
                    item_ix = keep + (item_ix - keep) * was_cols / self.cols;
                }
                self.list.scroll_to(gpui::ListOffset { item_ix, offset_in_item: top.offset_in_item });
            }
        }
        self.items = items;

        let pin_modal = self.pin_open.then(|| {
            div()
                .id("pin-modal")
                .absolute()
                .inset_0()
                .bg(theme::scrim(0x88))
                .flex()
                .items_center()
                .justify_center()
                .occlude()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.pin_open = false;
                    this.pin_err.clear();
                    cx.notify();
                }))
                .child(
                    div()
                        .id("pin-dialog")
                        .w(u(340.))
                        .p(u(20.))
                        .rounded(u(12.))
                        .bg(rgb(theme::surface()))
                        .border_1()
                        .border_color(rgb(theme::line()))
                        .shadow_lg()
                        .flex()
                        .flex_col()
                        .gap(u(12.))
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(div().text_size(u(16.)).font_weight(FontWeight::SEMIBOLD).child("Unlock hidden categories"))
                        .child(self.pin_input.clone())
                        .when(!self.pin_err.is_empty(), |d| d.child(div().text_size(u(12.)).text_color(rgb(theme::accent_text())).child(self.pin_err.clone())))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .justify_end()
                                .gap(u(8.))
                                .when(self.store.read(cx).prefs().app_lock_hello, |d| {
                                    d.child(crate::ui::action_button_compact("pin-hello", "Windows Hello", crate::ui::ButtonTone::Secondary).on_click(cx.listener(|this, _, window, cx| {
                                        let hwnd = crate::security::window_hwnd(window);
                                        this.unlock_hidden_with_hello(hwnd, cx);
                                    })))
                                })
                                .child(crate::ui::action_button_compact("pin-cancel", "Cancel", crate::ui::ButtonTone::Secondary).on_click(cx.listener(|this, _, _, cx| {
                                    this.pin_open = false;
                                    this.pin_err.clear();
                                    cx.notify();
                                })))
                                .child(crate::ui::action_button_compact("pin-unlock", "Unlock", crate::ui::ButtonTone::Primary).on_click(cx.listener(|this, _, _, cx| this.submit_pin(cx)))),
                        ),
                )
        });
        let smart_modal = self.smart_open.then(|| {
            let existing = self.store.read(cx).prefs().library_options.dynamic_categories.clone();
            div()
                .id("smart-modal")
                .absolute()
                .inset_0()
                .bg(theme::scrim(0x88))
                .flex()
                .items_center()
                .justify_center()
                .occlude()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.smart_open = false;
                    cx.notify();
                }))
                .child(
                    div()
                        .id("smart-dialog")
                        .w(u(420.))
                        .p(u(20.))
                        .rounded(u(12.))
                        .bg(rgb(theme::surface()))
                        .border_1()
                        .border_color(rgb(theme::line()))
                        .shadow_lg()
                        .flex()
                        .flex_col()
                        .gap(u(10.))
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(div().text_size(u(16.)).font_weight(FontWeight::SEMIBOLD).child("Dynamic smart categories"))
                        .child(div().text_size(u(12.)).text_color(rgb(theme::muted())).child("Auto-populated shelves using Library query syntax (&&, ||, !, genre:, status:, src:, tracked:, author:)."))
                        .child(div().font_family(crate::fonts::mono()).text_size(u(10.5)).text_color(rgb(theme::faint())).child("NAME"))
                        .child(self.smart_name.clone())
                        .child(div().font_family(crate::fonts::mono()).text_size(u(10.5)).text_color(rgb(theme::faint())).child("QUERY"))
                        .child(self.smart_query.clone())
                        .when(!self.smart_err.is_empty(), |d| d.child(div().text_size(u(12.)).text_color(rgb(theme::accent_text())).child(self.smart_err.clone())))
                        .when(!existing.is_empty(), |d| {
                            d.child(
                                div()
                                    .pt(u(6.))
                                    .border_t_1()
                                    .border_color(rgb(theme::rule()))
                                    .flex()
                                    .flex_col()
                                    .gap(u(6.))
                                    .children(existing.into_iter().map(|dc| {
                                        let del_id = dc.id;
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(u(8.))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .child(div().truncate().text_size(u(13.)).font_weight(FontWeight::MEDIUM).child(format!("✦ {}", dc.name)))
                                                    .child(div().truncate().font_family(crate::fonts::mono()).text_size(u(11.)).text_color(rgb(theme::faint())).child(dc.query)),
                                            )
                                            .child(crate::ui::action_button_compact(SharedString::from(format!("smart-del-{del_id}")), "Delete", crate::ui::ButtonTone::Danger).on_click(cx.listener(move |this, _, _, cx| {
                                                this.store.update(cx, |s, cx| {
                                                    s.edit_prefs(cx, |p| p.library_options.dynamic_categories.retain(|x| x.id != del_id));
                                                });
                                                if this.dynamic_cat == Some(del_id) {
                                                    this.dynamic_cat = None;
                                                }
                                                this.relayout = true;
                                                cx.notify();
                                            })))
                                    })),
                            )
                        })
                        .child(
                            div()
                                .pt(u(4.))
                                .flex()
                                .justify_end()
                                .gap(u(8.))
                                .child(small_button("smart-cancel", "Close", false).on_click(cx.listener(|this, _, _, cx| {
                                    this.smart_open = false;
                                    cx.notify();
                                })))
                                .child(small_button("smart-save", "Add category", true).on_click(cx.listener(|this, _, _, cx| {
                                    let name = this.smart_name.read(cx).text.trim().to_string();
                                    let query = this.smart_query.read(cx).text.trim().to_string();
                                    if name.is_empty() || query.is_empty() {
                                        this.smart_err = "Enter both a name and a query.".into();
                                        return cx.notify();
                                    }
                                    this.smart_err.clear();
                                    let mut created_id = 0;
                                    this.store.update(cx, |s, cx| {
                                        s.edit_prefs(cx, |p| {
                                            let next_id = p.library_options.dynamic_categories.iter().map(|x| x.id).max().unwrap_or(0) + 1;
                                            created_id = next_id;
                                            p.library_options.dynamic_categories.push(crate::store::DynamicCategory { id: next_id, name, query });
                                        });
                                    });
                                    this.smart_name.update(cx, |i, cx| i.clear(cx));
                                    this.smart_query.update(cx, |i, cx| i.clear(cx));
                                    this.category = None;
                                    this.dynamic_cat = Some(created_id);
                                    this.smart_open = false;
                                    this.relayout = true;
                                    cx.notify();
                                }))),
                        ),
                )
        });
        let this = cx.entity();
        div()
            .relative()
            .size_full()
            .pb(u(if self.bulk_mode { 84. } else { 24. }))
            .child(list(self.list.clone(), move |ix, _window, cx| this.update(cx, |this, cx| this.item(ix, cx))).size_full())
            .child(crate::scrollbar("library-list", self.list.clone()))
            .children((!self.updates_page).then(|| self.bulk_bar(cx)).flatten())
            .children(pin_modal)
            .children(smart_modal)
            .children(self.dupes_modal(cx))
            .children(self.error_drawer(cx))
            .children(self.panel(cx))
    }
}

/// Union-find grouping library series by normalized title key OR shared `(tracker > 0, media_id > 0)`.
fn duplicate_indices_union(series: &[Series]) -> Vec<Vec<usize>> {
    let n = series.len();
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(p: &mut [usize], mut x: usize) -> usize {
        while p[x] != x {
            p[x] = p[p[x]];
            x = p[x];
        }
        x
    }
    let union = |p: &mut [usize], a: usize, b: usize| {
        let (ra, rb) = (find(p, a), find(p, b));
        if ra != rb {
            let (lo, hi) = (ra.min(rb), ra.max(rb));
            p[hi] = lo;
        }
    };
    let mut by_title: HashMap<String, usize> = HashMap::new();
    let mut by_track: HashMap<(i64, i64), usize> = HashMap::new();
    for (i, s) in series.iter().enumerate() {
        let key = Series::title_key(s.title());
        if !key.is_empty() {
            if let Some(&prev) = by_title.get(&key) {
                union(&mut parent, prev, i);
            } else {
                by_title.insert(key, i);
            }
        }
        for t in &s.tracks {
            if t.tracker > 0 && t.media_id > 0 {
                let tk = (t.tracker, t.media_id);
                if let Some(&prev) = by_track.get(&tk) {
                    union(&mut parent, prev, i);
                } else {
                    by_track.insert(tk, i);
                }
            }
        }
    }
    let mut groups: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..n {
        groups.entry(find(&mut parent, i)).or_default().push(i);
    }
    groups.into_values().filter(|v| v.len() > 1).collect()
}

fn duplicate_reason(series: &[Series], indices: &[usize]) -> String {
    let mut same_title = false;
    let mut same_track = false;
    let mut titles = HashSet::new();
    let mut tracks = HashSet::new();
    for &i in indices {
        let key = Series::title_key(series[i].title());
        if !key.is_empty() && !titles.insert(key) {
            same_title = true;
        }
        for t in &series[i].tracks {
            if t.tracker > 0 && t.media_id > 0 && !tracks.insert((t.tracker, t.media_id)) {
                same_track = true;
            }
        }
    }
    match (same_title, same_track) {
        (true, true) => "title + tracker".into(),
        (false, true) => "same tracker".into(),
        _ => "same title".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_only_replaces_errors_for_selected_series() {
        let mut errors = UpdateErrors::default();
        let a = ("a".into(), "/same".into());
        let b = ("b".into(), "/same".into());
        errors.messages.insert(a.clone(), "offline".into());
        errors.messages.insert(b.clone(), "missing".into());
        errors.begin(Some(&[a].into()));
        assert_eq!(errors.messages, [(b, "missing".into())].into());
        errors.begin(None);
        assert!(errors.messages.is_empty());
    }

    #[test]
    fn day_label_handles_invalid_and_extreme_ymd_strings() {
        assert_eq!(day_label_from_ymd("2025-11-16", 3), "SUN 16 NOV");
        assert_eq!(day_label_from_ymd("2025-00-01", 0), "THU 1 JAN");
        assert_eq!(day_label_from_ymd("2025-13-05", 6), "WED 5 DEC");
        assert_eq!(day_label_from_ymd("-0001-02-03", 1), "FRI 3 FEB");
        assert_eq!(day_label_from_ymd("", 0), "THU  JAN");
    }

    #[test]
    fn day_labels_name_the_weekday() {
        assert_eq!(day_label(0), "THU 1 JAN");
        assert_eq!(day_label(1_704_067_200_000), "MON 1 JAN");
        assert_eq!(day_label(1_731_715_200_000), "SAT 16 NOV");
    }

    #[test]
    fn filter_sort_display_and_size_round_trip_keys() {
        for f in Filter::ALL {
            assert_eq!(Filter::from_key(f.key()), f);
        }
        for s in Sort::ALL {
            assert_eq!(Sort::from_key(s.key()), s);
        }
        for d in Display::ALL {
            assert_eq!(Display::from_key(d.key()), d);
        }
        for sz in CardSize::ALL {
            assert_eq!(CardSize::from_key(sz.key()), sz);
        }
        assert_eq!(Filter::from_key("nope"), Filter::All);
        assert_eq!(Sort::from_key("nope"), Sort::LastRead);
        assert_eq!(Display::from_key("nope"), Display::Comfortable);
        assert_eq!(CardSize::from_key("nope"), CardSize::Normal);
    }

    #[test]
    fn duplicates_union_groups_by_title_and_tracker_id() {
        let mk = |src: &str, url: &str, title: &str, tid: i64, mid: i64| Series {
            source: src.into(),
            source_name: src.into(),
            manga: serde_json::json!({ "title": title, "url": url }),
            in_library: true,
            added_at: 0,
            chapters: Arc::new(vec![]),
            progress: None,
            hidden_scanlators: vec![],
            scanlators_chosen: false,
            sync: None,
            sync1: None,
            marks: Default::default(),
            bookmarks: Default::default(),
            categories: vec![],
            tracks: if tid > 0 { vec![crate::store::Track { tracker: tid, media_id: mid, ..Default::default() }] } else { vec![] },
            independent_chapters: false,
            history_cleared_at: 0,
            chapter_progress: Default::default(),
            reader: None,
            chapter_count: 0,
            unread_count: 0,
            chapters_loaded: true,
        };
        let list = vec![
            mk("s1", "/a", "Solo Leveling", 2, 105398),
            mk("s2", "/b", "Na Honjaman Level Up", 2, 105398), // different title, same AniList ID
            mk("s3", "/c", "Solo Leveling!", 0, 0),            // same title_key, no tracker
            mk("s4", "/d", "Unique Story", 2, 999),
        ];
        let groups = duplicate_indices_union(&list);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0], vec![0, 1, 2]);
        assert_eq!(duplicate_reason(&list, &groups[0]), "title + tracker");
    }
}
