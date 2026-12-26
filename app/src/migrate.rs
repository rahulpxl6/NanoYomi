//! Migration, as in Mihon: move or copy a saved series to another source, keeping your place.

use crate::catalog::{chip, small_button};
use crate::covers::{CARD_H, CARD_W, Covers, Fetch, cover};
use crate::images::ImageCache;
use crate::input::{InputEvent, TextInput};
use crate::registry::Registry;
use crate::store::{Progress, Series, Store};
use crate::{Source, heading, theme, u};
use gpui::{
    AppContext, Context, Entity, EventEmitter, FontWeight, InteractiveElement, IntoElement, ParentElement, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Task, Window, div, prelude::FluentBuilder, rgb,
};
use serde_json::{Value, json};
use std::collections::HashMap;

const CARD: f32 = 0.7; // result covers at 70% of a library card

pub enum MigrateEvent {
    Cancel,
    Done { source: Source, manga: Value },
}

enum Found {
    Searching,
    Results {
        items: Vec<Value>,
        page: u32,
        has_more: bool,
        loading_more: bool,
    },
    Failed(String),
}

pub struct Migrate {
    scroll: gpui::ScrollHandle,
    registry: Entity<Registry>,
    store: Entity<Store>,
    cache: Entity<ImageCache>,
    from: Series,
    queue: Vec<Series>,
    done_count: usize,
    total_count: usize,
    /// The source being left, and how many of the series' chapters are downloaded from it
    old: Source,
    downloaded: usize,
    targets: Vec<(Source, Found)>,
    picked: Option<(usize, usize)>,
    query: Entity<TextInput>,
    covers: Covers,
    /// Where each source's row of results is scrolled to, and the arrow slide running on it
    shelves: Vec<ScrollHandle>,
    slides: HashMap<usize, Task<()>>,
    status: SharedString,
    busy: bool,
    generation: u64,
    debounce_task: Option<Task<()>>,
    last_query: String,
    _subs: Vec<Subscription>,
}

impl EventEmitter<MigrateEvent> for Migrate {}

impl Migrate {
    #[allow(dead_code)]
    pub fn new(from: Series, registry: &Entity<Registry>, store: Entity<Store>, cache: Entity<ImageCache>, cx: &mut Context<Self>) -> Self {
        Self::mass(from, vec![], registry, store, cache, cx)
    }

    pub fn mass(from: Series, queue: Vec<Series>, registry: &Entity<Registry>, store: Entity<Store>, cache: Entity<ImageCache>, cx: &mut Context<Self>) -> Self {
        let total_count = queue.len() + 1;
        let title = from.title().to_string();
        let query = cx.new(|cx| {
            let mut t = TextInput::new("Search for…", cx);
            t.text = title;
            t
        });
        let targets = {
            let r = registry.read(cx);
            r.browsable(store.read(cx)).iter().filter(|s| s.id != from.source && s.id != crate::local::SOURCE_ID).filter_map(|s| r.source(&s.id)).map(|s| (s, Found::Searching)).collect()
        };
        let old = registry.read(cx).source_or_saved(&from.source, &from.source_name);
        let downloaded = crate::downloads::downloaded(&old, from.title()).len();
        let last_query = query.read(cx).text.trim().to_string();
        let subs = vec![
            cx.subscribe(&query, |this, _, _: &InputEvent, cx| {
                this.debounce_task = None;
                this.last_query = this.query.read(cx).text.trim().to_string();
                this.search(cx);
            }),
            cx.observe(&query, |this, input, cx| {
                let q = input.read(cx).text.trim().to_string();
                if q == this.last_query || q.is_empty() {
                    return;
                }
                this.last_query = q;
                this.debounce_task = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(std::time::Duration::from_millis(350)).await;
                    let _ = this.update(cx, |this, cx| this.search(cx));
                }));
            }),
        ];
        let mut this = Migrate { scroll: Default::default(), registry: registry.clone(), store, cache, from, queue, done_count: 0, total_count, old, downloaded, targets, picked: None, query, covers: Covers::default(), shelves: vec![], slides: Default::default(), status: "".into(), busy: false, generation: 0, debounce_task: None, last_query, _subs: subs };
        this.search(cx);
        this
    }

    fn advance_queue(&mut self, cx: &mut Context<Self>) -> bool {
        if self.queue.is_empty() {
            return false;
        }
        let next = self.queue.remove(0);
        self.done_count += 1;
        let title = next.title().to_string();
        self.targets = {
            let r = self.registry.read(cx);
            r.browsable(self.store.read(cx)).iter().filter(|s| s.id != next.source && s.id != crate::local::SOURCE_ID).filter_map(|s| r.source(&s.id)).map(|s| (s, Found::Searching)).collect()
        };
        self.old = self.registry.read(cx).source_or_saved(&next.source, &next.source_name);
        self.downloaded = crate::downloads::downloaded(&self.old, next.title()).len();
        self.from = next;
        self.picked = None;
        self.status = "".into();
        self.query.update(cx, |q, cx| q.set_text(title, cx));
        self.search(cx);
        true
    }

    fn page(&mut self, t: usize, dir: i32, cx: &mut Context<Self>) {
        if let Some(slide) = crate::library::page_shelf(self.shelves[t].clone(), dir, cx) {
            self.slides.insert(t, slide);
        }
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        self.picked = None;
        self.shelves = self.targets.iter().map(|_| ScrollHandle::new()).collect();
        self.slides.clear();
        let query = self.query.read(cx).text.trim().to_string();
        for (i, (source, found)) in self.targets.iter_mut().enumerate() {
            *found = Found::Searching;
            let (source, query, generation) = (source.clone(), query.clone(), self.generation);
            cx.spawn(async move |this, cx| {
                let result = source.call(cx, "search", json!({ "page": 1, "query": query })).await;
                let _ = this.update(cx, |this, cx| {
                    if this.generation != generation {
                        return;
                    }
                    this.targets[i].1 = match result {
                        Ok(v) => {
                            let items: Vec<Value> = v["mangas"]
                                .as_array()
                                .cloned()
                                .unwrap_or_default()
                                .into_iter()
                                .filter(|m| m["url"].as_str().is_some_and(|u| !u.is_empty()))
                                .collect();
                            let has_more = v["hasNextPage"].as_bool().unwrap_or(false) && !items.is_empty();
                            Found::Results { items, page: 1, has_more, loading_more: false }
                        }
                        Err(e) => Found::Failed(e),
                    };
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    fn load_more(&mut self, t: usize, cx: &mut Context<Self>) {
        let (source, next_page, query, generation) = match self.targets.get_mut(t) {
            Some((source, Found::Results { page, has_more, loading_more, .. })) if *has_more && !*loading_more => {
                *loading_more = true;
                (source.clone(), *page + 1, self.query.read(cx).text.trim().to_string(), self.generation)
            }
            _ => return,
        };
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = source.call(cx, "search", json!({ "page": next_page, "query": query })).await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation || t >= this.targets.len() {
                    return;
                }
                if let Found::Results { items, page, has_more, loading_more } = &mut this.targets[t].1 {
                    *loading_more = false;
                    match result {
                        Ok(v) => {
                            let mut existing: std::collections::HashSet<String> = items
                                .iter()
                                .filter_map(|m| m["url"].as_str().map(str::to_owned))
                                .collect();
                            let mut added = 0usize;
                            for m in v["mangas"].as_array().cloned().unwrap_or_default() {
                                let u = m["url"].as_str().unwrap_or_default();
                                if !u.is_empty() && existing.insert(u.to_owned()) {
                                    items.push(m);
                                    added += 1;
                                }
                            }
                            *page = next_page;
                            *has_more = v["hasNextPage"].as_bool().unwrap_or(added > 0) && added > 0;
                        }
                        Err(_) => {
                            *has_more = false;
                        }
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Saves the picked series, and drops the old record unless `keep_old` is set.
    fn migrate(&mut self, keep_old: bool, cx: &mut Context<Self>) {
        let Some((t, r)) = self.picked else { return };
        let Found::Results { items: results, .. } = &self.targets[t].1 else { return };
        let (source, manga, from) = (self.targets[t].0.clone(), results[r].clone(), self.from.clone());
        let prefs = self.store.read(cx).prefs();
        let (with_chapters, with_categories) = (!prefs.migrate_skip_chapters, !prefs.migrate_skip_categories);
        // A copy keeps the old series, so it keeps its downloads too
        let delete = !keep_old && prefs.migrate_delete_downloads && self.downloaded > 0;
        self.busy = true;
        self.status = format!("Fetching chapters from {}…", source.name).into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = source.call(cx, "update", json!({ "manga": manga, "chapters": [] })).await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                let v = match result {
                    Ok(v) => v,
                    Err(e) => {
                        this.status = format!("Couldn't load it: {e}").into();
                        return cx.notify();
                    }
                };
                // The host keeps the search result's URL and title when the details leave them out.
                let manga = v["manga"].clone();
                let chapters = v["chapters"].as_array().cloned().unwrap_or_default();
                let mut from = from.clone();
                if !from.chapters_loaded {
                    let loaded = this.store.update(cx, |store, _| {
                        store.ensure_chapters(&from.source, from.url());
                        store.get(&from.source, from.url()).map(|s| s.chapters.clone())
                    });
                    if let Some(ch) = loaded {
                        from.chapters = ch;
                        from.chapters_loaded = true;
                    }
                }
                from.migrate_read_marks();
                let progress = from.progress.as_ref().filter(|_| with_chapters).and_then(|p| map_progress(p, &from.chapters, &chapters));
                let (read, bookmarks) = if with_chapters { carry(&from, &chapters) } else { Default::default() };
                this.store.update(cx, |store, cx| {
                    store.update(&source.id, &source.name, &manga, cx, |s| {
                        s.manga = manga.clone();
                        s.chapters = std::sync::Arc::new(chapters);
                        s.in_library = from.in_library || s.in_library;
                        s.added_at = from.added_at;
                        if with_chapters {
                            s.migrate_read_marks();
                        }
                        if let Some(p) = progress {
                            s.set_progress(p);
                        }
                        s.mark(&read, true);
                        s.bookmarks.extend(bookmarks);
                        if with_categories {
                            s.categories = from.categories.clone();
                        }
                        if let Some(z) = from.reader.as_ref().and_then(|r| r.zoom).filter(|z| z.is_finite()) {
                            s.reader.get_or_insert_with(Default::default).zoom.get_or_insert(z);
                        }
                        for track in &from.tracks {
                            s.tracks.retain(|t| t.tracker != track.tracker);
                            s.tracks.push(track.clone());
                        }
                    });
                    if !keep_old {
                        // A record with no library entry and no progress gets dropped.
                        store.update(&from.source, &from.source_name, &from.manga, cx, |s| {
                            s.in_library = false;
                            // Reading history stays on the old series when it wasn't carried over
                            if with_chapters {
                                s.clear_progress();
                            }
                        });
                    }
                });
                if delete {
                    for chapter in from.chapters.iter() {
                        crate::downloads::delete(&this.old, from.title(), chapter);
                    }
                    crate::downloads::get(cx).update(cx, |_, cx| cx.notify());
                }
                if !this.advance_queue(cx) {
                    cx.emit(MigrateEvent::Done { source, manga });
                }
            });
        })
        .detach();
    }
}

/// The source's chapter number, or one read from the name when it's unset (as Mihon does).
pub fn chapter_number(c: &Value) -> Option<f64> {
    crate::chapter_num::chapter_number(c)
}

/// Reads the chapter number from a name string via the shared `chapter_num` parser.
pub fn name_number(name: &str) -> Option<f64> {
    crate::chapter_num::name_number(name)
}

/// The new chapters to mark read and to bookmark, matched by chapter number as Mihon does
fn carry(from: &Series, chapters: &[Value]) -> (Vec<String>, Vec<String>) {
    let url = |c: &Value| c["url"].as_str().unwrap_or_default().to_string();
    let read_to = from.chapters.iter().filter(|c| from.marks.get(&url(c)) == Some(&true)).filter_map(chapter_number).reduce(f64::max);
    let bookmarked: Vec<f64> = from.chapters.iter().filter(|c| from.bookmarks.contains(&url(c))).filter_map(chapter_number).collect();
    let pick = |keep: &dyn Fn(f64) -> bool| chapters.iter().filter(|c| chapter_number(c).is_some_and(keep)).map(url).collect();
    (pick(&|n| read_to.is_some_and(|to| n <= to)), pick(&|n| bookmarked.contains(&n)))
}

/// Finds the chapter with the same number, or else the same name.
pub fn map_progress(p: &Progress, old: &[Value], new: &[Value]) -> Option<Progress> {
    let old_ch = old.iter().find(|c| c["url"] == p.chapter_url.as_str());
    let number = old_ch.and_then(chapter_number).or_else(|| name_number(&p.chapter_name));
    let name = old_ch.and_then(|c| c["name"].as_str()).unwrap_or(&p.chapter_name).to_lowercase();
    let hit = number
        .and_then(|n| new.iter().find(|c| chapter_number(c).is_some_and(|m| (m - n).abs() < 0.001)))
        .or_else(|| new.iter().find(|c| c["name"].as_str().is_some_and(|s| s.to_lowercase() == name)))?;
    Some(Progress {
        chapter_url: hit["url"].as_str()?.to_string(),
        chapter_name: hit["name"].as_str().unwrap_or("Chapter").to_string(),
        page: p.page,
        pages: p.pages,
        at: p.at,
    })
}

impl Render for Migrate {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (w, h) = (CARD_W * CARD, CARD_H * CARD);
        let picked = self.picked;
        let mut rows = vec![];
        for t in 0..self.targets.len() {
            let name = self.targets[t].0.name.clone();
            let body = match &self.targets[t].1 {
                Found::Searching => div().text_size(u(13.)).text_color(rgb(theme::faint())).child("searching…").into_any_element(),
                Found::Failed(e) => div().text_size(u(13.)).text_color(rgb(theme::faint())).truncate().child(e.clone()).into_any_element(),
                Found::Results { items: list, .. } if list.is_empty() => div().text_size(u(13.)).text_color(rgb(theme::faint())).child("nothing found").into_any_element(),
                Found::Results { items: list, has_more, loading_more, .. } => {
                    let (has_more, loading_more) = (*has_more, *loading_more);
                    let list = list.clone();
                    let source = self.targets[t].0.clone();
                    let mut cards: Vec<_> = list
                        .iter()
                        .enumerate()
                        .map(|(r, m)| {
                            let title = m["title"].as_str().unwrap_or("Untitled").to_string();
                            let url = m["thumbnailUrl"].as_str().map(str::to_string);
                            let image = self.covers.get(&self.cache, Some(Fetch::Cover(source.clone())), url.as_deref(), |m: &mut Migrate| &mut m.covers, cx);
                            let on = picked == Some((t, r));
                            div()
                                .id(("pick", t * 1000 + r))
                                .flex_none()
                                .flex()
                                .flex_col()
                                .gap(u(6.))
                                .cursor_pointer()
                                .p(u(4.))
                                .rounded(u(6.))
                                .border_2()
                                .border_color(rgb(if on { theme::text() } else { theme::bg() }))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.picked = Some((t, r));
                                    cx.notify();
                                }))
                                .child(cover(image, &title, w, h, 0))
                                .child(div().w(u(w)).text_size(u(12.5)).line_clamp(2).child(title))
                                .into_any_element()
                        })
                        .collect();
                    if has_more {
                        cards.push(
                            div()
                                .id(("m-more", t))
                                .flex_none()
                                .w(u(w))
                                .h(u(h))
                                .mt(u(6.))
                                .rounded(u(6.))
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
                                .child(div().text_size(u(16.)).text_color(rgb(theme::accent_text())).child(if loading_more { "…" } else { "+" }))
                                .child(div().text_size(u(11.5)).text_color(rgb(theme::muted())).child(if loading_more { "Loading…" } else { "Load more" }))
                                .on_click(cx.listener(move |this, _, _, cx| this.load_more(t, cx)))
                                .into_any_element(),
                        );
                    }
                    let group = SharedString::from(format!("m-shelf-{t}"));
                    let arrow = |dir: i32| {
                        let left = dir < 0;
                        let id = SharedString::from(format!("m-arrow-{t}-{dir}"));
                        crate::library::shelf_arrow(id, if left { "‹" } else { "›" }, left, group.clone(), cx.listener(move |this, _, _, cx| {
                            this.page(t, dir, cx);
                            cx.stop_propagation();
                        }))
                        // Centred on the cover, inside the card's padding and border
                        .top(u(6.))
                        .h(u(h))
                    };
                    let (back, on) = (arrow(-1), arrow(1));
                    div()
                        .relative()
                        .flex()
                        .group(group.clone())
                        .child(div().id(("results", t)).flex_1().min_w_0().flex().gap(u(12.)).overflow_x_scroll().restrict_scroll_to_axis().track_scroll(&self.shelves[t]).children(cards))
                        .child(back)
                        .child(on)
                        .into_any_element()
                }
            };
            rows.push(
                div()
                    .py(u(14.))
                    .border_b_1()
                    .border_color(rgb(theme::rule()))
                    .flex()
                    .flex_col()
                    .gap(u(10.))
                    .child(div().font_family(crate::fonts::mono()).text_size(u(12.)).text_color(rgb(theme::muted())).child(name.to_uppercase()))
                    .child(body),
            );
        }
        let can = picked.is_some() && !self.busy;
        let prefs = self.store.read(cx).prefs();
        let mut choices = vec![("Chapters", !prefs.migrate_skip_chapters), ("Categories", !prefs.migrate_skip_categories)];
        if self.downloaded > 0 {
            choices.push(("Delete downloads", prefs.migrate_delete_downloads));
        }
        let choices: Vec<_> = choices
            .into_iter()
            .map(|(name, on)| {
                let label = if on { format!("✓ {name}") } else { name.to_string() };
                chip(name, label, on).on_click(cx.listener(move |this, _, _, cx| {
                    this.store.update(cx, |s, cx| {
                        s.edit_prefs(cx, |p| match name {
                            "Chapters" => p.migrate_skip_chapters = on,
                            "Categories" => p.migrate_skip_categories = on,
                            _ => p.migrate_delete_downloads = !on,
                        })
                    });
                    cx.notify();
                }))
            })
            .collect();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .px(u(40.))
                    .pt(u(28.))
                    .flex()
                    .items_end()
                    .gap_4()
                    .child(div().flex_1().min_w_0().child(heading(
                        if self.total_count > 1 { "Mass migrate" } else { "Migrate" },
                        if self.total_count > 1 {
                            format!("{}/{} · {} · from {}", self.done_count + 1, self.total_count, self.from.title(), self.from.source_name)
                        } else {
                            format!("{} · from {}", self.from.title(), self.from.source_name)
                        },
                    )))
                    .child(div().w(u(320.)).child(self.query.clone())),
            )
            .child(
                div()
                    .id("migrate-list")
                    .track_scroll(&self.scroll)
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    // Without this a sideways swipe over a row also moves the page up and down
                    .restrict_scroll_to_axis()
                    .px(u(40.))
                    .pt(u(8.))
                    .when(self.targets.is_empty(), |d| d.child(div().pt(u(24.)).text_color(rgb(theme::muted())).child("No other sources installed. Add one in Extensions.")))
                    .children(rows),
            )
            .child(crate::scrollbar("migrate-scroll", self.scroll.clone()))
            .child(
                div()
                    .px(u(40.))
                    .pt(u(14.))
                    .border_t_1()
                    .border_color(rgb(theme::line()))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(u(8.))
                    .child(div().mr(u(4.)).text_size(u(13.)).text_color(rgb(theme::muted())).child("Include"))
                    .children(choices),
            )
            .child(
                div()
                    .px(u(40.))
                    .py(u(14.))
                    .flex()
                    .items_center()
                    .gap(u(10.))
                    .child(div().flex_1().text_size(u(13.)).text_color(rgb(theme::muted())).child(if self.status.is_empty() {
                        SharedString::from("Pick the matching series. Chapters are matched by number.")
                    } else {
                        self.status.clone()
                    }))
                    .child(small_button("migrate-cancel", "Cancel", false).on_click(cx.listener(|_, _, _, cx| cx.emit(MigrateEvent::Cancel))))
                    .when(!self.queue.is_empty(), |d| {
                        d.child(small_button("migrate-skip", "Skip", false).on_click(cx.listener(|this, _, _, cx| {
                            this.advance_queue(cx);
                        })))
                    })
                    .child(small_button("migrate-copy", "Copy", false).when(can, |d| d.on_click(cx.listener(|this, _, _, cx| this.migrate(true, cx)))).when(!can, |d| d.opacity(0.4)))
                    .child(
                        small_button("migrate-move", "Migrate", true)
                            .when(can, |d| d.on_click(cx.listener(|this, _, _, cx| this.migrate(false, cx))))
                            .when(!can, |d| d.opacity(0.4))
                            .font_weight(FontWeight::SEMIBOLD),
                    ),
            )
    }
}

#[cfg(test)]
#[test]
fn read_chapters_and_bookmarks_carry_over_by_number() {
    let chapter = |url: &str, n: f64| json!({ "url": url, "name": format!("Ch. {n}"), "chapterNumber": n });
    let mut from = Series { source: "1".into(), source_name: "A".into(), manga: json!({}), in_library: true, added_at: 0, chapters: std::sync::Arc::new(vec![chapter("/a/3", 3.), chapter("/a/2", 2.), chapter("/a/1", 1.)]), progress: None, hidden_scanlators: vec![], scanlators_chosen: false, sync: None, sync1: None, marks: Default::default(), bookmarks: Default::default(), categories: vec![], tracks: vec![], independent_chapters: true, history_cleared_at: 0, chapter_progress: Default::default(), reader: None, chapter_count: 3, unread_count: 0, chapters_loaded: true };
    from.mark(&["/a/2".into()], true);
    from.toggle_bookmark("/a/3");
    let new = [chapter("/b/3", 3.), chapter("/b/2", 2.), chapter("/b/1", 1.)];
    assert_eq!(carry(&from, &new), (vec!["/b/2".to_string(), "/b/1".to_string()], vec!["/b/3".to_string()]), "everything up to the highest read chapter");
}

#[cfg(test)]
#[test]
fn progress_maps_by_number_then_name() {
    let p = Progress { chapter_url: "/a/5".into(), chapter_name: "Ch. 5".into(), page: 3, pages: 20, at: 1 };
    let old = vec![json!({"url":"/a/5","name":"Ch. 5","chapterNumber":5.0})];
    let new = vec![json!({"url":"/b/6","name":"Episode 6","chapterNumber":6.0}), json!({"url":"/b/5","name":"Episode 5","chapterNumber":5.0})];
    let m = map_progress(&p, &old, &new).unwrap();
    assert_eq!((m.chapter_url.as_str(), m.page), ("/b/5", 3));
    let by_name = vec![json!({"url":"/c/x","name":"ch. 5","chapterNumber":-1.0})];
    let old_unnumbered = vec![json!({"url":"/a/5","name":"Ch. 5","chapterNumber":-1.0})];
    assert_eq!(map_progress(&p, &old_unnumbered, &by_name).unwrap().chapter_url, "/c/x");
    assert!(map_progress(&p, &old, &[json!({"url":"/z","name":"Other","chapterNumber":9.0})]).is_none());
    // MangaDex leaves numbers unset, but the name still has them.
    let md = vec![json!({"url":"/a/5","name":"Ch.5 - Things I Memorized","chapterNumber":-1.0})];
    let comix = vec![json!({"url":"/c/5","name":"Chapter 5: Things I Memorized","chapterNumber":5.0})];
    assert_eq!(map_progress(&p, &md, &comix).unwrap().chapter_url, "/c/5");
    assert_eq!(name_number("Episode 12.5"), Some(12.5));
    assert_eq!(name_number("Vol.2 Ch.10"), Some(10.));
}
