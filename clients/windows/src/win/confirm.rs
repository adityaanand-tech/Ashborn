//! Non-blocking, focus-preserving floating confirmation pill for Safety Checks.
//!
//! Uses `WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW` and
//! `WDA_EXCLUDEFROMCAPTURE` so the prompt never steals keyboard focus from the
//! user's active app and never appears inside Ashborn screenshots.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, CreatePen, CreateSolidBrush, DEFAULT_CHARSET,
    DeleteObject, DrawTextW, EndPaint, FF_DONTCARE, FW_BOLD, FW_NORMAL, FW_SEMIBOLD, FillRect, HFONT, InvalidateRect,
    OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, RoundRect, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetClientRect, GetMessageW,
    GetSystemMetrics, KillTimer, MSG, PostQuitMessage, RegisterClassW, SM_CXSCREEN, SW_SHOWNOACTIVATE, SetTimer,
    SetWindowDisplayAffinity, SetWindowLongPtrW, ShowWindow, TranslateMessage, WINDOW_DISPLAY_AFFINITY, WM_DESTROY,
    WM_LBUTTONDOWN, WM_MOUSEACTIVATE, WM_PAINT, WM_TIMER, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

const TIMER_TICK: usize = 1;
const MA_NOACTIVATE: isize = 3;
const PILL_W: i32 = 420;
const PILL_H: i32 = 132;
const PILL_TOP_MARGIN: i32 = 28;
const DEFAULT_TIMEOUT_S: u32 = 25;

// Matches Ashborn's light warm design tokens.
const COL_BG: u32 = 0x00FF_FFFF;
const COL_BORDER: u32 = 0x00E4_DDD6;
const COL_TEXT: u32 = 0x001C_1715;
const COL_MUTED: u32 = 0x006A_635E;
const COL_CORAL: u32 = 0x0033_62FF; // RGB(255, 98, 51) in BGR
const COL_CORAL_DARK: u32 = 0x0026_51E0;
const COL_DENY_BG: u32 = 0x00F6_F3F0;

struct PillState {
    summary: String,
    deadline: Instant,
    allow_rect: RECT,
    deny_rect: RECT,
    tx: Option<mpsc::Sender<bool>>,
    font_title: HFONT,
    font_body: HFONT,
    font_btn: HFONT,
}

impl PillState {
    fn finish(&mut self, hwnd: HWND, approved: bool) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(approved);
        }
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_TICK);
            let _ = DestroyWindow(hwnd);
        }
    }

    fn remaining_s(&self) -> u32 {
        let now = Instant::now();
        if now >= self.deadline {
            0
        } else {
            (self.deadline - now).as_secs().saturating_add(1) as u32
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn pt_in_rect(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
}

fn make_font(height: i32, weight: i32) -> HFONT {
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            FF_DONTCARE.0 as u32,
            w!("Segoe UI"),
        )
    }
}

unsafe fn draw_pill(hwnd: HWND, st: &PillState) {
    let mut ps = PAINTSTRUCT::default();
    let dc = unsafe { BeginPaint(hwnd, &mut ps) };
    let mut rc = RECT::default();
    let _ = unsafe { GetClientRect(hwnd, &mut rc) };

    unsafe {
        let bg = CreateSolidBrush(COLORREF(COL_BG));
        let border = CreatePen(PS_SOLID, 1, COLORREF(COL_BORDER));
        let old_b = SelectObject(dc, bg.into());
        let old_p = SelectObject(dc, border.into());
        let _ = RoundRect(dc, 0, 0, rc.right, rc.bottom, 18, 18);
        SelectObject(dc, old_p);
        SelectObject(dc, old_b);
        let _ = DeleteObject(border.into());
        let _ = DeleteObject(bg.into());

        // Left coral accent bar.
        let accent = CreateSolidBrush(COLORREF(COL_CORAL));
        let bar = RECT {
            left: 14,
            top: 16,
            right: 18,
            bottom: 34,
        };
        let _ = FillRect(dc, &bar, accent);
        let _ = DeleteObject(accent.into());

        SetBkMode(dc, TRANSPARENT);

        // Title + countdown badge.
        let old_f = SelectObject(dc, st.font_title.into());
        SetTextColor(dc, COLORREF(COL_TEXT));
        let title = "Ashborn Safety Check";
        let mut wtitle = wide(title);
        let mut trc = RECT {
            left: 26,
            top: 14,
            right: rc.right - 68,
            bottom: 36,
        };
        let _ = DrawTextW(
            dc,
            &mut wtitle[..title.encode_utf16().count()],
            &mut trc,
            windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(0x0000_0024),
        );

        let rem = format!("{}s", st.remaining_s());
        let mut wrem = wide(&rem);
        SetTextColor(dc, COLORREF(COL_MUTED));
        let mut rrc = RECT {
            left: rc.right - 62,
            top: 14,
            right: rc.right - 16,
            bottom: 36,
        };
        let _ = DrawTextW(
            dc,
            &mut wrem[..rem.encode_utf16().count()],
            &mut rrc,
            windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(0x0000_0026),
        );

        // Body summary (up to 2 lines with ellipsis).
        SelectObject(dc, st.font_body.into());
        SetTextColor(dc, COLORREF(COL_TEXT));
        let mut wbody = wide(&st.summary);
        let mut brc = RECT {
            left: 16,
            top: 42,
            right: rc.right - 16,
            bottom: 84,
        };
        let _ = DrawTextW(
            dc,
            &mut wbody[..st.summary.encode_utf16().count()],
            &mut brc,
            windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(0x0000_8010), // WORDBREAK | END_ELLIPSIS
        );

        // Deny button (neutral outline).
        let deny_br = CreateSolidBrush(COLORREF(COL_DENY_BG));
        let deny_pen = CreatePen(PS_SOLID, 1, COLORREF(COL_BORDER));
        let ob = SelectObject(dc, deny_br.into());
        let op = SelectObject(dc, deny_pen.into());
        let _ = RoundRect(
            dc,
            st.deny_rect.left,
            st.deny_rect.top,
            st.deny_rect.right,
            st.deny_rect.bottom,
            10,
            10,
        );
        SelectObject(dc, op);
        SelectObject(dc, ob);
        let _ = DeleteObject(deny_pen.into());
        let _ = DeleteObject(deny_br.into());

        // Allow button (coral primary).
        let allow_br = CreateSolidBrush(COLORREF(COL_CORAL));
        let allow_pen = CreatePen(PS_SOLID, 1, COLORREF(COL_CORAL_DARK));
        let ob = SelectObject(dc, allow_br.into());
        let op = SelectObject(dc, allow_pen.into());
        let _ = RoundRect(
            dc,
            st.allow_rect.left,
            st.allow_rect.top,
            st.allow_rect.right,
            st.allow_rect.bottom,
            10,
            10,
        );
        SelectObject(dc, op);
        SelectObject(dc, ob);
        let _ = DeleteObject(allow_pen.into());
        let _ = DeleteObject(allow_br.into());

        SelectObject(dc, st.font_btn.into());
        SetTextColor(dc, COLORREF(COL_TEXT));
        let deny_lbl = "Deny";
        let mut wdeny = wide(deny_lbl);
        let mut drc = st.deny_rect;
        let _ = DrawTextW(
            dc,
            &mut wdeny[..deny_lbl.encode_utf16().count()],
            &mut drc,
            windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(0x0000_0025), // CENTER | VCENTER | SINGLELINE
        );

        SetTextColor(dc, COLORREF(0x00FF_FFFF));
        let allow_lbl = "Allow";
        let mut wallow = wide(allow_lbl);
        let mut arc = st.allow_rect;
        let _ = DrawTextW(
            dc,
            &mut wallow[..allow_lbl.encode_utf16().count()],
            &mut arc,
            windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(0x0000_0025),
        );

        SelectObject(dc, old_f);
        let _ = EndPaint(hwnd, &ps);
    }
}

extern "system" fn pill_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut PillState;
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE),
        WM_PAINT if !ptr.is_null() => {
            unsafe { draw_pill(hwnd, &*ptr) };
            LRESULT(0)
        }
        WM_LBUTTONDOWN if !ptr.is_null() => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let st = unsafe { &mut *ptr };
            if pt_in_rect(&st.allow_rect, x, y) {
                st.finish(hwnd, true);
            } else if pt_in_rect(&st.deny_rect, x, y) {
                st.finish(hwnd, false);
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_TICK && !ptr.is_null() => {
            let st = unsafe { &mut *ptr };
            if Instant::now() >= st.deadline {
                st.finish(hwnd, false);
            } else {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            if !ptr.is_null() {
                unsafe {
                    let mut boxed = Box::from_raw(ptr);
                    if let Some(tx) = boxed.tx.take() {
                        let _ = tx.send(false);
                    }
                    let _ = DeleteObject(boxed.font_title.into());
                    let _ = DeleteObject(boxed.font_body.into());
                    let _ = DeleteObject(boxed.font_btn.into());
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                }
            }
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Show a non-activating floating confirmation pill and return whether the user
/// clicked Allow before the countdown expired.
pub fn ask(summary: &str, timeout_s: Option<u32>) -> bool {
    if cfg!(test) {
        return false;
    }
    let summary = summary.trim().to_string();
    let timeout = Duration::from_secs(timeout_s.unwrap_or(DEFAULT_TIMEOUT_S).clamp(5, 120) as u64);
    let (tx, rx) = mpsc::channel::<bool>();
    let spawned = std::thread::Builder::new()
        .name("ashborn-confirm".into())
        .spawn(move || {
            let instance: HINSTANCE = match unsafe { GetModuleHandleW(None) } {
                Ok(m) => m.into(),
                Err(_) => {
                    let _ = tx.send(false);
                    return;
                }
            };
            let class = w!("AshbornConfirmPill");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(pill_wndproc),
                hInstance: instance,
                lpszClassName: class,
                ..Default::default()
            };
            unsafe { RegisterClassW(&wc) };

            let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(PILL_W + 40);
            let left = (screen_w - PILL_W) / 2;
            let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            let hwnd = match unsafe {
                CreateWindowExW(
                    ex,
                    class,
                    PCWSTR::null(),
                    WS_POPUP,
                    left,
                    PILL_TOP_MARGIN,
                    PILL_W,
                    PILL_H,
                    None,
                    None,
                    Some(instance),
                    None,
                )
            } {
                Ok(h) => h,
                Err(_) => {
                    let _ = tx.send(false);
                    return;
                }
            };

            let state = Box::new(PillState {
                summary,
                deadline: Instant::now() + timeout,
                deny_rect: RECT {
                    left: PILL_W - 188,
                    top: PILL_H - 42,
                    right: PILL_W - 106,
                    bottom: PILL_H - 12,
                },
                allow_rect: RECT {
                    left: PILL_W - 98,
                    top: PILL_H - 42,
                    right: PILL_W - 16,
                    bottom: PILL_H - 12,
                },
                tx: Some(tx),
                font_title: make_font(-14, FW_BOLD.0 as i32),
                font_body: make_font(-13, FW_NORMAL.0 as i32),
                font_btn: make_font(-13, FW_SEMIBOLD.0 as i32),
            });
            unsafe {
                let _ = SetWindowDisplayAffinity(hwnd, WINDOW_DISPLAY_AFFINITY(0x11));
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
                let _ = SetTimer(Some(hwnd), TIMER_TICK, 500, None);
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }

            let mut msg = MSG::default();
            while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        });

    if spawned.is_err() {
        return false;
    }
    rx.recv_timeout(timeout + Duration::from_secs(2)).unwrap_or(false)
}
