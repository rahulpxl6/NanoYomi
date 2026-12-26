//! The library on disk as SQLite, in typed tables. Only what extensions hand us stays opaque, as text: a series' manga details and chapter list.
//!
//! A field added to `Data`, `Series` or anything inside them has to be added here as well, or it is lost on restart.
//! The round trip test builds every struct without `..Default::default()`, so a new field stops it compiling until it is filled in, and then it fails until it is saved.

use super::{Category, ChapterProgress, Data, Progress, ReadEvent, ReaderPrefs, SavedSearch, Series, SeriesOverride, SessionStat, Track};
use crate::downloads::Format;
use crate::extensions::Repo;
use crate::sync::{Meta, Snapshot};
use crate::track::Login;
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, params};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

mod backup;
mod migrations;
mod schema;
mod series_io;
mod settings_io;
#[cfg(test)]
mod tests;

pub use backup::backup;
use migrations::prepare_current;
use schema::LATEST;
use series_io::{decode_chapter, series_hashes, write_chapters, write_series_delta};
use settings_io::{apply_settings, group_hashes, prune_preserved_secrets, write_group};

pub(super) type Res<T> = Result<T, Box<dyn std::error::Error>>;
pub(super) type Chapters = Arc<Vec<Value>>;

/// Per-section in-process hashes so a save only diffs the child tables that actually changed
/// and hot progress writes never touch `sync`/`sync1` snapshots or unrelated marks.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct SeriesHashes {
    core: u64,
    hidden: u64,
    chapter_progress: u64,
    reader: u64,
    live_marks: u64,
    live_bookmarks: u64,
    live_categories: u64,
    live_tracks: u64,
    sync: u64,
    sync1: u64,
}

/// What a series row looks like on disk, so a save can skip what hasn't changed.
pub(super) struct Saved {
    id: i64,
    pos: usize,
    hashes: SeriesHashes,
    /// `None` when chapters were lazily skipped and must not be overwritten on save.
    chapters: Option<Chapters>,
}

#[derive(Clone, Copy)]
pub(super) enum LoadMode {
    All,
    LazyNonLibrary,
    #[cfg(test)]
    LazyAll,
}

pub struct Db {
    path: PathBuf,
    conn: Option<Connection>,
    closed: bool,
    series: HashMap<String, Saved>,
    groups: HashMap<&'static str, u64>,
    preserved_secrets: HashMap<String, String>,
}

/// A row key per series, counting repeats so two with the same source and url, or none, both survive.
pub(super) fn keys(series: &[Series]) -> Vec<String> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    series
        .iter()
        .map(|s| {
            let base = format!("{}\u{1}{}", s.source, s.url());
            let n = seen.entry(base.clone()).or_insert(0);
            *n += 1;
            if *n == 1 { base } else { format!("{base}\u{1}{n}") }
        })
        .collect()
}

struct Part<'a> {
    marks: &'a mut BTreeMap<String, bool>,
    bookmarks: &'a mut BTreeSet<String>,
    categories: &'a mut Vec<i64>,
    tracks: &'a mut Vec<Track>,
}

fn part(s: &mut Series, kind: i64) -> Option<Part<'_>> {
    match kind {
        0 => Some(Part { marks: &mut s.marks, bookmarks: &mut s.bookmarks, categories: &mut s.categories, tracks: &mut s.tracks }),
        1 | 2 => {
            let m = if kind == 1 { s.sync.as_mut() } else { s.sync1.as_mut() }?;
            Some(Part { marks: &mut m.sent.marks, bookmarks: &mut m.sent.bookmarks, categories: &mut m.sent.categories, tracks: &mut m.sent.tracks })
        }
        _ => None,
    }
}


/// Opens a dedicated read-only WAL-compatible connection for non-blocking async queries.
pub fn open_readonly(path: &Path) -> Res<Connection> {
    let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.busy_timeout(Duration::from_millis(5000))?;
    conn.pragma_update(None, "query_only", "ON")?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    Ok(conn)
}

pub fn load_chapters_conn(conn: &Connection, key: &str) -> Res<Chapters> {
    let series_id: i64 = conn.query_row("SELECT id FROM series WHERE key = ?1", [key], |r| r.get(0))?;
    let mut stmt = conn.prepare_cached(
        "SELECT url, name, chapter_number, scanlator, date_upload, memo, extra
         FROM chapters WHERE series_id = ?1 ORDER BY pos",
    )?;
    let rows = stmt.query_map([series_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, Option<f64>>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, Option<i64>>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, Option<String>>(6)?,
        ))
    })?;
    let mut list = Vec::new();
    for row in rows {
        let (url, name, num, scanlator, date, memo, extra) = row?;
        list.push(decode_chapter(url, name, num, scanlator, date, memo, extra)?);
    }
    Ok(Arc::new(list))
}

pub fn read_events_conn(conn: &Connection, limit: usize) -> Res<Vec<ReadEvent>> {
    let sql_limit = if limit == usize::MAX {
        -1i64
    } else {
        limit.min(i64::MAX as usize) as i64
    };
    let rows = conn
        .prepare_cached("SELECT id, source, url, chapter_url, chapter_name, page, pages, at FROM read_events ORDER BY at DESC LIMIT ?1")?
        .query_map(params![sql_limit], |r| {
            Ok(ReadEvent {
                id: r.get(0)?,
                source: r.get(1)?,
                url: r.get(2)?,
                chapter_url: r.get(3)?,
                chapter_name: r.get(4)?,
                page: r.get::<_, i64>(5)?.max(0) as usize,
                pages: r.get::<_, i64>(6)?.max(0) as usize,
                at: r.get(7)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn session_stats_conn(conn: &Connection) -> Res<Vec<SessionStat>> {
    let rows = conn
        .prepare_cached("SELECT day, series_key, seconds, pages, chapters FROM reading_sessions ORDER BY day DESC")?
        .query_map([], |r| {
            Ok(SessionStat {
                day: r.get(0)?,
                series_key: r.get(1)?,
                seconds: r.get::<_, i64>(2)?.max(0) as u64,
                pages: r.get::<_, i64>(3)?.max(0) as u64,
                chapters: r.get::<_, i64>(4)?.max(0) as u64,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub(super) fn is_corrupt_error(err: &(dyn std::error::Error + 'static)) -> bool {
    if let Some(sql_err) = err.downcast_ref::<rusqlite::Error>()
        && matches!(
            sql_err,
            rusqlite::Error::SqliteFailure(e, _)
                if matches!(e.code, rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase)
        )
    {
        return true;
    }
    err.to_string().contains("database integrity check failed")
}

pub(super) fn file_looks_corrupt(path: &Path) -> bool {
    let Ok(conn) = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return false;
    };
    let _ = conn.busy_timeout(Duration::from_millis(500));
    match conn.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0)) {
        Ok(verdict) => verdict != "ok",
        Err(e) => is_corrupt_error(&e),
    }
}

/// Whether a newer Nano wrote this library, so this one can't read it. Opens read-only.
pub fn too_new(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    let Ok(conn) = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return false;
    };
    let _ = conn.busy_timeout(Duration::from_secs(5));
    conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
        .is_ok_and(|v| v > LATEST)
}

impl Db {
    pub fn new(path: PathBuf) -> Self {
        Db { path, conn: None, closed: false, series: HashMap::new(), groups: HashMap::new(), preserved_secrets: HashMap::new() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn exists(&self) -> bool {
        self.path.exists()
    }

    /// Checkpoints the WAL into the main database file and drops the connection handle permanently,
    /// preventing late detached saves from reopening `library.db` during shutdown.
    pub fn checkpoint_and_close(&mut self) {
        self.closed = true;
        if let Some(conn) = self.conn.take() {
            let _ = conn.execute_batch("PRAGMA optimize; PRAGMA wal_checkpoint(TRUNCATE);");
        }
    }

    /// Marks this handle closed without touching disk (e.g. after a transient open error so healthy data is never overwritten).
    pub(super) fn mark_closed(&mut self) {
        self.closed = true;
        self.conn = None;
    }

    fn open(&mut self) -> Res<&mut Connection> {
        if self.closed {
            return Err("database is closed for shutdown".into());
        }
        if self.conn.is_none() {
            let existed = self.path.is_file() && std::fs::metadata(&self.path).is_ok_and(|m| m.len() > 0);
            let mut conn = Connection::open(&self.path)?;
            conn.busy_timeout(Duration::from_millis(5000))?;
            // Check integrity before `journal_mode = WAL` can mutate page 1 of a subtly corrupt file.
            if existed {
                let verdict: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
                if verdict != "ok" {
                    return Err(format!("database integrity check failed: {verdict}").into());
                }
            }
            // Must run before `journal_mode = WAL`, which writes page 1 and locks in auto_vacuum = 0.
            if !existed {
                conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
            }
            let _: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
            conn.pragma_update(None, "synchronous", "NORMAL")?;
            conn.pragma_update(None, "foreign_keys", "ON")?;
            conn.pragma_update(None, "cache_size", -16384i64)?;
            conn.pragma_update(None, "temp_store", "MEMORY")?;
            conn.pragma_update(None, "journal_size_limit", 67_108_864i64)?;
            prepare_current(&mut conn, Some(&self.path))?;
            self.conn = Some(conn);
        }
        Ok(self.conn.as_mut().unwrap())
    }

    /// Reads everything back including all normalized chapters, or None when there is no database yet.
    pub fn load(&mut self) -> Res<Option<Data>> {
        self.load_with_mode(LoadMode::All)
    }

    /// Reads metadata and library series chapters eagerly while skipping non-library chapters until opened.
    pub fn load_lazy_non_library(&mut self) -> Res<Option<Data>> {
        self.load_with_mode(LoadMode::LazyNonLibrary)
    }

    /// Reads series metadata and materialized counts without loading any chapters rows.
    #[cfg(test)]
    pub fn load_lazy(&mut self) -> Res<Option<Data>> {
        self.load_with_mode(LoadMode::LazyAll)
    }

    /// Loads normalized chapters for one series on demand and records the `Arc` in `self.series` so re-save is a no-op.
    pub fn load_chapters_for(&mut self, key: &str) -> Res<Chapters> {
        let cached_id = self.series.get(key).map(|s| s.id);
        let arc = {
            let conn = self.open()?;
            let series_id = match cached_id {
                Some(id) => id,
                None => conn.query_row("SELECT id FROM series WHERE key = ?1", [key], |r| r.get::<_, i64>(0))?,
            };
            let mut stmt = conn.prepare_cached(
                "SELECT url, name, chapter_number, scanlator, date_upload, memo, extra
                 FROM chapters WHERE series_id = ?1 ORDER BY pos",
            )?;
            let rows = stmt.query_map([series_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<f64>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                ))
            })?;
            let mut list = Vec::new();
            for row in rows {
                let (url, name, num, scanlator, date, memo, extra) = row?;
                list.push(decode_chapter(url, name, num, scanlator, date, memo, extra)?);
            }
            Arc::new(list)
        };
        if let Some(saved) = self.series.get_mut(key) {
            saved.chapters = Some(arc.clone());
        }
        Ok(arc)
    }

    fn load_with_mode(&mut self, mode: LoadMode) -> Res<Option<Data>> {
        if !self.exists() {
            return Ok(None);
        }
        let conn = self.open()?;
        let mut data = Data::default();
        let mut hashes = HashMap::new();
        let mut preserved = HashMap::new();
        {
            let scalars: HashMap<String, Sql> = conn.prepare("SELECT key, value FROM settings")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
            let items: Vec<(String, String, Sql)> = conn.prepare("SELECT key, sub, value FROM setting_items ORDER BY key, sub, pos")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<Result<_, _>>()?;
            let fonts: Vec<(String, String)> = conn.prepare("SELECT key, value FROM fonts")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
            apply_settings(&mut data, scalars, items, fonts, &mut preserved);
            data.repos = conn.prepare("SELECT url, name, key FROM repos ORDER BY pos")?.query_map([], |r| Ok(Repo { url: r.get(0)?, name: r.get(1)?, key: r.get(2)? }))?.collect::<Result<_, _>>()?;
            data.categories = conn
                .prepare("SELECT id, name, sort, flags, uid, version, modified FROM categories ORDER BY pos")?
                .query_map([], |r| Ok(Category {id: r.get(0)?, name: r.get(1)?, order: r.get(2)?, flags: r.get(3)?, uid: r.get(4)?, version: r.get(5)?, modified: r.get(6)? }))?
                .collect::<Result<_, _>>()?;
            let tracker_rows: Vec<(i64, String, String, i64, String, i64, String)> = conn
                .prepare("SELECT tracker, access, refresh, expires, user, user_id, score_format FROM trackers")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)))?
                .collect::<Result<_, _>>()?;
            for (id, raw_access, raw_refresh, expires, user, user_id, score_format) in tracker_rows {
                let access = match crate::security::unprotect_secret_checked(&raw_access) {
                    Ok(plain) => plain,
                    Err(err) => {
                        crate::diag::record(1, "security", &format!("Could not decrypt tracker {id} access token: {err}; preserving encrypted value in DB."));
                        preserved.insert(format!("tracker:{id}:access"), raw_access);
                        String::new()
                    }
                };
                let refresh = match crate::security::unprotect_secret_checked(&raw_refresh) {
                    Ok(plain) => plain,
                    Err(err) => {
                        crate::diag::record(1, "security", &format!("Could not decrypt tracker {id} refresh token: {err}; preserving encrypted value in DB."));
                        preserved.insert(format!("tracker:{id}:refresh"), raw_refresh);
                        String::new()
                    }
                };
                data.trackers.insert(id, Login { access, refresh, expires, user, user_id, score_format });
            }
            for (group, h) in group_hashes(&data) {
                hashes.insert(group, h);
            }
        }
        let mut keys: Vec<String> = vec![];
        let mut ids: Vec<i64> = vec![];
        {
            let mut stmt = conn.prepare(
                "SELECT id, key, source, source_name, manga, in_library, added_at, scanlators_chosen, independent_chapters, history_cleared_at,
                        read_url, read_name, read_page, read_pages, read_at, chapter_count, unread_count
                 FROM series ORDER BY pos",
            )?;
            let rows = stmt.query_map([], |r| {
                let mut s = Series::new(r.get(2)?, r.get(3)?, Value::Null);
                s.in_library = r.get(5)?;
                s.added_at = r.get(6)?;
                s.scanlators_chosen = r.get(7)?;
                s.independent_chapters = r.get(8)?;
                s.history_cleared_at = r.get(9)?;
                if let Some(chapter_url) = r.get::<_, Option<String>>(10)? {
                    s.progress = Some(Progress {
                        chapter_url,
                        chapter_name: r.get(11)?,
                        page: r.get::<_, i64>(12)?.max(0) as usize,
                        pages: r.get::<_, i64>(13)?.max(0) as usize,
                        at: r.get(14)?,
                    });
                }
                s.chapter_count = r.get::<_, i64>(15)?.max(0) as usize;
                s.unread_count = r.get::<_, i64>(16)?.max(0) as usize;
                s.chapters_loaded = match mode {
                    LoadMode::All => true,
                    LoadMode::LazyNonLibrary => s.in_library,
                    #[cfg(test)]
                    LoadMode::LazyAll => false,
                };
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(4)?, s))
            })?;
            for row in rows {
                let (id, key, manga, mut s) = row?;
                s.manga = serde_json::from_str(&manga)?;
                ids.push(id);
                keys.push(key);
                data.series.push(s);
            }
        }
        let index: HashMap<i64, usize> = ids.iter().enumerate().map(|(i, &id)| (id, i)).collect();
        match mode {
            #[cfg(test)]
            LoadMode::LazyAll => {}
            LoadMode::All | LoadMode::LazyNonLibrary => {
                let sql = if matches!(mode, LoadMode::All) {
                    "SELECT series_id, url, name, chapter_number, scanlator, date_upload, memo, extra FROM chapters ORDER BY series_id, pos"
                } else {
                    "SELECT c.series_id, c.url, c.name, c.chapter_number, c.scanlator, c.date_upload, c.memo, c.extra
                     FROM chapters c JOIN series s ON s.id = c.series_id WHERE s.in_library != 0 ORDER BY c.series_id, c.pos"
                };
                let mut grouped: HashMap<i64, Vec<Value>> = HashMap::new();
                for row in conn.prepare(sql)?.query_map([], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<f64>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<i64>>(5)?,
                        r.get::<_, Option<String>>(6)?,
                        r.get::<_, Option<String>>(7)?,
                    ))
                })? {
                    let (sid, url, name, num, scanlator, date, memo, extra) = row?;
                    if index.contains_key(&sid) {
                        grouped.entry(sid).or_default().push(decode_chapter(url, name, num, scanlator, date, memo, extra)?);
                    }
                }
                for (sid, list) in grouped {
                    if let Some(&i) = index.get(&sid) {
                        data.series[i].chapters = Arc::new(list);
                    }
                }
            }
        }
        for row in conn.prepare("SELECT series_id, pos, name FROM hidden_scanlators ORDER BY series_id, pos")?.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(2)?)))? {
            let (sid, name) = row?;
            if let Some(&i) = index.get(&sid) {
                data.series[i].hidden_scanlators.push(name);
            }
        }
        for row in conn.prepare("SELECT series_id, kind, in_library, read_url, read_page, read_at FROM sent")?.query_map([], |r| {
            let progress = match r.get::<_, Option<String>>(3)? {
                Some(url) => Some((url, r.get::<_, i64>(4)?.max(0) as usize, r.get::<_, i64>(5)?)),
                None => None,
            };
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, Snapshot { in_library: r.get(2)?, progress, ..Default::default() }))
        })? {
            let (sid, kind, snapshot) = row?;
            if let Some(&i) = index.get(&sid) {
                let s = &mut data.series[i];
                match kind {
                    1 => s.sync = Some(Meta { sent: snapshot }),
                    2 => s.sync1 = Some(Meta { sent: snapshot }),
                    _ => {}
                }
            }
        }
        for row in conn.prepare("SELECT series_id, kind, chapter, read FROM marks")?.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, bool>(3)?)))? {
            let (sid, kind, chapter, read) = row?;
            if let Some(p) = index.get(&sid).and_then(|&i| part(&mut data.series[i], kind)) {
                p.marks.insert(chapter, read);
            }
        }
        for row in conn.prepare("SELECT series_id, kind, chapter FROM bookmarks")?.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)))? {
            let (sid, kind, chapter) = row?;
            if let Some(p) = index.get(&sid).and_then(|&i| part(&mut data.series[i], kind)) {
                p.bookmarks.insert(chapter);
            }
        }
        for row in conn.prepare("SELECT series_id, chapter, page, pages FROM chapter_progress")?.query_map([], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?))
        })? {
            let (sid, chapter, page, pages) = row?;
            if let Some(&i) = index.get(&sid) {
                data.series[i].chapter_progress.insert(chapter, ChapterProgress { page: page.max(0) as usize, pages: pages.max(0) as usize });
            }
        }
        for row in conn.prepare("SELECT series_id, kind, category FROM series_categories ORDER BY series_id, kind, pos")?.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))? {
            let (sid, kind, category) = row?;
            if let Some(p) = index.get(&sid).and_then(|&i| part(&mut data.series[i], kind)) {
                p.categories.push(category);
            }
        }
        for row in conn.prepare("SELECT series_id, kind, category FROM sent_categories ORDER BY series_id, kind, pos")?.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))? {
            let (sid, kind, category) = row?;
            if let Some(p) = index.get(&sid).and_then(|&i| part(&mut data.series[i], kind)) {
                p.categories.push(category);
            }
        }
        for row in conn.prepare("SELECT series_id, kind, category_order FROM sent_category_orders ORDER BY series_id, kind, pos")?.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?,)))? {
            let (sid, kind, category_order) = row?;

            if let Some(&i) = index.get(&sid) {
                let s = &mut data.series[i];

                let snapshot = match kind {
                    1 => s.sync.as_mut().map(|m| &mut m.sent),
                    2 => s.sync1.as_mut().map(|m| &mut m.sent),
                    _ => None,
                };

                if let Some(snapshot) = snapshot {
                    snapshot.category_orders.push(category_order);
                }
            }
        }
        for row in conn
            .prepare("SELECT series_id, kind, tracker, library_id, media_id, url, title, last_read, total, score, status, started, finished, private FROM tracks ORDER BY series_id, kind, pos")?
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    Track {
                        tracker: r.get(2)?,
                        library_id: r.get(3)?,
                        media_id: r.get(4)?,
                        url: r.get(5)?,
                        title: r.get(6)?,
                        last_read: r.get::<_, f64>(7)? as f32,
                        total: r.get(8)?,
                        score: r.get::<_, f64>(9)? as f32,
                        status: r.get(10)?,
                        started: r.get(11)?,
                        finished: r.get(12)?,
                        private: r.get(13)?,
                    },
                ))
            })?
        {
            let (sid, kind, t) = row?;
            if let Some(p) = index.get(&sid).and_then(|&i| part(&mut data.series[i], kind)) {
                p.tracks.push(t);
            }
        }
        for row in conn
            .prepare(
                "SELECT series_id, mode, double_page, shift_pages, page_gap, bg, scale, column_w,
                        crop_borders, split_wide, side_padding, warm_strength, page_layout, rotate_wide, zoom
                 FROM reader_prefs",
            )?
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    ReaderPrefs {
                        mode: r.get(1)?,
                        double_page: r.get::<_, Option<i64>>(2)?.map(|v| v != 0),
                        shift_pages: r.get::<_, Option<i64>>(3)?.map(|v| v != 0),
                        page_gap: r.get::<_, Option<i64>>(4)?.map(|v| v.max(0) as u32),
                        bg: r.get(5)?,
                        scale: r.get(6)?,
                        column_w: r.get::<_, Option<i64>>(7)?.map(|v| v.max(0) as u32),
                        crop_borders: r.get::<_, Option<i64>>(8)?.map(|v| v != 0),
                        split_wide: r.get::<_, Option<i64>>(9)?.map(|v| v != 0),
                        side_padding: r.get::<_, Option<i64>>(10)?.map(|v| v.max(0) as u32),
                        warm_strength: r.get::<_, Option<i64>>(11)?.map(|v| v.max(0) as u32),
                        page_layout: r.get(12)?,
                        rotate_wide: r.get::<_, Option<i64>>(13)?.map(|v| v != 0),
                        zoom: r.get::<_, Option<f64>>(14)?.map(|v| v as f32).filter(|v| v.is_finite()),
                    },
                ))
            })?
        {
            let (sid, rp) = row?;
            if let Some(&i) = index.get(&sid) {
                data.series[i].reader = Some(rp);
            }
        }
        let mut saved = HashMap::new();
        for (pos, ((&id, key), s)) in ids.iter().zip(keys.iter()).zip(data.series.iter()).enumerate() {
            saved.insert(key.clone(), Saved { id, pos, hashes: series_hashes(s), chapters: s.chapters_loaded.then(|| s.chapters.clone()) });
        }
        self.groups = hashes;
        self.series = saved;
        self.preserved_secrets = preserved;
        Ok(Some(data))
    }

    /// Writes what changed since the last save and answers how many rows that took.
    pub fn save(&mut self, mut data: Data) -> Res<usize> {
        let series = std::mem::take(&mut data.series);
        let keys = keys(&series);
        let hashes: Vec<SeriesHashes> = series.iter().map(series_hashes).collect();
        let groups = group_hashes(&data);
        let (old_series, old_groups) = (std::mem::take(&mut self.series), std::mem::take(&mut self.groups));
        match self.write(&data, &groups, &series, &keys, &hashes, &old_series, &old_groups) {
            Ok((writes, next_series)) => {
                self.series = next_series;
                self.groups = groups.into_iter().collect();
                Ok(writes)
            }
            Err(e) => {
                // The transaction rolled back, so disk still matches what it was before.
                self.series = old_series;
                self.groups = old_groups;
                Err(e)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn write(
        &mut self,
        data: &Data,
        groups: &[(&'static str, u64); 4],
        series: &[Series],
        keys: &[String],
        hashes: &[SeriesHashes],
        old_series: &HashMap<String, Saved>,
        old_groups: &HashMap<&'static str, u64>,
    ) -> Res<(usize, HashMap<String, Saved>)> {
        self.open()?;
        let conn = self.conn.as_mut().unwrap();
        let tx = conn.transaction()?;
        let mut writes = 0;
        for (group, h) in groups {
            if old_groups.get(group) != Some(h) {
                write_group(&tx, group, data, &self.preserved_secrets)?;
                writes += 1;
            }
        }
        let mut next_series = HashMap::with_capacity(series.len());
        {
            let mut upd_counts = tx.prepare_cached(
                "UPDATE series SET chapter_count = ?2, unread_count = ?3 WHERE id = ?1 AND (chapter_count != ?2 OR unread_count != ?3)",
            )?;
            for (pos, ((s, key), &new_h)) in series.iter().zip(keys).zip(hashes).enumerate() {
                let old = old_series.get(key);
                let (series_id, row_changed) = write_series_delta(&tx, key, pos, s, &new_h, old)?;
                if row_changed {
                    writes += 1;
                }
                let ch_changed = s.chapters_loaded
                    && match old {
                        Some(o) => match o.chapters.as_ref() {
                            Some(old_ch) => !Arc::ptr_eq(old_ch, &s.chapters),
                            None => true,
                        },
                        None => !s.chapters.is_empty(),
                    };
                if ch_changed {
                    write_chapters(&tx, series_id, &s.chapters)?;
                    upd_counts.execute(params![series_id, s.chapters.len() as i64, s.stats().unread as i64])?;
                    writes += 1;
                }
                let saved_ch = if s.chapters_loaded {
                    Some(s.chapters.clone())
                } else {
                    old.and_then(|o| o.chapters.clone())
                };
                next_series.insert(key.clone(), Saved { id: series_id, pos, hashes: new_h, chapters: saved_ch });
            }
        }
        let gone: Vec<i64> = old_series.iter().filter(|(k, _)| !next_series.contains_key(*k)).map(|(_, o)| o.id).collect();
        for sid in gone {
            tx.execute("DELETE FROM series WHERE id = ?1", params![sid])?;
            writes += 1;
        }
        tx.commit()?;
        prune_preserved_secrets(&mut self.preserved_secrets, data, groups.iter().map(|(g, _)| *g));
        Ok((writes, next_series))
    }

    /// Saves only changed settings/repos/categories/trackers without cloning or hashing series.
    pub fn save_groups(&mut self, meta: &Data) -> Res<usize> {
        let groups = group_hashes(meta);
        self.open()?;
        let old_groups = std::mem::take(&mut self.groups);
        let conn = self.conn.as_mut().unwrap();
        let res = (|| -> Res<usize> {
            let tx = conn.transaction()?;
            let mut writes = 0;
            for (group, h) in &groups {
                if old_groups.get(group) != Some(h) {
                    write_group(&tx, group, meta, &self.preserved_secrets)?;
                    writes += 1;
                }
            }
            tx.commit()?;
            Ok(writes)
        })();
        match res {
            Ok(writes) => {
                prune_preserved_secrets(&mut self.preserved_secrets, meta, groups.iter().map(|(g, _)| *g));
                self.groups = groups.into_iter().collect();
                Ok(writes)
            }
            Err(e) => {
                self.groups = old_groups;
                Err(e)
            }
        }
    }

    /// Saves only changed metadata groups and a subset of uniquely keyed series rows.
    pub fn save_subset(&mut self, meta: Option<&Data>, mut changed: Vec<(usize, Series)>) -> Res<usize> {
        let groups = meta.map(group_hashes);
        let mut updates: Vec<(usize, String, SeriesHashes, Series)> = Vec::with_capacity(changed.len());
        for (pos, s) in changed.drain(..) {
            let key = format!("{}\u{1}{}", s.source, s.url());
            let new_h = series_hashes(&s);
            updates.push((pos, key, new_h, s));
        }
        self.open()?;
        let old_groups = std::mem::take(&mut self.groups);
        let old_series = std::mem::take(&mut self.series);
        let conn = self.conn.as_mut().unwrap();
        let res = (|| -> Res<(usize, Vec<(String, Saved)>)> {
            let tx = conn.transaction()?;
            let mut writes = 0;
            if let (Some(data), Some(groups)) = (meta, &groups) {
                for (group, h) in groups {
                    if old_groups.get(group) != Some(h) {
                        write_group(&tx, group, data, &self.preserved_secrets)?;
                        writes += 1;
                    }
                }
            }
            let mut saved_entries = Vec::with_capacity(updates.len());
            {
                let mut upd_counts = tx.prepare_cached(
                    "UPDATE series SET chapter_count = ?2, unread_count = ?3 WHERE id = ?1 AND (chapter_count != ?2 OR unread_count != ?3)",
                )?;
                for (pos, key, new_h, s) in &updates {
                    let old = old_series.get(key);
                    let (series_id, row_changed) = write_series_delta(&tx, key, *pos, s, new_h, old)?;
                    if row_changed {
                        writes += 1;
                    }
                    let ch_changed = s.chapters_loaded
                        && match old {
                            Some(o) => match o.chapters.as_ref() {
                                Some(old_ch) => !Arc::ptr_eq(old_ch, &s.chapters),
                                None => true,
                            },
                            None => !s.chapters.is_empty(),
                        };
                    if ch_changed {
                        write_chapters(&tx, series_id, &s.chapters)?;
                        upd_counts.execute(params![series_id, s.chapters.len() as i64, s.stats().unread as i64])?;
                        writes += 1;
                    }
                    let saved_ch = if s.chapters_loaded {
                        Some(s.chapters.clone())
                    } else {
                        old.and_then(|o| o.chapters.clone())
                    };
                    saved_entries.push((key.clone(), Saved { id: series_id, pos: *pos, hashes: *new_h, chapters: saved_ch }));
                }
            }
            tx.commit()?;
            Ok((writes, saved_entries))
        })();
        self.series = old_series;
        match res {
            Ok((writes, saved_entries)) => {
                if let (Some(data), Some(groups)) = (meta, &groups) {
                    prune_preserved_secrets(&mut self.preserved_secrets, data, groups.iter().map(|(g, _)| *g));
                    self.groups = groups.iter().copied().collect();
                } else {
                    self.groups = old_groups;
                }
                for (k, v) in saved_entries {
                    self.series.insert(k, v);
                }
                Ok(writes)
            }
            Err(e) => {
                self.groups = old_groups;
                Err(e)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_read_event(&mut self, source: &str, url: &str, chapter_url: &str, chapter_name: &str, page: usize, pages: usize, at: i64) -> Res<()> {
        let conn = self.open()?;
        // Collapse consecutive updates to the same chapter on the same day into one log row.
        let latest: Option<(i64, String, String, String, i64)> = conn
            .query_row(
                "SELECT id, source, url, chapter_url, at FROM read_events ORDER BY at DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .ok();
        let day = crate::manga::ymd(at);
        match latest {
            Some((id, ls, lu, lc, lat)) if ls == source && lu == url && lc == chapter_url && crate::manga::ymd(lat) == day => {
                conn.execute(
                    "UPDATE read_events SET chapter_name = ?1, page = ?2, pages = ?3, at = ?4 WHERE id = ?5",
                    params![chapter_name, page as i64, pages as i64, at, id],
                )?;
            }
            _ => {
                conn.execute(
                    "INSERT INTO read_events(source, url, chapter_url, chapter_name, page, pages, at) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![source, url, chapter_url, chapter_name, page as i64, pages as i64, at],
                )?;
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn read_events(&mut self, limit: usize) -> Res<Vec<ReadEvent>> {
        if !self.exists() {
            return Ok(vec![]);
        }
        let conn = self.open()?;
        read_events_conn(conn, limit)
    }

    #[cfg(test)]
    pub fn read_events_by_ids(&mut self, ids: &[i64]) -> Res<Vec<ReadEvent>> {
        if ids.is_empty() || !self.exists() {
            return Ok(vec![]);
        }
        let conn = self.open()?;
        let mut stmt = conn.prepare("SELECT id, source, url, chapter_url, chapter_name, page, pages, at FROM read_events WHERE id = ?1")?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            match stmt.query_row(params![id], |r| {
                Ok(ReadEvent {
                    id: r.get(0)?,
                    source: r.get(1)?,
                    url: r.get(2)?,
                    chapter_url: r.get(3)?,
                    chapter_name: r.get(4)?,
                    page: r.get::<_, i64>(5)?.max(0) as usize,
                    pages: r.get::<_, i64>(6)?.max(0) as usize,
                    at: r.get(7)?,
                })
            }) {
                Ok(ev) => out.push(ev),
                Err(rusqlite::Error::QueryReturnedNoRows) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(out)
    }

    #[cfg(test)]
    pub fn all_read_events(&mut self) -> Res<Vec<ReadEvent>> {
        if !self.exists() {
            return Ok(vec![]);
        }
        let conn = self.open()?;
        let rows = conn
            .prepare("SELECT id, source, url, chapter_url, chapter_name, page, pages, at FROM read_events ORDER BY at DESC")?
            .query_map([], |r| {
                Ok(ReadEvent {
                    id: r.get(0)?,
                    source: r.get(1)?,
                    url: r.get(2)?,
                    chapter_url: r.get(3)?,
                    chapter_name: r.get(4)?,
                    page: r.get::<_, i64>(5)?.max(0) as usize,
                    pages: r.get::<_, i64>(6)?.max(0) as usize,
                    at: r.get(7)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn snapshot_and_delete_read_events(&mut self, ids: &[i64]) -> Res<Vec<ReadEvent>> {
        if ids.is_empty() || !self.exists() {
            return Ok(vec![]);
        }
        let tx = self.open()?.transaction()?;
        let mut out = Vec::with_capacity(ids.len());
        {
            let mut sel = tx.prepare("SELECT id, source, url, chapter_url, chapter_name, page, pages, at FROM read_events WHERE id = ?1")?;
            let mut del = tx.prepare("DELETE FROM read_events WHERE id = ?1")?;
            for id in ids {
                match sel.query_row(params![id], |r| {
                    Ok(ReadEvent {
                        id: r.get(0)?,
                        source: r.get(1)?,
                        url: r.get(2)?,
                        chapter_url: r.get(3)?,
                        chapter_name: r.get(4)?,
                        page: r.get::<_, i64>(5)?.max(0) as usize,
                        pages: r.get::<_, i64>(6)?.max(0) as usize,
                        at: r.get(7)?,
                    })
                }) {
                    Ok(ev) => out.push(ev),
                    Err(rusqlite::Error::QueryReturnedNoRows) => {}
                    Err(e) => return Err(e.into()),
                }
                del.execute(params![id])?;
            }
        }
        tx.commit()?;
        Ok(out)
    }

    pub fn snapshot_and_clear_read_events(&mut self) -> Res<Vec<ReadEvent>> {
        if !self.exists() {
            return Ok(vec![]);
        }
        let tx = self.open()?.transaction()?;
        let out = {
            let rows = tx
                .prepare("SELECT id, source, url, chapter_url, chapter_name, page, pages, at FROM read_events ORDER BY at DESC")?
                .query_map([], |r| {
                    Ok(ReadEvent {
                        id: r.get(0)?,
                        source: r.get(1)?,
                        url: r.get(2)?,
                        chapter_url: r.get(3)?,
                        chapter_name: r.get(4)?,
                        page: r.get::<_, i64>(5)?.max(0) as usize,
                        pages: r.get::<_, i64>(6)?.max(0) as usize,
                        at: r.get(7)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            tx.execute("DELETE FROM read_events", [])?;
            rows
        };
        tx.commit()?;
        Ok(out)
    }

    pub fn restore_read_events(&mut self, events: &[ReadEvent]) -> Res<()> {
        if events.is_empty() {
            return Ok(());
        }
        let tx = self.open()?.transaction()?;
        {
            let mut ins = tx.prepare(
                "INSERT OR IGNORE INTO read_events(id, source, url, chapter_url, chapter_name, page, pages, at) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )?;
            for e in events {
                ins.execute(params![e.id, e.source, e.url, e.chapter_url, e.chapter_name, e.page as i64, e.pages as i64, e.at])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Merges backed-up read events without colliding on AUTOINCREMENT `id`s.
    pub fn merge_read_events(&mut self, events: &[ReadEvent]) -> Res<()> {
        if events.is_empty() {
            return Ok(());
        }
        let tx = self.open()?.transaction()?;
        {
            let mut exists = tx.prepare_cached(
                "SELECT 1 FROM read_events WHERE source = ?1 AND url = ?2 AND chapter_url = ?3 AND at = ?4 LIMIT 1",
            )?;
            let mut ins = tx.prepare_cached(
                "INSERT INTO read_events(source, url, chapter_url, chapter_name, page, pages, at) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?;
            for e in events {
                let already = exists.exists(params![e.source, e.url, e.chapter_url, e.at])?;
                if !already {
                    ins.execute(params![e.source, e.url, e.chapter_url, e.chapter_name, e.page as i64, e.pages as i64, e.at])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Merges backed-up reading sessions taking the max per `(day, series_key)` so re-imports never double-count.
    pub fn merge_sessions(&mut self, sessions: &[SessionStat]) -> Res<()> {
        if sessions.is_empty() {
            return Ok(());
        }
        let tx = self.open()?.transaction()?;
        {
            let mut put = tx.prepare_cached(
                "INSERT INTO reading_sessions(day, series_key, seconds, pages, chapters) VALUES(?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(day, series_key) DO UPDATE SET
                     seconds = MAX(seconds, excluded.seconds),
                     pages = MAX(pages, excluded.pages),
                     chapters = MAX(chapters, excluded.chapters)",
            )?;
            for s in sessions {
                put.execute(params![s.day, s.series_key, s.seconds as i64, s.pages as i64, s.chapters as i64])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    #[cfg(test)]
    pub fn delete_read_events(&mut self, ids: &[i64]) -> Res<()> {
        if ids.is_empty() || !self.exists() { return Ok(()) }
        let tx = self.open()?.transaction()?;
        {
            let mut delete = tx.prepare("DELETE FROM read_events WHERE id = ?1")?;
            for id in ids {
                delete.execute(params![id])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    #[cfg(test)]
    pub fn clear_read_events(&mut self) -> Res<()> {
        if !self.exists() {
            return Ok(());
        }
        self.open()?.execute("DELETE FROM read_events", [])?;
        Ok(())
    }

    pub fn record_session(&mut self, day: &str, series_key: &str, seconds: u64, pages: u64, chapters: u64) -> Res<()> {
        let conn = self.open()?;
        conn.execute(
            "INSERT INTO reading_sessions(day, series_key, seconds, pages, chapters) VALUES(?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(day, series_key) DO UPDATE SET seconds = seconds + excluded.seconds, pages = pages + excluded.pages, chapters = chapters + excluded.chapters",
            params![day, series_key, seconds as i64, pages as i64, chapters as i64],
        )?;
        Ok(())
    }

    #[cfg(test)]
    pub fn session_stats(&mut self) -> Res<Vec<SessionStat>> {
        if !self.exists() {
            return Ok(vec![]);
        }
        let conn = self.open()?;
        session_stats_conn(conn)
    }

    pub fn load_overrides(&mut self) -> Res<HashMap<(String, String), SeriesOverride>> {
        if !self.exists() {
            return Ok(HashMap::new());
        }
        let conn = self.open()?;
        let mut out = HashMap::new();
        let mut stmt = conn.prepare("SELECT key, title, author, artist, description, genre, status, cover_path, notes FROM series_overrides")?;
        for row in stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                SeriesOverride {
                    title: r.get(1)?,
                    author: r.get(2)?,
                    artist: r.get(3)?,
                    description: r.get(4)?,
                    genre: r.get(5)?,
                    status: r.get(6)?,
                    cover_path: r.get(7)?,
                    notes: r.get(8)?,
                },
            ))
        })? {
            let (k, ov) = row?;
            if let Some((src, url)) = k.split_once('\u{1}') {
                out.insert((src.to_string(), url.to_string()), ov);
            }
        }
        Ok(out)
    }

    pub fn set_override(&mut self, key: &str, ov: &SeriesOverride) -> Res<()> {
        let conn = self.open()?;
        if ov.is_empty() {
            conn.execute("DELETE FROM series_overrides WHERE key = ?1", params![key])?;
        } else {
            conn.execute(
                "INSERT INTO series_overrides(key, title, author, artist, description, genre, status, cover_path, notes)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(key) DO UPDATE SET title = excluded.title, author = excluded.author, artist = excluded.artist,
                    description = excluded.description, genre = excluded.genre, status = excluded.status, cover_path = excluded.cover_path, notes = excluded.notes",
                params![key, ov.title, ov.author, ov.artist, ov.description, ov.genre, ov.status, ov.cover_path, ov.notes],
            )?;
        }
        Ok(())
    }

    pub fn load_saved_searches(&mut self) -> Res<Vec<SavedSearch>> {
        if !self.exists() {
            return Ok(vec![]);
        }
        let conn = self.open()?;
        let rows = conn
            .prepare("SELECT id, source, name, query, filters_json, created_at FROM saved_searches ORDER BY created_at DESC, id DESC")?
            .query_map([], |r| {
                Ok(SavedSearch {
                    id: r.get(0)?,
                    source: r.get(1)?,
                    name: r.get(2)?,
                    query: r.get(3)?,
                    filters_json: r.get(4)?,
                    created_at: r.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn add_saved_search(&mut self, source: &str, name: &str, query: &str, filters_json: &str, created_at: i64) -> Res<i64> {
        let conn = self.open()?;
        conn.execute(
            "INSERT INTO saved_searches(source, name, query, filters_json, created_at) VALUES(?1, ?2, ?3, ?4, ?5)",
            params![source, name, query, filters_json, created_at],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn remove_saved_search(&mut self, id: i64) -> Res<()> {
        if !self.exists() {
            return Ok(());
        }
        self.open()?.execute("DELETE FROM saved_searches WHERE id = ?1", params![id])?;
        Ok(())
    }
}
