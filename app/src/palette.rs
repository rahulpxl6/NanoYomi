//! ⌘K: jump to a series in your library, a source, or a page, or search the current source.

use crate::input::{InputEvent, TextInput};
use crate::*;
use gpui::{Animation, AnimationExt};

#[derive(Clone)]
enum Go {
    Series(String, String),
    Source(String),
    Tab(Tab),
    Search(String),
    SearchAll(String),
    Sync,
    ToggleIncognito,
    RefreshLibrary,
    RandomSeries,
    Shortcuts,
    OpenDataFolder,
    Theme(String),
}

struct Entry {
    group: &'static str,
    label: String,
    hint: String,
    go: Go,
}

pub struct Palette {
    scroll: gpui::ScrollHandle,
    input: Entity<TextInput>,
    last_query: String,
    selected: usize,
    _subs: Vec<Subscription>,
}

impl Root {
    pub(crate) fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| {
            let mut i = TextInput::new("Series, sources, or something to do…", cx);
            i.icon = false;
            i
        });
        input.update(cx, |i, cx| i.focus(window, cx));
        let sub = cx.subscribe_in(&input, window, |this, _, _: &InputEvent, window, cx| this.pick(None, window, cx));
        let obs = cx.observe(&input, |this, input, cx| {
            let Some(p) = this.palette.as_mut() else { return };
            let query = input.read(cx).text.clone();
            if query != p.last_query {
                p.last_query = query;
                p.selected = 0;
                cx.notify();
            }
        });
        self.palette = Some(Palette { scroll: Default::default(), input, last_query: String::new(), selected: 0, _subs: vec![sub, obs] });
        cx.notify();
    }

    fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn entries(&self, cx: &App) -> Vec<Entry> {
        let Some(p) = &self.palette else { return vec![] };
        let query = p.input.read(cx).text.trim().to_string();
        let q = query.to_lowercase();
        let hit = |s: &str| q.is_empty() || s.to_lowercase().contains(&q);
        let store = self.store.read(cx);
        let mut out: Vec<Entry> = store
            .library()
            .into_iter()
            .filter(|s| store.is_visible(crate::store::Area::Library, s, false))
            .filter(|s| hit(s.title()) || hit(&s.source_name))
            .map(|s| Entry {
                group: "YOUR SERIES",
                label: s.title().into(),
                hint: match s.unread() {
                    0 => s.source_name.clone(),
                    n => format!("{n} new"),
                },
                go: Go::Series(s.source.clone(), s.url().into()),
            })
            .collect();
        out.extend(self.registry.read(cx).browsable(store).into_iter().filter(|s| hit(&format!("Browse {}", s.name))).map(|s| Entry {
            group: "BROWSE",
            label: format!("Browse {}", s.name),
            hint: s.lang.clone(),
            go: Go::Source(s.id.clone()),
        }));
        let pages = [
            ("Library", Go::Tab(Tab::Library), ""),
            ("Updates", Go::Tab(Tab::Updates), ""),
            ("Feed", Go::Tab(Tab::Feed), if cfg!(target_os = "macos") { "⌘9" } else { "Ctrl 9" }),
            ("Global search", Go::Tab(Tab::Search), if cfg!(target_os = "macos") { "⌘⇧F" } else { "Ctrl ⇧F" }),
            ("Statistics", Go::Tab(Tab::Stats), if cfg!(target_os = "macos") { "⌘8" } else { "Ctrl 8" }),
            ("History", Go::Tab(Tab::History), ""),
            ("Downloaded", Go::Tab(Tab::Saved), ""),
            ("Downloads", Go::Tab(Tab::Downloads), ""),
            ("Extensions", Go::Tab(Tab::Extensions), ""),
            ("Settings", Go::Tab(Tab::Settings), if cfg!(target_os = "macos") { "⌘," } else { "Ctrl ," }),
            ("Keyboard shortcuts", Go::Shortcuts, if cfg!(target_os = "macos") { "⌘/" } else { "Ctrl /" }),
            ("Toggle Incognito", Go::ToggleIncognito, if store.prefs().incognito { "ON" } else { "OFF" }),
            ("Refresh library", Go::RefreshLibrary, ""),
            ("Random series", Go::RandomSeries, ""),
            ("Open data folder", Go::OpenDataFolder, ""),
            ("Sync now", Go::Sync, "SyncYomi"),
        ];
        out.extend(pages.into_iter().filter(|(l, _, _)| hit(l)).map(|(l, go, hint)| Entry { group: "GO TO", label: l.into(), hint: hint.into(), go }));
        if !q.is_empty() || hit("theme") {
            for t in theme::THEMES {
                let label = format!("Switch theme: {}", t.name);
                if hit(&label) || hit("theme") {
                    out.push(Entry { group: "THEMES", label, hint: if store.prefs().theme == t.id { "active".into() } else { String::new() }, go: Go::Theme(t.id.into()) });
                }
            }
        }
        if !query.is_empty() {
            let name = self.browse.read(cx).source_id().and_then(|id| self.registry.read(cx).source(id)).map(|s| s.name);
            out.push(Entry { group: "SEARCH", label: format!("Search every source for “{query}”"), hint: "⏎".into(), go: Go::SearchAll(query.clone()) });
            if let Some(name) = name {
                out.push(Entry { group: "SEARCH", label: format!("Search {name} for “{query}”"), hint: String::new(), go: Go::Search(query) });
            }
        }
        out
    }

    fn pick(&mut self, index: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let entries = self.entries(cx);
        let i = index.unwrap_or_else(|| self.palette.as_ref().map_or(0, |p| p.selected)).min(entries.len().saturating_sub(1));
        let Some(go) = entries.get(i).map(|e| e.go.clone()) else { return };
        self.close_palette(window, cx);
        match go {
            Go::Series(source, url) => {
                let Some(s) = self.store.read(cx).get(&source, &url).cloned() else { return };
                self.show(Tab::Library, window, cx);
                let source = self.registry.read(cx).source_or_saved(&s.source, &s.source_name);
                self.open_manga(&browse::OpenManga { source, manga: s.manga }, window, cx);
            }
            Go::Source(id) => {
                self.show(Tab::Browse, window, cx);
                self.browse.update(cx, |b, cx| b.select(&id, cx));
            }
            Go::Tab(tab) => self.show(tab, window, cx),
            Go::Sync => sync::run(self.store.clone(), cx),
            Go::ToggleIncognito => {
                self.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.incognito = !p.incognito));
                cx.notify();
            }
            Go::RefreshLibrary => {
                self.show(Tab::Library, window, cx);
                self.library.update(cx, |l, cx| l.check_for_updates(cx));
            }
            Go::RandomSeries => {
                let list = {
                    let store = self.store.read(cx);
                    store
                        .library()
                        .into_iter()
                        .filter(|s| store.is_visible(crate::store::Area::Library, s, false))
                        .cloned()
                        .collect::<Vec<_>>()
                };
                if !list.is_empty() {
                    let idx = (store::now_ms().unsigned_abs() as usize) % list.len();
                    let s = list[idx].clone();
                    let source = self.registry.read(cx).source_or_saved(&s.source, &s.source_name);
                    self.show(Tab::Library, window, cx);
                    self.open_manga(&browse::OpenManga { source, manga: s.manga }, window, cx);
                }
            }
            Go::Shortcuts => self.open_shortcuts(cx),
            Go::OpenDataFolder => {
                let dir = self.store.read(cx).dir();
                crate::open_folder(&dir);
            }
            Go::Theme(id) => {
                let accent = self.store.read(cx).prefs().accent.clone();
                self.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.theme = id.clone()));
                theme::apply(&id, &accent);
                crate::app_icon::apply_to_window(window);
                cx.refresh_windows();
            }
            Go::SearchAll(query) => {
                self.show(Tab::Search, window, cx);
                self.global.update(cx, |g, cx| g.search(query, cx));
            }
            Go::Search(query) => {
                self.show(Tab::Browse, window, cx);
                let search = self.browse.read(cx).search.clone();
                search.update(cx, |s, cx| {
                    s.set_text(query, cx);
                    cx.emit(InputEvent::Submit);
                });
            }
        }
    }

    pub(crate) fn palette(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let p = self.palette.as_ref()?;
        let entries = self.entries(cx);
        let selected = p.selected.min(entries.len().saturating_sub(1));
        let mut rows: Vec<AnyElement> = vec![];
        let mut last = "";
        for (i, e) in entries.into_iter().enumerate() {
            if e.group != last {
                last = e.group;
                rows.push(div().px(u(10.)).pt(u(10.)).pb(u(4.)).font_family(crate::fonts::mono()).text_size(u(10.5)).text_color(rgb(theme::faint())).child(e.group).into_any_element());
            }
            let on = i == selected;
            rows.push(
                div()
                    .id(("pick", i))
                    .flex()
                    .items_center()
                    .gap(u(10.))
                    .px(u(10.))
                    .py(u(8.))
                    .rounded(u(8.))
                    .text_color(rgb(if on { theme::text() } else { theme::body() }))
                    .when(on, |d| d.bg(rgb(theme::hover())))
                    .hover(|d| d.bg(rgb(theme::hover())))
                    .cursor_pointer()
                    .child(div().flex_1().min_w_0().truncate().child(e.label))
                    .child(div().flex_none().font_family(crate::fonts::mono()).text_size(u(11.)).text_color(rgb(theme::faint())).child(e.hint))
                    .on_click(cx.listener(move |this, _, window, cx| this.pick(Some(i), window, cx)))
                    .into_any_element(),
            );
        }
        let empty = rows.is_empty();
        Some(
            div()
                .id("palette")
                .absolute()
                .inset_0()
                .bg(theme::scrim(0x8C))
                .flex()
                .justify_center()
                .pt(u(110.))
                .occlude()
                .on_click(cx.listener(|this, _, window, cx| this.close_palette(window, cx)))
                .capture_key_down(cx.listener(move |this, ev: &gpui::KeyDownEvent, window, cx| {
                    let Some(p) = this.palette.as_mut() else { return };
                    if p.input.read(cx).is_composing() {
                        return;
                    }
                    match ev.keystroke.key.as_str() {
                        "escape" => this.close_palette(window, cx),
                        "down" => p.selected = selected + 1,
                        "up" => p.selected = selected.saturating_sub(1),
                        _ => return,
                    }
                    cx.stop_propagation();
                    cx.notify();
                }))
                .child(
                    div()
                        .id("palette-box")
                        .w(u(620.))
                        .max_w_full()
                        .max_h(u(520.))
                        .flex()
                        .flex_col()
                        .rounded(u(14.))
                        .border_1()
                        .border_color(rgb(theme::line()))
                        .bg(rgb(theme::surface()))
                        .shadow_lg()
                        .overflow_hidden()
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(div().p(u(10.)).border_b_1().border_color(rgb(theme::line())).child(p.input.clone()))
                        .child(
                            div()
                                .id("palette-list")
                                .track_scroll(&p.scroll)
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .p(u(6.))
                                .when(empty, |d| d.child(div().p(u(24.)).flex().justify_center().text_color(rgb(theme::muted())).child("Nothing matches.")))
                                .children(rows),
                        )
                        .child(
                            div()
                                .px(u(12.))
                                .py(u(8.))
                                .border_t_1()
                                .border_color(rgb(theme::rule()))
                                .flex()
                                .items_center()
                                .gap(u(14.))
                                .text_size(u(11.5))
                                .text_color(rgb(theme::faint()))
                                .child(div().flex().items_center().gap(u(5.)).child(crate::ui::kbd("↑↓")).child("Navigate"))
                                .child(div().flex().items_center().gap(u(5.)).child(crate::ui::kbd("Enter")).child("Open"))
                                .child(div().flex().items_center().gap(u(5.)).child(crate::ui::kbd("Esc")).child("Close")),
                        )
                        .child(crate::scrollbar("palette-scroll", p.scroll.clone())),
                )
                // Fades in and rises a little. The state is dropped while closed, so it plays on every open.
                .with_animation("palette-in", Animation::new(std::time::Duration::from_millis(160)).with_easing(gpui::ease_out_quint()), |d, t| {
                    d.opacity(t).pt(u(110. + 12. * (1. - t)))
                }),
        )
    }
}
