//! Windows microphone recording (built-in `winmm.dll` waveIn API) and
//! offline/hosted WAV transcription through `ashborn.cli transcribe`.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::brain;

pub const SAMPLE_RATE: u32 = 16_000;
pub const VOICE_OUT_SAMPLE_RATE: u32 = 24_000;
/// Cap recorded PCM to 60 s of 16 kHz mono PCM16 (~1.92 MB) to keep RAM bounded.
pub const MAX_RECORD_BYTES: usize = (SAMPLE_RATE as usize) * 2 * 60;
/// Cap queued TTS PCM to ~42 s of 24 kHz mono PCM16 (2 MB) with drop-oldest backpressure.
pub const MAX_QUEUED_BYTES: usize = 2 * 1024 * 1024;
const CHANNELS: u16 = 1;
const BITS_PER_SAMPLE: u16 = 16;
const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_MAPPER: u32 = u32::MAX;
const WHDR_DONE: u32 = 0x0000_0001;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[repr(C)]
struct WaveFormatEx {
    format_tag: u16,
    channels: u16,
    samples_per_sec: u32,
    avg_bytes_per_sec: u32,
    block_align: u16,
    bits_per_sample: u16,
    cb_size: u16,
}

#[repr(C)]
struct WaveHdr {
    data: *mut u8,
    buffer_length: u32,
    bytes_recorded: u32,
    user: usize,
    flags: u32,
    loops: u32,
    next: *mut WaveHdr,
    reserved: usize,
}

#[link(name = "winmm")]
unsafe extern "system" {
    fn waveInOpen(
        phwi: *mut *mut c_void,
        device_id: u32,
        pwfx: *const WaveFormatEx,
        callback: usize,
        instance: usize,
        fdw_open: u32,
    ) -> u32;
    fn waveInPrepareHeader(hwi: *mut c_void, pwh: *mut WaveHdr, cbwh: u32) -> u32;
    fn waveInUnprepareHeader(hwi: *mut c_void, pwh: *mut WaveHdr, cbwh: u32) -> u32;
    fn waveInAddBuffer(hwi: *mut c_void, pwh: *mut WaveHdr, cbwh: u32) -> u32;
    fn waveInStart(hwi: *mut c_void) -> u32;
    fn waveInStop(hwi: *mut c_void) -> u32;
    fn waveInReset(hwi: *mut c_void) -> u32;
    fn waveInClose(hwi: *mut c_void) -> u32;
    fn waveOutOpen(
        phwo: *mut *mut c_void,
        device_id: u32,
        pwfx: *const WaveFormatEx,
        callback: usize,
        instance: usize,
        fdw_open: u32,
    ) -> u32;
    fn waveOutPrepareHeader(hwo: *mut c_void, pwh: *mut WaveHdr, cbwh: u32) -> u32;
    fn waveOutUnprepareHeader(hwo: *mut c_void, pwh: *mut WaveHdr, cbwh: u32) -> u32;
    fn waveOutWrite(hwo: *mut c_void, pwh: *mut WaveHdr, cbwh: u32) -> u32;
    fn waveOutReset(hwo: *mut c_void) -> u32;
    fn waveOutClose(hwo: *mut c_void) -> u32;
}

/// Active default-microphone recorder capturing 16 kHz mono PCM16 bytes, with
/// live RMS level reporting and optional VAD end-of-speech auto-stop.
pub struct Recorder {
    stop_flag: Arc<AtomicBool>,
    auto_ended: Arc<AtomicBool>,
    level_bits: Arc<AtomicU32>,
    pcm: Arc<Mutex<Vec<u8>>>,
    handle: Option<JoinHandle<()>>,
}

/// Linear 2:3 resampler converting 16 kHz mono PCM16 LE to 24 kHz mono PCM16 LE
/// for the brain's full-duplex Live `MediaKind::AudioIn` stream (0 external deps).
pub fn upsample_16k_to_24k(pcm_16k_le: &[u8]) -> Vec<u8> {
    let n = pcm_16k_le.len() / 2;
    if n == 0 {
        return Vec::new();
    }
    let out_samples = (n * 3) / 2;
    let mut out = Vec::with_capacity(out_samples * 2);
    let sample_at = |idx: usize| -> f32 {
        let clamped = idx.min(n - 1);
        let o = clamped * 2;
        i16::from_le_bytes([pcm_16k_le[o], pcm_16k_le[o + 1]]) as f32
    };
    for k in 0..out_samples {
        let src_pos = (k as f32) * (2.0 / 3.0);
        let i0 = src_pos.floor() as usize;
        let frac = src_pos - (i0 as f32);
        let s = sample_at(i0) * (1.0 - frac) + sample_at(i0 + 1) * frac;
        let q = s.round().clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        out.extend_from_slice(&q.to_le_bytes());
    }
    out
}

/// Returns true when the active provider/key supports full-duplex Live voice.
pub fn has_live_provider(provider_spec: &str, api_key: &str, env_lookup: &dyn Fn(&str) -> Option<String>) -> bool {
    let has_key = !api_key.trim().is_empty();
    if provider_spec == "fake:demo" {
        return true;
    }
    if provider_spec.starts_with("gemini:") && (has_key || env_lookup("GEMINI_API_KEY").is_some()) {
        return true;
    }
    if provider_spec.starts_with("openai:") && (has_key || env_lookup("OPENAI_API_KEY").is_some()) {
        return true;
    }
    if provider_spec.starts_with("qwen:") && (has_key || env_lookup("DASHSCOPE_API_KEY").is_some()) {
        return true;
    }
    false
}

/// Callback invoked once when sustained user speech interrupts active TTS playback.
pub type BargeInFn = Box<dyn Fn() + Send>;

struct RecordOpts {
    stop: Arc<AtomicBool>,
    auto_ended: Arc<AtomicBool>,
    level_bits: Arc<AtomicU32>,
    auto_stop: bool,
    agent_speaking: Option<Arc<AtomicBool>>,
    on_barge_in: Option<BargeInFn>,
    stream_tx: Option<std::sync::mpsc::SyncSender<Vec<u8>>>,
    pcm: Arc<Mutex<Vec<u8>>>,
}

impl Recorder {
    /// Start recording from the Windows default audio input device.
    pub fn start() -> Result<Self, String> {
        Self::start_with_barge_in(false, None, None)
    }

    /// Start recording with optional end-of-speech auto-endpointing (`auto_stop`).
    pub fn start_with_vad(auto_stop: bool) -> Result<Self, String> {
        Self::start_with_barge_in(auto_stop, None, None)
    }

    /// Start streaming 24 kHz mono PCM16 chunks over a bounded `SyncSender`
    /// (`try_send` drops chunks if congested so RAM stays strictly bounded).
    pub fn start_streaming(
        stream_tx: std::sync::mpsc::SyncSender<Vec<u8>>,
        agent_speaking: Option<Arc<AtomicBool>>,
        on_barge_in: Option<BargeInFn>,
    ) -> Result<Self, String> {
        Self::start_internal(false, agent_speaking, on_barge_in, Some(stream_tx))
    }

    /// Start recording with optional VAD auto-endpointing and live barge-in
    /// callback fired when user speech interrupts `agent_speaking`.
    pub fn start_with_barge_in(
        auto_stop: bool,
        agent_speaking: Option<Arc<AtomicBool>>,
        on_barge_in: Option<BargeInFn>,
    ) -> Result<Self, String> {
        Self::start_internal(auto_stop, agent_speaking, on_barge_in, None)
    }

    fn start_internal(
        auto_stop: bool,
        agent_speaking: Option<Arc<AtomicBool>>,
        on_barge_in: Option<BargeInFn>,
        stream_tx: Option<std::sync::mpsc::SyncSender<Vec<u8>>>,
    ) -> Result<Self, String> {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let auto_ended = Arc::new(AtomicBool::new(false));
        let level_bits = Arc::new(AtomicU32::new(0.0f32.to_bits()));
        let pcm = Arc::new(Mutex::new(Vec::<u8>::new()));
        let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();

        let opts = RecordOpts {
            stop: Arc::clone(&stop_flag),
            auto_ended: Arc::clone(&auto_ended),
            level_bits: Arc::clone(&level_bits),
            auto_stop,
            agent_speaking,
            on_barge_in,
            stream_tx,
            pcm: Arc::clone(&pcm),
        };
        let handle = std::thread::Builder::new()
            .name("ashborn-mic".into())
            .spawn(move || record_loop(opts, tx))
            .map_err(|e| format!("mic thread: {e}"))?;

        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Ok(())) => Ok(Self {
                stop_flag,
                auto_ended,
                level_bits,
                pcm,
                handle: Some(handle),
            }),
            Ok(Err(e)) => {
                let _ = handle.join();
                Err(e)
            }
            Err(_) => {
                stop_flag.store(true, Ordering::Relaxed);
                let _ = handle.join();
                Err("microphone did not start in time".into())
            }
        }
    }

    /// Current normalized RMS mic input level (`0.0..=1.0`).
    pub fn level(&self) -> f32 {
        f32::from_bits(self.level_bits.load(Ordering::Relaxed)).clamp(0.0, 1.0)
    }

    /// True once VAD endpointing detected speech followed by trailing silence.
    pub fn auto_ended(&self) -> bool {
        self.auto_ended.load(Ordering::Relaxed)
    }

    /// Stop recording and return raw 16 kHz mono PCM16 little-endian bytes.
    pub fn stop(mut self) -> Vec<u8> {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        self.pcm.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Compute normalized RMS energy (`0.0..=1.0`) for mono PCM16 little-endian samples.
pub fn chunk_rms(pcm_le: &[u8]) -> f32 {
    let n = pcm_le.len() / 2;
    if n == 0 {
        return 0.0;
    }
    let mut sum_sq = 0.0_f64;
    for pair in pcm_le.chunks_exact(2) {
        let s = i16::from_le_bytes([pair[0], pair[1]]) as f64 / 32_768.0;
        sum_sq += s * s;
    }
    (sum_sq / n as f64).sqrt() as f32
}

/// Streaming VAD endpoint detector for 30 ms chunks.
struct VadEndpoint {
    noise_floor: f32,
    voiced_run: u32,
    heard_speech: bool,
    silent_ms: u32,
    total_ms: u32,
}

impl VadEndpoint {
    fn new() -> Self {
        Self {
            noise_floor: 0.004,
            voiced_run: 0,
            heard_speech: false,
            silent_ms: 0,
            total_ms: 0,
        }
    }

    fn feed(&mut self, rms: f32, chunk_ms: u32) -> bool {
        self.total_ms = self.total_ms.saturating_add(chunk_ms);
        if !self.heard_speech {
            self.noise_floor = (self.noise_floor * 0.92 + rms.min(0.02) * 0.08).max(0.002);
        }
        let threshold = (self.noise_floor * 3.2).max(0.014);
        if rms >= threshold {
            self.voiced_run += 1;
            self.silent_ms = 0;
            if self.voiced_run >= 3 {
                self.heard_speech = true;
            }
        } else {
            self.voiced_run = 0;
            if self.heard_speech {
                self.silent_ms = self.silent_ms.saturating_add(chunk_ms);
            }
        }
        // Auto-stop after 1.4 s trailing silence once speech was detected, or cap at 30 s.
        (self.heard_speech && self.silent_ms >= 1_400) || self.total_ms >= 30_000
    }
}

fn record_loop(opts: RecordOpts, ready: std::sync::mpsc::Sender<Result<(), String>>) {
    let RecordOpts {
        stop,
        auto_ended,
        level_bits,
        auto_stop,
        agent_speaking,
        on_barge_in,
        stream_tx,
        pcm,
    } = opts;
    let block_align = CHANNELS * (BITS_PER_SAMPLE / 8);
    let fmt = WaveFormatEx {
        format_tag: WAVE_FORMAT_PCM,
        channels: CHANNELS,
        samples_per_sec: SAMPLE_RATE,
        avg_bytes_per_sec: SAMPLE_RATE * block_align as u32,
        block_align,
        bits_per_sample: BITS_PER_SAMPLE,
        cb_size: 0,
    };

    let mut hwi: *mut c_void = std::ptr::null_mut();
    // SAFETY: valid WAVEFORMATEX and output handle pointer.
    let rc = unsafe { waveInOpen(&mut hwi, WAVE_MAPPER, &raw const fmt, 0, 0, 0) };
    if rc != 0 || hwi.is_null() {
        let _ = ready.send(Err(format!("no Windows microphone available (winmm error {rc})")));
        return;
    }

    // 4 rolling 30 ms buffers (960 bytes each at 16 kHz PCM16).
    const BUF_LEN: usize = (SAMPLE_RATE as usize * 30 / 1000) * 2;
    let mut backing: Vec<Vec<u8>> = (0..4).map(|_| vec![0u8; BUF_LEN]).collect();
    let mut hdrs: Vec<WaveHdr> = backing
        .iter_mut()
        .map(|b| WaveHdr {
            data: b.as_mut_ptr(),
            buffer_length: BUF_LEN as u32,
            bytes_recorded: 0,
            user: 0,
            flags: 0,
            loops: 0,
            next: std::ptr::null_mut(),
            reserved: 0,
        })
        .collect();

    let hdr_sz = size_of::<WaveHdr>() as u32;
    for h in &mut hdrs {
        // SAFETY: header points to pinned Vec<u8> allocation for the lifetime of this function.
        unsafe {
            let _ = waveInPrepareHeader(hwi, h, hdr_sz);
            let _ = waveInAddBuffer(hwi, h, hdr_sz);
        }
    }

    // SAFETY: valid open waveIn handle with prepared buffers.
    let start_rc = unsafe { waveInStart(hwi) };
    if start_rc != 0 {
        unsafe {
            let _ = waveInReset(hwi);
            for h in &mut hdrs {
                let _ = waveInUnprepareHeader(hwi, h, hdr_sz);
            }
            let _ = waveInClose(hwi);
        }
        let _ = ready.send(Err(format!("microphone failed to start (winmm error {start_rc})")));
        return;
    }

    let _ = ready.send(Ok(()));

    let mut vad = VadEndpoint::new();
    let mut barge_fired = false;
    let mut barge_run = 0u32;
    let mut idx = 0usize;
    while !stop.load(Ordering::Relaxed) {
        let h = &mut hdrs[idx];
        // SAFETY: reading flags/bytes_recorded on buffer owned by this loop.
        if (unsafe { std::ptr::read_volatile(&raw const h.flags) } & WHDR_DONE) == 0 {
            std::thread::sleep(Duration::from_millis(12));
            continue;
        }
        let n = (h.bytes_recorded as usize).min(BUF_LEN) & !1;
        if n > 0 {
            let chunk = &backing[idx][..n];
            let rms = chunk_rms(chunk);
            let scaled = (rms * 5.0).clamp(0.0, 1.0);
            level_bits.store(scaled.to_bits(), Ordering::Relaxed);
            let mut hit_cap = false;
            if let Some(tx) = &stream_tx {
                // Live streaming mode: upsample directly to 24 kHz and push via bounded
                // try_send (zero unbounded PCM buffer growth on low-RAM machines).
                let chunk_24k = upsample_16k_to_24k(chunk);
                if matches!(
                    tx.try_send(chunk_24k),
                    Err(std::sync::mpsc::TrySendError::Disconnected(_))
                ) {
                    stop.store(true, Ordering::Relaxed);
                    break;
                }
            } else if let Ok(mut out) = pcm.lock() {
                let remain = MAX_RECORD_BYTES.saturating_sub(out.len());
                if remain > 0 {
                    let take = n.min(remain) & !1;
                    out.extend_from_slice(&chunk[..take]);
                } else {
                    hit_cap = true;
                }
            }
            if hit_cap {
                auto_ended.store(true, Ordering::Relaxed);
                stop.store(true, Ordering::Relaxed);
                break;
            }
            // Live barge-in: use a higher threshold while TTS is playing to cut speaker bleed.
            if !barge_fired
                && let (Some(speaking), Some(cb)) = (&agent_speaking, &on_barge_in)
                && speaking.load(Ordering::Relaxed)
            {
                let barge_thresh = (vad.noise_floor * 7.0).max(0.032);
                if rms >= barge_thresh {
                    barge_run += 1;
                    if barge_run >= 3 {
                        barge_fired = true;
                        cb();
                    }
                } else {
                    barge_run = 0;
                }
            } else {
                barge_run = 0;
            }
            if auto_stop && vad.feed(rms, 30) {
                auto_ended.store(true, Ordering::Relaxed);
                stop.store(true, Ordering::Relaxed);
                break;
            }
        }
        h.bytes_recorded = 0;
        h.flags &= !WHDR_DONE;
        unsafe {
            let _ = waveInAddBuffer(hwi, h, hdr_sz);
        }
        idx = (idx + 1) % hdrs.len();
    }
    level_bits.store(0.0f32.to_bits(), Ordering::Relaxed);

    unsafe {
        let _ = waveInStop(hwi);
        let _ = waveInReset(hwi);
    }
    // Collect any remaining partially filled buffers returned by waveInReset.
    for (i, h) in hdrs.iter_mut().enumerate() {
        let n = (h.bytes_recorded as usize).min(BUF_LEN) & !1;
        if n > 0
            && let Ok(mut out) = pcm.lock()
        {
            let remain = MAX_RECORD_BYTES.saturating_sub(out.len());
            let take = n.min(remain) & !1;
            if take > 0 {
                out.extend_from_slice(&backing[i][..take]);
            }
        }
        unsafe {
            let _ = waveInUnprepareHeader(hwi, h, hdr_sz);
        }
    }
    unsafe {
        let _ = waveInClose(hwi);
    }
}

/// Wrap raw mono 16-bit PCM little-endian samples into a standard WAV byte buffer.
pub fn encode_wav(pcm_le: &[u8], sample_rate: u32) -> Vec<u8> {
    let data_len = pcm_le.len() as u32;
    let byte_rate = sample_rate * 2;
    let mut wav = Vec::with_capacity(44 + pcm_le.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36u32 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // Mono
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes()); // Block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // Bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.extend_from_slice(pcm_le);
    wav
}

/// Choose the best STT spec + optional `(ENV_VAR, key)` from the active provider/key or environment.
pub fn pick_stt_spec(
    provider_spec: &str,
    api_key: &str,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> Option<(String, Option<(&'static str, String)>)> {
    let trimmed = api_key.trim();

    if let Some(stt) = env_lookup("ASHBORN_STT")
        && !stt.trim().is_empty()
    {
        return Some((stt.trim().to_string(), None));
    }
    if provider_spec.starts_with("openai:") && !trimmed.is_empty() {
        return Some((
            "openai:gpt-4o-mini-transcribe".into(),
            Some(("OPENAI_API_KEY", trimmed.to_string())),
        ));
    }
    if provider_spec.starts_with("gemini:") && !trimmed.is_empty() {
        return Some((
            "gemini:gemini-3.5-flash-lite".into(),
            Some(("GEMINI_API_KEY", trimmed.to_string())),
        ));
    }
    if let Some(v) = env_lookup("OPENAI_API_KEY").filter(|s| !s.trim().is_empty()) {
        return Some((
            "openai:gpt-4o-mini-transcribe".into(),
            Some(("OPENAI_API_KEY", v.trim().to_string())),
        ));
    }
    if let Some(v) = env_lookup("GEMINI_API_KEY").filter(|s| !s.trim().is_empty()) {
        return Some((
            "gemini:gemini-3.5-flash-lite".into(),
            Some(("GEMINI_API_KEY", v.trim().to_string())),
        ));
    }
    if let Some(v) = env_lookup("GROQ_API_KEY").filter(|s| !s.trim().is_empty()) {
        return Some((
            "groq:whisper-large-v3-turbo".into(),
            Some(("GROQ_API_KEY", v.trim().to_string())),
        ));
    }
    if let Some(v) = env_lookup("DEEPSEEK_API_KEY").filter(|s| !s.trim().is_empty()) {
        return Some(("deepseek:asr".into(), Some(("DEEPSEEK_API_KEY", v.trim().to_string()))));
    }
    if provider_spec == "fake:demo" {
        return Some(("fake:Open notepad and show a dry run".into(), None));
    }
    None
}

/// Built-in offline Windows speech recognition spec (zero API key, zero downloads).
pub const WINDOWS_SPEECH_SPEC: &str = "windows-speech";

/// Resolve the active speech-to-text backend, honoring an explicit user choice
/// from Settings → Voice (`pref`) first, then falling back to active keys,
/// `ASHBORN_STT`, a ready local ONNX/`whisper-local` backend (`local_auto`),
/// or built-in Windows offline speech on local models.
pub fn pick_stt_spec_with_pref_and_local(
    pref: &str,
    provider_spec: &str,
    api_key: &str,
    env_lookup: &dyn Fn(&str) -> Option<String>,
    local_auto: Option<&str>,
) -> Option<(String, Option<(&'static str, String)>)> {
    let trimmed_pref = pref.trim();
    let trimmed_key = api_key.trim();
    if !trimmed_pref.is_empty() {
        if trimmed_pref == WINDOWS_SPEECH_SPEC
            || trimmed_pref.starts_with("whisper-local")
            || trimmed_pref.starts_with("parakeet:")
            || trimmed_pref.starts_with("whisper:")
            || trimmed_pref.starts_with("canary:")
            || trimmed_pref.starts_with("fake:")
        {
            return Some((trimmed_pref.to_string(), None));
        }
        if trimmed_pref.starts_with("gemini:") {
            let key = if provider_spec.starts_with("gemini") && !trimmed_key.is_empty() {
                Some(trimmed_key.to_string())
            } else {
                env_lookup("GEMINI_API_KEY").filter(|s| !s.trim().is_empty())
            };
            return key.map(|v| (trimmed_pref.to_string(), Some(("GEMINI_API_KEY", v.trim().to_string()))));
        }
        if trimmed_pref.starts_with("openai:") {
            let key = if provider_spec.starts_with("openai") && !trimmed_key.is_empty() {
                Some(trimmed_key.to_string())
            } else {
                env_lookup("OPENAI_API_KEY").filter(|s| !s.trim().is_empty())
            };
            return key.map(|v| (trimmed_pref.to_string(), Some(("OPENAI_API_KEY", v.trim().to_string()))));
        }
        if trimmed_pref.starts_with("groq:") {
            return env_lookup("GROQ_API_KEY")
                .filter(|s| !s.trim().is_empty())
                .map(|v| (trimmed_pref.to_string(), Some(("GROQ_API_KEY", v.trim().to_string()))));
        }
        if trimmed_pref.starts_with("deepseek:") {
            return env_lookup("DEEPSEEK_API_KEY")
                .filter(|s| !s.trim().is_empty())
                .map(|v| {
                    (
                        trimmed_pref.to_string(),
                        Some(("DEEPSEEK_API_KEY", v.trim().to_string())),
                    )
                });
        }
        return Some((trimmed_pref.to_string(), None));
    }
    pick_stt_spec(provider_spec, api_key, env_lookup).or_else(|| {
        // Local models (Magnitude, Ollama, LM Studio, vLLM) prefer a ready
        // on-device ONNX model (whisper:small / parakeet:v3) or running
        // whisper-local server, then fall back to built-in Windows Speech.
        let is_local = provider_spec.starts_with("magnitude:")
            || provider_spec.starts_with("ollama:")
            || provider_spec.starts_with("lmstudio:")
            || provider_spec.starts_with("vllm:")
            || provider_spec.starts_with("openai-compatible:");
        if !is_local {
            return None;
        }
        if let Some(auto) = local_auto.map(str::trim).filter(|s| !s.is_empty()) {
            return Some((auto.to_string(), None));
        }
        Some((WINDOWS_SPEECH_SPEC.to_string(), None))
    })
}

/// Resolve the active STT backend using live local ONNX / `whisper-local` detection.
pub fn pick_stt_spec_with_pref(
    pref: &str,
    provider_spec: &str,
    api_key: &str,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> Option<(String, Option<(&'static str, String)>)> {
    let local_auto = if cfg!(test) {
        None
    } else {
        super::setup::detect_local_stt_spec()
    };
    pick_stt_spec_with_pref_and_local(pref, provider_spec, api_key, env_lookup, local_auto)
}

/// Transcribe a WAV file offline using Windows' built-in `System.Speech` engine.
/// Passes the WAV path strictly via `ASHBORN_WAV_PATH` env var (no shell interpolation).
pub fn transcribe_windows_speech(wav_path: &Path) -> Result<String, String> {
    let script = r#"
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
Add-Type -AssemblyName System.Speech
$rec = New-Object System.Speech.Recognition.SpeechRecognitionEngine
$rec.LoadGrammar((New-Object System.Speech.Recognition.DictationGrammar))
$rec.SetInputToWaveFile($env:ASHBORN_WAV_PATH)
$parts = New-Object System.Collections.Generic.List[string]
while ($true) {
    $res = $rec.Recognize()
    if ($null -eq $res) { break }
    if ($res.Text) { $parts.Add($res.Text) }
}
$rec.Dispose()
Write-Output ($parts -join ' ')
"#;
    let mut cmd = Command::new("powershell.exe");
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", script]);
    cmd.env("ASHBORN_WAV_PATH", wav_path);
    let out = cmd
        .output()
        .map_err(|e| format!("failed to start Windows Speech: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            "Windows Speech unavailable. Install a Windows Speech language pack, or pick Whisper Local / Parakeet v3 / Gemini STT in Settings > Voice.".into()
        } else {
            format!("Windows Speech failed (pick Whisper Local / Parakeet v3 / Gemini STT in Settings > Voice): {err}")
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Transcribe a WAV file via Windows offline speech or bundled Python (`ashborn.cli transcribe`).
pub fn transcribe_wav(
    exe: &Path,
    wav_path: &Path,
    stt_spec: &str,
    env_kv: Option<(&str, &str)>,
) -> Result<String, String> {
    if stt_spec.trim() == WINDOWS_SPEECH_SPEC {
        return transcribe_windows_speech(wav_path);
    }
    let bundled = brain::bundled_python(exe);
    let dev_venv = std::env::current_dir()
        .ok()
        .map(|d| d.join(".venv").join("Scripts").join("python.exe"))
        .filter(|p| p.is_file());
    let mut cmd = if let Some(py) = bundled {
        let mut c = Command::new(py);
        c.args(["-I", "-B", "-m", "ashborn.cli"]);
        c
    } else if let Some(py) = dev_venv {
        let mut c = Command::new(py);
        c.args(["-m", "ashborn.cli"]);
        c
    } else {
        let mut c = Command::new("python");
        c.args(["-m", "ashborn.cli"]);
        c
    };
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.env("PYTHONUTF8", "1").env("PYTHONIOENCODING", "utf-8");
    cmd.arg("transcribe").arg(wav_path).args(["--stt", stt_spec]);
    if let Some((k, v)) = env_kv {
        cmd.env(k, v);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("failed to start speech transcription: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            format!("transcription exited with {}", out.status)
        } else if err.contains("No module named ashborn") {
            "Bundled speech runtime not found. Launch the installed Ashborn app or run from the repo checkout.".into()
        } else {
            err
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Trim leading and trailing silence from mono PCM16 little-endian audio using
/// an adaptive noise-floor 20 ms RMS VAD with 250 ms lead-in and 350 ms tail-out padding.
/// Returns empty bytes when no voiced frames exceed the threshold on a clip >= 0.4 s.
pub fn trim_silence(pcm_le: &[u8], sample_rate: u32) -> Vec<u8> {
    let frame_samples = ((sample_rate as usize) / 50).max(1);
    let frame_bytes = frame_samples * 2;
    let total_frames = pcm_le.len() / frame_bytes;
    if total_frames < 20 {
        return pcm_le.to_vec();
    }

    let mut rms = Vec::with_capacity(total_frames);
    for f in 0..total_frames {
        let slice = &pcm_le[f * frame_bytes..(f + 1) * frame_bytes];
        let mut sum_sq = 0.0_f64;
        for pair in slice.chunks_exact(2) {
            let s = i16::from_le_bytes([pair[0], pair[1]]) as f64 / 32_768.0;
            sum_sq += s * s;
        }
        rms.push((sum_sq / frame_samples as f64).sqrt());
    }

    let mut sorted = rms.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let noise_floor = sorted[sorted.len() / 5];
    let threshold = (noise_floor * 3.0).max(0.003);

    let first = rms.iter().position(|&v| v >= threshold);
    let last = rms.iter().rposition(|&v| v >= threshold);
    let (Some(start_f), Some(end_f)) = (first, last) else {
        // Keep quiet real audio (e.g. unboosted laptop mics) instead of dropping it.
        let peak = pcm_le
            .chunks_exact(2)
            .map(|p| i16::from_le_bytes([p[0], p[1]]).unsigned_abs())
            .max()
            .unwrap_or(0);
        return if peak >= 120 { pcm_le.to_vec() } else { Vec::new() };
    };

    let lead_frames = 13; // ~260 ms
    let tail_frames = 18; // ~360 ms
    let start_byte = start_f.saturating_sub(lead_frames) * frame_bytes;
    let end_byte = ((end_f + 1 + tail_frames).min(total_frames)) * frame_bytes;
    pcm_le[start_byte..end_byte.min(pcm_le.len())].to_vec()
}

/// Apply a short linear fade-out to mono PCM16 little-endian audio to avoid clicks on stop.
pub fn fade_out(pcm_le: &mut [u8], max_samples: usize) {
    let total = pcm_le.len() / 2;
    let n = total.min(max_samples);
    if n == 0 {
        return;
    }
    let start = total - n;
    for i in 0..n {
        let idx = (start + i) * 2;
        let s = i16::from_le_bytes([pcm_le[idx], pcm_le[idx + 1]]) as f32;
        let gain = 1.0 - (i as f32 / n as f32);
        let out = (s * gain).round().clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        let b = out.to_le_bytes();
        pcm_le[idx] = b[0];
        pcm_le[idx + 1] = b[1];
    }
}

#[derive(Default)]
struct BoundedAudioQueue {
    chunks: VecDeque<Vec<u8>>,
    bytes: usize,
    closed: bool,
}

impl BoundedAudioQueue {
    fn push(&mut self, pcm: Vec<u8>, max_bytes: usize) {
        if self.closed || pcm.is_empty() {
            return;
        }
        let chunk_len = pcm.len();
        if chunk_len > max_bytes {
            self.chunks.clear();
            self.bytes = 0;
            let start = (chunk_len - max_bytes) & !1;
            let tail = pcm[start..].to_vec();
            self.bytes = tail.len();
            self.chunks.push_back(tail);
            return;
        }
        while self.bytes + chunk_len > max_bytes {
            if let Some(old) = self.chunks.pop_front() {
                self.bytes = self.bytes.saturating_sub(old.len());
            } else {
                break;
            }
        }
        self.bytes += chunk_len;
        self.chunks.push_back(pcm);
    }

    fn pop(&mut self) -> Option<Vec<u8>> {
        let item = self.chunks.pop_front()?;
        self.bytes = self.bytes.saturating_sub(item.len());
        Some(item)
    }

    fn clear(&mut self) {
        self.chunks.clear();
        self.bytes = 0;
    }
}

/// Non-blocking 24 kHz mono PCM16 audio output player backed by `winmm.dll` `waveOut*`
/// with bounded RAM queue and instant `flush()` support for barge-in.
pub struct Player {
    queue: Arc<Mutex<BoundedAudioQueue>>,
    stop: Arc<AtomicBool>,
    flush: Arc<AtomicBool>,
    muted: Arc<AtomicBool>,
    playing: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

struct OutChunk {
    hdr: Box<WaveHdr>,
    _buf: Box<[u8]>,
}

impl Player {
    pub fn new(sample_rate: u32) -> Self {
        let queue = Arc::new(Mutex::new(BoundedAudioQueue::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let flush = Arc::new(AtomicBool::new(false));
        let muted = Arc::new(AtomicBool::new(false));
        let playing = Arc::new(AtomicBool::new(false));
        let q_bg = Arc::clone(&queue);
        let stop_bg = Arc::clone(&stop);
        let flush_bg = Arc::clone(&flush);
        let playing_bg = Arc::clone(&playing);
        let join = std::thread::Builder::new()
            .name("ashborn-voice-out".into())
            .spawn(move || playback_loop(q_bg, stop_bg, flush_bg, playing_bg, sample_rate))
            .ok();
        Self {
            queue,
            stop,
            flush,
            muted,
            playing,
            join,
        }
    }

    pub fn set_muted(&self, m: bool) {
        self.muted.store(m, Ordering::Relaxed);
        if m {
            self.flush();
        }
    }

    /// True while audio chunks are queued or actively playing.
    pub fn is_playing(&self) -> bool {
        self.playing.load(Ordering::Relaxed)
    }

    /// Shared flag reflecting whether the player is actively speaking (used by barge-in).
    pub fn playing_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.playing)
    }

    /// Immediately interrupt current TTS playback and drop queued audio without
    /// stopping the playback worker thread.
    pub fn flush(&self) {
        self.flush.store(true, Ordering::Release);
        if let Ok(mut q) = self.queue.lock() {
            q.clear();
        }
        self.playing.store(false, Ordering::Relaxed);
    }

    /// Enqueue mono PCM16 little-endian audio bytes for playback (bounded RAM).
    pub fn enqueue(&self, pcm_le: &[u8]) {
        if pcm_le.is_empty() || self.stop.load(Ordering::Relaxed) || self.muted.load(Ordering::Relaxed) {
            return;
        }
        if let Ok(mut q) = self.queue.lock() {
            q.push(pcm_le.to_vec(), MAX_QUEUED_BYTES);
            self.playing.store(true, Ordering::Relaxed);
        }
    }

    /// Stop playback immediately and join the audio worker thread.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Ok(mut q) = self.queue.lock() {
            q.closed = true;
            q.clear();
        }
        self.playing.store(false, Ordering::Relaxed);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // Non-blocking teardown: never stall the caller waiting for queued speech.
        self.stop();
    }
}

fn reap_done(hwo: *mut c_void, pending: &mut Vec<OutChunk>) {
    let mut i = 0;
    while i < pending.len() {
        let done = unsafe { std::ptr::read_volatile(&pending[i].hdr.flags) & WHDR_DONE != 0 };
        if done {
            let mut chunk = pending.remove(i);
            unsafe {
                let _ = waveOutUnprepareHeader(hwo, &mut *chunk.hdr, std::mem::size_of::<WaveHdr>() as u32);
            }
        } else {
            i += 1;
        }
    }
}

fn playback_loop(
    queue: Arc<Mutex<BoundedAudioQueue>>,
    stop: Arc<AtomicBool>,
    flush: Arc<AtomicBool>,
    playing: Arc<AtomicBool>,
    sample_rate: u32,
) {
    let wfx = WaveFormatEx {
        format_tag: WAVE_FORMAT_PCM,
        channels: CHANNELS,
        samples_per_sec: sample_rate,
        avg_bytes_per_sec: sample_rate * u32::from(CHANNELS) * u32::from(BITS_PER_SAMPLE / 8),
        block_align: CHANNELS * (BITS_PER_SAMPLE / 8),
        bits_per_sample: BITS_PER_SAMPLE,
        cb_size: 0,
    };

    let mut hwo: *mut c_void = std::ptr::null_mut();
    let mut pending: Vec<OutChunk> = Vec::new();

    loop {
        if stop.load(Ordering::Acquire) {
            break;
        }
        if flush.swap(false, Ordering::AcqRel) {
            if !hwo.is_null() {
                unsafe {
                    let _ = waveOutReset(hwo);
                }
                reap_done(hwo, &mut pending);
            }
            if let Ok(mut q) = queue.lock() {
                q.clear();
            }
            playing.store(false, Ordering::Relaxed);
        }
        let next = queue.lock().ok().map(|mut q| {
            let item = q.pop();
            let empty_closed = item.is_none() && q.closed;
            (item, empty_closed, !q.chunks.is_empty())
        });
        match next {
            Some((Some(bytes), _, _)) => {
                if bytes.is_empty() {
                    continue;
                }
                if hwo.is_null() {
                    let rc = unsafe { waveOutOpen(&mut hwo, WAVE_MAPPER, &wfx, 0, 0, 0) };
                    if rc != 0 || hwo.is_null() {
                        continue;
                    }
                }
                reap_done(hwo, &mut pending);
                playing.store(true, Ordering::Relaxed);
                let mut buf = bytes.into_boxed_slice();
                let mut hdr = Box::new(WaveHdr {
                    data: buf.as_mut_ptr(),
                    buffer_length: buf.len().min(u32::MAX as usize) as u32,
                    bytes_recorded: 0,
                    user: 0,
                    flags: 0,
                    loops: 0,
                    next: std::ptr::null_mut(),
                    reserved: 0,
                });
                let hdr_size = std::mem::size_of::<WaveHdr>() as u32;
                let rc_prep = unsafe { waveOutPrepareHeader(hwo, &mut *hdr, hdr_size) };
                if rc_prep != 0 {
                    continue;
                }
                let rc_write = unsafe { waveOutWrite(hwo, &mut *hdr, hdr_size) };
                if rc_write == 0 {
                    pending.push(OutChunk { hdr, _buf: buf });
                } else {
                    unsafe {
                        let _ = waveOutUnprepareHeader(hwo, &mut *hdr, hdr_size);
                    }
                }
            }
            Some((None, true, _)) => break,
            _ => {
                if !hwo.is_null() {
                    reap_done(hwo, &mut pending);
                }
                playing.store(!pending.is_empty(), Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }

    playing.store(false, Ordering::Relaxed);
    if !hwo.is_null() {
        while !pending.is_empty() && !stop.load(Ordering::Acquire) {
            reap_done(hwo, &mut pending);
            if !pending.is_empty() {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        unsafe {
            let _ = waveOutReset(hwo);
            reap_done(hwo, &mut pending);
            let _ = waveOutClose(hwo);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_wav_writes_valid_riff_pcm_header() {
        let pcm = [1u8, 0, 2, 0, 3, 0, 4, 0];
        let wav = encode_wav(&pcm, 16_000);
        assert_eq!(wav.len(), 44 + pcm.len());
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..16], b"WAVEfmt ");
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 16_000);
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 8);
        assert_eq!(&wav[44..], &pcm);
    }

    #[test]
    fn pick_stt_spec_prefers_active_key_or_env() {
        let none = |_: &str| None;
        let (spec, kv) = pick_stt_spec("openai:gpt-6-luna", "sk-test", &none).unwrap();
        assert_eq!(spec, "openai:gpt-4o-mini-transcribe");
        assert_eq!(kv, Some(("OPENAI_API_KEY", "sk-test".into())));

        let (spec_g, kv_g) = pick_stt_spec("gemini:gemini-3.5-flash-lite", "gm-test", &none).unwrap();
        assert_eq!(spec_g, "gemini:gemini-3.5-flash-lite");
        assert_eq!(kv_g, Some(("GEMINI_API_KEY", "gm-test".into())));

        let fallback_env = |k: &str| (k == "GEMINI_API_KEY").then(|| "gm-saved".into());
        let (spec_fb, kv_fb) = pick_stt_spec("openrouter:anthropic/claude-haiku-5.5", "", &fallback_env).unwrap();
        assert_eq!(spec_fb, "gemini:gemini-3.5-flash-lite");
        assert_eq!(kv_fb, Some(("GEMINI_API_KEY", "gm-saved".into())));

        let (spec2, _) = pick_stt_spec("fake:demo", "", &none).unwrap();
        assert!(spec2.starts_with("fake:"));

        assert!(pick_stt_spec("openrouter:x", "", &none).is_none());
    }

    #[test]
    fn trim_silence_keeps_voiced_region_and_drops_pure_silence() {
        let frame_samples = (SAMPLE_RATE as usize) / 50; // 320 samples = 20 ms
        // 1.0 s silence, 0.2 s voiced tone, 1.0 s silence -> 110 frames
        let mut pcm = Vec::with_capacity(110 * frame_samples * 2);
        for frame in 0..110 {
            let amp: i16 = if (50..60).contains(&frame) { 6000 } else { 0 };
            for i in 0..frame_samples {
                let val = if i % 2 == 0 { amp } else { -amp };
                pcm.extend_from_slice(&val.to_le_bytes());
            }
        }
        let trimmed = trim_silence(&pcm, SAMPLE_RATE);
        assert!(!trimmed.is_empty());
        assert!(trimmed.len() < pcm.len());
        // Should still include voiced peak samples
        assert!(
            trimmed
                .chunks_exact(2)
                .any(|p| i16::from_le_bytes([p[0], p[1]]).abs() >= 5000)
        );

        let silent = vec![0u8; 40 * frame_samples * 2];
        assert!(trim_silence(&silent, SAMPLE_RATE).is_empty());

        // Quiet unboosted laptop mic signal (peak 180) must be preserved, not dropped.
        let mut quiet = Vec::with_capacity(40 * frame_samples * 2);
        for i in 0..(40 * frame_samples) {
            let val: i16 = if i % 2 == 0 { 180 } else { -180 };
            quiet.extend_from_slice(&val.to_le_bytes());
        }
        assert!(!trim_silence(&quiet, SAMPLE_RATE).is_empty());
    }

    #[test]
    fn vad_endpoint_fires_after_speech_and_trailing_silence() {
        let mut vad = VadEndpoint::new();
        // Initial ambient quiet should not trigger.
        for _ in 0..10 {
            assert!(!vad.feed(0.004, 30));
        }
        // Voiced speech (10 chunks = 300 ms).
        for _ in 0..10 {
            assert!(!vad.feed(0.12, 30));
        }
        assert!(vad.heard_speech);
        // Trailing silence triggers around 1400 ms (47 * 30 ms = 1410 ms).
        let mut fired = false;
        for _ in 0..55 {
            if vad.feed(0.002, 30) {
                fired = true;
                break;
            }
        }
        assert!(fired);
    }

    #[test]
    fn upsample_16k_to_24k_and_live_provider_detection() {
        let mut pcm16 = Vec::with_capacity(320);
        for _ in 0..160 {
            pcm16.extend_from_slice(&1000i16.to_le_bytes());
        }
        let pcm24 = upsample_16k_to_24k(&pcm16);
        assert_eq!(pcm24.len(), 480); // 160 * 3/2 * 2 bytes
        assert_eq!(i16::from_le_bytes([pcm24[0], pcm24[1]]), 1000);
        assert!(upsample_16k_to_24k(&[]).is_empty());

        let none = |_: &str| None;
        assert!(has_live_provider("gemini:gemini-3.5-flash-lite", "gm-key", &none));
        assert!(has_live_provider("openai:gpt-6-luna", "sk-key", &none));
        assert!(has_live_provider("fake:demo", "", &none));
        assert!(!has_live_provider("gemini:gemini-3.5-flash-lite", "", &none));
        assert!(!has_live_provider("groq:x", "gsk", &none));
    }

    #[test]
    fn bounded_audio_queue_drops_oldest_and_flushes() {
        let mut q = BoundedAudioQueue::default();
        q.push(vec![1u8; 6], 10);
        q.push(vec![2u8; 6], 10);
        assert_eq!(q.bytes, 6);
        assert_eq!(q.chunks.len(), 1);
        assert_eq!(q.pop().unwrap(), vec![2u8; 6]);
        assert_eq!(q.bytes, 0);

        q.push(vec![3u8; 16], 10);
        assert_eq!(q.bytes, 10);
        q.clear();
        assert_eq!(q.bytes, 0);
        assert!(q.chunks.is_empty());
    }

    #[test]
    fn fade_out_tapers_tail_to_near_zero() {
        let mut pcm = Vec::with_capacity(200);
        for _ in 0..100 {
            pcm.extend_from_slice(&10_000i16.to_le_bytes());
        }
        fade_out(&mut pcm, 20);
        let head = i16::from_le_bytes([pcm[0], pcm[1]]);
        let tail = i16::from_le_bytes([pcm[198], pcm[199]]);
        assert_eq!(head, 10_000);
        assert!(tail.abs() < 1_000);
    }

    #[test]
    fn pick_stt_spec_with_pref_supports_local_models_and_overrides() {
        let none = |_: &str| None;
        // Auto on local Magnitude with no cloud keys picks built-in Windows offline speech.
        assert_eq!(
            pick_stt_spec_with_pref("", "magnitude:auto", "", &none),
            Some((WINDOWS_SPEECH_SPEC.into(), None))
        );
        assert_eq!(
            pick_stt_spec_with_pref("", "ollama:qwen3-vl", "", &none),
            Some((WINDOWS_SPEECH_SPEC.into(), None))
        );
        // Explicit local choices always work keyless.
        assert_eq!(
            pick_stt_spec_with_pref("whisper-local", "magnitude:auto", "", &none),
            Some(("whisper-local".into(), None))
        );
        assert_eq!(
            pick_stt_spec_with_pref("parakeet:v3", "magnitude:auto", "", &none),
            Some(("parakeet:v3".into(), None))
        );
        // Explicit cloud STT picks its saved env key cleanly.
        let with_gem = |k: &str| (k == "GEMINI_API_KEY").then(|| "gm-123".to_string());
        assert_eq!(
            pick_stt_spec_with_pref("gemini:gemini-3.5-flash-lite", "magnitude:auto", "", &with_gem),
            Some((
                "gemini:gemini-3.5-flash-lite".into(),
                Some(("GEMINI_API_KEY", "gm-123".into()))
            ))
        );
        // Auto on local models prefers a ready ONNX model or whisper-local over Windows Speech.
        assert_eq!(
            pick_stt_spec_with_pref_and_local("", "magnitude:auto", "", &none, Some("whisper:small")),
            Some(("whisper:small".into(), None))
        );
        assert_eq!(
            pick_stt_spec_with_pref_and_local("", "magnitude:auto", "", &none, Some("whisper-local")),
            Some(("whisper-local".into(), None))
        );
        // Explicit cloud STT with missing key reports None clearly.
        assert_eq!(
            pick_stt_spec_with_pref("openai:gpt-4o-mini-transcribe", "magnitude:auto", "", &none),
            None
        );
    }
}
