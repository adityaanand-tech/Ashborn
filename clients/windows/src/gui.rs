//! Native Win32 desktop window for Windows (`ashborn-windows.exe`), modeled
//! closely after Ashborn's macOS SwiftUI `PopoverView` and `Theme.swift` light
//! design system: Canopy coral-orange `#FF6233`, sunken `#F2F3F5` fields and
//! segmented mode track, `#FFFFFF` surface, DropMark icon, live step/log card,
//! push-to-talk mic button, and collapsible Settings drawer.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use ashborn_client_core::consent::Gate;
use ashborn_client_core::fakes;
use ashborn_client_core::protocol::{DEFAULT_BRAIN_URL, Mode};
use ashborn_client_core::runner::{self, Args, DesktopHandlers, FAKE_TARGET, LiveConfig, RunHooks};
use ashborn_client_core::session::{ConfirmAsk, DrawCue, ForegroundTargetFn, OpenFn, OverlayCue, VoiceOut};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWINDOWATTRIBUTE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateCompatibleBitmap, CreateCompatibleDC,
    CreateFontW, CreatePen, CreateSolidBrush, DEFAULT_CHARSET, DeleteDC, DeleteObject, DrawTextW, Ellipse, EndPaint,
    FF_DONTCARE, FW_MEDIUM, FW_NORMAL, FW_SEMIBOLD, FillRect, HBRUSH, HDC, HFONT, InvalidateRect, OUT_DEFAULT_PRECIS,
    PAINTSTRUCT, PS_SOLID, Polygon, RoundRect, SRCCOPY, SelectObject, SetBkColor, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::Console::{GetConsoleProcessList, GetConsoleWindow};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_OWNERDRAW, CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL, CBN_SELCHANGE,
    CBS_DROPDOWNLIST, CreateWindowExW, DefWindowProcW, DispatchMessageW, ES_AUTOHSCROLL, ES_AUTOVSCROLL, ES_MULTILINE,
    ES_PASSWORD, ES_READONLY, GWLP_USERDATA, GWLP_WNDPROC, GetClientRect, GetMessageW, GetParent, GetWindowLongPtrW,
    GetWindowTextLengthW, GetWindowTextW, HMENU, HWND_NOTOPMOST, HWND_TOPMOST, IDC_ARROW, IDYES, KillTimer,
    LoadCursorW, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO,
    MINMAXINFO, MSG, MessageBoxW, MoveWindow, PostMessageW, PostQuitMessage, RegisterClassW, SW_HIDE, SW_SHOW,
    SWP_NOMOVE, SWP_NOSIZE, SendMessageW, SetTimer, SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos,
    SetWindowTextW, ShowWindow, TranslateMessage, WINDOW_DISPLAY_AFFINITY, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP,
    WM_CLOSE, WM_COMMAND, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_DESTROY, WM_DRAWITEM, WM_GETMINMAXINFO, WM_KEYDOWN,
    WM_PAINT, WM_SETFONT, WM_SIZE, WM_TIMER, WNDCLASSW, WNDPROC, WS_CHILD, WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW,
    WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{PCWSTR, w};

use crate::{CLIENT_NAME, brain, disclosure, win};

const ID_TASK: i32 = 101;
const ID_RUN: i32 = 102;
const ID_STOP: i32 = 103;
const ID_MIC: i32 = 104;
const ID_SETTINGS: i32 = 105;
const ID_MODE_DRY: i32 = 110;
const ID_MODE_BG: i32 = 111;
const ID_MODE_DRIVE: i32 = 112;
const ID_MODE_GUIDE: i32 = 113;
const ID_PROVIDER: i32 = 120;
const ID_KEY: i32 = 121;
const ID_APPLY: i32 = 122;
const ID_APP: i32 = 123;
const ID_TOPMOST: i32 = 124;
const ID_MUTE: i32 = 125;
const ID_AUTOSTOP: i32 = 126;
const ID_LOGIN: i32 = 127;
const ID_HOTKEY_PRESET: i32 = 128;
const ID_CONFIRMATIONS: i32 = 129;
const ID_CLEAR: i32 = 130;
const ID_LOG: i32 = 131;
const ID_COPY_ANS: i32 = 132;
const ID_DISMISS_ANS: i32 = 133;
const ID_HISTORY: i32 = 134;
const ID_NOTES: i32 = 135;
const ID_DOCTOR: i32 = 136;
const ID_UPDATE: i32 = 137;
const ID_CAPTIONS: i32 = 138;
const ID_STT: i32 = 139;
const ID_QUIT: i32 = 140;
const ID_STT_DOWNLOAD: i32 = 141;
const ID_VOCAB: i32 = 142;

const WM_APP_EVENT: u32 = WM_APP + 1;
const WM_TRAY_MSG: u32 = WM_APP + 2;
const WM_HOTKEY_MSG: u32 = 0x0312;
const WM_LBUTTONUP_MSG: u32 = 0x0202;
const WM_RBUTTONUP_MSG: u32 = 0x0205;
const WM_SETICON_MSG: u32 = 0x0080;
const WM_DPICHANGED_MSG: u32 = 0x02E0;
const TIMER_ELAPSED: usize = 1;
const TIMER_MIC: usize = 2;
const EM_SETSEL: u32 = 0x00B1;
const EM_REPLACESEL: u32 = 0x00C2;
const EM_SETCUEBANNER: u32 = 0x1501;
const EN_KILLFOCUS_CODE: u32 = 0x0200;
const CBS_DROPDOWN_STYLE: u32 = 0x0002;
const CBS_AUTOHSCROLL_STYLE: u32 = 0x0040;
const CB_RESETCONTENT_MSG: u32 = 0x014B;
const CBN_DROPDOWN_CODE: u32 = 7;
const CBN_EDITCHANGE_CODE: u32 = 5;
const BST_CHECKED_VAL: usize = 1;
const BST_UNCHECKED_VAL: usize = 0;

const ID_HOTKEY_SUMMON: i32 = 1;
const ID_HOTKEY_MIC: i32 = 2;
const ID_HOTKEY_PASTE_LAST: i32 = 3;
const ID_HOTKEY_DICTATE: i32 = 4;
const MOD_ALT_KEY: u32 = 0x0001;
const MOD_CONTROL_KEY: u32 = 0x0002;
const MOD_SHIFT_KEY: u32 = 0x0004;
const VK_SPACE_KEY: u32 = 0x20;
const VK_D_KEY: u32 = 0x44;
const VK_M_KEY: u32 = 0x4D;
const VK_V_KEY: u32 = 0x56;

const HOTKEY_PRESETS: &[(&str, u32, u32)] = &[
    ("Ctrl+Alt+Space", MOD_CONTROL_KEY | MOD_ALT_KEY, VK_SPACE_KEY),
    ("Ctrl+Shift+Space", MOD_CONTROL_KEY | MOD_SHIFT_KEY, VK_SPACE_KEY),
    ("Alt+Shift+Space", MOD_ALT_KEY | MOD_SHIFT_KEY, VK_SPACE_KEY),
];

const MF_STRING_FLAG: u32 = 0x0000;
const MF_CHECKED_FLAG: u32 = 0x0008;
const MF_SEPARATOR_FLAG: u32 = 0x0800;
const TPM_RIGHTBUTTON_FLAG: u32 = 0x0002;
const TPM_RETURNCMD_FLAG: u32 = 0x0100;
const TPM_BOTTOMALIGN_FLAG: u32 = 0x0020;

const MENU_SHOW: usize = 5001;
const MENU_MIC: usize = 5002;
const MENU_MUTE: usize = 5003;
const MENU_SETTINGS: usize = 5004;
const MENU_DOCTOR: usize = 5005;
const MENU_UPDATE: usize = 5006;
const MENU_QUIT: usize = 5007;

const NIM_ADD_CMD: u32 = 0x0000_0000;
const NIM_DELETE_CMD: u32 = 0x0000_0002;
const NIF_MESSAGE_FLAG: u32 = 0x0000_0001;
const NIF_ICON_FLAG: u32 = 0x0000_0002;
const NIF_TIP_FLAG: u32 = 0x0000_0004;
const CF_UNICODETEXT_FMT: u32 = 13;
const GMEM_MOVEABLE_FLAG: u32 = 0x0002;
const DT_WORDBREAK_VAL: u32 = 0x0000_0010;

#[repr(C)]
struct NotifyIconDataW {
    cb_size: u32,
    hwnd: HWND,
    u_id: u32,
    u_flags: u32,
    u_callback_message: u32,
    h_icon: isize,
    sz_tip: [u16; 64],
}

#[link(name = "user32")]
unsafe extern "system" {
    fn RegisterHotKey(hwnd: HWND, id: i32, fs_modifiers: u32, vk: u32) -> i32;
    fn UnregisterHotKey(hwnd: HWND, id: i32) -> i32;
    fn OpenClipboard(hwnd_new_owner: HWND) -> i32;
    fn EmptyClipboard() -> i32;
    fn SetClipboardData(u_format: u32, h_mem: *mut c_void) -> *mut c_void;
    fn CloseClipboard() -> i32;
    fn SetForegroundWindow(hwnd: HWND) -> i32;
    fn IsWindowVisible(hwnd: HWND) -> i32;
    fn DestroyIcon(h_icon: isize) -> i32;
    fn GetDpiForWindow(hwnd: HWND) -> u32;
    fn GetCursorPos(lp_point: *mut POINT) -> i32;
    fn CreatePopupMenu() -> isize;
    fn AppendMenuW(h_menu: isize, u_flags: u32, u_id_new_item: usize, lp_new_item: *const u16) -> i32;
    fn TrackPopupMenu(
        h_menu: isize,
        u_flags: u32,
        x: i32,
        y: i32,
        n_reserved: i32,
        hwnd: HWND,
        prc_rect: *const RECT,
    ) -> i32;
    fn DestroyMenu(h_menu: isize) -> i32;
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn Shell_NotifyIconW(dw_message: u32, lp_data: *const NotifyIconDataW) -> i32;
    fn ShellExecuteW(
        hwnd: HWND,
        lp_operation: *const u16,
        lp_file: *const u16,
        lp_parameters: *const u16,
        lp_directory: *const u16,
        n_show_cmd: i32,
    ) -> isize;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GlobalAlloc(u_flags: u32, dw_bytes: usize) -> *mut c_void;
    fn GlobalLock(h_mem: *mut c_void) -> *mut c_void;
    fn GlobalUnlock(h_mem: *mut c_void) -> i32;
    fn GlobalFree(h_mem: *mut c_void) -> *mut c_void;
}

const DT_LEFT_VAL: u32 = 0x0000_0000;
const DT_CENTER_VAL: u32 = 0x0000_0001;
const DT_RIGHT_VAL: u32 = 0x0000_0002;
const DT_VCENTER_VAL: u32 = 0x0000_0004;
const DT_SINGLELINE_VAL: u32 = 0x0000_0020;
const DT_END_ELLIPSIS_VAL: u32 = 0x0000_8000;

const ODS_SELECTED_FLAG: u32 = 0x0001;
const ODS_DISABLED_FLAG: u32 = 0x0004;

#[repr(C)]
struct DrawItemStruct {
    ctl_type: u32,
    ctl_id: u32,
    item_id: u32,
    item_action: u32,
    item_state: u32,
    hwnd_item: HWND,
    hdc: HDC,
    rc_item: RECT,
    item_data: usize,
}

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(((b as u32) << 16) | ((g as u32) << 8) | (r as u32))
}

// Ashborn SwiftUI `Theme.Palette` (light theme tokens).
const COL_CANOPY: COLORREF = rgb(255, 98, 51); // #FF6233
const COL_CANOPY_DEEP: COLORREF = rgb(227, 74, 28); // #E34A1C
const COL_CANOPY_SOFT: COLORREF = rgb(255, 236, 230); // #FF6233 @ 12% on white
const COL_HOLD: COLORREF = rgb(242, 166, 0); // #F2A600
const COL_CUTAWAY: COLORREF = rgb(227, 54, 90); // #E3365A
const COL_CUTAWAY_SOFT: COLORREF = rgb(252, 232, 237);
const COL_LANDED: COLORREF = rgb(31, 169, 113); // #1FA971
const COL_INK: COLORREF = rgb(21, 23, 28); // #15171C
const COL_INK2: COLORREF = rgb(90, 96, 108); // #5A606C
const COL_INK3: COLORREF = rgb(140, 145, 156); // #8C919C
const COL_SURFACE: COLORREF = rgb(255, 255, 255); // #FFFFFF
const COL_SUNKEN: COLORREF = rgb(242, 243, 245); // #F2F3F5
const COL_HAIRLINE: COLORREF = rgb(230, 231, 235); // #15171C @ 10%
const COL_HAIRLINE_STRONG: COLORREF = rgb(214, 216, 222); // #15171C @ 16%
const COL_DISABLED: COLORREF = rgb(210, 213, 220);

struct ProviderPreset {
    label: &'static str,
    spec: &'static str,
    key_env: Option<&'static str>,
}

const PROVIDERS: &[ProviderPreset] = &[
    ProviderPreset {
        label: "OpenRouter (Claude Haiku 5.5)",
        spec: "openrouter:anthropic/claude-haiku-5.5",
        key_env: Some("OPENROUTER_API_KEY"),
    },
    ProviderPreset {
        label: "OpenAI (GPT-6 Luna)",
        spec: "openai:gpt-6-luna",
        key_env: Some("OPENAI_API_KEY"),
    },
    ProviderPreset {
        label: "Anthropic (Claude Sonnet)",
        spec: "anthropic:claude-sonnet-4-6",
        key_env: Some("ANTHROPIC_API_KEY"),
    },
    ProviderPreset {
        label: "Google Gemini (4 Hydrogen — Accurate)",
        spec: "gemini:gemini-4-hydrogen",
        key_env: Some("GEMINI_API_KEY"),
    },
    ProviderPreset {
        label: "Google Gemini (4 Neon — Computer Use)",
        spec: "gemini-computer-use:gemini-4-neon",
        key_env: Some("GEMINI_API_KEY"),
    },
    ProviderPreset {
        label: "Google Gemini (3.5 Flash Lite — Fast)",
        spec: "gemini:gemini-3.5-flash-lite",
        key_env: Some("GEMINI_API_KEY"),
    },
    ProviderPreset {
        label: "Magnitude (Local, 127.0.0.1:10100)",
        spec: "magnitude:auto",
        key_env: None,
    },
    ProviderPreset {
        label: "Ollama (Local, no key)",
        spec: "ollama:llama3.2-vision",
        key_env: None,
    },
    ProviderPreset {
        label: "Offline Demo (no key)",
        spec: "fake:demo",
        key_env: None,
    },
];

struct SttPreset {
    label: &'static str,
    spec: &'static str,
}

const STT_PRESETS: &[SttPreset] = &[
    SttPreset {
        label: "Auto (key, ONNX, or Windows Offline)",
        spec: "",
    },
    SttPreset {
        label: "Whisper Small · 249 MB · multilingual (ONNX)",
        spec: "whisper:small",
    },
    SttPreset {
        label: "Parakeet v3 · 670 MB · fast EN/EU (ONNX)",
        spec: "parakeet:v3",
    },
    SttPreset {
        label: "Canary 180M Flash · 582 MB · EN/DE/ES/FR (ONNX)",
        spec: "canary:180m-flash",
    },
    SttPreset {
        label: "Whisper Turbo · 1.08 GB · best accuracy (ONNX)",
        spec: "whisper:turbo",
    },
    SttPreset {
        label: "Windows Offline · built-in · no download",
        spec: "windows-speech",
    },
    SttPreset {
        label: "Whisper Local · server 127.0.0.1:8178",
        spec: "whisper-local",
    },
    SttPreset {
        label: "Groq Whisper Large v3 Turbo (key)",
        spec: "groq:whisper-large-v3-turbo",
    },
    SttPreset {
        label: "Google Gemini STT (key)",
        spec: "gemini:gemini-3.5-flash-lite",
    },
    SttPreset {
        label: "OpenAI STT (key)",
        spec: "openai:gpt-4o-mini-transcribe",
    },
];

struct ModeInfo {
    title: &'static str,
    mode: Mode,
    note: &'static str,
}

const MODES: &[ModeInfo] = &[
    ModeInfo {
        title: "Dry-run",
        mode: Mode::DryRun,
        note: "Shows what it would do. Nothing is clicked.",
    },
    ModeInfo {
        title: "Background",
        mode: Mode::Background,
        note: "Acts in your apps while you keep working. Your pointer stays put.",
    },
    ModeInfo {
        title: "Drive",
        mode: Mode::Drive,
        note: "Uses your real mouse and keyboard. Move to take over.",
    },
    ModeInfo {
        title: "Guide",
        mode: Mode::Guide,
        note: "Explains, points and draws. You do the clicking; it never acts.",
    },
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum StatusTone {
    Ready,
    Busy,
    Connecting,
    Error,
}

enum UiUpdate {
    Status(StatusTone, String),
    Log(String),
    Answer(String),
    Transcribed(String),
    Dictated(String),
    SelectProvider(usize),
    SttDownloadDone(String, Result<(), String>),
    TaskFinished {
        landed: bool,
        title: String,
        duration_s: u64,
    },
}

struct RunRequest {
    task: String,
    mode: Mode,
    app: String,
    provider_idx: usize,
    api_key: String,
    live_audio_rx: Option<std::sync::mpsc::Receiver<Vec<u8>>>,
    live_provider: Option<String>,
}

struct Shared {
    queue: Mutex<VecDeque<UiUpdate>>,
    brain: Mutex<Option<brain::Ensured>>,
    recorder: Mutex<Option<win::voice::Recorder>>,
    player: Mutex<Option<win::voice::Player>>,
    running: AtomicBool,
    listening: AtomicBool,
    live_active: AtomicBool,
    dictate_mode: AtomicBool,
    cancel: AtomicBool,
    drive_consented: AtomicBool,
    settings_open: AtomicBool,
    muted: AtomicBool,
    auto_stop_mic: AtomicBool,
    confirmations: AtomicBool,
    live_captions: AtomicBool,
    stt_downloading: AtomicBool,
    launch_at_login: AtomicBool,
    mode_idx: AtomicUsize,
    hotkey_idx: AtomicUsize,
    dpi: AtomicUsize,
    task_started: Mutex<Option<Instant>>,
    current_task: Mutex<String>,
    answer: Mutex<Option<String>>,
    settings: Mutex<win::settings::Settings>,
    active_provider: Mutex<(usize, String)>,
    status: Mutex<(StatusTone, String)>,
}

struct Controls {
    hwnd: HWND,
    settings_btn: HWND,
    mic_btn: HWND,
    task: HWND,
    run_btn: HWND,
    mode_btns: [HWND; 4],
    prov_lbl: HWND,
    prov_cb: HWND,
    key_lbl: HWND,
    key_edit: HWND,
    apply_btn: HWND,
    app_lbl: HWND,
    app_edit: HWND,
    topmost_chk: HWND,
    mute_chk: HWND,
    autostop_chk: HWND,
    confirm_chk: HWND,
    captions_chk: HWND,
    stt_lbl: HWND,
    stt_cb: HWND,
    stt_dl_btn: HWND,
    vocab_btn: HWND,
    login_chk: HWND,
    hotkey_cb: HWND,
    stop_btn: HWND,
    clear_btn: HWND,
    copy_ans_btn: HWND,
    dismiss_ans_btn: HWND,
    log_edit: HWND,
    history_btn: HWND,
    notes_btn: HWND,
    doctor_btn: HWND,
    update_btn: HWND,
    quit_btn: HWND,
    icon_big: isize,
    icon_small: isize,
    font_headline: HFONT,
    font_body: HFONT,
    font_label: HFONT,
    font_caption: HFONT,
    font_mono: HFONT,
    brush_surface: HBRUSH,
    brush_sunken: HBRUSH,
    shared: Arc<Shared>,
}

static ORIG_TASK_PROC: OnceLock<isize> = OnceLock::new();

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn hwnd_from_raw(raw: isize) -> HWND {
    HWND(raw as *mut c_void)
}

fn post(hwnd_raw: isize, shared: &Arc<Shared>, msg: UiUpdate) {
    if let Ok(mut q) = shared.queue.lock() {
        q.push_back(msg);
    }
    // SAFETY: WM_APP_EVENT wakes the UI loop to drain `shared.queue`.
    unsafe {
        let _ = PostMessageW(Some(hwnd_from_raw(hwnd_raw)), WM_APP_EVENT, WPARAM(0), LPARAM(0));
    }
}

fn get_text(hwnd: HWND) -> String {
    // SAFETY: valid child control on the UI thread.
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let n = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }
}

fn set_text(hwnd: HWND, s: &str) {
    let w = wide(s);
    // SAFETY: valid control and null-terminated UTF-16 buffer.
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(w.as_ptr()));
    }
}

fn set_cue(hwnd: HWND, hint: &str) {
    let w = wide(hint);
    // SAFETY: EM_SETCUEBANNER with persistent UTF-16 hint string.
    unsafe {
        SendMessageW(
            hwnd,
            EM_SETCUEBANNER,
            Some(WPARAM(1)),
            Some(LPARAM(w.as_ptr() as isize)),
        );
    }
}

fn append_log(log_edit: HWND, line: &str) {
    let formatted = format!("{line}\r\n");
    let w = wide(&formatted);
    // SAFETY: standard Win32 edit-control append at end of buffer.
    unsafe {
        let len = GetWindowTextLengthW(log_edit) as usize;
        SendMessageW(log_edit, EM_SETSEL, Some(WPARAM(len)), Some(LPARAM(len as isize)));
        SendMessageW(
            log_edit,
            EM_REPLACESEL,
            Some(WPARAM(0)),
            Some(LPARAM(w.as_ptr() as isize)),
        );
    }
}

fn msg_box_yes_no(owner: HWND, title: &str, text: &str) -> bool {
    let t = wide(title);
    let b = wide(text);
    // SAFETY: thread-safe Win32 modal prompt; owner may be HWND::default().
    let owner_opt = (!owner.0.is_null()).then_some(owner);
    let res = unsafe {
        MessageBoxW(
            owner_opt,
            PCWSTR(b.as_ptr()),
            PCWSTR(t.as_ptr()),
            MB_YESNO | MB_ICONQUESTION | MB_TOPMOST | MB_SETFOREGROUND,
        )
    };
    res == IDYES
}

fn msg_box_info(owner: HWND, title: &str, text: &str, error: bool) {
    let t = wide(title);
    let b = wide(text);
    let icon = if error { MB_ICONERROR } else { MB_ICONINFORMATION };
    let owner_opt = (!owner.0.is_null()).then_some(owner);
    // SAFETY: Win32 modal message box.
    unsafe {
        let _ = MessageBoxW(
            owner_opt,
            PCWSTR(b.as_ptr()),
            PCWSTR(t.as_ptr()),
            MB_OK | icon | MB_TOPMOST | MB_SETFOREGROUND,
        );
    }
}

fn initial_provider_index() -> usize {
    for (idx, p) in PROVIDERS.iter().enumerate() {
        if let Some(var) = p.key_env
            && std::env::var(var).is_ok_and(|v| !v.trim().is_empty())
        {
            return idx;
        }
    }
    0
}

fn env_key_for(idx: usize) -> String {
    PROVIDERS
        .get(idx)
        .and_then(|p| p.key_env)
        .and_then(|var| std::env::var(var).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn provider_idx_from_spec(spec: &str) -> Option<usize> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Migrate retired Gemini 2.5 Flash saved specs automatically.
    let target = if trimmed == "gemini:gemini-2.5-flash" {
        "gemini:gemini-3.5-flash-lite"
    } else {
        trimmed
    };
    PROVIDERS.iter().position(|p| p.spec == target)
}

fn window_dpi(hwnd: HWND) -> u32 {
    let d = unsafe { GetDpiForWindow(hwnd) };
    if d == 0 { 96 } else { d }
}

#[inline]
fn sc(px: i32, dpi: u32) -> i32 {
    ((px as f32) * (dpi as f32 / 96.0)).round() as i32
}

fn populate_running_apps(cb: HWND) {
    let current = get_text(cb);
    let mut names: Vec<String> = Vec::new();
    for rw in win::probe::raw_windows() {
        if let Some(p) = win::probe::image_path(rw.pid)
            && let Some(stem) = std::path::Path::new(&p).file_stem().and_then(|s| s.to_str())
        {
            let lower = stem.to_ascii_lowercase();
            if !lower.is_empty() && lower != "ashborn-windows" && !names.iter().any(|n| n.eq_ignore_ascii_case(&lower))
            {
                names.push(lower);
            }
        }
    }
    names.sort();
    unsafe {
        SendMessageW(cb, CB_RESETCONTENT_MSG, Some(WPARAM(0)), Some(LPARAM(0)));
        for n in &names {
            let w = wide(n);
            SendMessageW(cb, CB_ADDSTRING, Some(WPARAM(0)), Some(LPARAM(w.as_ptr() as isize)));
        }
    }
    set_text(cb, &current);
}

fn apply_hotkeys(hwnd: HWND, preset_idx: usize) {
    unsafe {
        let _ = UnregisterHotKey(hwnd, ID_HOTKEY_SUMMON);
        let _ = UnregisterHotKey(hwnd, ID_HOTKEY_MIC);
        let _ = UnregisterHotKey(hwnd, ID_HOTKEY_PASTE_LAST);
        let _ = UnregisterHotKey(hwnd, ID_HOTKEY_DICTATE);
        let (_, mods, vk) = HOTKEY_PRESETS[preset_idx.min(HOTKEY_PRESETS.len() - 1)];
        let _ = RegisterHotKey(hwnd, ID_HOTKEY_SUMMON, mods, vk);
        let _ = RegisterHotKey(hwnd, ID_HOTKEY_MIC, MOD_CONTROL_KEY | MOD_SHIFT_KEY, VK_M_KEY);
        // Hex-inspired direct dictate-at-cursor (Ctrl+Shift+D) & paste-last (Ctrl+Alt+V).
        let _ = RegisterHotKey(hwnd, ID_HOTKEY_DICTATE, MOD_CONTROL_KEY | MOD_SHIFT_KEY, VK_D_KEY);
        let _ = RegisterHotKey(hwnd, ID_HOTKEY_PASTE_LAST, MOD_CONTROL_KEY | MOD_ALT_KEY, VK_V_KEY);
    }
}

fn save_ui_settings(c: &Controls) {
    let prov_idx = unsafe { SendMessageW(c.prov_cb, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
    let preset = PROVIDERS.get(prov_idx);
    let mut api_key = get_text(c.key_edit);
    let app = get_text(c.app_edit).trim().to_string();
    let topmost = unsafe { SendMessageW(c.topmost_chk, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 }
        == BST_CHECKED_VAL as isize;
    let muted = unsafe { SendMessageW(c.mute_chk, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 }
        == BST_CHECKED_VAL as isize;
    let auto_stop = unsafe { SendMessageW(c.autostop_chk, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 }
        == BST_CHECKED_VAL as isize;
    let confirmations = unsafe { SendMessageW(c.confirm_chk, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 }
        == BST_CHECKED_VAL as isize;
    let live_captions = unsafe { SendMessageW(c.captions_chk, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 }
        == BST_CHECKED_VAL as isize;
    let login = unsafe { SendMessageW(c.login_chk, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 }
        == BST_CHECKED_VAL as isize;
    let hotkey_idx = (unsafe { SendMessageW(c.hotkey_cb, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize })
        .min(HOTKEY_PRESETS.len() - 1);

    c.shared.muted.store(muted, Ordering::Relaxed);
    c.shared.auto_stop_mic.store(auto_stop, Ordering::Relaxed);
    c.shared.confirmations.store(confirmations, Ordering::Relaxed);
    c.shared.live_captions.store(live_captions, Ordering::Relaxed);
    win::captions::set_enabled(live_captions);
    c.shared.launch_at_login.store(login, Ordering::Relaxed);
    c.shared.hotkey_idx.store(hotkey_idx, Ordering::Relaxed);
    if let Ok(pg) = c.shared.player.lock()
        && let Some(p) = pg.as_ref()
    {
        p.set_muted(muted);
    }

    if let Ok(mut s) = c.shared.settings.lock() {
        if let Some(p) = preset {
            s.provider_spec = p.spec.to_string();
            if let Some(var) = p.key_env {
                s.set_key(var, &api_key);
            }
        }
        let stt_idx = (unsafe { SendMessageW(c.stt_cb, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize })
            .min(STT_PRESETS.len() - 1);
        s.stt_spec = STT_PRESETS[stt_idx].spec.to_string();
        s.mode_idx = c.shared.mode_idx.load(Ordering::Relaxed);
        s.app = app;
        s.always_on_top = topmost;
        s.muted = muted;
        s.auto_stop_mic = auto_stop;
        s.confirmations = confirmations;
        s.live_captions = live_captions;
        s.launch_at_login = login;
        s.hotkey_idx = hotkey_idx;
        s.drive_consented = c.shared.drive_consented.load(Ordering::Relaxed);
        let _ = win::settings::save(&s);
    }
    win::settings::zeroize_string(&mut api_key);
}

fn copy_to_clipboard(hwnd: HWND, text: &str) {
    let w: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    let bytes = w.len() * 2;
    unsafe {
        let hmem = GlobalAlloc(GMEM_MOVEABLE_FLAG, bytes);
        if hmem.is_null() {
            return;
        }
        let dst = GlobalLock(hmem) as *mut u16;
        if dst.is_null() {
            let _ = GlobalFree(hmem);
            return;
        }
        std::ptr::copy_nonoverlapping(w.as_ptr(), dst, w.len());
        let _ = GlobalUnlock(hmem);
        if OpenClipboard(hwnd) == 0 {
            let _ = GlobalFree(hmem);
            return;
        }
        let _ = EmptyClipboard();
        if SetClipboardData(CF_UNICODETEXT_FMT, hmem).is_null() {
            let _ = GlobalFree(hmem);
        }
        let _ = CloseClipboard();
    }
}

fn set_tray_icon(hwnd: HWND, h_icon: isize, add: bool) {
    let mut tip = [0u16; 64];
    for (i, ch) in "Ashborn — Desktop Agent".encode_utf16().take(63).enumerate() {
        tip[i] = ch;
    }
    let nid = NotifyIconDataW {
        cb_size: size_of::<NotifyIconDataW>() as u32,
        hwnd,
        u_id: 1,
        u_flags: NIF_MESSAGE_FLAG | NIF_ICON_FLAG | NIF_TIP_FLAG,
        u_callback_message: WM_TRAY_MSG,
        h_icon,
        sz_tip: tip,
    };
    unsafe {
        let _ = Shell_NotifyIconW(if add { NIM_ADD_CMD } else { NIM_DELETE_CMD }, &nid);
    }
}

fn show_tray_menu(hwnd: HWND, c: &Controls) {
    unsafe {
        let menu = CreatePopupMenu();
        if menu == 0 {
            return;
        }
        let add = |id: usize, label: &str, checked: bool| {
            let w = wide(label);
            let flags = MF_STRING_FLAG | if checked { MF_CHECKED_FLAG } else { 0 };
            let _ = AppendMenuW(menu, flags, id, w.as_ptr());
        };
        add(MENU_SHOW, "Show Ashborn", IsWindowVisible(hwnd) != 0);
        add(MENU_MIC, "Toggle Mic", c.shared.listening.load(Ordering::Relaxed));
        add(MENU_MUTE, "Mute Voice Output", c.shared.muted.load(Ordering::Relaxed));
        let _ = AppendMenuW(menu, MF_SEPARATOR_FLAG, 0, std::ptr::null());
        add(
            MENU_SETTINGS,
            "Settings",
            c.shared.settings_open.load(Ordering::Relaxed),
        );
        add(MENU_DOCTOR, "Copy Diagnostics", false);
        add(MENU_UPDATE, "Check for Updates", false);
        let _ = AppendMenuW(menu, MF_SEPARATOR_FLAG, 0, std::ptr::null());
        add(MENU_QUIT, "Quit Ashborn", false);

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON_FLAG | TPM_RETURNCMD_FLAG | TPM_BOTTOMALIGN_FLAG,
            pt.x,
            pt.y,
            0,
            hwnd,
            std::ptr::null(),
        ) as usize;
        let _ = DestroyMenu(menu);

        match cmd {
            MENU_SHOW => summon_window(hwnd),
            MENU_MIC => {
                summon_window(hwnd);
                on_mic(c);
            }
            MENU_MUTE => {
                let next = !c.shared.muted.load(Ordering::Relaxed);
                SendMessageW(
                    c.mute_chk,
                    BM_SETCHECK,
                    Some(WPARAM(if next { BST_CHECKED_VAL } else { BST_UNCHECKED_VAL })),
                    Some(LPARAM(0)),
                );
                save_ui_settings(c);
            }
            MENU_SETTINGS => {
                summon_window(hwnd);
                c.shared.settings_open.store(true, Ordering::Relaxed);
                toggle_settings_controls(c, true);
            }
            MENU_DOCTOR => on_doctor(c),
            MENU_UPDATE => on_check_update(c),
            MENU_QUIT => {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            _ => {}
        }
    }
}

fn on_history(c: &Controls) {
    let recent = c.shared.settings.lock().map(|s| s.recent.clone()).unwrap_or_default();
    let dictations = win::captions::load_dictations(1);
    if dictations.is_empty() && recent.is_empty() {
        msg_box_info(c.hwnd, "History", "No completed tasks or dictations yet.", false);
        return;
    }
    if !dictations.is_empty() {
        let hwnd_raw = c.hwnd.0 as isize;
        let shared = Arc::clone(&c.shared);
        win::history_ui::open_dictation_history(
            c.hwnd,
            move |owner, text| {
                copy_to_clipboard(owner, text);
            },
            move |text| {
                post(hwnd_raw, &shared, UiUpdate::Dictated(text.to_string()));
            },
        );
        return;
    }
    let mut text = String::from("Recent tasks (click Yes to load the latest task back into the box):\r\n\r\n");
    for (i, r) in recent.iter().enumerate() {
        let mark = if r.landed { "done" } else { "stopped" };
        text.push_str(&format!("{}. [{} · {}s] {}\r\n", i + 1, mark, r.duration_s, r.title));
    }
    if msg_box_yes_no(c.hwnd, "Ashborn History", &text)
        && let Some(first) = recent.first()
    {
        set_text(c.task, &first.title);
        unsafe {
            let _ = SetFocus(Some(c.task));
        }
    }
}

fn on_notes(c: &Controls) {
    let app = get_text(c.app_edit).trim().to_string();
    let key = if app.is_empty() { "general".to_string() } else { app };
    let existing = c
        .shared
        .settings
        .lock()
        .ok()
        .and_then(|s| s.note_for(&key).map(str::to_string))
        .unwrap_or_default();
    let draft = get_text(c.task).trim().to_string();
    if !draft.is_empty() {
        let prompt = format!(
            "Save the current text box as a note for \"{key}\"?\n\nNote: {draft}\n\n(Current note: {})",
            if existing.is_empty() { "(none)" } else { &existing }
        );
        if msg_box_yes_no(c.hwnd, "Ashborn App Notes", &prompt)
            && let Ok(mut s) = c.shared.settings.lock()
        {
            s.set_note(&key, &draft);
            let _ = win::settings::save(&s);
            set_text(c.task, "");
            append_log(c.log_edit, &format!("note saved for {key}"));
        }
    } else {
        let mut body = if existing.is_empty() {
            format!(
                "No note saved for \"{key}\" yet.\n\nType a note in the Ashborn input box and click Notes again to save it."
            )
        } else {
            format!(
                "Saved note for \"{key}\":\n\n{existing}\n\nType new text in the input box and click Notes to replace it."
            )
        };
        let dictations = win::captions::load_dictations(6);
        if !dictations.is_empty() {
            body.push_str("\n\nSaved \"write here\" dictations:\n");
            for (i, d) in dictations.iter().enumerate() {
                body.push_str(&format!("{}. [{}] {}\n", i + 1, d.app, d.text));
            }
        }
        msg_box_info(c.hwnd, "Ashborn App Notes", &body, false);
    }
}

fn on_doctor(c: &Controls) {
    let dpi = window_dpi(c.hwnd);
    let brain_st = c
        .shared
        .status
        .lock()
        .map(|g| g.1.clone())
        .unwrap_or_else(|_| "unknown".into());
    let mic_ok = {
        let prov_idx = unsafe { SendMessageW(c.prov_cb, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
        let spec = PROVIDERS.get(prov_idx).map(|p| p.spec).unwrap_or("");
        let stt_idx = (unsafe { SendMessageW(c.stt_cb, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize })
            .min(STT_PRESETS.len() - 1);
        let stt_pref = STT_PRESETS[stt_idx].spec;
        let mut key = get_text(c.key_edit);
        let env_lookup = |k: &str| std::env::var(k).ok();
        let active_stt = win::voice::pick_stt_spec_with_pref(stt_pref, spec, &key, &env_lookup)
            .map(|(s, _)| s)
            .unwrap_or_else(|| "none (missing API key)".into());
        win::settings::zeroize_string(&mut key);
        let onnx = win::setup::installed_onnx_model().unwrap_or("not downloaded");
        let mag = if win::setup::probe_magnitude() { "up" } else { "down" };
        let ollama = if win::setup::probe_ollama() { "up" } else { "down" };
        let wl = if win::setup::probe_whisper_local() {
            "up"
        } else {
            "down"
        };
        format!("STT={active_stt}; ONNX={onnx}; local servers: magnitude={mag}, ollama={ollama}, whisper-local={wl}")
    };
    let report = c
        .shared
        .settings
        .lock()
        .map(|s| win::diag::build_report(env!("CARGO_PKG_VERSION"), dpi, &s, &brain_st, &mic_ok))
        .unwrap_or_default();
    copy_to_clipboard(c.hwnd, &report);
    msg_box_info(
        c.hwnd,
        "Ashborn Diagnostics (Copied)",
        &format!("{report}\nCopied to clipboard (API keys omitted)."),
        false,
    );
}

fn on_check_update(c: &Controls) {
    let hwnd_raw = c.hwnd.0 as isize;
    let shared = Arc::clone(&c.shared);
    post(hwnd_raw, &shared, UiUpdate::Log("checking for updates...".into()));
    std::thread::spawn(move || match win::update::check_latest(env!("CARGO_PKG_VERSION")) {
        Ok(win::update::UpdateResult::UpToDate { latest }) => {
            post(
                hwnd_raw,
                &shared,
                UiUpdate::Log(format!("up to date (latest {latest})")),
            );
            msg_box_info(
                hwnd_from_raw(hwnd_raw),
                "Ashborn Updates",
                &format!("You are up to date (v{}, latest {latest}).", env!("CARGO_PKG_VERSION")),
                false,
            );
        }
        Ok(win::update::UpdateResult::Available { latest, url }) => {
            post(
                hwnd_raw,
                &shared,
                UiUpdate::Log(format!("update available: {latest} ({url})")),
            );
            if msg_box_yes_no(
                hwnd_from_raw(hwnd_raw),
                "Update Available",
                &format!("Ashborn {latest} is available.\n\nOpen the GitHub Releases page?"),
            ) {
                let op = wide("open");
                let target = wide(&url);
                unsafe {
                    let _ = ShellExecuteW(
                        hwnd_from_raw(hwnd_raw),
                        op.as_ptr(),
                        target.as_ptr(),
                        std::ptr::null(),
                        std::ptr::null(),
                        1, // SW_SHOWNORMAL
                    );
                }
            }
        }
        Err(e) => {
            post(hwnd_raw, &shared, UiUpdate::Log(format!("update check: {e}")));
            msg_box_info(hwnd_from_raw(hwnd_raw), "Ashborn Updates", &e, false);
        }
    });
}

fn summon_window(hwnd: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
}

fn answer_banner_height(c: &Controls) -> i32 {
    if c.shared.answer.lock().ok().is_some_and(|g| g.is_some()) {
        64
    } else {
        0
    }
}

/// Start (or restart) the bundled brain with the chosen provider and API key.
fn start_brain(hwnd_raw: isize, shared: &Arc<Shared>, provider_idx: usize, api_key: &str) -> Result<(), String> {
    let preset = PROVIDERS.get(provider_idx).ok_or("invalid provider")?;
    post(
        hwnd_raw,
        shared,
        UiUpdate::Status(StatusTone::Connecting, "Connecting".into()),
    );
    if let Ok(mut guard) = shared.brain.lock() {
        *guard = None;
    }
    let mut envs: Vec<(&str, &str)> = vec![("ASHBORN_PROVIDER", preset.spec)];
    if preset.spec.starts_with("magnitude:") && std::env::var_os("ASHBORN_MAGNITUDE_BASE_URL").is_none() {
        envs.push(("ASHBORN_MAGNITUDE_BASE_URL", "http://127.0.0.1:10100/inference/v1"));
    }
    let stt_pref = shared
        .settings
        .lock()
        .ok()
        .map(|s| s.stt_spec.clone())
        .unwrap_or_default();
    if !stt_pref.is_empty() && stt_pref != win::voice::WINDOWS_SPEECH_SPEC {
        envs.push(("ASHBORN_STT", stt_pref.as_str()));
    }
    if let Some(var) = preset.key_env
        && !api_key.trim().is_empty()
    {
        envs.push((var, api_key.trim()));
    }
    let exe = std::env::current_exe().unwrap_or_default();
    let mut ensured = brain::start_owned(DEFAULT_BRAIN_URL, &exe, brain::START_WAIT, &envs)?;
    if let Some(b) = &ensured.started {
        for note in b.notes() {
            post(hwnd_raw, shared, UiUpdate::Log(format!("brain: {note}")));
        }
    }
    let check_args = Args {
        brain: ensured.url.clone(),
        text: None,
        mode: Mode::DryRun,
        private: None,
        fake: false,
        seconds: 30,
        yes: false,
    };
    let check_hooks = RunHooks {
        owner_token: ensured.owner_token.clone(),
        ..RunHooks::fake()
    };
    let check = runner::run_with_output(CLIENT_NAME, &check_args, fakes::backends(None).0, check_hooks, |line| {
        if line != runner::NO_SCREEN_SENT {
            post(hwnd_raw, shared, UiUpdate::Log(line));
        }
    });
    if let Err(e) = check {
        let msg = match &mut ensured.started {
            Some(b) => match b.exited() {
                Some(why) => format!("{e}\n{why}"),
                None => e,
            },
            None => crate::explain(e),
        };
        return Err(msg);
    }
    if let Ok(mut guard) = shared.brain.lock() {
        *guard = Some(ensured);
    }
    if let Ok(mut active) = shared.active_provider.lock() {
        *active = (provider_idx, api_key.trim().to_string());
    }
    post(hwnd_raw, shared, UiUpdate::Status(StatusTone::Ready, "Ready".into()));
    Ok(())
}

fn ensure_brain_ready(
    hwnd_raw: isize,
    shared: &Arc<Shared>,
    provider_idx: usize,
    api_key: &str,
) -> Result<(String, Option<String>), String> {
    let mut need_start = false;
    if let Ok(mut guard) = shared.brain.lock() {
        match guard.as_mut() {
            None => need_start = true,
            Some(ensured) => {
                if let Some(b) = ensured.started.as_mut()
                    && let Some(why) = b.exited()
                {
                    post(hwnd_raw, shared, UiUpdate::Log(format!("brain: {why}")));
                    need_start = true;
                }
            }
        }
    }
    if !need_start
        && let Ok(active) = shared.active_provider.lock()
        && (active.0 != provider_idx || (!api_key.trim().is_empty() && active.1 != api_key.trim()))
    {
        need_start = true;
    }
    if need_start {
        start_brain(hwnd_raw, shared, provider_idx, api_key)?;
    }
    let guard = shared.brain.lock().map_err(|_| "brain lock poisoned")?;
    let ensured = guard.as_ref().ok_or("no brain session")?;
    Ok((ensured.url.clone(), ensured.owner_token.clone()))
}

fn find_external_window(own_pid: u32, cached_raw: isize) -> Option<HWND> {
    let valid_ext = |h: HWND| -> bool {
        if h.0.is_null() {
            return false;
        }
        let (pid, _) = win::probe::owner_of(h);
        if pid == 0 || pid == own_pid {
            return false;
        }
        let cls = win::probe::class_name(h);
        !crate::winlist::is_shell_window(&cls)
    };
    let fg = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
    if valid_ext(fg) {
        return Some(fg);
    }
    if cached_raw != 0 {
        let ch = HWND(cached_raw as *mut _);
        if unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(ch) }.as_bool() && valid_ext(ch) {
            return Some(ch);
        }
    }
    for rw in win::probe::raw_windows() {
        let h = win::probe::hwnd(rw.hwnd);
        if valid_ext(h) {
            return Some(h);
        }
    }
    None
}

fn restore_external_focus() {
    let own_pid = std::process::id();
    let fg = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
    let (fg_pid, _) = win::probe::owner_of(fg);
    if fg_pid != own_pid {
        return;
    }
    if let Some(ext) = find_external_window(own_pid, 0) {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                ext,
                windows::Win32::UI::WindowsAndMessaging::SW_RESTORE,
            );
            let _ = windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(ext);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

fn run_task_worker(hwnd_raw: isize, shared: Arc<Shared>, req: RunRequest) {
    let started = Instant::now();
    win::init().ok();
    post(hwnd_raw, &shared, UiUpdate::Log(format!("> {}", req.task)));
    let (url, owner_token) = match ensure_brain_ready(hwnd_raw, &shared, req.provider_idx, &req.api_key) {
        Ok(v) => v,
        Err(e) => {
            post(hwnd_raw, &shared, UiUpdate::Log(format!("error: {e}")));
            post(
                hwnd_raw,
                &shared,
                UiUpdate::Status(StatusTone::Error, "Not reachable".into()),
            );
            post(
                hwnd_raw,
                &shared,
                UiUpdate::TaskFinished {
                    landed: false,
                    title: req.task,
                    duration_s: started.elapsed().as_secs(),
                },
            );
            return;
        }
    };

    let private = if req.app.trim().is_empty() {
        None
    } else {
        Some(req.app.trim().to_string())
    };
    let args = Args {
        brain: url,
        text: Some(req.task.clone()),
        mode: req.mode,
        private: private.clone(),
        fake: false,
        seconds: 120,
        yes: false,
    };

    let target = match private.as_deref().map(win::find_target).transpose() {
        Ok(t) => t,
        Err(e) => {
            post(hwnd_raw, &shared, UiUpdate::Log(format!("error: {e}")));
            post(
                hwnd_raw,
                &shared,
                UiUpdate::Status(StatusTone::Error, "App not found".into()),
            );
            post(
                hwnd_raw,
                &shared,
                UiUpdate::TaskFinished {
                    landed: false,
                    title: req.task,
                    duration_s: started.elapsed().as_secs(),
                },
            );
            return;
        }
    };

    let backends = match win::backends(target, req.mode == Mode::Background) {
        Ok(b) => b,
        Err(e) => {
            post(hwnd_raw, &shared, UiUpdate::Log(format!("error: {e}")));
            post(
                hwnd_raw,
                &shared,
                UiUpdate::Status(StatusTone::Error, "Capture blocked".into()),
            );
            post(
                hwnd_raw,
                &shared,
                UiUpdate::TaskFinished {
                    landed: false,
                    title: req.task,
                    duration_s: started.elapsed().as_secs(),
                },
            );
            return;
        }
    };

    let monitor = match win::monitor::Monitor::start() {
        Ok(m) => m,
        Err(e) => {
            post(hwnd_raw, &shared, UiUpdate::Log(format!("error: {e}")));
            post(
                hwnd_raw,
                &shared,
                UiUpdate::Status(StatusTone::Error, "Hook error".into()),
            );
            post(
                hwnd_raw,
                &shared,
                UiUpdate::TaskFinished {
                    landed: false,
                    title: req.task,
                    duration_s: started.elapsed().as_secs(),
                },
            );
            return;
        }
    };

    let drive_consent = if req.mode == Mode::Drive {
        if !shared.drive_consented.load(Ordering::Relaxed) {
            let ok = msg_box_yes_no(
                hwnd_from_raw(hwnd_raw),
                "Allow Drive mode?",
                "Drive uses your real mouse and keyboard.\n\nMove to take over, or press Esc twice to stop.\n\nAllow Drive mode?",
            );
            if !ok {
                post(hwnd_raw, &shared, UiUpdate::Log("Drive mode was not accepted.".into()));
                post(hwnd_raw, &shared, UiUpdate::Status(StatusTone::Ready, "Ready".into()));
                post(
                    hwnd_raw,
                    &shared,
                    UiUpdate::TaskFinished {
                        landed: false,
                        title: req.task,
                        duration_s: started.elapsed().as_secs(),
                    },
                );
                return;
            }
            shared.drive_consented.store(true, Ordering::Relaxed);
            if let Ok(mut s) = shared.settings.lock() {
                s.drive_consented = true;
                s.mode_idx = 2;
                let _ = win::settings::save(&s);
            }
        }
        true
    } else {
        false
    };

    let consent_ask = Box::new(move |question: &str| {
        if msg_box_yes_no(hwnd_from_raw(hwnd_raw), "Ashborn Privacy Consent", question) {
            Some("y\n".to_string())
        } else {
            Some("n\n".to_string())
        }
    });
    let consent =
        Gate::new(ashborn_client_core::consent::default_path(), false, consent_ask).sharing(disclosure(&args));

    let confirm_shared = Arc::clone(&shared);
    let confirm_ask: ConfirmAsk = Box::new(move |r| {
        if !confirm_shared.confirmations.load(Ordering::Relaxed) {
            return true;
        }
        // Non-activating floating pill with countdown timer: never steals
        // keyboard focus from the user's active app and never appears in screenshots.
        win::confirm::ask(&r.summary, None)
    });

    if let Ok(mut pg) = shared.player.lock() {
        let p = win::voice::Player::new(win::voice::VOICE_OUT_SAMPLE_RATE);
        p.set_muted(shared.muted.load(Ordering::Relaxed));
        *pg = Some(p);
    }
    let player_shared = Arc::clone(&shared);
    let voice_out: VoiceOut = Box::new(move |pcm| {
        if let Ok(pg) = player_shared.player.lock()
            && let Some(p) = pg.as_ref()
        {
            p.enqueue(pcm);
        }
    });
    let draw_shared = Arc::clone(&shared);
    let draw_cue: DrawCue = Box::new(move |cue| {
        let (inner, id, color, keep) = match cue {
            OverlayCue::Styled { cue, id, color, keep } => (*cue, id, color, keep),
            other => (other, None, None, false),
        };
        match inner {
            OverlayCue::Point { x, y } => {
                win::overlay::show_point(x.round() as i32, y.round() as i32, "Guide");
            }
            OverlayCue::Circle { x, y, r, label } => {
                win::overlay::show_circle_styled(
                    x.round() as i32,
                    y.round() as i32,
                    r.round() as i32,
                    &label,
                    id,
                    color,
                    keep,
                );
            }
            OverlayCue::Ellipse { x, y, w, h, label } => {
                win::overlay::show_ellipse_styled(
                    [x.round() as i32, y.round() as i32, w.round() as i32, h.round() as i32],
                    &label,
                    id,
                    color,
                    keep,
                );
            }
            OverlayCue::Arrow { x1, y1, x2, y2, label } => win::overlay::show_arrow_styled(
                [
                    x1.round() as i32,
                    y1.round() as i32,
                    x2.round() as i32,
                    y2.round() as i32,
                ],
                &label,
                id,
                color,
                keep,
            ),
            OverlayCue::Line { x1, y1, x2, y2 } => win::overlay::show_line_styled(
                [
                    x1.round() as i32,
                    y1.round() as i32,
                    x2.round() as i32,
                    y2.round() as i32,
                ],
                id,
                color,
                keep,
            ),
            OverlayCue::Stroke { pts, width, marker } => {
                let ip: Vec<(i32, i32)> = pts
                    .into_iter()
                    .map(|(x, y)| (x.round() as i32, y.round() as i32))
                    .collect();
                win::overlay::show_stroke(ip, width as f32, marker, id, color, keep);
            }
            OverlayCue::Box { x, y, w, h, label } => {
                let left = x.round() as i32;
                let top = y.round() as i32;
                win::overlay::show_rect_styled(
                    [
                        left,
                        top,
                        left + (w.round() as i32).max(12),
                        top + (h.round() as i32).max(12),
                    ],
                    &label,
                    id,
                    color,
                    keep,
                );
            }
            OverlayCue::Step { k, x, y, label } => {
                win::overlay::show_step_styled(k, x.round() as i32, y.round() as i32, &label, id, color, keep);
            }
            OverlayCue::Label { x, y, text } => {
                win::overlay::show_label_styled(x.round() as i32, y.round() as i32, &text, id, color, keep);
            }
            OverlayCue::Answer { text } => {
                if !text.trim().is_empty() {
                    post(hwnd_raw, &draw_shared, UiUpdate::Answer(text));
                }
            }
            OverlayCue::Erase { id: Some(target) } => win::overlay::erase_id(&target),
            OverlayCue::Erase { id: None } | OverlayCue::Clear => win::overlay::clear(),
            OverlayCue::Styled { .. } => {}
        }
    });

    let hooks = RunHooks {
        target: target.unwrap_or(FAKE_TARGET),
        user_events: Box::new(move || monitor.drain()),
        consent: Some(consent),
        owner_token,
    };

    let open_fn: OpenFn = Box::new(win::launcher::open);
    let own_pid = std::process::id();
    let last_ext = std::sync::Arc::new(std::sync::atomic::AtomicIsize::new(0));
    let last_ext_bg = Arc::clone(&last_ext);
    let fg_target_fn: ForegroundTargetFn = Box::new(move || {
        let cached = last_ext_bg.load(Ordering::Relaxed);
        let h = find_external_window(own_pid, cached)?;
        last_ext_bg.store(h.0 as isize, Ordering::Relaxed);
        let (pid, _) = win::probe::owner_of(h);
        if pid == 0 || pid == own_pid {
            return None;
        }
        let start_time = win::probe::start_time(pid)?;
        Some(ashborn_client_core::privacy::TargetBinding { pid, start_time })
    });

    let is_live = req.live_audio_rx.is_some();
    if req.mode == Mode::DryRun {
        post(
            hwnd_raw,
            &shared,
            UiUpdate::Log(
                "mode: Dry-run (simulation only — switch to Drive so Ashborn can move the cursor, click, type, and open)"
                    .into(),
            ),
        );
    } else if req.mode == Mode::Drive {
        post(
            hwnd_raw,
            &shared,
            UiUpdate::Log("mode: Drive (real mouse & keyboard active; Esc twice to stop)".into()),
        );
    }
    // Hand keyboard focus back to the user's app behind Ashborn so `type`/`press`
    // and UIA/OCR grounding target that app instead of Ashborn's own window.
    if req.mode == Mode::Drive && req.app.trim().is_empty() {
        restore_external_focus();
    }
    post(
        hwnd_raw,
        &shared,
        UiUpdate::Status(StatusTone::Busy, if is_live { "Live" } else { "Working" }.into()),
    );
    win::hud::show(if is_live { "Live voice session" } else { &req.task }, Some(hwnd_raw));
    let log_shared = Arc::clone(&shared);
    let handlers = DesktopHandlers {
        voice_out: Some(voice_out),
        draw_cue: Some(draw_cue),
        open_fn: Some(open_fn),
        fg_target_fn: Some(fg_target_fn),
        confirmations: Some(shared.confirmations.load(Ordering::Relaxed)),
    };
    let on_line = |line: String| {
        let cc_on = log_shared.live_captions.load(Ordering::Relaxed);
        if let Some(rest) = line.strip_prefix("transcript:") {
            // Format from runner: `transcript:<role>:<final|partial>: <text>`
            if let Some((meta, text)) = rest.split_once(": ") {
                let is_user = meta.starts_with("user:");
                let is_final = meta.ends_with(":final");
                let clean = text.trim();
                if !clean.is_empty() {
                    win::captions::show(if is_user { "You" } else { "Ashborn" }, clean, cc_on);
                    if is_user
                        && is_final
                        && let Some(dictated) = win::captions::parse_dictation_command(clean)
                    {
                        let refined = win::vocab::process_transcript_for(&dictated, &req.app);
                        if !refined.is_empty() {
                            win::captions::save_dictation(&refined, &req.app);
                        }
                    }
                }
            }
            return;
        }
        if let Some(say) = line.strip_prefix("say: ") {
            let text = say.trim();
            if !text.is_empty() {
                win::hud::show(text, Some(hwnd_raw));
                win::captions::show("Ashborn", text, cc_on);
                post(hwnd_raw, &log_shared, UiUpdate::Answer(text.to_string()));
            }
        } else if line.contains(" ok=false ") {
            win::hud::show("Action blocked or retrying…", Some(hwnd_raw));
        } else if line.starts_with("c_") && line.contains(" ok=true") {
            win::hud::show("Done — watching screen…", Some(hwnd_raw));
        }
        post(hwnd_raw, &log_shared, UiUpdate::Log(line));
    };
    let res = if let Some(audio_rx) = req.live_audio_rx {
        let live_cfg = LiveConfig {
            provider: req.live_provider,
            speak: !shared.muted.load(Ordering::Relaxed),
            audio_rx,
        };
        runner::run_live_session(
            CLIENT_NAME,
            &args,
            backends,
            hooks,
            drive_consent,
            Some(confirm_ask),
            handlers,
            live_cfg,
            Some(&shared.cancel),
            on_line,
        )
    } else {
        runner::run_with_desktop(
            CLIENT_NAME,
            &args,
            backends,
            hooks,
            drive_consent,
            Some(confirm_ask),
            handlers,
            Some(&shared.cancel),
            on_line,
        )
    };
    if is_live {
        shared.live_active.store(false, Ordering::Relaxed);
        shared.listening.store(false, Ordering::Relaxed);
        if let Ok(mut rec) = shared.recorder.lock() {
            let _ = rec.take();
        }
    }
    if let Ok(mut pg) = shared.player.lock() {
        if let Some(mut p) = pg.take() {
            if shared.cancel.load(Ordering::Relaxed) {
                p.stop();
            }
        }
    }
    let landed = res.is_ok();
    if let Err(e) = res {
        post(hwnd_raw, &shared, UiUpdate::Log(format!("error: {e}")));
        post(hwnd_raw, &shared, UiUpdate::Status(StatusTone::Error, "Stopped".into()));
    } else {
        post(hwnd_raw, &shared, UiUpdate::Status(StatusTone::Ready, "Ready".into()));
    }
    post(
        hwnd_raw,
        &shared,
        UiUpdate::TaskFinished {
            landed,
            title: req.task,
            duration_s: started.elapsed().as_secs(),
        },
    );
}

fn prompt_drive_if_dry_run(c: &Controls) -> Mode {
    let mode_idx = c.shared.mode_idx.load(Ordering::Relaxed);
    let mode = MODES.get(mode_idx).map(|m| m.mode).unwrap_or(Mode::Drive);
    if mode != Mode::DryRun {
        return mode;
    }
    let switch = msg_box_yes_no(
        c.hwnd,
        "Ashborn is in Dry-run mode",
        "In Dry-run mode Ashborn cannot move the cursor, click, type, or open apps.\n\nSwitch to Drive mode so Ashborn can control your mouse and keyboard?\n\n(Move your mouse or press Esc twice anytime to stop.)",
    );
    if switch {
        c.shared.mode_idx.store(2, Ordering::Relaxed);
        c.shared.drive_consented.store(true, Ordering::Relaxed);
        save_ui_settings(c);
        unsafe {
            for b in c.mode_btns {
                let _ = InvalidateRect(Some(b), None, false);
            }
            let _ = InvalidateRect(Some(c.hwnd), None, false);
        }
        return Mode::Drive;
    }
    Mode::DryRun
}

fn on_run(c: &Controls) {
    if c.shared.running.load(Ordering::Relaxed) {
        return;
    }
    let raw_task = get_text(c.task).trim().to_string();
    if raw_task.is_empty() {
        msg_box_info(c.hwnd, "Ashborn", "Ask Ashborn to do something first.", false);
        unsafe {
            let _ = SetFocus(Some(c.task));
        }
        return;
    }
    let app = get_text(c.app_edit).trim().to_string();
    let cc_on = c.shared.live_captions.load(Ordering::Relaxed);
    let task = if let Some(dictated) = win::captions::parse_dictation_command(&raw_task) {
        win::captions::save_dictation(&dictated, &app);
        win::captions::show("Saved & typing", &dictated, cc_on);
        append_log(c.log_edit, &format!("saved dictation: {dictated}"));
        format!("Type this exact text into the currently focused field (do not press Enter): {dictated}")
    } else {
        win::captions::show("You", &raw_task, cc_on);
        raw_task
    };
    let mode = prompt_drive_if_dry_run(c);
    if mode == Mode::Background && app.is_empty() {
        if !c.shared.settings_open.swap(true, Ordering::Relaxed) {
            toggle_settings_controls(c, true);
        }
        msg_box_info(
            c.hwnd,
            "Background Mode",
            "Background acts inside one app only.\nEnter an app name in Settings → App (e.g. notepad or calc), or pick Drive.",
            true,
        );
        return;
    }
    let prov_idx = unsafe { SendMessageW(c.prov_cb, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
    let api_key = get_text(c.key_edit);

    c.shared.running.store(true, Ordering::Relaxed);
    c.shared.cancel.store(false, Ordering::Relaxed);
    if let Ok(mut ts) = c.shared.task_started.lock() {
        *ts = Some(Instant::now());
    }
    if let Ok(mut ct) = c.shared.current_task.lock() {
        *ct = task.clone();
    }
    unsafe {
        let _ = EnableWindow(c.run_btn, false);
        let _ = EnableWindow(c.stop_btn, true);
        let _ = SetTimer(Some(c.hwnd), TIMER_ELAPSED, 500, None);
        let _ = InvalidateRect(Some(c.run_btn), None, false);
        let _ = InvalidateRect(Some(c.stop_btn), None, false);
        let _ = InvalidateRect(Some(c.hwnd), None, false);
    }
    set_text(c.task, "");

    let hwnd_raw = c.hwnd.0 as isize;
    let shared = Arc::clone(&c.shared);
    let req = RunRequest {
        task,
        mode,
        app,
        provider_idx: prov_idx,
        api_key,
        live_audio_rx: None,
        live_provider: None,
    };
    std::thread::spawn(move || run_task_worker(hwnd_raw, shared, req));
}

fn on_apply_provider(c: &Controls) {
    if c.shared.running.load(Ordering::Relaxed) {
        msg_box_info(
            c.hwnd,
            "Ashborn",
            "Stop the current task before switching the model or key.",
            false,
        );
        return;
    }
    save_ui_settings(c);
    let prov_idx = unsafe { SendMessageW(c.prov_cb, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
    let api_key = get_text(c.key_edit);
    let hwnd_raw = c.hwnd.0 as isize;
    let shared = Arc::clone(&c.shared);
    std::thread::spawn(move || {
        if let Err(e) = start_brain(hwnd_raw, &shared, prov_idx, &api_key) {
            post(hwnd_raw, &shared, UiUpdate::Log(format!("error: {e}")));
            post(
                hwnd_raw,
                &shared,
                UiUpdate::Status(StatusTone::Error, "Not reachable".into()),
            );
        }
    });
}

fn on_dictate(c: &Controls) {
    if c.shared.listening.load(Ordering::Relaxed) {
        on_mic(c);
        return;
    }
    let auto_stop = c.shared.auto_stop_mic.load(Ordering::Relaxed);
    match win::voice::Recorder::start_with_vad(auto_stop) {
        Ok(rec) => {
            if let Ok(mut g) = c.shared.recorder.lock() {
                *g = Some(rec);
            }
            c.shared.dictate_mode.store(true, Ordering::Relaxed);
            c.shared.listening.store(true, Ordering::Relaxed);
            if !c.shared.muted.load(Ordering::Relaxed) {
                #[link(name = "user32")]
                unsafe extern "system" {
                    fn MessageBeep(u_type: u32) -> i32;
                }
                unsafe {
                    let _ = MessageBeep(0x40);
                }
            }
            win::captions::show("Dictate", "Listening...", true);
            unsafe {
                let _ = SetTimer(Some(c.hwnd), TIMER_MIC, 60, None);
                let _ = InvalidateRect(Some(c.mic_btn), None, false);
            }
            append_log(
                c.log_edit,
                "dictate: listening (Ctrl+Shift+D or pause to insert at cursor).",
            );
        }
        Err(e) => append_log(c.log_edit, &format!("dictate: mic error: {e}")),
    }
}

fn on_mic(c: &Controls) {
    let prov_idx = unsafe { SendMessageW(c.prov_cb, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
    let provider_spec = PROVIDERS.get(prov_idx).map(|p| p.spec).unwrap_or("");
    let stt_idx = (unsafe { SendMessageW(c.stt_cb, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize })
        .min(STT_PRESETS.len() - 1);
    let stt_pref = STT_PRESETS[stt_idx].spec;
    let mut api_key = get_text(c.key_edit);
    let saved_lookup = |k: &str| {
        std::env::var(k).ok().filter(|v| !v.trim().is_empty()).or_else(|| {
            c.shared
                .settings
                .lock()
                .ok()
                .and_then(|s| s.key_for(k).map(str::to_string))
        })
    };

    if c.shared.live_active.swap(false, Ordering::Relaxed) {
        c.shared.listening.store(false, Ordering::Relaxed);
        c.shared.cancel.store(true, Ordering::Relaxed);
        win::overlay::clear();
        if let Ok(pg) = c.shared.player.lock()
            && let Some(p) = pg.as_ref()
        {
            p.flush();
        }
        if let Ok(mut rec) = c.shared.recorder.lock() {
            let _ = rec.take();
        }
        win::settings::zeroize_string(&mut api_key);
        unsafe {
            let _ = KillTimer(Some(c.hwnd), TIMER_MIC);
            let _ = InvalidateRect(Some(c.mic_btn), None, false);
            let _ = InvalidateRect(Some(c.hwnd), None, false);
        }
        return;
    }

    if c.shared.listening.load(Ordering::Relaxed) {
        c.shared.listening.store(false, Ordering::Relaxed);
        let was_dictate = c.shared.dictate_mode.swap(false, Ordering::Relaxed);
        let recorder = c.shared.recorder.lock().ok().and_then(|mut g| g.take());
        unsafe {
            let _ = KillTimer(Some(c.hwnd), TIMER_MIC);
            let _ = EnableWindow(c.mic_btn, false);
            let _ = InvalidateRect(Some(c.mic_btn), None, false);
        }
        let Some(rec) = recorder else {
            win::settings::zeroize_string(&mut api_key);
            unsafe {
                let _ = EnableWindow(c.mic_btn, true);
            }
            return;
        };
        let stt_choice = win::voice::pick_stt_spec_with_pref(stt_pref, provider_spec, &api_key, &saved_lookup);
        win::settings::zeroize_string(&mut api_key);
        let hwnd_raw = c.hwnd.0 as isize;
        let shared = Arc::clone(&c.shared);
        post(
            hwnd_raw,
            &shared,
            UiUpdate::Status(StatusTone::Busy, "Transcribing".into()),
        );
        std::thread::spawn(move || {
            let pcm = win::voice::trim_silence(&rec.stop(), win::voice::SAMPLE_RATE);
            let result = if pcm.len() < 1600 {
                Err("No audio heard — click the mic, speak, then click again.".into())
            } else if let Some((stt_spec, env_kv)) = stt_choice {
                let wav_path = std::env::temp_dir().join(format!("ashborn-mic-{}.wav", std::process::id()));
                let wav = win::voice::encode_wav(&pcm, win::voice::SAMPLE_RATE);
                match std::fs::write(&wav_path, &wav) {
                    Ok(()) => {
                        let exe = std::env::current_exe().unwrap_or_default();
                        let kv_ref = env_kv.as_ref().map(|(k, v)| (*k, v.as_str()));
                        let res = win::voice::transcribe_wav(&exe, &wav_path, &stt_spec, kv_ref);
                        let _ = std::fs::remove_file(&wav_path);
                        res
                    }
                    Err(e) => Err(format!("could not write temp audio: {e}")),
                }
            } else {
                Err("Voice needs an OpenAI, Gemini, DeepSeek, or Groq key (or ASHBORN_STT=whisper-local), or try Offline Demo.".into())
            };
            match result {
                Ok(text) if text.trim().is_empty() => {
                    post(hwnd_raw, &shared, UiUpdate::Log("mic: nothing heard".into()));
                    post(hwnd_raw, &shared, UiUpdate::Transcribed(String::new()));
                    post(hwnd_raw, &shared, UiUpdate::Status(StatusTone::Ready, "Ready".into()));
                }
                Ok(text) => {
                    let processed = win::vocab::process_transcript(&text);
                    if processed.trim().is_empty() {
                        post(hwnd_raw, &shared, UiUpdate::Log("mic: nothing heard".into()));
                        post(hwnd_raw, &shared, UiUpdate::Transcribed(String::new()));
                        post(hwnd_raw, &shared, UiUpdate::Status(StatusTone::Ready, "Ready".into()));
                    } else {
                        let cc_on = shared.live_captions.load(Ordering::Relaxed);
                        if was_dictate {
                            win::captions::save_dictation(&processed, "cursor");
                            win::captions::show("Dictated", &processed, cc_on);
                            post(hwnd_raw, &shared, UiUpdate::Log(format!("dictated: {processed}")));
                            post(hwnd_raw, &shared, UiUpdate::Dictated(processed));
                        } else {
                            win::captions::show("You", &processed, cc_on);
                            post(hwnd_raw, &shared, UiUpdate::Log(format!("mic: {processed}")));
                            post(hwnd_raw, &shared, UiUpdate::Transcribed(processed));
                        }
                    }
                }
                Err(e) => {
                    post(hwnd_raw, &shared, UiUpdate::Log(format!("voice: {e}")));
                    post(hwnd_raw, &shared, UiUpdate::Answer(format!("Voice error: {e}")));
                    post(hwnd_raw, &shared, UiUpdate::Transcribed(String::new()));
                    post(
                        hwnd_raw,
                        &shared,
                        UiUpdate::Status(StatusTone::Error, "Voice error".into()),
                    );
                }
            }
        });
        return;
    }

    // Full-duplex Live Voice mode (direct 24 kHz PCM16 WebSocket streaming to src/ashborn/live/,
    // zero .wav file, zero STT subprocess). Set ASHBORN_LIVE=0 to force push-to-talk.
    // Whenever the user picks an explicit STT backend in Settings -> Voice (such as
    // whisper:small, parakeet:v3, windows-speech, or whisper-local), use push-to-talk
    // with that model instead — otherwise the brain refuses live.start when stt is local
    // and the mic sits listening with no response.
    let live_enabled = std::env::var("ASHBORN_LIVE").as_deref() != Ok("0") && stt_pref.trim().is_empty();
    if live_enabled
        && !c.shared.running.load(Ordering::Relaxed)
        && win::voice::has_live_provider(provider_spec, &api_key, &saved_lookup)
    {
        let mode = prompt_drive_if_dry_run(c);
        let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(32);
        let agent_speaking = c
            .shared
            .player
            .lock()
            .ok()
            .and_then(|pg| pg.as_ref().map(|p| p.playing_flag()));
        let barge_shared = Arc::clone(&c.shared);
        let on_barge_in: win::voice::BargeInFn = Box::new(move || {
            win::overlay::clear();
            if let Ok(pg) = barge_shared.player.lock()
                && let Some(p) = pg.as_ref()
            {
                p.flush();
            }
        });
        match win::voice::Recorder::start_streaming(tx, agent_speaking, Some(on_barge_in)) {
            Ok(rec) => {
                let app = get_text(c.app_edit).trim().to_string();
                let live_provider = if provider_spec == "fake:demo" {
                    Some("fake:demo".to_string())
                } else if provider_spec.starts_with("openai:") {
                    Some("openai-realtime:gpt-realtime".to_string())
                } else if provider_spec.starts_with("qwen:") {
                    Some(provider_spec.to_string())
                } else {
                    None
                };
                if let Ok(mut g) = c.shared.recorder.lock() {
                    *g = Some(rec);
                }
                c.shared.listening.store(true, Ordering::Relaxed);
                c.shared.live_active.store(true, Ordering::Relaxed);
                c.shared.running.store(true, Ordering::Relaxed);
                c.shared.cancel.store(false, Ordering::Relaxed);
                if let Ok(mut ts) = c.shared.task_started.lock() {
                    *ts = Some(Instant::now());
                }
                if let Ok(mut ct) = c.shared.current_task.lock() {
                    *ct = "Live voice session".into();
                }
                if let Ok(mut st) = c.shared.status.lock() {
                    *st = (StatusTone::Busy, "Live".into());
                }
                let req = RunRequest {
                    task: "Live voice session".into(),
                    mode,
                    app,
                    provider_idx: prov_idx,
                    api_key,
                    live_audio_rx: Some(rx),
                    live_provider,
                };
                let hwnd_raw = c.hwnd.0 as isize;
                let shared = Arc::clone(&c.shared);
                unsafe {
                    let _ = SetTimer(Some(c.hwnd), TIMER_MIC, 60, None);
                    let _ = InvalidateRect(Some(c.mic_btn), None, false);
                    let _ = InvalidateRect(Some(c.hwnd), None, false);
                }
                std::thread::spawn(move || run_task_worker(hwnd_raw, shared, req));
                return;
            }
            Err(e) => {
                win::settings::zeroize_string(&mut api_key);
                msg_box_info(c.hwnd, "Microphone Error", &e, true);
                return;
            }
        }
    }

    if c.shared.running.load(Ordering::Relaxed) {
        // Skydive-style barge-in: immediately silence TTS, clear stale overlays,
        // cancel queued actions, and open the mic for the user's new instruction.
        c.shared.cancel.store(true, Ordering::Relaxed);
        win::overlay::clear();
        if let Ok(pg) = c.shared.player.lock()
            && let Some(p) = pg.as_ref()
        {
            p.flush();
        }
        if let Ok(mut st) = c.shared.status.lock() {
            *st = (StatusTone::Busy, "Interrupted".into());
        }
    }
    let has_stt = win::voice::pick_stt_spec_with_pref(stt_pref, provider_spec, &api_key, &saved_lookup).is_some();
    win::settings::zeroize_string(&mut api_key);
    if !has_stt {
        if !c.shared.settings_open.swap(true, Ordering::Relaxed) {
            toggle_settings_controls(c, true);
        }
        msg_box_info(
            c.hwnd,
            "Voice Input",
            "Pick a local voice engine (Windows Offline, Whisper Local, or Parakeet v3) in Settings → Voice, or add an API key.",
            false,
        );
        return;
    }
    let agent_speaking = c
        .shared
        .player
        .lock()
        .ok()
        .and_then(|pg| pg.as_ref().map(|p| p.playing_flag()));
    let barge_shared = Arc::clone(&c.shared);
    let on_barge_in: win::voice::BargeInFn = Box::new(move || {
        barge_shared.cancel.store(true, Ordering::Relaxed);
        win::overlay::clear();
        if let Ok(pg) = barge_shared.player.lock()
            && let Some(p) = pg.as_ref()
        {
            p.flush();
        }
    });
    match win::voice::Recorder::start_with_barge_in(
        c.shared.auto_stop_mic.load(Ordering::Relaxed),
        agent_speaking,
        Some(on_barge_in),
    ) {
        Ok(rec) => {
            if let Ok(mut g) = c.shared.recorder.lock() {
                *g = Some(rec);
            }
            c.shared.listening.store(true, Ordering::Relaxed);
            if let Ok(mut st) = c.shared.status.lock() {
                *st = (StatusTone::Busy, "Listening".into());
            }
            unsafe {
                let _ = SetTimer(Some(c.hwnd), TIMER_MIC, 60, None);
                let _ = InvalidateRect(Some(c.mic_btn), None, false);
                let _ = InvalidateRect(Some(c.hwnd), None, false);
            }
        }
        Err(e) => {
            msg_box_info(c.hwnd, "Microphone Error", &e, true);
        }
    }
}

fn on_open_vocab(c: &Controls) {
    win::vocab::ensure_replacements_file();
    let Some(path) = win::vocab::replacements_path() else {
        append_log(c.log_edit, "vocab: LOCALAPPDATA is not set.");
        return;
    };
    let op = wide("open");
    let target = wide(&path.to_string_lossy());
    unsafe {
        let _ = ShellExecuteW(
            c.hwnd,
            op.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1, // SW_SHOWNORMAL
        );
    }
    append_log(
        c.log_edit,
        &format!("vocab: opened {} (add wrong => right rules)", path.display()),
    );
}

fn selected_stt_spec(c: &Controls) -> &'static str {
    let idx = (unsafe { SendMessageW(c.stt_cb, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize })
        .min(STT_PRESETS.len() - 1);
    STT_PRESETS[idx].spec
}

fn refresh_stt_download_btn(c: &Controls) {
    let spec = selected_stt_spec(c);
    let busy = c.shared.stt_downloading.load(Ordering::Relaxed);
    let enable = !busy && win::setup::is_onnx_model_spec(spec);
    unsafe {
        let _ = EnableWindow(c.stt_dl_btn, enable);
        let _ = InvalidateRect(Some(c.stt_dl_btn), None, false);
    }
}

fn on_download_stt(c: &Controls) {
    let spec = selected_stt_spec(c);
    if !win::setup::is_onnx_model_spec(spec) {
        return;
    }
    if win::setup::is_onnx_model_installed(spec) {
        let prompt = format!("Remove downloaded speech model {spec} to free disk space?");
        if !msg_box_yes_no(c.hwnd, "Remove Voice Model", &prompt) {
            return;
        }
        if c.shared.stt_downloading.swap(true, Ordering::Relaxed) {
            return;
        }
        refresh_stt_download_btn(c);
        let hwnd_raw = c.hwnd.0 as isize;
        let shared = Arc::clone(&c.shared);
        let spec_owned = spec.to_string();
        std::thread::spawn(move || {
            let exe = std::env::current_exe().unwrap_or_default();
            let res = win::setup::remove_speech_model(&exe, &spec_owned);
            post(hwnd_raw, &shared, UiUpdate::SttDownloadDone(spec_owned, res));
        });
        return;
    }
    if c.shared.stt_downloading.swap(true, Ordering::Relaxed) {
        return;
    }
    refresh_stt_download_btn(c);
    let hwnd_raw = c.hwnd.0 as isize;
    let shared = Arc::clone(&c.shared);
    let spec_owned = spec.to_string();
    post(
        hwnd_raw,
        &shared,
        UiUpdate::Log(format!("voice: downloading {spec_owned} (SHA-256 verified)...")),
    );
    std::thread::spawn(move || {
        let exe = std::env::current_exe().unwrap_or_default();
        let res = win::setup::install_speech_model(&exe, &spec_owned, |line| {
            post(hwnd_raw, &shared, UiUpdate::Log(line));
        });
        post(hwnd_raw, &shared, UiUpdate::SttDownloadDone(spec_owned, res));
    });
}

fn toggle_settings_controls(c: &Controls, open: bool) {
    let show = if open { SW_SHOW } else { SW_HIDE };
    unsafe {
        for h in [
            c.prov_lbl,
            c.prov_cb,
            c.key_lbl,
            c.key_edit,
            c.apply_btn,
            c.app_lbl,
            c.app_edit,
            c.topmost_chk,
            c.mute_chk,
            c.autostop_chk,
            c.confirm_chk,
            c.captions_chk,
            c.stt_lbl,
            c.stt_cb,
            c.stt_dl_btn,
            c.vocab_btn,
            c.login_chk,
            c.hotkey_cb,
        ] {
            let _ = ShowWindow(h, show);
        }
        let mut rc = RECT::default();
        if GetClientRect(c.hwnd, &mut rc).is_ok() {
            layout(c, rc.right - rc.left, rc.bottom - rc.top);
        }
        let _ = InvalidateRect(Some(c.hwnd), None, true);
    }
}

fn settings_open_height(open: bool) -> i32 {
    if open { 192 } else { 0 }
}

fn layout(c: &Controls, w: i32, h: i32) {
    let dpi = c.shared.dpi.load(Ordering::Relaxed) as u32;
    let s = |v: i32| sc(v, dpi);
    let pad = s(16);
    let inner_w = (w - pad * 2).max(s(260));
    let settings_open = c.shared.settings_open.load(Ordering::Relaxed);
    let settings_h = s(settings_open_height(settings_open));

    // SAFETY: MoveWindow on valid DPI-scaled child HWNDs.
    unsafe {
        let _ = MoveWindow(c.settings_btn, w - pad - s(68), s(12), s(68), s(26), true);

        let ask_y = s(48);
        let _ = MoveWindow(c.mic_btn, pad + s(7), ask_y + s(7), s(28), s(28), true);
        let send_w = s(56);
        let task_w = (inner_w - s(7) - s(28) - s(8) - send_w - s(14)).max(s(100));
        let _ = MoveWindow(c.task, pad + s(43), ask_y + s(10), task_w, s(22), true);
        let _ = MoveWindow(
            c.run_btn,
            pad + inner_w - send_w - s(6),
            ask_y + s(6),
            send_w,
            s(30),
            true,
        );

        let seg_y = s(128);
        let track_inner = inner_w - s(6);
        let seg_w = track_inner / 4;
        for (i, &btn) in c.mode_btns.iter().enumerate() {
            let sx = pad + s(3) + (i as i32) * seg_w;
            let sw = if i == 3 { pad + inner_w - s(3) - sx } else { seg_w };
            let _ = MoveWindow(btn, sx, seg_y + s(3), sw, s(26), true);
        }

        if settings_open {
            let sy = s(200);
            let _ = MoveWindow(c.prov_lbl, pad + s(10), sy + s(9), s(44), s(18), true);
            let apply_w = s(60);
            let combo_w = ((inner_w - s(20) - s(46) - s(30) - apply_w - s(16)) / 2).max(s(90));
            let key_w = (inner_w - s(20) - s(46) - combo_w - s(32) - apply_w - s(14)).max(s(70));
            let _ = MoveWindow(c.prov_cb, pad + s(56), sy + s(5), combo_w, s(200), true);
            let _ = MoveWindow(c.key_lbl, pad + s(62) + combo_w, sy + s(9), s(28), s(18), true);
            let _ = MoveWindow(c.key_edit, pad + s(92) + combo_w, sy + s(7), key_w, s(22), true);
            let _ = MoveWindow(
                c.apply_btn,
                pad + inner_w - apply_w - s(10),
                sy + s(5),
                apply_w,
                s(26),
                true,
            );

            let row2 = sy + s(40);
            let _ = MoveWindow(c.app_lbl, pad + s(10), row2 + s(5), s(32), s(18), true);
            let app_w = (inner_w - s(20) - s(36) - s(116)).max(s(80));
            let _ = MoveWindow(c.app_edit, pad + s(46), row2 + s(2), app_w, s(200), true);
            let _ = MoveWindow(c.topmost_chk, pad + inner_w - s(110), row2 + s(3), s(102), s(22), true);

            let row3 = sy + s(78);
            let _ = MoveWindow(c.mute_chk, pad + s(10), row3 + s(2), s(86), s(22), true);
            let _ = MoveWindow(c.autostop_chk, pad + s(98), row3 + s(2), s(98), s(22), true);
            let _ = MoveWindow(c.login_chk, pad + s(198), row3 + s(2), s(92), s(22), true);
            let hk_w = (inner_w - s(294) - s(10)).max(s(96));
            let _ = MoveWindow(c.hotkey_cb, pad + inner_w - hk_w - s(10), row3, hk_w, s(160), true);

            let row4 = sy + s(112);
            let _ = MoveWindow(c.confirm_chk, pad + s(10), row4 + s(2), s(185), s(22), true);
            let _ = MoveWindow(c.captions_chk, pad + s(202), row4 + s(2), s(130), s(22), true);

            let row5 = sy + s(150);
            let _ = MoveWindow(c.stt_lbl, pad + s(10), row5 + s(5), s(44), s(18), true);
            let vocab_w = s(52);
            let dl_w = s(78);
            let stt_w = (inner_w - s(66) - dl_w - vocab_w - s(16)).max(s(120));
            let _ = MoveWindow(c.stt_cb, pad + s(56), row5 + s(1), stt_w, s(220), true);
            let _ = MoveWindow(
                c.stt_dl_btn,
                pad + inner_w - vocab_w - dl_w - s(16),
                row5,
                dl_w,
                s(26),
                true,
            );
            let _ = MoveWindow(c.vocab_btn, pad + inner_w - vocab_w - s(10), row5, vocab_w, s(26), true);
        }

        let act_top = s(198) + if settings_open { settings_h + s(10) } else { 0 };
        let _ = MoveWindow(c.stop_btn, w - pad - s(120), act_top + s(8), s(60), s(24), true);
        let _ = MoveWindow(c.clear_btn, w - pad - s(54), act_top + s(8), s(54), s(24), true);

        let ans_h = s(answer_banner_height(c));
        if ans_h > 0 {
            let ans_top = act_top + s(38);
            let _ = MoveWindow(c.copy_ans_btn, w - pad - s(96), ans_top + s(8), s(44), s(22), true);
            let _ = MoveWindow(c.dismiss_ans_btn, w - pad - s(48), ans_top + s(8), s(42), s(22), true);
        }

        let card_top = act_top + s(38) + if ans_h > 0 { ans_h + s(8) } else { 0 };
        let footer_h = s(40);
        let card_h = (h - card_top - footer_h - s(10)).max(s(80));
        let _ = MoveWindow(
            c.log_edit,
            pad + s(10),
            card_top + s(10),
            inner_w - s(20),
            card_h - s(20),
            true,
        );

        // 7. Footer quick actions (`History`, `Notes`, `Doctor`, `Update`, `Quit`)
        let foot_y = h - footer_h + s(8);
        let mut rx = w - pad;
        for (btn, bw) in [
            (c.quit_btn, s(38)),
            (c.update_btn, s(48)),
            (c.doctor_btn, s(46)),
            (c.notes_btn, s(42)),
            (c.history_btn, s(48)),
        ] {
            rx -= bw;
            let _ = MoveWindow(btn, rx, foot_y, bw, s(24), true);
            rx -= s(6);
        }
    }
}

fn fill_round_rect(hdc: HDC, r: RECT, radius: i32, fill: COLORREF, stroke: Option<COLORREF>) {
    unsafe {
        let pen = CreatePen(PS_SOLID, 1, stroke.unwrap_or(fill));
        let brush = CreateSolidBrush(fill);
        let op = SelectObject(hdc, pen.into());
        let ob = SelectObject(hdc, brush.into());
        let _ = RoundRect(hdc, r.left, r.top, r.right, r.bottom, radius, radius);
        SelectObject(hdc, op);
        SelectObject(hdc, ob);
        let _ = DeleteObject(pen.into());
        let _ = DeleteObject(brush.into());
    }
}

fn draw_drop_mark(hdc: HDC, x: i32, y: i32, size: i32) {
    // Mirrors SwiftUI `DropShape`: circle at center (16, 16), r=9 + tangent tip at (3, 3) on 28pt box.
    let s = size as f64 / 28.0;
    let pt = |px: f64, py: f64| POINT {
        x: x + (px * s).round() as i32,
        y: y + (py * s).round() as i32,
    };
    unsafe {
        let pen = CreatePen(PS_SOLID, 1, COL_CANOPY_DEEP);
        let brush = CreateSolidBrush(COL_CANOPY);
        let op = SelectObject(hdc, pen.into());
        let ob = SelectObject(hdc, brush.into());
        let cx = x + (16.0 * s).round() as i32;
        let cy = y + (16.0 * s).round() as i32;
        let r = (9.0 * s).round() as i32;
        let _ = Ellipse(hdc, cx - r, cy - r, cx + r, cy + r);
        let tri = [pt(3.0, 3.0), pt(18.5, 7.5), pt(7.5, 18.5)];
        let _ = Polygon(hdc, &tri);
        let inner_pen = CreatePen(PS_SOLID, 1, COL_CANOPY);
        SelectObject(hdc, inner_pen.into());
        let _ = Ellipse(hdc, cx - r + 1, cy - r + 1, cx + r - 1, cy + r - 1);
        SelectObject(hdc, op);
        SelectObject(hdc, ob);
        let _ = DeleteObject(pen.into());
        let _ = DeleteObject(inner_pen.into());
        let _ = DeleteObject(brush.into());
    }
}

fn draw_text_line(hdc: HDC, text: &str, r: RECT, font: HFONT, col: COLORREF, fmt: u32) {
    unsafe {
        let of = SelectObject(hdc, font.into());
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, col);
        let mut rect = r;
        let mut wtxt = wide(text);
        let _ = DrawTextW(
            hdc,
            &mut wtxt[..text.encode_utf16().count()],
            &mut rect,
            windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(fmt),
        );
        SelectObject(hdc, of);
    }
}

fn draw_owner_button(dis: &DrawItemStruct, c: &Controls) {
    let id = dis.ctl_id as i32;
    let disabled = (dis.item_state & ODS_DISABLED_FLAG) != 0;
    let pressed = (dis.item_state & ODS_SELECTED_FLAG) != 0;
    let r = dis.rc_item;
    let dpi = c.shared.dpi.load(Ordering::Relaxed) as u32;
    let s = |v: i32| sc(v, dpi);

    unsafe {
        // Circular Canopy Mic button inside Ask field.
        if id == ID_MIC {
            let outer = CreateSolidBrush(COL_SUNKEN);
            FillRect(dis.hdc, &r, outer);
            let _ = DeleteObject(outer.into());
            let listening = c.shared.listening.load(Ordering::Relaxed);
            let level = if listening {
                c.shared
                    .recorder
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().map(|r| r.level()))
                    .unwrap_or(0.0)
            } else {
                0.0
            };
            let cx = (r.left + r.right) / 2;
            let cy = (r.top + r.bottom) / 2;
            if listening && level > 0.05 {
                let max_rad = ((r.right - r.left) / 2).max(1);
                let pulse = (max_rad as f32 * (0.72 + level * 0.28)).round() as i32;
                let ppen = CreatePen(PS_SOLID, s(2).max(1), COL_CANOPY);
                let pbr = CreateSolidBrush(COL_CANOPY_SOFT);
                let pop = SelectObject(dis.hdc, ppen.into());
                let pob = SelectObject(dis.hdc, pbr.into());
                let _ = Ellipse(dis.hdc, cx - pulse, cy - pulse, cx + pulse, cy + pulse);
                SelectObject(dis.hdc, pop);
                SelectObject(dis.hdc, pob);
                let _ = DeleteObject(ppen.into());
                let _ = DeleteObject(pbr.into());
            }
            let (bg, border, fg) = if listening {
                (COL_CANOPY, COL_CANOPY_DEEP, COL_SURFACE)
            } else if pressed {
                (COL_CANOPY_SOFT, COL_CANOPY, COL_CANOPY_DEEP)
            } else {
                (COL_SURFACE, COL_CANOPY, COL_CANOPY)
            };
            let pen = CreatePen(PS_SOLID, 1, border);
            let brush = CreateSolidBrush(bg);
            let op = SelectObject(dis.hdc, pen.into());
            let ob = SelectObject(dis.hdc, brush.into());
            let pad_i = if listening { s(3) } else { s(1) };
            let _ = Ellipse(
                dis.hdc,
                r.left + pad_i,
                r.top + pad_i,
                r.right - pad_i,
                r.bottom - pad_i,
            );
            SelectObject(dis.hdc, op);
            SelectObject(dis.hdc, ob);
            let _ = DeleteObject(pen.into());
            let _ = DeleteObject(brush.into());

            // Draw mic capsule or stop square cleanly in DPI-scaled vector GDI.
            let g_pen = CreatePen(PS_SOLID, 1, fg);
            let g_brush = CreateSolidBrush(fg);
            let op2 = SelectObject(dis.hdc, g_pen.into());
            let ob2 = SelectObject(dis.hdc, g_brush.into());
            if listening {
                let hs = s(4).max(3);
                let _ = RoundRect(dis.hdc, cx - hs, cy - hs, cx + hs, cy + hs, s(2), s(2));
            } else {
                let _ = RoundRect(dis.hdc, cx - s(3), cy - s(6), cx + s(3), cy + s(2), s(4), s(4));
                let _ = RoundRect(dis.hdc, cx - s(1), cy + s(2), cx + s(1), cy + s(6), s(1), s(1));
            }
            SelectObject(dis.hdc, op2);
            SelectObject(dis.hdc, ob2);
            let _ = DeleteObject(g_pen.into());
            let _ = DeleteObject(g_brush.into());
            return;
        }

        // ModeSegments pill switcher (4 buttons inside sunken track).
        if (ID_MODE_DRY..=ID_MODE_GUIDE).contains(&id) {
            let idx = (id - ID_MODE_DRY) as usize;
            let selected = c.shared.mode_idx.load(Ordering::Relaxed) == idx;
            let outer = CreateSolidBrush(COL_SUNKEN);
            FillRect(dis.hdc, &r, outer);
            let _ = DeleteObject(outer.into());
            if selected {
                let border = if idx == 2 { COL_CANOPY } else { COL_HAIRLINE_STRONG };
                fill_round_rect(dis.hdc, r, s(10), COL_SURFACE, Some(border));
            } else if pressed {
                fill_round_rect(dis.hdc, r, s(10), COL_HAIRLINE, None);
            }
            let title = MODES.get(idx).map(|m| m.title).unwrap_or("");
            let font = if selected { c.font_label } else { c.font_body };
            let col = if selected {
                if idx == 2 { COL_CANOPY_DEEP } else { COL_INK }
            } else {
                COL_INK2
            };
            draw_text_line(
                dis.hdc,
                title,
                r,
                font,
                col,
                DT_CENTER_VAL | DT_VCENTER_VAL | DT_SINGLELINE_VAL,
            );
            return;
        }

        // Primary Ask button inside Ask field.
        if id == ID_RUN {
            let outer = CreateSolidBrush(COL_SUNKEN);
            FillRect(dis.hdc, &r, outer);
            let _ = DeleteObject(outer.into());
            let bg = if disabled {
                COL_DISABLED
            } else if pressed {
                COL_CANOPY_DEEP
            } else {
                COL_CANOPY
            };
            fill_round_rect(dis.hdc, r, s(12), bg, None);
            draw_text_line(
                dis.hdc,
                "Ask",
                r,
                c.font_label,
                COL_SURFACE,
                DT_CENTER_VAL | DT_VCENTER_VAL | DT_SINGLELINE_VAL,
            );
            return;
        }

        // Stop capsule pill in Activity header (SwiftUI `PopoverView.now` style).
        if id == ID_STOP {
            let outer = CreateSolidBrush(COL_SURFACE);
            FillRect(dis.hdc, &r, outer);
            let _ = DeleteObject(outer.into());
            let (bg, border, fg, sq_col) = if disabled {
                (COL_SURFACE, COL_HAIRLINE, COL_INK3, COL_INK3)
            } else if pressed {
                (COL_CUTAWAY_SOFT, COL_CUTAWAY, COL_INK, COL_CUTAWAY)
            } else {
                (COL_SURFACE, COL_HAIRLINE_STRONG, COL_INK, COL_CUTAWAY)
            };
            fill_round_rect(dis.hdc, r, s(16), bg, Some(border));
            // DPI-scaled red square glyph on left of "Stop"
            let sq_pen = CreatePen(PS_SOLID, 1, sq_col);
            let sq_brush = CreateSolidBrush(sq_col);
            let op = SelectObject(dis.hdc, sq_pen.into());
            let ob = SelectObject(dis.hdc, sq_brush.into());
            let cy = (r.top + r.bottom) / 2;
            let sq_s = s(3).max(2);
            let sq_x = r.left + s(13);
            let _ = RoundRect(dis.hdc, sq_x - sq_s, cy - sq_s, sq_x + sq_s, cy + sq_s, s(2), s(2));
            SelectObject(dis.hdc, op);
            SelectObject(dis.hdc, ob);
            let _ = DeleteObject(sq_pen.into());
            let _ = DeleteObject(sq_brush.into());

            let tr = RECT {
                left: r.left + s(18),
                top: r.top,
                right: r.right - s(4),
                bottom: r.bottom,
            };
            draw_text_line(
                dis.hdc,
                "Stop",
                tr,
                c.font_label,
                fg,
                DT_CENTER_VAL | DT_VCENTER_VAL | DT_SINGLELINE_VAL,
            );
            return;
        }

        // Header Settings button, Apply button inside Settings card, Clear / Quit link buttons.
        match id {
            ID_SETTINGS => {
                let outer = CreateSolidBrush(COL_SURFACE);
                FillRect(dis.hdc, &r, outer);
                let _ = DeleteObject(outer.into());
                let open = c.shared.settings_open.load(Ordering::Relaxed);
                let bg = if open {
                    COL_CANOPY_SOFT
                } else if pressed {
                    COL_SUNKEN
                } else {
                    COL_SURFACE
                };
                let border = if open { COL_CANOPY } else { COL_HAIRLINE_STRONG };
                let fg = if open { COL_CANOPY_DEEP } else { COL_INK2 };
                fill_round_rect(dis.hdc, r, s(12), bg, Some(border));
                draw_text_line(
                    dis.hdc,
                    if open { "Done" } else { "Settings" },
                    r,
                    c.font_caption,
                    fg,
                    DT_CENTER_VAL | DT_VCENTER_VAL | DT_SINGLELINE_VAL,
                );
            }
            ID_APPLY | ID_VOCAB => {
                let outer = CreateSolidBrush(COL_SUNKEN);
                FillRect(dis.hdc, &r, outer);
                let _ = DeleteObject(outer.into());
                fill_round_rect(
                    dis.hdc,
                    r,
                    s(10),
                    if pressed { COL_HAIRLINE } else { COL_SURFACE },
                    Some(COL_HAIRLINE_STRONG),
                );
                let lbl = if id == ID_VOCAB { "Vocab" } else { "Apply" };
                draw_text_line(
                    dis.hdc,
                    lbl,
                    r,
                    c.font_label,
                    COL_INK,
                    DT_CENTER_VAL | DT_VCENTER_VAL | DT_SINGLELINE_VAL,
                );
            }
            ID_STT_DOWNLOAD => {
                let outer = CreateSolidBrush(COL_SUNKEN);
                FillRect(dis.hdc, &r, outer);
                let _ = DeleteObject(outer.into());
                let spec = selected_stt_spec(c);
                let is_onnx = win::setup::is_onnx_model_spec(spec);
                let ready = is_onnx && win::setup::is_onnx_model_installed(spec);
                let busy = c.shared.stt_downloading.load(Ordering::Relaxed);
                let (bg, border, fg, lbl) = if busy {
                    (COL_CANOPY_SOFT, Some(COL_CANOPY), COL_CANOPY_DEEP, "Saving...")
                } else if ready {
                    (rgb(232, 248, 241), Some(COL_LANDED), rgb(18, 114, 76), "Ready")
                } else if is_onnx {
                    (
                        if pressed { COL_CANOPY_DEEP } else { COL_CANOPY },
                        None,
                        COL_SURFACE,
                        "Download",
                    )
                } else if spec.is_empty() || spec == win::voice::WINDOWS_SPEECH_SPEC || spec == "whisper-local" {
                    (COL_SURFACE, Some(COL_HAIRLINE_STRONG), COL_INK3, "Local")
                } else {
                    (COL_SURFACE, Some(COL_HAIRLINE_STRONG), COL_INK3, "Cloud")
                };
                fill_round_rect(dis.hdc, r, s(10), bg, border);
                draw_text_line(
                    dis.hdc,
                    lbl,
                    r,
                    c.font_caption,
                    fg,
                    DT_CENTER_VAL | DT_VCENTER_VAL | DT_SINGLELINE_VAL,
                );
            }
            ID_COPY_ANS | ID_DISMISS_ANS => {
                let outer = CreateSolidBrush(COL_CANOPY_SOFT);
                FillRect(dis.hdc, &r, outer);
                let _ = DeleteObject(outer.into());
                let label = if id == ID_COPY_ANS { "Copy" } else { "Hide" };
                fill_round_rect(
                    dis.hdc,
                    r,
                    s(10),
                    if pressed { COL_HAIRLINE } else { COL_SURFACE },
                    Some(COL_CANOPY),
                );
                draw_text_line(
                    dis.hdc,
                    label,
                    r,
                    c.font_caption,
                    COL_CANOPY_DEEP,
                    DT_CENTER_VAL | DT_VCENTER_VAL | DT_SINGLELINE_VAL,
                );
            }
            ID_CLEAR | ID_QUIT | ID_HISTORY | ID_NOTES | ID_DOCTOR | ID_UPDATE => {
                let outer = CreateSolidBrush(COL_SURFACE);
                FillRect(dis.hdc, &r, outer);
                let _ = DeleteObject(outer.into());
                let label = match id {
                    ID_QUIT => "Quit",
                    ID_HISTORY => "History",
                    ID_NOTES => "Notes",
                    ID_DOCTOR => "Doctor",
                    ID_UPDATE => "Update",
                    _ => "Clear",
                };
                let fg = if id == ID_QUIT && pressed {
                    COL_CUTAWAY
                } else if pressed {
                    COL_INK
                } else if id == ID_QUIT || id == ID_CLEAR {
                    COL_CANOPY_DEEP
                } else {
                    COL_INK2
                };
                draw_text_line(
                    dis.hdc,
                    label,
                    r,
                    c.font_caption,
                    fg,
                    DT_CENTER_VAL | DT_VCENTER_VAL | DT_SINGLELINE_VAL,
                );
            }
            _ => {}
        }
    }
}

fn draw_hairline(hdc: HDC, left: i32, right: i32, y: i32) {
    unsafe {
        let pen = CreatePen(PS_SOLID, 1, COL_HAIRLINE);
        let op = SelectObject(hdc, pen.into());
        let _ = windows::Win32::Graphics::Gdi::MoveToEx(hdc, left, y, None);
        let _ = windows::Win32::Graphics::Gdi::LineTo(hdc, right, y);
        SelectObject(hdc, op);
        let _ = DeleteObject(pen.into());
    }
}

fn draw_keycap(hdc: HDC, label: &str, r: RECT, radius: i32, font: HFONT) -> i32 {
    fill_round_rect(hdc, r, radius, COL_SURFACE, Some(COL_HAIRLINE_STRONG));
    draw_text_line(
        hdc,
        label,
        r,
        font,
        COL_INK2,
        DT_CENTER_VAL | DT_VCENTER_VAL | DT_SINGLELINE_VAL,
    );
    r.right
}

fn paint_window(hwnd: HWND, c: &Controls) {
    let mut ps = PAINTSTRUCT::default();
    let hdc_win = unsafe { BeginPaint(hwnd, &mut ps) };
    let mut rc = RECT::default();
    if unsafe { GetClientRect(hwnd, &mut rc) }.is_ok() {
        let w = (rc.right - rc.left).max(1);
        let h = (rc.bottom - rc.top).max(1);
        let dpi = c.shared.dpi.load(Ordering::Relaxed) as u32;
        let s = |v: i32| sc(v, dpi);
        let pad = s(16);
        let settings_open = c.shared.settings_open.load(Ordering::Relaxed);
        let settings_h = s(settings_open_height(settings_open));

        // Double-buffered off-screen GDI surface eliminates resize/timer flicker.
        let mem_dc = unsafe { CreateCompatibleDC(Some(hdc_win)) };
        let mem_bmp = if !mem_dc.is_invalid() {
            unsafe { CreateCompatibleBitmap(hdc_win, w, h) }
        } else {
            windows::Win32::Graphics::Gdi::HBITMAP::default()
        };
        let use_buf = !mem_dc.is_invalid() && !mem_bmp.0.is_null();
        let old_bmp = if use_buf {
            Some(unsafe { SelectObject(mem_dc, mem_bmp.into()) })
        } else {
            None
        };
        let hdc = if use_buf { mem_dc } else { hdc_win };

        unsafe {
            FillRect(hdc, &rc, c.brush_surface);
        }

        // 1. Header: DropMark + "Ashborn" + subtle version tag + status pill
        draw_drop_mark(hdc, pad, s(15), s(18));
        draw_text_line(
            hdc,
            "Ashborn",
            RECT {
                left: pad + s(24),
                top: s(13),
                right: pad + s(96),
                bottom: s(37),
            },
            c.font_headline,
            COL_INK,
            DT_LEFT_VAL | DT_VCENTER_VAL | DT_SINGLELINE_VAL,
        );
        draw_text_line(
            hdc,
            concat!("v", env!("CARGO_PKG_VERSION")),
            RECT {
                left: pad + s(96),
                top: s(15),
                right: s(170),
                bottom: s(36),
            },
            c.font_mono,
            COL_INK3,
            DT_LEFT_VAL | DT_VCENTER_VAL | DT_SINGLELINE_VAL,
        );

        let (tone, status_word) = c
            .shared
            .status
            .lock()
            .map(|g| g.clone())
            .unwrap_or((StatusTone::Connecting, "Connecting".into()));
        let (dot_col, pill_bg, pill_fg) = match tone {
            StatusTone::Ready => (COL_LANDED, rgb(232, 248, 241), rgb(18, 114, 76)),
            StatusTone::Busy => (COL_CANOPY, COL_CANOPY_SOFT, COL_CANOPY_DEEP),
            StatusTone::Connecting => (COL_HOLD, rgb(254, 246, 224), rgb(153, 102, 0)),
            StatusTone::Error => (COL_CUTAWAY, COL_CUTAWAY_SOFT, COL_CUTAWAY),
        };
        let status_right = w - pad - s(76);
        let status_left = (status_right - s(106)).max(s(146));
        let pill_r = RECT {
            left: status_left,
            top: s(14),
            right: status_right,
            bottom: s(36),
        };
        fill_round_rect(hdc, pill_r, s(18), pill_bg, None);
        unsafe {
            let dot_pen = CreatePen(PS_SOLID, 1, dot_col);
            let dot_brush = CreateSolidBrush(dot_col);
            let op = SelectObject(hdc, dot_pen.into());
            let ob = SelectObject(hdc, dot_brush.into());
            let ds = s(7).max(5);
            let dy = (pill_r.top + pill_r.bottom - ds) / 2;
            let dx = pill_r.left + s(9);
            let _ = Ellipse(hdc, dx, dy, dx + ds, dy + ds);
            SelectObject(hdc, op);
            SelectObject(hdc, ob);
            let _ = DeleteObject(dot_pen.into());
            let _ = DeleteObject(dot_brush.into());
        }
        draw_text_line(
            hdc,
            &status_word,
            RECT {
                left: pill_r.left + s(20),
                top: pill_r.top,
                right: pill_r.right - s(8),
                bottom: pill_r.bottom,
            },
            c.font_caption,
            pill_fg,
            DT_LEFT_VAL | DT_VCENTER_VAL | DT_SINGLELINE_VAL | DT_END_ELLIPSIS_VAL,
        );

        // 2. Ask field sunken box (`#F2F3F5`, coral outline when listening/Live)
        let ask_border = if c.shared.listening.load(Ordering::Relaxed) {
            COL_CANOPY
        } else {
            COL_HAIRLINE_STRONG
        };
        fill_round_rect(
            hdc,
            RECT {
                left: pad,
                top: s(48),
                right: w - pad,
                bottom: s(90),
            },
            s(16),
            COL_SUNKEN,
            Some(ask_border),
        );

        // 3. Talk hint + Keycaps (`Components.Keycap`)
        let hint_y = s(98);
        let hint_h = s(19);
        draw_text_line(
            hdc,
            "Click mic to speak · Press",
            RECT {
                left: pad,
                top: hint_y,
                right: pad + s(154),
                bottom: hint_y + hint_h,
            },
            c.font_caption,
            COL_INK2,
            DT_LEFT_VAL | DT_VCENTER_VAL | DT_SINGLELINE_VAL,
        );
        let kx = draw_keycap(
            hdc,
            "Esc",
            RECT {
                left: pad + s(154),
                top: hint_y,
                right: pad + s(186),
                bottom: hint_y + hint_h,
            },
            s(6),
            c.font_mono,
        );
        let kx2 = draw_keycap(
            hdc,
            "Esc",
            RECT {
                left: kx + s(4),
                top: hint_y,
                right: kx + s(36),
                bottom: hint_y + hint_h,
            },
            s(6),
            c.font_mono,
        );
        draw_text_line(
            hdc,
            "to stop · Ctrl+Shift+D dictate · Ctrl+Alt+V last",
            RECT {
                left: kx2 + s(6),
                top: hint_y,
                right: w - pad,
                bottom: hint_y + hint_h,
            },
            c.font_caption,
            COL_INK2,
            DT_LEFT_VAL | DT_VCENTER_VAL | DT_SINGLELINE_VAL,
        );

        // 4. ModeSegments sunken track + current mode description
        fill_round_rect(
            hdc,
            RECT {
                left: pad,
                top: s(128),
                right: w - pad,
                bottom: s(160),
            },
            s(12),
            COL_SUNKEN,
            Some(COL_HAIRLINE),
        );
        let mode_idx = c.shared.mode_idx.load(Ordering::Relaxed);
        let note = MODES.get(mode_idx).map(|m| m.note).unwrap_or("");
        draw_text_line(
            hdc,
            note,
            RECT {
                left: pad,
                top: s(166),
                right: w - pad,
                bottom: s(188),
            },
            c.font_caption,
            if mode_idx == 2 { COL_INK } else { COL_INK2 },
            DT_LEFT_VAL | DT_VCENTER_VAL | DT_SINGLELINE_VAL | DT_END_ELLIPSIS_VAL,
        );

        // 5. Optional Settings sunken card with crisp internal section dividers
        if settings_open {
            fill_round_rect(
                hdc,
                RECT {
                    left: pad,
                    top: s(200),
                    right: w - pad,
                    bottom: s(200) + settings_h,
                },
                s(14),
                COL_SUNKEN,
                Some(COL_HAIRLINE),
            );
            draw_hairline(hdc, pad + s(10), w - pad - s(10), s(200) + s(71));
            draw_hairline(hdc, pad + s(10), w - pad - s(10), s(200) + s(142));
        }

        // 6. Divider + Activity / Now section
        let act_top = s(198) + if settings_open { settings_h + s(10) } else { 0 };
        draw_hairline(hdc, 0, w, act_top);

        let running = c.shared.running.load(Ordering::Relaxed);
        let elapsed_str = c
            .shared
            .task_started
            .lock()
            .ok()
            .and_then(|g| *g)
            .map(|t| {
                let sec = t.elapsed().as_secs();
                format!("{}:{:02}", sec / 60, sec % 60)
            })
            .unwrap_or_default();
        let cur_title = c.shared.current_task.lock().map(|g| g.clone()).unwrap_or_default();
        let sec_label = if running && !cur_title.is_empty() {
            format!("NOW · {cur_title}")
        } else if !cur_title.is_empty() {
            format!("RECENT · {cur_title}")
        } else {
            "ACTIVITY".into()
        };
        draw_text_line(
            hdc,
            &sec_label,
            RECT {
                left: pad,
                top: act_top + s(10),
                right: w - pad - s(170),
                bottom: act_top + s(30),
            },
            c.font_caption,
            if running { COL_INK } else { COL_INK3 },
            DT_LEFT_VAL | DT_VCENTER_VAL | DT_SINGLELINE_VAL | DT_END_ELLIPSIS_VAL,
        );
        if !elapsed_str.is_empty() {
            draw_text_line(
                hdc,
                &elapsed_str,
                RECT {
                    left: w - pad - s(168),
                    top: act_top + s(10),
                    right: w - pad - s(126),
                    bottom: act_top + s(30),
                },
                c.font_mono,
                COL_INK2,
                DT_RIGHT_VAL | DT_VCENTER_VAL | DT_SINGLELINE_VAL,
            );
        }

        let ans_text = c.shared.answer.lock().ok().and_then(|g| g.clone());
        let ans_h = if ans_text.is_some() { s(64) } else { 0 };
        if let Some(ans) = ans_text {
            let ans_top = act_top + s(38);
            fill_round_rect(
                hdc,
                RECT {
                    left: pad,
                    top: ans_top,
                    right: w - pad,
                    bottom: ans_top + ans_h,
                },
                s(14),
                COL_CANOPY_SOFT,
                Some(COL_CANOPY),
            );
            draw_text_line(
                hdc,
                "ANSWER",
                RECT {
                    left: pad + s(12),
                    top: ans_top + s(7),
                    right: w - pad - s(106),
                    bottom: ans_top + s(23),
                },
                c.font_caption,
                COL_CANOPY_DEEP,
                DT_LEFT_VAL | DT_VCENTER_VAL | DT_SINGLELINE_VAL,
            );
            draw_text_line(
                hdc,
                &ans,
                RECT {
                    left: pad + s(12),
                    top: ans_top + s(24),
                    right: w - pad - s(12),
                    bottom: ans_top + ans_h - s(6),
                },
                c.font_body,
                COL_INK,
                DT_LEFT_VAL | DT_WORDBREAK_VAL | DT_END_ELLIPSIS_VAL,
            );
        }

        let card_top = act_top + s(38) + if ans_h > 0 { ans_h + s(8) } else { 0 };
        let footer_h = s(40);
        let card_bottom = (h - footer_h - s(10)).max(card_top + s(80));
        fill_round_rect(
            hdc,
            RECT {
                left: pad,
                top: card_top,
                right: w - pad,
                bottom: card_bottom,
            },
            s(14),
            COL_SUNKEN,
            Some(COL_HAIRLINE),
        );

        // 7. Footer hairline + active model/scope summary (left of quick actions)
        let foot_top = h - footer_h;
        draw_hairline(hdc, 0, w, foot_top);
        let prov_idx = unsafe { SendMessageW(c.prov_cb, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
        let prov_name = PROVIDERS.get(prov_idx).map(|p| p.label).unwrap_or("");
        let app_txt = get_text(c.app_edit);
        let scope = if app_txt.trim().is_empty() {
            "Full screen".to_string()
        } else {
            format!("App: {}", app_txt.trim())
        };
        let foot_summary = format!("{prov_name} · {scope}");
        draw_text_line(
            hdc,
            &foot_summary,
            RECT {
                left: pad,
                top: foot_top + s(6),
                right: (w - pad - s(262)).max(pad + s(60)),
                bottom: h - s(6),
            },
            c.font_caption,
            COL_INK3,
            DT_LEFT_VAL | DT_VCENTER_VAL | DT_SINGLELINE_VAL | DT_END_ELLIPSIS_VAL,
        );
        if use_buf {
            unsafe {
                let _ = BitBlt(hdc_win, 0, 0, w, h, Some(mem_dc), 0, 0, SRCCOPY);
                if let Some(ob) = old_bmp {
                    SelectObject(mem_dc, ob);
                }
                let _ = DeleteObject(mem_bmp.into());
                let _ = DeleteDC(mem_dc);
            }
        }
    }
    unsafe {
        let _ = EndPaint(hwnd, &ps);
    }
}

extern "system" fn task_subclass_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_KEYDOWN && wparam.0 == 0x0D {
        unsafe {
            if let Ok(parent) = GetParent(hwnd) {
                let _ = PostMessageW(Some(parent), WM_COMMAND, WPARAM(ID_RUN as usize), LPARAM(0));
                return LRESULT(0);
            }
        }
    }
    let orig = ORIG_TASK_PROC.get().copied().unwrap_or(0);
    if orig != 0 {
        unsafe {
            let f: WNDPROC = std::mem::transmute(orig);
            return windows::Win32::UI::WindowsAndMessaging::CallWindowProcW(f, hwnd, msg, wparam, lparam);
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe fn controls(hwnd: HWND) -> Option<&'static Controls> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Controls;
    (!ptr.is_null()).then(|| unsafe { &*ptr })
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_GETMINMAXINFO => {
            let info = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
            info.ptMinTrackSize.x = 430;
            info.ptMinTrackSize.y = 520;
            LRESULT(0)
        }
        WM_SIZE => {
            if let Some(c) = unsafe { controls(hwnd) } {
                let mut rc = RECT::default();
                if unsafe { GetClientRect(hwnd, &mut rc) }.is_ok() {
                    layout(c, rc.right - rc.left, rc.bottom - rc.top);
                }
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, true);
                }
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if let Some(c) = unsafe { controls(hwnd) } {
                if wparam.0 == TIMER_ELAPSED {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                } else if wparam.0 == TIMER_MIC {
                    let ended = c
                        .shared
                        .recorder
                        .lock()
                        .ok()
                        .and_then(|g| g.as_ref().map(|r| r.auto_ended()))
                        .unwrap_or(false);
                    unsafe {
                        let _ = InvalidateRect(Some(c.mic_btn), None, false);
                    }
                    if ended {
                        unsafe {
                            let _ = KillTimer(Some(hwnd), TIMER_MIC);
                        }
                        if c.shared.listening.load(Ordering::Relaxed) {
                            on_mic(c);
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_DPICHANGED_MSG => {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            if let Some(c) = unsafe { controls(hwnd) }
                && new_dpi > 0
            {
                c.shared.dpi.store(new_dpi as usize, Ordering::Relaxed);
                let suggested = unsafe { &*(lparam.0 as *const RECT) };
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        suggested.left,
                        suggested.top,
                        suggested.right - suggested.left,
                        suggested.bottom - suggested.top,
                        windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER
                            | windows::Win32::UI::WindowsAndMessaging::SWP_NOACTIVATE,
                    );
                    let mut rc = RECT::default();
                    if GetClientRect(hwnd, &mut rc).is_ok() {
                        layout(c, rc.right - rc.left, rc.bottom - rc.top);
                    }
                    let _ = InvalidateRect(Some(hwnd), None, true);
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            if let Some(c) = unsafe { controls(hwnd) } {
                paint_window(hwnd, c);
                LRESULT(0)
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        WM_DRAWITEM => {
            if let Some(c) = unsafe { controls(hwnd) } {
                let dis = unsafe { &*(lparam.0 as *const DrawItemStruct) };
                draw_owner_button(dis, c);
                return LRESULT(1);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CTLCOLORSTATIC => {
            if let Some(c) = unsafe { controls(hwnd) } {
                let hdc = HDC(wparam.0 as *mut _);
                let ctrl = HWND(lparam.0 as *mut _);
                unsafe {
                    SetBkMode(hdc, TRANSPARENT);
                    SetBkColor(hdc, COL_SUNKEN);
                    SetTextColor(hdc, if ctrl == c.log_edit { COL_INK } else { COL_INK2 });
                }
                return LRESULT(c.brush_sunken.0 as isize);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CTLCOLOREDIT => {
            if let Some(c) = unsafe { controls(hwnd) } {
                let hdc = HDC(wparam.0 as *mut _);
                let ctrl = HWND(lparam.0 as *mut _);
                let (bg, brush) = if ctrl == c.task {
                    (COL_SUNKEN, c.brush_sunken)
                } else {
                    (COL_SURFACE, c.brush_surface)
                };
                unsafe {
                    SetBkColor(hdc, bg);
                    SetTextColor(hdc, COL_INK);
                }
                return LRESULT(brush.0 as isize);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            if let Some(c) = unsafe { controls(hwnd) } {
                match id {
                    ID_SETTINGS => {
                        let next = !c.shared.settings_open.load(Ordering::Relaxed);
                        c.shared.settings_open.store(next, Ordering::Relaxed);
                        toggle_settings_controls(c, next);
                    }
                    ID_MODE_DRY..=ID_MODE_GUIDE => {
                        let idx = (id - ID_MODE_DRY) as usize;
                        c.shared.mode_idx.store(idx, Ordering::Relaxed);
                        save_ui_settings(c);
                        unsafe {
                            for b in c.mode_btns {
                                let _ = InvalidateRect(Some(b), None, false);
                            }
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                    ID_MIC => on_mic(c),
                    ID_RUN => on_run(c),
                    ID_STOP => {
                        c.shared.cancel.store(true, Ordering::Relaxed);
                        c.shared.live_active.store(false, Ordering::Relaxed);
                        c.shared.listening.store(false, Ordering::Relaxed);
                        win::overlay::clear();
                        if let Ok(mut rec) = c.shared.recorder.lock() {
                            let _ = rec.take();
                        }
                        if let Ok(mut pg) = c.shared.player.lock()
                            && let Some(mut p) = pg.take()
                        {
                            p.flush();
                            p.stop();
                        }
                        if let Ok(mut st) = c.shared.status.lock() {
                            *st = (StatusTone::Connecting, "Stopping".into());
                        }
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                    ID_APPLY => on_apply_provider(c),
                    ID_STT_DOWNLOAD => on_download_stt(c),
                    ID_VOCAB => on_open_vocab(c),
                    ID_CLEAR => set_text(c.log_edit, ""),
                    ID_COPY_ANS => {
                        if let Some(txt) = c.shared.answer.lock().ok().and_then(|g| g.clone()) {
                            copy_to_clipboard(hwnd, &txt);
                        }
                    }
                    ID_DISMISS_ANS => {
                        if let Ok(mut a) = c.shared.answer.lock() {
                            *a = None;
                        }
                        unsafe {
                            let _ = ShowWindow(c.copy_ans_btn, SW_HIDE);
                            let _ = ShowWindow(c.dismiss_ans_btn, SW_HIDE);
                            let mut rc = RECT::default();
                            if GetClientRect(hwnd, &mut rc).is_ok() {
                                layout(c, rc.right - rc.left, rc.bottom - rc.top);
                            }
                            let _ = InvalidateRect(Some(hwnd), None, true);
                        }
                    }
                    ID_QUIT => unsafe {
                        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    },
                    ID_PROVIDER if code == CBN_SELCHANGE => {
                        let idx = unsafe {
                            SendMessageW(c.prov_cb, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize
                        };
                        let saved_key = PROVIDERS
                            .get(idx)
                            .and_then(|p| p.key_env)
                            .and_then(|var| {
                                c.shared
                                    .settings
                                    .lock()
                                    .ok()
                                    .and_then(|s| s.key_for(var).map(str::to_string))
                            })
                            .unwrap_or_else(|| env_key_for(idx));
                        set_text(c.key_edit, &saved_key);
                        let has_key = PROVIDERS.get(idx).and_then(|p| p.key_env).is_some();
                        unsafe {
                            let _ = EnableWindow(c.key_edit, has_key);
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                    ID_TOPMOST => {
                        let checked =
                            unsafe { SendMessageW(c.topmost_chk, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 }
                                == BST_CHECKED_VAL as isize;
                        let after = if checked { HWND_TOPMOST } else { HWND_NOTOPMOST };
                        save_ui_settings(c);
                        unsafe {
                            let _ = SetWindowPos(c.hwnd, Some(after), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
                        }
                    }
                    ID_MUTE | ID_AUTOSTOP | ID_CONFIRMATIONS | ID_CAPTIONS => save_ui_settings(c),
                    ID_STT if code == CBN_SELCHANGE => {
                        save_ui_settings(c);
                        refresh_stt_download_btn(c);
                    }
                    ID_LOGIN => {
                        let checked =
                            unsafe { SendMessageW(c.login_chk, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 }
                                == BST_CHECKED_VAL as isize;
                        let exe = std::env::current_exe().unwrap_or_default();
                        if let Err(e) = win::settings::set_launch_at_login(checked, &exe) {
                            append_log(c.log_edit, &format!("startup toggle: {e}"));
                        }
                        save_ui_settings(c);
                    }
                    ID_HOTKEY_PRESET if code == CBN_SELCHANGE => {
                        let idx = unsafe {
                            SendMessageW(c.hotkey_cb, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize
                        };
                        apply_hotkeys(hwnd, idx);
                        save_ui_settings(c);
                    }
                    ID_KEY if code == EN_KILLFOCUS_CODE => save_ui_settings(c),
                    ID_APP if code == CBN_DROPDOWN_CODE => populate_running_apps(c.app_edit),
                    ID_APP if code == CBN_EDITCHANGE_CODE || code == CBN_SELCHANGE => {
                        save_ui_settings(c);
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                    ID_HISTORY => on_history(c),
                    ID_NOTES => on_notes(c),
                    ID_DOCTOR => on_doctor(c),
                    ID_UPDATE => on_check_update(c),
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_APP_EVENT => {
            if let Some(c) = unsafe { controls(hwnd) } {
                let items: Vec<UiUpdate> = if let Ok(mut q) = c.shared.queue.lock() {
                    q.drain(..).collect()
                } else {
                    Vec::new()
                };
                let mut repaint = false;
                for item in items {
                    match item {
                        UiUpdate::Status(tone, s) => {
                            if c.shared.running.load(Ordering::Relaxed)
                                && matches!(tone, StatusTone::Busy | StatusTone::Connecting)
                            {
                                win::hud::show(&s, None);
                            }
                            if let Ok(mut st) = c.shared.status.lock() {
                                *st = (tone, s);
                            }
                            repaint = true;
                        }
                        UiUpdate::Log(l) => append_log(c.log_edit, &l),
                        UiUpdate::Answer(text) => {
                            if let Ok(mut a) = c.shared.answer.lock() {
                                *a = Some(text);
                            }
                            unsafe {
                                let _ = ShowWindow(c.copy_ans_btn, SW_SHOW);
                                let _ = ShowWindow(c.dismiss_ans_btn, SW_SHOW);
                                let mut rc = RECT::default();
                                if GetClientRect(hwnd, &mut rc).is_ok() {
                                    layout(c, rc.right - rc.left, rc.bottom - rc.top);
                                }
                            }
                            repaint = true;
                        }
                        UiUpdate::Transcribed(text) => {
                            unsafe {
                                let _ = EnableWindow(c.mic_btn, true);
                                let _ = InvalidateRect(Some(c.mic_btn), None, false);
                            }
                            if !text.trim().is_empty() {
                                set_text(c.task, &text);
                                on_run(c);
                            }
                        }
                        UiUpdate::Dictated(text) => {
                            unsafe {
                                let _ = EnableWindow(c.mic_btn, true);
                                let _ = InvalidateRect(Some(c.mic_btn), None, false);
                            }
                            if !text.trim().is_empty() {
                                // Type directly via SendInput without clobbering the user's clipboard.
                                // Dictations are still saved in dictations.jsonl for Ctrl+Alt+V recall.
                                let txt = text.clone();
                                std::thread::spawn(move || {
                                    // Brief settle so any modifier keys from Ctrl+Shift+D are released.
                                    std::thread::sleep(std::time::Duration::from_millis(80));
                                    let _ = win::input::type_unicode_global(&txt);
                                });
                            }
                            if let Ok(mut st) = c.shared.status.lock() {
                                *st = (StatusTone::Ready, "Ready".into());
                            }
                            repaint = true;
                        }
                        UiUpdate::SelectProvider(idx) => {
                            if idx < PROVIDERS.len() {
                                unsafe {
                                    SendMessageW(c.prov_cb, CB_SETCURSEL, Some(WPARAM(idx)), Some(LPARAM(0)));
                                }
                                if let Ok(mut s) = c.shared.settings.lock() {
                                    s.provider_spec = PROVIDERS[idx].spec.to_string();
                                    let _ = win::settings::save(&s);
                                }
                            }
                        }
                        UiUpdate::SttDownloadDone(spec, res) => {
                            c.shared.stt_downloading.store(false, Ordering::Relaxed);
                            let now_ready = win::setup::is_onnx_model_installed(&spec);
                            match res {
                                Ok(()) if now_ready => {
                                    append_log(c.log_edit, &format!("voice: {spec} ready — works offline now!"))
                                }
                                Ok(()) => append_log(c.log_edit, &format!("voice: removed {spec}.")),
                                Err(e) => append_log(c.log_edit, &format!("voice: {spec} failed ({e})")),
                            }
                            refresh_stt_download_btn(c);
                        }
                        UiUpdate::TaskFinished {
                            landed,
                            title,
                            duration_s,
                        } => {
                            c.shared.running.store(false, Ordering::Relaxed);
                            win::hud::hide();
                            if let Ok(mut s) = c.shared.settings.lock() {
                                s.push_recent(title.clone(), landed, duration_s);
                                s.drive_consented = c.shared.drive_consented.load(Ordering::Relaxed);
                                let _ = win::settings::save(&s);
                            }
                            let mark = if landed { "done" } else { "stopped" };
                            append_log(c.log_edit, &format!("[{mark} in {duration_s}s] {title}"));
                            unsafe {
                                let _ = KillTimer(Some(hwnd), TIMER_ELAPSED);
                                let _ = EnableWindow(c.run_btn, true);
                                let _ = EnableWindow(c.stop_btn, false);
                                let _ = InvalidateRect(Some(c.run_btn), None, false);
                                let _ = InvalidateRect(Some(c.stop_btn), None, false);
                                let _ = SetFocus(Some(c.task));
                            }
                            repaint = true;
                        }
                    }
                }
                if repaint {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_HOTKEY_MSG => {
            if let Some(c) = unsafe { controls(hwnd) } {
                match wparam.0 as i32 {
                    ID_HOTKEY_SUMMON => {
                        summon_window(hwnd);
                        unsafe {
                            let _ = SetFocus(Some(c.task));
                        }
                    }
                    ID_HOTKEY_MIC => {
                        summon_window(hwnd);
                        on_mic(c);
                    }
                    ID_HOTKEY_DICTATE => on_dictate(c),
                    ID_HOTKEY_PASTE_LAST => {
                        let cc_on = c.shared.live_captions.load(Ordering::Relaxed);
                        if let Some(entry) = win::captions::load_dictations(1).into_iter().next() {
                            copy_to_clipboard(hwnd, &entry.text);
                            win::captions::show("Copied", &entry.text, cc_on);
                            append_log(
                                c.log_edit,
                                "paste-last: copied most recent dictation (press Ctrl+V to paste).",
                            );
                        } else {
                            append_log(c.log_edit, "paste-last: no saved dictations yet.");
                        }
                    }
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_TRAY_MSG => {
            if let Some(c) = unsafe { controls(hwnd) } {
                let evt = (lparam.0 & 0xFFFF) as u32;
                if evt == WM_LBUTTONUP_MSG {
                    unsafe {
                        if IsWindowVisible(hwnd) != 0 {
                            let _ = ShowWindow(hwnd, SW_HIDE);
                        } else {
                            summon_window(hwnd);
                        }
                    }
                } else if evt == WM_RBUTTONUP_MSG {
                    show_tray_menu(hwnd, c);
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            if let Some(c) = unsafe { controls(hwnd) } {
                save_ui_settings(c);
                c.shared.cancel.store(true, Ordering::Relaxed);
                c.shared.listening.store(false, Ordering::Relaxed);
                win::overlay::clear();
                if let Ok(mut pg) = c.shared.player.lock()
                    && let Some(mut p) = pg.take()
                {
                    p.stop();
                }
                if let Ok(mut rec) = c.shared.recorder.lock() {
                    *rec = None;
                }
                if let Ok(mut guard) = c.shared.brain.lock() {
                    *guard = None;
                }
                set_tray_icon(hwnd, c.icon_small, false);
            }
            unsafe {
                let _ = UnregisterHotKey(hwnd, ID_HOTKEY_SUMMON);
                let _ = UnregisterHotKey(hwnd, ID_HOTKEY_MIC);
                let _ = KillTimer(Some(hwnd), TIMER_ELAPSED);
                let _ = KillTimer(Some(hwnd), TIMER_MIC);
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut Controls;
                if !ptr.is_null() {
                    let boxed = Box::from_raw(ptr);
                    if boxed.icon_big != 0 {
                        let _ = DestroyIcon(boxed.icon_big);
                    }
                    if boxed.icon_small != 0 {
                        let _ = DestroyIcon(boxed.icon_small);
                    }
                    let _ = DeleteObject(boxed.font_headline.into());
                    let _ = DeleteObject(boxed.font_body.into());
                    let _ = DeleteObject(boxed.font_label.into());
                    let _ = DeleteObject(boxed.font_caption.into());
                    let _ = DeleteObject(boxed.font_mono.into());
                    let _ = DeleteObject(boxed.brush_surface.into());
                    let _ = DeleteObject(boxed.brush_sunken.into());
                }
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn child(
    parent: HWND,
    instance: HINSTANCE,
    class: PCWSTR,
    title: &str,
    style: u32,
    id: i32,
    font: HFONT,
) -> windows::core::Result<HWND> {
    let wtitle = wide(title);
    unsafe {
        let h = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            PCWSTR(wtitle.as_ptr()),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
            0,
            0,
            80,
            24,
            Some(parent),
            Some(HMENU(id as isize as *mut _)),
            Some(instance),
            None,
        )?;
        SendMessageW(h, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
        Ok(h)
    }
}

fn make_font(face: &str, height: i32, weight: i32) -> HFONT {
    let wface = wide(face);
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
            PCWSTR(wface.as_ptr()),
        )
    }
}

fn apply_dwm_light_chrome(hwnd: HWND) {
    unsafe {
        let round: i32 = 2; // DWMWCP_ROUND
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(33),
            (&raw const round) as *const c_void,
            size_of::<i32>() as u32,
        );
        let border = COL_HAIRLINE.0;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(34),
            (&raw const border) as *const c_void,
            size_of::<u32>() as u32,
        );
        let caption = COL_SURFACE.0;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(35),
            (&raw const caption) as *const c_void,
            size_of::<u32>() as u32,
        );
        let text = COL_INK.0;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(36),
            (&raw const text) as *const c_void,
            size_of::<u32>() as u32,
        );
    }
}

fn hide_own_console() {
    unsafe {
        let mut pids = [0u32; 2];
        if GetConsoleProcessList(&mut pids) <= 1 {
            let con = GetConsoleWindow();
            if !con.0.is_null() {
                let _ = ShowWindow(con, SW_HIDE);
            }
        }
    }
}

/// Launch the native Ashborn desktop window (SwiftUI PopoverView design) and block until closed.
pub fn run() -> i32 {
    if let Err(e) = run_inner() {
        msg_box_info(HWND::default(), "Ashborn Error", &e, true);
        return 1;
    }
    0
}

fn run_inner() -> Result<(), String> {
    hide_own_console();
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let instance: HINSTANCE = unsafe { GetModuleHandleW(None) }
        .map_err(|e| format!("GetModuleHandleW: {e}"))?
        .into();

    let brush_surface = unsafe { CreateSolidBrush(COL_SURFACE) };
    let brush_sunken = unsafe { CreateSolidBrush(COL_SUNKEN) };

    // Font hierarchy matching SwiftUI `Theme.Typography`.
    let font_headline = make_font("Segoe UI", -16, FW_SEMIBOLD.0 as i32);
    let font_body = make_font("Segoe UI", -14, FW_NORMAL.0 as i32);
    let font_label = make_font("Segoe UI", -13, FW_SEMIBOLD.0 as i32);
    let font_caption = make_font("Segoe UI", -12, FW_MEDIUM.0 as i32);
    let font_mono = make_font("Consolas", -12, FW_NORMAL.0 as i32);

    let class = w!("AshbornPopoverWindow");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(wndproc),
        hInstance: instance,
        lpszClassName: class,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.map_err(|e| format!("LoadCursorW: {e}"))?,
        hbrBackground: brush_surface,
        ..Default::default()
    };
    unsafe { RegisterClassW(&wc) };

    let title = wide("Ashborn");
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST,
            class,
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            140,
            70,
            456,
            610,
            None,
            None,
            Some(instance),
            None,
        )
    }
    .map_err(|e| format!("CreateWindowExW: {e}"))?;
    let icon_big = win::icon::drop_mark_hicon(32);
    let icon_small = win::icon::drop_mark_hicon(16);
    unsafe {
        if icon_big != 0 {
            SendMessageW(hwnd, WM_SETICON_MSG, Some(WPARAM(1)), Some(LPARAM(icon_big)));
        }
        if icon_small != 0 {
            SendMessageW(hwnd, WM_SETICON_MSG, Some(WPARAM(0)), Some(LPARAM(icon_small)));
        }
    }
    let init_dpi = window_dpi(hwnd);
    if init_dpi != 96 {
        let w = sc(456, init_dpi);
        let h = sc(620, init_dpi);
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                w,
                h,
                SWP_NOMOVE | windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER,
            );
        }
    }
    apply_dwm_light_chrome(hwnd);
    // WDA_EXCLUDEFROMCAPTURE (0x11): keep Ashborn's own topmost window out of
    // screenshots sent to the model so it never blocks apps underneath.
    unsafe {
        let _ = SetWindowDisplayAffinity(hwnd, WINDOW_DISPLAY_AFFINITY(0x11));
    }

    let c_err = |e: windows::core::Error| format!("CreateWindowExW child: {e}");
    let settings_btn = child(
        hwnd,
        instance,
        w!("BUTTON"),
        "Settings",
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        ID_SETTINGS,
        font_caption,
    )
    .map_err(c_err)?;

    let mic_btn = child(
        hwnd,
        instance,
        w!("BUTTON"),
        "",
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        ID_MIC,
        font_label,
    )
    .map_err(c_err)?;
    let task = child(
        hwnd,
        instance,
        w!("EDIT"),
        "",
        WS_TABSTOP.0 | ES_AUTOHSCROLL as u32,
        ID_TASK,
        font_body,
    )
    .map_err(c_err)?;
    set_cue(task, "Ask Ashborn to do something");
    let orig = unsafe { SetWindowLongPtrW(task, GWLP_WNDPROC, task_subclass_proc as *const () as isize) };
    let _ = ORIG_TASK_PROC.set(orig);

    let run_btn = child(
        hwnd,
        instance,
        w!("BUTTON"),
        "Ask",
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        ID_RUN,
        font_label,
    )
    .map_err(c_err)?;

    let mode_dry = child(
        hwnd,
        instance,
        w!("BUTTON"),
        "Dry-run",
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        ID_MODE_DRY,
        font_body,
    )
    .map_err(c_err)?;
    let mode_bg = child(
        hwnd,
        instance,
        w!("BUTTON"),
        "Background",
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        ID_MODE_BG,
        font_body,
    )
    .map_err(c_err)?;
    let mode_drive = child(
        hwnd,
        instance,
        w!("BUTTON"),
        "Drive",
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        ID_MODE_DRIVE,
        font_body,
    )
    .map_err(c_err)?;
    let mode_guide = child(
        hwnd,
        instance,
        w!("BUTTON"),
        "Guide",
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        ID_MODE_GUIDE,
        font_body,
    )
    .map_err(c_err)?;

    let prov_lbl = child(hwnd, instance, w!("STATIC"), "Model", 0, 200, font_caption).map_err(c_err)?;
    let prov_cb = child(
        hwnd,
        instance,
        w!("COMBOBOX"),
        "",
        WS_TABSTOP.0 | CBS_DROPDOWNLIST as u32 | WS_VSCROLL.0,
        ID_PROVIDER,
        font_body,
    )
    .map_err(c_err)?;
    for p in PROVIDERS {
        let w = wide(p.label);
        unsafe {
            SendMessageW(
                prov_cb,
                CB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(w.as_ptr() as isize)),
            )
        };
    }
    let saved = win::settings::load();
    let init_prov = provider_idx_from_spec(&saved.provider_spec).unwrap_or_else(initial_provider_index);
    unsafe { SendMessageW(prov_cb, CB_SETCURSEL, Some(WPARAM(init_prov)), Some(LPARAM(0))) };

    let key_lbl = child(hwnd, instance, w!("STATIC"), "Key", 0, 201, font_caption).map_err(c_err)?;
    let init_key = PROVIDERS
        .get(init_prov)
        .and_then(|p| p.key_env)
        .and_then(|var| saved.key_for(var).map(str::to_string))
        .unwrap_or_else(|| env_key_for(init_prov));
    let key_edit = child(
        hwnd,
        instance,
        w!("EDIT"),
        &init_key,
        WS_TABSTOP.0 | (ES_PASSWORD | ES_AUTOHSCROLL) as u32,
        ID_KEY,
        font_body,
    )
    .map_err(c_err)?;
    set_cue(key_edit, "API key...");
    let init_has_key = PROVIDERS.get(init_prov).and_then(|p| p.key_env).is_some();
    unsafe {
        let _ = EnableWindow(key_edit, init_has_key);
    }

    let apply_btn = child(
        hwnd,
        instance,
        w!("BUTTON"),
        "Apply",
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        ID_APPLY,
        font_label,
    )
    .map_err(c_err)?;

    let app_lbl = child(hwnd, instance, w!("STATIC"), "App", 0, 202, font_caption).map_err(c_err)?;
    let app_edit = child(
        hwnd,
        instance,
        w!("COMBOBOX"),
        "",
        WS_TABSTOP.0 | CBS_DROPDOWN_STYLE | CBS_AUTOHSCROLL_STYLE | WS_VSCROLL.0,
        ID_APP,
        font_body,
    )
    .map_err(c_err)?;
    set_text(app_edit, &saved.app);

    let topmost_chk = child(
        hwnd,
        instance,
        w!("BUTTON"),
        "Always on top",
        WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
        ID_TOPMOST,
        font_caption,
    )
    .map_err(c_err)?;
    let init_topmost = saved.always_on_top;
    unsafe {
        if init_topmost {
            SendMessageW(topmost_chk, BM_SETCHECK, Some(WPARAM(BST_CHECKED_VAL)), Some(LPARAM(0)));
        } else {
            let _ = SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        }
    }

    let mute_chk = child(
        hwnd,
        instance,
        w!("BUTTON"),
        "Mute voice",
        WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
        ID_MUTE,
        font_caption,
    )
    .map_err(c_err)?;
    let autostop_chk = child(
        hwnd,
        instance,
        w!("BUTTON"),
        "Auto-stop mic",
        WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
        ID_AUTOSTOP,
        font_caption,
    )
    .map_err(c_err)?;
    let confirm_chk = child(
        hwnd,
        instance,
        w!("BUTTON"),
        "Ask before risky actions",
        WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
        ID_CONFIRMATIONS,
        font_caption,
    )
    .map_err(c_err)?;
    let captions_chk = child(
        hwnd,
        instance,
        w!("BUTTON"),
        "Live captions",
        WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
        ID_CAPTIONS,
        font_caption,
    )
    .map_err(c_err)?;
    let stt_lbl = child(hwnd, instance, w!("STATIC"), "Voice", 0, 0, font_caption).map_err(c_err)?;
    let stt_cb = child(
        hwnd,
        instance,
        w!("COMBOBOX"),
        "",
        WS_TABSTOP.0 | CBS_DROPDOWNLIST as u32 | WS_VSCROLL.0,
        ID_STT,
        font_caption,
    )
    .map_err(c_err)?;
    for p in STT_PRESETS {
        let w = wide(p.label);
        unsafe {
            SendMessageW(stt_cb, CB_ADDSTRING, Some(WPARAM(0)), Some(LPARAM(w.as_ptr() as isize)));
        }
    }
    let init_stt = STT_PRESETS
        .iter()
        .position(|p| p.spec == saved.stt_spec.trim())
        .unwrap_or(0);
    unsafe {
        SendMessageW(stt_cb, CB_SETCURSEL, Some(WPARAM(init_stt)), Some(LPARAM(0)));
    }
    let stt_dl_btn = child(
        hwnd,
        instance,
        w!("BUTTON"),
        "Download",
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        ID_STT_DOWNLOAD,
        font_caption,
    )
    .map_err(c_err)?;
    let vocab_btn = child(
        hwnd,
        instance,
        w!("BUTTON"),
        "Vocab",
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        ID_VOCAB,
        font_caption,
    )
    .map_err(c_err)?;
    let login_chk = child(
        hwnd,
        instance,
        w!("BUTTON"),
        "Start at login",
        WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
        ID_LOGIN,
        font_caption,
    )
    .map_err(c_err)?;
    let hotkey_cb = child(
        hwnd,
        instance,
        w!("COMBOBOX"),
        "",
        WS_TABSTOP.0 | CBS_DROPDOWNLIST as u32 | WS_VSCROLL.0,
        ID_HOTKEY_PRESET,
        font_caption,
    )
    .map_err(c_err)?;
    for (label, _, _) in HOTKEY_PRESETS {
        let w = wide(label);
        unsafe {
            SendMessageW(
                hotkey_cb,
                CB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(w.as_ptr() as isize)),
            );
        }
    }
    let init_hotkey = saved.hotkey_idx.min(HOTKEY_PRESETS.len() - 1);
    let init_muted = saved.muted;
    let init_autostop = saved.auto_stop_mic;
    let init_confirmations = saved.confirmations;
    let init_captions = saved.live_captions;
    let init_login = saved.launch_at_login;
    unsafe {
        SendMessageW(hotkey_cb, CB_SETCURSEL, Some(WPARAM(init_hotkey)), Some(LPARAM(0)));
        if init_muted {
            SendMessageW(mute_chk, BM_SETCHECK, Some(WPARAM(BST_CHECKED_VAL)), Some(LPARAM(0)));
        }
        if init_autostop {
            SendMessageW(
                autostop_chk,
                BM_SETCHECK,
                Some(WPARAM(BST_CHECKED_VAL)),
                Some(LPARAM(0)),
            );
        }
        if init_confirmations {
            SendMessageW(confirm_chk, BM_SETCHECK, Some(WPARAM(BST_CHECKED_VAL)), Some(LPARAM(0)));
        }
        if init_captions {
            SendMessageW(
                captions_chk,
                BM_SETCHECK,
                Some(WPARAM(BST_CHECKED_VAL)),
                Some(LPARAM(0)),
            );
        }
        if init_login {
            SendMessageW(login_chk, BM_SETCHECK, Some(WPARAM(BST_CHECKED_VAL)), Some(LPARAM(0)));
        }
    }

    let stop_btn = child(
        hwnd,
        instance,
        w!("BUTTON"),
        "Stop",
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        ID_STOP,
        font_label,
    )
    .map_err(c_err)?;
    unsafe {
        let _ = EnableWindow(stop_btn, false);
    }
    let clear_btn = child(
        hwnd,
        instance,
        w!("BUTTON"),
        "Clear",
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        ID_CLEAR,
        font_caption,
    )
    .map_err(c_err)?;

    let copy_ans_btn = child(
        hwnd,
        instance,
        w!("BUTTON"),
        "Copy",
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        ID_COPY_ANS,
        font_caption,
    )
    .map_err(c_err)?;
    let dismiss_ans_btn = child(
        hwnd,
        instance,
        w!("BUTTON"),
        "Hide",
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        ID_DISMISS_ANS,
        font_caption,
    )
    .map_err(c_err)?;
    unsafe {
        let _ = ShowWindow(copy_ans_btn, SW_HIDE);
        let _ = ShowWindow(dismiss_ans_btn, SW_HIDE);
    }

    let log_edit = child(
        hwnd,
        instance,
        w!("EDIT"),
        "",
        WS_VSCROLL.0 | (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32,
        ID_LOG,
        font_mono,
    )
    .map_err(c_err)?;

    let history_btn = child(
        hwnd,
        instance,
        w!("BUTTON"),
        "History",
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        ID_HISTORY,
        font_caption,
    )
    .map_err(c_err)?;
    let notes_btn = child(
        hwnd,
        instance,
        w!("BUTTON"),
        "Notes",
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        ID_NOTES,
        font_caption,
    )
    .map_err(c_err)?;
    let doctor_btn = child(
        hwnd,
        instance,
        w!("BUTTON"),
        "Doctor",
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        ID_DOCTOR,
        font_caption,
    )
    .map_err(c_err)?;
    let update_btn = child(
        hwnd,
        instance,
        w!("BUTTON"),
        "Update",
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        ID_UPDATE,
        font_caption,
    )
    .map_err(c_err)?;
    let quit_btn = child(
        hwnd,
        instance,
        w!("BUTTON"),
        "Quit",
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        ID_QUIT,
        font_caption,
    )
    .map_err(c_err)?;

    // Open Settings automatically on first launch if the active preset needs a key that isn't set yet.
    let open_settings_by_default = init_has_key && init_key.is_empty();
    let init_mode = if saved.provider_spec.is_empty() {
        2
    } else {
        saved.mode_idx.min(3)
    };
    let recent_seed = saved.recent.clone();
    let drive_consented = saved.drive_consented;

    let shared = Arc::new(Shared {
        queue: Mutex::new(VecDeque::new()),
        brain: Mutex::new(None),
        recorder: Mutex::new(None),
        player: Mutex::new(None),
        running: AtomicBool::new(false),
        listening: AtomicBool::new(false),
        live_active: AtomicBool::new(false),
        dictate_mode: AtomicBool::new(false),
        cancel: AtomicBool::new(false),
        drive_consented: AtomicBool::new(drive_consented),
        settings_open: AtomicBool::new(open_settings_by_default),
        muted: AtomicBool::new(init_muted),
        auto_stop_mic: AtomicBool::new(init_autostop),
        confirmations: AtomicBool::new(init_confirmations),
        live_captions: AtomicBool::new(init_captions),
        stt_downloading: AtomicBool::new(false),
        launch_at_login: AtomicBool::new(init_login),
        mode_idx: AtomicUsize::new(init_mode),
        hotkey_idx: AtomicUsize::new(init_hotkey),
        dpi: AtomicUsize::new(init_dpi as usize),
        task_started: Mutex::new(None),
        current_task: Mutex::new(String::new()),
        answer: Mutex::new(None),
        settings: Mutex::new(saved),
        active_provider: Mutex::new((init_prov, init_key.clone())),
        status: Mutex::new((StatusTone::Connecting, "Connecting".into())),
    });

    let ctrls = Box::new(Controls {
        hwnd,
        settings_btn,
        mic_btn,
        task,
        run_btn,
        mode_btns: [mode_dry, mode_bg, mode_drive, mode_guide],
        prov_lbl,
        prov_cb,
        key_lbl,
        key_edit,
        apply_btn,
        app_lbl,
        app_edit,
        topmost_chk,
        mute_chk,
        autostop_chk,
        confirm_chk,
        captions_chk,
        stt_lbl,
        stt_cb,
        stt_dl_btn,
        vocab_btn,
        login_chk,
        hotkey_cb,
        stop_btn,
        clear_btn,
        copy_ans_btn,
        dismiss_ans_btn,
        log_edit,
        history_btn,
        notes_btn,
        doctor_btn,
        update_btn,
        quit_btn,
        icon_big,
        icon_small,
        font_headline,
        font_body,
        font_label,
        font_caption,
        font_mono,
        brush_surface,
        brush_sunken,
        shared: Arc::clone(&shared),
    });

    if !open_settings_by_default {
        toggle_settings_controls(&ctrls, false);
    }
    refresh_stt_download_btn(&ctrls);
    let mut rc = RECT::default();
    if unsafe { GetClientRect(hwnd, &mut rc) }.is_ok() {
        layout(&ctrls, rc.right - rc.left, rc.bottom - rc.top);
    }
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(ctrls) as isize);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetFocus(Some(task));
    }
    apply_hotkeys(hwnd, init_hotkey);
    set_tray_icon(hwnd, icon_small, true);

    append_log(
        log_edit,
        &format!(
            "Welcome to Ashborn — {} summon, Ctrl+Shift+M voice task, Ctrl+Shift+D dictate at cursor, Ctrl+Alt+V copy last.",
            HOTKEY_PRESETS[init_hotkey].0
        ),
    );
    if open_settings_by_default {
        append_log(
            log_edit,
            "First launch: paste an API key above and click Apply, or pick Offline Demo to try Ashborn right away.",
        );
    }
    for r in recent_seed {
        let mark = if r.landed { "done" } else { "stopped" };
        append_log(log_edit, &format!("recent [{mark} · {}s] {}", r.duration_s, r.title));
    }

    let _ = win::setup::ensure_data_dir();
    win::vocab::ensure_replacements_file();
    let bg_hwnd = hwnd.0 as isize;
    let bg_shared = Arc::clone(&shared);
    let auto_detect_local = open_settings_by_default;
    std::thread::spawn(move || {
        let mut launch_prov = init_prov;
        let mut launch_key = init_key;
        if auto_detect_local
            && let Some(local_spec) = win::setup::detect_local_provider_spec()
            && let Some(idx) = provider_idx_from_spec(local_spec)
        {
            launch_prov = idx;
            launch_key.clear();
            post(bg_hwnd, &bg_shared, UiUpdate::SelectProvider(idx));
            post(
                bg_hwnd,
                &bg_shared,
                UiUpdate::Log(format!(
                    "setup: detected local {} — selected automatically.",
                    PROVIDERS[idx].label
                )),
            );
        }
        if let Err(e) = start_brain(bg_hwnd, &bg_shared, launch_prov, &launch_key) {
            post(bg_hwnd, &bg_shared, UiUpdate::Log(format!("error: {e}")));
            post(
                bg_hwnd,
                &bg_shared,
                UiUpdate::Status(StatusTone::Error, "Not reachable".into()),
            );
        }
        if win::setup::auto_setup_enabled() {
            let exe = std::env::current_exe().unwrap_or_default();
            match win::setup::speech_model_status(&exe) {
                win::setup::SpeechRuntimeStatus::Ready { installed } => {
                    if !installed.is_empty() {
                        post(
                            bg_hwnd,
                            &bg_shared,
                            UiUpdate::Log(format!("setup: offline speech ready ({})", installed.join(", "))),
                        );
                    } else if win::setup::probe_whisper_local() {
                        post(
                            bg_hwnd,
                            &bg_shared,
                            UiUpdate::Log("setup: detected local Whisper server at 127.0.0.1:8178.".into()),
                        );
                    } else {
                        let model = win::setup::DEFAULT_AUTO_STT_MODEL;
                        post(
                            bg_hwnd,
                            &bg_shared,
                            UiUpdate::Log(format!(
                                "setup: downloading offline {model} speech model (~249 MB, SHA-256 verified)..."
                            )),
                        );
                        let res = win::setup::install_speech_model(&exe, model, |line| {
                            post(bg_hwnd, &bg_shared, UiUpdate::Log(line));
                        });
                        match res {
                            Ok(()) => post(
                                bg_hwnd,
                                &bg_shared,
                                UiUpdate::Log(format!("setup: offline {model} ready — voice works offline!")),
                            ),
                            Err(e) => post(
                                bg_hwnd,
                                &bg_shared,
                                UiUpdate::Log(format!(
                                    "setup: {model} download skipped ({e}); using built-in Windows Offline speech."
                                )),
                            ),
                        }
                    }
                }
                win::setup::SpeechRuntimeStatus::NeedsRuntime => {
                    post(
                        bg_hwnd,
                        &bg_shared,
                        UiUpdate::Log(
                            "setup: ONNX speech runtime not bundled here; using Windows Offline speech (or install the latest MSI for built-in Whisper Small).".into(),
                        ),
                    );
                }
                win::setup::SpeechRuntimeStatus::Unavailable(_) => {}
            }
        }
    });

    let mut msg = MSG::default();
    while crate::hooks::pumped(unsafe { GetMessageW(&mut msg, None, 0, 0) }.0) == crate::hooks::Pumped::Message {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_presets_have_valid_specs() {
        assert!(!PROVIDERS.is_empty());
        assert!(PROVIDERS.iter().any(|p| p.spec == "fake:demo" && p.key_env.is_none()));
        assert!(
            PROVIDERS
                .iter()
                .any(|p| p.spec.starts_with("openrouter:") && p.key_env == Some("OPENROUTER_API_KEY"))
        );
    }

    #[test]
    fn mode_segments_match_protocol_modes() {
        let modes: Vec<Mode> = MODES.iter().map(|m| m.mode).collect();
        assert_eq!(modes, [Mode::DryRun, Mode::Background, Mode::Drive, Mode::Guide]);
        assert!(MODES.iter().all(|m| !m.title.is_empty() && !m.note.is_empty()));
    }
}
