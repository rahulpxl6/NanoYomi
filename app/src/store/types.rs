//! Core library data types, chapter visibility/stats logic, and time formatting.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

mod arc_vec {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::sync::Arc;

    pub fn serialize<S: Serializer, T: Serialize>(v: &Arc<Vec<T>>, s: S) -> Result<S::Ok, S::Error> {
        v.as_slice().serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Arc<Vec<T>>, D::Error> {
        Vec::<T>::deserialize(d).map(Arc::new)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stats {
    pub unread: usize,
    /// Every chapter not read yet, new or not.
    pub not_read: usize,
    pub caught_up: bool,
    pub read_fraction: Option<f32>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Series {
    pub source: String,
    pub source_name: String,
    pub manga: Value,
    pub in_library: bool,
    pub added_at: i64,
    #[serde(with = "arc_vec")]
    pub chapters: Arc<Vec<Value>>,
    pub progress: Option<Progress>,
    /// Hidden scanlators (or languages, on multi-language sources).
    #[serde(default)]
    pub hidden_scanlators: Vec<String>,
    /// Until the user picks, only the main scanlator shows.
    #[serde(default)]
    pub scanlators_chosen: bool,
    #[serde(default)]
    pub sync: Option<crate::sync::Meta>,
    /// Same as `sync`, for the old whole-library file.
    #[serde(default)]
    pub sync1: Option<crate::sync::Meta>,
    /// Chapters marked read (true) or unread (false) by hand, by url. They win over what the progress implies.
    #[serde(default)]
    pub marks: std::collections::BTreeMap<String, bool>,
    /// Bookmarked chapters, by url.
    #[serde(default)]
    pub bookmarks: std::collections::BTreeSet<String>,
    /// The categories it's in, by internal `id` (sync/backup translates to `order`).
    #[serde(default)]
    pub categories: Vec<i64>,
    /// Tracker entries, as Mihon's backup keeps them.
    #[serde(default)]
    pub tracks: Vec<Track>,
    //
    #[serde(default)]
    pub independent_chapters: bool,
    /// Timestamp of the last explicit history clear, so sync does not resurrect older progress.
    #[serde(default)]
    pub history_cleared_at: i64,
    #[serde(default)]
    pub chapter_progress: std::collections::BTreeMap<String, ChapterProgress>,
    /// Per-series reader overrides (mode, layout, background, scaling, width).
    #[serde(default)]
    pub reader: Option<ReaderPrefs>,
    /// Materialized chapter count from SQLite when chapters are lazily unloaded.
    #[serde(skip)]
    pub chapter_count: usize,
    /// Materialized unread count from SQLite when chapters are lazily unloaded.
    #[serde(skip)]
    pub unread_count: usize,
    /// Whether `chapters` has been loaded from SQLite (false only for lazily skipped rows).
    #[serde(skip, default = "default_true")]
    pub chapters_loaded: bool,
}

fn default_true() -> bool {
    true
}

/// Optional per-series reader overrides. Empty fields inherit the global reading preferences.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
#[serde(default)]
pub struct ReaderPrefs {
    /// "", "ltr", "rtl", or "vertical".
    pub mode: String,
    pub double_page: Option<bool>,
    pub shift_pages: Option<bool>,
    pub page_gap: Option<u32>,
    /// "", "theme", "black", "dark", "white", "paper", or "auto".
    pub bg: String,
    /// "", "screen", "width", "height", or "original".
    pub scale: String,
    pub column_w: Option<u32>,
    pub crop_borders: Option<bool>,
    pub split_wide: Option<bool>,
    pub side_padding: Option<u32>,
    pub warm_strength: Option<u32>,
    /// "", "single", "double", or "auto".
    pub page_layout: String,
    pub rotate_wide: Option<bool>,
    /// Per-series remembered reader page zoom (None inherits default 100%).
    pub zoom: Option<f32>,
}

/// One chapter read event stored locally for the multi-chapter History log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadEvent {
    #[serde(default)]
    pub id: i64,
    pub source: String,
    pub url: String,
    pub chapter_url: String,
    pub chapter_name: String,
    pub page: usize,
    pub pages: usize,
    pub at: i64,
}

/// Aggregated reading time and volume for one calendar day and series.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionStat {
    pub day: String,
    pub series_key: String,
    pub seconds: u64,
    pub pages: u64,
    pub chapters: u64,
}

/// Local metadata and note overrides for a series (kept outside sync/backup payloads).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesOverride {
    pub title: String,
    pub author: String,
    pub artist: String,
    pub description: String,
    pub genre: String,
    pub status: Option<i64>,
    pub cover_path: String,
    pub notes: String,
}

impl SeriesOverride {
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

pub(crate) fn merge_reader_prefs_into(target: &mut Option<ReaderPrefs>, donor: &Option<ReaderPrefs>) {
    let Some(d) = donor else { return };
    let t = target.get_or_insert_with(ReaderPrefs::default);
    if t.mode.is_empty() && !d.mode.is_empty() {
        t.mode = d.mode.clone();
    }
    if t.bg.is_empty() && !d.bg.is_empty() {
        t.bg = d.bg.clone();
    }
    if t.scale.is_empty() && !d.scale.is_empty() {
        t.scale = d.scale.clone();
    }
    if t.page_layout.is_empty() && !d.page_layout.is_empty() {
        t.page_layout = d.page_layout.clone();
    }
    t.double_page = t.double_page.or(d.double_page);
    t.shift_pages = t.shift_pages.or(d.shift_pages);
    t.page_gap = t.page_gap.or(d.page_gap);
    t.column_w = t.column_w.or(d.column_w);
    t.crop_borders = t.crop_borders.or(d.crop_borders);
    t.split_wide = t.split_wide.or(d.split_wide);
    t.side_padding = t.side_padding.or(d.side_padding);
    t.warm_strength = t.warm_strength.or(d.warm_strength);
    t.rotate_wide = t.rotate_wide.or(d.rotate_wide);
    t.zoom = t.zoom.or(d.zoom);
    if t.is_empty() {
        *target = None;
    }
}

pub(crate) fn merge_series_override_into(target: &mut SeriesOverride, donor: &SeriesOverride) -> bool {
    let mut changed = false;
    for (t, d) in [
        (&mut target.title, &donor.title),
        (&mut target.author, &donor.author),
        (&mut target.artist, &donor.artist),
        (&mut target.description, &donor.description),
        (&mut target.genre, &donor.genre),
        (&mut target.cover_path, &donor.cover_path),
    ] {
        if t.is_empty() && !d.is_empty() {
            *t = d.clone();
            changed = true;
        }
    }
    if target.status.is_none() && donor.status.is_some() {
        target.status = donor.status;
        changed = true;
    }
    if !donor.notes.is_empty() && !target.notes.contains(donor.notes.as_str()) {
        if !target.notes.is_empty() {
            target.notes.push_str("\n\n");
        }
        target.notes.push_str(&donor.notes);
        changed = true;
    }
    changed
}

/// Saved source query + filter preset stored locally.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedSearch {
    #[serde(default)]
    pub id: i64,
    pub source: String,
    pub name: String,
    pub query: String,
    pub filters_json: String,
    pub created_at: i64,
}

pub fn verify_pin(pin: &str, stored: &str) -> (bool, bool) {
    crate::security::verify_pin(pin, stored)
}

impl ReaderPrefs {
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    pub fn layout_is_empty(&self) -> bool {
        let mut without_zoom = self.clone();
        without_zoom.zoom = None;
        without_zoom.is_empty()
    }
}

/// A series on a tracker. Mihon's BackupTracking fields, so sync carries them unchanged.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
#[serde(default)]
pub struct Track {
    /// Mihon's tracker id: 1 MyAnimeList, 2 AniList, 3 Kitsu, 4 Shikimori, 5 Bangumi, 7 MangaUpdates, 10 Hikka, 11 MangaBaka, 12 Comick.
    pub tracker: i64,
    /// AniList's or Kitsu's list entry id. The others have none.
    pub library_id: i64,
    pub media_id: i64,
    pub url: String,
    pub title: String,
    pub last_read: f32,
    pub total: i64,
    /// 0 to 10 on MyAnimeList and MangaUpdates, 2 to 20 on Kitsu, 0 to 100 on AniList and MangaBaka.
    pub score: f32,
    pub status: i64,
    pub started: i64,
    pub finished: i64,
    pub private: bool,
}

/// A library shelf. All fields except id are Mihon's backup fields.
/// Id is used internally but order is sent for backup and syncing.
/// So phones and Nano agree on them through sync.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Category {
    #[serde(default)]
    pub id: i64,
    pub name: String,
    pub order: i64,
    #[serde(default)]
    pub flags: i64,
    #[serde(default)]
    pub uid: i64,
    #[serde(default)]
    pub version: i64,
    /// Seconds, 0 until first sent. Phones drop a new category without it.
    #[serde(default)]
    pub modified: i64,
}

pub(crate) fn category_id_from_order(categories: &[Category], order: i64) -> Option<i64> {
    categories.iter().find(|c| c.order == order).map(|c| c.id)
}

pub(crate) fn category_order_from_id(categories: &[Category], id: i64) -> Option<i64> {
    categories.iter().find(|c| c.id == id).map(|c| c.order)
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub struct Progress {
    pub chapter_url: String,
    pub chapter_name: String,
    pub page: usize,
    pub pages: usize,
    pub at: i64,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug, Default)]
pub struct ChapterProgress {
    pub page: usize,
    pub pages: usize,
}

impl ChapterProgress {
    pub fn fraction(&self) -> f32 {
        if self.pages == 0 { 0. } else { ((self.page + 1) as f32 / self.pages as f32).min(1.) }
    }

    pub fn partial(&self) -> bool {
        self.pages > 0 && self.page + 1 < self.pages
    }
}

impl Series {
    pub fn new(source: String, source_name: String, manga: Value) -> Self {
        Series {
            source,
            source_name,
            manga,
            in_library: false,
            added_at: 0,
            chapters: Arc::default(),
            progress: None,
            hidden_scanlators: vec![],
            scanlators_chosen: false,
            sync: None,
            sync1: None,
            marks: Default::default(),
            bookmarks: Default::default(),
            categories: vec![],
            tracks: vec![],
            independent_chapters: true,
            history_cleared_at: 0,
            chapter_progress: Default::default(),
            reader: None,
            chapter_count: 0,
            unread_count: 0,
            chapters_loaded: true,
        }
    }

    /// In the library, read, tracked, or with an unsynced change.
    pub(crate) fn kept(&self) -> bool {
        self.in_library
            || self.progress.is_some()
            || !self.chapter_progress.is_empty()
            || !self.marks.is_empty()
            || !self.bookmarks.is_empty()
            || !self.tracks.is_empty()
            || self.reader.as_ref().is_some_and(|r| !r.is_empty())
            || crate::sync::unsent(self)
            || crate::sync::unsent_v1(self)
    }

    pub fn url(&self) -> &str {
        self.manga["url"].as_str().unwrap_or_default()
    }

    pub fn title_key(title: &str) -> String {
        title.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect()
    }

    pub fn matches_add(&self, source: &str, url: &str, title_key: &str, tracks: &[Track]) -> bool {
        self.in_library && (self.source != source || self.url() != url)
            && ((!title_key.is_empty() && Self::title_key(self.title()) == title_key)
                || tracks.iter().any(|t| t.tracker > 0 && t.media_id > 0
                    && self.tracks.iter().any(|other| other.tracker == t.tracker && other.media_id == t.media_id)))
    }

    pub fn title(&self) -> &str {
        self.manga["title"].as_str().unwrap_or("Untitled")
    }

    pub fn visible(&self) -> Vec<Value> {
        if self.scanlators_chosen {
            visible_chapters(&self.chapters, &self.hidden_scanlators)
        } else {
            default_visible(&self.chapters, self.progress.as_ref().map(|p| p.chapter_url.as_str()), &self.marks)
        }
    }

    /// One group's release of each number, a read one first.
    pub fn counted(&self) -> Vec<Value> {
        if !self.scanlators_chosen {
            return self.visible();
        }
        let shown = |c: &Value| !self.hidden_scanlators.iter().any(|h| h == scanlator(c));
        let numbers: Vec<Option<i64>> = self.chapters.iter().map(number_key).collect();
        let visible: std::collections::HashSet<i64> = self.chapters.iter().zip(&numbers).filter(|(c, _)| shown(c)).filter_map(|(_, n)| *n).collect();
        let newest = visible.iter().max().copied();
        let flags = self.read_flags(&self.chapters);
        let reading = self.progress.as_ref().map(|p| p.chapter_url.as_str());

        // Each group's rank for a number, where the lowest wins
        let mut ranks: std::collections::HashMap<(i64, &str), (bool, bool, bool, usize)> = Default::default();
        for (i, c) in self.chapters.iter().enumerate() {
            // Older numbers only a hidden group has don't count
            let Some(n) = numbers[i].filter(|n| visible.contains(n) || newest.is_none_or(|top| *n > top)) else { continue };
            let rank = ranks.entry((n, scanlator(c))).or_insert((false, !shown(c), true, i));
            // One group can use a number twice, for parts
            rank.0 |= !flags[i];
            rank.2 &= c["url"].as_str() != reading;
        }
        type ChapterRank = (bool, bool, bool, usize);
        let mut best: std::collections::HashMap<i64, (&str, ChapterRank)> = Default::default();
        for ((n, group), rank) in ranks {
            let top = best.entry(n).or_insert((group, rank));
            if rank < top.1 {
                *top = (group, rank);
            }
        }
        let counts = |(c, n): &(&Value, &Option<i64>)| match n {
            Some(n) => best.get(n).is_some_and(|(group, _)| *group == scanlator(c)),
            None => shown(c),
        };
        self.chapters.iter().zip(&numbers).filter(counts).map(|(c, _)| c.clone()).collect()
    }

    pub fn reading_index(&self) -> Option<usize> {
        let p = self.progress.as_ref()?;
        self.visible().iter().position(|c| c["url"] == p.chapter_url.as_str())
    }

    /// How far through the series you are, from 0 to 1. The current chapter counts by page. Kept to check `stats_of` against.
    #[cfg(test)]
    pub fn read_fraction(&self) -> Option<f32> {
        let p = self.progress.as_ref()?;
        let list = self.counted();
        let total = list.len();
        if total == 0 {
            return None;
        }
        let flags = self.read_flags(&list);
        let read_count = flags.iter().filter(|r| **r).count() as f32;
        let current_partial = match list.iter().position(|c| c["url"] == p.chapter_url.as_str()) {
            Some(i) if !flags[i] && p.pages > 0 => ((p.page + 1) as f32 / p.pages as f32).min(1.),
            _ => 0.,
        };
        Some(((read_count + current_partial) / total as f32).min(1.))
    }

    /// Whether each chapter in `list` (newest first) is read: older than the one being read, finished, or marked by hand.
    pub fn read_flags(&self, list: &[Value]) -> Vec<bool> {
        list.iter()
            .map(|c| self.marks.get(c["url"].as_str().unwrap_or_default()) == Some(&true))
            .collect()
    }
    /// Whether each chapter counts as new: explicitly marked unread, or unread and newer than the latest read chapter.
    /// An unstarted series without manual unread marks has nothing new, so its whole list isn't a backlog.
    pub fn new_flags(&self, list: &[Value]) -> Vec<bool> {
        let flags = self.read_flags(list);
        let latest_read = flags.iter().position(|r| *r);
        list.iter()
            .enumerate()
            .map(|(i, c)| {
                let url = c["url"].as_str().unwrap_or_default();
                self.marks.get(url) == Some(&false)
                    || latest_read.is_some_and(|r| i < r && !flags[i])
            })
            .collect()
    }

    #[cfg(test)]
    pub fn caught_up(&self) -> bool {
        let list = self.counted();
        (self.progress.is_some() || !self.marks.is_empty()) && !list.is_empty() && self.read_flags(&list).iter().all(|r| *r)
    }

    pub fn unread(&self) -> usize {
        if !self.chapters_loaded {
            return self.unread_count;
        }
        self.new_flags(&self.counted()).iter().filter(|n| **n).count()
    }

    /// What the library shows for this series.
    pub fn stats(&self) -> Stats {
        if !self.chapters_loaded {
            let not_read = if self.progress.is_none() && self.marks.is_empty() {
                self.chapter_count
            } else {
                self.unread_count
            };
            return Stats {
                unread: self.unread_count,
                not_read,
                caught_up: false,
                read_fraction: None,
            };
        }
        self.stats_of(&self.counted())
    }

    /// Computes stats and visible chapters from a single `default_visible` pass when unchosen.
    pub fn stats_and_visible(&self) -> (Stats, Vec<Value>) {
        if !self.scanlators_chosen {
            let visible = self.visible();
            let stats = self.stats_of(&visible);
            (stats, visible)
        } else {
            (self.stats(), self.visible())
        }
    }

    /// Single-pass unread, caught-up, and progress fraction over an already-filtered slice.
    pub fn stats_of(&self, list: &[Value]) -> Stats {
        let mark = |c: &Value| self.marks.get(c["url"].as_str().unwrap_or_default()).copied();
        let latest_read = list.iter().position(|c| mark(c) == Some(true));
        let (mut read_count, mut unread) = (0usize, 0usize);
        for (i, c) in list.iter().enumerate() {
            match mark(c) {
                Some(true) => read_count += 1,
                Some(false) => unread += 1,
                None => unread += latest_read.is_some_and(|r| i < r) as usize,
            }
        }
        let caught_up = (self.progress.is_some() || !self.marks.is_empty()) && !list.is_empty() && read_count == list.len();
        let read_fraction = self.progress.as_ref().filter(|_| !list.is_empty()).map(|p| {
            let partial = match list.iter().position(|c| c["url"] == p.chapter_url.as_str()) {
                Some(i) if mark(&list[i]) != Some(true) && p.pages > 0 => ((p.page + 1) as f32 / p.pages as f32).min(1.),
                _ => 0.,
            };
            ((read_count as f32 + partial) / list.len() as f32).min(1.)
        });
        Stats { unread, not_read: list.len() - read_count, caught_up, read_fraction }
    }

    /// Marks chapters read or unread by hand.
    pub fn mark_chapters(&mut self, urls: &[String], read: bool, duplicates: bool) {
        if read && duplicates {
            let selected: std::collections::HashSet<_> = urls.iter().map(String::as_str).collect();
            for group in duplicate_chapters(&self.chapters) {
                let url = |i: &usize| self.chapters[*i]["url"].as_str().unwrap_or_default();
                if group.iter().any(|i| selected.contains(url(i))) {
                    for i in &group {
                        self.marks.insert(url(i).into(), true);
                        self.chapter_progress.remove(url(i));
                    }
                }
            }
        }
        self.mark(urls, read);
    }

    pub fn mark(&mut self, urls: &[String], read: bool) {
        for url in urls {
            self.marks.insert(url.clone(), read);
            self.chapter_progress.remove(url);
        }
    }

    pub fn set_progress(&mut self, p: Progress) {
        let pages = if p.pages > 0 { p.pages } else { self.chapter_progress.get(&p.chapter_url).map_or(0, |old| old.pages) };
        self.chapter_progress.insert(p.chapter_url.clone(), ChapterProgress { page: p.page, pages });
        self.progress = Some(p);
    }

    pub fn clear_progress(&mut self) {
        self.progress = None;
        self.chapter_progress.clear();
    }

    #[cfg(test)]
    pub fn resume_page(&self, url: &str) -> usize {
        self.resume_page_with(url, false)
    }

    pub fn resume_page_with(&self, url: &str, preserve_read: bool) -> usize {
        if !preserve_read && self.marks.get(url) == Some(&true) {
            return 0;
        }
        self.chapter_progress.get(url).filter(|p| p.partial()).map_or(0, |p| p.page)
    }

    /// Where Continue reading lands in `list`, which is newest first.
    pub fn resume_at(&self, list: &[Value]) -> Option<(usize, usize)> {
        fn url(c: &Value) -> &str {
            c["url"].as_str().unwrap_or_default()
        }
        let first_unread = || {
            list.iter()
                .enumerate()
                .rev()
                .find(|(_, c)| self.marks.get(url(c)) != Some(&true))
                .map(|(i, _)| (i, 0))
        };
        let Some(p) = &self.progress else { return first_unread() };
        if let Some(i) = list.iter().position(|c| url(c) == p.chapter_url) {
            return Some((i, p.page));
        }
        // The saved chapter isn't listed, so go on to the next unread one after it and never back.
        // If it no longer exists in the chapter list at all, fall back to the first unread chapter.
        let Some(at) = self.chapters.iter().position(|c| url(c) == p.chapter_url) else {
            return first_unread();
        };
        self.chapters[..at]
            .iter()
            .rev()
            .filter(|c| self.marks.get(url(c)) != Some(&true))
            .find_map(|c| list.iter().position(|l| url(l) == url(c)))
            .map(|i| (i, 0))
    }

    pub fn seed_chapter_progress(&mut self) {
        if let Some(p) = &self.progress
            && !self.marks.contains_key(&p.chapter_url)
        {
            self.chapter_progress
                .entry(p.chapter_url.clone())
                .or_insert(ChapterProgress { page: p.page, pages: p.pages });
        }
    }

    /// Migrates legacy linear `progress` into explicit per-chapter `marks` once.
    pub fn migrate_read_marks(&mut self) {
        if self.independent_chapters {
            return;
        }
        self.independent_chapters = true;
        let Some(p) = &self.progress else { return };
        let mut list = self.visible();
        if !list.iter().any(|c| c["url"] == p.chapter_url.as_str()) {
            list = self.chapters.to_vec();
        }
        let Some(r) = list.iter().position(|c| c["url"] == p.chapter_url.as_str()) else { return };
        let finished = p.pages > 0 && p.page + 1 >= p.pages;
        for (i, c) in list.iter().enumerate() {
            if (i > r || (i == r && finished))
                && let Some(url) = c["url"].as_str().filter(|u| !u.is_empty()) {
                    self.marks.entry(url.to_string()).or_insert(true);
                }
        }
    }

    /// The highest chapter number read, which is what trackers count. Falls back to how many chapters are read.
    pub fn read_number(&self) -> f32 {
        let mut list = self.visible();
        if self.progress.as_ref().is_some_and(|p| !list.iter().any(|c| c["url"] == p.chapter_url.as_str())) {
            list = (*self.chapters).clone();
        }
        let flags = self.read_flags(&list);
        let read: Vec<&Value> = list.iter().zip(flags).filter(|(_, r)| *r).map(|(c, _)| c).collect();
        let highest = read.iter().filter_map(|c| crate::chapter_num::chapter_number(c)).fold(0., f64::max) as f32;
        match highest {
            n if n > 0. => n,
            _ if !read.is_empty() => read.len() as f32,
            _ => self.progress.as_ref().and_then(|p| crate::chapter_num::name_number(&p.chapter_name)).unwrap_or(0.) as f32,
        }
    }

    pub fn toggle_bookmark(&mut self, url: &str) {
        if !self.bookmarks.remove(url) {
            self.bookmarks.insert(url.to_string());
        }
    }

    pub(super) fn last_active(&self) -> i64 {
        self.progress.as_ref().map_or(self.added_at, |p| p.at.max(self.added_at))
    }
}

pub fn scanlator(c: &Value) -> &str {
    c["scanlator"].as_str().filter(|s| !s.is_empty()).unwrap_or("Unknown")
}

pub fn scanlator_counts(chapters: &[Value]) -> Vec<(String, usize)> {
    let mut index: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    let mut groups: Vec<(String, usize)> = vec![];
    for c in chapters {
        let s = scanlator(c);
        match index.get(s) {
            Some(&i) => groups[i].1 += 1,
            None => {
                index.insert(s, groups.len());
                groups.push((s.to_string(), 1));
            }
        }
    }
    groups.sort_by_key(|(g, n)| (std::cmp::Reverse(*n), g.clone()));
    groups
}

/// A chapter's number as a whole one, so it can be compared.
pub(super) fn number_key(c: &Value) -> Option<i64> {
    crate::chapter_num::number_key(c)
}

/// The language in names like "[en] Group", from MangaDex.
fn group_language(group: &str) -> Option<String> {
    crate::chapter_num::group_language(group)
}

/// Keep language variants and ambiguous multi-part releases independent.
pub fn duplicate_chapters(chapters: &[Value]) -> Vec<Vec<usize>> {
    use std::collections::{HashMap, HashSet};
    let mut groups = HashMap::new();
    for (i, c) in chapters.iter().enumerate() {
        if c["url"].as_str().is_none_or(str::is_empty) {
            continue;
        }
        let parsed = crate::chapter_num::parse_value(c);
        let Some(n) = parsed.number.filter(|v| v.is_finite() && *v >= 0.0 && *v < (i64::MAX as f64 / 2000.0)).map(|v| (v * 1000.0).round() as i64) else {
            continue;
        };
        groups.entry((n, parsed.part, parsed.lang)).or_insert_with(Vec::new).push(i);
    }
    groups.into_values().filter(|rows| {
        if rows.len() < 2 {
            return false;
        }
        let mut seen = HashSet::new();
        rows.iter().all(|&i| seen.insert(scanlator(&chapters[i])))
    }).collect()
}

/// Until the user picks, one main group with its gaps filled by others.
pub fn default_visible(chapters: &[Value], reading: Option<&str>, marks: &std::collections::BTreeMap<String, bool>) -> Vec<Value> {
    use std::collections::{HashMap, HashSet};
    let is_read = |c: &Value| c["url"].as_str().is_some_and(|u| marks.get(u) == Some(&true));
    let is_reading = |c: &Value| reading.is_some() && c["url"].as_str() == reading;
    let groups = scanlator_counts(chapters);
    let mut history: HashMap<&str, (usize, bool)> = HashMap::new();
    for c in chapters {
        let h = history.entry(scanlator(c)).or_default();
        h.0 += is_read(c) as usize;
        h.1 |= is_reading(c);
    }
    // The most read group, then the one being read, then the biggest
    let Some(main) = groups.iter().rev().map(|(g, _)| g.as_str()).max_by_key(|g| history[g]) else { return vec![] };

    let mut numbers: HashMap<&str, HashSet<i64>> = HashMap::new();
    let mut read_by: HashMap<i64, Vec<&str>> = HashMap::new();
    let main_lang = group_language(main);
    for c in chapters.iter().filter(|c| group_language(scanlator(c)) == main_lang) {
        let Some(n) = number_key(c) else { continue };
        numbers.entry(scanlator(c)).or_default().insert(n);
        if is_read(c) {
            read_by.entry(n).or_default().push(scanlator(c));
        }
    }
    let mut pick: HashMap<i64, &str> = HashMap::new();
    let mut next = Some(main);
    while let Some(group) = next {
        for n in numbers.remove(group).unwrap_or_default() {
            pick.entry(n).or_insert(group);
        }
        // Whichever group fills the most gaps goes next
        next = groups
            .iter()
            .rev()
            .filter_map(|(g, _)| Some((numbers.get(g.as_str())?.iter().filter(|n| !pick.contains_key(n)).count(), g.as_str())))
            .filter(|(gaps, _)| *gaps > 0)
            .max_by_key(|(gaps, _)| *gaps)
            .map(|(_, g)| g);
    }
    // A release that was read stands in for an unread one
    for (n, by) in read_by {
        if !by.contains(&pick[&n]) {
            pick.insert(n, by[0]);
        }
    }
    if let Some(c) = chapters.iter().find(|c| is_reading(c))
        && let Some(n) = number_key(c)
    {
        pick.insert(n, scanlator(c));
    }

    let (mut list, others): (Vec<&Value>, Vec<&Value>) = chapters
        .iter()
        .filter(|c| match number_key(c) {
            Some(n) => pick.get(&n) == Some(&scanlator(c)),
            None => scanlator(c) == main || is_reading(c),
        })
        .partition(|c| scanlator(c) == main);
    // Late uploads still go where their number belongs
    for c in others {
        let n = number_key(c);
        let at = list.iter().rposition(|o| number_key(o).is_some_and(|o| Some(o) >= n)).map_or(0, |i| i + 1);
        list.insert(at, c);
    }
    list.into_iter().cloned().collect()
}

pub fn visible_chapters(chapters: &[Value], hidden: &[String]) -> Vec<Value> {
    chapters.iter().filter(|c| !hidden.iter().any(|h| h == scanlator(c))).cloned().collect()
}


pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}


pub fn ago(ms: i64, now: i64) -> String {
    let mins = (now - ms).max(0) / 60_000;
    match mins {
        0 => "just now".into(),
        1..60 => format!("{mins} min ago"),
        60..1440 => format!("{} h ago", mins / 60),
        1440..2880 => "Yesterday".into(),
        2880..10080 => format!("{} days ago", mins / 1440),
        _ => crate::manga::ymd(ms),
    }
}
