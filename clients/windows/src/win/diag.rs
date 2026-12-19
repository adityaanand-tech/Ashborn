//! Scrubbed Windows readiness & diagnostic report builder (no API keys or secrets).

use crate::win::{probe, settings::Settings};

/// Build a plain-text, share-safe diagnostic report summarizing client readiness.
pub fn build_report(version: &str, dpi: u32, settings: &Settings, brain_status: &str, mic_probe: &str) -> String {
    let windows = probe::raw_windows();
    let total = settings.recent.len();
    let ok = settings.recent.iter().filter(|r| r.landed).count();
    let keys_configured = settings.keys.len();

    format!(
        "Ashborn Windows Diagnostics\r\n\
         Version: {version}\r\n\
         OS: Windows ({arch})\r\n\
         DPI: {dpi} ({pct}%)\r\n\
         Provider: {prov}\r\n\
         Saved API keys: {keys_configured} (DPAPI-encrypted, values omitted)\r\n\
         Voice muted: {muted}\r\n\
         Mic auto-stop (VAD): {vad}\r\n\
         Launch at login: {login}\r\n\
         Always on top: {top}\r\n\
         Visible windows enumerated: {wcount}\r\n\
         Brain status: {brain_status}\r\n\
         Microphone check: {mic_probe}\r\n\
         Recent tasks: {ok}/{total} completed\r\n\
         App notes stored: {ncount}\r\n",
        arch = std::env::consts::ARCH,
        pct = (dpi as f32 / 96.0 * 100.0).round() as u32,
        prov = if settings.provider_spec.is_empty() {
            "(default)"
        } else {
            &settings.provider_spec
        },
        muted = settings.muted,
        vad = settings.auto_stop_mic,
        login = settings.launch_at_login,
        top = settings.always_on_top,
        wcount = windows.len(),
        ncount = settings.app_notes.len(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_report_never_leaks_api_keys() {
        let mut s = Settings {
            provider_spec: "openai:gpt-6-luna".into(),
            ..Settings::default()
        };
        s.set_key("OPENAI_API_KEY", "sk-never-show-this-value");
        s.push_recent("Open notepad".into(), true, 3);
        let report = build_report("0.3.1", 120, &s, "Ready", "ok");
        assert!(report.contains("0.3.1"));
        assert!(report.contains("125%"));
        assert!(report.contains("1/1 completed"));
        assert!(!report.contains("sk-never-show-this-value"));
    }
}
