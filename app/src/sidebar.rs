//! The left rail: reading views, your sources, and the app's own pages. Collapses to short labels.

use crate::store::SyncStatus;
use crate::*;
use gpui::{Animation, AnimationExt, AnimationPhase, SpringAnimation, SpringConfig, StyledImage};

pub const WIDE: f32 = 232.;
pub const NARROW: f32 = 64.;

struct Tip(SharedString);

/// The source being dragged, and whether it is in the pinned group
struct Dragged(String, bool);

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().px(u(8.)).py(u(4.)).rounded(u(6.)).bg(rgb(theme::surface())).border_1().border_color(rgb(theme::line())).text_size(u(12.)).text_color(rgb(theme::text())).child(self.0.clone())
    }
}

/// A row with a short label that stays when collapsed and a long one that hides.
pub(crate) fn item(id: impl Into<gpui::ElementId>, short: AnyElement, label: SharedString, on: bool, narrow: bool) -> gpui::Stateful<gpui::Div> {
    item_with_badge(id, short, label, None, on, narrow)
}

pub(crate) fn item_with_badge(id: impl Into<gpui::ElementId>, short: AnyElement, label: SharedString, badge: Option<(SharedString, u32)>, on: bool, narrow: bool) -> gpui::Stateful<gpui::Div> {
    let tip = label.clone();
    div()
        .id(id)
        .relative()
        .flex_none()
        .h(u(32.))
        .px(u(10.))
        .rounded(u(7.))
        .flex()
        .items_center()
        .gap(u(10.))
        .when(narrow, |d| d.justify_center().px_0())
        .cursor_pointer()
        .text_color(rgb(if on { theme::text() } else { theme::body() }))
        .when(on, |d| d.bg(rgb(theme::surface())).font_weight(FontWeight::MEDIUM))
        .hover(|s| s.bg(rgb(theme::hover())))
        .child(short)
        .when(!narrow, |d| d.child(div().flex_1().min_w_0().truncate().child(label)))
        .when_some(badge, |d, (count, bg)| {
            if narrow {
                d.child(div().absolute().top(u(3.)).right(u(4.)).size(u(8.)).rounded_full().bg(rgb(bg)).border_1().border_color(rgb(theme::panel_bg())))
            } else {
                d.child(
                    div()
                        .flex_none()
                        .h(u(18.))
                        .min_w(u(18.))
                        .px(u(5.))
                        .rounded(u(9.))
                        .bg(rgb(bg))
                        .flex()
                        .items_center()
                        .justify_center()
                        .font_family(crate::fonts::mono())
                        .text_size(u(10.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(theme::on(bg)))
                        .child(count),
                )
            }
        })
        .when(narrow, |d| d.tooltip(move |_, cx| cx.new(|_| Tip(tip.clone())).into()))
}

const MOVE: std::time::Duration = std::time::Duration::from_millis(320);

/// Remembers where rows sat last frame so a pin change can slide them from there
#[derive(Default)]
pub(crate) struct Reflow {
    pins: Option<Vec<String>>,
    at: std::collections::HashMap<String, f32>,
    from: std::collections::HashMap<String, f32>,
    changed: Vec<String>,
    moves: usize,
    since: Option<std::time::Instant>,
}

impl Reflow {
    pub(crate) fn step(&mut self, pins: &[String], rows: impl IntoIterator<Item = (String, f32)>) {
        let same_pins = self.pins.as_deref() == Some(pins);
        if same_pins && !self.from.is_empty() && self.since.is_some_and(|t| t.elapsed() > MOVE) {
            self.from.clear();
        }
        if same_pins && self.from.is_empty() {
            // Fast path when pins are unchanged: update recorded y positions in place without cloning `pins`.
            let rows: Vec<(String, f32)> = rows.into_iter().collect();
            if rows.len() != self.at.len() {
                self.at.clear();
            }
            for (k, y) in rows {
                self.at.insert(k, y);
            }
            return;
        }
        let rows: std::collections::HashMap<String, f32> = rows.into_iter().collect();
        if let Some(old) = self.pins.as_ref().filter(|old| old.as_slice() != pins) {
            self.changed = old.iter().filter(|p| !pins.contains(p)).chain(pins.iter().filter(|p| !old.contains(p))).cloned().collect();
            self.from = rows.iter().filter_map(|(k, y)| Some((k.clone(), self.at.get(k)? - y))).collect();
            self.moves += 1;
            self.since = Some(std::time::Instant::now());
        } else if self.since.is_some_and(|t| t.elapsed() > MOVE) {
            // A row drawn again later must not replay the slide
            self.from.clear();
        }
        self.pins = Some(pins.to_vec());
        self.at = rows;
    }

    /// The row that was just pinned or unpinned travels above the others on a solid background
    pub(crate) fn slide(&self, key: &str, pkg: &str, bg: u32, row: AnyElement) -> AnyElement {
        let dy = self.from.get(key).copied().unwrap_or(0.);
        // Ends a little early so the row is back in the list, and clipped by it, when the slide stops
        let lifted = dy != 0. && self.changed.iter().any(|p| p == pkg) && self.since.is_some_and(|t| t.elapsed() + std::time::Duration::from_millis(40) < MOVE);
        let moving = div()
            .flex_none()
            .relative()
            .rounded(u(7.))
            .when(lifted, |d| d.bg(rgb(bg)))
            .child(row)
            .with_animation(SharedString::from(format!("move-{key}-{}", self.moves)), Animation::new(MOVE).with_easing(gpui::ease_in_out), move |d, t| d.top(u(dy * (1. - t))));
        if lifted { gpui::deferred(moving).with_priority(1).into_any_element() } else { moving.into_any_element() }
    }
}

pub(crate) fn grip(rest: f32) -> impl IntoElement {
    let dots = || div().flex().flex_col().gap(u(2.)).children((0..3).map(|_| div().size(u(2.)).rounded(u(1.)).bg(rgb(theme::faint()))));
    div()
        .flex_none()
        .flex()
        .gap(u(2.))
        .cursor(gpui::CursorStyle::OpenHand)
        .opacity(rest)
        .group_hover("source-row", |s| s.opacity(1.))
        .child(dots())
        .child(dots())
}

pub(crate) fn ja(text: &'static str, on: bool, narrow: bool) -> AnyElement {
    div()
        .font_family(crate::fonts::cjk())
        .text_size(u(if narrow { 12. } else { 11. }))
        .text_color(rgb(if on { theme::text() } else if narrow { theme::muted() } else { theme::faint() }))
        .when(!narrow, |d| d.w(u(26.)))
        .child(text)
        .into_any_element()
}

/// Settles in about 0.7 seconds without a bounce
const TIP: SpringConfig = SpringConfig::new(144., 24., 1.);

/// How far down the hat sits and its tilt in degrees
fn hat(on: bool, t: f32) -> (f32, f32) {
    let stops: &[(f32, f32, f32)] = if on {
        // Lifts, dips too far, then rests on the glasses
        &[(0., -1., 0.), (0.79, -4., 7.), (0.98, 4., -11.), (1., 3., -8.)]
    } else {
        &[(0., -1., 0.), (1., 3., -8.)]
    };
    let i = stops[1..stops.len() - 1].iter().take_while(|s| s.0 < t).count();
    let (a, b) = (stops[i], stops[i + 1]);
    let k = (t - a.0) / (b.0 - a.0);
    (a.1 + (b.1 - a.1) * k, a.2 + (b.2 - a.2) * k)
}

/// The hat and glasses, drawn part way between off and on
pub(crate) fn spy(on: bool, t: f32, color: gpui::Rgba, size: f32) -> gpui::Div {
    let (drop, tilt) = hat(on, t);
    let layer = |path: &'static str| gpui::svg().path(path).absolute().top_0().left_0().size(u(size)).text_color(color);
    let tip = gpui::Transformation::translate(gpui::point(px(0.), u(drop * size / 24.))).with_rotation(gpui::radians(tilt.to_radians()));
    div()
        .relative()
        .flex_none()
        .size(u(size))
        .child(layer("icons/spy-hat.svg").with_transformation(tip))
        .child(layer("icons/spy-glasses.svg"))
        .child(layer("icons/spy-lenses.svg").opacity(((t - 0.9) * 10.).max(0.)))
}

fn incognito(on: bool, narrow: bool) -> gpui::Stateful<gpui::Div> {
    let height = if narrow { 32. } else { 44. };
    let content = div().relative().size_full().flex().items_center().gap(u(10.)).map(|d| if narrow { d.justify_center() } else { d.px(u(10.)) });
    let content = content.with_spring("incognito-tip", SpringAnimation::new(TIP).to(AnimationPhase::from(on)), move |d, phase| {
        let t = phase.interpolate_clamped(0., 1.);
        let tint = |from, to| phase.interpolate_clamped(rgb(from), rgb(to));
        // The wash spreads out from the kanji, or the icon when collapsed
        let spread = (t * 1.25).min(1.);
        let (origin, ratio) = if narrow { (0.5, 1.25) } else { (0.11, 4.7) };
        let tall = (spread * ratio).min(1.);
        let wash = div()
            .absolute()
            .left(gpui::relative(origin * (1. - spread)))
            .top(gpui::relative((1. - tall) / 2.))
            .w(gpui::relative(spread))
            .h(gpui::relative(tall))
            .rounded(u(22. - 15. * spread))
            .bg(rgb(theme::wash()));
        let caption = div().h(u(13.)).overflow_hidden().font_family(crate::fonts::mono()).text_size(u(10.5)).line_height(u(13.)).text_color(tint(theme::faint(), theme::body())).child(
            div().relative().top(u(-13. * t)).child(div().h(u(13.)).child("saving history")).child(div().h(u(13.)).child("history paused")),
        );
        let color = tint(theme::faint(), theme::accent_text());
        d.child(wash)
            .when(!narrow, |d| {
                d.child(div().relative().flex_none().w(u(26.)).font_family(crate::fonts::cjk()).text_size(u(11.)).text_color(color).child("秘密")).child(
                    div().relative().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().line_height(u(17.)).font_weight(FontWeight::MEDIUM).text_color(tint(theme::body(), theme::text())).child("Incognito").child(caption.font_weight(FontWeight::NORMAL)),
                )
            })
            .child(spy(on, t, color, 22.))
    });
    div()
        .id("side-incognito")
        .h(u(height))
        .rounded(u(7.))
        .overflow_hidden()
        .cursor_pointer()
        .bg(rgb(theme::surface()))
        .hover(|s| s.bg(rgb(theme::hover())))
        .child(content)
        .when(narrow, |d| d.tooltip(|_, cx| cx.new(|_| Tip("Incognito".into())).into()))
}

fn label(text: &'static str) -> impl IntoElement {
    div().flex_none().px(u(10.)).pb(u(6.)).font_family(crate::fonts::mono()).text_size(u(10.5)).text_color(rgb(theme::faint())).child(text)
}

impl Root {
    pub(crate) fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        let on = !self.store.read(cx).prefs().sidebar_collapsed;
        self.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.sidebar_collapsed = on));
        self.sidebar_moves += 1;
        cx.notify();
    }

    fn pin_menu(&self, pkg: String, at: gpui::Point<gpui::Pixels>, cx: &mut Context<Self>) -> AnyElement {
        let text = if self.store.read(cx).prefs().pinned.contains(&pkg) { "Unpin" } else { "Pin to top" };
        let toggle = div().id("pin-toggle").px(u(12.)).py(u(7.)).rounded(u(6.)).text_size(u(13.)).cursor_pointer().hover(|s| s.bg(rgb(theme::hover()))).child(text);
        let menu = div()
            .id("pin-menu")
            .occlude()
            .w(u(150.))
            .p(u(5.))
            .rounded(u(10.))
            .border_1()
            .border_color(rgb(theme::line()))
            .bg(rgb(theme::surface()))
            .shadow_lg()
            .child(toggle.on_click(cx.listener(move |this, _, _, cx| {
                this.pin_menu = None;
                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.toggle_pin(&pkg)));
                cx.notify();
            })))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.pin_menu = None;
                cx.notify();
            }));
        gpui::deferred(gpui::anchored().position(at).snap_to_window_with_margin(u(8.)).child(menu)).with_priority(2).into_any_element()
    }

    pub(crate) fn sidebar(&mut self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let narrow = self.store.read(cx).prefs().sidebar_collapsed;
        let in_screen = self.migrate.is_none();
        let sources = self.registry.read(cx).browsable(self.store.read(cx));
        let urls: Vec<Option<String>> = {
            let registry = self.registry.read(cx);
            sources.iter().map(|s| registry.icon_url(&s.pkg).map(str::to_string)).collect()
        };
        let icons: Vec<Option<std::sync::Arc<gpui::RenderImage>>> = urls
            .iter()
            .map(|url| self.icons.get(&self.cache, Some(crate::covers::Fetch::Icon), url.as_deref(), |r: &mut Root| &mut r.icons, cx))
            .collect();
        let updates_badge = {
            let n = self.library.read(cx).new_total();
            (n > 0).then(|| (SharedString::from(if n > 99 { "99+".into() } else { n.to_string() }), theme::accent()))
        };
        let downloads_badge = {
            let (active, failed) = crate::downloads::get(cx).read(cx).counts();
            if active > 0 {
                Some((SharedString::from(active.to_string()), theme::accent()))
            } else if failed > 0 {
                Some((SharedString::from(format!("!{failed}")), 0xC9A24B))
            } else {
                None
            }
        };
        let ext_badge = {
            let n = self.registry.read(cx).update_count();
            (n > 0).then(|| (SharedString::from(n.to_string()), theme::accent()))
        };
        let nav = |tab: Tab, jp: &'static str, en: &'static str, badge: Option<(SharedString, u32)>, cx: &mut Context<Self>| {
            let on = in_screen && self.tab == tab;
            item_with_badge(en, ja(jp, on, narrow), en.into(), badge, on, narrow).on_click(cx.listener(move |this, _, window, cx| this.show(tab, window, cx)))
        };

        let browsing = in_screen && self.tab == Tab::Browse && self.browse_in_source;
        let current = self.browse.read(cx).source_id().map(str::to_string);
        let order: Vec<String> = sources.iter().map(|s| s.id.clone()).collect();
        let prefs = self.store.read(cx).prefs();
        let recent: Vec<_> = prefs.library_options.recent_sources.iter()
            .filter(|_| !narrow && !prefs.incognito)
            .filter_map(|id| sources.iter().find(|s| &s.id == id))
            .enumerate().map(|(i, s)| {
                let id = s.id.clone();
                let on = browsing && current.as_ref() == Some(&id);
                item(("last-source", i), div().size(u(6.)).rounded_full().bg(rgb(theme::accent())).into_any_element(),
                    s.name.clone().into(), on, false)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_source_view(&id, false, window, cx);
                    }))
            }).collect();
        let pins = prefs.pinned.clone();
        let pinned = sources.iter().filter(|s| pins.contains(&s.pkg)).count();
        let divided = pinned > 0 && pinned < sources.len();
        let divider_h = if narrow { 13. } else { 34. };
        let keys: Vec<(String, String)> = sources.iter().map(|s| (s.id.clone(), s.pkg.clone())).collect();
        let mut y = 0.;
        let mut at = vec![];
        for (i, (id, _)) in keys.iter().enumerate() {
            if divided && i == pinned {
                at.push((String::new(), y));
                y += divider_h + 2.;
            }
            at.push((id.clone(), y));
            y += 34.;
        }
        self.side_moves.step(&pins, at);
        let mut source_rows: Vec<AnyElement> = sources
            .into_iter()
            .zip(icons)
            .map(|(s, icon)| {
                let on = browsing && current.as_deref() == Some(s.id.as_str());
                let initial = s.name.chars().next().unwrap_or('?').to_uppercase().to_string();
                let short = match (narrow, icon) {
                    (true, icon) => div()
                        .flex_none()
                        .size(u(24.))
                        .rounded(u(12.))
                        .overflow_hidden()
                        .border_1()
                        .border_color(rgb(if on { theme::accent() } else { theme::line() }))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(u(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(if on { theme::text() } else { theme::muted() }))
                        .map(|d| match icon {
                            Some(image) => d.child(gpui::img(image).size_full().object_fit(gpui::ObjectFit::Cover)),
                            None => d.child(initial),
                        })
                        .into_any_element(),
                    (false, Some(image)) => div()
                        .flex_none()
                        .size(u(18.))
                        .rounded(u(4.))
                        .overflow_hidden()
                        .border_1()
                        .border_color(rgb(if on { theme::accent() } else { theme::line() }))
                        .child(gpui::img(image).size_full().object_fit(gpui::ObjectFit::Cover))
                        .into_any_element(),
                    (false, None) => div().flex_none().size(u(6.)).rounded(u(3.)).bg(rgb(if on { theme::accent() } else { theme::line() })).into_any_element(),
                };
                let name = if s.lang.is_empty() || s.lang == "all" || s.lang == "en" || s.lang == "local" { s.name.clone() } else { format!("{} · {}", s.name, s.lang) };
                let id = s.id.clone();
                let name: SharedString = name.into();
                let (grab, target, ids) = (s.id.clone(), s.id.clone(), order.clone());
                let (here, line) = (s.id.clone(), order.clone());
                let (pin, pkg) = (pins.contains(&s.pkg), s.pkg.clone());
                item(SharedString::from(format!("side-{}", s.id)), short, name.clone(), on, narrow)
                    .group("source-row")
                    .when(!narrow, |d| d.child(grip(0.35)))
                    .on_drag(Dragged(grab, pin), move |_, _, _, cx| cx.new(|_| Tip(name.clone())))
                    .drag_over::<Dragged>(move |d, from, _, _| {
                        let at = |id: &str| line.iter().position(|i| i == id);
                        if from.0 == here || from.1 != pin {
                            d
                        } else if at(&from.0) < at(&here) {
                            d.border_b_2().border_color(rgb(theme::accent()))
                        } else {
                            d.border_t_2().border_color(rgb(theme::accent()))
                        }
                    })
                    .on_drop(cx.listener(move |this, from: &Dragged, _, cx| {
                        if from.1 != pin {
                            return;
                        }
                        let mut ids = ids.clone();
                        let (Some(a), Some(b)) = (ids.iter().position(|i| *i == from.0), ids.iter().position(|i| *i == target)) else { return };
                        let moved = ids.remove(a);
                        ids.insert(b, moved);
                        this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.source_order = ids));
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_source_view(&id, false, window, cx);
                    }))
                    .on_mouse_down(gpui::MouseButton::Right, cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                        this.pin_menu = Some((pkg.clone(), ev.position));
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();
        source_rows = source_rows.into_iter().zip(&keys).map(|(row, (id, pkg))| self.side_moves.slide(id, pkg, theme::panel_bg(), row)).collect();
        if divided {
            let divider = div().flex_none().h(u(divider_h)).map(|d| {
                if narrow {
                    d.flex().items_center().px(u(10.)).child(div().w_full().h(gpui::px(1.)).bg(rgb(theme::rule())))
                } else {
                    d.pt(u(12.)).child(label("SOURCES"))
                }
            });
            source_rows.insert(pinned, self.side_moves.slide("", "", theme::panel_bg(), divider.into_any_element()));
        }
        let pin_menu = self.pin_menu.clone().map(|(pkg, at)| self.pin_menu(pkg, at, cx));

        let sync = match &self.store.read(cx).sync_status {
            SyncStatus::Idle => None,
            SyncStatus::Syncing => Some((0xC9A24Bu32, "Syncing…".to_string())),
            SyncStatus::Done(ms) => Some((0x6FBF73, format!("Synced {}", store::ago(*ms, store::now_ms())))),
            SyncStatus::Failed(_) => Some((theme::accent(), "Sync failed".to_string())),
        };

        let search = div()
            .id("side-search")
            .flex_none()
            .h(u(34.))
            .px(u(10.))
            .rounded(u(8.))
            .border_1()
            .border_color(rgb(theme::line()))
            .bg(rgb(theme::surface()))
            .flex()
            .items_center()
            .gap(u(8.))
            .when(narrow, |d| d.justify_center().px_0())
            .text_color(rgb(theme::muted()))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(theme::hover())))
            .child(search_icon())
            .when(!narrow, |d| {
                d.child(div().flex_1().child("Search")).child(
                    div().font_family(crate::fonts::mono()).text_size(u(11.)).text_color(rgb(theme::faint())).px(u(5.)).border_1().border_color(rgb(theme::line())).rounded(u(4.)).child(if cfg!(target_os = "macos") { "⌘K" } else { "Ctrl K" }),
                )
            })
            .on_click(cx.listener(|this, _, window, cx| this.open_palette(window, cx)));

        let brand = div()
            .flex()
            .items_center()
            .justify_between()
            .when(narrow, |d| d.flex_col().gap(u(10.)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(u(8.))
                    .when(!narrow, |d| d.px(u(8.)))
                    .child(
                        gpui::img(crate::app_icon::sidebar_image(crate::app_icon::phys_px(26., window)))
                            .flex_none()
                            .size(u(26.)),
                    )
                    .when(!narrow, |d| {
                        d.child(
                            div()
                                .font_family(crate::fonts::display())
                                .font_weight(FontWeight::BLACK)
                                .text_size(u(24.))
                                .child(crate::ui::APP_NAME_UPPER),
                        )
                    }),
            )
            .child(
                div()
                    .id("collapse")
                    .size(u(28.))
                    .rounded(u(7.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(theme::hover())))
                    .child(gpui::svg().path("icons/sidebar.svg").size(u(16.)).text_color(rgb(theme::faint())))
                    .tooltip(move |_, cx| {
                        let key = if cfg!(target_os = "macos") { "⌘\\" } else { "Ctrl \\" };
                        cx.new(|_| Tip(format!("{} sidebar ({key})", if narrow { "Expand" } else { "Collapse" }).into())).into()
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))),
            );

        let incognito_on = self.store.read(cx).prefs().incognito;
        let incognito = incognito(incognito_on, narrow).on_click(cx.listener(|this, _, _, cx| {
            this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.incognito = !p.incognito));
            cx.notify();
        }));
        let (from, to) = if narrow { (WIDE, NARROW) } else { (NARROW, WIDE) };
        // The first frame starts settled, so launching doesn't play the slide.
        let from = if self.sidebar_moves == 0 { to } else { from };
        div()
            .flex_none()
            .overflow_hidden()
            .h_full()
            .bg(rgb(theme::panel_bg()))
            .border_r_1()
            .border_color(rgb(theme::rule()))
            .flex()
            .flex_col()
            .gap(u(18.))
            .px(u(12.))
            .pt(u(18.))
            .pb(u(14.))
            .child(brand)
            .child(search)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(u(2.))
                    .when(!narrow, |d| d.child(label("READING")))
                    .child(nav(Tab::Library, "書庫", "Library", None, cx))
                    .when(!self.store.read(cx).prefs().hide_updates_nav, |d| d.child(nav(Tab::Updates, "新着", "Updates", updates_badge, cx)))
                    .when(!self.store.read(cx).prefs().hide_feed_nav, |d| d.child(nav(Tab::Feed, "配信", "Feed", None, cx)))
                    .when(!self.store.read(cx).prefs().hide_history_nav, |d| d.child(nav(Tab::History, "履歴", "History", None, cx)))
                    .child(nav(Tab::Search, "検索", "Global search", None, cx))
                    .child(nav(Tab::Stats, "統計", "Statistics", None, cx)),
            )
            .when(source_rows.is_empty(), |d| d.child(div().flex_1()))
            .when(!source_rows.is_empty(), |d| {
                d.child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .child(div().id("side-sources").flex_1().min_h_0().overflow_y_scroll().track_scroll(&self.side_scroll).flex().flex_col().gap(u(2.))
                            .when(!recent.is_empty(), |d| d.child(label("LAST USED")).children(recent))
                            .when(!narrow, |d| d.child(label(if pinned > 0 { "PINNED" } else { "SOURCES" })))
                            .children(source_rows))
                        .child(crate::scrollbar("sidebar-scroll", self.side_scroll.clone())),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(u(2.))
                    .child(nav(Tab::Browse, "一覧", "Browse", ext_badge, cx))
                    .child(nav(Tab::Downloads, "保存", "Downloads", downloads_badge, cx))
                    .child(nav(Tab::Settings, "設定", "Settings", None, cx)),
            )
            .child(
                div()
                    .pt(u(8.))
                    .border_t_1()
                    .border_color(rgb(theme::rule()))
                    .child(incognito),
            )
            .children(sync.map(|(color, text)| {
                div()
                    .mt(u(-12.))
                    .flex()
                    .items_center()
                    .gap(u(8.))
                    .pt(u(8.))
                    .px(u(10.))
                    .when(narrow, |d| d.justify_center().px_0())
                    .border_t_1()
                    .border_color(rgb(theme::rule()))
                    .font_family(crate::fonts::mono())
                    .text_size(u(11.))
                    .text_color(rgb(theme::faint()))
                    .child(div().flex_none().size(u(6.)).rounded(u(3.)).bg(rgb(color)))
                    .when(!narrow, |d| d.child(text))
            }))
            .children(pin_menu)
            .with_animation(("sidebar", self.sidebar_moves), Animation::new(SLIDE).with_easing(gpui::ease_out_quint()), move |d, t| {
                let w = from + (to - from) * t;
                set_sidebar_width(w);
                d.w(u(w))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{Reflow, hat};

    #[test]
    fn rows_slide_from_where_they_were_only_on_a_pin_change() {
        let rows = |a: &str, b: &str| [(a.to_string(), 0.), (b.to_string(), 34.)];
        let mut r = Reflow::default();
        r.step(&[], rows("one", "two"));
        r.step(&[], rows("two", "one"));
        assert!(r.from.is_empty(), "dragging a row doesn't slide");
        r.step(&["one".into()], rows("one", "two"));
        assert_eq!((r.from["one"], r.from["two"]), (34., -34.));
        assert_eq!(r.changed, ["one"]);
    }

    #[test]
    fn the_hat_rests_in_the_same_place_either_way() {
        for on in [true, false] {
            assert_eq!(hat(on, 0.), (-1., 0.));
            assert_eq!(hat(on, 1.), (3., -8.));
        }
        assert!(hat(true, 0.79).1 > 6.9, "it lifts before it dips");
    }
}
