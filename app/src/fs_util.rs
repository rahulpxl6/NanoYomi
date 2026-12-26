//! Atomic file write and Windows antivirus sharing-violation retry helpers.

use std::io::{self, Read};
#[cfg(windows)]
use std::path::Component;
use std::path::{Path, PathBuf};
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

/// Converts a Windows path into an extended-length (`\\?\` or `\\?\UNC\`) path so operations work past `MAX_PATH`.
/// Normalizes `/` to `\` and removes `.`/`..` segments losslessly (preserving unpaired UTF-16 surrogates).
/// Non-Windows platforms and Win32 device paths (`\\.\`) are returned unchanged.
pub fn long_path(path: &Path) -> PathBuf {
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::os::windows::ffi::{OsStrExt, OsStringExt};

        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        if wide.is_empty() {
            return PathBuf::new();
        }
        for ch in &mut wide {
            if *ch == b'/' as u16 {
                *ch = b'\\' as u16;
            }
        }
        let slash_norm = PathBuf::from(OsString::from_wide(&wide));
        let mut units: Vec<u16> = slash_norm.as_os_str().encode_wide().collect();
        // Leave Windows drive-relative paths (`C:foo` without `\`) untouched instead of mangling cwd joins.
        let is_drive_relative = units.len() >= 2
            && units[0] < 128
            && (units[0] as u8).is_ascii_alphabetic()
            && units[1] == b':' as u16
            && units.get(2).copied() != Some(b'\\' as u16);
        if is_drive_relative {
            return slash_norm;
        }
        let is_device = units.len() >= 4
            && units[0] == b'\\' as u16
            && units[1] == b'\\' as u16
            && units[2] == b'.' as u16
            && units[3] == b'\\' as u16;
        if is_device {
            return slash_norm;
        }
        let is_extended = units.len() >= 4
            && units[0] == b'\\' as u16
            && units[1] == b'\\' as u16
            && units[2] == b'?' as u16
            && units[3] == b'\\' as u16;

        let abs = if is_extended || slash_norm.is_absolute() {
            slash_norm
        } else {
            match std::env::current_dir() {
                Ok(cwd) => cwd.join(slash_norm),
                Err(_) => return slash_norm,
            }
        };

        // Re-normalize separators after joining `cwd`, then collapse `.` and `..` without losing surrogates.
        let mut abs_units: Vec<u16> = abs.as_os_str().encode_wide().collect();
        for ch in &mut abs_units {
            if *ch == b'/' as u16 {
                *ch = b'\\' as u16;
            }
        }
        let abs = PathBuf::from(OsString::from_wide(&abs_units));
        let mut normalized = PathBuf::new();
        for comp in abs.components() {
            match comp {
                Component::CurDir => {}
                Component::ParentDir => {
                    normalized.pop();
                }
                other => normalized.push(other.as_os_str()),
            }
        }
        units = normalized.as_os_str().encode_wide().collect();
        if units.len() >= 4
            && units[0] == b'\\' as u16
            && units[1] == b'\\' as u16
            && (units[2] == b'?' as u16 || units[2] == b'.' as u16)
            && units[3] == b'\\' as u16
        {
            return normalized;
        }
        if units.len() >= 2 && units[0] == b'\\' as u16 && units[1] == b'\\' as u16 {
            let mut prefixed: Vec<u16> = r"\\?\UNC\".encode_utf16().collect();
            prefixed.extend_from_slice(&units[2..]);
            PathBuf::from(OsString::from_wide(&prefixed))
        } else if units.len() >= 3
            && (units[0] as u8).is_ascii_alphabetic()
            && units[0] < 128
            && units[1] == b':' as u16
            && units[2] == b'\\' as u16
        {
            let mut prefixed: Vec<u16> = r"\\?\".encode_utf16().collect();
            prefixed.extend_from_slice(&units);
            PathBuf::from(OsString::from_wide(&prefixed))
        } else {
            normalized
        }
    }
}

/// Moves `from` to `to`, falling back to a sibling temp copy + atomic rename on cross-device errors.
/// Returns `Ok(())` when `to` holds the complete file and `from` has been removed.
pub fn move_file_atomic(from: &Path, to: &Path) -> io::Result<()> {
    let from = long_path(from);
    let to = long_path(to);
    if from == to {
        return Ok(());
    }
    if let Some(parent) = to.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    if rename_retry(&from, &to).is_ok() {
        return Ok(());
    }
    let tmp = temp_sibling(&to);
    if let Err(e) = std::fs::copy(&from, &tmp) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    match rename_retry(&tmp, &to) {
        Ok(()) => {
            if let Err(e) = std::fs::remove_file(&from) {
                tracing::warn!(target: "fs_util", "moved {} -> {} but failed to remove source: {e}", from.display(), to.display());
            }
            Ok(())
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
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
    let lp = long_path(path);
    let bytes = bytes.as_ref();
    if let Some(parent) = lp.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = temp_sibling(&lp);
    if let Err(e) = std::fs::write(&tmp, bytes) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    match rename_retry(&tmp, &lp) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Reads at most `limit` bytes from `path`, returning an error instead of truncating if it exceeds `limit`.
pub fn read_file_capped(path: &Path, limit: u64, label: &str) -> Result<Vec<u8>, String> {
    let lp = long_path(path);
    let f = std::fs::File::open(&lp).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut buf = Vec::new();
    f.take(limit.saturating_add(1)).read_to_end(&mut buf).map_err(|e| format!("read {label}: {e}"))?;
    if buf.len() as u64 > limit {
        let limit_str = if limit >= 1024 * 1024 {
            format!("{} MB", limit / (1024 * 1024))
        } else if limit >= 1024 {
            format!("{} KB", limit / 1024)
        } else {
            format!("{limit} B")
        };
        return Err(format!("{label} exceeds {limit_str} limit"));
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

    #[test]
    fn move_file_atomic_replaces_target_and_removes_source() {
        let dir = std::env::temp_dir().join(format!("kuroyomi-fs-move-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("src.bin");
        let dst = dir.join("sub").join("dst.bin");
        std::fs::write(&src, b"payload").unwrap();
        move_file_atomic(&src, &dst).unwrap();
        assert!(!src.exists());
        assert_eq!(std::fs::read(&dst).unwrap(), b"payload");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn long_path_prefixes_drive_and_unc_and_cleans_segments() {
        assert_eq!(long_path(Path::new(r"C:/a/b/../c.bin")), PathBuf::from(r"\\?\C:\a\c.bin"));
        assert_eq!(long_path(Path::new(r"\\?\C:/a/b/../already.bin")), PathBuf::from(r"\\?\C:\a\already.bin"));
        assert_eq!(long_path(Path::new(r"\\?\C:\already.bin")), PathBuf::from(r"\\?\C:\already.bin"));
        assert_eq!(long_path(Path::new(r"\\server\share\dir\file.bin")), PathBuf::from(r"\\?\UNC\server\share\dir\file.bin"));
        assert_eq!(long_path(Path::new(r"\\.\pipe\test")), PathBuf::from(r"\\.\pipe\test"));
        assert_eq!(long_path(Path::new("")), PathBuf::new());
        assert_eq!(long_path(Path::new("C:foo")), PathBuf::from("C:foo"));
    }

    #[test]
    fn read_file_capped_formats_sub_megabyte_limits_clearly() {
        let dir = std::env::temp_dir().join(format!("kuroyomi-fs-cap-fmt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("big.xml");
        std::fs::write(&file, vec![b'a'; 2048]).unwrap();
        let err = read_file_capped(&file, 1024, "ComicInfo.xml").unwrap_err();
        assert!(err.contains("1 KB limit"), "got: {err}");
        let err_b = read_file_capped(&file, 500, "tiny").unwrap_err();
        assert!(err_b.contains("500 B limit"), "got: {err_b}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
