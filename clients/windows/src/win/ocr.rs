//! Built-in Windows 10/11 OCR fallback (`Windows.Media.Ocr`).
//! Zero downloaded models, minimal idle RAM (engine and bitmap are released
//! immediately after each recognition call). Used automatically when a window
//! has a sparse UI Automation tree (Electron, Canvas, PDFs, custom UIs).

use ashborn_client_core::privacy::{AxNode, TargetBinding};
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject,
    GetDC, ReleaseDC, SRCCOPY, SelectObject, StretchBlt,
};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

use crate::frame::{self, Bgra};

/// Hard cap on OCR lines emitted into an AX tree to keep RAM and prompt size bounded.
pub const MAX_OCR_LINES: usize = 80;
/// Run OCR fallback when UIA yields at most this many actionable leaf nodes.
pub const SPARSE_UIA_THRESHOLD: usize = 2;
/// Also run OCR fallback when a window looks like chrome + canvas/PDF:
/// few interactive controls inside a small total tree.
pub const SPARSE_INTERACTIVE_THRESHOLD: usize = 6;
pub const SPARSE_TREE_CAP: usize = 24;

/// Pure decision helper: run OCR fallback only when UIA grounding is sparse.
pub fn should_run_ocr_fallback(uia_count: usize) -> bool {
    uia_count <= SPARSE_UIA_THRESHOLD
}

fn count_tree_nodes(nodes: &[AxNode]) -> (usize, usize) {
    let mut total = 0usize;
    let mut interactive = 0usize;
    for n in nodes {
        total += 1;
        if matches!(
            n.role.as_str(),
            "button"
                | "field"
                | "combobox"
                | "link"
                | "menuitem"
                | "tab"
                | "checkbox"
                | "radio"
                | "cell"
                | "row"
                | "slider"
                | "AXSearchField"
        ) {
            interactive += 1;
        }
        let (ct, ci) = count_tree_nodes(&n.children);
        total += ct;
        interactive += ci;
    }
    (total, interactive)
}

/// Smarter sparse-tree heuristic: triggers OCR for nearly empty trees (`<= 2`)
/// and for Electron/PDF/canvas windows that expose only a few titlebar/chrome controls.
pub fn should_run_ocr_for_tree(nodes: &[AxNode]) -> bool {
    let (total, interactive) = count_tree_nodes(nodes);
    total <= SPARSE_UIA_THRESHOLD || (total <= SPARSE_TREE_CAP && interactive <= SPARSE_INTERACTIVE_THRESHOLD)
}

fn collect_existing_titles(nodes: &[AxNode], out: &mut Vec<(String, i64, i64)>) {
    for n in nodes {
        if let Some(t) = n.title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let cx = n.rect[0] + n.rect[2] / 2;
            let cy = n.rect[1] + n.rect[3] / 2;
            out.push((t.to_ascii_lowercase(), cx, cy));
        }
        collect_existing_titles(&n.children, out);
    }
}

/// Drop OCR nodes that duplicate an existing UIA node's text at nearly the same position.
pub fn dedup_ocr_nodes(existing: &[AxNode], ocr_nodes: Vec<AxNode>) -> Vec<AxNode> {
    let mut seen = Vec::new();
    collect_existing_titles(existing, &mut seen);
    ocr_nodes
        .into_iter()
        .filter(|n| {
            let Some(t) = n.title.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
                return false;
            };
            let lower = t.to_ascii_lowercase();
            let cx = n.rect[0] + n.rect[2] / 2;
            let cy = n.rect[1] + n.rect[3] / 2;
            !seen
                .iter()
                .any(|(et, ex, ey)| et == &lower && (ex - cx).abs() <= 24 && (ey - cy).abs() <= 24)
        })
        .collect()
}

/// Pure helper mapping one recognized OCR line and its bounding box into an `AxNode`
/// scaled into `frame_size` coordinates.
pub fn ocr_line_to_node(
    text: &str,
    rect_px: [f64; 4],
    src_size: [u32; 2],
    frame_size: [u32; 2],
    owner: Option<TargetBinding>,
) -> Option<AxNode> {
    let trimmed = text.trim();
    if trimmed.is_empty() || src_size[0] == 0 || src_size[1] == 0 {
        return None;
    }
    let sx = frame_size[0] as f64 / src_size[0] as f64;
    let sy = frame_size[1] as f64 / src_size[1] as f64;
    let x = (rect_px[0] * sx).round() as i64;
    let y = (rect_px[1] * sy).round() as i64;
    let w = (rect_px[2] * sx).round().max(1.0) as i64;
    let h = (rect_px[3] * sy).round().max(1.0) as i64;
    Some(AxNode {
        role: "text".into(),
        title: Some(trimmed.chars().take(120).collect()),
        label: Some("ocr".into()),
        placeholder: None,
        id: None,
        value: None,
        enabled: true,
        secure: false,
        owner,
        rect: [x, y, w, h],
        dialog: false,
        children: Vec::new(),
    })
}

/// Recognize text lines from an in-memory BGRA image using `Windows.Media.Ocr`.
/// Automatically downscales under low RAM to keep peak footprint tiny.
pub fn extract_nodes_from_bgra(
    img: &Bgra,
    frame_size: [u32; 2],
    owner: Option<TargetBinding>,
) -> Result<Vec<AxNode>, String> {
    if img.width == 0 || img.height == 0 || img.data.is_empty() {
        return Ok(Vec::new());
    }
    let cap = frame::adaptive_max_edge(frame::available_ram_mb()).min(1280);
    let scaled = frame::fit(img.clone(), cap);
    let src_size = [scaled.width, scaled.height];

    let engine =
        OcrEngine::TryCreateFromUserProfileLanguages().map_err(|e| format!("ocr: Windows OCR unavailable: {e}"))?;
    let writer = DataWriter::new().map_err(|e| format!("ocr: DataWriter: {e}"))?;
    writer
        .WriteBytes(&scaled.data)
        .map_err(|e| format!("ocr: WriteBytes: {e}"))?;
    let buf = writer.DetachBuffer().map_err(|e| format!("ocr: DetachBuffer: {e}"))?;
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &buf,
        BitmapPixelFormat::Bgra8,
        scaled.width as i32,
        scaled.height as i32,
    )
    .map_err(|e| format!("ocr: SoftwareBitmap: {e}"))?;
    let op = engine
        .RecognizeAsync(&bitmap)
        .map_err(|e| format!("ocr: RecognizeAsync: {e}"))?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        match op.Status() {
            Ok(s) if s.0 == 0 => {
                // AsyncStatus::Started
                if std::time::Instant::now() >= deadline {
                    return Err("ocr: timed out".into());
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            _ => break,
        }
    }
    let res = op.GetResults().map_err(|e| format!("ocr: recognize failed: {e}"))?;
    let lines = res.Lines().map_err(|e| format!("ocr: Lines: {e}"))?;
    let mut out = Vec::with_capacity(lines.Size().unwrap_or(0).min(MAX_OCR_LINES as u32) as usize);
    for line in lines {
        if out.len() >= MAX_OCR_LINES {
            break;
        }
        let Ok(text) = line.Text() else { continue };
        let Ok(words) = line.Words() else { continue };
        let mut min_x = f64::MAX;
        let mut min_y = f64::MAX;
        let mut max_x = 0.0_f64;
        let mut max_y = 0.0_f64;
        let mut any = false;
        for word in words {
            let Ok(r) = word.BoundingRect() else { continue };
            any = true;
            min_x = min_x.min(r.X as f64);
            min_y = min_y.min(r.Y as f64);
            max_x = max_x.max((r.X + r.Width) as f64);
            max_y = max_y.max((r.Y + r.Height) as f64);
        }
        if !any {
            continue;
        }
        if let Some(node) = ocr_line_to_node(
            &text.to_string_lossy(),
            [min_x, min_y, (max_x - min_x).max(1.0), (max_y - min_y).max(1.0)],
            src_size,
            frame_size,
            owner,
        ) {
            out.push(node);
        }
    }
    Ok(out)
}

/// Capture a lightweight screen region via GDI into a downscaled BGRA buffer and
/// run `Windows.Media.Ocr` on it. Releases the DIB immediately after OCR finishes.
pub fn ocr_region(region: [f64; 4], frame_size: [u32; 2], owner: Option<TargetBinding>) -> Result<Vec<AxNode>, String> {
    let sx = region[0].round() as i32;
    let sy = region[1].round() as i32;
    let sw = region[2].round() as i32;
    let sh = region[3].round() as i32;
    if sw <= 0 || sh <= 0 {
        return Ok(Vec::new());
    }
    let cap = frame::adaptive_max_edge(frame::available_ram_mb()).min(1280) as i32;
    let max_dim = sw.max(sh);
    let (dw, dh) = if max_dim > cap {
        let scale = cap as f64 / max_dim as f64;
        (
            ((sw as f64 * scale).round() as i32).max(1),
            ((sh as f64 * scale).round() as i32).max(1),
        )
    } else {
        (sw, sh)
    };

    // Guard: don't OCR if there's no foreground window at all.
    let fg = unsafe { GetForegroundWindow() };
    if fg == HWND::default() {
        return Ok(Vec::new());
    }

    let bgra = unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.0.is_null() {
            return Err("ocr: GetDC failed".into());
        }
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        if mem_dc.0.is_null() {
            let _ = ReleaseDC(None, screen_dc);
            return Err("ocr: CreateCompatibleDC failed".into());
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: dw,
                biHeight: -dh, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let Ok(hbmp) = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);
            return Err("ocr: CreateDIBSection failed".into());
        };
        let old = SelectObject(mem_dc, hbmp.into());
        let ok = StretchBlt(mem_dc, 0, 0, dw, dh, Some(screen_dc), sx, sy, sw, sh, SRCCOPY).as_bool();
        let data = if ok && !bits.is_null() {
            let len = (dw as usize) * (dh as usize) * 4;
            std::slice::from_raw_parts(bits as *const u8, len).to_vec()
        } else {
            Vec::new()
        };
        SelectObject(mem_dc, old);
        let _ = DeleteObject(hbmp.into());
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);
        Bgra {
            width: dw as u32,
            height: dh as u32,
            data,
        }
    };
    if bgra.data.is_empty() {
        return Ok(Vec::new());
    }
    extract_nodes_from_bgra(&bgra, frame_size, owner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_run_ocr_only_when_uia_sparse() {
        assert!(should_run_ocr_fallback(0));
        assert!(should_run_ocr_fallback(2));
        assert!(!should_run_ocr_fallback(3));
        assert!(!should_run_ocr_fallback(25));
    }

    #[test]
    fn ocr_line_to_node_maps_rect_and_trims_text() {
        let node = ocr_line_to_node(
            "  Sign In  ",
            [100.0, 50.0, 80.0, 20.0],
            [1000, 500],
            [2000, 1000],
            None,
        )
        .unwrap();
        assert_eq!(node.role, "text");
        assert_eq!(node.title.as_deref(), Some("Sign In"));
        assert_eq!(node.label.as_deref(), Some("ocr"));
        assert_eq!(node.rect, [200, 100, 160, 40]);
        assert!(ocr_line_to_node("   ", [0.0, 0.0, 10.0, 10.0], [100, 100], [100, 100], None).is_none());
    }

    #[test]
    fn sparse_tree_heuristic_catches_chrome_plus_canvas_and_dedups_overlap() {
        let make = |role: &str, title: &str, rect: [i64; 4]| AxNode {
            role: role.into(),
            title: Some(title.into()),
            label: None,
            placeholder: None,
            id: None,
            value: None,
            enabled: true,
            secure: false,
            owner: None,
            rect,
            dialog: false,
            children: Vec::new(),
        };
        // Window with only 3 chrome buttons + 1 pane still triggers OCR.
        let chrome = vec![
            make("button", "Minimize", [10, 0, 20, 20]),
            make("button", "Maximize", [35, 0, 20, 20]),
            make("button", "Close", [60, 0, 20, 20]),
            make("group", "Canvas", [0, 30, 800, 600]),
        ];
        assert!(should_run_ocr_for_tree(&chrome));

        // Rich UIA tree with 8 interactive buttons skips OCR.
        let rich: Vec<AxNode> = (0..8).map(|i| make("button", &format!("B{i}"), [i * 40, 0, 30, 20])).collect();
        assert!(!should_run_ocr_for_tree(&rich));

        let ocr = vec![
            make("text", "Close", [62, 2, 18, 18]),     // overlaps existing UIA node
            make("text", "Submit", [400, 300, 60, 24]), // new content
        ];
        let filtered = dedup_ocr_nodes(&chrome, ocr);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].title.as_deref(), Some("Submit"));
    }
}
