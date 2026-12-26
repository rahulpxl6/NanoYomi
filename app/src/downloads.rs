//! Chapters saved for reading offline, laid out like Mihon's so the folders mean the same in both apps:
//! `<downloads>/<Source (LANG)>/<Series title>/<scanlator>_<chapter>/001.jpg`.
//! Chapters download into `<name>_tmp` and get renamed when done, so a half-finished one never looks complete.

use crate::Source;
use gpui::{App, AppContext, AsyncApp, Context, Entity, Global};
use serde_json::{Value, json};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{OnceLock, RwLock};

static DEFAULT: OnceLock<PathBuf> = OnceLock::new();
static DIR: RwLock<Option<PathBuf>> = RwLock::new(None);
static CBZ: AtomicBool = AtomicBool::new(false);
static CONCURRENCY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(2);
static PAGE_CONCURRENCY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(2);
static SKIP_QUEUE_RETRY: AtomicBool = AtomicBool::new(false);
static DATA_SAVER: AtomicBool = AtomicBool::new(false);
static DATA_SAVER_QUALITY: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(65);
static CBZ_PASSWORD: std::sync::LazyLock<RwLock<String>> = std::sync::LazyLock::new(|| RwLock::new(String::new()));
static DISK_GEN: AtomicU64 = AtomicU64::new(0);
const TMP: &str = "_tmp";
const SIDECAR: &str = "nano.json";

/// How a finished chapter is stored: a folder of page images, or one CBZ archive.
#[derive(Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub enum Format {
    #[default]
    Pages,
    Cbz,
}
/// Mihon's limit, less room for its optional hash suffix and ".cbz".
const MAX_NAME_BYTES: usize = 240 - 11;
/// Conservative Windows MAX_PATH budget minus room for `/00001.webp` or `.cbz.part` and `_tmp`.
const MAX_PATH_BUDGET: usize = 248 - 16;

pub fn set_dir(dir: PathBuf) {
    let _ = DEFAULT.set(dir.clone());
    *DIR.write().unwrap_or_else(|e| e.into_inner()) = Some(dir);
}

pub fn default_dir() -> Option<PathBuf> {
    DEFAULT.get().cloned()
}

/// Applies the saved settings. An empty folder means the default one.
pub fn apply(folder: &str, format: Format) {
    let resolved = crate::portable::resolve(folder);
    *DIR.write().unwrap_or_else(|e| e.into_inner()) = if folder.trim().is_empty() || resolved.as_os_str().is_empty() {
        default_dir()
    } else {
        Some(resolved)
    };
    CBZ.store(format == Format::Cbz, Ordering::Relaxed);
    DISK_GEN.fetch_add(1, Ordering::Relaxed);
}

pub fn set_concurrency(n: u32) {
    let clamped = if n == 0 { 2 } else { n.clamp(1, 4) as usize };
    CONCURRENCY.store(clamped, Ordering::Relaxed);
}

pub fn set_page_concurrency(n: u32) {
    let clamped = if n == 0 { 2 } else { n.clamp(1, 3) as usize };
    PAGE_CONCURRENCY.store(clamped, Ordering::Relaxed);
}

pub fn set_skip_queue_retry(on: bool) {
    SKIP_QUEUE_RETRY.store(on, Ordering::Relaxed);
}

pub fn set_cbz_password(pw: &str) {
    *CBZ_PASSWORD.write().unwrap_or_else(|e| e.into_inner()) = pw.to_owned();
}

pub fn cbz_password() -> String {
    CBZ_PASSWORD.read().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn set_data_saver(on: bool, quality: u32) {
    DATA_SAVER.store(on, Ordering::Relaxed);
    let q = if quality == 0 { 65 } else { quality.clamp(40, 90) } as u8;
    DATA_SAVER_QUALITY.store(q, Ordering::Relaxed);
}

fn maybe_compress_page(bytes: Vec<u8>) -> Vec<u8> {
    if !DATA_SAVER.load(Ordering::Relaxed) || bytes.len() < 180 * 1024 {
        return bytes;
    }
    let quality = DATA_SAVER_QUALITY.load(Ordering::Relaxed).clamp(40, 90);
    let Ok(img) = image::load_from_memory(&bytes) else { return bytes };
    let mut out = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality);
    if enc.encode_image(&img.to_rgb8()).is_ok() && out.len() + 16 * 1024 < bytes.len() {
        out
    } else {
        bytes
    }
}

/// Goes up when the chapters on disk may have changed.
pub fn disk_gen() -> u64 {
    DISK_GEN.load(Ordering::Relaxed)
}

pub fn bump_disk_gen() {
    DISK_GEN.fetch_add(1, Ordering::Relaxed);
}

/// Forces UI download caches to re-read disk and returns how many chapters were found.
pub fn reindex() -> usize {
    DISK_GEN.fetch_add(1, Ordering::Relaxed);
    scan().iter().map(|f| f.names.len()).sum()
}

pub fn dir() -> Option<PathBuf> {
    DIR.read().unwrap_or_else(|e| e.into_inner()).clone()
}

fn is_windows_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL"
            | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9"
            | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
    )
}

/// Mihon's `DiskUtil.buildValidFilename`: no FAT-invalid characters, no leading/trailing dots and spaces,
/// UTF-8 safe byte truncation, re-trimmed after truncation, and safe around Windows reserved names.
pub fn valid_name(name: &str, max_bytes: usize) -> String {
    let name = name.trim_matches(|c| c == '.' || c == ' ');
    if name.is_empty() || max_bytes == 0 {
        return "(invalid)".into();
    }
    let mut out = String::with_capacity(name.len().min(max_bytes));
    for c in name.chars() {
        let bad = c <= '\u{1f}' || c == '\u{7f}' || matches!(c, '"' | '*' | '/' | ':' | '<' | '>' | '?' | '\\' | '|');
        let c = if bad { '_' } else { c };
        if out.len() + c.len_utf8() > max_bytes {
            break;
        }
        out.push(c);
    }
    let trimmed = out.trim_end_matches(['.', ' ']);
    if trimmed.is_empty() {
        return "(invalid)".into();
    }
    let mut final_name = trimmed.to_string();
    if is_windows_reserved(&final_name) {
        if final_name.len() + 1 > max_bytes {
            final_name.pop();
        }
        final_name.push('_');
    }
    final_name
}

/// Computes a safe max byte length for the chapter folder/archive inside `series_dir` so full Windows paths stay usable.
pub fn chapter_byte_budget(series_dir: &Path) -> usize {
    let used = series_dir.to_string_lossy().len() + 1;
    let remaining = MAX_PATH_BUDGET.saturating_sub(used);
    MAX_NAME_BYTES.min(remaining.max(24))
}

/// "Name (LANG)", like Mihon's `HttpSource.toString`. A removed extension's language is unknown, so its folder is found by name.
fn source_dir(source: &Source) -> Option<PathBuf> {
    let root = dir()?;
    if !source.lang.is_empty() {
        return Some(root.join(valid_name(&format!("{} ({})", source.name, source.lang.to_uppercase()), 240)));
    }
    let prefix = format!("{} (", valid_name(&source.name, 240));
    std::fs::read_dir(&root).ok()?.flatten().map(|e| e.path()).find(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(&prefix)))
}

pub fn series_dir(source: &Source, title: &str) -> Option<PathBuf> {
    let src_dir = source_dir(source)?;
    let root_used = src_dir.to_string_lossy().len() + 1;
    let budget = 240usize.min(MAX_PATH_BUDGET.saturating_sub(root_used).saturating_sub(32).max(24));
    Some(src_dir.join(valid_name(title, budget)))
}

/// Mihon's chapter folder name: "scanlator_name", or just the name, truncated safely for Windows paths.
pub fn chapter_name_in(chapter: &Value, max_bytes: usize) -> String {
    let name = chapter["name"].as_str().filter(|n| !n.trim().is_empty()).unwrap_or("Chapter");
    match chapter["scanlator"].as_str().filter(|s| !s.trim().is_empty()) {
        Some(group) => valid_name(&format!("{group}_{name}"), max_bytes),
        None => valid_name(name, max_bytes),
    }
}

pub fn chapter_name(chapter: &Value) -> String {
    chapter_name_in(chapter, MAX_NAME_BYTES)
}

/// Finished chapters in a series folder, by name: a folder of pages or a `.cbz` archive.
fn chapter_names(dir: &Path) -> HashSet<String> {
    let Ok(entries) = std::fs::read_dir(dir) else { return HashSet::new() };
    entries
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let name = e.file_name().into_string().ok()?;
            if path.is_dir() {
                return (!name.ends_with(TMP)).then_some(name);
            }
            is_archive(&path).then(|| path.file_stem()?.to_str().map(str::to_string))?
        })
        .collect()
}

pub fn is_archive(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "cbz" | "zip"))
}

/// The finished chapters of a series, by name.
pub fn downloaded(source: &Source, title: &str) -> HashSet<String> {
    series_dir(source, title).map(|d| chapter_names(&d)).unwrap_or_default()
}

/// A downloaded chapter's page files in reading order, if it's downloaded.
pub fn local_pages(source: &Source, title: &str, chapter: &Value) -> Option<Vec<PathBuf>> {
    let series = series_dir(source, title)?;
    let name = chapter_name(chapter);
    let dir = series.join(&name);
    if !dir.is_dir() {
        let archive = ["cbz", "zip"].iter().map(|e| series.join(format!("{name}.{e}"))).find(|p| p.is_file())?;
        return extract(&archive);
    }
    images_in(&dir)
}

pub fn images_in(dir: &Path) -> Option<Vec<PathBuf>> {
    let mut pages: Vec<PathBuf> = std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).filter(|p| is_image(p)).collect();
    pages.sort_by(|a, b| natural(&a.to_string_lossy(), &b.to_string_lossy()));
    (!pages.is_empty()).then_some(pages)
}

/// Case-blind order that reads digit runs as numbers, so 2 comes before 10
pub fn natural(a: &str, b: &str) -> std::cmp::Ordering {
    let key = |s: &str| -> Vec<(u8, usize, Vec<u8>)> {
        let lower = s.to_lowercase();
        let runs = lower.as_bytes().chunk_by(|a, b| a.is_ascii_digit() && b.is_ascii_digit());
        runs.map(|run| {
            if !run[0].is_ascii_digit() {
                return (run[0], 0, vec![]);
            }
            let digits: Vec<u8> = run.iter().copied().skip_while(|&d| d == b'0').collect();
            (b'0', digits.len(), digits)
        })
        .collect()
    };
    key(a).cmp(&key(b)).then_with(|| a.cmp(b))
}

pub fn is_image(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "jpg" | "jpeg" | "png" | "webp" | "gif" | "avif" | "jxl" | "heif"))
}

fn extract_root() -> PathBuf {
    // A portable copy leaves no unpacked pages behind on the computer it visits
    crate::portable::data().map_or_else(std::env::temp_dir, |d| d.join("tmp")).join("nano-cbz")
}

const MAX_EXTRACT_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
const MAX_EXTRACT_TOTAL_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_EXTRACT_ENTRIES: usize = 5000;

fn copy_capped(reader: impl std::io::Read, writer: &mut impl std::io::Write, limit: u64) -> Option<u64> {
    let copied = std::io::copy(&mut reader.take(limit + 1), writer).ok()?;
    (copied <= limit).then_some(copied)
}

fn extract_with_limits(archive: &Path, out: &Path, max_entry: u64, max_total: u64, max_entries: usize) -> Option<Vec<PathBuf>> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(archive).ok()?).ok()?;
    if zip.len() > max_entries {
        return None;
    }
    let mut entries: Vec<(String, usize)> = (0..zip.len())
        .filter_map(|i| {
            let file = zip.by_index(i).ok()?;
            let name = file.name().ok()?;
            (!file.is_dir() && is_image(Path::new(name.as_ref()))).then(|| (name.into_owned(), i))
        })
        .collect();
    entries.sort_by(|a, b| natural(&a.0, &b.0));
    let part = out.with_extension("part");
    let _ = std::fs::remove_dir_all(&part);
    std::fs::create_dir_all(&part).ok()?;
    let pw = cbz_password();
    let mut total = 0u64;
    for (n, (name, i)) in entries.iter().enumerate() {
        let Some(ext) = Path::new(name).extension().and_then(|e| e.to_str()).filter(|e| e.bytes().all(|b| b.is_ascii_alphanumeric())) else {
            let _ = std::fs::remove_dir_all(&part);
            return None;
        };
        let remaining = max_total.saturating_sub(total);
        let limit = max_entry.min(remaining);
        let dest = part.join(format!("{n:05}.{ext}"));
        let mut file = match std::fs::File::create(&dest) {
            Ok(f) => f,
            Err(_) => {
                let _ = std::fs::remove_dir_all(&part);
                return None;
            }
        };
        let plain_ok = zip.by_index(*i).ok().and_then(|zf| copy_capped(zf, &mut file, limit));
        let copied = match plain_ok {
            Some(c) => c,
            None => {
                if pw.is_empty() {
                    let _ = std::fs::remove_dir_all(&part);
                    return None;
                }
                let _ = file.set_len(0);
                let _ = std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(0));
                match zip.by_index_decrypt(*i, pw.as_bytes()).ok().and_then(|zf| copy_capped(zf, &mut file, limit)) {
                    Some(c) => c,
                    None => {
                        let _ = std::fs::remove_dir_all(&part);
                        return None;
                    }
                }
            }
        };
        total = total.saturating_add(copied);
    }
    if crate::fs_util::rename_retry(&part, out).is_err() {
        let _ = std::fs::remove_dir_all(&part);
        return None;
    }
    images_in(out)
}

/// Unpacks an archive's pages to a scratch folder, since pages are read from files. Cleared at launch.
fn extract(archive: &Path) -> Option<Vec<PathBuf>> {
    use std::hash::{Hash, Hasher};
    let meta = archive.metadata().ok()?;
    let mut hash = std::hash::DefaultHasher::new();
    (archive, meta.len(), meta.modified().ok()).hash(&mut hash);
    let out = extract_root().join(format!("{:016x}", hash.finish()));
    if let Some(pages) = images_in(&out) {
        return Some(pages);
    }
    extract_with_limits(archive, &out, MAX_EXTRACT_ENTRY_BYTES, MAX_EXTRACT_TOTAL_BYTES, MAX_EXTRACT_ENTRIES)
}

/// Packs a chapter's pages into an archive (optionally AES-256 encrypted when `cbz_password` is configured).
fn pack(pages: &Path, archive: &Path) -> Result<(), String> {
    let files = images_in(pages).ok_or("no pages to pack")?;
    let mut zip = zip::ZipWriter::new(std::fs::File::create(archive).map_err(|e| e.to_string())?);
    let pw = cbz_password();
    let base_opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let options = if !pw.is_empty() {
        base_opts.with_aes_encryption(zip::AesMode::Aes256, &pw)
    } else {
        base_opts
    };
    for path in files {
        zip.start_file(path.file_name().and_then(|n| n.to_str()).unwrap_or("page"), options).map_err(|e| e.to_string())?;
        std::io::copy(&mut std::fs::File::open(&path).map_err(|e| e.to_string())?, &mut zip).map_err(|e| e.to_string())?;
    }
    zip.finish().map(drop).map_err(|e| e.to_string())
}

pub fn delete(source: &Source, title: &str, chapter: &Value) {
    if let Some(dir) = series_dir(source, title) {
        let budget = chapter_byte_budget(&dir);
        for name in [chapter_name_in(chapter, budget), chapter_name(chapter)] {
            let _ = std::fs::remove_dir_all(dir.join(&name));
            let _ = std::fs::remove_dir_all(dir.join(format!("{name}{TMP}")));
            let _ = std::fs::remove_file(dir.join(format!("{name}.cbz")));
            let _ = std::fs::remove_file(dir.join(format!("{name}.zip")));
        }
    }
    DISK_GEN.fetch_add(1, Ordering::Relaxed);
}

/// Removes an entire downloaded series folder when opting in to auto-delete on library removal.
pub fn delete_series_by_name(_source_id: &str, source_name: &str, title: &str) {
    let Some(root) = dir() else { return };
    let prefix = format!("{} (", valid_name(source_name, 240));
    let Ok(entries) = std::fs::read_dir(&root) else { return };
    let mut removed = false;
    for e in entries.flatten() {
        let p = e.path();
        if !p.is_dir() {
            continue;
        }
        let matches = p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(&prefix));
        if !matches {
            continue;
        }
        let root_used = p.to_string_lossy().len() + 1;
        let budget = 240usize.min(MAX_PATH_BUDGET.saturating_sub(root_used).saturating_sub(32).max(24));
        for name in [valid_name(title, budget), valid_name(title, 240)] {
            let sdir = p.join(name);
            if sdir.is_dir() && std::fs::remove_dir_all(&sdir).is_ok() {
                removed = true;
            }
        }
    }
    if removed {
        DISK_GEN.fetch_add(1, Ordering::Relaxed);
    }
}

/// A series with chapters on disk, as found by `scan`.
pub struct Found {
    /// The series folder
    pub dir: PathBuf,
    pub source_dir: String,
    pub title: String,
    pub names: HashSet<String>,
    /// The series details and chapters saved beside the files when they were downloaded.
    pub saved: Value,
}

/// Every series in the downloads folder that has a finished chapter, by title.
pub fn scan() -> Vec<Found> {
    let Some(root) = dir() else { return vec![] };
    let subdirs = |p: &Path| -> Vec<PathBuf> { std::fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect() };
    let name = |p: &Path| p.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
    let mut found: Vec<Found> = subdirs(&root)
        .into_iter()
        .flat_map(|source| subdirs(&source).into_iter().map(move |series| (source.clone(), series)))
        .filter_map(|(source, series)| {
            let names = chapter_names(&series);
            let saved: Value = std::fs::read(series.join(SIDECAR)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
            (!names.is_empty()).then(|| Found { dir: series.clone(), source_dir: name(&source), title: saved["manga"]["title"].as_str().map_or_else(|| name(&series), str::to_string), names, saved })
        })
        .collect();
    found.sort_by_key(|f| f.title.to_lowercase());
    found
}

static SIDECAR_LOCK: std::sync::LazyLock<std::sync::Mutex<()>> = std::sync::LazyLock::new(|| std::sync::Mutex::new(()));

fn remember_in_dir(dir: &Path, manga: &Value, chapter: &Value) {
    let _guard = SIDECAR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = dir.join(SIDECAR);
    let mut saved: Value = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| json!({}));
    saved["manga"] = manga.clone();
    let chapters = saved["chapters"].as_array().cloned().unwrap_or_default();
    let mut chapters: Vec<Value> = chapters.into_iter().filter(|c| c["url"] != chapter["url"]).collect();
    chapters.push(chapter.clone());
    saved["chapters"] = Value::Array(chapters);
    let _ = crate::fs_util::atomic_write(&path, saved.to_string());
}

/// Keeps the series' details and its downloaded chapters next to the files, so they can be browsed without the extension.
fn remember(job: &Job) {
    let Some(dir) = series_dir(&job.source, &job.title) else { return };
    remember_in_dir(&dir, &job.manga, &job.chapter);
}

/// Clears the unpacked archives left by the last run.
pub fn clear_scratch() {
    let _ = std::fs::remove_dir_all(extract_root());
}

#[derive(Clone)]
pub struct Job {
    pub source: Source,
    pub title: String,
    pub manga: Value,
    pub chapter: Value,
}

impl Job {
    pub fn url(&self) -> String {
        self.chapter["url"].as_str().unwrap_or_default().to_string()
    }
}

#[derive(Clone, PartialEq)]
pub enum State {
    Queued,
    /// Pages done out of the total.
    Running(usize, usize),
    Failed(String),
}

/// The download queue with configurable chapter and page concurrency, reorder, and source grouping.
pub struct Downloads {
    /// Held here so the position survives the reader covering this screen
    scroll: gpui::ScrollHandle,
    pub queue: VecDeque<Job>,
    pub states: HashMap<String, State>,
    pub completed_gen: u64,
    pub last_completed: Option<(String, String, String)>,
    running: bool,
    paused: bool,
    group_by_source: bool,
    drag_from: Option<usize>,
    drag_over: Option<usize>,
    /// Set when a running chapter is cancelled.
    cancelled: HashSet<String>,
}

struct Shared(Entity<Downloads>);
impl Global for Shared {}

pub fn init(cx: &mut App) {
    clear_scratch();
    let entity = cx.new(|_| Downloads {
        scroll: Default::default(),
        queue: VecDeque::new(),
        states: HashMap::new(),
        completed_gen: 0,
        last_completed: None,
        running: false,
        paused: false,
        group_by_source: false,
        drag_from: None,
        drag_over: None,
        cancelled: HashSet::new(),
    });
    cx.set_global(Shared(entity));
}

pub fn get(cx: &App) -> Entity<Downloads> {
    cx.global::<Shared>().0.clone()
}

pub fn dir_size(path: &Path) -> u64 {
    let path = crate::fs_util::long_path(path);
    let Ok(meta) = std::fs::symlink_metadata(&path) else { return 0 };
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    std::fs::read_dir(path)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| dir_size(&e.path()))
        .sum()
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.;
    const MB: f64 = 1024. * KB;
    const GB: f64 = 1024. * MB;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

impl Downloads {
    pub fn counts(&self) -> (usize, usize) {
        let active = self.states.values().filter(|s| matches!(s, State::Queued | State::Running(_, _))).count();
        let failed = self.states.values().filter(|s| matches!(s, State::Failed(_))).count();
        (active, failed)
    }

    pub fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        self.paused = !self.paused;
        cx.notify();
        if !self.paused {
            self.next(cx);
        }
    }

    pub fn set_group_by_source(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.group_by_source != on {
            self.group_by_source = on;
            cx.notify();
        }
    }

    fn is_running(&self, url: &str) -> bool {
        matches!(self.states.get(url), Some(State::Running(_, _)))
    }

    fn first_waiting_index(&self) -> usize {
        self.queue
            .iter()
            .position(|j| !self.is_running(&j.url()))
            .unwrap_or(self.queue.len())
    }

    pub fn move_job(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if from >= self.queue.len() || to >= self.queue.len() || from == to {
            return;
        }
        if self.is_running(&self.queue[from].url()) {
            return;
        }
        let target = to.min(self.queue.len() - 1);
        let Some(job) = self.queue.remove(from) else { return };
        self.queue.insert(target, job);
        cx.notify();
    }

    pub fn prioritize(&mut self, url: &str, cx: &mut Context<Self>) {
        let Some(i) = self.queue.iter().position(|j| j.url() == url) else { return };
        if self.is_running(url) {
            return;
        }
        let target = self.first_waiting_index();
        if i <= target {
            return;
        }
        let job = self.queue.remove(i).unwrap();
        self.queue.insert(target.min(self.queue.len()), job);
        self.states.insert(url.to_string(), State::Queued);
        cx.notify();
        self.next(cx);
    }

    pub fn touches_series(&self, source_id: &str, title: &str) -> bool {
        self.queue.iter().any(|j| j.source.id == source_id && j.title == title)
    }

    pub fn enqueue(&mut self, jobs: Vec<Job>, cx: &mut Context<Self>) {
        for job in jobs {
            let url = job.url();
            if self.queue.iter().any(|j| j.url() == url) {
                continue;
            }
            self.states.insert(url, State::Queued);
            self.queue.push_back(job);
        }
        cx.notify();
        self.next(cx);
    }

    pub fn cancel(&mut self, url: &str, cx: &mut Context<Self>) {
        if let Some(i) = self.queue.iter().position(|j| j.url() == url) {
            if self.is_running(url) {
                self.cancelled.insert(url.to_string());
            } else {
                self.queue.remove(i);
            }
        }
        self.states.remove(url);
        cx.notify();
    }

    pub fn cancel_all(&mut self, cx: &mut Context<Self>) {
        let urls: Vec<String> = self.queue.iter().map(Job::url).collect();
        for url in urls {
            self.cancel(&url, cx);
        }
    }

    /// Retries a single failed chapter, optionally jumping to the front of the queue.
    pub fn retry_one(&mut self, url: &str, cx: &mut Context<Self>) {
        if !matches!(self.states.get(url), Some(State::Failed(_))) {
            return;
        }
        self.states.insert(url.to_string(), State::Queued);
        if SKIP_QUEUE_RETRY.load(Ordering::Relaxed)
            && let Some(i) = self.queue.iter().position(|j| j.url() == url)
        {
            let target = self.first_waiting_index();
            if i > target {
                let job = self.queue.remove(i).unwrap();
                self.queue.insert(target.min(self.queue.len()), job);
            }
        }
        cx.notify();
        self.next(cx);
    }

    /// Puts all failed chapters back in line, optionally skipping ahead of waiting items.
    pub fn retry(&mut self, cx: &mut Context<Self>) {
        let skip = SKIP_QUEUE_RETRY.load(Ordering::Relaxed);
        let failed_urls: Vec<String> = self
            .queue
            .iter()
            .filter(|j| matches!(self.states.get(&j.url()), Some(State::Failed(_))))
            .map(Job::url)
            .collect();
        for url in &failed_urls {
            self.states.insert(url.clone(), State::Queued);
        }
        if skip && !failed_urls.is_empty() {
            let mut front = Vec::new();
            let mut rest = VecDeque::new();
            let mut running = VecDeque::new();
            while let Some(job) = self.queue.pop_front() {
                let u = job.url();
                if self.is_running(&u) {
                    running.push_back(job);
                } else if failed_urls.iter().any(|f| f == &u) {
                    front.push(job);
                } else {
                    rest.push_back(job);
                }
            }
            self.queue = running;
            self.queue.extend(front);
            self.queue.extend(rest);
        }
        cx.notify();
        self.next(cx);
    }

    fn next(&mut self, cx: &mut Context<Self>) {
        if self.paused {
            return;
        }
        let max_conc = CONCURRENCY.load(Ordering::Relaxed);
        let active_count = self.states.values().filter(|s| matches!(s, State::Running(_, _))).count();
        if active_count >= max_conc {
            return;
        }
        // Launch up to max_conc queued jobs simultaneously.
        let to_start: Vec<Job> = self
            .queue
            .iter()
            .filter(|j| self.states.get(&j.url()) == Some(&State::Queued))
            .take(max_conc - active_count)
            .cloned()
            .collect();
        if to_start.is_empty() {
            return;
        }
        self.running = true;
        for job in to_start {
            let url = job.url();
            self.states.insert(url.clone(), State::Running(0, 1));
            cx.spawn(async move |this, cx| {
                let result = download(&job, &this, cx).await;
                let _ = this.update(cx, |this, cx| {
                    let cancelled = this.cancelled.remove(&url);
                    match result {
                        Ok(()) => {
                            this.queue.retain(|j| j.url() != url);
                            this.states.remove(&url);
                            this.completed_gen += 1;
                            DISK_GEN.fetch_add(1, Ordering::Relaxed);
                            this.last_completed = Some((job.source.id.clone(), job.title.clone(), chapter_name(&job.chapter)));
                        }
                        Err(_) if cancelled => {
                            this.queue.retain(|j| j.url() != url);
                            delete(&job.source, &job.title, &job.chapter);
                        }
                        Err(e) => {
                            if let Some(i) = this.queue.iter().position(|j| j.url() == url) {
                                let job = this.queue.remove(i).unwrap();
                                this.queue.push_back(job);
                            }
                            this.states.insert(url, State::Failed(e));
                        }
                    }
                    this.running = this.states.values().any(|s| matches!(s, State::Running(_, _)));
                    cx.notify();
                    this.next(cx);
                });
            })
            .detach();
        }
    }
}

const DOWNLOAD_OP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

async fn call_with_cancel<F>(
    this: &gpui::WeakEntity<Downloads>,
    url: &str,
    cx: &mut AsyncApp,
    work: F,
) -> Result<Value, String>
where
    F: std::future::Future<Output = Result<Value, String>>,
{
    let watch = {
        let this = this.clone();
        let url = url.to_string();
        let wcx = cx.clone();
        async move {
            let started = std::time::Instant::now();
            loop {
                if started.elapsed() >= DOWNLOAD_OP_TIMEOUT {
                    return Err("Took too long to download".into());
                }
                if this.read_with(&wcx, |d, _| d.cancelled.contains(&url)).unwrap_or(true) {
                    return Err("Cancelled".into());
                }
                wcx.background_executor().timer(std::time::Duration::from_millis(250)).await;
            }
        }
    };
    futures::pin_mut!(work, watch);
    match futures::future::select(work, watch).await {
        futures::future::Either::Left((res, _)) => res,
        futures::future::Either::Right((err, _)) => err,
    }
}

async fn download(job: &Job, this: &gpui::WeakEntity<Downloads>, cx: &mut AsyncApp) -> Result<(), String> {
    use std::sync::{Arc, Mutex, atomic::AtomicUsize};

    let dir = series_dir(&job.source, &job.title).ok_or("No downloads folder")?;
    let name = chapter_name_in(&job.chapter, chapter_byte_budget(&dir));
    let done = dir.join(&name);
    if done.is_dir() || chapter_names(&dir).contains(&name) {
        return Ok(());
    }
    let tmp = dir.join(format!("{name}{TMP}"));
    std::fs::create_dir_all(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let source = job.source.for_chapter(&job.chapter);
    let url = job.url();
    let mut pages_cx = cx.clone();
    let pages = call_with_cancel(this, &url, cx, source.call(&mut pages_cx, "pages", json!({ "chapter": job.chapter }))).await?;
    let pages = pages.as_array().cloned().unwrap_or_default();
    if pages.is_empty() {
        return Err("This chapter has no pages".into());
    }
    let total = pages.len();
    let digits = total.to_string().len().max(3);
    let existing_stems: Arc<HashSet<String>> = Arc::new(
        std::fs::read_dir(&tmp)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.path().file_stem().and_then(|s| s.to_str()).map(str::to_string))
            .collect(),
    );
    let page_workers = PAGE_CONCURRENCY.load(Ordering::Relaxed).clamp(1, 3).min(total);
    let cursor = Arc::new(AtomicUsize::new(0));
    let completed = Arc::new(AtomicUsize::new(0));
    let first_err: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let pages = Arc::new(pages);

    // Spawn bounded concurrent page workers using cloned AsyncApp handles.
    let mut handles = Vec::with_capacity(page_workers);
    for _ in 0..page_workers {
        let mut wcx = cx.clone();
        let wthis = this.clone();
        let wsource = source.clone();
        let wpages = pages.clone();
        let wtmp = tmp.clone();
        let wurl = url.clone();
        let wcursor = cursor.clone();
        let wdone = completed.clone();
        let werr = first_err.clone();
        let wexisting = existing_stems.clone();
        handles.push(cx.spawn(async move |_| {
            loop {
                if werr.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
                    break;
                }
                if wthis.read_with(&wcx, |d, _| d.cancelled.contains(&wurl)).unwrap_or(true) {
                    let mut g = werr.lock().unwrap_or_else(|e| e.into_inner());
                    if g.is_none() {
                        *g = Some("Cancelled".into());
                    }
                    break;
                }
                while wthis.read_with(&wcx, |d, _| d.paused && !d.cancelled.contains(&wurl)).unwrap_or(false) {
                    wcx.background_executor().timer(std::time::Duration::from_millis(250)).await;
                }
                if wthis.read_with(&wcx, |d, _| d.cancelled.contains(&wurl)).unwrap_or(true) {
                    let mut g = werr.lock().unwrap_or_else(|e| e.into_inner());
                    if g.is_none() {
                        *g = Some("Cancelled".into());
                    }
                    break;
                }
                let i = wcursor.fetch_add(1, Ordering::Relaxed);
                if i >= total {
                    break;
                }
                let stem = format!("{:0digits$}", i + 1);
                // A retry keeps the pages it already has on disk.
                if !wexisting.contains(&stem) {
                    let page = wpages[i].clone();
                    let fetched: Result<(), String> = async {
                        let bytes = match crate::page_cache::get(&page.to_string()) {
                            Some(bytes) => bytes,
                            None => {
                                let mut call_cx = wcx.clone();
                                let path = call_with_cancel(&wthis, &wurl, &mut wcx, wsource.call(&mut call_cx, "download", json!({ "page": page }))).await?;
                                let path = PathBuf::from(path.as_str().ok_or("no file from host")?);
                                wcx.background_executor()
                                    .spawn(async move {
                                        let bytes = std::fs::read(&path).map_err(|e| e.to_string());
                                        let _ = std::fs::remove_file(&path);
                                        bytes
                                    })
                                    .await?
                            }
                        };
                        let bytes = wcx.background_executor().spawn(async move { maybe_compress_page(bytes) }).await;
                        let ext = image::guess_format(&bytes).ok().and_then(|f| f.extensions_str().first().copied()).ok_or("A page isn't an image")?;
                        let file = wtmp.join(format!("{stem}.{ext}"));
                        wcx.background_executor().spawn(async move { crate::fs_util::atomic_write(&file, bytes) }).await.map_err(|e| e.to_string())
                    }
                    .await;
                    if let Err(e) = fetched {
                        let mut g = werr.lock().unwrap_or_else(|e| e.into_inner());
                        if g.is_none() {
                            *g = Some(e);
                        }
                        break;
                    }
                }
                let count = wdone.fetch_add(1, Ordering::Relaxed) + 1;
                let _ = wthis.update(&mut wcx, |d, cx| {
                    if matches!(d.states.get(&wurl), Some(State::Running(_, _))) {
                        d.states.insert(wurl.clone(), State::Running(count, total));
                        cx.notify();
                    }
                });
            }
        }));
    }
    for h in handles {
        h.await;
    }
    if let Some(err) = first_err.lock().unwrap_or_else(|e| e.into_inner()).take() {
        return Err(err);
    }
    if CBZ.load(Ordering::Relaxed) {
        let (part, archive) = (dir.join(format!("{name}.cbz.part")), dir.join(format!("{name}.cbz")));
        let tmp = tmp.clone();
        cx.background_executor()
            .spawn(async move {
                pack(&tmp, &part)?;
                crate::fs_util::rename_retry(&part, &archive).map_err(|e| e.to_string())?;
                let _ = std::fs::remove_dir_all(&tmp);
                Ok::<_, String>(())
            })
            .await?;
    } else {
        crate::fs_util::rename_retry(&tmp, &done).map_err(|e| e.to_string())?;
    }
    remember(job);
    Ok(())
}

impl gpui::Render for Downloads {
    fn render(&mut self, _: &mut gpui::Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        use crate::{theme, ui, u};
        use gpui::{AnyElement, InteractiveElement, IntoElement, ParentElement, SharedString, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, relative, rgb};
        let failed = self.states.values().filter(|s| matches!(s, State::Failed(_))).count();
        let first_wait = self.first_waiting_index();
        let queue_len = self.queue.len();
        let grouped = self.group_by_source;
        let note = match (queue_len, failed, self.paused) {
            (0, _, _) => "nothing queued".to_string(),
            (n, 0, true) => format!("{n} in queue · paused"),
            (n, f, true) => format!("{n} in queue · {f} failed · paused"),
            (n, 0, false) => format!("{n} in queue"),
            (n, f, false) => format!("{n} in queue · {f} failed"),
        };
        let button = |id: &'static str, label: &'static str| {
            ui::action_button(id, label, ui::ButtonTone::Secondary)
        };
        let retry_label: SharedString = format!("Retry all failed ({failed})").into();
        let drag_from = self.drag_from;
        let drag_over = self.drag_over;
        let render_row = |this: &Self, i: usize, job: &Job, cx: &mut Context<Self>| -> AnyElement {
            let url = job.url();
            let top_url = url.clone();
            let retry_url = url.clone();
            let state = this.states.get(&url).cloned().unwrap_or(State::Queued);
            let is_running = matches!(state, State::Running(_, _));
            let is_failed = matches!(state, State::Failed(_));
            let (text, fraction, color) = match &state {
                State::Queued if this.paused => ("Paused".to_string(), 0., theme::faint()),
                State::Queued => ("Waiting".to_string(), 0., theme::faint()),
                State::Running(d, n) if this.paused => (format!("Paused · {d} of {n} pages"), *d as f32 / (*n).max(1) as f32, theme::muted()),
                State::Running(d, n) => (format!("{d} of {n} pages"), *d as f32 / (*n).max(1) as f32, theme::muted()),
                State::Failed(e) => (e.clone(), 0., theme::accent_text()),
            };
            let can_prioritize = !is_running && i > first_wait;
            let can_up = !is_running && i > first_wait;
            let can_down = !is_running && i + 1 < queue_len;
            let drop_target = drag_from.is_some() && drag_over == Some(i) && drag_from != Some(i);
            div()
                .id(("dl-row", i))
                .py(u(12.))
                .px(u(4.))
                .flex()
                .items_center()
                .gap(u(8.))
                .border_b_1()
                .border_color(rgb(theme::rule()))
                .when(drop_target, |d| d.border_t_2().border_color(rgb(theme::accent())))
                .when(!is_running, |d| {
                    d.on_mouse_down(gpui::MouseButton::Left, cx.listener(move |this, _, _, cx| {
                        this.drag_from = Some(i);
                        this.drag_over = Some(i);
                        cx.notify();
                    }))
                    .on_mouse_move(cx.listener(move |this, _, _, cx| {
                        if this.drag_from.is_some() && this.drag_over != Some(i) {
                            this.drag_over = Some(i);
                            cx.notify();
                        }
                    }))
                    .on_mouse_up(gpui::MouseButton::Left, cx.listener(move |this, _, _, cx| {
                        if let Some(from) = this.drag_from.take() {
                            this.drag_over = None;
                            if from != i {
                                this.move_job(from, i, cx);
                            } else {
                                cx.notify();
                            }
                        }
                    }))
                })
                .when(!is_running && !grouped, |d| {
                    d.child(div().flex_none().font_family(crate::fonts::mono()).text_size(u(12.)).text_color(rgb(theme::faint())).cursor_grab().child("⋮⋮"))
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(u(6.))
                        .child(
                            div()
                                .flex()
                                .items_baseline()
                                .gap_3()
                                .child(div().flex_none().font_weight(gpui::FontWeight::SEMIBOLD).child(job.title.clone()))
                                .child(div().min_w_0().truncate().text_color(rgb(theme::muted())).child(job.chapter["name"].as_str().unwrap_or("Chapter").to_string()))
                                .when(!grouped, |d| d.child(div().flex_none().font_family(crate::fonts::mono()).text_size(u(10.5)).text_color(rgb(theme::faint())).child(job.source.name.clone()))),
                        )
                        .child(div().h(u(3.)).rounded(u(2.)).bg(rgb(theme::line())).child(div().h_full().rounded(u(2.)).w(relative(fraction)).bg(rgb(theme::accent()))))
                        .child(div().truncate().font_family(crate::fonts::mono()).text_size(u(11.)).text_color(rgb(color)).child(text)),
                )
                .when(is_failed, |d| {
                    d.child(ui::action_button_compact(("retry-one", i), "Retry", ui::ButtonTone::Primary).on_click(cx.listener(move |this, _, _, cx| this.retry_one(&retry_url, cx))))
                })
                .when(can_up, |d| {
                    d.child(ui::action_button_compact(("move-up", i), "↑", ui::ButtonTone::Secondary).on_click(cx.listener(move |this, _, _, cx| this.move_job(i, i - 1, cx))))
                })
                .when(can_down, |d| {
                    d.child(ui::action_button_compact(("move-down", i), "↓", ui::ButtonTone::Secondary).on_click(cx.listener(move |this, _, _, cx| this.move_job(i, i + 1, cx))))
                })
                .when(can_prioritize, |d| {
                    d.child(ui::action_button_compact(("move-top", i), "Top", ui::ButtonTone::Secondary).on_click(cx.listener(move |this, _, _, cx| this.prioritize(&top_url, cx))))
                })
                .child(ui::action_button_compact(("cancel", i), "Cancel", ui::ButtonTone::Secondary).on_click(cx.listener(move |this, _, _, cx| this.cancel(&url, cx))))
                .into_any_element()
        };
        let rows: Vec<AnyElement> = if grouped {
            let mut order: Vec<(String, String, Vec<usize>)> = Vec::new();
            for (i, job) in self.queue.iter().enumerate() {
                if let Some((_, _, idxs)) = order.iter_mut().find(|(sid, _, _)| *sid == job.source.id) {
                    idxs.push(i);
                } else {
                    order.push((job.source.id.clone(), job.source.name.clone(), vec![i]));
                }
            }
            let mut out = Vec::new();
            for (_, sname, idxs) in order {
                out.push(
                    div()
                        .pt(u(14.))
                        .pb(u(6.))
                        .flex()
                        .items_center()
                        .gap(u(8.))
                        .border_b_1()
                        .border_color(rgb(theme::line()))
                        .child(div().font_family(crate::fonts::mono()).text_size(u(11.)).font_weight(gpui::FontWeight::SEMIBOLD).text_color(rgb(theme::muted())).child(format!("{} · {}", sname.to_uppercase(), idxs.len())))
                        .into_any_element(),
                );
                for i in idxs {
                    out.push(render_row(self, i, &self.queue[i], cx));
                }
            }
            out
        } else {
            self.queue.iter().enumerate().map(|(i, job)| render_row(self, i, job, cx)).collect()
        };
        let empty = self.queue.is_empty();
        let page = div()
            .id("downloads")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .on_mouse_up(gpui::MouseButton::Left, cx.listener(|this, _, _, cx| {
                if this.drag_from.is_some() {
                    this.drag_from = None;
                    this.drag_over = None;
                    cx.notify();
                }
            }))
            .px(u(ui::PAGE_PAD))
            .pt(u(14.))
            .pb(u(40.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(u(10.))
                    .child(div().flex_1().min_w(u(120.)).font_family(crate::fonts::mono()).text_size(u(12.)).text_color(rgb(theme::faint())).child(if empty { String::new() } else { note }))
                    .when(!empty, |d| {
                        d.child(ui::filter_chip("group-src", "Group by source", grouped).on_click(cx.listener(|this, _, _, cx| {
                            this.group_by_source = !this.group_by_source;
                            cx.notify();
                        })))
                    })
                    .when(!empty, |d| d.child(button("pause-queue", if self.paused { "Resume" } else { "Pause" }).on_click(cx.listener(|this, _, _, cx| this.toggle_pause(cx)))))
                    .when(failed > 0, |d| d.child(ui::action_button("retry", retry_label, ui::ButtonTone::Primary).on_click(cx.listener(|this, _, _, cx| this.retry(cx)))))
                    .when(!empty, |d| d.child(button("cancel-all", "Cancel all").on_click(cx.listener(|this, _, _, cx| this.cancel_all(cx)))))
                    .when(!empty, |d| {
                        d.child(button("open-folder", "Open folder").on_click(|_, _, cx| {
                            if let Some(dir) = dir() {
                                let _ = std::fs::create_dir_all(&dir);
                                cx.open_with_system(&dir);
                            }
                        }))
                    }),
            )
            .child(div().pt(u(20.)).children(rows))
            .when(empty, |d| {
                let btn = button("empty-open-folder", "Open downloads folder").on_click(|_, _, cx| {
                    if let Some(dir) = dir() {
                        let _ = std::fs::create_dir_all(&dir);
                        cx.open_with_system(&dir);
                    }
                });
                d.child(ui::empty_state(
                    "icons/download.svg",
                    "Download queue is empty",
                    "Right-click a chapter on a series page or use Download unread. Files stay in Mihon's folder layout.",
                    Some(gpui::IntoElement::into_any_element(btn)),
                ))
            });
        div().size_full().child(page).child(crate::scrollbar(self.scroll.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match_mihons() {
        assert_eq!(valid_name(" ..Re:Zero? / Part 2.. ", 240), "Re_Zero_ _ Part 2");
        assert_eq!(valid_name("...", 240), "(invalid)");
        assert_eq!(valid_name("ééé", 4), "éé");
        assert_eq!(valid_name("abc   def", 6), "abc");
        assert_eq!(valid_name("abc...def", 6), "abc");
        assert_eq!(valid_name("CON", 240), "CON_");
        assert_eq!(valid_name("nul.txt", 240), "nul.txt_");
        assert!(chapter_byte_budget(Path::new(&"a".repeat(210))) < MAX_NAME_BYTES);
        assert_eq!(chapter_name(&json!({ "name": "Ch. 1", "scanlator": "Team" })), "Team_Ch. 1");
        assert_eq!(chapter_name(&json!({ "name": "Ch. 1", "scanlator": "" })), "Ch. 1");
        assert_eq!(chapter_name(&json!({ "name": " " })), "Chapter");
    }

    #[test]
    fn archive_round_trips() {
        let root = std::env::temp_dir().join(format!("nano-test-{}", std::process::id()));
        let pages = root.join("pages");
        std::fs::create_dir_all(&pages).unwrap();
        std::fs::write(pages.join("10.jpg"), b"ten").unwrap();
        std::fs::write(pages.join("2.png"), b"two").unwrap();
        let read = |files: Vec<PathBuf>| files.iter().map(|p| std::fs::read(p).unwrap()).collect::<Vec<_>>();
        assert_eq!(read(images_in(&pages).unwrap()), [b"two", b"ten"]);
        let cbz = root.join("Ch. 1.cbz");
        pack(&pages, &cbz).unwrap();
        assert_eq!(chapter_names(&root), HashSet::from(["Ch. 1".to_string(), "pages".to_string()]));
        let out = extract(&cbz).unwrap();
        assert_eq!(read(out), [b"two", b"ten"]);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(extract_root());
    }

    #[test]
    fn formats_byte_sizes() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2 KB");
        assert_eq!(format_bytes(5 * 1024 * 1024 + 512 * 1024), "5.5 MB");
        assert_eq!(format_bytes(2 * 1024 * 1024 * 1024), "2.00 GB");
    }

    #[test]
    fn extract_enforces_entry_and_total_byte_caps() {
        let root = std::env::temp_dir().join(format!("nano-dl-cap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let pages = root.join("pages");
        std::fs::create_dir_all(&pages).unwrap();
        std::fs::write(pages.join("1.jpg"), vec![b'A'; 512]).unwrap();
        std::fs::write(pages.join("2.jpg"), vec![b'B'; 512]).unwrap();
        let cbz = root.join("Ch.cbz");
        pack(&pages, &cbz).unwrap();
        let out = root.join("out");
        assert!(extract_with_limits(&cbz, &out, 128, 2048, 10).is_none(), "entry cap must reject");
        assert!(!out.with_extension("part").exists(), "part dir must be cleaned up on reject");
        assert!(extract_with_limits(&cbz, &out, 1024, 600, 10).is_none(), "total cap must reject");
        assert!(extract_with_limits(&cbz, &out, 1024, 2048, 1).is_none(), "entry count cap must reject");
        assert_eq!(extract_with_limits(&cbz, &out, 1024, 2048, 10).unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn remember_is_atomic_under_concurrent_updates() {
        let root = std::env::temp_dir().join(format!("nano-remember-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let manga = json!({ "title": "Concurrent" });
        let handles: Vec<_> = (0..16)
            .map(|i| {
                let d = root.clone();
                let m = manga.clone();
                std::thread::spawn(move || remember_in_dir(&d, &m, &json!({ "url": format!("/c{i}"), "name": format!("Ch {i}") })))
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let saved: Value = serde_json::from_slice(&std::fs::read(root.join(SIDECAR)).unwrap()).unwrap();
        assert_eq!(saved["chapters"].as_array().unwrap().len(), 16, "no concurrent chapter entry may be lost");
        assert!(!root.join(format!("{SIDECAR}.tmp")).exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
