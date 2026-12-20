<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/ashborn-logo-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="assets/ashborn-logo-light.png">
    <img src="assets/ashborn-logo-light.png" alt="Ashborn" width="320">
  </picture>
</h1>

<p align="center">
  <a href="https://github.com/adityaanand-tech/freefall/actions/workflows/ci.yml"><img src="https://github.com/adityaanand-tech/freefall/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/adityaanand-tech/freefall/releases/latest"><img src="https://img.shields.io/badge/release-v0.3.10-FF6233" alt="Release v0.3.10"></a>
  <a href="LICENSE-APACHE"><img src="https://img.shields.io/badge/license-Apache--2.0%20%2F%20MIT-blue" alt="License: Apache-2.0 and MIT"></a>
  <img src="https://img.shields.io/badge/Windows-10%2F11%20x64-0078D4?logo=windows" alt="Windows 10/11 x64">
  <img src="https://img.shields.io/badge/macOS-14%2B%20Apple%20silicon-black?logo=apple" alt="macOS 14 or later">
  <img src="https://img.shields.io/badge/Linux-x86__64%20AppImage-555555?logo=linux" alt="Linux x86_64">
</p>

<p align="center">
  <b>Talk, it clicks. An open-source, model-agnostic voice and screen agent for Windows, macOS, and Linux.</b>
</p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="#windows-desktop-app">Windows</a> ·
  <a href="#macos-app">macOS</a> ·
  <a href="#how-it-works">How it works</a> ·
  <a href="#modes">Modes</a> ·
  <a href="#models--providers">Models</a> ·
  <a href="#use-from-other-agents-mcp">MCP</a> ·
  <a href="#safety">Safety</a>
</p>

<p align="center">
  <img src="assets/ashborn-hook-talk-small.gif" alt="Ashborn in motion: speak a request and Ashborn moves to the right spot on screen and acts." width="440">
</p>

---

**Ashborn** streams your screen and voice to the model you choose — OpenAI, Anthropic, Google Gemini, OpenRouter, DeepSeek, or a local model via Ollama / LM Studio / vLLM — executes commands line by line as they arrive, and routes quick checks (risk, done, addressed-to-me) to a fast decision model so the main planner only plans.

> This project was originally improved for Windows from [https://github.com/walidboulanouar/freefall](https://github.com/walidboulanouar/freefall).

- **Free & open-source (`Apache-2.0` / `MIT`).** Ashborn additions are licensed under Apache 2.0; upstream Freefall code remains MIT. Bring your own API key, local model, or use offline **Demo** mode.
- **Native desktop clients.** Native **Rust / Win32** app on Windows, native **SwiftUI** menu-bar app on macOS, and **Rust / X11+Wayland** AppImage on Linux.
- **Safe by default.** Background mode keeps your pointer yours, risky actions ask first, password fields are never read, and **Esc Esc** stops everything immediately.

## Install

Latest release: **[v0.3.10](https://github.com/adityaanand-tech/freefall/releases/latest)**

<p align="center">
  <a href="https://github.com/adityaanand-tech/freefall/releases/latest/download/Ashborn-windows-x64.msi"><img src="https://img.shields.io/badge/Download-Windows%20(.msi)-0078D4?style=for-the-badge&logo=windows" alt="Download Ashborn for Windows (MSI)"></a>
  &nbsp;
  <a href="https://github.com/adityaanand-tech/freefall/releases/latest/download/Ashborn-macOS.dmg"><img src="https://img.shields.io/badge/Download-macOS%20(.dmg)-000000?style=for-the-badge&logo=apple" alt="Download Ashborn for macOS (DMG)"></a>
  &nbsp;
  <a href="https://github.com/adityaanand-tech/freefall/releases/latest/download/Ashborn-linux-x86_64.AppImage"><img src="https://img.shields.io/badge/Download-Linux%20(.AppImage)-333333?style=for-the-badge&logo=linux" alt="Download Ashborn for Linux (AppImage)"></a>
</p>

### Windows (x64)

1. Download **`Ashborn-windows-x64.msi`** from the [latest release](https://github.com/adityaanand-tech/freefall/releases/latest) and run it (the installer is currently unsigned — if SmartScreen prompts, click **More info → Run anyway**).
2. Launch **Ashborn** from the Desktop shortcut (native desktop window) or **Start menu → Ashborn** (CLI launcher).
3. On first launch, open **Settings**, choose a model and paste your API key (encrypted with Windows DPAPI), or select **Offline Demo** to try Ashborn with no key.

To build the Windows MSI from source (requires Rust `stable-x86_64-pc-windows-gnu` or MSVC, Python 3.13, and PowerShell 7):

```powershell
git clone https://github.com/adityaanand-tech/freefall.git
cd freefall
pwsh -NoProfile -ExecutionPolicy Bypass -File clients\windows\packaging\build-msi.ps1
```

### macOS (14+, Apple silicon)

1. Download **`Ashborn-macOS.dmg`** from the [latest release](https://github.com/adityaanand-tech/freefall/releases/latest), drag Ashborn to **Applications**, and open it.
2. Since the DMG is not yet Developer ID notarized, approve the first launch in **System Settings → Privacy & Security → Open Anyway** (on macOS 14, right-click → **Open**).
3. Onboarding walks through Screen Recording, Accessibility, and Microphone permissions for **Ashborn**.

Intel Macs are not supported ([details](#intel-mac)). To build from source (Command Line Tools + Python 3.11+ or [uv](https://docs.astral.sh/uv/)):

```bash
git clone https://github.com/adityaanand-tech/freefall.git && cd freefall
make app                      # Python brain in .venv + Ashborn.app
open app/build/Ashborn.app
```

### Linux (x86_64)

```bash
chmod +x Ashborn-linux-x86_64.AppImage
# Terminal 1: start the offline demo brain
ashborn brain --provider fake:demo --decider local
# Terminal 2: test with simulated desktop
./Ashborn-linux-x86_64.AppImage --fake --mode dry-run --text hi
```

### Python CLI Only

```bash
python3 -m venv .venv
source .venv/bin/activate     # Windows: .venv\Scripts\Activate.ps1
pip install -e ".[dev,voice]"
ashborn doctor
ashborn run --provider fake:demo --decider local --text "scroll down"
```

---

## Windows Desktop App

Built in native Rust + Win32 (`clients/windows/`), designed to match the macOS SwiftUI interface and ship as a self-contained MSI with a bundled PSF-signed Python 3.13 brain and hash-locked wheels (no Visual C++ runtime DLL required).

| Capability | Windows Implementation |
|---|---|
| **Modern Light UI** | `#FFFFFF` surface, `#F2F3F5` sunken tracks/cards, Canopy coral `#FF6233`, DropMark icon, 4-pill mode switcher, double-buffered rendering, per-monitor DPI scaling (`WM_DPICHANGED`) |
| **Voice Input & Output** | Built-in `winmm.dll` `16 kHz` mic capture with live RMS pulse ring, adaptive silence trimming, optional hands-free VAD auto-stop, and `24 kHz` PCM16 `voice_out` playback with mute toggle |
| **On-Screen Overlay** | Click-through, capture-excluded (`WDA_EXCLUDEFROMCAPTURE`) per-pixel alpha `UpdateLayeredWindow` multi-cue overlay rendering anti-aliased dots, rounded boxes, circles, arrows, and pill captions with smooth fade-in/fade-out |
| **Encrypted Settings** | Persists provider, mode, target app, Always-on-top, mute, VAD auto-stop, launch-at-login, hotkey preset, per-app notes, recent tasks, and **DPAPI-encrypted API keys** (`%LOCALAPPDATA%\Ashborn\settings.json`) |
| **Desktop Integration** | Global summon hotkey (`Ctrl+Alt+Space`, configurable), global mic hotkey (`Ctrl+Shift+M`), system tray icon with right-click menu, running-app dropdown picker, Start-at-login toggle |
| **Built-in Tools** | Footer quick actions for **History**, **Notes**, **Doctor** (copies scrubbed diagnostics), **Update** (checks GitHub Releases via `winhttp.dll`), and **Quit** |
| **Answer Card** | Displays Guide-mode `say:` answers directly in a dismissible banner with one-click **Copy** |

---

## macOS App

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/ashborn-app-popover-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="assets/ashborn-app-popover-light.png">
    <img src="assets/ashborn-app-popover-light.png" alt="Ashborn menu-bar popover with Ask field, mode switch, active task steps, and Stop button." width="360">
  </picture>
  <img src="assets/ashborn-app-onboarding-light.png" alt="Ashborn onboarding step: pick a model, paste API key into Keychain, or pick Demo." width="440">
</p>

Ashborn for Mac lives in `app/` (SwiftUI, macOS 14+). Hold the talk shortcut (**⌃Space** by default, or **⌃⇧Space** with multiple keyboard layouts) from any app to speak, or click the menu-bar icon to type. API keys live in your login Keychain and are passed only to the local brain process.

| Permission | Why |
|---|---|
| Screen Recording | Captures screen frames for the model |
| Accessibility | Presses buttons, focuses fields, inserts text, and detects takeover |
| Microphone | Active only while holding the talk shortcut or while Live mode is on |
| Input Monitoring | Only if macOS refuses the listen-only input tap without it |

Tip for contributors rebuilding often: use `make app-stable` to sign builds with a persistent local self-signed identity so macOS preserves granted permissions across rebuilds.

---

## How it works

<p align="center">
  <img src="assets/ashborn-feature-how-it-works.png" alt="How Ashborn works: screen stream and voice feed a planner model that writes one command per line, a fast decision model answers quick checks, each line passes a safety gate to the executor, and fresh frames flow back." width="760">
</p>

```mermaid
flowchart LR
    S["Screen stream<br/>change-gated, timestamped"] --> P
    V["Voice<br/>partial transcripts / VAD"] --> D
    D{"Decision model<br/>for me? done? risky?"} --> P
    P["Planner model<br/>one command per line"] -->|"streamed line by line"| G
    D --> G
    G["Safety gate<br/>rules, risk, confirmation"] --> E["Executor<br/>UI automation + input"]
    E --> M["Your Desktop"]
    M -->|"fresh frames"| S
    U["You: Esc Esc,<br/>mouse or keyboard"] -.->|"stop or pause"| E
```

---

## Modes

<p align="center">
  <img src="assets/ashborn-feature-modes.png" alt="Ashborn modes: Dry-run, Background, Drive, and Guide." width="760">
</p>

| Mode | What it does | Your pointer | When you touch mouse/keyboard |
|---|---|---|---|
| **Dry-run** | Plans the steps and draws where it would act. Clicks nothing. | untouched | Stops the current command |
| **Background** | Acts inside the target app via UI Automation / Accessibility while you keep working elsewhere. | stays put | You keep working in other apps |
| **Drive** | Uses your real mouse and keyboard (asks permission first). | moves | You take over immediately; held keys are released |
| **Guide** | Explains, points, circles, highlights, and draws arrows on screen. Never clicks or types. | untouched | You follow along |

In every mode, pressing **Esc twice** within one second stops everything and releases held keys. Actions that send messages, delete files, pay, or touch credentials show a confirmation prompt before running:

<p align="center">
  <img src="assets/ashborn-app-confirm-light.png" alt="Confirmation prompt before pressing a risky button." width="560">
</p>

<p align="center">
  <img src="assets/ashborn-app-states-dark.png" alt="Ashborn companion states: Idle, Listening, Thinking, Working, Paused, Error, Done." width="720">
</p>

---

## Key Features

- **Streaming action loop.** Commands execute line by line as the planner writes them — the first click lands while the next line is still generating.
- **Instant commands (no model call).** Requests like `scroll down`, `next tab`, `zoom in`, `press ctrl+t`, `click`, `type hello`, `open notepad`, and `again` run in ~1 ms through the same safety gate.
- **Fast decision model.** Quick yes/no and pick-one judgments (addressed to me, step done, action risk) go to a fast typed backend instead of stalling the planner.
- **Live mode (preview).** Always-on realtime multimodal session (`gemini-live:<model>` or `openai-realtime:<model>`) with tool calls (`act`, `find`, `check`, `say`, `task`).
- **Six-clock telemetry.** Local JSONL timing logs under `runs/`; run `ashborn replay runs/` or `ashborn bench` to inspect latency.
- **Per-app notes.** Instructions scoped to one app (e.g., email signature in Mail or shortcut reminder in Notepad) that never override safety confirmations.
- **Offline demo.** Pick `fake:demo` to test the full loop with zero API keys or network traffic.

### Voice that stays on your Mac

`--stt whisper-local` (macOS: **Settings → Voice → "Voice stays on this Mac"**; Windows: set `ASHBORN_STT=whisper-local`) transcribes speech against a local Whisper server on `127.0.0.1` or `::1` only. Redirects and proxies are refused, no API key is sent, and Live mode is disabled while it is active.

```bash
git clone --depth 1 --branch v1.9.5 https://github.com/ggml-org/whisper.cpp
cmake -S whisper.cpp -B whisper.cpp/build -DCMAKE_BUILD_TYPE=Release -DWHISPER_BUILD_SERVER=ON -DWHISPER_SDL2=OFF -DWHISPER_CURL=OFF
cmake --build whisper.cpp/build -j 8 --target whisper-server
curl -L --fail -o whisper.cpp/models/ggml-base.bin \
  https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-base.bin
whisper.cpp/build/bin/whisper-server --host 127.0.0.1 --port 8178 \
  --inference-path /v1/audio/transcriptions -l auto -m whisper.cpp/models/ggml-base.bin
ashborn doctor --stt whisper-local --stt-language es
```

Override the local URL with `ASHBORN_WHISPER_LOCAL_BASE_URL=http://127.0.0.1:PORT/v1`, or pass `--stt-language <iso>` (e.g. `en`, `es`, `fr`, `hi`, `zh`, `ja`).

On-device downloadable models (via `ashborn speech-model install <name>`):

| Model | Size | Notes |
|---|---:|---|
| `parakeet:v3` | 670 MB | Recommended, 25 European languages |
| `canary:180m-flash` | 580 MB | English, French, German, Spanish |
| `whisper:small` | 250 MB | 99 languages |
| `whisper:turbo` | 1.1 GB | 99 languages |

---

## Models & Providers

One `vendor:model` string selects the planner:

| Provider string | Backend |
|---|---|
| `openai:<model>` | OpenAI Responses API (streamed) |
| `openai-realtime:<model>` | OpenAI Realtime WebSocket |
| `anthropic:<model>` | Anthropic Messages API (streamed) |
| `gemini:<model>` | Google Gemini (streamed) |
| `gemini-live:<model>` | Gemini Live API (audio + frames) |
| `gemini-computer-use:<model>` | Gemini Computer Use |
| `openrouter:<model id>` | Any model on OpenRouter (e.g. `openrouter:anthropic/claude-haiku-5.5`) |
| `deepseek:<model>` | DeepSeek Chat Completions |
| `ollama:<model>`, `lmstudio:<model>`, `vllm:<model>`, `openai-compatible:<model>` | Local or self-hosted servers |
| `chatgpt:` / `chatgpt:<model>` | ChatGPT plan via local Codex CLI (`codex login`) |

Decision models (`--decider`): `openai:gpt-6-luna`, `structured:<provider>`, `jev`, `jev:openrouter:typesafe/jev-1.14`, `nemotron`, or `local` (offline heuristic default).

---

## Command Grammar

```text
move X Y                 click X Y [left|right|middle] [xN]     double X Y
drag X1 Y1 X2 Y2         scroll X Y DX DY                       type "text"
press KEY[+KEY]          hold KEY | release KEY                 wait MS
hold mouse [btn] | release mouse
press #N                 type #N "text"                         focus #N
open "App" | open "https://example.com" | open "mailto:..."
point X Y ["label"]      circle X Y R ["label"]                 arrow X1 Y1 X2 Y2 ["label"]
highlight X Y W H ["label"]                                     clear
say "reply"              done "summary"                         note "..."
```

---

## Use from other agents (MCP)

`ashborn mcp` exposes Ashborn over stdio (or HTTP on `127.0.0.1` with `--http 127.0.0.1:8766` and `ASHBORN_MCP_TOKEN`):

```bash
# Claude Code
claude mcp add ashborn -- ashborn mcp
```

Tools: `ashborn_observe`, `ashborn_run_task`, `ashborn_task_status`, `ashborn_tasks`, `ashborn_act`, `ashborn_decide`, `ashborn_point`, `ashborn_stop`, `ashborn_set_mode`.

---

## Ashborn Compared

<p align="center">
  <img src="assets/ashborn-feature-compare.png" alt="Ashborn compared on open source, models, platforms, and price." width="720">
</p>

| | Ashborn | OpenAI Skydive | HeyClicky |
|---|---|---|---|
| Open source | Yes (MIT) | No | No |
| Models | Any (OpenAI, Anthropic, Gemini, OpenRouter, local) | OpenAI only | Vendor-chosen |
| Platforms | Windows, macOS, Linux | macOS | macOS, Windows |
| Price | Free (bring your own model usage) | ChatGPT Pro ($100+/mo) | Free tier, $20 / $100 plans |

---

## Safety & Privacy

- **Consent before capture.** Names every hosted service that receives screen frames before sending anything (`~/.ashborn/client-consent.json`).
- **Private mode.** Capture and UI automation stay restricted to a single selected app.
- **No passwords.** Secure/password fields are masked and never read or sent.
- **No telemetry.** Logs stay local under `runs/`. Use a local model if nothing should leave your machine.
- **Kill switch.** **Esc Esc** stops all actions immediately and releases held keys in every mode.
- **Encrypted local keys.** Windows uses DPAPI (`CryptProtectData`); macOS uses the login Keychain.

Report security issues privately per [SECURITY.md](SECURITY.md).

---

## FAQ

**Do I need an API key?** No — pick **Offline Demo** (`fake:demo`) or a local Ollama/LM Studio model to run with no key.

**Where are my API keys stored?** Windows encrypts them with DPAPI in `%LOCALAPPDATA%\Ashborn\settings.json`. macOS stores them in your login Keychain. Keys are never written to logs or sent anywhere other than the provider endpoint you selected.

**Can I run diagnostics?** On Windows, click **Doctor** in the footer (copies a scrubbed report with no keys). In the terminal, run `ashborn doctor` (or `ashborn doctor --ping` to test live provider access).

<a id="intel-mac"></a>**Intel Mac?** Not supported. `Ashborn-macOS.dmg` targets Apple silicon only, and `cryptography>=49` no longer ships Intel macOS wheels (building it requires Rust and OpenSSL 3).

---

## Contributing & Testing

See [CONTRIBUTING.md](CONTRIBUTING.md) for guidelines and offline test rules.

```bash
# Python tests & CI gates
pytest
python scripts/ci/gate.py leaks

# Rust clients (Windows / Linux / Core)
cargo clippy --locked --manifest-path clients/Cargo.toml --workspace --all-targets -- -D warnings
cargo test --locked --manifest-path clients/Cargo.toml -p ashborn-client-core -p ashborn-windows

# macOS Swift tests
cd app && ./scripts/test.sh
```

## License

Ashborn additions and modifications are licensed under the **Apache License 2.0** — see [LICENSE-APACHE](LICENSE-APACHE) and [NOTICE](NOTICE).

The upstream base from [walidboulanouar/freefall](https://github.com/walidboulanouar/freefall) remains licensed under the **MIT License** — see [LICENSE](LICENSE) (`Copyright (c) 2026 Freefall contributors`). Optional pointer lane supports [Dexter-1 0.8B](https://huggingface.co/SteelmanLabs/Dexter-1-0.8B) (Apache 2.0, run separately).

---

<p align="center">
  Made with ❤️ by <b>Aditya Anand</b>, <a href="https://github.com/walidboulanouar/freefall">Freefall</a>, and contributors.
</p>
