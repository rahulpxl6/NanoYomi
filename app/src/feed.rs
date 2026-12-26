//! Komikku-style universal Feed: latest releases across all enabled sources in one view.

use crate::browse::OpenManga;
use crate::catalog::small_button;
use crate::covers::{CARD_H, CARD_W, Covers, Fetch, cover, mark_in_library};
use crate::global::SeeAll;
use crate::images::ImageCache;
use crate::registry::Registry;
use crate::store::Store;
use crate::{Source, heading, theme, u, ui};
use gpui::{
    AnyElement, Context, Entity, EventEmitter, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, ScrollHandle, SharedString, StatefulInteractiveElement, Styled,
    Subscription, Task, Window, div, prelude::FluentBuilder, rgb,
};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

const PAD: f32 = crate::ui::PAGE_PAD;
const CARD: f32 = 132.;
const MAX_CONCURRENT: usize = 3;

struct ShelfData {
    items: Vec<Value>,
    shown: usize,
    page: u32,
    has_more: bool,
    loading_more: bool,
    supports_latest: bool,
}

const SHELF_BATCH: usize = 24;

enum ShelfState {
    Loading,
    Loaded(ShelfData),
    Failed(String),
}

pub struct Feed {
    registry: Entity<Registry>,
    store: Entity<Store>,
    cache: Entity<ImageCache>,
    covers: Covers,
    rows: Vec<(Source, ShelfState)>,
    shelves: Vec<ScrollHandle>,
    slides: HashMap<usize, Task<()>>,
    scroll: ScrollHandle,
    filter_source: Option<String>,
    filter_category: Option<String>,
    generation: u64,
    loaded_once: bool,
    _subs: Vec<Subscription>,
}

impl EventEmitter<OpenManga> for Feed {}
impl EventEmitter<SeeAll> for Feed {}

impl Feed {
    pub fn new(registry: Entity<Registry>, store: Entity<Store>, cache: Entity<ImageCache>, cx: &mut Context<Self>) -> Self {
        let subs = vec![cx.observe(&registry, |this, reg, cx| {
            if reg.read(cx).ready && !this.loaded_once {
                this.refresh(cx);
            }
        }), cx.observe(&store, |_, _, cx| cx.notify())];
        let mut feed = Feed {
            registry,
            store,
            cache,
            covers: Covers::default(),
            rows: vec![],
            shelves: vec![],
            slides: Default::default(),
            scroll: ScrollHandle::new(),
            filter_source: None,
            filter_category: None,
            generation: 0,
            loaded_once: false,
            _subs: subs,
        };
        if feed.registry.read(cx).ready {
            feed.refresh(cx);
        }
        feed
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let sources: Vec<(Source, bool)> = {
            let reg = self.registry.read(cx);
            reg.browsable(self.store.read(cx))
                .into_iter()
                .filter(|s| s.id != crate::local::SOURCE_ID)
                .filter_map(|info| Some((reg.source(&info.id)?, info.supports_latest)))
                .collect()
        };
        if sources.is_empty() {
            self.rows.clear();
            self.shelves.clear();
            return cx.notify();
        }
        self.loaded_once = true;
        self.generation += 1;
        let generation = self.generation;
        self.rows = sources.iter().map(|(s, _)| (s.clone(), ShelfState::Loading)).collect();
        self.shelves = sources.iter().map(|_| ScrollHandle::new()).collect();
        self.slides.clear();
        self.scroll = ScrollHandle::new();
        let queue: Arc<Mutex<VecDeque<(usize, Source, bool)>>> = Arc::new(Mutex::new(
            sources.into_iter().enumerate().map(|(i, (s, lat))| (i, s, lat)).collect(),
        ));
        let workers = queue.lock().unwrap_or_else(|e| e.into_inner()).len().clamp(1, MAX_CONCURRENT);
        cx.spawn(async move |this, cx| {
            let mut tasks = Vec::with_capacity(workers);
            for _ in 0..workers {
                let (this, queue) = (this.clone(), queue.clone());
                let mut cx = cx.clone();
                tasks.push(async move {
                    loop {
                        let next = queue.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
                        let Some((i, source, supports_latest)) = next else { break };
                        let op = if supports_latest { "latest" } else { "popular" };
                        let result = source.call(&mut cx, op, json!({ "page": 1 })).await;
                        let Ok(()) = this.update(&mut cx, |this, cx| {
                            if this.generation != generation || i >= this.rows.len() {
                                return;
                            }
                            this.rows[i].1 = match result {
                                Ok(v) => {
                                    let items = v["mangas"].as_array().cloned().unwrap_or_default();
                                    let has_more = v["hasNextPage"].as_bool().unwrap_or(!items.is_empty());
                                    ShelfState::Loaded(ShelfData { items, shown: SHELF_BATCH, page: 1, has_more, loading_more: false, supports_latest })
                                }
                                Err(e) => ShelfState::Failed(e),
                            };
                            cx.notify();
                        }) else {
                            break;
                        };
                    }
                });
            }
            futures::future::join_all(tasks).await;
        })
        .detach();
        cx.notify();
    }

    fn load_more(&mut self, i: usize, cx: &mut Context<Self>) {
        let (source, next_page, op, generation) = match &mut self.rows.get_mut(i).map(|(s, st)| (s, st)) {
            Some((_, ShelfState::Loaded(data))) if data.shown < data.items.len() => {
                data.shown += SHELF_BATCH;
                cx.notify();
                return;
            }
            Some((source, ShelfState::Loaded(data))) if data.has_more && !data.loading_more => {
                data.loading_more = true;
                let op = if data.supports_latest { "latest" } else { "popular" };
                (source.clone(), data.page + 1, op, self.generation)
            }
            _ => return,
        };
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = source.call(cx, op, json!({ "page": next_page })).await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation || i >= this.rows.len() {
                    return;
                }
                if let ShelfState::Loaded(data) = &mut this.rows[i].1 {
                    data.loading_more = false;
                    match res {
                        Ok(v) => {
                            let fresh = v["mangas"].as_array().cloned().unwrap_or_default();
                            let existing: std::collections::HashSet<String> = data
                                .items
                                .iter()
                                .filter_map(|m| m["url"].as_str().map(str::to_owned))
                                .collect();
                            let mut added = 0usize;
                            for m in fresh {
                                let u = m["url"].as_str().unwrap_or_default();
                                if u.is_empty() || !existing.contains(u) {
                                    data.items.push(m);
                                    added += 1;
                                }
                            }
                            data.page = next_page;
                            data.shown += SHELF_BATCH;
                            data.has_more = v["hasNextPage"].as_bool().unwrap_or(added > 0) && added > 0;
                        }
                        Err(_) => {
                            data.has_more = false;
                        }
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn page(&mut self, i: usize, dir: i32, cx: &mut Context<Self>) {
        if let Some(slide) = crate::library::page_shelf(self.shelves[i].clone(), dir, cx) {
            self.slides.insert(i, slide);
        }
    }

    fn row(&mut self, i: usize, near_vertical: bool, view_w: f32, cx: &mut Context<Self>) -> AnyElement {
        let source = self.rows[i].0.clone();
        let label = if source.lang.is_empty() || source.lang == "en" {
            source.name.clone()
        } else {
            format!("{} · {}", source.name, source.lang)
        };
        let body: AnyElement = match &self.rows[i].1 {
            ShelfState::Loading => div()
                .flex()
                .flex_col()
                .gap(u(10.))
                .child(div().text_size(u(12.)).font_family(crate::fonts::mono()).text_color(rgb(theme::faint())).child("Loading latest releases…"))
                .child(
                    div().flex().gap(u(14.)).overflow_hidden().children((0..6).map(|_| {
                        div().w(u(CARD)).flex_none().flex().flex_col().gap(u(6.))
                            .child(div().w(u(CARD)).h(u(CARD * CARD_H / CARD_W)).rounded(u(8.)).bg(rgb(theme::surface())).border_1().border_color(rgb(theme::rule())))
                            .child(div().w(u(CARD * 0.72)).h(u(11.)).rounded(u(4.)).bg(rgb(theme::surface())))
                    })),
                )
                .into_any_element(),
            ShelfState::Failed(e) => div()
                .py(u(8.))
                .text_size(u(13.))
                .text_color(rgb(theme::accent_text()))
                .child(e.clone())
                .into_any_element(),
            ShelfState::Loaded(data) if data.items.is_empty() => div()
                .py(u(8.))
                .text_size(u(13.))
                .text_color(rgb(theme::faint()))
                .child("No releases returned.")
                .into_any_element(),
            ShelfState::Loaded(data) => {
                let (shown_limit, has_more, loading_more) = (data.shown, data.has_more || data.items.len() > data.shown, data.loading_more);
                let store = self.store.read(cx);
                let list: Vec<_> = data.items.iter().filter(|m| {
                    !store.prefs().hide_library_feed || !store.in_visible_library(crate::store::Area::Library, &source.id, m["url"].as_str().unwrap_or_default())
                }).take(shown_limit).cloned().collect();
                let shelf_x = (-f32::from(self.shelves[i].offset().x) / crate::zoom()).max(0.);
                let stride = CARD + 14.;
                let h_first = (shelf_x / stride).floor() as usize;
                let h_vis = ((view_w / stride).ceil() as usize).max(4);
                let h_lo = h_first.saturating_sub(4);
                let h_hi = h_first + h_vis + 8;
                let mut cards: Vec<AnyElement> = list
                    .into_iter()
                    .enumerate()
                    .map(|(j, manga)| {
                        let title = manga["title"].as_str().unwrap_or("Untitled").to_string();
                        let url = manga["thumbnailUrl"].as_str().map(str::to_string);
                        let murl = manga["url"].as_str().unwrap_or_default();
                        let in_lib = self.store.read(cx).in_visible_library(crate::store::Area::Library, &source.id, murl);
                        let image = if near_vertical && j >= h_lo && j <= h_hi {
                            self.covers.get(&self.cache, Some(Fetch::Cover(source.clone())), url.as_deref(), |f: &mut Feed| &mut f.covers, cx)
                        } else {
                            self.covers.peek(&self.cache, url.as_deref(), cx)
                        };
                        let (open_src, open_manga) = (source.clone(), manga.clone());
                        let (menu_src, menu_manga) = (source.clone(), manga.clone());
                        div()
                            .id(SharedString::from(format!("feed-{i}-{j}")))
                            .w(u(CARD))
                            .flex_none()
                            .flex()
                            .flex_col()
                            .gap(u(6.))
                            .cursor_pointer()
                            .on_mouse_down(gpui::MouseButton::Right, move |ev, _, cx| {
                                crate::menu::show(menu_src.clone(), menu_manga.clone(), None, ev.position, cx)
                            })
                            .child(mark_in_library(cover(image, &title, CARD, CARD * CARD_H / CARD_W, 0), in_lib))
                            .child(div().text_size(u(12.5)).font_weight(FontWeight::MEDIUM).line_clamp(2).child(title))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(OpenManga { source: open_src.clone(), manga: open_manga.clone() });
                            }))
                            .into_any_element()
                    })
                    .collect();
                if has_more {
                    cards.push(
                        div()
                            .id(SharedString::from(format!("feed-more-{i}")))
                            .w(u(CARD))
                            .h(u(CARD * CARD_H / CARD_W))
                            .flex_none()
                            .rounded(u(8.))
                            .border_1()
                            .border_color(rgb(theme::line()))
                            .bg(rgb(theme::surface()))
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .gap(u(4.))
                            .cursor_pointer()
                            .hover(|s| s.border_color(rgb(theme::accent())).bg(rgb(theme::hover())))
                            .child(div().text_size(u(18.)).text_color(rgb(theme::accent_text())).child(if loading_more { "…" } else { "+" }))
                            .child(div().text_size(u(12.)).font_weight(FontWeight::MEDIUM).text_color(rgb(theme::muted())).child(if loading_more { "Loading…" } else { "Load more" }))
                            .on_click(cx.listener(move |this, _, _, cx| this.load_more(i, cx)))
                            .into_any_element(),
                    );
                }
                if cards.is_empty() {
                    div().text_size(u(13.)).text_color(rgb(theme::muted())).child("All releases are in your library.").into_any_element()
                } else {
                    let group = SharedString::from(format!("feed-shelf-{i}"));
                    let arrow = |dir: i32| {
                        let left = dir < 0;
                        let id = SharedString::from(format!("feed-arr-{i}-{dir}"));
                        crate::library::shelf_arrow(id, if left { "‹" } else { "›" }, left, group.clone(), cx.listener(move |this, _, _, cx| {
                            this.page(i, dir, cx);
                            cx.stop_propagation();
                        }))
                        .h(u(CARD * CARD_H / CARD_W))
                    };
                    div()
                        .relative()
                        .flex()
                        .group(group.clone())
                        .child(
                            div()
                                .id(SharedString::from(format!("feed-row-{i}")))
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .gap(u(14.))
                                .overflow_x_scroll()
                                .restrict_scroll_to_axis()
                                .track_scroll(&self.shelves[i])
                                .on_scroll(cx.listener(|_, _, _, cx| cx.notify()))
                                .pb(u(6.))
                                .children(cards),
                        )
                        .child(arrow(-1))
                        .child(arrow(1))
                        .into_any_element()
                }
            }
        };
        let see_all = matches!(&self.rows[i].1, ShelfState::Loaded(d) if !d.items.is_empty()).then(|| {
            let source_id = source.id.clone();
            div()
                .id(SharedString::from(format!("feed-all-{i}")))
                .cursor_pointer()
                .text_color(rgb(theme::accent_text()))
                .hover(|s| s.text_color(rgb(theme::text())))
                .child("See all ›")
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(SeeAll { source_id: source_id.clone(), query: String::new() });
                }))
        });
        div()
            .pt(u(24.))
            .flex()
            .flex_col()
            .gap(u(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(u(14.))
                    .font_family(crate::fonts::mono())
                    .text_size(u(12.))
                    .text_color(rgb(theme::muted()))
                    .child(label.to_uppercase())
                    .children(see_all),
            )
            .child(body)
            .into_any_element()
    }
}

impl Render for Feed {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let done = self.rows.iter().filter(|(_, r)| !matches!(r, ShelfState::Loading)).count();
        let note = if self.rows.is_empty() {
            "no sources yet".to_string()
        } else if done < self.rows.len() {
            format!("checking {done} of {} sources", self.rows.len())
        } else {
            format!("{} sources", self.rows.len())
        };
        let source_cats = self.store.read(cx).prefs().library_options.source_categories.clone();
        let cat_filter = self.filter_category.as_ref().and_then(|c| source_cats.get(c));
        let source_chips: Vec<(String, String)> = self.rows.iter().map(|(s, _)| (s.id.clone(), s.name.clone())).collect();
        let mut order: Vec<usize> = (0..self.rows.len())
            .filter(|&i| self.filter_source.as_deref().is_none_or(|id| self.rows[i].0.id == id))
            .filter(|&i| cat_filter.is_none_or(|ids| ids.contains(&self.rows[i].0.id)))
            .collect();
        order.sort_by_key(|&i| match &self.rows[i].1 {
            ShelfState::Loaded(d) if !d.items.is_empty() => 0,
            ShelfState::Loading => 1,
            _ => 2,
        });
        let vp = window.viewport_size();
        let view_h = f32::from(vp.height) / crate::zoom();
        let view_w = f32::from(vp.width) / crate::zoom();
        let scroll_y = (-f32::from(self.scroll.offset().y) / crate::zoom()).max(0.);
        let est_row_h = 290.;
        let r_lo = ((scroll_y / est_row_h).floor() as isize - 1).max(0) as usize;
        let r_hi = ((scroll_y + view_h) / est_row_h).ceil() as usize + 1;
        let rows: Vec<AnyElement> = order
            .into_iter()
            .enumerate()
            .map(|(pos, i)| self.row(i, pos >= r_lo && pos <= r_hi, view_w, cx))
            .collect();
        let page = div()
            .id("feed-scroll")
            .size_full()
            .overflow_y_scroll()
            .restrict_scroll_to_axis()
            .track_scroll(&self.scroll)
            .on_scroll(cx.listener(|_, _, _, cx| cx.notify()))
            .px(u(PAD))
            .pt(u(28.))
            .pb(u(40.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(u(12.))
                    .child(div().flex_1().min_w(u(200.)).child(heading("Feed", note)))
                    .child(ui::toggle_switch("feed-hide", self.store.read(cx).prefs().hide_library_feed, Some("Hide in library".into()))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.shelves = this.rows.iter().map(|_| ScrollHandle::new()).collect();
                            this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.hide_library_feed = !p.hide_library_feed));
                        })))
                    .child(small_button("feed-refresh", "Refresh", false).on_click(cx.listener(|this, _, _, cx| this.refresh(cx)))),
            )
            .when(source_chips.len() > 1 || !source_cats.is_empty(), |d| {
                d.child(
                    div()
                        .pt(u(14.))
                        .flex()
                        .flex_wrap()
                        .gap(u(4.))
                        .child(ui::scope_tab("feed-src-all", "All sources", None, self.filter_source.is_none() && self.filter_category.is_none()).on_click(cx.listener(|this, _, _, cx| {
                            this.filter_source = None;
                            this.filter_category = None;
                            cx.notify();
                        })))
                        .children(source_cats.keys().enumerate().map(|(ci, cname)| {
                            let on = self.filter_category.as_deref() == Some(cname.as_str());
                            let cname_c = cname.clone();
                            ui::scope_tab(("feed-scat", ci), format!("#{cname}"), None, on).on_click(cx.listener(move |this, _, _, cx| {
                                this.filter_source = None;
                                this.filter_category = if on { None } else { Some(cname_c.clone()) };
                                cx.notify();
                            }))
                        }))
                        .children(source_chips.into_iter().enumerate().map(|(ci, (sid, sname))| {
                            let on = self.filter_source.as_deref() == Some(sid.as_str());
                            ui::scope_tab(("feed-src", ci), sname, None, on).on_click(cx.listener(move |this, _, _, cx| {
                                this.filter_category = None;
                                this.filter_source = if on { None } else { Some(sid.clone()) };
                                cx.notify();
                            }))
                        })),
                )
            })
            .when(self.rows.is_empty(), |d| {
                d.child(
                    div()
                        .mt(u(28.))
                        .p(u(32.))
                        .rounded(u(12.))
                        .border_1()
                        .border_color(rgb(theme::line()))
                        .bg(rgb(theme::surface()))
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap(u(8.))
                        .child(div().text_size(u(15.)).font_weight(FontWeight::SEMIBOLD).child("Nothing in your Feed yet"))
                        .child(div().text_size(u(13.)).text_color(rgb(theme::muted())).child("Install extensions in Browse / Extensions to pull latest releases from all your sources here.")),
                )
            })
            .children(rows);
        div().size_full().child(page).child(crate::scrollbar("feed-scroll", self.scroll.clone()))
    }
}
