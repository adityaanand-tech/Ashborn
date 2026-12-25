//! Floating on-screen **Live Captions** bar + `"write here ..."` dictation parser
//! and persistent saved dictation store (`%LOCALAPPDATA%\Ashborn\dictations.jsonl`).
//!
//! Uses `WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW` and
//! `WDA_EXCLUDEFROMCAPTURE` so captions never steal keyboard focus and never
//! leak into Ashborn screenshots.

use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, CreatePen, CreateSolidBrush, DEFAULT_CHARSET,
    DeleteObject, DrawTextW, EndPaint, FF_DONTCARE, FW_BOLD, FW_NORMAL, GetMonitorInfoW, HFONT, InvalidateRect,
    MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromWindow, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, RoundRect,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GWLP_USERDATA, GetClientRect, GetForegroundWindow, GetMessageW,
    GetSystemMetrics, GetWindowLongPtrW, KillTimer, MSG, PostMessageW, RegisterClassW, SM_CYSCREEN, SW_HIDE,
    SW_SHOWNOACTIVATE, SetTimer, SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    TranslateMessage, WINDOW_DISPLAY_AFFINITY, WM_APP, WM_DESTROY, WM_MOUSEACTIVATE, WM_PAINT, WM_TIMER, WNDCLASSW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

const WM_APP_SHOW: u32 = WM_APP + 31;
const WM_APP_HIDE: u32 = WM_APP + 32;
const TIMER_AUTOHIDE: usize = 1;
const AUTOHIDE_MS: u32 = 8_000;
const MA_NOACTIVATE: isize = 3;
const BASE_W: i32 = 620;
const BASE_H: i32 = 54;
const BASE_BOTTOM_OFFSET: i32 = 76; // sits cleanly above the mini-HUD pill
const MAX_SAVED: usize = 200;
/// Retain saved dictations for 7 days by default (matching `anomalyco/hex`).
const RETENTION_SECS: u64 = 7 * 24 * 60 * 60;

// High-contrast dark translucent-style pill readable on both light and dark apps.
const COL_BG: u32 = 0x001B_1715;
const COL_BORDER: u32 = 0x0041_3A36;
const COL_TEXT: u32 = 0x00FF_FFFF;
const COL_MUTED: u32 = 0x00B8_B0AA;
const COL_CORAL: u32 = 0x0033_62FF; // RGB(255, 98, 51) in BGR

#[link(name = "user32")]
unsafe extern "system" {
    fn GetDpiForWindow(hwnd: HWND) -> u32;
}

/// One saved dictation snippet persisted for future reuse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedDictation {
    pub ts: u64,
    pub app: String,
    pub text: String,
}

const DICTATION_PREFIXES: &[&str] = &[
    "write here",
    "type here",
    "dictate here",
    "write down",
    "save and write",
    "dictate",
];

/// Extract exact text to type when the user speaks an explicit dictation command
/// such as `"write here hello world"` or `"type here: Meeting at 3pm"`.
/// Returns `None` for ordinary commands so navigation/clicking stays unaffected.
pub fn parse_dictation_command(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    for prefix in DICTATION_PREFIXES {
        if let Some(rest_low) = lower.strip_prefix(prefix) {
            // Require a boundary character after the prefix (space, comma, colon).
            let mut chars = rest_low.chars();
            match chars.next() {
                Some(c) if c.is_whitespace() || c == ':' || c == ',' || c == '-' => {
                    let rest = trimmed[prefix.len()..].trim_start_matches([' ', '\t', ':', ',', '-', '\r', '\n']);
                    let cleaned = rest.trim().to_string();
                    return (!cleaned.is_empty()).then_some(cleaned);
                }
                _ => {}
            }
        }
    }
    None
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_extract_string(line: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\":\"");
    let start = line.find(&needle)? + needle.len();
    let mut out = String::new();
    let mut chars = line[start..].chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                other => out.push(other),
            },
            '"' => return Some(out),
            c => out.push(c),
        }
    }
    None
}

fn json_extract_u64(line: &str, key: &str) -> u64 {
    let needle = format!("\"{key}\":");
    let Some(start) = line.find(&needle) else {
        return 0;
    };
    let rest = line[start + needle.len()..].trim_start();
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().unwrap_or(0)
}

pub fn dictations_path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|base| PathBuf::from(base).join("Ashborn").join("dictations.jsonl"))
}

pub fn save_dictation_to(path: &Path, text: &str, app: &str) -> Result<(), String> {
    let clean = text.trim();
    if clean.is_empty() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create dictations dir: {e}"))?;
    }
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let app_clean = if app.trim().is_empty() { "desktop" } else { app.trim() };
    let line = format!(
        "{{\"ts\":{ts},\"app\":{},\"text\":{}}}\n",
        json_escape(app_clean),
        json_escape(clean)
    );
    let mut existing = fs::read_to_string(path).unwrap_or_default();
    existing.push_str(&line);
    // Keep only recent entries within RETENTION_SECS and capped at MAX_SAVED.
    let cutoff = ts.saturating_sub(RETENTION_SECS);
    let kept: Vec<&str> = existing
        .lines()
        .filter(|l| {
            let entry_ts = json_extract_u64(l, "ts");
            entry_ts == 0 || entry_ts >= cutoff
        })
        .collect();
    let trimmed = if kept.len() > MAX_SAVED {
        kept[kept.len() - MAX_SAVED..].join("\n") + "\n"
    } else if kept.is_empty() {
        String::new()
    } else {
        kept.join("\n") + "\n"
    };
    fs::write(path, trimmed.as_bytes()).map_err(|e| format!("write dictations: {e}"))
}

pub fn load_dictations_from(path: &Path, limit: usize) -> Vec<SavedDictation> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    raw.lines()
        .rev()
        .filter_map(|line| {
            let text = json_extract_string(line, "text")?;
            let app = json_extract_string(line, "app").unwrap_or_else(|| "desktop".into());
            let ts = json_extract_u64(line, "ts");
            Some(SavedDictation { ts, app, text })
        })
        .take(limit)
        .collect()
}

pub fn save_dictation(text: &str, app: &str) {
    if let Some(path) = dictations_path() {
        let _ = save_dictation_to(&path, text, app);
    }
}

pub fn load_dictations(limit: usize) -> Vec<SavedDictation> {
    dictations_path()
        .map(|p| load_dictations_from(&p, limit))
        .unwrap_or_default()
}

/// Remove the first matching dictation entry `(ts, text)` from `path`.
pub fn delete_dictation_from(path: &Path, ts: u64, text: &str) -> bool {
    let Ok(raw) = fs::read_to_string(path) else {
        return false;
    };
    let mut removed = false;
    let kept: Vec<&str> = raw
        .lines()
        .filter(|line| {
            if !removed
                && json_extract_u64(line, "ts") == ts
                && json_extract_string(line, "text").as_deref() == Some(text)
            {
                removed = true;
                return false;
            }
            true
        })
        .collect();
    if !removed {
        return false;
    }
    let out = if kept.is_empty() {
        String::new()
    } else {
        kept.join("\n") + "\n"
    };
    fs::write(path, out.as_bytes()).is_ok()
}

pub fn delete_dictation(ts: u64, text: &str) -> bool {
    dictations_path().is_some_and(|p| delete_dictation_from(&p, ts, text))
}

struct CaptionState {
    speaker: Mutex<String>,
    text: Mutex<String>,
    enabled: AtomicBool,
    hwnd: isize,
}

static STATE: OnceLock<CaptionState> = OnceLock::new();
static STARTED: OnceLock<()> = OnceLock::new();

#[inline]
fn sc(px: i32, dpi: u32) -> i32 {
    ((px as f32) * (dpi.max(96) as f32 / 96.0)).round() as i32
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn bar_bounds() -> (i32, i32, i32, i32, u32) {
    unsafe {
        let fg = GetForegroundWindow();
        let dpi = if !fg.0.is_null() {
            let d = GetDpiForWindow(fg);
            if d == 0 { 96 } else { d }
        } else {
            96
        };
        let w = sc(BASE_W, dpi);
        let h = sc(BASE_H, dpi);
        let offset = sc(BASE_BOTTOM_OFFSET, dpi);
        let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            let work = mi.rcWork;
            let clamped_w = w.min((work.right - work.left - sc(32, dpi)).max(sc(280, dpi)));
            let left = work.left + ((work.right - work.left).max(clamped_w) - clamped_w) / 2;
            let top = (work.bottom - h - offset).max(work.top + 8);
            return (left, top, clamped_w, h, dpi);
        }
        let sh = GetSystemMetrics(SM_CYSCREEN).max(h + offset);
        (40, sh - h - offset, w, h, dpi)
    }
}

extern "system" fn caption_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE),
        WM_APP_SHOW => {
            let (left, top, w, h, _) = bar_bounds();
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
                let _ = SetTimer(Some(hwnd), TIMER_AUTOHIDE, AUTOHIDE_MS, None);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_APP_HIDE => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_AUTOHIDE);
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_AUTOHIDE => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_AUTOHIDE);
                let _ = ShowWindow(hwnd, SW_HIDE);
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
            let (speaker, text) = STATE
                .get()
                .map(|st| {
                    let sp = st.speaker.lock().ok().map(|g| g.clone()).unwrap_or_default();
                    let tx = st.text.lock().ok().map(|g| g.clone()).unwrap_or_default();
                    (sp, tx)
                })
                .unwrap_or_default();

            unsafe {
                let bg = CreateSolidBrush(COLORREF(COL_BG));
                let pen = CreatePen(PS_SOLID, 1, COLORREF(COL_BORDER));
                let ob = SelectObject(dc, bg.into());
                let op = SelectObject(dc, pen.into());
                let _ = RoundRect(dc, 0, 0, rc.right, rc.bottom, s(16), s(16));
                SelectObject(dc, op);
                SelectObject(dc, ob);
                let _ = DeleteObject(pen.into());
                let _ = DeleteObject(bg.into());

                // Coral accent bar.
                let acc = CreateSolidBrush(COLORREF(COL_CORAL));
                let apen = CreatePen(PS_SOLID, 1, COLORREF(COL_CORAL));
                let ob = SelectObject(dc, acc.into());
                let op = SelectObject(dc, apen.into());
                let _ = RoundRect(dc, s(10), s(12), s(14), rc.bottom - s(12), s(4), s(4));
                SelectObject(dc, op);
                SelectObject(dc, ob);
                let _ = DeleteObject(apen.into());
                let _ = DeleteObject(acc.into());

                SetBkMode(dc, TRANSPARENT);
                let old_f = if font_raw != 0 {
                    Some(SelectObject(dc, HFONT(font_raw as *mut _).into()))
                } else {
                    None
                };

                let label = format!("CC · {speaker}");
                let mut wlbl = wide(&label);
                SetTextColor(dc, COLORREF(COL_MUTED));
                let mut lrc = RECT {
                    left: s(22),
                    top: s(6),
                    right: rc.right - s(14),
                    bottom: s(22),
                };
                let _ = DrawTextW(
                    dc,
                    &mut wlbl[..label.encode_utf16().count()],
                    &mut lrc,
                    windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(0x0000_8024),
                );

                // Bold white caption line.
                let body_font = CreateFontW(
                    -s(15),
                    0,
                    0,
                    0,
                    FW_BOLD.0 as i32,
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
                SelectObject(dc, body_font.into());
                SetTextColor(dc, COLORREF(COL_TEXT));
                let mut wtxt = wide(&text);
                let mut trc = RECT {
                    left: s(22),
                    top: s(22),
                    right: rc.right - s(14),
                    bottom: rc.bottom - s(6),
                };
                let _ = DrawTextW(
                    dc,
                    &mut wtxt[..text.encode_utf16().count()],
                    &mut trc,
                    windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(0x0000_8024),
                );
                let _ = DeleteObject(body_font.into());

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
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn ensure_started() -> Option<&'static CaptionState> {
    STARTED.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<isize>();
        let spawned = std::thread::Builder::new()
            .name("ashborn-captions".into())
            .spawn(move || {
                let instance: HINSTANCE = match unsafe { GetModuleHandleW(None) } {
                    Ok(m) => m.into(),
                    Err(_) => {
                        let _ = tx.send(0);
                        return;
                    }
                };
                let class = w!("AshbornLiveCaptions");
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(caption_wndproc),
                    hInstance: instance,
                    lpszClassName: class,
                    ..Default::default()
                };
                unsafe { RegisterClassW(&wc) };

                let (left, top, w, h, dpi) = bar_bounds();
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
                        -sc(11, dpi),
                        0,
                        0,
                        0,
                        FW_NORMAL.0 as i32,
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
            });
        if spawned.is_ok()
            && let Ok(hwnd) = rx.recv_timeout(Duration::from_millis(800))
            && hwnd != 0
        {
            let _ = STATE.set(CaptionState {
                speaker: Mutex::new(String::new()),
                text: Mutex::new(String::new()),
                enabled: AtomicBool::new(true),
                hwnd,
            });
        }
    });
    STATE.get()
}

pub fn set_enabled(on: bool) {
    if let Some(st) = STATE.get() {
        st.enabled.store(on, Ordering::Relaxed);
        if !on {
            hide();
        }
    }
}

/// Show a live caption line on screen (no-op when disabled or empty).
pub fn show(speaker: &str, text: &str, enabled: bool) {
    if cfg!(test) || !enabled {
        return;
    }
    let clean: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.is_empty() {
        return;
    }
    let Some(st) = ensure_started() else {
        return;
    };
    st.enabled.store(true, Ordering::Relaxed);
    if let Ok(mut sp) = st.speaker.lock() {
        *sp = speaker.trim().to_string();
    }
    if let Ok(mut tx) = st.text.lock() {
        let mut s: String = clean.chars().take(120).collect();
        if clean.chars().count() > 120 {
            s.push('…');
        }
        *tx = s;
    }
    unsafe {
        let _ = PostMessageW(Some(HWND(st.hwnd as *mut c_void)), WM_APP_SHOW, WPARAM(0), LPARAM(0));
    }
}

pub fn hide() {
    if cfg!(test) {
        return;
    }
    if let Some(st) = STATE.get() {
        unsafe {
            let _ = PostMessageW(Some(HWND(st.hwnd as *mut c_void)), WM_APP_HIDE, WPARAM(0), LPARAM(0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_explicit_dictation_commands_and_ignores_regular_tasks() {
        assert_eq!(
            parse_dictation_command("write here Hello world"),
            Some("Hello world".into())
        );
        assert_eq!(
            parse_dictation_command("Type here: Meeting at 3pm"),
            Some("Meeting at 3pm".into())
        );
        assert_eq!(
            parse_dictation_command("dictate, please send invoice"),
            Some("please send invoice".into())
        );
        assert_eq!(
            parse_dictation_command("write down buy milk and eggs"),
            Some("buy milk and eggs".into())
        );
        assert_eq!(parse_dictation_command("open youtube in brave"), None);
        assert_eq!(parse_dictation_command("write here   "), None);
        assert_eq!(parse_dictation_command("typewriter test"), None);
    }

    #[test]
    fn saves_and_loads_dictations_roundtrip_newest_first() {
        let dir = std::env::temp_dir().join(format!("ashborn-dict-{}-test", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("dictations.jsonl");

        save_dictation_to(&path, "First note\nwith \"quotes\"", "notepad").unwrap();
        save_dictation_to(&path, "Second note", "brave").unwrap();
        let items = load_dictations_from(&path, 10);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].text, "Second note");
        assert_eq!(items[0].app, "brave");
        assert_eq!(items[1].text, "First note\nwith \"quotes\"");
        assert_eq!(items[1].app, "notepad");
        assert!(delete_dictation_from(&path, items[0].ts, "Second note"));
        let after = load_dictations_from(&path, 10);
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].text, "First note\nwith \"quotes\"");

        let _ = fs::remove_file(&path);
        let _ = fs::remove_dir_all(&dir);
    }
}
