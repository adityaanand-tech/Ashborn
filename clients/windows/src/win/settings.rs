//! Persistent Ashborn user settings, recent task history, and DPAPI-encrypted
//! API keys stored under `%LOCALAPPDATA%\Ashborn\settings.json`.

use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};

const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;
const MAX_RECENT: usize = 8;

#[repr(C)]
struct DataBlob {
    cb_data: u32,
    pb_data: *mut u8,
}

#[link(name = "crypt32")]
unsafe extern "system" {
    fn CryptProtectData(
        data_in: *const DataBlob,
        data_descr: *const u16,
        optional_entropy: *const DataBlob,
        reserved: *mut c_void,
        prompt_struct: *mut c_void,
        flags: u32,
        data_out: *mut DataBlob,
    ) -> i32;
    fn CryptUnprotectData(
        data_in: *const DataBlob,
        data_descr: *mut *mut u16,
        optional_entropy: *const DataBlob,
        reserved: *mut c_void,
        prompt_struct: *mut c_void,
        flags: u32,
        data_out: *mut DataBlob,
    ) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LocalFree(hmem: *mut c_void) -> *mut c_void;
}

const HKEY_CURRENT_USER: isize = 0x8000_0001u32 as i32 as isize;
const KEY_SET_VALUE: u32 = 0x0002;
const REG_SZ: u32 = 1;

#[link(name = "advapi32")]
unsafe extern "system" {
    fn RegOpenKeyExW(hkey: isize, sub_key: *const u16, options: u32, sam_desired: u32, phk_result: *mut isize) -> i32;
    fn RegSetValueExW(
        hkey: isize,
        value_name: *const u16,
        reserved: u32,
        dw_type: u32,
        data: *const u8,
        cb_data: u32,
    ) -> i32;
    fn RegDeleteValueW(hkey: isize, value_name: *const u16) -> i32;
    fn RegCloseKey(hkey: isize) -> i32;
}

/// Overwrite a secret string's backing bytes with zeros before dropping/clearing it.
pub fn zeroize_string(s: &mut String) {
    // SAFETY: clearing bytes to 0 keeps valid UTF-8, and `.clear()` resets length to 0.
    unsafe {
        let bytes = s.as_bytes_mut();
        for b in bytes.iter_mut() {
            std::ptr::write_volatile(b, 0);
        }
    }
    s.clear();
}

/// Enable or disable running Ashborn at Windows user login (`HKCU\...\Run\Ashborn`).
pub fn set_launch_at_login(enabled: bool, exe: &Path) -> Result<(), String> {
    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Run"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let name: Vec<u16> = "Ashborn".encode_utf16().chain(Some(0)).collect();
    let mut hkey: isize = 0;
    let rc = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_SET_VALUE, &mut hkey) };
    if rc != 0 {
        return Err(format!("RegOpenKeyExW failed ({rc})"));
    }
    let result = if enabled {
        let cmd = format!("\"{}\"", exe.display());
        let wide: Vec<u16> = cmd.encode_utf16().chain(Some(0)).collect();
        let rc2 = unsafe {
            RegSetValueExW(
                hkey,
                name.as_ptr(),
                0,
                REG_SZ,
                wide.as_ptr().cast(),
                (wide.len() * 2) as u32,
            )
        };
        if rc2 == 0 {
            Ok(())
        } else {
            Err(format!("RegSetValueExW failed ({rc2})"))
        }
    } else {
        let rc2 = unsafe { RegDeleteValueW(hkey, name.as_ptr()) };
        if rc2 == 0 || rc2 == 2
        /* ERROR_FILE_NOT_FOUND */
        {
            Ok(())
        } else {
            Err(format!("RegDeleteValueW failed ({rc2})"))
        }
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    result
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecentTask {
    pub title: String,
    pub landed: bool,
    pub duration_s: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub provider_spec: String,
    pub stt_spec: String,
    pub mode_idx: usize,
    pub app: String,
    pub always_on_top: bool,
    pub drive_consented: bool,
    pub muted: bool,
    pub auto_stop_mic: bool,
    pub confirmations: bool,
    pub live_captions: bool,
    pub launch_at_login: bool,
    pub onboarding_done: bool,
    pub hotkey_idx: usize,
    pub keys: Vec<(String, String)>,
    pub app_notes: Vec<(String, String)>,
    pub recent: Vec<RecentTask>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            provider_spec: String::new(),
            stt_spec: String::new(),
            mode_idx: 0,
            app: String::new(),
            always_on_top: true,
            drive_consented: false,
            muted: false,
            auto_stop_mic: true,
            confirmations: false,
            live_captions: true,
            launch_at_login: false,
            onboarding_done: false,
            hotkey_idx: 0,
            keys: Vec::new(),
            app_notes: Vec::new(),
            recent: Vec::new(),
        }
    }
}

impl Settings {
    pub fn key_for(&self, env_name: &str) -> Option<&str> {
        self.keys.iter().find(|(k, _)| k == env_name).map(|(_, v)| v.as_str())
    }

    pub fn set_key(&mut self, env_name: &str, value: &str) {
        let trimmed = value.trim();
        self.keys.retain(|(k, _)| k != env_name);
        if !trimmed.is_empty() {
            self.keys.push((env_name.to_string(), trimmed.to_string()));
        }
    }

    pub fn note_for(&self, app_name: &str) -> Option<&str> {
        let key = app_name.trim().to_ascii_lowercase();
        self.app_notes.iter().find(|(a, _)| a == &key).map(|(_, n)| n.as_str())
    }

    pub fn set_note(&mut self, app_name: &str, note: &str) {
        let key = app_name.trim().to_ascii_lowercase();
        if key.is_empty() {
            return;
        }
        self.app_notes.retain(|(a, _)| a != &key);
        let clean = note.trim();
        if !clean.is_empty() {
            self.app_notes.push((key, clean.to_string()));
        }
    }

    pub fn push_recent(&mut self, title: String, landed: bool, duration_s: u64) {
        let clean: String = title.split_whitespace().collect::<Vec<_>>().join(" ");
        if clean.is_empty() {
            return;
        }
        self.recent.insert(
            0,
            RecentTask {
                title: clean,
                landed,
                duration_s,
            },
        );
        self.recent.truncate(MAX_RECENT);
    }
}

pub fn provider_env_key(provider_spec: &str) -> Option<&'static str> {
    let prefix = provider_spec.split(':').next().unwrap_or("").trim();
    match prefix {
        "openai" => Some("OPENAI_API_KEY"),
        "gemini" => Some("GEMINI_API_KEY"),
        "anthropic" => Some("ANTHROPIC_API_KEY"),
        "groq" => Some("GROQ_API_KEY"),
        "deepseek" => Some("DEEPSEEK_API_KEY"),
        "openrouter" => Some("OPENROUTER_API_KEY"),
        _ => None,
    }
}

pub fn settings_path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|base| PathBuf::from(base).join("Ashborn").join("settings.json"))
}

pub fn load() -> Settings {
    settings_path().and_then(|p| load_from(&p).ok()).unwrap_or_default()
}

pub fn save(s: &Settings) -> Result<(), String> {
    let Some(path) = settings_path() else {
        return Err("LOCALAPPDATA is not set".into());
    };
    save_to(&path, s)
}

pub fn dpapi_encrypt(plain: &[u8]) -> Result<Vec<u8>, String> {
    let mut in_buf = plain.to_vec();
    let in_blob = DataBlob {
        cb_data: in_buf.len().min(u32::MAX as usize) as u32,
        pb_data: if in_buf.is_empty() {
            std::ptr::null_mut()
        } else {
            in_buf.as_mut_ptr()
        },
    };
    let mut out_blob = DataBlob {
        cb_data: 0,
        pb_data: std::ptr::null_mut(),
    };
    let ok = unsafe {
        CryptProtectData(
            &in_blob,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 || out_blob.pb_data.is_null() {
        return Err("CryptProtectData failed".into());
    }
    let slice = unsafe { std::slice::from_raw_parts(out_blob.pb_data, out_blob.cb_data as usize) };
    let result = slice.to_vec();
    unsafe {
        let _ = LocalFree(out_blob.pb_data.cast());
    }
    Ok(result)
}

pub fn dpapi_decrypt(cipher: &[u8]) -> Result<Vec<u8>, String> {
    let mut in_buf = cipher.to_vec();
    let in_blob = DataBlob {
        cb_data: in_buf.len().min(u32::MAX as usize) as u32,
        pb_data: if in_buf.is_empty() {
            std::ptr::null_mut()
        } else {
            in_buf.as_mut_ptr()
        },
    };
    let mut out_blob = DataBlob {
        cb_data: 0,
        pb_data: std::ptr::null_mut(),
    };
    let ok = unsafe {
        CryptUnprotectData(
            &in_blob,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 || out_blob.pb_data.is_null() {
        return Err("CryptUnprotectData failed".into());
    }
    let slice = unsafe { std::slice::from_raw_parts(out_blob.pb_data, out_blob.cb_data as usize) };
    let result = slice.to_vec();
    unsafe {
        let _ = LocalFree(out_blob.pb_data.cast());
    }
    Ok(result)
}

pub fn save_to(path: &Path, s: &Settings) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create settings dir: {e}"))?;
    }
    let mut out = String::from("{\n");
    out.push_str(&format!("  \"provider_spec\": {},\n", json_str(&s.provider_spec)));
    out.push_str(&format!("  \"stt_spec\": {},\n", json_str(&s.stt_spec)));
    out.push_str(&format!("  \"mode_idx\": {},\n", s.mode_idx.min(3)));
    out.push_str(&format!("  \"app\": {},\n", json_str(&s.app)));
    out.push_str(&format!("  \"always_on_top\": {},\n", s.always_on_top));
    out.push_str(&format!("  \"drive_consented\": {},\n", s.drive_consented));
    out.push_str(&format!("  \"muted\": {},\n", s.muted));
    out.push_str(&format!("  \"auto_stop_mic\": {},\n", s.auto_stop_mic));
    out.push_str(&format!("  \"confirmations\": {},\n", s.confirmations));
    out.push_str(&format!("  \"live_captions\": {},\n", s.live_captions));
    out.push_str(&format!("  \"launch_at_login\": {},\n", s.launch_at_login));
    out.push_str(&format!("  \"onboarding_done\": {},\n", s.onboarding_done));
    out.push_str(&format!("  \"hotkey_idx\": {},\n", s.hotkey_idx.min(2)));

    out.push_str("  \"app_notes\": {");
    if !s.app_notes.is_empty() {
        out.push('\n');
        for (i, (app, note)) in s.app_notes.iter().enumerate() {
            let comma = if i + 1 < s.app_notes.len() { "," } else { "" };
            out.push_str(&format!("    {}: {}{}\n", json_str(app), json_str(note), comma));
        }
        out.push_str("  ");
    }
    out.push_str("},\n");

    out.push_str("  \"keys\": {");
    if !s.keys.is_empty() {
        out.push('\n');
        let mut first = true;
        for (env_name, secret) in &s.keys {
            if secret.trim().is_empty() {
                continue;
            }
            let enc = dpapi_encrypt(secret.as_bytes())?;
            let encoded = format!("dpapi:{}", b64_encode(&enc));
            if !first {
                out.push_str(",\n");
            }
            first = false;
            out.push_str(&format!("    {}: {}", json_str(env_name), json_str(&encoded)));
        }
        out.push_str("\n  ");
    }
    out.push_str("},\n");

    out.push_str("  \"recent\": [");
    if !s.recent.is_empty() {
        out.push('\n');
        for (i, r) in s.recent.iter().take(MAX_RECENT).enumerate() {
            let comma = if i + 1 < s.recent.len().min(MAX_RECENT) {
                ","
            } else {
                ""
            };
            out.push_str(&format!(
                "    {{\"title\": {}, \"landed\": {}, \"duration_s\": {}}}{}\n",
                json_str(&r.title),
                r.landed,
                r.duration_s,
                comma
            ));
        }
        out.push_str("  ");
    }
    out.push_str("]\n}\n");

    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, out.as_bytes()).map_err(|e| format!("write settings tmp: {e}"))?;
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&tmp, path).map_err(|e| format!("commit settings: {e}"))
}

pub fn load_from(path: &Path) -> Result<Settings, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("read settings: {e}"))?;
    let mut s = Settings::default();
    let mut p = JsonParser::new(&raw);
    p.expect_char('{')?;
    p.skip_ws();
    if p.peek() == Some('}') {
        return Ok(s);
    }
    loop {
        let key = p.parse_string()?;
        p.expect_char(':')?;
        match key.as_str() {
            "provider_spec" => s.provider_spec = p.parse_string()?,
            "stt_spec" => s.stt_spec = p.parse_string()?,
            "mode_idx" => s.mode_idx = (p.parse_u64()? as usize).min(3),
            "app" => s.app = p.parse_string()?,
            "always_on_top" => s.always_on_top = p.parse_bool()?,
            "drive_consented" => s.drive_consented = p.parse_bool()?,
            "muted" => s.muted = p.parse_bool()?,
            "auto_stop_mic" => s.auto_stop_mic = p.parse_bool()?,
            "confirmations" => s.confirmations = p.parse_bool()?,
            "live_captions" => s.live_captions = p.parse_bool()?,
            "launch_at_login" => s.launch_at_login = p.parse_bool()?,
            "onboarding_done" => s.onboarding_done = p.parse_bool()?,
            "hotkey_idx" => s.hotkey_idx = (p.parse_u64()? as usize).min(2),
            "app_notes" => {
                p.expect_char('{')?;
                p.skip_ws();
                if p.peek() != Some('}') {
                    loop {
                        let a = p.parse_string()?;
                        p.expect_char(':')?;
                        let n = p.parse_string()?;
                        s.set_note(&a, &n);
                        p.skip_ws();
                        if p.consume_char(',') {
                            continue;
                        }
                        break;
                    }
                }
                p.expect_char('}')?;
            }
            "keys" => {
                p.expect_char('{')?;
                p.skip_ws();
                if p.peek() != Some('}') {
                    loop {
                        let k = p.parse_string()?;
                        p.expect_char(':')?;
                        let val = p.parse_string()?;
                        if let Some(b64) = val.strip_prefix("dpapi:") {
                            if let Ok(cipher) = b64_decode(b64) {
                                if let Ok(plain) = dpapi_decrypt(&cipher) {
                                    if let Ok(text) = String::from_utf8(plain) {
                                        s.set_key(&k, &text);
                                    }
                                }
                            }
                        }
                        p.skip_ws();
                        if p.consume_char(',') {
                            continue;
                        }
                        break;
                    }
                }
                p.expect_char('}')?;
            }
            "recent" => {
                p.expect_char('[')?;
                p.skip_ws();
                if p.peek() != Some(']') {
                    loop {
                        p.expect_char('{')?;
                        let mut title = String::new();
                        let mut landed = false;
                        let mut duration_s = 0;
                        p.skip_ws();
                        if p.peek() != Some('}') {
                            loop {
                                let rk = p.parse_string()?;
                                p.expect_char(':')?;
                                match rk.as_str() {
                                    "title" => title = p.parse_string()?,
                                    "landed" => landed = p.parse_bool()?,
                                    "duration_s" => duration_s = p.parse_u64()?,
                                    _ => p.skip_value()?,
                                }
                                p.skip_ws();
                                if p.consume_char(',') {
                                    continue;
                                }
                                break;
                            }
                        }
                        p.expect_char('}')?;
                        if !title.is_empty() && s.recent.len() < MAX_RECENT {
                            s.recent.push(RecentTask {
                                title,
                                landed,
                                duration_s,
                            });
                        }
                        p.skip_ws();
                        if p.consume_char(',') {
                            continue;
                        }
                        break;
                    }
                }
                p.expect_char(']')?;
            }
            _ => p.skip_value()?,
        }
        p.skip_ws();
        if p.consume_char(',') {
            continue;
        }
        break;
    }
    p.expect_char('}')?;
    Ok(s)
}

fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

const B64_ALPHA: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn b64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = *chunk.get(1).unwrap_or(&0) as usize;
        let b2 = *chunk.get(2).unwrap_or(&0) as usize;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_ALPHA[(n >> 18) & 63] as char);
        out.push(B64_ALPHA[(n >> 12) & 63] as char);
        out.push(if chunk.len() > 1 {
            B64_ALPHA[(n >> 6) & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64_ALPHA[n & 63] as char
        } else {
            '='
        });
    }
    out
}

fn b64_decode(s: &str) -> Result<Vec<u8>, ()> {
    let bytes: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if bytes.len() % 4 != 0 {
        return Err(());
    }
    let val = |c: u8| -> Result<u8, ()> {
        match c {
            b'A'..=b'Z' => Ok(c - b'A'),
            b'a'..=b'z' => Ok(c - b'a' + 26),
            b'0'..=b'9' => Ok(c - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err(()),
        }
    };
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    for chunk in bytes.chunks_exact(4) {
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3])?;
                out.push((c << 6) | d);
            }
        }
    }
    Ok(out)
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(s: &'a str) -> Self {
        Self {
            bytes: s.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&mut self) -> Option<char> {
        self.skip_ws();
        self.bytes.get(self.pos).map(|&b| b as char)
    }

    fn consume_char(&mut self, expected: char) -> bool {
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&(expected as u8)) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect_char(&mut self, expected: char) -> Result<(), String> {
        if self.consume_char(expected) {
            Ok(())
        } else {
            Err(format!("expected '{expected}' at byte {}", self.pos))
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.expect_char('"')?;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            if b == b'"' {
                return Ok(out);
            }
            if b == b'\\' {
                let esc = *self
                    .bytes
                    .get(self.pos)
                    .ok_or_else(|| "unterminated escape".to_string())?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let hex = std::str::from_utf8(
                            self.bytes
                                .get(self.pos..self.pos + 4)
                                .ok_or_else(|| "short \\u escape".to_string())?,
                        )
                        .map_err(|_| "bad \\u escape".to_string())?;
                        self.pos += 4;
                        let code = u32::from_str_radix(hex, 16).map_err(|_| "invalid \\u hex".to_string())?;
                        if let Some(ch) = char::from_u32(code) {
                            out.push(ch);
                        }
                    }
                    _ => return Err(format!("unknown escape \\{}", esc as char)),
                }
            } else {
                // Re-read multi-byte UTF-8 slice cleanly.
                let start = self.pos - 1;
                while self.pos < self.bytes.len() && (self.bytes[self.pos] & 0xC0) == 0x80 {
                    self.pos += 1;
                }
                let s = std::str::from_utf8(&self.bytes[start..self.pos])
                    .map_err(|_| "invalid utf-8 in settings".to_string())?;
                out.push_str(s);
            }
        }
        Err("unterminated JSON string".into())
    }

    fn parse_bool(&mut self) -> Result<bool, String> {
        self.skip_ws();
        if self.bytes[self.pos..].starts_with(b"true") {
            self.pos += 4;
            Ok(true)
        } else if self.bytes[self.pos..].starts_with(b"false") {
            self.pos += 5;
            Ok(false)
        } else {
            Err("expected bool".into())
        }
    }

    fn parse_u64(&mut self) -> Result<u64, String> {
        self.skip_ws();
        let start = self.pos;
        while self.bytes.get(self.pos).is_some_and(|b| b.is_ascii_digit()) {
            self.pos += 1;
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| "bad int")?;
        s.parse::<u64>().map_err(|_| format!("invalid integer {s:?}"))
    }

    fn skip_value(&mut self) -> Result<(), String> {
        match self.peek() {
            Some('"') => {
                let _ = self.parse_string()?;
                Ok(())
            }
            Some('{') => {
                self.pos += 1;
                if self.peek() != Some('}') {
                    loop {
                        let _ = self.parse_string()?;
                        self.expect_char(':')?;
                        self.skip_value()?;
                        if !self.consume_char(',') {
                            break;
                        }
                    }
                }
                self.expect_char('}')
            }
            Some('[') => {
                self.pos += 1;
                if self.peek() != Some(']') {
                    loop {
                        self.skip_value()?;
                        if !self.consume_char(',') {
                            break;
                        }
                    }
                }
                self.expect_char(']')
            }
            Some('t' | 'f') => self.parse_bool().map(|_| ()),
            Some('n') if self.bytes[self.pos..].starts_with(b"null") => {
                self.pos += 4;
                Ok(())
            }
            _ => {
                let start = self.pos;
                while self
                    .bytes
                    .get(self.pos)
                    .is_some_and(|b| b.is_ascii_digit() || matches!(b, b'-' | b'.' | b'e' | b'E' | b'+'))
                {
                    self.pos += 1;
                }
                if self.pos == start {
                    Err(format!("unexpected JSON token at byte {}", self.pos))
                } else {
                    Ok(())
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_and_settings_file_roundtrip() {
        let dir = std::env::temp_dir().join(format!("ashborn_settings_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("settings.json");

        let mut s = Settings {
            provider_spec: "openai:gpt-6-luna".into(),
            stt_spec: "windows-speech".into(),
            mode_idx: 2,
            app: "notepad".into(),
            always_on_top: false,
            drive_consented: true,
            muted: true,
            auto_stop_mic: false,
            confirmations: false,
            live_captions: false,
            launch_at_login: true,
            onboarding_done: true,
            hotkey_idx: 1,
            keys: Vec::new(),
            app_notes: Vec::new(),
            recent: Vec::new(),
        };
        s.set_key("OPENAI_API_KEY", "sk-secret-\"quoted\"\\test");
        s.set_note("Notepad", "Use Ctrl+S before closing");
        s.push_recent("First task\nwith spaces".into(), true, 14);
        s.push_recent("Second task".into(), false, 4);

        save_to(&path, &s).unwrap();
        let disk_raw = fs::read_to_string(&path).unwrap();
        assert!(!disk_raw.contains("sk-secret"));
        assert!(disk_raw.contains("dpapi:"));

        let loaded = load_from(&path).unwrap();
        assert_eq!(loaded.provider_spec, s.provider_spec);
        assert_eq!(loaded.stt_spec, "windows-speech");
        assert_eq!(loaded.mode_idx, 2);
        assert_eq!(loaded.app, "notepad");
        assert!(!loaded.always_on_top);
        assert!(loaded.drive_consented);
        assert!(loaded.muted);
        assert!(!loaded.auto_stop_mic);
        assert!(!loaded.confirmations);
        assert!(!loaded.live_captions);
        assert!(loaded.launch_at_login);
        assert!(loaded.onboarding_done);
        assert_eq!(loaded.hotkey_idx, 1);
        assert_eq!(loaded.note_for("notepad"), Some("Use Ctrl+S before closing"));
        assert_eq!(loaded.key_for("OPENAI_API_KEY"), Some("sk-secret-\"quoted\"\\test"));
        assert_eq!(loaded.recent.len(), 2);
        assert_eq!(loaded.recent[0].title, "Second task");
        assert_eq!(loaded.recent[1].title, "First task with spaces");

        let mut secret = "super-secret".to_string();
        zeroize_string(&mut secret);
        assert!(!Settings::default().confirmations);
        assert!(secret.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn provider_env_key_maps_known_providers() {
        assert_eq!(provider_env_key("openai:gpt-6"), Some("OPENAI_API_KEY"));
        assert_eq!(provider_env_key("gemini:flash"), Some("GEMINI_API_KEY"));
        assert_eq!(provider_env_key("anthropic:claude"), Some("ANTHROPIC_API_KEY"));
        assert_eq!(provider_env_key("groq:llama"), Some("GROQ_API_KEY"));
        assert_eq!(provider_env_key("deepseek:chat"), Some("DEEPSEEK_API_KEY"));
        assert_eq!(provider_env_key("openrouter:x"), Some("OPENROUTER_API_KEY"));
        assert_eq!(provider_env_key("fake:demo"), None);
    }
}
