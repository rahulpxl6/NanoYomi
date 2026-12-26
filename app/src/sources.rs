//! Browse hub directory: installed sources (Last used, Pinned, grouped by language) and Migrate source picker.

use crate::catalog::small_button;
use crate::covers::{Covers, Fetch};
use crate::images::ImageCache;
use crate::input::{InputEvent, TextInput};
use crate::registry::{Registry, SourceInfo};
use crate::store::{Area, Series, Store};
use crate::{theme, u, ui};
use gpui::{
    AnyElement, AppContext, Context, Entity, EventEmitter, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, ScrollHandle, SharedString, StatefulInteractiveElement, Styled, StyledImage,
    Subscription, Window, div, img, prelude::FluentBuilder, rgb,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub struct SelectSource {
    pub id: String,
    pub latest: bool,
}

pub struct MigrateSource(pub Vec<Series>);

struct MigrateGroup {
    name: String,
    missing: bool,
    icon_url: Option<String>,
    lang: String,
    series: Vec<Series>,
}

pub struct SourcesView {
    registry: Entity<Registry>,
    store: Entity<Store>,
    cache: Entity<ImageCache>,
    covers: Covers,
    search: Entity<TextInput>,
    query: String,
    filter_search: Entity<TextInput>,
    filter_query: String,
    scroll: ScrollHandle,
    filter_open: bool,
    filter_scroll: ScrollHandle,
    source_cat_input: Entity<TextInput>,
    active_source_cat: Option<String>,
    manage_cat: Option<String>,
    pub migrate_mode: bool,
    missing_only: bool,
    sort_by_count: bool,
    migrate_source: Option<(String, String)>,
    migrate_selected: BTreeSet<String>,
    migrate_last_idx: Option<usize>,
    migrate_search: Entity<TextInput>,
    migrate_query: String,
    lib_counts: HashMap<String, usize>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<SelectSource> for SourcesView {}
impl EventEmitter<MigrateSource> for SourcesView {}

fn lang_label(code: &str) -> String {
    match code {
        "all" => "Multi".into(),
        "ab" => "Abkhaz".into(),
        "af" => "Afrikaans".into(),
        "am" => "Amharic".into(),
        "ar" => "Arabic".into(),
        "az" => "Azerbaijani".into(),
        "be" => "Belarusian".into(),
        "bg" => "Bulgarian".into(),
        "bn" => "Bengali".into(),
        "ca" => "Catalan".into(),
        "ceb" => "Cebuano".into(),
        "cs" => "Czech".into(),
        "da" => "Danish".into(),
        "de" => "German".into(),
        "el" => "Greek".into(),
        "en" => "English".into(),
        "eo" => "Esperanto".into(),
        "es" | "es-419" => "Spanish".into(),
        "et" => "Estonian".into(),
        "eu" => "Basque".into(),
        "fa" => "Persian".into(),
        "fi" => "Finnish".into(),
        "fr" => "French".into(),
        "ga" => "Irish".into(),
        "gl" => "Galician".into(),
        "gu" => "Gujarati".into(),
        "he" | "iw" => "Hebrew".into(),
        "hi" => "Hindi".into(),
        "hr" => "Croatian".into(),
        "hu" => "Hungarian".into(),
        "id" | "in" => "Indonesian".into(),
        "is" => "Icelandic".into(),
        "it" => "Italian".into(),
        "ja" => "Japanese".into(),
        "jv" => "Javanese".into(),
        "ka" => "Georgian".into(),
        "kk" => "Kazakh".into(),
        "km" => "Khmer".into(),
        "kn" => "Kannada".into(),
        "ko" => "Korean".into(),
        "ku" => "Kurdish".into(),
        "la" => "Latin".into(),
        "lt" => "Lithuanian".into(),
        "lv" => "Latvian".into(),
        "mk" => "Macedonian".into(),
        "ml" => "Malayalam".into(),
        "mn" => "Mongolian".into(),
        "mr" => "Marathi".into(),
        "ms" => "Malay".into(),
        "my" => "Burmese".into(),
        "ne" => "Nepali".into(),
        "nl" => "Dutch".into(),
        "no" | "nb" | "nn" => "Norwegian".into(),
        "pl" => "Polish".into(),
        "pt" | "pt-BR" => "Portuguese".into(),
        "ro" => "Romanian".into(),
        "ru" => "Russian".into(),
        "sh" | "sr" => "Serbian".into(),
        "si" => "Sinhala".into(),
        "sk" => "Slovak".into(),
        "sl" => "Slovenian".into(),
        "sq" => "Albanian".into(),
        "sv" => "Swedish".into(),
        "sw" => "Swahili".into(),
        "ta" => "Tamil".into(),
        "te" => "Telugu".into(),
        "th" => "Thai".into(),
        "tl" | "fil" => "Filipino".into(),
        "tr" => "Turkish".into(),
        "uk" => "Ukrainian".into(),
        "ur" => "Urdu".into(),
        "uz" => "Uzbek".into(),
        "vi" => "Vietnamese".into(),
        "zh" | "zh-Hans" => "Chinese (Simplified)".into(),
        "zh-Hant" => "Chinese (Traditional)".into(),
        "local" => "Local".into(),
        other => other.to_uppercase(),
    }
}

impl SourcesView {
    pub fn new(registry: Entity<Registry>, store: Entity<Store>, cache: Entity<ImageCache>, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| TextInput::new("Filter sources…", cx));
        let filter_search = cx.new(|cx| TextInput::new("Search languages or sources…", cx));
        let source_cat_input = cx.new(|cx| {
            let mut t = TextInput::new("New source category (e.g. Manhwa)…", cx);
            t.icon = false;
            t
        });
        let migrate_search = cx.new(|cx| TextInput::new("Filter series…", cx));
        let subs = vec![
            cx.subscribe(&search, |this, input, _: &InputEvent, cx| {
                this.query = input.read(cx).text.trim().to_lowercase();
                cx.notify();
            }),
            cx.subscribe(&filter_search, |this, input, _: &InputEvent, cx| {
                this.filter_query = input.read(cx).text.trim().to_lowercase();
                cx.notify();
            }),
            cx.subscribe(&source_cat_input, |this, input, _: &InputEvent, cx| {
                let name = input.read(cx).text.trim().to_string();
                if !name.is_empty() {
                    this.store.update(cx, |s, cx| {
                        s.edit_prefs(cx, |p| {
                            p.library_options.source_categories.entry(name.clone()).or_default();
                        });
                    });
                    this.manage_cat = Some(name);
                    input.update(cx, |i, cx| i.clear(cx));
                    cx.notify();
                }
            }),
            cx.subscribe(&migrate_search, |this, input, _: &InputEvent, cx| {
                this.migrate_query = input.read(cx).text.trim().to_lowercase();
                this.migrate_last_idx = None;
                cx.notify();
            }),
            cx.observe(&registry, |_, _, cx| cx.notify()),
            cx.observe(&store, |this, store, cx| {
                this.lib_counts = Self::compute_lib_counts(store.read(cx));
                cx.notify();
            }),
        ];
        let lib_counts = Self::compute_lib_counts(store.read(cx));
        SourcesView {
            registry,
            store,
            cache,
            covers: Covers::default(),
            search,
            query: String::new(),
            filter_search,
            filter_query: String::new(),
            scroll: ScrollHandle::default(),
            filter_open: false,
            filter_scroll: ScrollHandle::default(),
            source_cat_input,
            active_source_cat: None,
            manage_cat: None,
            migrate_mode: false,
            missing_only: false,
            sort_by_count: true,
            migrate_source: None,
            migrate_selected: BTreeSet::new(),
            migrate_last_idx: None,
            migrate_search,
            migrate_query: String::new(),
            lib_counts,
            _subs: subs,
        }
    }

    fn compute_lib_counts(store: &Store) -> HashMap<String, usize> {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for s in store.library() {
            if store.is_visible(Area::Library, s, false) {
                *counts.entry(s.source.clone()).or_default() += 1;
            }
        }
        counts
    }

    pub fn set_migrate_mode(&mut self, migrate: bool, cx: &mut Context<Self>) {
        if self.migrate_mode != migrate {
            self.migrate_mode = migrate;
            self.filter_open = false;
            self.migrate_source = None;
            self.migrate_selected.clear();
            self.migrate_last_idx = None;
            self.migrate_query.clear();
            self.scroll.set_offset(Default::default());
            cx.notify();
        }
    }

    pub fn close_overlay(&mut self, cx: &mut Context<Self>) -> bool {
        if self.filter_open {
            self.filter_open = false;
            cx.notify();
            return true;
        }
        if self.migrate_mode && self.migrate_source.is_some() {
            self.migrate_source = None;
            self.migrate_selected.clear();
            self.migrate_last_idx = None;
            self.migrate_query.clear();
            self.migrate_search.update(cx, |t, cx| t.set_text(String::new(), cx));
            self.scroll.set_offset(Default::default());
            cx.notify();
            return true;
        }
        false
    }

    fn source_icon(&mut self, s: &SourceInfo, size: f32, cx: &mut Context<Self>) -> AnyElement {
        let url = self.registry.read(cx).icon_url(&s.pkg).map(str::to_string);
        let icon = self.covers.get(&self.cache, Some(Fetch::Icon), url.as_deref(), |v: &mut SourcesView| &mut v.covers, cx);
        let initial = s.name.chars().next().unwrap_or('?').to_uppercase().to_string();
        let is_local = s.id == crate::local::SOURCE_ID;
        div()
            .flex_none()
            .size(u(size))
            .rounded(u(8.))
            .overflow_hidden()
            .bg(rgb(theme::bg()))
            .border_1()
            .border_color(rgb(theme::line()))
            .flex()
            .items_center()
            .justify_center()
            .map(|d| {
                if is_local {
                    d.child(gpui::svg().path("icons/icon-folder.svg").size(u(size * 0.55)).text_color(rgb(theme::accent_text())))
                } else if let Some(image) = icon {
                    d.child(img(image).size_full().object_fit(gpui::ObjectFit::Cover))
                } else {
                    d.text_size(u(size * 0.42)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(theme::muted())).child(initial)
                }
            })
            .into_any_element()
    }

    fn source_row(&mut self, key: SharedString, s: &SourceInfo, is_pinned: bool, is_nsfw: bool, lib_count: usize, cx: &mut Context<Self>) -> AnyElement {
        let icon = self.source_icon(s, 36., cx);
        let id = s.id.clone();
        let id_latest = s.id.clone();
        let pkg = s.pkg.clone();
        let is_local = s.id == crate::local::SOURCE_ID;
        let lang = lang_label(&s.lang);
        let subtitle = if lib_count > 0 { format!("{lang} · {lib_count} in library") } else { lang };
        let supports_latest = s.supports_latest;
        div()
            .id(key)
            .h(u(56.))
            .px(u(12.))
            .rounded(u(ui::CARD_RADIUS))
            .bg(rgb(theme::surface()))
            .border_1()
            .border_color(rgb(theme::rule()))
            .flex()
            .items_center()
            .gap(u(12.))
            .cursor_pointer()
            .hover(|st| st.bg(rgb(theme::hover())).border_color(rgb(theme::line())))
            .child(icon)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(u(2.))
                    .child(div().text_size(u(14.)).font_weight(FontWeight::MEDIUM).text_color(rgb(theme::text())).truncate().child(s.name.clone()))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(u(6.))
                            .text_size(u(12.))
                            .text_color(rgb(theme::faint()))
                            .child(subtitle)
                            .when(is_nsfw, |d| {
                                d.child(
                                    div()
                                        .px(u(6.))
                                        .py(u(1.))
                                        .rounded(u(8.))
                                        .bg(theme::with_alpha(theme::accent(), 0x22))
                                        .text_size(u(10.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(theme::accent_text()))
                                        .child("18+"),
                                )
                            }),
                    ),
            )
            .when(supports_latest, |d| {
                d.child(
                    div()
                        .id(SharedString::from(format!("src-latest-{}", s.id)))
                        .px(u(12.))
                        .h(u(ui::CHIP_H))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .border_1()
                        .border_color(rgb(theme::line()))
                        .text_size(u(12.))
                        .text_color(rgb(theme::muted()))
                        .hover(|st| st.bg(rgb(theme::hover())).text_color(rgb(theme::text())))
                        .child("Latest")
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.stop_propagation();
                            cx.emit(SelectSource { id: id_latest.clone(), latest: true });
                        })),
                )
            })
            .when(!is_local, |d| {
                d.child(
                    div()
                        .id(SharedString::from(format!("src-pin-{}", s.id)))
                        .size(u(ui::BTN_H))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(|st| st.bg(rgb(theme::hover())))
                        .child(gpui::svg().path("icons/pin.svg").size(u(14.)).text_color(rgb(if is_pinned { theme::accent_text() } else { theme::faint() })))
                        .tooltip(move |_, cx| cx.new(|_| crate::Tip(if is_pinned { "Unpin source" } else { "Pin source" }.into())).into())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.store.update(cx, |st, cx| st.edit_prefs(cx, |p| p.toggle_pin(&pkg)));
                            cx.notify();
                        })),
                )
            })
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(SelectSource { id: id.clone(), latest: false });
            }))
            .into_any_element()
    }

    fn section_header(title: impl Into<SharedString>, count: usize) -> gpui::Div {
        div()
            .pt(u(20.))
            .pb(u(8.))
            .px(u(12.))
            .child(ui::section_label(title, Some(count)))
    }

    fn filter_drawer(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.filter_open {
            return None;
        }
        let fq = self.filter_query.clone();
        let (mut ordered_langs, nsfw_hidden) = {
            let reg = self.registry.read(cx);
            let store = self.store.read(cx);
            let mut by_lang: BTreeMap<String, Vec<(String, String, String, bool)>> = BTreeMap::new();
            let mut langs_cache: HashMap<String, Vec<String>> = HashMap::new();
            for s in &reg.sources {
                if store.hides(Area::Sources, &s.id) {
                    continue;
                }
                let lbl = lang_label(&s.lang).to_lowercase();
                if !fq.is_empty() && !s.name.to_lowercase().contains(&fq) && !lbl.contains(&fq) && !s.lang.to_lowercase().contains(&fq) {
                    continue;
                }
                let enabled = store
                    .languages(&s.pkg)
                    .map(|l| l.iter().any(|x| x == &s.lang))
                    .unwrap_or_else(|| {
                        let avail = langs_cache.entry(s.pkg.clone()).or_insert_with(|| reg.languages(&s.pkg));
                        if avail.iter().any(|x| x == "en") { s.lang == "en" } else { true }
                    });
                by_lang.entry(s.lang.clone()).or_default().push((s.pkg.clone(), s.name.clone(), s.lang.clone(), enabled));
            }
            for list in by_lang.values_mut() {
                list.sort_by_cached_key(|(_, name, _, _)| name.to_lowercase());
            }
            type LangSourceItem = (String, String, String, bool);
            let mut groups: Vec<(String, Vec<LangSourceItem>)> = by_lang.into_iter().collect();
            groups.sort_by_key(|(lang, items)| {
                let any_on = items.iter().any(|(_, _, _, on)| *on);
                (lang != "en", lang != "all", !any_on, lang_label(lang))
            });
            (groups, store.prefs().nsfw.get(Area::Sources))
        };
        let drawer = div()
            .id("sources-filter-drawer")
            .occlude()
            .w(u(400.))
            .max_w_full()
            .h_full()
            .bg(rgb(theme::surface()))
            .border_l_1()
            .border_color(rgb(theme::line()))
            .shadow_lg()
            .flex()
            .flex_col()
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .px(u(20.))
                    .py(u(14.))
                    .border_b_1()
                    .border_color(rgb(theme::rule()))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_size(u(16.)).font_weight(FontWeight::SEMIBOLD).child("Enabled sources"))
                    .child(ui::action_button_compact("sf-close", "Close", ui::ButtonTone::Secondary).on_click(cx.listener(|this, _, _, cx| {
                        this.filter_open = false;
                        cx.notify();
                    }))),
            )
            .child(
                div()
                    .px(u(20.))
                    .py(u(10.))
                    .border_b_1()
                    .border_color(rgb(theme::rule()))
                    .flex()
                    .flex_col()
                    .gap(u(10.))
                    .child(self.filter_search.clone())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_size(u(13.)).text_color(rgb(theme::body())).child("Hide 18+ sources"))
                            .child(ui::toggle_switch("sf-nsfw", nsfw_hidden, None).on_click(cx.listener(|this, _, _, cx| {
                                this.store.update(cx, |s, cx| {
                                    s.edit_prefs(cx, |p| {
                                        let next = !p.nsfw.get(Area::Sources);
                                        p.nsfw.sources = next;
                                        if !next {
                                            p.nsfw.all = false;
                                        }
                                    });
                                });
                                cx.notify();
                            }))),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_size(u(13.)).text_color(rgb(theme::body())).child("Hide in-library entries in Browse"))
                            .child(ui::toggle_switch("sf-hide-lib", self.store.read(cx).prefs().hide_library_browse, None).on_click(cx.listener(|this, _, _, cx| {
                                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.hide_library_browse = !p.hide_library_browse));
                                cx.notify();
                            }))),
                    )
                    .child({
                        let cat_names: Vec<String> = self.store.read(cx).prefs().library_options.source_categories.keys().cloned().collect();
                        let managing = self.manage_cat.clone().filter(|m| cat_names.contains(m));
                        let all_srcs: Vec<(String, String)> = {
                            let reg = self.registry.read(cx);
                            reg.browsable(self.store.read(cx)).into_iter().map(|s| (s.id, s.name)).collect()
                        };
                        let assigned: Vec<String> = managing
                            .as_ref()
                            .and_then(|m| self.store.read(cx).prefs().library_options.source_categories.get(m).cloned())
                            .unwrap_or_default();
                        div()
                            .pt(u(6.))
                            .border_t_1()
                            .border_color(rgb(theme::rule()))
                            .flex()
                            .flex_col()
                            .gap(u(8.))
                            .child(ui::section_label("SOURCE CATEGORIES", Some(cat_names.len())))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(u(6.))
                                    .child(div().flex_1().min_w_0().child(self.source_cat_input.clone()))
                                    .child(ui::action_button_compact("sf-cat-add", "Add", ui::ButtonTone::Primary).on_click(cx.listener(|this, _, _, cx| {
                                        let name = this.source_cat_input.read(cx).text.trim().to_string();
                                        if !name.is_empty() {
                                            this.store.update(cx, |s, cx| {
                                                s.edit_prefs(cx, |p| {
                                                    p.library_options.source_categories.entry(name.clone()).or_default();
                                                });
                                            });
                                            this.manage_cat = Some(name);
                                            this.source_cat_input.update(cx, |i, cx| i.clear(cx));
                                            cx.notify();
                                        }
                                    }))),
                            )
                            .when(!cat_names.is_empty(), |d| {
                                d.child(
                                    div().flex().flex_wrap().gap(u(4.)).children(cat_names.iter().enumerate().map(|(ci, cname)| {
                                        let on = managing.as_deref() == Some(cname.as_str());
                                        let cname_c = cname.clone();
                                        ui::filter_chip_compact(("sf-cat-pick", ci), cname.clone(), on).on_click(cx.listener(move |this, _, _, cx| {
                                            this.manage_cat = if on { None } else { Some(cname_c.clone()) };
                                            cx.notify();
                                        }))
                                    })),
                                )
                            })
                            .when_some(managing, |d, mname| {
                                let m_rm = mname.clone();
                                d.child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(u(6.))
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .child(div().text_size(u(11.5)).text_color(rgb(theme::muted())).child(format!("Assign sources to \"{mname}\"")))
                                                .child(ui::action_button_compact("sf-cat-del", "Delete", ui::ButtonTone::Danger).h(u(22.)).on_click(cx.listener(move |this, _, _, cx| {
                                                    let m_rm = m_rm.clone();
                                                    this.store.update(cx, |s, cx| {
                                                        s.edit_prefs(cx, |p| {
                                                            p.library_options.source_categories.remove(&m_rm);
                                                        });
                                                    });
                                                    if this.active_source_cat.as_deref() == Some(m_rm.as_str()) {
                                                        this.active_source_cat = None;
                                                    }
                                                    this.manage_cat = None;
                                                    cx.notify();
                                                }))),
                                        )
                                        .child(
                                            div().flex().flex_wrap().gap(u(4.)).children(all_srcs.into_iter().enumerate().map(|(si, (sid, sname))| {
                                                let has = assigned.contains(&sid);
                                                let m_tg = mname.clone();
                                                ui::filter_chip_compact(("sf-cat-src", si), sname, has).on_click(cx.listener(move |this, _, _, cx| {
                                                    let (m_tg, sid) = (m_tg.clone(), sid.clone());
                                                    this.store.update(cx, |s, cx| {
                                                        s.edit_prefs(cx, |p| {
                                                            let entry = p.library_options.source_categories.entry(m_tg).or_default();
                                                            if let Some(pos) = entry.iter().position(|x| x == &sid) {
                                                                entry.remove(pos);
                                                            } else {
                                                                entry.push(sid);
                                                                entry.sort();
                                                            }
                                                        });
                                                    });
                                                    cx.notify();
                                                }))
                                            })),
                                        ),
                                )
                            })
                    }),
            )
            .child(
                div()
                    .id("sf-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.filter_scroll)
                    .px(u(12.))
                    .py(u(8.))
                    .children(ordered_langs.drain(..).map(|(lang, items)| {
                        let all_on = items.iter().all(|(_, _, _, on)| *on);
                        let count = items.len();
                        let pkgs_lg: Vec<(String, String)> = items.iter().map(|(pkg, _, lg, _)| (pkg.clone(), lg.clone())).collect();
                        let master_id = SharedString::from(format!("sf-all-{lang}"));
                        div()
                            .pb(u(12.))
                            .child(
                                div()
                                    .px(u(8.))
                                    .py(u(6.))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(ui::section_label(lang_label(&lang), Some(count)))
                                    .child(
                                        ui::action_button_compact(master_id, if all_on { "Disable all" } else { "Enable all" }, ui::ButtonTone::Secondary)
                                            .h(u(22.))
                                            .px(u(8.))
                                            .text_size(u(11.))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                let targets = pkgs_lg.clone();
                                                let enable = !all_on;
                                                let avail_map: HashMap<String, Vec<String>> = {
                                                    let reg = this.registry.read(cx);
                                                    targets.iter().map(|(pkg, _)| (pkg.clone(), reg.languages(pkg))).collect()
                                                };
                                                this.store.update(cx, |s, cx| {
                                                    for (pkg, lg) in &targets {
                                                        let avail = avail_map.get(pkg).cloned().unwrap_or_default();
                                                        let mut cur = s
                                                            .languages(pkg)
                                                            .cloned()
                                                            .unwrap_or_else(|| if avail.iter().any(|l| l == "en") { vec!["en".into()] } else { avail });
                                                        if enable {
                                                            if !cur.contains(lg) {
                                                                cur.push(lg.clone());
                                                            }
                                                        } else {
                                                            cur.retain(|x| x != lg);
                                                        }
                                                        s.set_languages(pkg, cur, cx);
                                                    }
                                                });
                                                cx.notify();
                                            })),
                                    ),
                            )
                            .children(items.into_iter().enumerate().map(|(idx, (pkg, name, lg, enabled))| {
                                div()
                                    .id(SharedString::from(format!("sf-{lg}-{idx}-{pkg}")))
                                    .px(u(10.))
                                    .py(u(7.))
                                    .rounded(u(7.))
                                    .flex()
                                    .items_center()
                                    .gap(u(10.))
                                    .cursor_pointer()
                                    .hover(|st| st.bg(rgb(theme::hover())))
                                    .child(
                                        div()
                                            .size(u(16.))
                                            .rounded(u(4.))
                                            .border_1()
                                            .border_color(rgb(if enabled { theme::accent() } else { theme::line() }))
                                            .bg(rgb(if enabled { theme::accent() } else { theme::bg() }))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .when(enabled, |d| d.child(crate::check(11., theme::on(theme::accent())))),
                                    )
                                    .child(div().flex_1().min_w_0().truncate().text_size(u(13.)).text_color(rgb(theme::text())).child(name))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let avail = this.registry.read(cx).languages(&pkg);
                                        this.store.update(cx, |s, cx| {
                                            let mut cur = s
                                                .languages(&pkg)
                                                .cloned()
                                                .unwrap_or_else(|| if avail.iter().any(|l| l == "en") { vec!["en".into()] } else { avail });
                                            if enabled {
                                                cur.retain(|x| x != &lg);
                                            } else if !cur.contains(&lg) {
                                                cur.push(lg.clone());
                                            }
                                            s.set_languages(&pkg, cur, cx);
                                        });
                                        cx.notify();
                                    }))
                            }))
                    })),
            );
        Some(
            div()
                .id("sf-overlay")
                .absolute()
                .inset_0()
                .occlude()
                .bg(theme::scrim(0x70))
                .flex()
                .justify_end()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.filter_open = false;
                    cx.notify();
                }))
                .child(drawer)
                .into_any_element(),
        )
    }

    fn grid_rows(cols: usize, mut cards: Vec<AnyElement>) -> gpui::Div {
        let mut wrap = div().w_full().flex().flex_col().gap(u(8.)).px(u(12.));
        while !cards.is_empty() {
            let take = cols.min(cards.len());
            let items: Vec<AnyElement> = cards.drain(..take).collect();
            let mut row = div().w_full().flex().gap(u(8.));
            for el in items {
                row = row.child(div().flex_1().min_w_0().child(el));
            }
            for _ in take..cols {
                row = row.child(div().flex_1().min_w_0());
            }
            wrap = wrap.child(row);
        }
        wrap
    }

    fn render_migrate_entries(&mut self, src_id: String, src_name: String, cx: &mut Context<Self>) -> AnyElement {
        let mut entries: Vec<Series> = {
            let store = self.store.read(cx);
            let q = &self.migrate_query;
            store
                .library()
                .into_iter()
                .filter(|s| s.source == src_id && store.is_visible(Area::Library, s, false))
                .filter(|s| q.is_empty() || s.title().to_lowercase().contains(q))
                .cloned()
                .collect()
        };
        entries.sort_by_cached_key(|s| s.title().to_lowercase());
        let visible_urls: Vec<String> = entries.iter().map(|s| s.url().to_string()).collect();
        let all_selected = !visible_urls.is_empty() && visible_urls.iter().all(|u| self.migrate_selected.contains(u));
        let sel_count = self.migrate_selected.len();
        let total = entries.len();
        let to_migrate: Vec<Series> = {
            let store = self.store.read(cx);
            store
                .library()
                .into_iter()
                .filter(|s| s.source == src_id && store.is_visible(Area::Library, s, false) && self.migrate_selected.contains(s.url()))
                .cloned()
                .collect()
        };
        let rows: Vec<AnyElement> = entries
            .iter()
            .enumerate()
            .map(|(idx, s)| {
                let url = s.url().to_string();
                let checked = self.migrate_selected.contains(&url);
                let title = s.title().to_string();
                let ch_total = s.chapters.len();
                let unread = s.stats().unread;
                let progress_note = s
                    .progress
                    .as_ref()
                    .map(|p| format!("Last: {} (p.{}/{})", p.chapter_name, p.page + 1, p.pages.max(1)))
                    .unwrap_or_else(|| "Not started".into());
                let meta = format!("{ch_total} ch · {unread} unread · {progress_note}");
                let visible_for_click = visible_urls.clone();
                let row_url = url.clone();
                let img_src = s.manga["thumbnailUrl"].as_str().map(str::to_string);
                let thumb = self.covers.get(
                    &self.cache,
                    self.registry.read(cx).source(&src_id).map(Fetch::Cover),
                    img_src.as_deref(),
                    |v: &mut SourcesView| &mut v.covers,
                    cx,
                );
                let initial = title.chars().next().unwrap_or('?').to_uppercase().to_string();
                div()
                    .id(SharedString::from(format!("mig-entry-{idx}")))
                    .h(u(64.))
                    .px(u(12.))
                    .rounded(u(ui::CARD_RADIUS))
                    .bg(rgb(if checked { theme::hover() } else { theme::surface() }))
                    .border_1()
                    .border_color(rgb(if checked { theme::accent() } else { theme::rule() }))
                    .flex()
                    .items_center()
                    .gap(u(12.))
                    .cursor_pointer()
                    .hover(|st| st.bg(rgb(theme::hover())).border_color(rgb(if checked { theme::accent() } else { theme::line() })))
                    .child(
                        div()
                            .flex_none()
                            .size(u(18.))
                            .rounded(u(5.))
                            .border_1()
                            .border_color(rgb(if checked { theme::accent() } else { theme::line() }))
                            .bg(rgb(if checked { theme::accent() } else { theme::bg() }))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(u(11.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(theme::on(theme::accent())))
                            .when(checked, |d| d.child("✓")),
                    )
                    .child(
                        div()
                            .flex_none()
                            .w(u(34.))
                            .h(u(46.))
                            .rounded(u(5.))
                            .overflow_hidden()
                            .bg(rgb(theme::bg()))
                            .border_1()
                            .border_color(rgb(theme::rule()))
                            .flex()
                            .items_center()
                            .justify_center()
                            .map(|d| match thumb {
                                Some(image) => d.child(img(image).size_full().object_fit(gpui::ObjectFit::Cover)),
                                None => d.text_size(u(12.)).text_color(rgb(theme::muted())).child(initial),
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(u(2.))
                            .child(div().text_size(u(13.5)).font_weight(FontWeight::MEDIUM).text_color(rgb(theme::text())).truncate().child(title))
                            .child(div().font_family(crate::fonts::mono()).text_size(u(11.)).text_color(rgb(theme::muted())).truncate().child(meta)),
                    )
                    .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, _, cx| {
                        let shift = ev.modifiers().shift;
                        if shift && let Some(anchor) = this.migrate_last_idx {
                            let (lo, hi) = (anchor.min(idx), anchor.max(idx));
                            for u_str in visible_for_click.iter().take(hi + 1).skip(lo) {
                                this.migrate_selected.insert(u_str.clone());
                            }
                            this.migrate_last_idx = Some(idx);
                            cx.notify();
                            return;
                        }
                        if !this.migrate_selected.remove(&row_url) {
                            this.migrate_selected.insert(row_url.clone());
                        }
                        this.migrate_last_idx = Some(idx);
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();

        let vis_for_all = visible_urls.clone();
        let vis_for_inv = visible_urls;
        let can_migrate = !to_migrate.is_empty();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .px(u(ui::PAGE_PAD))
                    .pt(u(14.))
                    .pb(u(8.))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(u(8.))
                    .child(ui::action_button("mig-back", "← Sources", ui::ButtonTone::Secondary).on_click(cx.listener(|this, _, _, cx| {
                        this.migrate_source = None;
                        this.migrate_selected.clear();
                        this.migrate_last_idx = None;
                        this.migrate_query.clear();
                        this.migrate_search.update(cx, |t, cx| t.set_text(String::new(), cx));
                        this.scroll.set_offset(Default::default());
                        cx.notify();
                    })))
                    .child(div().text_size(u(16.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(theme::text())).child(src_name))
                    .child(div().font_family(crate::fonts::mono()).text_size(u(12.)).text_color(rgb(theme::muted())).child(format!("{total} series")))
                    .when(sel_count > 0, |d| d.child(ui::badge_count(format!("{sel_count} selected"), true)))
                    .child(div().ml_auto().flex().flex_wrap().items_center().gap(u(8.))
                        .child(div().w(u(220.)).child(self.migrate_search.clone()))
                        .child(ui::action_button("mig-sel-all", if all_selected { "Select none" } else { "Select all" }, ui::ButtonTone::Secondary).on_click(cx.listener(move |this, _, _, cx| {
                            if all_selected {
                                for u_str in &vis_for_all {
                                    this.migrate_selected.remove(u_str);
                                }
                            } else {
                                for u_str in &vis_for_all {
                                    this.migrate_selected.insert(u_str.clone());
                                }
                            }
                            cx.notify();
                        })))
                        .child(ui::action_button("mig-sel-inv", "Invert", ui::ButtonTone::Secondary).on_click(cx.listener(move |this, _, _, cx| {
                            for u_str in &vis_for_inv {
                                if !this.migrate_selected.remove(u_str) {
                                    this.migrate_selected.insert(u_str.clone());
                                }
                            }
                            cx.notify();
                        })))
                        .child(
                            ui::action_button(
                                "mig-run-sel",
                                if sel_count > 0 { format!("Migrate ({sel_count})") } else { "Migrate".into() },
                                ui::ButtonTone::Primary,
                            )
                            .when(!can_migrate, |d| d.opacity(0.45))
                            .when(can_migrate, |d| {
                                d.on_click(cx.listener(move |_, _, _, cx| {
                                    cx.emit(MigrateSource(to_migrate.clone()));
                                }))
                            }),
                        )),
            )
            .child(
                div()
                    .px(u(ui::PAGE_PAD))
                    .pb(u(10.))
                    .text_size(u(12.))
                    .text_color(rgb(theme::faint()))
                    .child("Click to toggle · Shift+click to select a range · Esc returns to sources"),
            )
            .child(
                div()
                    .id("mig-entry-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .px(u(ui::PAGE_PAD))
                    .pb(u(32.))
                    .flex()
                    .flex_col()
                    .gap(u(8.))
                    .when(rows.is_empty(), |d| {
                        d.child(ui::empty_state(
                            "icons/icon-folder.svg",
                            "No matching series",
                            "Try clearing your series filter.",
                            None,
                        ))
                    })
                    .children(rows),
            )
            .child(crate::scrollbar("sources-scroll-list", self.scroll.clone()))
            .into_any_element()
    }

    fn render_migrate(&mut self, src_cols: usize, cx: &mut Context<Self>) -> AnyElement {
        if let Some((src_id, src_name)) = self.migrate_source.clone() {
            return self.render_migrate_entries(src_id, src_name, cx);
        }
        let mut by_source: HashMap<String, Vec<Series>> = HashMap::new();
        {
            let store = self.store.read(cx);
            for s in store.library() {
                if store.is_visible(Area::Library, s, false) {
                    by_source.entry(s.source.clone()).or_default().push(s.clone());
                }
            }
        }
        let q = self.query.clone();
        let mut groups: Vec<MigrateGroup> = {
            let reg = self.registry.read(cx);
            by_source
                .into_iter()
                .filter_map(|(id, series)| {
                    let name = series[0].source_name.clone();
                    let missing = !reg.source_or_saved(&id, &name).installed;
                    if self.missing_only && !missing {
                        return None;
                    }
                    if !q.is_empty() && !name.to_lowercase().contains(&q) {
                        return None;
                    }
                    let info = reg.sources.iter().find(|s| s.id == id);
                    let icon_url = info.and_then(|s| reg.icon_url(&s.pkg)).map(str::to_string);
                    let lang = info.map(|s| lang_label(&s.lang)).unwrap_or_else(|| if missing { "Uninstalled".into() } else { String::new() });
                    Some(MigrateGroup { name, missing, icon_url, lang, series })
                })
                .collect()
        };
        groups.sort_by_cached_key(|g| {
            (
                !g.missing,
                if self.sort_by_count { std::cmp::Reverse(g.series.len()) } else { std::cmp::Reverse(0) },
                g.name.to_lowercase(),
            )
        });
        let rows: Vec<AnyElement> = groups
            .into_iter()
            .enumerate()
            .map(|(idx, g)| {
                let count = g.series.len();
                let icon = self.covers.get(&self.cache, Some(Fetch::Icon), g.icon_url.as_deref(), |v: &mut SourcesView| &mut v.covers, cx);
                let initial = g.name.chars().next().unwrap_or('?').to_uppercase().to_string();
                let src_id = g.series[0].source.clone();
                let src_name = g.name.clone();
                div()
                    .id(SharedString::from(format!("mig-src-{idx}")))
                    .h(u(56.))
                    .px(u(12.))
                    .rounded(u(ui::CARD_RADIUS))
                    .bg(rgb(theme::surface()))
                    .border_1()
                    .border_color(rgb(theme::rule()))
                    .flex()
                    .items_center()
                    .gap(u(12.))
                    .cursor_pointer()
                    .hover(|st| st.bg(rgb(theme::hover())).border_color(rgb(theme::line())))
                    .child(
                        div()
                            .flex_none()
                            .size(u(36.))
                            .rounded(u(8.))
                            .overflow_hidden()
                            .bg(rgb(theme::bg()))
                            .border_1()
                            .border_color(rgb(if g.missing { theme::accent() } else { theme::line() }))
                            .flex()
                            .items_center()
                            .justify_center()
                            .map(|d| match icon {
                                Some(image) => d.child(img(image).size_full().object_fit(gpui::ObjectFit::Cover)),
                                None => d.text_size(u(14.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(if g.missing { theme::accent_text() } else { theme::muted() })).child(if g.missing { "!".into() } else { initial }),
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(u(2.))
                            .child(div().text_size(u(14.)).font_weight(FontWeight::MEDIUM).truncate().child(g.name))
                            .child(div().text_size(u(12.)).text_color(rgb(if g.missing { theme::accent_text() } else { theme::faint() })).child(g.lang)),
                    )
                    .child(ui::badge_count(count.to_string(), g.missing))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.migrate_source = Some((src_id.clone(), src_name.clone()));
                        this.migrate_selected.clear();
                        this.migrate_last_idx = None;
                        this.migrate_query.clear();
                        this.migrate_search.update(cx, |t, cx| t.set_text(String::new(), cx));
                        this.scroll.set_offset(Default::default());
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();

        let is_empty = rows.is_empty();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .px(u(ui::PAGE_PAD))
                    .pt(u(14.))
                    .pb(u(10.))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(u(10.))
                    .child(div().flex_1().min_w(u(200.)).max_w(u(360.)).child(self.search.clone()))
                    .child(ui::filter_chip("mig-missing", "Missing only", self.missing_only).on_click(cx.listener(|this, _, _, cx| {
                        this.missing_only = !this.missing_only;
                        cx.notify();
                    })))
                    .child(ui::action_button("mig-sort", if self.sort_by_count { "Sort: Count" } else { "Sort: A–Z" }, ui::ButtonTone::Secondary).on_click(cx.listener(|this, _, _, cx| {
                        this.sort_by_count = !this.sort_by_count;
                        cx.notify();
                    }))),
            )
            .child(
                div()
                    .px(u(ui::PAGE_PAD))
                    .pb(u(8.))
                    .text_size(u(12.))
                    .text_color(rgb(theme::faint()))
                    .child("Select a source to pick specific entries to migrate (multi-select & Shift+click range)."),
            )
            .child(
                div()
                    .id("mig-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .px(u(ui::PAGE_PAD - 12.))
                    .pb(u(32.))
                    .when(is_empty, |d| {
                        d.child(ui::empty_state(
                            "icons/icon-folder.svg",
                            if self.missing_only { "No missing sources" } else { "No matching sources" },
                            if self.missing_only { "All library sources are installed." } else { "Try clearing your search filter." },
                            None,
                        ))
                    })
                    .when(!is_empty, |d| d.child(Self::grid_rows(src_cols, rows))),
            )
            .child(crate::scrollbar("sources-scroll-migrate", self.scroll.clone()))
            .into_any_element()
    }
}

impl Render for SourcesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content_w = crate::content_width(window) / crate::zoom();
        let src_cols = if content_w >= 1120. { 3usize } else if content_w >= 720. { 2usize } else { 1usize };
        if self.migrate_mode {
            return div().relative().size_full().child(self.render_migrate(src_cols, cx));
        }
        let (all, pinned_pkgs, nsfw_ids, recent_ids, incognito, ready, status) = {
            let reg = self.registry.read(cx);
            let store = self.store.read(cx);
            let p = store.prefs();
            (
                reg.browsable(store),
                p.pinned.clone(),
                p.nsfw_sources.clone(),
                p.library_options.recent_sources.clone(),
                p.incognito,
                reg.ready,
                reg.status.clone(),
            )
        };
        let source_cats = self.store.read(cx).prefs().library_options.source_categories.clone();
        let active_cat_srcs: Option<Vec<String>> = self.active_source_cat.as_ref().and_then(|c| source_cats.get(c).cloned());
        let lib_counts = self.lib_counts.clone();
        let q = self.query.clone();
        let filtered: Vec<SourceInfo> = all
            .into_iter()
            .filter(|s| q.is_empty() || s.name.to_lowercase().contains(&q) || s.lang.to_lowercase().contains(&q))
            .filter(|s| active_cat_srcs.as_ref().is_none_or(|ids| ids.contains(&s.id)))
            .collect();
        let recent: Vec<SourceInfo> = if incognito || !q.is_empty() {
            vec![]
        } else {
            recent_ids.iter().filter_map(|id| filtered.iter().find(|s| &s.id == id).cloned()).collect()
        };
        let pinned: Vec<SourceInfo> = filtered.iter().filter(|s| pinned_pkgs.contains(&s.pkg)).cloned().collect();
        let mut by_lang: BTreeMap<String, Vec<SourceInfo>> = BTreeMap::new();
        for s in &filtered {
            if !pinned_pkgs.contains(&s.pkg) {
                by_lang.entry(s.lang.clone()).or_default().push(s.clone());
            }
        }
        for list in by_lang.values_mut() {
            list.sort_by_cached_key(|s| s.name.to_lowercase());
        }

        let mut body = div().w_full().flex().flex_col().gap(u(2.));
        if !recent.is_empty() {
            body = body.child(Self::section_header("Last used", recent.len()));
            let mut cards = Vec::with_capacity(recent.len());
            for (i, s) in recent.iter().enumerate() {
                let lc = lib_counts.get(&s.id).copied().unwrap_or(0);
                cards.push(self.source_row(format!("rec-src-{i}").into(), s, pinned_pkgs.contains(&s.pkg), nsfw_ids.contains(&s.id), lc, cx));
            }
            body = body.child(Self::grid_rows(src_cols, cards));
        }
        if !pinned.is_empty() {
            body = body.child(Self::section_header("Pinned", pinned.len()));
            let mut cards = Vec::with_capacity(pinned.len());
            for (i, s) in pinned.iter().enumerate() {
                let lc = lib_counts.get(&s.id).copied().unwrap_or(0);
                cards.push(self.source_row(format!("pin-src-{i}").into(), s, true, nsfw_ids.contains(&s.id), lc, cx));
            }
            body = body.child(Self::grid_rows(src_cols, cards));
        }
        let mut lang_order: Vec<String> = by_lang.keys().cloned().collect();
        lang_order.sort_by_key(|l| (l != "all", l != "en", l == "local", lang_label(l)));
        for lg in lang_order {
            if let Some(list) = by_lang.remove(&lg) {
                body = body.child(Self::section_header(lang_label(&lg), list.len()));
                let mut cards = Vec::with_capacity(list.len());
                for (i, s) in list.iter().enumerate() {
                    let lc = lib_counts.get(&s.id).copied().unwrap_or(0);
                    cards.push(self.source_row(format!("lg-{lg}-{i}").into(), s, false, nsfw_ids.contains(&s.id), lc, cx));
                }
                body = body.child(Self::grid_rows(src_cols, cards));
            }
        }

        let empty = filtered.is_empty();
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .px(u(ui::PAGE_PAD))
                    .pt(u(14.))
                    .pb(u(10.))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(u(10.))
                    .child(div().flex_1().min_w(u(200.)).max_w(u(360.)).child(self.search.clone()))
                    .child(small_button("src-filter-btn", "Sources filter", self.filter_open).on_click(cx.listener(|this, _, _, cx| {
                        this.filter_open = true;
                        cx.notify();
                    }))),
            )
            .when(!source_cats.is_empty(), |d| {
                d.child(
                    div()
                        .px(u(ui::PAGE_PAD))
                        .pb(u(8.))
                        .flex()
                        .flex_wrap()
                        .gap(u(4.))
                        .child(ui::scope_tab("src-cat-all", "All sources", None, self.active_source_cat.is_none()).on_click(cx.listener(|this, _, _, cx| {
                            this.active_source_cat = None;
                            cx.notify();
                        })))
                        .children(source_cats.keys().enumerate().map(|(ci, cname)| {
                            let on = self.active_source_cat.as_deref() == Some(cname.as_str());
                            let cname_c = cname.clone();
                            ui::scope_tab(("src-cat", ci), cname.clone(), None, on).on_click(cx.listener(move |this, _, _, cx| {
                                this.active_source_cat = if on { None } else { Some(cname_c.clone()) };
                                cx.notify();
                            }))
                        })),
                )
            })
            .child(
                div()
                    .id("sources-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .px(u(ui::PAGE_PAD - 12.))
                    .pb(u(32.))
                    .when(empty, |d| {
                        d.child(ui::empty_state(
                            "icons/search.svg",
                            if !ready { "Loading sources…" } else if !q.is_empty() { "No sources match" } else { "No sources installed" },
                            if !ready {
                                status.to_string()
                            } else if !q.is_empty() {
                                "Try clearing your search filter.".to_string()
                            } else {
                                "Open the Extensions tab above to add a repo and install sources.".to_string()
                            },
                            None,
                        ))
                    })
                    .when(!empty, |d| d.child(body)),
            )
            .child(crate::scrollbar("sources-scroll-browse", self.scroll.clone()))
            .children(self.filter_drawer(cx))
    }
}
