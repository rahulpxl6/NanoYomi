//! Split O(1) LRU image pools (`page_pool`, `cover_pool`, `icon_pool`), dedicated bounded priority
//! decode worker pool with cancellation and tall-strip serialization, 2D texture-safe tiling,
//! `image::Limits` + AVIF `ispe` bounds checks, EXIF orientation, ICC -> sRGB conversion,
//! linear-light rolling-window downscaling, and in-place multi-point border cropping.
//! Evicted `RenderImage` tiles must go to `drop_images` so GPU textures are freed too.

use futures::channel::oneshot;
use gpui::RenderImage;
use image::imageops::FilterType;
use image::metadata::Orientation;
use image::{DynamicImage, GenericImageView, ImageDecoder, ImageReader, Limits};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, VecDeque};
use std::io::Cursor;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex};

/// Reader pages pool budget (256 MiB).
pub const PAGE_BUDGET_BYTES: usize = 256 * 1024 * 1024;
/// Cover thumbnails and zoomed hero covers pool budget (96 MiB).
pub const COVER_BUDGET_BYTES: usize = 96 * 1024 * 1024;
/// Source/extension icons pool budget (16 MiB, capped so icons can never grow unbounded).
pub const ICON_BUDGET_BYTES: usize = 16 * 1024 * 1024;
/// Combined budget across all three pools (368 MiB = 256 + 96 + 16).
#[allow(dead_code)]
pub const BUDGET_BYTES: usize = PAGE_BUDGET_BYTES + COVER_BUDGET_BYTES + ICON_BUDGET_BYTES;

/// Safe cross-GPU tile edge cap (avoids iGPU/VRAM spikes even when drivers report 16384).
pub const MAX_TILE_DIM: u32 = 4096;
/// Legacy alias kept for vertical strip tiling.
pub const TILE_H: u32 = MAX_TILE_DIM;
const SPLIT_TALL_H: u32 = 1536;

/// Strict decode resource limits to reject decompression bombs before allocating huge buffers.
pub const MAX_IMAGE_WIDTH: u32 = 16_384;
pub const MAX_IMAGE_HEIGHT: u32 = 65_536;
pub const MAX_IMAGE_PIXELS: u64 = 128_000_000;
pub const MAX_IMAGE_ALLOC: u64 = 512 * 1024 * 1024;
const MAX_BLUR_DIM: u32 = 4096;

/// Threshold above which a decode is serialized (`tall_busy`) so two 100 MB strips never overlap.
const TALL_HEIGHT_THRESHOLD: u32 = TILE_H;
const TALL_BYTES_THRESHOLD: usize = 4 * 1024 * 1024;
const TALL_PIXELS_THRESHOLD: u64 = 8_000_000;

static MAX_TEXTURE_DIM: AtomicUsize = AtomicUsize::new(MAX_TILE_DIM as usize);

/// Configures the active tile limit, always clamped into `256..=MAX_TILE_DIM`.
#[allow(dead_code)]
pub fn set_max_texture_dim(dim: u32) {
    MAX_TEXTURE_DIM.store(dim.clamp(256, MAX_TILE_DIM) as usize, Ordering::Relaxed);
}

pub fn max_tile_dim() -> u32 {
    MAX_TEXTURE_DIM.load(Ordering::Relaxed).clamp(256, MAX_TILE_DIM as usize) as u32
}

fn decode_limits() -> Limits {
    let mut limits = Limits::no_limits();
    limits.max_image_width = Some(MAX_IMAGE_WIDTH);
    limits.max_image_height = Some(MAX_IMAGE_HEIGHT);
    limits.max_alloc = Some(MAX_IMAGE_ALLOC);
    limits
}

/// Exact logical placement and backing texture dimensions for one tile inside a [`TileBand`].
/// Opaque multi-tile bands include a 1px bottom/right texel gutter copied from the neighboring row/column
/// so bilinear sampling never bleeds clamped edge pixels into seams.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TileRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub tex_w: u32,
    pub tex_h: u32,
}

/// One horizontally-and-vertically tiled image band (row-major `tiles`, `cols` tiles per row).
#[derive(Clone)]
pub struct TileBand {
    pub tiles: Vec<Arc<RenderImage>>,
    pub rects: Vec<TileRect>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub cols: usize,
    pub width: u32,
    pub height: u32,
}

/// Decoded image stored as 1 or more stacked 2D tile bands with exact logical dimensions.
#[derive(Clone)]
pub struct PictureData {
    pub bands: Vec<TileBand>,
    pub width: u32,
    pub height: u32,
}

impl PictureData {
    #[cfg(test)]
    pub fn single(img: Arc<RenderImage>) -> Self {
        let s = img.size(0);
        let width = s.width.0.max(0) as u32;
        let height = s.height.0.max(0) as u32;
        PictureData {
            bands: vec![TileBand {
                tiles: vec![img],
                rects: vec![TileRect { x: 0, y: 0, w: width, h: height, tex_w: width, tex_h: height }],
                cols: 1,
                width,
                height,
            }],
            width,
            height,
        }
    }

    pub fn from_bands(bands: Vec<TileBand>) -> Self {
        let width = bands.iter().map(|b| b.width).max().unwrap_or(0);
        let height = bands.iter().map(|b| b.height).sum();
        PictureData { bands, width, height }
    }

    pub fn first(&self) -> Option<&Arc<RenderImage>> {
        self.bands.iter().find_map(|b| b.tiles.first())
    }

    pub fn to_vec(&self) -> Vec<Arc<RenderImage>> {
        self.bands.iter().flat_map(|b| b.tiles.iter().cloned()).collect()
    }

    pub fn byte_len(&self) -> usize {
        self.bands
            .iter()
            .flat_map(|b| b.tiles.iter())
            .map(|t| t.as_bytes(0).map_or(0, <[u8]>::len))
            .sum()
    }
}

pub type Picture = Arc<PictureData>;

pub fn picture_size(p: &Picture) -> (u32, u32) {
    (p.width, p.height)
}

// ---------------------------------------------------------------------------
// O(1) safe intrusive doubly-linked LRU pool (no unsafe pointers)
// ---------------------------------------------------------------------------

struct LruNode {
    key: String,
    picture: Picture,
    bytes: usize,
    last_touch_ms: u64,
    prev: Option<usize>,
    next: Option<usize>,
}

struct LruPool {
    budget: usize,
    used: usize,
    tick: u64,
    head: Option<usize>, // most recently used
    tail: Option<usize>, // least recently used
    nodes: Vec<Option<LruNode>>,
    free: Vec<usize>,
    index: HashMap<String, usize>,
}

impl LruPool {
    fn new(budget: usize) -> Self {
        LruPool {
            budget,
            used: 0,
            tick: 0,
            head: None,
            tail: None,
            nodes: Vec::new(),
            free: Vec::new(),
            index: HashMap::new(),
        }
    }

    fn detach(&mut self, idx: usize) {
        let (prev, next) = {
            let n = self.nodes[idx].as_ref().expect("live node");
            (n.prev, n.next)
        };
        match prev {
            Some(p) => self.nodes[p].as_mut().expect("prev live").next = next,
            None => self.head = next,
        }
        match next {
            Some(n) => self.nodes[n].as_mut().expect("next live").prev = prev,
            None => self.tail = prev,
        }
        let node = self.nodes[idx].as_mut().expect("live node");
        node.prev = None;
        node.next = None;
    }

    fn push_front(&mut self, idx: usize) {
        let old_head = self.head;
        if let Some(h) = old_head {
            self.nodes[h].as_mut().expect("head live").prev = Some(idx);
        }
        let node = self.nodes[idx].as_mut().expect("live node");
        node.prev = None;
        node.next = old_head;
        self.head = Some(idx);
        if self.tail.is_none() {
            self.tail = Some(idx);
        }
    }

    fn move_to_front(&mut self, idx: usize) {
        if self.head == Some(idx) {
            return;
        }
        self.detach(idx);
        self.push_front(idx);
    }

    #[cfg(test)]
    fn get(&mut self, key: &str) -> Option<Picture> {
        let idx = *self.index.get(key)?;
        self.tick = self.tick.wrapping_add(1);
        self.move_to_front(idx);
        self.nodes[idx].as_ref().map(|n| n.picture.clone())
    }

    fn peek(&self, key: &str) -> Option<Picture> {
        let idx = *self.index.get(key)?;
        self.nodes[idx].as_ref().map(|n| n.picture.clone())
    }

    fn peek_stale(&self, key: &str, now_ms: u64, min_gap_ms: u64) -> Option<(Picture, bool)> {
        let idx = *self.index.get(key)?;
        let node = self.nodes[idx].as_ref()?;
        let stale = node.last_touch_ms == 0 || now_ms.saturating_sub(node.last_touch_ms) >= min_gap_ms;
        Some((node.picture.clone(), stale))
    }

    fn touch(&mut self, key: &str, now_ms: u64) {
        let Some(&idx) = self.index.get(key) else { return };
        self.tick = self.tick.wrapping_add(1);
        if let Some(node) = self.nodes[idx].as_mut() {
            node.last_touch_ms = now_ms;
        }
        self.move_to_front(idx);
    }

    fn contains(&self, key: &str) -> bool {
        self.index.contains_key(key)
    }

    fn bytes_of(&self, key: &str) -> Option<usize> {
        let idx = *self.index.get(key)?;
        self.nodes[idx].as_ref().map(|n| n.bytes)
    }

    fn size_of(&self, key: &str) -> Option<(u32, u32)> {
        let idx = *self.index.get(key)?;
        self.nodes[idx].as_ref().map(|n| picture_size(&n.picture))
    }

    fn remove(&mut self, key: &str) -> Option<Picture> {
        let idx = self.index.remove(key)?;
        self.detach(idx);
        let node = self.nodes[idx].take().expect("indexed node live");
        self.free.push(idx);
        self.used = self.used.saturating_sub(node.bytes);
        Some(node.picture)
    }

    fn insert_at(&mut self, key: String, picture: Picture, now_ms: u64) -> Vec<Arc<RenderImage>> {
        // Re-inserting the exact same `Picture` Arc (e.g. multiple views joining one global in-flight cover)
        // must never emit it for `drop_images`, which would free its live GPU texture.
        if let Some(&existing_idx) = self.index.get(&key)
            && let Some(existing) = self.nodes[existing_idx].as_mut()
            && Arc::ptr_eq(&existing.picture, &picture)
        {
            self.tick = self.tick.wrapping_add(1);
            existing.last_touch_ms = now_ms;
            self.move_to_front(existing_idx);
            return Vec::new();
        }
        let mut evicted: Vec<Arc<RenderImage>> = self.remove(&key).into_iter().flat_map(|p| p.to_vec()).collect();
        self.tick = self.tick.wrapping_add(1);
        let bytes = picture.byte_len();
        let node = LruNode { key: key.clone(), picture, bytes, last_touch_ms: now_ms, prev: None, next: None };
        let idx = if let Some(slot) = self.free.pop() {
            self.nodes[slot] = Some(node);
            slot
        } else {
            let slot = self.nodes.len();
            self.nodes.push(Some(node));
            slot
        };
        self.index.insert(key, idx);
        self.push_front(idx);
        self.used = self.used.saturating_add(bytes);

        while self.used > self.budget && self.index.len() > 1 {
            let Some(oldest_idx) = self.tail else { break };
            if oldest_idx == idx {
                break;
            }
            let oldest_key = self.nodes[oldest_idx].as_ref().expect("tail live").key.clone();
            evicted.extend(self.remove(&oldest_key).into_iter().flat_map(|p| p.to_vec()));
        }
        evicted
    }

    fn clear(&mut self) -> Vec<Arc<RenderImage>> {
        self.used = 0;
        self.head = None;
        self.tail = None;
        self.index.clear();
        self.free.clear();
        self.nodes
            .drain(..)
            .flatten()
            .flat_map(|n| n.picture.to_vec())
            .collect()
    }
}

/// Split O(1) LRU cache isolating reader pages, covers, and icons from evicting one another.
pub struct ImageCache {
    pages: LruPool,
    covers: LruPool,
    icons: LruPool,
}

impl ImageCache {
    /// Production cache with 256 MiB pages, 96 MiB covers, and 16 MiB icons.
    pub fn default_pools() -> Self {
        Self::new_split(PAGE_BUDGET_BYTES, COVER_BUDGET_BYTES, ICON_BUDGET_BYTES)
    }

    #[cfg(test)]
    pub fn new(page_budget: usize) -> Self {
        Self::new_split(page_budget, COVER_BUDGET_BYTES, ICON_BUDGET_BYTES)
    }

    pub fn new_split(page_budget: usize, cover_budget: usize, icon_budget: usize) -> Self {
        ImageCache {
            pages: LruPool::new(page_budget),
            covers: LruPool::new(cover_budget),
            icons: LruPool::new(icon_budget),
        }
    }

    // --- Icon pool (16 MiB capped) ---

    #[cfg(test)]
    pub fn get_icon(&self, key: &str) -> Option<Picture> {
        self.icons.peek(key)
    }

    pub fn peek_icon_stale(&self, key: &str, now_ms: u64, min_gap_ms: u64) -> Option<(Picture, bool)> {
        self.icons.peek_stale(key, now_ms, min_gap_ms)
    }

    pub fn touch_icon(&mut self, key: &str, now_ms: u64) {
        self.icons.touch(key, now_ms);
    }

    #[cfg(test)]
    pub fn insert_icon(&mut self, key: String, picture: Picture) -> Vec<Arc<RenderImage>> {
        self.icons.insert_at(key, picture, 0)
    }

    pub fn insert_icon_at(&mut self, key: String, picture: Picture, now_ms: u64) -> Vec<Arc<RenderImage>> {
        self.icons.insert_at(key, picture, now_ms)
    }

    // --- Cover pool (96 MiB) ---

    pub fn peek_cover(&self, key: &str) -> Option<Picture> {
        self.covers.peek(key)
    }

    pub fn peek_cover_stale(&self, key: &str, now_ms: u64, min_gap_ms: u64) -> Option<(Picture, bool)> {
        self.covers.peek_stale(key, now_ms, min_gap_ms)
    }

    pub fn touch_cover(&mut self, key: &str, now_ms: u64) {
        self.covers.touch(key, now_ms);
    }

    pub fn insert_cover_at(&mut self, key: String, picture: Picture, now_ms: u64) -> Vec<Arc<RenderImage>> {
        self.covers.insert_at(key, picture, now_ms)
    }

    // --- Reader page pool (256 MiB) ---

    #[cfg(test)]
    pub fn get(&mut self, key: &str) -> Option<Picture> {
        self.pages.get(key)
    }

    pub fn peek_stale(&self, key: &str, now_ms: u64, min_gap_ms: u64) -> Option<(Picture, bool)> {
        self.pages.peek_stale(key, now_ms, min_gap_ms)
    }

    pub fn touch(&mut self, key: &str, now_ms: u64) {
        self.pages.touch(key, now_ms);
    }

    #[cfg(test)]
    pub fn tick(&self) -> u64 {
        self.pages.tick
    }

    #[cfg(test)]
    pub fn peek(&self, key: &str) -> Option<Picture> {
        self.pages.peek(key)
    }

    pub fn contains(&self, key: &str) -> bool {
        self.pages.contains(key)
    }

    pub fn bytes_of(&self, key: &str) -> Option<usize> {
        self.pages.bytes_of(key)
    }

    pub fn budget(&self) -> usize {
        self.pages.budget
    }

    pub fn size_of(&self, key: &str) -> Option<(u32, u32)> {
        self.pages.size_of(key)
    }

    /// Returns the evicted tiles (never the new ones) for `drop_images`.
    pub fn insert(&mut self, key: String, picture: Picture) -> Vec<Arc<RenderImage>> {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0u64, |d| d.as_millis() as u64);
        self.pages.insert_at(key, picture, now_ms)
    }

    #[cfg(test)]
    pub fn insert_at(&mut self, key: String, picture: Picture, now_ms: u64) -> Vec<Arc<RenderImage>> {
        self.pages.insert_at(key, picture, now_ms)
    }

    pub fn remove(&mut self, key: &str) -> Option<Picture> {
        self.pages.remove(key)
    }

    pub fn clear(&mut self) -> Vec<Arc<RenderImage>> {
        let mut dropped = self.pages.clear();
        dropped.extend(self.covers.clear());
        dropped.extend(self.icons.clear());
        dropped
    }

    pub fn used_bytes(&self) -> usize {
        self.pages.used
    }

    #[allow(dead_code)]
    pub fn total_used_bytes(&self) -> usize {
        self.pages.used + self.covers.used + self.icons.used
    }

    #[cfg(test)]
    pub fn cover_used_bytes(&self) -> usize {
        self.covers.used
    }

    #[cfg(test)]
    pub fn icon_used_bytes(&self) -> usize {
        self.icons.used
    }
}

// ---------------------------------------------------------------------------
// Dedicated bounded priority decode worker pool with cancellation
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Priority {
    Current = 0,
    Adjacent = 1,
    Preload = 2,
    Cover = 3,
    PanelOcr = 4,
}

#[derive(Clone)]
pub enum CancelToken {
    #[cfg(test)]
    None,
    Static(&'static AtomicU64, u64),
    Shared(Arc<AtomicU64>, u64),
}

impl CancelToken {
    pub fn is_cancelled(&self) -> bool {
        match self {
            #[cfg(test)]
            CancelToken::None => false,
            CancelToken::Static(atom, expected) => atom.load(Ordering::Relaxed) != *expected,
            CancelToken::Shared(atom, expected) => atom.load(Ordering::Relaxed) != *expected,
        }
    }
}

type JobFn = Box<dyn FnOnce() + Send + 'static>;

struct QueuedJob {
    priority: Priority,
    seq: u64,
    tall: bool,
    cancel: CancelToken,
    run: JobFn,
}

impl PartialEq for QueuedJob {
    fn eq(&self, other: &Self) -> bool {
        self.priority == other.priority && self.seq == other.seq
    }
}
impl Eq for QueuedJob {}
impl PartialOrd for QueuedJob {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for QueuedJob {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Reverse ordering so `BinaryHeap::pop` yields lowest Priority ordinal, then oldest seq (FIFO).
        Reverse((self.priority, self.seq)).cmp(&Reverse((other.priority, other.seq)))
    }
}

const MAX_QUEUED_JOBS: usize = 256;

#[derive(Default)]
struct PoolQueue {
    jobs: BinaryHeap<QueuedJob>,
    seq: u64,
    tall_busy: bool,
    next_purge_at: usize,
    #[cfg(test)]
    shutdown: bool,
}

struct DecodePool {
    state: Mutex<PoolQueue>,
    cv: Condvar,
    #[cfg(test)]
    handles: Mutex<Vec<std::thread::JoinHandle<()>>>,
}

impl DecodePool {
    fn spawn(workers: usize, name_prefix: &'static str) -> Arc<Self> {
        let pool = Arc::new(DecodePool {
            state: Mutex::new(PoolQueue::default()),
            cv: Condvar::new(),
            #[cfg(test)]
            handles: Mutex::new(Vec::new()),
        });
        for i in 0..workers.max(1) {
            let p = pool.clone();
            match std::thread::Builder::new()
                .name(format!("{name_prefix}-{i}"))
                .spawn(move || p.worker_loop())
            {
                Ok(h) => {
                    #[cfg(test)]
                    pool.handles.lock().unwrap_or_else(|e| e.into_inner()).push(h);
                    #[cfg(not(test))]
                    let _ = h;
                }
                Err(e) => tracing::warn!(target: "images", "failed to spawn decode worker {i}: {e}"),
            }
        }
        pool
    }

    fn worker_loop(&self) {
        loop {
            let job = {
                let mut q = self.state.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if let Some(job) = pop_next_job(&mut q) {
                        break job;
                    }
                    #[cfg(test)]
                    if q.shutdown {
                        return;
                    }
                    q = self.cv.wait(q).unwrap_or_else(|e| e.into_inner());
                }
            };
            if job.cancel.is_cancelled() {
                if job.tall {
                    let mut q = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    q.tall_busy = false;
                    self.cv.notify_all();
                }
                continue;
            }
            let was_tall = job.tall;
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job.run));
            if was_tall {
                let mut q = self.state.lock().unwrap_or_else(|e| e.into_inner());
                q.tall_busy = false;
                self.cv.notify_all();
            }
        }
    }

    fn submit<T: Send + 'static>(
        &self,
        priority: Priority,
        cancel: CancelToken,
        tall: bool,
        work: impl FnOnce() -> Result<T, String> + Send + 'static,
    ) -> oneshot::Receiver<Result<T, String>> {
        let (tx, rx) = oneshot::channel();
        if cancel.is_cancelled() {
            let _ = tx.send(Err("cancelled".into()));
            return rx;
        }
        let mut q = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let purge_at = q.next_purge_at.max(64);
        if q.jobs.len() >= purge_at {
            let kept: Vec<QueuedJob> = q.jobs.drain().filter(|j| !j.cancel.is_cancelled()).collect();
            q.next_purge_at = kept.len().saturating_add(64).max(64);
            q.jobs.extend(kept);
        }
        // Bound non-cancelled backlog so rapid multi-view cover scrolling cannot pin unbounded encoded bytes.
        if q.jobs.len() >= MAX_QUEUED_JOBS && priority >= Priority::Cover {
            let _ = tx.send(Err("decode queue busy".into()));
            return rx;
        }
        let job_cancel = cancel.clone();
        let run: JobFn = Box::new(move || {
            if job_cancel.is_cancelled() {
                let _ = tx.send(Err("cancelled".into()));
                return;
            }
            let res = work();
            let _ = tx.send(res);
        });
        let seq = q.seq;
        q.seq = q.seq.wrapping_add(1);
        q.jobs.push(QueuedJob { priority, seq, tall, cancel, run });
        self.cv.notify_one();
        rx
    }
}

fn pop_next_job(q: &mut PoolQueue) -> Option<QueuedJob> {
    let mut deferred = Vec::new();
    let mut chosen = None;
    while let Some(job) = q.jobs.pop() {
        if job.cancel.is_cancelled() {
            continue;
        }
        if job.tall && q.tall_busy {
            deferred.push(job);
            continue;
        }
        if job.tall {
            q.tall_busy = true;
        }
        chosen = Some(job);
        break;
    }
    for j in deferred {
        q.jobs.push(j);
    }
    chosen
}

static DECODE_POOL: LazyLock<Arc<DecodePool>> = LazyLock::new(|| {
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 4));
    DecodePool::spawn(workers, "kuroyomi-decode")
});

/// Runs CPU-heavy image/crop/panel/OCR work on the dedicated bounded priority worker pool.
pub async fn run_job<T: Send + 'static>(
    priority: Priority,
    cancel: CancelToken,
    tall: bool,
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let was_cancelled = cancel.clone();
    let rx = DECODE_POOL.submit(priority, cancel, tall, work);
    rx.await.unwrap_or_else(|_| {
        if was_cancelled.is_cancelled() {
            Err("cancelled".into())
        } else {
            Err("decode worker failed".into())
        }
    })
}

pub(crate) fn is_tall_estimate(byte_len: usize, dims: Option<(u32, u32)>) -> bool {
    if byte_len >= TALL_BYTES_THRESHOLD {
        return true;
    }
    if let Some((w, h)) = dims {
        return h > TALL_HEIGHT_THRESHOLD || u64::from(w) * u64::from(h) > TALL_PIXELS_THRESHOLD;
    }
    false
}

fn is_tall_bytes(bytes: &[u8]) -> bool {
    if bytes.len() >= TALL_BYTES_THRESHOLD {
        return true;
    }
    is_tall_estimate(bytes.len(), image_dimensions(bytes))
}

/// Decodes an image on the priority worker pool using caller-probed `dims` (avoids double header parse).
pub async fn decode_bytes_with_priority_and_dims(
    bytes: Vec<u8>,
    dims: Option<(u32, u32)>,
    priority: Priority,
    cancel: CancelToken,
    decode: impl FnOnce(DynamicImage) -> PictureData + Send + 'static,
) -> Result<Picture, String> {
    let tall = is_tall_estimate(bytes.len(), dims);
    let cancel_inner = cancel.clone();
    run_job(priority, cancel, tall, move || {
        let image = open(&bytes)?;
        drop(bytes);
        if cancel_inner.is_cancelled() {
            return Err("cancelled".into());
        }
        Ok(Arc::new(decode(image)))
    })
    .await
}

/// Decodes a cover/icon on the priority worker pool returning both `Picture` and auxiliary data.
pub(crate) async fn decode_cover_bytes_with_extra<R: Send + 'static>(
    bytes: Vec<u8>,
    cancel: CancelToken,
    decode: impl FnOnce(DynamicImage) -> Result<(Vec<DynamicImage>, R), String> + Send + 'static,
) -> Result<(Picture, R), String> {
    let tall = is_tall_bytes(&bytes);
    let cancel_inner = cancel.clone();
    run_job(Priority::Cover, cancel, tall, move || {
        let image = open(&bytes)?;
        drop(bytes);
        if cancel_inner.is_cancelled() {
            return Err("cancelled".into());
        }
        let (frames, extra) = decode(image)?;
        Ok((Arc::new(PictureData::from_bands(frames.into_iter().map(single_band).collect())), extra))
    })
    .await
}

pub async fn decode_cover_bytes_priority(
    bytes: Vec<u8>,
    cancel: CancelToken,
    decode: impl FnOnce(DynamicImage) -> Vec<DynamicImage> + Send + 'static,
) -> Result<Picture, String> {
    let tall = is_tall_bytes(&bytes);
    let cancel_inner = cancel.clone();
    run_job(Priority::Cover, cancel, tall, move || {
        let image = open(&bytes)?;
        drop(bytes);
        if cancel_inner.is_cancelled() {
            return Err("cancelled".into());
        }
        Ok(Arc::new(PictureData::from_bands(decode(image).into_iter().map(single_band).collect())))
    })
    .await
}

/// Returns true only for definitive corrupt/non-image decode errors (never transient, limit, or unsupported errors).
pub(crate) fn is_corrupt_image_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    !lower.contains("cancelled")
        && !lower.contains("decode queue busy")
        && !lower.contains("decode worker failed")
        && !lower.contains("image too large")
        && !lower.contains("unsupported")
        && !lower.contains("heif")
        && lower.starts_with("not an image")
}

pub(crate) fn open_image(bytes: &[u8]) -> Result<DynamicImage, String> {
    open(bytes)
}

// ---------------------------------------------------------------------------
// Header probing, AVIF `ispe` bounds check, EXIF orientation, ICC -> sRGB
// ---------------------------------------------------------------------------

/// Reads `(width, height)` from image headers without decoding pixels (supports AVIF `ispe` too).
pub fn image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if image::guess_format(bytes).is_ok_and(|f| f == image::ImageFormat::Avif) {
        return avif_ispe_dimensions(bytes);
    }
    let reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut reader = reader;
    reader.limits(decode_limits());
    reader.into_dimensions().ok()
}

/// Scans ISO BMFF container boxes for the largest `ispe` extent (rejecting bombs before rav1d allocates).
fn avif_ispe_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    fn walk(slice: &[u8], out: &mut Option<(u32, u32)>, depth: u8) {
        if depth > 8 {
            return;
        }
        let mut pos = 0usize;
        while pos + 8 <= slice.len() {
            let size32 = u32::from_be_bytes([slice[pos], slice[pos + 1], slice[pos + 2], slice[pos + 3]]);
            let kind = &slice[pos + 4..pos + 8];
            let (header, box_len) = if size32 == 1 {
                if slice.len() - pos < 16 {
                    break;
                }
                let ext = u64::from_be_bytes([
                    slice[pos + 8], slice[pos + 9], slice[pos + 10], slice[pos + 11],
                    slice[pos + 12], slice[pos + 13], slice[pos + 14], slice[pos + 15],
                ]);
                if ext < 16 {
                    break;
                }
                (16usize, ext.min((slice.len() - pos) as u64) as usize)
            } else if size32 == 0 {
                (8usize, slice.len() - pos)
            } else {
                let sz = size32 as usize;
                if sz < 8 || sz > slice.len() - pos {
                    break;
                }
                (8usize, sz)
            };
            let body = &slice[pos + header..pos + box_len];
            match kind {
                b"ispe" if body.len() >= 12 => {
                    let w = u32::from_be_bytes([body[4], body[5], body[6], body[7]]);
                    let h = u32::from_be_bytes([body[8], body[9], body[10], body[11]]);
                    if w > 0 && h > 0 {
                        let area = u64::from(w) * u64::from(h);
                        let cur_area = out.map_or(0, |(cw, ch)| u64::from(cw) * u64::from(ch));
                        if area > cur_area {
                            *out = Some((w, h));
                        }
                    }
                }
                b"meta" if body.len() > 4 => walk(&body[4..], out, depth + 1),
                b"stsd" if body.len() > 8 => walk(&body[8..], out, depth + 1),
                b"av01" if body.len() > 78 => walk(&body[78..], out, depth + 1),
                b"iprp" | b"ipco" | b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" => walk(body, out, depth + 1),
                _ => {}
            }
            pos += box_len;
        }
    }
    let mut best = None;
    walk(data, &mut best, 0);
    best
}

fn check_dimensions(w: u32, h: u32) -> Result<(), String> {
    let pixels = u64::from(w).saturating_mul(u64::from(h));
    if w == 0 || h == 0 {
        return Err("not an image (empty dimensions)".into());
    }
    if w > MAX_IMAGE_WIDTH || h > MAX_IMAGE_HEIGHT || pixels > MAX_IMAGE_PIXELS || pixels.saturating_mul(4) > MAX_IMAGE_ALLOC {
        return Err(format!("image too large ({w}x{h})"));
    }
    Ok(())
}

fn profile_is_srgb(profile: &moxcms::ColorProfile) -> bool {
    let check = |s: &str| {
        let lower = s.trim().to_ascii_lowercase();
        lower.contains("srgb") && !lower.contains("linear") && !lower.contains("scrgb")
    };
    match &profile.description {
        Some(moxcms::ProfileText::PlainString(s)) => check(s),
        Some(moxcms::ProfileText::Localizable(items)) => items.iter().any(|l| check(&l.value)),
        Some(moxcms::ProfileText::Description(d)) => check(&d.ascii_string) || check(&d.unicode_string),
        None => false,
    }
}

/// Applies embedded ICC profile to sRGB row-by-row (minimal extra allocation) for 8-bit formats.
/// Silently skips already-sRGB, unknown, or malformed profiles so decoding stays resilient.
fn apply_icc_to_srgb(img: &mut DynamicImage, icc: &[u8]) {
    if icc.len() < 128 {
        return;
    }
    let Ok(src) = moxcms::ColorProfile::new_from_slice(icc) else { return };
    if profile_is_srgb(&src) {
        return;
    }
    let dst = moxcms::ColorProfile::new_srgb();
    let opts = moxcms::TransformOptions::default();
    match (img, src.color_space) {
        (DynamicImage::ImageRgb8(buf), moxcms::DataColorSpace::Rgb) => {
            if let Ok(xform) = src.create_transform_8bit(moxcms::Layout::Rgb, &dst, moxcms::Layout::Rgb, opts) {
                let row_len = (buf.width() as usize) * 3;
                if row_len == 0 {
                    return;
                }
                let mut scratch = vec![0u8; row_len];
                for row in buf.as_mut().chunks_exact_mut(row_len) {
                    if xform.transform(row, &mut scratch).is_ok() {
                        row.copy_from_slice(&scratch);
                    }
                }
            }
        }
        (DynamicImage::ImageRgba8(buf), moxcms::DataColorSpace::Rgb) => {
            if let Ok(xform) = src.create_transform_8bit(moxcms::Layout::Rgba, &dst, moxcms::Layout::Rgba, opts) {
                let row_len = (buf.width() as usize) * 4;
                if row_len == 0 {
                    return;
                }
                let mut scratch = vec![0u8; row_len];
                for row in buf.as_mut().chunks_exact_mut(row_len) {
                    if xform.transform(row, &mut scratch).is_ok() {
                        row.copy_from_slice(&scratch);
                    }
                }
            }
        }
        (DynamicImage::ImageLuma8(buf), moxcms::DataColorSpace::Gray) => {
            if let Ok(xform) = src.create_transform_8bit(moxcms::Layout::Gray, &dst, moxcms::Layout::Rgb, opts) {
                let w = buf.width() as usize;
                if w == 0 {
                    return;
                }
                let mut scratch = vec![0u8; w * 3];
                for row in buf.as_mut().chunks_exact_mut(w) {
                    if xform.transform(row, &mut scratch).is_ok() {
                        for (dst_p, src_p) in row.iter_mut().zip(scratch.as_chunks::<3>().0) {
                            *dst_p = ((u16::from(src_p[0]) * 54 + u16::from(src_p[1]) * 183 + u16::from(src_p[2]) * 19) >> 8) as u8;
                        }
                    }
                }
            }
        }
        (DynamicImage::ImageLumaA8(buf), moxcms::DataColorSpace::Gray) => {
            if let Ok(xform) = src.create_transform_8bit(moxcms::Layout::GrayAlpha, &dst, moxcms::Layout::Rgba, opts) {
                let w = buf.width() as usize;
                if w == 0 {
                    return;
                }
                let mut scratch = vec![0u8; w * 4];
                for row in buf.as_mut().chunks_exact_mut(w * 2) {
                    if xform.transform(row, &mut scratch).is_ok() {
                        for (dst_p, src_p) in row.as_chunks_mut::<2>().0.iter_mut().zip(scratch.as_chunks::<4>().0) {
                            dst_p[0] = ((u16::from(src_p[0]) * 54 + u16::from(src_p[1]) * 183 + u16::from(src_p[2]) * 19) >> 8) as u8;
                            dst_p[1] = src_p[3];
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

fn open(bytes: &[u8]) -> Result<DynamicImage, String> {
    if image::guess_format(bytes).is_ok_and(|f| f == image::ImageFormat::Avif) {
        return avif(bytes);
    }
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("not an image ({e})"))?;
    reader.limits(decode_limits());
    let mut decoder = reader.into_decoder().map_err(|e| format!("not an image ({e})"))?;
    let (w, h) = decoder.dimensions();
    check_dimensions(w, h)?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let icc = decoder.icc_profile().ok().flatten();
    let mut img = DynamicImage::from_decoder(decoder).map_err(|e| format!("not an image ({e})"))?;
    if let Some(icc_bytes) = icc.as_deref() {
        apply_icc_to_srgb(&mut img, icc_bytes);
    }
    img.apply_orientation(orientation);
    Ok(img)
}

fn avif_has_avis_brand(bytes: &[u8]) -> bool {
    if bytes.len() < 16 || &bytes[4..8] != b"ftyp" {
        return false;
    }
    let box_len = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let end = if box_len == 0 {
        bytes.len()
    } else if box_len < 16 {
        return false;
    } else {
        box_len.min(bytes.len())
    };
    // Check major brand at 8..12, skip minor_version at 12..16, then check 4-byte compatible brands.
    if &bytes[8..12] == b"avis" {
        return true;
    }
    bytes[16..end].as_chunks::<4>().0.iter().any(|b| b == b"avis")
}

fn avif(bytes: &[u8]) -> Result<DynamicImage, String> {
    let (pre_w, pre_h) = avif_ispe_dimensions(bytes).ok_or_else(|| "not an image (AVIF missing ispe bounds)".to_string())?;
    check_dimensions(pre_w, pre_h)?;
    // Reject AVIF sequences whether `avis` is the major brand or a compatible brand in `ftyp`.
    if avif_has_avis_brand(bytes) {
        return Err("unsupported animated AVIF sequence".into());
    }
    use avif_decode::{Decoder, Image};
    let img = Decoder::from_avif(bytes).and_then(|d| d.to_image()).map_err(|e| format!("not an image ({e})"))?;
    let dim_u32 = |v: usize| u32::try_from(v).map_err(|_| "image too large (AVIF dimension overflow)".to_string());
    let out = match img {
        Image::Rgb8(i) => {
            let (w, h) = (dim_u32(i.width())?, dim_u32(i.height())?);
            check_dimensions(w, h)?;
            let buf: Vec<u8> = i.into_buf().into_iter().flat_map(|p| [p.r, p.g, p.b]).collect();
            image::RgbImage::from_raw(w, h, buf).map(DynamicImage::ImageRgb8)
        }
        Image::Rgba8(i) => {
            let (w, h) = (dim_u32(i.width())?, dim_u32(i.height())?);
            check_dimensions(w, h)?;
            let buf: Vec<u8> = i.into_buf().into_iter().flat_map(|p| [p.r, p.g, p.b, p.a]).collect();
            image::RgbaImage::from_raw(w, h, buf).map(DynamicImage::ImageRgba8)
        }
        Image::Gray8(i) => {
            let (w, h) = (dim_u32(i.width())?, dim_u32(i.height())?);
            check_dimensions(w, h)?;
            let buf: Vec<u8> = i.into_buf().into_iter().map(|p| p.value()).collect();
            image::GrayImage::from_raw(w, h, buf).map(DynamicImage::ImageLuma8)
        }
        Image::Rgb16(i) => {
            let (w, h) = (dim_u32(i.width())?, dim_u32(i.height())?);
            check_dimensions(w, h)?;
            let buf: Vec<u8> = i.into_buf().into_iter().flat_map(|p| [(p.r >> 8) as u8, (p.g >> 8) as u8, (p.b >> 8) as u8]).collect();
            image::RgbImage::from_raw(w, h, buf).map(DynamicImage::ImageRgb8)
        }
        Image::Rgba16(i) => {
            let (w, h) = (dim_u32(i.width())?, dim_u32(i.height())?);
            check_dimensions(w, h)?;
            let buf: Vec<u8> = i.into_buf().into_iter().flat_map(|p| [(p.r >> 8) as u8, (p.g >> 8) as u8, (p.b >> 8) as u8, (p.a >> 8) as u8]).collect();
            image::RgbaImage::from_raw(w, h, buf).map(DynamicImage::ImageRgba8)
        }
        Image::Gray16(i) => {
            let (w, h) = (dim_u32(i.width())?, dim_u32(i.height())?);
            check_dimensions(w, h)?;
            let buf: Vec<u8> = i.into_buf().into_iter().map(|p| (p.value() >> 8) as u8).collect();
            image::GrayImage::from_raw(w, h, buf).map(DynamicImage::ImageLuma8)
        }
    };
    out.ok_or_else(|| "not an image (AVIF size mismatch)".into())
}

// ---------------------------------------------------------------------------
// Linear-light rolling-window downscaler (box for <=0.5x, Lanczos3 for >0.5x)
// ---------------------------------------------------------------------------

static SRGB_TO_LIN: LazyLock<[f32; 256]> = LazyLock::new(|| {
    let mut lut = [0f32; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        let c = i as f32 / 255.0;
        *slot = if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) };
    }
    lut
});

#[inline]
fn linear_to_srgb_u8(v: f32) -> u8 {
    let c = v.clamp(0.0, 1.0);
    let s = if c <= 0.0031308 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    (s * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

#[inline]
fn sinc(x: f32) -> f32 {
    if x.abs() < 1e-5 {
        1.0
    } else {
        let px = std::f32::consts::PI * x;
        px.sin() / px
    }
}

#[inline]
fn lanczos3(x: f32) -> f32 {
    let ax = x.abs();
    if ax >= 3.0 { 0.0 } else { sinc(ax) * sinc(ax / 3.0) }
}

struct AxisTap {
    start: usize,
    weights: Vec<f32>,
}

fn build_taps(src_len: usize, dst_len: usize) -> Vec<AxisTap> {
    let ratio = src_len as f32 / dst_len.max(1) as f32;
    let use_box = ratio >= 2.0;
    let support = if use_box { ratio * 0.5 } else { 3.0 * ratio.max(1.0) };
    let mut taps = Vec::with_capacity(dst_len);
    for d in 0..dst_len {
        let center = (d as f32 + 0.5) * ratio - 0.5;
        let lo = (center - support).floor().max(0.0) as usize;
        let hi = (center + support).ceil().min(src_len.saturating_sub(1) as f32) as usize;
        let mut weights = Vec::with_capacity(hi - lo + 1);
        let mut sum = 0.0f32;
        if use_box {
            let win_lo = d as f32 * ratio;
            let win_hi = (d + 1) as f32 * ratio;
            for s in lo..=hi {
                let ov = (win_hi.min((s + 1) as f32) - win_lo.max(s as f32)).max(0.0);
                weights.push(ov);
                sum += ov;
            }
        } else {
            let scale = ratio.max(1.0);
            for s in lo..=hi {
                let w = lanczos3((s as f32 - center) / scale);
                weights.push(w);
                sum += w;
            }
        }
        if sum.abs() > 1e-6 {
            for w in &mut weights {
                *w /= sum;
            }
        } else if !weights.is_empty() {
            let mid = weights.len() / 2;
            weights.fill(0.0);
            weights[mid] = 1.0;
        }
        taps.push(AxisTap { start: lo, weights });
    }
    taps
}

/// Resamples a packed 8-bit buffer in linear light (premultiplied alpha when `has_alpha`)
/// using a rolling horizontal-row cache so memory stays tiny even on 20,000px webtoon strips.
fn resample_linear_8bit(src: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32, ch: usize, has_alpha: bool) -> Vec<u8> {
    let (sw, sh, dw, dh) = (src_w as usize, src_h as usize, dst_w as usize, dst_h as usize);
    let x_taps = build_taps(sw, dw);
    let y_taps = build_taps(sh, dh);
    let lut = &*SRGB_TO_LIN;
    let color_ch = if has_alpha { ch - 1 } else { ch };

    let mut row_cache: VecDeque<(usize, Vec<f32>)> = VecDeque::new();
    let horiz = |sy: usize| -> Vec<f32> {
        let mut line = vec![0.0f32; dw * ch];
        let row = &src[sy * sw * ch..(sy + 1) * sw * ch];
        for (dx, tap) in x_taps.iter().enumerate() {
            let mut acc = [0.0f32; 4];
            for (k, &w) in tap.weights.iter().enumerate() {
                let base = (tap.start + k) * ch;
                if has_alpha {
                    let a = row[base + color_ch] as f32 / 255.0;
                    for c in 0..color_ch {
                        acc[c] += lut[row[base + c] as usize] * a * w;
                    }
                    acc[color_ch] += a * w;
                } else {
                    for c in 0..color_ch {
                        acc[c] += lut[row[base + c] as usize] * w;
                    }
                }
            }
            let out_base = dx * ch;
            line[out_base..out_base + ch].copy_from_slice(&acc[..ch]);
        }
        line
    };

    let mut out = vec![0u8; dw * dh * ch];
    for (dy, yt) in y_taps.iter().enumerate() {
        let y_end = yt.start + yt.weights.len();
        // Drop rows that won't be needed again (y_taps are strictly monotonic).
        while let Some((ry, _)) = row_cache.front() {
            if *ry < yt.start {
                row_cache.pop_front();
            } else {
                break;
            }
        }
        let next_needed = row_cache.back().map_or(yt.start, |(ry, _)| ry + 1).max(yt.start);
        for sy in next_needed..y_end {
            row_cache.push_back((sy, horiz(sy)));
        }
        let first_cached = row_cache.front().map_or(0, |(ry, _)| *ry);
        let dst_row = &mut out[dy * dw * ch..(dy + 1) * dw * ch];
        for dx in 0..dw {
            let mut acc = [0.0f32; 4];
            for (k, &w) in yt.weights.iter().enumerate() {
                let sy = yt.start + k;
                let line = &row_cache[sy - first_cached].1;
                let base = dx * ch;
                for c in 0..ch {
                    acc[c] += line[base + c] * w;
                }
            }
            let out_base = dx * ch;
            if has_alpha {
                let a = acc[color_ch].clamp(0.0, 1.0);
                if a > 1e-5 {
                    for c in 0..color_ch {
                        dst_row[out_base + c] = linear_to_srgb_u8(acc[c] / a);
                    }
                }
                dst_row[out_base + color_ch] = (a * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
            } else {
                for c in 0..color_ch {
                    dst_row[out_base + c] = linear_to_srgb_u8(acc[c]);
                }
            }
        }
    }
    out
}

/// Downscales `img` to `(dst_w, dst_h)` in linear light with minimal working memory.
pub fn downscale_linear(img: DynamicImage, dst_w: u32, dst_h: u32) -> DynamicImage {
    let (sw, sh) = (img.width(), img.height());
    let (dw, dh) = (dst_w.max(1), dst_h.max(1));
    if sw == 0 || sh == 0 || (sw == dw && sh == dh) {
        return img;
    }
    if dw > sw || dh > sh {
        return img.resize_exact(dw, dh, FilterType::Triangle);
    }
    match img {
        DynamicImage::ImageLuma8(buf) => {
            let out = resample_linear_8bit(buf.as_raw(), sw, sh, dw, dh, 1, false);
            DynamicImage::ImageLuma8(image::GrayImage::from_raw(dw, dh, out).expect("size match"))
        }
        DynamicImage::ImageLumaA8(buf) => {
            let out = resample_linear_8bit(buf.as_raw(), sw, sh, dw, dh, 2, true);
            DynamicImage::ImageLumaA8(image::GrayAlphaImage::from_raw(dw, dh, out).expect("size match"))
        }
        DynamicImage::ImageRgb8(buf) => {
            let out = resample_linear_8bit(buf.as_raw(), sw, sh, dw, dh, 3, false);
            DynamicImage::ImageRgb8(image::RgbImage::from_raw(dw, dh, out).expect("size match"))
        }
        DynamicImage::ImageRgba8(buf) => {
            let out = resample_linear_8bit(buf.as_raw(), sw, sh, dw, dh, 4, true);
            DynamicImage::ImageRgba8(image::RgbaImage::from_raw(dw, dh, out).expect("size match"))
        }
        other => {
            let rgba = other.into_rgba8();
            let out = resample_linear_8bit(rgba.as_raw(), sw, sh, dw, dh, 4, true);
            DynamicImage::ImageRgba8(image::RgbaImage::from_raw(dw, dh, out).expect("size match"))
        }
    }
}

fn fit_linear(img: DynamicImage, max_w: u32, max_h: u32) -> DynamicImage {
    let (w, h) = (img.width(), img.height());
    if w <= max_w && h <= max_h {
        return img;
    }
    let scale = (max_w as f64 / w.max(1) as f64).min(max_h as f64 / h.max(1) as f64).min(1.0);
    let nw = ((w as f64 * scale).round() as u32).clamp(1, max_w.max(1));
    let nh = ((h as f64 * scale).round() as u32).clamp(1, max_h.max(1));
    downscale_linear(img, nw, nh)
}

pub fn fill(w: u32, h: u32) -> impl FnOnce(DynamicImage) -> Vec<DynamicImage> + Send + 'static {
    move |img| {
        if w == 0 || h == 0 || img.width() == 0 || img.height() == 0 {
            return vec![img];
        }
        let scale = (w as f64 / img.width() as f64).max(h as f64 / img.height() as f64);
        let sw = (img.width() as f64 * scale).ceil().min(MAX_TILE_DIM as f64) as u32;
        let sh = (img.height() as f64 * scale).ceil().min(MAX_TILE_DIM as f64) as u32;
        let scaled = if scale < 1.0 {
            downscale_linear(img, sw.max(w), sh.max(h))
        } else {
            img.resize_exact(sw.max(w), sh.max(h), FilterType::Triangle)
        };
        let cw = w.min(scaled.width());
        let ch = h.min(scaled.height());
        vec![scaled.crop_imm((scaled.width() - cw) / 2, (scaled.height() - ch) / 2, cw, ch)]
    }
}

pub fn fit(w: u32, h: u32) -> impl FnOnce(DynamicImage) -> Vec<DynamicImage> + Send + 'static {
    move |img| vec![fit_linear(img, w, h)]
}

/// Optional pixel filter applied during page decode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    None,
    Grayscale,
    Invert,
}

impl Filter {
    pub fn from_pref(s: &str) -> Self {
        match s {
            "grayscale" => Filter::Grayscale,
            "invert" => Filter::Invert,
            _ => Filter::None,
        }
    }
}

fn apply_filter(mut img: DynamicImage, filter: Filter) -> DynamicImage {
    match filter {
        Filter::None => img,
        // Keep grayscale compact as `L8` internally until final GPUI BGRA8 upload.
        Filter::Grayscale => DynamicImage::ImageLuma8(img.into_luma8()),
        Filter::Invert => {
            img.invert();
            img
        }
    }
}

// ---------------------------------------------------------------------------
// Zero-copy multi-point 1px-dense border cropper
// ---------------------------------------------------------------------------

#[inline]
fn rgb_luma(r: u8, g: u8, b: u8) -> u8 {
    ((u16::from(r) * 77 + u16::from(g) * 150 + u16::from(b) * 29) >> 8) as u8
}

#[inline]
fn pixel_luma_alpha(img: &DynamicImage, x: u32, y: u32) -> (u8, u8) {
    match img {
        DynamicImage::ImageLuma8(b) => (b.get_pixel(x, y)[0], 255),
        DynamicImage::ImageLumaA8(b) => {
            let p = b.get_pixel(x, y);
            (p[0], p[1])
        }
        DynamicImage::ImageRgb8(b) => {
            let p = b.get_pixel(x, y);
            (rgb_luma(p[0], p[1], p[2]), 255)
        }
        DynamicImage::ImageRgba8(b) => {
            let p = b.get_pixel(x, y);
            (rgb_luma(p[0], p[1], p[2]), p[3])
        }
        other => {
            let p = other.get_pixel(x, y);
            (rgb_luma(p[0], p[1], p[2]), p[3])
        }
    }
}

/// Computes the trimmed border rect without copying the image buffer.
/// Samples 8 border points (corners + edge midpoints) and performs 1px-dense edge scans.
pub fn crop_borders_rect(img: &DynamicImage) -> Option<(u32, u32, u32, u32)> {
    let (w, h) = img.dimensions();
    if w < 16 || h < 16 {
        return None;
    }
    let samples = [
        (0, 0),
        (w - 1, 0),
        (0, h - 1),
        (w - 1, h - 1),
        (w / 2, 0),
        (w / 2, h - 1),
        (0, h / 2),
        (w - 1, h / 2),
    ];
    let sample_vals: Vec<(u8, u8)> = samples.into_iter().map(|(x, y)| pixel_luma_alpha(img, x, y)).collect();
    // Skip transparent borders cleanly so translucent foreground glows/empty pages aren't mis-cropped.
    let alpha_border = sample_vals.iter().filter(|&&(_, a)| a < 200).count() >= 5;
    if alpha_border {
        return None;
    }
    let mut lumas: Vec<u8> = sample_vals.into_iter().map(|(l, _)| l).collect();
    lumas.sort_unstable();
    let bg = lumas[lumas.len() / 2];
    if !(bg >= 230 || bg <= 28) {
        return None;
    }
    let agree = lumas.iter().filter(|&&l| (i32::from(l) - i32::from(bg)).abs() <= 20).count();
    if agree < 5 {
        return None;
    }

    let is_border = |x: u32, y: u32| -> bool {
        let (luma, alpha) = pixel_luma_alpha(img, x, y);
        alpha >= 200 && (i32::from(luma) - i32::from(bg)).abs() <= 20
    };
    let row_uniform = |y: u32| -> bool {
        for x in 0..w {
            if !is_border(x, y) {
                return false;
            }
        }
        true
    };
    let col_uniform = |x: u32, y0: u32, y1: u32| -> bool {
        for y in y0..y1 {
            if !is_border(x, y) {
                return false;
            }
        }
        true
    };

    let max_y = h / 4;
    let max_x = w / 4;
    let mut top = 0u32;
    while top < max_y && row_uniform(top) {
        top += 1;
    }
    // An all-white or all-black blank page must stay uncropped (never trim to its middle 50%!).
    if top == max_y && (max_y..h).all(row_uniform) {
        return None;
    }
    let mut bottom = h;
    while bottom > h - max_y && bottom > top + 8 && row_uniform(bottom - 1) {
        bottom -= 1;
    }
    let mut left = 0u32;
    while left < max_x && col_uniform(left, top, bottom) {
        left += 1;
    }
    let mut right = w;
    while right > w - max_x && right > left + 8 && col_uniform(right - 1, top, bottom) {
        right -= 1;
    }
    let (cw, ch) = (right.saturating_sub(left), bottom.saturating_sub(top));
    if (top == 0 && left == 0 && right == w && bottom == h) || cw < w / 2 || ch < h / 2 {
        return None;
    }
    Some((left, top, cw, ch))
}

/// Trims near-uniform white or black outer borders from a page without cloning the whole image first.
pub fn crop_borders(img: DynamicImage) -> DynamicImage {
    match crop_borders_rect(&img) {
        Some((x, y, w, h)) => img.crop_imm(x, y, w, h),
        None => img,
    }
}

/// Returns true when rotating a landscape spread 90° clockwise fills more of `(vw, vh)`.
pub fn should_rotate_wide((w, h): (u32, u32), (vw, vh): (f32, f32)) -> bool {
    if w <= h || w == 0 || h == 0 || vw <= 0. || vh <= 0. {
        return false;
    }
    let normal = (vw / w as f32).min(vh / h as f32);
    let rotated = (vw / h as f32).min(vh / w as f32);
    rotated > normal * 1.02
}

// ---------------------------------------------------------------------------
// 2D Texture-safe tiling and page transform builders
// ---------------------------------------------------------------------------

fn single_band(img: DynamicImage) -> TileBand {
    let dim = max_tile_dim();
    tile_band(img, dim, dim)
}

/// Returns true if `img` has no transparent pixels, so interior tiles can safely share a 1px gutter texel.
fn is_opaque_image(img: &DynamicImage) -> bool {
    match img {
        DynamicImage::ImageLuma8(_) | DynamicImage::ImageRgb8(_) | DynamicImage::ImageRgb16(_) | DynamicImage::ImageRgb32F(_) => true,
        DynamicImage::ImageLumaA8(buf) => buf.as_raw().as_chunks::<2>().0.iter().all(|p| p[1] == 255),
        DynamicImage::ImageRgba8(buf) => buf.as_raw().as_chunks::<4>().0.iter().all(|p| p[3] == 255),
        DynamicImage::ImageLumaA16(buf) => buf.as_raw().as_chunks::<2>().0.iter().all(|p| p[1] == u16::MAX),
        DynamicImage::ImageRgba16(buf) => buf.as_raw().as_chunks::<4>().0.iter().all(|p| p[3] == u16::MAX),
        _ => !img.color().has_alpha(),
    }
}

/// Splits `img` into a 2D row-major grid of tiles each `<= tile_w × tile_h`.
/// Opaque multi-tile images include a 1px shared gutter texel on interior right/bottom seams
/// while keeping every texture strictly within `tile_w × tile_h`.
pub fn tile_band(img: DynamicImage, tile_w: u32, tile_h: u32) -> TileBand {
    let (w, h) = (img.width(), img.height());
    let tw = tile_w.max(1);
    let th = tile_h.max(1);
    if w <= tw && h <= th {
        return TileBand {
            tiles: vec![to_render(img)],
            rects: vec![TileRect { x: 0, y: 0, w, h, tex_w: w, tex_h: h }],
            cols: 1,
            width: w,
            height: h,
        };
    }
    let overlap = u32::from(is_opaque_image(&img));
    let step_w = if w > tw && tw > 1 { tw - overlap } else { tw };
    let step_h = if h > th && th > 1 { th - overlap } else { th };
    let mut tiles = Vec::new();
    let mut rects = Vec::new();
    let mut cols = 0usize;
    let mut y = 0u32;
    while y < h {
        let ch = step_h.min(h - y);
        let pad_b = if y + ch < h { overlap } else { 0 };
        let tex_h = ch + pad_b;
        let mut x = 0u32;
        let mut row_cols = 0usize;
        while x < w {
            let cw = step_w.min(w - x);
            let pad_r = if x + cw < w { overlap } else { 0 };
            let tex_w = cw + pad_r;
            tiles.push(to_render(img.crop_imm(x, y, tex_w, tex_h)));
            rects.push(TileRect { x, y, w: cw, h: ch, tex_w, tex_h });
            x += cw;
            row_cols += 1;
        }
        if cols == 0 {
            cols = row_cols;
        }
        y += ch;
    }
    TileBand { tiles, rects, cols: cols.max(1), width: w, height: h }
}

/// Paged decode transform returning a 2D-tiled `PictureData`.
pub fn fit_transformed_tiled(
    w: u32,
    h: u32,
    filter: Filter,
    crop: bool,
    split_half: Option<bool>,
    rotate_wide: bool,
) -> impl FnOnce(DynamicImage) -> PictureData + Send + 'static {
    let dim = max_tile_dim();
    move |mut img| {
        if crop {
            img = crop_borders(img);
        }
        if let Some(left_half) = split_half
            && img.width() > img.height()
        {
            let half = img.width() / 2;
            let x = if left_half { 0 } else { half };
            let cw = if left_half { half } else { img.width() - half };
            img = img.crop_imm(x, 0, cw.max(1), img.height());
        } else if rotate_wide && should_rotate_wide((img.width(), img.height()), (w as f32, h as f32)) {
            img = img.rotate90();
        }
        let img = fit_linear(img, w.max(1), h.max(1));
        let img = apply_filter(img, filter);
        PictureData::from_bands(vec![tile_band(img, dim, dim)])
    }
}

/// Vertical strip decode transform returning 2D-tiled `PictureData` bands (supports odd-width `split_wide`).
#[allow(clippy::too_many_arguments)]
pub fn fit_width_tiled(
    w: u32,
    filter: Filter,
    crop: bool,
    split_tall: bool,
    split_wide: bool,
    rtl: bool,
    rotate_wide: bool,
    viewport: (f32, f32),
    tile_cap: u32,
) -> impl FnOnce(DynamicImage) -> PictureData + Send + 'static {
    move |mut img| {
        if crop {
            img = crop_borders(img);
        }
        let pieces: Vec<DynamicImage> = if split_wide && img.width() > img.height() {
            let half = img.width() / 2;
            let left = img.crop_imm(0, 0, half.max(1), img.height());
            let right = img.crop_imm(half, 0, (img.width() - half).max(1), img.height());
            if rtl { vec![right, left] } else { vec![left, right] }
        } else if rotate_wide && should_rotate_wide((img.width(), img.height()), viewport) {
            vec![img.rotate90()]
        } else {
            vec![img]
        };
        let tile_w = tile_cap.clamp(256, MAX_TILE_DIM);
        let tile_h = if split_tall { SPLIT_TALL_H.min(tile_w) } else { tile_w };
        let bands = pieces
            .into_iter()
            .map(|piece| {
                let fitted = fit_linear(piece, w.max(1), u32::MAX);
                let filtered = apply_filter(fitted, filter);
                tile_band(filtered, tile_w, tile_h)
            })
            .collect();
        PictureData::from_bands(bands)
    }
}

/// Builds a small blurred copy for the series header backdrop.
/// Note: `RenderImage` stores **BGRA8** pixels; `thumbnail` and `blur` act identically on all
/// 4 channels independently, so byte order stays BGRA8 with no redundant R/B swap.
pub fn blurred(picture: &RenderImage) -> Option<Arc<RenderImage>> {
    let size = picture.size(0);
    let (w, h) = (size.width.0.max(0) as u32, size.height.0.max(0) as u32);
    if w == 0 || h == 0 || w > MAX_BLUR_DIM || h > MAX_BLUR_DIM {
        return None;
    }
    let bgra = image::RgbaImage::from_raw(w, h, picture.as_bytes(0)?.to_vec())?;
    let scale = (240.0 / w as f32).min(360.0 / h as f32).min(1.0);
    let tw = ((w as f32 * scale).round() as u32).clamp(1, 240);
    let th = ((h as f32 * scale).round() as u32).clamp(1, 360);
    let small = image::imageops::thumbnail(&bgra, tw, th);
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(image::imageops::blur(&small, 1.2))])))
}

/// GPUI uploads tightly packed BGRA8 frames as-is.
fn to_render(img: DynamicImage) -> Arc<RenderImage> {
    let mut bgra = img.into_rgba8();
    for px in bgra.pixels_mut() {
        px.0.swap(0, 2);
    }
    Arc::new(RenderImage::new(vec![image::Frame::new(bgra)]))
}

/// Detects normalized `[x, y, w, h]` comic/manhwa panel boxes in reading order using white/black gutter projection.
pub fn detect_panels(img: &DynamicImage, rtl: bool) -> Vec<[f32; 4]> {
    let owned_gray;
    let gray = match img {
        DynamicImage::ImageLuma8(g) => g,
        other => {
            owned_gray = other.to_luma8();
            &owned_gray
        }
    };
    let (w, h) = (gray.width(), gray.height());
    if w < 64 || h < 64 {
        return vec![[0., 0., 1., 1.]];
    }
    let step = (w.max(h) / 360).max(1);
    let mut border_samples = [
        gray.get_pixel(2, 2)[0],
        gray.get_pixel(w - 3, 2)[0],
        gray.get_pixel(2, h - 3)[0],
        gray.get_pixel(w - 3, h - 3)[0],
        gray.get_pixel(w / 2, 2)[0],
        gray.get_pixel(w / 2, h - 3)[0],
        gray.get_pixel(2, h / 2)[0],
        gray.get_pixel(w - 3, h / 2)[0],
    ];
    // Cluster dark vs light border samples so 2 white + 2 black corners never average to mid-gray (127).
    let light_vals: Vec<u16> = border_samples.iter().copied().filter(|&v| v >= 192).map(u16::from).collect();
    let dark_vals: Vec<u16> = border_samples.iter().copied().filter(|&v| v <= 64).map(u16::from).collect();
    let bg_luma = if light_vals.len() >= dark_vals.len() && !light_vals.is_empty() {
        light_vals.iter().sum::<u16>() / light_vals.len() as u16
    } else if !dark_vals.is_empty() {
        dark_vals.iter().sum::<u16>() / dark_vals.len() as u16
    } else {
        border_samples.sort_unstable();
        u16::from(border_samples[border_samples.len() / 2])
    };
    let is_gutter = |x: u32, y: u32| -> bool {
        (i16::from(gray.get_pixel(x, y)[0]) - bg_luma as i16).abs() <= 18
    };
    let find_runs = |len: u32, min_span: u32, check: &dyn Fn(u32) -> bool| -> Vec<(u32, u32)> {
        let mut runs = Vec::new();
        let mut start: Option<u32> = None;
        let mut pos = 0;
        while pos < len {
            let gutter = check(pos);
            if !gutter && start.is_none() {
                start = Some(pos);
            } else if gutter && let Some(s) = start.take() && pos - s >= min_span {
                runs.push((s, pos));
            }
            pos += step;
        }
        if let Some(s) = start && len - s >= min_span {
            runs.push((s, len));
        }
        runs
    };

    let row_is_gutter = |y: u32| -> bool {
        let mut x = 0;
        let mut total = 0u32;
        let mut gut = 0u32;
        while x < w {
            total += 1;
            if is_gutter(x, y) {
                gut += 1;
            }
            x += step;
        }
        gut * 100 >= total * 97
    };
    let min_h = (h / 14).max(16);
    let min_w = (w / 10).max(16);
    let rows = find_runs(h, min_h, &row_is_gutter);
    let mut panels = Vec::new();
    for (y0, y1) in rows {
        let col_is_gutter = |x: u32| -> bool {
            let mut y = y0;
            let mut total = 0u32;
            let mut gut = 0u32;
            while y < y1 {
                total += 1;
                if is_gutter(x, y) {
                    gut += 1;
                }
                y += step;
            }
            gut * 100 >= total * 97
        };
        let mut cols = find_runs(w, min_w, &col_is_gutter);
        if rtl {
            cols.reverse();
        }
        if cols.is_empty() {
            panels.push([0., y0 as f32 / h as f32, 1., (y1 - y0) as f32 / h as f32]);
        } else {
            for (x0, x1) in cols {
                panels.push([
                    x0 as f32 / w as f32,
                    y0 as f32 / h as f32,
                    (x1 - x0) as f32 / w as f32,
                    (y1 - y0) as f32 / h as f32,
                ]);
            }
        }
    }
    if panels.len() <= 1 {
        vec![[0., 0., 1., 1.]]
    } else {
        panels
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn red(w: u32, h: u32) -> DynamicImage {
        DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(w, h, image::Rgba([255, 0, 0, 255])))
    }

    fn solid(w: u32, h: u32) -> Picture {
        Arc::new(PictureData::single(to_render(red(w, h))))
    }

    #[test]
    fn avif_covers_decode() {
        let bytes = include_bytes!("../testdata/red.avif");
        assert_eq!(image_dimensions(bytes), Some((16, 24)));
        let img = open(bytes).unwrap().to_rgba8();
        assert_eq!(img.dimensions(), (16, 24));
        let p = img.get_pixel(8, 12);
        assert!(p[0] > 200 && p[1] < 60 && p[2] < 60 && p[3] == 255, "{p:?}");
    }

    #[test]
    fn avif_bomb_ispe_is_rejected_before_allocating() {
        // Minimal ftyp + meta/iprp/ipco/ispe claiming 60000x60000.
        fn mk_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
            let mut b = Vec::with_capacity(8 + body.len());
            b.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
            b.extend_from_slice(kind);
            b.extend_from_slice(body);
            b
        }
        let mut ispe = vec![0u8; 12]; // version/flags + w + h
        ispe[4..8].copy_from_slice(&60_000u32.to_be_bytes());
        ispe[8..12].copy_from_slice(&60_000u32.to_be_bytes());
        let ipco = mk_box(b"ipco", &mk_box(b"ispe", &ispe));
        let iprp = mk_box(b"iprp", &ipco);
        let mut meta_body = vec![0u8; 4]; // FullBox version/flags
        meta_body.extend_from_slice(&iprp);
        let meta = mk_box(b"meta", &meta_body);
        assert_eq!(avif_ispe_dimensions(&meta), Some((60_000, 60_000)));
        assert!(check_dimensions(60_000, 60_000).is_err());
    }

    #[test]
    fn split_pools_enforce_independent_o1_lru_budgets() {
        let one = 10 * 10 * 4;
        let mut c = ImageCache::new_split(2 * one, 2 * one, one);
        assert!(c.insert("p1".into(), solid(10, 10)).is_empty());
        assert!(c.insert("p2".into(), solid(10, 10)).is_empty());
        assert!(c.insert_cover_at("c1".into(), solid(10, 10), 1).is_empty());
        assert!(c.insert_cover_at("c2".into(), solid(10, 10), 1).is_empty());
        assert!(c.insert_icon("i1".into(), solid(10, 10)).is_empty());

        // Inserting into icons evicts oldest icon without touching covers or pages.
        let ev_i = c.insert_icon("i2".into(), solid(10, 10));
        assert_eq!(ev_i.len(), 1);
        assert!(c.get_icon("i1").is_none() && c.get_icon("i2").is_some());
        assert!(c.contains("p1") && c.contains("p2"));
        assert!(c.peek_cover("c1").is_some() && c.peek_cover("c2").is_some());

        // Accessing p1 moves it to MRU so inserting p3 evicts p2.
        c.get("p1");
        let ev_p = c.insert("p3".into(), solid(10, 10));
        assert_eq!(ev_p.len(), 1);
        assert!(c.contains("p1") && !c.contains("p2") && c.contains("p3"));
        assert_eq!(c.used_bytes(), 2 * one);
        assert_eq!(c.cover_used_bytes(), 2 * one);
        assert_eq!(c.icon_used_bytes(), one);
        assert_eq!(c.total_used_bytes(), 5 * one);
    }

    #[test]
    fn an_oversized_picture_is_kept_alone() {
        let mut c = ImageCache::new(100);
        c.insert("small".into(), solid(2, 2));
        let evicted = c.insert("big".into(), solid(50, 50));
        assert_eq!(evicted.len(), 1);
        assert!(c.contains("big"));
    }

    #[test]
    fn reinserting_a_key_replaces_it() {
        let mut c = ImageCache::new(1 << 20);
        c.insert("a".into(), solid(10, 10));
        let old = c.insert("a".into(), solid(20, 20));
        assert_eq!(old.len(), 1);
        assert_eq!(c.used_bytes(), 20 * 20 * 4);

        // Re-inserting the exact same Picture Arc must not emit live tiles for drop_images.
        let shared = solid(12, 12);
        assert!(c.insert("same".into(), shared.clone()).is_empty());
        assert!(c.insert("same".into(), shared).is_empty());
        assert!(c.contains("same"));
    }

    #[test]
    fn avif_sequence_brand_detection_checks_major_and_compatible_brands() {
        let mut ftyp = Vec::new();
        ftyp.extend_from_slice(&24u32.to_be_bytes());
        ftyp.extend_from_slice(b"ftypmif1");
        ftyp.extend_from_slice(&0u32.to_be_bytes());
        ftyp.extend_from_slice(b"avifavis");
        assert!(avif_has_avis_brand(&ftyp));
        ftyp[20..24].copy_from_slice(b"miaf");
        assert!(!avif_has_avis_brand(&ftyp));
    }

    #[test]
    fn corrupt_image_error_excludes_limits_unsupported_and_transient_errors() {
        assert!(is_corrupt_image_error("not an image (invalid PNG)"));
        assert!(!is_corrupt_image_error("cancelled"));
        assert!(!is_corrupt_image_error("decode queue busy"));
        assert!(!is_corrupt_image_error("decode worker failed"));
        assert!(!is_corrupt_image_error("image too large (20000x20000)"));
        assert!(!is_corrupt_image_error("unsupported animated AVIF sequence"));
    }

    #[test]
    fn decode_helpers_size_and_convert() {
        let t: Picture = Arc::new(PictureData::from_bands(fill(336, 504)(red(1000, 1500)).into_iter().map(single_band).collect()));
        assert_eq!(picture_size(&t), (336, 504));
        assert_eq!(&t.first().unwrap().as_bytes(0).unwrap()[..4], &[0, 0, 255, 255]); // red in BGRA
        assert_eq!(fit(800, 800)(red(1000, 1500))[0].height(), 800);
        assert_eq!(fit(4000, 4000)(red(1000, 1500))[0].width(), 1000); // never upscaled
    }

    #[test]
    fn long_and_wide_images_are_tiled_in_2d_and_preserve_odd_widths() {
        let strip = fit_width_tiled(720, Filter::None, false, false, false, false, false, (1280., 800.), MAX_TILE_DIM)(red(800, 10_000));
        assert_eq!(strip.width, 720);
        assert_eq!(strip.height, 9000);
        assert_eq!(strip.bands.len(), 1);
        assert!(strip.bands[0].tiles.iter().all(|t| t.size(0).width.0 as u32 == 720 && t.size(0).height.0 as u32 <= MAX_TILE_DIM));

        // 2D tiling splits a wide+tall canvas across both axes with 1px opaque gutter overlap.
        let wide_tall = tile_band(red(900, 700), 400, 400);
        assert_eq!(wide_tall.cols, 3);
        assert_eq!(wide_tall.tiles.len(), 6);
        assert_eq!(wide_tall.rects.len(), 6);
        assert_eq!(wide_tall.rects[0], TileRect { x: 0, y: 0, w: 399, h: 399, tex_w: 400, tex_h: 400 });
        assert_eq!(wide_tall.rects[5], TileRect { x: 798, y: 399, w: 102, h: 301, tex_w: 102, tex_h: 301 });
        assert!(wide_tall.tiles.iter().all(|t| t.size(0).width.0 as u32 <= 400 && t.size(0).height.0 as u32 <= 400));
        let p = Arc::new(PictureData::from_bands(vec![wide_tall]));
        assert_eq!(picture_size(&p), (900, 700));

        // Transparent multi-tile images skip the 1px overlap so alpha pixels never double-blend.
        let clear = DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(900, 700, image::Rgba([0, 0, 0, 128])));
        let clear_band = tile_band(clear, 400, 400);
        assert_eq!(clear_band.cols, 3);
        assert_eq!(clear_band.rects[0], TileRect { x: 0, y: 0, w: 400, h: 400, tex_w: 400, tex_h: 400 });
        assert_eq!(clear_band.rects[5], TileRect { x: 800, y: 400, w: 100, h: 300, tex_w: 100, tex_h: 300 });

        // Odd-width vertical split_wide yields halves 100 and 101 -> picture_size reports true max width 101!
        let odd_split = fit_width_tiled(500, Filter::None, false, false, true, false, false, (1280., 800.), MAX_TILE_DIM)(red(201, 100));
        assert_eq!(odd_split.bands.len(), 2);
        assert_eq!((odd_split.bands[0].width, odd_split.bands[1].width), (100, 101));
        assert_eq!((odd_split.width, odd_split.height), (101, 200));

        // split_tall caps texture height at 1536 while keeping exact logical coverage (4001 = 1535 + 1535 + 931).
        let split = fit_width_tiled(100, Filter::None, false, true, false, false, false, (1280., 800.), MAX_TILE_DIM)(red(100, 4001));
        let heights: Vec<u32> = split.bands[0].tiles.iter().map(|t| t.size(0).height.0 as u32).collect();
        let logical: Vec<u32> = split.bands[0].rects.iter().map(|r| r.h).collect();
        assert_eq!(heights, [1536, 1536, 931]);
        assert_eq!(logical, [1535, 1535, 931]);
        assert_eq!(logical.iter().sum::<u32>(), 4001);

        // Vertical rotate_wide respects viewport orientation.
        let rot_land = fit_width_tiled(400, Filter::None, false, false, false, false, true, (1600., 900.), MAX_TILE_DIM)(red(800, 400));
        assert!(rot_land.width > rot_land.height, "landscape viewport keeps wide spread unrotated");
        let rot_port = fit_width_tiled(400, Filter::None, false, false, false, false, true, (600., 1200.), MAX_TILE_DIM)(red(800, 400));
        assert!(rot_port.height > rot_port.width, "portrait viewport rotates wide spread");
    }

    #[test]
    fn linear_downscale_preserves_mid_gray_energy_on_checkerboard() {
        // Alternating black/white pixels average to 0.5 linear (~188 sRGB), NOT ~128 sRGB!
        let mut cb = image::RgbImage::new(4, 4);
        for y in 0..4 {
            for x in 0..4 {
                let v = if (x + y) % 2 == 0 { 0 } else { 255 };
                cb.put_pixel(x, y, image::Rgb([v, v, v]));
            }
        }
        let small = downscale_linear(DynamicImage::ImageRgb8(cb), 2, 2).into_rgb8();
        let px = small.get_pixel(0, 0)[0];
        assert!((180..=195).contains(&px), "expected linear-light ~188 sRGB, got {px}");
    }

    #[test]
    fn image_filters_keep_grayscale_compact_and_invert_in_place() {
        let gray = apply_filter(red(4, 4), Filter::Grayscale);
        assert!(matches!(gray, DynamicImage::ImageLuma8(_)));
        let inv = apply_filter(red(4, 4), Filter::Invert).to_rgba8();
        let ip = inv.get_pixel(0, 0);
        assert_eq!((ip[0], ip[1], ip[2]), (0, 255, 255));
    }

    #[test]
    fn crop_borders_uses_multipoint_and_dense_scan_without_clipping_thin_lines() {
        let mut clean = image::RgbaImage::from_pixel(100, 100, image::Rgba([255, 255, 255, 255]));
        for y in 12..88 {
            for x in 10..90 {
                clean.put_pixel(x, y, image::Rgba([20, 30, 40, 255]));
            }
        }
        let cropped = crop_borders(DynamicImage::ImageRgba8(clean.clone()));
        assert_eq!((cropped.width(), cropped.height()), (80, 76));

        // Stray dark pixel at (0,0): multipoint median still detects white border (trims clean right/bottom),
        // while 0-miss strict scan preserves row 0 / col 0 so 1px ink is never clipped.
        clean.put_pixel(0, 0, image::Rgba([0, 0, 0, 255]));
        let speck = crop_borders(DynamicImage::ImageRgba8(clean));
        assert_eq!((speck.width(), speck.height()), (90, 88));

        // A 1px black horizontal line at y=5 inside white margin MUST stop top cropping immediately.
        let mut lined = image::RgbImage::from_pixel(100, 200, image::Rgb([255, 255, 255]));
        for x in 20..80 {
            lined.put_pixel(x, 5, image::Rgb([0, 0, 0]));
        }
        for y in 40..160 {
            for x in 10..90 {
                lined.put_pixel(x, y, image::Rgb([30, 30, 30]));
            }
        }
        let rect = crop_borders_rect(&DynamicImage::ImageRgb8(lined)).unwrap();
        assert!(rect.1 <= 5, "1px line at y=5 must not be clipped, got top={}", rect.1);
    }

    #[test]
    fn split_wide_and_rotate_wide_honor_orientation_and_rtl() {
        assert!(should_rotate_wide((2000, 1000), (800., 1200.)));
        assert!(!should_rotate_wide((2000, 1000), (1600., 900.)));
        let rot = fit_transformed_tiled(800, 1200, Filter::None, false, None, true)(red(1000, 500));
        assert!(rot.height > rot.width);

        let left = fit_transformed_tiled(500, 500, Filter::None, false, Some(true), false)(red(200, 100));
        let right = fit_transformed_tiled(500, 500, Filter::None, false, Some(false), false)(red(200, 100));
        assert_eq!(left.width, 100);
        assert_eq!(right.width, 100);

        let mut split_src = image::RgbaImage::new(200, 100);
        for y in 0..100 {
            for x in 0..100 {
                split_src.put_pixel(x, y, image::Rgba([255, 0, 0, 255]));
                split_src.put_pixel(x + 100, y, image::Rgba([0, 0, 255, 255]));
            }
        }
        let ltr = fit_width_tiled(100, Filter::None, false, false, true, false, false, (1280., 800.), MAX_TILE_DIM)(DynamicImage::ImageRgba8(split_src.clone()));
        assert_eq!(ltr.bands.len(), 2);
        assert_eq!(ltr.bands[0].tiles[0].as_bytes(0).unwrap()[2], 255); // R in BGRA
        assert_eq!(ltr.bands[1].tiles[0].as_bytes(0).unwrap()[0], 255); // B in BGRA
        let rtl = fit_width_tiled(100, Filter::None, false, false, true, true, false, (1280., 800.), MAX_TILE_DIM)(DynamicImage::ImageRgba8(split_src));
        assert_eq!(rtl.bands[0].tiles[0].as_bytes(0).unwrap()[0], 255); // B first in RTL
        assert_eq!(rtl.bands[1].tiles[0].as_bytes(0).unwrap()[2], 255);
    }

    #[test]
    fn icons_are_never_evicted_by_covers() {
        let mut cache = ImageCache::new(100);
        let mk = |w: u32, h: u32| -> Picture {
            let img = image::RgbaImage::new(w, h);
            Arc::new(PictureData::single(Arc::new(gpui::RenderImage::new(vec![image::Frame::new(img)]))))
        };
        cache.insert_icon("icon:src1".into(), mk(4, 4));
        cache.insert("cover:1".into(), mk(16, 16));
        cache.insert("cover:2".into(), mk(16, 16));
        assert!(cache.get_icon("icon:src1").is_some());
        assert!(cache.peek("cover:1").is_none());
        assert!(cache.peek("cover:2").is_some());
        let dropped = cache.clear();
        assert_eq!(dropped.len(), 2);
        assert!(cache.get_icon("icon:src1").is_none());
    }

    #[test]
    fn misses_and_fresh_peeks_do_not_mutate_tick() {
        let mut c = ImageCache::new(1 << 20);
        assert!(c.get("missing").is_none());
        assert_eq!(c.tick(), 0, "miss must not bump tick");
        c.insert_at("a".into(), solid(4, 4), 1000);
        let t0 = c.tick();
        let (_, stale_now) = c.peek_stale("a", 1500, 2000).unwrap();
        assert!(!stale_now);
        assert_eq!(c.tick(), t0);
        let (_, stale_later) = c.peek_stale("a", 3000, 2000).unwrap();
        assert!(stale_later);
        assert_eq!(c.tick(), t0);
        c.touch("missing", 3000);
        assert_eq!(c.tick(), t0);
        c.touch("a", 3000);
        assert_eq!(c.tick(), t0 + 1);
        let (_, stale_after) = c.peek_stale("a", 3500, 2000).unwrap();
        assert!(!stale_after);
    }

    #[test]
    fn priority_pool_orders_current_before_preload_and_skips_cancelled() {
        let pool = DecodePool::spawn(1, "kuroyomi-decode-test");
        let log = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let cancel_atom = Arc::new(AtomicU64::new(1));
        let (gate_tx, gate_rx) = std::sync::mpsc::channel::<()>();

        // Hold the sole worker busy while enqueueing prioritized jobs.
        let _rx0 = pool.submit(Priority::Current, CancelToken::None, false, move || {
            let _ = gate_rx.recv();
            Ok(())
        });
        let l1 = log.clone();
        let rx_low = pool.submit(Priority::PanelOcr, CancelToken::None, false, move || {
            l1.lock().unwrap().push("ocr");
            Ok(())
        });
        let l2 = log.clone();
        let rx_cancel = pool.submit(Priority::Current, CancelToken::Shared(cancel_atom.clone(), 1), false, move || {
            l2.lock().unwrap().push("cancelled");
            Ok(())
        });
        let l3 = log.clone();
        let rx_adj = pool.submit(Priority::Adjacent, CancelToken::None, false, move || {
            l3.lock().unwrap().push("adj");
            Ok(())
        });
        let l4 = log.clone();
        let rx_cur = pool.submit(Priority::Current, CancelToken::None, false, move || {
            l4.lock().unwrap().push("cur");
            Ok(())
        });
        cancel_atom.store(2, Ordering::SeqCst);
        let _ = gate_tx.send(());

        {
            let mut q = pool.state.lock().unwrap();
            q.shutdown = true;
            pool.cv.notify_all();
        }
        for h in pool.handles.lock().unwrap().drain(..) {
            let _ = h.join();
        }
        assert!(futures::executor::block_on(rx_cur).unwrap().is_ok());
        assert!(futures::executor::block_on(rx_adj).unwrap().is_ok());
        assert!(futures::executor::block_on(rx_low).unwrap().is_ok());
        assert!(matches!(futures::executor::block_on(rx_cancel), Err(_) | Ok(Err(_))));
        assert_eq!(*log.lock().unwrap(), vec!["cur", "adj", "ocr"]);
    }

    #[test]
    fn tall_jobs_do_not_starve_normal_jobs_while_tall_busy() {
        let mut q = PoolQueue { tall_busy: true, ..Default::default() };
        q.jobs.push(QueuedJob { priority: Priority::Current, seq: 0, tall: true, cancel: CancelToken::None, run: Box::new(|| {}) });
        q.jobs.push(QueuedJob { priority: Priority::Cover, seq: 1, tall: false, cancel: CancelToken::None, run: Box::new(|| {}) });
        let picked = pop_next_job(&mut q).expect("normal job should bypass busy tall job");
        assert!(!picked.tall);
        assert_eq!(picked.seq, 1);
        assert_eq!(q.jobs.len(), 1, "deferred tall job remains queued");
    }

    #[test]
    fn icc_display_p3_converts_row_by_row_into_srgb() {
        let p3 = moxcms::ColorProfile::new_display_p3().encode().unwrap();
        let mut img = DynamicImage::ImageRgb8(image::RgbImage::from_pixel(4, 2, image::Rgb([0, 200, 0])));
        apply_icc_to_srgb(&mut img, &p3);
        let p = img.to_rgb8().get_pixel(0, 0).0;
        // Saturated Display P3 green maps to brighter/clipped sRGB green (different from raw [0, 200, 0]).
        assert_ne!(p, [0, 200, 0], "expected Display P3 -> sRGB transform to adjust channels");
        assert!(p[1] >= 195);
    }

    #[test]
    fn blurred_guards_zero_and_extreme_aspect_ratios() {
        let empty = gpui::RenderImage::new(vec![image::Frame::new(image::RgbaImage::new(0, 0))]);
        assert!(blurred(&empty).is_none());
        let src = gpui::RenderImage::new(vec![image::Frame::new(image::RgbaImage::from_pixel(480, 720, image::Rgba([10, 20, 30, 255])))]);
        let b = blurred(&src).unwrap();
        assert_eq!((u32::from(b.size(0).width), u32::from(b.size(0).height)), (240, 360));
        // Extreme 1x4096 strip must fit inside 240x360 instead of allocating 240x983040.
        let thin = gpui::RenderImage::new(vec![image::Frame::new(image::RgbaImage::from_pixel(1, 4096, image::Rgba([10, 20, 30, 255])))]);
        let bt = blurred(&thin).unwrap();
        assert!(u32::from(bt.size(0).width) <= 240 && u32::from(bt.size(0).height) <= 360);
    }

    #[test]
    fn crop_borders_leaves_all_white_and_transparent_pages_untouched() {
        let white = DynamicImage::ImageRgb8(image::RgbImage::from_pixel(100, 100, image::Rgb([255, 255, 255])));
        assert_eq!(crop_borders_rect(&white), None);
        let clear = DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(100, 100, image::Rgba([255, 255, 255, 0])));
        assert_eq!(crop_borders_rect(&clear), None);
    }

    #[test]
    fn detects_horizontal_and_vertical_panels_in_reading_order() {
        let mut img = image::RgbaImage::from_pixel(300, 300, image::Rgba([255, 255, 255, 255]));
        for y in 20..120 {
            for x in 20..130 { img.put_pixel(x, y, image::Rgba([20, 20, 20, 255])); }
            for x in 170..280 { img.put_pixel(x, y, image::Rgba([20, 20, 20, 255])); }
        }
        for y in 160..280 {
            for x in 20..280 { img.put_pixel(x, y, image::Rgba([20, 20, 20, 255])); }
        }
        let ltr = detect_panels(&DynamicImage::ImageRgba8(img.clone()), false);
        assert_eq!(ltr.len(), 3);
        assert!(ltr[0][0] < ltr[1][0]);
        let rtl = detect_panels(&DynamicImage::ImageRgba8(img), true);
        assert_eq!(rtl.len(), 3);
        assert!(rtl[0][0] > rtl[1][0]);

        // 2 white + 2 black corners must not average to mid-gray (127) and hide panels.
        let mut mixed = image::RgbaImage::from_pixel(300, 300, image::Rgba([255, 255, 255, 255]));
        for y in 0..8 {
            for x in 0..8 {
                mixed.put_pixel(x, y, image::Rgba([0, 0, 0, 255]));
                mixed.put_pixel(299 - x, 299 - y, image::Rgba([0, 0, 0, 255]));
            }
        }
        for y in 30..130 {
            for x in 30..270 { mixed.put_pixel(x, y, image::Rgba([127, 127, 127, 255])); }
        }
        for y in 170..270 {
            for x in 30..270 { mixed.put_pixel(x, y, image::Rgba([127, 127, 127, 255])); }
        }
        let mixed_panels = detect_panels(&DynamicImage::ImageRgba8(mixed), false);
        assert_eq!(mixed_panels.len(), 2);
    }
}
