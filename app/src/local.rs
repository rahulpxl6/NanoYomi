//! Local Source scanner for .cbz/.zip archives and image folders without the JVM host.

use crate::fs_util::{long_path, read_file_capped};
use serde_json::{Value, json};
use std::collections::{HashSet, VecDeque};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, RwLock};
use std::time::SystemTime;

pub const SOURCE_ID: &str = "local";
pub const SOURCE_NAME: &str = "Local source";

const MAX_COVER_BYTES: u64 = 32 * 1024 * 1024;
const MAX_PAGE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_XML_BYTES: u64 = 512 * 1024;
const MAX_CACHED_ZIPS: usize = 4;

fn is_image(path: &Path) -> bool {
    crate::downloads::is_image(path)
}

fn is_archive(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "cbz" | "zip"))
}

fn is_hidden_entry(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    name.starts_with('.')
        || lower == "__macosx"
        || lower == "thumbs.db"
        || lower == "desktop.ini"
}

fn is_hidden_path(path: &Path) -> bool {
    let by_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(is_hidden_entry);
    if by_name {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
        if let Ok(meta) = std::fs::symlink_metadata(long_path(path))
            && meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0
        {
            return true;
        }
    }
    false
}

fn archive_entry_is_hidden(name: &str) -> bool {
    name.split(['/', '\\']).any(is_hidden_entry)
}

fn archive_entry_basename(name: &str) -> Option<&str> {
    name.rsplit(['/', '\\']).next().filter(|s| !s.is_empty())
}

fn is_cover_name(path: &Path) -> bool {
    path.file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("cover"))
        && is_image(path)
}

/// Natural locale-aware ordering delegated to the shared `chapter_num` collator.
pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    crate::chapter_num::natural_cmp(a, b)
}

/// Deduplicates case-insensitive collisions (e.g. NTFS / mixed-case ZIP entries), keeping the first item.
fn dedup_case_insensitive<T>(items: Vec<T>, key: impl Fn(&T) -> String) -> Vec<T> {
    let mut seen = HashSet::with_capacity(items.len());
    items
        .into_iter()
        .filter(|item| seen.insert(key(item).to_lowercase()))
        .collect()
}

fn strip_extended_prefix(raw: &str) -> (bool, &str) {
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        (true, rest)
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        (false, rest)
    } else {
        (false, raw)
    }
}

fn percent_encode_path(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for (i, b) in s.bytes().enumerate() {
        let keep_drive_colon = i == 1 && b == b':' && s.as_bytes()[0].is_ascii_alphabetic();
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/') || keep_drive_colon {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Converts a filesystem path into a properly formed RFC 8089 `file:///` (or `file://server/...`) URL.
pub fn path_to_file_url(path: &Path) -> String {
    let raw_in = path.to_string_lossy();
    let is_root_relative = raw_in.starts_with('/') || raw_in.starts_with('\\');
    let resolved = if path.is_relative() && !is_root_relative {
        std::env::current_dir().map_or_else(|_| path.to_path_buf(), |cwd| cwd.join(path))
    } else {
        path.to_path_buf()
    };
    let raw = resolved.to_string_lossy();
    let (is_unc, rest) = strip_extended_prefix(&raw);
    let slash = rest.replace('\\', "/");
    if is_unc {
        format!("file://{}", percent_encode_path(&slash))
    } else if let Some(unc) = slash.strip_prefix("//") {
        format!("file://{}", percent_encode_path(unc))
    } else if slash.starts_with('/') {
        format!("file://{}", percent_encode_path(&slash))
    } else {
        format!("file:///{}", percent_encode_path(&slash))
    }
}

// ---------------------------------------------------------------------------
// Thread-safe LRU cache for open CBZ/ZIP handles (invalidated on size/mtime or write)
// ---------------------------------------------------------------------------

struct CachedZip {
    path: PathBuf,
    len: u64,
    mtime: Option<SystemTime>,
    zip: zip::ZipArchive<std::fs::File>,
}

struct ZipCacheState {
    epoch: u64,
    entries: VecDeque<CachedZip>,
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);
/// Lock order: `ARCHIVE_RW` -> `ZIP_CACHE`. Writers hold exclusive lock across open/rewrite/rename.
static ARCHIVE_RW: LazyLock<RwLock<()>> = LazyLock::new(RwLock::default);

fn cache_key_path(path: &Path) -> PathBuf {
    let lp = long_path(path);
    std::fs::canonicalize(&lp).unwrap_or(lp)
}

fn next_temp_path(base: &Path, suffix: &str) -> PathBuf {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    // Keep temp filenames short regardless of archive name length so NTFS 255-char components never overflow.
    base.with_file_name(format!(".kuroyomi.{pid}.{seq}.{suffix}.tmp"))
}

static ZIP_CACHE: LazyLock<Mutex<ZipCacheState>> = LazyLock::new(|| {
    Mutex::new(ZipCacheState {
        epoch: 0,
        entries: VecDeque::new(),
    })
});

/// Drops cached ZIP file handles so Windows won't block renames/deletes over an archive.
pub fn release_cached_archives(path: Option<&Path>) {
    let mut state = ZIP_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    state.epoch = state.epoch.wrapping_add(1);
    match path {
        Some(target) => {
            let key = cache_key_path(target);
            state.entries.retain(|e| e.path != key);
        }
        None => state.entries.clear(),
    }
}

fn with_cached_zip<T>(
    archive_path: &Path,
    f: impl FnOnce(&mut zip::ZipArchive<std::fs::File>) -> Result<T, String>,
) -> Result<T, String> {
    let _rw = ARCHIVE_RW.read().unwrap_or_else(|e| e.into_inner());
    let lp = long_path(archive_path);
    let key = cache_key_path(archive_path);
    let meta = std::fs::metadata(&lp).map_err(|e| format!("{}: {e}", archive_path.display()))?;
    let len = meta.len();
    let mtime = meta.modified().ok();

    let (start_gen, mut zip) = {
        let mut state = ZIP_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let g = state.epoch;
        let hit = state
            .entries
            .iter()
            .position(|e| e.path == key && e.len == len && e.mtime == mtime)
            .and_then(|ix| state.entries.remove(ix));
        (g, hit.map(|e| e.zip))
    };

    if zip.is_none() {
        let file = std::fs::File::open(&lp).map_err(|e| format!("{}: {e}", archive_path.display()))?;
        zip = Some(zip::ZipArchive::new(file).map_err(|e| format!("archive error: {e}"))?);
    }
    let mut archive = zip.expect("zip opened above");
    let res = f(&mut archive);
    if res.is_ok() {
        let mut state = ZIP_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if state.epoch == start_gen {
            state.entries.push_front(CachedZip {
                path: key,
                len,
                mtime,
                zip: archive,
            });
            while state.entries.len() > MAX_CACHED_ZIPS {
                state.entries.pop_back();
            }
        }
    }
    res
}

// ---------------------------------------------------------------------------
// Strict Gregorian date validation
// ---------------------------------------------------------------------------

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

pub fn validate_date(year: Option<i64>, month: Option<i64>, day: Option<i64>) -> Result<(), String> {
    if year.is_none() && month.is_none() && day.is_none() {
        return Ok(());
    }
    let Some(y) = year else {
        return Err("Enter a year when specifying month or day.".into());
    };
    if !(1900..=2200).contains(&y) {
        return Err(format!("Year {y} must be between 1900 and 2200."));
    }
    if let Some(m) = month {
        if !(1..=12).contains(&m) {
            return Err(format!("Month {m} must be between 1 and 12."));
        }
        if let Some(d) = day {
            let max_d = days_in_month(y, m);
            if !(1..=max_d).contains(&d) {
                return Err(format!("Invalid date: {y:04}-{m:02}-{d:02} (max {max_d} days)."));
            }
        }
    } else if day.is_some() {
        return Err("Enter a month when specifying day.".into());
    }
    Ok(())
}

fn ymd_to_epoch_ms(year: i64, month: i64, day: i64) -> Option<i64> {
    if !(1900..=2200).contains(&year) || !(1..=12).contains(&month) {
        return None;
    }
    let max_d = days_in_month(year, month);
    if !(1..=max_d).contains(&day) {
        return None;
    }
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy as u64;
    let days = era * 146_097 + doe as i64 - 719_468;
    Some(days * 86_400_000)
}

// ---------------------------------------------------------------------------
// Lossless ComicInfo.xml parser & writer
// ---------------------------------------------------------------------------

/// ComicInfo.xml `<Manga>` reading-direction enum.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum MangaReading {
    Unknown,
    No,
    Yes,
    YesAndRightToLeft,
}

impl MangaReading {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "unknown" => Some(Self::Unknown),
            "no" => Some(Self::No),
            "yes" => Some(Self::Yes),
            "yesandrighttoleft" => Some(Self::YesAndRightToLeft),
            _ => None,
        }
    }

    pub fn as_xml(self) -> &'static str {
        match self {
            Self::Unknown => "Unknown",
            Self::No => "No",
            Self::Yes => "Yes",
            Self::YesAndRightToLeft => "YesAndRightToLeft",
        }
    }
}

fn parse_status_value(raw: &str) -> Option<i64> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ongoing" => Some(1),
        "completed" | "finished" => Some(2),
        "licensed" => Some(3),
        "publishing finished" => Some(4),
        "cancelled" | "canceled" => Some(5),
        "hiatus" | "on hiatus" => Some(6),
        _ => None,
    }
}

fn status_to_xml(status: i64) -> Option<&'static str> {
    match status {
        1 => Some("Ongoing"),
        2 => Some("Completed"),
        3 => Some("Licensed"),
        4 => Some("Publishing Finished"),
        5 => Some("Cancelled"),
        6 => Some("Hiatus"),
        _ => None,
    }
}

fn xml_unescape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let Some(semi) = after.find(';') else {
            out.push('&');
            rest = after;
            continue;
        };
        let ent = &after[..semi];
        match ent {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ if let Some(hex) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) => {
                if let Some(c) = u32::from_str_radix(hex, 16).ok().and_then(char::from_u32) {
                    out.push(c);
                } else {
                    out.push('&');
                    out.push_str(ent);
                    out.push(';');
                }
            }
            _ if let Some(dec) = ent.strip_prefix('#') => {
                if let Some(c) = dec.parse::<u32>().ok().and_then(char::from_u32) {
                    out.push(c);
                } else {
                    out.push('&');
                    out.push_str(ent);
                    out.push(';');
                }
            }
            _ => {
                out.push('&');
                out.push_str(ent);
                out.push(';');
            }
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    out
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Finds the end index right after `>` of a start/empty tag, skipping quoted attribute values.
fn find_tag_close(s: &str, start: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

/// Extracts element text from a raw child XML slice, handling CDATA and attributes.
fn element_inner_text(s: &str, open_end: usize, close_start: usize) -> String {
    let inner = &s[open_end..close_start];
    let mut out = String::with_capacity(inner.len());
    let mut rest = inner;
    while let Some(cd) = rest.find("<![CDATA[") {
        out.push_str(&xml_unescape(&rest[..cd]));
        let after = &rest[cd + 9..];
        if let Some(end) = after.find("]]>") {
            out.push_str(&after[..end]);
            rest = &after[end + 3..];
        } else {
            out.push_str(after);
            rest = "";
        }
    }
    out.push_str(&xml_unescape(rest));
    out.trim().to_string()
}

struct XmlChild {
    /// Element name (including namespace prefix if any) for element nodes; `None` for comments/text/PIs.
    tag: Option<String>,
    /// Raw verbatim slice preserving comments, attributes, nesting, and unknown fields.
    raw: String,
    /// Leading whitespace/indentation captured immediately before this child.
    lead: String,
    /// Unescaped text content for simple leaf elements.
    text: Option<String>,
    /// True when the element contains nested tags or inline comments that must not be dropped/escaped.
    complex: bool,
    /// Exact opening tag (e.g. `<Series lang="en">`) when replacing leaf content in place.
    open_tag: String,
    /// Exact closing tag (e.g. `</Series>`) when replacing leaf content in place.
    close_tag: String,
}

struct XmlDoc {
    prolog: String,
    root_open: String,
    root_close: String,
    children: Vec<XmlChild>,
    trailing_ws: String,
    epilog: String,
}

fn parse_tag_name(raw_inner: &str) -> &str {
    let end = raw_inner
        .find(|c: char| c.is_ascii_whitespace() || c == '/' || c == '>')
        .unwrap_or(raw_inner.len());
    &raw_inner[..end]
}

fn find_matching_close(s: &str, tag: &str, from: usize) -> Option<(usize, usize)> {
    let mut depth = 1usize;
    let mut pos = from;
    while pos < s.len() {
        let lt = s[pos..].find('<').map(|i| pos + i)?;
        if s[lt..].starts_with("<!--") {
            pos = s[lt + 4..].find("-->").map(|i| lt + 4 + i + 3).unwrap_or(s.len());
            continue;
        }
        if s[lt..].starts_with("<![CDATA[") {
            pos = s[lt + 9..].find("]]>").map(|i| lt + 9 + i + 3).unwrap_or(s.len());
            continue;
        }
        let end = find_tag_close(s, lt + 1)?;
        let inside = &s[lt + 1..end - 1];
        if let Some(close_name) = inside.strip_prefix('/') {
            let name = parse_tag_name(close_name.trim_start());
            if name == tag {
                depth -= 1;
                if depth == 0 {
                    return Some((lt, end));
                }
            }
        } else if !inside.starts_with('?') && !inside.starts_with('!') {
            let name = parse_tag_name(inside.trim_start());
            let self_closing = inside.trim_end().ends_with('/');
            if name == tag && !self_closing {
                depth += 1;
            }
        }
        pos = end;
    }
    None
}

fn parse_xml_doc(xml: &str) -> Option<XmlDoc> {
    let xml = xml.strip_prefix('\u{feff}').unwrap_or(xml);
    // Locate root opening tag (skip XML declaration, comments, and whitespace).
    let mut pos = 0usize;
    let root_start = loop {
        let lt = xml[pos..].find('<').map(|i| pos + i)?;
        if xml[lt..].starts_with("<?") {
            pos = xml[lt + 2..].find("?>").map(|i| lt + 2 + i + 2)?;
        } else if xml[lt..].starts_with("<!--") {
            pos = xml[lt + 4..].find("-->").map(|i| lt + 4 + i + 3)?;
        } else if xml[lt..].starts_with("<!") {
            pos = find_tag_close(xml, lt + 2)?;
        } else {
            break lt;
        }
    };
    let root_open_end = find_tag_close(xml, root_start + 1)?;
    let root_inside = &xml[root_start + 1..root_open_end - 1];
    let root_name = parse_tag_name(root_inside.trim_start());
    if !root_name.eq_ignore_ascii_case("ComicInfo") {
        return None;
    }
    let self_closing_root = root_inside.trim_end().ends_with('/');
    let prolog = xml[..root_start].to_string();
    let (root_open, inner, root_close, epilog) = if self_closing_root {
        let attrs = root_inside.trim_end().strip_suffix('/').unwrap_or(root_inside).trim_end();
        (
            format!("<{attrs}>"),
            "",
            format!("</{root_name}>"),
            xml[root_open_end..].to_string(),
        )
    } else {
        let (close_start, close_end) = find_matching_close(xml, root_name, root_open_end)?;
        (
            xml[root_start..root_open_end].to_string(),
            &xml[root_open_end..close_start],
            xml[close_start..close_end].to_string(),
            xml[close_end..].to_string(),
        )
    };

    let mut children = Vec::new();
    let mut cursor = 0usize;
    while cursor < inner.len() {
        let Some(rel_lt) = inner[cursor..].find('<') else {
            break;
        };
        let lt = cursor + rel_lt;
        let lead = inner[cursor..lt].to_string();
        if inner[lt..].starts_with("<!--") {
            let end = inner[lt + 4..].find("-->").map(|i| lt + 4 + i + 3).unwrap_or(inner.len());
            children.push(XmlChild {
                tag: None,
                raw: inner[lt..end].to_string(),
                lead,
                text: None,
                complex: false,
                open_tag: String::new(),
                close_tag: String::new(),
            });
            cursor = end;
            continue;
        }
        if inner[lt..].starts_with("<![CDATA[") {
            let end = inner[lt + 9..].find("]]>").map(|i| lt + 9 + i + 3).unwrap_or(inner.len());
            children.push(XmlChild {
                tag: None,
                raw: inner[lt..end].to_string(),
                lead,
                text: None,
                complex: false,
                open_tag: String::new(),
                close_tag: String::new(),
            });
            cursor = end;
            continue;
        }
        if inner[lt..].starts_with("<?") {
            let end = inner[lt + 2..].find("?>").map(|i| lt + 2 + i + 2).unwrap_or(inner.len());
            children.push(XmlChild {
                tag: None,
                raw: inner[lt..end].to_string(),
                lead,
                text: None,
                complex: false,
                open_tag: String::new(),
                close_tag: String::new(),
            });
            cursor = end;
            continue;
        }
        let open_end = find_tag_close(inner, lt + 1)?;
        let inside = &inner[lt + 1..open_end - 1];
        if inside.starts_with('/') {
            return None;
        }
        let name = parse_tag_name(inside.trim_start()).to_string();
        let is_empty = inside.trim_end().ends_with('/');
        if is_empty {
            let open_attrs = inside.trim_end().strip_suffix('/').unwrap_or(inside).trim_end();
            children.push(XmlChild {
                tag: Some(name.clone()),
                raw: inner[lt..open_end].to_string(),
                lead,
                text: None,
                complex: false,
                open_tag: format!("<{open_attrs}>"),
                close_tag: format!("</{name}>"),
            });
            cursor = open_end;
        } else if let Some((close_start, close_end)) = find_matching_close(inner, &name, open_end) {
            let body = &inner[open_end..close_start];
            let has_nested_elem = {
                let mut scan = body;
                let mut found = false;
                while let Some(i) = scan.find('<') {
                    let after = &scan[i..];
                    if let Some(after_cd) = after.strip_prefix("<![CDATA[") {
                        scan = after_cd.find("]]>").map(|e| &after_cd[e + 3..]).unwrap_or("");
                    } else {
                        // Treat inline comments and nested tags as complex content so we preserve them verbatim.
                        found = true;
                        break;
                    }
                }
                found
            };
            let text = (!has_nested_elem).then(|| element_inner_text(inner, open_end, close_start)).filter(|t| !t.is_empty());
            children.push(XmlChild {
                tag: Some(name),
                raw: inner[lt..close_end].to_string(),
                lead,
                text,
                complex: has_nested_elem,
                open_tag: inner[lt..open_end].to_string(),
                close_tag: inner[close_start..close_end].to_string(),
            });
            cursor = close_end;
        } else {
            return None;
        }
    }
    let trailing_ws = inner[cursor..].to_string();
    Some(XmlDoc {
        prolog,
        root_open,
        root_close,
        children,
        trailing_ws,
        epilog,
    })
}

impl XmlDoc {
    fn default_empty() -> Self {
        Self {
            prolog: "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n".into(),
            root_open: "<ComicInfo xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xmlns:xsd=\"http://www.w3.org/2001/XMLSchema\">".into(),
            root_close: "</ComicInfo>".into(),
            children: Vec::new(),
            trailing_ws: "\n".into(),
            epilog: "\n".into(),
        }
    }

    fn get_tag(&self, name: &str) -> Option<String> {
        self.children
            .iter()
            .find(|c| c.tag.as_deref().is_some_and(|t| t.eq_ignore_ascii_case(name)))
            .and_then(|c| c.text.clone())
    }

    fn set_tag(&mut self, name: &str, value: Option<&str>) {
        let trimmed = value.map(str::trim).filter(|s| !s.is_empty());
        let matches: Vec<usize> = self
            .children
            .iter()
            .enumerate()
            .filter_map(|(i, c)| c.tag.as_deref().is_some_and(|t| t.eq_ignore_ascii_case(name)).then_some(i))
            .collect();
        if let Some(&first_ix) = matches.first() {
            if let Some(v) = trimmed {
                if self.children[first_ix].complex {
                    // Preserve elements containing inline comments or nested markup verbatim.
                    return;
                }
                let child = &mut self.children[first_ix];
                child.text = Some(v.to_string());
                child.raw = format!("{}{}{}", child.open_tag, xml_escape(v), child.close_tag);
                // Remove stale duplicate copies after the first matching tag.
                for &dup_ix in matches[1..].iter().rev() {
                    if !self.children[dup_ix].complex {
                        self.children.remove(dup_ix);
                    }
                }
            } else {
                for &ix in matches.iter().rev() {
                    if !self.children[ix].complex {
                        self.children.remove(ix);
                    }
                }
            }
        } else if let Some(v) = trimmed {
            let lead = self
                .children
                .iter()
                .rev()
                .find(|c| c.lead.contains('\n'))
                .map_or_else(
                    || "\n  ".to_string(),
                    |c| {
                        let indent = c.lead.rsplit('\n').next().unwrap_or("  ");
                        format!("\n{indent}")
                    },
                );
            self.children.push(XmlChild {
                tag: Some(name.to_string()),
                raw: format!("<{name}>{}</{name}>", xml_escape(v)),
                lead,
                text: Some(v.to_string()),
                complex: false,
                open_tag: format!("<{name}>"),
                close_tag: format!("</{name}>"),
            });
        }
    }

    fn normalize_utf8_prolog(&mut self) {
        let mut search = 0usize;
        let start = loop {
            let Some(rel) = self.prolog[search..].find("<?xml") else { return };
            let idx = search + rel;
            if self.prolog.as_bytes().get(idx + 5).is_some_and(u8::is_ascii_whitespace) {
                break idx;
            }
            search = idx + 5;
        };
        if let Some(end_rel) = self.prolog[start..].find("?>") {
            let decl = &self.prolog[start..start + end_rel];
            let lower = decl.to_ascii_lowercase();
            if let Some(enc_idx) = lower.find("encoding") {
                let after = &decl[enc_idx + "encoding".len()..];
                let trimmed = after.trim_start();
                if let Some(eq_rest) = trimmed.strip_prefix('=') {
                    let val_start_ws = eq_rest.trim_start();
                    if let Some(q) = val_start_ws.chars().next().filter(|&c| c == '"' || c == '\'')
                        && let Some(q_end) = val_start_ws[1..].find(q)
                    {
                        let enc_val = &val_start_ws[1..1 + q_end];
                        if !enc_val.eq_ignore_ascii_case("utf-8") && !enc_val.eq_ignore_ascii_case("utf8") {
                            let val_offset = start + enc_idx + "encoding".len()
                                + (after.len() - trimmed.len())
                                + 1
                                + (eq_rest.len() - val_start_ws.len())
                                + 1;
                            self.prolog.replace_range(val_offset..val_offset + q_end, "utf-8");
                        }
                    }
                }
            }
        }
    }

    fn render(&self) -> String {
        let mut out = String::new();
        out.push_str(&self.prolog);
        out.push_str(&self.root_open);
        for c in &self.children {
            out.push_str(&c.lead);
            out.push_str(&c.raw);
        }
        out.push_str(&self.trailing_ws);
        if !self.children.is_empty() && !self.trailing_ws.contains('\n') {
            out.push('\n');
        }
        out.push_str(&self.root_close);
        out.push_str(&self.epilog);
        out
    }
}

#[derive(Default, Debug, PartialEq, Clone)]
pub struct ComicInfo {
    pub title: Option<String>,
    pub chapter_title: Option<String>,
    pub author: Option<String>,
    pub artist: Option<String>,
    pub summary: Option<String>,
    pub genre: Option<String>,
    /// Proper ComicInfo.xml `<Manga>` reading-direction enum.
    pub manga: Option<MangaReading>,
    /// Publishing status (`1` Ongoing, `2` Completed, `5` Cancelled, `6` Hiatus).
    pub status: Option<i64>,
    pub number: Option<f64>,
    pub scanlator: Option<String>,
    pub year: Option<i64>,
    pub month: Option<i64>,
    pub day: Option<i64>,
}

impl ComicInfo {
    pub fn date_upload_ms(&self) -> Option<i64> {
        ymd_to_epoch_ms(self.year?, self.month.unwrap_or(1), self.day.unwrap_or(1))
    }

    pub fn display_title(&self) -> Option<&str> {
        self.title.as_deref().or(self.chapter_title.as_deref())
    }
}

pub fn parse_comic_info(xml: &str) -> ComicInfo {
    let Some(doc) = parse_xml_doc(xml) else {
        return ComicInfo::default();
    };
    let raw_manga = doc.get_tag("Manga");
    let manga = raw_manga.as_deref().and_then(MangaReading::parse);
    let status = doc
        .get_tag("PublishingStatusTachiyomi")
        .or_else(|| {
            doc.children.iter().find_map(|c| {
                c.tag
                    .as_deref()
                    .filter(|t| t.rsplit_once(':').is_some_and(|(_, local)| local.eq_ignore_ascii_case("PublishingStatusTachiyomi")))
                    .and_then(|_| c.text.clone())
            })
        })
        .or_else(|| doc.get_tag("Status"))
        .and_then(|s| parse_status_value(&s))
        // Backward compatibility for legacy files that stored status strings inside `<Manga>`.
        .or_else(|| raw_manga.as_deref().and_then(parse_status_value));
    // Keep `<Series>` (`title`) strictly distinct from `<Title>` (`chapter_title`) so round-trips stay lossless.
    let series = doc.get_tag("Series");
    let chapter_title = doc.get_tag("Title");
    ComicInfo {
        title: series,
        chapter_title,
        author: doc.get_tag("Writer"),
        artist: doc.get_tag("Penciller"),
        summary: doc.get_tag("Summary"),
        genre: doc.get_tag("Genre"),
        manga,
        status,
        number: doc.get_tag("Number").and_then(|s| crate::chapter_num::parse_decimal(&s)),
        scanlator: doc.get_tag("ScanInformation").or_else(|| doc.get_tag("Translator")),
        year: doc.get_tag("Year").and_then(|s| s.parse::<i64>().ok()),
        month: doc.get_tag("Month").and_then(|s| s.parse::<i64>().ok()),
        day: doc.get_tag("Day").and_then(|s| s.parse::<i64>().ok()),
    }
}

/// Reads `ComicInfo.xml` from a local series folder (falling back to the earliest chapter archive) or directly from a `.cbz`/`.zip`.
pub fn read_comic_info(target: &Path) -> Option<ComicInfo> {
    let lp = long_path(target);
    if lp.is_file() && is_archive(target) {
        return read_archive_comic_info(target);
    }
    read_file_capped(&long_path(&target.join("ComicInfo.xml")), MAX_XML_BYTES, "ComicInfo.xml")
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .map(|xml| parse_comic_info(&xml))
        .or_else(|| {
            chapter_paths_sorted(target).into_iter().find_map(|ch| {
                if ch.is_file() && is_archive(&ch) {
                    read_archive_comic_info(&ch)
                } else {
                    read_file_capped(&long_path(&ch.join("ComicInfo.xml")), MAX_XML_BYTES, "ComicInfo.xml")
                        .ok()
                        .and_then(|b| String::from_utf8(b).ok())
                        .map(|xml| parse_comic_info(&xml))
                }
            })
        })
}

/// Losslessly merges `info` into an existing `ComicInfo.xml` string (preserving unknown fields,
/// attributes, comments, namespaces, and `<Pages>`).
pub fn merge_comic_info_xml(existing_xml: Option<&str>, info: &ComicInfo) -> String {
    let mut doc = existing_xml.and_then(parse_xml_doc).unwrap_or_else(XmlDoc::default_empty);
    doc.normalize_utf8_prolog();
    doc.set_tag("Series", info.title.as_deref());
    if info.chapter_title.is_some() {
        doc.set_tag("Title", info.chapter_title.as_deref());
    }
    doc.set_tag("Writer", info.author.as_deref());
    doc.set_tag("Penciller", info.artist.as_deref());
    doc.set_tag("Summary", info.summary.as_deref());
    doc.set_tag("Genre", info.genre.as_deref());
    if let Some(m) = info.manga {
        doc.set_tag("Manga", Some(m.as_xml()));
    } else if doc
        .get_tag("Manga")
        .as_deref()
        .is_some_and(|raw| parse_status_value(raw).is_some())
    {
        // Migrate legacy KuroYomi status text out of `<Manga>`.
        doc.set_tag("Manga", None);
    }
    let status_tag = if doc.get_tag("PublishingStatusTachiyomi").is_some() {
        "PublishingStatusTachiyomi".to_string()
    } else if let Some(existing) = doc.children.iter().find_map(|c| {
        c.tag.as_deref().filter(|t| {
            t.rsplit_once(':')
                .is_some_and(|(_, local)| local.eq_ignore_ascii_case("PublishingStatusTachiyomi"))
        })
    }) {
        existing.to_string()
    } else if doc.get_tag("Status").is_some() {
        "Status".to_string()
    } else {
        "PublishingStatusTachiyomi".to_string()
    };
    match info.status {
        None => doc.set_tag(&status_tag, None),
        Some(code) => {
            if let Some(status_text) = status_to_xml(code) {
                doc.set_tag(&status_tag, Some(status_text));
            }
        }
    }
    let num_str = info.number.map(|n| n.to_string());
    if info.number.is_some() {
        doc.set_tag("Number", num_str.as_deref());
    }
    if info.scanlator.is_some() {
        doc.set_tag("ScanInformation", info.scanlator.as_deref());
    }
    let year_str = info.year.map(|v| v.to_string());
    let month_str = info.month.map(|v| v.to_string());
    let day_str = info.day.map(|v| v.to_string());
    doc.set_tag("Year", year_str.as_deref());
    doc.set_tag("Month", month_str.as_deref());
    doc.set_tag("Day", day_str.as_deref());
    doc.render()
}

/// Writes `ComicInfo.xml` atomically to a series/chapter folder or `.cbz`/`.zip` archive.
pub fn write_comic_info(target: &Path, info: &ComicInfo) -> Result<PathBuf, String> {
    if long_path(target).is_file() && is_archive(target) {
        write_archive_comic_info(target, info)?;
        Ok(target.to_path_buf())
    } else {
        write_comic_info_xml(target, info)
    }
}

/// Writes a series- or chapter-level `ComicInfo.xml` atomically while preserving unknown fields.
pub fn write_comic_info_xml(dir: &Path, info: &ComicInfo) -> Result<PathBuf, String> {
    validate_date(info.year, info.month, info.day)?;
    let lp_dir = long_path(dir);
    if !lp_dir.is_dir() {
        return Err("Folder does not exist".into());
    }
    let path = dir.join("ComicInfo.xml");
    let lp_path = long_path(&path);
    let existing = if lp_path.exists() {
        let bytes = read_file_capped(&lp_path, MAX_XML_BYTES, "ComicInfo.xml")?;
        let text = String::from_utf8(bytes).map_err(|_| "Existing ComicInfo.xml is not valid UTF-8".to_string())?;
        if !text.trim().is_empty() && parse_xml_doc(&text).is_none() {
            return Err("Existing ComicInfo.xml could not be parsed safely".into());
        }
        Some(text)
    } else {
        None
    };
    let xml = merge_comic_info_xml(existing.as_deref(), info);
    crate::fs_util::atomic_write(&lp_path, xml).map_err(|e| e.to_string())?;
    Ok(path)
}

fn read_zip_entry_capped(
    zip: &mut zip::ZipArchive<std::fs::File>,
    name: &str,
    pw: &str,
    limit: u64,
    label: &str,
) -> Result<Vec<u8>, String> {
    let read_capped = |entry: zip::read::ZipFile<'_, std::fs::File>| -> Result<Vec<u8>, String> {
        let mut buf = Vec::new();
        entry.take(limit.saturating_add(1)).read_to_end(&mut buf).map_err(|e| format!("read {label}: {e}"))?;
        if buf.len() as u64 > limit {
            return Err(format!("{label} exceeds {} KB limit", limit / 1024));
        }
        Ok(buf)
    };
    let first_err = match zip.by_name(name) {
        Ok(e) => return read_capped(e),
        Err(e) => e.to_string(),
    };
    if !pw.is_empty() {
        let e = zip
            .by_name_decrypt(name, pw.as_bytes())
            .map_err(|err| format!("{label}: {first_err} / {err}"))?;
        return read_capped(e);
    }
    Err(format!("{label}: {first_err}"))
}

/// Atomically updates or adds `ComicInfo.xml` inside a `.cbz`/`.zip` archive, preserving all other entries.
pub fn write_archive_comic_info(archive_path: &Path, info: &ComicInfo) -> Result<(), String> {
    validate_date(info.year, info.month, info.day)?;
    let _rw = ARCHIVE_RW.write().unwrap_or_else(|e| e.into_inner());
    let lp = long_path(archive_path);
    if !lp.is_file() || !is_archive(archive_path) {
        return Err("Archive does not exist".into());
    }
    release_cached_archives(Some(archive_path));

    let src_file = std::fs::File::open(&lp).map_err(|e| format!("{}: {e}", archive_path.display()))?;
    let mut reader = zip::ZipArchive::new(src_file).map_err(|e| format!("archive error: {e}"))?;
    let existing_xml_name = reader
        .file_names()
        .flatten()
        .find(|n| {
            !archive_entry_is_hidden(n)
                && archive_entry_basename(n).is_some_and(|f| f.eq_ignore_ascii_case("ComicInfo.xml"))
        })
        .map(|n| n.into_owned());
    let pw = crate::downloads::cbz_password();
    let existing_xml = match existing_xml_name.as_deref() {
        Some(name) => {
            let entry_bytes = read_zip_entry_capped(&mut reader, name, &pw, MAX_XML_BYTES, "ComicInfo.xml")?;
            let text = String::from_utf8(entry_bytes).map_err(|_| "Existing ComicInfo.xml is not valid UTF-8".to_string())?;
            if !text.trim().is_empty() && parse_xml_doc(&text).is_none() {
                return Err("Existing ComicInfo.xml could not be parsed safely".into());
            }
            Some(text)
        }
        None => None,
    };
    let merged_xml = merge_comic_info_xml(existing_xml.as_deref(), info);
    let xml_target_name = existing_xml_name.as_deref().unwrap_or("ComicInfo.xml");

    let tmp = next_temp_path(&lp, "cbz");
    let _ = std::fs::remove_file(&tmp);

    let result = (|| -> Result<(), String> {
        let tmp_file = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
        let mut writer = zip::ZipWriter::new(tmp_file);
        let mut was_encrypted = false;
        for i in 0..reader.len() {
            let entry = reader.by_index_raw(i).map_err(|e| e.to_string())?;
            let ename = entry.name().map_err(|e| e.to_string())?;
            let is_xml = !archive_entry_is_hidden(ename.as_ref())
                && archive_entry_basename(ename.as_ref()).is_some_and(|f| f.eq_ignore_ascii_case("ComicInfo.xml"));
            if is_xml {
                if ename.as_ref() == xml_target_name && entry.encrypted() {
                    was_encrypted = true;
                }
                continue;
            }
            writer.raw_copy_file(entry).map_err(|e| format!("copy entry failed: {e}"))?;
        }
        let mut opts = zip::write::SimpleFileOptions::default();
        if was_encrypted && !pw.is_empty() {
            opts = opts.with_aes_encryption(zip::AesMode::Aes256, &pw);
        }
        writer
            .start_file(xml_target_name, opts)
            .map_err(|e| e.to_string())?;
        writer.write_all(merged_xml.as_bytes()).map_err(|e| e.to_string())?;
        writer.finish().map_err(|e| e.to_string())?;
        Ok(())
    })();

    drop(reader);
    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = crate::fs_util::rename_retry(&tmp, &lp) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    release_cached_archives(Some(archive_path));
    Ok(())
}

/// Copies a chosen image into a local series folder as `cover.<ext>` atomically before removing prior cover.* files.
pub fn save_custom_cover(series_dir: &Path, source_image: &Path) -> Result<PathBuf, String> {
    let lp_dir = long_path(series_dir);
    let lp_src = long_path(source_image);
    if !lp_dir.is_dir() {
        return Err("Local series folder does not exist".into());
    }
    if !lp_src.is_file() || !is_image(source_image) {
        return Err("Selected file is not a supported image".into());
    }
    let ext = source_image
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "jpg".into());
    let dest = series_dir.join(format!("cover.{ext}"));
    let lp_dest = long_path(&dest);
    // Skip when the chosen image is already the destination cover file.
    if let (Ok(sc), Ok(dc)) = (std::fs::canonicalize(&lp_src), std::fs::canonicalize(&lp_dest))
        && sc == dc
    {
        return Ok(dest);
    }
    let tmp = next_temp_path(&lp_dest, "cover");
    let _ = std::fs::remove_file(&tmp);
    if let Err(e) = std::fs::copy(&lp_src, &tmp).and_then(|_| crate::fs_util::rename_retry(&tmp, &lp_dest)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    let dest_canon = std::fs::canonicalize(&lp_dest).ok();
    if let Ok(entries) = std::fs::read_dir(&lp_dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_file() && is_cover_name(&p) {
                let is_same = match (&dest_canon, std::fs::canonicalize(&p).ok()) {
                    (Some(dc), Some(pc)) => dc == &pc,
                    _ => p == lp_dest,
                };
                if !is_same {
                    let _ = std::fs::remove_file(p);
                }
            }
        }
    }
    Ok(dest)
}

fn read_archive_comic_info(archive_path: &Path) -> Option<ComicInfo> {
    let pw = crate::downloads::cbz_password();
    with_cached_zip(archive_path, |zip| {
        let Some(target) = zip
            .file_names()
            .flatten()
            .find(|n| {
                !archive_entry_is_hidden(n)
                    && archive_entry_basename(n).is_some_and(|f| f.eq_ignore_ascii_case("ComicInfo.xml"))
            })
            .map(|n| n.into_owned())
        else {
            // Return Ok(None) so archives without ComicInfo.xml remain cached.
            return Ok(None);
        };
        let buf = match read_zip_entry_capped(zip, &target, &pw, MAX_XML_BYTES, "ComicInfo.xml") {
            Ok(b) => b,
            Err(e) if e.contains("exceeds") => return Ok(None),
            Err(e) => return Err(e),
        };
        let xml = String::from_utf8(buf).ok();
        Ok(xml.as_deref().map(parse_comic_info))
    })
    .ok()
    .flatten()
}

/// Extracts a bracketed `[Group]` scanlator tag from a local chapter filename when XML is absent,
/// skipping common noise/language tags (`[RAW]`, `[END]`, `[EN]`, etc.) and supporting nested brackets.
fn extract_local_scanlator(name: &str) -> Option<String> {
    let bytes = name.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'[' {
            i += 1;
            continue;
        }
        let start = i + 1;
        let mut depth = 1usize;
        let mut j = start;
        while j < bytes.len() && depth > 0 {
            if bytes[j] == b'[' {
                depth += 1;
            } else if bytes[j] == b']' {
                depth -= 1;
            }
            if depth > 0 {
                j += 1;
            }
        }
        if depth != 0 {
            break;
        }
        let tag = name[start..j].trim();
        let lower = tag.to_ascii_lowercase();
        let is_noise = tag.is_empty()
            || matches!(
                lower.as_str(),
                "raw" | "end" | "final" | "official" | "digital" | "color" | "colored" | "hq" | "lq"
                    | "uncensored" | "censored" | "complete" | "completed" | "oneshot" | "extra"
                    | "en" | "eng" | "jp" | "ja" | "jpn" | "ko" | "kr" | "kor" | "zh" | "cn" | "chi"
                    | "fr" | "fre" | "es" | "spa" | "de" | "ger" | "pt" | "pt-br" | "ru" | "it"
            );
        if !is_noise {
            return Some(tag.to_string());
        }
        i = j + 1;
    }
    None
}

fn find_cover_in_dir(dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(long_path(dir)).ok()?;
    let mut covers: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && !is_hidden_path(p) && is_cover_name(p))
        .collect();
    covers.sort_by(|a, b| {
        a.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .cmp(&b.file_name().unwrap_or_default().to_string_lossy())
    });
    covers.into_iter().next()
}

fn is_safe_archive_entry(name: &str) -> bool {
    if name.is_empty() || name.contains('\0') || name.starts_with(['/', '\\']) {
        return false;
    }
    let segs: Vec<&str> = name.split(['/', '\\']).collect();
    segs.iter().all(|seg| !seg.is_empty() && *seg != ".." && !seg.contains(':'))
}

fn is_safe_folder_entry(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', ':', '\0'])
        && Path::new(name).file_name().and_then(|n| n.to_str()) == Some(name)
}

/// Lists chapter archives and image folders in deterministic ascending natural order without opening CBZs.
fn chapter_paths_sorted(series_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(long_path(series_dir)) else {
        return Vec::new();
    };
    let mut items: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if is_hidden_path(&p) {
                return None;
            }
            if p.is_file() && is_archive(&p) {
                let name = p.file_stem()?.to_string_lossy().to_string();
                Some((name, series_dir.join(p.file_name()?)))
            } else if p.is_dir() && has_images(&p) {
                let name = p.file_name()?.to_string_lossy().to_string();
                Some((name, series_dir.join(p.file_name()?)))
            } else {
                None
            }
        })
        .collect();
    items.sort_by(|a, b| natural_cmp(&a.0, &b.0).then_with(|| a.1.cmp(&b.1)));
    items = dedup_case_insensitive(items, |(_, path)| path.to_string_lossy().into_owned());
    items.into_iter().map(|(_, p)| p).collect()
}

/// Picks the earliest chapter archive or image folder without opening every CBZ for `ComicInfo.xml`.
fn first_chapter_path(series_dir: &Path) -> Option<PathBuf> {
    chapter_paths_sorted(series_dir).into_iter().next()
}

pub fn read_cover_bytes(series_dir: &Path) -> Option<Vec<u8>> {
    if let Some(cover) = find_cover_in_dir(series_dir) {
        return read_file_capped(&cover, MAX_COVER_BYTES, "cover").ok();
    }
    let first = first_chapter_path(series_dir)?;
    let pages = page_files(&first);
    let first_page = pages.first()?;
    read_page_bytes_capped(&first, first_page, MAX_COVER_BYTES).ok()
}

/// Cheap metadata probe for `list_series` (root `ComicInfo.xml`, or up to the first 3 chapters so
/// an untagged earlier folder doesn't hide metadata in the next CBZ while avoiding huge archive storms).
fn read_comic_info_shallow(target: &Path) -> Option<ComicInfo> {
    let root_xml = read_file_capped(&long_path(&target.join("ComicInfo.xml")), MAX_XML_BYTES, "ComicInfo.xml")
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .map(|xml| parse_comic_info(&xml));
    if root_xml.is_some() {
        return root_xml;
    }
    chapter_paths_sorted(target).into_iter().take(3).find_map(|ch| {
        if ch.is_file() && is_archive(&ch) {
            read_archive_comic_info(&ch)
        } else {
            read_file_capped(&long_path(&ch.join("ComicInfo.xml")), MAX_XML_BYTES, "ComicInfo.xml")
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .map(|xml| parse_comic_info(&xml))
        }
    })
}

/// Scans `root` where each immediate subdirectory is a series containing .cbz/.zip files or image subfolders.
pub fn list_series(root: &Path) -> Vec<Value> {
    let Ok(entries) = std::fs::read_dir(long_path(root)) else {
        return vec![];
    };
    let mut dirs: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if !p.is_dir() || is_hidden_path(&p) {
                return None;
            }
            let name = p.file_name()?.to_string_lossy().to_string();
            Some((name.clone(), root.join(name)))
        })
        .collect();
    dirs.sort_by(|a, b| natural_cmp(&a.0, &b.0).then_with(|| a.0.cmp(&b.0)));
    dirs = dedup_case_insensitive(dirs, |(name, _)| name.clone());
    dirs.into_iter()
        .filter_map(|(folder_name, dir)| {
            let first = first_chapter_path(&dir);
            if first.is_none() && find_cover_in_dir(&dir).is_none() {
                return None;
            }
            let info = read_comic_info_shallow(&dir).unwrap_or_default();
            Some((folder_name, dir, info))
        })
        .map(|(folder_name, dir, info)| {
            let title = info
                .display_title()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or(folder_name);
            let cover = find_cover_in_dir(&dir)
                .map(|p| path_to_file_url(&p))
                .unwrap_or_default();
            json!({
                "url": dir.to_string_lossy().to_string(),
                "title": title,
                "author": info.author.unwrap_or_default(),
                "artist": info.artist.unwrap_or_default(),
                "description": info.summary.unwrap_or_default(),
                "genre": info.genre.unwrap_or_default(),
                "status": info.status.unwrap_or(0),
                "thumbnailUrl": cover,
                "initialized": true,
                "local": true,
            })
        })
        .collect()
}

/// Lists chapters newest-first (matching extension convention) inside a local series directory.
pub fn chapters(series_dir: &Path) -> Vec<Value> {
    let Ok(entries) = std::fs::read_dir(long_path(series_dir)) else {
        return vec![];
    };
    let mut items: Vec<(String, PathBuf, bool)> = entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if is_hidden_path(&p) {
                return None;
            }
            let file_name = p.file_name()?;
            let clean_path = series_dir.join(file_name);
            if p.is_file() && is_archive(&p) {
                let name = p.file_stem()?.to_string_lossy().to_string();
                Some((name, clean_path, true))
            } else if p.is_dir() && has_images(&p) {
                let name = file_name.to_string_lossy().to_string();
                Some((name, clean_path, false))
            } else {
                None
            }
        })
        .collect();
    // Sort newest-first so index 0 is the latest chapter like extensions.
    items.sort_by(|a, b| natural_cmp(&b.0, &a.0).then_with(|| a.1.cmp(&b.1)));
    items = dedup_case_insensitive(items, |(_, path, _)| path.to_string_lossy().into_owned());
    let len = items.len();
    items
        .into_iter()
        .enumerate()
        .map(|(idx, (name, path, is_zip))| {
            let modified = std::fs::metadata(long_path(&path))
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0i64, |d| d.as_millis() as i64);
            let info = if is_zip {
                read_archive_comic_info(&path)
            } else {
                read_file_capped(&long_path(&path.join("ComicInfo.xml")), MAX_XML_BYTES, "ComicInfo.xml")
                    .ok()
                    .and_then(|b| String::from_utf8(b).ok())
                    .map(|s| parse_comic_info(&s))
            };
            let parsed = if info.as_ref().is_none_or(|i| i.number.is_none() || i.scanlator.is_none()) {
                Some(crate::chapter_num::parse_name(&name))
            } else {
                None
            };
            let date_upload = info
                .as_ref()
                .and_then(ComicInfo::date_upload_ms)
                .unwrap_or(modified);
            let number = info
                .as_ref()
                .and_then(|i| i.number)
                .or_else(|| parsed.as_ref().and_then(|p| p.number))
                .unwrap_or_else(|| (len - idx) as f64);
            let scanlator = info
                .as_ref()
                .and_then(|i| i.scanlator.clone())
                .or_else(|| parsed.and_then(|p| p.scanlator))
                .or_else(|| extract_local_scanlator(&name))
                .unwrap_or_else(|| if is_zip { "CBZ".into() } else { "Folder".into() });
            json!({
                "url": path.to_string_lossy().to_string(),
                "name": name,
                "dateUpload": date_upload,
                "chapterNumber": number,
                "scanlator": scanlator,
            })
        })
        .collect()
}

fn has_images(dir: &Path) -> bool {
    std::fs::read_dir(long_path(dir))
        .ok()
        .is_some_and(|it| it.flatten().any(|e| {
            let p = e.path();
            p.is_file() && !is_hidden_path(&p) && is_image(&p)
        }))
}

/// Returns ordered page identifiers (entry names for archives, filenames for folders).
pub fn page_files(chapter_path: &Path) -> Vec<String> {
    let lp = long_path(chapter_path);
    if lp.is_file() && is_archive(chapter_path) {
        let mut names = with_cached_zip(chapter_path, |zip| {
            let mut out: Vec<String> = zip
                .file_names()
                .flatten()
                .filter(|name| {
                    !name.ends_with(['/', '\\'])
                        && is_safe_archive_entry(name)
                        && !archive_entry_is_hidden(name)
                        && is_image(Path::new(&name.replace('\\', "/")))
                })
                .map(|name| name.into_owned())
                .collect();
            out.sort_by(|a, b| {
                let an = a.replace('\\', "/");
                let bn = b.replace('\\', "/");
                crate::chapter_num::natural_cmp_filename(&an, &bn).then_with(|| a.cmp(b))
            });
            Ok(dedup_case_insensitive(out, |n| n.replace('\\', "/")))
        })
        .unwrap_or_default();
        names.shrink_to_fit();
        names
    } else if lp.is_dir() {
        let Ok(entries) = std::fs::read_dir(&lp) else {
            return vec![];
        };
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if p.is_file() && !is_hidden_path(&p) && is_image(&p) {
                    p.file_name().map(|n| n.to_string_lossy().to_string())
                } else {
                    None
                }
            })
            .collect();
        names.sort_by(|a, b| crate::chapter_num::natural_cmp_filename(a, b).then_with(|| a.cmp(b)));
        dedup_case_insensitive(names, |n| n.clone())
    } else {
        vec![]
    }
}

pub fn read_page_bytes(chapter_path: &Path, page_ref: &str) -> Result<Vec<u8>, String> {
    read_page_bytes_capped(chapter_path, page_ref, MAX_PAGE_BYTES)
}

fn read_page_bytes_capped(chapter_path: &Path, page_ref: &str, max_bytes: u64) -> Result<Vec<u8>, String> {
    let lp = long_path(chapter_path);
    if lp.is_file() && is_archive(chapter_path) {
        if !is_safe_archive_entry(page_ref) {
            return Err(format!("Refusing unsafe archive entry: {page_ref}"));
        }
        let pw = crate::downloads::cbz_password();
        with_cached_zip(chapter_path, |zip| {
            let read_entry = |entry: zip::read::ZipFile<'_, std::fs::File>| -> Result<Vec<u8>, String> {
                // Never pre-allocate from untrusted zip header entry.size().
                let mut buf = Vec::new();
                entry
                    .take(max_bytes.saturating_add(1))
                    .read_to_end(&mut buf)
                    .map_err(|e| format!("read {page_ref}: {e}"))?;
                if buf.len() as u64 > max_bytes {
                    return Err(format!("entry {page_ref} exceeds {} MB limit", max_bytes / (1024 * 1024)));
                }
                Ok(buf)
            };
            let first_err = match zip.by_name(page_ref) {
                Ok(entry) => return read_entry(entry),
                Err(e) => e.to_string(),
            };
            if !pw.is_empty() {
                let entry = zip
                    .by_name_decrypt(page_ref, pw.as_bytes())
                    .map_err(|err| format!("entry {page_ref}: {first_err} / {err}"))?;
                return read_entry(entry);
            }
            Err(format!("entry {page_ref}: {first_err}"))
        })
    } else {
        if !is_safe_folder_entry(page_ref) {
            return Err(format!("Refusing unsafe page path: {page_ref}"));
        }
        let dir_canon = std::fs::canonicalize(&lp).map_err(|e| format!("{}: {e}", chapter_path.display()))?;
        let full = lp.join(page_ref);
        let full_canon = std::fs::canonicalize(&full).map_err(|e| format!("{}: {e}", full.display()))?;
        if full_canon.parent() != Some(dir_canon.as_path()) || !full_canon.is_file() {
            return Err(format!("Refusing page outside chapter folder: {page_ref}"));
        }
        read_file_capped(&full_canon, max_bytes, page_ref)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_order_sorts_chapter_numbers_numerically() {
        let mut v = vec!["Ch 10", "Ch 2", "Ch 1", "ch 20", "Ch 02"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, vec!["Ch 1", "Ch 2", "Ch 02", "Ch 10", "ch 20"]);
    }

    #[test]
    fn strict_date_validation_rejects_impossible_dates() {
        assert!(ymd_to_epoch_ms(2024, 2, 29).is_some());
        assert!(ymd_to_epoch_ms(2000, 2, 29).is_some());
        assert!(ymd_to_epoch_ms(2023, 2, 29).is_none());
        assert!(ymd_to_epoch_ms(1900, 2, 29).is_none());
        assert!(ymd_to_epoch_ms(2025, 2, 30).is_none());
        assert!(ymd_to_epoch_ms(2025, 4, 31).is_none());
        assert!(ymd_to_epoch_ms(2025, 13, 1).is_none());
        assert!(ymd_to_epoch_ms(2025, 0, 1).is_none());
        assert!(ymd_to_epoch_ms(2025, 6, 0).is_none());
        assert!(validate_date(Some(2025), Some(2), Some(30)).is_err());
        assert!(validate_date(Some(2024), Some(2), Some(29)).is_ok());
        assert!(validate_date(None, Some(5), None).is_err());
        assert!(validate_date(Some(2025), None, Some(10)).is_err());
        assert!(validate_date(None, None, None).is_ok());
    }

    #[test]
    fn file_url_handles_windows_drive_spaces_and_extended_prefix() {
        assert_eq!(
            path_to_file_url(Path::new(r"C:\Manga\One Piece #1\cover.jpg")),
            "file:///C:/Manga/One%20Piece%20%231/cover.jpg"
        );
        assert_eq!(
            path_to_file_url(Path::new(r"\\?\C:\Manga\cover.png")),
            "file:///C:/Manga/cover.png"
        );
        assert_eq!(
            path_to_file_url(Path::new(r"\\?\UNC\server\share\cover.png")),
            "file://server/share/cover.png"
        );
        assert_eq!(
            path_to_file_url(Path::new("/home/user/manga/cover.jpg")),
            "file:///home/user/manga/cover.jpg"
        );
    }

    #[test]
    fn parses_comic_info_losslessly_and_preserves_unknown_fields_and_rtl() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<ComicInfo xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <!-- keep this comment -->
  <Title>Episode One</Title>
  <Series>Dungeon &amp; Tea &#x2605;</Series>
  <Writer>Alice</Writer>
  <Penciller>Bob</Penciller>
  <Genre>Action, Comedy</Genre>
  <Volume>3</Volume>
  <PageCount>42</PageCount>
  <LanguageISO>ja</LanguageISO>
  <AgeRating>Teen</AgeRating>
  <Tags>cozy, slice-of-life</Tags>
  <Web>https://example.com/1</Web>
  <Manga>YesAndRightToLeft</Manga>
  <PublishingStatusTachiyomi>Ongoing</PublishingStatusTachiyomi>
  <Number>12.5</Number>
  <Year>2025</Year>
  <Month>6</Month>
  <Day>15</Day>
  <Summary><![CDATA[Fun <story> & friends]]></Summary>
  <Pages>
    <Page Image="0" Type="FrontCover" />
  </Pages>
</ComicInfo>
"#;
        let mut info = parse_comic_info(xml);
        assert_eq!(info.title.as_deref(), Some("Dungeon & Tea ★"));
        assert_eq!(info.chapter_title.as_deref(), Some("Episode One"));
        assert_eq!(info.author.as_deref(), Some("Alice"));
        assert_eq!(info.artist.as_deref(), Some("Bob"));
        assert_eq!(info.genre.as_deref(), Some("Action, Comedy"));
        assert_eq!(info.manga, Some(MangaReading::YesAndRightToLeft));
        assert_eq!(info.status, Some(1));
        assert_eq!(info.number, Some(12.5));
        assert_eq!(info.summary.as_deref(), Some("Fun <story> & friends"));
        assert!(info.date_upload_ms().is_some());

        info.author = Some("Alice Revised".into());
        info.status = Some(2);
        let merged = merge_comic_info_xml(Some(xml), &info);
        for kept in [
            "<!-- keep this comment -->",
            "xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\"",
            "<Title>Episode One</Title>",
            "<Volume>3</Volume>",
            "<PageCount>42</PageCount>",
            "<LanguageISO>ja</LanguageISO>",
            "<AgeRating>Teen</AgeRating>",
            "<Tags>cozy, slice-of-life</Tags>",
            "<Web>https://example.com/1</Web>",
            "<Manga>YesAndRightToLeft</Manga>",
            "<Page Image=\"0\" Type=\"FrontCover\" />",
            "<Writer>Alice Revised</Writer>",
            "<PublishingStatusTachiyomi>Completed</PublishingStatusTachiyomi>",
        ] {
            assert!(merged.contains(kept), "missing `{kept}` in:\n{merged}");
        }
        let reread = parse_comic_info(&merged);
        assert_eq!(reread, info);

        // Legacy `<Manga>Ongoing</Manga>` still maps to status=1 when reading older files.
        let legacy = "<ComicInfo><Series>Old</Series><Manga>Ongoing</Manga></ComicInfo>";
        let legacy_parsed = parse_comic_info(legacy);
        assert_eq!(legacy_parsed.status, Some(1));
        assert_eq!(legacy_parsed.manga, None);
        let migrated = merge_comic_info_xml(Some(legacy), &legacy_parsed);
        assert!(!migrated.contains("<Manga>Ongoing</Manga>"));
        assert!(migrated.contains("<PublishingStatusTachiyomi>Ongoing</PublishingStatusTachiyomi>"));

        // Chapter-only `<Title>` must not fabricate a `<Series>` element on round-trip.
        let ch_only = "<ComicInfo><Title>Only Chapter Title</Title><Number>3</Number></ComicInfo>";
        let ch_parsed = parse_comic_info(ch_only);
        assert_eq!(ch_parsed.title, None);
        assert_eq!(ch_parsed.display_title(), Some("Only Chapter Title"));
        let ch_merged = merge_comic_info_xml(Some(ch_only), &ch_parsed);
        assert!(!ch_merged.contains("<Series>"));
        assert!(ch_merged.contains("<Title>Only Chapter Title</Title>"));

        // Inline comment inside a leaf element must not be escaped into literal text.
        let inline_cm = "<ComicInfo><Summary>a <!-- keep --> b</Summary></ComicInfo>";
        let cm_parsed = parse_comic_info(inline_cm);
        assert_eq!(cm_parsed.summary, None);
        let cm_merged = merge_comic_info_xml(Some(inline_cm), &cm_parsed);
        assert!(cm_merged.contains("<!-- keep -->"));
    }

    #[test]
    fn scans_local_cbz_and_folder_series_with_backslash_hidden_and_archive_update() {
        let root = std::env::temp_dir().join(format!("nano-local-source-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let sdir = root.join("Sample Manga");
        std::fs::create_dir_all(sdir.join("Ch 1")).unwrap();
        std::fs::write(sdir.join("Ch 1/002.png"), b"p2").unwrap();
        std::fs::write(sdir.join("Ch 1/010.png"), b"p10").unwrap();
        std::fs::write(sdir.join("Ch 1/001.png"), b"p1").unwrap();
        std::fs::write(sdir.join("Ch 1/.hidden.png"), b"nope").unwrap();

        // Hidden-only folder must not appear as a chapter.
        std::fs::create_dir_all(sdir.join("EmptyHidden")).unwrap();
        std::fs::write(sdir.join("EmptyHidden/Thumbs.db"), b"thumb").unwrap();
        std::fs::write(sdir.join("EmptyHidden/.dot.jpg"), b"dot").unwrap();

        let cbz_path = sdir.join("Ch 2 [Group].cbz");
        let file = std::fs::File::create(&cbz_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        zip.start_file("sub\\001.jpg", opts).unwrap();
        zip.write_all(b"zip-p1").unwrap();
        zip.start_file("__MACOSX\\002.jpg", opts).unwrap();
        zip.write_all(b"mac-junk").unwrap();
        zip.start_file("sub\\.hidden.png", opts).unwrap();
        zip.write_all(b"hidden").unwrap();
        zip.start_file("ComicInfo.xml", opts).unwrap();
        zip.write_all(b"<ComicInfo><Series>Sample Custom</Series><Writer>Me</Writer><Volume>1</Volume></ComicInfo>").unwrap();
        zip.finish().unwrap();

        let series = list_series(&root);
        assert_eq!(series.len(), 1);
        assert_eq!(series[0]["title"], "Sample Custom");
        assert_eq!(series[0]["author"], "Me");

        let chs = chapters(&sdir);
        assert_eq!(chs.len(), 2);
        assert_eq!(chs[0]["name"], "Ch 2 [Group]");
        assert_eq!(chs[0]["chapterNumber"], 2.0);
        assert_eq!(chs[0]["scanlator"], "Group");
        assert_eq!(chs[1]["name"], "Ch 1");
        assert_eq!(chs[1]["chapterNumber"], 1.0);

        let pages_zip = page_files(&cbz_path);
        assert_eq!(pages_zip, vec!["sub\\001.jpg"]);
        assert_eq!(read_page_bytes(&cbz_path, "sub\\001.jpg").unwrap(), b"zip-p1");

        // Atomic CBZ ComicInfo update preserves Volume and image entries.
        let mut updated = read_archive_comic_info(&cbz_path).unwrap();
        updated.author = Some("Updated".into());
        updated.manga = Some(MangaReading::YesAndRightToLeft);
        write_archive_comic_info(&cbz_path, &updated).unwrap();
        let after_xml = with_cached_zip(&cbz_path, |z| {
            let mut s = String::new();
            z.by_name("ComicInfo.xml").unwrap().read_to_string(&mut s).unwrap();
            Ok(s)
        })
        .unwrap();
        assert!(after_xml.contains("<Volume>1</Volume>"));
        assert!(after_xml.contains("<Writer>Updated</Writer>"));
        assert!(after_xml.contains("<Manga>YesAndRightToLeft</Manga>"));
        assert_eq!(read_page_bytes(&cbz_path, "sub\\001.jpg").unwrap(), b"zip-p1");

        // Fast cover read picks earliest chapter without parsing all CBZ XMLs.
        assert_eq!(read_cover_bytes(&sdir).unwrap(), b"p1");

        let pages_dir = page_files(&sdir.join("Ch 1"));
        assert_eq!(pages_dir, vec!["001.png", "002.png", "010.png"]);
        release_cached_archives(None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn save_custom_cover_skips_same_file_and_preserves_old_on_error() {
        let root = std::env::temp_dir().join(format!("nano-cover-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let old = root.join("cover.jpg");
        std::fs::write(&old, b"OLD_COVER").unwrap();

        assert!(save_custom_cover(&root, &root.join("missing.png")).is_err());
        assert_eq!(std::fs::read(&old).unwrap(), b"OLD_COVER");

        let same = save_custom_cover(&root, &old).unwrap();
        assert_eq!(same, old);
        assert_eq!(std::fs::read(&old).unwrap(), b"OLD_COVER");

        let new_src = root.join("pick.png");
        std::fs::write(&new_src, b"NEW_COVER").unwrap();
        let saved = save_custom_cover(&root, &new_src).unwrap();
        assert_eq!(saved, root.join("cover.png"));
        assert_eq!(std::fs::read(&saved).unwrap(), b"NEW_COVER");
        assert!(!old.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn read_page_bytes_blocks_path_traversal_and_caps_size() {
        let root = std::env::temp_dir().join(format!("nano-local-trav-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let ch = root.join("ch1");
        std::fs::create_dir_all(&ch).unwrap();
        std::fs::write(root.join("secret.txt"), b"nope").unwrap();
        std::fs::write(ch.join("001.png"), b"ok").unwrap();
        assert_eq!(read_page_bytes(&ch, "001.png").unwrap(), b"ok");
        for bad in ["../secret.txt", r"..\secret.txt", "/etc/passwd", r"C:\Windows\win.ini", "sub/001.png", ""] {
            assert!(read_page_bytes(&ch, bad).is_err(), "expected reject for {bad}");
        }
        assert!(is_safe_archive_entry(r"sub\001.jpg"));
        assert!(!is_safe_archive_entry(r"sub\..\001.jpg"));
        assert!(!is_safe_archive_entry(r"C:\001.jpg"));
        assert!(!is_safe_archive_entry(r"/001.jpg"));
        assert!(!is_safe_archive_entry(r"\001.jpg"));
        assert!(read_file_capped(&ch.join("001.png"), 1, "001.png").is_err());
        assert_eq!(read_file_capped(&ch.join("001.png"), 2, "001.png").unwrap(), b"ok");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn xml_guards_statuses_duplicates_nested_scanlators_and_empty_dirs() {
        // Licensed (3) and Publishing Finished (4) round-trip cleanly instead of being deleted.
        let xml = merge_comic_info_xml(
            Some("<?xml version=\"1.0\" encoding=\"iso-8859-1\"?><ComicInfo><Series>Old</Series><Writer>A</Writer><Writer>B</Writer><Summary>x <!-- keep --> y</Summary><tachiyomi:PublishingStatusTachiyomi>Ongoing</tachiyomi:PublishingStatusTachiyomi></ComicInfo>"),
            &ComicInfo {
                title: Some("New".into()),
                author: Some("Solo".into()),
                summary: Some("Overwrite attempt".into()),
                status: Some(4),
                ..Default::default()
            },
        );
        assert!(xml.contains("encoding=\"utf-8\""), "{xml}");
        assert!(xml.contains("<!-- keep -->"), "inline comment must stay intact: {xml}");
        assert_eq!(xml.matches("<Writer>").count(), 1, "duplicate Writer must be collapsed: {xml}");
        assert!(xml.contains("<tachiyomi:PublishingStatusTachiyomi>Publishing Finished</tachiyomi:PublishingStatusTachiyomi>"), "{xml}");
        assert_eq!(parse_comic_info(&xml).status, Some(4));

        // Unknown status code must not erase existing tag.
        let preserved = merge_comic_info_xml(Some(&xml), &ComicInfo { status: Some(99), ..Default::default() });
        assert_eq!(parse_comic_info(&preserved).status, Some(4));

        // Unprefixed PublishingStatusTachiyomi takes precedence over prefixed copies on both read and write.
        let dual_status = "<ComicInfo><ty:PublishingStatusTachiyomi>Hiatus</ty:PublishingStatusTachiyomi><PublishingStatusTachiyomi>Ongoing</PublishingStatusTachiyomi></ComicInfo>";
        let updated_dual = merge_comic_info_xml(Some(dual_status), &ComicInfo { status: Some(2), ..Default::default() });
        assert_eq!(parse_comic_info(&updated_dual).status, Some(2));

        // `<?xml-stylesheet ...?>` before `<?xml ...?>` must not confuse encoding normalization.
        let mut styled = parse_xml_doc("<?xml-stylesheet type=\"text/xsl\" encoding=\"latin1\"?><?xml version=\"1.0\" encoding=\"iso-8859-1\"?><ComicInfo><Series>X</Series></ComicInfo>").unwrap();
        styled.normalize_utf8_prolog();
        assert!(styled.prolog.contains("<?xml-stylesheet type=\"text/xsl\" encoding=\"latin1\"?>"), "{}", styled.prolog);
        assert!(styled.prolog.contains("<?xml version=\"1.0\" encoding=\"utf-8\"?>"), "{}", styled.prolog);

        // Very long archive names still produce short temp filenames within NTFS 255-char component limits.
        let long_tmp = next_temp_path(Path::new(&format!("C:/tmp/{}.cbz", "a".repeat(240))), "cbz");
        assert!(long_tmp.file_name().unwrap().to_string_lossy().len() < 64);

        // Truncated or orphan tags fail parsing safely so write guards abort instead of silently dropping tails.
        assert!(parse_xml_doc("<ComicInfo><Title>A</Title><Broken").is_none());
        assert!(parse_xml_doc("<ComicInfo></Stray><Title>A</Title></ComicInfo>").is_none());

        // Single-line trailing content (even without newline) is preserved verbatim by render().
        let mut doc = parse_xml_doc("<ComicInfo><Title>A</Title>   </ComicInfo>").unwrap();
        doc.set_tag("Title", Some("B"));
        assert!(doc.render().contains("</Title>   \n</ComicInfo>"), "got: {}", doc.render());

        // Nested brackets in scanlator tags keep outer balanced tag.
        assert_eq!(extract_local_scanlator("Ch 1 [Group [v2]].cbz").as_deref(), Some("Group [v2]"));
        assert_eq!(extract_local_scanlator("Ch 1 [RAW] [[EN] Team].cbz").as_deref(), Some("[EN] Team"));

        // Relative paths resolve against cwd instead of becoming root-absolute file:///rel.
        let rel_url = path_to_file_url(Path::new("sub/cover.jpg"));
        assert!(rel_url.starts_with("file:///") && !rel_url.eq("file:///sub/cover.jpg"), "{rel_url}");

        // list_series skips empty directories with no chapters or cover image.
        let root = std::env::temp_dir().join(format!("kuroyomi-local-empty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Empty Series")).unwrap();
        let ch = root.join("Real Series").join("Ch 1");
        std::fs::create_dir_all(&ch).unwrap();
        std::fs::write(ch.join("001.png"), b"img").unwrap();
        let list = list_series(&root);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["title"], "Real Series");
        let _ = std::fs::remove_dir_all(&root);
    }
}
