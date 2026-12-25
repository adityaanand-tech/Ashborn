//! First-run self-setup helpers for Ashborn on Windows:
//! - Ensure `%LOCALAPPDATA%\Ashborn` exists.
//! - Auto-detect running local LLMs (Magnitude `:10100`, Ollama `:11434`).
//! - Auto-detect running `whisper-local` (`:8178`) or downloaded ONNX speech models.
//! - Automatically download the compact multilingual `whisper:small` ONNX model
//!   (~249 MB, pinned revision + SHA-256 verified by `ashborn.cli speech-model`).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::brain;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const PROBE_TIMEOUT: Duration = Duration::from_millis(350);

pub const MAGNITUDE_ADDR: &str = "127.0.0.1:10100";
pub const OLLAMA_ADDR: &str = "127.0.0.1:11434";
pub const WHISPER_LOCAL_ADDR: &str = "127.0.0.1:8178";
/// Compact multilingual ONNX model (~249 MB) downloaded automatically when the
/// bundled `local-stt` runtime is available and no model is cached yet.
pub const DEFAULT_AUTO_STT_MODEL: &str = "whisper:small";

struct OnnxModelSpec {
    spec: &'static str,
    folder: &'static str,
    files: &'static [(&'static str, u64)],
}

/// Exact folder names and byte sizes from `src/ashborn/audio/local_speech.py`.
/// Preferred auto-selection order puts Parakeet v3 / Whisper Small first.
const ONNX_MODELS: &[OnnxModelSpec] = &[
    OnnxModelSpec {
        spec: "parakeet:v3",
        folder: "parakeet-tdt-0.6b-v3-int8",
        files: &[
            ("config.json", 131),
            ("vocab.txt", 93_939),
            ("decoder_joint-model.int8.onnx", 18_202_004),
            ("encoder-model.int8.onnx", 652_183_999),
        ],
    },
    OnnxModelSpec {
        spec: "whisper:small",
        folder: "whisper-small-quantized",
        files: &[
            ("config.json", 2_227),
            ("vocab.json", 1_036_584),
            ("added_tokens.json", 34_604),
            ("encoder_model_quantized.onnx", 92_326_160),
            ("decoder_model_merged_quantized.onnx", 156_750_845),
        ],
    },
    OnnxModelSpec {
        spec: "whisper:turbo",
        folder: "whisper-large-v3-turbo-quantized",
        files: &[
            ("config.json", 1_332),
            ("vocab.json", 1_036_558),
            ("added_tokens.json", 34_648),
            ("encoder_model_quantized.onnx", 644_822_195),
            ("decoder_model_merged_quantized.onnx", 439_936_716),
        ],
    },
    OnnxModelSpec {
        spec: "canary:180m-flash",
        folder: "canary-180m-flash-mix",
        files: &[
            ("config.json", 193),
            ("vocab.txt", 53_555),
            ("decoder-model.mix.onnx", 85_218_444),
            ("encoder-model.mix.onnx", 497_039_619),
        ],
    },
];

/// Returns false when `ASHBORN_AUTO_SETUP` disables automatic background setup.
pub fn auto_setup_enabled_from(val: Option<&str>) -> bool {
    !matches!(
        val.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "false" | "no" | "off")
    )
}

pub fn auto_setup_enabled() -> bool {
    let val = std::env::var("ASHBORN_AUTO_SETUP").ok();
    auto_setup_enabled_from(val.as_deref())
}

/// Ensure `%LOCALAPPDATA%\Ashborn` exists for settings, history, and dictations.
pub fn ensure_data_dir() -> Result<PathBuf, String> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or_else(|| "LOCALAPPDATA is not set".to_string())?;
    let dir = base.join("Ashborn");
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    Ok(dir)
}

/// Matches `local_speech.models_root()` on Windows.
pub fn models_root() -> Option<PathBuf> {
    if let Some(root) = std::env::var_os("ASHBORN_MODELS_DIR") {
        let s = root.to_string_lossy();
        if !s.trim().is_empty() {
            return Some(PathBuf::from(s.trim()));
        }
    }
    std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join(".ashborn").join("models"))
}

/// Return the highest-priority completely downloaded ONNX model under `root`.
pub fn installed_onnx_model_in(root: &Path) -> Option<&'static str> {
    for m in ONNX_MODELS {
        let dir = root.join(m.folder);
        let ok = m.files.iter().all(|(name, size)| {
            std::fs::metadata(dir.join(name)).is_ok_and(|meta| meta.is_file() && meta.len() == *size)
        });
        if ok {
            return Some(m.spec);
        }
    }
    None
}

pub fn installed_onnx_model() -> Option<&'static str> {
    models_root().and_then(|r| installed_onnx_model_in(&r))
}

/// Returns true when `spec` is one of the pinned on-device ONNX speech models.
pub fn is_onnx_model_spec(spec: &str) -> bool {
    let trimmed = spec.trim();
    ONNX_MODELS.iter().any(|m| m.spec == trimmed)
}

/// Returns true when a specific ONNX speech model is completely downloaded on disk.
pub fn is_onnx_model_installed_in(root: &Path, spec: &str) -> bool {
    let trimmed = spec.trim();
    let Some(m) = ONNX_MODELS.iter().find(|m| m.spec == trimmed) else {
        return false;
    };
    let dir = root.join(m.folder);
    m.files
        .iter()
        .all(|(name, size)| std::fs::metadata(dir.join(name)).is_ok_and(|meta| meta.is_file() && meta.len() == *size))
}

pub fn is_onnx_model_installed(spec: &str) -> bool {
    models_root().is_some_and(|r| is_onnx_model_installed_in(&r, spec))
}

/// Loopback-only HTTP/1.0 GET probe with a strict timeout and small read cap.
pub fn probe_http_ok(addr: &str, path: &str, timeout: Duration) -> bool {
    let Ok(sock) = addr.parse::<SocketAddr>() else {
        return false;
    };
    if !sock.ip().is_loopback() {
        return false;
    }
    let Ok(mut stream) = TcpStream::connect_timeout(&sock, timeout) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let req = format!("GET {path} HTTP/1.0\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = [0u8; 256];
    let Ok(n) = stream.read(&mut buf) else {
        return false;
    };
    let head = String::from_utf8_lossy(&buf[..n]);
    head.starts_with("HTTP/1.0 200") || head.starts_with("HTTP/1.1 200")
}

pub fn probe_magnitude() -> bool {
    probe_http_ok(MAGNITUDE_ADDR, "/inference/v1/models", PROBE_TIMEOUT)
}

pub fn probe_ollama() -> bool {
    probe_http_ok(OLLAMA_ADDR, "/v1/models", PROBE_TIMEOUT)
}

pub fn probe_whisper_local() -> bool {
    probe_http_ok(WHISPER_LOCAL_ADDR, "/v1/models", PROBE_TIMEOUT)
}

/// Detect a running local LLM server on loopback (Magnitude first, then Ollama).
pub fn detect_local_provider_spec() -> Option<&'static str> {
    if probe_magnitude() {
        Some("magnitude:auto")
    } else if probe_ollama() {
        Some("ollama:llama3.2-vision")
    } else {
        None
    }
}

/// Prefer a ready on-device ONNX model, then a running `whisper-local` server.
pub fn detect_local_stt_spec() -> Option<&'static str> {
    if let Some(spec) = installed_onnx_model() {
        return Some(spec);
    }
    if probe_whisper_local() {
        return Some("whisper-local");
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpeechRuntimeStatus {
    /// Bundled/dev Python is 3.12/3.13 with `local-stt` extra installed.
    Ready { installed: Vec<String> },
    /// Python is supported, but `local-stt` packages are not installed in this brain.
    NeedsRuntime,
    /// Python version unsupported or no Python runtime found.
    Unavailable(String),
}

fn python_cmd(exe: &Path) -> Option<Command> {
    if let Some(py) = brain::bundled_python(exe) {
        let mut c = Command::new(py);
        c.args(["-I", "-B", "-m", "ashborn.cli"]);
        c.creation_flags(CREATE_NO_WINDOW);
        c.env("PYTHONUTF8", "1").env("PYTHONIOENCODING", "utf-8");
        return Some(c);
    }
    if let Some(py) = std::env::current_dir()
        .ok()
        .map(|d| d.join(".venv").join("Scripts").join("python.exe"))
        .filter(|p| p.is_file())
    {
        let mut c = Command::new(py);
        c.args(["-m", "ashborn.cli"]);
        c.creation_flags(CREATE_NO_WINDOW);
        c.env("PYTHONUTF8", "1").env("PYTHONIOENCODING", "utf-8");
        return Some(c);
    }
    None
}

/// Parse the stdout lines emitted by `ashborn.cli speech-model status`.
pub fn parse_speech_status(stdout: &str) -> SpeechRuntimeStatus {
    let mut installed = Vec::new();
    for raw in stdout.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if line == "unavailable" {
            return SpeechRuntimeStatus::Unavailable("unsupported Python version for local-stt".into());
        }
        if line == "needs-runtime" {
            return SpeechRuntimeStatus::NeedsRuntime;
        }
        if let Some((spec, state)) = line.split_once(' ')
            && state == "ready"
        {
            installed.push(spec.to_string());
        }
    }
    SpeechRuntimeStatus::Ready { installed }
}

pub fn speech_model_status(exe: &Path) -> SpeechRuntimeStatus {
    let Some(mut cmd) = python_cmd(exe) else {
        return SpeechRuntimeStatus::Unavailable("bundled Python runtime not found".into());
    };
    cmd.args(["speech-model", "status"]);
    match cmd.output() {
        Ok(out) if out.status.success() => parse_speech_status(&String::from_utf8_lossy(&out.stdout)),
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            SpeechRuntimeStatus::Unavailable(if err.is_empty() {
                format!("speech-model status exited with {}", out.status)
            } else {
                err
            })
        }
        Err(e) => SpeechRuntimeStatus::Unavailable(format!("cannot check speech runtime: {e}")),
    }
}

/// Download and SHA-256-verify `model_spec` (e.g. `whisper:small`) via
/// `ashborn.cli speech-model install`, emitting milestone progress logs.
pub fn install_speech_model(exe: &Path, model_spec: &str, on_log: impl Fn(String)) -> Result<(), String> {
    let mut cmd = python_cmd(exe).ok_or_else(|| "bundled Python runtime not found".to_string())?;
    cmd.args(["speech-model", "install", model_spec]);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to start speech model download: {e}"))?;

    let mut last_bucket: i32 = -1;
    let mut error_line: Option<String> = None;
    let mut saw_ready = false;
    if let Some(stdout) = child.stdout.take() {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let t = line.trim();
            if let Some(rest) = t.strip_prefix("progress ") {
                if let Ok(frac) = rest.trim().parse::<f32>() {
                    let pct = (frac.clamp(0.0, 1.0) * 100.0).round() as i32;
                    let bucket = pct / 25;
                    if bucket > last_bucket {
                        last_bucket = bucket;
                        on_log(format!("setup: downloading {model_spec} speech model ({pct}%)..."));
                    }
                }
            } else if t == "ready" {
                saw_ready = true;
            } else if let Some(why) = t.strip_prefix("error ") {
                error_line = Some(why.trim().to_string());
            }
        }
    }
    let status = child
        .wait()
        .map_err(|e| format!("speech model installer interrupted: {e}"))?;
    if saw_ready && status.success() {
        return Ok(());
    }
    if let Some(err) = error_line {
        return Err(err);
    }
    Err(format!("speech model download exited with {status}"))
}

/// Remove a downloaded ONNX speech model via `ashborn.cli speech-model remove`.
pub fn remove_speech_model(exe: &Path, model_spec: &str) -> Result<(), String> {
    let mut cmd = python_cmd(exe).ok_or_else(|| "bundled Python runtime not found".to_string())?;
    cmd.args(["speech-model", "remove", model_spec]);
    let out = cmd
        .output()
        .map_err(|e| format!("failed to remove speech model: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let detail = if let Some(rest) = stdout.strip_prefix("error ") {
        rest.trim().to_string()
    } else if !stderr.is_empty() {
        stderr
    } else {
        format!("speech-model remove exited with {}", out.status)
    };
    Err(detail)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_setup_env_opt_out_works() {
        assert!(auto_setup_enabled_from(None));
        assert!(auto_setup_enabled_from(Some("1")));
        assert!(auto_setup_enabled_from(Some("true")));
        assert!(!auto_setup_enabled_from(Some("0")));
        assert!(!auto_setup_enabled_from(Some("false")));
        assert!(!auto_setup_enabled_from(Some("OFF")));
    }

    #[test]
    fn parse_speech_status_handles_all_states() {
        assert_eq!(
            parse_speech_status("unavailable\n"),
            SpeechRuntimeStatus::Unavailable("unsupported Python version for local-stt".into())
        );
        assert_eq!(
            parse_speech_status("needs-runtime\nwhisper:small missing\n"),
            SpeechRuntimeStatus::NeedsRuntime
        );
        assert_eq!(
            parse_speech_status("parakeet:v3 missing\nwhisper:small ready\n"),
            SpeechRuntimeStatus::Ready {
                installed: vec!["whisper:small".into()]
            }
        );
    }

    #[test]
    fn installed_onnx_model_checks_exact_sizes() {
        let dir = std::env::temp_dir().join(format!("ashborn-setup-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ws = dir.join("whisper-small-quantized");
        std::fs::create_dir_all(&ws).unwrap();
        assert_eq!(installed_onnx_model_in(&dir), None);

        // Wrong size fails closed.
        for (name, _) in ONNX_MODELS[1].files {
            std::fs::write(ws.join(name), b"x").unwrap();
        }
        assert_eq!(installed_onnx_model_in(&dir), None);

        // Exact sizes match.
        for (name, size) in ONNX_MODELS[1].files {
            let f = std::fs::File::create(ws.join(name)).unwrap();
            f.set_len(*size).unwrap();
        }
        assert_eq!(installed_onnx_model_in(&dir), Some("whisper:small"));
        assert!(is_onnx_model_spec("whisper:small"));
        assert!(is_onnx_model_spec("whisper:turbo"));
        assert!(is_onnx_model_spec("canary:180m-flash"));
        assert!(!is_onnx_model_spec("windows-speech"));
        assert!(is_onnx_model_installed_in(&dir, "whisper:small"));
        assert!(!is_onnx_model_installed_in(&dir, "parakeet:v3"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
