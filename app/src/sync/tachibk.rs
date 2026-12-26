//! Mihon / Tachiyomi `.tachibk` protobuf backup export and restore.

use super::proto::{
    B_CATEGORIES, B_EXTENSION_REPOS, B_MANGA, B_PREFERENCES, B_SOURCE_PREFERENCES, C_BOOKMARK, C_MEMO, C_PAGE,
    C_READ, H_READ_AT, H_URL, M_ADDED, M_CATEGORIES, M_CHAPTERS, M_CHAPTER_FLAGS, M_CUSTOM_COVER,
    M_EXCLUDED_SCANLATORS, M_FAVORITE, M_HISTORY, M_MEMO, M_NEXT_UPDATE, M_NOTES, M_SOURCE, M_UPDATE_STRATEGY,
    M_URL, M_VIEWER_FLAGS, Msg, PrefVal, Raw, Val, category_msg, decode, decode_source_id, encode_source_id,
    extension_repo_msg, gzip, incoming_from_indexed, new_chapter, new_manga, pref_bool, pref_int, pref_str,
    pref_str_set, put_sources, put_tracks, reader_mode_to_viewer_flags, series_index,
};
use crate::store::{
    Category, Prefs, Series, SeriesOverride, Store, category_order_from_id, merge_reader_prefs_into,
};
use std::collections::HashMap;
use std::path::PathBuf;

/// Snapshot taken cheaply on the UI thread so `.tachibk` backup encoding runs off the UI thread.
pub struct BackupSnapshot {
    pub(super) dir: PathBuf,
    pub(super) series: Vec<Series>,
    pub(super) categories: Vec<Category>,
    pub(super) repos: Vec<crate::extensions::Repo>,
    pub(super) languages: HashMap<String, Vec<String>>,
    pub(super) sites: HashMap<String, Vec<String>>,
    pub(super) prefs: Prefs,
    pub(super) overrides: HashMap<(String, String), SeriesOverride>,
    pub(super) load_chapters: super::proto::ChaptersLoader,
}

/// One series as Mihon backs it up, with every chapter's read, bookmark and page.
/// Starts from the synced copy when there is one, so fields from the phone survive.
#[cfg(test)]
pub(super) fn backup_manga(s: &Series, raw: Option<Raw>, categories: &[Category]) -> Msg {
    backup_manga_with_override(s, raw, categories, None)
}

pub(super) fn backup_manga_with_override(
    s: &Series,
    raw: Option<Raw>,
    categories: &[Category],
    ov: Option<&SeriesOverride>,
) -> Msg {
    let Raw { manga, chapters } = raw.unwrap_or_else(|| Raw { manga: new_manga(s), chapters: HashMap::new() });
    let mut m = manga.without(&[M_CATEGORIES, M_CHAPTERS, M_HISTORY, M_EXCLUDED_SCANLATORS]);
    m.set_int(M_FAVORITE, s.in_library as i64);
    if s.added_at > 0 {
        m.set_int(M_ADDED, s.added_at);
    }
    for &id in &s.categories {
        if let Some(order) = category_order_from_id(categories, id) {
            m.0.push((M_CATEGORIES, Val::Varint(order as u64)));
        }
    }
    for group in &s.hidden_scanlators {
        if !group.is_empty() {
            m.0.push((M_EXCLUDED_SCANLATORS, Val::Bytes(group.as_bytes().to_vec())));
        }
    }
    let existing_vf = m
        .get(M_VIEWER_FLAGS)
        .map(|_| m.int(M_VIEWER_FLAGS))
        .or_else(|| s.manga["_viewerFlags"].as_i64())
        .unwrap_or(0);
    if let Some(r) = &s.reader
        && let Some(mut vf) = reader_mode_to_viewer_flags(&r.mode, existing_vf)
    {
        // Keep Mihon's more specific vertical mode (3 = vertical paged, 5 = continuous) when already set.
        if r.mode == "vertical" && (3..=5).contains(&(existing_vf & 0x07)) {
            vf = existing_vf;
        }
        m.set_int(M_VIEWER_FLAGS, vf);
    } else if m.get(M_VIEWER_FLAGS).is_none()
        && let Some(vf) = s.manga["_viewerFlags"].as_i64()
    {
        m.set_int(M_VIEWER_FLAGS, vf);
    }
    if m.get(M_CHAPTER_FLAGS).is_none()
        && let Some(cf) = s.manga["_chapterFlags"].as_i64()
    {
        m.set_int(M_CHAPTER_FLAGS, cf);
    }
    if m.get(M_UPDATE_STRATEGY).is_none()
        && let Some(us) = s.manga["_updateStrategy"].as_i64()
    {
        m.set_int(M_UPDATE_STRATEGY, us);
    }
    if m.get(M_NEXT_UPDATE).is_none()
        && let Some(nu) = s.manga["_nextUpdate"].as_i64()
    {
        m.set_int(M_NEXT_UPDATE, nu);
    }
    if let Some(memo) = s.manga.get("memo").filter(|v| v.is_object() && v.as_object().is_some_and(|o| !o.is_empty())) {
        m.set(M_MEMO, Val::Bytes(memo.to_string().into_bytes()));
    }
    if let Some(ov) = ov {
        if !ov.notes.is_empty() {
            m.set_str(M_NOTES, &ov.notes);
        }
        if !ov.cover_path.is_empty() {
            m.set_str(M_CUSTOM_COVER, &ov.cover_path);
        }
    }
    put_tracks(&mut m, &s.tracks);
    let p = s.progress.as_ref();
    if s.chapters.is_empty() {
        // Never opened here, so start from synced chapters while overlaying local marks/bookmarks/page.
        for c in chapters.values() {
            let mut ch = c.clone();
            let url = ch.str(super::proto::C_URL);
            if let Some(&is_read) = s.marks.get(&url) {
                ch.set_int(C_READ, is_read as i64);
            }
            if s.bookmarks.contains(&url) {
                ch.set_int(C_BOOKMARK, 1);
            }
            if let Some(p) = p.filter(|p| p.chapter_url == url) {
                ch.set_int(C_PAGE, p.page as i64);
            }
            m.push(M_CHAPTERS, &ch);
        }
    }
    let read = s.read_flags(&s.chapters);
    let mut emitted_urls = std::collections::HashSet::with_capacity(s.chapters.len());
    for (i, c) in s.chapters.iter().enumerate() {
        let url = c["url"].as_str().unwrap_or("");
        emitted_urls.insert(url.to_string());
        let mut ch = chapters.get(url).cloned().unwrap_or_else(|| new_chapter(c, i));
        ch.set_int(C_READ, read[i] as i64);
        ch.set_int(C_BOOKMARK, s.bookmarks.contains(url) as i64);
        if let Some(p) = p.filter(|p| p.chapter_url == url) {
            ch.set_int(C_PAGE, p.page as i64);
        }
        if ch.get(C_MEMO).is_none()
            && let Some(memo) = c.get("memo").filter(|v| v.is_object() && v.as_object().is_some_and(|o| !o.is_empty()))
        {
            ch.set(C_MEMO, Val::Bytes(memo.to_string().into_bytes()));
        }
        m.push(M_CHAPTERS, &ch);
    }
    // Preserve marks/bookmarks even for unloaded or chapter-less `!in_library` entries.
    if s.chapters.is_empty() {
        for c in chapters.values() {
            emitted_urls.insert(c.str(super::proto::C_URL));
        }
    }
    for (url, &is_read) in &s.marks {
        if !emitted_urls.contains(url.as_str()) {
            let mut ch = Msg::default();
            ch.set_str(super::proto::C_URL, url);
            ch.set_int(C_READ, is_read as i64);
            ch.set_int(C_BOOKMARK, s.bookmarks.contains(url) as i64);
            m.push(M_CHAPTERS, &ch);
            emitted_urls.insert(url.clone());
        }
    }
    for url in &s.bookmarks {
        if !emitted_urls.contains(url.as_str()) {
            let mut ch = Msg::default();
            ch.set_str(super::proto::C_URL, url);
            ch.set_int(C_BOOKMARK, 1);
            m.push(M_CHAPTERS, &ch);
        }
    }
    if let Some(p) = p {
        // Emit a minimal chapter stub with C_PAGE when chapter-less so progress.page survives `.tachibk` restore.
        if !emitted_urls.contains(p.chapter_url.as_str()) {
            let mut ch = Msg::default();
            ch.set_str(super::proto::C_URL, &p.chapter_url);
            ch.set_int(C_READ, s.marks.get(&p.chapter_url).copied().unwrap_or(false) as i64);
            ch.set_int(C_BOOKMARK, s.bookmarks.contains(&p.chapter_url) as i64);
            ch.set_int(C_PAGE, p.page as i64);
            m.push(M_CHAPTERS, &ch);
        }
        let mut h = Msg::default();
        h.set_str(H_URL, &p.chapter_url);
        h.set_int(H_READ_AT, p.at);
        m.push(M_HISTORY, &h);
    }
    m
}

fn push_backup_preferences(body: &mut Msg, p: &Prefs) {
    let entries = [
        pref_str("kuroyomi.theme", &p.theme),
        pref_str("kuroyomi.accent", &p.accent),
        pref_bool("kuroyomi.pure_black", p.pure_black),
        pref_bool("kuroyomi.adaptive_accent", p.adaptive_accent),
        pref_bool("kuroyomi.vertical_reader", p.vertical_reader),
        pref_bool("kuroyomi.right_to_left", p.right_to_left),
        pref_bool("kuroyomi.double_page", p.double_page),
        pref_bool("kuroyomi.shift_pages", p.shift_pages),
        pref_int("kuroyomi.page_gap", p.page_gap as i64),
        pref_bool("kuroyomi.chapters_oldest_first", p.chapters_oldest_first),
        pref_str("kuroyomi.reader_bg", &p.reader_bg),
        pref_str("kuroyomi.reader_scale", &p.reader_scale),
        pref_int("kuroyomi.reader_column_w", p.reader_column_w as i64),
        pref_str("kuroyomi.reader_page_layout", &p.reader_page_layout),
        pref_str("kuroyomi.library_display", &p.library_display),
        pref_str("kuroyomi.library_sort", &p.library_sort),
        pref_bool("kuroyomi.library_reversed", p.library_reversed),
        pref_bool("kuroyomi.category_tabs", p.category_tabs),
        pref_bool("kuroyomi.show_source_badge", p.show_source_badge),
        pref_str("kuroyomi.date_format", &p.date_format),
        pref_str("kuroyomi.time_format", &p.time_format),
    ];
    for entry in entries {
        body.push(B_PREFERENCES, &entry);
    }
}

fn apply_backup_preferences(p: &mut Prefs, prefs: &[(String, PrefVal)]) -> bool {
    let mut changed = false;
    for (key, val) in prefs {
        match (key.as_str(), val) {
            ("kuroyomi.theme", PrefVal::Str(v)) => { p.theme = v.clone(); changed = true; }
            ("kuroyomi.accent", PrefVal::Str(v)) => { p.accent = v.clone(); changed = true; }
            ("kuroyomi.pure_black", PrefVal::Bool(v)) => { p.pure_black = *v; changed = true; }
            ("kuroyomi.adaptive_accent", PrefVal::Bool(v)) => { p.adaptive_accent = *v; changed = true; }
            ("kuroyomi.vertical_reader", PrefVal::Bool(v)) => { p.vertical_reader = *v; changed = true; }
            ("kuroyomi.right_to_left", PrefVal::Bool(v)) => { p.right_to_left = *v; changed = true; }
            ("kuroyomi.double_page", PrefVal::Bool(v)) => { p.double_page = *v; changed = true; }
            ("kuroyomi.shift_pages", PrefVal::Bool(v)) => { p.shift_pages = *v; changed = true; }
            ("kuroyomi.page_gap", PrefVal::Int(v)) => { p.page_gap = (*v).clamp(0, u32::MAX as i64) as u32; changed = true; }
            ("kuroyomi.chapters_oldest_first", PrefVal::Bool(v)) => { p.chapters_oldest_first = *v; changed = true; }
            ("kuroyomi.reader_bg", PrefVal::Str(v)) => { p.reader_bg = v.clone(); changed = true; }
            ("kuroyomi.reader_scale", PrefVal::Str(v)) => { p.reader_scale = v.clone(); changed = true; }
            ("kuroyomi.reader_column_w", PrefVal::Int(v)) => { p.reader_column_w = (*v).clamp(0, u32::MAX as i64) as u32; changed = true; }
            ("kuroyomi.reader_page_layout", PrefVal::Str(v)) => { p.reader_page_layout = v.clone(); changed = true; }
            ("kuroyomi.library_display", PrefVal::Str(v)) => { p.library_display = v.clone(); changed = true; }
            ("kuroyomi.library_sort", PrefVal::Str(v)) => { p.library_sort = v.clone(); changed = true; }
            ("kuroyomi.library_reversed", PrefVal::Bool(v)) => { p.library_reversed = *v; changed = true; }
            ("kuroyomi.category_tabs", PrefVal::Bool(v)) => { p.category_tabs = *v; changed = true; }
            ("kuroyomi.show_source_badge", PrefVal::Bool(v)) => { p.show_source_badge = *v; changed = true; }
            ("kuroyomi.date_format", PrefVal::Str(v)) => { p.date_format = v.clone(); changed = true; }
            ("kuroyomi.time_format", PrefVal::Str(v)) => { p.time_format = v.clone(); changed = true; }
            _ => {}
        }
    }
    changed
}

/// Takes backup series in (O(M + S) via index). Only adds: a series already here stays in the library,
/// keeps its categories, tracks, explicit unread marks (`false`), hidden scanlators, and reader prefs,
/// and sync's own record stays as it was, so restored changes go up on the next sync.
pub(super) fn restore_series(
    series: &mut Vec<Series>,
    mangas: &[Msg],
    sources: &HashMap<String, String>,
    categories: &[Category],
) -> usize {
    let mut index = series_index(series);
    let mut taken = 0;
    for m in mangas {
        let key = (decode_source_id(m.int(M_SOURCE)), m.str(M_URL));
        let before = index.get(&key).map(|&ix| series[ix].clone());
        if let Some((ix, _)) = incoming_from_indexed(series, &mut index, m, None, sources, true, false, categories) {
            let s = &mut series[ix];
            if let Some(old) = before {
                s.in_library |= old.in_library;
                let added: Vec<i64> = s
                    .categories
                    .iter()
                    .copied()
                    .filter(|c| !old.categories.contains(c))
                    .collect();
                s.categories = old.categories.into_iter().chain(added).collect();
                // Keep local read marks (`true`) AND explicit unread marks (`false`).
                for (url, read) in old.marks {
                    if read {
                        s.marks.insert(url, true);
                    } else {
                        s.marks.entry(url).or_insert(false);
                    }
                }
                for (url, cp) in old.chapter_progress {
                    if s.marks.get(&url) != Some(&false) {
                        s.chapter_progress.entry(url).or_insert(cp);
                    }
                }
                s.bookmarks.extend(old.bookmarks);
                // Keep local tracks and append any backup trackers not already linked locally.
                let incoming_tracks = std::mem::take(&mut s.tracks);
                s.tracks = old.tracks;
                for t in incoming_tracks {
                    if !s.tracks.iter().any(|x| x.tracker == t.tracker) {
                        s.tracks.push(t);
                    }
                }
                // Keep local reader prefs and hidden scanlators, filling missing fields from backup.
                let incoming_reader = s.reader.take();
                s.reader = old.reader;
                merge_reader_prefs_into(&mut s.reader, &incoming_reader);
                let incoming_hidden = std::mem::take(&mut s.hidden_scanlators);
                s.hidden_scanlators = old.hidden_scanlators;
                for g in incoming_hidden {
                    if !s.hidden_scanlators.contains(&g) {
                        s.hidden_scanlators.push(g);
                    }
                }
                s.scanlators_chosen |= old.scanlators_chosen;
                // Preserve existing local metadata fields instead of letting a backup overwrite them.
                for field in ["_viewerFlags", "_chapterFlags", "_updateStrategy", "_nextUpdate", "memo"] {
                    if let Some(prev) = old.manga.get(field) {
                        s.manga[field] = prev.clone();
                    }
                }
                s.sync = old.sync;
                s.seed_chapter_progress();
            }
            taken += 1;
        }
    }
    taken
}

pub(super) fn has_backup_data(s: &Series) -> bool {
    !s.url().is_empty()
        && (s.in_library
            || s.progress.is_some()
            || !s.chapter_progress.is_empty()
            || !s.marks.is_empty()
            || !s.bookmarks.is_empty()
            || !s.tracks.is_empty()
            || s.reader.as_ref().is_some_and(|r| !r.layout_is_empty()))
}

impl BackupSnapshot {
    pub fn build_tachibk(self) -> Result<(Vec<u8>, usize), String> {
        let mut body = Msg::default();
        let mut sources = HashMap::new();
        let mut count = 0;
        for s in &self.series {
            if encode_source_id(&s.source).is_none() {
                continue;
            }
            let owned;
            let s_ref = if s.chapters_loaded {
                s
            } else {
                let mut cloned = s.clone();
                cloned.chapters = (self.load_chapters)(s);
                cloned.chapters_loaded = true;
                owned = cloned;
                &owned
            };
            let raw = s_ref.sync.as_ref().and_then(|_| Raw::load(&self.dir, &s_ref.source, s_ref.url()));
            let ov = self.overrides.get(&(s_ref.source.clone(), s_ref.url().to_string()));
            body.push(B_MANGA, &backup_manga_with_override(s_ref, raw, &self.categories, ov));
            sources.insert(s_ref.source.clone(), s_ref.source_name.clone());
            count += 1;
        }
        put_sources(&mut body, sources);
        for c in &self.categories {
            body.push(B_CATEGORIES, &category_msg(c, c.version));
        }
        push_backup_preferences(&mut body, &self.prefs);
        let mut sp_keys: Vec<&String> = self.languages.keys().chain(self.sites.keys()).collect();
        sp_keys.sort();
        sp_keys.dedup();
        for key in sp_keys {
            let mut sp = Msg::default();
            sp.set_str(1, key);
            if let Some(langs) = self.languages.get(key)
                && !langs.is_empty()
            {
                sp.push(2, &pref_str_set("kuroyomi.languages", langs));
            }
            if let Some(sites) = self.sites.get(key)
                && !sites.is_empty()
            {
                sp.push(2, &pref_str_set("kuroyomi.sites", sites));
            }
            if sp.all(2).next().is_some() {
                body.push(B_SOURCE_PREFERENCES, &sp);
            }
        }
        for repo in &self.repos {
            if !repo.url.trim().is_empty() {
                body.push(B_EXTENSION_REPOS, &extension_repo_msg(repo));
            }
        }
        Ok((gzip(&body.encode())?, count))
    }
}

impl Store {
    /// Captures a lightweight snapshot for building `.tachibk` backups on a background thread.
    pub fn backup_snapshot(&self) -> BackupSnapshot {
        let series = self
            .all_series()
            .iter()
            .filter(|s| has_backup_data(s))
            .cloned()
            .collect();
        let db = self.backup_db_reader();
        BackupSnapshot {
            dir: self.sync_dir(),
            series,
            categories: self.categories(),
            repos: self.repos().to_vec(),
            languages: self.all_languages().clone(),
            sites: self.all_sites().clone(),
            prefs: self.prefs().clone(),
            overrides: self.all_overrides().clone(),
            load_chapters: Box::new(move |s: &Series| {
                if s.chapters_loaded {
                    return s.chapters.clone();
                }
                let key = format!("{}\u{1}{}", s.source, s.url());
                db.chapters_of_ro(&key).unwrap_or_else(|e| {
                    tracing::warn!(target: "store", "chapters_of_ro({}): {e}", s.url());
                    s.chapters.clone()
                })
            }),
        }
    }

    /// The library and history as a Mihon backup file, and how many series it holds.
    #[cfg(test)]
    pub fn backup(&self) -> Result<(Vec<u8>, usize), String> {
        self.backup_snapshot().build_tachibk()
    }

    pub(super) fn apply_tachibk_restore(&mut self, bytes: Vec<u8>) -> Result<(usize, bool), String> {
        let reply =
            decode(bytes, 0, false).map_err(|_| "That file isn't a Mihon backup".to_string())?;
        if reply.mangas.is_empty() {
            return Err("That backup has no series in it".into());
        }
        self.restore_categories(reply.categories.clone());
        let mut meta_changed = false;
        if !reply.repos.is_empty() {
            meta_changed |= self.merge_repos(reply.repos);
        }
        if !reply.source_preferences.is_empty() {
            let mut langs = HashMap::new();
            let mut sites = HashMap::new();
            for (src, prefs) in reply.source_preferences {
                for (k, v) in prefs {
                    if let PrefVal::StrSet(vals) = v {
                        match k.as_str() {
                            "kuroyomi.languages" => { langs.insert(src.clone(), vals); }
                            "kuroyomi.sites" => { sites.insert(src.clone(), vals); }
                            _ => {}
                        }
                    }
                }
            }
            meta_changed |= self.merge_languages(langs);
            meta_changed |= self.merge_sites(sites);
        }
        if !reply.preferences.is_empty() {
            let mut prefs_changed = false;
            self.edit_prefs_direct(|p| {
                prefs_changed = apply_backup_preferences(p, &reply.preferences);
            });
            meta_changed |= prefs_changed;
        }
        let keys: Vec<(String, String)> = reply
            .mangas
            .iter()
            .map(|m| (decode_source_id(m.int(M_SOURCE)), m.str(M_URL)))
            .collect();
        self.ensure_chapters_for_keys(&keys);
        let categories = self.categories();
        let taken = self.apply_series_edit(|series| {
            restore_series(series, &reply.mangas, &reply.sources, &categories)
        });
        for (m, (src, url)) in reply.mangas.iter().zip(keys.iter()) {
            let notes = m.str(M_NOTES);
            let raw_cover = m.str(M_CUSTOM_COVER);
            let cover_path = if raw_cover.chars().any(|c| c.is_control()) {
                String::new()
            } else {
                raw_cover
            };
            if (!notes.is_empty() || !cover_path.is_empty()) && self.get(src, url).is_some() {
                let ov = SeriesOverride { notes, cover_path, ..Default::default() };
                self.merge_override_entry(src, url, &ov);
            }
        }
        Ok((taken, meta_changed))
    }

    /// Merges a Mihon or KuroYomi backup (`.tachibk` or versioned `.json`) into the library. Newer reading progress wins; nothing is removed.
    pub fn restore(
        &mut self,
        bytes: Vec<u8>,
        cx: &mut gpui::Context<Self>,
    ) -> Result<usize, String> {
        if bytes.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{') {
            return self.restore_json(bytes, cx);
        }
        let (taken, meta_changed) = self.apply_tachibk_restore(bytes)?;
        if meta_changed {
            self.apply_runtime_prefs();
            self.save_meta(cx);
        }
        self.save_soon(cx);
        cx.notify();
        Ok(taken)
    }
}
