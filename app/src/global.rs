//! One search across every source you browse, each source's first page as a row of covers.

use crate::browse::OpenManga;
use crate::covers::{CARD_H, CARD_W, Covers, Fetch, cover, mark_in_library};
use crate::images::ImageCache;
use crate::input::{InputEvent, TextInput};
use crate::registry::Registry;
use crate::store::Store;
use crate::{Source, heading, theme, u, ui};
use gpui::{
    ScrollHandle,
    AnyElement, AppContext, Context, Entity, EventEmitter, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, StatefulInteractiveElement, Styled, Subscription, Task, Window, div, prelude::FluentBuilder, rgb,
};
use std::collections::HashMap;
use serde_json::{Value, json};

const PAD: f32 = crate::ui::PAGE_PAD;
const CARD: f32 = 120.;

enum Results {
    Loading,
    Found(Vec<Value>),
    Failed(String),
}

pub struct GlobalSearch {
    registry: Entity<Registry>,
    store: Entity<Store>,
    cache: Entity<ImageCache>,
    pub input: Entity<TextInput>,
    query: String,
    rows: Vec<(Source, Results)>,
    /// Held here so the position survives the reader covering this screen
    scroll: ScrollHandle,
    shelves: Vec<ScrollHandle>,
    /// The arrow slide running on each row
    slides: HashMap<usize, Task<()>>,
    covers: Covers,
    /// Bumped per search so late answers from the last one are dropped.
    generation: u64,
    recent: Vec<String>,
    pinned_only: bool,
    single_source: Option<String>,
    source_menu_open: bool,
    has_results: bool,
    _subs: Vec<Subscription>,
}

/// Asks for one source's own page with the same search, which loads every result
pub struct SeeAll {
    pub source_id: String,
    pub query: String,
}

impl EventEmitter<OpenManga> for GlobalSearch {}
impl EventEmitter<SeeAll> for GlobalSearch {}

fn should_record_global_search(incognito: bool, query: &str) -> bool {
    !incognito && !query.trim().is_empty()
}

impl GlobalSearch {
    pub fn new(registry: Entity<Registry>, store: Entity<Store>, cache: Entity<ImageCache>, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| TextInput::new("Search every source…", cx));
        let subs = vec![cx.subscribe(&input, |this, input, _: &InputEvent, cx| {
            let q = input.read(cx).text.trim().to_string();
            this.search(q, cx);
        }), cx.observe(&store, |_, _, cx| cx.notify())];
        let recent = store.read(cx).prefs().library_options.recent_global_searches.clone();
        GlobalSearch { registry, store, cache, input, query: String::new(), rows: vec![], scroll: ScrollHandle::new(), shelves: vec![], slides: Default::default(), covers: Covers::default(), generation: 0, recent, pinned_only: false, single_source: None, source_menu_open: false, has_results: false, _subs: subs }
    }

    pub fn search(&mut self, query: String, cx: &mut Context<Self>) {
        if query.is_empty() {
            return;
        }
        self.input.update(cx, |i, cx| i.set_text(query.clone(), cx));
        if should_record_global_search(self.store.read(cx).prefs().incognito, &query) {
            self.recent.retain(|r| r != &query);
            self.recent.insert(0, query.clone());
            self.recent.truncate(8);
            let saved_recent = self.recent.clone();
            self.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.library_options.recent_global_searches = saved_recent));
        }
        self.query = query.clone();
        self.generation += 1;
        let generation = self.generation;
        let registry = self.registry.read(cx);
        let store = self.store.read(cx);
        let pinned = &store.prefs().pinned;
        let mut sources: Vec<Source> = if let Some(ref sid) = self.single_source {
            registry.source(sid).into_iter().collect()
        } else {
            registry
                .browsable(store)
                .iter()
                .filter(|s| !self.pinned_only || pinned.contains(&s.pkg))
                .filter_map(|s| registry.source(&s.id))
                .collect()
        };
        if sources.is_empty() && self.pinned_only && self.single_source.is_none() {
            sources = registry.browsable(store).iter().filter_map(|s| registry.source(&s.id)).collect();
        }
        self.rows = sources.iter().map(|s| (s.clone(), Results::Loading)).collect();
        self.scroll = ScrollHandle::new();
        self.shelves = sources.iter().map(|_| ScrollHandle::new()).collect();
        self.slides.clear();
        // Bounded concurrency (5 workers) so large extension sets don't spike memory or get rate-limited.
        let queue = std::sync::Arc::new(std::sync::Mutex::new(
            sources.into_iter().enumerate().collect::<std::collections::VecDeque<_>>(),
        ));
        let workers = queue.lock().unwrap_or_else(|e| e.into_inner()).len().min(5);
        for _ in 0..workers {
            let queue = queue.clone();
            let query = query.clone();
            cx.spawn(async move |this, cx| {
                loop {
                    let next = {
                        let Ok(mut q) = queue.lock() else { break };
                        q.pop_front()
                    };
                    let Some((i, source)) = next else { break };
                    let stale = this.read_with(cx, |this, _| this.generation != generation).unwrap_or(true);
                    if stale {
                        break;
                    }
                    let result = if source.id == crate::local::SOURCE_ID {
                        let dir = this.read_with(cx, |this, cx| this.store.read(cx).local_dir()).ok();
                        let Some(dir) = dir else { continue };
                        let q = query.to_lowercase();
                        let mangas = cx.background_executor().spawn(async move {
                            crate::local::list_series(&dir).into_iter()
                                .filter(|m| m["title"].as_str().unwrap_or_default().to_lowercase().contains(&q))
                                .collect::<Vec<_>>()
                        }).await;
                        Ok(json!({ "mangas": mangas }))
                    } else {
                        source.call(cx, "search", json!({ "page": 1, "query": query })).await
                    };
                    let _ = this.update(cx, |this, cx| {
                        if this.generation != generation {
                            return;
                        }
                        this.rows[i].1 = match result {
                            Ok(v) => Results::Found(v["mangas"].as_array().cloned().unwrap_or_default()),
                            Err(e) => Results::Failed(e),
                        };
                        cx.notify();
                    });
                }
            })
            .detach();
        }
        cx.notify();
    }

    fn page(&mut self, i: usize, dir: i32, cx: &mut Context<Self>) {
        if let Some(slide) = crate::library::page_shelf(self.shelves[i].clone(), dir, cx) {
            self.slides.insert(i, slide);
        }
    }

    fn row(&mut self, i: usize, near_vertical: bool, view_w: f32, cx: &mut Context<Self>) -> AnyElement {
        let source = self.rows[i].0.clone();
        let label = if source.lang.is_empty() || source.lang == "en" { source.name.clone() } else { format!("{} · {}", source.name, source.lang) };
        let body: AnyElement = match &self.rows[i].1 {
            Results::Loading => div().h(u(CARD * CARD_H / CARD_W)).flex().items_center().text_color(rgb(theme::faint())).child("Searching…").into_any_element(),
            Results::Failed(e) => div().text_size(u(13.)).text_color(rgb(theme::accent_text())).child(e.clone()).into_any_element(),
            Results::Found(list) if list.is_empty() => div().text_size(u(13.)).text_color(rgb(theme::faint())).child("Nothing found").into_any_element(),
            Results::Found(list) => {
                let list = list.clone();
                let shelf_x = (-f32::from(self.shelves[i].offset().x) / crate::zoom()).max(0.);
                let stride = CARD + 14.;
                let h_first = (shelf_x / stride).floor() as usize;
                let h_vis = ((view_w / stride).ceil() as usize).max(4);
                let h_lo = h_first.saturating_sub(4);
                let h_hi = h_first + h_vis + 8;
                let cards: Vec<AnyElement> = list
                    .into_iter()
                    .enumerate()
                    .map(|(j, manga)| {
                        let title = manga["title"].as_str().unwrap_or("Untitled").to_string();
                        let url = manga["thumbnailUrl"].as_str().map(str::to_string);
                        let murl = manga["url"].as_str().unwrap_or_default();
                        let (in_lib, is_merged) = {
                            let st = self.store.read(cx);
                            let in_lib = st.in_visible_library(crate::store::Area::Library, &source.id, murl);
                            let is_merged = in_lib && {
                                let key = crate::store::LibraryOptions::series_key(&source.id, murl);
                                let merged = &st.prefs().library_options.merged_sources;
                                merged.contains_key(&key)
                                    || merged.values().any(|list| list.iter().any(|m| m.source == source.id && m.url == murl))
                            };
                            (in_lib, is_merged)
                        };
                        let image = if near_vertical && j >= h_lo && j <= h_hi {
                            self.covers.get(&self.cache, Some(Fetch::Cover(source.clone())), url.as_deref(), |g: &mut GlobalSearch| &mut g.covers, cx)
                        } else {
                            self.covers.peek(&self.cache, url.as_deref(), cx)
                        };
                        let source = source.clone();
                        let (menu_source, menu_manga) = (source.clone(), manga.clone());
                        let cover_el = div()
                            .relative()
                            .child(mark_in_library(cover(image, &title, CARD, CARD * CARD_H / CARD_W, 0), in_lib))
                            .when(is_merged, |d| {
                                d.child(
                                    div()
                                        .absolute()
                                        .top(u(6.))
                                        .right(u(6.))
                                        .px(u(6.))
                                        .py(u(2.))
                                        .rounded(u(8.))
                                        .bg(theme::with_alpha(theme::accent(), 0xE6))
                                        .font_family(crate::fonts::mono())
                                        .text_size(u(9.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(theme::on(theme::accent())))
                                        .child("MERGED"),
                                )
                            });
                        div()
                            .id(SharedString::from(format!("g-{i}-{j}")))
                            .w(u(CARD))
                            .flex_none()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .cursor_pointer()
                            .on_mouse_down(gpui::MouseButton::Right, move |ev, _, cx| crate::menu::show(menu_source.clone(), menu_manga.clone(), None, ev.position, cx))
                            .child(cover_el)
                            .child(div().text_size(u(12.5)).font_weight(FontWeight::MEDIUM).line_clamp(2).child(title))
                            .on_click(cx.listener(move |_, _, _, cx| cx.emit(OpenManga { source: source.clone(), manga: manga.clone() })))
                            .into_any_element()
                    })
                    .collect();
                let group = SharedString::from(format!("g-shelf-{i}"));
                let arrow = |dir: i32| {
                    let left = dir < 0;
                    let id = SharedString::from(format!("g-arrow-{i}-{dir}"));
                    crate::library::shelf_arrow(id, if left { "‹" } else { "›" }, left, group.clone(), cx.listener(move |this, _, _, cx| {
                        this.page(i, dir, cx);
                        cx.stop_propagation();
                    }))
                    // Centred on the cover, leaving the title below it out
                    .h(u(CARD * CARD_H / CARD_W))
                };
                let (back, on) = (arrow(-1), arrow(1));
                div()
                    .relative()
                    .flex()
                    .group(group.clone())
                    .child(div().id(SharedString::from(format!("g-row-{i}"))).flex_1().min_w_0().flex().gap(u(14.)).overflow_x_scroll().restrict_scroll_to_axis().track_scroll(&self.shelves[i]).on_scroll(cx.listener(|_, _, _, cx| cx.notify())).pb(u(6.)).children(cards))
                    .child(back)
                    .child(on)
                    .into_any_element()
            }
        };
        let see_all = matches!(&self.rows[i].1, Results::Found(l) if !l.is_empty()).then(|| {
            let (source_id, query) = (source.id.clone(), self.query.clone());
            div()
                .id(SharedString::from(format!("g-all-{i}")))
                .cursor_pointer()
                .text_color(rgb(theme::accent_text()))
                .hover(|s| s.text_color(rgb(theme::text())))
                .child("See all ›")
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(SeeAll { source_id: source_id.clone(), query: query.clone() })))
        });
        div()
            .pt(u(24.))
            .flex()
            .flex_col()
            .gap(u(10.))
            .child(div().flex().gap(u(14.)).font_family(crate::fonts::mono()).text_size(u(12.)).text_color(rgb(theme::muted())).child(label.to_uppercase()).children(see_all))
            .child(body)
            .into_any_element()
    }
}

impl Render for GlobalSearch {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let done = self.rows.iter().filter(|(_, r)| !matches!(r, Results::Loading)).count();
        let note = if self.query.is_empty() {
            String::new()
        } else if done < self.rows.len() {
            format!("“{}” · {done} of {} sources", self.query, self.rows.len())
        } else {
            format!("“{}” · {} sources", self.query, self.rows.len())
        };
        // Sources with results first, so the useful rows are at the top.
        let mut order: Vec<usize> = (0..self.rows.len()).collect();
        if self.has_results {
            order.retain(|&i| matches!(&self.rows[i].1, Results::Found(list) if !list.is_empty()));
        }
        order.sort_by_key(|&i| match &self.rows[i].1 {
            Results::Found(l) if !l.is_empty() => 0,
            Results::Loading => 1,
            _ => 2,
        });
        let vp = window.viewport_size();
        let view_h = f32::from(vp.height) / crate::zoom();
        let view_w = f32::from(vp.width) / crate::zoom();
        let scroll_y = (-f32::from(self.scroll.offset().y) / crate::zoom()).max(0.);
        let est_row_h = 270.;
        let r_lo = ((scroll_y / est_row_h).floor() as isize - 1).max(0) as usize;
        let r_hi = ((scroll_y + view_h) / est_row_h).ceil() as usize + 1;
        let rows: Vec<AnyElement> = order
            .into_iter()
            .enumerate()
            .map(|(pos, i)| self.row(i, pos >= r_lo && pos <= r_hi, view_w, cx))
            .collect();
        let recent = self.recent.clone();
        let (total_sources, pinned_count, all_src_list) = {
            let reg = self.registry.read(cx);
            let store = self.store.read(cx);
            let all = reg.browsable(store);
            let p = all.iter().filter(|s| store.prefs().pinned.contains(&s.pkg)).count();
            let list: Vec<(String, String)> = all.iter().map(|s| (s.id.clone(), s.name.clone())).collect();
            (all.len(), p, list)
        };
        let pinned_only = self.pinned_only;
        let single_label = self
            .single_source
            .as_deref()
            .and_then(|id| all_src_list.iter().find(|(sid, _)| sid == id).map(|(_, n)| n.clone()))
            .unwrap_or_else(|| "One source ▾".into());
        let src_picker = div()
            .relative()
            .child(
                crate::catalog::chip("gs-scope-one", single_label, self.single_source.is_some()).on_click(cx.listener(|this, _, _, cx| {
                    this.source_menu_open = !this.source_menu_open;
                    cx.notify();
                })),
            )
            .when(self.source_menu_open, |d| {
                let menu = div()
                    .id("gs-src-menu")
                    .mt(u(4.))
                    .w(u(220.))
                    .max_h(u(300.))
                    .overflow_y_scroll()
                    .p(u(5.))
                    .rounded(u(10.))
                    .border_1()
                    .border_color(rgb(theme::line()))
                    .bg(rgb(theme::surface()))
                    .shadow_lg()
                    .occlude()
                    .flex()
                    .flex_col()
                    .gap(u(2.))
                    .children(all_src_list.into_iter().enumerate().map(|(si, (sid, sname))| {
                        let on = self.single_source.as_deref() == Some(sid.as_str());
                        div()
                            .id(("gs-src-opt", si))
                            .px(u(10.))
                            .py(u(6.))
                            .rounded(u(6.))
                            .text_size(u(12.5))
                            .cursor_pointer()
                            .text_color(rgb(if on { theme::accent_text() } else { theme::body() }))
                            .when(on, |d| d.bg(rgb(theme::hover())))
                            .hover(|s| s.bg(rgb(theme::hover())))
                            .child(sname)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.single_source = Some(sid.clone());
                                this.pinned_only = false;
                                this.source_menu_open = false;
                                let q = this.query.clone();
                                if !q.is_empty() {
                                    this.search(q, cx);
                                } else {
                                    cx.notify();
                                }
                            }))
                    }))
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.source_menu_open = false;
                        cx.notify();
                    }));
                d.child(div().absolute().left_0().top(u(34.)).child(gpui::deferred(gpui::anchored().anchor(gpui::Anchor::TopLeft).child(menu)).with_priority(3)))
            });
        let scope_chips = div()
            .flex()
            .items_center()
            .gap(u(6.))
            .child(crate::catalog::chip("gs-scope-all", format!("All · {total_sources}"), !pinned_only && self.single_source.is_none()).on_click(cx.listener(|this, _, _, cx| {
                this.pinned_only = false;
                this.single_source = None;
                this.source_menu_open = false;
                let q = this.query.clone();
                if !q.is_empty() {
                    this.search(q, cx);
                } else {
                    cx.notify();
                }
            })))
            .when(pinned_count > 0, |d| {
                d.child(crate::catalog::chip("gs-scope-pinned", format!("Pinned · {pinned_count}"), pinned_only && self.single_source.is_none()).on_click(cx.listener(|this, _, _, cx| {
                    this.pinned_only = true;
                    this.single_source = None;
                    this.source_menu_open = false;
                    let q = this.query.clone();
                    if !q.is_empty() {
                        this.search(q, cx);
                    } else {
                        cx.notify();
                    }
                })))
            })
            .child(src_picker);
        let page = div()
            .id("global-search")
            .size_full()
            .overflow_y_scroll()
            // Without this a sideways swipe over a row also moves the page up and down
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
                    .items_end()
                    .gap_4()
                    .child(div().flex_1().min_w_0().child(heading("Global search", note)))
                    .child(scope_chips)
                    .child(crate::catalog::chip("gs-has-results", "Has results", self.has_results)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.has_results = !this.has_results;
                            this.scroll.set_offset(Default::default());
                            cx.notify();
                        })))
                    .child(div().w(u(360.)).max_w_full().child(self.input.clone())),
            )
            .when(!recent.is_empty() && !self.query.is_empty(), |d| {
                d.child(
                    div()
                        .pt(u(12.))
                        .flex()
                        .flex_wrap()
                        .gap(u(6.))
                        .children(recent.clone().into_iter().enumerate().map(|(ri, rq)| {
                            let q_click = rq.clone();
                            crate::catalog::chip(("g-recent", ri), rq, self.query == q_click).on_click(cx.listener(move |this, _, _, cx| this.search(q_click.clone(), cx)))
                        })),
                )
            })
            .when(self.query.is_empty(), |d| {
                let target_label = if pinned_only && pinned_count > 0 {
                    format!("{pinned_count} pinned sources")
                } else {
                    format!("{total_sources} enabled sources")
                };
                let recent_block = (!recent.is_empty()).then(|| {
                    div()
                        .pt(u(4.))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(u(8.))
                        .child(ui::section_label("RECENT SEARCHES", None))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .justify_center()
                                .gap(u(6.))
                                .children(recent.into_iter().enumerate().map(|(ri, rq)| {
                                    let q_click = rq.clone();
                                    crate::catalog::chip(("g-hero-recent", ri), rq, false).on_click(cx.listener(move |this, _, _, cx| this.search(q_click.clone(), cx)))
                                })),
                        )
                        .into_any_element()
                });
                d.child(ui::empty_state(
                    "icons/search.svg",
                    "Search across your sources",
                    format!("Type a title above and press Enter to query {target_label} simultaneously."),
                    recent_block,
                ))
            })
            .when(self.has_results && !self.query.is_empty() && rows.is_empty(), |d| {
                let message = if done < self.rows.len() { "Searching…" } else { "No results. Turn off Has results to see source details." };
                d.child(div().pt(u(24.)).text_color(rgb(theme::muted())).child(message))
            })
            .children(rows);
        div().size_full().child(page).child(crate::scrollbar("global-scroll", self.scroll.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::should_record_global_search;

    #[test]
    fn incognito_and_blank_queries_are_not_recorded() {
        assert!(!should_record_global_search(true, "Solo Leveling"));
        assert!(!should_record_global_search(false, "   "));
        assert!(should_record_global_search(false, "Solo Leveling"));
    }
}
