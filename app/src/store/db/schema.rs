//! SQLite schema DDL and layout version constants.

use super::migrations::MIGRATIONS;

/// The first layout, which is what `SCHEMA` creates for a new file.
pub(super) const FIRST: i64 = 2;
/// Latest schema layout (`FIRST` + legacy SQL `MIGRATIONS` + v11 normalized `chapters` / `series_id`).
pub(super) const LATEST: i64 = FIRST + MIGRATIONS.len() as i64 + 1;


pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value);
CREATE TABLE IF NOT EXISTS setting_items (key TEXT NOT NULL, sub TEXT NOT NULL, pos INTEGER NOT NULL, value, PRIMARY KEY (key, sub, pos)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS fonts (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS repos (pos INTEGER PRIMARY KEY, url TEXT NOT NULL, name TEXT NOT NULL, key TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS categories (id INTEGER PRIMARY KEY, pos INTEGER NOT NULL UNIQUE, name TEXT NOT NULL, sort INTEGER NOT NULL UNIQUE, flags INTEGER NOT NULL, uid INTEGER NOT NULL, version INTEGER NOT NULL, modified INTEGER NOT NULL DEFAULT 0);
CREATE UNIQUE INDEX IF NOT EXISTS categories_uid ON categories(uid) WHERE uid != 0;
CREATE UNIQUE INDEX IF NOT EXISTS categories_name_nocase ON categories(name COLLATE NOCASE);
CREATE TABLE IF NOT EXISTS trackers (tracker INTEGER PRIMARY KEY, access TEXT NOT NULL, refresh TEXT NOT NULL, expires INTEGER NOT NULL, user TEXT NOT NULL, user_id INTEGER NOT NULL, score_format TEXT NOT NULL DEFAULT '');
CREATE TABLE IF NOT EXISTS series (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    key TEXT NOT NULL UNIQUE, pos INTEGER NOT NULL, source TEXT NOT NULL, source_name TEXT NOT NULL, manga TEXT NOT NULL,
    in_library INTEGER NOT NULL, added_at INTEGER NOT NULL, scanlators_chosen INTEGER NOT NULL, independent_chapters INTEGER NOT NULL,
    history_cleared_at INTEGER NOT NULL, read_url TEXT, read_name TEXT, read_page INTEGER, read_pages INTEGER, read_at INTEGER,
    chapter_count INTEGER NOT NULL DEFAULT 0, unread_count INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS series_pos ON series(pos);
CREATE INDEX IF NOT EXISTS series_lib_source ON series(in_library, source);
CREATE INDEX IF NOT EXISTS series_read_at ON series(read_at DESC);
CREATE TABLE IF NOT EXISTS chapters (
    series_id INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE,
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
CREATE INDEX IF NOT EXISTS chapters_series_url ON chapters(series_id, url);
CREATE TABLE IF NOT EXISTS hidden_scanlators (series_id INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE, pos INTEGER NOT NULL, name TEXT NOT NULL, PRIMARY KEY (series_id, pos)) WITHOUT ROWID;
-- kind 0 is the series itself, 1 and 2 what the two sync files last saw, so the tables below hold all three.
CREATE TABLE IF NOT EXISTS sent (series_id INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE, kind INTEGER NOT NULL, in_library INTEGER NOT NULL, read_url TEXT, read_page INTEGER, read_at INTEGER, PRIMARY KEY (series_id, kind)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS marks (series_id INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE, kind INTEGER NOT NULL, chapter TEXT NOT NULL, read INTEGER NOT NULL, PRIMARY KEY (series_id, kind, chapter)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS bookmarks (series_id INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE, kind INTEGER NOT NULL, chapter TEXT NOT NULL, PRIMARY KEY (series_id, kind, chapter)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS chapter_progress (series_id INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE, chapter TEXT NOT NULL, page INTEGER NOT NULL, pages INTEGER NOT NULL, PRIMARY KEY (series_id, chapter)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS series_categories (series_id INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE, kind INTEGER NOT NULL CHECK (kind = 0), pos INTEGER NOT NULL, category INTEGER NOT NULL REFERENCES categories(id) ON DELETE CASCADE, PRIMARY KEY (series_id, kind, pos)) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS series_categories_category ON series_categories(category);
CREATE TABLE IF NOT EXISTS sent_categories (series_id INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE, kind INTEGER NOT NULL, pos INTEGER NOT NULL, category INTEGER NOT NULL, PRIMARY KEY (series_id, kind, pos)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS sent_category_orders (
    series_id INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE,
    kind INTEGER NOT NULL,
    pos INTEGER NOT NULL,
    category_order INTEGER NOT NULL,
    PRIMARY KEY (series_id, kind, pos)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS tracks (
    series_id INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE, kind INTEGER NOT NULL, pos INTEGER NOT NULL, tracker INTEGER NOT NULL, library_id INTEGER NOT NULL,
    media_id INTEGER NOT NULL, url TEXT NOT NULL, title TEXT NOT NULL, last_read REAL NOT NULL, total INTEGER NOT NULL, score REAL NOT NULL, status INTEGER NOT NULL,
    started INTEGER NOT NULL, finished INTEGER NOT NULL, private INTEGER NOT NULL, PRIMARY KEY (series_id, kind, pos)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS reader_prefs (
    series_id INTEGER PRIMARY KEY REFERENCES series(id) ON DELETE CASCADE,
    mode TEXT NOT NULL DEFAULT '', double_page INTEGER, shift_pages INTEGER, page_gap INTEGER,
    bg TEXT NOT NULL DEFAULT '', scale TEXT NOT NULL DEFAULT '', column_w INTEGER,
    crop_borders INTEGER, split_wide INTEGER, side_padding INTEGER, warm_strength INTEGER,
    page_layout TEXT NOT NULL DEFAULT '', rotate_wide INTEGER, zoom REAL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS read_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT, source TEXT NOT NULL, url TEXT NOT NULL, chapter_url TEXT NOT NULL, chapter_name TEXT NOT NULL, page INTEGER NOT NULL, pages INTEGER NOT NULL, at INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS read_events_at ON read_events(at DESC);
CREATE INDEX IF NOT EXISTS read_events_series_at ON read_events(source, url, chapter_url, at DESC);
CREATE TABLE IF NOT EXISTS reading_sessions (
    day TEXT NOT NULL, series_key TEXT NOT NULL, seconds INTEGER NOT NULL, pages INTEGER NOT NULL, chapters INTEGER NOT NULL, PRIMARY KEY (day, series_key)) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS reading_sessions_series ON reading_sessions(series_key);
CREATE TABLE IF NOT EXISTS series_overrides (
    key TEXT PRIMARY KEY, title TEXT NOT NULL DEFAULT '', author TEXT NOT NULL DEFAULT '', artist TEXT NOT NULL DEFAULT '', description TEXT NOT NULL DEFAULT '', genre TEXT NOT NULL DEFAULT '', status INTEGER, cover_path TEXT NOT NULL DEFAULT '', notes TEXT NOT NULL DEFAULT '') WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS saved_searches (
    id INTEGER PRIMARY KEY AUTOINCREMENT, source TEXT NOT NULL, name TEXT NOT NULL, query TEXT NOT NULL, filters_json TEXT NOT NULL, created_at INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS saved_searches_source_at ON saved_searches(source, created_at DESC);
";
