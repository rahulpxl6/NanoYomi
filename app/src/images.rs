//! One cache for every decoded image, with a byte budget. Over it, the least recently drawn go first.
//! Evicted images must go to `cx.drop_image` so the GPU copy is freed too.

use gpui::RenderImage;
use image::DynamicImage;
use image::imageops::FilterType;
use std::collections::HashMap;
use std::sync::Arc;

/// GPUI also keeps a GPU copy of what's on screen, so the peak is under twice this.
// Large enough for a big manhwa library's covers alongside active reader pages without LRU thrashing.
pub const BUDGET_BYTES: usize = 384 * 1024 * 1024;

/// Long webtoon strips are split into tiles no taller than this.
pub const TILE_H: u32 = 4096;

pub type Picture = Arc<Vec<Arc<RenderImage>>>;

pub fn picture_size(p: &Picture) -> (u32, u32) {
    let w = p.first().map_or(0, |t| t.size(0).width.0 as u32);
    (w, p.iter().map(|t| t.size(0).height.0 as u32).sum())
}

pub struct ImageCache {
    budget: usize,
    used: usize,
    tick: u64,
    entries: HashMap<String, Entry>,
    /// Tiny source/extension icons kept separately so large covers and reader pages can never evict them.
    icons: HashMap<String, Picture>,
}

struct Entry {
    picture: Picture,
    bytes: usize,
    last_used: u64,
    last_touch_ms: u64,
}

impl ImageCache {
    pub fn new(budget: usize) -> Self {
        ImageCache { budget, used: 0, tick: 0, entries: HashMap::new(), icons: HashMap::new() }
    }

    pub fn get_icon(&self, key: &str) -> Option<Picture> {
        self.icons.get(key).cloned()
    }

    pub fn insert_icon(&mut self, key: String, picture: Picture) -> Option<Picture> {
        self.icons.insert(key, picture)
    }

    pub fn get(&mut self, key: &str) -> Option<Picture> {
        let entry = self.entries.get_mut(key)?;
        self.tick += 1;
        entry.last_used = self.tick;
        Some(entry.picture.clone())
    }

    /// Immutable lookup reporting whether `touch` should run (coalesced by `min_gap_ms`).
    pub fn peek_stale(&self, key: &str, now_ms: u64, min_gap_ms: u64) -> Option<(Picture, bool)> {
        let entry = self.entries.get(key)?;
        let stale = entry.last_touch_ms == 0 || now_ms.saturating_sub(entry.last_touch_ms) >= min_gap_ms;
        Some((entry.picture.clone(), stale))
    }

    /// Marks an existing entry as recently used without allocating or bumping `tick` on misses.
    pub fn touch(&mut self, key: &str, now_ms: u64) {
        if let Some(entry) = self.entries.get_mut(key) {
            self.tick += 1;
            entry.last_used = self.tick;
            entry.last_touch_ms = now_ms;
        }
    }

    #[cfg(test)]
    pub fn tick(&self) -> u64 {
        self.tick
    }

    pub fn peek(&self, key: &str) -> Option<Picture> {
        self.entries.get(key).map(|e| e.picture.clone())
    }

    pub fn contains(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }

    pub fn bytes_of(&self, key: &str) -> Option<usize> {
        self.entries.get(key).map(|e| e.bytes)
    }

    pub fn budget(&self) -> usize {
        self.budget
    }

    pub fn size_of(&self, key: &str) -> Option<(u32, u32)> {
        self.entries.get(key).map(|e| picture_size(&e.picture))
    }

    /// Returns the evicted tiles (never the new ones) for `cx.drop_image`.
    pub fn insert(&mut self, key: String, picture: Picture) -> Vec<Arc<RenderImage>> {
        self.insert_at(key, picture, 0)
    }

    /// Inserts an entry stamped with `now_ms` so immediate repaints skip redundant `touch()` writes.
    pub fn insert_at(&mut self, key: String, picture: Picture, now_ms: u64) -> Vec<Arc<RenderImage>> {
        let mut evicted: Vec<Arc<RenderImage>> = self.remove(&key).into_iter().flat_map(|p| p.to_vec()).collect();
        self.tick += 1;
        let bytes = picture.iter().map(|t| t.as_bytes(0).map_or(0, <[u8]>::len)).sum();
        self.used += bytes;
        self.entries.insert(key.clone(), Entry { picture, bytes, last_used: self.tick, last_touch_ms: now_ms });
        while self.used > self.budget && self.entries.len() > 1 {
            // Linear scan for the oldest. Fine at a few hundred entries.
            let oldest = self
                .entries
                .iter()
                .filter(|(k, _)| **k != key)
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone())
                .expect("more than one entry");
            evicted.extend(self.remove(&oldest).into_iter().flat_map(|p| p.to_vec()));
        }
        evicted
    }

    pub fn remove(&mut self, key: &str) -> Option<Picture> {
        self.entries.remove(key).map(|e| {
            self.used -= e.bytes;
            e.picture
        })
    }

    pub fn clear(&mut self) -> Vec<Arc<RenderImage>> {
        self.used = 0;
        let mut dropped: Vec<Arc<RenderImage>> = self
            .entries
            .drain()
            .flat_map(|(_, e)| e.picture.to_vec())
            .collect();
        dropped.extend(self.icons.drain().flat_map(|(_, p)| p.to_vec()));
        dropped
    }

    pub fn used_bytes(&self) -> usize {
        self.used
    }
}

/// A full-size page can take 15+ MB while it decodes.
static DECODE_SLOTS: async_lock::Semaphore = async_lock::Semaphore::new(2);
/// Small cover thumbnails decode fast and must not wait behind full-size reader pages.
static COVER_DECODE_SLOTS: async_lock::Semaphore = async_lock::Semaphore::new(4);

pub async fn decode_bytes(
    bytes: Vec<u8>,
    decode: impl FnOnce(DynamicImage) -> Vec<DynamicImage>,
) -> Result<Picture, String> {
    let _slot = DECODE_SLOTS.acquire().await;
    let image = open(&bytes)?;
    drop(bytes);
    Ok(Arc::new(decode(image).into_iter().map(to_render).collect()))
}

pub async fn decode_cover_bytes(
    bytes: Vec<u8>,
    decode: impl FnOnce(DynamicImage) -> Vec<DynamicImage>,
) -> Result<Picture, String> {
    let _slot = COVER_DECODE_SLOTS.acquire().await;
    let image = open(&bytes)?;
    drop(bytes);
    Ok(Arc::new(decode(image).into_iter().map(to_render).collect()))
}

pub(crate) async fn decode_cover_bytes_with<R>(
    bytes: Vec<u8>,
    decode: impl FnOnce(DynamicImage) -> Result<(Vec<DynamicImage>, R), String>,
) -> Result<(Picture, R), String> {
    let _slot = COVER_DECODE_SLOTS.acquire().await;
    let image = open(&bytes)?;
    drop(bytes);
    let (frames, extra) = decode(image)?;
    Ok((Arc::new(frames.into_iter().map(to_render).collect()), extra))
}

pub(crate) fn open_image(bytes: &[u8]) -> Result<DynamicImage, String> {
    open(bytes)
}

/// The image crate has no AVIF decoder, so those go through rav1d.
fn open(bytes: &[u8]) -> Result<DynamicImage, String> {
    if image::guess_format(bytes).is_ok_and(|f| f == image::ImageFormat::Avif) {
        return avif(bytes);
    }
    image::load_from_memory(bytes).map_err(|e| format!("not an image ({e})"))
}

fn avif(bytes: &[u8]) -> Result<DynamicImage, String> {
    use avif_decode::{Decoder, Image};
    let img = Decoder::from_avif(bytes).and_then(|d| d.to_image()).map_err(|e| format!("not an image ({e})"))?;
    let (w, h, rgba): (usize, usize, Vec<u8>) = match img {
        Image::Rgb8(i) => (i.width(), i.height(), i.pixels().flat_map(|p| [p.r, p.g, p.b, 255]).collect()),
        Image::Rgba8(i) => (i.width(), i.height(), i.pixels().flat_map(|p| [p.r, p.g, p.b, p.a]).collect()),
        Image::Gray8(i) => (i.width(), i.height(), i.pixels().flat_map(|p| [p.value(); 3].into_iter().chain([255])).collect()),
        Image::Rgb16(i) => (i.width(), i.height(), i.pixels().flat_map(|p| [(p.r >> 8) as u8, (p.g >> 8) as u8, (p.b >> 8) as u8, 255]).collect()),
        Image::Rgba16(i) => (i.width(), i.height(), i.pixels().flat_map(|p| [(p.r >> 8) as u8, (p.g >> 8) as u8, (p.b >> 8) as u8, (p.a >> 8) as u8]).collect()),
        Image::Gray16(i) => (i.width(), i.height(), i.pixels().flat_map(|p| [(p.value() >> 8) as u8; 3].into_iter().chain([255])).collect()),
    };
    image::RgbaImage::from_raw(w as u32, h as u32, rgba).map(DynamicImage::ImageRgba8).ok_or_else(|| "not an image (AVIF size mismatch)".into())
}

// `thumbnail` instead of `resize`, which keeps a full-height f32 copy (30-40 MB for one page).

pub fn fill(w: u32, h: u32) -> impl FnOnce(DynamicImage) -> Vec<DynamicImage> {
    move |img| {
        if w == 0 || h == 0 || img.width() == 0 || img.height() == 0 {
            return vec![img];
        }
        let scale = (w as f64 / img.width() as f64).max(h as f64 / img.height() as f64);
        let (sw, sh) = ((img.width() as f64 * scale).ceil() as u32, (img.height() as f64 * scale).ceil() as u32);
        let scaled = if scale < 1.0 { img.thumbnail_exact(sw.max(w), sh.max(h)) } else { img.resize_exact(sw, sh, FilterType::Triangle) };
        vec![scaled.crop_imm((scaled.width() - w) / 2, (scaled.height() - h) / 2, w, h)]
    }
}

pub fn fit(w: u32, h: u32) -> impl FnOnce(DynamicImage) -> Vec<DynamicImage> {
    move |img| vec![if img.width() > w || img.height() > h { img.thumbnail(w, h) } else { img }]
}

#[cfg(test)]
fn fit_width(w: u32) -> impl FnOnce(DynamicImage) -> Vec<DynamicImage> {
    fit_width_filtered(w, Filter::None)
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

fn apply_filter(img: DynamicImage, filter: Filter) -> DynamicImage {
    match filter {
        Filter::None => img,
        Filter::Grayscale => DynamicImage::ImageRgba8(img.grayscale().into_rgba8()),
        Filter::Invert => {
            let mut img = img;
            img.invert();
            img
        }
    }
}

/// Trims near-uniform white or black outer borders from a page (Komikku/Mihon crop borders).
pub fn crop_borders(img: DynamicImage) -> DynamicImage {
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    if w < 16 || h < 16 {
        return img;
    }
    let is_border = |x: u32, y: u32, ref_luma: u8| -> bool {
        let p = rgba.get_pixel(x, y);
        if p[3] < 200 {
            return true;
        }
        let luma = ((u16::from(p[0]) * 77 + u16::from(p[1]) * 150 + u16::from(p[2]) * 29) >> 8) as i32;
        (luma - i32::from(ref_luma)).abs() <= 20
    };
    let corner_luma = |x: u32, y: u32| -> u8 {
        let p = rgba.get_pixel(x, y);
        ((u16::from(p[0]) * 77 + u16::from(p[1]) * 150 + u16::from(p[2]) * 29) >> 8) as u8
    };
    let bg = corner_luma(0, 0);
    // Only crop solid light (>230) or dark (<28) borders so artwork edges stay intact.
    if !(bg >= 230 || bg <= 28) {
        return img;
    }
    let step_x = (w / 48).max(1);
    let step_y = (h / 48).max(1);
    let row_uniform = |y: u32| -> bool {
        let mut misses = 0usize;
        let mut total = 0usize;
        for x in (0..w).step_by(step_x as usize) {
            total += 1;
            if !is_border(x, y, bg) {
                misses += 1;
            }
        }
        misses <= (total / 40)
    };
    let col_uniform = |x: u32| -> bool {
        let mut misses = 0usize;
        let mut total = 0usize;
        for y in (0..h).step_by(step_y as usize) {
            total += 1;
            if !is_border(x, y, bg) {
                misses += 1;
            }
        }
        misses <= (total / 40)
    };
    let max_y = h / 4;
    let max_x = w / 4;
    let mut top = 0u32;
    while top < max_y && row_uniform(top) {
        top += 1;
    }
    let mut bottom = h;
    while bottom > h - max_y && bottom > top + 8 && row_uniform(bottom - 1) {
        bottom -= 1;
    }
    let mut left = 0u32;
    while left < max_x && col_uniform(left) {
        left += 1;
    }
    let mut right = w;
    while right > w - max_x && right > left + 8 && col_uniform(right - 1) {
        right -= 1;
    }
    let (cw, ch) = (right.saturating_sub(left), bottom.saturating_sub(top));
    if (top == 0 && left == 0 && right == w && bottom == h) || cw < w / 2 || ch < h / 2 {
        return img;
    }
    img.crop_imm(left, top, cw, ch)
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

/// Optional decode transforms applied off the main thread.
#[cfg(test)]
pub fn fit_transformed(w: u32, h: u32, filter: Filter, crop: bool, split_half: Option<bool>) -> impl FnOnce(DynamicImage) -> Vec<DynamicImage> {
    fit_transformed_ex(w, h, filter, crop, split_half, false)
}

pub fn fit_transformed_ex(
    w: u32,
    h: u32,
    filter: Filter,
    crop: bool,
    split_half: Option<bool>,
    rotate_wide: bool,
) -> impl FnOnce(DynamicImage) -> Vec<DynamicImage> {
    move |mut img| {
        if crop {
            img = crop_borders(img);
        }
        if let Some(left_half) = split_half && img.width() > img.height() {
            let half = img.width() / 2;
            let x = if left_half { 0 } else { half };
            img = img.crop_imm(x, 0, img.width() - half, img.height());
        } else if rotate_wide && should_rotate_wide((img.width(), img.height()), (w as f32, h as f32)) {
            img = img.rotate90();
        }
        let img = if img.width() > w || img.height() > h { img.thumbnail(w, h) } else { img };
        vec![apply_filter(img, filter)]
    }
}

#[cfg(test)]
pub fn fit_width_transformed(w: u32, filter: Filter, crop: bool, split_tall: bool) -> impl FnOnce(DynamicImage) -> Vec<DynamicImage> {
    fit_width_transformed_ex(w, filter, crop, split_tall, false, false, false)
}

pub fn fit_width_transformed_ex(
    w: u32,
    filter: Filter,
    crop: bool,
    split_tall: bool,
    split_wide: bool,
    rtl: bool,
    rotate_wide: bool,
) -> impl FnOnce(DynamicImage) -> Vec<DynamicImage> {
    move |mut img| {
        if crop {
            img = crop_borders(img);
        }
        let pieces: Vec<DynamicImage> = if split_wide && img.width() > img.height() {
            let half = img.width() / 2;
            let left = img.crop_imm(0, 0, half, img.height());
            let right = img.crop_imm(half, 0, img.width() - half, img.height());
            if rtl { vec![right, left] } else { vec![left, right] }
        } else if rotate_wide && img.width() > img.height() {
            vec![img.rotate90()]
        } else {
            vec![img]
        };
        let tile_h = if split_tall { 1536 } else { TILE_H };
        let mut out = Vec::new();
        for piece in pieces {
            let img = if piece.width() > w { piece.thumbnail(w, u32::MAX) } else { piece };
            let img = apply_filter(img, filter);
            if img.height() <= tile_h {
                out.push(img);
            } else {
                out.extend((0..img.height()).step_by(tile_h as usize).map(|y| img.crop_imm(0, y, img.width(), tile_h.min(img.height() - y))));
            }
        }
        out
    }
}

#[cfg(test)]
pub fn fit_filtered(w: u32, h: u32, filter: Filter) -> impl FnOnce(DynamicImage) -> Vec<DynamicImage> {
    fit_transformed(w, h, filter, false, None)
}

#[cfg(test)]
pub fn fit_width_filtered(w: u32, filter: Filter) -> impl FnOnce(DynamicImage) -> Vec<DynamicImage> {
    fit_width_transformed(w, filter, false, false)
}

/// A small blurred copy for the header.
pub fn blurred(picture: &RenderImage) -> Option<Arc<RenderImage>> {
    let size = picture.size(0);
    let (w, h) = (u32::from(size.width), u32::from(size.height));
    let pixels = image::RgbaImage::from_raw(w, h, picture.as_bytes(0)?.to_vec())?;
    let small = image::imageops::thumbnail(&pixels, 240, (240 * h / w.max(1)).max(1));
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(image::imageops::blur(&small, 1.2))])))
}

/// GPUI uploads BGRA frames as-is.
fn to_render(img: DynamicImage) -> Arc<RenderImage> {
    let mut rgba = img.into_rgba8();
    for px in rgba.pixels_mut() {
        px.0.swap(0, 2);
    }
    Arc::new(RenderImage::new(vec![image::Frame::new(rgba)]))
}

/// Detects normalized `[x, y, w, h]` comic/manhwa panel boxes in reading order using white/black gutter projection.
pub fn detect_panels(img: &DynamicImage, rtl: bool) -> Vec<[f32; 4]> {
    let gray = img.to_luma8();
    let (w, h) = (gray.width(), gray.height());
    if w < 64 || h < 64 {
        return vec![[0., 0., 1., 1.]];
    }
    let step = (w.max(h) / 360).max(1);
    let corner_samples = [
        gray.get_pixel(2, 2)[0],
        gray.get_pixel(w - 3, 2)[0],
        gray.get_pixel(2, h - 3)[0],
        gray.get_pixel(w - 3, h - 3)[0],
    ];
    let bg_luma = corner_samples.iter().map(|&v| u16::from(v)).sum::<u16>() / 4;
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

    #[test]
    fn avif_covers_decode() {
        let img = open(include_bytes!("../testdata/red.avif")).unwrap().to_rgba8();
        assert_eq!(img.dimensions(), (16, 24));
        let p = img.get_pixel(8, 12);
        assert!(p[0] > 200 && p[1] < 60 && p[2] < 60 && p[3] == 255, "{p:?}");
    }

    fn red(w: u32, h: u32) -> DynamicImage {
        DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(w, h, image::Rgba([255, 0, 0, 255])))
    }

    fn solid(w: u32, h: u32) -> Picture {
        Arc::new(vec![to_render(red(w, h))])
    }

    #[test]
    fn evicts_least_recently_used_within_budget() {
        let one = 10 * 10 * 4;
        let mut c = ImageCache::new(3 * one);
        assert!(c.insert("a".into(), solid(10, 10)).is_empty());
        assert!(c.insert("b".into(), solid(10, 10)).is_empty());
        assert!(c.insert("c".into(), solid(10, 10)).is_empty());
        c.get("a"); // a is now newer than b
        let evicted = c.insert("d".into(), solid(10, 10));
        assert_eq!(evicted.len(), 1);
        assert!(!c.contains("b") && c.contains("a") && c.contains("c") && c.contains("d"));
        assert_eq!(c.used_bytes(), 3 * one);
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
    }

    #[test]
    fn decode_helpers_size_and_convert() {
        let t: Picture = Arc::new(fill(336, 504)(red(1000, 1500)).into_iter().map(to_render).collect());
        assert_eq!(picture_size(&t), (336, 504));
        assert_eq!(&t[0].as_bytes(0).unwrap()[..4], &[0, 0, 255, 255]); // red in BGRA
        assert_eq!(fit(800, 800)(red(1000, 1500))[0].height(), 800);
        assert_eq!(fit(4000, 4000)(red(1000, 1500))[0].width(), 1000); // never upscaled
    }

    #[test]
    fn long_strips_are_tiled_for_the_gpu() {
        let tiles = fit_width(720)(red(800, 10_000));
        assert!(tiles.iter().all(|t| t.width() == 720 && t.height() <= TILE_H));
        assert_eq!(tiles.iter().map(|t| t.height()).sum::<u32>(), 9000); // 10000 * 720/800
        assert_eq!(fit_width(720)(red(500, 700)).len(), 1);
        let split = fit_width_transformed(100, Filter::from_pref(""), false, true)(red(100, 4001));
        assert_eq!(split.iter().map(|t| t.height()).collect::<Vec<_>>(), [1536, 1536, 929]);
    }

    #[test]
    fn image_filters_transform_pixels() {
        let gray = fit_filtered(100, 100, Filter::Grayscale)(red(4, 4))[0].to_rgba8();
        let p = gray.get_pixel(0, 0);
        assert_eq!(p[0], p[1]);
        assert_eq!(p[1], p[2]);
        let inv = fit_width_filtered(100, Filter::Invert)(red(4, 4))[0].to_rgba8();
        let ip = inv.get_pixel(0, 0);
        assert_eq!((ip[0], ip[1], ip[2]), (0, 255, 255));
    }

    #[test]
    fn crop_borders_and_split_wide_behave_safely() {
        let mut img = image::RgbaImage::from_pixel(100, 100, image::Rgba([255, 255, 255, 255]));
        for y in 12..88 {
            for x in 10..90 {
                img.put_pixel(x, y, image::Rgba([20, 30, 40, 255]));
            }
        }
        let cropped = crop_borders(DynamicImage::ImageRgba8(img));
        assert_eq!((cropped.width(), cropped.height()), (80, 76));

        let wide = red(200, 100);
        let left = fit_transformed(500, 500, Filter::None, false, Some(true))(wide.clone());
        let right = fit_transformed(500, 500, Filter::None, false, Some(false))(wide);
        assert_eq!(left[0].width(), 100);
        assert_eq!(right[0].width(), 100);

        // Rotate wide spreads when portrait viewport benefits, keep flat on wide viewport.
        assert!(should_rotate_wide((2000, 1000), (800., 1200.)));
        assert!(!should_rotate_wide((2000, 1000), (1600., 900.)));
        let rot = fit_transformed_ex(800, 1200, Filter::None, false, None, true)(red(1000, 500));
        assert!(rot[0].height() > rot[0].width());

        // Vertical split_wide stacks left/right halves honoring RTL order.
        let mut split_src = image::RgbaImage::new(200, 100);
        for y in 0..100 {
            for x in 0..100 {
                split_src.put_pixel(x, y, image::Rgba([255, 0, 0, 255]));
                split_src.put_pixel(x + 100, y, image::Rgba([0, 0, 255, 255]));
            }
        }
        let ltr = fit_width_transformed_ex(100, Filter::None, false, false, true, false, false)(DynamicImage::ImageRgba8(split_src.clone()));
        assert_eq!(ltr.len(), 2);
        assert_eq!(ltr[0].to_rgba8().get_pixel(5, 5)[0], 255);
        assert_eq!(ltr[1].to_rgba8().get_pixel(5, 5)[2], 255);
        let rtl = fit_width_transformed_ex(100, Filter::None, false, false, true, true, false)(DynamicImage::ImageRgba8(split_src));
        assert_eq!(rtl.len(), 2);
        assert_eq!(rtl[0].to_rgba8().get_pixel(5, 5)[2], 255);
        assert_eq!(rtl[1].to_rgba8().get_pixel(5, 5)[0], 255);

        let vrot = fit_width_transformed_ex(100, Filter::None, false, false, false, false, true)(red(200, 100));
        assert_eq!(vrot.len(), 1);
        assert_eq!((vrot[0].width(), vrot[0].height()), (100, 200));
    }

    #[test]
    fn icons_are_never_evicted_by_covers() {
        let mut cache = ImageCache::new(100);
        let mk = |w: u32, h: u32| -> Picture {
            let img = image::RgbaImage::new(w, h);
            Arc::new(vec![Arc::new(gpui::RenderImage::new(vec![image::Frame::new(img)]))])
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
    fn detects_horizontal_and_vertical_panels_in_reading_order() {
        // White page with 2 side-by-side dark panels on top row and 1 wide dark panel below.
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
        assert!(ltr[0][0] < ltr[1][0]); // left before right in LTR
        let rtl = detect_panels(&DynamicImage::ImageRgba8(img), true);
        assert_eq!(rtl.len(), 3);
        assert!(rtl[0][0] > rtl[1][0]); // right before left in RTL
    }
}
