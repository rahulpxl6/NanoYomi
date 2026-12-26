//! Atomic file write and Windows antivirus sharing-violation retry helpers.

use std::io::{self, Read};
use std::path::Path;
use std::time::Duration;

const RETRY_DELAYS_MS: &[u64] = &[15, 35, 75, 150, 250];

fn is_transient_lock_err(err: &io::Error) -> bool {
    #[cfg(windows)]
    {
        // ERROR_ACCESS_DENIED (5) and ERROR_SHARING_VIOLATION (32) happen transiently under Windows Defender / indexers.
        matches!(err.raw_os_error(), Some(5 | 32))
    }
    #[cfg(not(windows))]
    {
        let _ = err;
        false
    }
}

/// Renames `from` to `to`, retrying briefly on Windows AV sharing/access locks.
pub fn rename_retry(from: &Path, to: &Path) -> io::Result<()> {
    let mut last = None;
    for delay in std::iter::once(0u64).chain(RETRY_DELAYS_MS.iter().copied()) {
        if delay > 0 {
            std::thread::sleep(Duration::from_millis(delay));
        }
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) if is_transient_lock_err(&e) => last = Some(e),
            Err(e) => return Err(e),
        }
    }
    Err(last.unwrap_or_else(|| io::Error::other("rename failed")))
}

/// Writes `bytes` to a sibling temp file and atomically renames it into place (retrying on Windows lock contention).
pub fn atomic_write(path: &Path, bytes: impl AsRef<[u8]>) -> io::Result<()> {
    let bytes = bytes.as_ref();
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = temp_sibling(path);
    if let Err(e) = std::fs::write(&tmp, bytes) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    match rename_retry(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Reads at most `limit` bytes from `path`, returning an error instead of truncating if it exceeds `limit`.
pub fn read_file_capped(path: &Path, limit: u64, label: &str) -> Result<Vec<u8>, String> {
    let f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut buf = Vec::new();
    f.take(limit.saturating_add(1)).read_to_end(&mut buf).map_err(|e| format!("read {label}: {e}"))?;
    if buf.len() as u64 > limit {
        return Err(format!("{label} exceeds {} MB limit", limit / (1024 * 1024)));
    }
    Ok(buf)
}

fn temp_sibling(path: &Path) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let name = path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
    path.with_file_name(format!(".{name}.{pid}.{seq}.tmp"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_creates_replaces_and_leaves_no_temp_file() {
        let dir = std::env::temp_dir().join(format!("kuroyomi-fs-util-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let target = dir.join("nested").join("sample.json");
        atomic_write(&target, b"first").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"first");
        atomic_write(&target, b"second").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"second");
        let leftovers: Vec<_> = std::fs::read_dir(target.parent().unwrap())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_file_capped_enforces_limit_without_truncating() {
        let dir = std::env::temp_dir().join(format!("kuroyomi-fs-cap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sample.bin");
        std::fs::write(&file, b"12345").unwrap();
        assert_eq!(read_file_capped(&file, 5, "sample").unwrap(), b"12345");
        assert!(read_file_capped(&file, 4, "sample").unwrap_err().contains("exceeds"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
