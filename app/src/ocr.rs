//! On-device OCR via Windows Media OCR (`Windows.Media.Ocr.OcrEngine`) plus Yomitan/dictionary lookup helpers.

/// Encodes a query term into a Jisho search URL for Japanese raws.
pub fn jisho_url(text: &str) -> String {
    format!("https://jisho.org/search/{}", url_encode(text.trim()))
}

/// Encodes a query term into a Naver English-Korean dictionary URL for Korean raws.
pub fn naver_url(text: &str) -> String {
    format!("https://en.dict.naver.com/#/search?query={}", url_encode(text.trim()))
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

/// Runs on-device Windows Media OCR on encoded image bytes (`png`/`jpg`/`webp`/`avif`).
/// `lang_tag` can be `"ja"`, `"ko"`, `"en-US"`, or `""` for the user's installed profile languages.
pub fn recognize_bytes(bytes: &[u8], lang_tag: &str) -> Result<String, String> {
    #[cfg(windows)]
    {
        use windows::Globalization::Language;
        use windows::Graphics::Imaging::{BitmapDecoder, BitmapPixelFormat};
        use windows::Media::Ocr::OcrEngine;
        use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream};
        use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
        use windows::core::HSTRING;

        let img = crate::images::open_image(bytes).map_err(|e| format!("Decode image failed: {e}"))?;
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png).map_err(|e| format!("PNG convert failed: {e}"))?;
        let png_bytes = png.into_inner();

        unsafe {
            let hr = RoInitialize(RO_INIT_MULTITHREADED);
            let res = (|| -> Result<String, String> {
                let stream = InMemoryRandomAccessStream::new().map_err(|e| e.to_string())?;
                let writer = DataWriter::CreateDataWriter(&stream.GetOutputStreamAt(0).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
                writer.WriteBytes(&png_bytes).map_err(|e| e.to_string())?;
                writer.StoreAsync().map_err(|e| e.to_string())?.join().map_err(|e| e.to_string())?;
                writer.FlushAsync().map_err(|e| e.to_string())?.join().map_err(|e| e.to_string())?;
                stream.Seek(0).map_err(|e| e.to_string())?;

                let decoder = BitmapDecoder::CreateAsync(&stream).map_err(|e| e.to_string())?.join().map_err(|e| e.to_string())?;
                let bmp = decoder
                    .GetSoftwareBitmapConvertedAsync(BitmapPixelFormat::Bgra8, windows::Graphics::Imaging::BitmapAlphaMode::Premultiplied)
                    .map_err(|e| e.to_string())?
                    .join()
                    .map_err(|e| e.to_string())?;

                let engine = if !lang_tag.trim().is_empty() {
                    let lang = Language::CreateLanguage(&HSTRING::from(lang_tag.trim())).map_err(|e| e.to_string())?;
                    OcrEngine::TryCreateFromLanguage(&lang)
                        .or_else(|_| OcrEngine::TryCreateFromUserProfileLanguages())
                        .map_err(|e| format!("OCR language unavailable: {e}"))?
                } else {
                    OcrEngine::TryCreateFromUserProfileLanguages()
                        .map_err(|e| format!("No Windows OCR language pack installed: {e}"))?
                };
                let ocr_res = engine.RecognizeAsync(&bmp).map_err(|e| e.to_string())?.join().map_err(|e| e.to_string())?;
                let text = ocr_res.Text().map_err(|e| e.to_string())?.to_string();
                Ok(text.trim().to_owned())
            })();
            if hr.is_ok() {
                RoUninitialize();
            }
            res
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (bytes, lang_tag);
        Err("On-device OCR currently uses Windows Media OCR (Windows only).".into())
    }
}

/// Optional Yomitan / AnkiConnect local check (`127.0.0.1:8765`).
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
    }
}
