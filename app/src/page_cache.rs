//! Chapter pages kept on disk in sharded `pages/xx/` buckets up to a size cap.
//! Uses deterministic FNV-1a 64-bit IDs paired with SHA-256 tags to prevent collisions,
//! batches read-touch timestamps in RAM (flushing every 7s), coordinates `put`/`evict`/`clear`,
//! bounds incognito cache size, and uses Windows `\\?\` long paths for all filesystem operations.

use crate::fs_util::{long_path, move_file_atomic, read_file_capped};
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

static DIR: OnceLock<PathBuf> = OnceLock::new();
static INCOGNITO_DIR: OnceLock<PathBuf> = OnceLock::new();
static INCOGNITO_SESSION: AtomicU64 = AtomicU64::new(0);
static CAP_BYTES: AtomicU64 = AtomicU64::new(1024 * 1024 * 1024);

/// Lock order (outer -> inner): `EVICT_LOCK` -> `CACHE_LOCK` -> `PENDING_TOUCHES` -> `cache_db::CONN`.
static EVICT_LOCK: LazyLock<Mutex<()>> = LazyLock::new(Mutex::default);
static CACHE_LOCK: LazyLock<RwLock<()>> = LazyLock::new(RwLock::default);
static PENDING_TOUCHES: LazyLock<Mutex<HashMap<PageKey, i64>>> = LazyLock::new(Mutex::default);
static LAST_FLUSH_ATTEMPT: LazyLock<Mutex<Instant>> = LazyLock::new(|| Mutex::new(Instant::now()));
static FLUSHER_RUNNING: AtomicBool = AtomicBool::new(false);

/// Independent incognito lock + in-memory LRU index (never stored in `cache_db`).
static INCOGNITO_STATE: LazyLock<Mutex<IncognitoState>> = LazyLock::new(Mutex::default);

pub const CAPS_MB: [u32; 4] = [256, 512, 1024, 2048];
pub const DEFAULT_MB: u32 = 1024;
/// Upper bound on temporary incognito pages (further clamped to the active page cache cap).
pub const MAX_INCOGNITO_BYTES: u64 = 256 * 1024 * 1024;
/// Cap on reading a single cached page file into RAM.
pub const MAX_PAGE_BYTES: u64 = 128 * 1024 * 1024;

const TOUCH_FLUSH_INTERVAL: Duration = Duration::from_secs(7);
const TOUCH_FLUSH_COUNT: usize = 256;
const MAX_PENDING_TOUCHES: usize = 4_096;

type PageTag = [u8; 32];
type PageKey = (u64, PageTag);
type AdoptedPage = (u64, PageTag, u64, i64);
type EvictRow = (u64, PageTag, u64);
type EvictPlan = (u64, Vec<EvictRow>);

struct ScanReport {
    found: Vec<AdoptedPage>,
    legacy_removed: usize,
    legacy_bytes: u64,
}

#[derive(Default)]
struct IncognitoState {
    used: u64,
    tick: u64,
    entries: HashMap<PageKey, (u64, u64)>,
}

fn now() -> i64 {
    crate::store::now_ms()
}

fn hash_key(key: &str) -> PageKey {
    let id = crate::fnv(key);
    let mut hasher = Sha256::new();
    hasher.update(key.as_bytes());
    let tag: PageTag = hasher.finalize().into();
    (id, tag)
}

fn hex_tag(tag: &PageTag) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in tag {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn is_lower_hex(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn parse_hex_tag(s: &str) -> Option<PageTag> {
    if s.len() != 64 || !is_lower_hex(s) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn shard_rel(id: u64, tag: &PageTag) -> PathBuf {
    let shard = format!("{:02x}", id & 0xff);
    let file = format!("{id:016x}_{}", hex_tag(tag));
    Path::new(&shard).join(file)
}

fn path_for_key(root: &Path, id: u64, tag: &PageTag) -> PathBuf {
    long_path(&root.join(shard_rel(id, tag)))
}

fn parse_page_filename(name: &str) -> Option<PageKey> {
    let (id_str, tag_str) = name.split_once('_')?;
    if id_str.len() != 16 || !is_lower_hex(id_str) {
        return None;
    }
    let id = u64::from_str_radix(id_str, 16).ok()?;
    let tag = parse_hex_tag(tag_str)?;
    Some((id, tag))
}

fn is_hex16(name: &str) -> bool {
    name.len() == 16 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_hex2(name: &str) -> bool {
    name.len() == 2 && is_lower_hex(name)
}

fn is_tmp_file(name: &str) -> bool {
    name.starts_with('.') && name.ends_with(".tmp")
}

fn mtime_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis().min(i64::MAX as u128) as i64)
}

/// Scans `pages/xx/` shards outside the DB mutex, removing stray `.tmp` files and
/// unreachable pre-`L4.1.2` flat `DefaultHasher` files.
fn scan_and_clean_dir(dir: &Path) -> ScanReport {
    let root = long_path(dir);
    let mut found = Vec::new();
    let mut legacy_removed = 0usize;
    let mut legacy_bytes = 0u64;
    let Ok(top) = std::fs::read_dir(&root) else {
        return ScanReport { found, legacy_removed, legacy_bytes };
    };
    for entry in top.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        let name = entry.file_name().to_string_lossy().into_owned();
        if ft.is_file() {
            if is_tmp_file(&name) {
                let _ = std::fs::remove_file(entry.path());
            } else if is_hex16(&name) {
                let size = entry.metadata().map_or(0, |m| m.len());
                if std::fs::remove_file(entry.path()).is_ok() {
                    legacy_removed += 1;
                    legacy_bytes = legacy_bytes.saturating_add(size);
                }
            }
            continue;
        }
        if !ft.is_dir() || !is_hex2(&name) {
            continue;
        }
        let Ok(bucket) = std::fs::read_dir(entry.path()) else { continue };
        for sub in bucket.flatten() {
            let Ok(sft) = sub.file_type() else { continue };
            if !sft.is_file() {
                continue;
            }
            let sname = sub.file_name().to_string_lossy().into_owned();
            if is_tmp_file(&sname) {
                let _ = std::fs::remove_file(sub.path());
                continue;
            }
            let Some((id, tag)) = parse_page_filename(&sname) else { continue };
            if format!("{:02x}", id & 0xff) != name {
                continue;
            }
            let Ok(meta) = sub.metadata() else { continue };
            found.push((id, tag, meta.len(), mtime_ms(&meta)));
        }
    }
    ScanReport { found, legacy_removed, legacy_bytes }
}

/// Syncs `cache_db.pages` against the files actually present on disk in one transaction.
fn sync_adopted_rows(conn: &Connection, found: &[(u64, PageTag, u64, i64)]) -> rusqlite::Result<()> {
    let live: HashSet<PageKey> = found.iter().map(|&(id, tag, _, _)| (id, tag)).collect();
    conn.execute_batch("BEGIN")?;
    let res = (|| -> rusqlite::Result<()> {
        {
            let mut put = conn.prepare("INSERT OR IGNORE INTO pages(id, tag, size, used) VALUES(?1, ?2, ?3, ?4)")?;
            for &(id, tag, size, used) in found {
                put.execute(params![id as i64, &tag[..], size as i64, used])?;
            }
        }
        let mut stale = Vec::new();
        {
            let mut stmt = conn.prepare("SELECT id, tag FROM pages")?;
            for row in stmt.query_map([], |r| {
                let id = r.get::<_, i64>(0)? as u64;
                let tag_vec: Vec<u8> = r.get(1)?;
                Ok((id, tag_vec))
            })? {
                let (id, tag_vec) = row?;
                let Ok(tag): Result<PageTag, _> = tag_vec.as_slice().try_into() else {
                    stale.push((id, tag_vec));
                    continue;
                };
                if !live.contains(&(id, tag)) {
                    stale.push((id, tag_vec));
                }
            }
        }
        if !stale.is_empty() {
            let mut del = conn.prepare("DELETE FROM pages WHERE id = ?1 AND tag = ?2")?;
            for (id, tag_vec) in stale {
                del.execute(params![id as i64, tag_vec])?;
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
fn adopt(conn: &Connection, dir: &Path) -> rusqlite::Result<()> {
    let report = scan_and_clean_dir(dir);
    sync_adopted_rows(conn, &report.found)
}

fn cleanup_trash_dirs(dir: &Path, prefix: &str) {
    let Some(parent) = dir.parent() else { return };
    let Ok(entries) = std::fs::read_dir(long_path(parent)) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with(prefix) && entry.file_type().is_ok_and(|t| t.is_dir()) {
            let _ = std::fs::remove_dir_all(long_path(&entry.path()));
        }
    }
}

/// Opens the cache folder, migrates out stale flat files, and syncs sharded `pages/xx/` with `cache_db`.
pub fn set_dir(dir: PathBuf) {
    cleanup_trash_dirs(&dir, ".kuroyomi-pages-trash-");
    let incog = dir.with_file_name("pages-incognito");
    let _ = std::fs::remove_dir_all(long_path(&incog));
    let _ = INCOGNITO_DIR.set(incog);

    let report = scan_and_clean_dir(&dir);
    if report.legacy_removed > 0 {
        tracing::info!(
            target: "page_cache",
            "removed {} unreachable legacy flat page cache files ({:.1} MB reclaimed)",
            report.legacy_removed,
            report.legacy_bytes as f64 / (1024. * 1024.)
        );
    }
    let _ = crate::cache_db::with(|c| sync_adopted_rows(c, &report.found));
    *LAST_FLUSH_ATTEMPT.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    let _ = DIR.set(dir.clone());
    evict_global(&dir, CAP_BYTES.load(Ordering::Relaxed), None, true);
}

/// Returns the user-facing cache directory path (without the Windows `\\?\` prefix for Explorer).
pub fn dir() -> Option<&'static Path> {
    DIR.get().map(PathBuf::as_path)
}

pub fn incognito_session() -> u64 {
    INCOGNITO_SESSION.load(Ordering::SeqCst)
}

pub fn clear_incognito() {
    INCOGNITO_SESSION.fetch_add(1, Ordering::SeqCst);
    let mut state = INCOGNITO_STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.entries.clear();
    state.used = 0;
    if let Some(dir) = INCOGNITO_DIR.get()
        && let Err(e) = std::fs::remove_dir_all(long_path(dir))
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(target: "page_cache", "failed to clear incognito cache dir: {e}");
    }
}

pub fn set_cap_mb(mb: u32) {
    let cap = (mb as u64).saturating_mul(1024 * 1024);
    CAP_BYTES.store(cap, Ordering::Relaxed);
    let spawned = std::thread::Builder::new()
        .name("kuroyomi-page-evict".into())
        .spawn(|| {
            let live_cap = CAP_BYTES.load(Ordering::Relaxed);
            if let Some(dir) = DIR.get() {
                evict_global(dir, live_cap, None, false);
            }
            // Keep active incognito cache within the lower of MAX_INCOGNITO_BYTES and the user's cap.
            let incog_cap = live_cap.min(MAX_INCOGNITO_BYTES);
            if let Some(dir) = INCOGNITO_DIR.get() {
                let mut state = INCOGNITO_STATE.lock().unwrap_or_else(|e| e.into_inner());
                evict_incognito_locked(&mut state, dir, incog_cap, None);
            }
        });
    if spawned.is_err() {
        let live_cap = CAP_BYTES.load(Ordering::Relaxed);
        if let Some(dir) = DIR.get() {
            evict_global(dir, live_cap, None, false);
        }
    }
}

pub fn clear() {
    let trash = {
        let _evict = EVICT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _cache = CACHE_LOCK.write().unwrap_or_else(|e| e.into_inner());
        PENDING_TOUCHES.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let _ = crate::cache_db::with(|c| c.execute("DELETE FROM pages", []));
        *LAST_FLUSH_ATTEMPT.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
        DIR.get().and_then(|dir| {
            let lp = long_path(dir);
            if !lp.exists() {
                return None;
            }
            let trash_dir = dir.with_file_name(format!(".kuroyomi-pages-trash-{}-{}", std::process::id(), now()));
            if std::fs::rename(&lp, long_path(&trash_dir)).is_ok() {
                Some(trash_dir)
            } else {
                let _ = std::fs::remove_dir_all(&lp);
                None
            }
        })
    };
    if let Some(trash_dir) = trash {
        let _ = std::thread::Builder::new()
            .name("kuroyomi-page-clear".into())
            .spawn(move || {
                let _ = std::fs::remove_dir_all(long_path(&trash_dir));
            });
    }
}

fn path_normal(key: &str) -> Option<(PageKey, PathBuf)> {
    let k = hash_key(key);
    let root = DIR.get()?;
    Some((k, path_for_key(root, k.0, &k.1)))
}

fn incognito_path_for(id: u64, tag: &PageTag) -> Option<PathBuf> {
    INCOGNITO_DIR.get().map(|d| path_for_key(d, id, tag))
}

pub fn get_incognito(key: &str) -> Option<Vec<u8>> {
    let (id, tag) = hash_key(key);
    let incog_hit = {
        let mut state = INCOGNITO_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let p = incognito_path_for(id, &tag)?;
        match read_file_capped(&p, MAX_PAGE_BYTES, "incognito page") {
            Ok(bytes) => {
                state.tick = state.tick.wrapping_add(1);
                let tick = state.tick;
                if let Some(entry) = state.entries.get_mut(&(id, tag)) {
                    entry.1 = tick;
                } else {
                    let size = bytes.len() as u64;
                    state.entries.insert((id, tag), (size, tick));
                    state.used = state.used.saturating_add(size);
                }
                Some(bytes)
            }
            Err(e) => {
                if e.starts_with(&p.display().to_string())
                    && std::fs::symlink_metadata(long_path(&p)).is_err_and(|me| me.kind() == std::io::ErrorKind::NotFound)
                    && let Some((old_size, _)) = state.entries.remove(&(id, tag))
                {
                    state.used = state.used.saturating_sub(old_size);
                }
                None
            }
        }
    };
    if incog_hit.is_some() {
        return incog_hit;
    }
    // Look in the normal cache without touching its last-read timestamp.
    let _cache = CACHE_LOCK.read().unwrap_or_else(|e| e.into_inner());
    let root = DIR.get()?;
    read_file_capped(&path_for_key(root, id, &tag), MAX_PAGE_BYTES, "cached page").ok()
}

fn evict_incognito_locked(state: &mut IncognitoState, dir: &Path, cap: u64, keep: Option<PageKey>) {
    let mut blocked: HashSet<PageKey> = HashSet::new();
    while state.used > cap && state.entries.len() > blocked.len() + usize::from(keep.is_some()) {
        let oldest = state
            .entries
            .iter()
            .filter(|(k, _)| Some(**k) != keep && !blocked.contains(*k))
            .min_by_key(|(_, (_, tick))| *tick)
            .map(|(k, _)| *k);
        let Some(key) = oldest else { break };
        match std::fs::remove_file(path_for_key(dir, key.0, &key.1)) {
            Ok(()) => {
                if let Some((size, _)) = state.entries.remove(&key) {
                    state.used = state.used.saturating_sub(size);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Some((size, _)) = state.entries.remove(&key) {
                    state.used = state.used.saturating_sub(size);
                }
            }
            Err(_) => {
                blocked.insert(key);
            }
        }
    }
}

fn put_incognito_in(
    state: &mut IncognitoState,
    dir: &Path,
    id: u64,
    tag: PageTag,
    downloaded: PathBuf,
    cap: u64,
) -> Option<PathBuf> {
    let target = path_for_key(dir, id, &tag);
    let src_size = std::fs::metadata(long_path(&downloaded)).map_or(0, |m| m.len());
    if src_size > MAX_PAGE_BYTES {
        return None;
    }
    if move_file_atomic(&downloaded, &target).is_err() {
        return None;
    }
    let size = std::fs::metadata(&target).map_or(src_size, |m| m.len());
    state.tick = state.tick.wrapping_add(1);
    let tick = state.tick;
    if let Some((old_size, _)) = state.entries.insert((id, tag), (size, tick)) {
        state.used = state.used.saturating_sub(old_size);
    }
    state.used = state.used.saturating_add(size);
    evict_incognito_locked(state, dir, cap, Some((id, tag)));
    Some(target)
}

pub fn put_incognito(key: &str, downloaded: PathBuf, session: u64) -> PathBuf {
    let (id, tag) = hash_key(key);
    let Some(dir) = INCOGNITO_DIR.get() else { return downloaded };
    let mut state = INCOGNITO_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if session != incognito_session() {
        return downloaded;
    }
    let cap = CAP_BYTES.load(Ordering::Relaxed).min(MAX_INCOGNITO_BYTES);
    put_incognito_in(&mut state, dir, id, tag, downloaded.clone(), cap).unwrap_or(downloaded)
}

/// Inserts or updates a page row in SQLite immediately (used by `put()` and tests).
fn upsert_page(conn: &Connection, id: u64, tag: &PageTag, size: u64, used: i64) -> rusqlite::Result<usize> {
    conn.execute(
        "INSERT INTO pages(id, tag, size, used) VALUES(?1, ?2, ?3, ?4)
         ON CONFLICT(id, tag) DO UPDATE SET size = excluded.size, used = MAX(pages.used, excluded.used)",
        params![id as i64, &tag[..], size as i64, used],
    )
}

/// Applies batched read-touch updates via monotonic `UPDATE` (never `INSERT` and never overwrites `size`
/// or regresses `used` from a newer `put()`/`flush()`).
fn flush_touches_in(conn: &Connection, batch: &[(PageKey, i64)]) -> rusqlite::Result<()> {
    if batch.is_empty() {
        return Ok(());
    }
    conn.execute_batch("BEGIN")?;
    let res = (|| -> rusqlite::Result<()> {
        let mut stmt = conn.prepare("UPDATE pages SET used = ?3 WHERE id = ?1 AND tag = ?2 AND used < ?3")?;
        for &((id, tag), used) in batch {
            stmt.execute(params![id as i64, &tag[..], used])?;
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

/// Flushes all pending RAM touch timestamps to `cache_db` in one transaction.
pub fn flush() {
    let _cache = CACHE_LOCK.read().unwrap_or_else(|e| e.into_inner());
    flush_locked();
}

fn flush_locked() {
    *LAST_FLUSH_ATTEMPT.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    let batch: Vec<(PageKey, i64)> = {
        let mut pending = PENDING_TOUCHES.lock().unwrap_or_else(|e| e.into_inner());
        if pending.is_empty() {
            return;
        }
        pending.drain().collect()
    };
    match crate::cache_db::try_with(|c| flush_touches_in(c, &batch)) {
        None => {
            // No DB handle is open (startup failure or post-shutdown): drop pending touches instead of looping forever.
        }
        Some(Ok(())) => {}
        Some(Err(_)) => {
            // Restore newest failed entries so a transient DB lock doesn't lose LRU freshness
            // (while LAST_FLUSH_ATTEMPT throttles retries for TOUCH_FLUSH_INTERVAL).
            let mut pending = PENDING_TOUCHES.lock().unwrap_or_else(|e| e.into_inner());
            for (k, used) in batch {
                pending
                    .entry(k)
                    .and_modify(|e| {
                        if used > *e {
                            *e = used;
                        }
                    })
                    .or_insert(used);
            }
            if pending.len() > MAX_PENDING_TOUCHES {
                let drop_n = pending.len() - MAX_PENDING_TOUCHES;
                let mut oldest: Vec<(PageKey, i64)> = pending.iter().map(|(&k, &u)| (k, u)).collect();
                oldest.sort_by_key(|&(_, u)| u);
                for (k, _) in oldest.into_iter().take(drop_n) {
                    pending.remove(&k);
                }
            }
        }
    }
}

struct FlushGuard;
impl Drop for FlushGuard {
    fn drop(&mut self) {
        FLUSHER_RUNNING.store(false, Ordering::SeqCst);
    }
}

fn schedule_touch_flush() {
    if FLUSHER_RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("kuroyomi-page-touch-flush".into())
        .spawn(|| {
            let _guard = FlushGuard;
            loop {
                std::thread::sleep(TOUCH_FLUSH_INTERVAL);
                flush();
                let pending = PENDING_TOUCHES.lock().unwrap_or_else(|e| e.into_inner());
                if pending.is_empty() {
                    break;
                }
                drop(pending);
            }
        });
    if spawned.is_err() {
        FLUSHER_RUNNING.store(false, Ordering::SeqCst);
    }
}

pub fn get(key: &str) -> Option<Vec<u8>> {
    let (page_key, target) = path_normal(key)?;
    let _cache = CACHE_LOCK.read().unwrap_or_else(|e| e.into_inner());
    let bytes = read_file_capped(&target, MAX_PAGE_BYTES, "cached page").ok()?;
    let flush_now = {
        let mut pending = PENDING_TOUCHES.lock().unwrap_or_else(|e| e.into_inner());
        if pending.len() >= MAX_PENDING_TOUCHES && !pending.contains_key(&page_key) {
            let mut oldest: Vec<(PageKey, i64)> = pending.iter().map(|(&k, &u)| (k, u)).collect();
            oldest.sort_by_key(|&(_, u)| u);
            for (k, _) in oldest.into_iter().take(pending.len() / 8 + 1) {
                pending.remove(&k);
            }
        }
        let had_backlog = pending.len() >= TOUCH_FLUSH_COUNT;
        pending.insert(page_key, now());
        let elapsed = LAST_FLUSH_ATTEMPT.lock().unwrap_or_else(|e| e.into_inner()).elapsed();
        elapsed >= TOUCH_FLUSH_INTERVAL || (pending.len() >= TOUCH_FLUSH_COUNT && !had_backlog)
    };
    if flush_now {
        flush_locked();
    } else {
        schedule_touch_flush();
    }
    Some(bytes)
}

/// Moves a download into the sharded cache atomically and trims it to the cap.
/// Returns the original path if it couldn't be kept.
pub fn put(key: &str, downloaded: PathBuf) -> PathBuf {
    let Some(((id, tag), target)) = path_normal(key) else { return downloaded };
    let Some(root) = DIR.get() else { return downloaded };
    let inserted = {
        let _cache = CACHE_LOCK.read().unwrap_or_else(|e| e.into_inner());
        let src_size = std::fs::metadata(long_path(&downloaded)).map_or(0, |m| m.len());
        if src_size > MAX_PAGE_BYTES {
            return downloaded;
        }
        if move_file_atomic(&downloaded, &target).is_err() {
            return downloaded;
        }
        let size = std::fs::metadata(&target).map_or(src_size, |m| m.len());
        PENDING_TOUCHES.lock().unwrap_or_else(|e| e.into_inner()).remove(&(id, tag));
        let _ = crate::cache_db::with(|c| upsert_page(c, id, &tag, size, now()));
        (id, tag)
    };
    evict_global(root, CAP_BYTES.load(Ordering::Relaxed), Some(inserted), false);
    target
}

/// For entries that turned out not to be images.
pub fn remove(key: &str) {
    let (id, tag) = hash_key(key);
    if let Some(dir) = INCOGNITO_DIR.get() {
        let mut state = INCOGNITO_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let removed = match std::fs::remove_file(path_for_key(dir, id, &tag)) {
            Ok(()) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
            Err(_) => false,
        };
        if removed && let Some((old_size, _)) = state.entries.remove(&(id, tag)) {
            state.used = state.used.saturating_sub(old_size);
        }
    }
    if let Some(root) = DIR.get() {
        let _cache = CACHE_LOCK.write().unwrap_or_else(|e| e.into_inner());
        PENDING_TOUCHES.lock().unwrap_or_else(|e| e.into_inner()).remove(&(id, tag));
        let _ = std::fs::remove_file(path_for_key(root, id, &tag));
        let _ = crate::cache_db::with(|c| c.execute("DELETE FROM pages WHERE id = ?1 AND tag = ?2", params![id as i64, &tag[..]]));
    }
}

/// Phase 1 (DB only): fetches `(total, ordered_rows)` without performing any FS syscalls under `CONN`.
fn query_eviction_rows(conn: &Connection, cap: u64) -> rusqlite::Result<Option<EvictPlan>> {
    let total: u64 = conn.query_row("SELECT COALESCE(SUM(size), 0) FROM pages", [], |r| r.get::<_, i64>(0))?.max(0) as u64;
    if total <= cap {
        return Ok(None);
    }
    let mut rows = Vec::new();
    let mut stmt = conn.prepare("SELECT id, tag, size FROM pages ORDER BY used ASC")?;
    for row in stmt.query_map([], |r| {
        let id = r.get::<_, i64>(0)? as u64;
        let tag_vec: Vec<u8> = r.get(1)?;
        let size = r.get::<_, i64>(2)?.max(0) as u64;
        Ok((id, tag_vec, size))
    })? {
        let (id, tag_vec, size) = row?;
        if let Ok(tag) = tag_vec.as_slice().try_into() {
            rows.push((id, tag, size));
        }
    }
    Ok(Some((total, rows)))
}

/// Phase 2 (FS only, outside `cache_db::CONN`): drops only confirmed `NotFound` rows and unlinks oldest live files.
fn unlink_for_eviction(dir: &Path, mut total: u64, rows: Vec<(u64, PageTag, u64)>, cap: u64, keep: Option<PageKey>, full_sweep: bool) -> Vec<PageKey> {
    let mut deleted: Vec<PageKey> = Vec::new();
    if !full_sweep {
        for (id, tag, size) in rows {
            if total <= cap {
                break;
            }
            if keep == Some((id, tag)) {
                continue;
            }
            let p = path_for_key(dir, id, &tag);
            match std::fs::remove_file(&p) {
                Ok(()) => {
                    total = total.saturating_sub(size);
                    deleted.push((id, tag));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    total = total.saturating_sub(size);
                    deleted.push((id, tag));
                }
                Err(_) => {}
            }
        }
        return deleted;
    }
    let mut live_rows: Vec<(u64, PageTag, u64)> = Vec::with_capacity(rows.len());
    for (id, tag, size) in rows {
        if keep == Some((id, tag)) {
            continue;
        }
        let p = path_for_key(dir, id, &tag);
        match std::fs::symlink_metadata(&p) {
            Ok(_) => live_rows.push((id, tag, size)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                total = total.saturating_sub(size);
                deleted.push((id, tag));
            }
            // Transient lock/permission error: leave row intact instead of orphaning a live file.
            Err(_) => {}
        }
    }
    for (id, tag, size) in live_rows {
        if total <= cap {
            break;
        }
        let p = path_for_key(dir, id, &tag);
        match std::fs::remove_file(&p) {
            Ok(()) => {
                total = total.saturating_sub(size);
                deleted.push((id, tag));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                total = total.saturating_sub(size);
                deleted.push((id, tag));
            }
            Err(_) => {}
        }
    }
    deleted
}

/// Phase 3 (DB only): deletes evicted/missing rows in one transaction.
fn delete_page_rows(conn: &Connection, deleted: &[PageKey]) -> rusqlite::Result<()> {
    if deleted.is_empty() {
        return Ok(());
    }
    conn.execute_batch("BEGIN")?;
    let tx_res = (|| -> rusqlite::Result<()> {
        let mut del = conn.prepare("DELETE FROM pages WHERE id = ?1 AND tag = ?2")?;
        for (id, tag) in deleted {
            del.execute(params![*id as i64, &tag[..]])?;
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

#[cfg(test)]
fn evict_in(conn: &Connection, dir: &Path, cap: u64, keep: Option<PageKey>) -> rusqlite::Result<()> {
    let Some((total, rows)) = query_eviction_rows(conn, cap)? else {
        return Ok(());
    };
    let deleted = unlink_for_eviction(dir, total, rows, cap, keep, true);
    delete_page_rows(conn, &deleted)
}

fn evict_global(dir: &Path, cap: u64, keep: Option<PageKey>, full_sweep: bool) {
    let _evict = EVICT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _cache = CACHE_LOCK.write().unwrap_or_else(|e| e.into_inner());
    flush_locked();
    let Some(Some((total, rows))) = crate::cache_db::with(|c| query_eviction_rows(c, cap)) else {
        return;
    };
    let deleted = unlink_for_eviction(dir, total, rows, cap, keep, full_sweep);
    if !deleted.is_empty() {
        let _ = crate::cache_db::with(|c| delete_page_rows(c, &deleted));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_page(dir: &Path, conn: &Connection, id: u64, tag: PageTag, size: usize, used: i64) {
        let p = path_for_key(dir, id, &tag);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, vec![0u8; size]).unwrap();
        conn.execute(
            "INSERT INTO pages(id, tag, size, used) VALUES(?1, ?2, ?3, ?4)",
            params![id as i64, &tag[..], size as i64, used],
        )
        .unwrap();
    }

    fn tag_byte(b: u8) -> PageTag {
        [b; 32]
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kuroyomi-page-cache-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn hash_key_is_deterministic_and_shards_into_two_hex_buckets() {
        let (id1, tag1) = hash_key("{\"index\":1,\"url\":\"https://x/1.jpg\"}");
        let (id2, tag2) = hash_key("{\"index\":1,\"url\":\"https://x/1.jpg\"}");
        assert_eq!((id1, tag1), (id2, tag2));
        assert_eq!(id1, crate::fnv("{\"index\":1,\"url\":\"https://x/1.jpg\"}"));
        let rel = shard_rel(id1, &tag1);
        let mut comps = rel.components();
        let shard = comps.next().unwrap().as_os_str().to_string_lossy();
        let file = comps.next().unwrap().as_os_str().to_string_lossy();
        assert!(is_hex2(&shard));
        assert_eq!(parse_page_filename(&file), Some((id1, tag1)));
    }

    #[test]
    fn colliding_fnv_ids_never_overwrite_or_cross_read() {
        let (dir, conn) = (temp_dir("collision"), crate::cache_db::memory());
        let same_id = 0x1234_5678_9abc_def0u64;
        let tag_a = tag_byte(0xAA);
        let tag_b = tag_byte(0xBB);
        let path_a = path_for_key(&dir, same_id, &tag_a);
        let path_b = path_for_key(&dir, same_id, &tag_b);
        assert_ne!(path_a, path_b);
        std::fs::create_dir_all(path_a.parent().unwrap()).unwrap();
        std::fs::write(&path_a, b"page-A").unwrap();
        std::fs::write(&path_b, b"page-B").unwrap();
        upsert_page(&conn, same_id, &tag_a, 6, 10).unwrap();
        upsert_page(&conn, same_id, &tag_b, 6, 20).unwrap();
        assert_eq!(std::fs::read(&path_a).unwrap(), b"page-A");
        assert_eq!(std::fs::read(&path_b).unwrap(), b"page-B");
        assert_eq!(conn.query_row("SELECT count(*) FROM pages WHERE id = ?1", params![same_id as i64], |r| r.get::<_, i64>(0)).unwrap(), 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn evicts_least_recently_used_and_prunes_missing_files_first() {
        let (dir, conn) = (temp_dir("evict"), crate::cache_db::memory());
        for (id, used) in [(1u64, 10i64), (2, 20), (3, 30)] {
            write_page(&dir, &conn, id, tag_byte(id as u8), 100, used);
        }
        // Ghost row whose file vanished must be pruned without evicting live page 1.
        let ghost_tag = tag_byte(0x99);
        conn.execute("INSERT INTO pages(id, tag, size, used) VALUES(99, ?1, 100, 999)", params![&ghost_tag[..]]).unwrap();
        evict_in(&conn, &dir, 300, None).unwrap();
        assert!(path_for_key(&dir, 1, &tag_byte(1)).exists());
        assert!(path_for_key(&dir, 2, &tag_byte(2)).exists());
        assert!(path_for_key(&dir, 3, &tag_byte(3)).exists());
        assert_eq!(conn.query_row("SELECT count(*) FROM pages WHERE id = 99", [], |r| r.get::<_, i64>(0)).unwrap(), 0);

        // Now enforce cap=200 while keeping page 1 explicitly pinned.
        evict_in(&conn, &dir, 200, Some((1, tag_byte(1)))).unwrap();
        assert!(path_for_key(&dir, 1, &tag_byte(1)).exists());
        assert!(!path_for_key(&dir, 2, &tag_byte(2)).exists());
        assert!(path_for_key(&dir, 3, &tag_byte(3)).exists());
        let ids: Vec<i64> = conn.prepare("SELECT id FROM pages ORDER BY id").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        assert_eq!(ids, vec![1, 3]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn batched_touches_update_existing_rows_without_resurrecting_deleted() {
        let (dir, conn) = (temp_dir("batch-touch"), crate::cache_db::memory());
        write_page(&dir, &conn, 1, tag_byte(1), 100, 500);
        write_page(&dir, &conn, 2, tag_byte(2), 100, 20);
        flush_touches_in(
            &conn,
            &[
                ((1, tag_byte(1)), 200), // stale timestamp must NOT regress `used`
                ((3, tag_byte(3)), 999), // deleted/absent row must NOT be resurrected
            ],
        )
        .unwrap();
        let (sz1, used1): (i64, i64) = conn
            .query_row("SELECT size, used FROM pages WHERE id = 1", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!((sz1, used1), (100, 500));
        flush_touches_in(&conn, &[((1, tag_byte(1)), 700)]).unwrap();
        let used1_after: i64 = conn.query_row("SELECT used FROM pages WHERE id = 1", [], |r| r.get(0)).unwrap();
        assert_eq!(used1_after, 700);
        assert_eq!(conn.query_row("SELECT count(*) FROM pages WHERE id = 3", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        evict_in(&conn, &dir, 150, None).unwrap();
        assert!(path_for_key(&dir, 1, &tag_byte(1)).exists(), "batched touch keeps page 1 newer than page 2");
        assert!(!path_for_key(&dir, 2, &tag_byte(2)).exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn adopts_sharded_files_cleans_legacy_flat_and_prunes_stale_rows() {
        let (dir, conn) = (temp_dir("adopt"), crate::cache_db::memory());
        let live_id = 0x1122_3344_5566_7788u64;
        let live_tag = tag_byte(0xab);
        let live_path = path_for_key(&dir, live_id, &live_tag);
        std::fs::create_dir_all(live_path.parent().unwrap()).unwrap();
        std::fs::write(&live_path, [0u8; 50]).unwrap();
        // Wrong-bucket shard file must not be adopted.
        let wrong_dir = dir.join("00");
        std::fs::create_dir_all(&wrong_dir).unwrap();
        std::fs::write(wrong_dir.join(format!("{live_id:016x}_{}", hex_tag(&live_tag))), [0u8; 10]).unwrap();
        std::fs::write(dir.join("0123456789abcdef"), [0u8; 40]).unwrap(); // legacy flat DefaultHasher file
        std::fs::write(dir.join(".stray.1.tmp"), [0u8; 5]).unwrap();
        std::fs::write(dir.join("not-a-page.txt"), [0u8; 5]).unwrap();
        let missing_tag = tag_byte(0xcd);
        conn.execute("INSERT INTO pages(id, tag, size, used) VALUES(5, ?1, 20, 1)", params![&missing_tag[..]]).unwrap();

        adopt(&conn, &dir).unwrap();
        assert!(!dir.join("0123456789abcdef").exists(), "legacy flat file must be cleaned");
        assert!(!dir.join(".stray.1.tmp").exists(), "stray tmp file must be cleaned");
        assert!(dir.join("not-a-page.txt").exists(), "unrelated files stay untouched");
        let rows: Vec<(i64, i64)> = conn
            .prepare("SELECT id, size FROM pages ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(rows, vec![(live_id as i64, 50)]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn incognito_cache_evicts_oldest_under_cap_and_keeps_newest() {
        let dir = temp_dir("incog");
        let mut state = IncognitoState::default();
        let mk = |name: &str, size: usize| {
            let p = dir.join(name);
            std::fs::write(&p, vec![1u8; size]).unwrap();
            p
        };
        put_incognito_in(&mut state, &dir, 1, tag_byte(1), mk("d1", 100), 200).unwrap();
        put_incognito_in(&mut state, &dir, 2, tag_byte(2), mk("d2", 100), 200).unwrap();
        // Bump entry 1's tick so entry 2 becomes the oldest.
        state.tick += 1;
        state.entries.get_mut(&(1, tag_byte(1))).unwrap().1 = state.tick;
        put_incognito_in(&mut state, &dir, 3, tag_byte(3), mk("d3", 100), 200).unwrap();

        assert!(path_for_key(&dir, 1, &tag_byte(1)).exists());
        assert!(!path_for_key(&dir, 2, &tag_byte(2)).exists());
        assert!(path_for_key(&dir, 3, &tag_byte(3)).exists());
        assert_eq!(state.used, 200);

        // Single file larger than cap stays alone without deleting itself.
        put_incognito_in(&mut state, &dir, 4, tag_byte(4), mk("d4", 300), 200).unwrap();
        assert!(path_for_key(&dir, 4, &tag_byte(4)).exists());
        assert!(!path_for_key(&dir, 1, &tag_byte(1)).exists());
        assert!(!path_for_key(&dir, 3, &tag_byte(3)).exists());
        assert_eq!(state.used, 300);

        // Files larger than MAX_PAGE_BYTES are rejected so reads never enter a perpetual miss loop.
        let huge = dir.join("huge.bin");
        std::fs::File::create(&huge).unwrap().set_len(MAX_PAGE_BYTES + 1).unwrap();
        assert!(put_incognito_in(&mut state, &dir, 5, tag_byte(5), huge.clone(), 200).is_none());
        assert!(huge.exists());
        assert_eq!(state.used, 300);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn incremental_eviction_stops_at_cap_without_sweeping_remaining_rows() {
        let dir = std::env::temp_dir().join(format!("kuroyomi-page-inc-evict-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let conn = crate::cache_db::memory();
        let mk = |id: u64, used: i64, exists: bool| {
            let tag = tag_byte(id as u8);
            let p = path_for_key(&dir, id, &tag);
            if exists {
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                std::fs::write(&p, vec![0u8; 100]).unwrap();
            }
            conn.execute("INSERT INTO pages(id, tag, size, used) VALUES(?1, ?2, 100, ?3)", params![id as i64, &tag[..], used]).unwrap();
            (id, tag, 100u64)
        };
        let rows = vec![mk(1, 10, true), mk(2, 20, true), mk(3, 30, false)];
        // Cap = 200: removing row 1 brings total 300 -> 200 and stops immediately (row 3 ghost left untouched until startup sweep).
        let deleted = unlink_for_eviction(&dir, 300, rows, 200, None, false);
        assert_eq!(deleted, vec![(1, tag_byte(1))]);
        assert!(!path_for_key(&dir, 1, &tag_byte(1)).exists());
        assert!(path_for_key(&dir, 2, &tag_byte(2)).exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
