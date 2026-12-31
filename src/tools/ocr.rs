//! Local text recognition (OCR) for screenshots using `Windows.Media.Ocr`.

use std::path::PathBuf;

use windows::Graphics::Imaging::{BitmapDecoder, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::{FileAccessMode, StorageFile};
use windows::core::{HSTRING, Result};

use super::News;
use crate::events::{AppEvent, EventSender};
use crate::net;

/// Cleans OCR lines by trimming whitespace and dropping empty lines.
pub fn clean_ocr_lines(lines: &[String]) -> String {
    lines.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n")
}

fn recognize_file(path: &PathBuf) -> Result<String> {
    let engine = OcrEngine::TryCreateFromUserProfileLanguages()?;
    let hpath = HSTRING::from(path.to_string_lossy().as_ref());
    let file = StorageFile::GetFileFromPathAsync(&hpath)?.join()?;
    let stream = file.OpenAsync(FileAccessMode::Read)?.join()?;
    let decoder = BitmapDecoder::CreateAsync(&stream)?.join()?;
    let bitmap = decoder.GetSoftwareBitmapAsync()?.join()?;
    let converted = if bitmap.BitmapPixelFormat()? == BitmapPixelFormat::Bgra8 {
        bitmap
    } else {
        SoftwareBitmap::Convert(&bitmap, BitmapPixelFormat::Bgra8)?
    };
    let result = engine.RecognizeAsync(&converted)?.join()?;
    let lines_view = result.Lines()?;
    let mut lines = Vec::new();
    for i in 0..lines_view.Size()? {
        lines.push(lines_view.GetAt(i)?.Text()?.to_string_lossy());
    }
    Ok(clean_ocr_lines(&lines))
}

/// Runs Windows OCR on `path` in a background MTA thread and reports `News::Ocr`.
pub fn run(path: PathBuf, tx: EventSender) {
    net::spawn("ocr", move || {
        let res = recognize_file(&path).map_err(|e| format!("Không nhận diện được chữ: {e}"));
        tx.send(AppEvent::Tool(News::Ocr(res)));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_ocr_lines_preserving_order() {
        let lines = vec!["  Xin chào  ".into(), "".into(), "   ".into(), "DynamicSmooth".into()];
        assert_eq!(clean_ocr_lines(&lines), "Xin chào\nDynamicSmooth");
    }
}
