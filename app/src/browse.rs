//! One source's popular, latest or search results as a cover grid that only builds the rows on screen.

use crate::u;
use crate::catalog::small_button;
use crate::covers::{CARD_H, CARD_W, Covers, Fetch, cover, grid, mark_in_library};
use crate::filters::{self, Path};
use crate::images::ImageCache;
use crate::input::{InputEvent, TextInput};
use crate::segmented::Segmented;
use crate::registry::Registry;
use crate::store::Store;
use crate::{Source, heading, theme};
use gpui::{
    UniformListScrollHandle,
    Animation, AnimationExt, AppContext,
    Context, Entity, EventEmitter, FontWeight, InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Window, div, prelude::FluentBuilder, rgb, uniform_list,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::ops::Range;

const GAP: f32 = 24.;
const PAD: f32 = crate::ui::PAGE_PAD;

pub struct OpenManga {
    pub source: Source,
    pub manga: Value,
}

#[derive(Clone, Copy, PartialEq)]
enum Listing {
    Popular,
    Latest,
    Search,
}

pub struct Browse {
    /// Held here so the position survives the reader covering this screen
    grid: UniformListScrollHandle,
    registry: Entity<Registry>,
    store: Entity<Store>,
    cache: Entity<ImageCache>,
    pub search: Entity<TextInput>,
    listing_switch: Segmented,
    /// What each option in the switch stands for, since Latest and Search come and go.
    listings: Vec<Listing>,
    source: Option<Source>,
    listing: Listing,
    query: String,
    mangas: Vec<Value>,
    visible: Vec<usize>,
    covers: Covers,
    page: u32,
    has_next: bool,
    loading: bool,
    failed: bool,
    /// Bumped on a source or listing change so stale pages get dropped.
    generation: u64,
    status: SharedString,
    card_w: f32,
    /// The source's filters, their starting values, and the text fields among them.
    filters: Vec<Value>,
    filter_defaults: Vec<Value>,
    filter_inputs: HashMap<Path, Entity<TextInput>>,
    filters_open: bool,
    filters_scroll: gpui::ScrollHandle,
    saved_open: bool,
    save_name: Entity<TextInput>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<OpenManga> for Browse {}

impl Browse {
    pub fn new(registry: Entity<Registry>, store: Entity<Store>, cache: Entity<ImageCache>, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| TextInput::new("Search this source…", cx));
        let listing_switch = Segmented::new(&["Popular", "Latest"], 0);
        let subs = vec![
            cx.subscribe(&search, |this, input, _: &InputEvent, cx| {
                this.query = input.read(cx).text.trim().to_string();
                let listing = if this.query.is_empty() { Listing::Popular } else { Listing::Search };
                this.show(listing, cx);
            }),
            // Pick a source once extensions load, or when the current one disappears.
            cx.observe(&registry, |this, _, cx| this.check_source(cx)),
            cx.observe(&store, |this, _, cx| {
                this.check_source(cx);
                this.filter_library(cx);
            }),
        ];
        let save_name = cx.new(|cx| {
            let mut t = TextInput::new("Preset name…", cx);
            t.icon = false;
            t
        });
        Browse {
            filters_scroll: Default::default(),
            saved_open: false,
            save_name,
            grid: UniformListScrollHandle::new(),
            registry,
            store,
            cache,
            search,
            listing_switch,
            listings: vec![Listing::Popular, Listing::Latest],
            source: None,
            listing: Listing::Popular,
            query: String::new(),
            mangas: vec![],
            visible: vec![],
            covers: Covers::default(),
            page: 0,
            has_next: false,
            loading: false,
            failed: false,
            generation: 0,
            status: "".into(),
            card_w: CARD_W,
            filters: vec![],
            filter_defaults: vec![],
            filter_inputs: HashMap::new(),
            filters_open: false,
            _subs: subs,
        }
    }

    fn check_source(&mut self, cx: &mut Context<Self>) {
        let r = self.registry.read(cx);
        let list = r.browsable(self.store.read(cx));
        let gone = self.source.as_ref().is_some_and(|s| !list.iter().any(|b| b.id == s.id));
        if gone || self.source.is_none() {
            // NANO_DEMO_SOURCE=<name> starts on that source (debug builds only).
            let wanted = if cfg!(debug_assertions) { std::env::var("NANO_DEMO_SOURCE").ok() } else { None };
            let first = list
                .iter()
                .find(|s| wanted.as_deref() == Some(s.name.as_str()))
                .or(list.iter().find(|s| s.lang == "en"))
                .or(list.first())
                .and_then(|s| r.source(&s.id));
            if wanted.is_some() && first.as_ref().is_some_and(|f| Some(f.name.as_str()) != wanted.as_deref()) && !r.ready {
                return; // wait until every extension has loaded
            }
            if first.is_some() || gone {
                self.forget_search(cx);
                self.source = first;
                self.load_filters(cx);
                self.show(Listing::Popular, cx);
            }
        }
        cx.notify();
    }

    pub fn source_id(&self) -> Option<&str> {
        self.source.as_ref().map(|s| s.id.as_str())
    }

    /// A search belongs to the source it was typed into
    fn forget_search(&mut self, cx: &mut Context<Self>) {
        self.query.clear();
        self.search.update(cx, |s, cx| s.clear(cx));
    }

    fn remember_source(&self, id: &str, cx: &mut Context<Self>) {
        let prefs = self.store.read(cx).prefs();
        if self.source.is_none() || prefs.incognito || prefs.library_options.recent_sources.first().is_some_and(|s| s == id) {
            return;
        }
        self.store.update(cx, |store, cx| store.edit_view(cx, |p| {
            let recent = &mut p.library_options.recent_sources;
            recent.retain(|s| s != id);
            recent.insert(0, id.into());
            recent.truncate(3);
        }));
    }

    pub fn select(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.source_id() != Some(id) {
            self.forget_search(cx);
        }
        self.source = self.registry.read(cx).source(id);
        self.remember_source(id, cx);
        self.load_filters(cx);
        let listing = if self.listing == Listing::Search && self.query.is_empty() { Listing::Popular } else { self.listing };
        self.show(listing, cx);
    }

    pub fn select_latest(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.source_id() != Some(id) {
            self.forget_search(cx);
        }
        self.source = self.registry.read(cx).source(id);
        self.remember_source(id, cx);
        self.load_filters(cx);
        self.show(Listing::Latest, cx);
    }

    /// Opens a source already searching, as See all does from the search of every source
    pub fn search_for(&mut self, id: &str, query: String, cx: &mut Context<Self>) {
        self.search.update(cx, |s, cx| s.set_text(query.clone(), cx));
        self.query = query;
        self.source = self.registry.read(cx).source(id);
        self.remember_source(id, cx);
        self.load_filters(cx);
        self.show(Listing::Search, cx);
    }

    /// Searches before the filters arrive just go out unfiltered.
    fn load_filters(&mut self, cx: &mut Context<Self>) {
        self.filters.clear();
        self.filter_defaults.clear();
        self.filter_inputs.clear();
        self.filters_open = false;
        let Some(source) = self.source.clone() else { return };
        if source.id == crate::local::SOURCE_ID {
            self.filters.clear();
            self.filter_defaults.clear();
            self.filter_inputs.clear();
            return;
        }
        cx.spawn(async move |this, cx| {
            let result = source.call(cx, "filters", json!({})).await;
            let _ = this.update(cx, |this, cx| {
                if this.source.as_ref().map(|s| &s.id) != Some(&source.id) {
                    return; // switched source meanwhile
                }
                match result {
                    Ok(Value::Array(list)) => {
                        this.filter_inputs = filters::text_inputs(&list, cx);
                        this.filter_defaults = list.clone();
                        this.filters = list;
                    }
                    Ok(_) => {}
                    Err(e) => tracing::warn!(target: "browse", "filters for {}: {e}", source.name),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn set_filter(&mut self, p: Path, value: usize, cx: &mut Context<Self>) {
        if let Some(f) = filters::get_mut(&mut self.filters, p) {
            f["state"] = filters::next_state(f, value);
            cx.notify();
        }
    }

    fn sync_filter_texts(&mut self, cx: &mut Context<Self>) {
        for (p, input) in &self.filter_inputs {
            let text = input.read(cx).text.clone();
            if let Some(f) = filters::get_mut(&mut self.filters, *p) {
                f["state"] = json!(text);
            }
        }
    }

    fn apply_filters(&mut self, cx: &mut Context<Self>) {
        self.filters_open = false;
        self.show(Listing::Search, cx);
    }

    fn reset_filters(&mut self, cx: &mut Context<Self>) {
        self.filters = self.filter_defaults.clone();
        self.filter_inputs = filters::text_inputs(&self.filters, cx);
        cx.notify();
    }

    fn show(&mut self, listing: Listing, cx: &mut Context<Self>) {
        if listing == Listing::Search {
            self.sync_filter_texts(cx);
        }
        self.listing = listing;
        self.generation += 1;
        self.mangas.clear();
        self.visible.clear();
        self.grid = UniformListScrollHandle::new(); // new results start at the top
        self.page = 0;
        self.has_next = false;
        self.loading = false;
        self.failed = false;
        self.load_next_page(cx);
    }

    /// The way past a members only site. Loads again once its panel closes.
    fn open_site_button(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        self.source.as_ref().filter(|s| !s.base_url.is_empty())?;
        Some(segment("open-site", "Site", false).border_1().border_color(rgb(theme::line())).on_click(cx.listener(|this, _, _, cx| {
            let Some(source) = &this.source else { return };
            let closed = crate::challenge::browse(cx, source);
            cx.spawn(async move |this, cx| {
                if closed.await.is_ok() {
                    let _ = this.update(cx, |this, cx| {
                        this.failed = false;
                        this.load_next_page(cx);
                    });
                }
            })
            .detach();
        })))
    }

    fn filter_library(&mut self, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let hide = store.prefs().hide_library_browse;
        self.visible.clear();
        self.visible.extend((0..self.mangas.len()).filter(|&i| {
            !hide || !self.source.as_ref().is_some_and(|s| store.in_visible_library(crate::store::Area::Library, &s.id, self.mangas[i]["url"].as_str().unwrap_or_default()))
        }));
        cx.notify();
    }

    fn load_next_page(&mut self, cx: &mut Context<Self>) {
        let Some(source) = self.source.clone() else { return };
        // After a failure, wait for Try again rather than asking on every frame.
        if self.loading || self.failed || (self.page > 0 && !self.has_next) {
            return;
        }
        self.loading = true;
        self.status = "loading…".into();
        cx.notify();
        let page = self.page + 1;
        let generation = self.generation;
        let (op, params) = match self.listing {
            Listing::Popular => ("popular", json!({ "page": page })),
            Listing::Latest => ("latest", json!({ "page": page })),
            Listing::Search if self.filters.is_empty() => ("search", json!({ "page": page, "query": self.query })),
            Listing::Search => ("search", json!({ "page": page, "query": self.query, "filters": self.filters })),
        };
        if source.id == crate::local::SOURCE_ID {
            let dir = self.store.read(cx).local_dir();
            let q = self.query.to_lowercase();
            cx.spawn(async move |this, cx| {
                let mut found = cx.background_executor().spawn(async move { crate::local::list_series(&dir) }).await;
                if !q.is_empty() {
                    found.retain(|m| m["title"].as_str().unwrap_or_default().to_lowercase().contains(&q));
                }
                let _ = this.update(cx, |this, cx| {
                    if this.generation != generation {
                        return;
                    }
                    this.loading = false;
                    this.page = 1;
                    this.has_next = false;
                    this.mangas = found;
                    this.filter_library(cx);
                    this.status = if this.mangas.is_empty() { "No local series found".into() } else { "".into() };
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        cx.spawn(async move |this, cx| {
            let result = source.call(cx, op, params).await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.loading = false;
                match result {
                    Ok(v) => {
                        this.page = page;
                        let batch = v["mangas"].as_array();
                        let added = batch.map_or(0, Vec::len);
                        this.has_next = v["hasNextPage"].as_bool().unwrap_or(false) && added > 0;
                        if let Some(items) = batch {
                            this.mangas.extend(items.iter().cloned());
                        }
                        this.filter_library(cx);
                        this.status = if this.mangas.is_empty() { "nothing found".into() } else { "".into() };
                        if let (Some(n), Some(source)) = (crate::demo(), this.source.clone())
                            && page == 1
                            && let Some(manga) = this.mangas.get(n).cloned()
                        {
                            cx.emit(OpenManga { source, manga });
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

    fn card(&mut self, i: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let title = self.mangas[i]["title"].as_str().unwrap_or("Untitled").to_string();
        let url = self.mangas[i]["thumbnailUrl"].as_str().map(str::to_string);
        let in_lib = self.source.as_ref().is_some_and(|s| {
            let murl = self.mangas[i]["url"].as_str().unwrap_or_default();
            self.store.read(cx).in_visible_library(crate::store::Area::Library, &s.id, murl)
        });
        let image = self.covers.get(&self.cache, self.source.clone().map(Fetch::Cover), url.as_deref(), |b: &mut Browse| &mut b.covers, cx);
        let quick_src = self.source.clone();
        let quick_manga = self.mangas[i].clone();
        div()
            .id(("card", i))
            .group("browse-card")
            .on_mouse_down(gpui::MouseButton::Right, cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                if let Some(source) = this.source.clone() {
                    crate::menu::show(source, this.mangas[i].clone(), None, ev.position, cx);
                }
            }))
            .w(u(self.card_w))
            .flex()
            .flex_col()
            .gap_2()
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(source) = this.source.clone() {
                    cx.emit(OpenManga { source, manga: this.mangas[i].clone() });
                }
            }))
            .child(
                div()
                    .relative()
                    .child(mark_in_library(cover(image, &title, self.card_w, self.card_w * CARD_H / CARD_W, 0), in_lib))
                    .when_some(quick_src, |d, src| {
                        d.child(
                            div()
                                .id(("quick-add", i))
                                .invisible()
                                .when(in_lib, |b| b.visible())
                                .group_hover("browse-card", |s| s.visible())
                                .absolute()
                                .top(u(8.))
                                .right(u(8.))
                                .size(u(26.))
                                .rounded_full()
                                .bg(theme::with_alpha(if in_lib { theme::accent() } else { theme::surface() }, 0xE8))
                                .border_1()
                                .border_color(rgb(if in_lib { theme::accent() } else { theme::line() }))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(u(14.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(if in_lib { theme::on(theme::accent()) } else { theme::text() }))
                                .child(if in_lib { "✓" } else { "+" })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    let (s, m) = (src.clone(), quick_manga.clone());
                                    let url = m["url"].as_str().unwrap_or_default();
                                    let visible = this.store.read(cx).in_visible_library(crate::store::Area::Library, &s.id, url);
                                    let exists = this.store.read(cx).in_library(&s.id, url);
                                    if visible {
                                        this.store.update(cx, |store, cx| store.remove_from_library(&s.id, url, cx));
                                    } else if !exists {
                                        crate::menu::request_add(s, m, None, cx);
                                    }
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .child(div().h(u(36.)).text_size(u(13.5)).line_height(u(18.)).font_weight(FontWeight::MEDIUM).line_clamp(2).text_ellipsis().child(title))
    }
}

pub(crate) fn segment(id: impl Into<gpui::ElementId>, label: impl Into<SharedString>, on: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .h(u(32.))
        .px(u(14.))
        .rounded(u(16.))
        .flex()
        .items_center()
        .flex_none()
        .text_size(u(13.))
        .cursor_pointer()
        .when(on, |d| d.bg(rgb(theme::text())).text_color(rgb(theme::bg())).font_weight(FontWeight::SEMIBOLD))
        .when(!on, |d| d.text_color(rgb(theme::muted())).hover(|s| s.bg(rgb(theme::hover()))))
        .child(label.into())
}

impl Render for Browse {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width = crate::content_width(window);
        let (cols, card_w) = grid(width, PAD, GAP, CARD_W);
        self.card_w = card_w;
        let rows = self.visible.len().div_ceil(cols);
        let hide = self.store.read(cx).prefs().hide_library_browse;
        let registry = self.registry.read(cx);
        let selected = self.source.as_ref().map(|s| s.id.clone());
        let title = self.source.as_ref().map_or("Browse".to_string(), |s| s.name.clone());
        let note: SharedString = if !registry.ready {
            registry.status.clone()
        } else if self.source.is_none() {
            "no sources installed — add some in Extensions".into()
        } else if !self.status.is_empty() && !self.failed {
            self.status.clone()
        } else {
            format!("{} series", self.visible.len()).into()
        };
        let listing = self.listing;
        let supports_latest = registry.sources.iter().find(|s| Some(&s.id) == selected.as_ref()).is_none_or(|s| s.supports_latest);
        let mut options = vec![(Listing::Popular, "Popular")];
        if supports_latest {
            options.push((Listing::Latest, "Latest"));
        }
        if listing == Listing::Search {
            options.push((Listing::Search, "Search"));
        }
        self.listings = options.iter().map(|(l, _)| *l).collect();
        let labels: Vec<&str> = options.iter().map(|(_, l)| *l).collect();
        let at = self.listings.iter().position(|l| *l == listing).unwrap_or(0);
        self.listing_switch.set(&labels, at);

        let drawer = self.filters_open.then(|| {
            let body = filters::list(&self.filters, &self.filter_inputs, cx);
            div()
                .id("filters-panel")
                .occlude()
                .absolute()
                .top_0()
                .right_0()
                .bottom_0()
                .w(u(400.))
                .bg(rgb(theme::surface()))
                .border_l_1()
                .border_color(rgb(theme::line()))
                .flex()
                .flex_col()
                .child(div().px(u(24.)).pt(u(24.)).pb(u(12.)).flex().items_center().child(div().flex_1().text_size(u(17.)).font_weight(FontWeight::SEMIBOLD).child("Filters")).child(
                    small_button("filters-close", "Close", false).on_click(cx.listener(|this, _, _, cx| {
                        this.filters_open = false;
                        cx.notify();
                    })),
                ))
                .child(div().id("filters-scroll").flex_1().min_h_0().overflow_y_scroll().track_scroll(&self.filters_scroll).px(u(24.)).pb(u(24.)).child(body))
                .child(crate::scrollbar("browse-filters", self.filters_scroll.clone()))
                .child(
                    div()
                        .px(u(24.))
                        .py(u(16.))
                        .border_t_1()
                        .border_color(rgb(theme::line()))
                        .flex()
                        .justify_end()
                        .gap(u(10.))
                        .child(small_button("filters-reset", "Reset", false).on_click(cx.listener(|this, _, _, cx| this.reset_filters(cx))))
                        .child(small_button("filters-apply", "Apply", true).on_click(cx.listener(|this, _, _, cx| this.apply_filters(cx)))),
                )
        });

        let refresh = self.source.is_some().then(|| {
            let icon = gpui::svg().path("icons/refresh.svg").size(u(16.)).text_color(rgb(theme::muted())).group_hover("browse-refresh", |s| s.text_color(rgb(theme::text())));
            let icon = if self.loading {
                icon.with_animation("browse-refresh-spin", Animation::new(std::time::Duration::from_millis(900)).repeat(), |s, t| {
                    s.with_transformation(gpui::Transformation::rotate(gpui::radians(std::f32::consts::TAU * t)))
                })
                .into_any_element()
            } else {
                icon.into_any_element()
            };
            div()
                .id("browse-refresh")
                .group("browse-refresh")
                .flex_none()
                .w(u(30.))
                .h(u(42.))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .child(icon)
                .tooltip(|_, cx| cx.new(|_| crate::Tip("Refresh".into())).into())
                .on_click(cx.listener(|this, _, _, cx| {
                    // Covers that failed get another try too.
                    this.covers = Default::default();
                    this.show(this.listing, cx);
                }))
        });

        let empty = self.source.is_some() && !self.loading && !self.failed && self.page > 0 && self.visible.is_empty();
        let hint = if !self.mangas.is_empty() {
            "All loaded entries are in your library.".into()
        } else if listing == Listing::Search && !self.query.is_empty() {
            format!("No results for “{}”. Try fewer words.", self.query)
        } else {
            format!("{title} has nothing here right now. Try another listing or come back later.")
        };
        let broken = self.failed && self.visible.is_empty();
        let failed_view = div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .pb(u(80.))
            .child(div().text_size(u(48.)).text_color(rgb(theme::muted())).child("( x_x )"))
            .child(div().text_size(u(18.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(theme::text())).child("The shelf won't open"))
            .child(div().max_w(u(560.)).text_color(rgb(theme::accent_text())).child(self.status.clone()))
            .child(div().pt(u(12.)).flex().gap_2().child(segment("retry", "Try again", false).border_1().border_color(rgb(theme::line())).on_click(cx.listener(|this, _, _, cx| {
                this.failed = false;
                this.load_next_page(cx);
            })))
            .children(self.open_site_button(cx)));
        let placeholder = div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .pb(u(80.))
            .child(div().text_size(u(48.)).text_color(rgb(theme::muted())).child("( o_O )"))
            .child(div().text_size(u(18.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(theme::text())).child("The shelf is empty"))
            .child(div().text_color(rgb(theme::muted())).child(hint))
            .when(self.has_next, |d| d.child(segment("more-hidden", "Load more", false)
                .on_click(cx.listener(|this, _, _, cx| this.load_next_page(cx)))));

        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .child(
                div()
                    .px(u(PAD))
                    .pt(u(10.))
                    .pb(u(12.))
                    .flex()
                    .flex_wrap()
                    .items_end()
                    .gap_4()
                    .child(div().flex_none().max_w_full().child(heading(&title, note)))
                    .child(div().ml_auto().flex().flex_wrap().gap_2().children(refresh).children(self.open_site_button(cx))
                        .child(crate::catalog::chip("browse-hide", "Hide in library", hide).on_click(cx.listener(|this, _, _, cx| {
                            this.grid = UniformListScrollHandle::new();
                            this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.hide_library_browse = !p.hide_library_browse));
                        }))).child(self.listing_switch.render("listing", cx.listener(|this, i: &usize, _, cx| {
                        this.listing_switch.pick(*i);
                        if let Some(&listing) = this.listings.get(*i)
                            && listing != Listing::Search
                        {
                            this.show(listing, cx);
                        }
                    }))).when(!self.filters.is_empty(), |d| {
                        let n = filters::changed(&self.filters, &self.filter_defaults);
                        let label = if n > 0 { format!("Filters · {n}") } else { "Filters".into() };
                        d.child(
                            div().p_1().rounded(u(20.)).border_1().border_color(rgb(theme::line())).child(segment("filters", label, self.filters_open).on_click(cx.listener(|this, _, _, cx| {
                                this.filters_open = !this.filters_open;
                                cx.notify();
                            }))),
                        )
                    }).when(self.source.is_some(), |d| {
                        d.child(
                            div().p_1().rounded(u(20.)).border_1().border_color(rgb(theme::line())).child(segment("saved-searches", "Saved", self.saved_open).on_click(cx.listener(|this, _, _, cx| {
                                this.saved_open = !this.saved_open;
                                cx.notify();
                            }))),
                        )
                    }))
                    .child(div().flex_1().min_w(u(180.)).max_w(u(260.)).child(self.search.clone())),
            )
            .when(self.failed && !broken, |d| {
                d.child(
                    div()
                        .px(u(PAD))
                        .pt(u(16.))
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(div().min_w_0().text_size(u(14.)).text_color(rgb(theme::accent_text())).child(self.status.clone()))
                        .child(segment("retry", "Try again", false).border_1().border_color(rgb(theme::line())).on_click(cx.listener(|this, _, _, cx| {
                            this.failed = false;
                            this.load_next_page(cx);
                        })))
                        .children(self.open_site_button(cx)),
                )
            })
            .child(if broken {
                failed_view.into_any_element()
            } else if empty {
                placeholder.into_any_element()
            } else {
                uniform_list(
                    "grid",
                    rows,
                    cx.processor(move |this, range: Range<usize>, window, cx| {
                        if range.end + 2 >= rows {
                            cx.defer_in(window, |this, _, cx| this.load_next_page(cx));
                        }
                        range
                            .map(|row| {
                                let start = row * cols;
                                let end = (start + cols).min(this.visible.len());
                                let cards: Vec<_> = (start..end).map(|i| this.card(this.visible[i], cx)).collect();
                                div().flex().gap(u(GAP)).px(u(PAD)).py(u(GAP / 2.)).children(cards)
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.grid)
                .flex_1()
                .into_any_element()
            })
            .children((!broken && !empty).then(|| crate::scrollbar("browse-grid", self.grid.clone())))
            .children(drawer)
            .children(self.saved_open.then(|| {
                let src_id = self.source.as_ref().map(|s| s.id.clone()).unwrap_or_default();
                let presets = self.store.read(cx).saved_searches(&src_id);
                div()
                    .id("saved-search-drawer")
                    .occlude()
                    .absolute()
                    .top(u(92.))
                    .right(u(PAD))
                    .w(u(340.))
                    .p(u(14.))
                    .rounded(u(12.))
                    .bg(rgb(theme::surface()))
                    .border_1()
                    .border_color(rgb(theme::line()))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap(u(10.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().font_weight(FontWeight::SEMIBOLD).child("Saved searches"))
                            .child(small_button("ss-close", "Close", false).on_click(cx.listener(|this, _, _, cx| {
                                this.saved_open = false;
                                cx.notify();
                            }))),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(u(6.))
                            .child(div().flex_1().child(self.save_name.clone()))
                            .child(small_button("ss-save", "Save", true).on_click(cx.listener(|this, _, _, cx| {
                                let Some(src) = this.source.as_ref().map(|s| s.id.clone()) else { return };
                                this.sync_filter_texts(cx);
                                let name = this.save_name.read(cx).text.trim().to_string();
                                let name = if name.is_empty() {
                                    if this.query.is_empty() { "Preset".into() } else { this.query.clone() }
                                } else {
                                    name
                                };
                                let q = this.query.clone();
                                let fjson = serde_json::to_string(&this.filters).unwrap_or_else(|_| "[]".into());
                                this.store.update(cx, |s, cx| s.add_saved_search(&src, &name, &q, &fjson, cx));
                                this.save_name.update(cx, |i, cx| i.clear(cx));
                                cx.notify();
                            }))),
                    )
                    .when(presets.is_empty(), |d| d.child(div().text_size(u(12.5)).text_color(rgb(theme::faint())).child("No saved searches for this source yet.")))
                    .children(presets.into_iter().map(|p| {
                        let (pid, pq, pf) = (p.id, p.query.clone(), p.filters_json.clone());
                        div()
                            .id(("ss-row", pid as usize))
                            .px(u(10.))
                            .py(u(6.))
                            .rounded(u(6.))
                            .flex()
                            .items_center()
                            .gap(u(8.))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(theme::hover())))
                            .child(div().flex_1().min_w_0().truncate().child(p.name))
                            .child(small_button(("ss-del", pid as usize), "✕", false).on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.store.update(cx, |s, cx| s.remove_saved_search(pid, cx));
                                cx.notify();
                            })))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.saved_open = false;
                                this.query = pq.clone();
                                this.search.update(cx, |i, cx| i.set_text(pq.clone(), cx));
                                if let Ok(fs) = serde_json::from_str::<Vec<Value>>(&pf) && !fs.is_empty() {
                                    this.filters = fs;
                                    this.filter_inputs = filters::text_inputs(&this.filters, cx);
                                }
                                this.show(Listing::Search, cx);
                            }))
                    }))
            }))
    }
}
