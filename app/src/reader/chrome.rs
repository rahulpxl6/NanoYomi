//! Reader HUD timers, scrubber, layout/keys panels, chapter list drawer, and spinner helpers.

use super::Reader;
use super::types::*;
use crate::store::now_ms;
use crate::theme;
use gpui::{
    Animation, AnimationExt, AnyElement, AppContext, Context, DispatchPhase, InteractiveElement,
    IntoElement, LineCap, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ParentElement, PathBuilder, PathStyle, Pixels, Point, ScrollStrategy, SharedString,
    StatefulInteractiveElement, StrokeOptions, Styled, Window, canvas, div, point,
    prelude::FluentBuilder, px, relative, rgb, uniform_list,
};
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

impl Reader {
    pub(super) fn show_chrome(&mut self, for_: Duration, cx: &mut Context<Self>) {
        self.chrome = true;
        self.chrome_until = Instant::now() + for_;
        self.schedule_hide(cx);
    }


    pub(super) fn start_hud_clock_timer(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(15)).await;
                let keep_going = this.update(cx, |this, cx| {
                    let prefs = this.store.read(cx).prefs();
                    if !prefs.reader_hud || this.chrome || this.menu.is_some() || this.scrubbing {
                        return;
                    }
                    let fmt = if prefs.time_format.is_empty() { "24h" } else { prefs.time_format.as_str() };
                    let now_clock = crate::manga::format_clock(now_ms(), fmt);
                    if now_clock != this.last_clock {
                        this.last_clock = now_clock;
                        cx.notify();
                    }
                });
                if keep_going.is_err() {
                    break;
                }
            }
        })
        .detach();
    }


    pub(super) fn extend_chrome(&mut self, cx: &mut Context<Self>) {
        if self.chrome {
            self.chrome_until = self.chrome_until.max(Instant::now()) + Duration::from_secs(5);
            self.schedule_hide(cx);
        }
    }

    pub(super) fn toggle_chrome(&mut self, cx: &mut Context<Self>) {
        if let Some(menu) = self.menu {
            self.toggle_menu(menu, cx);
        } else if self.chrome {
            self.chrome = false;
            self.chrome_gen += 1;
            cx.notify();
        } else {
            self.show_chrome(Duration::from_secs(5), cx);
        }
    }

    pub(super) fn schedule_hide(&mut self, cx: &mut Context<Self>) {
        self.chrome_gen += 1;
        let (generation, until) = (self.chrome_gen, self.chrome_until);
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(until.saturating_duration_since(Instant::now())).await;
            let _ = this.update(cx, |this, cx| {
                if this.chrome_gen == generation {
                    this.chrome = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }


    pub(super) fn scrubber(&self, cx: &mut Context<Self>) -> AnyElement {
        let seg = self.segment(self.page);
        let n = seg.len.max(1);
        let local_page = self.page.saturating_sub(seg.start);
        let vertical = self.mode == Mode::Vertical && !self.store.read(cx).prefs().reader_force_horizontal_seekbar;
        let is_v_mode = self.mode == Mode::Vertical;
        let (vw, vh) = (f32::from(self.viewport.width), f32::from(self.viewport.height));
        let length = if vertical { vh - f32::from(crate::u(72. + 112.)) } else { (vw * 0.6).min(f32::from(crate::u(640.))) };
        let step = dot_step(length, n);
        let flip = self.rtl && self.mode == Mode::Paged;
        let at_frac = |f: f32| relative(if flip { 1. - f.clamp(0., 1.) } else { f.clamp(0., 1.) });
        let at = |i: usize| at_frac(if n > 1 { i as f32 / (n - 1) as f32 } else { 0. });
        let active_frac = if is_v_mode {
            self.vertical_progress()
        } else if n > 1 {
            local_page as f32 / (n - 1) as f32
        } else {
            0.
        };
        let dot_at = |frac: f32, size: f32, color: u32| {
            let d = div().absolute().size(crate::u(size)).rounded_full().bg(rgb(color));
            let half = crate::u(-size / 2.);
            if vertical { d.top(at_frac(frac)).mt(half).left(relative(0.5)).ml(half) } else { d.left(at_frac(frac)).ml(half).top(relative(0.5)).mt(half) }
        };
        let rail = div().absolute().bg(rgb(theme::line()));
        let rail = if vertical { rail.top_0().bottom_0().left(relative(0.5)).w(px(2.)).ml(px(-1.)) } else { rail.left_0().right_0().top(relative(0.5)).h(px(2.)).mt(px(-1.)) };
        let fill_track = div().absolute().bg(rgb(theme::accent()));
        let fill_track = if vertical {
            fill_track.top_0().h(relative(active_frac)).left(relative(0.5)).w(px(2.)).ml(px(-1.))
        } else if flip {
            fill_track.right_0().w(relative(active_frac)).top(relative(0.5)).h(px(2.)).mt(px(-1.))
        } else {
            fill_track.left_0().w(relative(active_frac)).top(relative(0.5)).h(px(2.)).mt(px(-1.))
        };
        let last_shown = self.last_visible(cx).saturating_sub(seg.start).min(n.saturating_sub(1));
        let dots = (0..n).filter(|i| n > 1 && (i % step == 0 || *i == n - 1)).map(|i| {
            let f = i as f32 / (n - 1) as f32;
            let done = if is_v_mode { f <= active_frac + 0.001 } else { i <= last_shown };
            dot_at(f, 5., if done { theme::muted() } else { theme::line() })
        });
        let label = self.scrubbing.then(|| {
            let text = if is_v_mode {
                let target_local = ((self.scrub_at * n as f32).floor() as usize).min(n - 1);
                format!("{} / {} · {}%", target_local + 1, n, (self.scrub_at * 100.).round() as usize)
            } else if last_shown > local_page {
                format!("{}–{}", local_page + 1, last_shown + 1)
            } else {
                format!("{}", local_page + 1)
            };
            let l = div().absolute().font_family(crate::fonts::mono()).text_size(crate::u(12.)).text_color(rgb(theme::text())).bg(rgb(theme::surface())).px_1().rounded(crate::u(4.)).whitespace_nowrap().child(text);
            if vertical { l.right(crate::u(30.)).top(at_frac(active_frac)).mt(crate::u(-9.)) } else { l.bottom(crate::u(22.)).left(if is_v_mode { at_frac(active_frac) } else { at(local_page) }).ml(crate::u(-12.)) }
        });

        // Listening on the whole window keeps a drag going when the pointer leaves the bar.
        let entity = cx.entity().downgrade();
        let hit = canvas(|_, _, _| (), move |bounds, _, window, _| {
            let e = entity.clone();
            window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture && ev.button == MouseButton::Left && bounds.contains(&ev.position) {
                    crate::note_activity();
                    cx.stop_propagation(); // not a tap on the page underneath
                    let _ = e.update(cx, |r, cx| {
                        r.scrubbing = true;
                        r.scrub_to(ev.position, bounds, window, cx);
                    });
                }
            });
            let e = entity.clone();
            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture {
                    let _ = e.update(cx, |r, cx| {
                        if !r.scrubbing {
                            return;
                        }
                        if ev.pressed_button == Some(MouseButton::Left) {
                            r.scrub_to(ev.position, bounds, window, cx);
                        } else {
                            r.scrubbing = false;
                            r.show_chrome(Duration::from_secs(3), cx);
                        }
                    });
                }
            });
            window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture && ev.button == MouseButton::Left {
                    let _ = entity.update(cx, |r, cx| {
                        if r.scrubbing {
                            r.scrubbing = false;
                            cx.stop_propagation();
                            r.show_chrome(Duration::from_secs(3), cx);
                        }
                    });
                }
            });
        })
        .absolute()
        .size_full();

        let track = div().relative().child(rail).child(fill_track).children(dots).child(dot_at(active_frac, 13., theme::text())).children(label).child(hit);
        let track = if vertical { track.w(crate::u(20.)).h_full() } else { track.h(crate::u(20.)).w(px(length)) };
        let pad = crate::u(10.);
        let hover = cx.listener(|this, hovered: &bool, _, cx| {
            this.chrome_hover = *hovered;
            if *hovered {
                this.extend_chrome(cx);
            } else {
                this.auto_scroll_at = Instant::now();
            }
        });
        let scrubber_bounds = self.scrubber_bounds.clone();
        let bar = div()
            .id("scrubber")
            .relative()
            .child(
                canvas(
                    move |b, _, _| {
                        scrubber_bounds.set(Some(b));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .on_hover(hover)
            .flex()
            .p(pad)
            .rounded(crate::u(20.))
            .bg(theme::with_alpha(theme::surface(), 0xD8))
            .child(track);
        if vertical {
            bar.absolute().right(crate::u(16.)).top(crate::u(72.) - pad).bottom(crate::u(112.) - pad).into_any_element()
        } else {
            div().absolute().bottom(crate::u(84.)).left_0().right_0().flex().justify_center().child(bar).into_any_element()
        }
    }


    pub(super) fn toggle_menu(&mut self, menu: Menu, cx: &mut Context<Self>) {
        self.menu = if self.menu == Some(menu) { None } else { Some(menu) };
        if self.menu != Some(Menu::Layout) {
            self.layout_bounds.set(None);
        }
        match self.menu {
            Some(Menu::Chapters) => {
                if let Some(pos) = self.filtered_chapters().iter().position(|&i| i == self.chapter) {
                    self.chapter_scroll.scroll_to_item(pos, ScrollStrategy::Center);
                }
            }
            Some(_) => {}
            None => self.show_chrome(Duration::from_secs(3), cx),
        }
        cx.notify();
    }

    pub(super) fn layout_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let paged = self.mode == Mode::Paged;
        let prefs = self.store.read(cx).prefs();
        let options = || div().flex().flex_wrap().flex_none().gap(crate::u(2.));
        let reading = options()
            .child(option("ltr", "LTR", paged && !self.rtl).on_click(cx.listener(|this, _, window, cx| this.set_direction(false, window, cx))))
            .child(option("rtl", "RTL", paged && self.rtl).on_click(cx.listener(|this, _, window, cx| this.set_direction(true, window, cx))))
            .child(option("vertical", "Vertical", !paged).on_click(cx.listener(|this, _, window, cx| {
                if this.mode != Mode::Vertical {
                    this.toggle_mode(window, cx)
                }
            })));
        let dbl = self.effective_double_page();
        let auto_layout = self.page_layout == "auto";
        let pages = paged.then(|| {
            options()
                .child(option("single", "One", !auto_layout && !self.double_page).on_click(cx.listener(|this, _, window, cx| this.set_page_layout("single", window, cx))))
                .child(option("double", "Two", !auto_layout && self.double_page).on_click(cx.listener(|this, _, window, cx| this.set_page_layout("double", window, cx))))
                .child(option("auto", "Auto", auto_layout).on_click(cx.listener(|this, _, window, cx| this.set_page_layout("auto", window, cx))))
        });
        let gaps = (!paged || dbl).then(|| {
            options().children(PAGE_GAPS.map(|(gap, label)| option(label, label, self.page_gap == gap).on_click(cx.listener(move |this, _, _, cx| this.set_page_gap(gap, cx)))))
        });
        let shift = (paged && dbl).then(|| {
            let pick = |on: bool| {
                cx.listener(move |this, _: &gpui::ClickEvent, window, cx| {
                    if this.shift_pages != on {
                        this.toggle_shift(window, cx)
                    }
                })
            };
            options()
                .child(option("shift-off", "Off", !self.shift_pages).on_click(pick(false)))
                .child(option("shift-on", "On", self.shift_pages).on_click(pick(true)))
        });
        let scale = paged.then(|| {
            options().children(READER_SCALES.map(|(val, label)| {
                option(SharedString::from(format!("scale-{label}")), label, self.scale_mode == val).on_click(cx.listener(move |this, _, _, cx| this.set_scale_mode(val, cx)))
            }))
        });
        let col_w = (!paged).then(|| {
            options().children(COLUMN_WIDTHS.map(|(val, label)| {
                option(SharedString::from(format!("cw-{label}")), label, self.column_w == val).on_click(cx.listener(move |this, _, window, cx| this.set_column_w(val, window, cx)))
            }))
        });
        let bg_opts = options().children(READER_BGS.map(|(val, label)| {
            option(SharedString::from(format!("rbg-{label}")), label, self.bg_mode == val).on_click(cx.listener(move |this, _, _, cx| this.set_bg_mode(val, cx)))
        }));
        let bright_now = prefs.reader_brightness;
        let brightness = options().children(BRIGHTNESS_LEVELS.map(|(val, label)| {
            option(SharedString::from(format!("rb-{label}")), label, bright_now == val).on_click(cx.listener(move |this, _, _, cx| {
                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_brightness = val));
                cx.notify();
            }))
        }));
        let tint_now = prefs.reader_tint.clone();
        let tints = options().children(READER_TINTS.map(|(val, label)| {
            option(SharedString::from(format!("rt-{label}")), label, tint_now == val).on_click(cx.listener(move |this, _, window, cx| this.set_tint(val, window, cx)))
        }));
        let hud_on = prefs.reader_hud;
        let hud_opts = options()
            .child(option("hud-off", "Off", !hud_on).on_click(cx.listener(|this, _, _, cx| {
                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_hud = false));
                cx.notify();
            })))
            .child(option("hud-on", "On", hud_on).on_click(cx.listener(|this, _, _, cx| {
                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_hud = true));
                cx.notify();
            })));
        let speed_now = prefs.auto_scroll_speed;
        let scroll_speed = (!paged).then(|| {
            options().children(AUTO_SCROLL_SPEEDS.map(|(val, label)| {
                option(SharedString::from(format!("as-{label}")), label, speed_now == val).on_click(cx.listener(move |this, _, _, cx| {
                    this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.auto_scroll_speed = val));
                    cx.notify();
                }))
            }))
        });
        let per_series_opts = options()
            .child(option("ps-off", "Global", !self.per_series).on_click(cx.listener(|this, _, _, cx| {
                if this.per_series {
                    this.toggle_per_series(cx);
                }
            })))
            .child(option("ps-on", "This series", self.per_series).on_click(cx.listener(|this, _, _, cx| {
                if !this.per_series {
                    this.toggle_per_series(cx);
                }
            })));
        let row = |label: &'static str, key: &'static str, options: gpui::Div| {
            let badge = (!key.is_empty()).then(|| {
                div()
                    .px(crate::u(5.))
                    .rounded(crate::u(4.))
                    .border_1()
                    .border_color(rgb(theme::line()))
                    .font_family(crate::fonts::mono())
                    .text_size(crate::u(10.5))
                    .text_color(rgb(theme::muted()))
                    .child(key)
            });
            div()
                .min_h(crate::u(32.))
                .flex()
                .items_center()
                .justify_between()
                .gap(crate::u(14.))
                .child(div().flex().items_center().gap(crate::u(6.)).child(label).children(badge))
                .child(options)
        };
        let tab = self.layout_tab;
        let tabs = div()
            .flex()
            .gap(crate::u(4.))
            .p(crate::u(3.))
            .rounded(crate::u(9.))
            .bg(theme::with_alpha(theme::bg(), 0x80))
            .children(["Layout", "Colour", "Controls"].into_iter().enumerate().map(|(ti, lbl)| {
                let on = tab == ti;
                div()
                    .id(SharedString::from(format!("ltab-{ti}")))
                    .flex_1()
                    .py(crate::u(5.))
                    .rounded(crate::u(7.))
                    .flex()
                    .justify_center()
                    .text_size(crate::u(12.))
                    .font_weight(if on { gpui::FontWeight::SEMIBOLD } else { gpui::FontWeight::MEDIUM })
                    .cursor_pointer()
                    .when(on, |d| d.bg(rgb(theme::surface())).text_color(rgb(theme::text())))
                    .when(!on, |d| d.text_color(rgb(theme::muted())).hover(|s| s.text_color(rgb(theme::text()))))
                    .child(lbl)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.layout_tab = ti;
                        cx.notify();
                    }))
            }));
        let crop_opts = options()
            .child(option("crop-off", "Off", !self.crop_borders).on_click(cx.listener(|this, _, window, cx| this.set_crop_borders(false, window, cx))))
            .child(option("crop-on", "On", self.crop_borders).on_click(cx.listener(|this, _, window, cx| this.set_crop_borders(true, window, cx))));
        let split_opts = (!paged || !dbl).then(|| {
            options()
                .child(option("sw-off", "Off", !self.split_wide).on_click(cx.listener(|this, _, window, cx| this.set_split_wide(false, window, cx))))
                .child(option("sw-on", "On", self.split_wide).on_click(cx.listener(|this, _, window, cx| this.set_split_wide(true, window, cx))))
        });
        let rotate_opts = (!self.split_wide && (!paged || !dbl)).then(|| {
            options()
                .child(option("rw-off", "Off", !self.rotate_wide).on_click(cx.listener(|this, _, window, cx| this.set_rotate_wide(false, window, cx))))
                .child(option("rw-on", "On", self.rotate_wide).on_click(cx.listener(|this, _, window, cx| this.set_rotate_wide(true, window, cx))))
        });
        let pad_opts = (!paged).then(|| {
            options().children([(0u32, "0%"), (5, "5%"), (10, "10%"), (15, "15%"), (20, "20%")].map(|(p, lbl)| {
                option(SharedString::from(format!("sp-{p}")), lbl, self.side_padding == p).on_click(cx.listener(move |this, _, window, cx| this.set_side_padding(p, window, cx)))
            }))
        });
        let warm_opts = (tint_now == "warm").then(|| {
            let eff = if self.warm_strength == 0 { 28 } else { self.warm_strength };
            options().children([(18u32, "Light"), (28, "Soft"), (40, "Med"), (52, "Strong")].map(|(v, lbl)| {
                option(SharedString::from(format!("ws-{v}")), lbl, eff == v).on_click(cx.listener(move |this, _, _, cx| this.set_warm_strength(v, cx)))
            }))
        });
        let zones_now = prefs.reader_tap_zones.clone();
        let v_zones_now = prefs.reader_vertical_tap_zones.clone();
        let tap_invert = prefs.reader_tap_invert;
        let tap_smaller = prefs.reader_tap_smaller;
        let always_trans = prefs.reader_always_transition;
        let force_h_seek = prefs.reader_force_horizontal_seekbar;
        let zone_opts = options().children(TAP_ZONES.map(|(val, lbl)| {
            option(SharedString::from(format!("tz-{lbl}")), lbl, zones_now == val).on_click(cx.listener(move |this, _, _, cx| {
                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_tap_zones = val.to_string()));
                cx.notify();
            }))
        }));
        let v_zone_opts = options().children([("", "Off"), ("standard", "Standard"), ("kindle", "Kindle")].map(|(val, lbl)| {
            option(SharedString::from(format!("vtz-{lbl}")), lbl, v_zones_now == val).on_click(cx.listener(move |this, _, _, cx| {
                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_vertical_tap_zones = val.to_string()));
                cx.notify();
            }))
        }));
        let tap_mod_opts = options()
            .child(option("tz-inv", "Invert", tap_invert).on_click(cx.listener(|this, _, _, cx| {
                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_tap_invert = !p.reader_tap_invert));
                cx.notify();
            })))
            .child(option("tz-sml", "Smaller", tap_smaller).on_click(cx.listener(|this, _, _, cx| {
                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_tap_smaller = !p.reader_tap_smaller));
                cx.notify();
            })));
        let trans_opts = options()
            .child(option("tr-off", "Off", !always_trans).on_click(cx.listener(|this, _, _, cx| {
                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_always_transition = false));
                cx.notify();
            })))
            .child(option("tr-on", "On", always_trans).on_click(cx.listener(|this, _, _, cx| {
                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_always_transition = true));
                cx.notify();
            })));
        let seek_opts = options()
            .child(option("hs-off", "Auto", !force_h_seek).on_click(cx.listener(|this, _, _, cx| {
                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_force_horizontal_seekbar = false));
                cx.notify();
            })))
            .child(option("hs-on", "Horiz", force_h_seek).on_click(cx.listener(|this, _, _, cx| {
                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_force_horizontal_seekbar = true));
                cx.notify();
            })));
        let zone_preview = {
            let active_rects = tap_zone_rects(
                self.mode,
                if paged { &zones_now } else { &v_zones_now },
                tap_invert,
                tap_smaller,
                self.rtl,
            );
            div()
                .relative()
                .w_full()
                .h(crate::u(42.))
                .rounded(crate::u(5.))
                .overflow_hidden()
                .border_1()
                .border_color(rgb(theme::line()))
                .children(active_rects.into_iter().map(|z| {
                    let (lbl, col) = match z.action {
                        TapAction::Prev => ("PREV", 0x3366FFu32),
                        TapAction::Menu => ("MENU", 0xFF8800u32),
                        TapAction::Next => ("NEXT", 0x00AA66u32),
                    };
                    div()
                        .absolute()
                        .left(relative(z.x))
                        .top(relative(z.y))
                        .w(relative(z.w))
                        .h(relative(z.h))
                        .border_1()
                        .border_color(theme::with_alpha(col, 0x88))
                        .bg(theme::with_alpha(col, 0x26))
                        .flex()
                        .items_center()
                        .justify_center()
                        .font_family(crate::fonts::mono())
                        .text_size(crate::u(9.5))
                        .text_color(rgb(theme::text()))
                        .child(lbl)
                }))
        };
        let content: Vec<AnyElement> = match tab {
            1 => vec![
                row("Background", "", bg_opts).into_any_element(),
                row("Brightness", "", brightness).into_any_element(),
                row("Colour filter", "", tints).into_any_element(),
            ]
            .into_iter()
            .chain(warm_opts.map(|o| row("Warm strength", "", o).into_any_element()))
            .collect(),
            2 => {
                let mut rows = vec![
                    row(if paged { "Tap zones" } else { "Vertical taps" }, "", if paged { zone_opts } else { v_zone_opts }).into_any_element(),
                    row("Zone options", "", tap_mod_opts).into_any_element(),
                    zone_preview.into_any_element(),
                    row("Transition card", "", trans_opts).into_any_element(),
                    row("Seekbar", "", seek_opts).into_any_element(),
                    row("Corner HUD", "H", hud_opts).into_any_element(),
                ];
                if let Some(o) = scroll_speed {
                    rows.push(row("Scroll speed", "A", o).into_any_element());
                }
                rows
            }
            _ => {
                let mut rows = vec![row("Save to", "", per_series_opts).into_any_element(), row("Reading", "V", reading).into_any_element()];
                if let Some(o) = pages {
                    rows.push(row("Pages", "D", o).into_any_element());
                    let pm_on = self.panel_mode;
                    let pm_opts = options()
                        .child(option("pm-off", "Off", !pm_on).on_click(cx.listener(|this, _, _, cx| {
                            if this.panel_mode { this.toggle_panel_mode(cx); }
                        })))
                        .child(option("pm-on", "On", pm_on).on_click(cx.listener(|this, _, _, cx| {
                            if !this.panel_mode { this.toggle_panel_mode(cx); }
                        })));
                    rows.push(row("Guided panels", "P", pm_opts).into_any_element());
                }
                if let Some(o) = scale {
                    rows.push(row("Scale", "", o).into_any_element());
                }
                if let Some(o) = col_w {
                    rows.push(row("Width", "", o).into_any_element());
                }
                if let Some(o) = pad_opts {
                    rows.push(row("Side pad", "", o).into_any_element());
                }
                if let Some(o) = gaps {
                    rows.push(row("Gap", "G", o).into_any_element());
                }
                if let Some(o) = shift {
                    rows.push(row("Offset", "O", o).into_any_element());
                }
                if let Some(o) = split_opts {
                    rows.push(row("Split wide", "", o).into_any_element());
                }
                if let Some(o) = rotate_opts {
                    rows.push(row("Rotate wide", "", o).into_any_element());
                }
                rows.push(row("Crop borders", "", crop_opts).into_any_element());
                rows
            }
        };
        let layout_bounds = self.layout_bounds.clone();
        let panel = panel("layout-menu")
            .bg(theme::with_alpha(theme::surface(), 0xEE))
            .w(crate::u(410.))
            .max_w(self.viewport.width - crate::u(32.))
            .max_h(self.viewport.height * 0.65)
            .overflow_y_scroll()
            .px(crate::u(14.))
            .py(crate::u(12.))
            .flex()
            .flex_col()
            .gap(crate::u(8.))
            .text_size(crate::u(13.))
            .child(tabs)
            .child(div().h(px(1.)).bg(rgb(theme::rule())))
            .children(content);
        // Track `layout_bounds` on the outer non-scrolling container so scrolling content never shrinks hit testing.
        div()
            .absolute()
            .right(crate::u(if paged { 28. } else { 72. }))
            .bottom(crate::u(84.))
            .child(
                div()
                    .relative()
                    .child(panel)
                    .child(
                        canvas(
                            move |b, _, _| {
                                layout_bounds.set(Some(b));
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn keys_panel(&self) -> AnyElement {
        let moves: &[(&str, &str)] = match self.mode {
            Mode::Paged => &[
                ("Turn the page", "← →"),
                ("Single page step", "Shift+←/→"),
                ("Double page", "D"),
                ("Shift pair offset", "O"),
            ],
            Mode::Vertical => &[("Scroll", "↑ ↓ / W S"), ("Auto-scroll", "A"), ("Change chapter", "← →")],
        };
        let rest = [
            ("Toggle vertical / paged", "V"),
            ("Cycle page gap", "G"),
            ("First / last page", "Home / End"),
            ("Guided panels", "P"),
            ("OCR / Dictionary", "T"),
            ("Bookmark chapter", "M"),
            ("Corner HUD", "H"),
            ("Zoom", "+ −"),
            ("Reset zoom", "0"),
            ("Full screen", "F / F11"),
            ("Open in browser", "B"),
            ("Close", "esc"),
        ];
        panel("keys-menu")
            .absolute()
            .right(crate::u(28.))
            .bottom(crate::u(84.))
            .w(crate::u(250.))
            .px(crate::u(16.))
            .py(crate::u(14.))
            .flex()
            .flex_col()
            .gap(crate::u(8.))
            .text_size(crate::u(13.))
            .text_color(rgb(theme::body()))
            .children(moves.iter().copied().chain(rest).map(|(label, key)| {
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(label)
                    .child(div().font_family(crate::fonts::mono()).text_size(crate::u(12.)).text_color(rgb(theme::muted())).child(key))
            }))
            .into_any_element()
    }

    pub(super) fn chapter_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let current = self.chapter;
        let filtered = self.filtered_chapters();
        let (read_urls, bookmarks): (HashSet<String>, std::collections::BTreeSet<String>) = self
            .store
            .read(cx)
            .get(&self.source.id, self.manga["url"].as_str().unwrap_or_default())
            .map(|s| {
                let flags = s.read_flags(&self.chapters);
                let read = self
                    .chapters
                    .iter()
                    .zip(flags)
                    .filter(|(_, r)| *r)
                    .filter_map(|(c, _)| c["url"].as_str().map(str::to_string))
                    .collect();
                (read, s.bookmarks.clone())
            })
            .unwrap_or_default();
        let filtered_arc = Arc::new(filtered);
        let len = filtered_arc.len();
        let list = uniform_list(
            "reader-chapters",
            len,
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|pos| {
                        let i = filtered_arc[pos];
                        let ch = &this.chapters[i];
                        let name = ch["name"].as_str().unwrap_or("Chapter").to_string();
                        let ch_url = ch["url"].as_str().unwrap_or_default();
                        let on = i == current;
                        let is_read = read_urls.contains(ch_url);
                        let is_bm = bookmarks.contains(ch_url);
                        let is_dl = this.downloaded.contains(&crate::downloads::chapter_name(ch));
                        let can_dl = this.source.installed && this.source.id != crate::local::SOURCE_ID && !is_dl;
                        div()
                            .id(("reader-ch", i))
                            .w_full()
                            .h(crate::u(36.))
                            .px(crate::u(12.))
                            .flex()
                            .items_center()
                            .gap(crate::u(8.))
                            .rounded(crate::u(6.))
                            .cursor_pointer()
                            .text_size(crate::u(13.))
                            .when(on, |d| d.bg(rgb(theme::hover())).text_color(rgb(theme::text())).font_weight(gpui::FontWeight::SEMIBOLD))
                            .when(!on, |d| d.text_color(rgb(if is_read { theme::faint() } else { theme::body() })).hover(|s| s.bg(rgb(theme::hover())).text_color(rgb(theme::text()))))
                            .when(is_bm, |d| d.child(gpui::svg().path("icons/bookmark.svg").flex_none().size(crate::u(11.)).text_color(rgb(theme::accent()))))
                            .child(div().flex_1().min_w_0().truncate().child(name))
                            .when(is_dl, |d| d.child(gpui::svg().path("icons/downloaded.svg").flex_none().size(crate::u(12.)).text_color(rgb(theme::faint()))))
                            .when(can_dl, |d| {
                                d.child(
                                    div()
                                        .id(("reader-ch-dl", i))
                                        .flex_none()
                                        .size(crate::u(24.))
                                        .rounded_full()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .hover(|s| s.bg(rgb(theme::surface())))
                                        .child(gpui::svg().path("icons/downloaded.svg").size(crate::u(12.)).text_color(rgb(theme::muted())))
                                        .tooltip(|_, cx| cx.new(|_| crate::Tip("Download chapter".into())).into())
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            let chapter = this.chapters[i].clone();
                                            let job = crate::downloads::Job {
                                                source: this.source.for_chapter(&chapter),
                                                title: this.manga["title"].as_str().unwrap_or_default().into(),
                                                manga: this.manga.clone(),
                                                chapter: chapter.clone(),
                                            };
                                            this.downloaded.insert(crate::downloads::chapter_name(&chapter));
                                            crate::downloads::get(cx).update(cx, |d, cx| d.enqueue(vec![job], cx));
                                            cx.notify();
                                        })),
                                )
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.menu = None;
                                let url = this.chapters[i]["url"].as_str().unwrap_or_default();
                                let preserve = this.store.read(cx).prefs().preserve_position_on_read;
                                let page = this
                                    .store
                                    .read(cx)
                                    .get(&this.source.id, this.manga["url"].as_str().unwrap_or_default())
                                    .map_or(0, |s| s.resume_page_with(url, preserve));
                                this.open_chapter(i, page, cx);
                                this.show_chrome(Duration::from_secs(3), cx);
                            }))
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.chapter_scroll)
        .size_full();
        let panel = panel("chapter-menu")
            .w(crate::u(420.))
            .h(crate::u(420.).min(self.viewport.height * 0.65))
            .p(crate::u(8.))
            .flex()
            .flex_col()
            .gap(crate::u(6.))
            .child(self.chapter_search.clone())
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .when(len == 0, |d| d.child(div().p(crate::u(16.)).text_size(crate::u(13.)).text_color(rgb(theme::muted())).child("No chapters match.")))
                    .when(len > 0, |d| d.child(list).child(crate::scrollbar("reader-chapters", self.chapter_scroll.clone()))),
            );
        above_bar(panel)
    }


}

/// One choice in the layout panel.
pub(super) fn option(id: impl Into<gpui::ElementId>, label: &'static str, on: bool) -> gpui::Stateful<gpui::Div> {
    choice(id, on).h(crate::u(30.)).px(crate::u(10.)).child(label)
}

pub(super) fn choice(id: impl Into<gpui::ElementId>, on: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .rounded_full()
        .flex()
        .items_center()
        .text_size(crate::u(12.5))
        .whitespace_nowrap()
        .cursor_pointer()
        .when(on, |d| d.bg(rgb(theme::text())).text_color(rgb(theme::bg())).font_weight(gpui::FontWeight::SEMIBOLD))
        .when(!on, |d| d.text_color(rgb(theme::body())).hover(|s| s.bg(rgb(theme::hover()))))
}

pub(super) fn panel(id: &'static str) -> gpui::Stateful<gpui::Div> {
    div().id(id).occlude().rounded(crate::u(12.)).bg(rgb(theme::surface())).border_1().border_color(rgb(theme::line()))
}

pub(super) fn above_bar(panel: gpui::Stateful<gpui::Div>) -> AnyElement {
    div().absolute().bottom(crate::u(84.)).left_0().right_0().flex().justify_center().child(panel).into_any_element()
}

pub(super) fn spinner(ix: usize, slot: Option<Arc<AtomicU8>>) -> AnyElement {
    spinner_at(ix, ix, slot)
}

/// A ring that spins, then fills as the page arrives, with its local page number below and a unique animation ID.
pub(super) fn spinner_at(anim_id: usize, display_ix: usize, slot: Option<Arc<AtomicU8>>) -> AnyElement {
    let ring = div()
        .flex_none()
        .size(crate::u(40.))
        .with_animation(("page-spinner", anim_id), Animation::new(Duration::from_millis(900)).repeat(), move |d, t| {
            let pct = slot.as_ref().map_or(NO_PROGRESS, |s| s.load(Ordering::Relaxed));
            d.child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        let width = f32::from(crate::u(3.));
                        let r = f32::from(bounds.size.width) / 2. - width / 2.;
                        let top = -std::f32::consts::FRAC_PI_2;
                        arc(window, bounds.center(), r, width, top, std::f32::consts::TAU, theme::line());
                        let (from, sweep) = match pct {
                            NO_PROGRESS => (top + std::f32::consts::TAU * t, std::f32::consts::FRAC_PI_2),
                            p => (top, std::f32::consts::TAU * f32::from(p.max(3)) / 100.),
                        };
                        arc(window, bounds.center(), r, width, from, sweep, theme::muted());
                    },
                )
                .size_full(),
            )
        });
    div().flex().flex_col().items_center().gap(crate::u(12.)).child(ring).child(format!("Page {}", display_ix + 1)).into_any_element()
}

/// Strokes `sweep` radians of a circle from angle `from`, clockwise.
pub(super) fn arc(window: &mut Window, center: Point<Pixels>, r: f32, width: f32, from: f32, sweep: f32, color: u32) {
    let at = |a: f32| point(center.x + px(r * a.cos()), center.y + px(r * a.sin()));
    let mut path = PathBuilder::stroke(px(width)).with_style(PathStyle::Stroke(StrokeOptions { line_width: width, line_cap: LineCap::Round, ..Default::default() }));
    path.move_to(at(from));
    // One arc command can't draw a full circle, so go in quarters.
    let steps = (sweep / std::f32::consts::FRAC_PI_2).ceil().max(1.) as usize;
    for k in 1..=steps {
        path.arc_to(point(px(r), px(r)), px(0.), false, true, at(from + sweep * k as f32 / steps as f32));
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, rgb(color));
    }
}

