//! Everything downloaded, as covers: only series with chapters on disk, with search, sort, and disk usage.

use crate::covers::{CARD_H, CARD_W, Covers, Fetch, Folder, cover, earliest_chapter, grid, local_key};
use crate::downloads::{dir_size, format_bytes};
use crate::images::ImageCache;
use crate::input::{InputEvent, TextInput};
use crate::migrate::chapter_number;
use crate::registry::Registry;
use crate::segmented::Segmented;
use crate::store::Store;
use crate::{Source, theme, u, ui};
use gpui::{
    AnyElement, AppContext, Context, Entity, EventEmitter, FontWeight, InteractiveElement, IntoElement, ParentElement, Render,
    StatefulInteractiveElement, Styled, Subscription, UniformListScrollHandle, Window, div, prelude::FluentBuilder, rgb, uniform_list,
};
use serde_json::{Value, json};
use std::ops::Range;

const PAD: f32 = crate::ui::PAGE_PAD;
const GAP: f32 = 24.;

#[derive(Clone, Copy, PartialEq)]
enum SortBy {
    Title,
    Chapters,
    Size,
}

struct Row {
    source: Source,
    manga: Value,
    chapters: Vec<Value>,
    folder: Folder,
    bytes: u64,
}

pub struct Saved {
    grid: UniformListScrollHandle,
    store: Entity<Store>,
    registry: Entity<Registry>,
    cache: Entity<ImageCache>,
    covers: Covers,
    search: Entity<TextInput>,
    query: String,
    sort: SortBy,
    sort_switch: Segmented,
    rows: Vec<Row>,
    shown: Vec<usize>,
    scanned: bool,
    cols: usize,
    card_w: f32,
    confirm_all: Option<std::time::Instant>,
    _subs: Vec<Subscription>,
}

/// Opens a series from its downloads: only these chapters, no network.
pub struct OpenSaved {
    pub source: Source,
    pub manga: Value,
    pub chapters: Vec<Value>,
}

impl EventEmitter<OpenSaved> for Saved {}

impl Saved {
    pub fn new(store: Entity<Store>, registry: Entity<Registry>, cache: Entity<ImageCache>, cx: &mut Context<Self>) -> Self {
        let downloads = crate::downloads::get(cx);
        let search = cx.new(|cx| TextInput::new("Search downloaded…", cx));
        let subs = vec![
            cx.observe(&downloads, |this, _, cx| this.rescan(cx)),
            cx.observe(&store, |_, _, cx| cx.notify()),
            cx.subscribe(&search, |_, _, _: &InputEvent, cx| cx.notify()),
            cx.observe(&search, |this, input, cx| {
                let q = input.read(cx).text.trim().to_lowercase();
                if q != this.query {
                    this.query = q;
                    cx.notify();
                }
            }),
        ];
        let mut this = Saved {
            grid: UniformListScrollHandle::new(),
            store,
            registry,
            cache,
            covers: Covers::default(),
            search,
            query: String::new(),
            sort: SortBy::Title,
            sort_switch: Segmented::new(&["Title", "Chapters", "Size"], 0),
            rows: vec![],
            shown: vec![],
            scanned: false,
            cols: 1,
            card_w: CARD_W,
            confirm_all: None,
            _subs: subs,
        };
        this.rescan(cx);
        this
    }

    /// Looks at the disk again, off the main thread, including folder sizes.
    pub fn rescan(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async {
                    crate::downloads::scan()
                        .into_iter()
                        .map(|f| {
                            let bytes = dir_size(&f.dir);
                            (local_key(&f.dir), bytes, f)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.rows = found.into_iter().map(|(key, bytes, f)| this.resolve(f, key, bytes, cx)).collect();
                this.scanned = true;
                cx.notify();
            });
        })
        .detach();
    }

    fn row_visible(store: &Store, source_id: &str, url: &str) -> bool {
        let saved = store.get(source_id, url);
        !store.hides(crate::store::Area::Downloaded, source_id)
            && saved.is_none_or(|s| store.is_visible(crate::store::Area::Downloaded, s, false))
    }

    fn delete_read(&mut self, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let to_del: Vec<(Source, String, Value)> = self
            .rows
            .iter()
            .filter_map(|row| {
                let s_url = row.manga["url"].as_str().unwrap_or_default();
                if !Self::row_visible(store, &row.source.id, s_url) {
                    return None;
                }
                let s = store.get(&row.source.id, s_url)?;
                let s_url = row.manga["url"].as_str().unwrap_or_default();
                let title = row.manga["title"].as_str().unwrap_or_default().to_string();
                let flags = s.read_flags(&row.chapters);
                let to_keep = row
                    .chapters
                    .iter()
                    .zip(flags)
                    .filter(|(ch, read)| {
                        if !*read || row.source.id == crate::local::SOURCE_ID {
                            return false;
                        }
                        let Some(cu) = ch["url"].as_str() else { return false };
                        let p = store.prefs();
                        if p.auto_delete_keep_bookmarked && s.bookmarks.contains(cu) {
                            return false;
                        }
                        if !p.auto_delete_excluded_cats.is_empty()
                            && s.categories.iter().any(|c| p.auto_delete_excluded_cats.contains(c))
                        {
                            return false;
                        }
                        if let Some(sec_src) = ch["_sourceId"].as_str().filter(|id| !id.is_empty()) {
                            if sec_src == crate::local::SOURCE_ID {
                                return false;
                            }
                            if let Some(sec_url) = ch["_mangaUrl"].as_str()
                                && let Some(sec) = store.get(sec_src, sec_url)
                            {
                                if p.auto_delete_keep_bookmarked && sec.bookmarks.contains(cu) {
                                    return false;
                                }
                                if !p.auto_delete_excluded_cats.is_empty()
                                    && sec.categories.iter().any(|c| p.auto_delete_excluded_cats.contains(c))
                                {
                                    return false;
                                }
                            }
                        }
                        true
                    })
                    .map(|(ch, _)| (row.source.for_chapter(ch), title.clone(), ch.clone()))
                    .collect::<Vec<_>>();
                let _ = s_url;
                Some(to_keep)
            })
            .flatten()
            .collect();
        if to_del.is_empty() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let (tx, rx) = futures::channel::oneshot::channel();
            crate::store::spawn_bg("dl-delete", move || {
                for (src, title, ch) in to_del {
                    crate::downloads::delete(&src, &title, &ch);
                }
                let _ = tx.send(());
            });
            let _ = rx.await;
            let _ = this.update(cx, |this, cx| {
                crate::downloads::bump_disk_gen();
                this.rescan(cx);
            });
        }).detach();
    }

    fn delete_all(&mut self, cx: &mut Context<Self>) {
        let dirs: Vec<std::path::PathBuf> = {
            let store = self.store.read(cx);
            self.rows
                .iter()
                .filter(|r| Self::row_visible(store, &r.source.id, r.manga["url"].as_str().unwrap_or_default()))
                .map(|r| r.folder.dir.clone())
                .collect()
        };
        if dirs.is_empty() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let (tx, rx) = futures::channel::oneshot::channel();
            crate::store::spawn_bg("dl-delete-all", move || {
                for dir in dirs {
                    let _ = std::fs::remove_dir_all(dir);
                }
                let _ = tx.send(());
            });
            let _ = rx.await;
            let _ = this.update(cx, |this, cx| {
                crate::downloads::bump_disk_gen();
                this.rescan(cx);
            });
        }).detach();
    }

    /// Pairs a folder on disk with its source and series details: from the files' own record, else the library's, else just the folder names.
    fn resolve(&self, found: crate::downloads::Found, local_key: String, bytes: u64, cx: &Context<Self>) -> Row {
        let registry = self.registry.read(cx);
        let store = self.store.read(cx);
        let title = found.title.as_str();
        let name = |t: &str| crate::downloads::valid_name(t, 240);
        let from_library = store.all_series().iter().find(|s| found.source_dir.starts_with(&format!("{} (", name(&s.source_name))) && name(s.title()) == name(title));
        let source = registry.by_folder(&found.source_dir).unwrap_or_else(|| match from_library {
            Some(s) => registry.source_or_saved(&s.source, &s.source_name),
            None => {
                let label = found.source_dir.rsplit_once(" (").map_or(found.source_dir.as_str(), |(n, _)| n);
                registry.source_or_saved(label, label)
            }
        });
        let manga = match (&found.saved["manga"], from_library) {
            (m, _) if m.is_object() => m.clone(),
            (_, Some(s)) => s.manga.clone(),
            _ => json!({ "title": title, "url": format!("local:{}/{}", found.source_dir, title) }),
        };
        let listed = from_library.map(|s| (*store.chapters_of(s)).clone()).unwrap_or_default();
        let known = found.saved["chapters"].as_array().cloned().unwrap_or_default().into_iter().chain(listed.iter().cloned());
        let mut have = std::collections::HashSet::new();
        let mut chapters: Vec<Value> = known
            .filter(|c| {
                let n = crate::downloads::chapter_name(c);
                found.names.contains(&n) && have.insert(n)
            })
            .collect();
        let mut rest: Vec<&String> = found.names.iter().filter(|n| !have.contains(*n)).collect();
        rest.sort();
        chapters.extend(rest.into_iter().map(|n| json!({ "name": n, "url": format!("local:{}/{}/{}", found.source_dir, title, n), "scanlator": "" })));
        newest_first(&mut chapters, &listed);
        let folder = Folder { chapter: earliest_chapter(&chapters), dir: found.dir, key: local_key };
        Row { source, manga, chapters, folder, bytes }
    }

    fn card(&mut self, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let row = &self.rows[i];
        let how = row.source.installed.then(|| Fetch::Cover(row.source.clone()));
        let url = row.manga["thumbnailUrl"].as_str().filter(|u| !u.is_empty()).map(str::to_string);
        let title = row.manga["title"].as_str().unwrap_or_default().to_string();
        let count = row.chapters.len();
        let size = format_bytes(row.bytes);
        let field: fn(&mut Saved) -> &mut Covers = |s| &mut s.covers;
        let image = self.covers.get_or_borrow(&self.cache, how, url.as_deref(), Some(&row.folder), field, cx);
        let w = self.card_w;
        div()
            .id(("saved", i))
            .on_mouse_down(gpui::MouseButton::Right, cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                let row = &this.rows[i];
                crate::menu::show(row.source.clone(), row.manga.clone(), Some(row.chapters.clone()), ev.position, cx);
            }))
            .w(u(w))
            .flex()
            .flex_col()
            .gap(u(4.))
            .cursor_pointer()
            .child(div().mb(u(4.)).child(cover(image, &title, w, w * CARD_H / CARD_W, 0)))
            .child(div().text_size(u(13.5)).font_weight(FontWeight::SEMIBOLD).truncate().child(title))
            .child(
                div()
                    .font_family(crate::fonts::mono())
                    .text_size(u(12.))
                    .text_color(rgb(theme::faint()))
                    .truncate()
                    .child(format!("{count} {} · {size}", if count == 1 { "ch" } else { "chs" })),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                let row = &this.rows[i];
                cx.emit(OpenSaved { source: row.source.clone(), manga: row.manga.clone(), chapters: row.chapters.clone() });
            }))
            .into_any_element()
    }
}

impl Render for Saved {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        (self.cols, self.card_w) = grid(crate::content_width(window), PAD, GAP, CARD_W);
        let store = self.store.read(cx);
        let q = &self.query;
        let mut shown: Vec<usize> = (0..self.rows.len())
            .filter(|&i| {
                let row = &self.rows[i];
                if !Self::row_visible(store, &row.source.id, row.manga["url"].as_str().unwrap_or_default()) {
                    return false;
                }
                q.is_empty()
                    || row.manga["title"].as_str().unwrap_or_default().to_lowercase().contains(q)
                    || row.source.name.to_lowercase().contains(q)
            })
            .collect();
        match self.sort {
            SortBy::Title => shown.sort_by_cached_key(|&i| self.rows[i].manga["title"].as_str().unwrap_or_default().to_lowercase()),
            SortBy::Chapters => shown.sort_by_key(|&i| std::cmp::Reverse(self.rows[i].chapters.len())),
            SortBy::Size => shown.sort_by_key(|&i| std::cmp::Reverse(self.rows[i].bytes)),
        }
        self.shown = shown;
        let (count, cols) = (self.shown.len(), self.cols);
        let chapters: usize = self.shown.iter().map(|&i| self.rows[i].chapters.len()).sum();
        let total_bytes: u64 = self.shown.iter().map(|&i| self.rows[i].bytes).sum();
        let note = if count > 0 {
            format!("{count} series · {chapters} chapters · {}", format_bytes(total_bytes))
        } else {
            String::new()
        };
        let has_rows = self.rows.iter().any(|r| Self::row_visible(store, &r.source.id, r.manga["url"].as_str().unwrap_or_default()));
        if self.confirm_all.is_some_and(|t| t.elapsed() > std::time::Duration::from_secs(4)) {
            self.confirm_all = None;
        }
        let confirming = self.confirm_all.is_some();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .px(u(PAD))
                    .pt(u(14.))
                    .pb(u(10.))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(u(12.))
                    .child(div().flex_1().min_w(u(140.)).font_family(crate::fonts::mono()).text_size(u(12.)).text_color(rgb(theme::faint())).child(note))
                    .child(
                        gpui::div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(u(8.))
                            .when(has_rows, |d| {
                                d.child(div().w(u(220.)).max_w_full().child(self.search.clone()))
                                    .child(self.sort_switch.render("saved-sort", cx.listener(|this, i: &usize, _, cx| {
                                        this.sort_switch.pick(*i);
                                        this.sort = [SortBy::Title, SortBy::Chapters, SortBy::Size][*i];
                                        cx.notify();
                                    })))
                                    .child(crate::catalog::small_button("saved-open", "Folder", false).on_click(|_, _, _| {
                                        if let Some(d) = crate::downloads::dir() {
                                            crate::open_folder(&d);
                                        }
                                    }))
                            })
                            .children(has_rows.then(|| {
                                crate::catalog::small_button("saved-del-read", "Delete read", false).on_click(cx.listener(|this, _, _, cx| this.delete_read(cx)))
                            }))
                            .children(has_rows.then(|| {
                                crate::catalog::small_button("saved-del-all", if confirming { "Click again" } else { "Delete all" }, confirming).on_click(cx.listener(|this, _, _, cx| {
                                    if this.confirm_all.take().is_some_and(|t| t.elapsed() <= std::time::Duration::from_secs(4)) {
                                        this.delete_all(cx);
                                    } else {
                                        this.confirm_all = Some(std::time::Instant::now());
                                        cx.notify();
                                    }
                                }))
                            })),
                    ),
            )
            .children((count == 0 && self.scanned).then(|| {
                let btn = crate::catalog::small_button("saved-empty-folder", "Open folder", true).on_click(|_, _, _| {
                    if let Some(d) = crate::downloads::dir() {
                        crate::open_folder(&d);
                    }
                });
                div().px(u(PAD)).child(ui::empty_state(
                    "icons/download.svg",
                    if has_rows { "No matching downloads" } else { "No downloaded chapters yet" },
                    if has_rows {
                        "Try clearing your search filter to see all saved series."
                    } else {
                        "Right-click a chapter or click Download unread on any series page to keep it offline as folders or CBZ."
                    },
                    Some(btn.into_any_element()),
                ))
            }))
            .child(
                uniform_list(
                    "saved",
                    count.div_ceil(cols),
                    cx.processor(move |this, range: Range<usize>, _window, cx| {
                        range
                            .map(|row| {
                                let cards: Vec<AnyElement> = (row * cols..((row + 1) * cols).min(this.shown.len())).map(|k| this.card(this.shown[k], cx)).collect();
                                div().flex().gap(u(GAP)).px(u(PAD)).py(u(GAP / 2.)).children(cards)
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.grid)
                .flex_1(),
            )
            .child(crate::scrollbar("saved-grid", self.grid.clone()))
    }
}

fn newest_first(chapters: &mut [Value], listed: &[Value]) {
    let place = |c: &Value| listed.iter().position(|l| l["url"] == c["url"]);
    if listed.len() > chapters.len() && chapters.iter().all(|c| place(c).is_some()) {
        chapters.sort_by_cached_key(place);
    } else {
        chapters.sort_by(|a, b| chapter_number(b).partial_cmp(&chapter_number(a)).unwrap_or(std::cmp::Ordering::Equal));
    }
}

#[test]
fn downloads_list_newest_first_whatever_order_they_arrived_in() {
    let ch = |n: u32| json!({ "url": format!("/c{n}"), "name": format!("Chapter {n}") });
    let urls = |list: &[Value]| list.iter().map(|c| c["url"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let mut got = vec![ch(41), ch(45), ch(42), ch(50)];
    let copy = got.clone();
    newest_first(&mut got, &copy);
    assert_eq!(urls(&got), ["/c50", "/c45", "/c42", "/c41"]);
    let mut got = vec![ch(9), ch(1)];
    newest_first(&mut got, &[ch(1), ch(10), ch(9)]);
    assert_eq!(urls(&got), ["/c1", "/c9"]);
}

#[test]
fn row_visible_hides_nsfw_and_hidden_category_downloads() {
    let dir = std::env::temp_dir().join(format!("kuro-saved-vis-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut store = Store::load(dir.join("library.json"));
    let mk_series = |src: &str, url: &str, cats: Vec<i64>| {
        let mut s = crate::store::Series::new(src.into(), src.into(), json!({ "url": url, "title": url }));
        s.in_library = true;
        s.categories = cats;
        s
    };
    store.test_setup(
        vec![],
        vec![
            mk_series("safe", "/ok", vec![1]),
            mk_series("safe", "/hid", vec![10]),
            mk_series("safe", "/ncat", vec![20]),
            mk_series("nsfw-src", "/nsrc", vec![1]),
        ],
        |p| {
            p.hidden_categories = vec![10];
            p.nsfw_categories = vec![20];
            p.nsfw_sources = vec!["nsfw-src".into()];
            p.nsfw.downloaded = true;
        },
    );
    assert!(Saved::row_visible(&store, "safe", "/ok"));
    assert!(!Saved::row_visible(&store, "safe", "/hid"));
    assert!(!Saved::row_visible(&store, "safe", "/ncat"));
    assert!(!Saved::row_visible(&store, "nsfw-src", "/nsrc"));
    assert!(Saved::row_visible(&store, "safe", "/untracked"));
    assert!(!Saved::row_visible(&store, "nsfw-src", "/untracked"));
    let _ = std::fs::remove_dir_all(&dir);
}
