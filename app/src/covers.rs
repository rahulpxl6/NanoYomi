//! Covers load when their card is drawn, through the extension, and are cached as compact
//! `336×504` thumbnails in `covers/thumbs/` under a `cache_db`-tracked disk LRU cap.
//! Full-resolution artwork is fetched on demand only. A downloaded series with no working
//! cover borrows one from its own folder.

use crate::downloads::{chapter_name, images_in, is_archive, is_image, natural};
use crate::fs_util::{atomic_write, read_file_capped};
use crate::images::{self, ImageCache, Picture};
use crate::migrate::chapter_number;
use crate::{Source, drop_images, theme, u};
use futures::channel::oneshot;
use gpui::{
    AnyElement, Context, Entity, FontWeight, IntoElement, ObjectFit, ParentElement, RenderImage, SharedString, Styled,
    StyledImage, div, img, prelude::FluentBuilder, relative, rgb,
};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, RwLock};
use std::time::{Duration, UNIX_EPOCH};

pub const CARD_W: f32 = 168.;
pub const CARD_H: f32 = 252.;

/// Canonical on-disk thumbnail dimensions (`2×` default card size).
pub const THUMB_DISK_W: u32 = 336;
pub const THUMB_DISK_H: u32 = 504;
const THUMB_JPEG_QUALITY: u8 = 85;

/// Total disk budget for `covers/` (thumbs + full + legacy flat files).
pub const DISK_CAP_BYTES: u64 = 200 * 1024 * 1024;
/// Sub-cap for on-demand full-resolution covers so zoomed art never evicts thumbnails.
pub const FULL_CAP_BYTES: u64 = 64 * 1024 * 1024;
/// Read caps to protect RAM from corrupt or hostile local files and archives.
pub const MAX_COVER_BYTES: u64 = 32 * 1024 * 1024;
pub const MAX_LOCAL_PAGE_BYTES: u64 = 64 * 1024 * 1024;

/// Covers on disk are reused for this long before asking the site again.
const CACHE_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const DB_TOUCH_COOLDOWN_MS: i64 = 60_000;
const MEM_TOUCH_COOLDOWN_MS: u64 = 2_000;
const MAX_TOUCH_ENTRIES: usize = 8_192;

const MAX_REQUESTED: usize = 512;
const MAX_FAILED: usize = 1_024;
const MAX_MISSING: usize = 1_024;

const KIND_THUMB: u8 = 0;
const KIND_FULL: u8 = 1;
const KIND_LEGACY: u8 = 2;

const FINGERPRINT_SLICE: usize = 64 * 1024;

const FETCH_COVER: u8 = 0;
const FETCH_LOCAL: u8 = 1;
const FETCH_FILE: u8 = 2;
const FETCH_THUMB: u8 = 3;
const FETCH_ICON: u8 = 4;
const FETCH_OFFLINE: u8 = 5;

/// How many cards fit across `width` (in real pixels), and how wide each is in design points.
pub fn grid(width: f32, pad: f32, gap: f32, min: f32) -> (usize, f32) {
    let inner = (width / crate::zoom() - 2. * pad).max(min);
    let cols = (((inner + gap) / (min + gap)).floor() as usize).max(1);
    (cols, (inner - gap * (cols - 1) as f32) / cols as f32)
}

#[cfg(test)]
#[test]
fn grid_fills_the_width() {
    let (cols, w) = grid(1280., 40., 24., CARD_W);
    assert_eq!(cols, 6);
    assert!((cols as f32 * w + 5. * 24. - 1200.).abs() < 0.01);
    assert_eq!(grid(100., 40., 24., CARD_W).0, 1);
}

fn effective_scale() -> f32 {
    (crate::zoom() * crate::scale_factor()).clamp(1.0, 3.0)
}

/// Physical decode target for library/browse/hero covers, clamped to canonical disk thumb size.
pub fn cover_decode_size_for(scale: f32) -> (u32, u32) {
    let eff = if scale.is_finite() { scale.clamp(1.0, 3.0) } else { 1.0 };
    let w = (CARD_W * 1.25 * eff).round().clamp(CARD_W, THUMB_DISK_W as f32) as u32;
    let h = (CARD_H * 1.25 * eff).round().clamp(CARD_H, THUMB_DISK_H as f32) as u32;
    (w, h)
}

pub fn icon_decode_size_for(scale: f32) -> (u32, u32) {
    let eff = if scale.is_finite() { scale.clamp(1.0, 3.0) } else { 1.0 };
    let s = (44. * eff).round().clamp(32., 132.) as u32;
    (s, s)
}

pub fn tracker_thumb_size_for(scale: f32) -> (u32, u32) {
    let eff = if scale.is_finite() { scale.clamp(1.0, 3.0) } else { 1.0 };
    let w = (44. * eff).round().clamp(44., 132.) as u32;
    let h = (64. * eff).round().clamp(64., 192.) as u32;
    (w, h)
}

fn cover_decode_size() -> (u32, u32) {
    cover_decode_size_for(effective_scale())
}

fn icon_decode_size() -> (u32, u32) {
    icon_decode_size_for(effective_scale())
}

fn tracker_thumb_size() -> (u32, u32) {
    tracker_thumb_size_for(effective_scale())
}

static CACHE_DIR: OnceLock<PathBuf> = OnceLock::new();
static COVERS_GEN: AtomicU64 = AtomicU64::new(0);
/// Lock order: `EVICT_LOCK -> CACHE_GEN_LOCK -> TOUCHED_DB / cache_db::CONN`.
static EVICT_LOCK: LazyLock<Mutex<()>> = LazyLock::new(Mutex::default);
/// Coordinates `clear_cache()` against disk/DB writes so cleared caches never gain ghost rows or orphan files.
static CACHE_GEN_LOCK: LazyLock<RwLock<()>> = LazyLock::new(RwLock::default);
static COMPACTING: AtomicBool = AtomicBool::new(false);
static SHUTDOWN: AtomicBool = AtomicBool::new(false);
static TOUCHED_DB: LazyLock<Mutex<HashMap<(u64, u8), i64>>> = LazyLock::new(Mutex::default);

struct CompactingGuard;
impl Drop for CompactingGuard {
    fn drop(&mut self) {
        COMPACTING.store(false, Ordering::SeqCst);
    }
}

fn is_corrupt_image_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    !lower.contains("cancelled")
        && !lower.contains("decode queue busy")
        && !lower.contains("decode worker failed")
        && !lower.contains("image too large")
        && !lower.contains("unsupported")
        && !lower.contains("heif")
        && lower.starts_with("not an image")
}

fn is_file_url(s: &str) -> bool {
    s.len() >= 7 && s[..7].eq_ignore_ascii_case("file://")
}

fn cleanup_trash_dirs(dir: &Path, prefix: &str) {
    let Some(parent) = dir.parent() else { return };
    let Ok(entries) = std::fs::read_dir(parent) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with(prefix) && entry.file_type().is_ok_and(|t| t.is_dir()) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

pub fn shutdown() {
    SHUTDOWN.store(true, Ordering::SeqCst);
}

type InflightKey = (u64, String, String, u8);
#[derive(Clone)]
enum InflightOutcome {
    Ok(Picture),
    Err(String),
    Cancelled,
}
type Waiter = oneshot::Sender<(u64, InflightOutcome)>;
static INFLIGHT: LazyLock<Mutex<HashMap<InflightKey, Vec<Waiter>>>> = LazyLock::new(Mutex::default);

struct InflightGuard {
    key: InflightKey,
    finished: bool,
}

impl InflightGuard {
    fn complete(mut self, result: Result<Picture, String>) {
        self.finished = true;
        let outcome = match result {
            Ok(pic) => InflightOutcome::Ok(pic),
            Err(e) => InflightOutcome::Err(e),
        };
        let waiters = INFLIGHT.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.key);
        if let Some(waiters) = waiters {
            let cache_gen = self.key.0;
            for tx in waiters {
                let _ = tx.send((cache_gen, outcome.clone()));
            }
        }
    }
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        if !self.finished {
            let waiters = INFLIGHT.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.key);
            if let Some(waiters) = waiters {
                let cache_gen = self.key.0;
                for tx in waiters {
                    let _ = tx.send((cache_gen, InflightOutcome::Cancelled));
                }
            }
        }
    }
}

/// Registers in the global in-flight dedup table; returns `(rx, is_leader)`.
fn join_inflight(key: InflightKey) -> (oneshot::Receiver<(u64, InflightOutcome)>, bool) {
    let (tx, rx) = oneshot::channel();
    let mut map = INFLIGHT.lock().unwrap_or_else(|e| e.into_inner());
    match map.get_mut(&key) {
        Some(waiters) => {
            waiters.push(tx);
            (rx, false)
        }
        None => {
            map.insert(key, vec![tx]);
            (rx, true)
        }
    }
}

fn is_hex16(name: &str) -> bool {
    name.len() == 16 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

fn cleanup_stale_tmp_files(dir: &Path) {
    for sub in [dir.to_path_buf(), dir.join("thumbs"), dir.join("full")] {
        let Ok(entries) = std::fs::read_dir(sub) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let s = name.to_string_lossy();
            if s.starts_with('.') && s.ends_with(".tmp") && entry.file_type().is_ok_and(|t| t.is_file()) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

pub fn set_cache_dir(dir: PathBuf) {
    cleanup_trash_dirs(&dir, ".kuroyomi-covers-trash-");
    cleanup_stale_tmp_files(&dir);
    let found = scan_cover_dir(&dir);
    let existing_keys: HashSet<(u64, u8)> = found.iter().map(|&(id, kind, _, _)| (id, kind)).collect();
    let _ = crate::cache_db::with(|c| sync_adopted_rows(c, &found, &existing_keys));
    evict_covers_global(&dir);
    let _ = CACHE_DIR.set(dir);
}

pub fn cache_dir() -> Option<&'static Path> {
    CACHE_DIR.get().map(PathBuf::as_path)
}

fn covers_cancel_token(cache_gen: u64) -> images::CancelToken {
    images::CancelToken::Static(&COVERS_GEN, cache_gen)
}

pub fn covers_gen() -> u64 {
    COVERS_GEN.load(Ordering::SeqCst)
}

pub fn clear_cache() {
    let trash = {
        let _guard = CACHE_GEN_LOCK.write().unwrap_or_else(|e| e.into_inner());
        COVERS_GEN.fetch_add(1, Ordering::SeqCst);
        TOUCHED_DB.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let _ = crate::cache_db::with(|c| c.execute("DELETE FROM covers", []));
        CACHE_DIR.get().and_then(|dir| {
            let lp = crate::fs_util::long_path(dir);
            if !lp.exists() {
                return None;
            }
            let trash_dir = dir.with_file_name(format!(".kuroyomi-covers-trash-{}-{}", std::process::id(), now_ms()));
            if std::fs::rename(&lp, crate::fs_util::long_path(&trash_dir)).is_ok() {
                Some(trash_dir)
            } else {
                let _ = std::fs::remove_dir_all(&lp);
                None
            }
        })
    };
    if let Some(trash_dir) = trash {
        let _ = std::thread::Builder::new()
            .name("kuroyomi-cover-clear".into())
            .spawn(move || {
                let _ = std::fs::remove_dir_all(trash_dir);
            });
    }
}

/// Spawns one low-overhead background pass to shrink any pre-`L4.1.1` full-res flat cover files
/// into `covers/thumbs/` and remove the oversized originals. Skips if none exist.
pub fn spawn_legacy_compaction() {
    let Some(dir) = CACHE_DIR.get().cloned() else { return };
    let has_legacy = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| {
            e.file_type().is_ok_and(|t| t.is_file())
                && e.file_name().to_str().is_some_and(is_hex16)
        });
    if !has_legacy || COMPACTING.swap(true, Ordering::SeqCst) {
        return;
    }
    let start_gen = covers_gen();
    let spawned = std::thread::Builder::new().name("kuroyomi-cover-compact".into()).spawn(move || {
        let _compacting_guard = CompactingGuard;
        let (converted, removed, saved_bytes) = compact_legacy_dir_in(&dir, start_gen, |op| {
            let _ = crate::cache_db::with(op);
        });
        if covers_gen() == start_gen && !SHUTDOWN.load(Ordering::Relaxed) {
            evict_covers_global(&dir);
        }
        if converted > 0 || removed > 0 {
            tracing::info!(
                target: "covers",
                "compacted {converted} legacy covers, removed {removed} stale/invalid files ({:.1} MB reclaimed)",
                saved_bytes as f64 / (1024. * 1024.)
            );
        }
    });
    if spawned.is_err() {
        COMPACTING.store(false, Ordering::SeqCst);
    }
}

fn cover_id(key: &str) -> u64 {
    crate::fnv(key)
}

fn thumb_path_in(dir: &Path, id: u64) -> PathBuf {
    dir.join("thumbs").join(format!("{id:016x}"))
}

fn full_path_in(dir: &Path, id: u64) -> PathBuf {
    dir.join("full").join(format!("{id:016x}"))
}

fn legacy_path_in(dir: &Path, id: u64) -> PathBuf {
    dir.join(format!("{id:016x}"))
}

fn path_for_kind(dir: &Path, id: u64, kind: u8) -> PathBuf {
    match kind {
        KIND_THUMB => thumb_path_in(dir, id),
        KIND_FULL => full_path_in(dir, id),
        _ => legacy_path_in(dir, id),
    }
}

fn thumb_path(url: &str) -> Option<PathBuf> {
    CACHE_DIR.get().map(|d| thumb_path_in(d, cover_id(url)))
}

fn full_path(url: &str) -> Option<PathBuf> {
    CACHE_DIR.get().map(|d| full_path_in(d, cover_id(url)))
}

fn legacy_path(url: &str) -> Option<PathBuf> {
    CACHE_DIR.get().map(|d| legacy_path_in(d, cover_id(url)))
}

fn mtime_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis().min(i64::MAX as u128) as i64)
}

fn now_ms() -> i64 {
    crate::store::now_ms()
}

fn fresh(path: &Path) -> bool {
    std::fs::metadata(path).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|age| age < CACHE_TTL))
}

fn scan_sub(sub: &Path, kind: u8, out: &mut Vec<(u64, u8, u64, i64)>) {
    let Ok(entries) = std::fs::read_dir(sub) else { return };
    for e in entries.flatten() {
        let Some(name) = e.file_name().to_str().map(str::to_owned) else { continue };
        if !is_hex16(&name) {
            continue;
        }
        let Ok(id) = u64::from_str_radix(&name, 16) else { continue };
        let Ok(m) = e.metadata() else { continue };
        if !m.is_file() {
            continue;
        }
        out.push((id, kind, m.len(), mtime_ms(&m)));
    }
}

fn scan_cover_dir(dir: &Path) -> Vec<(u64, u8, u64, i64)> {
    let mut out = Vec::new();
    scan_sub(&dir.join("thumbs"), KIND_THUMB, &mut out);
    scan_sub(&dir.join("full"), KIND_FULL, &mut out);
    scan_sub(dir, KIND_LEGACY, &mut out);
    out
}

/// Inserts newly discovered files and prunes DB rows whose files vanished (FS scan runs outside DB mutex).
fn sync_adopted_rows(
    conn: &Connection,
    found: &[(u64, u8, u64, i64)],
    existing: &HashSet<(u64, u8)>,
) -> rusqlite::Result<()> {
    conn.execute_batch("BEGIN")?;
    let res = (|| -> rusqlite::Result<()> {
        let mut put = conn.prepare("INSERT OR IGNORE INTO covers(id, kind, size, used) VALUES(?1, ?2, ?3, ?4)")?;
        for &(id, kind, size, used) in found {
            put.execute(params![id as i64, kind as i64, size as i64, used])?;
        }
        let mut stale = Vec::new();
        {
            let mut stmt = conn.prepare("SELECT id, kind FROM covers")?;
            for row in stmt.query_map([], |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u8)))? {
                let key = row?;
                if !existing.contains(&key) {
                    stale.push(key);
                }
            }
        }
        if !stale.is_empty() {
            let mut del = conn.prepare("DELETE FROM covers WHERE id = ?1 AND kind = ?2")?;
            for (id, kind) in stale {
                del.execute(params![id as i64, kind as i64])?;
            }
        }
        Ok(())
    })();
    match res {
        Ok(()) => conn.execute_batch("COMMIT"),
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

#[cfg(test)]
fn adopt_in(conn: &Connection, dir: &Path) -> rusqlite::Result<()> {
    let found = scan_cover_dir(dir);
    let existing: HashSet<(u64, u8)> = found.iter().map(|&(id, kind, _, _)| (id, kind)).collect();
    sync_adopted_rows(conn, &found, &existing)
}

fn remove_cover_row(id: u64, kind: u8) {
    let _ = crate::cache_db::with(|c| c.execute("DELETE FROM covers WHERE id = ?1 AND kind = ?2", params![id as i64, kind as i64]));
    TOUCHED_DB.lock().unwrap_or_else(|e| e.into_inner()).remove(&(id, kind));
}

fn touch_cover_debounced(id: u64, kind: u8, _size: u64, cache_gen: u64) {
    let now = now_ms();
    let _guard = CACHE_GEN_LOCK.read().unwrap_or_else(|e| e.into_inner());
    if covers_gen() != cache_gen {
        return;
    }
    {
        let map = TOUCHED_DB.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&prev) = map.get(&(id, kind))
            && now >= prev
            && now - prev < DB_TOUCH_COOLDOWN_MS
        {
            return;
        }
    }
    // UPDATE-only (never INSERT, never overwrite `size`, never regress `used`).
    let updated = crate::cache_db::with(|c| {
        c.execute(
            "UPDATE covers SET used = ?3 WHERE id = ?1 AND kind = ?2 AND used < ?3",
            params![id as i64, kind as i64, now],
        )
    });
    if updated.is_some() {
        let mut map = TOUCHED_DB.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= MAX_TOUCH_ENTRIES {
            map.retain(|_, prev| now >= *prev && now - *prev < DB_TOUCH_COOLDOWN_MS);
            if map.len() >= MAX_TOUCH_ENTRIES {
                map.clear();
            }
        }
        map.insert((id, kind), now);
    }
}

/// Computes eviction candidates under `conn` without performing any filesystem syscalls while locked.
fn select_evictions(conn: &Connection, total_cap: u64, full_cap: u64) -> rusqlite::Result<Vec<(i64, u8, i64)>> {
    let mut to_delete: Vec<(i64, u8, i64)> = Vec::new();
    let mut scheduled_bytes = 0u64;
    let mut full_total = conn
        .query_row(
            "SELECT COALESCE(SUM(size), 0) FROM covers WHERE kind = ?1",
            params![KIND_FULL as i64],
            |r| r.get::<_, i64>(0),
        )?
        .max(0) as u64;
    if full_total > full_cap {
        let mut stmt = conn.prepare("SELECT id, size, used FROM covers WHERE kind = ?1 ORDER BY used ASC")?;
        for row in stmt.query_map(params![KIND_FULL as i64], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?.max(0) as u64, r.get::<_, i64>(2)?))
        })? {
            let (id, size, used) = row?;
            if full_total <= full_cap {
                break;
            }
            full_total = full_total.saturating_sub(size);
            scheduled_bytes = scheduled_bytes.saturating_add(size);
            to_delete.push((id, KIND_FULL, used));
        }
    }

    let mut total = (conn
        .query_row("SELECT COALESCE(SUM(size), 0) FROM covers", [], |r| r.get::<_, i64>(0))?
        .max(0) as u64)
        .saturating_sub(scheduled_bytes);
    if total > total_cap {
        let evicted_full: HashSet<i64> = to_delete.iter().map(|&(id, _, _)| id).collect();
        for kind in [KIND_LEGACY, KIND_FULL, KIND_THUMB] {
            if total <= total_cap {
                break;
            }
            let mut stmt = conn.prepare("SELECT id, size, used FROM covers WHERE kind = ?1 ORDER BY used ASC")?;
            for row in stmt.query_map(params![kind as i64], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?.max(0) as u64, r.get::<_, i64>(2)?))
            })? {
                let (id, size, used) = row?;
                if kind == KIND_FULL && evicted_full.contains(&id) {
                    continue;
                }
                if total <= total_cap {
                    break;
                }
                total = total.saturating_sub(size);
                to_delete.push((id, kind, used));
            }
        }
    }
    Ok(to_delete)
}

fn unlink_candidates(dir: &Path, candidates: &[(i64, u8, i64)]) -> Vec<(i64, u8, i64)> {
    let mut removed = Vec::with_capacity(candidates.len());
    for &(id, kind, used) in candidates {
        let path = path_for_kind(dir, id as u64, kind);
        match std::fs::remove_file(&path) {
            Ok(()) => removed.push((id, kind, used)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => removed.push((id, kind, used)),
            Err(_) => {}
        }
    }
    removed
}

#[cfg(test)]
fn delete_evicted_rows(conn: &Connection, removed: &[(i64, u8, i64)]) -> rusqlite::Result<()> {
    if removed.is_empty() {
        return Ok(());
    }
    conn.execute_batch("BEGIN")?;
    let tx_res = (|| -> rusqlite::Result<()> {
        let mut del = conn.prepare("DELETE FROM covers WHERE id = ?1 AND kind = ?2 AND used <= ?3")?;
        for &(id, kind, used) in removed {
            del.execute(params![id, kind as i64, used])?;
        }
        Ok(())
    })();
    match tx_res {
        Ok(()) => conn.execute_batch("COMMIT"),
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

fn evict_covers_global(dir: &Path) {
    let _evict = EVICT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let expected_gen = covers_gen();
    // Hold write guard so concurrent `save_thumb_bytes`/`save_full_bytes` cannot write a fresh file
    // between row deletion and `unlink_candidates`.
    let _gen_guard = CACHE_GEN_LOCK.write().unwrap_or_else(|e| e.into_inner());
    if covers_gen() != expected_gen {
        return;
    }
    let Some(candidates) = crate::cache_db::with(|c| select_evictions(c, DISK_CAP_BYTES, FULL_CAP_BYTES)) else {
        return;
    };
    if candidates.is_empty() {
        return;
    }
    // Delete only rows whose `used` timestamp has not advanced before unlinking so concurrent touches/writes win.
    let stale_deleted = crate::cache_db::with(|c| {
        c.execute_batch("BEGIN")?;
        let mut actually_deleted = Vec::with_capacity(candidates.len());
        let tx_res = (|| -> rusqlite::Result<()> {
            let mut del = c.prepare("DELETE FROM covers WHERE id = ?1 AND kind = ?2 AND used <= ?3")?;
            for &(id, kind, used) in &candidates {
                if del.execute(params![id, kind as i64, used])? > 0 {
                    actually_deleted.push((id, kind, used));
                }
            }
            Ok(())
        })();
        match tx_res {
            Ok(()) => {
                c.execute_batch("COMMIT")?;
                Ok(actually_deleted)
            }
            Err(e) => {
                let _ = c.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    });
    let Some(deleted_rows) = stale_deleted else { return };
    if deleted_rows.is_empty() {
        return;
    }
    let _ = unlink_candidates(dir, &deleted_rows);
    let mut touched = TOUCHED_DB.lock().unwrap_or_else(|e| e.into_inner());
    for &(id, kind, _) in &deleted_rows {
        touched.remove(&(id as u64, kind));
    }
}

#[cfg(test)]
fn evict_covers_in(conn: &Connection, dir: &Path, total_cap: u64, full_cap: u64) -> rusqlite::Result<()> {
    let candidates = select_evictions(conn, total_cap, full_cap)?;
    let removed = unlink_candidates(dir, &candidates);
    delete_evicted_rows(conn, &removed)
}

/// Encodes a resized thumbnail: JPEG q85 (~25 KB) for opaque covers, PNG when transparency is present.
fn encode_thumb(img: &image::DynamicImage) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let has_alpha = match img {
        image::DynamicImage::ImageRgba8(rgba) => rgba.pixels().any(|p| p[3] < 250),
        image::DynamicImage::ImageLumaA8(la) => la.pixels().any(|p| p[1] < 250),
        image::DynamicImage::ImageRgba16(rgba) => rgba.pixels().any(|p| p[3] < 64_000),
        image::DynamicImage::ImageLumaA16(la) => la.pixels().any(|p| p[1] < 64_000),
        _ => false,
    };
    if has_alpha {
        let mut cursor = std::io::Cursor::new(&mut out);
        img.write_to(&mut cursor, image::ImageFormat::Png).map_err(|e| e.to_string())?;
    } else {
        let rgb = img.to_rgb8();
        let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, THUMB_JPEG_QUALITY);
        enc.encode_image(&rgb).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

fn resize_thumb_and_encode(img: image::DynamicImage) -> Result<(Vec<u8>, image::DynamicImage), String> {
    let thumb = images::fill(THUMB_DISK_W, THUMB_DISK_H)(img)
        .into_iter()
        .next()
        .ok_or_else(|| "failed to resize cover".to_string())?;
    let bytes = encode_thumb(&thumb)?;
    Ok((bytes, thumb))
}

fn save_thumb_bytes(id: u64, thumb_bytes: &[u8], cache_gen: u64) -> bool {
    let Some(dir) = CACHE_DIR.get() else { return false };
    let target = thumb_path_in(dir, id);
    let saved = {
        let _guard = CACHE_GEN_LOCK.read().unwrap_or_else(|e| e.into_inner());
        if covers_gen() != cache_gen {
            return false;
        }
        if atomic_write(&target, thumb_bytes).is_ok() {
            let _ = crate::cache_db::with(|c| {
                c.execute(
                    "INSERT INTO covers(id, kind, size, used) VALUES(?1, ?2, ?3, ?4)
                     ON CONFLICT(id, kind) DO UPDATE SET size = excluded.size, used = excluded.used",
                    params![id as i64, KIND_THUMB as i64, thumb_bytes.len() as i64, now_ms()],
                )
            });
            true
        } else {
            false
        }
    };
    if saved {
        evict_covers_global(dir);
    }
    saved
}

fn save_full_bytes(id: u64, bytes: &[u8], cache_gen: u64) -> bool {
    if bytes.len() as u64 > MAX_COVER_BYTES {
        return false;
    }
    let Some(dir) = CACHE_DIR.get() else { return false };
    let target = full_path_in(dir, id);
    let saved = {
        let _guard = CACHE_GEN_LOCK.read().unwrap_or_else(|e| e.into_inner());
        if covers_gen() != cache_gen {
            return false;
        }
        if atomic_write(&target, bytes).is_ok() {
            let _ = crate::cache_db::with(|c| {
                c.execute(
                    "INSERT INTO covers(id, kind, size, used) VALUES(?1, ?2, ?3, ?4)
                     ON CONFLICT(id, kind) DO UPDATE SET size = excluded.size, used = excluded.used",
                    params![id as i64, KIND_FULL as i64, bytes.len() as i64, now_ms()],
                )
            });
            true
        } else {
            false
        }
    };
    if saved {
        evict_covers_global(dir);
    }
    saved
}

fn compact_legacy_dir_in<F>(dir: &Path, start_gen: u64, mut with_db: F) -> (usize, usize, u64)
where
    F: FnMut(&mut dyn FnMut(&Connection) -> rusqlite::Result<()>),
{
    let Ok(entries) = std::fs::read_dir(dir) else { return (0, 0, 0) };
    let mut converted = 0usize;
    let mut removed = 0usize;
    let mut saved_bytes = 0u64;
    for entry in entries.flatten() {
        if covers_gen() != start_gen || SHUTDOWN.load(Ordering::Relaxed) {
            break;
        }
        let Ok(ft) = entry.file_type() else { continue };
        if !ft.is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else { continue };
        if !is_hex16(&name) {
            continue;
        }
        let Ok(id) = u64::from_str_radix(&name, 16) else { continue };
        let path = entry.path();
        let old_len = entry.metadata().map_or(0, |m| m.len());
        let thumb_target = thumb_path_in(dir, id);
        let mut new_len = None;
        let mut safe_to_remove = std::fs::metadata(&thumb_target).is_ok_and(|m| m.len() > 0);
        if !safe_to_remove {
            let Ok(bytes) = read_file_capped(&path, MAX_COVER_BYTES, "legacy cover") else {
                // Keep unreadable/locked/oversized legacy files rather than destroying the only copy.
                continue;
            };
            match images::open_image(&bytes) {
                Ok(img) => {
                    let Ok((encoded, _)) = resize_thumb_and_encode(img) else {
                        continue;
                    };
                    let _guard = CACHE_GEN_LOCK.read().unwrap_or_else(|e| e.into_inner());
                    if covers_gen() != start_gen || SHUTDOWN.load(Ordering::Relaxed) {
                        break;
                    }
                    // Never overwrite a fresh non-empty thumb created by an active fetch while we decoded.
                    if std::fs::metadata(&thumb_target).is_ok_and(|m| m.len() > 0) {
                        safe_to_remove = true;
                    } else if atomic_write(&thumb_target, &encoded).is_ok() {
                        new_len = Some(encoded.len() as u64);
                        converted += 1;
                        safe_to_remove = true;
                        let sz = encoded.len() as i64;
                        with_db(&mut |c| {
                            c.execute_batch("BEGIN")?;
                            let r = (|| -> rusqlite::Result<()> {
                                c.execute(
                                    "INSERT INTO covers(id, kind, size, used) VALUES(?1, ?2, ?3, ?4)
                                     ON CONFLICT(id, kind) DO UPDATE SET size = excluded.size, used = excluded.used",
                                    params![id as i64, KIND_THUMB as i64, sz, now_ms()],
                                )?;
                                Ok(())
                            })();
                            match r {
                                Ok(()) => c.execute_batch("COMMIT"),
                                Err(e) => {
                                    let _ = c.execute_batch("ROLLBACK");
                                    Err(e)
                                }
                            }
                        });
                    }
                }
                Err(e) => {
                    // Only remove definitive corrupt/non-image flat files; preserve unsupported/limit-rejected/transient files.
                    safe_to_remove = is_corrupt_image_error(&e);
                }
            }
        }
        if !safe_to_remove {
            continue;
        }
        let _guard = CACHE_GEN_LOCK.read().unwrap_or_else(|e| e.into_inner());
        if covers_gen() != start_gen {
            break;
        }
        let unlinked = match std::fs::remove_file(&path) {
            Ok(()) => {
                removed += 1;
                saved_bytes = saved_bytes.saturating_add(old_len.saturating_sub(new_len.unwrap_or(0)));
                true
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
            Err(_) => false,
        };
        if unlinked {
            with_db(&mut |c| {
                c.execute("DELETE FROM covers WHERE id = ?1 AND kind = ?2", params![id as i64, KIND_LEGACY as i64])?;
                Ok(())
            });
            TOUCHED_DB.lock().unwrap_or_else(|e| e.into_inner()).remove(&(id, KIND_LEGACY));
        }
    }
    (converted, removed, saved_bytes)
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn file_url_to_path(raw: &str) -> PathBuf {
    let lower = raw.to_ascii_lowercase();
    let stripped = if lower.starts_with("file://localhost/") {
        format!("/{}", &raw["file://localhost/".len()..])
    } else if lower.starts_with("file:////") {
        let rest = raw["file:////".len()..].trim_start_matches('/');
        format!("//{rest}")
    } else if lower.starts_with("file:///") {
        let rest = &raw["file:///".len()..];
        format!("/{rest}")
    } else if lower.starts_with("file://") {
        let rest = &raw["file://".len()..];
        let b = rest.as_bytes();
        let is_drive = b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':';
        let dec = percent_decode(rest);
        let db = dec.as_bytes();
        let dec_is_drive = db.len() >= 2 && db[0].is_ascii_alphabetic() && db[1] == b':';
        if rest.starts_with('/') || is_drive || dec_is_drive {
            rest.to_string()
        } else {
            format!("//{rest}")
        }
    } else {
        raw.to_string()
    };
    let candidate = |s: &str| -> PathBuf {
        let bytes = s.as_bytes();
        // Strip leading slash only on Windows drive-letter URLs (`file:///C:/...` -> `C:/...`).
        let s = if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
            &s[1..]
        } else {
            s
        };
        PathBuf::from(s)
    };
    let literal = candidate(&stripped);
    if literal.exists() {
        return literal;
    }
    let decoded_full = candidate(&percent_decode(&stripped));
    if decoded_full.exists() {
        return decoded_full;
    }
    let no_qf = stripped.split(['?', '#']).next().unwrap_or(&stripped);
    if no_qf.len() != stripped.len() {
        return candidate(&percent_decode(no_qf));
    }
    decoded_full
}

async fn decode_and_cache_thumb(bytes: Vec<u8>, id: u64, cache_gen: u64, target_size: (u32, u32)) -> Result<(Picture, bool), String> {
    let (tw, th) = target_size;
    let (picture, thumb_bytes) = images::decode_cover_bytes_with_extra(bytes, covers_cancel_token(cache_gen), move |img| {
        let (encoded, thumb) = resize_thumb_and_encode(img)?;
        let display = if (tw, th) == (THUMB_DISK_W, THUMB_DISK_H) {
            thumb
        } else {
            images::fill(tw, th)(thumb).into_iter().next().ok_or_else(|| "failed to scale cover".to_string())?
        };
        Ok((vec![display], encoded))
    })
    .await?;
    let saved = save_thumb_bytes(id, &thumb_bytes, cache_gen);
    Ok((picture, saved))
}

async fn decode_thumb_file_hit(path: PathBuf, id: u64, kind: u8, cache_gen: u64, target_size: (u32, u32)) -> Option<Picture> {
    if covers_gen() != cache_gen {
        return None;
    }
    let bytes = read_file_capped(&path, MAX_COVER_BYTES, "cached cover").ok()?;
    let len = bytes.len() as u64;
    if kind == KIND_LEGACY {
        let (pic, saved) = decode_and_cache_thumb(bytes, id, cache_gen, target_size).await.ok()?;
        if saved && covers_gen() == cache_gen {
            let _guard = CACHE_GEN_LOCK.read().unwrap_or_else(|e| e.into_inner());
            if covers_gen() == cache_gen && std::fs::remove_file(&path).is_ok() {
                remove_cover_row(id, KIND_LEGACY);
            }
        }
        return Some(pic);
    }
    let (tw, th) = target_size;
    let pic = images::decode_cover_bytes_priority(bytes, covers_cancel_token(cache_gen), images::fill(tw, th)).await.ok()?;
    touch_cover_debounced(id, KIND_THUMB, len, cache_gen);
    Some(pic)
}

async fn load_cover_for_gen(source: &Source, cx: &mut gpui::AsyncApp, url: &str, cache_gen: u64) -> Result<Picture, String> {
    let target_size = cover_decode_size();
    if source.id == crate::local::SOURCE_ID {
        let raw_url = url.to_string();
        return cx
            .background_executor()
            .spawn(async move {
                let bytes = if is_file_url(&raw_url) {
                    read_file_capped(&file_url_to_path(&raw_url), MAX_COVER_BYTES, "local cover")?
                } else {
                    crate::local::read_cover_bytes(Path::new(&raw_url)).ok_or_else(|| "no local cover".to_string())?
                };
                images::decode_cover_bytes_priority(bytes, covers_cancel_token(cache_gen), images::fill(target_size.0, target_size.1)).await
            })
            .await;
    }

    let id = cover_id(url);
    let cached_thumb = thumb_path(url);
    let cached_legacy = legacy_path(url);

    // Check fresh disk thumbnail (or promote legacy flat file) off the UI thread.
    if cached_thumb.is_some() || cached_legacy.is_some() {
        let t = cached_thumb.clone();
        let l = cached_legacy.clone();
        let hit = cx
            .background_executor()
            .spawn(async move {
                if let Some(p) = t
                    && fresh(&p)
                    && let Some(pic) = decode_thumb_file_hit(p, id, KIND_THUMB, cache_gen, target_size).await
                {
                    return Some(pic);
                }
                if let Some(p) = l
                    && fresh(&p)
                    && let Some(pic) = decode_thumb_file_hit(p, id, KIND_LEGACY, cache_gen, target_size).await
                {
                    return Some(pic);
                }
                None
            })
            .await;
        if let Some(picture) = hit {
            return Ok(picture);
        }
    }

    if covers_gen() != cache_gen {
        return Err("cover cache cleared".into());
    }

    let downloaded = source
        .call(cx, "download", json!({ "url": url }))
        .await
        .and_then(|v| v.as_str().map(PathBuf::from).ok_or_else(|| "no file from host".to_string()));

    let path = match (downloaded, cached_thumb.clone(), cached_legacy.clone()) {
        (Ok(path), _, _) => path,
        (Err(e), t, l) => {
            let hit = cx
                .background_executor()
                .spawn(async move {
                    if let Some(p) = t
                        && let Some(pic) = decode_thumb_file_hit(p, id, KIND_THUMB, cache_gen, target_size).await
                    {
                        return Some(pic);
                    }
                    if let Some(p) = l
                        && let Some(pic) = decode_thumb_file_hit(p, id, KIND_LEGACY, cache_gen, target_size).await
                    {
                        return Some(pic);
                    }
                    None
                })
                .await;
            return hit.ok_or(e);
        }
    };

    cx.background_executor()
        .spawn(async move {
            let bytes = read_file_capped(&path, MAX_COVER_BYTES, "downloaded cover");
            let _ = std::fs::remove_file(&path);
            let bytes = bytes?;
            if covers_gen() != cache_gen {
                return Err("cover cache cleared".into());
            }
            if cached_thumb.is_some() {
                decode_and_cache_thumb(bytes, id, cache_gen, target_size).await.map(|(pic, _)| pic)
            } else {
                images::decode_cover_bytes_priority(bytes, covers_cancel_token(cache_gen), images::fill(target_size.0, target_size.1)).await
            }
        })
        .await
}

/// Loads full-resolution artwork on demand, checking `covers/full/`, legacy flat cache, remote source, then thumb fallback.
pub async fn load_full(source: Option<&Source>, cx: &mut gpui::AsyncApp, url: &str) -> Option<Picture> {
    let cache_gen = covers_gen();
    let id = cover_id(url);

    if let Some(src) = source
        && src.id == crate::local::SOURCE_ID
    {
        let raw_url = url.to_string();
        return cx
            .background_executor()
            .spawn(async move {
                let bytes = if is_file_url(&raw_url) {
                    read_file_capped(&file_url_to_path(&raw_url), MAX_COVER_BYTES, "local cover").ok()?
                } else {
                    crate::local::read_cover_bytes(Path::new(&raw_url))?
                };
                images::decode_cover_bytes_priority(bytes, covers_cancel_token(cache_gen), images::fit(1600, 2400)).await.ok()
            })
            .await;
    }

    let full = full_path(url);
    let legacy = legacy_path(url);
    let thumb = thumb_path(url);

    if let Some(hit) = cx
        .background_executor()
        .spawn({
            let full = full.clone();
            let legacy = legacy.clone();
            async move {
                if let Some(p) = full
                    && covers_gen() == cache_gen
                    && fresh(&p)
                    && let Ok(bytes) = read_file_capped(&p, MAX_COVER_BYTES, "full cover")
                {
                    let len = bytes.len() as u64;
                    if let Ok(pic) = images::decode_cover_bytes_priority(bytes, covers_cancel_token(cache_gen), images::fit(1600, 2400)).await {
                        touch_cover_debounced(id, KIND_FULL, len, cache_gen);
                        return Some(pic);
                    }
                }
                if let Some(p) = legacy
                    && covers_gen() == cache_gen
                    && let Ok(bytes) = read_file_capped(&p, MAX_COVER_BYTES, "legacy cover")
                    && let Ok(pic) = images::decode_cover_bytes_priority(bytes, covers_cancel_token(cache_gen), images::fit(1600, 2400)).await
                {
                    return Some(pic);
                }
                None
            }
        })
        .await
    {
        return Some(hit);
    }

    if let Some(src) = source
        && covers_gen() == cache_gen
        && let Ok(v) = src.call(cx, "download", json!({ "url": url })).await
        && let Some(path_str) = v.as_str()
    {
        let dl_path = PathBuf::from(path_str);
        let fetched = cx
            .background_executor()
            .spawn(async move {
                let bytes = read_file_capped(&dl_path, MAX_COVER_BYTES, "full cover").ok();
                let _ = std::fs::remove_file(&dl_path);
                let bytes = bytes?;
                if covers_gen() != cache_gen {
                    return None;
                }
                let pic = images::decode_cover_bytes_priority(bytes.clone(), covers_cancel_token(cache_gen), images::fit(1600, 2400)).await.ok()?;
                save_full_bytes(id, &bytes, cache_gen);
                Some(pic)
            })
            .await;
        if fetched.is_some() {
            return fetched;
        }
    }

    if let Some(p) = full.clone()
        && covers_gen() == cache_gen
    {
        let hit = cx
            .background_executor()
            .spawn(async move {
                let bytes = read_file_capped(&p, MAX_COVER_BYTES, "full cover").ok()?;
                images::decode_cover_bytes_priority(bytes, covers_cancel_token(cache_gen), images::fit(1600, 2400)).await.ok()
            })
            .await;
        if hit.is_some() {
            return hit;
        }
    }

    if let Some(p) = thumb
        && covers_gen() == cache_gen
    {
        return cx
            .background_executor()
            .spawn(async move {
                let bytes = read_file_capped(&p, MAX_COVER_BYTES, "cover thumb").ok()?;
                images::decode_cover_bytes_priority(bytes, covers_cancel_token(cache_gen), images::fit(1600, 2400)).await.ok()
            })
            .await;
    }
    None
}

/// The folder or archive name of the lowest numbered chapter, by name among ties and unnumbered ones.
pub fn earliest_chapter(chapters: &[Value]) -> Option<String> {
    chapters
        .iter()
        .map(|c| (chapter_number(c).unwrap_or(f64::INFINITY), chapter_name(c)))
        .min_by(|a, b| a.0.total_cmp(&b.0).then_with(|| natural(&a.1, &b.1)))
        .map(|(_, name)| name)
}

/// Names a series folder's own cover, and changes when anything at its top level is added, removed or replaced.
pub fn local_key(series: &Path) -> String {
    let mut entries: Vec<_> = std::fs::read_dir(series)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| (e.file_name(), e.metadata().ok().map(|m| (m.len(), mtime_ms(&m) / 2000))))
        .collect();
    entries.sort();
    let mut hash = std::hash::DefaultHasher::new();
    entries.hash(&mut hash);
    format!("local:{}:{:016x}", series.display(), hash.finish())
}

/// Skips hidden files and the copies macOS adds to archives.
fn visible(name: &str) -> bool {
    !name.split(['/', '\\']).any(|part| part.starts_with('.') || part == "__MACOSX")
}

fn cover_files(series: &Path) -> Vec<PathBuf> {
    let is_cover = |p: &PathBuf| p.is_file() && is_image(p) && p.file_stem().is_some_and(|s| s.eq_ignore_ascii_case("cover"));
    let mut found: Vec<PathBuf> = std::fs::read_dir(series).into_iter().flatten().flatten().map(|e| e.path()).filter(is_cover).collect();
    found.sort();
    found
}

fn fnv_update(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn read_up_to(file: &mut std::fs::File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut total = 0;
    while total < buf.len() {
        let n = file.read(&mut buf[total..])?;
        if n == 0 {
            break;
        }
        total += n;
    }
    Ok(total)
}

/// Content fingerprint over `(len, head 64 KB, tail 64 KB)` — immune to FAT32 2s mtime rounding and DST shifts.
fn archive_fingerprint(path: &Path, len: u64) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut h = fnv_update(0xcbf29ce484222325, &len.to_le_bytes());
    let head_len = (len as usize).min(FINGERPRINT_SLICE);
    let mut buf = vec![0u8; head_len];
    let n = read_up_to(&mut file, &mut buf).ok()?;
    h = fnv_update(h, &buf[..n]);
    if len > FINGERPRINT_SLICE as u64 {
        let tail_start = len.saturating_sub(FINGERPRINT_SLICE as u64).max(FINGERPRINT_SLICE as u64);
        let tail_len = (len - tail_start) as usize;
        file.seek(SeekFrom::Start(tail_start)).ok()?;
        let mut tail = vec![0u8; tail_len];
        let tn = read_up_to(&mut file, &mut tail).ok()?;
        h = fnv_update(h, &tail[..tn]);
    }
    Some(format!("{len:x}:{h:016x}"))
}

fn read_zip_entry_capped(
    zip: &mut zip::ZipArchive<std::fs::File>,
    name: &str,
    pw: &str,
) -> Option<Vec<u8>> {
    fn read_capped(zf: zip::read::ZipFile<'_, std::fs::File>) -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        zf.take(MAX_COVER_BYTES.saturating_add(1)).read_to_end(&mut bytes).ok()?;
        (bytes.len() as u64 <= MAX_COVER_BYTES).then_some(bytes)
    }
    if let Ok(zf) = zip.by_name(name) {
        // Never re-read an unencrypted oversized entry via `by_name_decrypt`.
        return read_capped(zf);
    }
    if pw.is_empty() {
        return None;
    }
    zip.by_name_decrypt(name, pw.as_bytes()).ok().and_then(read_capped)
}

/// The first page of a downloaded chapter, plus its archive cache ID when sourced from a `.cbz`/`.zip`.
fn first_page_with_id(series: &Path, chapter: &str, pw: &str) -> Option<(Vec<u8>, Option<u64>, bool)> {
    let file_name = |p: &Path| p.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
    let dir = series.join(chapter);
    if dir.is_dir() {
        let page = images_in(&dir)?.into_iter().filter(|p| visible(&file_name(p))).min_by(|a, b| crate::chapter_num::natural_cmp_filename(&file_name(a), &file_name(b)))?;
        let bytes = read_file_capped(&page, MAX_LOCAL_PAGE_BYTES, "local chapter page").ok()?;
        return Some((bytes, None, false));
    }
    let archive = std::fs::read_dir(series)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| p.is_file() && is_archive(p) && p.file_stem().is_some_and(|s| s == chapter))?;
    let meta = archive.metadata().ok()?;
    let fp = archive_fingerprint(&archive, meta.len())?;
    let id = cover_id(&format!("page:{}:{fp}", archive.display()));
    if let Some(cached) = CACHE_DIR.get().map(|d| thumb_path_in(d, id))
        && let Ok(bytes) = read_file_capped(&cached, MAX_COVER_BYTES, "cached archive cover")
    {
        return Some((bytes, Some(id), true));
    }
    read_archive_first_page(&archive, pw).map(|bytes| (bytes, Some(id), false))
}

fn read_archive_first_page(archive: &Path, pw: &str) -> Option<Vec<u8>> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(archive).ok()?).ok()?;
    let name = zip
        .file_names()
        .filter_map(Result::ok)
        .filter(|n| {
            let s = n.as_ref();
            !s.ends_with('/') && !s.ends_with('\\') && is_image(Path::new(s)) && visible(s)
        })
        .min_by(|a, b| crate::chapter_num::natural_cmp_filename(a.as_ref(), b.as_ref()))?
        .into_owned();
    read_zip_entry_capped(&mut zip, &name, pw)
}

#[cfg(test)]
fn first_page(series: &Path, chapter: &str) -> Option<Vec<u8>> {
    let pw = crate::downloads::cbz_password();
    first_page_with_id(series, chapter, &pw).map(|(b, _, _)| b)
}

/// `cover.<ext>` in the series folder, else the earliest chapter's first page. Only reads the folder.
async fn load_local(series: PathBuf, chapter: Option<String>, cache_gen: u64) -> Result<Picture, String> {
    let target_size = cover_decode_size();
    for file in cover_files(&series) {
        if let Ok(bytes) = read_file_capped(&file, MAX_COVER_BYTES, "local cover")
            && let Ok(picture) = images::decode_cover_bytes_priority(bytes, covers_cancel_token(cache_gen), images::fill(target_size.0, target_size.1)).await
        {
            return Ok(picture);
        }
    }
    let pw = crate::downloads::cbz_password();
    let chapter_name = chapter.ok_or_else(|| format!("{}: no cover or page", series.display()))?;
    let (bytes, cache_id, from_cache) = first_page_with_id(&series, &chapter_name, &pw)
        .ok_or_else(|| format!("{}: no cover or page", series.display()))?;
    if let Some(id) = cache_id {
        if from_cache {
            let len = bytes.len() as u64;
            match images::decode_cover_bytes_priority(bytes, covers_cancel_token(cache_gen), images::fill(target_size.0, target_size.1)).await {
                Ok(pic) => {
                    touch_cover_debounced(id, KIND_THUMB, len, cache_gen);
                    return Ok(pic);
                }
                Err(e) if !is_corrupt_image_error(&e) => {
                    return Err(e);
                }
                Err(_) => {}
            }
            // Corrupt cached archive thumb: remove it only if cache gen matches, then regenerate from the archive.
            if let Some(dir) = CACHE_DIR.get() {
                let _guard = CACHE_GEN_LOCK.read().unwrap_or_else(|e| e.into_inner());
                if covers_gen() != cache_gen {
                    return Err("cover cache cleared".into());
                }
                let _ = std::fs::remove_file(thumb_path_in(dir, id));
                remove_cover_row(id, KIND_THUMB);
            }
            let archive = std::fs::read_dir(&series)
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .find(|p| p.is_file() && is_archive(p) && p.file_stem().is_some_and(|s| s == chapter_name.as_str()))
                .ok_or_else(|| format!("{}: archive vanished", series.display()))?;
            let fresh_bytes = read_archive_first_page(&archive, &pw)
                .ok_or_else(|| format!("{}: no cover or page", series.display()))?;
            return decode_and_cache_thumb(fresh_bytes, id, cache_gen, target_size).await.map(|(pic, _)| pic);
        }
        decode_and_cache_thumb(bytes, id, cache_gen, target_size).await.map(|(pic, _)| pic)
    } else {
        images::decode_cover_bytes_priority(bytes, covers_cancel_token(cache_gen), images::fill(target_size.0, target_size.1)).await
    }
}

/// A downloaded series' folder, its earliest chapter and the key its own cover is cached under.
pub struct Folder {
    pub dir: PathBuf,
    pub chapter: Option<String>,
    pub key: String,
}

pub enum Fetch {
    Cover(Source),
    /// A series folder and its earliest chapter, for when the normal cover won't load.
    Local(PathBuf, Option<String>),
    /// A custom local cover image file set via `SeriesOverride.cover_path`.
    File(PathBuf),
    Icon,
    /// A tracker's search result, fetched without an extension.
    Thumb,
}

fn fetch_kind(how: &Option<Fetch>) -> u8 {
    match how {
        Some(Fetch::Cover(_)) => FETCH_COVER,
        Some(Fetch::Local(_, _)) => FETCH_LOCAL,
        Some(Fetch::File(_)) => FETCH_FILE,
        Some(Fetch::Thumb) => FETCH_THUMB,
        Some(Fetch::Icon) => FETCH_ICON,
        None => FETCH_OFFLINE,
    }
}

async fn fetch(how: Fetch, cx: &mut gpui::AsyncApp, url: &str, cache_gen: u64) -> Result<Picture, String> {
    match how {
        Fetch::Cover(source) => load_cover_for_gen(&source, cx, url, cache_gen).await,
        Fetch::Local(series, chapter) => cx.background_executor().spawn(load_local(series, chapter, cache_gen)).await,
        Fetch::File(path) => {
            let size = cover_decode_size();
            cx.background_executor()
                .spawn(async move {
                    let bytes = read_file_capped(&path, MAX_COVER_BYTES, "override cover")?;
                    images::decode_cover_bytes_priority(bytes, covers_cancel_token(cache_gen), images::fill(size.0, size.1)).await
                })
                .await
        }
        Fetch::Thumb => {
            let url = url.to_string();
            let size = tracker_thumb_size();
            cx.background_executor()
                .spawn(async move {
                    images::decode_cover_bytes_priority(crate::extensions::fetch_icon(&url)?, covers_cancel_token(cache_gen), images::fill(size.0, size.1)).await
                })
                .await
        }
        Fetch::Icon => {
            let url = url.to_string();
            let size = icon_decode_size();
            cx.background_executor()
                .spawn(async move {
                    images::decode_cover_bytes_priority(crate::extensions::fetch_icon(&url)?, covers_cancel_token(cache_gen), images::fill(size.0, size.1)).await
                })
                .await
        }
    }
}

struct BoundedSet {
    cap: usize,
    set: HashSet<String>,
    order: VecDeque<String>,
}

impl BoundedSet {
    fn new(cap: usize) -> Self {
        BoundedSet { cap, set: HashSet::new(), order: VecDeque::new() }
    }

    fn contains(&self, key: &str) -> bool {
        self.set.contains(key)
    }

    fn len(&self) -> usize {
        self.set.len()
    }

    fn insert(&mut self, key: String) -> bool {
        if self.set.contains(&key) {
            return false;
        }
        if self.cap > 0 && self.set.len() >= self.cap
            && let Some(oldest) = self.order.pop_front()
        {
            self.set.remove(&oldest);
        }
        self.set.insert(key.clone());
        self.order.push_back(key);
        true
    }

    fn remove(&mut self, key: &str) -> bool {
        if self.set.remove(key) {
            if let Some(pos) = self.order.iter().position(|k| k == key) {
                self.order.remove(pos);
            }
            true
        } else {
            false
        }
    }

    fn clear(&mut self) {
        self.set.clear();
        self.order.clear();
    }
}

pub struct Covers {
    cache_gen: u64,
    requested: BoundedSet,
    failed: BoundedSet,
    /// Not on disk while its extension isn't loaded. Tried again once there's a source to fetch from.
    missing: BoundedSet,
}

impl Default for Covers {
    fn default() -> Self {
        Covers {
            cache_gen: 0,
            requested: BoundedSet::new(MAX_REQUESTED),
            failed: BoundedSet::new(MAX_FAILED),
            missing: BoundedSet::new(MAX_MISSING),
        }
    }
}

impl Covers {
    fn sync_gen(&mut self) -> u64 {
        let cur_gen = covers_gen();
        if self.cache_gen != cur_gen {
            self.cache_gen = cur_gen;
            self.requested.clear();
            self.failed.clear();
            self.missing.clear();
        }
        cur_gen
    }

    /// `get`, borrowing from a downloaded series' folder once the normal cover can't be loaded.
    pub fn get_or_borrow<V: 'static>(
        &mut self,
        cache: &Entity<ImageCache>,
        how: Option<Fetch>,
        url: Option<&str>,
        folder: Option<&Folder>,
        field: fn(&mut V) -> &mut Covers,
        cx: &mut Context<V>,
    ) -> Option<Arc<RenderImage>> {
        let offline = how.is_none();
        let image = self.get(cache, how, url, field, cx);
        let gave_up = url.is_none_or(|u| self.failed.contains(u) || (offline && self.missing.contains(u)));
        match folder {
            Some(f) if image.is_none() && gave_up => self.get(cache, Some(Fetch::Local(f.dir.clone(), f.chapter.clone())), Some(&f.key), field, cx),
            _ => image,
        }
    }

    /// Returns an already-decoded cover without starting a background fetch (used for off-screen cards).
    pub fn peek(&self, cache: &Entity<ImageCache>, url: Option<&str>, cx: &gpui::App) -> Option<Arc<RenderImage>> {
        let url = url?;
        if self.cache_gen != covers_gen() {
            return None;
        }
        cache.read(cx).peek_cover(url).and_then(|p| p.first().cloned())
    }

    /// The cover if it's decoded, otherwise starts (or joins a global in-flight) load and redraws when it's in.
    pub fn get<V: 'static>(
        &mut self,
        cache: &Entity<ImageCache>,
        how: Option<Fetch>,
        url: Option<&str>,
        field: fn(&mut V) -> &mut Covers,
        cx: &mut Context<V>,
    ) -> Option<Arc<RenderImage>> {
        let cur_gen = self.sync_gen();
        let url = url?;
        let is_icon = matches!(how, Some(Fetch::Icon));
        let now = now_ms().max(0) as u64;
        if is_icon {
            if let Some((picture, stale)) = cache.read(cx).peek_icon_stale(url, now, MEM_TOUCH_COOLDOWN_MS) {
                if stale {
                    cache.update(cx, |c, _| c.touch_icon(url, now));
                }
                return picture.first().cloned();
            }
        } else if let Some((picture, stale)) = cache.read(cx).peek_cover_stale(url, now, MEM_TOUCH_COOLDOWN_MS) {
            if stale {
                cache.update(cx, |c, _| c.touch_cover(url, now));
            }
            return picture.first().cloned();
        }

        let offline = how.is_none();
        if self.failed.contains(url)
            || (offline && self.missing.contains(url))
            || self.requested.contains(url)
            || self.requested.len() >= MAX_REQUESTED
        {
            return None;
        }
        let url_owned = url.to_string();
        self.requested.insert(url_owned.clone());

        let source_scope = match &how {
            Some(Fetch::Cover(src)) => src.id.clone(),
            _ => String::new(),
        };
        let key: InflightKey = (cur_gen, source_scope, url_owned.clone(), fetch_kind(&how));
        let (rx, is_leader) = join_inflight(key.clone());

        if is_leader {
            let leader_url = url_owned.clone();
            let guard = InflightGuard { key, finished: false };
            cx.to_async()
                .spawn(async move |app| {
                    let result = match how {
                        Some(how) => fetch(how, app, &leader_url, cur_gen).await,
                        // The extension is gone, so only a cover saved on disk can show.
                        None => {
                            if covers_gen() != cur_gen {
                                Err("cover cache cleared".into())
                            } else {
                                let id = cover_id(&leader_url);
                                let t = thumb_path(&leader_url);
                                let l = legacy_path(&leader_url);
                                let size = cover_decode_size();
                                app.background_executor()
                                    .spawn(async move {
                                        if let Some(p) = t
                                            && let Some(pic) = decode_thumb_file_hit(p, id, KIND_THUMB, cur_gen, size).await
                                        {
                                            return Ok(pic);
                                        }
                                        if let Some(p) = l
                                            && let Some(pic) = decode_thumb_file_hit(p, id, KIND_LEGACY, cur_gen, size).await
                                        {
                                            return Ok(pic);
                                        }
                                        Err("no cached cover".into())
                                    })
                                    .await
                            }
                        }
                    };
                    guard.complete(result);
                })
                .detach();
        }

        let cache = cache.clone();
        cx.spawn(async move |this, cx| {
            let received = rx.await.unwrap_or((cur_gen, InflightOutcome::Cancelled));
            let _ = this.update(cx, |view, cx| {
                let covers = field(view);
                if covers.cache_gen == cur_gen {
                    covers.requested.remove(&url_owned);
                }
                let (res_gen, outcome) = received;
                if res_gen != covers_gen() {
                    if let InflightOutcome::Ok(picture) = outcome {
                        drop_images(cx, None, picture.to_vec());
                    }
                    return;
                }
                covers.sync_gen();
                match outcome {
                    InflightOutcome::Ok(picture) => {
                        covers.missing.remove(&url_owned);
                        let now = now_ms().max(0) as u64;
                        let evicted: Vec<Arc<RenderImage>> = if is_icon {
                            cache.update(cx, |c, _| c.insert_icon_at(url_owned, picture, now))
                        } else {
                            cache.update(cx, |c, _| c.insert_cover_at(url_owned, picture, now))
                        };
                        drop_images(cx, None, evicted);
                    }
                    InflightOutcome::Cancelled => return,
                    InflightOutcome::Err(_) if offline => {
                        covers.missing.insert(url_owned);
                    }
                    InflightOutcome::Err(e) => {
                        tracing::warn!(target: "covers", "cover: {e}");
                        covers.failed.insert(url_owned);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        None
    }
}

/// Shows the title in display caps until the image loads. `badge` is the count in the corner.
pub fn cover(image: Option<Arc<RenderImage>>, title: &str, w: f32, h: f32, badge: usize) -> AnyElement {
    cover_with_downloads(image, title, w, h, badge, 0, false)
}

pub fn download_icon(color: u32) -> gpui::Svg {
    gpui::svg().path("icons/downloaded.svg").flex_none().size(u(12.)).text_color(rgb(color))
}

fn pill() -> gpui::Div {
    div()
        .min_w(u(24.))
        .h(u(24.))
        .px(u(7.))
        .rounded(u(12.))
        .bg(rgb(theme::bg()))
        .flex()
        .items_center()
        .justify_center()
        .gap(u(4.))
        .font_family(crate::fonts::mono())
        .text_size(u(12.))
        .text_color(rgb(theme::text()))
}

/// Overlay badge for Browse and Global Search cards already in the user's library.
pub fn in_library_badge() -> AnyElement {
    div()
        .absolute()
        .top(u(8.))
        .left(u(8.))
        .h(u(22.))
        .px(u(8.))
        .rounded(u(11.))
        .bg(rgb(theme::accent()))
        .flex()
        .items_center()
        .gap(u(4.))
        .font_family(crate::fonts::mono())
        .text_size(u(10.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(theme::on(theme::accent())))
        .child(crate::check(10., theme::on(theme::accent())))
        .child("IN LIBRARY")
        .into_any_element()
}

/// Wraps a cover in a subtle dim + badge when it's already saved in the library.
pub fn mark_in_library(cover: AnyElement, in_library: bool) -> AnyElement {
    if !in_library {
        return cover;
    }
    div()
        .relative()
        .child(cover)
        .child(div().absolute().inset_0().rounded(u(4.)).bg(gpui::rgba(0x00000066)))
        .child(in_library_badge())
        .into_any_element()
}

/// A cover that also counts downloaded chapters, left of the badge.
pub fn cover_with_downloads(image: Option<Arc<RenderImage>>, title: &str, w: f32, h: f32, badge: usize, downloads: usize, reserve_icon: bool) -> AnyElement {
    div()
        .relative()
        .flex_none()
        .w(u(w))
        .h(u(h))
        .rounded(u(4.))
        .overflow_hidden()
        .bg(rgb(theme::surface()))
        .map(|d| match image {
            Some(image) => d.child(img(image).size_full().object_fit(ObjectFit::Cover)),
            None => d.flex().items_end().map(|d| if w < 64. { d.p_1() } else { d.p_3() }).child(
                div()
                    .font_family(crate::fonts::display())
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .text_size(u((w / 8.).clamp(8., 26.)))
                    .line_height(relative(1.))
                    .text_color(rgb(theme::text()))
                    .line_clamp(4)
                    .child(SharedString::from(title.to_uppercase())),
            ),
        })
        .when(badge > 0 || downloads > 0, |d| {
            d.child(
                div()
                    .absolute()
                    .top(u(8.))
                    .when(reserve_icon, |d| d.left(u(8.)).right(u(40.)).flex_wrap())
                    .when(!reserve_icon, |d| d.right(u(8.)).when(downloads > 0, |d| d.left(u(72.)).flex_wrap().justify_end()))
                    .flex()
                    .gap(u(4.))
                    .children((downloads > 0).then(|| pill().child(download_icon(theme::text())).child(downloads.to_string())))
                    .children((badge > 0).then(|| pill().child(badge.to_string()))),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kuroyomi-cover-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_series_folder_stands_in_for_its_cover() {
        let ch = |name: &str| json!({ "name": name });
        assert_eq!(earliest_chapter(&[ch("Chapter 10"), ch("Extra"), ch("Chapter 2")]).as_deref(), Some("Chapter 2"));
        assert_eq!(earliest_chapter(&[ch("Vol 10"), ch("Vol 2")]).as_deref(), Some("Vol 2"));

        let root = temp_dir("folder");
        let pages = root.join("Chapter 1");
        std::fs::create_dir_all(&pages).unwrap();
        for name in ["10.jpg", "2.jpg", "._1.jpg", "ComicInfo.xml"] {
            std::fs::write(pages.join(name), name).unwrap();
        }
        assert_eq!(first_page(&root, "Chapter 1").unwrap(), b"2.jpg");

        let mut zip = zip::ZipWriter::new(std::fs::File::create(root.join("Chapter 2.CBZ")).unwrap());
        for name in ["__MACOSX/0.jpg", "p10.png", "p9.png", ".hidden.png"] {
            zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            std::io::Write::write_all(&mut zip, name.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        assert_eq!(first_page(&root, "Chapter 2").unwrap(), b"p9.png");

        // AES-256 encrypted CBZ falls back to cbz_password cleanly.
        let mut enc_zip = zip::ZipWriter::new(std::fs::File::create(root.join("Chapter 3.cbz")).unwrap());
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored)
            .with_aes_encryption(zip::AesMode::Aes256, "secret-pw");
        enc_zip.start_file("001.jpg", opts).unwrap();
        std::io::Write::write_all(&mut enc_zip, b"secret-cover").unwrap();
        enc_zip.finish().unwrap();
        assert!(first_page_with_id(&root, "Chapter 3", "wrong").is_none());
        assert_eq!(first_page_with_id(&root, "Chapter 3", "secret-pw").unwrap().0, b"secret-cover");

        let before = local_key(&root);
        assert!(cover_files(&root).is_empty());
        std::fs::write(root.join("Cover.JPG"), b"art").unwrap();
        assert_eq!(cover_files(&root), [root.join("Cover.JPG")]);
        assert_ne!(local_key(&root), before);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn archive_fingerprint_tracks_content_not_timestamps() {
        let dir = temp_dir("fp");
        let a = dir.join("a.cbz");
        let b = dir.join("b.cbz");
        std::fs::write(&a, b"identical-archive-bytes").unwrap();
        std::fs::write(&b, b"identical-archive-bytes").unwrap();
        let fa = archive_fingerprint(&a, 23).unwrap();
        let fb = archive_fingerprint(&b, 23).unwrap();
        assert_eq!(fa, fb, "different files with identical content share fingerprint regardless of FAT32 timestamps");
        std::fs::write(&b, b"different-archive-bytes").unwrap();
        assert_ne!(fa, archive_fingerprint(&b, 23).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bounded_set_evicts_oldest_and_respects_cap() {
        let mut s = BoundedSet::new(3);
        assert!(s.insert("a".into()));
        assert!(!s.insert("a".into()));
        assert!(s.insert("b".into()));
        assert!(s.insert("c".into()));
        assert!(s.insert("d".into()));
        assert!(!s.contains("a"));
        assert!(s.contains("b") && s.contains("c") && s.contains("d"));
        assert_eq!(s.len(), 3);
        assert!(s.remove("c"));
        assert!(!s.contains("c"));
        assert_eq!(s.len(), 2);
        s.clear();
        assert_eq!(s.len(), 0);
    }

    #[test]
    fn decode_sizes_scale_with_dpi_and_zoom() {
        assert_eq!(cover_decode_size_for(1.0), (210, 315));
        assert_eq!(cover_decode_size_for(1.5), (315, 473));
        assert_eq!(cover_decode_size_for(2.0), (THUMB_DISK_W, THUMB_DISK_H));
        assert_eq!(cover_decode_size_for(3.0), (THUMB_DISK_W, THUMB_DISK_H));
        assert_eq!(icon_decode_size_for(1.0), (44, 44));
        assert_eq!(icon_decode_size_for(2.0), (88, 88));
        assert_eq!(icon_decode_size_for(3.0), (132, 132));
        assert_eq!(tracker_thumb_size_for(1.0), (44, 64));
        assert_eq!(tracker_thumb_size_for(2.0), (88, 128));
    }

    #[test]
    fn file_url_to_path_handles_windows_posix_and_percent_encoding() {
        assert_eq!(file_url_to_path("file:///C:/Manga/One%20Piece/cover.jpg"), PathBuf::from("C:/Manga/One Piece/cover.jpg"));
        assert_eq!(file_url_to_path("file://C:/cover.png"), PathBuf::from("C:/cover.png"));
        assert_eq!(file_url_to_path("file://localhost/C:/cover.png"), PathBuf::from("C:/cover.png"));
        assert_eq!(file_url_to_path("file:///home/user/My%20Manga/cover.jpg"), PathBuf::from("/home/user/My Manga/cover.jpg"));
    }

    #[test]
    fn inflight_key_distinguishes_sources_for_identical_urls() {
        let a: InflightKey = (1, "src-a".into(), "https://x/c.jpg".into(), FETCH_COVER);
        let b: InflightKey = (1, "src-b".into(), "https://x/c.jpg".into(), FETCH_COVER);
        assert_ne!(a, b);
    }

    #[test]
    fn disk_lru_evicts_full_and_legacy_before_thumbs() {
        let dir = temp_dir("lru");
        std::fs::create_dir_all(dir.join("thumbs")).unwrap();
        std::fs::create_dir_all(dir.join("full")).unwrap();
        let conn = crate::cache_db::memory();

        for (id, kind, size, used) in [
            (1u64, KIND_THUMB, 100usize, 10i64),
            (2u64, KIND_THUMB, 100usize, 20i64),
            (3u64, KIND_FULL, 100usize, 30i64),
            (4u64, KIND_FULL, 100usize, 40i64),
            (5u64, KIND_LEGACY, 100usize, 50i64),
        ] {
            let p = path_for_kind(&dir, id, kind);
            std::fs::write(&p, vec![0u8; size]).unwrap();
            conn.execute(
                "INSERT INTO covers(id, kind, size, used) VALUES(?1, ?2, ?3, ?4)",
                params![id as i64, kind as i64, size as i64, used],
            )
            .unwrap();
        }
        // full_cap=100 evicts oldest full (id=3); total_cap=200 then evicts legacy (id=5) and remaining full (id=4), keeping both thumbs!
        evict_covers_in(&conn, &dir, 200, 100).unwrap();
        assert!(thumb_path_in(&dir, 1).exists());
        assert!(thumb_path_in(&dir, 2).exists());
        assert!(!full_path_in(&dir, 3).exists());
        assert!(!full_path_in(&dir, 4).exists());
        assert!(!legacy_path_in(&dir, 5).exists());
        let left: i64 = conn.query_row("SELECT count(*) FROM covers", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compact_legacy_dir_shrinks_large_cover_and_removes_invalid() {
        let dir = temp_dir("compact");
        let conn = crate::cache_db::memory();
        let big_img = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(1000, 1500, image::Rgb([120, 80, 200])));
        let mut big_png = Vec::new();
        big_img.write_to(&mut std::io::Cursor::new(&mut big_png), image::ImageFormat::Png).unwrap();
        let valid_id = 0x1111_2222_3333_4444u64;
        let bad_id = 0xaaaa_bbbb_cccc_ddddu64;
        std::fs::write(legacy_path_in(&dir, valid_id), &big_png).unwrap();
        std::fs::write(legacy_path_in(&dir, bad_id), b"not-an-image").unwrap();
        adopt_in(&conn, &dir).unwrap();
        assert_eq!(conn.query_row("SELECT count(*) FROM covers", [], |r| r.get::<_, i64>(0)).unwrap(), 2);

        let (converted, removed, _) = compact_legacy_dir_in(&dir, covers_gen(), |f| f(&conn).unwrap());
        assert_eq!(converted, 1);
        assert_eq!(removed, 2);
        assert!(!legacy_path_in(&dir, valid_id).exists());
        assert!(!legacy_path_in(&dir, bad_id).exists());
        let thumb_bytes = std::fs::read(thumb_path_in(&dir, valid_id)).unwrap();
        let decoded = image::load_from_memory(&thumb_bytes).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (THUMB_DISK_W, THUMB_DISK_H));
        assert_eq!(conn.query_row("SELECT count(*) FROM covers WHERE kind = 0", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        assert_eq!(conn.query_row("SELECT count(*) FROM covers WHERE kind = 2", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        // Oversized legacy file must NOT be deleted when read_file_capped refuses it.
        let huge_id = 0x1234_5678_9abc_def0u64;
        let huge_path = legacy_path_in(&dir, huge_id);
        std::fs::File::create(&huge_path).unwrap().set_len(MAX_COVER_BYTES + 1).unwrap();
        let (c2, r2, _) = compact_legacy_dir_in(&dir, covers_gen(), |f| f(&conn).unwrap());
        assert_eq!((c2, r2), (0, 0));
        assert!(huge_path.exists(), "oversized legacy cover must be preserved instead of deleted");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn adopt_prunes_missing_db_rows_and_cleans_tmp_files() {
        let dir = temp_dir("adopt-prune");
        std::fs::create_dir_all(dir.join("thumbs")).unwrap();
        let conn = crate::cache_db::memory();
        let live_id = 0x0000_0000_0000_0001u64;
        let ghost_id = 0x0000_0000_0000_0002u64;
        std::fs::write(thumb_path_in(&dir, live_id), b"ok").unwrap();
        std::fs::write(dir.join("thumbs").join(".dead.123.1.tmp"), b"tmp").unwrap();
        conn.execute(
            "INSERT INTO covers(id, kind, size, used) VALUES(?1, ?2, 10, 10)",
            params![ghost_id as i64, KIND_THUMB as i64],
        )
        .unwrap();
        cleanup_stale_tmp_files(&dir);
        assert!(!dir.join("thumbs").join(".dead.123.1.tmp").exists());
        adopt_in(&conn, &dir).unwrap();
        let ids: Vec<i64> = conn
            .prepare("SELECT id FROM covers ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(ids, vec![live_id as i64]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn transparent_cover_encodes_png_and_opaque_encodes_jpeg() {
        let opaque = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(10, 10, image::Rgb([10, 20, 30])));
        let jpg = encode_thumb(&opaque).unwrap();
        assert_eq!(image::guess_format(&jpg).unwrap(), image::ImageFormat::Jpeg);

        let mut rgba = image::RgbaImage::from_pixel(10, 10, image::Rgba([10, 20, 30, 255]));
        rgba.put_pixel(0, 0, image::Rgba([10, 20, 30, 0]));
        let png = encode_thumb(&image::DynamicImage::ImageRgba8(rgba)).unwrap();
        assert_eq!(image::guess_format(&png).unwrap(), image::ImageFormat::Png);
    }

    #[test]
    fn file_url_and_corrupt_error_guards_cover_edge_cases() {
        assert!(is_file_url("FILE:///C:/cover.png"));
        assert!(!is_file_url("https://example.com/a.jpg"));
        assert_eq!(file_url_to_path("file:////server/share/cover.jpg"), PathBuf::from("//server/share/cover.jpg"));
        assert_eq!(file_url_to_path("file://C%3A/cover.jpg"), PathBuf::from("C:/cover.jpg"));
        assert_eq!(file_url_to_path("file:///C:/cover.jpg?v=2#frag"), PathBuf::from("C:/cover.jpg"));

        assert!(is_corrupt_image_error("not an image (invalid PNG)"));
        assert!(!is_corrupt_image_error("cancelled"));
        assert!(!is_corrupt_image_error("decode queue busy"));
        assert!(!is_corrupt_image_error("image too large (20000x20000)"));
        assert!(!is_corrupt_image_error("unsupported animated AVIF sequence"));
    }
}
