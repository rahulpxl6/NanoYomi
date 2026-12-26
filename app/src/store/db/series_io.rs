//! Normalized chapter encoding/decoding, typed per-section hashing, and delta upserts.

use super::{ChapterProgress, ReaderPrefs, Res, Saved, Series, SeriesHashes, Track};
use crate::sync::Meta;
use rusqlite::{Transaction, params};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};

pub(super) struct ChapterRow {
    pub(super) url: String,
    pub(super) name: Option<String>,
    pub(super) chapter_number: Option<f64>,
    pub(super) scanlator: Option<String>,
    pub(super) date_upload: Option<i64>,
    pub(super) memo: Option<String>,
    pub(super) extra: Option<String>,
}

/// Losslessly splits one chapter JSON object into normalized columns plus `extra` for any unknown/typed-mismatch/explicit-null fields.
pub(super) fn encode_chapter(v: &Value) -> ChapterRow {
    let Some(obj) = v.as_object() else {
        // Store non-object JSON verbatim in `extra` so chapter objects with a literal `"__raw__"` key stay lossless.
        return ChapterRow {
            url: String::new(),
            name: None,
            chapter_number: None,
            scanlator: None,
            date_upload: None,
            memo: None,
            extra: Some(v.to_string()),
        };
    };
    let mut extra = serde_json::Map::new();
    let mut url = String::new();
    let mut has_url = false;
    let mut name = None;
    let mut chapter_number = None;
    let mut scanlator = None;
    let mut date_upload = None;
    let mut memo = None;
    for (k, val) in obj {
        match k.as_str() {
            "url" => {
                has_url = true;
                match val.as_str() {
                    Some(s) => url = s.to_owned(),
                    None => {
                        extra.insert(k.clone(), val.clone());
                    }
                }
            }
            "name" => match val.as_str() {
                Some(s) => name = Some(s.to_owned()),
                None => {
                    extra.insert(k.clone(), val.clone());
                }
            },
            "chapterNumber" => match val.as_f64() {
                Some(n) if val.as_number().is_some_and(|num| num.is_f64()) && n.is_finite() => {
                    chapter_number = Some(n);
                }
                _ => {
                    extra.insert(k.clone(), val.clone());
                }
            },
            "scanlator" => match val.as_str() {
                Some(s) => scanlator = Some(s.to_owned()),
                None => {
                    extra.insert(k.clone(), val.clone());
                }
            },
            "dateUpload" => match val.as_i64() {
                Some(n) => date_upload = Some(n),
                None => {
                    extra.insert(k.clone(), val.clone());
                }
            },
            "memo" if val.is_object() => {
                memo = Some(val.to_string());
            }
            "__kuroyomi_no_url__" => {
                extra.insert("__kuroyomi_esc_no_url__".into(), val.clone());
            }
            _ => {
                extra.insert(k.clone(), val.clone());
            }
        }
    }
    if !has_url {
        extra.insert("__kuroyomi_no_url__".into(), Value::Bool(true));
    }
    let extra = (!extra.is_empty()).then(|| Value::Object(extra).to_string());
    ChapterRow { url, name, chapter_number, scanlator, date_upload, memo, extra }
}

/// Reconstructs the exact chapter JSON object from normalized columns + `extra`.
pub(super) fn decode_chapter(
    url: String,
    name: Option<String>,
    chapter_number: Option<f64>,
    scanlator: Option<String>,
    date_upload: Option<i64>,
    memo: Option<String>,
    extra: Option<String>,
) -> Res<Value> {
    let mut omit_url = false;
    let mut obj = match extra {
        Some(raw) => match serde_json::from_str::<Value>(&raw)? {
            Value::Object(mut m) => {
                if m.remove("__kuroyomi_no_url__").is_some() {
                    omit_url = true;
                }
                if let Some(v) = m.remove("__kuroyomi_esc_no_url__") {
                    m.insert("__kuroyomi_no_url__".into(), v);
                }
                m
            }
            other => return Ok(other),
        },
        None => serde_json::Map::new(),
    };
    if !omit_url && !obj.contains_key("url") {
        obj.insert("url".into(), Value::String(url));
    }
    if let Some(s) = name {
        obj.insert("name".into(), Value::String(s));
    }
    if let Some(n) = chapter_number
        && let Some(num) = serde_json::Number::from_f64(n)
    {
        obj.insert("chapterNumber".into(), Value::Number(num));
    }
    if let Some(s) = scanlator {
        obj.insert("scanlator".into(), Value::String(s));
    }
    if let Some(n) = date_upload {
        obj.insert("dateUpload".into(), Value::Number(n.into()));
    }
    if let Some(m) = memo {
        obj.insert("memo".into(), serde_json::from_str(&m)?);
    }
    Ok(Value::Object(obj))
}

pub(super) fn write_chapters(tx: &Transaction, series_id: i64, list: &[Value]) -> Res<()> {
    tx.prepare_cached("DELETE FROM chapters WHERE series_id = ?1")?.execute([series_id])?;
    let mut ins = tx.prepare_cached(
        "INSERT INTO chapters(series_id, pos, url, name, chapter_number, scanlator, date_upload, memo, extra)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
    )?;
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
    Ok(())
}

pub(super) fn hash_value(h: &mut DefaultHasher, v: &Value) {
    match v {
        Value::Null => 0u8.hash(h),
        Value::Bool(b) => {
            1u8.hash(h);
            b.hash(h);
        }
        Value::Number(n) => {
            2u8.hash(h);
            if let Some(i) = n.as_i64() {
                0u8.hash(h);
                i.hash(h);
            } else if let Some(u) = n.as_u64() {
                1u8.hash(h);
                u.hash(h);
            } else if let Some(f) = n.as_f64() {
                2u8.hash(h);
                f.to_bits().hash(h);
            }
        }
        Value::String(s) => {
            3u8.hash(h);
            s.hash(h);
        }
        Value::Array(arr) => {
            4u8.hash(h);
            arr.len().hash(h);
            for item in arr {
                hash_value(h, item);
            }
        }
        Value::Object(map) => {
            5u8.hash(h);
            map.len().hash(h);
            for (k, item) in map {
                k.hash(h);
                hash_value(h, item);
            }
        }
    }
}

pub(super) fn hash_tracks(tracks: &[Track]) -> u64 {
    let mut h = DefaultHasher::new();
    tracks.len().hash(&mut h);
    for t in tracks {
        t.tracker.hash(&mut h);
        t.library_id.hash(&mut h);
        t.media_id.hash(&mut h);
        t.url.hash(&mut h);
        t.title.hash(&mut h);
        t.last_read.to_bits().hash(&mut h);
        t.total.hash(&mut h);
        t.score.to_bits().hash(&mut h);
        t.status.hash(&mut h);
        t.started.hash(&mut h);
        t.finished.hash(&mut h);
        t.private.hash(&mut h);
    }
    h.finish()
}

pub(super) fn hash_snapshot(meta: &Option<Meta>) -> u64 {
    let mut h = DefaultHasher::new();
    match meta {
        None => 0u8.hash(&mut h),
        Some(m) => {
            let x = &m.sent;
            1u8.hash(&mut h);
            x.in_library.hash(&mut h);
            x.progress.hash(&mut h);
            x.marks.hash(&mut h);
            x.bookmarks.hash(&mut h);
            x.categories.hash(&mut h);
            x.category_orders.hash(&mut h);
            hash_tracks(&x.tracks).hash(&mut h);
        }
    }
    h.finish()
}

pub(super) fn hash_reader(r: &Option<ReaderPrefs>) -> u64 {
    let mut h = DefaultHasher::new();
    match r.as_ref().filter(|p| !p.is_empty()) {
        None => 0u8.hash(&mut h),
        Some(p) => {
            1u8.hash(&mut h);
            p.mode.hash(&mut h);
            p.double_page.hash(&mut h);
            p.shift_pages.hash(&mut h);
            p.page_gap.hash(&mut h);
            p.bg.hash(&mut h);
            p.scale.hash(&mut h);
            p.column_w.hash(&mut h);
            p.crop_borders.hash(&mut h);
            p.split_wide.hash(&mut h);
            p.side_padding.hash(&mut h);
            p.warm_strength.hash(&mut h);
            p.page_layout.hash(&mut h);
            p.rotate_wide.hash(&mut h);
            p.zoom.map(f32::to_bits).hash(&mut h);
        }
    }
    h.finish()
}

pub(super) fn hash_of<T: Hash>(v: &T) -> u64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

pub(super) fn hash_chapter_progress(map: &BTreeMap<String, ChapterProgress>) -> u64 {
    let mut h = DefaultHasher::new();
    map.len().hash(&mut h);
    for (k, p) in map {
        k.hash(&mut h);
        p.page.hash(&mut h);
        p.pages.hash(&mut h);
    }
    h.finish()
}

/// Computes independent hashes for core columns, each live child table, and each sync snapshot.
pub(super) fn series_hashes(s: &Series) -> SeriesHashes {
    let mut core = DefaultHasher::new();
    s.source.hash(&mut core);
    s.source_name.hash(&mut core);
    hash_value(&mut core, &s.manga);
    s.in_library.hash(&mut core);
    s.added_at.hash(&mut core);
    s.scanlators_chosen.hash(&mut core);
    s.independent_chapters.hash(&mut core);
    s.history_cleared_at.hash(&mut core);
    match &s.progress {
        None => 0u8.hash(&mut core),
        Some(p) => {
            1u8.hash(&mut core);
            p.chapter_url.hash(&mut core);
            p.chapter_name.hash(&mut core);
            p.page.hash(&mut core);
            p.pages.hash(&mut core);
            p.at.hash(&mut core);
        }
    }
    SeriesHashes {
        core: core.finish(),
        hidden: hash_of(&s.hidden_scanlators),
        chapter_progress: hash_chapter_progress(&s.chapter_progress),
        reader: hash_reader(&s.reader),
        live_marks: hash_of(&s.marks),
        live_bookmarks: hash_of(&s.bookmarks),
        live_categories: hash_of(&s.categories),
        live_tracks: hash_tracks(&s.tracks),
        sync: hash_snapshot(&s.sync),
        sync1: hash_snapshot(&s.sync1),
    }
}

pub(super) fn sync_marks(tx: &Transaction, series_id: i64, kind: i64, marks: &BTreeMap<String, bool>, is_new: bool) -> Res<()> {
    if !is_new {
        let existing: HashMap<String, bool> = tx
            .prepare_cached("SELECT chapter, read FROM marks WHERE series_id = ?1 AND kind = ?2")?
            .query_map(params![series_id, kind], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        let mut del = tx.prepare_cached("DELETE FROM marks WHERE series_id = ?1 AND kind = ?2 AND chapter = ?3")?;
        for ch in existing.keys() {
            if !marks.contains_key(ch) {
                del.execute(params![series_id, kind, ch])?;
            }
        }
        let mut up = tx.prepare_cached(
            "INSERT INTO marks(series_id, kind, chapter, read) VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(series_id, kind, chapter) DO UPDATE SET read = excluded.read",
        )?;
        for (ch, &read) in marks {
            if existing.get(ch) != Some(&read) {
                up.execute(params![series_id, kind, ch, read])?;
            }
        }
        return Ok(());
    }
    let mut ins = tx.prepare_cached("INSERT INTO marks(series_id, kind, chapter, read) VALUES(?1, ?2, ?3, ?4)")?;
    for (ch, &read) in marks {
        ins.execute(params![series_id, kind, ch, read])?;
    }
    Ok(())
}

pub(super) fn sync_bookmarks(tx: &Transaction, series_id: i64, kind: i64, bookmarks: &BTreeSet<String>, is_new: bool) -> Res<()> {
    if !is_new {
        let existing: HashSet<String> = tx
            .prepare_cached("SELECT chapter FROM bookmarks WHERE series_id = ?1 AND kind = ?2")?
            .query_map(params![series_id, kind], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let mut del = tx.prepare_cached("DELETE FROM bookmarks WHERE series_id = ?1 AND kind = ?2 AND chapter = ?3")?;
        for ch in &existing {
            if !bookmarks.contains(ch) {
                del.execute(params![series_id, kind, ch])?;
            }
        }
        let mut ins = tx.prepare_cached("INSERT OR IGNORE INTO bookmarks(series_id, kind, chapter) VALUES(?1, ?2, ?3)")?;
        for ch in bookmarks {
            if !existing.contains(ch) {
                ins.execute(params![series_id, kind, ch])?;
            }
        }
        return Ok(());
    }
    let mut ins = tx.prepare_cached("INSERT INTO bookmarks(series_id, kind, chapter) VALUES(?1, ?2, ?3)")?;
    for ch in bookmarks {
        ins.execute(params![series_id, kind, ch])?;
    }
    Ok(())
}

pub(super) fn sync_chapter_progress(tx: &Transaction, series_id: i64, map: &BTreeMap<String, ChapterProgress>, is_new: bool) -> Res<()> {
    if !is_new {
        let existing: HashMap<String, (i64, i64)> = tx
            .prepare_cached("SELECT chapter, page, pages FROM chapter_progress WHERE series_id = ?1")?
            .query_map([series_id], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
            .collect::<Result<_, _>>()?;
        let mut del = tx.prepare_cached("DELETE FROM chapter_progress WHERE series_id = ?1 AND chapter = ?2")?;
        for ch in existing.keys() {
            if !map.contains_key(ch) {
                del.execute(params![series_id, ch])?;
            }
        }
        let mut up = tx.prepare_cached(
            "INSERT INTO chapter_progress(series_id, chapter, page, pages) VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(series_id, chapter) DO UPDATE SET page = excluded.page, pages = excluded.pages",
        )?;
        for (ch, p) in map {
            let pair = (p.page as i64, p.pages as i64);
            if existing.get(ch) != Some(&pair) {
                up.execute(params![series_id, ch, pair.0, pair.1])?;
            }
        }
        return Ok(());
    }
    let mut ins = tx.prepare_cached("INSERT INTO chapter_progress(series_id, chapter, page, pages) VALUES(?1, ?2, ?3, ?4)")?;
    for (ch, p) in map {
        ins.execute(params![series_id, ch, p.page as i64, p.pages as i64])?;
    }
    Ok(())
}

pub(super) fn sync_hidden_scanlators(tx: &Transaction, series_id: i64, list: &[String], is_new: bool) -> Res<()> {
    if !is_new {
        let existing: HashMap<i64, String> = tx
            .prepare_cached("SELECT pos, name FROM hidden_scanlators WHERE series_id = ?1")?
            .query_map([series_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        tx.prepare_cached("DELETE FROM hidden_scanlators WHERE series_id = ?1 AND pos >= ?2")?
            .execute(params![series_id, list.len() as i64])?;
        let mut up = tx.prepare_cached(
            "INSERT INTO hidden_scanlators(series_id, pos, name) VALUES(?1, ?2, ?3)
             ON CONFLICT(series_id, pos) DO UPDATE SET name = excluded.name",
        )?;
        for (i, name) in list.iter().enumerate() {
            let pos = i as i64;
            if existing.get(&pos).map(String::as_str) != Some(name.as_str()) {
                up.execute(params![series_id, pos, name])?;
            }
        }
        return Ok(());
    }
    let mut ins = tx.prepare_cached("INSERT INTO hidden_scanlators(series_id, pos, name) VALUES(?1, ?2, ?3)")?;
    for (i, name) in list.iter().enumerate() {
        ins.execute(params![series_id, i as i64, name])?;
    }
    Ok(())
}

pub(super) fn sync_i64_pos_table(tx: &Transaction, table: &str, col: &str, series_id: i64, kind: i64, vals: &[i64], is_new: bool) -> Res<()> {
    if !is_new {
        let existing: HashMap<i64, i64> = tx
            .prepare_cached(&format!("SELECT pos, {col} FROM {table} WHERE series_id = ?1 AND kind = ?2"))?
            .query_map(params![series_id, kind], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        tx.prepare_cached(&format!("DELETE FROM {table} WHERE series_id = ?1 AND kind = ?2 AND pos >= ?3"))?
            .execute(params![series_id, kind, vals.len() as i64])?;
        let mut up = tx.prepare_cached(&format!(
            "INSERT INTO {table}(series_id, kind, pos, {col}) VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(series_id, kind, pos) DO UPDATE SET {col} = excluded.{col}"
        ))?;
        for (i, &v) in vals.iter().enumerate() {
            let pos = i as i64;
            if existing.get(&pos) != Some(&v) {
                up.execute(params![series_id, kind, pos, v])?;
            }
        }
        return Ok(());
    }
    let mut ins = tx.prepare_cached(&format!("INSERT INTO {table}(series_id, kind, pos, {col}) VALUES(?1, ?2, ?3, ?4)"))?;
    for (i, &v) in vals.iter().enumerate() {
        ins.execute(params![series_id, kind, i as i64, v])?;
    }
    Ok(())
}

pub(super) fn track_eq(a: &Track, b: &Track) -> bool {
    a.tracker == b.tracker
        && a.library_id == b.library_id
        && a.media_id == b.media_id
        && a.url == b.url
        && a.title == b.title
        && a.last_read.to_bits() == b.last_read.to_bits()
        && a.total == b.total
        && a.score.to_bits() == b.score.to_bits()
        && a.status == b.status
        && a.started == b.started
        && a.finished == b.finished
        && a.private == b.private
}

pub(super) fn sync_tracks(tx: &Transaction, series_id: i64, kind: i64, tracks: &[Track], is_new: bool) -> Res<()> {
    if !is_new {
        let existing: HashMap<i64, Track> = tx
            .prepare_cached(
                "SELECT pos, tracker, library_id, media_id, url, title, last_read, total, score, status, started, finished, private
                 FROM tracks WHERE series_id = ?1 AND kind = ?2",
            )?
            .query_map(params![series_id, kind], |r| {
                Ok((
                    r.get(0)?,
                    Track {
                        tracker: r.get(1)?,
                        library_id: r.get(2)?,
                        media_id: r.get(3)?,
                        url: r.get(4)?,
                        title: r.get(5)?,
                        last_read: r.get::<_, f64>(6)? as f32,
                        total: r.get(7)?,
                        score: r.get::<_, f64>(8)? as f32,
                        status: r.get(9)?,
                        started: r.get(10)?,
                        finished: r.get(11)?,
                        private: r.get(12)?,
                    },
                ))
            })?
            .collect::<Result<_, _>>()?;
        tx.prepare_cached("DELETE FROM tracks WHERE series_id = ?1 AND kind = ?2 AND pos >= ?3")?
            .execute(params![series_id, kind, tracks.len() as i64])?;
        let mut up = tx.prepare_cached(
            "INSERT INTO tracks(series_id, kind, pos, tracker, library_id, media_id, url, title, last_read, total, score, status, started, finished, private)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
             ON CONFLICT(series_id, kind, pos) DO UPDATE SET
                tracker = excluded.tracker, library_id = excluded.library_id, media_id = excluded.media_id, url = excluded.url, title = excluded.title,
                last_read = excluded.last_read, total = excluded.total, score = excluded.score, status = excluded.status,
                started = excluded.started, finished = excluded.finished, private = excluded.private",
        )?;
        for (i, t) in tracks.iter().enumerate() {
            let pos = i as i64;
            if existing.get(&pos).is_none_or(|old| !track_eq(old, t)) {
                up.execute(params![series_id, kind, pos, t.tracker, t.library_id, t.media_id, t.url, t.title, t.last_read as f64, t.total, t.score as f64, t.status, t.started, t.finished, t.private])?;
            }
        }
        return Ok(());
    }
    let mut ins = tx.prepare_cached(
        "INSERT INTO tracks(series_id, kind, pos, tracker, library_id, media_id, url, title, last_read, total, score, status, started, finished, private)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
    )?;
    for (i, t) in tracks.iter().enumerate() {
        ins.execute(params![series_id, kind, i as i64, t.tracker, t.library_id, t.media_id, t.url, t.title, t.last_read as f64, t.total, t.score as f64, t.status, t.started, t.finished, t.private])?;
    }
    Ok(())
}

pub(super) fn sync_reader_prefs(tx: &Transaction, series_id: i64, reader: &Option<ReaderPrefs>, is_new: bool) -> Res<()> {
    match reader.as_ref().filter(|r| !r.is_empty()) {
        None => {
            if !is_new {
                tx.prepare_cached("DELETE FROM reader_prefs WHERE series_id = ?1")?.execute([series_id])?;
            }
        }
        Some(r) => {
            tx.prepare_cached(
                "INSERT INTO reader_prefs(
                    series_id, mode, double_page, shift_pages, page_gap, bg, scale, column_w,
                    crop_borders, split_wide, side_padding, warm_strength, page_layout, rotate_wide, zoom
                 ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
                 ON CONFLICT(series_id) DO UPDATE SET
                    mode = excluded.mode, double_page = excluded.double_page, shift_pages = excluded.shift_pages, page_gap = excluded.page_gap,
                    bg = excluded.bg, scale = excluded.scale, column_w = excluded.column_w, crop_borders = excluded.crop_borders,
                    split_wide = excluded.split_wide, side_padding = excluded.side_padding, warm_strength = excluded.warm_strength,
                    page_layout = excluded.page_layout, rotate_wide = excluded.rotate_wide, zoom = excluded.zoom",
            )?
            .execute(params![
                series_id,
                r.mode,
                r.double_page.map(i64::from),
                r.shift_pages.map(i64::from),
                r.page_gap.map(i64::from),
                r.bg,
                r.scale,
                r.column_w.map(i64::from),
                r.crop_borders.map(i64::from),
                r.split_wide.map(i64::from),
                r.side_padding.map(i64::from),
                r.warm_strength.map(i64::from),
                r.page_layout,
                r.rotate_wide.map(i64::from),
                r.zoom.filter(|z| z.is_finite()).map(f64::from),
            ])?;
        }
    }
    Ok(())
}

pub(super) fn sync_sent(tx: &Transaction, series_id: i64, kind: i64, meta: Option<&Meta>, is_new: bool) -> Res<()> {
    let Some(meta) = meta else {
        if !is_new {
            for table in ["sent", "marks", "bookmarks", "sent_categories", "sent_category_orders", "tracks"] {
                tx.prepare_cached(&format!("DELETE FROM {table} WHERE series_id = ?1 AND kind = ?2"))?
                    .execute(params![series_id, kind])?;
            }
        }
        return Ok(());
    };
    let x = &meta.sent;
    let p = x.progress.as_ref();
    tx.prepare_cached(
        "INSERT INTO sent(series_id, kind, in_library, read_url, read_page, read_at) VALUES(?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(series_id, kind) DO UPDATE SET
            in_library = excluded.in_library, read_url = excluded.read_url, read_page = excluded.read_page, read_at = excluded.read_at
         WHERE in_library != excluded.in_library OR read_url IS NOT excluded.read_url
            OR read_page IS NOT excluded.read_page OR read_at IS NOT excluded.read_at",
    )?
    .execute(params![series_id, kind, x.in_library, p.map(|p| p.0.as_str()), p.map(|p| p.1 as i64), p.map(|p| p.2)])?;
    sync_marks(tx, series_id, kind, &x.marks, is_new)?;
    sync_bookmarks(tx, series_id, kind, &x.bookmarks, is_new)?;
    sync_i64_pos_table(tx, "sent_categories", "category", series_id, kind, &x.categories, is_new)?;
    sync_i64_pos_table(tx, "sent_category_orders", "category_order", series_id, kind, &x.category_orders, is_new)?;
    sync_tracks(tx, series_id, kind, &x.tracks, is_new)?;
    Ok(())
}

/// Inserts a new series or updates only the changed core columns and child tables via delta upserts.
pub(super) fn write_series_delta(
    tx: &Transaction,
    key: &str,
    pos: usize,
    s: &Series,
    new_h: &SeriesHashes,
    old: Option<&Saved>,
) -> Res<(i64, bool)> {
    let is_new = old.is_none();
    let old_h = old.map(|o| &o.hashes);
    let core_changed = old_h.is_none_or(|h| h.core != new_h.core);
    let counts_dirty = s.chapters_loaded
        && old_h.is_none_or(|h| h.core != new_h.core || h.hidden != new_h.hidden || h.live_marks != new_h.live_marks);
    let mut changed = false;

    let series_id = if core_changed {
        changed = true;
        let read = s.progress.as_ref();
        let (ch_count, unread_count) = if s.chapters_loaded {
            (s.chapters.len() as i64, s.stats().unread as i64)
        } else {
            (s.chapter_count as i64, s.unread_count as i64)
        };
        tx.prepare_cached(
            "INSERT INTO series(
                key, pos, source, source_name, manga, in_library, added_at, scanlators_chosen, independent_chapters, history_cleared_at,
                read_url, read_name, read_page, read_pages, read_at, chapter_count, unread_count
             )
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
             ON CONFLICT(key) DO UPDATE SET
                pos = excluded.pos, source = excluded.source, source_name = excluded.source_name, manga = excluded.manga, in_library = excluded.in_library,
                added_at = excluded.added_at, scanlators_chosen = excluded.scanlators_chosen, independent_chapters = excluded.independent_chapters, history_cleared_at = excluded.history_cleared_at,
                read_url = excluded.read_url, read_name = excluded.read_name, read_page = excluded.read_page, read_pages = excluded.read_pages, read_at = excluded.read_at,
                chapter_count = CASE WHEN ?18 THEN excluded.chapter_count ELSE series.chapter_count END,
                unread_count = CASE WHEN ?18 THEN excluded.unread_count ELSE series.unread_count END
             RETURNING id",
        )?
        .query_row(params![
            key,
            pos as i64,
            s.source,
            s.source_name,
            s.manga.to_string(),
            s.in_library,
            s.added_at,
            s.scanlators_chosen,
            s.independent_chapters,
            s.history_cleared_at,
            read.map(|p| p.chapter_url.as_str()),
            read.map(|p| p.chapter_name.as_str()),
            read.map(|p| p.page as i64),
            read.map(|p| p.pages as i64),
            read.map(|p| p.at),
            ch_count,
            unread_count,
            s.chapters_loaded,
        ], |r| r.get(0))?
    } else {
        let o = old.unwrap();
        if o.pos != pos {
            tx.prepare_cached("UPDATE series SET pos = ?2 WHERE id = ?1")?.execute(params![o.id, pos as i64])?;
            changed = true;
        }
        if counts_dirty {
            tx.prepare_cached(
                "UPDATE series SET chapter_count = ?2, unread_count = ?3
                 WHERE id = ?1 AND (chapter_count != ?2 OR unread_count != ?3)",
            )?
            .execute(params![o.id, s.chapters.len() as i64, s.stats().unread as i64])?;
        }
        o.id
    };

    if old_h.is_none_or(|h| h.hidden != new_h.hidden)
        && (!is_new || !s.hidden_scanlators.is_empty())
    {
        sync_hidden_scanlators(tx, series_id, &s.hidden_scanlators, is_new)?;
        changed |= !is_new;
    }
    if old_h.is_none_or(|h| h.chapter_progress != new_h.chapter_progress)
        && (!is_new || !s.chapter_progress.is_empty())
    {
        sync_chapter_progress(tx, series_id, &s.chapter_progress, is_new)?;
        changed |= !is_new;
    }
    if old_h.is_none_or(|h| h.reader != new_h.reader)
        && (!is_new || s.reader.as_ref().is_some_and(|r| !r.is_empty()))
    {
        sync_reader_prefs(tx, series_id, &s.reader, is_new)?;
        changed |= !is_new;
    }
    if old_h.is_none_or(|h| h.live_marks != new_h.live_marks)
        && (!is_new || !s.marks.is_empty())
    {
        sync_marks(tx, series_id, 0, &s.marks, is_new)?;
        changed |= !is_new;
    }
    if old_h.is_none_or(|h| h.live_bookmarks != new_h.live_bookmarks)
        && (!is_new || !s.bookmarks.is_empty())
    {
        sync_bookmarks(tx, series_id, 0, &s.bookmarks, is_new)?;
        changed |= !is_new;
    }
    if old_h.is_none_or(|h| h.live_categories != new_h.live_categories)
        && (!is_new || !s.categories.is_empty())
    {
        sync_i64_pos_table(tx, "series_categories", "category", series_id, 0, &s.categories, is_new)?;
        changed |= !is_new;
    }
    if old_h.is_none_or(|h| h.live_tracks != new_h.live_tracks)
        && (!is_new || !s.tracks.is_empty())
    {
        sync_tracks(tx, series_id, 0, &s.tracks, is_new)?;
        changed |= !is_new;
    }
    if old_h.is_none_or(|h| h.sync != new_h.sync)
        && (!is_new || s.sync.is_some())
    {
        sync_sent(tx, series_id, 1, s.sync.as_ref(), is_new)?;
        changed |= !is_new;
    }
    if old_h.is_none_or(|h| h.sync1 != new_h.sync1)
        && (!is_new || s.sync1.is_some())
    {
        sync_sent(tx, series_id, 2, s.sync1.as_ref(), is_new)?;
        changed |= !is_new;
    }
    Ok((series_id, changed))
}
