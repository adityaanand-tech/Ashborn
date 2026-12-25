//! Modular searchable **History & Dictations** dialog (inspired by `anomalyco/hex`'s
//! searchable dictation history picker), kept out of `gui.rs` for maintainability.

use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, DEFAULT_CHARSET, DeleteObject, FF_DONTCARE, FW_NORMAL, HFONT,
    OUT_DEFAULT_PRECIS,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW, GetWindowTextLengthW,
    GetWindowTextW, LB_ADDSTRING, LB_GETCURSEL, LB_RESETCONTENT, LBN_DBLCLK, LBS_NOTIFY, MSG, PostQuitMessage,
    RegisterClassW, SW_SHOW, SendMessageW, SetWindowLongPtrW, ShowWindow, TranslateMessage, WM_COMMAND, WM_DESTROY,
    WM_SETFONT, WM_SIZE, WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP,
    WS_THICKFRAME, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{PCWSTR, w};

use crate::win::captions::{self, SavedDictation};

const ID_SEARCH: i32 = 201;
const ID_LIST: i32 = 202;
const ID_COPY: i32 = 203;
const ID_INSERT: i32 = 204;
const ID_DELETE: i32 = 205;
const ID_CLOSE: i32 = 206;
const EN_CHANGE: u32 = 0x0300;
const ES_AUTOHSCROLL: u32 = 0x0080;
const EM_SETCUEBANNER: u32 = 0x1501;

type CopyCb = Box<dyn Fn(HWND, &str)>;
type InsertCb = Box<dyn Fn(&str)>;

struct PickerState {
    owner: HWND,
    search: HWND,
    list: HWND,
    copy_btn: HWND,
    insert_btn: HWND,
    delete_btn: HWND,
    close_btn: HWND,
    font: HFONT,
    all: Vec<SavedDictation>,
    filtered: Vec<SavedDictation>,
    on_copy: CopyCb,
    on_insert: InsertCb,
}

static PICKER_OPEN: OnceLock<Mutex<bool>> = OnceLock::new();

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn read_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd).max(0) as usize;
        if len == 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len + 1];
        let got = GetWindowTextW(hwnd, &mut buf) as usize;
        String::from_utf16_lossy(&buf[..got])
    }
}

fn populate(st: &mut PickerState) {
    let query = read_text(st.search).trim().to_ascii_lowercase();
    st.filtered = st
        .all
        .iter()
        .filter(|d| {
            query.is_empty()
                || d.text.to_ascii_lowercase().contains(&query)
                || d.app.to_ascii_lowercase().contains(&query)
        })
        .cloned()
        .collect();
    unsafe {
        SendMessageW(st.list, LB_RESETCONTENT, Some(WPARAM(0)), Some(LPARAM(0)));
        for d in &st.filtered {
            let line = format!("[{}] {}", d.app, d.text.replace(['\r', '\n'], " "));
            let wline = wide(&line);
            SendMessageW(
                st.list,
                LB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(wline.as_ptr() as isize)),
            );
        }
    }
}

fn selected(st: &PickerState) -> Option<SavedDictation> {
    let idx = unsafe { SendMessageW(st.list, LB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 };
    if idx < 0 {
        return None;
    }
    st.filtered.get(idx as usize).cloned()
}

fn layout_picker(hwnd: HWND, st: &PickerState) {
    let mut rc = RECT::default();
    if unsafe { GetClientRect(hwnd, &mut rc) }.is_err() {
        return;
    }
    let w = (rc.right - rc.left).max(260);
    let h = (rc.bottom - rc.top).max(200);
    let pad = 12;
    let btn_w = 78;
    let btn_h = 28;
    let btn_y = h - pad - btn_h;
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::MoveWindow;
        let _ = MoveWindow(st.search, pad, pad, w - pad * 2, 26, true);
        let _ = MoveWindow(
            st.list,
            pad,
            pad + 34,
            w - pad * 2,
            (btn_y - pad * 2 - 34).max(80),
            true,
        );
        let _ = MoveWindow(st.copy_btn, pad, btn_y, btn_w, btn_h, true);
        let _ = MoveWindow(st.insert_btn, pad + btn_w + 8, btn_y, btn_w, btn_h, true);
        let _ = MoveWindow(st.delete_btn, pad + (btn_w + 8) * 2, btn_y, btn_w, btn_h, true);
        let _ = MoveWindow(st.close_btn, w - pad - btn_w, btn_y, btn_w, btn_h, true);
    }
}

extern "system" fn picker_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = unsafe {
        windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
        )
    } as *mut PickerState;
    match msg {
        WM_SIZE if !ptr.is_null() => {
            unsafe { layout_picker(hwnd, &*ptr) };
            LRESULT(0)
        }
        WM_COMMAND if !ptr.is_null() => {
            let id = (wparam.0 & 0xFFFF) as i32;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            let st = unsafe { &mut *ptr };
            match (id, code) {
                (ID_SEARCH, EN_CHANGE) => populate(st),
                (ID_LIST, LBN_DBLCLK) | (ID_COPY, _) => {
                    if let Some(item) = selected(st) {
                        (st.on_copy)(st.owner, &item.text);
                    }
                }
                (ID_INSERT, _) => {
                    if let Some(item) = selected(st) {
                        (st.on_insert)(&item.text);
                    }
                }
                (ID_DELETE, _) => {
                    if let Some(item) = selected(st) {
                        captions::delete_dictation(item.ts, &item.text);
                        st.all = captions::load_dictations(200);
                        populate(st);
                    }
                }
                (ID_CLOSE, _) => unsafe {
                    let _ = DestroyWindow(hwnd);
                },
                _ => {}
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            if !ptr.is_null() {
                unsafe {
                    let boxed = Box::from_raw(ptr);
                    let _ = DeleteObject(boxed.font.into());
                    SetWindowLongPtrW(hwnd, windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA, 0);
                }
            }
            if let Ok(mut g) = PICKER_OPEN.get_or_init(|| Mutex::new(false)).lock() {
                *g = false;
            }
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Open the searchable Dictations History window on its own lightweight UI thread.
pub fn open_dictation_history(
    owner: HWND,
    on_copy: impl Fn(HWND, &str) + Send + 'static,
    on_insert: impl Fn(&str) + Send + 'static,
) {
    let lock = PICKER_OPEN.get_or_init(|| Mutex::new(false));
    if let Ok(mut open) = lock.lock() {
        if *open {
            return;
        }
        *open = true;
    }
    let owner_raw = owner.0 as isize;
    let _ = std::thread::Builder::new()
        .name("ashborn-history".into())
        .spawn(move || {
            let instance: HINSTANCE = match unsafe { GetModuleHandleW(None) } {
                Ok(m) => m.into(),
                Err(_) => return,
            };
            let class = w!("AshbornHistoryPicker");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(picker_wndproc),
                hInstance: instance,
                lpszClassName: class,
                ..Default::default()
            };
            unsafe { RegisterClassW(&wc) };
            let hwnd = match unsafe {
                CreateWindowExW(
                    Default::default(),
                    class,
                    w!("Ashborn Dictation History"),
                    WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME,
                    220,
                    180,
                    560,
                    420,
                    None,
                    None,
                    Some(instance),
                    None,
                )
            } {
                Ok(h) => h,
                Err(_) => {
                    if let Ok(mut g) = PICKER_OPEN.get_or_init(|| Mutex::new(false)).lock() {
                        *g = false;
                    }
                    return;
                }
            };
            let font = unsafe {
                CreateFontW(
                    -14,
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
                )
            };
            let mk = |cls: PCWSTR, text: &str, style: u32, id: i32| unsafe {
                let wt = wide(text);
                let h = CreateWindowExW(
                    Default::default(),
                    cls,
                    PCWSTR(wt.as_ptr()),
                    windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | style),
                    0,
                    0,
                    10,
                    10,
                    Some(hwnd),
                    Some(windows::Win32::UI::WindowsAndMessaging::HMENU(id as isize as *mut _)),
                    Some(instance),
                    None,
                )
                .unwrap_or_default();
                SendMessageW(h, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
                h
            };
            let search = mk(w!("EDIT"), "", WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL, ID_SEARCH);
            let cue = wide("Search dictations by text or app...");
            unsafe {
                SendMessageW(
                    search,
                    EM_SETCUEBANNER,
                    Some(WPARAM(1)),
                    Some(LPARAM(cue.as_ptr() as isize)),
                );
            }
            let list = mk(
                w!("LISTBOX"),
                "",
                WS_BORDER.0 | WS_VSCROLL.0 | WS_TABSTOP.0 | LBS_NOTIFY as u32,
                ID_LIST,
            );
            let copy_btn = mk(w!("BUTTON"), "Copy", WS_TABSTOP.0, ID_COPY);
            let insert_btn = mk(w!("BUTTON"), "Insert", WS_TABSTOP.0, ID_INSERT);
            let delete_btn = mk(w!("BUTTON"), "Delete", WS_TABSTOP.0, ID_DELETE);
            let close_btn = mk(w!("BUTTON"), "Close", WS_TABSTOP.0, ID_CLOSE);

            let mut state = Box::new(PickerState {
                owner: HWND(owner_raw as *mut _),
                search,
                list,
                copy_btn,
                insert_btn,
                delete_btn,
                close_btn,
                font,
                all: captions::load_dictations(200),
                filtered: Vec::new(),
                on_copy: Box::new(on_copy),
                on_insert: Box::new(on_insert),
            });
            populate(&mut state);
            layout_picker(hwnd, &state);
            unsafe {
                SetWindowLongPtrW(
                    hwnd,
                    windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                    Box::into_raw(state) as isize,
                );
                let _ = ShowWindow(hwnd, SW_SHOW);
                let _ = SetFocus(Some(search));
            }
            let mut msg = MSG::default();
            while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        });
}
