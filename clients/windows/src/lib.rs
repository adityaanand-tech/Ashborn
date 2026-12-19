//! Ashborn client for Windows.
//!
//! The session, protocol, safety and privacy rules come from
//! `ashborn-client-core`. This crate adds the Windows backends:
//!
//! - capture: Windows.Graphics.Capture. Full screen (the default): one
//!   monitor item. Private mode (opt-in): one item per top-level window of
//!   the bound process (pid plus creation time), composited on black; no
//!   window, no frame ([`frame`], [`winlist`], `win::capture`).
//! - accessibility: UI Automation, one cache request on the target's own
//!   windows; password fields are never read ([`uia`], `win::ax`).
//! - input: UIA patterns (Invoke, Toggle, Select, Value, SetFocus) for
//!   element lines and posted window messages for raw lines in background
//!   mode, never moving the pointer ([`background`]); SendInput tagged with
//!   EVENT_TAG only in drive mode, refused while a modifier is held ([`keys`]).
//! - user monitor: low-level keyboard and mouse hooks; Esc twice stops
//!   everything, user input takes over ([`hooks`], `win::monitor`).
//!
//! Everything that decides something is OS-neutral and tested on any OS.
//! The `win` module only calls the Windows APIs and is compiled on Windows
//! (checked from a Mac with `make check-windows`).

pub mod background;
pub mod brain;
pub mod frame;
pub mod hooks;
pub mod keys;
pub mod uia;
pub mod winlist;

#[cfg(windows)]
pub mod gui;
#[cfg(windows)]
pub mod win;

#[cfg_attr(windows, allow(unused_imports))]
use std::io::{IsTerminal, Write};

use ashborn_client_core::consent::Gate;
use ashborn_client_core::fakes;
use ashborn_client_core::runner::{self, Args, FAKE_TARGET, RunHooks};

pub const CLIENT_NAME: &str = concat!(
    "ashborn-windows/",
    env!("CARGO_PKG_VERSION_MAJOR"),
    ".",
    env!("CARGO_PKG_VERSION_MINOR")
);

/// Shown before the first frame: what is shared, with whom, and how to stop.
pub fn disclosure(a: &Args) -> String {
    let what = match &a.private {
        Some(name) => format!("only the windows of {name} (Private mode)"),
        None => "your full screen (display 1)".into(),
    };
    format!(
        "Ashborn is sharing {what} with the brain at {} until this run ends. \
         Windows draws a yellow border around what is shared. Press Esc twice to stop everything. \
         Esc twice may not reach Ashborn while a window running as administrator has focus; \
         click another window first, or close this terminal to stop.",
        a.brain
    )
}

/// The binary: `--fake` runs the fake backends on any OS; bare launch (or
/// `--gui`) on Windows opens the desktop window; otherwise runs the requested
/// command or connection check.
pub fn main() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(windows)]
    if args.is_empty() || (args.len() == 1 && args[0] == "--gui") {
        return gui::run();
    }
    let a = match runner::parse_args(&args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    #[cfg(not(windows))]
    if args.is_empty() && std::io::stdin().is_terminal() {
        return run_interactive(&a);
    }
    let print = |line: String| println!("{line}");
    let result = if a.fake {
        // --fake never starts a brain: it is the Start menu entry's check
        // for one that already answers.
        let backends = fakes::backends(a.private.as_ref().map(|_| FAKE_TARGET)).0;
        runner::run_with_output(CLIENT_NAME, &a, backends, RunHooks::fake(), print).map_err(explain)
    } else {
        run_real(&a, print)
    };
    runner::exit_code(result)
}

#[cfg_attr(windows, allow(dead_code))]
#[derive(Debug, PartialEq, Eq)]
enum PromptAction<'a> {
    Quit,
    Empty,
    Run(&'a str),
}

#[cfg_attr(windows, allow(dead_code))]
fn classify_prompt(line: &str) -> PromptAction<'_> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        PromptAction::Empty
    } else if trimmed.eq_ignore_ascii_case("exit") || trimmed.eq_ignore_ascii_case("quit") {
        PromptAction::Quit
    } else {
        PromptAction::Run(trimmed)
    }
}

#[cfg_attr(windows, allow(dead_code))]
fn pause_on_error(msg: &str) {
    eprintln!("error: {msg}");
    eprint!("Press Enter to close...");
    let _ = std::io::stderr().flush();
    let mut buf = String::new();
    let _ = std::io::stdin().read_line(&mut buf);
}

/// Interactive session when `ashborn-windows.exe` is opened directly with no
/// CLI flags (double-clicked in Explorer or run bare in a terminal).
#[cfg_attr(windows, allow(dead_code))]
fn run_interactive(a: &Args) -> i32 {
    println!("Windows preview: Ashborn plans each task and shows what it would do.");
    println!("It does not click or type yet.\n");
    let exe = std::env::current_exe().unwrap_or_default();
    let mut ensured = match brain::ensure(&a.brain, &exe, brain::START_WAIT) {
        Ok(e) => e,
        Err(e) => {
            pause_on_error(&explain(e));
            return 1;
        }
    };
    if let Some(b) = &ensured.started {
        for note in b.notes() {
            eprintln!("brain: {note}");
        }
    }
    // Verify the brain connection once upfront so any owner-token or model
    // disclosure prints right away before asking for tasks.
    let check_args = Args {
        brain: ensured.url.clone(),
        ..a.clone()
    };
    let check_hooks = RunHooks {
        owner_token: ensured.owner_token.clone(),
        ..RunHooks::fake()
    };
    let check = runner::run_with_output(CLIENT_NAME, &check_args, fakes::backends(None).0, check_hooks, |line| {
        if line != runner::NO_SCREEN_SENT {
            println!("{line}");
        }
    });
    if let Err(e) = check {
        let msg = match &mut ensured.started {
            Some(b) => match b.exited() {
                Some(why) => format!("{e}\n{why}"),
                None => e,
            },
            None => explain(e),
        };
        pause_on_error(&msg);
        return if msg.starts_with(ashborn_client_core::session::ANOTHER_ASHBORN) {
            ashborn_client_core::runner::ANOTHER_ASHBORN_EXIT
        } else {
            1
        };
    }
    println!("Ashborn is ready. Esc twice stops a task. Type 'exit' or 'quit' to close.\n");

    let stdin = std::io::stdin();
    loop {
        print!("What should Ashborn do? ");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        match stdin.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let task = match classify_prompt(&line) {
            PromptAction::Quit => break,
            PromptAction::Empty => continue,
            PromptAction::Run(t) => t.to_string(),
        };
        // If our bundled brain exited between tasks, start a fresh one.
        let needs_restart = ensured
            .started
            .as_mut()
            .and_then(|b| b.exited())
            .inspect(|why| eprintln!("brain: {why}"));
        if needs_restart.is_some() {
            ensured = match brain::ensure(&a.brain, &exe, brain::START_WAIT) {
                Ok(e) => e,
                Err(e) => {
                    eprintln!("error: {}", explain(e));
                    continue;
                }
            };
        }
        let task_args = Args {
            brain: ensured.url.clone(),
            text: Some(task),
            ..a.clone()
        };
        let res = real(&task_args, ensured.owner_token.clone(), |l| println!("{l}"));
        if let Err(e) = res {
            let msg = match &mut ensured.started {
                Some(b) => match b.exited() {
                    Some(why) => format!("{e}\n{why}"),
                    None => e,
                },
                None => explain(e),
            };
            eprintln!("error: {msg}");
        }
        println!();
    }
    0
}

/// A real run, with the bundled brain started first when none listens
/// (public #1213), before anything is shared.
fn run_real(a: &Args, print: impl FnMut(String)) -> Result<(), String> {
    let exe = std::env::current_exe().unwrap_or_default();
    let ensured = brain::ensure(&a.brain, &exe, brain::START_WAIT)?;
    let mut started = ensured.started;
    if let Some(b) = &started {
        for note in b.notes() {
            eprintln!("brain: {note}");
        }
    }
    // The brain may listen on the next free port (another program held the asked one).
    let a = &Args {
        brain: ensured.url,
        ..a.clone()
    };
    let owner_token = ensured.owner_token;
    // A run without --text only checks the connection: no capture backend,
    // no input hooks; the fake ones stand in and no frame is sent. It still
    // proves the token of the brain this run started.
    let result = if a.text.is_none() {
        let backends = fakes::backends(None).0;
        let hooks = RunHooks {
            owner_token,
            ..RunHooks::fake()
        };
        runner::run_with_output(CLIENT_NAME, a, backends, hooks, print)
    } else {
        real(a, owner_token, print)
    };
    match &mut started {
        // The brain this run started: if it died, its own output says why.
        Some(b) => result.map_err(|e| match b.exited() {
            Some(why) => format!("{e}\n{why}"),
            None => e,
        }),
        None => result.map_err(explain),
    }
}

/// "cannot reach the brain" alone does not say what to do: add how to start
/// one. Only for a brain this run did not start.
pub fn explain(error: String) -> String {
    if error.starts_with("cannot reach the brain:") {
        format!("{error}\n{}", brain::START_HINT)
    } else {
        error
    }
}

#[cfg(windows)]
fn real(a: &Args, owner_token: Option<String>, output: impl FnMut(String)) -> Result<(), String> {
    win::init()?;
    let target = a.private.as_deref().map(win::find_target).transpose()?;
    let backends = win::backends(target, a.mode == ashborn_client_core::protocol::Mode::Background)?;
    let monitor = win::monitor::Monitor::start()?;
    let hooks = RunHooks {
        // Unused without --private (full screen binds nothing).
        target: target.unwrap_or(FAKE_TARGET),
        // The session owns the monitor; the hooks come off when it ends.
        user_events: Box::new(move || monitor.drain()),
        // What is shared, printed once the user said yes.
        consent: Some(Gate::terminal(a.yes).sharing(disclosure(a))),
        owner_token,
    };
    runner::run_with_output(CLIENT_NAME, a, backends, hooks, output)
}

#[cfg(not(windows))]
fn real(a: &Args, owner_token: Option<String>, _: impl FnMut(String)) -> Result<(), String> {
    let _ = RunHooks {
        target: FAKE_TARGET,
        user_events: Box::new(Vec::new),
        consent: Some(Gate::terminal(a.yes)),
        owner_token,
    };
    Err("the real Windows backends run on Windows only; use --fake here".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_name_reports_the_package_release() {
        let release = CLIENT_NAME.strip_prefix("ashborn-windows/").unwrap();
        assert!(release.split('.').eq(env!("CARGO_PKG_VERSION").split('.').take(2)));
    }

    #[test]
    fn the_disclosure_names_what_is_shared() {
        let full = runner::parse_args(&["--fake".to_string()]).unwrap();
        assert!(disclosure(&full).contains("full screen"));
        assert!(disclosure(&full).contains("Esc twice"));
        assert!(
            disclosure(&full).contains("running as administrator has focus"),
            "the hooks' known gap is said"
        );
        let private = runner::parse_args(&["--private".to_string(), "notepad".to_string()]).unwrap();
        assert!(disclosure(&private).contains("only the windows of notepad"));
    }

    #[test]
    fn a_refused_brain_says_how_to_start_one() {
        let refused = "cannot reach the brain: connection refused (os error 10061)".to_string();
        let explained = explain(refused.clone());
        assert!(explained.starts_with(&refused));
        assert!(explained.contains("ashborn-brain.cmd"), "{explained}");
        assert!(explained.contains("--port"), "{explained}");
        let other = "handshake failed: bad response".to_string();
        assert_eq!(explain(other.clone()), other);
    }

    #[test]
    fn real_backends_say_where_they_run() {
        #[cfg(not(windows))]
        assert!(
            real(&runner::parse_args(&[]).unwrap(), None, |_| {})
                .unwrap_err()
                .contains("Windows only")
        );
    }

    #[test]
    fn interactive_prompt_classifies_empty_quit_and_tasks() {
        assert_eq!(classify_prompt(""), PromptAction::Empty);
        assert_eq!(classify_prompt("   \r\n"), PromptAction::Empty);
        assert_eq!(classify_prompt("exit"), PromptAction::Quit);
        assert_eq!(classify_prompt("  QUIT\n"), PromptAction::Quit);
        assert_eq!(classify_prompt("  open notepad \n"), PromptAction::Run("open notepad"));
    }
}
