//! Forward schema migrations (layouts 2..=11) with pre-migration backups and FK checks.

use super::backup::backup;
use super::schema::{FIRST, LATEST, SCHEMA};
use super::series_io::encode_chapter;
use super::{Progress, Res, Series};
use rusqlite::{Connection, Transaction, params};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(super) const MIGRATIONS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS chapter_progress (key TEXT NOT NULL REFERENCES series(key) ON DELETE CASCADE, chapter TEXT NOT NULL, page INTEGER NOT NULL, pages INTEGER NOT NULL, PRIMARY KEY (key, chapter)) WITHOUT ROWID;
     INSERT OR IGNORE INTO chapter_progress(key, chapter, page, pages)
     SELECT s.key, s.read_url, s.read_page, s.read_pages FROM series s
     WHERE s.read_url IS NOT NULL AND s.read_page IS NOT NULL AND s.read_pages IS NOT NULL AND s.read_pages > 0
       AND NOT EXISTS (SELECT 1 FROM marks m WHERE m.key = s.key AND m.kind = 0 AND m.chapter = s.read_url AND m.read = 0);",
    "ALTER TABLE trackers ADD COLUMN score_format TEXT NOT NULL DEFAULT '';",
    // Separate category ids with its position
    "CREATE TABLE categories_new (
        id INTEGER PRIMARY KEY,
        pos INTEGER NOT NULL UNIQUE,
        name TEXT NOT NULL,
        sort INTEGER NOT NULL UNIQUE,
        flags INTEGER NOT NULL,
        uid INTEGER NOT NULL,
        version INTEGER NOT NULL
    );
    INSERT INTO categories_new (id, pos, name, sort, flags, uid, version)
    SELECT sort + 1, pos, name, sort, flags, uid, version
    FROM categories;
    DROP TABLE categories;
    ALTER TABLE categories_new RENAME TO categories;",
    // Update category references to use id instead of order (all kinds, including sync snapshots)
    "
    DELETE FROM series_categories
    WHERE category NOT IN (
        SELECT sort FROM categories
    );

    UPDATE series_categories
    SET category = category + 1;

    DELETE FROM setting_items
    WHERE key = 'nsfw_categories'
    AND CAST(value AS INTEGER) NOT IN (
        SELECT sort FROM categories
    );

    UPDATE setting_items
    SET value = CAST(value AS INTEGER) + 1
    WHERE key = 'nsfw_categories';
    ",
    // Create a table that stores category order snapshot for each sync version
    "
    CREATE TABLE IF NOT EXISTS sent_category_orders (
        key TEXT NOT NULL REFERENCES series(key) ON DELETE CASCADE,
        kind INTEGER NOT NULL,
        pos INTEGER NOT NULL,
        category_order INTEGER NOT NULL,
        PRIMARY KEY (key, kind, pos)
    ) WITHOUT ROWID;

    INSERT INTO sent_category_orders (key, kind, pos, category_order)
    SELECT sc.key, sc.kind, sc.pos, c.sort
    FROM series_categories sc
    JOIN categories c ON c.id = sc.category
    WHERE sc.kind != 0;
    ",
    "ALTER TABLE categories ADD COLUMN modified INTEGER NOT NULL DEFAULT 0;",
    // L2.1.1: enforce category uniqueness, split sync category snapshots for real FK, and add missing query indexes.
    "
    WITH dup_uids AS (
        SELECT id, ROW_NUMBER() OVER (PARTITION BY uid ORDER BY pos, id) AS rn
        FROM categories
        WHERE uid != 0
    )
    UPDATE categories SET uid = 0 WHERE id IN (SELECT id FROM dup_uids WHERE rn > 1);

    CREATE UNIQUE INDEX IF NOT EXISTS categories_uid ON categories(uid) WHERE uid != 0;
    CREATE UNIQUE INDEX IF NOT EXISTS categories_name_nocase ON categories(name COLLATE NOCASE);

    CREATE TABLE IF NOT EXISTS sent_categories (
        key TEXT NOT NULL REFERENCES series(key) ON DELETE CASCADE,
        kind INTEGER NOT NULL,
        pos INTEGER NOT NULL,
        category INTEGER NOT NULL,
        PRIMARY KEY (key, kind, pos)
    ) WITHOUT ROWID;
    INSERT OR IGNORE INTO sent_categories (key, kind, pos, category)
    SELECT key, kind, pos, category FROM series_categories
    WHERE kind != 0 AND key IN (SELECT key FROM series);

    CREATE TABLE series_categories_new (
        key TEXT NOT NULL REFERENCES series(key) ON DELETE CASCADE,
        kind INTEGER NOT NULL CHECK (kind = 0),
        pos INTEGER NOT NULL,
        category INTEGER NOT NULL REFERENCES categories(id) ON DELETE CASCADE,
        PRIMARY KEY (key, kind, pos)
    ) WITHOUT ROWID;
    INSERT INTO series_categories_new (key, kind, pos, category)
    SELECT key, kind, pos, category FROM series_categories
    WHERE kind = 0 AND key IN (SELECT key FROM series) AND category IN (SELECT id FROM categories);
    DROP TABLE series_categories;
    ALTER TABLE series_categories_new RENAME TO series_categories;
    CREATE INDEX IF NOT EXISTS series_categories_category ON series_categories(category);

    CREATE TABLE IF NOT EXISTS read_events (
        id INTEGER PRIMARY KEY AUTOINCREMENT, source TEXT NOT NULL, url TEXT NOT NULL, chapter_url TEXT NOT NULL, chapter_name TEXT NOT NULL, page INTEGER NOT NULL, pages INTEGER NOT NULL, at INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS reading_sessions (
        day TEXT NOT NULL, series_key TEXT NOT NULL, seconds INTEGER NOT NULL, pages INTEGER NOT NULL, chapters INTEGER NOT NULL, PRIMARY KEY (day, series_key)) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS saved_searches (
        id INTEGER PRIMARY KEY AUTOINCREMENT, source TEXT NOT NULL, name TEXT NOT NULL, query TEXT NOT NULL, filters_json TEXT NOT NULL, created_at INTEGER NOT NULL);

    CREATE INDEX IF NOT EXISTS read_events_series_at ON read_events(source, url, chapter_url, at DESC);
    CREATE INDEX IF NOT EXISTS reading_sessions_series ON reading_sessions(series_key);
    CREATE INDEX IF NOT EXISTS saved_searches_source_at ON saved_searches(source, created_at DESC);
    CREATE INDEX IF NOT EXISTS series_lib_source ON series(in_library, source);
    CREATE INDEX IF NOT EXISTS series_read_at ON series(read_at DESC);
    ",
    // L2.1.3: merge reader_prefs, reader_prefs_ext, and reader_prefs_ext2 into one table.
    "
    CREATE TABLE IF NOT EXISTS reader_prefs (
        key TEXT PRIMARY KEY REFERENCES series(key) ON DELETE CASCADE,
        mode TEXT NOT NULL DEFAULT '', double_page INTEGER, shift_pages INTEGER, page_gap INTEGER,
        bg TEXT NOT NULL DEFAULT '', scale TEXT NOT NULL DEFAULT '', column_w INTEGER
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS reader_prefs_ext (
        key TEXT PRIMARY KEY REFERENCES series(key) ON DELETE CASCADE,
        crop_borders INTEGER, split_wide INTEGER, side_padding INTEGER, warm_strength INTEGER
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS reader_prefs_ext2 (
        key TEXT PRIMARY KEY REFERENCES series(key) ON DELETE CASCADE,
        page_layout TEXT NOT NULL DEFAULT '', rotate_wide INTEGER
    ) WITHOUT ROWID;

    CREATE TABLE reader_prefs_new (
        key TEXT PRIMARY KEY REFERENCES series(key) ON DELETE CASCADE,
        mode TEXT NOT NULL DEFAULT '', double_page INTEGER, shift_pages INTEGER, page_gap INTEGER,
        bg TEXT NOT NULL DEFAULT '', scale TEXT NOT NULL DEFAULT '', column_w INTEGER,
        crop_borders INTEGER, split_wide INTEGER, side_padding INTEGER, warm_strength INTEGER,
        page_layout TEXT NOT NULL DEFAULT '', rotate_wide INTEGER
    ) WITHOUT ROWID;

    INSERT INTO reader_prefs_new (
        key, mode, double_page, shift_pages, page_gap, bg, scale, column_w,
        crop_borders, split_wide, side_padding, warm_strength, page_layout, rotate_wide
    )
    SELECT
        k.key,
        COALESCE(r.mode, ''), r.double_page, r.shift_pages, r.page_gap,
        COALESCE(r.bg, ''), COALESCE(r.scale, ''), r.column_w,
        e.crop_borders, e.split_wide, e.side_padding, e.warm_strength,
        COALESCE(e2.page_layout, ''), e2.rotate_wide
    FROM (
        SELECT key FROM reader_prefs
        UNION
        SELECT key FROM reader_prefs_ext
        UNION
        SELECT key FROM reader_prefs_ext2
    ) k
    LEFT JOIN reader_prefs r ON r.key = k.key
    LEFT JOIN reader_prefs_ext e ON e.key = k.key
    LEFT JOIN reader_prefs_ext2 e2 ON e2.key = k.key
    WHERE k.key IN (SELECT key FROM series);

    DROP TABLE reader_prefs_ext2;
    DROP TABLE reader_prefs_ext;
    DROP TABLE reader_prefs;
    ALTER TABLE reader_prefs_new RENAME TO reader_prefs;
    ",
];

pub(super) fn pre_migration_backup_path(path: &Path, from_version: i64) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".pre-v{from_version}.bak"));
    path.with_file_name(name)
}

/// L2.1.2: upgrades layout 10 to layout 11 — surrogate `series.id` PK, normalized `chapters`,
/// `series_id` FK across all 11 child tables, and materialized `chapter_count`/`unread_count`.
/// Caller must disable `foreign_keys` before starting the transaction and re-enable + check after commit.
pub(super) fn migrate_to_v11(tx: &Transaction) -> Res<()> {
    tx.execute_batch(
        "CREATE TABLE series_new (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            key TEXT NOT NULL UNIQUE, pos INTEGER NOT NULL, source TEXT NOT NULL, source_name TEXT NOT NULL, manga TEXT NOT NULL,
            in_library INTEGER NOT NULL, added_at INTEGER NOT NULL, scanlators_chosen INTEGER NOT NULL, independent_chapters INTEGER NOT NULL,
            history_cleared_at INTEGER NOT NULL, read_url TEXT, read_name TEXT, read_page INTEGER, read_pages INTEGER, read_at INTEGER,
            chapter_count INTEGER NOT NULL DEFAULT 0, unread_count INTEGER NOT NULL DEFAULT 0
        );
        INSERT INTO series_new(
            key, pos, source, source_name, manga, in_library, added_at, scanlators_chosen, independent_chapters,
            history_cleared_at, read_url, read_name, read_page, read_pages, read_at
        )
        SELECT
            key, pos, source, source_name, manga, in_library, added_at, scanlators_chosen, independent_chapters,
            history_cleared_at, read_url, read_name, read_page, read_pages, read_at
        FROM series ORDER BY pos, key;

        CREATE TABLE chapters_new (
            series_id INTEGER NOT NULL REFERENCES series_new(id) ON DELETE CASCADE,
            pos INTEGER NOT NULL,
            url TEXT NOT NULL,
            name TEXT,
            chapter_number REAL,
            scanlator TEXT,
            date_upload INTEGER,
            memo TEXT,
            extra TEXT,
            PRIMARY KEY (series_id, pos)
        ) WITHOUT ROWID;

        CREATE TABLE hidden_scanlators_new (
            series_id INTEGER NOT NULL REFERENCES series_new(id) ON DELETE CASCADE,
            pos INTEGER NOT NULL, name TEXT NOT NULL,
            PRIMARY KEY (series_id, pos)
        ) WITHOUT ROWID;
        INSERT INTO hidden_scanlators_new(series_id, pos, name)
        SELECT s.id, t.pos, t.name FROM hidden_scanlators t JOIN series_new s ON s.key = t.key;

        CREATE TABLE sent_new (
            series_id INTEGER NOT NULL REFERENCES series_new(id) ON DELETE CASCADE,
            kind INTEGER NOT NULL, in_library INTEGER NOT NULL, read_url TEXT, read_page INTEGER, read_at INTEGER,
            PRIMARY KEY (series_id, kind)
        ) WITHOUT ROWID;
        INSERT INTO sent_new(series_id, kind, in_library, read_url, read_page, read_at)
        SELECT s.id, t.kind, t.in_library, t.read_url, t.read_page, t.read_at FROM sent t JOIN series_new s ON s.key = t.key;

        CREATE TABLE marks_new (
            series_id INTEGER NOT NULL REFERENCES series_new(id) ON DELETE CASCADE,
            kind INTEGER NOT NULL, chapter TEXT NOT NULL, read INTEGER NOT NULL,
            PRIMARY KEY (series_id, kind, chapter)
        ) WITHOUT ROWID;
        INSERT INTO marks_new(series_id, kind, chapter, read)
        SELECT s.id, t.kind, t.chapter, t.read FROM marks t JOIN series_new s ON s.key = t.key;

        CREATE TABLE bookmarks_new (
            series_id INTEGER NOT NULL REFERENCES series_new(id) ON DELETE CASCADE,
            kind INTEGER NOT NULL, chapter TEXT NOT NULL,
            PRIMARY KEY (series_id, kind, chapter)
        ) WITHOUT ROWID;
        INSERT INTO bookmarks_new(series_id, kind, chapter)
        SELECT s.id, t.kind, t.chapter FROM bookmarks t JOIN series_new s ON s.key = t.key;

        CREATE TABLE chapter_progress_new (
            series_id INTEGER NOT NULL REFERENCES series_new(id) ON DELETE CASCADE,
            chapter TEXT NOT NULL, page INTEGER NOT NULL, pages INTEGER NOT NULL,
            PRIMARY KEY (series_id, chapter)
        ) WITHOUT ROWID;
        INSERT INTO chapter_progress_new(series_id, chapter, page, pages)
        SELECT s.id, t.chapter, t.page, t.pages FROM chapter_progress t JOIN series_new s ON s.key = t.key;

        CREATE TABLE series_categories_new (
            series_id INTEGER NOT NULL REFERENCES series_new(id) ON DELETE CASCADE,
            kind INTEGER NOT NULL CHECK (kind = 0), pos INTEGER NOT NULL,
            category INTEGER NOT NULL REFERENCES categories(id) ON DELETE CASCADE,
            PRIMARY KEY (series_id, kind, pos)
        ) WITHOUT ROWID;
        INSERT INTO series_categories_new(series_id, kind, pos, category)
        SELECT s.id, t.kind, t.pos, t.category FROM series_categories t
        JOIN series_new s ON s.key = t.key
        WHERE t.kind = 0 AND t.category IN (SELECT id FROM categories);

        CREATE TABLE sent_categories_new (
            series_id INTEGER NOT NULL REFERENCES series_new(id) ON DELETE CASCADE,
            kind INTEGER NOT NULL, pos INTEGER NOT NULL, category INTEGER NOT NULL,
            PRIMARY KEY (series_id, kind, pos)
        ) WITHOUT ROWID;
        INSERT INTO sent_categories_new(series_id, kind, pos, category)
        SELECT s.id, t.kind, t.pos, t.category FROM sent_categories t JOIN series_new s ON s.key = t.key;

        CREATE TABLE sent_category_orders_new (
            series_id INTEGER NOT NULL REFERENCES series_new(id) ON DELETE CASCADE,
            kind INTEGER NOT NULL, pos INTEGER NOT NULL, category_order INTEGER NOT NULL,
            PRIMARY KEY (series_id, kind, pos)
        ) WITHOUT ROWID;
        INSERT INTO sent_category_orders_new(series_id, kind, pos, category_order)
        SELECT s.id, t.kind, t.pos, t.category_order FROM sent_category_orders t JOIN series_new s ON s.key = t.key;

        CREATE TABLE tracks_new (
            series_id INTEGER NOT NULL REFERENCES series_new(id) ON DELETE CASCADE,
            kind INTEGER NOT NULL, pos INTEGER NOT NULL, tracker INTEGER NOT NULL, library_id INTEGER NOT NULL,
            media_id INTEGER NOT NULL, url TEXT NOT NULL, title TEXT NOT NULL, last_read REAL NOT NULL, total INTEGER NOT NULL,
            score REAL NOT NULL, status INTEGER NOT NULL, started INTEGER NOT NULL, finished INTEGER NOT NULL, private INTEGER NOT NULL,
            PRIMARY KEY (series_id, kind, pos)
        ) WITHOUT ROWID;
        INSERT INTO tracks_new(series_id, kind, pos, tracker, library_id, media_id, url, title, last_read, total, score, status, started, finished, private)
        SELECT s.id, t.kind, t.pos, t.tracker, t.library_id, t.media_id, t.url, t.title, t.last_read, t.total, t.score, t.status, t.started, t.finished, t.private
        FROM tracks t JOIN series_new s ON s.key = t.key;

        CREATE TABLE reader_prefs_new (
            series_id INTEGER PRIMARY KEY REFERENCES series_new(id) ON DELETE CASCADE,
            mode TEXT NOT NULL DEFAULT '', double_page INTEGER, shift_pages INTEGER, page_gap INTEGER,
            bg TEXT NOT NULL DEFAULT '', scale TEXT NOT NULL DEFAULT '', column_w INTEGER,
            crop_borders INTEGER, split_wide INTEGER, side_padding INTEGER, warm_strength INTEGER,
            page_layout TEXT NOT NULL DEFAULT '', rotate_wide INTEGER
        ) WITHOUT ROWID;
        INSERT INTO reader_prefs_new(
            series_id, mode, double_page, shift_pages, page_gap, bg, scale, column_w,
            crop_borders, split_wide, side_padding, warm_strength, page_layout, rotate_wide
        )
        SELECT
            s.id, t.mode, t.double_page, t.shift_pages, t.page_gap, t.bg, t.scale, t.column_w,
            t.crop_borders, t.split_wide, t.side_padding, t.warm_strength, t.page_layout, t.rotate_wide
        FROM reader_prefs t JOIN series_new s ON s.key = t.key;",
    )?;

    // Gather marks and hidden_scanlators per series_id so materialized unread_count matches Series::stats().
    let mut marks_by_id: HashMap<i64, BTreeMap<String, bool>> = HashMap::new();
    {
        let mut stmt = tx.prepare("SELECT series_id, chapter, read FROM marks_new WHERE kind = 0")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, bool>(2)?)))?;
        for row in rows {
            let (id, ch, read) = row?;
            marks_by_id.entry(id).or_default().insert(ch, read);
        }
    }
    let mut hidden_by_id: HashMap<i64, Vec<String>> = HashMap::new();
    {
        let mut stmt = tx.prepare("SELECT series_id, name FROM hidden_scanlators_new ORDER BY series_id, pos")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (id, name) = row?;
            hidden_by_id.entry(id).or_default().push(name);
        }
    }
    let series_meta: Vec<(i64, bool, Option<String>)> = {
        let mut stmt = tx.prepare("SELECT id, scanlators_chosen, read_url FROM series_new")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect::<Result<_, _>>()?
    };
    let meta_by_id: HashMap<i64, (bool, Option<String>)> = series_meta.into_iter().map(|(id, c, u)| (id, (c, u))).collect();

    // Expand JSON chapters blobs into normalized rows and materialize chapter_count / unread_count.
    let blobs: Vec<(i64, String)> = {
        let mut stmt = tx.prepare("SELECT s.id, c.list FROM chapters c JOIN series_new s ON s.key = c.key")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<Result<_, _>>()?
    };
    {
        let mut ins = tx.prepare_cached(
            "INSERT INTO chapters_new(series_id, pos, url, name, chapter_number, scanlator, date_upload, memo, extra)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )?;
        let mut upd = tx.prepare_cached("UPDATE series_new SET chapter_count = ?2, unread_count = ?3 WHERE id = ?1")?;
        for (series_id, list_json) in blobs {
            let list: Vec<Value> = serde_json::from_str(&list_json)?;
            for (pos, ch) in list.iter().enumerate() {
                let row = encode_chapter(ch);
                ins.execute(params![
                    series_id,
                    pos as i64,
                    row.url,
                    row.name,
                    row.chapter_number,
                    row.scanlator,
                    row.date_upload,
                    row.memo,
                    row.extra,
                ])?;
            }
            let (chosen, read_url) = meta_by_id.get(&series_id).cloned().unwrap_or((false, None));
            let mut s = Series::new(String::new(), String::new(), Value::Null);
            s.scanlators_chosen = chosen;
            s.hidden_scanlators = hidden_by_id.remove(&series_id).unwrap_or_default();
            s.marks = marks_by_id.remove(&series_id).unwrap_or_default();
            if let Some(chapter_url) = read_url {
                s.progress = Some(Progress { chapter_url, chapter_name: String::new(), page: 0, pages: 0, at: 0 });
            }
            let ch_count = list.len();
            s.chapters = Arc::new(list);
            let unread = s.stats().unread;
            upd.execute(params![series_id, ch_count as i64, unread as i64])?;
        }
    }

    tx.execute_batch(
        "DROP TABLE reader_prefs;
         DROP TABLE tracks;
         DROP TABLE sent_category_orders;
         DROP TABLE sent_categories;
         DROP TABLE series_categories;
         DROP TABLE chapter_progress;
         DROP TABLE bookmarks;
         DROP TABLE marks;
         DROP TABLE sent;
         DROP TABLE hidden_scanlators;
         DROP TABLE chapters;
         DROP TABLE series;

         ALTER TABLE series_new RENAME TO series;
         ALTER TABLE chapters_new RENAME TO chapters;
         ALTER TABLE hidden_scanlators_new RENAME TO hidden_scanlators;
         ALTER TABLE sent_new RENAME TO sent;
         ALTER TABLE marks_new RENAME TO marks;
         ALTER TABLE bookmarks_new RENAME TO bookmarks;
         ALTER TABLE chapter_progress_new RENAME TO chapter_progress;
         ALTER TABLE series_categories_new RENAME TO series_categories;
         ALTER TABLE sent_categories_new RENAME TO sent_categories;
         ALTER TABLE sent_category_orders_new RENAME TO sent_category_orders;
         ALTER TABLE tracks_new RENAME TO tracks;
         ALTER TABLE reader_prefs_new RENAME TO reader_prefs;

         CREATE INDEX IF NOT EXISTS series_pos ON series(pos);
         CREATE INDEX IF NOT EXISTS series_lib_source ON series(in_library, source);
         CREATE INDEX IF NOT EXISTS series_read_at ON series(read_at DESC);
         CREATE INDEX IF NOT EXISTS chapters_series_url ON chapters(series_id, url);
         CREATE INDEX IF NOT EXISTS series_categories_category ON series_categories(category);",
    )?;
    Ok(())
}

/// Ensures case-insensitive unique category names for any number of colliding rows before `categories_name_nocase`.
pub(super) fn dedup_category_names(tx: &rusqlite::Transaction) -> Res<()> {
    let rows: Vec<(i64, String)> = tx
        .prepare("SELECT id, name FROM categories ORDER BY pos, id")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut used: std::collections::HashSet<String> = std::collections::HashSet::with_capacity(rows.len());
    let mut upd = tx.prepare("UPDATE categories SET name = ?2 WHERE id = ?1")?;
    for (id, name) in &rows {
        let low = name.to_lowercase();
        if used.insert(low) {
            continue;
        }
        let mut candidate = format!("{name} ({id})");
        let mut n = 1usize;
        while used.contains(&candidate.to_lowercase()) || rows.iter().any(|(oid, oname)| *oid != *id && oname.eq_ignore_ascii_case(&candidate)) {
            candidate = format!("{name} ({id}-{n})");
            n += 1;
        }
        used.insert(candidate.to_lowercase());
        upd.execute(params![id, candidate])?;
    }
    Ok(())
}

/// Brings a file up to `LATEST` (running SQL `MIGRATIONS` and v11 normalization), or creates it fresh.
pub(super) fn prepare_current(conn: &mut Connection, db_path: Option<&Path>) -> Res<()> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let tables: i64 = conn.query_row("SELECT count(*) FROM sqlite_master WHERE type = 'table'", [], |r| r.get(0))?;
    if tables == 0 {
        conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
    } else {
        if !(FIRST..=LATEST).contains(&version) {
            return Err(format!("this library is laid out for another version of Nano (layout {version}, this one reads {FIRST} to {LATEST})").into());
        }
        if version < LATEST
            && let Some(path) = db_path
            && path.is_file()
        {
            let snap = pre_migration_backup_path(path, version);
            backup(path, &snap)?;
        }
        for (i, sql) in MIGRATIONS.iter().enumerate() {
            let to = FIRST + 1 + i as i64;
            if version < to {
                let tx = conn.transaction()?;
                if to == 9 {
                    dedup_category_names(&tx)?;
                }
                tx.execute_batch(sql)?;
                tx.pragma_update(None, "user_version", to)?;
                tx.commit()?;
            }
        }
        if version < LATEST {
            conn.pragma_update(None, "foreign_keys", "OFF")?;
            let mig_res = (|| -> Res<()> {
                let tx = conn.transaction()?;
                migrate_to_v11(&tx)?;
                tx.pragma_update(None, "user_version", LATEST)?;
                tx.commit()?;
                Ok(())
            })();
            let _ = conn.pragma_update(None, "foreign_keys", "ON");
            mig_res?;
            match conn.query_row("PRAGMA foreign_key_check", [], |r| r.get::<_, String>(0)) {
                Ok(tbl) => return Err(format!("foreign key violation after v11 migration in {tbl}").into()),
                Err(rusqlite::Error::QueryReturnedNoRows) => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
    let tx = conn.transaction()?;
    tx.execute_batch(SCHEMA)?;
    // Idempotently add per-series reader zoom column for existing v11 databases without bumping LATEST.
    let has_zoom: bool = tx
        .prepare("PRAGMA table_info(reader_prefs)")?
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<Result<Vec<_>, _>>()?
        .iter()
        .any(|c| c == "zoom");
    if !has_zoom {
        tx.execute_batch("ALTER TABLE reader_prefs ADD COLUMN zoom REAL;")?;
    }
    tx.pragma_update(None, "user_version", LATEST)?;
    tx.commit()?;
    if tables > 0 {
        let av: i64 = conn.query_row("PRAGMA auto_vacuum", [], |r| r.get(0))?;
        if av != 2 {
            conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
            conn.execute_batch("VACUUM;")?;
        }
    }
    let _ = conn.execute_batch("PRAGMA optimize;");
    Ok(())
}

/// Brings a file up to the latest layout for SQL-only step tests.
#[cfg(test)]
pub(super) fn prepare(conn: &mut Connection, db_path: Option<&Path>, steps: &[&str]) -> Res<()> {
    let latest = FIRST + steps.len() as i64;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let tables: i64 = conn.query_row("SELECT count(*) FROM sqlite_master WHERE type = 'table'", [], |r| r.get(0))?;
    if tables == 0 {
        conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
    } else {
        if !(FIRST..=latest).contains(&version) {
            return Err(format!("this library is laid out for another version of Nano (layout {version}, this one reads {FIRST} to {latest})").into());
        }
        if version < latest
            && let Some(path) = db_path
            && path.is_file()
        {
            let snap = pre_migration_backup_path(path, version);
            backup(path, &snap)?;
        }
        for (i, sql) in steps.iter().enumerate() {
            let to = FIRST + 1 + i as i64;
            if version < to {
                let tx = conn.transaction()?;
                if to == 9 {
                    dedup_category_names(&tx)?;
                }
                tx.execute_batch(sql)?;
                tx.pragma_update(None, "user_version", to)?;
                tx.commit()?;
            }
        }
    }
    let tx = conn.transaction()?;
    tx.execute_batch(SCHEMA)?;
    tx.pragma_update(None, "user_version", latest)?;
    tx.commit()?;
    if tables > 0 {
        let av: i64 = conn.query_row("PRAGMA auto_vacuum", [], |r| r.get(0))?;
        if av != 2 {
            conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
            conn.execute_batch("VACUUM;")?;
        }
    }
    let _ = conn.execute_batch("PRAGMA optimize;");
    Ok(())
}
