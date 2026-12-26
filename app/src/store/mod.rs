//! What KuroYomi remembers between runs, backed by SQLite via a single-writer DB actor.

use gpui::Context;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod actor;
mod categories;
mod db;
mod history;
mod maintenance;
mod prefs;
mod queries;
mod tracks;
mod types;
#[cfg(test)]
mod tests;

pub use history::HistoryEntry;
#[cfg(test)]
pub(crate) use history::{clear_progress_for, restore_progress_entries};
pub use prefs::*;
pub use types::*;

#[derive(Serialize, Deserialize, Default, Clone)]
pub(super) struct Data {
    #[serde(default)]
    series: Vec<Series>,
    #[serde(default)]
    languages: std::collections::HashMap<String, Vec<String>>,
    #[serde(default)]
    sites: std::collections::HashMap<String, Vec<String>>,
    #[serde(default)]
    zoom: Option<f32>,
    #[serde(default)]
    solver_url: String,
    #[serde(default)]
    page_cache_mb: Option<u32>,
    #[serde(flatten)]
    prefs: Prefs,
    #[serde(default)]
    sync: crate::sync::Config,
    #[serde(default)]
    repos: Vec<crate::extensions::Repo>,
    #[serde(default)]
    categories: Vec<Category>,
    /// Categories were added, renamed or removed here since the last sync.
    #[serde(default)]
    categories_changed: bool,
    /// Deleted categories that have no uid, by name.
    #[serde(default)]
    deleted_categories: Vec<String>,
    /// Deletions still to send, by uid.
    #[serde(default)]
    deleted_category_uids: Vec<i64>,
    /// Tracker sign-ins, by Mihon's tracker id.
    #[serde(default)]
    trackers: std::collections::BTreeMap<i64, crate::track::Login>,
}

#[derive(Clone)]
pub enum SyncStatus {
    Idle,
    Syncing,
    Done(i64),
    Failed(String),
}

/// Tracks background persistence/delete threads (`keep_a_backup`, `undo-auto-delete`,
/// `downloads::delete`) so shutdown drains them before closing SQLite.
static BG_THREADS: std::sync::LazyLock<Mutex<Vec<std::thread::JoinHandle<()>>>> =
    std::sync::LazyLock::new(|| Mutex::new(Vec::new()));

pub fn spawn_bg(name: &'static str, f: impl FnOnce() + Send + 'static) {
    let handle = std::thread::Builder::new().name(name.into()).spawn(f);
    if let Ok(h) = handle {
        let mut guard = BG_THREADS.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|t| !t.is_finished());
        guard.push(h);
    }
}

pub fn drain_bg() {
    let handles = {
        let mut guard = BG_THREADS.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *guard)
    };
    for h in handles {
        let _ = h.join();
    }
}

pub struct Store {
    library_urls: std::cell::OnceCell<std::collections::HashMap<String, std::collections::HashSet<String>>>,
    path: PathBuf,
    db: actor::DbActor,
    history_undo_gen: u64,
    /// What was just removed from the library, for Undo, and when
    library_undo: Vec<Series>,
    library_undo_at: Instant,
    data: Data,
    saving: bool,
    dirty: bool,
    meta_dirty: bool,
    series_dirty_all: bool,
    dirty_series_keys: std::collections::HashSet<(String, String)>,
    library_gen: u64,
    pub sync_status: SyncStatus,
    /// Bumped whenever sync host/key changes so in-flight background sync runs cannot write stale state.
    sync_gen: u64,
    /// A sync was asked for while one was running
    pub(crate) sync_again: bool,
    /// The last tracker update that failed, shown on the series page.
    pub track_error: Option<String>,
    pub update: Option<crate::update::Update>,
    pub update_note: &'static str,
    history_undo: Vec<HistoryEntry>,
    history_events_undo: Vec<ReadEvent>,
    pending_read_event: Option<ReadEvent>,
    read_event_timer_armed: bool,
    overrides: HashMap<(String, String), SeriesOverride>,
    saved_searches: Vec<SavedSearch>,
}

fn remove_wal_files(db_path: &Path) {
    for suffix in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", db_path.display()));
    }
}

impl Store {
    /// Builds the database from a JSON copy of the library, and sets that file aside when it was the live one.
    fn rebuild_from(src: &Path, db_path: &Path, db: &mut db::Db, set_aside: bool) -> Option<Data> {
        let mut data = std::fs::read(src).ok().and_then(|b| {
            serde_json::from_slice::<Data>(&b)
                .map_err(|e| tracing::warn!(target: "store", "{}: {e}", src.display()))
                .ok()
        })?;
        Self::migrate_legacy_category_ids(&mut data);
        for s in &mut data.series {
            s.migrate_read_marks();
            s.seed_chapter_progress();
        }
        // Built beside the real file and moved in once complete, so a crash can't leave half a library.
        let staging = db_path.with_extension("db.new");
        let _ = std::fs::remove_file(&staging);
        remove_wal_files(&staging);
        let built = {
            let mut tmp = db::Db::new(staging.clone());
            let res = tmp.save(data.clone());
            tmp.checkpoint_and_close();
            res
        };
        remove_wal_files(&staging);
        if let Err(e) = built {
            let _ = std::fs::remove_file(&staging);
            tracing::error!(target: "store", "{}: {e}", staging.display());
            return Some(data);
        }
        db.checkpoint_and_close();
        remove_wal_files(db_path);
        if crate::fs_util::rename_retry(&staging, db_path).is_err() {
            let _ = std::fs::remove_file(&staging);
            return Some(data);
        }
        *db = db::Db::new(db_path.to_path_buf());
        match db.load() {
            Ok(Some(stored)) => {
                if set_aside {
                    let _ = crate::fs_util::rename_retry(src, &src.with_extension("json.pre-sqlite"));
                }
                Some(stored)
            }
            _ => Some(data),
        }
    }


    /// Puts the last good database back, atomically replacing the damaged file after clearing stale WAL/SHM files.
    fn restore_backup(db_path: &Path, db: &mut db::Db) -> Option<Data> {
        let backup = db_path.with_extension("db.bak");
        let tmp = db_path.with_extension("db.restore");
        let _ = std::fs::remove_file(&tmp);
        std::fs::copy(&backup, &tmp).ok()?;
        db.checkpoint_and_close();
        remove_wal_files(db_path);
        if crate::fs_util::rename_retry(&tmp, db_path).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return None;
        }
        *db = db::Db::new(db_path.to_path_buf());
        match db.load() {
            Ok(Some(data)) => {
                tracing::warn!(target: "store", "{} restored from {}", db_path.display(), backup.display());
                Some(data)
            }
            _ => {
                *db = db::Db::new(db_path.to_path_buf());
                let _ = std::fs::remove_file(db_path);
                remove_wal_files(db_path);
                None
            }
        }
    }

    /// With no usable database, takes the library from the first copy that reads: library.json, the last backup, the copy kept at the upgrade.
    fn recover(path: &Path, db_path: &Path, db: &mut db::Db) -> Data {
        Self::rebuild_from(path, db_path, db, true)
            .or_else(|| Self::restore_backup(db_path, db))
            .or_else(|| Self::rebuild_from(&path.with_extension("json.pre-sqlite"), db_path, db, false))
            .unwrap_or_default()
    }

    /// Keeps an unreadable database, and its write-ahead log so that is not applied to the next one.
    fn set_aside(db_path: &Path) {
        for (from, to) in [("db", "db.broken"), ("db-wal", "db.broken-wal"), ("db-shm", "db.broken-shm")] {
            let to = db_path.with_extension(to);
            let _ = std::fs::remove_file(&to);
            let _ = crate::fs_util::rename_retry(&db_path.with_extension(from), &to);
        }
    }

    /// A fresh copy of the database once per launch, so a bad one costs the last session and not the library.
    fn keep_a_backup(db_path: &Path) {
        let (from, to) = (db_path.to_path_buf(), db_path.with_extension("db.bak"));
        let run = move || {
            if let Err(e) = db::backup(&from, &to) {
                tracing::warn!(target: "store", "backup {}: {e}", to.display());
            }
        };
        if cfg!(test) {
            run();
        } else {
            spawn_bg("db-backup", run);
        }
    }

    /// Ask before `load`, which would set a newer library aside.
    pub fn too_new(path: &Path) -> bool {
        db::too_new(&path.with_extension("db"))
    }

    pub fn load(path: PathBuf) -> Self {
        let db_path = path.with_extension("db");
        let mut db = db::Db::new(db_path.clone());
        let mut opened_ok = true;
        let mut data: Data = match db.load_lazy_non_library() {
            Ok(Some(data)) => data,
            Ok(None) => Self::recover(&path, &db_path, &mut db),
            Err(e) => {
                let msg = format!("{}: {e}", db_path.display());
                tracing::error!(target: "store", "{msg}");
                crate::diag::record(1, "store", &msg);
                if db::is_corrupt_error(e.as_ref()) || (db_path.is_file() && db::file_looks_corrupt(&db_path)) {
                    db = db::Db::new(db_path.clone());
                    Self::set_aside(&db_path);
                    Self::recover(&path, &db_path, &mut db)
                } else {
                    // Never rename a healthy library.db to .broken on transient locks, IO/disk-full, or migration errors.
                    opened_ok = false;
                    db.mark_closed();
                    if !cfg!(test) {
                        crate::diag::show_error_dialog(
                            "KuroYomi could not open your library",
                            &format!("Your existing library file was left untouched.\n\n{msg}"),
                        );
                    }
                    Data::default()
                }
            }
        };
        if opened_ok && db_path.exists() {
            Self::keep_a_backup(&db_path);
        }
        for s in &mut data.series {
            if !s.chapters_loaded && !s.independent_chapters {
                let key = format!("{}\u{1}{}", s.source, s.url());
                if let Ok(ch) = db.load_chapters_for(&key) {
                    s.chapters = ch;
                    s.chapters_loaded = true;
                }
            }
            s.migrate_read_marks();
            s.seed_chapter_progress();
        }
        let overrides = db.load_overrides().unwrap_or_else(|e| {
            tracing::warn!(target: "store", "load_overrides: {e}");
            Default::default()
        });
        let saved_searches = db.load_saved_searches().unwrap_or_else(|e| {
            tracing::warn!(target: "store", "load_saved_searches: {e}");
            Default::default()
        });
        crate::net::set_redact_logs(!data.prefs.allow_unredacted_logs);
        crate::net::configure(
            &data.prefs.doh_provider,
            &data.prefs.doh_url,
            &data.prefs.proxy_url,
            data.prefs.use_native_certs,
            data.prefs.allow_insecure_http,
            &data.prefs.custom_user_agent,
        );
        crate::downloads::set_cbz_password(&data.prefs.cbz_password);
        crate::downloads::set_data_saver(data.prefs.data_saver, data.prefs.data_saver_quality);
        crate::diag::set_level(&data.prefs.log_level);
        crate::app_icon::configure(
            &data.prefs.app_icon_mode,
            &data.prefs.app_icon_shape,
            &data.prefs.app_icon_glyph,
            data.prefs.app_icon_fixed_accent,
        );
        Store {
            library_urls: Default::default(),
            history_undo_gen: 0,
            library_undo: vec![],
            library_undo_at: Instant::now(),
            path,
            db: actor::DbActor::spawn(db),
            data,
            saving: false,
            dirty: false,
            meta_dirty: false,
            series_dirty_all: false,
            dirty_series_keys: Default::default(),
            library_gen: 1,
            sync_gen: 0,
            sync_again: false,
            sync_status: SyncStatus::Idle,
            track_error: None,
            update: None,
            update_note: "",
            history_undo: vec![],
            history_events_undo: vec![],
            pending_read_event: None,
            read_event_timer_armed: false,
            overrides,
            saved_searches,
        }
    }


    pub fn update<T>(
        &mut self,
        source: &str,
        source_name: &str,
        manga: &Value,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Series) -> T,
    ) -> T {
        let url = manga["url"].as_str().unwrap_or_default();
        let existed = self.data.series.iter().position(|s| s.source == source && s.url() == url);
        let ix = match existed {
            Some(ix) => ix,
            None => {
                self.data.series.push(Series::new(source.into(), source_name.into(), manga.clone()));
                self.data.series.len() - 1
            }
        };
        if existed.is_some() && !self.data.series[ix].chapters_loaded {
            self.ensure_chapters_at(ix);
        }
        let was_saved = self.data.series[ix].in_library;
        let has_tracks = !self.data.series[ix].tracks.is_empty();
        let before = if has_tracks { self.data.series[ix].read_number() } else { 0. };
        let before_progress = self.data.series[ix].progress.clone();
        let old_list = self.data.series[ix].chapters.clone();
        let out = f(&mut self.data.series[ix]);
        let current = &self.data.series[ix];
        if current.in_library && !current.chapters.is_empty()
            && (!was_saved || !Arc::ptr_eq(&old_list, &current.chapters))
        {
            let key = LibraryOptions::series_key(source, url);
            let times = self.data.prefs.library_options.times.entry(key).or_default();
            times.checked = now_ms();
            if !was_saved || old_list.len() != current.chapters.len() ||
                !old_list.iter().zip(current.chapters.iter()).all(|(a, b)| a["url"] == b["url"])
            {
                times.fetched = times.checked;
            }
            self.meta_dirty = true;
        } else if was_saved && !current.in_library {
            self.data.prefs.library_options.times.remove(&LibraryOptions::series_key(source, url));
            self.meta_dirty = true;
        }
        let s = &mut self.data.series[ix];
        if was_saved != s.in_library || (s.in_library && s.url() != url) {
            self.library_urls.take();
        }
        if s.progress.as_ref().map(|p| (&p.chapter_url, p.page, p.at)) != before_progress.as_ref().map(|p| (&p.chapter_url, p.page, p.at))
            && let Some(p) = s.progress.clone()
        {
            s.set_progress(p);
        }
        let after_progress = s.progress.clone();
        let final_src = source.to_string();
        let final_url = s.url().to_string();
        let moved_tracks: Vec<Track> = if self.data.prefs.track_on_mark_read && has_tracks && !s.tracks.is_empty() {
            let after = s.read_number();
            if after > before {
                let now = now_ms();
                s.tracks.iter_mut().filter_map(|t| crate::track::advance(t, after, now).then(|| t.clone())).collect()
            } else {
                vec![]
            }
        } else {
            vec![]
        };
        let merged_keys = self.merged_target_keys();
        if !moved_tracks.is_empty() {
            let key = (final_src.clone(), final_url.clone());
            for t in moved_tracks {
                self.push_track(key.clone(), t, cx);
            }
        }
        if after_progress.is_some() && after_progress != before_progress {
            self.history_undo.clear();
            self.history_events_undo.clear();
            if !self.data.prefs.incognito && let Some(p) = &after_progress && !cfg!(test) {
                let next_ev = ReadEvent {
                    id: 0,
                    source: final_src.clone(),
                    url: final_url.clone(),
                    chapter_url: p.chapter_url.clone(),
                    chapter_name: p.chapter_name.clone(),
                    page: p.page,
                    pages: p.pages,
                    at: p.at,
                };
                if self.pending_read_event.as_ref().is_some_and(|prev| {
                    prev.source != next_ev.source || prev.url != next_ev.url || prev.chapter_url != next_ev.chapter_url
                }) {
                    self.flush_read_event();
                }
                self.pending_read_event = Some(next_ev);
                if !self.read_event_timer_armed {
                    self.read_event_timer_armed = true;
                    cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(Duration::from_secs(2)).await;
                        let _ = this.update(cx, |store, _| {
                            store.read_event_timer_armed = false;
                            store.flush_read_event();
                        });
                    })
                    .detach();
                }
            }
        }
        // Re-find index after push_track() because edit_series() may retain/reorder self.data.series.
        if let Some(cur_ix) = self.data.series.iter().position(|s| s.source == final_src && s.url() == final_url) {
            if !Self::keep_series(&self.data.series[cur_ix], &merged_keys) {
                self.data.series.remove(cur_ix);
                if existed.is_some() {
                    self.series_dirty_all = true;
                }
            } else if final_url != url {
                // Key changed in place: force full save so save_subset cannot orphan the old SQLite row.
                self.series_dirty_all = true;
            } else {
                self.dirty_series_keys.insert((final_src, final_url));
            }
        }
        self.save_soon(cx);
        cx.notify();
        out
    }

    fn merged_target_keys(&self) -> std::collections::HashSet<String> {
        self.data
            .prefs
            .library_options
            .merged_sources
            .values()
            .flatten()
            .map(|m| LibraryOptions::series_key(&m.source, &m.url))
            .collect()
    }

    fn keep_series(s: &Series, merged_keys: &std::collections::HashSet<String>) -> bool {
        s.kept() || merged_keys.contains(&LibraryOptions::series_key(&s.source, s.url()))
    }

    pub(crate) fn apply_series_edit<T>(&mut self, f: impl FnOnce(&mut Vec<Series>) -> T) -> T {
        let out = f(&mut self.data.series);
        let merged_keys = self.merged_target_keys();
        self.library_urls.take();
        self.data.series.retain(|s| Self::keep_series(s, &merged_keys));
        self.series_dirty_all = true;
        out
    }


    pub fn local_dir(&self) -> PathBuf {
        let raw = self.data.prefs.local_dir.trim();
        let resolved = crate::portable::resolve(raw);
        if raw.is_empty() || resolved.as_os_str().is_empty() {
            self.dir().join("local")
        } else {
            resolved
        }
    }

    pub fn backup_dir(&self) -> PathBuf {
        let raw = self.data.prefs.auto_backup_dir.trim();
        let resolved = crate::portable::resolve(raw);
        if raw.is_empty() || resolved.as_os_str().is_empty() {
            self.dir().join("backups")
        } else {
            resolved
        }
    }

    pub fn prepare_auto_backup_snapshot(&self) -> (crate::sync::BackupSnapshot, PathBuf, usize) {
        let snap = self.backup_snapshot();
        let dir = self.backup_dir();
        let keep = if self.data.prefs.auto_backup_count == 0 { 5 } else { self.data.prefs.auto_backup_count as usize };
        (snap, dir, keep)
    }

    pub fn write_auto_backup(bytes: Vec<u8>, dir: PathBuf, keep: usize) -> Result<PathBuf, String> {
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let secs = now_ms() / 1000;
        let dest = dir.join(format!("kuroyomi-{secs}.tachibk"));
        if let Err(e) = crate::fs_util::atomic_write(&dest, bytes) {
            return Err(format!("{}: {e}", dest.display()));
        }
        if let Ok(entries) = std::fs::read_dir(&dir) {
            let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| {
                    p.extension().is_some_and(|x| x == "tachibk")
                        && p.file_name().is_some_and(|n| {
                            let name = n.to_string_lossy();
                            name.starts_with("kuroyomi-") || name.starts_with("nanoyomi-plus-")
                        })
                })
                .filter_map(|p| std::fs::metadata(&p).ok()?.modified().ok().map(|m| (m, p)))
                .collect();
            files.sort_by_key(|a| std::cmp::Reverse(a.0));
            for (_, old) in files.into_iter().skip(keep) {
                let _ = std::fs::remove_file(old);
            }
        }
        Ok(dest)
    }


    pub fn dir(&self) -> std::path::PathBuf {
        self.path
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_default()
    }

    pub fn all_series(&self) -> &[Series] {
        &self.data.series
    }

    pub(crate) fn ensure_chapters_at(&mut self, ix: usize) {
        let Some(s) = self.data.series.get(ix) else { return };
        if s.chapters_loaded {
            return;
        }
        let key = format!("{}\u{1}{}", s.source, s.url());
        match self.db.load_chapters_writer(key) {
            Ok(ch) => {
                let s = &mut self.data.series[ix];
                s.chapters = ch;
                s.chapters_loaded = true;
                s.chapter_count = s.chapters.len();
                s.unread_count = s.stats().unread;
            }
            Err(e) => {
                tracing::warn!(target: "store", "ensure_chapters_at({}): {e}", s.url());
            }
        }
    }

    /// Lazily loads normalized chapters for one series if it was skipped at startup.
    pub fn ensure_chapters(&mut self, source: &str, url: &str) {
        if let Some(ix) = self.data.series.iter().position(|s| s.source == source && s.url() == url) {
            self.ensure_chapters_at(ix);
        }
    }

    /// Lazily loads normalized chapters for many `(source, url)` keys in O(K + S).
    pub(crate) fn ensure_chapters_for_keys(&mut self, keys: &[(String, String)]) {
        if keys.is_empty() || self.data.series.iter().all(|s| s.chapters_loaded) {
            return;
        }
        let mut index: HashMap<(String, String), usize> = HashMap::with_capacity(self.data.series.len());
        for (i, s) in self.data.series.iter().enumerate() {
            if !s.chapters_loaded {
                index.entry((s.source.clone(), s.url().to_string())).or_insert(i);
            }
        }
        for key in keys {
            if let Some(ix) = index.remove(key) {
                self.ensure_chapters_at(ix);
            }
        }
    }

    /// Returns a read-only handle for background backup reads (`chapters`, `read_events`, `reading_sessions`).
    pub(crate) fn backup_db_reader(&self) -> actor::DbActor {
        self.db.clone()
    }

    pub(crate) fn all_overrides(&self) -> &HashMap<(String, String), SeriesOverride> {
        &self.overrides
    }

    pub(crate) fn all_saved_searches(&self) -> &[SavedSearch] {
        &self.saved_searches
    }

    pub(crate) fn all_languages(&self) -> &HashMap<String, Vec<String>> {
        &self.data.languages
    }

    pub(crate) fn all_sites(&self) -> &HashMap<String, Vec<String>> {
        &self.data.sites
    }

    pub(crate) fn zoom_raw(&self) -> Option<f32> {
        self.data.zoom
    }

    pub(crate) fn page_cache_mb_raw(&self) -> Option<u32> {
        self.data.page_cache_mb
    }

    pub(crate) fn merge_repos(&mut self, incoming: Vec<crate::extensions::Repo>) -> bool {
        let mut changed = false;
        for mut r in incoming {
            let url = r.url.trim();
            if url.is_empty()
                || !(url.len() >= 8 && url[..8].eq_ignore_ascii_case("https://"))
                || url.contains("..")
                || url.chars().any(|c| c.is_whitespace() || c.is_control() || c == '\\')
                || (!r.key.is_empty() && (r.key.len() != 64 || !r.key.bytes().all(|b| b.is_ascii_hexdigit())))
            {
                tracing::warn!(target: "sync", "skipping invalid backup repo URL or signing key");
                continue;
            }
            if !self.data.repos.iter().any(|x| x.url.trim() == url) {
                r.url = url.to_string();
                self.data.repos.push(r);
                changed = true;
            }
        }
        changed
    }

    pub(crate) fn merge_string_list_map(dst: &mut HashMap<String, Vec<String>>, incoming: HashMap<String, Vec<String>>) -> bool {
        let mut changed = false;
        for (k, vals) in incoming {
            let entry = dst.entry(k).or_default();
            for v in vals {
                if !entry.contains(&v) {
                    entry.push(v);
                    changed = true;
                }
            }
        }
        changed
    }

    pub(crate) fn merge_languages(&mut self, incoming: HashMap<String, Vec<String>>) -> bool {
        Self::merge_string_list_map(&mut self.data.languages, incoming)
    }

    pub(crate) fn merge_sites(&mut self, incoming: HashMap<String, Vec<String>>) -> bool {
        Self::merge_string_list_map(&mut self.data.sites, incoming)
    }

    pub(crate) fn merge_override_entry(&mut self, source: &str, url: &str, donor: &SeriesOverride) {
        if donor.is_empty() {
            return;
        }
        let key = (source.to_string(), url.to_string());
        let mut merged = self.overrides.get(&key).cloned().unwrap_or_default();
        if merge_series_override_into(&mut merged, donor) && !merged.is_empty() {
            let db_key = format!("{source}\u{1}{url}");
            match self.db.set_override(db_key, merged.clone()) {
                Ok(()) => {
                    self.overrides.insert(key, merged);
                    self.library_gen = self.library_gen.wrapping_add(1);
                }
                Err(e) => tracing::warn!(target: "store", "merge_override_entry({source}, {url}): {e}"),
            }
        }
    }

    pub(crate) fn merge_saved_searches(&mut self, incoming: Vec<SavedSearch>) {
        for ss in incoming {
            if self.saved_searches.iter().any(|x| {
                x.source == ss.source && x.name == ss.name && x.query == ss.query && x.filters_json == ss.filters_json
            }) {
                continue;
            }
            match self.db.add_saved_search(ss.source.clone(), ss.name.clone(), ss.query.clone(), ss.filters_json.clone(), ss.created_at) {
                Ok(id) => {
                    self.saved_searches.push(SavedSearch { id, ..ss });
                }
                Err(e) => tracing::warn!(target: "store", "merge_saved_searches({}): {e}", ss.source),
            }
        }
    }

    pub(crate) fn merge_backup_history(&mut self, events: Vec<ReadEvent>, sessions: Vec<SessionStat>) {
        if !events.is_empty()
            && let Err(e) = self.db.merge_read_events(events)
        {
            tracing::warn!(target: "store", "merge_read_events: {e}");
        }
        if !sessions.is_empty()
            && let Err(e) = self.db.merge_sessions(sessions)
        {
            tracing::warn!(target: "store", "merge_sessions: {e}");
        }
    }

    pub(crate) fn set_meta_fields(&mut self, zoom: Option<f32>, solver_url: Option<String>, page_cache_mb: Option<u32>) -> bool {
        let mut changed = false;
        if let Some(z) = zoom && z.is_finite() && (0.5..=2.5).contains(&z) && self.data.zoom.is_none() {
            self.data.zoom = Some(z);
            changed = true;
        }
        if let Some(u) = solver_url && self.data.solver_url.is_empty() {
            let t = u.trim();
            let valid_http = (t.len() >= 7 && t[..7].eq_ignore_ascii_case("http://"))
                || (t.len() >= 8 && t[..8].eq_ignore_ascii_case("https://"));
            let has_userinfo = t
                .split_once("://")
                .map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or(rest).contains('@'))
                .unwrap_or(false);
            if valid_http && !has_userinfo && !t.contains(['?', '#']) && !t.chars().any(|c| c.is_whitespace() || c.is_control()) {
                self.data.solver_url = t.to_string();
                changed = true;
            }
        }
        if let Some(mb) = page_cache_mb && mb > 0 && self.data.page_cache_mb.is_none() {
            self.data.page_cache_mb = Some(mb.clamp(16, 65_536));
            changed = true;
        }
        changed
    }

    /// Lazily loads chapters for all unloaded series (e.g. before full sync).
    pub fn ensure_all_chapters(&mut self) {
        for ix in 0..self.data.series.len() {
            if !self.data.series[ix].chapters_loaded {
                self.ensure_chapters_at(ix);
            }
        }
    }

    /// Returns a series' chapters without mutating `Store`, loading from the RO connection on demand when lazy.
    pub fn chapters_of(&self, s: &Series) -> Arc<Vec<Value>> {
        if s.chapters_loaded {
            return s.chapters.clone();
        }
        let key = format!("{}\u{1}{}", s.source, s.url());
        self.db
            .chapters_of_ro(&key)
            .unwrap_or_else(|e| {
                tracing::warn!(target: "store", "chapters_of({}): {e}", s.url());
                s.chapters.clone()
            })
    }

    pub fn edit_series<T>(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Vec<Series>) -> T,
    ) -> T {
        let out = self.apply_series_edit(f);
        self.save_soon(cx);
        cx.notify();
        out
    }


    pub fn sync_config(&self) -> &crate::sync::Config {
        &self.data.sync
    }

    /// Removes cached `.pb` payloads (and the v1 pre-upload snapshot) for the previous sync account.
    pub(crate) fn purge_sync_cache(sync_dir: &Path) {
        for dir in [sync_dir.to_path_buf(), sync_dir.join("v1")] {
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("pb"))
                    && let Err(e) = std::fs::remove_file(&path)
                {
                    tracing::warn!(target: "sync", "remove stale {}: {e}", path.display());
                }
            }
        }
        let prev_v1 = sync_dir.join("v1-before-upload.bin");
        if prev_v1.is_file()
            && let Err(e) = std::fs::remove_file(&prev_v1)
        {
            tracing::warn!(target: "sync", "remove stale {}: {e}", prev_v1.display());
        }
    }

    pub(crate) fn sync_gen(&self) -> u64 {
        self.sync_gen
    }

    pub(crate) fn apply_sync_account(&mut self, host: &str, key: &str) -> bool {
        let (host, key) = (host.trim().trim_end_matches('/'), key.trim());
        if self.data.sync.host == host && self.data.sync.key == key {
            return false;
        }
        self.sync_gen = self.sync_gen.wrapping_add(1);
        self.data.sync.host = host.into();
        self.data.sync.key = key.into();
        self.data.sync.cursor = 0;
        self.data.sync.v1_etag.clear();
        Self::purge_sync_cache(&self.dir().join("sync"));
        self.apply_series_edit(|series| {
            series
                .iter_mut()
                .for_each(|s| (s.sync, s.sync1) = (None, None));
        });
        true
    }

    /// A new server or key starts over.
    pub fn set_sync_account(&mut self, host: &str, key: &str, cx: &mut Context<Self>) {
        if self.apply_sync_account(host, key) {
            self.save_meta(cx);
            cx.notify();
        }
    }

    pub fn set_v1_etag(&mut self, etag: String, cx: &mut Context<Self>) {
        self.data.sync.v1_etag = etag;
        self.save_meta(cx);
    }

    fn new_sync_device_id() -> String {
        let mut nonce = [0u8; 8];
        if getrandom::fill(&mut nonce).is_err() {
            let pid = std::process::id() as u64;
            nonce = (pid ^ (now_ms() as u64).rotate_left(17)).to_le_bytes();
        }
        format!("kuroyomi-{:x}-{:016x}", now_ms(), u64::from_le_bytes(nonce))
    }

    pub fn ensure_sync_device_id(&mut self, cx: &mut Context<Self>) -> String {
        if self.data.sync.device_id.is_empty() {
            self.data.sync.device_id = Self::new_sync_device_id();
            self.save_meta(cx);
        }
        self.data.sync.device_id.clone()
    }

    pub fn set_sync_cursor(&mut self, cursor: i64, cx: &mut Context<Self>) {
        self.data.sync.cursor = cursor;
        self.save_meta(cx);
    }

    pub fn start_sync(&mut self, cx: &mut Context<Self>) -> Option<crate::sync::Config> {
        let c = &mut self.data.sync;
        if c.host.is_empty() || c.key.is_empty() {
            return None;
        }
        if matches!(self.sync_status, SyncStatus::Syncing) {
            self.sync_again = true;
            return None;
        }
        if c.device_id.is_empty() {
            c.device_id = Self::new_sync_device_id();
            self.meta_dirty = true;
            self.save_meta(cx);
        }
        let cfg = self.data.sync.clone();
        self.sync_status = SyncStatus::Syncing;
        cx.notify();
        Some(cfg)
    }

    /// True when another sync was asked for in the meantime
    pub fn finish_sync(&mut self, result: Result<usize, String>, cx: &mut Context<Self>) -> bool {
        self.sync_status = match result {
            Ok(_) => SyncStatus::Done(now_ms()),
            Err(e) => SyncStatus::Failed(crate::webdav::redact_log(&e)),
        };
        cx.notify();
        std::mem::take(&mut self.sync_again)
    }


    pub fn library_gen(&self) -> u64 {
        self.library_gen
    }


    pub(crate) fn save_meta(&mut self, cx: &mut Context<Self>) {
        self.meta_dirty = true;
        if self.data.categories_changed {
            self.library_gen = self.library_gen.wrapping_add(1);
        }
        self.save_soon(cx);
    }

    fn clone_meta(&self) -> Data {
        Data {
            series: vec![],
            languages: self.data.languages.clone(),
            sites: self.data.sites.clone(),
            zoom: self.data.zoom,
            solver_url: self.data.solver_url.clone(),
            page_cache_mb: self.data.page_cache_mb,
            prefs: self.data.prefs.clone(),
            sync: self.data.sync.clone(),
            repos: self.data.repos.clone(),
            categories: self.data.categories.clone(),
            categories_changed: self.data.categories_changed,
            deleted_categories: self.data.deleted_categories.clone(),
            deleted_category_uids: self.data.deleted_category_uids.clone(),
            trackers: self.data.trackers.clone(),
        }
    }

    fn take_pending(&mut self) -> Option<(actor::SaveJob, PendingFlags)> {
        if !self.dirty {
            self.saving = false;
            return None;
        }
        self.dirty = false;
        let all = std::mem::take(&mut self.series_dirty_all);
        let meta_dirty = std::mem::take(&mut self.meta_dirty);
        let keys = std::mem::take(&mut self.dirty_series_keys);
        if !all && !meta_dirty && keys.is_empty() {
            self.saving = false;
            return None;
        }
        let flags = PendingFlags {
            all,
            meta_dirty,
            keys: keys.clone(),
        };
        let job = if all {
            actor::SaveJob::Full(self.data.clone())
        } else if keys.is_empty() {
            actor::SaveJob::Groups(self.clone_meta())
        } else {
            let mut unique = true;
            let mut missing = false;
            let mut subset = Vec::with_capacity(keys.len());
            for (src, url) in &keys {
                let mut matches = self.data.series.iter().enumerate().filter(|(_, x)| x.source == *src && x.url() == *url);
                if let Some((pos, item)) = matches.next() {
                    if matches.next().is_some() {
                        unique = false;
                        break;
                    }
                    subset.push((pos, item.clone()));
                } else {
                    missing = true;
                    break;
                }
            }
            if unique && !missing && subset.len() <= 128 {
                actor::SaveJob::Subset(meta_dirty.then(|| self.clone_meta()), subset)
            } else {
                actor::SaveJob::Full(self.data.clone())
            }
        };
        Some((job, flags))
    }

    fn restore_pending(&mut self, flags: PendingFlags) {
        self.dirty = true;
        self.series_dirty_all |= flags.all;
        self.meta_dirty |= flags.meta_dirty;
        self.dirty_series_keys.extend(flags.keys);
    }

    /// Flushes any coalesced reading-history event to the SQLite actor immediately.
    pub fn flush_read_event(&mut self) {
        if let Some(ev) = self.pending_read_event.take() {
            self.db.record_read_event(
                ev.source,
                ev.url,
                ev.chapter_url,
                ev.chapter_name,
                ev.page,
                ev.pages,
                ev.at,
            );
        }
    }

    /// Synchronously drains pending undo auto-deletes, background backup/delete threads, dirty state,
    /// and shuts down the DB writer actor after checkpointing `library.db`.
    /// Idempotent so both `on_app_quit` and `Drop` can call it.
    pub fn flush(&mut self) {
        self.flush_read_event();
        let dirs_to_delete = self.take_library_undo_deletes();
        if !dirs_to_delete.is_empty() {
            for (id, name, title) in dirs_to_delete {
                crate::downloads::delete_series_by_name(&id, &name, &title);
            }
        }
        drain_bg();
        if let Some((job, _)) = self.take_pending() {
            self.db.enqueue_save_noreply(job);
            self.saving = false;
        }
        self.db.shutdown();
    }

    pub(crate) fn save_soon(&mut self, cx: &mut Context<Self>) {
        if self.series_dirty_all || !self.dirty_series_keys.is_empty() {
            self.library_gen = self.library_gen.wrapping_add(1);
        }
        self.dirty = true;
        if self.saving {
            return;
        }
        self.saving = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let Ok(Some((done, flags))) = this.update(cx, |s, _| {
                    let (job, flags) = s.take_pending()?;
                    Some((s.db.enqueue_save(job), flags))
                }) else {
                    return;
                };
                // Await completion off the UI thread so edits during a slow write coalesce naturally.
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        done.recv().unwrap_or_else(|_| Err("database writer stopped".into()))
                    })
                    .await;
                let more = this
                    .update(cx, |s, _| {
                        if let Err(e) = res {
                            tracing::error!(target: "store", "save failed; restoring dirty flags: {e}");
                            s.restore_pending(flags);
                            s.saving = false;
                            return false;
                        }
                        if s.dirty {
                            true
                        } else {
                            s.saving = false;
                            false
                        }
                    })
                    .unwrap_or(false);
                if !more {
                    break;
                }
            }
        })
        .detach();
    }
}

struct PendingFlags {
    all: bool,
    meta_dirty: bool,
    keys: std::collections::HashSet<(String, String)>,
}

impl Drop for Store {
    fn drop(&mut self) {
        self.flush();
    }
}
