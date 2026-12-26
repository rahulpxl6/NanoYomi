//! Recently read series grouped by date, with inline search, grid/list layout, and safe clear confirmation.

use crate::browse::OpenManga;
use crate::covers::{CARD_H, CARD_W, Covers, Fetch, cover, grid};
use crate::images::ImageCache;
use crate::input::{InputEvent, TextInput};
use crate::library::Resume;
use crate::registry::Registry;
use crate::segmented::Segmented;
use crate::store::{Series, Store, ago, now_ms};
use crate::{heading, theme, u};
use gpui::{
    AnyElement, AppContext, Context, Entity, EventEmitter, FontWeight, InteractiveElement, IntoElement,
    ListAlignment, ListState, MouseButton, MouseDownEvent, ParentElement, Render,
    StatefulInteractiveElement, Styled, StyledImage, Subscription, Window, div, list, prelude::FluentBuilder, relative, rgb,
};
use std::sync::Arc;
use std::collections::{HashMap, HashSet};
use crate::catalog::{chip, small_button};
use std::time::{Duration, Instant};

const PAD: f32 = crate::ui::PAGE_PAD;
const GAP: f32 = 24.;
const CONFIRM_FOR: Duration = Duration::from_secs(4);

#[derive(Clone, Copy)]
enum Item {
    Day(usize),
    Row(usize, usize),
    Line(usize),
    LoadMore,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
struct Filters {
    manga: bool,
    chapter: bool,
    outside: bool,
}

impl Filters {
    fn matches(self, saved: Option<&Series>, unfinished: bool, page: usize, pages: usize) -> bool {
        (!self.outside || saved.is_none_or(|s| !s.in_library))
            && (!self.manga || unfinished)
            && (!self.chapter || (pages > 0 && page.saturating_add(1) < pages))
    }
}

pub struct History {
    list: ListState,
    zoom_seen: f32,
    store: Entity<Store>,
    registry: Entity<Registry>,
    cache: Entity<ImageCache>,
    covers: Covers,
    search: Entity<TextInput>,
    query: String,
    layout: Segmented,
    view_mode: Segmented,
    rows: Vec<Series>,
    events: Vec<crate::store::ReadEvent>,
    timeline_limit: usize,
    use_events: bool,
    shown: Vec<usize>,
    items: Vec<Item>,
    cols: usize,
    card_w: f32,
    confirm_clear: Option<Instant>,
    data_gen: u64,
    built: Option<(u64, String, Filters)>,
    loaded: Option<u64>,
    loading: bool,
    filters: Filters,
    unfinished: HashSet<(String, String)>,
    selecting: bool,
    selected: HashSet<usize>,
    delete_error: bool,
    _subs: Vec<Subscription>,
}

impl EventEmitter<Resume> for History {}
impl EventEmitter<OpenManga> for History {}

impl History {
    pub fn new(store: Entity<Store>, registry: Entity<Registry>, cache: Entity<ImageCache>, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| TextInput::new("Search history…", cx));
        let prefs = store.read(cx).prefs();
        let layout_idx = if prefs.history_list { 2 } else if prefs.history_panorama { 1 } else { 0 };
        let layout = Segmented::new(&["Grid", "Panorama", "List"], layout_idx);
        let view_mode = Segmented::new(&["Series", "Timeline"], 0);
        let subs = vec![
            cx.observe(&store, |this, _, cx| {
                this.data_gen += 1;
                cx.notify();
            }),
            cx.subscribe(&search, |_, _, _: &InputEvent, cx| cx.notify()),
            cx.observe(&search, |this, input, cx| {
                let q = input.read(cx).text.trim().to_lowercase();
                if q != this.query {
                    this.query = q;
                    cx.notify();
                }
            }),
        ];
        History {
            list: ListState::new(0, ListAlignment::Top, u(600.)),
            zoom_seen: 0.,
            store,
            registry,
            cache,
            covers: Covers::default(),
            search,
            query: String::new(),
            layout,
            view_mode,
            rows: vec![],
            events: vec![],
            timeline_limit: 200,
            use_events: false,
            shown: vec![],
            items: vec![],
            cols: 1,
            card_w: CARD_W,
            confirm_clear: None,
            data_gen: 0,
            built: None,
            loaded: None,
            loading: false,
            filters: Filters::default(),
            unfinished: HashSet::new(),
            selecting: false,
            selected: HashSet::new(),
            delete_error: false,
            _subs: subs,
        }
    }

    fn toggle(&mut self, i: usize, cx: &mut Context<Self>) {
        self.confirm_clear = None;
        if !self.selected.insert(i) { self.selected.remove(&i); }
        cx.notify();
    }

    fn delete_selection(&mut self, cx: &mut Context<Self>) {
        let mut keys = HashSet::new();
        let mut ids = Vec::new();
        if self.use_events {
            let remaining: HashSet<_> = self.events.iter().enumerate()
                .filter(|(i, _)| !self.selected.contains(i))
                .map(|(_, e)| (&e.source, &e.url)).collect();
            for &i in &self.selected {
                let e = &self.events[i];
                if e.id != 0 { ids.push(e.id) }
                // A final matching progress record would otherwise reappear as imported history.
                if !remaining.contains(&(&e.source, &e.url)) && self.store.read(cx).get(&e.source, &e.url)
                    .and_then(|s| s.progress.as_ref()).is_some_and(|p| p.at == e.at && p.chapter_url == e.chapter_url)
                {
                    keys.insert((e.source.clone(), e.url.clone()));
                }
            }
        } else {
            for &i in &self.selected {
                let s = &self.rows[i];
                keys.insert((s.source.clone(), s.url().to_owned()));
            }
        }
        self.delete_error = !self.store.update(cx, |s, cx| s.remove_history_selection(&ids, self.use_events, &keys, cx));
        self.selecting = self.delete_error;
        self.selected.clear();
        self.confirm_clear = None;
        cx.notify();
    }

    fn tools(&self, cx: &mut Context<Self>) -> AnyElement {
        let filters = [
            ("Unfinished manga", self.filters.manga),
            ("Unfinished chapter", self.filters.chapter),
            ("Non-library", self.filters.outside),
        ];
        div().px(u(PAD)).pb(u(12.)).flex().flex_wrap().gap(u(6.)).items_center()
            .children(filters.into_iter().enumerate().map(|(i, (label, on))| {
                chip(label, label, on).on_click(cx.listener(move |this, _, _, cx| {
                    match i {
                        0 => this.filters.manga = !on,
                        1 => this.filters.chapter = !on,
                        _ => this.filters.outside = !on,
                    }
                    cx.notify();
                }))
            }))
            .when(self.selecting, |d| {
                d.child(div().w(u(8.)))
                    .child(crate::ui::action_button_compact("hist-all", "Select shown", crate::ui::ButtonTone::Secondary)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.selected = this.shown.iter().copied().collect();
                            this.confirm_clear = None;
                            cx.notify();
                        })))
                    .child(crate::ui::action_button_compact("hist-invert", "Invert", crate::ui::ButtonTone::Secondary)
                        .on_click(cx.listener(|this, _, _, cx| {
                            let shown = this.shown.clone();
                            for i in shown {
                                if !this.selected.remove(&i) {
                                    this.selected.insert(i);
                                }
                            }
                            this.confirm_clear = None;
                            cx.notify();
                        })))
            })
            .when(self.delete_error, |d| d.child(div().text_size(u(12.5)).text_color(rgb(theme::accent_text())).child("Could not remove history. Try again.")))
            .into_any_element()
    }

    fn refresh(&mut self, events: Vec<crate::store::ReadEvent>, cx: &mut Context<Self>) {
        // Ensure lazily unloaded non-library history series have chapters before computing Resume/caught-up state.
        self.store.update(cx, |store, _| {
            let need: Vec<(String, String)> = store
                .history()
                .into_iter()
                .filter(|s| !s.chapters_loaded && store.is_visible(crate::store::Area::History, s, false))
                .map(|s| (s.source.clone(), s.url().to_string()))
                .collect();
            for (src, url) in need {
                store.ensure_chapters(&src, &url);
            }
        });
        let store = self.store.read(cx);
        let index: HashMap<_, _> = store.all_series().iter().map(|s| ((s.source.as_str(), s.url()), s)).collect();
        let mut merged_events: Vec<_> = events
            .into_iter()
            .filter(|e| match index.get(&(e.source.as_str(), e.url.as_str())) {
                Some(s) => store.is_visible(crate::store::Area::History, s, false),
                None => !store.hides(crate::store::Area::History, &e.source),
            })
            .collect();
        let mut seen_series: std::collections::HashSet<(String, String)> =
            merged_events.iter().map(|e| (e.source.clone(), e.url.clone())).collect();
        self.rows = store
            .history()
            .into_iter()
            .filter(|s| store.is_visible(crate::store::Area::History, s, false))
            .cloned()
            .map(|mut s| {
                // Keep imported Mihon history visible in Timeline too when not yet in read_events.
                if let Some(p) = &s.progress
                    && seen_series.insert((s.source.clone(), s.url().to_string()))
                {
                    merged_events.push(crate::store::ReadEvent {
                        id: 0,
                        source: s.source.clone(),
                        url: s.url().to_string(),
                        chapter_url: p.chapter_url.clone(),
                        chapter_name: p.chapter_name.clone(),
                        page: p.page,
                        pages: p.pages,
                        at: p.at,
                    });
                }
                s.chapters = Arc::new(s.visible());
                s.hidden_scanlators.clear();
                s.scanlators_chosen = true;
                s
            })
            .collect();
        merged_events.sort_by_key(|e| std::cmp::Reverse(e.at));
        self.events = merged_events;
        self.unfinished = self.rows.iter().filter(|s| !s.stats_of(&s.chapters).caught_up)
            .map(|s| (s.source.clone(), s.url().to_owned())).collect();
        self.loaded = Some(self.data_gen);
    }

    fn day_of(&self, ix: usize) -> String {
        let ms = if self.use_events {
            self.events.get(ix).map_or(0, |e| e.at)
        } else {
            self.rows[ix].progress.as_ref().map_or(0, |p| p.at)
        };
        crate::manga::ymd(ms)
    }

    fn format_when(&self, ms: i64, now: i64, cx: &gpui::App) -> String {
        let p = self.store.read(cx).prefs();
        if p.relative_timestamps || p.date_format.is_empty() {
            let base = ago(ms, now);
            if p.time_format == "12h" || p.time_format == "24h" {
                format!("{base} · {}", crate::manga::format_clock(ms, &p.time_format))
            } else {
                base
            }
        } else {
            let date = crate::manga::format_date(ms, false, &p.date_format);
            if p.time_format == "12h" || p.time_format == "24h" {
                format!("{date} {}", crate::manga::format_clock(ms, &p.time_format))
            } else {
                date
            }
        }
    }

    fn day_heading(ms: i64, now: i64) -> String {
        let day = crate::manga::ymd(ms);
        if day == crate::manga::ymd(now) {
            "TODAY".into()
        } else if day == crate::manga::ymd(now - 86_400_000) {
            "YESTERDAY".into()
        } else {
            crate::library::day_label(ms)
        }
    }

    fn open_series(&mut self, i: usize, cx: &mut Context<Self>) {
        if self.selecting { return self.toggle(i, cx) }
        if self.use_events {
            let Some(ev) = self.events.get(i) else { return };
            let (source, manga) = match self.store.read(cx).get(&ev.source, &ev.url) {
                Some(s) => (self.registry.read(cx).source_or_saved(&s.source, &s.source_name), s.manga.clone()),
                None => return,
            };
            cx.emit(OpenManga { source, manga });
            return;
        }
        let s = &self.rows[i];
        let source = self.registry.read(cx).source_or_saved(&s.source, &s.source_name);
        cx.emit(OpenManga { source, manga: s.manga.clone() });
    }

    fn resume(&mut self, i: usize, cx: &mut Context<Self>) {
        if self.selecting { return self.toggle(i, cx) }
        if self.use_events {
            let Some(ev) = self.events.get(i) else { return };
            let Some(s) = self.store.read(cx).get(&ev.source, &ev.url).cloned() else { return };
            let vis = s.visible();
            let Some(source) = self.registry.read(cx).source(&s.source) else {
                return self.open_series(i, cx);
            };
            let idx = vis.iter().position(|c| c["url"].as_str() == Some(ev.chapter_url.as_str())).unwrap_or(0);
            cx.emit(Resume { source, manga: s.manga, chapters: Arc::new(vis), index: idx, page: ev.page });
            return;
        }
        let s = &self.rows[i];
        let (Some(source), Some(index)) = (self.registry.read(cx).source(&s.source), s.reading_index()) else {
            return self.open_series(i, cx);
        };
        let page = s.progress.as_ref().map_or(0, |p| p.page);
        cx.emit(Resume { source, manga: s.manga.clone(), chapters: s.chapters.clone(), index, page });
    }

    fn card(&mut self, i: usize, now: i64, cx: &mut Context<Self>) -> AnyElement {
        if self.use_events {
            return self.line(i, now, cx);
        }
        let source = self.registry.read(cx).source(&self.rows[i].source);
        let url = self.rows[i].manga["thumbnailUrl"].as_str().map(str::to_string);
        let image = self.covers.get(&self.cache, source.map(Fetch::Cover), url.as_deref(), |h: &mut History| &mut h.covers, cx);
        let s = &self.rows[i];
        let Some(p) = s.progress.clone() else { return div().into_any_element() };
        let w = self.card_w;
        div()
            .id(("history", i))
            .when(self.selecting, |d| d.bg(rgb(if self.selected.contains(&i) { theme::hover() } else { theme::panel_bg() }))
                .child(div().text_size(u(12.)).text_color(rgb(theme::accent_text())).child(if self.selected.contains(&i) { "✓ Selected" } else { "○" })))
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                let s = &this.rows[i];
                let source = this.registry.read(cx).source_or_saved(&s.source, &s.source_name);
                crate::menu::show(source, s.manga.clone(), None, ev.position, cx);
            }))
            .group("history-card")
            .w(u(w))
            .flex()
            .flex_col()
            .gap(u(4.))
            .cursor_pointer()
            .child(
                div()
                    .relative()
                    .mb(u(4.))
                    .child(cover(image, s.title(), w, w * CARD_H / CARD_W, 0))
                    .child(
                        crate::remove_history_button(("history-rm", i), "history-card", true)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                if this.selecting { return this.toggle(i, cx) }
                                let (source, url) = {
                                    let s = &this.rows[i];
                                    (s.source.clone(), s.url().to_string())
                                };
                                this.store.update(cx, |store, cx| {
                                    store.remove_from_history(&source, &url, cx)
                                });
                            })),
                    ),
            )
            .child(
                div()
                    .id(("history-title", i))
                    .self_start()
                    .max_w_full()
                    .text_size(u(13.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .truncate()
                    .child(s.title().to_string())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_series(i, cx);
                        cx.stop_propagation();
                    })),
            )
            .child(div().text_size(u(13.)).text_color(rgb(theme::body())).truncate().child(p.chapter_name.clone()))
            .child(
                div()
                    .font_family(crate::fonts::mono())
                    .text_size(u(12.))
                    .text_color(rgb(theme::faint()))
                    .truncate()
                    .child(if p.pages > 0 {
                        format!("p.{} / {} · {}", p.page + 1, p.pages, self.format_when(p.at, now, cx))
                    } else {
                        format!("p.{} · {}", p.page + 1, self.format_when(p.at, now, cx))
                    }),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.resume(i, cx)))
            .into_any_element()
    }

    fn line(&mut self, i: usize, now: i64, cx: &mut Context<Self>) -> AnyElement {
        if self.use_events {
            let Some(ev) = self.events.get(i).cloned() else { return div().into_any_element() };
            let (title, source_name, thumb, manga_opt) = match self.store.read(cx).get(&ev.source, &ev.url) {
                Some(s) => (
                    self.store.read(cx).display_title(&s.source, s.url(), s.title()).to_string(),
                    s.source_name.clone(),
                    s.manga["thumbnailUrl"].as_str().map(str::to_string),
                    Some(s.manga.clone()),
                ),
                None => (ev.url.clone(), ev.source.clone(), None, None),
            };
            let source = self.registry.read(cx).source(&ev.source);
            let image = self.covers.get(&self.cache, source.clone().map(Fetch::Cover), thumb.as_deref(), |h: &mut History| &mut h.covers, cx);
            let pct = if ev.pages > 0 { ((ev.page + 1) as f32 / ev.pages as f32).min(1.) } else { 0. };
            return div()
                .w_full()
                .px(u(PAD))
                .child(
                    div()
                        .id(("history-ev", i))
                        .when(self.selecting, |d| d.bg(rgb(if self.selected.contains(&i) { theme::hover() } else { theme::panel_bg() }))
                            .child(div().text_size(u(12.)).text_color(rgb(theme::accent_text())).child(if self.selected.contains(&i) { "✓ Selected" } else { "○" })))
                        .group("history-line")
                        .px(u(8.))
                        .py(u(9.))
                        .flex()
                        .items_center()
                        .gap(u(16.))
                        .border_b_1()
                        .border_color(rgb(theme::rule()))
                        .cursor_pointer()
                        .hover(|d| d.bg(rgb(theme::surface())))
                        .when_some(manga_opt, |d, m| {
                            let s = self.registry.read(cx).source_or_saved(&ev.source, &source_name);
                            d.on_mouse_down(MouseButton::Right, move |me, _, cx| crate::menu::show(s.clone(), m.clone(), None, me.position, cx))
                        })
                        .child(div().flex_none().child(cover(image, "", 40., 56., 0)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(u(4.))
                                .child(
                                    div()
                                        .id(("history-ev-title", i))
                                        .self_start()
                                        .max_w_full()
                                        .font_weight(FontWeight::MEDIUM)
                                        .truncate()
                                        .child(title)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.open_series(i, cx);
                                            cx.stop_propagation();
                                        })),
                                )
                                .child(div().text_size(u(13.)).text_color(rgb(theme::muted())).truncate().child(ev.chapter_name))
                                .when(ev.pages > 0, |d| {
                                    d.child(div().w(u(140.)).h(u(3.)).rounded(u(2.)).bg(rgb(theme::line())).child(div().h_full().rounded(u(2.)).w(relative(pct)).bg(rgb(theme::accent()))))
                                }),
                        )
                        .child(div().w(u(140.)).flex_none().truncate().text_size(u(12.5)).text_color(rgb(theme::muted())).child(source_name))
                        .child(
                            div()
                                .w(u(188.))
                                .flex_none()
                                .flex()
                                .justify_end()
                                .whitespace_nowrap()
                                .font_family(crate::fonts::mono())
                                .text_size(u(12.))
                                .text_color(rgb(theme::faint()))
                                .child(if ev.pages > 0 { format!("p.{}/{} · {}", ev.page + 1, ev.pages, self.format_when(ev.at, now, cx)) } else { self.format_when(ev.at, now, cx) }),
                        )
                        .child(
                            crate::remove_history_button(("history-ev-rm", i), "history-line", false).on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                if this.selecting { return this.toggle(i, cx) }
                                this.selected.insert(i);
                                this.delete_selection(cx);
                            })),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.resume(i, cx))),
                )
                .into_any_element();
        }
        let source = self.registry.read(cx).source(&self.rows[i].source);
        let url = self.rows[i].manga["thumbnailUrl"].as_str().map(str::to_string);
        let image = self.covers.get(&self.cache, source.map(Fetch::Cover), url.as_deref(), |h: &mut History| &mut h.covers, cx);
        let s = &self.rows[i];
        let Some(p) = s.progress.clone() else { return div().into_any_element() };
        let pct = if p.pages > 0 { ((p.page + 1) as f32 / p.pages as f32).min(1.) } else { 0. };
        div()
            .w_full()
            .px(u(PAD))
            .child(
                div()
                    .id(("history-line", i))
                    .when(self.selecting, |d| d.bg(rgb(if self.selected.contains(&i) { theme::hover() } else { theme::panel_bg() }))
                        .child(div().text_size(u(12.)).text_color(rgb(theme::accent_text())).child(if self.selected.contains(&i) { "✓ Selected" } else { "○" })))
                    .group("history-line")
                    .px(u(8.))
                    .py(u(9.))
                    .flex()
                    .items_center()
                    .gap(u(16.))
                    .border_b_1()
                    .border_color(rgb(theme::rule()))
                    .cursor_pointer()
                    .hover(|d| d.bg(rgb(theme::surface())))
                    .on_mouse_down(MouseButton::Right, cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        let s = &this.rows[i];
                        let source = this.registry.read(cx).source_or_saved(&s.source, &s.source_name);
                        crate::menu::show(source, s.manga.clone(), None, ev.position, cx);
                    }))
                    .child(div().flex_none().child(cover(image, "", 40., 56., 0)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(u(4.))
                            .child(
                                div()
                                    .id(("history-line-title", i))
                                    .self_start()
                                    .max_w_full()
                                    .font_weight(FontWeight::MEDIUM)
                                    .truncate()
                                    .child(s.title().to_string())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.open_series(i, cx);
                                        cx.stop_propagation();
                                    })),
                            )
                            .child(div().text_size(u(13.)).text_color(rgb(theme::muted())).truncate().child(p.chapter_name.clone()))
                            .when(p.pages > 0, |d| {
                                d.child(div().w(u(140.)).h(u(3.)).rounded(u(2.)).bg(rgb(theme::line())).child(div().h_full().rounded(u(2.)).w(relative(pct)).bg(rgb(theme::accent()))))
                            }),
                    )
                    .child(div().w(u(140.)).flex_none().truncate().text_size(u(12.5)).text_color(rgb(theme::muted())).child(s.source_name.clone()))
                    .child(
                        div()
                            .w(u(188.))
                            .flex_none()
                            .flex()
                            .justify_end()
                            .whitespace_nowrap()
                            .font_family(crate::fonts::mono())
                            .text_size(u(12.))
                            .text_color(rgb(theme::faint()))
                            .child(if p.pages > 0 { format!("p.{}/{} · {}", p.page + 1, p.pages, self.format_when(p.at, now, cx)) } else { self.format_when(p.at, now, cx) }),
                    )
                    .child(
                        crate::remove_history_button(("history-line-rm", i), "history-line", false).on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            if this.selecting { return this.toggle(i, cx) }
                            let (source, url) = {
                                let s = &this.rows[i];
                                (s.source.clone(), s.url().to_string())
                            };
                            this.store.update(cx, |store, cx| store.remove_from_history(&source, &url, cx));
                        })),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.resume(i, cx))),
            )
            .into_any_element()
    }

    fn panorama_card(&mut self, i: usize, now: i64, cx: &mut Context<Self>) -> AnyElement {
        let source = self.registry.read(cx).source(&self.rows[i].source);
        let url = self.rows[i].manga["thumbnailUrl"].as_str().map(str::to_string);
        let image = self.covers.get(&self.cache, source.map(Fetch::Cover), url.as_deref(), |h: &mut History| &mut h.covers, cx);
        let s = &self.rows[i];
        let Some(p) = s.progress.clone() else { return div().into_any_element() };
        let w = self.card_w;
        let h = (w * 0.56).clamp(118., 190.);
        let pct = if p.pages > 0 { ((p.page + 1) as f32 / p.pages as f32).min(1.) } else { 0. };
        let title = s.title().to_string();
        let meta = if p.pages > 0 {
            format!("{} · p.{}/{} · {}", p.chapter_name, p.page + 1, p.pages, self.format_when(p.at, now, cx))
        } else {
            format!("{} · {}", p.chapter_name, self.format_when(p.at, now, cx))
        };
        div()
            .id(("history-pano", i))
            .group("history-card")
            .w(u(w))
            .rounded(u(10.))
            .overflow_hidden()
            .border_1()
            .border_color(rgb(if self.selecting && self.selected.contains(&i) { theme::accent() } else { theme::rule() }))
            .bg(rgb(theme::surface()))
            .cursor_pointer()
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                let s = &this.rows[i];
                let source = this.registry.read(cx).source_or_saved(&s.source, &s.source_name);
                crate::menu::show(source, s.manga.clone(), None, ev.position, cx);
            }))
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(u(h))
                    .overflow_hidden()
                    .bg(rgb(theme::bg()))
                    .when_some(image, |d, img_data| d.child(gpui::img(img_data).size_full().object_fit(gpui::ObjectFit::Cover)))
                    .child(div().absolute().inset_0().bg(gpui::rgba(0x00000028)))
                    .child(
                        crate::remove_history_button(("history-pano-rm", i), "history-card", true)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                if this.selecting { return this.toggle(i, cx) }
                                let (source, url) = {
                                    let s = &this.rows[i];
                                    (s.source.clone(), s.url().to_string())
                                };
                                this.store.update(cx, |store, cx| store.remove_from_history(&source, &url, cx));
                            })),
                    )
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .bottom_0()
                            .px(u(10.))
                            .pt(u(10.))
                            .pb(u(10.))
                            .bg(gpui::rgba(0x0B0B0CCC))
                            .flex()
                            .flex_col()
                            .gap(u(2.))
                            .child(div().truncate().text_size(u(14.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(0xFFFFFF)).child(title))
                            .child(div().truncate().font_family(crate::fonts::mono()).text_size(u(11.)).text_color(gpui::rgba(0xFFFFFFDD)).child(meta)),
                    )
                    .when(p.pages > 0, |d| {
                        d.child(
                            div()
                                .absolute()
                                .bottom_0()
                                .left_0()
                                .right_0()
                                .h(u(3.))
                                .bg(theme::with_alpha(theme::bg(), 0x80))
                                .child(div().h_full().w(relative(pct)).bg(rgb(theme::accent()))),
                        )
                    }),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.resume(i, cx)))
            .into_any_element()
    }

    fn item(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let now = now_ms();
        match self.items.get(ix).copied() {
            Some(Item::Day(first_pos)) => {
                let si = self.shown[first_pos];
                let ms = if self.use_events {
                    self.events.get(si).map_or(0, |e| e.at)
                } else {
                    self.rows[si].progress.as_ref().map_or(0, |p| p.at)
                };
                let label = Self::day_heading(ms, now);
                div()
                    .px(u(PAD))
                    .pt(u(if ix == 0 { 16. } else { 26. }))
                    .pb(u(10.))
                    .font_family(crate::fonts::mono())
                    .text_size(u(11.))
                    .text_color(rgb(theme::faint()))
                    .child(label)
                    .into_any_element()
            }
            Some(Item::Row(start, end)) => {
                let pano = !self.use_events && self.store.read(cx).prefs().history_panorama && !self.store.read(cx).prefs().history_list;
                let cards: Vec<AnyElement> = (start..end)
                    .map(|k| {
                        if pano {
                            self.panorama_card(self.shown[k], now, cx)
                        } else {
                            self.card(self.shown[k], now, cx)
                        }
                    })
                    .collect();
                div().flex().gap(u(GAP)).px(u(PAD)).pb(u(GAP)).children(cards).into_any_element()
            }
            Some(Item::Line(pos)) => self.line(self.shown[pos], now, cx),
            Some(Item::LoadMore) => div()
                .w_full()
                .px(u(PAD))
                .py(u(16.))
                .flex()
                .justify_center()
                .child(small_button("hist-load-more", "Load more entries", false).on_click(cx.listener(|this, _, _, cx| {
                    this.timeline_limit += 300;
                    this.loaded = None;
                    cx.notify();
                })))
                .into_any_element(),
            None => div().into_any_element(),
        }
    }
}

impl Render for History {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.zoom_seen != crate::zoom() {
            self.zoom_seen = crate::zoom();
            self.list.remeasure();
        }
        if self.confirm_clear.is_some_and(|t| t.elapsed() > CONFIRM_FOR) {
            self.confirm_clear = None;
        }
        let undo_count = self.store.read(cx).history_undo_count();
        let (as_list, as_pano) = {
            let p = self.store.read(cx).prefs();
            (p.history_list, p.history_panorama)
        };
        self.layout.pick(if as_list { 2 } else if as_pano { 1 } else { 0 });
        let key = (self.data_gen, self.query.clone(), self.filters);
        if self.loaded != Some(self.data_gen) {
            if !self.loading {
                self.loading = true;
                let generation = self.data_gen;
                let limit = self.timeline_limit;
                let events = self.store.read(cx).read_events(limit, cx);
                cx.spawn(async move |this, cx| {
                    let events = events.await;
                    let _ = this.update(cx, |this, cx| {
                        this.loading = false;
                        if generation == this.data_gen { this.refresh(events, cx) }
                        cx.notify();
                    });
                }).detach();
            }
            return div().p(u(PAD)).child("Loading history…");
        }
        if self.built.as_ref() != Some(&key) {
            self.selected.clear();
            self.confirm_clear = None;
            let store = self.store.read(cx);
            self.use_events = self.view_mode.selected == 1;
            let q = &self.query;
            self.shown = if self.use_events {
                let index: HashMap<_, _> = store.all_series().iter().map(|s| ((s.source.as_str(), s.url()), s)).collect();
                (0..self.events.len())
                    .filter(|&i| {
                        let e = &self.events[i];
                        let saved = index.get(&(e.source.as_str(), e.url.as_str())).copied();
                        let unfinished = !self.filters.manga || self.unfinished.contains(&(e.source.clone(), e.url.clone()));
                        if !self.filters.matches(saved, unfinished, e.page, e.pages) { return false }
                        if q.is_empty() { return true }
                        let title = saved.map(|s| s.title()).unwrap_or(&e.url);
                        title.to_lowercase().contains(q) || e.chapter_name.to_lowercase().contains(q) || e.source.to_lowercase().contains(q)
                    })
                    .collect()
            } else {
                (0..self.rows.len())
                    .filter(|&i| {
                        let s = &self.rows[i];
                        let Some(p) = &s.progress else { return false };
                        let unfinished = !self.filters.manga || self.unfinished.contains(&(s.source.clone(), s.url().to_owned()));
                        if !self.filters.matches(Some(s), unfinished, p.page, p.pages) { return false }
                        if q.is_empty() { return true }
                        let ch = s.progress.as_ref().map_or("", |p| p.chapter_name.as_str());
                        s.title().to_lowercase().contains(q) || s.source_name.to_lowercase().contains(q) || ch.to_lowercase().contains(q)
                    })
                    .collect()
            };
            self.built = Some(key);
        }
        let pano = !as_list && as_pano && !self.use_events;
        (self.cols, self.card_w) = grid(crate::content_width(window), PAD, GAP, if pano { 320. } else { CARD_W });
        let effective_list = as_list || self.use_events;
        let mut items = Vec::new();
        let mut pos = 0;
        while pos < self.shown.len() {
            let day = self.day_of(self.shown[pos]);
            let end = pos + self.shown[pos..].iter().take_while(|&&si| self.day_of(si) == day).count();
            items.push(Item::Day(pos));
            if effective_list {
                items.extend((pos..end).map(Item::Line));
            } else {
                let mut r = pos;
                while r < end {
                    items.push(Item::Row(r, (r + self.cols).min(end)));
                    r += self.cols;
                }
            }
            pos = end;
        }
        if self.use_events && self.events.len() >= self.timeline_limit {
            items.push(Item::LoadMore);
        }
        if items.len() != self.list.item_count() {
            let h = u(if effective_list {
                76.
            } else if pano {
                (self.card_w * 0.56).clamp(118., 190.) + 24.
            } else {
                self.card_w * CARD_H / CARD_W + 78.
            });
            self.list.reset_with_uniform_height(items.len(), h);
        }
        self.items = items;
        let total = if self.use_events { self.events.len() } else { self.rows.len() };
        let count = self.shown.len();
        let unit = if self.use_events {
            if total == 1 { "entry" } else { "entries" }
        } else {
            "series"
        };
        let note = if count != total || !self.query.is_empty() {
            format!("{count} of {total} {unit}")
        } else {
            format!("{total} {unit}")
        };
        let confirming = self.confirm_clear.is_some();
        let this = cx.entity();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .px(u(PAD))
                    .pt(u(28.))
                    .pb(u(12.))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(u(10.))
                    .child(div().flex_1().min_w(u(180.)).child(heading("History", note)))
                    .when(total > 0, |d| {
                        d.child(div().w(u(220.)).max_w_full().child(self.search.clone()))
                            .child(self.view_mode.render("history-view-mode", cx.listener(|this, i: &usize, _, cx| {
                                this.view_mode.pick(*i);
                                this.selecting = false;
                                this.use_events = *i == 1;
                                this.built = None;
                                this.list.reset_with_uniform_height(0, u(80.));
                                cx.notify();
                            })))
                            .when(!self.use_events, |d| {
                                d.child(self.layout.render("history-layout", cx.listener(|this, i: &usize, _, cx| {
                                    this.layout.pick(*i);
                                    let (list_mode, pano_mode) = (*i == 2, *i == 1);
                                    this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| {
                                        p.history_list = list_mode;
                                        p.history_panorama = pano_mode;
                                    }));
                                    this.list.reset_with_uniform_height(0, u(80.));
                                    cx.notify();
                                })))
                            })
                            .child(small_button("hist-select", if self.selecting { "Done" } else { "Select" }, self.selecting)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.selected.clear();
                                    this.confirm_clear = None;
                                    this.selecting = !this.selecting;
                                    cx.notify();
                                })))
                            .when(!self.selecting || !self.selected.is_empty(), |d| d.child(
                                crate::ui::action_button(
                                    "clear-history",
                                    if confirming { "Click again" }
                                    else if self.selecting { "Delete selected" }
                                    else { "Clear all" },
                                    if confirming { crate::ui::ButtonTone::Primary } else { crate::ui::ButtonTone::Danger },
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if this.confirm_clear.take().is_some_and(|t| t.elapsed() <= CONFIRM_FOR) {
                                        if this.selecting { return this.delete_selection(cx) }
                                        if !this.store.update(cx, |s, cx| s.clear_history(cx)) {
                                            this.delete_error = true;
                                            cx.notify();
                                        }
                                    } else {
                                        this.confirm_clear = Some(Instant::now());
                                        cx.spawn(async move |this, cx| {
                                            cx.background_executor().timer(CONFIRM_FOR).await;
                                            let _ = this.update(cx, |this, cx| {
                                                if this.confirm_clear.is_some_and(|t| t.elapsed() >= CONFIRM_FOR) {
                                                    this.confirm_clear = None;
                                                    cx.notify();
                                                }
                                            });
                                        })
                                        .detach();
                                        cx.notify();
                                    }
                                })),
                            ))
                    }),
            )
            .when(total > 0, |d| d.child(self.tools(cx)))
            .when(undo_count > 0, |d| {
                d.child(div().px(u(PAD)).mb(u(8.)).child(crate::history_undo_banner(
                    "hist",
                    self.store.clone(),
                    undo_count,
                )))
            })
            .children((count == 0).then(|| {
                div()
                    .px(u(PAD))
                    .pt(u(20.))
                    .text_color(rgb(theme::muted()))
                    .child(if total == 0 { "Nothing read yet." } else { "Nothing matches your search or filters." })
            }))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(list(self.list.clone(), move |ix, _, cx| this.update(cx, |this, cx| this.item(ix, cx))).size_full())
                    .child(crate::scrollbar("history-list", self.list.clone())),
            )
    }
}

#[test]
fn combined_history_filters_match_only_partial_chapters() {
    let filter = Filters { manga: true, chapter: true, outside: true };
    assert!(filter.matches(None, true, 0, 5));
    assert!(!filter.matches(None, true, 4, 5));
    assert!(!filter.matches(None, false, 1, 5));
    assert!(!filter.matches(None, true, 0, 0));
}
