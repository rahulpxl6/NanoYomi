//! On-device OCR plus dictionary lookup helpers.
//!
//! Platform backends:
//! - Windows: `Windows.Media.Ocr.OcrEngine` (direct `Rgba8 -> Bgra8` buffer upload composited over white, no PNG round-trip; 2 copies into WinRT `SoftwareBitmap`).
//! - macOS (planned): Apple `Vision` (`VNRecognizeTextRequest`).
//! - Linux (planned): `tesseract` / PaddleOCR CLI fallback.

/// OCR recognition result with language fallback metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrOutput {
    pub text: String,
    pub used_lang: String,
    pub warning: Option<String>,
}

/// Encodes a query term into a Jisho search URL for Japanese raws.
pub fn jisho_url(text: &str) -> String {
    format!("https://jisho.org/search/{}", url_encode(text.trim()))
}

/// Encodes a query term into a Naver English-Korean dictionary URL for Korean raws.
pub fn naver_url(text: &str) -> String {
    format!("https://en.dict.naver.com/#/search?query={}", url_encode(text.trim()))
}

/// Encodes a query term into an MDBG Chinese-English dictionary URL for Chinese raws.
pub fn mdbg_url(text: &str) -> String {
    format!(
        "https://www.mdbg.net/chinese/dictionary?page=worddict&wdrst=0&wdqb={}",
        url_encode(text.trim())
    )
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Crops `img` to a normalized `[x, y, w, h]` rectangle clamped inside `[0, 1]`.
pub fn crop_norm(img: image::DynamicImage, rect: [f32; 4]) -> image::DynamicImage {
    let (iw, ih) = (img.width().max(1), img.height().max(1));
    let nx = if rect[0].is_finite() { rect[0].clamp(0., 1.) } else { 0. };
    let ny = if rect[1].is_finite() { rect[1].clamp(0., 1.) } else { 0. };
    let nw = if rect[2].is_finite() { rect[2].clamp(0., 1. - nx) } else { 1. - nx };
    let nh = if rect[3].is_finite() { rect[3].clamp(0., 1. - ny) } else { 1. - ny };
    let x = ((nx * iw as f32).floor() as u32).min(iw - 1);
    let y = ((ny * ih as f32).floor() as u32).min(ih - 1);
    let w = ((nw * iw as f32).ceil() as u32).max(1).min(iw - x);
    let h = ((nh * ih as f32).ceil() as u32).max(1).min(ih - y);
    if x == 0 && y == 0 && w == iw && h == ih {
        img
    } else {
        img.crop_imm(x, y, w, h)
    }
}

/// Converts straight RGBA8 pixels in place to opaque BGRA8 composited over white (single pass, prevents black-on-black text on transparent PNGs).
#[cfg(any(windows, test))]
fn rgba_to_bgra_white_bg_in_place(pixels: &mut [u8]) {
    let (chunks, _) = pixels.as_chunks_mut::<4>();
    for px in chunks {
        let a = px[3];
        if a == 255 {
            px.swap(0, 2);
        } else if a == 0 {
            px[0] = 255;
            px[1] = 255;
            px[2] = 255;
            px[3] = 255;
        } else {
            let inv = 255 - u16::from(a);
            let r = (u16::from(px[0]) * u16::from(a) + 255 * inv + 127) / 255;
            let g = (u16::from(px[1]) * u16::from(a) + 255 * inv + 127) / 255;
            let b = (u16::from(px[2]) * u16::from(a) + 255 * inv + 127) / 255;
            px[0] = b as u8;
            px[1] = g as u8;
            px[2] = r as u8;
            px[3] = 255;
        }
    }
}

/// Computes target `(w, h)` scaled down proportionally so neither side exceeds `max_dim`.
#[cfg(any(windows, test))]
fn clamp_ocr_dims(w: u32, h: u32, max_dim: u32) -> (u32, u32) {
    if max_dim == 0 || (w <= max_dim && h <= max_dim) {
        return (w.max(1), h.max(1));
    }
    let scale = (max_dim as f64) / (w.max(h) as f64);
    let nw = ((w as f64 * scale).floor() as u32).max(1).min(max_dim);
    let nh = ((h as f64 * scale).floor() as u32).max(1).min(max_dim);
    (nw, nh)
}

/// Runs on-device OCR on encoded image bytes (`png`/`jpg`/`webp`/`avif`/`jxl`/`bmp`),
/// optionally cropped to a normalized `[x, y, w, h]` rectangle.
/// `lang_tag` supports `"ja"`, `"ko"`, `"zh-Hans"`, `"zh-Hant"`, `"en-US"`, or `""` for auto.
pub fn recognize_bytes_region(
    bytes: &[u8],
    lang_tag: &str,
    crop: Option<[f32; 4]>,
) -> Result<OcrOutput, String> {
    #[cfg(windows)]
    {
        use windows::Globalization::Language;
        use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
        use windows::Media::Ocr::OcrEngine;
        use windows::Storage::Streams::DataWriter;
        use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
        use windows::core::HSTRING;

        let mut img = crate::images::open_image(bytes).map_err(|e| format!("Decode image failed: {e}"))?;
        if let Some(rect) = crop {
            img = crop_norm(img, rect);
        }

        unsafe {
            let hr = RoInitialize(RO_INIT_MULTITHREADED);
            let res = (|| -> Result<OcrOutput, String> {
                let requested = lang_tag.trim();
                let mut warning = None;
                let engine = if !requested.is_empty() {
                    match Language::CreateLanguage(&HSTRING::from(requested))
                        .and_then(|lang| OcrEngine::TryCreateFromLanguage(&lang))
                    {
                        Ok(eng) => eng,
                        Err(_) => {
                            let fallback = OcrEngine::TryCreateFromUserProfileLanguages()
                                .map_err(|e| format!("OCR language \"{requested}\" unavailable and no fallback pack installed: {e}"))?;
                            let fb_tag = fallback
                                .RecognizerLanguage()
                                .and_then(|l| l.LanguageTag())
                                .map(|s| s.to_string())
                                .unwrap_or_else(|_| "system default".into());
                            warning = Some(format!(
                                "Language pack \"{requested}\" isn't installed — fell back to \"{fb_tag}\". Install it in Windows Settings → Time & language → Language."
                            ));
                            fallback
                        }
                    }
                } else {
                    OcrEngine::TryCreateFromUserProfileLanguages()
                        .map_err(|e| format!("No Windows OCR language pack installed: {e}"))?
                };
                let used_lang = engine
                    .RecognizerLanguage()
                    .and_then(|l| l.LanguageTag())
                    .map(|s| s.to_string())
                    .unwrap_or_default();

                let max_dim = OcrEngine::MaxImageDimension().unwrap_or(4096);
                let (tw, th) = clamp_ocr_dims(img.width(), img.height(), max_dim);
                if (tw, th) != (img.width(), img.height()) {
                    img = img.resize_exact(tw, th, image::imageops::FilterType::Triangle);
                }
                let mut rgba = img.into_rgba8();
                let (w, h) = (rgba.width(), rgba.height());
                let raw = rgba.as_mut();
                rgba_to_bgra_white_bg_in_place(raw);

                // Direct WinRT IBuffer -> SoftwareBitmap (avoids PNG encode/decode round-trip).
                let writer = DataWriter::new().map_err(|e| e.to_string())?;
                writer.WriteBytes(raw).map_err(|e| e.to_string())?;
                let ibuf = writer.DetachBuffer().map_err(|e| e.to_string())?;
                let bmp = SoftwareBitmap::CreateCopyFromBuffer(
                    &ibuf,
                    BitmapPixelFormat::Bgra8,
                    w as i32,
                    h as i32,
                )
                .map_err(|e| e.to_string())?;

                let ocr_res = engine.RecognizeAsync(&bmp).map_err(|e| e.to_string())?.join().map_err(|e| e.to_string())?;
                let text = ocr_res.Text().map_err(|e| e.to_string())?.to_string();
                Ok(OcrOutput {
                    text: text.trim().to_owned(),
                    used_lang,
                    warning,
                })
            })();
            if hr.is_ok() {
                RoUninitialize();
            }
            res
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (bytes, lang_tag, crop);
        Err("On-device OCR currently uses Windows Media OCR (macOS Vision and Linux Tesseract backends are planned).".into())
    }
}

/// Optional Yomitan / AnkiConnect local check (`127.0.0.1:8765`, capped at 64 KB).
pub fn anki_version() -> Option<u64> {
    let ag = crate::net::agent(crate::net::Profile::LocalFast);
    let res = ag
        .post("http://127.0.0.1:8765")
        .header("Content-Type", "application/json")
        .send(r#"{"action":"version","version":6}"#)
        .ok()?;
    let text = crate::net::read_string_capped(res, 64 * 1024).ok()?;
    let val: serde_json::Value = serde_json::from_str(&text).ok()?;
    val["result"].as_u64()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_dictionary_lookup_urls() {
        assert_eq!(jisho_url("本"), "https://jisho.org/search/%E6%9C%AC");
        assert_eq!(naver_url("만화"), "https://en.dict.naver.com/#/search?query=%EB%A7%8C%ED%99%94");
        assert_eq!(
            mdbg_url("漫画"),
            "https://www.mdbg.net/chinese/dictionary?page=worddict&wdrst=0&wdqb=%E6%BC%AB%E7%94%BB"
        );
    }

    #[test]
    fn crops_normalized_region_and_premultiplies_bgra_safely() {
        let img = image::DynamicImage::new_rgba8(100, 200);
        let cropped = crop_norm(img, [0.25, 0.5, 0.5, 0.25]);
        assert_eq!((cropped.width(), cropped.height()), (50, 50));

        let mut buf = [200u8, 100, 50, 255, 0, 0, 0, 128, 10, 20, 30, 0];
        rgba_to_bgra_white_bg_in_place(&mut buf);
        assert_eq!(&buf[0..4], &[50, 100, 200, 255]);
        assert_eq!(&buf[4..8], &[127, 127, 127, 255]);
        assert_eq!(&buf[8..12], &[255, 255, 255, 255]);

        assert_eq!(clamp_ocr_dims(800, 1200, 4096), (800, 1200));
        assert_eq!(clamp_ocr_dims(2000, 10000, 4096), (819, 4096));
    }
}
