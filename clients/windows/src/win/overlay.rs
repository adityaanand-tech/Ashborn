//! Click-through, capture-excluded Win32 overlay rendering anti-aliased
//! multi-cue visual guides via `UpdateLayeredWindow` (premultiplied ARGB DIB)
//! with smooth fade-in / fade-out animations.

use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use ashborn_client_core::plan::PlannedEvent;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET,
    DeleteDC, DeleteObject, DrawTextW, FF_DONTCARE, FW_SEMIBOLD, FillRect, GetStockObject, HFONT, OUT_DEFAULT_PRECIS,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GWLP_USERDATA, GetMessageW, GetWindowLongPtrW, KillTimer, MSG,
    PostMessageW, RegisterClassW, SW_HIDE, SetTimer, SetWindowDisplayAffinity, SetWindowLongPtrW, ShowWindow,
    TranslateMessage, WINDOW_DISPLAY_AFFINITY, WM_APP, WM_DESTROY, WM_TIMER, WNDCLASSW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

const WM_APP_REFRESH: u32 = WM_APP + 10;
const WM_APP_CLEAR: u32 = WM_APP + 11;
const TIMER_ANIM: usize = 1;
const ANIM_INTERVAL_MS: u32 = 33; // ~30 FPS while cues animate
const DRIVE_HINT_MS: u32 = 950;
const GUIDE_CUE_MS: u32 = 3_600;
const KEEP_CUE_MS: u32 = 600_000; // stays visible until erased or cleared
const DEFAULT_CORAL: [u8; 3] = [255, 98, 51];
const MAX_CUES: usize = 16;
const ULW_ALPHA_FLAG: u32 = 0x0000_0002;
const AC_SRC_OVER_OP: u8 = 0x00;
const AC_SRC_ALPHA_FLAG: u8 = 0x01;

#[repr(C)]
struct BlendFunction {
    blend_op: u8,
    blend_flags: u8,
    source_constant_alpha: u8,
    alpha_format: u8,
}

#[repr(C)]
struct BitmapInfoHeader {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_pels_per_meter: i32,
    y_pels_per_meter: i32,
    clr_used: u32,
    clr_important: u32,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn UpdateLayeredWindow(
        hwnd: HWND,
        hdc_dst: *mut c_void,
        ppt_dst: *const POINT,
        psize: *const SIZE,
        hdc_src: *mut c_void,
        ppt_src: *const POINT,
        cr_key: COLORREF,
        pblend: *const BlendFunction,
        dw_flags: u32,
    ) -> i32;
}

#[derive(Clone)]
enum OverlayShape {
    Point(i32, i32),
    Box { x: i32, y: i32, w: i32, h: i32 },
    Circle { cx: i32, cy: i32, r: i32 },
    Ellipse { x: i32, y: i32, w: i32, h: i32 },
    Line { x1: i32, y1: i32, x2: i32, y2: i32 },
    Arrow { x1: i32, y1: i32, x2: i32, y2: i32 },
    Step { k: u32, x: i32, y: i32 },
    Label { x: i32, y: i32 },
    Stroke {
        pts: Vec<(i32, i32)>,
        width: f32,
        marker: bool,
    },
}

#[derive(Clone)]
struct OverlayCue {
    shape: OverlayShape,
    label: String,
    id: Option<String>,
    rgb: [u8; 3],
    created_at: Instant,
    duration_ms: u32,
}

static STATE: OnceLock<(isize, Mutex<Vec<OverlayCue>>)> = OnceLock::new();
static STARTED: OnceLock<()> = OnceLock::new();

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Smooth alpha curve: 120 ms fade-in, steady hold, 280 ms fade-out.
pub fn cue_alpha(elapsed_ms: u32, duration_ms: u32) -> f32 {
    if duration_ms == 0 || elapsed_ms >= duration_ms {
        return 0.0;
    }
    let fade_in = (elapsed_ms as f32 / 120.0).clamp(0.0, 1.0);
    let remaining = duration_ms.saturating_sub(elapsed_ms);
    let fade_out = (remaining as f32 / 280.0).clamp(0.0, 1.0);
    fade_in.min(fade_out)
}

/// Pure helper extracting a screen point and concise action label from planned events.
pub fn hint_for_events(events: &[PlannedEvent]) -> Option<(Option<(i32, i32)>, &'static str)> {
    let mut point: Option<(i32, i32)> = None;
    let mut label: Option<&'static str> = None;
    for ev in events {
        match ev {
            PlannedEvent::MouseMove { x, y } => {
                point = Some((x.round() as i32, y.round() as i32));
                label.get_or_insert("Move");
            }
            PlannedEvent::MouseDown { .. } => label = Some("Click"),
            PlannedEvent::Scroll { .. } => {
                label.get_or_insert("Scroll");
            }
            PlannedEvent::KeyDown { .. } => {
                label.get_or_insert("Key");
            }
            PlannedEvent::Unicode { .. } => {
                label.get_or_insert("Type");
            }
            _ => {}
        }
    }
    label.map(|l| (point, l))
}

/// Compute the 3 vertices of an arrowhead triangle pointing from `(x1, y1)` to `(x2, y2)`.
pub fn arrow_head_points(x1: i32, y1: i32, x2: i32, y2: i32) -> [(i32, i32); 3] {
    let dx = (x2 - x1) as f64;
    let dy = (y2 - y1) as f64;
    let len = dx.hypot(dy).max(1.0);
    let ux = dx / len;
    let uy = dy / len;
    let px = -uy;
    let py = ux;
    let head_len = 15.0;
    let half_w = 7.5;
    let bx = x2 as f64 - ux * head_len;
    let by = y2 as f64 - uy * head_len;
    [
        (x2, y2),
        ((bx + px * half_w).round() as i32, (by + py * half_w).round() as i32),
        ((bx - px * half_w).round() as i32, (by - py * half_w).round() as i32),
    ]
}

fn cue_bounds(c: &OverlayCue) -> (i32, i32, i32, i32) {
    let extra_w = if c.label.trim().is_empty() { 0 } else { 240 };
    let extra_top = if c.label.trim().is_empty() { 0 } else { 32 };
    match c.shape {
        OverlayShape::Point(x, y) => (x - 24, y - 24 - extra_top, x + 28 + extra_w, y + 28),
        OverlayShape::Box { x, y, w, h } | OverlayShape::Ellipse { x, y, w, h } => {
            (x - 10, y - 10 - extra_top, (x + w + 10).max(x + extra_w), y + h + 10)
        }
        OverlayShape::Circle { cx, cy, r } => (
            cx - r - 12,
            cy - r - 12 - extra_top,
            (cx + r + 12).max(cx - r + extra_w),
            cy + r + 12,
        ),
        OverlayShape::Arrow { x1, y1, x2, y2 } | OverlayShape::Line { x1, y1, x2, y2 } => {
            let l = x1.min(x2) - 18;
            let t = y1.min(y2) - 18 - extra_top;
            let r = (x1.max(x2) + 18).max(l + extra_w);
            let b = y1.max(y2) + 18;
            (l, t, r, b)
        }
        OverlayShape::Step { x, y, .. } => (x - 20, y - 20, x + 24 + extra_w, y + 20),
        OverlayShape::Label { x, y } => (x - 4, y - 4, x + extra_w.max(120), y + 32),
        OverlayShape::Stroke { ref pts, width, .. } => {
            let pad = width.ceil() as i32 + 6;
            let (mut l, mut t, mut r, mut b) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
            for &(px, py) in pts {
                l = l.min(px - pad);
                t = t.min(py - pad);
                r = r.max(px + pad);
                b = b.max(py + pad);
            }
            if l > r { (0, 0, 1, 1) } else { (l, t, r, b) }
        }
    }
}

/// Union bounding box across all active cues: `(left, top, width, height)`.
fn union_bounds(cues: &[OverlayCue]) -> Option<(i32, i32, i32, i32)> {
    let mut it = cues.iter().map(cue_bounds);
    let (mut l, mut t, mut r, mut b) = it.next()?;
    for (cl, ct, cr, cb) in it {
        l = l.min(cl);
        t = t.min(ct);
        r = r.max(cr);
        b = b.max(cb);
    }
    let w = (r - l).clamp(1, 2400);
    let h = (b - t).clamp(1, 1600);
    Some((l, t, w, h))
}

/// Premultiplied BGRA software canvas for anti-aliased overlay rendering.
struct Canvas {
    w: usize,
    h: usize,
    px: Vec<u8>,
}

impl Canvas {
    fn new(w: usize, h: usize) -> Self {
        Self {
            w,
            h,
            px: vec![0u8; w * h * 4],
        }
    }

    #[inline]
    fn blend(&mut self, x: i32, y: i32, r: u8, g: u8, b: u8, alpha: f32) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 || alpha <= 0.002 {
            return;
        }
        let sa = alpha.clamp(0.0, 1.0);
        let inv = 1.0 - sa;
        let idx = (y as usize * self.w + x as usize) * 4;
        // Premultiplied src-over compositing.
        let out_b = (b as f32 * sa) + (self.px[idx] as f32 * inv);
        let out_g = (g as f32 * sa) + (self.px[idx + 1] as f32 * inv);
        let out_r = (r as f32 * sa) + (self.px[idx + 2] as f32 * inv);
        let out_a = (255.0 * sa) + (self.px[idx + 3] as f32 * inv);
        self.px[idx] = out_b.round().clamp(0.0, 255.0) as u8;
        self.px[idx + 1] = out_g.round().clamp(0.0, 255.0) as u8;
        self.px[idx + 2] = out_r.round().clamp(0.0, 255.0) as u8;
        self.px[idx + 3] = out_a.round().clamp(0.0, 255.0) as u8;
    }

    fn fill_circle(&mut self, cx: f32, cy: f32, rad: f32, rgb: [u8; 3], a: f32) {
        let min_x = (cx - rad - 2.0).floor() as i32;
        let max_x = (cx + rad + 2.0).ceil() as i32;
        let min_y = (cy - rad - 2.0).floor() as i32;
        let max_y = (cy + rad + 2.0).ceil() as i32;
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                let d = ((x as f32 + 0.5) - cx).hypot((y as f32 + 0.5) - cy) - rad;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend(x, y, rgb[0], rgb[1], rgb[2], a * cov);
                }
            }
        }
    }

    fn stroke_ellipse(&mut self, rect: [f32; 4], stroke: f32, rgb: [u8; 3], a: f32) {
        let [x, y, w, h] = rect;
        let rx = (w * 0.5).max(1.0);
        let ry = (h * 0.5).max(1.0);
        let cx = x + rx;
        let cy = y + ry;
        let half = stroke * 0.5;
        let pad = half + 2.0;
        for py in (y - pad).floor() as i32..=(y + h + pad).ceil() as i32 {
            for px in (x - pad).floor() as i32..=(x + w + pad).ceil() as i32 {
                let nx = ((px as f32 + 0.5) - cx) / rx;
                let ny = ((py as f32 + 0.5) - cy) / ry;
                let len = nx.hypot(ny);
                if len < 0.0001 {
                    continue;
                }
                let grad = (nx / rx).hypot(ny / ry).max(0.0001);
                let dist = ((len - 1.0) / grad).abs() - half;
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend(px, py, rgb[0], rgb[1], rgb[2], a * cov);
                }
            }
        }
    }

    fn stroke_circle(&mut self, cx: f32, cy: f32, rad: f32, stroke: f32, rgb: [u8; 3], a: f32) {
        let half = stroke * 0.5;
        let min_x = (cx - rad - half - 2.0).floor() as i32;
        let max_x = (cx + rad + half + 2.0).ceil() as i32;
        let min_y = (cy - rad - half - 2.0).floor() as i32;
        let max_y = (cy + rad + half + 2.0).ceil() as i32;
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                let d = (((x as f32 + 0.5) - cx).hypot((y as f32 + 0.5) - cy) - rad).abs() - half;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend(x, y, rgb[0], rgb[1], rgb[2], a * cov);
                }
            }
        }
    }

    fn sd_round_rect(px: f32, py: f32, cx: f32, cy: f32, hw: f32, hh: f32, rad: f32) -> f32 {
        let qx = (px - cx).abs() - (hw - rad);
        let qy = (py - cy).abs() - (hh - rad);
        qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - rad
    }

    fn fill_round_rect(&mut self, rect: [f32; 4], rad: f32, rgb: [u8; 3], a: f32) {
        let [x, y, w, h] = rect;
        let cx = x + w * 0.5;
        let cy = y + h * 0.5;
        let hw = w * 0.5;
        let hh = h * 0.5;
        let rr = rad.min(hw).min(hh);
        for py in (y - 2.0).floor() as i32..=(y + h + 2.0).ceil() as i32 {
            for px in (x - 2.0).floor() as i32..=(x + w + 2.0).ceil() as i32 {
                let d = Self::sd_round_rect(px as f32 + 0.5, py as f32 + 0.5, cx, cy, hw, hh, rr);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend(px, py, rgb[0], rgb[1], rgb[2], a * cov);
                }
            }
        }
    }

    fn stroke_round_rect(&mut self, rect: [f32; 4], rad: f32, stroke: f32, rgb: [u8; 3], a: f32) {
        let [x, y, w, h] = rect;
        let cx = x + w * 0.5;
        let cy = y + h * 0.5;
        let hw = w * 0.5;
        let hh = h * 0.5;
        let rr = rad.min(hw).min(hh);
        let half = stroke * 0.5;
        for py in (y - half - 2.0).floor() as i32..=(y + h + half + 2.0).ceil() as i32 {
            for px in (x - half - 2.0).floor() as i32..=(x + w + half + 2.0).ceil() as i32 {
                let d = Self::sd_round_rect(px as f32 + 0.5, py as f32 + 0.5, cx, cy, hw, hh, rr).abs() - half;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend(px, py, rgb[0], rgb[1], rgb[2], a * cov);
                }
            }
        }
    }

    fn draw_segment(&mut self, from: (f32, f32), to: (f32, f32), stroke: f32, rgb: [u8; 3], a: f32) {
        let (x1, y1) = from;
        let (x2, y2) = to;
        let half = stroke * 0.5;
        let min_x = (x1.min(x2) - half - 2.0).floor() as i32;
        let max_x = (x1.max(x2) + half + 2.0).ceil() as i32;
        let min_y = (y1.min(y2) - half - 2.0).floor() as i32;
        let max_y = (y1.max(y2) + half + 2.0).ceil() as i32;
        let vx = x2 - x1;
        let vy = y2 - y1;
        let vv = (vx * vx + vy * vy).max(0.0001);
        for py in min_y..=max_y {
            for px in min_x..=max_x {
                let fx = px as f32 + 0.5;
                let fy = py as f32 + 0.5;
                let t = (((fx - x1) * vx + (fy - y1) * vy) / vv).clamp(0.0, 1.0);
                let dx = fx - (x1 + vx * t);
                let dy = fy - (y1 + vy * t);
                let d = dx.hypot(dy) - half;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend(px, py, rgb[0], rgb[1], rgb[2], a * cov);
                }
            }
        }
    }

    fn fill_triangle(&mut self, p0: (f32, f32), p1: (f32, f32), p2: (f32, f32), rgb: [u8; 3], a: f32) {
        let min_x = p0.0.min(p1.0).min(p2.0).floor() as i32 - 1;
        let max_x = p0.0.max(p1.0).max(p2.0).ceil() as i32 + 1;
        let min_y = p0.1.min(p1.1).min(p2.1).floor() as i32 - 1;
        let max_y = p0.1.max(p1.1).max(p2.1).ceil() as i32 + 1;
        let edge = |ax: f32, ay: f32, bx: f32, by: f32, px: f32, py: f32| -> f32 {
            (px - ax) * (by - ay) - (py - ay) * (bx - ax)
        };
        let area = edge(p0.0, p0.1, p1.0, p1.1, p2.0, p2.1);
        let sign = if area >= 0.0 { 1.0 } else { -1.0 };
        for py in min_y..=max_y {
            for px in min_x..=max_x {
                let fx = px as f32 + 0.5;
                let fy = py as f32 + 0.5;
                let d0 = edge(p0.0, p0.1, p1.0, p1.1, fx, fy) * sign;
                let d1 = edge(p1.0, p1.1, p2.0, p2.1, fx, fy) * sign;
                let d2 = edge(p2.0, p2.1, p0.0, p0.1, fx, fy) * sign;
                if d0 >= 0.0 && d1 >= 0.0 && d2 >= 0.0 {
                    self.blend(px, py, rgb[0], rgb[1], rgb[2], a);
                }
            }
        }
    }

    fn draw_pill_text(&mut self, text: &str, pill_x: i32, pill_y: i32, font_raw: isize, alpha: f32) {
        let label = format!("Ashborn · {text}");
        let pill_w = (label.len() as i32 * 8 + 26).clamp(112, 240);
        let pill_h = 26;
        // Soft drop shadow + white pill + coral hairline border.
        self.fill_round_rect(
            [pill_x as f32, pill_y as f32 + 1.5, pill_w as f32, pill_h as f32],
            13.0,
            [21, 23, 28],
            0.16 * alpha,
        );
        self.fill_round_rect(
            [pill_x as f32, pill_y as f32, pill_w as f32, pill_h as f32],
            13.0,
            [255, 255, 255],
            0.97 * alpha,
        );
        self.stroke_round_rect(
            [pill_x as f32, pill_y as f32, pill_w as f32, pill_h as f32],
            13.0,
            1.2,
            [255, 98, 51],
            0.95 * alpha,
        );

        // Render text mask into scratch DIB (white text on black -> luminance alpha).
        let tw = (pill_w - 16).max(8);
        let th = pill_h;
        let bmi = BitmapInfoHeader {
            size: std::mem::size_of::<BitmapInfoHeader>() as u32,
            width: tw,
            height: -th,
            planes: 1,
            bit_count: 32,
            compression: 0,
            size_image: (tw * th * 4) as u32,
            x_pels_per_meter: 0,
            y_pels_per_meter: 0,
            clr_used: 0,
            clr_important: 0,
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return;
            }
            let bmp = CreateDIBSection(
                Some(dc),
                &bmi as *const _ as *const _,
                windows::Win32::Graphics::Gdi::DIB_USAGE(0),
                &mut bits,
                None,
                0,
            );
            if let Ok(hbm) = bmp
                && !bits.is_null()
            {
                let old_bm = SelectObject(dc, hbm.into());
                let black = GetStockObject(windows::Win32::Graphics::Gdi::BLACK_BRUSH);
                let _ = FillRect(
                    dc,
                    &RECT {
                        left: 0,
                        top: 0,
                        right: tw,
                        bottom: th,
                    },
                    windows::Win32::Graphics::Gdi::HBRUSH(black.0),
                );
                let old_f = if font_raw != 0 {
                    Some(SelectObject(dc, HFONT(font_raw as *mut _).into()))
                } else {
                    None
                };
                SetBkMode(dc, TRANSPARENT);
                SetTextColor(dc, COLORREF(0x00FF_FFFF));
                let mut wtxt = wide(&label);
                let mut rc = RECT {
                    left: 0,
                    top: 0,
                    right: tw,
                    bottom: th,
                };
                let _ = DrawTextW(
                    dc,
                    &mut wtxt[..label.encode_utf16().count()],
                    &mut rc,
                    windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(
                        0x0000_8024, /* END_ELLIPSIS | SINGLELINE | VCENTER */
                    ),
                );
                let mask = std::slice::from_raw_parts(bits.cast::<u8>(), (tw * th * 4) as usize);
                for ty in 0..th {
                    for tx in 0..tw {
                        let cov = mask[(ty * tw + tx) as usize * 4 + 1] as f32 / 255.0;
                        if cov > 0.02 {
                            self.blend(pill_x + 10 + tx, pill_y + ty, 21, 23, 28, cov * alpha);
                        }
                    }
                }
                if let Some(of) = old_f {
                    SelectObject(dc, of);
                }
                SelectObject(dc, old_bm);
                let _ = DeleteObject(hbm.into());
            }
            let _ = DeleteDC(dc);
        }
    }
}

fn ensure_started() -> Option<&'static (isize, Mutex<Vec<OverlayCue>>)> {
    STARTED.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<isize>();
        let spawned = std::thread::Builder::new()
            .name("ashborn-overlay".into())
            .spawn(move || overlay_thread(tx));
        if spawned.is_ok()
            && let Ok(hwnd_raw) = rx.recv_timeout(Duration::from_millis(800))
            && hwnd_raw != 0
        {
            let _ = STATE.set((hwnd_raw, Mutex::new(Vec::new())));
        }
    });
    STATE.get()
}

fn overlay_thread(tx: std::sync::mpsc::Sender<isize>) {
    let instance: HINSTANCE = match unsafe { GetModuleHandleW(None) } {
        Ok(m) => m.into(),
        Err(_) => {
            let _ = tx.send(0);
            return;
        }
    };
    let class = w!("AshbornAlphaOverlay");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(overlay_wndproc),
        hInstance: instance,
        lpszClassName: class,
        ..Default::default()
    };
    unsafe { RegisterClassW(&wc) };

    let ex = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
    let hwnd = match unsafe {
        CreateWindowExW(
            ex,
            class,
            w!(""),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(instance),
            None,
        )
    } {
        Ok(h) => h,
        Err(_) => {
            let _ = tx.send(0);
            return;
        }
    };

    unsafe {
        // WDA_EXCLUDEFROMCAPTURE (0x11): overlay never pollutes Ashborn screenshots.
        let _ = SetWindowDisplayAffinity(hwnd, WINDOW_DISPLAY_AFFINITY(0x11));
        let font = CreateFontW(
            -13,
            0,
            0,
            0,
            FW_SEMIBOLD.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            FF_DONTCARE.0 as u32,
            w!("Segoe UI"),
        );
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, font.0 as isize);
    }

    let _ = tx.send(hwnd.0 as isize);

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn render_frame(hwnd: HWND) {
    let Some((_, lock)) = STATE.get() else {
        return;
    };
    let now = Instant::now();
    let cues: Vec<OverlayCue> = if let Ok(mut g) = lock.lock() {
        g.retain(|c| now.duration_since(c.created_at).as_millis() < c.duration_ms as u128);
        g.clone()
    } else {
        return;
    };
    if cues.is_empty() {
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_ANIM);
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        return;
    }

    let Some((origin_x, origin_y, width, height)) = union_bounds(&cues) else {
        return;
    };
    let font_raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    let mut canvas = Canvas::new(width as usize, height as usize);

    for cue in &cues {
        let elapsed = now.duration_since(cue.created_at).as_millis() as u32;
        let alpha = cue_alpha(elapsed, cue.duration_ms);
        if alpha <= 0.002 {
            continue;
        }
        let rgb = cue.rgb;
        let glow = [
            rgb[0].saturating_add((255 - rgb[0]) / 3),
            rgb[1].saturating_add((255 - rgb[1]) / 3),
            rgb[2].saturating_add((255 - rgb[2]) / 3),
        ];
        match cue.shape {
            OverlayShape::Point(x, y) => {
                let lx = (x - origin_x) as f32;
                let ly = (y - origin_y) as f32;
                canvas.fill_circle(lx, ly, 16.0, rgb, 0.20 * alpha);
                canvas.stroke_circle(lx, ly, 16.0, 2.0, glow, 0.9 * alpha);
                canvas.fill_circle(lx, ly, 6.0, rgb, alpha);
                if !cue.label.trim().is_empty() {
                    canvas.draw_pill_text(&cue.label, (x - origin_x) + 22, (y - origin_y) - 13, font_raw, alpha);
                }
            }
            OverlayShape::Box { x, y, w, h } => {
                let lx = (x - origin_x) as f32;
                let ly = (y - origin_y) as f32;
                canvas.stroke_round_rect([lx, ly, w as f32, h as f32], 10.0, 5.0, glow, 0.35 * alpha);
                canvas.stroke_round_rect([lx, ly, w as f32, h as f32], 10.0, 2.5, rgb, alpha);
                if !cue.label.trim().is_empty() {
                    canvas.draw_pill_text(&cue.label, x - origin_x, (y - origin_y) - 30, font_raw, alpha);
                }
            }
            OverlayShape::Circle { cx, cy, r } => {
                let lx = (cx - origin_x) as f32;
                let ly = (cy - origin_y) as f32;
                canvas.stroke_circle(lx, ly, r as f32 + 2.0, 5.0, glow, 0.35 * alpha);
                canvas.stroke_circle(lx, ly, r as f32, 3.0, rgb, alpha);
                if !cue.label.trim().is_empty() {
                    canvas.draw_pill_text(&cue.label, cx - r - origin_x, cy - r - origin_y - 32, font_raw, alpha);
                }
            }
            OverlayShape::Ellipse { x, y, w, h } => {
                let lx = (x - origin_x) as f32;
                let ly = (y - origin_y) as f32;
                canvas.stroke_ellipse([lx, ly, w as f32, h as f32], 5.5, glow, 0.35 * alpha);
                canvas.stroke_ellipse([lx, ly, w as f32, h as f32], 2.8, rgb, alpha);
                if !cue.label.trim().is_empty() {
                    canvas.draw_pill_text(&cue.label, x - origin_x, (y - origin_y) - 30, font_raw, alpha);
                }
            }
            OverlayShape::Line { x1, y1, x2, y2 } => {
                let from = ((x1 - origin_x) as f32, (y1 - origin_y) as f32);
                let to = ((x2 - origin_x) as f32, (y2 - origin_y) as f32);
                canvas.draw_segment(from, to, 5.5, glow, 0.32 * alpha);
                canvas.draw_segment(from, to, 3.0, rgb, alpha);
            }
            OverlayShape::Stroke {
                ref pts,
                width,
                marker,
            } => {
                let stroke_a = if marker { 0.42 * alpha } else { alpha };
                for pair in pts.windows(2) {
                    let from = ((pair[0].0 - origin_x) as f32, (pair[0].1 - origin_y) as f32);
                    let to = ((pair[1].0 - origin_x) as f32, (pair[1].1 - origin_y) as f32);
                    if !marker {
                        canvas.draw_segment(from, to, width + 2.0, glow, 0.30 * alpha);
                    }
                    canvas.draw_segment(from, to, width, rgb, stroke_a);
                }
            }
            OverlayShape::Step { k, x, y } => {
                let lx = (x - origin_x) as f32;
                let ly = (y - origin_y) as f32;
                canvas.fill_circle(lx, ly + 1.5, 15.0, [21, 23, 28], 0.18 * alpha);
                canvas.fill_circle(lx, ly, 14.0, rgb, alpha);
                canvas.stroke_circle(lx, ly, 14.0, 2.0, [255, 255, 255], 0.96 * alpha);
                let badge = if cue.label.trim().is_empty() {
                    format!("Step {k}")
                } else {
                    format!("{k}. {}", cue.label.trim())
                };
                canvas.draw_pill_text(&badge, (x - origin_x) + 19, (y - origin_y) - 13, font_raw, alpha);
            }
            OverlayShape::Label { x, y } => {
                if !cue.label.trim().is_empty() {
                    canvas.draw_pill_text(&cue.label, x - origin_x, y - origin_y, font_raw, alpha);
                }
            }
            OverlayShape::Arrow { x1, y1, x2, y2 } => {
                let from = ((x1 - origin_x) as f32, (y1 - origin_y) as f32);
                let to = ((x2 - origin_x) as f32, (y2 - origin_y) as f32);
                canvas.draw_segment(from, to, 6.0, glow, 0.35 * alpha);
                canvas.draw_segment(from, to, 3.6, rgb, alpha);
                let pts = arrow_head_points(x1, y1, x2, y2);
                canvas.fill_triangle(
                    ((pts[0].0 - origin_x) as f32, (pts[0].1 - origin_y) as f32),
                    ((pts[1].0 - origin_x) as f32, (pts[1].1 - origin_y) as f32),
                    ((pts[2].0 - origin_x) as f32, (pts[2].1 - origin_y) as f32),
                    rgb,
                    alpha,
                );
                if !cue.label.trim().is_empty() {
                    canvas.draw_pill_text(
                        &cue.label,
                        x1.min(x2) - origin_x,
                        y1.min(y2) - origin_y - 32,
                        font_raw,
                        alpha,
                    );
                }
            }
        }
    }

    let bmi = BitmapInfoHeader {
        size: std::mem::size_of::<BitmapInfoHeader>() as u32,
        width,
        height: -height,
        planes: 1,
        bit_count: 32,
        compression: 0,
        size_image: canvas.px.len() as u32,
        x_pels_per_meter: 0,
        y_pels_per_meter: 0,
        clr_used: 0,
        clr_important: 0,
    };
    let mut bits: *mut c_void = std::ptr::null_mut();
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return;
        }
        if let Ok(hbm) = CreateDIBSection(
            Some(dc),
            &bmi as *const _ as *const _,
            windows::Win32::Graphics::Gdi::DIB_USAGE(0),
            &mut bits,
            None,
            0,
        ) && !bits.is_null()
        {
            std::ptr::copy_nonoverlapping(canvas.px.as_ptr(), bits.cast(), canvas.px.len());
            let old_bm = SelectObject(dc, hbm.into());
            let dst = POINT {
                x: origin_x,
                y: origin_y,
            };
            let sz = SIZE { cx: width, cy: height };
            let src = POINT { x: 0, y: 0 };
            let blend = BlendFunction {
                blend_op: AC_SRC_OVER_OP,
                blend_flags: 0,
                source_constant_alpha: 255,
                alpha_format: AC_SRC_ALPHA_FLAG,
            };
            let _ = ShowWindow(hwnd, windows::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE);
            let _ = UpdateLayeredWindow(
                hwnd,
                std::ptr::null_mut(),
                &dst,
                &sz,
                dc.0,
                &src,
                COLORREF(0),
                &blend,
                ULW_ALPHA_FLAG,
            );
            SelectObject(dc, old_bm);
            let _ = DeleteObject(hbm.into());
        }
        let _ = DeleteDC(dc);
    }
}

extern "system" fn overlay_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_APP_REFRESH => {
            render_frame(hwnd);
            unsafe {
                let _ = SetTimer(Some(hwnd), TIMER_ANIM, ANIM_INTERVAL_MS, None);
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_ANIM => {
            render_frame(hwnd);
            LRESULT(0)
        }
        WM_APP_CLEAR => {
            if let Some((_, lock)) = STATE.get()
                && let Ok(mut g) = lock.lock()
            {
                g.clear();
            }
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_ANIM);
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let font_raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
            if font_raw != 0 {
                unsafe {
                    let _ = DeleteObject(HFONT(font_raw as *mut _).into());
                }
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn push_cue(cue: OverlayCue, replace_drive_hint: bool) {
    if cfg!(test) {
        return;
    }
    let Some((hwnd_raw, mutex)) = ensure_started() else {
        return;
    };
    if let Ok(mut g) = mutex.lock() {
        let now = Instant::now();
        g.retain(|c| now.duration_since(c.created_at).as_millis() < c.duration_ms as u128);
        if replace_drive_hint {
            g.retain(|c| c.duration_ms > DRIVE_HINT_MS);
        }
        // Replacing a named cue (`@id`) removes its previous drawing first.
        if let Some(ref cid) = cue.id {
            g.retain(|c| c.id.as_deref() != Some(cid.as_str()));
        }
        g.push(cue);
        if g.len() > MAX_CUES {
            let excess = g.len() - MAX_CUES;
            g.drain(0..excess);
        }
    }
    unsafe {
        let _ = PostMessageW(
            Some(HWND(*hwnd_raw as *mut c_void)),
            WM_APP_REFRESH,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

/// Show a transient click-through visual indicator at physical screen coordinates `(x, y)`.
pub fn show_point(x: i32, y: i32, label: &str) {
    push_cue(
        OverlayCue {
            shape: OverlayShape::Point(x, y),
            label: label.to_string(),
            id: None,
            rgb: DEFAULT_CORAL,
            created_at: Instant::now(),
            duration_ms: DRIVE_HINT_MS,
        },
        true,
    );
}

/// Show a transient highlight rectangle in physical screen coordinates `[left, top, right, bottom]`.
pub fn show_rect(left: i32, top: i32, right: i32, bottom: i32, label: &str) {
    let duration_ms = if label.trim().is_empty() {
        GUIDE_CUE_MS
    } else {
        DRIVE_HINT_MS
    };
    push_cue(
        OverlayCue {
            shape: OverlayShape::Box {
                x: left,
                y: top,
                w: (right - left).max(16),
                h: (bottom - top).max(16),
            },
            label: label.to_string(),
            id: None,
            rgb: DEFAULT_CORAL,
            created_at: Instant::now(),
            duration_ms,
        },
        duration_ms == DRIVE_HINT_MS,
    );
}

/// Show a styled Guide-mode highlight rectangle with optional `@id`, RGB color, and `keep`.
pub fn show_rect_styled(
    rect: [i32; 4],
    label: &str,
    id: Option<String>,
    color: Option<[u8; 3]>,
    keep: bool,
) {
    let [left, top, right, bottom] = rect;
    push_cue(
        OverlayCue {
            shape: OverlayShape::Box {
                x: left,
                y: top,
                w: (right - left).max(16),
                h: (bottom - top).max(16),
            },
            label: label.to_string(),
            id,
            rgb: color.unwrap_or(DEFAULT_CORAL),
            created_at: Instant::now(),
            duration_ms: if keep { KEEP_CUE_MS } else { GUIDE_CUE_MS },
        },
        false,
    );
}

/// Show a Guide-mode circle centered at `(cx, cy)` with radius `r` in physical screen pixels.
pub fn show_circle_styled(
    cx: i32,
    cy: i32,
    r: i32,
    label: &str,
    id: Option<String>,
    color: Option<[u8; 3]>,
    keep: bool,
) {
    push_cue(
        OverlayCue {
            shape: OverlayShape::Circle {
                cx,
                cy,
                r: r.clamp(12, 320),
            },
            label: label.to_string(),
            id,
            rgb: color.unwrap_or(DEFAULT_CORAL),
            created_at: Instant::now(),
            duration_ms: if keep { KEEP_CUE_MS } else { GUIDE_CUE_MS },
        },
        false,
    );
}

/// Show a Guide-mode circle centered at `(cx, cy)` with radius `r` in physical screen pixels.
pub fn show_circle(cx: i32, cy: i32, r: i32, label: &str) {
    show_circle_styled(cx, cy, r, label, None, None, false);
}

/// Show a Guide-mode arrow pointing from `(x1, y1)` to `(x2, y2)` in physical screen pixels.
pub fn show_arrow_styled(
    pts: [i32; 4],
    label: &str,
    id: Option<String>,
    color: Option<[u8; 3]>,
    keep: bool,
) {
    let [x1, y1, x2, y2] = pts;
    push_cue(
        OverlayCue {
            shape: OverlayShape::Arrow { x1, y1, x2, y2 },
            label: label.to_string(),
            id,
            rgb: color.unwrap_or(DEFAULT_CORAL),
            created_at: Instant::now(),
            duration_ms: if keep { KEEP_CUE_MS } else { GUIDE_CUE_MS },
        },
        false,
    );
}

/// Show a Guide-mode arrow pointing from `(x1, y1)` to `(x2, y2)` in physical screen pixels.
pub fn show_arrow(x1: i32, y1: i32, x2: i32, y2: i32, label: &str) {
    show_arrow_styled([x1, y1, x2, y2], label, None, None, false);
}

/// Show a Guide-mode ellipse bounded by `[x, y, w, h]` in physical screen pixels.
pub fn show_ellipse_styled(
    rect: [i32; 4],
    label: &str,
    id: Option<String>,
    color: Option<[u8; 3]>,
    keep: bool,
) {
    let [x, y, w, h] = rect;
    push_cue(
        OverlayCue {
            shape: OverlayShape::Ellipse {
                x,
                y,
                w: w.max(16),
                h: h.max(16),
            },
            label: label.to_string(),
            id,
            rgb: color.unwrap_or(DEFAULT_CORAL),
            created_at: Instant::now(),
            duration_ms: if keep { KEEP_CUE_MS } else { GUIDE_CUE_MS },
        },
        false,
    );
}

/// Show a Guide-mode ellipse bounded by `[x, y, w, h]` in physical screen pixels.
pub fn show_ellipse(x: i32, y: i32, w: i32, h: i32, label: &str) {
    show_ellipse_styled([x, y, w, h], label, None, None, false);
}

/// Show a Guide-mode line segment from `(x1, y1)` to `(x2, y2)` in physical screen pixels.
pub fn show_line_styled(pts: [i32; 4], id: Option<String>, color: Option<[u8; 3]>, keep: bool) {
    let [x1, y1, x2, y2] = pts;
    push_cue(
        OverlayCue {
            shape: OverlayShape::Line { x1, y1, x2, y2 },
            label: String::new(),
            id,
            rgb: color.unwrap_or(DEFAULT_CORAL),
            created_at: Instant::now(),
            duration_ms: if keep { KEEP_CUE_MS } else { GUIDE_CUE_MS },
        },
        false,
    );
}

/// Show a Guide-mode line segment from `(x1, y1)` to `(x2, y2)` in physical screen pixels.
pub fn show_line(x1: i32, y1: i32, x2: i32, y2: i32) {
    show_line_styled([x1, y1, x2, y2], None, None, false);
}

/// Show a freehand polyline (`stroke`, `pen`, `marker`) in physical screen pixels.
pub fn show_stroke(
    pts: Vec<(i32, i32)>,
    width: f32,
    marker: bool,
    id: Option<String>,
    color: Option<[u8; 3]>,
    keep: bool,
) {
    if pts.len() < 2 {
        return;
    }
    push_cue(
        OverlayCue {
            shape: OverlayShape::Stroke {
                pts,
                width: width.clamp(1.0, 24.0),
                marker,
            },
            label: String::new(),
            id,
            rgb: color.unwrap_or(if marker { [245, 194, 42] } else { DEFAULT_CORAL }),
            created_at: Instant::now(),
            duration_ms: if keep { KEEP_CUE_MS } else { GUIDE_CUE_MS },
        },
        false,
    );
}

/// Show a numbered step badge at `(x, y)` in physical screen pixels.
pub fn show_step_styled(
    k: u32,
    x: i32,
    y: i32,
    label: &str,
    id: Option<String>,
    color: Option<[u8; 3]>,
    keep: bool,
) {
    push_cue(
        OverlayCue {
            shape: OverlayShape::Step { k, x, y },
            label: label.to_string(),
            id,
            rgb: color.unwrap_or(DEFAULT_CORAL),
            created_at: Instant::now(),
            duration_ms: if keep { KEEP_CUE_MS } else { GUIDE_CUE_MS },
        },
        false,
    );
}

/// Show a numbered step badge at `(x, y)` in physical screen pixels.
pub fn show_step(k: u32, x: i32, y: i32, label: &str) {
    show_step_styled(k, x, y, label, None, None, false);
}

/// Show a short text tag pill at `(x, y)` in physical screen pixels.
pub fn show_label_styled(
    x: i32,
    y: i32,
    text: &str,
    id: Option<String>,
    color: Option<[u8; 3]>,
    keep: bool,
) {
    push_cue(
        OverlayCue {
            shape: OverlayShape::Label { x, y },
            label: text.to_string(),
            id,
            rgb: color.unwrap_or(DEFAULT_CORAL),
            created_at: Instant::now(),
            duration_ms: if keep { KEEP_CUE_MS } else { GUIDE_CUE_MS },
        },
        false,
    );
}

/// Show a short text tag pill at `(x, y)` in physical screen pixels.
pub fn show_label(x: i32, y: i32, text: &str) {
    show_label_styled(x, y, text, None, None, false);
}

/// Remove only the cue(s) matching `@id` and refresh the overlay.
pub fn erase_id(id: &str) {
    if cfg!(test) {
        return;
    }
    if let Some((hwnd_raw, mutex)) = STATE.get() {
        if let Ok(mut g) = mutex.lock() {
            g.retain(|c| c.id.as_deref() != Some(id));
        }
        unsafe {
            let _ = PostMessageW(
                Some(HWND(*hwnd_raw as *mut c_void)),
                WM_APP_REFRESH,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

/// Immediately hide and clear all active overlay cues.
pub fn clear() {
    if cfg!(test) {
        return;
    }
    if let Some((hwnd_raw, _)) = STATE.get() {
        unsafe {
            let _ = PostMessageW(Some(HWND(*hwnd_raw as *mut c_void)), WM_APP_CLEAR, WPARAM(0), LPARAM(0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hint_for_events_labels_click_type_scroll_and_move() {
        let click = [
            PlannedEvent::MouseMove { x: 100.4, y: 200.6 },
            PlannedEvent::MouseDown {
                button: ashborn_client_core::lines::Button::Left,
            },
        ];
        assert_eq!(hint_for_events(&click), Some((Some((100, 201)), "Click")));

        let typed = [PlannedEvent::Unicode { text: "hello".into() }];
        assert_eq!(hint_for_events(&typed), Some((None, "Type")));

        let scroll = [PlannedEvent::Scroll { dx: 0, dy: -3 }];
        assert_eq!(hint_for_events(&scroll), Some((None, "Scroll")));
    }

    #[test]
    fn arrow_head_points_apex_matches_destination() {
        let pts = arrow_head_points(10, 20, 110, 20);
        assert_eq!(pts[0], (110, 20));
        assert_eq!(pts[1].0, pts[2].0);
        assert!(pts[1].0 < 110);
        assert!(pts[1].1 > 20 && pts[2].1 < 20);
    }

    #[test]
    fn cue_alpha_fades_in_holds_and_fades_out() {
        assert!((cue_alpha(0, 1000) - 0.0).abs() < 0.01);
        assert!(cue_alpha(60, 1000) > 0.4 && cue_alpha(60, 1000) < 0.6);
        assert!((cue_alpha(400, 1000) - 1.0).abs() < 0.01);
        assert!(cue_alpha(900, 1000) < 0.5 && cue_alpha(900, 1000) > 0.2);
        assert_eq!(cue_alpha(1000, 1000), 0.0);
    }

    #[test]
    fn union_bounds_covers_multiple_simultaneous_cues() {
        let now = Instant::now();
        let cues = vec![
            OverlayCue {
                shape: OverlayShape::Circle {
                    cx: 100,
                    cy: 100,
                    r: 30,
                },
                label: String::new(),
                id: None,
                rgb: DEFAULT_CORAL,
                created_at: now,
                duration_ms: 1000,
            },
            OverlayCue {
                shape: OverlayShape::Arrow {
                    x1: 200,
                    y1: 200,
                    x2: 400,
                    y2: 300,
                },
                label: "Here".into(),
                id: Some("a1".into()),
                rgb: [0, 122, 255],
                created_at: now,
                duration_ms: 1000,
            },
        ];
        let (x, y, w, h) = union_bounds(&cues).unwrap();
        assert!(x <= 70 && y <= 70);
        assert!(x + w >= 410 && y + h >= 310);
    }
}
