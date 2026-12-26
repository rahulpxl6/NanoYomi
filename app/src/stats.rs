//! Reading statistics and activity insights computed from the local library and reading sessions.

use crate::store::{SessionStat, Store, now_ms};
use crate::{fonts, scrollbar::scrollbar, theme, u, ui};
use gpui::{AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement, Render, ScrollHandle, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px, rgb};
use std::collections::{BTreeMap, HashMap};

pub struct StatsView {
    store: Entity<Store>,
    scroll: ScrollHandle,
    snapshot: Option<(Summary, bool, i64)>,
    loading: Option<gpui::Task<()>>,
    downloaded_info: Option<(usize, u64)>,
    dl_loading: bool,
    recap_copied: Option<std::time::Instant>,
}

impl StatsView {
    pub fn new(store: Entity<Store>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |this, _, cx| {
            this.snapshot = None;
            this.loading = None;
            this.downloaded_info = None;
            cx.notify();
        }).detach();
        StatsView {
            store,
            snapshot: None,
            loading: None,
            downloaded_info: None,
            dl_loading: false,
            recap_copied: None,
            scroll: ScrollHandle::default(),
        }
    }
}

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct Summary {
    pub series_count: usize,
    pub completed_series: usize,
    pub unstarted_series: usize,
    pub tracked_series: usize,
    pub total_chapters: usize,
    pub mean_tenths: Option<u32>,
    pub total_chapters_read: usize,
    pub total_pages_read: u64,
    pub total_seconds: u64,
    pub current_streak: usize,
    pub longest_streak: usize,
    pub status_counts: Vec<(&'static str, usize)>,
    pub category_counts: Vec<(String, usize)>,
    pub top_genres: Vec<(String, usize)>,
    pub top_sources: Vec<(String, usize)>,
    pub daily_activity: BTreeMap<String, u64>,
    pub year_pages: u64,
    pub year_chapters: u64,
    pub year_seconds: u64,
    pub year_days: usize,
    pub year_label: String,
}

fn fmt_num(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

fn weekday_mon0(ymd: &str) -> Option<i64> {
    // parse_day_number(1970-01-01) == 0 (Thursday = 3 when Monday = 0).
    Some((parse_day_number(ymd)? + 3).rem_euclid(7))
}

fn month_abbr(ymd: &str) -> &'static str {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let m = ymd.get(5..7).and_then(|s| s.parse::<usize>().ok()).unwrap_or(1);
    MONTHS[m.saturating_sub(1).min(11)]
}

fn format_duration(seconds: u64) -> String {
    if seconds == 0 {
        return "0m".into();
    }
    let hours = seconds / 3600;
    let mins = (seconds % 3600) / 60;
    if hours > 0 {
        format!("{hours}h {mins}m")
    } else if mins > 0 {
        format!("{mins}m")
    } else {
        format!("{seconds}s")
    }
}

/// Computes current and longest daily reading streaks from YYYY-MM-DD day keys.
pub fn compute_streaks(days: &[String], today: &str) -> (usize, usize) {
    let mut unique: Vec<i64> = days.iter().filter_map(|d| parse_day_number(d)).collect();
    unique.sort_unstable();
    unique.dedup();
    if unique.is_empty() {
        return (0, 0);
    }
    let mut longest = 1usize;
    let mut run = 1usize;
    for pair in unique.windows(2) {
        if pair[1] == pair[0] + 1 {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 1;
        }
    }
    let Some(today_num) = parse_day_number(today) else { return (0, longest) };
    let last = *unique.last().unwrap();
    let current = if last == today_num || last == today_num - 1 {
        let mut c = 1usize;
        for pair in unique.windows(2).rev() {
            if pair[1] == pair[0] + 1 {
                c += 1;
            } else {
                break;
            }
        }
        c
    } else {
        0
    };
    (current, longest)
}

/// Converts YYYY-MM-DD to a civil day index (Howard Hinnant algorithm).
pub fn parse_day_number(ymd: &str) -> Option<i64> {
    let mut it = ymd.split('-');
    let y: i64 = it.next()?.parse().ok()?;
    let m: i64 = it.next()?.parse().ok()?;
    let d: i64 = it.next()?.parse().ok()?;
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy as u64;
    Some(era * 146097 + doe as i64 - 719468)
}

fn day_from_offset(now: i64, days_ago: i64) -> String {
    crate::manga::ymd(now - days_ago * 86_400_000)
}

// Give each rated series one vote, even when linked to multiple trackers.
fn rating(tracks: &[crate::store::Track]) -> Option<f32> {
    let mut total = 0.;
    let mut count = 0;
    for track in tracks {
        let max = match track.tracker {
            1 | 7 => 10.,
            2 | 11 => 100.,
            3 => 20.,
            _ => continue,
        };
        if track.score > 0. && track.score <= max {
            total += track.score * 10. / max;
            count += 1;
        }
    }
    (count > 0).then(|| total / count as f32)
}

pub fn summarize(store: &Store, sessions: &[SessionStat], today_ms: i64) -> Summary {
    let lib: Vec<_> = store
        .library()
        .into_iter()
        .filter(|s| store.is_visible(crate::store::Area::Library, s, false))
        .collect();
    let hidden_cats = &store.prefs().hidden_categories;
    let cats: Vec<_> = store
        .categories()
        .into_iter()
        .filter(|c| !store.hides_category(c.id) && !hidden_cats.contains(&c.id))
        .collect();
    let mut cat_map: HashMap<i64, usize> = HashMap::new();
    let mut total_chapters = 0;
    let mut scores = 0.;
    let mut rated = 0;
    let mut total_chapters_read = 0usize;
    let mut completed_series = 0usize;
    let mut unstarted_series = 0usize;
    let mut tracked_series = 0usize;
    let mut status_map: [usize; 5] = [0; 5]; // Ongoing, Completed, Hiatus, Cancelled, Other
    let mut genres: HashMap<String, usize> = HashMap::new();
    let mut sources: HashMap<String, usize> = HashMap::new();

    for s in &lib {
        let read_n = s.marks.values().filter(|&&r| r).count();
        total_chapters_read += read_n;
        let total_ch = s.chapters.len();
        total_chapters += total_ch;
        if let Some(score) = rating(&s.tracks) {
            scores += score;
            rated += 1;
        }
        if total_ch > 0 && read_n >= total_ch {
            completed_series += 1;
        }
        if read_n == 0 && s.progress.is_none() {
            unstarted_series += 1;
        }
        if !s.tracks.is_empty() {
            tracked_series += 1;
        }
        for &cid in &s.categories {
            *cat_map.entry(cid).or_insert(0) += 1;
        }
        match s.manga["status"].as_i64().unwrap_or(0) {
            1 => status_map[0] += 1,
            2 => status_map[1] += 1,
            6 => status_map[2] += 1,
            5 => status_map[3] += 1,
            _ => status_map[4] += 1,
        }
        let ov_genre = store.override_for(&s.source, s.url()).map(|o| o.genre.as_str()).filter(|g| !g.is_empty());
        let genre_list: Vec<String> = if let Some(raw) = ov_genre {
            raw.split(',').map(str::trim).filter(|g| !g.is_empty()).map(str::to_string).collect()
        } else {
            match &s.manga["genre"] {
                serde_json::Value::Array(arr) => arr.iter().filter_map(|v| v.as_str()).map(str::trim).filter(|g| !g.is_empty()).map(str::to_string).collect(),
                serde_json::Value::String(raw) => raw.split(',').map(str::trim).filter(|g| !g.is_empty()).map(str::to_string).collect(),
                _ => vec![],
            }
        };
        for g in genre_list {
            *genres.entry(g).or_insert(0) += 1;
        }
        *sources.entry(s.source_name.clone()).or_insert(0) += 1;
    }

    let mut category_counts: Vec<(String, usize)> = cats
        .into_iter()
        .filter_map(|c| {
            let n = cat_map.get(&c.id).copied().unwrap_or(0);
            (n > 0).then_some((c.name, n))
        })
        .collect();
    category_counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    category_counts.truncate(8);

    let year_label = crate::manga::ymd(today_ms).get(0..4).unwrap_or("2026").to_string();
    let year_prefix = format!("{year_label}-");
    let mut total_pages_read = 0u64;
    let mut total_seconds = 0u64;
    let mut year_pages = 0u64;
    let mut year_chapters = 0u64;
    let mut year_seconds = 0u64;
    let mut year_days_set = std::collections::HashSet::new();
    let mut daily_activity: BTreeMap<String, u64> = BTreeMap::new();
    for st in sessions {
        total_pages_read += st.pages;
        total_seconds += st.seconds;
        if st.day.starts_with(&year_prefix) {
            year_pages += st.pages;
            year_chapters += st.chapters;
            year_seconds += st.seconds;
            year_days_set.insert(st.day.clone());
        }
        *daily_activity.entry(st.day.clone()).or_insert(0) += st.pages.max(st.chapters * 10).max(1);
    }
    let year_days = year_days_set.len();

    let days: Vec<String> = daily_activity.keys().cloned().collect();
    let today = crate::manga::ymd(today_ms);
    let (current_streak, longest_streak) = compute_streaks(&days, &today);

    let mut top_genres: Vec<(String, usize)> = genres.into_iter().collect();
    top_genres.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    top_genres.truncate(8);

    let mut top_sources: Vec<(String, usize)> = sources.into_iter().collect();
    top_sources.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    top_sources.truncate(8);

    Summary {
        series_count: lib.len(),
        completed_series,
        unstarted_series,
        tracked_series,
        total_chapters,
        mean_tenths: (rated > 0).then(|| (scores * 10. / rated as f32).round() as u32),
        total_chapters_read,
        total_pages_read,
        total_seconds,
        current_streak,
        longest_streak,
        status_counts: vec![
            ("Ongoing", status_map[0]),
            ("Completed", status_map[1]),
            ("Hiatus", status_map[2]),
            ("Cancelled", status_map[3]),
            ("Unknown", status_map[4]),
        ],
        category_counts,
        top_genres,
        top_sources,
        daily_activity,
        year_pages,
        year_chapters,
        year_seconds,
        year_days,
        year_label,
    }
}

fn kpi(label: &'static str, value: String, sub: String) -> gpui::Div {
    div()
        .flex_1()
        .min_w(u(150.))
        .p(u(16.))
        .rounded(u(ui::ROW_RADIUS))
        .bg(rgb(theme::surface()))
        .border_1()
        .border_color(rgb(theme::border()))
        .flex()
        .flex_col()
        .gap(u(6.))
        .child(div().font_family(fonts::mono()).text_size(u(10.5)).text_color(rgb(theme::faint())).child(label))
        .child(div().font_family(fonts::display()).text_size(u(28.)).font_weight(FontWeight::SEMIBOLD).line_height(u(32.)).text_color(rgb(theme::text())).child(value))
        .child(div().truncate().text_size(u(12.)).text_color(rgb(theme::muted())).child(sub))
}

fn bar_section(title: &'static str, items: Vec<(String, usize)>, color: u32) -> gpui::Div {
    let max_v = items.iter().map(|(_, v)| *v).max().unwrap_or(1).max(1);
    let mut box_ = div()
        .flex_1()
        .min_w(u(260.))
        .p(u(18.))
        .rounded(u(ui::ROW_RADIUS))
        .bg(rgb(theme::surface()))
        .border_1()
        .border_color(rgb(theme::border()))
        .flex()
        .flex_col()
        .gap(u(12.))
        .child(ui::section_label(title, None));
    if items.iter().all(|(_, v)| *v == 0) {
        return box_.child(div().text_size(u(13.)).text_color(rgb(theme::muted())).child("No data yet."));
    }
    for (name, count) in items.into_iter().filter(|(_, v)| *v > 0) {
        let pct = (count as f32 / max_v as f32).clamp(0.03, 1.0);
        box_ = box_.child(
            div()
                .flex()
                .flex_col()
                .gap(u(4.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_size(u(13.))
                        .child(div().min_w_0().truncate().text_color(rgb(theme::body())).child(name))
                        .child(div().font_family(fonts::mono()).text_size(u(11.5)).text_color(rgb(theme::muted())).child(count.to_string())),
                )
                .child(
                    div()
                        .w_full()
                        .h(u(6.))
                        .rounded(u(3.))
                        .bg(rgb(theme::hover()))
                        .overflow_hidden()
                        .child(div().h_full().w(gpui::relative(pct)).rounded(u(3.)).bg(rgb(color))),
                ),
        );
    }
    box_
}

impl Render for StatsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = now_ms();
        let day = crate::manga::local_day(now);
        if self.snapshot.as_ref().is_none_or(|(_, _, d)| *d != day) {
            if self.loading.is_none() {
                let sessions = self.store.read(cx).session_stats(cx);
                self.loading = Some(cx.spawn(async move |this, cx| {
                    let sessions = sessions.await;
                    let _ = this.update(cx, |this, cx| {
                        let summary = summarize(this.store.read(cx), &sessions, now);
                        this.snapshot = Some((summary, !sessions.is_empty(), day));
                        this.loading = None;
                        cx.notify();
                    });
                }));
            }
            return div().p(u(32.)).child("Loading statistics…");
        }
        let (summary, has_sessions, _) = self.snapshot.clone().unwrap();
        if self.downloaded_info.is_none() && !self.dl_loading {
            self.dl_loading = true;
            let (hidden_pairs, hidden_src_prefixes): (std::collections::HashSet<(String, String)>, Vec<String>) = {
                let store = self.store.read(cx);
                let mut pairs = std::collections::HashSet::new();
                let mut src_prefixes = std::collections::HashSet::new();
                for s in store.all_series() {
                    if store.hides(crate::store::Area::Downloaded, &s.source) {
                        src_prefixes.insert(format!("{} (", crate::downloads::valid_name(&s.source_name, 240)));
                    }
                    if !store.is_visible(crate::store::Area::Downloaded, s, false) {
                        pairs.insert((
                            crate::downloads::valid_name(&s.source_name, 240),
                            crate::downloads::valid_name(s.title(), 240),
                        ));
                    }
                }
                (pairs, src_prefixes.into_iter().collect())
            };
            cx.spawn(async move |this, cx| {
                let info = cx
                    .background_executor()
                    .spawn(async move {
                        let mut chs = 0usize;
                        let mut bytes = 0u64;
                        for f in crate::downloads::scan() {
                            if hidden_src_prefixes.iter().any(|p| f.source_dir.starts_with(p)) {
                                continue;
                            }
                            let src_label = f.source_dir.rsplit_once(" (").map_or(f.source_dir.as_str(), |(n, _)| n);
                            let key = (
                                crate::downloads::valid_name(src_label, 240),
                                crate::downloads::valid_name(&f.title, 240),
                            );
                            if hidden_pairs.contains(&key) {
                                continue;
                            }
                            chs += f.names.len();
                            bytes = bytes.saturating_add(crate::downloads::dir_size(&f.dir));
                        }
                        (chs, bytes)
                    })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.dl_loading = false;
                    this.downloaded_info = Some(info);
                    cx.notify();
                });
            })
            .detach();
        }
        if self.recap_copied.is_some_and(|t| t.elapsed() >= std::time::Duration::from_secs(2)) {
            self.recap_copied = None;
        }
        let (dl_val, dl_sub) = match self.downloaded_info {
            Some((chs, bytes)) => (
                format!("{} ch", fmt_num(chs as u64)),
                crate::downloads::format_bytes(bytes),
            ),
            None => ("…".into(), "scanning disk".into()),
        };
        let top_genre = summary.top_genres.first().map(|(g, _)| g.clone()).unwrap_or_else(|| "—".into());
        let top_source = summary.top_sources.first().map(|(s, _)| s.clone()).unwrap_or_else(|| "—".into());
        let recap_text = format!(
            "KuroYomi {} Year in Review\n• Library: {} series ({} completed)\n• Chapters read: {} ({} in {})\n• Pages read: {} ({} in {})\n• Time read: {} ({} active days in {})\n• Longest streak: {}d\n• Top genre: {}\n• Top source: {}",
            summary.year_label,
            fmt_num(summary.series_count as u64),
            fmt_num(summary.completed_series as u64),
            fmt_num(summary.total_chapters_read as u64),
            fmt_num(summary.year_chapters),
            summary.year_label,
            fmt_num(summary.total_pages_read),
            fmt_num(summary.year_pages),
            summary.year_label,
            format_duration(summary.year_seconds.max(summary.total_seconds)),
            summary.year_days,
            summary.year_label,
            summary.longest_streak,
            top_genre,
            top_source,
        );
        let copied = self.recap_copied.is_some();

        let weeks = 32usize;
        let max_day = summary.daily_activity.values().copied().max().unwrap_or(1).max(1);
        let today_ymd = crate::manga::ymd(now);
        let today_dow = weekday_mon0(&today_ymd).unwrap_or(0); // 0=Mon .. 6=Sun
        // Anchor column grid so row 0 is Monday and the final week ends with today.
        let mut month_row = div().flex().gap(u(4.)).pl(u(34.));
        let mut heatmap_cols = div().flex().gap(u(4.));
        let mut last_month = "";
        for w in (0..weeks).rev() {
            let mon_offset = (w as i64) * 7 + today_dow;
            let mon_key = day_from_offset(now, mon_offset);
            let m = month_abbr(&mon_key);
            let m_label = if m != last_month {
                last_month = m;
                m
            } else {
                ""
            };
            month_row = month_row.child(
                div()
                    .w(u(16.))
                    .h(u(12.))
                    .font_family(fonts::mono())
                    .text_size(u(9.5))
                    .whitespace_nowrap()
                    .text_color(rgb(theme::faint()))
                    .child(m_label),
            );
            let mut col = div().flex().flex_col().gap(u(4.));
            for dow in 0..7i64 {
                let days_ago = mon_offset - dow;
                if days_ago < 0 {
                    col = col.child(div().size(u(16.)).rounded(u(3.)));
                    continue;
                }
                let key = day_from_offset(now, days_ago);
                let val = summary.daily_activity.get(&key).copied().unwrap_or(0);
                let bg = if val == 0 {
                    rgb(theme::hover())
                } else {
                    let t = (val as f32 / max_day as f32).clamp(0.18, 1.0);
                    gpui::rgba((theme::accent() << 8) | ((55. + 200. * t) as u32))
                };
                let tip = if val == 0 {
                    format!("{key} · no activity")
                } else {
                    format!("{key} · {} activity", fmt_num(val))
                };
                col = col.child(
                    div()
                        .id(("hm", w * 7 + dow as usize))
                        .size(u(16.))
                        .rounded(u(3.))
                        .bg(bg)
                        .tooltip(move |_, cx| cx.new(|_| crate::Tip(tip.clone().into())).into()),
                );
            }
            heatmap_cols = heatmap_cols.child(col);
        }
        let weekday_axis = div()
            .w(u(30.))
            .flex_none()
            .flex()
            .flex_col()
            .gap(u(4.))
            .font_family(fonts::mono())
            .text_size(u(9.5))
            .text_color(rgb(theme::faint()))
            .children(["Mon", "", "Wed", "", "Fri", "", ""].into_iter().map(|lbl| {
                div().h(u(16.)).flex().items_center().child(lbl)
            }));
        let heatmap = div()
            .id("stats-heatmap")
            .flex()
            .flex_col()
            .gap(u(4.))
            .overflow_x_scroll()
            .child(month_row)
            .child(div().flex().gap(u(4.)).child(weekday_axis).child(heatmap_cols));

        let completion_pct = if summary.series_count > 0 {
            ((summary.completed_series as f32 / summary.series_count as f32) * 100.).round() as usize
        } else {
            0
        };

        let content = div()
            .id("stats-scroll")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(
                div()
                    .w_full()
                    .max_w(u(1360.))
                    .px(u(ui::PAGE_PAD))
                    .py(u(ui::TOP_PAD))
                    .flex()
                    .flex_col()
                    .gap(u(20.))
                    .child(ui::page_header("Statistics", "local reading insights"))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(u(12.))
                            .child(
                                div()
                                    .flex()
                                    .gap(u(12.))
                                    .child(kpi(
                                        "SERIES",
                                        fmt_num(summary.series_count as u64),
                                        if summary.tracked_series > 0 {
                                            format!("{} unstarted · {} tracked", fmt_num(summary.unstarted_series as u64), fmt_num(summary.tracked_series as u64))
                                        } else {
                                            format!("{} unstarted", fmt_num(summary.unstarted_series as u64))
                                        },
                                    ))
                                    .child(kpi("TOTAL CHAPTERS", fmt_num(summary.total_chapters as u64), "across the library".into()))
                                    .child(kpi("STARTED", fmt_num((summary.series_count - summary.unstarted_series) as u64), "series with progress".into()))
                                    .child(kpi("MEAN SCORE", summary.mean_tenths.map_or_else(|| "—".into(), |n| format!("{:.1} / 10", n as f32 / 10.)), "rated series".into())),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap(u(12.))
                                    .child(kpi("CHAPTERS READ", fmt_num(summary.total_chapters_read as u64), "marked complete".into()))
                                    .child(kpi("COMPLETION", format!("{completion_pct}%"), format!("{} finished series", fmt_num(summary.completed_series as u64))))
                                    .child(kpi("PAGES READ", fmt_num(summary.total_pages_read), if has_sessions { "tracked in sessions".into() } else { "starts tracking on read".into() }))
                                    .child(kpi("READING TIME", format_duration(summary.total_seconds), "active reader time".into()))
                                    .child(kpi("DOWNLOADED", dl_val, dl_sub)),
                            ),
                    )
                    .child(
                        div()
                            .p(u(18.))
                            .rounded(u(ui::ROW_RADIUS))
                            .bg(rgb(theme::surface()))
                            .border_1()
                            .border_color(rgb(theme::accent()))
                            .flex()
                            .flex_col()
                            .gap(u(12.))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .justify_between()
                                    .gap(u(10.))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap(u(2.))
                                            .child(ui::section_label(format!("{} YEAR IN REVIEW", summary.year_label), None))
                                            .child(div().text_size(u(13.)).text_color(rgb(theme::muted())).child("A shareable recap of your reading year.")),
                                    )
                                    .child(
                                        ui::action_button(
                                            "stats-copy-recap",
                                            if copied { "Copied ✓" } else { "Copy recap" },
                                            if copied { ui::ButtonTone::Primary } else { ui::ButtonTone::Secondary },
                                        )
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.write_clipboard(gpui::ClipboardKind::Standard, gpui::ClipboardItem::new_string(recap_text.clone()));
                                            this.recap_copied = Some(std::time::Instant::now());
                                            cx.spawn(async move |this, cx| {
                                                cx.background_executor().timer(std::time::Duration::from_secs(2)).await;
                                                let _ = this.update(cx, |this, cx| {
                                                    if this.recap_copied.is_some_and(|t| t.elapsed() >= std::time::Duration::from_secs(2)) {
                                                        this.recap_copied = None;
                                                        cx.notify();
                                                    }
                                                });
                                            })
                                            .detach();
                                            cx.notify();
                                        })),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(u(18.))
                                    .child(div().flex().flex_col().gap(u(2.)).child(div().font_family(fonts::display()).text_size(u(24.)).font_weight(FontWeight::BOLD).child(fmt_num(summary.year_chapters))).child(div().text_size(u(11.5)).text_color(rgb(theme::muted())).child(format!("chapters in {}", summary.year_label))))
                                    .child(div().flex().flex_col().gap(u(2.)).child(div().font_family(fonts::display()).text_size(u(24.)).font_weight(FontWeight::BOLD).child(fmt_num(summary.year_pages))).child(div().text_size(u(11.5)).text_color(rgb(theme::muted())).child("pages logged")))
                                    .child(div().flex().flex_col().gap(u(2.)).child(div().font_family(fonts::display()).text_size(u(24.)).font_weight(FontWeight::BOLD).child(format_duration(summary.year_seconds))).child(div().text_size(u(11.5)).text_color(rgb(theme::muted())).child(format!("{} active days", summary.year_days))))
                                    .child(div().flex().flex_col().gap(u(2.)).child(div().font_family(fonts::display()).text_size(u(24.)).font_weight(FontWeight::BOLD).child(format!("{}d", summary.longest_streak))).child(div().text_size(u(11.5)).text_color(rgb(theme::muted())).child("longest streak")))
                                    .child(div().flex().flex_col().gap(u(2.)).child(div().font_family(fonts::display()).text_size(u(24.)).font_weight(FontWeight::BOLD).child(top_genre)).child(div().text_size(u(11.5)).text_color(rgb(theme::muted())).child("top genre")))
                                    .child(div().flex().flex_col().gap(u(2.)).child(div().font_family(fonts::display()).text_size(u(24.)).font_weight(FontWeight::BOLD).child(top_source)).child(div().text_size(u(11.5)).text_color(rgb(theme::muted())).child("top source"))),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_stretch()
                            .gap(u(12.))
                            .child(
                                div()
                                    .w(u(196.))
                                    .flex_none()
                                    .p(u(18.))
                                    .rounded(u(ui::ROW_RADIUS))
                                    .bg(rgb(theme::surface()))
                                    .border_1()
                                    .border_color(rgb(theme::border()))
                                    .flex()
                                    .flex_col()
                                    .justify_between()
                                    .gap(u(10.))
                                    .child(ui::section_label("CURRENT STREAK", None))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap(u(4.))
                                            .child(div().font_family(fonts::display()).text_size(u(46.)).font_weight(FontWeight::EXTRA_BOLD).line_height(u(46.)).text_color(rgb(theme::accent_text())).child(format!("{}d", summary.current_streak)))
                                            .child(div().text_size(u(12.5)).text_color(rgb(theme::muted())).child(format!("longest streak · {}d", summary.longest_streak))),
                                    )
                                    .child(div().text_size(u(11.5)).font_family(fonts::mono()).text_color(rgb(theme::faint())).child("active days in a row")),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(u(540.))
                                    .p(u(18.))
                                    .rounded(u(ui::ROW_RADIUS))
                                    .bg(rgb(theme::surface()))
                                    .border_1()
                                    .border_color(rgb(theme::border()))
                                    .flex()
                                    .flex_col()
                                    .gap(u(12.))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .child(ui::section_label("ACTIVITY · LAST 32 WEEKS", None))
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(u(12.))
                                                    .child(div().text_size(u(11.5)).text_color(rgb(theme::muted())).child(if has_sessions { "Daily pages read" } else { "Read a chapter to fill the heatmap" }))
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .gap(u(4.))
                                                            .font_family(fonts::mono())
                                                            .text_size(u(10.))
                                                            .text_color(rgb(theme::faint()))
                                                            .child("Less")
                                                            .children([0.0f32, 0.25, 0.5, 0.75, 1.0].into_iter().map(|t| {
                                                                let c = if t == 0.0 {
                                                                    rgb(theme::hover())
                                                                } else {
                                                                    gpui::rgba((theme::accent() << 8) | ((55. + 200. * t) as u32))
                                                                };
                                                                div().size(u(10.)).rounded(u(2.)).bg(c)
                                                            }))
                                                            .child("More"),
                                                    ),
                                            ),
                                    )
                                    .child(heatmap),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(u(14.))
                            .child(bar_section(
                                "STATUS BREAKDOWN",
                                summary.status_counts.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
                                theme::accent(),
                            ))
                            .child(bar_section("CATEGORIES", summary.category_counts, theme::mix(theme::accent(), 0xA78BFA, 0.55)))
                            .child(bar_section("TOP SOURCES", summary.top_sources, theme::mix(theme::accent(), 0x4C9BFF, 0.55)))
                            .child(bar_section("TOP GENRES", summary.top_genres, theme::mix(theme::accent(), 0x34D399, 0.6))),
                    )
                    .when(cfg!(debug_assertions), |d| d.pb(px(16.))),
            );

        div().relative().size_full().child(content).child(scrollbar("stats-scroll", self.scroll.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_daily_streaks_accurately() {
        let days = vec![
            "2026-12-10".into(),
            "2026-12-11".into(),
            "2026-12-12".into(),
            "2026-12-13".into(),
            "2026-12-21".into(),
            "2026-12-22".into(),
        ];
        assert_eq!(compute_streaks(&days, "2026-12-22"), (2, 4));
        assert_eq!(compute_streaks(&days, "2026-12-23"), (2, 4));
        assert_eq!(compute_streaks(&days, "2026-12-25"), (0, 4));
    }

    #[test]
    fn formats_reading_duration() {
        assert_eq!(format_duration(0), "0m");
        assert_eq!(format_duration(45), "45s");
        assert_eq!(format_duration(125), "2m");
        assert_eq!(format_duration(3720), "1h 2m");
    }

    #[test]
    fn formats_numbers_with_commas() {
        assert_eq!(fmt_num(0), "0");
        assert_eq!(fmt_num(999), "999");
        assert_eq!(fmt_num(1000), "1,000");
        assert_eq!(fmt_num(15883), "15,883");
        assert_eq!(fmt_num(1_234_567), "1,234,567");
    }

    #[test]
    fn computes_monday_based_weekday() {
        // 1970-01-01 was Thursday (3); 2026-12-21 is Monday (0).
        assert_eq!(weekday_mon0("1970-01-01"), Some(3));
        assert_eq!(weekday_mon0("2026-12-21"), Some(0));
        assert_eq!(weekday_mon0("2026-12-23"), Some(2));
    }
}

#[test]
fn normalizes_tracker_scores_and_skips_unrated() {
    let track = |tracker, score| crate::store::Track { tracker, score, ..Default::default() };
    assert_eq!(rating(&[track(1, 0.)]), None);
    assert_eq!(rating(&[track(1, 8.), track(2, 70.), track(3, 18.), track(7, 0.)]), Some(8.));
}

#[test]
fn summarize_excludes_hidden_and_nsfw_series_and_categories() {
    let dir = std::env::temp_dir().join(format!("kuro-stats-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut store = Store::load(dir.join("library.json"));
    let cat = |id: i64, name: &str| crate::store::Category {
        id,
        name: name.into(),
        order: id,
        flags: 0,
        uid: id,
        version: 1,
        modified: 1,
    };
    let mk = |src: &str, url: &str, genre: &str, cats: Vec<i64>| {
        let mut s = crate::store::Series::new(
            src.into(),
            src.into(),
            serde_json::json!({ "url": url, "title": url, "genre": genre, "status": 1 }),
        );
        s.in_library = true;
        s.categories = cats;
        s.chapters = std::sync::Arc::new(vec![serde_json::json!({ "url": "/c1", "name": "Ch. 1" })]);
        s
    };
    store.test_setup(
        vec![cat(1, "Action"), cat(10, "Secret"), cat(20, "Mature")],
        vec![
            mk("safe-a", "/ok", "Fantasy", vec![1]),
            mk("safe-b", "/dual", "Fantasy", vec![1, 10]),
            mk("secret-src", "/hid", "SecretGenre", vec![10]),
            mk("safe-c", "/ncat", "NsfwGenre", vec![20]),
            mk("nsfw-src", "/nsrc", "NsfwSrcGenre", vec![1]),
        ],
        |p| {
            p.hidden_categories = vec![10];
            p.nsfw_categories = vec![20];
            p.nsfw_sources = vec!["nsfw-src".into()];
            p.nsfw.library = true;
        },
    );
    let sum = summarize(&store, &[], 0);
    assert_eq!(sum.series_count, 2);
    assert_eq!(sum.total_chapters, 2);
    assert_eq!(sum.category_counts, vec![("Action".to_string(), 2)]);
    assert_eq!(sum.top_genres, vec![("Fantasy".to_string(), 2)]);
    assert!(!sum.top_sources.iter().any(|(s, _)| s == "secret-src" || s == "nsfw-src"));
    let _ = std::fs::remove_dir_all(&dir);
}
