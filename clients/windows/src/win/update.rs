//! Lightweight GitHub Releases update checker using Windows built-in `winhttp.dll`.

use std::ffi::c_void;

const REPO_API_HOST: &str = "api.github.com";
const REPO_API_PATH: &str = "/repos/adityaanand-tech/freefall/releases/latest";
const WINHTTP_ACCESS_TYPE_DEFAULT_PROXY: u32 = 0;
const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
const INTERNET_DEFAULT_HTTPS_PORT: u16 = 443;

#[link(name = "winhttp")]
unsafe extern "system" {
    fn WinHttpOpen(
        user_agent: *const u16,
        access_type: u32,
        proxy: *const u16,
        proxy_bypass: *const u16,
        flags: u32,
    ) -> *mut c_void;
    fn WinHttpConnect(session: *mut c_void, server_name: *const u16, port: u16, reserved: u32) -> *mut c_void;
    fn WinHttpOpenRequest(
        connect: *mut c_void,
        verb: *const u16,
        object_name: *const u16,
        version: *const u16,
        referrer: *const u16,
        accept_types: *const *const u16,
        flags: u32,
    ) -> *mut c_void;
    fn WinHttpSendRequest(
        request: *mut c_void,
        headers: *const u16,
        headers_len: u32,
        optional: *mut c_void,
        optional_len: u32,
        total_len: u32,
        context: usize,
    ) -> i32;
    fn WinHttpReceiveResponse(request: *mut c_void, reserved: *mut c_void) -> i32;
    fn WinHttpQueryDataAvailable(request: *mut c_void, bytes_avail: *mut u32) -> i32;
    fn WinHttpReadData(request: *mut c_void, buffer: *mut u8, bytes_to_read: u32, bytes_read: *mut u32) -> i32;
    fn WinHttpCloseHandle(handle: *mut c_void) -> i32;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Extract `"tag_name"` and `"html_url"` from a GitHub Releases JSON payload.
pub fn parse_release_json(json: &str) -> Option<(String, String)> {
    fn find_str(src: &str, key: &str) -> Option<String> {
        let needle = format!("\"{key}\"");
        let pos = src.find(&needle)?;
        let rest = &src[pos + needle.len()..];
        let colon = rest.find(':')?;
        let after = rest[colon + 1..].trim_start();
        let inner = after.strip_prefix('"')?;
        let end = inner.find('"')?;
        Some(inner[..end].to_string())
    }
    let tag = find_str(json, "tag_name")?;
    let url = find_str(json, "html_url")
        .unwrap_or_else(|| "https://github.com/adityaanand-tech/freefall/releases/latest".into());
    Some((tag, url))
}

/// Return true if `latest` (e.g. `"v0.3.2"`) is strictly newer than `current` (e.g. `"0.3.1"`).
pub fn is_newer_version(current: &str, latest: &str) -> bool {
    let parse = |s: &str| -> (u32, u32, u32) {
        let clean = s.trim().trim_start_matches(['v', 'V']);
        let mut it = clean
            .split('.')
            .map(|p| p.split(['-', '+']).next().unwrap_or("0").parse::<u32>().unwrap_or(0));
        (it.next().unwrap_or(0), it.next().unwrap_or(0), it.next().unwrap_or(0))
    };
    parse(latest) > parse(current)
}

#[derive(Debug, Clone)]
pub enum UpdateResult {
    UpToDate { latest: String },
    Available { latest: String, url: String },
}

/// Check GitHub Releases for a newer version of Ashborn (blocking; run on a background thread).
pub fn check_latest(current_version: &str) -> Result<UpdateResult, String> {
    let ua = wide(&format!("Ashborn-Windows/{current_version}"));
    let host = wide(REPO_API_HOST);
    let path = wide(REPO_API_PATH);
    let verb = wide("GET");

    unsafe {
        let session = WinHttpOpen(
            ua.as_ptr(),
            WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
            std::ptr::null(),
            std::ptr::null(),
            0,
        );
        if session.is_null() {
            return Err("WinHttpOpen failed".into());
        }
        let conn = WinHttpConnect(session, host.as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0);
        if conn.is_null() {
            let _ = WinHttpCloseHandle(session);
            return Err("Could not connect to GitHub".into());
        }
        let req = WinHttpOpenRequest(
            conn,
            verb.as_ptr(),
            path.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        if req.is_null() {
            let _ = WinHttpCloseHandle(conn);
            let _ = WinHttpCloseHandle(session);
            return Err("WinHttpOpenRequest failed".into());
        }
        let ok_send = WinHttpSendRequest(req, std::ptr::null(), 0, std::ptr::null_mut(), 0, 0, 0);
        let ok_recv = if ok_send != 0 {
            WinHttpReceiveResponse(req, std::ptr::null_mut())
        } else {
            0
        };
        let mut body = Vec::new();
        if ok_recv != 0 {
            loop {
                let mut avail: u32 = 0;
                if WinHttpQueryDataAvailable(req, &mut avail) == 0 || avail == 0 {
                    break;
                }
                let mut chunk = vec![0u8; avail.min(16_384) as usize];
                let mut read: u32 = 0;
                if WinHttpReadData(req, chunk.as_mut_ptr(), chunk.len() as u32, &mut read) == 0 || read == 0 {
                    break;
                }
                body.extend_from_slice(&chunk[..read as usize]);
                if body.len() > 256_000 {
                    break;
                }
            }
        }
        let _ = WinHttpCloseHandle(req);
        let _ = WinHttpCloseHandle(conn);
        let _ = WinHttpCloseHandle(session);

        if ok_recv == 0 || body.is_empty() {
            return Err("Could not reach GitHub Releases (no network or no published release yet).".into());
        }
        let text = String::from_utf8_lossy(&body);
        let (latest, url) =
            parse_release_json(&text).ok_or_else(|| "No published release found yet on GitHub.".to_string())?;
        if is_newer_version(current_version, &latest) {
            Ok(UpdateResult::Available { latest, url })
        } else {
            Ok(UpdateResult::UpToDate { latest })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_release_and_compares_semver() {
        let sample =
            r#"{"tag_name":"v0.4.0","html_url":"https://github.com/adityaanand-tech/freefall/releases/tag/v0.4.0"}"#;
        let (tag, url) = parse_release_json(sample).unwrap();
        assert_eq!(tag, "v0.4.0");
        assert!(url.contains("/v0.4.0"));
        assert!(is_newer_version("0.3.1", "v0.4.0"));
        assert!(is_newer_version("0.3.1", "0.3.2"));
        assert!(!is_newer_version("0.3.1", "v0.3.1"));
        assert!(!is_newer_version("0.4.0", "v0.3.9"));
    }
}
