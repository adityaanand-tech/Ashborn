//! Real Windows launcher for `open "..."` commands: handles URLs, bare domains,
//! `"<site> in <browser>"`, known folders, running-window focus, App Paths
//! registry lookups, Start Menu shortcuts, and `ShellExecuteW` fallback.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{SW_RESTORE, ShowWindow};

use super::probe;

const HKEY_CURRENT_USER: isize = 0x8000_0001u32 as i32 as isize;
const HKEY_LOCAL_MACHINE: isize = 0x8000_0002u32 as i32 as isize;
const KEY_READ: u32 = 0x20019;

#[link(name = "shell32")]
unsafe extern "system" {
    fn ShellExecuteW(
        hwnd: HWND,
        lp_operation: *const u16,
        lp_file: *const u16,
        lp_parameters: *const u16,
        lp_directory: *const u16,
        n_show_cmd: i32,
    ) -> isize;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn SetForegroundWindow(hwnd: HWND) -> i32;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn RegOpenKeyExW(hkey: isize, sub_key: *const u16, options: u32, sam_desired: u32, phk_result: *mut isize) -> i32;
    fn RegQueryValueExW(
        hkey: isize,
        value_name: *const u16,
        reserved: *mut u32,
        lp_type: *mut u32,
        lp_data: *mut u8,
        lpcb_data: *mut u32,
    ) -> i32;
    fn RegCloseKey(hkey: isize) -> i32;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenTarget {
    Url(String),
    UrlInApp { url: String, app: String },
    Folder(String),
    App(String),
}

fn known_site_url(name: &str) -> Option<&'static str> {
    match name.trim().to_ascii_lowercase().as_str() {
        "youtube" => Some("https://www.youtube.com"),
        "google" => Some("https://www.google.com"),
        "gmail" => Some("https://mail.google.com"),
        "github" => Some("https://github.com"),
        "reddit" => Some("https://www.reddit.com"),
        "twitter" | "x" => Some("https://x.com"),
        "chatgpt" => Some("https://chatgpt.com"),
        "whatsapp web" => Some("https://web.whatsapp.com"),
        _ => None,
    }
}

fn known_app_exe(name: &str) -> Option<&'static str> {
    match name.trim().to_ascii_lowercase().trim_end_matches(".exe") {
        "brave" | "brave browser" => Some("brave.exe"),
        "chrome" | "google chrome" => Some("chrome.exe"),
        "edge" | "microsoft edge" | "msedge" => Some("msedge.exe"),
        "firefox" | "mozilla firefox" => Some("firefox.exe"),
        "notepad" => Some("notepad.exe"),
        "calc" | "calculator" => Some("calc.exe"),
        "explorer" | "file explorer" | "files" => Some("explorer.exe"),
        "terminal" | "windows terminal" | "wt" => Some("wt.exe"),
        "powershell" | "pwsh" => Some("powershell.exe"),
        "cmd" | "command prompt" => Some("cmd.exe"),
        "vscode" | "vs code" | "code" | "visual studio code" => Some("code.exe"),
        "paint" => Some("mspaint.exe"),
        "task manager" | "taskmgr" => Some("taskmgr.exe"),
        "settings" => Some("ms-settings:"),
        "discord" => Some("Discord.exe"),
        "spotify" => Some("Spotify.exe"),
        _ => None,
    }
}

fn is_bare_domain(s: &str) -> bool {
    let trimmed = s.trim().trim_end_matches('.');
    if trimmed.contains(' ') || !trimmed.contains('.') {
        return false;
    }
    let host = trimmed.split('/').next().unwrap_or(trimmed);
    let tld = host.rsplit('.').next().unwrap_or("");
    (2..=12).contains(&tld.len())
        && tld.bytes().all(|b| b.is_ascii_alphabetic())
        && !tld.eq_ignore_ascii_case("exe")
        && !tld.eq_ignore_ascii_case("lnk")
        && !tld.eq_ignore_ascii_case("txt")
}

/// Pure classifier mapping an `open "..."` argument to URL, URL-in-browser, folder, or app.
pub fn classify(raw: &str) -> OpenTarget {
    let s = raw.trim().trim_matches('"').trim();
    let lower = s.to_ascii_lowercase();

    // Known user folders
    match lower.as_str() {
        "downloads" | "download" | "downloads folder" => return OpenTarget::Folder("Downloads".into()),
        "documents" | "document" | "documents folder" => return OpenTarget::Folder("Documents".into()),
        "desktop" | "desktop folder" => return OpenTarget::Folder("Desktop".into()),
        "pictures" | "photos" => return OpenTarget::Folder("Pictures".into()),
        "music" => return OpenTarget::Folder("Music".into()),
        "videos" => return OpenTarget::Folder("Videos".into()),
        "home" => return OpenTarget::Folder(String::new()),
        _ => {}
    }

    // Direct URLs / schemes
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:") {
        return OpenTarget::Url(s.to_string());
    }

    // "<site> in <browser>" (e.g. "youtube in brave", "github.com in chrome")
    if let Some((left, right)) = lower.split_once(" in ") {
        let l = left.trim();
        let r = right.trim();
        let maybe_url = known_site_url(l)
            .map(str::to_string)
            .or_else(|| is_bare_domain(l).then(|| format!("https://{}", l.trim_end_matches('.'))));
        if let Some(url) = maybe_url
            && !r.is_empty()
        {
            return OpenTarget::UrlInApp {
                url,
                app: r.to_string(),
            };
        }
    }

    if let Some(url) = known_site_url(s) {
        return OpenTarget::Url(url.to_string());
    }
    if is_bare_domain(s) {
        return OpenTarget::Url(format!("https://{}", s.trim_end_matches('.')));
    }
    OpenTarget::App(s.to_string())
}

fn query_app_path(exe_name: &str) -> Option<PathBuf> {
    let subkey = format!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\App Paths\\{exe_name}");
    let subkey_w = wide(&subkey);
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let mut hkey: isize = 0;
        let rc = unsafe { RegOpenKeyExW(root, subkey_w.as_ptr(), 0, KEY_READ, &mut hkey) };
        if rc != 0 {
            continue;
        }
        let mut buf = vec![0u16; 512];
        let mut bytes = (buf.len() * 2) as u32;
        let mut ty = 0u32;
        let rc2 = unsafe {
            RegQueryValueExW(
                hkey,
                std::ptr::null(),
                std::ptr::null_mut(),
                &mut ty,
                buf.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        if rc2 == 0 && bytes >= 2 {
            let chars = (bytes as usize / 2).saturating_sub(1);
            let s = String::from_utf16_lossy(&buf[..chars])
                .trim_matches(['\0', '"', ' '])
                .to_string();
            let p = PathBuf::from(&s);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn find_start_menu_shortcut(name: &str) -> Option<PathBuf> {
    let needle = name.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return None;
    }
    let mut dirs = Vec::new();
    if let Some(pd) = std::env::var_os("ProgramData") {
        dirs.push(PathBuf::from(pd).join("Microsoft\\Windows\\Start Menu\\Programs"));
    }
    if let Some(ad) = std::env::var_os("APPDATA") {
        dirs.push(PathBuf::from(ad).join("Microsoft\\Windows\\Start Menu\\Programs"));
    }
    let mut fallback = None;
    for dir in dirs {
        scan_shortcuts(&dir, &needle, 3, &mut fallback);
        if fallback.as_ref().is_some_and(|(exact, _)| *exact) {
            break;
        }
    }
    fallback.map(|(_, p)| p)
}

fn scan_shortcuts(dir: &Path, needle: &str, depth: usize, best: &mut Option<(bool, PathBuf)>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            scan_shortcuts(&path, needle, depth - 1, best);
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
        {
            let lower = stem.to_ascii_lowercase();
            if lower == needle {
                *best = Some((true, path));
                return;
            }
            if best.is_none() && lower.contains(needle) {
                *best = Some((false, path));
            }
        }
    }
}

fn focus_running_app(name: &str) -> bool {
    let want = Path::new(name.trim().trim_matches('"'))
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(name)
        .trim()
        .to_ascii_lowercase();
    if want.is_empty() {
        return false;
    }
    for rw in probe::raw_windows() {
        let matched = probe::image_path(rw.pid)
            .and_then(|p| Path::new(&p).file_stem().and_then(|s| s.to_str()).map(str::to_string))
            .is_some_and(|stem| stem.eq_ignore_ascii_case(&want));
        if matched {
            let h = probe::hwnd(rw.hwnd);
            unsafe {
                let _ = ShowWindow(h, SW_RESTORE);
                let _ = SetForegroundWindow(h);
            }
            return true;
        }
    }
    false
}

fn shell_open(file: &str, params: Option<&str>) -> Result<(), String> {
    let op = wide("open");
    let f = wide(file);
    let p_buf = params.map(wide);
    let p_ptr = p_buf.as_ref().map_or(std::ptr::null(), |b| b.as_ptr());
    let rc = unsafe { ShellExecuteW(HWND::default(), op.as_ptr(), f.as_ptr(), p_ptr, std::ptr::null(), 1) };
    if rc > 32 {
        Ok(())
    } else {
        Err(format!("Windows could not open \"{file}\" (ShellExecute code {rc})"))
    }
}

fn resolve_exe(app: &str) -> String {
    let mapped = known_app_exe(app).unwrap_or(app);
    if mapped.ends_with(':') {
        return mapped.to_string();
    }
    let exe_name = if mapped.to_ascii_lowercase().ends_with(".exe") {
        mapped.to_string()
    } else {
        format!("{mapped}.exe")
    };
    if let Some(p) = query_app_path(&exe_name) {
        return p.to_string_lossy().into_owned();
    }
    mapped.to_string()
}

fn is_allowed_browser_exe(exe: &str) -> bool {
    matches!(
        exe.to_ascii_lowercase().as_str(),
        "brave.exe" | "chrome.exe" | "msedge.exe" | "firefox.exe"
    )
}

/// Block dangerous URI schemes, UNC network paths, control chars, and executable scripts
/// so prompt-injected `open "..."` lines cannot launch arbitrary remote or scripted payloads.
pub fn is_refused_open_target(raw: &str) -> Option<&'static str> {
    let s = raw.trim().trim_matches('"').trim();
    if s.is_empty() {
        return Some("empty target");
    }
    if s.chars().any(|c| matches!(c, '\0' | '\r' | '\n')) {
        return Some("control character in target");
    }
    if s.starts_with("\\\\") || s.starts_with("//") {
        return Some("network UNC path is refused");
    }
    let lower = s.to_ascii_lowercase();
    for scheme in [
        "javascript:",
        "vbscript:",
        "jscript:",
        "data:",
        "file:",
        "ms-msdt:",
        "search-ms:",
        "shell:",
        "ms-officecmd:",
        "reg:",
        "ms-appinstaller:",
        "ldap:",
        "ftp:",
    ] {
        if lower.starts_with(scheme) {
            return Some("unsafe URI scheme is refused");
        }
    }
    for ext in [
        ".bat", ".cmd", ".ps1", ".psm1", ".vbs", ".vbe", ".js", ".jse", ".wsf", ".wsh", ".hta", ".scr", ".pif", ".reg",
        ".msi", ".msp",
    ] {
        if lower.ends_with(ext) {
            return Some("script or installer file is refused");
        }
    }
    None
}

/// Execute an `open "..."` command on Windows.
pub fn open(raw: &str) -> Result<&'static str, String> {
    if let Some(reason) = is_refused_open_target(raw) {
        return Err(format!("refused to open \"{raw}\": {reason}"));
    }
    match classify(raw) {
        OpenTarget::Url(url) => {
            if let Some(reason) = is_refused_open_target(&url) {
                return Err(format!("refused to open URL: {reason}"));
            }
            shell_open(&url, None)?;
            Ok("url")
        }
        OpenTarget::UrlInApp { url, app } => {
            if let Some(reason) = is_refused_open_target(&url) {
                return Err(format!("refused to open URL: {reason}"));
            }
            // Only pass a URL as a CLI argument to known web browsers.
            if let Some(browser_exe) = known_app_exe(&app).filter(|e| is_allowed_browser_exe(e)) {
                let exe = query_app_path(browser_exe)
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|| browser_exe.to_string());
                if shell_open(&exe, Some(&url)).is_ok() {
                    return Ok("url-in-app");
                }
            }
            // Fall back to default browser if the requested browser binary isn't known/installed.
            shell_open(&url, None)?;
            Ok("url")
        }
        OpenTarget::Folder(rel) => {
            let home = std::env::var_os("USERPROFILE").ok_or("USERPROFILE is not set")?;
            let path = if rel.is_empty() {
                PathBuf::from(home)
            } else {
                PathBuf::from(home).join(rel)
            };
            shell_open(&path.to_string_lossy(), None)?;
            Ok("folder")
        }
        OpenTarget::App(app) => {
            let exe_or_uri = resolve_exe(&app);
            if focus_running_app(&exe_or_uri) || focus_running_app(&app) {
                return Ok("app-focus");
            }
            if shell_open(&exe_or_uri, None).is_ok() {
                return Ok("app");
            }
            if let Some(lnk) = find_start_menu_shortcut(&app) {
                shell_open(&lnk.to_string_lossy(), None)?;
                return Ok("app-shortcut");
            }
            Err(format!("Could not find app or file \"{app}\""))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_urls_domains_site_in_browser_folders_and_apps() {
        assert_eq!(
            classify("https://youtube.com"),
            OpenTarget::Url("https://youtube.com".into())
        );
        assert_eq!(classify("youtube"), OpenTarget::Url("https://www.youtube.com".into()));
        assert_eq!(
            classify("github.com/adityaanand-tech/Ashborn"),
            OpenTarget::Url("https://github.com/adityaanand-tech/Ashborn".into())
        );
        assert_eq!(
            classify("youtube in brave"),
            OpenTarget::UrlInApp {
                url: "https://www.youtube.com".into(),
                app: "brave".into(),
            }
        );
        assert_eq!(classify("Downloads"), OpenTarget::Folder("Downloads".into()));
        assert_eq!(classify("Brave"), OpenTarget::App("Brave".into()));
        assert_eq!(known_app_exe("edge"), Some("msedge.exe"));
        assert_eq!(known_app_exe("VS Code"), Some("code.exe"));
    }

    #[test]
    fn refuses_unsafe_schemes_unc_paths_control_chars_and_scripts() {
        for bad in [
            "javascript:alert(1)",
            "vbscript:msgbox(1)",
            "data:text/html,<h1>x</h1>",
            "file:///C:/Windows/System32/cmd.exe",
            "ms-msdt:/id PCWDiagnostic",
            "search-ms:query=foo",
            "\\\\evil-server\\share\\payload.exe",
            "C:\\temp\\run.ps1",
            "C:\\temp\\drop.bat",
            "evil.hta",
            "notepad\r\ncalc",
        ] {
            assert!(is_refused_open_target(bad).is_some(), "expected refusal for {bad:?}");
        }
        for ok in [
            "https://www.youtube.com",
            "youtube in brave",
            "notepad",
            "Downloads",
            "VS Code",
        ] {
            assert!(is_refused_open_target(ok).is_none(), "expected allow for {ok:?}");
        }
    }
}
