//! Screen capture (GDI) to timestamped PNG files, and OCR with the OCR engine
//! built into Windows (Windows.Media.Ocr, no download). OCR is the fallback for
//! controls that UI Automation cannot read: images, custom-drawn UIs, games.
use super::{com, window};
use crate::ToolError;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use windows::core::BOOL;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Security::Cryptography::CryptographicBuffer;
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::UI::WindowsAndMessaging::*;

/// BGRA pixels, top-down, with the screen position of the top-left pixel.
pub struct Shot {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub bgra: Vec<u8>,
}

fn grab(x: i32, y: i32, w: i32, h: i32, window: Option<windows::Win32::Foundation::HWND>) -> Result<Shot, ToolError> {
    if w <= 0 || h <= 0 || w > 16384 || h > 16384 {
        return Err(ToolError::new("InvalidArguments", "The capture area is empty or too large."));
    }
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, bmp.into());
        // PrintWindow renders a window even when other windows cover it.
        let printed = window.is_some_and(|hwnd| PrintWindow(hwnd, mem, PRINT_WINDOW_FLAGS(2)).as_bool());
        if !printed {
            let _ = BitBlt(mem, 0, 0, w, h, Some(screen), x, y, SRCCOPY | CAPTUREBLT);
        }
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        let lines = GetDIBits(mem, bmp, 0, h as u32, Some(bgra.as_mut_ptr() as *mut _), &mut info, DIB_RGB_COLORS);
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        if lines == 0 {
            return Err(ToolError::new("CaptureFailed", "The screen could not be read (a secure desktop may be active)."));
        }
        for px in bgra.chunks_exact_mut(4) {
            px[3] = 255;
        }
        Ok(Shot { x, y, width: w, height: h, bgra })
    }
}

pub fn screen() -> Result<Shot, ToolError> {
    unsafe {
        grab(
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
            None,
        )
    }
}

pub fn monitors() -> Vec<(RECT, bool)> {
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        let out = &mut *(data.0 as *mut Vec<(RECT, bool)>);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(m, &mut info).as_bool() {
            out.push((info.rcMonitor, info.dwFlags & 1 != 0));
        }
        BOOL(1)
    }
    let mut out = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut out as *mut _ as isize));
    }
    out
}

pub fn monitor(index: usize) -> Result<Shot, ToolError> {
    let all = monitors();
    let (r, _) = all.get(index).copied().ok_or_else(|| ToolError::new("InvalidArguments", format!("There are {} monitors; index {index} does not exist.", all.len())))?;
    grab(r.left, r.top, r.right - r.left, r.bottom - r.top, None)
}

pub fn window(w: &window::Win) -> Result<Shot, ToolError> {
    if w.minimized {
        return Err(ToolError::new("WindowMinimized", "The window is minimized; restore it first."));
    }
    let r = w.rect;
    grab(r.left, r.top, r.right - r.left, r.bottom - r.top, Some(w.hwnd))
}

pub fn region(x: i32, y: i32, width: i32, height: i32) -> Result<Shot, ToolError> {
    grab(x, y, width, height, None)
}

/// Writes the capture as PNG and returns where it is.
pub fn save(shot: &Shot, dir: &Path, kind: &str) -> Result<Value, ToolError> {
    let ms = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
    let path: PathBuf = dir.join(format!("{ms}-{kind}.png"));
    let file = std::fs::File::create(&path).map_err(|e| ToolError::new("CaptureFailed", e.to_string()))?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), shot.width as u32, shot.height as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut rgba = shot.bgra.clone();
    for px in rgba.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    enc.write_header()
        .and_then(|mut w| w.write_image_data(&rgba))
        .map_err(|e| ToolError::new("CaptureFailed", e.to_string()))?;
    Ok(json!({
        "path": path.display().to_string(),
        "captured_at_ms": ms as u64,
        "x": shot.x, "y": shot.y, "width": shot.width, "height": shot.height,
    }))
}

/// Longest side of an image shown to a vision model.
pub const VIEW_MAX_SIDE: i32 = 1280;

/// Shrinks a capture (area average) so its longest side fits `max_side`.
pub fn downscale(shot: &Shot, max_side: i32) -> Shot {
    let long = shot.width.max(shot.height);
    if long <= max_side || long <= 0 {
        return Shot { x: shot.x, y: shot.y, width: shot.width, height: shot.height, bgra: shot.bgra.clone() };
    }
    let (w, h) = (
        ((shot.width as i64 * max_side as i64) / long as i64).max(1) as i32,
        ((shot.height as i64 * max_side as i64) / long as i64).max(1) as i32,
    );
    let mut out = vec![0u8; (w * h * 4) as usize];
    for ty in 0..h {
        let (y0, y1) = (ty * shot.height / h, ((ty + 1) * shot.height / h).max(ty * shot.height / h + 1));
        for tx in 0..w {
            let (x0, x1) = (tx * shot.width / w, ((tx + 1) * shot.width / w).max(tx * shot.width / w + 1));
            let mut sum = [0u32; 4];
            for sy in y0..y1.min(shot.height) {
                for sx in x0..x1.min(shot.width) {
                    let i = ((sy * shot.width + sx) * 4) as usize;
                    for c in 0..4 {
                        sum[c] += shot.bgra[i + c] as u32;
                    }
                }
            }
            let n = ((y1.min(shot.height) - y0) * (x1.min(shot.width) - x0)).max(1) as u32;
            let o = ((ty * w + tx) * 4) as usize;
            for c in 0..4 {
                out[o + c] = (sum[c] / n) as u8;
            }
        }
    }
    Shot { x: shot.x, y: shot.y, width: w, height: h, bgra: out }
}

/// Saves a downscaled view for a vision model, plus how its pixels map to the
/// screen, so `click_in_view` can convert a point the model picked.
pub fn save_view(shot: &Shot, dir: &Path) -> Result<Value, ToolError> {
    let small = downscale(shot, VIEW_MAX_SIDE);
    let saved = save(&small, dir, "view")?;
    let id = format!("view-{}", saved["captured_at_ms"]);
    let meta = json!({"screen": {"x": shot.x, "y": shot.y, "width": shot.width, "height": shot.height},
                      "image": {"width": small.width, "height": small.height}, "path": saved["path"]});
    std::fs::write(dir.join(format!("{id}.json")), meta.to_string()).map_err(|e| ToolError::new("CaptureFailed", e.to_string()))?;
    Ok(json!({
        "view_id": id,
        "image": saved["path"],
        "image_width": small.width, "image_height": small.height,
        "screen_area": {"x": shot.x, "y": shot.y, "width": shot.width, "height": shot.height},
        "note": "The image is attached to your next turn. To click something you see in it, call click_in_view with this view_id and the point's pixel position in the image (0,0 is its top-left).",
    }))
}

/// Converts a point in a saved view's image to screen coordinates.
pub fn view_point(dir: &Path, view_id: &str, x: i64, y: i64) -> Result<(i32, i32), ToolError> {
    if !view_id.starts_with("view-") || !view_id[5..].chars().all(|c| c.is_ascii_digit()) {
        return Err(ToolError::new("InvalidArgument", "Use a view_id returned by look_at_screen."));
    }
    let text = std::fs::read_to_string(dir.join(format!("{view_id}.json")))
        .map_err(|_| ToolError::new("ViewNotFound", "That view no longer exists; call look_at_screen again."))?;
    let m: Value = serde_json::from_str(&text).map_err(|e| ToolError::new("ViewNotFound", e.to_string()))?;
    let (iw, ih) = (m["image"]["width"].as_i64().unwrap_or(0), m["image"]["height"].as_i64().unwrap_or(0));
    if x < 0 || y < 0 || x >= iw || y >= ih {
        return Err(ToolError::new("InvalidArgument", format!("The point ({x},{y}) is outside the image ({iw}x{ih}).")));
    }
    let s = &m["screen"];
    let (sx, sy, sw, sh) = (s["x"].as_i64().unwrap_or(0), s["y"].as_i64().unwrap_or(0), s["width"].as_i64().unwrap_or(0), s["height"].as_i64().unwrap_or(0));
    // Center of the image pixel, mapped onto the captured screen area.
    Ok(((sx + (2 * x + 1) * sw / (2 * iw)) as i32, (sy + (2 * y + 1) * sh / (2 * ih)) as i32))
}

/// Recognized text with screen coordinates for each line and word.
pub fn ocr(shot: &Shot) -> Result<Value, ToolError> {
    com();
    let engine = OcrEngine::TryCreateFromUserProfileLanguages()
        .map_err(|e| super::win_err("OcrUnavailable", e))?;
    let max = OcrEngine::MaxImageDimension().unwrap_or(10000) as i32;
    if shot.width > max || shot.height > max {
        return Err(ToolError::new("OcrUnavailable", format!("The image is larger than the OCR limit ({max} px); capture a window or region.")));
    }
    let buffer = CryptographicBuffer::CreateFromByteArray(&shot.bgra).map_err(|e| super::win_err("OcrFailed", e))?;
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(&buffer, BitmapPixelFormat::Bgra8, shot.width, shot.height)
        .map_err(|e| super::win_err("OcrFailed", e))?;
    let result = engine.RecognizeAsync(&bitmap).and_then(|op| op.join()).map_err(|e| super::win_err("OcrFailed", e))?;
    let mut lines = Vec::new();
    for line in result.Lines().map_err(|e| super::win_err("OcrFailed", e))? {
        let mut words = Vec::new();
        let (mut l, mut t, mut r, mut b) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for word in line.Words().map_err(|e| super::win_err("OcrFailed", e))? {
            let rect = word.BoundingRect().unwrap_or_default();
            l = l.min(rect.X);
            t = t.min(rect.Y);
            r = r.max(rect.X + rect.Width);
            b = b.max(rect.Y + rect.Height);
            words.push(json!({
                "text": word.Text().map(|s| s.to_string()).unwrap_or_default(),
                "x": shot.x + rect.X as i32, "y": shot.y + rect.Y as i32,
                "width": rect.Width as i32, "height": rect.Height as i32,
            }));
        }
        lines.push(json!({
            "text": line.Text().map(|s| s.to_string()).unwrap_or_default(),
            "x": shot.x + l as i32, "y": shot.y + t as i32, "width": (r - l) as i32, "height": (b - t) as i32,
            "words": words,
        }));
    }
    let text = lines.iter().filter_map(|l| l["text"].as_str()).collect::<Vec<_>>().join("\n");
    Ok(json!({"text": text, "lines": lines}))
}

/// Finds text on screen by OCR; returns the center of each matching line/word.
pub fn find_text(shot: &Shot, needle: &str) -> Result<Vec<(String, i32, i32)>, ToolError> {
    let found = ocr(shot)?;
    let n = needle.to_lowercase();
    let mut hits = Vec::new();
    for line in found["lines"].as_array().into_iter().flatten() {
        let text = line["text"].as_str().unwrap_or_default();
        if !text.to_lowercase().contains(&n) {
            continue;
        }
        // Prefer the exact word span when the needle is one word.
        let word = line["words"].as_array().into_iter().flatten().find(|w| w["text"].as_str().is_some_and(|t| t.to_lowercase() == n));
        let b = word.unwrap_or(line);
        let cx = b["x"].as_i64().unwrap_or(0) as i32 + b["width"].as_i64().unwrap_or(0) as i32 / 2;
        let cy = b["y"].as_i64().unwrap_or(0) as i32 + b["height"].as_i64().unwrap_or(0) as i32 / 2;
        hits.push((text.to_owned(), cx, cy));
    }
    Ok(hits)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn downscale_keeps_aspect_and_averages() {
        let shot = Shot { x: 10, y: 20, width: 4000, height: 2000, bgra: vec![200; 4000 * 2000 * 4] };
        let small = downscale(&shot, 1280);
        assert_eq!((small.width, small.height, small.x, small.y), (1280, 640, 10, 20));
        assert!(small.bgra.iter().all(|&b| b == 200));
        let tiny = Shot { x: 0, y: 0, width: 3, height: 2, bgra: vec![1; 24] };
        assert_eq!(downscale(&tiny, 1280).width, 3, "small images are not enlarged");
    }
    #[test]
    fn view_points_map_to_the_screen() {
        let dir = std::env::temp_dir().join(format!("maof-view-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("view-1.json"), r#"{"screen":{"x":100,"y":50,"width":2000,"height":1000},"image":{"width":1000,"height":500}}"#).unwrap();
        assert_eq!(view_point(&dir, "view-1", 0, 0).unwrap(), (101, 51));
        assert_eq!(view_point(&dir, "view-1", 500, 250).unwrap(), (1101, 551));
        assert!(view_point(&dir, "view-1", 1000, 0).is_err());
        assert_eq!(view_point(&dir, "view-2", 1, 1).unwrap_err().code, "ViewNotFound");
        std::fs::remove_dir_all(dir).ok();
    }
}
