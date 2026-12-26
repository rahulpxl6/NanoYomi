//! Local Source scanner for .cbz/.zip archives and image folders without the JVM host.

use serde_json::{Value, json};
use std::io::Read;
use std::path::{Path, PathBuf};

pub const SOURCE_ID: &str = "local";
pub const SOURCE_NAME: &str = "Local source";

fn is_image(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "jpg" | "jpeg" | "png" | "webp" | "gif" | "avif" | "jxl" | "bmp"))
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
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(is_hidden_entry)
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

/// Extracts a single simple XML element body without adding an XML crate.
fn xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    let raw = xml[start..end].trim();
    if raw.is_empty() {
        return None;
    }
    Some(
        raw.replace("&amp;", "&")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'"),
    )
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn ymd_to_epoch_ms(year: i64, month: i64, day: i64) -> Option<i64> {
    if !(1900..=2200).contains(&year) {
        return None;
    }
    let m = month.clamp(1, 12);
    let d = day.clamp(1, 31);
    let y = year - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy as u64;
    let days = era * 146_097 + doe as i64 - 719_468;
    Some(days * 86_400_000)
}

#[derive(Default, Debug, PartialEq, Clone)]
pub struct ComicInfo {
    pub title: Option<String>,
    pub author: Option<String>,
    pub artist: Option<String>,
    pub summary: Option<String>,
    pub genre: Option<String>,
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
}

pub fn parse_comic_info(xml: &str) -> ComicInfo {
    let status = xml_tag(xml, "Manga").and_then(|s| match s.to_ascii_lowercase().as_str() {
        "ongoing" => Some(1),
        "completed" | "finished" => Some(2),
        "hiatus" | "on hiatus" => Some(6),
        "cancelled" | "canceled" => Some(5),
        _ => None,
    });
    ComicInfo {
        title: xml_tag(xml, "Series").or_else(|| xml_tag(xml, "Title")),
        author: xml_tag(xml, "Writer"),
        artist: xml_tag(xml, "Penciller"),
        summary: xml_tag(xml, "Summary"),
        genre: xml_tag(xml, "Genre"),
        status,
        number: xml_tag(xml, "Number").and_then(|s| crate::chapter_num::parse_decimal(&s)),
        scanlator: xml_tag(xml, "ScanInformation").or_else(|| xml_tag(xml, "Translator")),
        year: xml_tag(xml, "Year").and_then(|s| s.parse::<i64>().ok()),
        month: xml_tag(xml, "Month").and_then(|s| s.parse::<i64>().ok()),
        day: xml_tag(xml, "Day").and_then(|s| s.parse::<i64>().ok()),
    }
}

/// Writes a series- or chapter-level `ComicInfo.xml`, preserving dates (`Year`/`Month`/`Day`).
pub fn write_comic_info_xml(dir: &Path, info: &ComicInfo) -> Result<PathBuf, String> {
    if !dir.is_dir() {
        return Err("Folder does not exist".into());
    }
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<ComicInfo>\n");
    let mut push = |tag: &str, val: Option<&str>| {
        if let Some(v) = val.map(str::trim).filter(|s| !s.is_empty()) {
            xml.push_str(&format!("  <{tag}>{}</{tag}>\n", xml_escape(v)));
        }
    };
    push("Series", info.title.as_deref());
    push("Writer", info.author.as_deref());
    push("Penciller", info.artist.as_deref());
    push("Summary", info.summary.as_deref());
    push("Genre", info.genre.as_deref());
    let status_text = match info.status {
        Some(1) => Some("Ongoing"),
        Some(2) => Some("Completed"),
        Some(5) => Some("Cancelled"),
        Some(6) => Some("Hiatus"),
        _ => None,
    };
    push("Manga", status_text);
    let num_str = info.number.map(|n| n.to_string());
    push("Number", num_str.as_deref());
    push("ScanInformation", info.scanlator.as_deref());
    let year_str = info.year.map(|v| v.to_string());
    let month_str = info.month.map(|v| v.to_string());
    let day_str = info.day.map(|v| v.to_string());
    push("Year", year_str.as_deref());
    push("Month", month_str.as_deref());
    push("Day", day_str.as_deref());
    xml.push_str("</ComicInfo>\n");
    let path = dir.join("ComicInfo.xml");
    crate::fs_util::atomic_write(&path, xml).map_err(|e| e.to_string())?;
    Ok(path)
}

/// Copies a chosen image into a local series folder as `cover.<ext>` atomically before removing prior cover.* files.
pub fn save_custom_cover(series_dir: &Path, source_image: &Path) -> Result<PathBuf, String> {
    if !series_dir.is_dir() {
        return Err("Local series folder does not exist".into());
    }
    if !source_image.is_file() || !is_image(source_image) {
        return Err("Selected file is not a supported image".into());
    }
    let ext = source_image
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "jpg".into());
    let dest = series_dir.join(format!("cover.{ext}"));
    // Skip when the chosen image is already the destination cover file.
    if let (Ok(sc), Ok(dc)) = (std::fs::canonicalize(source_image), std::fs::canonicalize(&dest))
        && sc == dc
    {
        return Ok(dest);
    }
    let tmp = series_dir.join(format!(".cover.{ext}.tmp"));
    let _ = std::fs::remove_file(&tmp);
    if let Err(e) = std::fs::copy(source_image, &tmp).and_then(|_| crate::fs_util::rename_retry(&tmp, &dest)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    let dest_canon = std::fs::canonicalize(&dest).ok();
    if let Ok(entries) = std::fs::read_dir(series_dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_file() && is_cover_name(&p) {
                let is_same = match (&dest_canon, std::fs::canonicalize(&p).ok()) {
                    (Some(dc), Some(pc)) => dc == &pc,
                    _ => p == dest,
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
    let f = std::fs::File::open(archive_path).ok()?;
    let mut zip = zip::ZipArchive::new(f).ok()?;
    let idx = (0..zip.len()).find(|&i| {
        zip.by_index(i).ok().is_some_and(|e| {
            e.name().ok().is_some_and(|n| n.rsplit('/').next().is_some_and(|f| f.eq_ignore_ascii_case("ComicInfo.xml")))
        })
    })?;
    let entry = zip.by_index(idx).ok()?;
    let mut xml = String::new();
    entry.take(256 * 1024).read_to_string(&mut xml).ok()?;
    Some(parse_comic_info(&xml))
}

fn find_cover_in_dir(dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file() && !is_hidden_path(&p) && is_cover_name(&p) {
            return Some(p);
        }
    }
    None
}

const MAX_COVER_BYTES: u64 = 32 * 1024 * 1024;
const MAX_PAGE_BYTES: u64 = 64 * 1024 * 1024;

fn read_file_capped(path: &Path, limit: u64, label: &str) -> Result<Vec<u8>, String> {
    let f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut buf = Vec::new();
    f.take(limit + 1).read_to_end(&mut buf).map_err(|e| format!("read {label}: {e}"))?;
    if buf.len() as u64 > limit {
        return Err(format!("{label} exceeds {} MB limit", limit / (1024 * 1024)));
    }
    Ok(buf)
}

fn is_safe_archive_entry(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('\0')
        && Path::new(name).components().all(|c| matches!(c, std::path::Component::Normal(_) | std::path::Component::CurDir))
}

fn is_safe_folder_entry(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', ':', '\0'])
        && Path::new(name).file_name().and_then(|n| n.to_str()) == Some(name)
}

pub fn read_cover_bytes(series_dir: &Path) -> Option<Vec<u8>> {
    if let Some(cover) = find_cover_in_dir(series_dir) {
        return read_file_capped(&cover, MAX_COVER_BYTES, "cover").ok();
    }
    let chs = chapters(series_dir);
    let first = chs.last()?;
    let url = first["url"].as_str()?;
    let pages = page_files(Path::new(url));
    let first_page = pages.first()?;
    read_page_bytes(Path::new(url), first_page).ok()
}

/// Scans `root` where each immediate subdirectory is a series containing .cbz/.zip files or image subfolders.
pub fn list_series(root: &Path) -> Vec<Value> {
    let Ok(entries) = std::fs::read_dir(root) else { return vec![] };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir() && !is_hidden_path(p))
        .collect();
    dirs.sort_by(|a, b| {
        natural_cmp(
            &a.file_name().unwrap_or_default().to_string_lossy(),
            &b.file_name().unwrap_or_default().to_string_lossy(),
        )
    });
    dirs.into_iter()
        .filter_map(|dir| {
            let folder_name = dir.file_name()?.to_string_lossy().to_string();
            let info = std::fs::read_to_string(dir.join("ComicInfo.xml"))
                .ok()
                .map(|xml| parse_comic_info(&xml))
                .or_else(|| {
                    std::fs::read_dir(&dir)
                        .ok()?
                        .flatten()
                        .map(|e| e.path())
                        .find(|p| p.is_file() && is_archive(p))
                        .and_then(|p| read_archive_comic_info(&p))
                })
                .unwrap_or_default();
            let title = info.title.filter(|s| !s.is_empty()).unwrap_or(folder_name);
            let cover = find_cover_in_dir(&dir).map(|p| format!("file://{}", p.to_string_lossy().replace('\\', "/"))).unwrap_or_default();
            Some(json!({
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
            }))
        })
        .collect()
}

/// Lists chapters newest-first (matching extension convention) inside a local series directory.
pub fn chapters(series_dir: &Path) -> Vec<Value> {
    let Ok(entries) = std::fs::read_dir(series_dir) else { return vec![] };
    let mut items: Vec<(String, PathBuf, bool)> = entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if is_hidden_path(&p) {
                return None;
            }
            if p.is_file() && is_archive(&p) {
                let name = p.file_stem()?.to_string_lossy().to_string();
                Some((name, p, true))
            } else if p.is_dir() && has_images(&p) {
                let name = p.file_name()?.to_string_lossy().to_string();
                Some((name, p, false))
            } else {
                None
            }
        })
        .collect();
    // Sort newest-first so index 0 is the latest chapter like extensions.
    items.sort_by(|a, b| natural_cmp(&b.0, &a.0));
    let len = items.len();
    items
        .into_iter()
        .enumerate()
        .map(|(idx, (name, path, is_zip))| {
            let modified = std::fs::metadata(&path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0i64, |d| d.as_millis() as i64);
            let info = if is_zip {
                read_archive_comic_info(&path)
            } else {
                std::fs::read_to_string(path.join("ComicInfo.xml")).ok().map(|s| parse_comic_info(&s))
            };
            let date_upload = info
                .as_ref()
                .and_then(ComicInfo::date_upload_ms)
                .unwrap_or(modified);
            let number = info
                .as_ref()
                .and_then(|i| i.number)
                .or_else(|| crate::chapter_num::name_number(&name))
                .unwrap_or_else(|| (len - idx) as f64);
            let scanlator = info
                .as_ref()
                .and_then(|i| i.scanlator.clone())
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
    std::fs::read_dir(dir)
        .ok()
        .is_some_and(|it| it.flatten().any(|e| e.path().is_file() && is_image(&e.path())))
}

/// Returns ordered page identifiers (entry names for archives, filenames for folders).
pub fn page_files(chapter_path: &Path) -> Vec<String> {
    if chapter_path.is_file() && is_archive(chapter_path) {
        let Ok(f) = std::fs::File::open(chapter_path) else { return vec![] };
        let Ok(mut zip) = zip::ZipArchive::new(f) else { return vec![] };
        let mut names = Vec::new();
        for i in 0..zip.len() {
            if let Ok(entry) = zip.by_index(i)
                && !entry.is_dir()
                && let Ok(name) = entry.name()
                && !name.split('/').any(is_hidden_entry)
                && is_image(Path::new(name.as_ref()))
            {
                names.push(name.into_owned());
            }
        }
        names.sort_by(|a, b| crate::chapter_num::natural_cmp_filename(a, b));
        names
    } else if chapter_path.is_dir() {
        let Ok(entries) = std::fs::read_dir(chapter_path) else { return vec![] };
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
        names.sort_by(|a, b| crate::chapter_num::natural_cmp_filename(a, b));
        names
    } else {
        vec![]
    }
}

pub fn read_page_bytes(chapter_path: &Path, page_ref: &str) -> Result<Vec<u8>, String> {
    if chapter_path.is_file() && is_archive(chapter_path) {
        if !is_safe_archive_entry(page_ref) {
            return Err(format!("Refusing unsafe archive entry: {page_ref}"));
        }
        let f = std::fs::File::open(chapter_path).map_err(|e| format!("{}: {e}", chapter_path.display()))?;
        let mut zip = zip::ZipArchive::new(f).map_err(|e| format!("archive error: {e}"))?;
        let pw = crate::downloads::cbz_password();
        let read_entry = |entry: zip::read::ZipFile<'_, std::fs::File>| -> Result<Vec<u8>, String> {
            // Never pre-allocate from untrusted zip header entry.size().
            let mut buf = Vec::new();
            entry.take(MAX_PAGE_BYTES + 1).read_to_end(&mut buf).map_err(|e| format!("read {page_ref}: {e}"))?;
            if buf.len() as u64 > MAX_PAGE_BYTES {
                return Err(format!("entry {page_ref} exceeds 64 MB limit"));
            }
            Ok(buf)
        };
        let first_err = match zip.by_name(page_ref) {
            Ok(entry) => return read_entry(entry),
            Err(e) => e.to_string(),
        };
        if !pw.is_empty() {
            let entry = zip.by_name_decrypt(page_ref, pw.as_bytes()).map_err(|err| format!("entry {page_ref}: {first_err} / {err}"))?;
            return read_entry(entry);
        }
        Err(format!("entry {page_ref}: {first_err}"))
    } else {
        if !is_safe_folder_entry(page_ref) {
            return Err(format!("Refusing unsafe page path: {page_ref}"));
        }
        let dir_canon = std::fs::canonicalize(chapter_path).map_err(|e| format!("{}: {e}", chapter_path.display()))?;
        let full = chapter_path.join(page_ref);
        let full_canon = std::fs::canonicalize(&full).map_err(|e| format!("{}: {e}", full.display()))?;
        if full_canon.parent() != Some(dir_canon.as_path()) || !full_canon.is_file() {
            return Err(format!("Refusing page outside chapter folder: {page_ref}"));
        }
        read_file_capped(&full_canon, MAX_PAGE_BYTES, page_ref)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn natural_order_sorts_chapter_numbers_numerically() {
        let mut v = vec!["Ch 10", "Ch 2", "Ch 1", "ch 20", "Ch 02"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, vec!["Ch 1", "Ch 2", "Ch 02", "Ch 10", "ch 20"]);
    }

    #[test]
    fn parses_comic_info_xml_fields() {
        let xml = r#"<ComicInfo><Series>Dungeon &amp; Tea</Series><Writer>Alice</Writer><Penciller>Bob</Penciller><Genre>Action, Comedy</Genre><Manga>Ongoing</Manga><Number>12.5</Number><Year>2025</Year><Month>6</Month><Day>15</Day><Summary>Fun story</Summary></ComicInfo>"#;
        let info = parse_comic_info(xml);
        assert_eq!(info.title.as_deref(), Some("Dungeon & Tea"));
        assert_eq!(info.author.as_deref(), Some("Alice"));
        assert_eq!(info.artist.as_deref(), Some("Bob"));
        assert_eq!(info.genre.as_deref(), Some("Action, Comedy"));
        assert_eq!(info.status, Some(1));
        assert_eq!(info.number, Some(12.5));
        assert_eq!(info.year, Some(2025));
        assert_eq!(info.month, Some(6));
        assert_eq!(info.day, Some(15));
        assert!(info.date_upload_ms().is_some());
        assert_eq!(info.summary.as_deref(), Some("Fun story"));

        let root = std::env::temp_dir().join(format!("nano-comicinfo-rw-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let path = write_comic_info_xml(&root, &info).unwrap();
        let reread = parse_comic_info(&std::fs::read_to_string(path).unwrap());
        assert_eq!(reread, info);
        assert!(is_hidden_entry(".hidden"));
        assert!(is_hidden_entry("__MACOSX"));
        assert!(is_hidden_entry("Thumbs.db"));
        assert!(!is_hidden_entry("Chapter 1"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn scans_local_cbz_and_folder_series() {
        let root = std::env::temp_dir().join(format!("nano-local-source-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let sdir = root.join("Sample Manga");
        std::fs::create_dir_all(sdir.join("Ch 1")).unwrap();
        std::fs::write(sdir.join("Ch 1/002.png"), b"p2").unwrap();
        std::fs::write(sdir.join("Ch 1/010.png"), b"p10").unwrap();
        std::fs::write(sdir.join("Ch 1/001.png"), b"p1").unwrap();

        let cbz_path = sdir.join("Ch 2.cbz");
        let file = std::fs::File::create(&cbz_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        zip.start_file("001.jpg", opts).unwrap();
        zip.write_all(b"zip-p1").unwrap();
        zip.start_file("ComicInfo.xml", opts).unwrap();
        zip.write_all(b"<ComicInfo><Series>Sample Custom</Series><Writer>Me</Writer><Number>2</Number></ComicInfo>").unwrap();
        zip.finish().unwrap();

        let series = list_series(&root);
        assert_eq!(series.len(), 1);
        assert_eq!(series[0]["title"], "Sample Custom");
        assert_eq!(series[0]["author"], "Me");

        let chs = chapters(&sdir);
        assert_eq!(chs.len(), 2);
        assert_eq!(chs[0]["name"], "Ch 2");
        assert_eq!(chs[1]["name"], "Ch 1");

        let pages_zip = page_files(&cbz_path);
        assert_eq!(pages_zip, vec!["001.jpg"]);
        assert_eq!(read_page_bytes(&cbz_path, "001.jpg").unwrap(), b"zip-p1");

        let pages_dir = page_files(&sdir.join("Ch 1"));
        assert_eq!(pages_dir, vec!["001.png", "002.png", "010.png"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn save_custom_cover_skips_same_file_and_preserves_old_on_error() {
        let root = std::env::temp_dir().join(format!("nano-cover-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let old = root.join("cover.jpg");
        std::fs::write(&old, b"OLD_COVER").unwrap();

        // Missing source must not delete existing cover.jpg.
        assert!(save_custom_cover(&root, &root.join("missing.png")).is_err());
        assert_eq!(std::fs::read(&old).unwrap(), b"OLD_COVER");

        // Same source == dest must succeed and keep bytes intact.
        let same = save_custom_cover(&root, &old).unwrap();
        assert_eq!(same, old);
        assert_eq!(std::fs::read(&old).unwrap(), b"OLD_COVER");

        // New extension replaces old cover only after staging succeeds.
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
        assert!(read_file_capped(&ch.join("001.png"), 1, "001.png").is_err());
        assert_eq!(read_file_capped(&ch.join("001.png"), 2, "001.png").unwrap(), b"ok");
        let _ = std::fs::remove_dir_all(&root);
    }
}
