//! Compact floating mini-HUD pill shown while Ashborn is actively working or
//! in Live voice mode.
//!
//! Uses `WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW` and
//! `WDA_EXCLUDEFROMCAPTURE` so it never steals keyboard focus from your active
//! app and never appears inside Ashborn screenshots.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, CreatePen, CreateSolidBrush, DEFAULT_CHARSET,
    DeleteObject, DrawTextW, Ellipse, EndPaint, FF_DONTCARE, FW_SEMIBOLD, GetMonitorInfoW, HFONT, InvalidateRect,
    MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromWindow, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, RoundRect,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GWLP_USERDATA, GetClientRect, GetForegroundWindow,
    GetMessageW, GetSystemMetrics, GetWindowLongPtrW, PostMessageW, RegisterClassW, SM_CYSCREEN, SW_HIDE,
    SW_SHOWNOACTIVATE, SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage,
    WINDOW_DISPLAY_AFFINITY, WM_APP, WM_DESTROY, WM_LBUTTONDOWN, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_PAINT, WNDCLASSW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

const WM_APP_UPDATE: u32 = WM_APP + 21;
const WM_APP_HIDE: u32 = WM_APP + 22;
const WM_MOUSELEAVE_MSG: u32 = 0x02A3;
const MA_NOACTIVATE: isize = 3;
const TME_LEAVE: u32 = 0x0000_0002;
const BASE_HUD_W: i32 = 340;
const BASE_HUD_H: i32 = 42;
const BASE_BOTTOM_MARGIN: i32 = 22;
const MAX_CAPTION_CHARS: usize = 52;

const COL_BG: u32 = 0x00FF_FFFF;
const COL_BORDER: u32 = 0x00E4_DDD6;
const COL_TEXT: u32 = 0x001C_1715;
const COL_CORAL: u32 = 0x0033_62FF; // RGB(255, 98, 51)
const COL_STOP_BG: u32 = 0x00F6_F3F0;
const COL_STOP_HOVER: u32 = 0x00E9_E1DA;

#[repr(C)]
struct TrackMouseEventData {
    cb_size: u32,
    dw_flags: u32,
    hwnd_track: HWND,
    dw_hover_time: u32,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetDpiForWindow(hwnd: HWND) -> u32;
    fn TrackMouseEvent(event_track: *mut TrackMouseEventData) -> i32;
}

struct HudState {
    caption: Mutex<String>,
    main_hwnd: Mutex<Option<isize>>,
    stop_hover: AtomicBool,
    tracking: AtomicBool,
    hwnd: isize,
}

static HUD: OnceLock<HudState> = OnceLock::new();
static STARTED: OnceLock<()> = OnceLock::new();

#[inline]
fn sc(px: i32, dpi: u32) -> i32 {
    ((px as f32) * (dpi.max(96) as f32 / 96.0)).round() as i32
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn pt_in_rect(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
}

/// Normalize and trim a live HUD caption to a single short line.
pub fn format_caption(raw: &str) -> String {
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return "Working…".into();
    }
    let mut out: String = collapsed.chars().take(MAX_CAPTION_CHARS).collect();
    if collapsed.chars().count() > MAX_CAPTION_CHARS {
        out.push('…');
    }
    out
}

fn hud_bounds() -> (i32, i32, i32, i32, u32) {
    unsafe {
        let fg = GetForegroundWindow();
        let dpi = if !fg.0.is_null() {
            let d = GetDpiForWindow(fg);
            if d == 0 { 96 } else { d }
        } else {
            96
        };
        let w = sc(BASE_HUD_W, dpi);
        let h = sc(BASE_HUD_H, dpi);
        let margin = sc(BASE_BOTTOM_MARGIN, dpi);
        let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            let work = mi.rcWork;
            let left = work.left + ((work.right - work.left).max(w) - w) / 2;
            let top = (work.bottom - h - margin).max(work.top + 8);
            return (left, top, w, h, dpi);
        }
        let sh = GetSystemMetrics(SM_CYSCREEN).max(h + margin);
        (40, sh - h - margin, w, h, dpi)
    }
}

fn stop_rect(w: i32, h: i32, dpi: u32) -> RECT {
    let s = |v: i32| sc(v, dpi);
    RECT {
        left: w - s(62),
        top: s(8),
        right: w - s(8),
        bottom: h - s(8),
    }
}

extern "system" fn hud_wndproc(hwnd: HWND, msg: u32, _wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE),
        WM_APP_UPDATE => {
            let (left, top, w, h, _) = hud_bounds();
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    left,
                    top,
                    w,
                    h,
                    windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER
                        | windows::Win32::UI::WindowsAndMessaging::SWP_NOACTIVATE,
                );
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_APP_HIDE => {
            if let Some(st) = HUD.get() {
                st.stop_hover.store(false, Ordering::Relaxed);
                st.tracking.store(false, Ordering::Relaxed);
            }
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if let Some(st) = HUD.get() {
                if !st.tracking.swap(true, Ordering::Relaxed) {
                    let mut tme = TrackMouseEventData {
                        cb_size: std::mem::size_of::<TrackMouseEventData>() as u32,
                        dw_flags: TME_LEAVE,
                        hwnd_track: hwnd,
                        dw_hover_time: 0,
                    };
                    if unsafe { TrackMouseEvent(&mut tme) } == 0 {
                        st.tracking.store(false, Ordering::Relaxed);
                    }
                }
                let mut rc = RECT::default();
                if unsafe { GetClientRect(hwnd, &mut rc) }.is_ok() {
                    let x = (lparam.0 & 0xFFFF) as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                    let dpi = {
                        let d = unsafe { GetDpiForWindow(hwnd) };
                        if d == 0 { 96 } else { d }
                    };
                    let hovered = pt_in_rect(&stop_rect(rc.right, rc.bottom, dpi), x, y);
                    if st.stop_hover.swap(hovered, Ordering::Relaxed) != hovered {
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE_MSG => {
            if let Some(st) = HUD.get() {
                st.tracking.store(false, Ordering::Relaxed);
                if st.stop_hover.swap(false, Ordering::Relaxed) {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let mut rc = RECT::default();
            if unsafe { GetClientRect(hwnd, &mut rc) }.is_ok() {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let dpi = {
                    let d = unsafe { GetDpiForWindow(hwnd) };
                    if d == 0 { 96 } else { d }
                };
                if pt_in_rect(&stop_rect(rc.right, rc.bottom, dpi), x, y)
                    && let Some(st) = HUD.get()
                    && let Ok(g) = st.main_hwnd.lock()
                    && let Some(owner) = *g
                    && owner != 0
                {
                    // Trigger the main window's existing Stop button handler (ID_STOP = 103).
                    unsafe {
                        let _ = PostMessageW(
                            Some(HWND(owner as *mut c_void)),
                            0x0111, /* WM_COMMAND */
                            WPARAM(103),
                            LPARAM(0),
                        );
                    }
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = unsafe { BeginPaint(hwnd, &mut ps) };
            let mut rc = RECT::default();
            let _ = unsafe { GetClientRect(hwnd, &mut rc) };
            let dpi = {
                let d = unsafe { GetDpiForWindow(hwnd) };
                if d == 0 { 96 } else { d }
            };
            let s = |v: i32| sc(v, dpi);
            let font_raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
            let (caption, hovered) = HUD
                .get()
                .map(|st| {
                    let c = st
                        .caption
                        .lock()
                        .ok()
                        .map(|g| g.clone())
                        .unwrap_or_else(|| "Working…".into());
                    (c, st.stop_hover.load(Ordering::Relaxed))
                })
                .unwrap_or_else(|| ("Working…".into(), false));

            unsafe {
                let bg = CreateSolidBrush(COLORREF(COL_BG));
                let pen = CreatePen(PS_SOLID, 1, COLORREF(COL_BORDER));
                let ob = SelectObject(dc, bg.into());
                let op = SelectObject(dc, pen.into());
                let _ = RoundRect(dc, 0, 0, rc.right, rc.bottom, s(21), s(21));
                SelectObject(dc, op);
                SelectObject(dc, ob);
                let _ = DeleteObject(pen.into());
                let _ = DeleteObject(bg.into());

                // Live coral dot.
                let dot = CreateSolidBrush(COLORREF(COL_CORAL));
                let dpen = CreatePen(PS_SOLID, 1, COLORREF(COL_CORAL));
                let ob = SelectObject(dc, dot.into());
                let op = SelectObject(dc, dpen.into());
                let dy = (rc.bottom - s(10)) / 2;
                let _ = Ellipse(dc, s(14), dy, s(24), dy + s(10));
                SelectObject(dc, op);
                SelectObject(dc, ob);
                let _ = DeleteObject(dpen.into());
                let _ = DeleteObject(dot.into());

                // Stop button pill with hover tint.
                let sr = stop_rect(rc.right, rc.bottom, dpi);
                let sbg = CreateSolidBrush(COLORREF(if hovered { COL_STOP_HOVER } else { COL_STOP_BG }));
                let spen = CreatePen(PS_SOLID, 1, COLORREF(COL_BORDER));
                let ob = SelectObject(dc, sbg.into());
                let op = SelectObject(dc, spen.into());
                let _ = RoundRect(dc, sr.left, sr.top, sr.right, sr.bottom, s(13), s(13));
                SelectObject(dc, op);
                SelectObject(dc, ob);
                let _ = DeleteObject(spen.into());
                let _ = DeleteObject(sbg.into());

                SetBkMode(dc, TRANSPARENT);
                let old_f = if font_raw != 0 {
                    Some(SelectObject(dc, HFONT(font_raw as *mut _).into()))
                } else {
                    None
                };

                SetTextColor(dc, COLORREF(COL_TEXT));
                let mut wcap = wide(&caption);
                let mut crc = RECT {
                    left: s(32),
                    top: 0,
                    right: sr.left - s(8),
                    bottom: rc.bottom,
                };
                let _ = DrawTextW(
                    dc,
                    &mut wcap[..caption.encode_utf16().count()],
                    &mut crc,
                    windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(0x0000_8024),
                );

                let stop_lbl = "Stop";
                let mut wstop = wide(stop_lbl);
                let mut trc = sr;
                let _ = DrawTextW(
                    dc,
                    &mut wstop[..stop_lbl.encode_utf16().count()],
                    &mut trc,
                    windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(0x0000_0025),
                );

                if let Some(of) = old_f {
                    SelectObject(dc, of);
                }
                let _ = EndPaint(hwnd, &ps);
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
        _ => unsafe { DefWindowProcW(hwnd, msg, _wparam, lparam) },
    }
}

fn ensure_started() -> Option<&'static HudState> {
    STARTED.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<isize>();
        let spawned = std::thread::Builder::new().name("ashborn-hud".into()).spawn(move || {
            let instance: HINSTANCE = match unsafe { GetModuleHandleW(None) } {
                Ok(m) => m.into(),
                Err(_) => {
                    let _ = tx.send(0);
                    return;
                }
            };
            let class = w!("AshbornMiniHud");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(hud_wndproc),
                hInstance: instance,
                lpszClassName: class,
                ..Default::default()
            };
            unsafe { RegisterClassW(&wc) };

            let (left, top, w, h, dpi) = hud_bounds();
            let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            let hwnd = match unsafe {
                CreateWindowExW(
                    ex,
                    class,
                    PCWSTR::null(),
                    WS_POPUP,
                    left,
                    top,
                    w,
                    h,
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
                let _ = SetWindowDisplayAffinity(hwnd, WINDOW_DISPLAY_AFFINITY(0x11));
                let font = CreateFontW(
                    -sc(13, dpi),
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
            let mut msg = windows::Win32::UI::WindowsAndMessaging::MSG::default();
            while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        });
        if spawned.is_ok()
            && let Ok(hwnd) = rx.recv_timeout(Duration::from_millis(800))
            && hwnd != 0
        {
            let _ = HUD.set(HudState {
                caption: Mutex::new(String::new()),
                main_hwnd: Mutex::new(None),
                stop_hover: AtomicBool::new(false),
                tracking: AtomicBool::new(false),
                hwnd,
            });
        }
    });
    HUD.get()
}

/// Show or update the floating mini-HUD pill with a live caption.
/// When `owner_hwnd` is `Some`, clicking Stop posts `WM_COMMAND(ID_STOP)` to that window.
pub fn show(caption: &str, owner_hwnd: Option<isize>) {
    if cfg!(test) {
        return;
    }
    let Some(st) = ensure_started() else {
        return;
    };
    if let Ok(mut c) = st.caption.lock() {
        *c = format_caption(caption);
    }
    if owner_hwnd.is_some()
        && let Ok(mut g) = st.main_hwnd.lock()
    {
        *g = owner_hwnd;
    }
    unsafe {
        let _ = PostMessageW(Some(HWND(st.hwnd as *mut c_void)), WM_APP_UPDATE, WPARAM(0), LPARAM(0));
    }
}

/// Hide the floating mini-HUD pill.
pub fn hide() {
    if cfg!(test) {
        return;
    }
    if let Some(st) = HUD.get() {
        unsafe {
            let _ = PostMessageW(Some(HWND(st.hwnd as *mut c_void)), WM_APP_HIDE, WPARAM(0), LPARAM(0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_caption_collapses_whitespace_and_truncates() {
        assert_eq!(format_caption("   \n\t "), "Working…");
        assert_eq!(format_caption("  Click   Search  button "), "Click Search button");
        let long = "a".repeat(80);
        let formatted = format_caption(&long);
        assert!(formatted.ends_with('…'));
        assert_eq!(formatted.chars().count(), MAX_CAPTION_CHARS + 1);
    }
}
