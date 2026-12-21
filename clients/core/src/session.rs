//! One client session with the brain: send frames and element tables, run the
//! brain's commands through the mode gate, answer confirmations and queries.
//!
//! Defaults are the safe ones: dry-run mode (plan, post nothing), full-screen
//! capture unless the user picks Private mode, confirmations denied by a
//! client without UI, Esc twice stops everything.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};

use crate::backend::{AxAction, Backends};
use crate::lines::{self, Line};
use crate::media::{self, MediaKind};
use crate::owner;
use crate::plan::{self, Mapping};
use crate::privacy::{self, CaptureScope, FrameGuard, TargetBinding};
use crate::protocol::*;
use crate::safety::{self, ConfirmPolicy, Decision, InputArbiter, UserEvent};
use crate::transport::{Incoming, Transport};

#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// `client` in session.create, e.g. "ashborn-windows/0.2".
    pub client_name: String,
    pub mode: Mode,
    pub scope: CaptureScope,
    pub drive_consent: bool,
    pub confirm: ConfirmPolicy,
    /// `platform` in session.create (macos, windows, linux): the brain plans
    /// ctrl shortcuts on Windows and Linux. From the client name by default.
    pub platform: Option<String>,
    /// Interactive safety confirmation prompts (`None` uses the brain's default, true).
    pub confirmations: Option<bool>,
    /// The token the launcher started the brain with. Set: `start` sends
    /// the owner proof and fails unless the brain proves the same token, so
    /// nothing is captured for a program that only holds the port.
    pub owner_token: Option<String>,
}

impl ClientConfig {
    pub fn new(client_name: &str) -> Self {
        ClientConfig {
            client_name: client_name.to_string(),
            mode: Mode::DryRun,
            scope: CaptureScope::FullScreen { display: 1 },
            drive_consent: false,
            confirm: ConfirmPolicy::Deny,
            platform: platform_of(client_name).map(str::to_string),
            confirmations: None,
            owner_token: None,
        }
    }
}

/// `start` with an owner token, when the brain did not prove it holds it.
pub const NOT_OURS: &str = "brain not verified: the program at the brain's address did not prove it is the brain \
     this launch started, so nothing was sent. Another program may hold the port; close Ashborn and start it again";

/// The brain's close reason when it serves only the app that started it
/// (in the brain's server/__init__.py).
const OWNER_ONLY_REASON: &str = "serves only the app that started it";

/// Said instead of a bare close when another Ashborn's brain holds the port.
pub const ANOTHER_ASHBORN: &str = "another Ashborn is running, and its brain serves only the Ashborn that started it, \
     so this run sent nothing. Close that Ashborn first (on Windows, the \"Ashborn brain\" window on the taskbar), \
     then start Ashborn again";

fn closed(reason: Option<String>) -> String {
    match reason {
        Some(r) => format!("brain closed the session: {r}"),
        None => "brain closed the session".into(),
    }
}

/// A session refused because another Ashborn started the brain gets the
/// plain words; any other error stays as it is.
fn another_ashborn(error: String) -> String {
    if error.contains(OWNER_ONLY_REASON) {
        ANOTHER_ASHBORN.into()
    } else {
        error
    }
}

/// Drains the user's input since the last call (the OS monitor).
pub type UserMonitor = Box<dyn FnMut() -> Vec<UserEvent>>;

/// Answers a `confirm.request` interactively; returns whether to approve it.
pub type ConfirmAsk = Box<dyn FnMut(&ConfirmRequest) -> bool>;

/// Receives decoded `voice_out` PCM16 24 kHz mono samples from the brain.
pub type VoiceOut = Box<dyn FnMut(&[u8])>;

/// Visual cue mapped into global screen coordinates for desktop overlay rendering.
#[derive(Debug, Clone, PartialEq)]
pub enum OverlayCue {
    Point {
        x: f64,
        y: f64,
    },
    Circle {
        x: f64,
        y: f64,
        r: f64,
        label: String,
    },
    Ellipse {
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        label: String,
    },
    Arrow {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        label: String,
    },
    Line {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
    },
    Box {
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        label: String,
    },
    Step {
        k: u32,
        x: f64,
        y: f64,
        label: String,
    },
    Label {
        x: f64,
        y: f64,
        text: String,
    },
    /// Styled freehand polyline (`stroke`, `pen`, `marker`).
    Stroke {
        pts: Vec<(f64, f64)>,
        width: f64,
        marker: bool,
    },
    /// Optional style wrapper (`@id`, `color=...`, `keep`) applied to any geometry cue.
    Styled {
        cue: Box<OverlayCue>,
        id: Option<String>,
        color: Option<[u8; 3]>,
        keep: bool,
    },
    Answer {
        text: String,
    },
    Erase {
        id: Option<String>,
    },
    Clear,
}

/// Renders an overlay cue (`point`, `circle`, `arrow`, `highlight`, `clear`).
pub type DrawCue = Box<dyn FnMut(OverlayCue)>;

/// Executes `open "name"` on the desktop OS (returns kind: `"app"`, `"url"`, `"folder"`).
pub type OpenFn = Box<dyn FnMut(&str) -> Result<&'static str, String>>;

/// Returns the active foreground app's `TargetBinding` for UI grounding in full-screen mode.
pub type ForegroundTargetFn = Box<dyn FnMut() -> Option<TargetBinding>>;

const KEEP_FRAMES: usize = 16;
const KEEP_TABLES: usize = 8;

const POINTER_REFUSAL_HINT: &str =
    "Background pointer input refused. Check that the requested point is inside the target window and unobstructed.";
const KEYBOARD_REFUSAL_HINT: &str = "Background keyboard/text input refused. Check that the target window is still open and the intended field is selected.";

struct InputRefusal {
    cmd_id: String,
    hint: &'static str,
}

/// Only attribute refusals when the plan identifies exactly one input family.
fn refusal_hint(events: &[plan::PlannedEvent]) -> Option<&'static str> {
    let (mut pointer, mut keys) = (false, false);
    for e in events {
        match e {
            plan::PlannedEvent::MouseMove { .. }
            | plan::PlannedEvent::MouseDown { .. }
            | plan::PlannedEvent::MouseUp { .. }
            | plan::PlannedEvent::Scroll { .. } => pointer = true,
            plan::PlannedEvent::KeyDown { .. }
            | plan::PlannedEvent::KeyUp { .. }
            | plan::PlannedEvent::Unicode { .. } => keys = true,
            plan::PlannedEvent::Sleep { .. } => {}
        }
    }
    match (pointer, keys) {
        (true, false) => Some(POINTER_REFUSAL_HINT),
        (false, true) => Some(KEYBOARD_REFUSAL_HINT),
        _ => None,
    }
}

pub struct Client<T: Transport> {
    pub cfg: ClientConfig,
    t: T,
    b: Backends,
    started: Instant,
    ids: u64,
    pub session: Option<String>,
    seq: u32,
    frames: VecDeque<(u32, Mapping)>,
    guard: FrameGuard,
    tables: VecDeque<(String, Vec<AxElement>)>,
    last_table: Option<(Vec<AxElement>, [u32; 2])>,
    table_serial: u32,
    arbiter: InputArbiter,
    /// Commands not finished yet, the running one first.
    queue: VecDeque<WireCommand>,
    /// When the `wait` at the front of the queue is over.
    wake: Option<Instant>,
    /// Results not sent yet.
    finished: Vec<CommandResult>,
    stopped: bool,
    /// The OS user-input monitor (low-level hooks on Windows), polled between
    /// brain messages and before every command, so takeover and Esc twice
    /// fire while a batch runs.
    monitor: Option<UserMonitor>,
    /// Interactive confirmation handler for `confirm.request` (desktop UI).
    confirm_ask: Option<ConfirmAsk>,
    /// Optional binary voice playback handler for `voice_out` PCM16 frames.
    voice_out: Option<VoiceOut>,
    /// Optional desktop overlay renderer for `point` / v1 visual draw cues.
    draw_cue: Option<DrawCue>,
    /// Optional OS launcher for `open "..."` commands.
    open_fn: Option<OpenFn>,
    /// Optional foreground-app resolver enabling UI element grounding in full-screen mode.
    fg_target_fn: Option<ForegroundTargetFn>,
    /// Last grounded foreground target from full-screen mode (cleared in Private mode).
    fg_target: Option<TargetBinding>,
    /// Last command ID executed by this session (sent as `ax_focus.after_cmd`).
    last_cmd_id: Option<String>,
    /// Last emitted `ax_focus` state for change-only deduplication (Mac parity).
    last_focus_state: Option<AxFocus>,
    /// When the last action finished, so focus is re-sent once past the brain's
    /// `FOCUS_REPORT_LAG_S` (1.2s) even if the focus element didn't change.
    last_action_at: Option<Instant>,
    /// Whether a `client.state` report has already been emitted after the
    /// settle delay following `last_action_at`.
    focus_settled_after_action: bool,
    /// Compact 24-byte signature `(fnv1a_64, len, [w, h])` of the last uploaded frame
    /// to skip redundant identical frames on idle ticks.
    last_frame_sig: Option<(u64, usize, [u32; 2])>,
    /// Forces the next capture to upload even if bytes match (set initially and after actions).
    dirty_after_action: bool,
    /// Sequence counter for outgoing binary `AudioIn` (24 kHz PCM16 mono) frames.
    audio_seq: u32,
    /// Local-only notes (never sent to the brain or a model).
    pub log: Vec<String>,
    pub said: Vec<String>,
    pub labels: Vec<String>,
    pub results: Vec<CommandResult>,
    /// Local Windows diagnostics, kept separate from the session log and wire results.
    refusals: Vec<InputRefusal>,
}

impl<T: Transport> Client<T> {
    pub fn new(cfg: ClientConfig, t: T, b: Backends) -> Self {
        let guard = FrameGuard::new(&cfg.scope);
        Client {
            cfg,
            t,
            b,
            started: Instant::now(),
            ids: 0,
            session: None,
            seq: 0,
            frames: VecDeque::new(),
            guard,
            tables: VecDeque::new(),
            last_table: None,
            table_serial: 0,
            arbiter: InputArbiter::new(),
            queue: VecDeque::new(),
            wake: None,
            finished: Vec::new(),
            stopped: false,
            monitor: None,
            confirm_ask: None,
            voice_out: None,
            draw_cue: None,
            open_fn: None,
            fg_target_fn: None,
            fg_target: None,
            last_cmd_id: None,
            last_focus_state: None,
            last_action_at: None,
            focus_settled_after_action: true,
            last_frame_sig: None,
            dirty_after_action: true,
            audio_seq: 0,
            log: Vec::new(),
            said: Vec::new(),
            labels: Vec::new(),
            results: Vec::new(),
            refusals: Vec::new(),
        }
    }

    pub fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    pub fn stopped(&self) -> bool {
        self.stopped
    }

    pub fn set_confirm_handler(&mut self, ask: ConfirmAsk) {
        self.confirm_ask = Some(ask);
    }

    pub fn set_voice_handler(&mut self, play: VoiceOut) {
        self.voice_out = Some(play);
    }

    pub fn set_draw_handler(&mut self, draw: DrawCue) {
        self.draw_cue = Some(draw);
    }

    pub fn set_open_handler(&mut self, open: OpenFn) {
        self.open_fn = Some(open);
    }

    pub fn set_foreground_target_handler(&mut self, f: ForegroundTargetFn) {
        self.fg_target_fn = Some(f);
    }

    fn send(&mut self, kind: &str, data: &impl Serialize) -> Result<(), String> {
        self.ids += 1;
        let text = encode(kind, self.session.as_deref(), self.now(), self.ids, data);
        self.t.send_text(text)
    }

    fn binding(&self) -> Option<TargetBinding> {
        self.cfg.scope.binding()
    }

    /// Send `session.create` and wait for `session.created`.
    pub fn start(&mut self, timeout: Duration) -> Result<SessionCreated, String> {
        let mut modes = vec![Mode::DryRun];
        if self.cfg.mode != Mode::DryRun {
            modes.push(self.cfg.mode);
        }
        let target_app = match &self.cfg.scope {
            CaptureScope::Private { name, .. } => Some(name.clone()),
            CaptureScope::FullScreen { .. } => None,
        };
        let mut capabilities = vec![CAPABILITIES[0].to_string()];
        if target_app.is_some() {
            capabilities.push(CAPABILITIES[1].to_string()); // ax.elements is Private-mode only per PROTOCOL.md
        }
        // Mac parity (`Ashborn.capabilities` + `ClientSession.capabilities`):
        // advertise Live audio, voice playback, and overlay drawing when wired.
        if self.voice_out.is_some() {
            capabilities.push("live".to_string());
            capabilities.push("voice.out".to_string());
        }
        if self.draw_cue.is_some() {
            capabilities.push("draw".to_string());
        }
        // The brain uses the first display until the frame metadata arrives.
        let mut displays = self.b.capture.displays();
        if self.cfg.platform.as_deref() == Some("windows")
            && let CaptureScope::Private { display, .. } = self.cfg.scope
            && let Some(index) = displays.iter().position(|d| d.id == display)
        {
            displays[..=index].rotate_right(1);
        }
        let mut create = SessionCreate {
            client: self.cfg.client_name.clone(),
            displays,
            modes,
            mode: self.cfg.mode,
            input_backend: if self.cfg.mode.posts_nothing() {
                "dry-run".into()
            } else {
                self.b.input.name().into()
            },
            target_app,
            capabilities,
            drive_consent: (self.cfg.mode == Mode::Drive).then_some(self.cfg.drive_consent),
            confirmations: self.cfg.confirmations,
            platform: self.cfg.platform.clone(),
            owner_nonce: None,
            owner_proof: None,
        };
        let mut expected = None;
        if let Some(token) = &self.cfg.owner_token {
            let nonce = owner::random_hex()?;
            create.owner_proof = Some(owner::proof(token, owner::Role::App, &nonce));
            expected = Some(owner::proof(token, owner::Role::Brain, &nonce));
            create.owner_nonce = Some(nonce);
        }
        self.send(ev::SESSION_CREATE, &create)?;
        let deadline = Instant::now() + timeout;
        let Some(expected) = expected else {
            while Instant::now() < deadline {
                let event = self.pump(deadline - Instant::now()).map_err(another_ashborn)?;
                if let Some(BrainEvent::SessionCreated(c)) = event {
                    return Ok(c);
                }
            }
            return Err("no session.created from the brain".into());
        };
        // Until the brain proves the token, nothing it sends is acted on:
        // only session.created is read and every other event is dropped (no
        // command runs, no element table or confirmation reply goes out), as
        // in the Mac app. A brain started with a token closes a session that
        // does not prove it; one that does not answer is no more ours.
        while Instant::now() < deadline {
            let text = match self.t.recv(deadline - Instant::now()) {
                Ok(None) | Ok(Some(Incoming::Binary(_))) => continue,
                Ok(Some(Incoming::Text(t))) => t,
                Ok(Some(Incoming::Closed)) => {
                    let why = closed(self.t.close_reason());
                    return Err(another_ashborn(format!("{NOT_OURS} ({why})")));
                }
                Err(e) => return Err(format!("{NOT_OURS} ({e})")),
            };
            let Ok(BrainEvent::SessionCreated(c)) = BrainEvent::parse(&text) else {
                continue;
            };
            if !c.owner_proof.as_deref().is_some_and(|p| owner::matches(p, &expected)) {
                return Err(NOT_OURS.into());
            }
            self.handle(&BrainEvent::SessionCreated(c.clone()))?;
            return Ok(c);
        }
        Err(format!("{NOT_OURS} (no session.created from the brain)"))
    }

    pub fn send_text(&mut self, text: &str) -> Result<(), String> {
        self.send(ev::INPUT_TEXT_APPEND, &json!({ "text": text }))
    }

    /// Start a full-duplex Live voice session on the brain (`live.start`).
    pub fn start_live(&mut self, provider: Option<&str>, speak: bool) -> Result<(), String> {
        let mut data = json!({ "speak": speak });
        if let Some(p) = provider.filter(|s| !s.trim().is_empty()) {
            data["provider"] = json!(p.trim());
        }
        self.send(ev::LIVE_START, &data)
    }

    /// End the active full-duplex Live voice session (`live.stop`).
    pub fn stop_live(&mut self) -> Result<(), String> {
        self.send(ev::LIVE_STOP, &json!({}))
    }

    /// Stream one chunk of PCM16 24 kHz mono microphone audio (`MediaKind::AudioIn`).
    pub fn send_audio_in(&mut self, pcm_24k_le: &[u8]) -> Result<(), String> {
        if pcm_24k_le.is_empty() || pcm_24k_le.len() % 2 != 0 {
            return Ok(());
        }
        self.audio_seq = self.audio_seq.wrapping_add(1);
        self.t.send_binary(media::encode(
            MediaKind::AudioIn,
            self.now(),
            self.audio_seq,
            pcm_24k_le,
        ))
    }

    /// Capture and send one frame if the scope allows it, then the target's
    /// element table (Private mode). Returns whether a frame was sent.
    pub fn capture_once(&mut self) -> Result<bool, String> {
        self.capture_inner(false)
    }

    /// Low-RAM / low-bandwidth capture for continuous streaming loops: skips
    /// uploading identical JPEG bytes and redundant UIA reads when nothing
    /// changed since the previous frame. Always uploads the first frame and
    /// the frame immediately after any executed action.
    pub fn capture_if_changed(&mut self) -> Result<bool, String> {
        self.capture_inner(true)
    }

    fn capture_inner(&mut self, skip_unchanged: bool) -> Result<bool, String> {
        if self.stopped || self.guard.tripped().is_some() {
            return Ok(false);
        }
        // Live layout first (#748): bounds, windows and input must agree
        // with the OS right now, not with startup coordinates.
        self.b.capture.refresh();
        let display = self.cfg.scope.display();
        let bounds = self.b.capture.display_bounds(display).ok_or("unknown display")?;
        let windows = self.b.capture.windows();
        let plan = match privacy::plan_capture(&self.cfg.scope, bounds, &windows) {
            Ok(p) => p,
            Err(why) => {
                self.log.push(format!("no frame: {why:?}"));
                return Ok(false);
            }
        };
        // Commands run in this same loop, so every input acknowledged so far
        // was posted before this instant and none during the grab.
        let captured = self.now();
        let frame = self.b.capture.grab(display, &plan)?;
        if !self.guard.allow(frame.owner, self.b.probe.as_ref()) {
            self.log
                .push(format!("capture stopped: {}", self.guard.tripped().unwrap_or("guard")));
            return Ok(false);
        }
        let size = [frame.width, frame.height];
        let sig = (jpeg_sig(&frame.jpeg), frame.jpeg.len(), size);
        // Skip duplicate idle frame uploads when requested (saves RAM, bandwidth, and UIA reads).
        // Always uploads the first frame and the frame right after any action.
        if skip_unchanged && !self.dirty_after_action && self.last_frame_sig == Some(sig) {
            return Ok(false);
        }
        self.last_frame_sig = Some(sig);
        self.dirty_after_action = false;
        self.seq += 1;
        let seq = self.seq;
        self.t
            .send_binary(media::encode(MediaKind::ScreenFrame, self.now(), seq, &frame.jpeg))?;
        let private = plan.keep.is_some();
        let meta = FrameMeta {
            seq,
            width: frame.width,
            height: frame.height,
            display,
            scale: frame.width as f64 / plan.region[2],
            changed_rect: frame.changed_rect,
            region: private.then_some(plan.region),
            windows: plan.windows,
            captured: Some(captured),
        };
        self.send(ev::FRAME_META, &meta)?;
        self.frames.push_back((
            seq,
            Mapping {
                region: plan.region,
                frame: size,
            },
        ));
        while self.frames.len() > KEEP_FRAMES {
            self.frames.pop_front();
        }
        if let Some(target) = self.binding() {
            self.fg_target = None;
            self.send_table(target, seq, plan.region, size)?;
        } else if let Some(fg_fn) = &mut self.fg_target_fn {
            // Full-screen mode: track the active external app for `ax.query` (which
            // the brain explicitly allows without a target app). Never send
            // `ax.elements` outside Private mode — the server rejects it.
            self.fg_target = fg_fn();
        }
        let _ = self.send_focus_state();
        Ok(true)
    }

    fn send_table(&mut self, target: TargetBinding, seq: u32, region: [f64; 4], size: [u32; 2]) -> Result<(), String> {
        let tree = self.b.ax.tree(target, region, size)?;
        let (elements, truncated) = privacy::element_table(&tree, target, size);
        if self.last_table.as_ref() == Some(&(elements.clone(), size))
            && let Some((table, _)) = self.tables.back()
        {
            let table = table.clone();
            return self.send(
                ev::AX_ELEMENTS,
                &AxElements {
                    table,
                    frame_seq: seq,
                    frame: size,
                    elements: None,
                    truncated: None,
                    unchanged: Some(true),
                },
            );
        }
        self.table_serial += 1;
        let table = format!("t{}", self.table_serial);
        self.tables.push_back((table.clone(), elements.clone()));
        while self.tables.len() > KEEP_TABLES {
            self.tables.pop_front();
        }
        self.last_table = Some((elements.clone(), size));
        self.send(
            ev::AX_ELEMENTS,
            &AxElements {
                table,
                frame_seq: seq,
                frame: size,
                elements: Some(elements),
                truncated: truncated.then_some(true),
                unchanged: None,
            },
        )
    }

    /// Receive and handle at most one message, and carry on after a `wait`
    /// that is over. Returns early when a `wait` ends before `timeout`.
    pub fn pump(&mut self, timeout: Duration) -> Result<Option<BrainEvent>, String> {
        let left = |t: Instant| t.saturating_duration_since(Instant::now());
        let timeout = self.wake.map_or(timeout, |t| timeout.min(left(t)));
        let text = match self.t.recv(timeout)? {
            // Only when nothing has arrived: a stop already sent comes first.
            None => return self.run_queue().map(|_| None),
            Some(Incoming::Binary(bytes)) => {
                if let Ok((MediaKind::VoiceOut, _, _, payload)) = media::decode(&bytes)
                    && let Some(play) = &mut self.voice_out
                {
                    play(payload);
                }
                return Ok(None);
            }
            Some(Incoming::Closed) => return Err(closed(self.t.close_reason())),
            Some(Incoming::Text(t)) => t,
        };
        let event = BrainEvent::parse(&text)?;
        self.handle(&event)?;
        Ok(Some(event))
    }

    fn handle(&mut self, event: &BrainEvent) -> Result<(), String> {
        match event {
            BrainEvent::SessionCreated(c) => self.session = Some(c.session.clone()),
            BrainEvent::Label(l) => {
                if matches!(l.label.as_str(), "Paused" | "Listening") {
                    // The task ended. As on macOS, what is left never runs and
                    // nothing stays held; the brain forgets its holds here too.
                    self.queue.clear();
                    self.wake = None;
                    self.release_input();
                }
                self.labels.push(l.label.clone());
            }
            BrainEvent::Say(s) => self.said.push(s.text.clone()),
            BrainEvent::Error(e) => self.log.push(format!("brain error {}: {}", e.code, e.message)),
            BrainEvent::Commands(c) => {
                self.queue.extend(c.cmds.iter().cloned());
                self.run_queue()?;
            }
            BrainEvent::ConfirmRequest(r) => {
                let approved = if self.stopped {
                    false
                } else if let Some(ask) = &mut self.confirm_ask {
                    ask(r)
                } else {
                    self.cfg.confirm == ConfirmPolicy::Approve
                };
                self.log.push(format!("confirm {:?}: {}", approved, r.summary));
                self.send(
                    ev::CONFIRM_REPLY,
                    &ConfirmReply {
                        confirm_id: r.confirm_id.clone(),
                        approved,
                    },
                )?;
            }
            BrainEvent::AxQuery(q) => {
                // Target app in Private mode; refresh active external app in full-screen mode.
                if self.binding().is_none()
                    && let Some(fg_fn) = &mut self.fg_target_fn
                    && let Some(fg) = fg_fn()
                {
                    self.fg_target = Some(fg);
                }
                let (elements, frame) = match (self.binding().or(self.fg_target), self.frames.back().map(|(_, m)| *m)) {
                    (Some(target), Some(m)) => {
                        let tree = self.b.ax.tree(target, m.region, m.frame).unwrap_or_default();
                        (privacy::element_table(&tree, target, m.frame).0, Some(m.frame))
                    }
                    _ => (Vec::new(), None),
                };
                let app = match &self.cfg.scope {
                    CaptureScope::Private { name, .. } => Some(name.clone()),
                    CaptureScope::FullScreen { .. } => None,
                };
                self.send(
                    ev::AX_RESULT,
                    &AxResult {
                        query_id: q.query_id.clone(),
                        app,
                        elements,
                        frame,
                    },
                )?;
            }
            BrainEvent::TaskUpdated(_) | BrainEvent::LiveTranscript { .. } | BrainEvent::Other(_) => {}
        }
        Ok(())
    }

    /// Run queued commands up to a `wait` that is not over, and send their
    /// results. It never sleeps: frames, queries and stop go on meanwhile.
    fn run_queue(&mut self) -> Result<(), String> {
        while let Some(c) = self.queue.front().cloned() {
            // The user moves first: a takeover or Esc twice since the last
            // command NACKs the rest, which then never run.
            if self.poll_user()? != Decision::Ignore {
                break;
            }
            if let Ok(Line::Wait { ms }) = lines::parse(&c.line)
                && !self.stopped
            {
                let now = Instant::now();
                if now < *self.wake.get_or_insert(now + Duration::from_millis(ms)) {
                    break;
                }
                self.wake = None;
            }
            let result = self.execute(&c);
            self.finished.push(result);
            self.queue.pop_front();
        }
        self.send_results()
    }

    fn send_results(&mut self) -> Result<(), String> {
        if self.finished.is_empty() {
            return Ok(());
        }
        let results = std::mem::take(&mut self.finished);
        self.results.extend(results.iter().cloned());
        self.send(ev::COMMAND_RESULTS, &CommandResults { results })?;
        let _ = self.report_focus();
        Ok(())
    }

    fn execute(&mut self, c: &WireCommand) -> CommandResult {
        let outcome = self.run(c);
        self.last_cmd_id = Some(c.cmd_id.clone());
        self.last_action_at = Some(Instant::now());
        self.focus_settled_after_action = false;
        self.dirty_after_action = true;
        let at = self.now();
        match outcome {
            Ok(observed) => CommandResult {
                cmd_id: c.cmd_id.clone(),
                ok: true,
                at,
                error: None,
                observed: Some(observed),
            },
            Err(error) => CommandResult {
                cmd_id: c.cmd_id.clone(),
                ok: false,
                at,
                error: Some(error),
                observed: None,
            },
        }
    }

    fn run(&mut self, c: &WireCommand) -> Result<Value, String> {
        if self.stopped {
            return Err("bad_command: stopped by the user".into());
        }
        if self.draw_cue.is_some()
            && let Some(cue) = parse_overlay_cue_with_table(
                &c.line,
                self.frames.back().map(|(_, m)| m),
                self.last_table.as_ref().map(|(els, _)| els.as_slice()),
            )
        {
            if let Some(draw) = &mut self.draw_cue {
                draw(cue);
            }
            return Ok(json!({ "via": "overlay" }));
        }
        let line = lines::parse(&c.line).map_err(|e| format!("bad_command: {e}"))?;
        if !line.posts_input() {
            return Ok(json!({ "via": "noop" }));
        }
        let target = self.binding();
        safety::check_mode(self.cfg.mode, c.mode, self.cfg.drive_consent, target.is_some())?;
        if line.is_element() {
            return self.run_element(c, &line);
        }
        if matches!(&line, Line::Release { key } if key == "all") {
            if self.cfg.mode == Mode::DryRun {
                return Ok(json!({ "via": "dry-run", "planned": ["release all"] }));
            }
            // The brain's own `release all` ends a drag where the pointer is.
            let released = self.release(false);
            return Ok(json!({ "via": "hid-events", "released": released }));
        }
        if let Line::Open { target } = &line {
            return self.open(target);
        }
        let seq = c.frame_seq.or(c.seq).ok_or("no_frame_mapping")?;
        let mapping = self
            .frames
            .iter()
            .find(|(s, _)| *s == seq)
            .map(|(_, m)| *m)
            .ok_or("no_frame_mapping")?;
        let events = plan::plan(&line, &mapping)?;
        if self.cfg.mode == Mode::DryRun {
            let planned: Vec<String> = events.iter().map(ToString::to_string).collect();
            return Ok(json!({ "via": "dry-run", "planned": planned }));
        }
        match self.b.input.post(&events, self.cfg.mode, target) {
            Ok(via) => Ok(json!({ "via": via })),
            Err(e) => {
                // Part of the events may have gone out: let go of anything
                // the agent still holds before reporting the failure.
                let released = self.release_input();
                if !released.is_empty() {
                    self.log.push(format!("released after a failed post: {released:?}"));
                }
                if self.cfg.platform.as_deref() == Some("windows")
                    && self.cfg.mode == Mode::Background
                    && e == "off_target_window"
                    && let Some(hint) = refusal_hint(&events)
                {
                    self.refusals.push(InputRefusal {
                        cmd_id: c.cmd_id.clone(),
                        hint,
                    });
                }
                Err(e)
            }
        }
    }

    /// Let go of every key and button the agent holds (drive mode), as a stop
    /// does: a held mouse button goes back to where it went down first.
    /// Returns the names released; a failure is logged, never fatal.
    pub fn release_input(&mut self) -> Vec<String> {
        self.release(true)
    }

    fn release(&mut self, back: bool) -> Vec<String> {
        if self.cfg.mode.posts_nothing() {
            return Vec::new();
        }
        let res = if back {
            self.b.input.let_go()
        } else {
            self.b.input.release_all()
        };
        match res {
            Ok(names) => names,
            Err(e) => {
                self.log.push(format!("release failed: {e}"));
                Vec::new()
            }
        }
    }

    /// The OS user-input monitor, polled between brain messages and before
    /// every command.
    pub fn set_user_monitor(&mut self, monitor: UserMonitor) {
        self.monitor = Some(monitor);
    }

    /// Feed everything the user did since the last poll to the session.
    /// Returns the strongest decision (KillAll over Interrupt over Ignore).
    pub fn poll_user(&mut self) -> Result<Decision, String> {
        let events = match self.monitor.as_mut() {
            Some(m) => m(),
            None => return Ok(Decision::Ignore),
        };
        let mut strongest = Decision::Ignore;
        for e in events {
            match self.on_user_event(e)? {
                Decision::KillAll => strongest = Decision::KillAll,
                Decision::Interrupt if strongest == Decision::Ignore => strongest = Decision::Interrupt,
                _ => {}
            }
        }
        Ok(strongest)
    }

    /// `open "name"`: launches an app, folder, or URL via the OS open handler when wired.
    /// Private mode restricts `open` to the bound app (`Notepad` is `notepad.exe`).
    fn open(&mut self, name: &str) -> Result<Value, String> {
        let app = |s: &str| s.trim().to_lowercase().trim_end_matches(".exe").to_string();
        if let CaptureScope::Private { name: target, .. } = &self.cfg.scope
            && app(name) != app(target)
        {
            return Err("off_target_app".into());
        }
        if self.cfg.mode == Mode::DryRun {
            return Ok(json!({ "via": "dry-run", "planned": ["open"] }));
        }
        if self.cfg.mode == Mode::Guide {
            return Err("bad_command: guide mode never opens apps".into());
        }
        if let Some(open_fn) = &mut self.open_fn {
            let kind = open_fn(name)?;
            let wire_kind = match kind {
                "url" | "url-in-app" => "url",
                "folder" => "folder",
                _ => "app",
            };
            return Ok(json!({ "via": kind, "open": wire_kind }));
        }
        Err("bad_command: this client cannot open apps or folders yet".into())
    }

    fn run_element(&mut self, c: &WireCommand, line: &Line) -> Result<Value, String> {
        let target = self.binding().or(self.fg_target).ok_or("no_target_app")?;
        let r = c.element.as_ref().ok_or("bad_command: element line without a table")?;
        let n = match line {
            Line::PressElement { n } | Line::TypeElement { n, .. } | Line::FocusElement { n } => *n,
            _ => unreachable!(),
        };
        if n != r.n {
            return Err("bad_command: element id differs from the table reference".into());
        }
        let (_, table) = self.tables.iter().find(|(t, _)| *t == r.table).ok_or("stale_target")?;
        let el = table.iter().find(|e| e.n == Some(n)).cloned().ok_or("stale_target")?;
        // Re-read: the element must still be there with the same role, name and frame.
        let m = self.frames.back().map(|(_, m)| *m).ok_or("no_frame_mapping")?;
        let tree = self.b.ax.tree(target, m.region, m.frame)?;
        let (now, _) = privacy::element_table(&tree, target, m.frame);
        let same = |e: &AxElement| {
            e.role == el.role
                && (
                    e.title.as_ref(),
                    e.label.as_ref(),
                    e.placeholder.as_ref(),
                    e.id.as_ref(),
                ) == (
                    el.title.as_ref(),
                    el.label.as_ref(),
                    el.placeholder.as_ref(),
                    el.id.as_ref(),
                )
                && (e.x - el.x).abs() <= 1
                && (e.y - el.y).abs() <= 1
                && (e.w - el.w).abs() <= 1
                && (e.h - el.h).abs() <= 1
        };
        let current = now.into_iter().find(same).ok_or("stale_target")?;
        let action = match line {
            Line::PressElement { .. } => AxAction::Press,
            Line::FocusElement { .. } => AxAction::Focus,
            Line::TypeElement { text, .. } => AxAction::Insert(text.clone()),
            _ => unreachable!(),
        };
        if current.enabled == Some(false) && action != AxAction::Focus {
            return Err("element_disabled".into());
        }
        // Background mode must not steal foreground focus (#747): a Focus
        // action (or Press on a text field, which focuses) is refused
        // recoverably so the planner can use coordinates or ask for Drive.
        // Dry-run above already planned it without posting anything.
        if self.cfg.mode == Mode::Background
            && (matches!(action, AxAction::Focus)
                || (matches!(action, AxAction::Press)
                    && matches!(current.role.as_str(), "field" | "combobox" | "document")))
        {
            return Err(
                "background_focus: focusing would steal the foreground in Background mode; use coordinates or Drive mode"
                    .into(),
            );
        }
        let read_back = json!({ "role": current.role, "title": current.title, "label": current.label });
        if self.cfg.mode == Mode::DryRun {
            let verb = match action {
                AxAction::Press => "press",
                AxAction::Focus => "focus",
                AxAction::Insert(_) => "insert",
            };
            return Ok(json!({ "via": "dry-run", "planned": [format!("ax {verb} #{n}")], "element": read_back }));
        }
        let via = self.b.ax.act(target, &current, &action)?;
        Ok(json!({ "via": via, "element": read_back }))
    }

    /// Feed one user input event from the OS monitor. Esc twice stops the
    /// session for good; other user input NACKs what is in flight.
    ///
    /// Takeover follows the macOS client: it applies while commands are in
    /// flight or the agent holds a key or button, and not in background or
    /// guide mode (the user keeps working elsewhere there). Esc twice applies
    /// in every mode. Both let go of whatever the agent holds.
    pub fn on_user_event(&mut self, e: UserEvent) -> Result<Decision, String> {
        let interrupts = !matches!(self.cfg.mode, Mode::Background | Mode::Guide);
        let busy = interrupts && (!self.queue.is_empty() || !self.b.input.held().is_empty());
        let d = self.arbiter.observe(e, busy);
        let scope = match d {
            Decision::Ignore => return Ok(d),
            Decision::Interrupt => NackScope::UserInput,
            Decision::KillAll => {
                self.stopped = true;
                NackScope::Escape
            }
        };
        let released = self.release_input();
        self.wake = None;
        let cmd_ids: Vec<String> = self.queue.drain(..).map(|c| c.cmd_id).collect();
        let at = self.now();
        self.finished.extend(cmd_ids.iter().map(|id| CommandResult {
            cmd_id: id.clone(),
            ok: false,
            at,
            error: Some("bad_command: interrupted by the user".into()),
            observed: None,
        }));
        let nack = InputNack {
            scope,
            cmd_ids,
            released,
        };
        self.send(ev::INPUT_NACK, &nack)?;
        self.send_results()?;
        Ok(d)
    }

    /// `client.state` with the pointer and held keys. `frontmost` is the
    /// frontmost app instance; only the target's name is ever sent.
    pub fn send_state(
        &mut self,
        held: Vec<String>,
        pointer: Point,
        frontmost: Option<TargetBinding>,
    ) -> Result<(), String> {
        let state = ClientState {
            held,
            frontmost_app: privacy::frontmost_for_wire(frontmost, &self.cfg.scope),
            pointer,
            drive_consent: (self.cfg.mode == Mode::Drive).then_some(self.cfg.drive_consent),
            ax_focus: None,
        };
        self.send(ev::CLIENT_STATE, &state)
    }

    /// Report live UI focus (`client.state.ax_focus`) so the brain's safety gate
    /// knows whether `press enter` lands in a search/address bar or an unknown control.
    pub fn report_focus(&mut self) -> Result<(), String> {
        if self.binding().is_none()
            && let Some(fg_fn) = &mut self.fg_target_fn
            && let Some(fg) = fg_fn()
        {
            self.fg_target = Some(fg);
        }
        self.send_focus_state()
    }

    fn send_focus_state(&mut self) -> Result<(), String> {
        let bound = self.binding();
        let target = bound.or(self.fg_target);
        // In Private mode, restrict focus reads strictly to the bound target.
        // In full-screen mode pass `None` so Chromium/Electron child renderer
        // PIDs are not discarded (the OS backend still skips Ashborn's own PID
        // and never reads password field names or values).
        let mut ax_focus = self.b.ax.focused(bound);
        if let Some(f) = &mut ax_focus {
            f.after_cmd = self.last_cmd_id.clone();
        }
        // Must exceed brain `FOCUS_REPORT_LAG_S` (1.2s) so `dispatch.client_focus()`
        // stops treating the post-action focus report as pre-dating the action.
        const FOCUS_SETTLE_DELAY: Duration = Duration::from_millis(1250);
        let settled_now = self.last_action_at.is_some_and(|t| t.elapsed() >= FOCUS_SETTLE_DELAY);
        let needs_settle_refresh = settled_now && !self.focus_settled_after_action;

        let Some(ref focus_val) = ax_focus else {
            if self.last_focus_state.take().is_some() {
                if settled_now {
                    self.focus_settled_after_action = true;
                }
                let state = ClientState {
                    held: self.b.input.held(),
                    frontmost_app: privacy::frontmost_for_wire(target, &self.cfg.scope),
                    pointer: self.b.input.pointer().unwrap_or(Point { x: 0.0, y: 0.0 }),
                    drive_consent: (self.cfg.mode == Mode::Drive).then_some(self.cfg.drive_consent),
                    ax_focus: None,
                };
                return self.send(ev::CLIENT_STATE, &state);
            }
            return Ok(());
        };
        if !needs_settle_refresh && self.last_focus_state.as_ref() == Some(focus_val) {
            return Ok(());
        }
        self.last_focus_state = Some(focus_val.clone());
        if settled_now {
            self.focus_settled_after_action = true;
        }
        let state = ClientState {
            held: self.b.input.held(),
            frontmost_app: privacy::frontmost_for_wire(target, &self.cfg.scope),
            pointer: self.b.input.pointer().unwrap_or(Point { x: 0.0, y: 0.0 }),
            drive_consent: (self.cfg.mode == Mode::Drive).then_some(self.cfg.drive_consent),
            ax_focus,
        };
        self.send(ev::CLIENT_STATE, &state)
    }

    /// The CLI prints these once at exit, after releasing input.
    pub fn refusal_hints(&self) -> impl Iterator<Item = String> + '_ {
        self.refusals.iter().map(|r| format!("{}: {}", r.cmd_id, r.hint))
    }
}

/// Exit, an error or a panic: never leave a key or button down.
impl<T: Transport> Drop for Client<T> {
    fn drop(&mut self) {
        let _ = self.release_input();
    }
}

fn jpeg_sig(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let len = bytes.len();
    hash ^= len as u64;
    hash = hash.wrapping_mul(0x0100_0000_01b3);
    if len == 0 {
        return hash;
    }
    let step = (len / 256).max(1);
    let mut i = 0usize;
    while i < len {
        hash ^= bytes[i] as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
        i += step;
    }
    hash
}

fn unescape_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Split off the first quoted `"..."` string (with `\"`, `\\`, `\n` unescaping)
/// and return `(before_quote, Option<text>, after_quote)`.
fn extract_quoted(input: &str) -> (&str, Option<String>, &str) {
    let Some(start) = input.find('"') else {
        return (input, None, "");
    };
    let bytes = input.as_bytes();
    let mut i = start + 1;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
        } else if b == b'\\' {
            escaped = true;
        } else if b == b'"' {
            let text = unescape_quoted(&input[start + 1..i]);
            return (&input[..start], Some(text), &input[i + 1..]);
        }
        i += 1;
    }
    (&input[..start], None, "")
}

/// Parse a named color (`draw.py` `COLORS`) or `#RRGGBB[AA]` hex token into `[r, g, b]`.
pub fn parse_overlay_color(raw: &str) -> Option<[u8; 3]> {
    let val = raw
        .trim()
        .strip_prefix("color=")
        .unwrap_or(raw.trim())
        .to_ascii_lowercase();
    if let Some(hex) = val.strip_prefix('#')
        && (hex.len() == 6 || hex.len() == 8)
    {
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        return Some([r, g, b]);
    }
    match val.as_str() {
        "red" => Some([235, 64, 52]),
        "orange" => Some([255, 98, 51]),
        "yellow" => Some([245, 194, 42]),
        "green" => Some([52, 199, 89]),
        "mint" => Some([0, 199, 190]),
        "teal" => Some([48, 176, 199]),
        "cyan" => Some([50, 173, 230]),
        "blue" => Some([0, 122, 255]),
        "indigo" => Some([88, 86, 214]),
        "purple" => Some([175, 82, 222]),
        "pink" => Some([255, 45, 85]),
        "brown" => Some([162, 132, 94]),
        "gray" => Some([142, 142, 147]),
        "white" => Some([255, 255, 255]),
        "black" => Some([28, 23, 21]),
        _ => None,
    }
}

#[cfg(test)]
fn parse_overlay_cue(raw: &str, mapping: Option<&Mapping>) -> Option<OverlayCue> {
    match parse_overlay_cue_with_table(raw, mapping, None)? {
        OverlayCue::Styled { cue, .. } => Some(*cue),
        other => Some(other),
    }
}

fn parse_overlay_cue_with_table(
    raw: &str,
    mapping: Option<&Mapping>,
    elements: Option<&[AxElement]>,
) -> Option<OverlayCue> {
    let trimmed = raw.trim();
    let end = trimmed.find(char::is_whitespace).unwrap_or(trimmed.len());
    let (verb, rest) = trimmed.split_at(end);
    let verb = verb.to_ascii_lowercase();
    let rest = rest.trim();

    if verb == "clear" && rest.is_empty() {
        return Some(OverlayCue::Clear);
    }

    let (before_q, quoted, after_q) = extract_quoted(rest);
    let label = quoted.unwrap_or_default();

    // Extract optional `@id`, `color=...`, `width=N`, and `keep` tokens.
    let mut id: Option<String> = None;
    let mut color: Option<[u8; 3]> = None;
    let mut keep = false;
    let mut width_opt: Option<f64> = None;
    for tok in after_q.split_whitespace().chain(before_q.split_whitespace()) {
        if let Some(name) = tok.strip_prefix('@').filter(|s| !s.is_empty()) {
            id = Some(name.to_string());
        } else if let Some(c) = tok.strip_prefix("color=") {
            color = parse_overlay_color(c);
        } else if let Some(w) = tok.strip_prefix("width=") {
            width_opt = w.parse::<f64>().ok().map(|v| v.clamp(1.0, 24.0));
        } else if tok.eq_ignore_ascii_case("keep") {
            keep = true;
        }
    }

    if verb == "erase" {
        return Some(OverlayCue::Erase { id });
    }
    if verb == "answer" && !label.trim().is_empty() {
        return Some(OverlayCue::Answer { text: label });
    }

    let tokens: Vec<&str> = before_q
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|t| !t.is_empty())
        .collect();

    let to_pt = |px: f64, py: f64| -> (f64, f64) {
        if let Some(m) = mapping
            && let Ok(p) = m.to_global(px.round() as i64, py.round() as i64)
        {
            return p;
        }
        (px, py)
    };
    let scale = mapping.map(|m| m.region[2] / m.frame[0].max(1) as f64).unwrap_or(1.0);

    let lookup_el = |tok: &str| -> Option<(f64, f64, f64, f64)> {
        let n: u32 = tok.strip_prefix('#')?.parse().ok()?;
        let el = elements?.iter().find(|e| e.n == Some(n))?;
        let (x, y) = to_pt(el.x as f64, el.y as f64);
        Some((x, y, (el.w as f64 * scale).max(12.0), (el.h as f64 * scale).max(12.0)))
    };

    // Strip trailing option tokens like `@id`, `color=...`, `keep`, `straight`.
    let nums: Vec<f64> = tokens
        .iter()
        .filter(|t| !t.starts_with('@') && !t.starts_with('#') && !t.contains('='))
        .filter_map(|t| t.parse::<f64>().ok())
        .collect();
    let el_rect = tokens.iter().find_map(|t| lookup_el(t));

    let wrap_style = |cue: OverlayCue| -> OverlayCue {
        if id.is_some() || color.is_some() || keep {
            OverlayCue::Styled {
                cue: Box::new(cue),
                id: id.clone(),
                color,
                keep,
            }
        } else {
            cue
        }
    };

    let cue = match verb.as_str() {
        "point" if nums.len() >= 2 => {
            let (x, y) = to_pt(nums[0], nums[1]);
            Some(OverlayCue::Point { x, y })
        }
        "circle" => {
            if let Some((x, y, w, h)) = el_rect {
                Some(OverlayCue::Circle {
                    x: x + w * 0.5,
                    y: y + h * 0.5,
                    r: (w.max(h) * 0.55).max(14.0),
                    label,
                })
            } else if nums.len() >= 3 {
                let (x, y) = to_pt(nums[0], nums[1]);
                Some(OverlayCue::Circle {
                    x,
                    y,
                    r: (nums[2] * scale).max(12.0),
                    label,
                })
            } else {
                None
            }
        }
        "ellipse" => {
            if let Some((x, y, w, h)) = el_rect {
                Some(OverlayCue::Ellipse { x, y, w, h, label })
            } else if nums.len() >= 4 {
                let (x, y) = to_pt(nums[0], nums[1]);
                Some(OverlayCue::Ellipse {
                    x,
                    y,
                    w: (nums[2] * scale).max(12.0),
                    h: (nums[3] * scale).max(12.0),
                    label,
                })
            } else {
                None
            }
        }
        "arrow" => {
            if let Some((x, y, w, h)) = el_rect {
                let cx = x + w * 0.5;
                let cy = y + h * 0.5;
                Some(OverlayCue::Arrow {
                    x1: (cx - 56.0).max(8.0),
                    y1: (cy - 44.0).max(8.0),
                    x2: cx,
                    y2: cy,
                    label,
                })
            } else if nums.len() >= 4 {
                let (x1, y1) = to_pt(nums[0], nums[1]);
                let (x2, y2) = to_pt(nums[2], nums[3]);
                Some(OverlayCue::Arrow { x1, y1, x2, y2, label })
            } else {
                None
            }
        }
        "line" if nums.len() >= 4 => {
            let (x1, y1) = to_pt(nums[0], nums[1]);
            let (x2, y2) = to_pt(nums[2], nums[3]);
            Some(OverlayCue::Line { x1, y1, x2, y2 })
        }
        "stroke" if nums.len() >= 4 => {
            let pts: Vec<(f64, f64)> = nums.chunks_exact(2).map(|p| to_pt(p[0], p[1])).collect();
            Some(OverlayCue::Stroke {
                pts,
                width: width_opt.unwrap_or(3.5),
                marker: false,
            })
        }
        "pen" | "marker" if nums.len() >= 4 => {
            let mut cx = nums[0];
            let mut cy = nums[1];
            let mut pts = vec![to_pt(cx, cy)];
            for d in nums[2..].chunks_exact(2) {
                cx += d[0];
                cy += d[1];
                pts.push(to_pt(cx, cy));
            }
            let is_marker = verb == "marker";
            Some(OverlayCue::Stroke {
                pts,
                width: width_opt.unwrap_or(if is_marker { 14.0 } else { 3.0 }),
                marker: is_marker,
            })
        }
        "highlight" | "box" => {
            if let Some((x, y, w, h)) = el_rect {
                Some(OverlayCue::Box { x, y, w, h, label })
            } else if nums.len() >= 4 {
                let (x, y) = to_pt(nums[0], nums[1]);
                Some(OverlayCue::Box {
                    x,
                    y,
                    w: (nums[2] * scale).max(12.0),
                    h: (nums[3] * scale).max(12.0),
                    label,
                })
            } else {
                None
            }
        }
        "step" => {
            let k = nums.first().copied().unwrap_or(1.0).round().clamp(1.0, 99.0) as u32;
            if let Some((x, y, _, _)) = el_rect {
                Some(OverlayCue::Step { k, x, y, label })
            } else if nums.len() >= 3 {
                let (x, y) = to_pt(nums[1], nums[2]);
                Some(OverlayCue::Step { k, x, y, label })
            } else {
                None
            }
        }
        "label" | "text" | "card" if !label.trim().is_empty() => {
            if let Some((x, y, _, _)) = el_rect {
                Some(OverlayCue::Label { x, y, text: label })
            } else if nums.len() >= 2 {
                let (x, y) = to_pt(nums[0], nums[1]);
                Some(OverlayCue::Label { x, y, text: label })
            } else {
                None
            }
        }
        _ => None,
    }?;
    Some(wrap_style(cue))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_hint_needs_one_unambiguous_input_family() {
        use crate::lines::parse;
        use crate::plan::plan;
        let m = Mapping {
            region: [0.0, 0.0, 10.0, 10.0],
            frame: [10, 10],
        };
        let planned = |l: &str| plan(&parse(l).unwrap(), &m).unwrap();
        assert_eq!(refusal_hint(&planned("click 1 1")), Some(POINTER_REFUSAL_HINT));
        assert_eq!(refusal_hint(&planned(r#"type "x""#)), Some(KEYBOARD_REFUSAL_HINT));
        assert_eq!(refusal_hint(&planned("press a")), Some(KEYBOARD_REFUSAL_HINT));
        assert_eq!(refusal_hint(&planned("wait 10")), None, "sleeps only");
        assert_eq!(refusal_hint(&[]), None, "nothing to post");
        let mixed = [planned("click 1 1"), planned("press a")].concat();
        assert_eq!(refusal_hint(&mixed), None, "both families: no guess");
    }

    #[test]
    fn confirm_handler_approves_or_denies_interactively() {
        use crate::fakes;
        use crate::protocol::{encode, ev};
        use crate::transport::{Incoming, mem_pair};

        let (transport, mut brain) = mem_pair();
        let mut c = Client::new(ClientConfig::new("test"), transport, fakes::backends(None).0);
        c.set_confirm_handler(Box::new(|r| r.summary.contains("allow")));
        let created = json!({"session": "s_1", "brain": "test"});
        brain
            .send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created))
            .unwrap();
        c.start(Duration::from_secs(1)).unwrap();
        // Drain client's initial session.create message.
        let _ = brain.recv(Duration::from_secs(1)).unwrap();

        let ask_yes = json!({"confirm_id": "c_1", "cmd_id": "m_1", "summary": "allow typing", "countdown_s": 10.0});
        brain
            .send_text(encode(ev::CONFIRM_REQUEST, Some("s_1"), 0.1, 2, &ask_yes))
            .unwrap();
        c.pump(Duration::from_secs(1)).unwrap();
        let Some(Incoming::Text(reply1)) = brain.recv(Duration::from_secs(1)).unwrap() else {
            panic!("expected confirm.reply 1");
        };
        assert!(reply1.contains("\"approved\":true"), "{reply1}");

        let ask_no = json!({"confirm_id": "c_2", "cmd_id": "m_2", "summary": "send message", "countdown_s": 10.0});
        brain
            .send_text(encode(ev::CONFIRM_REQUEST, Some("s_1"), 0.2, 3, &ask_no))
            .unwrap();
        c.pump(Duration::from_secs(1)).unwrap();
        let Some(Incoming::Text(reply2)) = brain.recv(Duration::from_secs(1)).unwrap() else {
            panic!("expected confirm.reply 2");
        };
        assert!(reply2.contains("\"approved\":false"), "{reply2}");
    }

    #[test]
    fn binary_voice_out_frame_reaches_voice_handler() {
        use std::cell::RefCell;
        use std::rc::Rc;

        use crate::fakes;
        use crate::media::{self, MediaKind};
        use crate::protocol::{encode, ev};
        use crate::transport::mem_pair;

        let (transport, mut brain) = mem_pair();
        let mut c = Client::new(ClientConfig::new("test"), transport, fakes::backends(None).0);
        let received = Rc::new(RefCell::new(Vec::<u8>::new()));
        let rec_clone = Rc::clone(&received);
        c.set_voice_handler(Box::new(move |pcm| rec_clone.borrow_mut().extend_from_slice(pcm)));
        let created = json!({"session": "s_1", "brain": "test"});
        brain
            .send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created))
            .unwrap();
        c.start(Duration::from_secs(1)).unwrap();

        let audio = media::encode(MediaKind::VoiceOut, 0.5, 1, &[1, 2, 3, 4]);
        brain.send_binary(audio).unwrap();
        c.pump(Duration::from_secs(1)).unwrap();
        assert_eq!(*received.borrow(), vec![1, 2, 3, 4]);
    }

    #[test]
    fn parse_overlay_cue_maps_v1_draw_and_point_lines() {
        let m = Mapping {
            region: [0.0, 0.0, 1920.0, 1080.0],
            frame: [960, 540],
        };
        assert_eq!(
            parse_overlay_cue("circle 100 50 25 \"Check here\"", Some(&m)),
            Some(OverlayCue::Circle {
                x: 201.0,
                y: 101.0,
                r: 50.0,
                label: "Check here".into(),
            })
        );
        assert_eq!(
            parse_overlay_cue("arrow 10 20 110 220", Some(&m)),
            Some(OverlayCue::Arrow {
                x1: 21.0,
                y1: 41.0,
                x2: 221.0,
                y2: 441.0,
                label: String::new(),
            })
        );
        assert_eq!(parse_overlay_cue("clear", Some(&m)), Some(OverlayCue::Clear));
        assert_eq!(parse_overlay_cue("click 10 20", Some(&m)), None);
        assert_eq!(
            parse_overlay_cue("ellipse 10 20 50 30 \"Oval\" @ov1 color=orange", Some(&m)),
            Some(OverlayCue::Ellipse {
                x: 21.0,
                y: 41.0,
                w: 100.0,
                h: 60.0,
                label: "Oval".into(),
            })
        );
        assert_eq!(
            parse_overlay_cue("step 2 50 60 \"Click Save\"", Some(&m)),
            Some(OverlayCue::Step {
                k: 2,
                x: 101.0,
                y: 121.0,
                label: "Click Save".into(),
            })
        );
        assert_eq!(
            parse_overlay_cue(r#"answer "Line 1\nLine 2""#, Some(&m)),
            Some(OverlayCue::Answer {
                text: "Line 1\nLine 2".into(),
            })
        );
        assert_eq!(
            parse_overlay_cue("erase @ov1", Some(&m)),
            Some(OverlayCue::Erase { id: Some("ov1".into()) })
        );
        let el = AxElement {
            n: Some(7),
            role: "button".into(),
            title: Some("Save".into()),
            label: None,
            value: None,
            placeholder: None,
            enabled: Some(true),
            dialog: None,
            id: None,
            x: 100,
            y: 40,
            w: 60,
            h: 20,
        };
        assert_eq!(
            parse_overlay_cue_with_table("box #7 \"Save here\"", Some(&m), Some(&[el])),
            Some(OverlayCue::Box {
                x: 201.0,
                y: 81.0,
                w: 120.0,
                h: 40.0,
                label: "Save here".into(),
            })
        );
        assert_eq!(parse_overlay_color("blue"), Some([0, 122, 255]));
        assert_eq!(parse_overlay_color("color=#ff6233aa"), Some([255, 98, 51]));
        assert_eq!(
            parse_overlay_cue_with_table("circle 10 20 15 @c1 color=green keep", Some(&m), None),
            Some(OverlayCue::Styled {
                cue: Box::new(OverlayCue::Circle {
                    x: 21.0,
                    y: 41.0,
                    r: 30.0,
                    label: String::new(),
                }),
                id: Some("c1".into()),
                color: Some([52, 199, 89]),
                keep: true,
            })
        );
        assert_eq!(
            parse_overlay_cue("marker 10 20 30 0 0 10 width=12", Some(&m)),
            Some(OverlayCue::Stroke {
                pts: vec![(21.0, 41.0), (81.0, 41.0), (81.0, 61.0)],
                width: 12.0,
                marker: true,
            })
        );
    }

    #[test]
    fn fullscreen_never_sends_ax_elements_and_refreshes_fg_target() {
        use crate::fakes;
        use crate::transport::{Incoming, mem_pair};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (t, mut peer) = mem_pair();
        let cfg = ClientConfig::new("ashborn-windows/0.3");
        let mut c = Client::new(cfg, t, fakes::backends(None).0);
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_bg = Arc::clone(&calls);
        c.set_foreground_target_handler(Box::new(move || {
            calls_bg.fetch_add(1, Ordering::Relaxed);
            Some(TargetBinding { pid: 42, start_time: 7 })
        }));
        assert!(c.capture_once().unwrap());
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(c.fg_target, Some(TargetBinding { pid: 42, start_time: 7 }));
        // Should see binary ScreenFrame + frame.meta, never ax.elements.
        while let Ok(Some(msg)) = peer.recv(Duration::from_millis(20)) {
            if let Incoming::Text(text) = msg {
                assert!(
                    !text.contains(ev::AX_ELEMENTS),
                    "unexpected ax.elements in full-screen: {text}"
                );
            }
        }
    }

    #[test]
    fn start_live_and_send_audio_in_match_protocol() {
        use crate::fakes;
        use crate::media::{self, MediaKind};
        use crate::transport::{Incoming, mem_pair};

        let (t, mut peer) = mem_pair();
        let cfg = ClientConfig::new("test");
        let mut c = Client::new(cfg, t, fakes::backends(None).0);
        c.start_live(Some("gemini:live"), true).unwrap();
        let Some(Incoming::Text(msg)) = peer.recv(Duration::from_millis(50)).unwrap() else {
            panic!("expected live.start envelope");
        };
        assert!(msg.contains(ev::LIVE_START));
        assert!(msg.contains("gemini:live"));

        c.send_audio_in(&[1, 2, 3, 4]).unwrap();
        let Some(Incoming::Binary(bin)) = peer.recv(Duration::from_millis(50)).unwrap() else {
            panic!("expected AudioIn binary frame");
        };
        let (kind, _, seq, payload) = media::decode(&bin).unwrap();
        assert_eq!(kind, MediaKind::AudioIn);
        assert_eq!(seq, 1);
        assert_eq!(payload, &[1, 2, 3, 4]);
    }

    #[test]
    fn duplicate_idle_frame_is_skipped_and_post_action_frame_is_sent() {
        use crate::fakes;
        use crate::transport::mem_pair;

        let (t, _peer) = mem_pair();
        let cfg = ClientConfig::new("test");
        let mut c = Client::new(cfg, t, fakes::backends(None).0);
        assert!(c.capture_if_changed().unwrap());
        assert!(!c.capture_if_changed().unwrap());
        c.dirty_after_action = true;
        assert!(c.capture_if_changed().unwrap());
    }

    #[test]
    fn open_handler_executes_in_drive_and_refuses_in_guide() {
        use crate::fakes;
        use crate::transport::mem_pair;

        let (t1, _) = mem_pair();
        let mut cfg = ClientConfig::new("test");
        cfg.mode = Mode::Drive;
        let mut c = Client::new(cfg, t1, fakes::backends(None).0);
        c.set_open_handler(Box::new(|name| {
            assert_eq!(name, "youtube in brave");
            Ok("url-in-app")
        }));
        let res = c.open("youtube in brave").unwrap();
        assert_eq!(res["via"], "url-in-app");
        assert_eq!(res["open"], "url");

        let (t2, _) = mem_pair();
        let mut cfg2 = ClientConfig::new("test");
        cfg2.mode = Mode::Guide;
        let mut c2 = Client::new(cfg2, t2, fakes::backends(None).0);
        c2.set_open_handler(Box::new(|_| Ok("app")));
        assert!(c2.open("notepad").is_err());
    }

    #[test]
    fn focus_resends_once_after_settle_delay_and_clears_on_none() {
        use crate::backend::Accessibility;
        use crate::fakes;
        use crate::privacy::{AxNode, TargetBinding};
        use crate::protocol::{AxElement, AxFocus};
        use crate::transport::{Incoming, mem_pair};
        use std::sync::{Arc, Mutex};

        struct StubAx(Arc<Mutex<Option<AxFocus>>>);
        impl Accessibility for StubAx {
            fn tree(&mut self, _: TargetBinding, _: [f64; 4], _: [u32; 2]) -> Result<Vec<AxNode>, String> {
                Ok(Vec::new())
            }
            fn act(
                &mut self,
                _: TargetBinding,
                _: &AxElement,
                _: &crate::backend::AxAction,
            ) -> Result<&'static str, String> {
                Err("unused".into())
            }
            fn focused(&mut self, _: Option<TargetBinding>) -> Option<AxFocus> {
                self.0.lock().unwrap().clone()
            }
        }

        let focus = Arc::new(Mutex::new(Some(AxFocus {
            role: "AXSearchField".into(),
            title: "Search".into(),
            context: None,
            after_cmd: None,
        })));
        let (t, mut peer) = mem_pair();
        let mut backends = fakes::backends(None).0;
        backends.ax = Box::new(StubAx(Arc::clone(&focus)));
        let mut c = Client::new(ClientConfig::new("test"), t, backends);
        c.last_cmd_id = Some("c_000000000001".into());
        c.last_action_at = Some(Instant::now());
        c.focus_settled_after_action = false;

        // First call sends immediately (pre-settle).
        c.report_focus().unwrap();
        assert!(matches!(
            peer.recv(Duration::from_millis(50)),
            Ok(Some(Incoming::Text(_)))
        ));

        // Immediate repeat is deduplicated before the settle delay.
        c.report_focus().unwrap();
        assert!(matches!(peer.recv(Duration::from_millis(20)), Ok(None)));

        // Once past FOCUS_REPORT_LAG_S (1.2s), it re-sends once even with identical focus.
        c.last_action_at = Instant::now().checked_sub(Duration::from_millis(1300));
        c.report_focus().unwrap();
        assert!(matches!(
            peer.recv(Duration::from_millis(50)),
            Ok(Some(Incoming::Text(_)))
        ));
        assert!(c.focus_settled_after_action);

        // Subsequent unchanged call is deduplicated again.
        c.report_focus().unwrap();
        assert!(matches!(peer.recv(Duration::from_millis(20)), Ok(None)));

        // Transitioning from Some -> None emits one clear report and then stays quiet.
        *focus.lock().unwrap() = None;
        c.report_focus().unwrap();
        let Ok(Some(Incoming::Text(msg))) = peer.recv(Duration::from_millis(50)) else {
            panic!("expected focus clear client.state");
        };
        assert!(!msg.contains("AXSearchField"));
        c.report_focus().unwrap();
        assert!(matches!(peer.recv(Duration::from_millis(20)), Ok(None)));
    }
}
