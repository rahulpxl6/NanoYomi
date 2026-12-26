//! The right-click menu for a series, shared by every list of them.

use crate::browse::OpenManga;
use crate::library::Resume;
use crate::saved::OpenSaved;
use crate::store::{Series, Store, now_ms};
use crate::{theme, Source, u};
use gpui::{
    AnyElement, App, AppContext, Bounds, Context, Entity, EventEmitter, Global, InteractiveElement, IntoElement,
    MouseDownEvent, ParentElement, Pixels, Point, Render, ScrollHandle, StatefulInteractiveElement, Styled,
    Subscription, Window, div, prelude::FluentBuilder, px, rgb,
};
use serde_json::{Value, json};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

#[derive(Clone)]
struct Target {
    source: Source,
    manga: Value,
    /// The chapters on disk, when it was opened from Downloaded
    local: Option<Vec<Value>>,
}

impl Target {
    fn url(&self) -> &str {
        self.manga["url"].as_str().unwrap_or_default()
    }
}

type Detail = gpui::WeakEntity<crate::manga::MangaView>;

struct Duplicate {
    source: String,
    url: String,
    title: String,
    description: String,
}

struct PendingAdd {
    target: Target,
    detail: Option<Detail>,
    matches: Vec<Duplicate>,
}

pub struct SeriesMenu {
    pending: Option<PendingAdd>,
    store: Entity<Store>,
    open: Option<(Target, Point<Pixels>)>,
    menu_categories: bool,
    /// "Delete all chapters" takes a second click
    confirm_delete: bool,
    categories_scroll: ScrollHandle,
    /// Where the Categories row and its list were last drawn
    categories_row: Rc<Cell<Bounds<Pixels>>>,
    categories_list: Rc<Cell<Bounds<Pixels>>>,
    _sub: Subscription,
}

impl EventEmitter<OpenManga> for SeriesMenu {}
impl EventEmitter<OpenSaved> for SeriesMenu {}
impl EventEmitter<Resume> for SeriesMenu {}
impl EventEmitter<crate::library::BulkMigrate> for SeriesMenu {}

struct Shared(Entity<SeriesMenu>);
impl Global for Shared {}

pub fn init(store: Entity<Store>, cx: &mut App) -> Entity<SeriesMenu> {
    let menu = cx.new(|cx| SeriesMenu {
        _sub: cx.observe(&store, |_, _, cx| cx.notify()),
        store,
        pending: None,
        open: None,
        menu_categories: false,
        confirm_delete: false,
        categories_scroll: ScrollHandle::new(),
        categories_row: Default::default(),
        categories_list: Default::default(),
    });
    cx.set_global(Shared(menu.clone()));
    menu
}

pub fn show(source: Source, manga: Value, local: Option<Vec<Value>>, at: Point<Pixels>, cx: &mut App) {
    cx.global::<Shared>().0.clone().update(cx, |m, cx| {
        m.open = Some((Target { source, manga, local }, at));
        m.menu_categories = false;
        m.confirm_delete = false;
        m.categories_scroll = ScrollHandle::new();
        cx.notify();
    });
}

pub fn request_add(source: Source, manga: Value, detail: Option<Detail>, cx: &mut App) {
    cx.global::<Shared>().0.clone().update(cx, |menu, cx| {
        menu.check_add(Target { source, manga, local: None }, detail, cx);
    });
}

impl SeriesMenu {
    pub fn is_open(&self) -> bool {
        self.open.is_some() || self.pending.is_some()
    }

    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.pending = None;
        self.open = None;
        cx.notify();
    }

    /// Changes the series' record, creating it if needed
    fn edit(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Series)) {
        let Some((t, _)) = self.open.clone() else { return };
        self.store.update(cx, |store, cx| store.update(&t.source.id, &t.source.name, &t.manga, cx, f));
        crate::sync::run(self.store.clone(), cx);
        cx.notify();
    }

    fn add(&mut self, cx: &mut Context<Self>) {
        if let Some((target, _)) = self.open.take() {
            self.check_add(target, None, cx);
        }
    }

    fn check_add(&mut self, target: Target, detail: Option<Detail>, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let title = Series::title_key(target.manga["title"].as_str().unwrap_or_default());
        let tracks = store.get(&target.source.id, target.url()).map_or(&[][..], |s| s.tracks.as_slice());
        let matches: Vec<_> = store.all_series().iter()
            .filter(|s| s.matches_add(&target.source.id, target.url(), &title, tracks))
            .filter(|s| store.is_visible(crate::store::Area::Library, s, false))
            .map(|s| Duplicate {
                source: s.source.clone(),
                url: s.url().into(),
                title: s.title().into(),
                description: format!("{} · {} chapters", s.source_name, s.chapters.len()),
            }).collect();
        if matches.is_empty() {
            self.add_confirmed(target, detail, cx);
        } else {
            self.pending = Some(PendingAdd { target, detail, matches });
            cx.notify();
        }
    }

    fn add_confirmed(&mut self, t: Target, detail: Option<Detail>, cx: &mut Context<Self>) {
        self.close(cx);
        if self.store.read(cx).in_library(&t.source.id, t.url()) {
            return;
        }
        if let Some(view) = detail {
            // The detail panel owns the latest chapters and scanlator selection.
            cx.defer(move |cx| {
                let _ = view.update(cx, |v, cx| v.add_confirmed(cx));
            });
            return;
        }
        self.store.update(cx, |store, cx| {
            let defaults = store.default_category_ids();
            store.update(&t.source.id, &t.source.name, &t.manga, cx, |s| {
                s.in_library = true;
                s.added_at = now_ms();
                if s.categories.is_empty() {
                    s.categories = defaults;
                }
            });
        });
        crate::sync::run(self.store.clone(), cx);
        let known = self.store.read(cx).get(&t.source.id, t.url()).is_some_and(|s| s.chapter_count > 0 || !s.chapters.is_empty());
        let prefs = self.store.read(cx).prefs();
        let chapters = !known && !prefs.skip_fetch_chapters;
        let details = !prefs.skip_fetch_metadata && t.source.id != crate::local::SOURCE_ID
            && !t.manga["initialized"].as_bool().unwrap_or(false);
        if !(chapters || details) || !t.source.installed {
            return;
        }
        let store = self.store.clone();
        cx.spawn(async move |_, cx| {
            let v = if t.source.id == crate::local::SOURCE_ID {
                let path = std::path::PathBuf::from(t.url());
                let chapters = cx.background_executor().spawn(async move { crate::local::chapters(&path) }).await;
                json!({ "manga": t.manga, "chapters": chapters })
            } else {
                let Ok(v) = t.source.call(cx, "update", json!({ "manga": t.manga, "chapters": [], "needsDetails": details, "needsChapters": chapters })).await else { return };
                v
            };
            store.update(cx, |store, cx| {
                if store.in_library(&t.source.id, t.url()) {
                    store.update(&t.source.id, &t.source.name, &t.manga, cx, |s| {
                        if details && v["manga"].is_object() {
                            s.manga = v["manga"].clone();
                        }
                        if chapters && s.chapters.is_empty() && let Some(list) = v["chapters"].as_array() {
                            s.chapters = Arc::new(list.clone());
                        }
                    });
                }
            });
        })
        .detach();
    }

    fn resume(&mut self, cx: &mut Context<Self>) {
        let Some((t, _)) = self.open.clone() else { return };
        let saved = self.store.read(cx).get(&t.source.id, t.url());
        let chapters = t.local.clone().unwrap_or_else(|| saved.map(Series::visible).unwrap_or_default());
        let target = match saved {
            Some(s) => s.resume_at(&chapters),
            None => chapters.len().checked_sub(1).map(|i| (i, 0)),
        };
        // With nothing to read next, or no extension to read it with, the series page is the place to go
        let Some((index, page)) = target.filter(|_| t.local.is_some() || t.source.installed) else {
            return self.open_series(cx);
        };
        self.open = None;
        cx.notify();
        cx.emit(Resume { source: t.source, manga: t.manga, chapters: Arc::new(chapters), index, page });
    }

    fn open_series(&mut self, cx: &mut Context<Self>) {
        let Some((t, _)) = self.open.take() else { return };
        cx.notify();
        match t.local {
            Some(chapters) => cx.emit(OpenSaved { source: t.source, manga: t.manga, chapters }),
            None => cx.emit(OpenManga { source: t.source, manga: t.manga }),
        }
    }

    fn delete(&mut self, chapters: &[Value], cx: &mut Context<Self>) {
        let Some((t, _)) = self.open.take() else { return };
        for chapter in chapters {
            crate::downloads::delete(&t.source, t.manga["title"].as_str().unwrap_or_default(), chapter);
        }
        // The Downloaded page looks at the disk again when the downloads change
        crate::downloads::get(cx).update(cx, |_, cx| cx.notify());
        cx.notify();
    }

    fn mark_all(&mut self, urls: &[String], read: bool, cx: &mut Context<Self>) {
        let duplicates = self.store.read(cx).prefs().mark_duplicates_read;
        self.edit(cx, |s| s.mark_chapters(urls, read, duplicates));
        self.close(cx);
    }
}

/// Watches the whole window, since the pointer can leave the Categories row and its list for anywhere
fn on_leave(row: Rc<Cell<Bounds<Pixels>>>, list: Rc<Cell<Bounds<Pixels>>>, menu: Entity<SeriesMenu>) -> impl IntoElement {
    gpui::canvas(|_, _, _| {}, move |_, _, window, _| {
        window.on_mouse_event(move |ev: &gpui::MouseMoveEvent, phase, _, cx| {
            // A held button means the list's scrollbar is being dragged
            if phase != gpui::DispatchPhase::Bubble || ev.pressed_button.is_some() {
                return;
            }
            // Widened to cover the gap between the row and the list
            let (mut row, bridge) = (row.get(), px(7. * crate::zoom()));
            row.origin.x -= bridge;
            row.size.width += bridge * 2.;
            if !row.contains(&ev.position) && !list.get().contains(&ev.position) {
                menu.update(cx, |m, cx| {
                    m.menu_categories = false;
                    cx.notify();
                });
            }
        });
    })
    .absolute()
}

fn measure(into: Rc<Cell<Bounds<Pixels>>>) -> impl IntoElement {
    gpui::canvas(move |bounds, _, _| into.set(bounds), |_, _, _, _| {}).absolute().top_0().left_0().size_full()
}

impl SeriesMenu {
    /// Offers to undo a removal from the library
    fn undo_pill(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let store = self.store.read(cx);
        let message = match store.library_undo() {
            [] => return None,
            [one] => format!("Removed {} from library.", one.title()),
            many => format!("Removed {} series from library.", many.len()),
        };
        // Stays clear of the update notice in the same corner
        let bottom = if crate::update::pending(store).is_some() { 76. } else { 24. };
        let (undo, dismiss) = (self.store.clone(), self.store.clone());
        Some(
            div()
                .id("library-undo")
                .occlude()
                .absolute()
                .bottom(u(bottom))
                .right(u(24.))
                .h(u(52.))
                .max_w(u(480.))
                .pl(u(22.))
                .pr(u(12.))
                .flex()
                .items_center()
                .gap(u(14.))
                .rounded(u(26.))
                .border_1()
                .border_color(rgb(theme::line()))
                .bg(rgb(theme::surface()))
                .shadow_lg()
                .child(div().min_w_0().truncate().text_size(u(13.)).text_color(rgb(theme::body())).child(message))
                .child(crate::catalog::small_button("library-undo-button", "Undo", true).on_click(move |_, _, cx| {
                    undo.update(cx, |s, cx| s.undo_library_removal(cx));
                    crate::sync::run(undo.clone(), cx);
                }))
                .child(
                    div()
                        .id("library-undo-dismiss")
                        .flex_none()
                        .size(u(24.))
                        .rounded(u(12.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_color(rgb(theme::muted()))
                        .hover(|s| s.bg(rgb(theme::hover())).text_color(rgb(theme::text())))
                        .child(gpui::svg().path("icons/win-close.svg").size(u(12.)).text_color(rgb(theme::muted())))
                        .on_click(move |_, _, cx| dismiss.update(cx, |s, cx| s.dismiss_library_undo(cx))),
                )
                .into_any_element(),
        )
    }
}

impl Render for SeriesMenu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().absolute().top_0().left_0().size_full().children(self.undo_pill(cx)).children(self.panel(window, cx)).children(self.duplicate_modal(cx))
    }
}

impl SeriesMenu {
    fn duplicate_modal(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        use crate::catalog::small_button;
        let pending = self.pending.as_ref()?;
        let rows = pending.matches.iter().enumerate().map(|(i, entry)| {
            let (source, url) = (entry.source.clone(), entry.url.clone());
            div().flex().items_center().gap(u(12.)).py(u(10.)).border_b_1().border_color(rgb(theme::rule()))
                .child(div().flex_1().min_w_0()
                    .child(div().truncate().child(entry.title.clone()))
                    .child(div().truncate().text_size(u(12.)).text_color(rgb(theme::muted())).child(entry.description.clone())))
                .child(small_button(("duplicate-migrate", i), "Migrate", false).on_click(cx.listener(move |this, _, _, cx| {
                    this.close(cx);
                    if let Some(s) = this.store.read(cx).get(&source, &url).filter(|s| this.store.read(cx).is_visible(crate::store::Area::Library, s, false) && s.in_library).cloned() {
                        cx.emit(crate::library::BulkMigrate(vec![s]));
                    }
                })))
        });
        let panel = div().id("duplicate-panel").w_full().max_w(u(460.)).p(u(20.)).rounded(u(14.))
            .bg(rgb(theme::surface())).border_1().border_color(rgb(theme::line())).shadow_lg()
            .flex().flex_col().gap(u(12.)).on_click(|_, _, cx| cx.stop_propagation())
            .child(div().text_size(u(19.)).font_weight(gpui::FontWeight::SEMIBOLD).child("Possible duplicates"))
            .child(div().text_color(rgb(theme::muted())).line_clamp(2).child(format!("Adding {} from {}",
                pending.target.manga["title"].as_str().unwrap_or("Untitled"), pending.target.source.name)))
            .child(div().id("duplicate-list").max_h(u(240.)).overflow_y_scroll().children(rows))
            .child(div().flex().justify_end().gap(u(8.))
                .child(small_button("duplicate-cancel", "Cancel", false).on_click(cx.listener(|this, _, _, cx| this.close(cx))))
                .child(small_button("duplicate-add", "+ Add anyway", true).on_click(cx.listener(|this, _, _, cx| {
                    if let Some(pending) = this.pending.take() {
                        this.add_confirmed(pending.target, pending.detail, cx);
                    }
                }))));
        Some(div().id("duplicate-modal").absolute().inset_0().occlude().bg(theme::scrim(0x88))
            .flex().items_center().justify_center().p(u(20.)).on_click(cx.listener(|this, _, _, cx| this.close(cx)))
            .child(panel).into_any_element())
    }

    fn panel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (t, at) = self.open.clone()?;
        let window_width = window.viewport_size().width;
        let saved = self.store.read(cx).get(&t.source.id, t.url());
        let visible_saved = saved.filter(|s| self.store.read(cx).is_visible(crate::store::Area::Library, s, false));
        let chapters = t.local.clone().unwrap_or_else(|| saved.map(Series::visible).unwrap_or_default());
        let flags = saved.map(|s| s.read_flags(&chapters)).unwrap_or_else(|| vec![false; chapters.len()]);
        let has_chapters = !chapters.is_empty();
        let started = visible_saved.is_some_and(|s| s.progress.is_some());
        let in_library = visible_saved.is_some_and(|s| s.in_library);
        let unread = flags.contains(&false);
        let any_read = flags.contains(&true);
        let mine = visible_saved.map(|s| s.categories.clone()).unwrap_or_default();
        let urls: Rc<Vec<String>> = Rc::new(chapters.iter().filter_map(|c| c["url"].as_str().map(String::from)).collect());
        let (all_read, all_unread) = (urls.clone(), urls);
        let on_disk = t.local.clone().unwrap_or_default();
        let read_on_disk: Vec<Value> = on_disk.iter().zip(&flags).filter(|(_, read)| **read).map(|(c, _)| c.clone()).collect();
        let confirm = self.confirm_delete;
        let item = |id: &'static str, label: &'static str| {
            div().id(id).px(u(12.)).py(u(7.)).rounded(u(6.)).text_size(u(13.)).cursor_pointer().hover(|s| s.bg(rgb(theme::hover()))).child(label)
        };
        let rule = || div().my(u(4.)).h(px(1.)).bg(rgb(theme::line()));
        let categories: Vec<AnyElement> = self
            .store
            .read(cx)
            .categories()
            .into_iter()
            .filter(|_| in_library)
            .map(|c| {
                let (id, on) = (c.id, mine.contains(&c.id));
                div()
                    .id(("menu-category", id as usize))
                    .px(u(12.))
                    .py(u(7.))
                    .flex()
                    .items_center()
                    .gap(u(10.))
                    .rounded(u(6.))
                    .text_size(u(13.))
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
                            .when(on, |d| d.bg(rgb(theme::accent())).border_color(rgb(theme::accent())).child(crate::check(12., theme::on(theme::accent()))))
                            .when(!on, |d| d.border_color(rgb(theme::line()))),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(c.name))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.edit(cx, |s| match s.categories.iter().position(|o| *o == id) {
                            Some(i) => _ = s.categories.remove(i),
                            None => s.categories.push(id),
                        })
                    }))
                    .into_any_element()
            })
            .collect();
        let panel = || div().occlude().p(u(5.)).rounded(u(10.)).border_1().border_color(rgb(theme::line())).bg(rgb(theme::surface())).shadow_lg();
        let any_categories = !categories.is_empty();
        let categories_row = item("menu-categories", "Categories")
            .relative()
            .flex()
            .justify_between()
            .when(self.menu_categories, |d| d.bg(rgb(theme::hover())))
            .child(gpui::svg().path("icons/chevron.svg").flex_none().size(u(12.)).text_color(rgb(theme::muted())).with_transformation(gpui::Transformation::rotate(gpui::radians(-std::f32::consts::FRAC_PI_2))))
            .child(measure(self.categories_row.clone()))
            .on_hover(cx.listener(|this, over: &bool, _, cx| {
                if *over && !this.menu_categories {
                    this.menu_categories = true;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(|this, _, _, cx| {
                this.menu_categories = true;
                cx.notify();
            }));
        // Beside the menu, on whichever side has room
        let list = (self.menu_categories && any_categories).then(|| {
            let (row, z) = (self.categories_row.get(), crate::zoom());
            let (width, edge) = (px(210. * z), px(5. * z));
            let right = row.origin.x + row.size.width + edge;
            let x = if right + width + px(8.) > window_width { row.origin.x - edge - width } else { right };
            let list = panel()
                .relative()
                .w(width)
                .child(measure(self.categories_list.clone()))
                .child(div().id("category-list").track_scroll(&self.categories_scroll).max_h(u(280.)).overflow_y_scroll().children(categories))
                .child(crate::scrollbar("menu-categories", self.categories_scroll.clone()));
            gpui::deferred(gpui::anchored().position(gpui::point(x, row.origin.y - edge)).snap_to_window_with_margin(u(8.)).child(list)).with_priority(3)
        });
        let menu = panel()
            .id("series-actions")
            .w(u(230.))
            .when(has_chapters, |d| {
                d.child(item("resume", if started { "Continue reading" } else { "Start reading" }).on_click(cx.listener(|this, _, _, cx| this.resume(cx))))
            })
            .child(item("open", "Open series").on_click(cx.listener(|this, _, _, cx| this.open_series(cx))))
            .when(has_chapters, |d| {
                d.child(rule())
                    .when(unread, |d| d.child(item("mark-read", "Mark all as read").on_click(cx.listener(move |this, _, _, cx| this.mark_all(&all_read, true, cx)))))
                    .when(any_read, |d| d.child(item("mark-unread", "Mark all as unread").on_click(cx.listener(move |this, _, _, cx| this.mark_all(&all_unread, false, cx)))))
            })
            .when(any_categories, |d| d.child(rule()).child(categories_row))
            .when(!on_disk.is_empty(), |d| {
                d.child(rule())
                    .when(!read_on_disk.is_empty(), |d| {
                        d.child(item("delete-read", "Delete read chapters").text_color(rgb(theme::accent_text())).on_click(cx.listener(move |this, _, _, cx| this.delete(&read_on_disk, cx))))
                    })
                    .child(item("delete-all", if confirm { "Click again to delete all" } else { "Delete all chapters" }).text_color(rgb(theme::accent_text())).when(confirm, |d| d.bg(rgb(theme::hover()))).on_click(cx.listener(move |this, _, _, cx| {
                        if this.confirm_delete {
                            this.delete(&on_disk, cx);
                        } else {
                            this.confirm_delete = true;
                            cx.notify();
                        }
                    })))
            })
            .child(rule())
            .when(started, |d| {
                d.child(item("forget", "Remove from history").on_click(cx.listener(|this, _, _, cx| {
                    let Some((t, _)) = this.open.take() else { return };
                    this.store.update(cx, |store, cx| store.remove_from_history(&t.source.id, t.url(), cx));
                    cx.notify();
                })))
            })
            .map(|d| {
                if in_library {
                    d.child(item("remove", "Remove from library").text_color(rgb(theme::accent_text())).on_click(cx.listener(|this, _, _, cx| {
                        let Some((t, _)) = this.open.take() else { return };
                        this.store.update(cx, |store, cx| store.remove_from_library(&t.source.id, t.url(), cx));
                        crate::sync::run(this.store.clone(), cx);
                        cx.notify();
                    })))
                } else {
                    d.child(item("add", "Add to library").on_click(cx.listener(|this, _, _, cx| this.add(cx))))
                }
            })
            .on_mouse_down_out(cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                // A press in the category list is outside this panel but still in the menu
                if !(this.menu_categories && this.categories_list.get().contains(&ev.position)) {
                    this.close(cx);
                }
            }));
        let menu = gpui::deferred(gpui::anchored().position(at).snap_to_window_with_margin(u(8.)).child(menu)).with_priority(2);
        let watch = self.menu_categories.then(|| on_leave(self.categories_row.clone(), self.categories_list.clone(), cx.entity()));
        Some(div().absolute().child(menu).children(list).children(watch).into_any_element())
    }
}
