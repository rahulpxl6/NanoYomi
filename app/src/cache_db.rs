//! A second database next to the library for what can be rebuilt: which pages are cached, and each repo's extension list.
//! Losing it costs a refetch and nothing else, so it isn't backed up.

use rusqlite::{Connection, ErrorCode, OpenFlags};
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

static CONN: Mutex<Option<Connection>> = Mutex::new(None);

/// Bump this when a table changes. A cache from another layout is dropped and made again, since everything in it can be rebuilt.
const VERSION: i64 = 1;

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS pages (
    id INTEGER NOT NULL,
    tag BLOB NOT NULL,
    size INTEGER NOT NULL,
    used INTEGER NOT NULL,
    PRIMARY KEY (id, tag)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS pages_used ON pages(used, size);
CREATE TABLE IF NOT EXISTS covers (
    id INTEGER NOT NULL,
    kind INTEGER NOT NULL,
    size INTEGER NOT NULL,
    used INTEGER NOT NULL,
    PRIMARY KEY (id, kind)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS covers_kind_used ON covers(kind, used, size);
CREATE TABLE IF NOT EXISTS repo_exts (
    repo TEXT NOT NULL, pos INTEGER NOT NULL, pkg TEXT NOT NULL, name TEXT NOT NULL, version TEXT NOT NULL, langs TEXT NOT NULL, nsfw INTEGER NOT NULL,
    mixed INTEGER NOT NULL, source_ids TEXT NOT NULL, sites TEXT NOT NULL, site TEXT, icon_url TEXT NOT NULL, jar_url TEXT NOT NULL, key TEXT NOT NULL,
    PRIMARY KEY (repo, pos)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS anilist_recs (
    title_key TEXT PRIMARY KEY, json TEXT NOT NULL, fetched_at INTEGER NOT NULL);
";

fn connect(path: &Path) -> rusqlite::Result<Connection> {
    let existed = path.is_file() && std::fs::metadata(path).is_ok_and(|m| m.len() > 0);
    let conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_millis(5000))?;
    // Check integrity before `journal_mode = WAL` can mutate page 1 of a subtly corrupt file.
    if existed {
        let verdict: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
        if verdict != "ok" {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(ErrorCode::DatabaseCorrupt as i32),
                Some(format!("cache integrity check failed: {verdict}")),
            ));
        }
    }
    // Must run before `journal_mode = WAL`, which writes page 1 and locks in auto_vacuum = 0.
    if !existed {
        conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
    }
    let _: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "journal_size_limit", 67_108_864i64)?;
    // 0 is a file made before layouts were numbered, which is layout 1.
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version != 0 && version != VERSION {
        let tables: Vec<String> = conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'")?.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
        for t in tables {
            let escaped = t.replace('"', "\"\"");
            conn.execute_batch(&format!("DROP TABLE IF EXISTS \"{escaped}\""))?;
        }
    }
    // Upgrade legacy single-column `pages(id, ...)` tables without touching `covers`, `repo_exts`, or `anilist_recs`.
    let has_pages: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'pages')",
        [],
        |r| r.get(0),
    )?;
    if has_pages {
        let cols: Vec<String> = conn
            .prepare("PRAGMA table_info(pages)")?
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let has_tag = cols.iter().any(|col| col == "tag");
        let mut idx_cols: Vec<(i64, String)> = conn
            .prepare("PRAGMA index_info(pages_used)")?
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        idx_cols.sort_by_key(|(seqno, _)| *seqno);
        let has_covering_idx = idx_cols.len() == 2
            && idx_cols[0].0 == 0 && idx_cols[0].1 == "used"
            && idx_cols[1].0 == 1 && idx_cols[1].1 == "size";
        if !has_tag {
            conn.execute_batch("DROP TABLE pages;")?;
        } else if !has_covering_idx {
            conn.execute_batch("DROP INDEX IF EXISTS pages_used;")?;
        }
    }
    // Upgrade `covers` indexes cleanly (drop redundant `covers_used` and ensure covering `(kind, used, size)`).
    let has_covers: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'covers')",
        [],
        |r| r.get(0),
    )?;
    if has_covers {
        let mut covers_idx_cols: Vec<(i64, String)> = conn
            .prepare("PRAGMA index_info(covers_kind_used)")?
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        covers_idx_cols.sort_by_key(|(seqno, _)| *seqno);
        let covers_covering = covers_idx_cols.len() == 3
            && covers_idx_cols[0].0 == 0 && covers_idx_cols[0].1 == "kind"
            && covers_idx_cols[1].0 == 1 && covers_idx_cols[1].1 == "used"
            && covers_idx_cols[2].0 == 2 && covers_idx_cols[2].1 == "size";
        let _ = conn.execute_batch("DROP INDEX IF EXISTS covers_used;");
        if !covers_covering {
            conn.execute_batch("DROP INDEX IF EXISTS covers_kind_used;")?;
        }
    }
    conn.execute_batch(SCHEMA)?;
    conn.pragma_update(None, "user_version", VERSION)?;
    let av: i64 = conn.query_row("PRAGMA auto_vacuum", [], |r| r.get(0))?;
    if av != 2 {
        conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
        conn.execute_batch("VACUUM;")?;
    }
    let _ = conn.execute_batch("PRAGMA optimize;");
    Ok(conn)
}

fn is_corrupt_err(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(e, _)
            if matches!(e.code, ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
    )
}

fn file_looks_corrupt(path: &Path) -> bool {
    let Ok(conn) = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return false;
    };
    let _ = conn.busy_timeout(Duration::from_millis(500));
    match conn.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0)) {
        Ok(verdict) => verdict != "ok",
        Err(e) => is_corrupt_err(&e),
    }
}

fn open_or_reset(path: &Path) -> rusqlite::Result<Connection> {
    match connect(path) {
        Ok(conn) => Ok(conn),
        Err(err) => {
            // Never wipe cache.db on transient SQLITE_BUSY/lock/IO errors — only on verified corruption.
            if is_corrupt_err(&err) || (path.exists() && file_looks_corrupt(path)) {
                for suffix in ["", "-wal", "-shm"] {
                    let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
                }
                connect(path)
            } else {
                Err(err)
            }
        }
    }
}

/// Opens the cache database, starting over only if the file is verified corrupt.
pub fn open(path: &Path) {
    let conn = match open_or_reset(path) {
        Ok(c) => Some(c),
        Err(e) => {
            tracing::warn!(target: "cache_db", "could not open {}: {e}", path.display());
            None
        }
    };
    *CONN.lock().unwrap_or_else(|e| e.into_inner()) = conn;
}

/// Runs `f` on the cache database, distinguishing missing/closed DB (`None`) from SQLite errors (`Some(Err(_))`).
pub fn try_with<T>(f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Option<rusqlite::Result<T>> {
    let guard = CONN.lock().unwrap_or_else(|e| e.into_inner());
    let conn = guard.as_ref()?;
    let res = f(conn);
    if let Err(ref e) = res {
        tracing::warn!(target: "cache_db", "cache DB query failed: {e}");
    }
    Some(res)
}

/// Runs `f` on the cache database, or answers None when it couldn't be opened or failed.
pub fn with<T>(f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Option<T> {
    try_with(f).and_then(Result::ok)
}

/// Checkpoints the WAL into `cache.db` and drops the connection handle during shutdown.
pub fn checkpoint_and_close() {
    let mut slot = CONN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(conn) = slot.take() {
        let _ = conn.execute_batch("PRAGMA optimize; PRAGMA wal_checkpoint(TRUNCATE);");
    }
}

/// An empty cache database in memory, for tests.
#[cfg(test)]
pub fn memory() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(SCHEMA).unwrap();
    conn
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cache_from_another_layout_is_made_again_instead_of_failing_quietly() {
        let path = std::env::temp_dir().join(format!("nano-cache-layout-{}.db", std::process::id()));
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
        {
            let old = Connection::open(&path).unwrap();
            old.execute_batch("CREATE TABLE pages (id INTEGER PRIMARY KEY); INSERT INTO pages VALUES (1)").unwrap();
            old.pragma_update(None, "user_version", 99).unwrap();
        }
        let conn = connect(&path).unwrap();
        conn.execute("INSERT INTO pages(id, tag, size, used) VALUES(1, X'01', 2, 3)", []).unwrap();
        assert_eq!(conn.query_row("SELECT count(*) FROM pages", [], |r| r.get::<_, i64>(0)).unwrap(), 1, "the old rows went with the old table");
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, VERSION);
        let busy: i64 = conn.query_row("PRAGMA busy_timeout", [], |r| r.get(0)).unwrap();
        let limit: i64 = conn.query_row("PRAGMA journal_size_limit", [], |r| r.get(0)).unwrap();
        assert_eq!(busy, 5000);
        assert_eq!(limit, 67_108_864);
        drop(conn);
        assert!(connect(&path).is_ok(), "a file already at this layout opens as it is");
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
        // Brand-new cache DB uses INCREMENTAL auto_vacuum.
        let fresh = std::env::temp_dir().join(format!("nano-cache-fresh-{}.db", std::process::id()));
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", fresh.display()));
        }
        let fc = connect(&fresh).unwrap();
        let av: i64 = fc.query_row("PRAGMA auto_vacuum", [], |r| r.get(0)).unwrap();
        assert_eq!(av, 2);
        drop(fc);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", fresh.display()));
        }
        // Existing v1 cache DB with auto_vacuum = 0 is converted to INCREMENTAL without requiring a layout rebuild.
        let legacy = std::env::temp_dir().join(format!("nano-cache-av-{}.db", std::process::id()));
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", legacy.display()));
        }
        {
            let old = Connection::open(&legacy).unwrap();
            old.pragma_update(None, "auto_vacuum", "NONE").unwrap();
            old.execute_batch(SCHEMA).unwrap();
            old.pragma_update(None, "user_version", VERSION).unwrap();
        }
        let upgraded = connect(&legacy).unwrap();
        assert_eq!(upgraded.query_row("PRAGMA auto_vacuum", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
        drop(upgraded);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", legacy.display()));
        }
    }

    #[test]
    fn escapes_quoted_table_names_when_rebuilding_layout() {
        let path = std::env::temp_dir().join(format!("nano-cache-quote-{}.db", std::process::id()));
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
        {
            let old = Connection::open(&path).unwrap();
            old.execute_batch("CREATE TABLE \"weird\"\"name\" (id INTEGER PRIMARY KEY);").unwrap();
            old.pragma_update(None, "user_version", 99).unwrap();
        }
        let conn = connect(&path).unwrap();
        let left: i64 = conn.query_row("SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'weird\"name'", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);
        drop(conn);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }

    #[test]
    fn resets_corrupt_file_but_preserves_locked_database() {
        let path = std::env::temp_dir().join(format!("nano-cache-corrupt-{}.db", std::process::id()));
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
        std::fs::write(&path, vec![0xDEu8; 4096]).unwrap();
        let conn = open_or_reset(&path).unwrap();
        conn.execute("INSERT INTO pages(id, tag, size, used) VALUES(7, X'07', 10, 20)", []).unwrap();
        drop(conn);

        // Hold an EXCLUSIVE lock so a second open hits SQLITE_BUSY — must NOT wipe existing data!
        let locker = Connection::open(&path).unwrap();
        locker.execute_batch("BEGIN EXCLUSIVE;").unwrap();
        assert!(open_or_reset(&path).is_err());
        drop(locker);

        let reopened = open_or_reset(&path).unwrap();
        let count: i64 = reopened.query_row("SELECT count(*) FROM pages WHERE id = 7", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 1, "transient lock error must not delete cache.db");
        drop(reopened);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }

    #[test]
    fn upgrades_legacy_pages_table_without_dropping_other_cache_tables() {
        let path = std::env::temp_dir().join(format!("nano-cache-pages-v2-{}.db", std::process::id()));
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
        {
            let old = Connection::open(&path).unwrap();
            old.execute_batch(
                "CREATE TABLE pages (id INTEGER PRIMARY KEY, size INTEGER NOT NULL, used INTEGER NOT NULL);
                 INSERT INTO pages VALUES (1, 10, 20);
                 CREATE TABLE anilist_recs (title_key TEXT PRIMARY KEY, json TEXT NOT NULL, fetched_at INTEGER NOT NULL);
                 INSERT INTO anilist_recs VALUES ('k', '{}', 1);",
            )
            .unwrap();
            old.pragma_update(None, "user_version", VERSION).unwrap();
        }
        let conn = connect(&path).unwrap();
        assert_eq!(conn.query_row("SELECT count(*) FROM pages", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        assert_eq!(conn.query_row("SELECT count(*) FROM anilist_recs WHERE title_key = 'k'", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        conn.execute("INSERT INTO pages(id, tag, size, used) VALUES(1, X'AA', 10, 20)", []).unwrap();
        drop(conn);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }
}
