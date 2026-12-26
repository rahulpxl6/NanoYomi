//! On-device OCR plus dictionary lookup helpers.
//!
//! Platform backends:
//! - Windows: `Windows.Media.Ocr.OcrEngine` (direct `Rgba8 -> Bgra8` buffer upload composited over white, no PNG round-trip; 2 copies into WinRT `SoftwareBitmap`).
//! - macOS (planned): Apple `Vision` (`VNRecognizeTextRequest`).
//! - Linux (planned): `tesseract` / PaddleOCR CLI fallback.

fn is_cjk_char(c: char) -> bool {
    matches!(
        c as u32,
        0x3000..=0x30FF // CJK symbols, Hiragana, Katakana
        | 0x3400..=0x4DBF // CJK Unified Ext A
        | 0x4E00..=0x9FFF // CJK Unified
        | 0xF900..=0xFAFF // CJK Compatibility Ideographs
        | 0xFF00..=0xFFEF // Halfwidth/Fullwidth
        | 0x20000..=0x2A6DF // CJK Unified Ext B
    )
}

#[cfg(any(windows, test))]
fn join_ocr_words(words: &[String], lang: &str) -> String {
    let cjk_lang = {
        let l = lang.to_ascii_lowercase();
        l.starts_with("ja") || l.starts_with("zh")
    };
    let mut out = String::new();
    let mut prev_last: Option<char> = None;
    for w in words {
        let trimmed = w.trim();
        if trimmed.is_empty() {
            continue;
        }
        let first = trimmed.chars().next();
        let need_space = if let (Some(p), Some(n)) = (prev_last, first) {
            if cjk_lang && (is_cjk_char(p) || is_cjk_char(n)) {
                false
            } else {
                !(is_cjk_char(p) && is_cjk_char(n))
            }
        } else {
            false
        };
        if need_space {
            out.push(' ');
        }
        out.push_str(trimmed);
        prev_last = trimmed.chars().next_back();
    }
    out
}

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
                let mut lines_out = Vec::new();
                if let Ok(lines) = ocr_res.Lines() {
                    let line_count = lines.Size().unwrap_or(0);
                    for li in 0..line_count {
                        let Ok(line) = lines.GetAt(li) else { continue };
                        let mut words = Vec::new();
                        if let Ok(wl) = line.Words() {
                            let wc = wl.Size().unwrap_or(0);
                            for wi in 0..wc {
                                if let Ok(w) = wl.GetAt(wi)
                                    && let Ok(t) = w.Text()
                                {
                                    words.push(t.to_string());
                                }
                            }
                        }
                        if words.is_empty() {
                            if let Ok(t) = line.Text() {
                                let s = t.to_string();
                                if !s.trim().is_empty() {
                                    lines_out.push(s.trim().to_owned());
                                }
                            }
                        } else {
                            let joined = join_ocr_words(&words, &used_lang);
                            if !joined.is_empty() {
                                lines_out.push(joined);
                            }
                        }
                    }
                }
                let text = if lines_out.is_empty() {
                    ocr_res.Text().map_err(|e| e.to_string())?.to_string()
                } else {
                    lines_out.join("\n")
                };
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

    #[test]
    fn joins_cjk_words_without_ascii_spaces_while_keeping_latin_spaces() {
        let ja: Vec<String> = ["本", "を", "読", "む"].into_iter().map(String::from).collect();
        assert_eq!(join_ocr_words(&ja, "ja"), "本を読む");
        let zh: Vec<String> = ["你", "好", "世", "界"].into_iter().map(String::from).collect();
        assert_eq!(join_ocr_words(&zh, "zh-Hans"), "你好世界");
        let en: Vec<String> = ["Hello", "world!"].into_iter().map(String::from).collect();
        assert_eq!(join_ocr_words(&en, "en-US"), "Hello world!");
        let ko: Vec<String> = ["안녕", "하세요"].into_iter().map(String::from).collect();
        assert_eq!(join_ocr_words(&ko, "ko"), "안녕 하세요");
    }
}
