//! The `before-destroy` hook: a command a config names, run before workon
//! removes any workspace.
//!
//! ```kdl
//! workon {
//!     before-destroy "check-workspace" "--strict" timeout-seconds=30
//! }
//! ```
//!
//! The arguments are an argv, never a shell string. workon appends the
//! workspace's absolute path as the last argument and runs the command from the
//! project directory. Exit 0 lets the removal go on. Anything else refuses it:
//! a non-zero exit, a death by signal, a timeout, a command that cannot start.
//! The one decision lives in [`Gate::check`], and [`crate::workspace`]'s
//! `teardown`, which every removal passes through, takes a `Gate` it cannot
//! skip.
//!
//! The hook is read from the default config only, never from the config a
//! workspace was created with: a workspace made under another config must not
//! be able to opt out of the owner's hook. When the default config exists but
//! cannot be read (untrusted, malformed), the answer is unknown and the removal
//! is refused with that error.

use std::io::{Read, Seek, SeekFrom};
#[cfg(unix)]
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use kdl::{KdlDocument, KdlNode};

pub(crate) const NODE: &str = "before-destroy";
const TIMEOUT_PROPERTY: &str = "timeout-seconds";
const DEFAULT_TIMEOUT_SECONDS: u64 = 60;
const MAX_TIMEOUT_SECONDS: u64 = 600;
/// What a refusal prints of the command's output.
const OUTPUT_CAP: usize = 16 * 1024;
const POLL: Duration = Duration::from_millis(20);
/// How long a stopped hook gets to clean up after SIGTERM before SIGKILL.
const TERM_GRACE: Duration = Duration::from_secs(2);

/// The hook as a config declares it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hook {
    /// Program, then its leading arguments.
    argv: Vec<String>,
    timeout: Duration,
}

/// What every removal must pass: no hook declared, or the hook to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gate {
    Open,
    Hook(Hook),
}

/// How a hook run ended, before it is judged.
#[derive(Debug)]
enum Outcome {
    Exited { code: i32, output: String },
    Signaled { signal: i32, output: String },
    TimedOut { output: String },
    CouldNotStart(String),
    CouldNotWait(String),
}

impl Gate {
    /// The gate the default config declares. An embedded default declares none. Read at the point
    /// of removal every time, never carried from earlier: a `-w` session can outlast an edit to
    /// the config.
    pub fn load() -> Result<Gate> {
        Ok(match crate::layout::read_config(None)?.before_destroy {
            Some(hook) => Gate::Hook(hook),
            None => Gate::Open,
        })
    }

    /// `Ok` when `ws_dir` may be removed; otherwise the reason it may not.
    pub fn check(&self, project_dir: &Path, ws_dir: &Path) -> Result<()> {
        let Gate::Hook(hook) = self else { return Ok(()) };
        match hook.run(project_dir, ws_dir) {
            Outcome::Exited { code: 0, .. } => Ok(()),
            outcome => bail!("{}", refusal(hook, ws_dir, &outcome)),
        }
    }
}

impl Hook {
    fn run(&self, project_dir: &Path, ws_dir: &Path) -> Outcome {
        let Ok(mut capture) = tempfile::tempfile() else {
            return Outcome::CouldNotStart("could not create a file for its output".to_string());
        };
        let Ok(stdout) = capture.try_clone() else {
            return Outcome::CouldNotStart("could not create a file for its output".to_string());
        };
        let Ok(stderr) = capture.try_clone() else {
            return Outcome::CouldNotStart("could not create a file for its output".to_string());
        };
        let mut command = Command::new(&self.argv[0]);
        command
            .args(&self.argv[1..])
            .arg(ws_dir)
            .current_dir(project_dir)
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr);
        lead_own_group(&mut command);
        let spawned = command.spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(e) => return Outcome::CouldNotStart(e.to_string()),
        };
        let started = Instant::now();
        let group = child.id();
        let status: ExitStatus = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if started.elapsed() >= self.timeout => {
                    stop_group(&mut child, group);
                    return Outcome::TimedOut { output: read_output(&mut capture) };
                }
                Ok(None) => std::thread::sleep(POLL),
                Err(e) => {
                    stop_group(&mut child, group);
                    return Outcome::CouldNotWait(e.to_string());
                }
            }
        };
        // A child the hook left running would outlive the directory the removal deletes next.
        send_to_group(group, Signal::Kill);
        let output = read_output(&mut capture);
        #[cfg(unix)]
        let signal = status.signal();
        #[cfg(not(unix))]
        let signal: Option<i32> = None;
        match (status.code(), signal) {
            (Some(code), _) => Outcome::Exited { code, output },
            (None, signal) => Outcome::Signaled { signal: signal.unwrap_or(0), output },
        }
    }
}

/// Ends the hook and everything it started. The hook leads its own process group, so the signal
/// reaches its children too; SIGTERM first gives a gate holding a lock a moment to clean up.
fn stop_group(child: &mut std::process::Child, group: u32) {
    send_to_group(group, Signal::Term);
    let deadline = Instant::now() + TERM_GRACE;
    while grace_continues(Instant::now(), deadline, matches!(child.try_wait(), Ok(None))) {
        std::thread::sleep(POLL);
    }
    // Sent even when the leader has gone, for children that ignored SIGTERM.
    send_to_group(group, Signal::Kill);
    let _ = child.kill();
    let _ = child.wait();
}

#[derive(Clone, Copy)]
enum Signal {
    Term,
    Kill,
}

/// The hook leads its own process group, so one signal reaches everything it started. Windows has
/// no process groups to signal: there the hook alone is stopped (`Child::kill`), and a child it
/// left running is not.
#[cfg(unix)]
fn lead_own_group(command: &mut Command) {
    command.process_group(0);
}

#[cfg(not(unix))]
fn lead_own_group(_command: &mut Command) {}

#[cfg(unix)]
fn send_to_group(group: u32, signal: Signal) {
    let number = match signal {
        Signal::Term => libc::SIGTERM,
        Signal::Kill => libc::SIGKILL,
    };
    // SAFETY: `killpg` only sends a signal; `group` is the process group this hook leads.
    unsafe { libc::killpg(group as libc::pid_t, number) };
}

#[cfg(not(unix))]
fn send_to_group(_group: u32, _signal: Signal) {}

/// The grace loop runs only while the deadline is ahead and the hook is still alive; either one
/// ending it is what lets a hook that exits on SIGTERM be released at once.
fn grace_continues(now: Instant, deadline: Instant, running: bool) -> bool {
    now < deadline && running
}

fn read_output(file: &mut std::fs::File) -> String {
    let mut bytes = Vec::new();
    if file.seek(SeekFrom::Start(0)).is_ok() {
        let _ = file.take(OUTPUT_CAP as u64 + 1).read_to_end(&mut bytes);
    }
    printable(&bytes)
}

/// The text of `bytes` that is safe to print on a terminal: newlines and tabs
/// stay, every other control character (escape sequences included) goes, and
/// the end is cut at [`OUTPUT_CAP`].
fn printable(bytes: &[u8]) -> String {
    let cut = bytes.len() > OUTPUT_CAP;
    let text: String = String::from_utf8_lossy(&bytes[..bytes.len().min(OUTPUT_CAP)])
        .chars()
        .filter(|c| *c == '\n' || *c == '\t' || !(c.is_control() || is_invisible_format(*c)))
        .collect();
    let text = text.trim_end().to_string();
    if cut {
        format!("{text}\n(output cut at {OUTPUT_CAP} bytes)")
    } else {
        text
    }
}

/// Zero-width and bidirectional-override characters: they print nothing but can reorder or hide
/// the text around them.
fn is_invisible_format(c: char) -> bool {
    matches!(
        c,
        '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}'
    )
}

fn seconds(timeout: Duration) -> String {
    match timeout.as_secs() {
        1 => "1 second".to_string(),
        n => format!("{n} seconds"),
    }
}

fn refusal(hook: &Hook, ws_dir: &Path, outcome: &Outcome) -> String {
    let command = hook.argv.join(" ");
    let (why, output) = match outcome {
        Outcome::Exited { code, output } => (format!("exited with status {code}"), output.as_str()),
        Outcome::Signaled { signal, output } => (format!("was ended by signal {signal}"), output.as_str()),
        Outcome::TimedOut { output } => {
            (format!("did not finish within {} and was stopped", seconds(hook.timeout)), output.as_str())
        }
        Outcome::CouldNotStart(error) => (format!("could not be started: {error}"), ""),
        Outcome::CouldNotWait(error) => (format!("could not be waited on: {error}; it was stopped"), ""),
    };
    let mut message = format!("refusing to remove {}: the before-destroy command ({command}) {why}.", ws_dir.display());
    if !output.is_empty() {
        message.push_str("\n\n");
        message.push_str(output);
    }
    message.push_str("\n\nThe workspace was kept.");
    message
}

/// The hook a whole config document declares: `None` without a `workon` block
/// or without a `before-destroy` node in it.
pub fn from_document(doc: &KdlDocument) -> Result<Option<Hook>> {
    let Some(children) = doc.get("workon").and_then(KdlNode::children) else { return Ok(None) };
    let mut nodes = children.nodes().iter().filter(|n| n.name().value() == NODE);
    let Some(node) = nodes.next() else { return Ok(None) };
    if nodes.next().is_some() {
        bail!("workon config: more than one {NODE} node in the workon block. Declare at most one.");
    }
    parse_node(node).map(Some)
}

fn parse_node(node: &KdlNode) -> Result<Hook> {
    if node.children().is_some() {
        bail!("workon config: {NODE} takes arguments, not a block");
    }
    let mut argv = Vec::new();
    let mut timeout_seen = false;
    let mut timeout = Duration::from_secs(DEFAULT_TIMEOUT_SECONDS);
    for entry in node.entries() {
        match entry.name() {
            None => {
                let Some(arg) = entry.value().as_string() else {
                    bail!("workon config: {NODE} takes string arguments; found {}", entry.value());
                };
                argv.push(arg.to_string());
            }
            Some(name) if name.value() == TIMEOUT_PROPERTY => {
                if timeout_seen {
                    bail!("workon config: {NODE} sets {TIMEOUT_PROPERTY} more than once");
                }
                timeout_seen = true;
                timeout = timeout_from(entry.value().as_i64())?;
            }
            Some(name) => bail!("workon config: {NODE} has no property '{}' (only {TIMEOUT_PROPERTY})", name.value()),
        }
    }
    match argv.first().map(String::as_str) {
        None | Some("") => bail!("workon config: {NODE} needs the command to run, then its arguments"),
        Some(program) if program.contains('/') && !program.starts_with('/') => {
            bail!("workon config: the {NODE} command '{program}' must be a name on PATH or an absolute path")
        }
        Some(_) => {}
    }
    Ok(Hook { argv, timeout })
}

fn timeout_from(seconds: Option<i64>) -> Result<Duration> {
    match seconds.and_then(|s| u64::try_from(s).ok()) {
        Some(s) if (1..=MAX_TIMEOUT_SECONDS).contains(&s) => Ok(Duration::from_secs(s)),
        _ => bail!("workon config: {TIMEOUT_PROPERTY} must be a whole number from 1 to {MAX_TIMEOUT_SECONDS}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hook_of(src: &str) -> Result<Option<Hook>> {
        from_document(&src.parse::<KdlDocument>().unwrap())
    }

    fn error_of(src: &str) -> String {
        hook_of(src).unwrap_err().to_string()
    }

    #[test]
    fn no_block_or_no_node_is_no_hook() {
        assert_eq!(hook_of("layout {}").unwrap(), None);
        assert_eq!(hook_of("workon {\n}").unwrap(), None);
    }

    #[test]
    fn a_command_and_its_arguments_are_an_argv_with_the_default_timeout() {
        let hook = hook_of("workon {\n  before-destroy \"tool\" \"a b\" \"--x\"\n}").unwrap().unwrap();
        assert_eq!(hook.argv, ["tool", "a b", "--x"]);
        assert_eq!(hook.timeout, Duration::from_secs(60));
    }

    #[test]
    fn the_timeout_is_read_and_bounded() {
        let hook = hook_of("workon {\n  before-destroy \"t\" timeout-seconds=5\n}").unwrap().unwrap();
        assert_eq!(hook.timeout, Duration::from_secs(5));
        for bad in ["0", "601", "-3", "1.5", "\"5\""] {
            let err = error_of(&format!("workon {{\n  before-destroy \"t\" timeout-seconds={bad}\n}}"));
            assert!(err.contains("timeout-seconds must be a whole number from 1 to 600"), "{bad}: {err}");
        }
        let top = hook_of("workon {\n  before-destroy \"t\" timeout-seconds=600\n}").unwrap().unwrap();
        assert_eq!(top.timeout, Duration::from_secs(600));
        let err = error_of("workon {\n  before-destroy \"t\" timeout-seconds=5 timeout-seconds=9\n}");
        assert!(err.contains("sets timeout-seconds more than once"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn a_child_the_hook_leaves_running_is_stopped_when_the_hook_exits() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("child.pid");
        let script = dir.path().join("leaves-a-child");
        crate::stand_in::write(
            &script,
            &format!("#!/bin/sh\nsleep 60 &\necho $! > '{}'\nexit 0\n", pid_file.display()),
        );
        let gate =
            Gate::Hook(Hook { argv: vec![script.to_string_lossy().into_owned()], timeout: Duration::from_secs(10) });
        gate.check(dir.path(), dir.path()).unwrap();
        let pid: i32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while alive(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!alive(pid), "the hook's leftover child {pid} outlived the check");
    }

    #[test]
    fn malformed_declarations_are_refused_by_name() {
        assert!(error_of("workon {\n  before-destroy\n}").contains("needs the command to run"));
        assert!(error_of("workon {\n  before-destroy \"\"\n}").contains("needs the command to run"));
        assert!(error_of("workon {\n  before-destroy 5\n}").contains("takes string arguments"));
        assert!(error_of("workon {\n  before-destroy \"t\" mode=\"x\"\n}").contains("no property 'mode'"));
        assert!(error_of("workon {\n  before-destroy \"t\" {\n    x\n  }\n}").contains("not a block"));
        assert!(error_of("workon {\n  before-destroy \"a\"\n  before-destroy \"b\"\n}").contains("more than one"));
        assert!(error_of("workon {\n  before-destroy \"./t\"\n}").contains("name on PATH or an absolute path"));
        assert!(hook_of("workon {\n  before-destroy \"/usr/bin/t\"\n}").unwrap().is_some());
    }

    #[test]
    fn printable_drops_escapes_and_cuts_the_end() {
        assert_eq!(printable(b"a\x1b[31mb\tc\nd\r\n"), "a[31mb\tc\nd");
        assert_eq!(printable("a\u{202e}b\u{200b}c\u{2066}d\u{feff}e".as_bytes()), "abcde");
        assert_eq!(printable("a\u{061c}b\u{2028}c\u{2029}d".as_bytes()), "abcd");
        let long = vec![b'x'; OUTPUT_CAP + 5];
        let text = printable(&long);
        assert!(text.starts_with(&"x".repeat(OUTPUT_CAP)) && text.ends_with("(output cut at 16384 bytes)"));
        assert_eq!(printable(&vec![b'y'; OUTPUT_CAP]), "y".repeat(OUTPUT_CAP));
    }

    #[test]
    fn an_open_gate_allows_and_each_hook_ending_is_judged() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Gate::Open.check(dir.path(), dir.path()).is_ok());
        let script = |name: &str, body: &str| {
            let path = dir.path().join(name);
            crate::stand_in::write(&path, &format!("#!/bin/sh\n{body}\n"));
            path.to_string_lossy().into_owned()
        };
        let gate = |program: String, seconds: u64| {
            Gate::Hook(Hook { argv: vec![program], timeout: Duration::from_secs(seconds) })
        };
        let ok = script("ok", "exit 0");
        assert!(gate(ok, 10).check(dir.path(), dir.path()).is_ok());

        let refuse = script("refuse", "echo \"in use by $1\"; echo oops >&2; exit 1");
        let err = gate(refuse, 10).check(dir.path(), dir.path()).unwrap_err().to_string();
        assert!(err.contains("exited with status 1"), "{err}");
        assert!(err.contains(&format!("in use by {}", dir.path().display())), "{err}");
        assert!(err.contains("oops") && err.contains("The workspace was kept."), "{err}");

        let killed = script("killed", "kill -9 $$");
        let err = gate(killed, 10).check(dir.path(), dir.path()).unwrap_err().to_string();
        assert!(err.contains("was ended by signal 9"), "{err}");

        let slow = script("slow", "echo started; sleep 30");
        let began = Instant::now();
        let err = gate(slow, 1).check(dir.path(), dir.path()).unwrap_err().to_string();
        assert!(err.contains("did not finish within 1 second") && err.contains("started"), "{err}");
        assert!(began.elapsed() < Duration::from_secs(20));

        let err = gate("/no/such/program".to_string(), 10).check(dir.path(), dir.path()).unwrap_err().to_string();
        assert!(err.contains("could not be started"), "{err}");
    }

    #[test]
    fn a_refusal_cuts_output_past_the_cap_and_keeps_output_at_it() {
        let dir = tempfile::tempdir().unwrap();
        let gate_printing = |count: usize| {
            let path = dir.path().join(format!("print{count}"));
            crate::stand_in::write(&path, &format!("#!/bin/sh\nhead -c {count} /dev/zero | tr '\\0' x\nexit 1\n"));
            Gate::Hook(Hook { argv: vec![path.to_string_lossy().into_owned()], timeout: Duration::from_secs(10) })
        };
        let err = gate_printing(OUTPUT_CAP + 1).check(dir.path(), dir.path()).unwrap_err().to_string();
        assert!(err.contains("(output cut at 16384 bytes)"), "{}", &err[err.len().saturating_sub(120)..]);
        let err = gate_printing(OUTPUT_CAP).check(dir.path(), dir.path()).unwrap_err().to_string();
        assert!(!err.contains("output cut"), "{}", &err[err.len().saturating_sub(120)..]);
    }

    #[cfg(unix)]
    /// Whether a process with `pid` still exists (a zombie counts as gone once init reaps it).
    fn alive(pid: i32) -> bool {
        // SAFETY: signal 0 only checks that the process exists; it sends nothing.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    #[cfg(unix)]
    #[test]
    fn a_timeout_stops_what_the_hook_started_too() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("grandchild.pid");
        let script = dir.path().join("spawns");
        crate::stand_in::write(&script, &format!("#!/bin/sh\nsleep 60 &\necho $! > '{}'\nwait\n", pid_file.display()));
        let gate =
            Gate::Hook(Hook { argv: vec![script.to_string_lossy().into_owned()], timeout: Duration::from_secs(1) });
        let err = gate.check(dir.path(), dir.path()).unwrap_err().to_string();
        assert!(err.contains("was stopped"), "{err}");

        let pid: i32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while alive(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!alive(pid), "the hook's own child {pid} outlived the refusal");
    }

    #[cfg(unix)]
    #[test]
    fn a_term_trapping_hook_gets_a_moment_to_clean_up_before_the_kill() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("cleaned-up");
        let script = dir.path().join("traps");
        crate::stand_in::write(
            &script,
            &format!("#!/bin/sh\ntrap 'touch \"{}\"; exit 1' TERM\nwhile :; do sleep 0.1; done\n", marker.display()),
        );
        let gate =
            Gate::Hook(Hook { argv: vec![script.to_string_lossy().into_owned()], timeout: Duration::from_secs(1) });
        assert!(gate.check(dir.path(), dir.path()).is_err());
        assert!(marker.exists(), "SIGTERM came first, so the trap ran");
    }

    #[test]
    fn the_grace_loop_stops_at_the_deadline_or_when_the_hook_is_gone() {
        let now = Instant::now();
        let later = now + Duration::from_secs(1);
        assert!(grace_continues(now, later, true));
        assert!(!grace_continues(now, later, false));
        assert!(!grace_continues(later, now, true));
        assert!(!grace_continues(now, now, true), "at the deadline the grace is over");
        assert!(!grace_continues(later, now, false));
    }

    #[cfg(unix)]
    fn spawn_in_own_group(script: &Path) -> std::process::Child {
        Command::new(script).stdin(Stdio::null()).process_group(0).spawn().unwrap()
    }

    #[cfg(unix)]
    fn wait_for_file(path: &Path) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !path.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(path.exists(), "{} never appeared", path.display());
    }

    #[cfg(unix)]
    #[test]
    fn a_hook_that_exits_on_term_is_released_without_waiting_out_the_grace() {
        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready");
        let script = dir.path().join("exits-on-term");
        crate::stand_in::write(
            &script,
            &format!("#!/bin/sh\ntrap 'exit 0' TERM\ntouch '{}'\nwhile :; do sleep 0.05; done\n", ready.display()),
        );
        let mut child = spawn_in_own_group(&script);
        wait_for_file(&ready);
        let group = child.id();
        let started = Instant::now();
        stop_group(&mut child, group);
        assert!(started.elapsed() < Duration::from_millis(1500), "waited out the grace: {:?}", started.elapsed());
    }

    #[cfg(unix)]
    #[test]
    fn a_hook_that_ignores_term_gets_the_whole_grace_and_then_the_kill() {
        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready");
        let script = dir.path().join("ignores-term");
        crate::stand_in::write(
            &script,
            &format!("#!/bin/sh\ntrap '' TERM\ntouch '{}'\nwhile :; do sleep 0.05; done\n", ready.display()),
        );
        let mut child = spawn_in_own_group(&script);
        wait_for_file(&ready);
        let pid = child.id() as i32;
        let group = child.id();
        let started = Instant::now();
        stop_group(&mut child, group);
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(1900), "killed before the 2 second grace: {took:?}");
        assert!(took < Duration::from_secs(5), "{took:?}");
        assert!(!alive(pid), "SIGKILL followed the grace");
    }

    #[test]
    fn the_path_is_one_argument_even_with_spaces_and_the_command_runs_in_the_project() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project dir");
        std::fs::create_dir(&project).unwrap();
        let ws = dir.path().join("ws; touch pwned");
        let record = dir.path().join("record");
        let script = dir.path().join("record.sh");
        crate::stand_in::write(
            &script,
            &format!("#!/bin/sh\nprintf '%s\\n%s\\n%s\\n' \"$#\" \"$2\" \"$(pwd -P)\" > '{}'\n", record.display()),
        );
        let gate = Gate::Hook(Hook {
            argv: vec![script.to_string_lossy().into_owned(), "first".to_string()],
            timeout: Duration::from_secs(10),
        });
        gate.check(&project, &ws).unwrap();
        let lines: Vec<String> = std::fs::read_to_string(&record).unwrap().lines().map(String::from).collect();
        assert_eq!(lines[0], "2");
        assert_eq!(lines[1], ws.to_string_lossy());
        assert_eq!(lines[2], project.canonicalize().unwrap().to_string_lossy());
        assert!(!dir.path().join("pwned").exists());
    }
}
