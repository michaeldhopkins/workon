//! Headless `run`, `send`, `history`, and `wait`.
//!
//! Stub tests record the argv workon passes. The three `*_run_send_and_history`
//! tests replace that stub with the real binary, when it is installed, and drive
//! it on a pseudo-terminal. A missing binary skips, and panics when `CI` is set.

use std::path::{Path, PathBuf};
use std::process::Command;

use predicates::prelude::*;

use crate::support::World;

const EMPTY_LAYOUT: &str = "layout {\n    pane\n}\n";

pub(super) fn project(world: &World) -> PathBuf {
    let proj = world.path().join("proj");
    std::fs::create_dir_all(&proj).expect("a project");
    proj
}

/// A trusted `layout { pane }` named `empty`, so `run` does not load the embedded layout.
pub(super) fn bless_empty(world: &World) {
    bless(world, "empty", EMPTY_LAYOUT);
}

/// A trusted layout named `name`. One per world: the trust file is rewritten.
pub(super) fn bless(world: &World, name: &str, layout: &str) {
    let workon = world.home().join(".config/workon");
    let configs = workon.join("configs");
    std::fs::create_dir_all(&configs).expect("a config dir");
    let file = configs.join(format!("{name}.kdl"));
    std::fs::write(&file, layout).expect("a layout");
    let canon = std::fs::canonicalize(&file).expect("canonical layout");
    let entry = format!(
        "[[trusted]]\npath = {:?}\nsha256 = \"{}\"\n",
        canon.to_string_lossy(),
        workon::trust::sha256_hex(layout.as_bytes()),
    );
    std::fs::write(workon.join("trusted.toml"), entry).expect("a trust pin");
}

pub(super) fn calls_starting(world: &World, program: &str, first: &str) -> Vec<crate::support::Call> {
    world.stubs.calls(program).into_iter().filter(|call| call.args.first().is_some_and(|arg| arg == first)).collect()
}

#[test]
fn zellij_run_types_the_command_into_a_new_session() {
    let world = World::new();
    let proj = project(&world);
    bless_empty(&world);

    world
        .workon(&proj)
        .args(["--mux", "zellij", "run", "--name", "demo", "--config", "empty", "--command", "printf ready"])
        .assert()
        .success();

    let create = calls_starting(&world, "zellij", "attach");
    assert_eq!(create.len(), 1, "{create:?}");
    assert_eq!(&create[0].args[..4], ["attach", "--create-background", "demo", "options"]);
    assert_eq!(create[0].args[4], "--default-layout");
    assert!(create[0].args[5].ends_with(".kdl"), "{:?}", create[0].args);
    assert_eq!(&create[0].args[6..], ["--default-cwd", proj.to_string_lossy().as_ref()]);

    let typed = calls_starting(&world, "zellij", "--session");
    let write: Vec<_> = typed
        .iter()
        .filter(|call| {
            call.args.get(2) == Some(&"action".to_string()) && call.args.get(3) == Some(&"write-chars".to_string())
        })
        .collect();
    let enter: Vec<_> = typed.iter().filter(|call| call.args.get(3) == Some(&"send-keys".to_string())).collect();
    assert_eq!(write.len(), 1, "{typed:?}");
    assert_eq!(enter.len(), 1, "{typed:?}");
    assert_eq!(
        write[0].args,
        ["--session", "demo", "action", "write-chars", "--pane-id", "terminal_0", "--", "printf ready"]
    );
    assert_eq!(enter[0].args, ["--session", "demo", "action", "send-keys", "--pane-id", "terminal_0", "Enter"]);
}

/// zellij drops text written to a new session before its shell is there, so `run` waits for
/// the pane to print something first.
#[test]
fn zellij_run_types_into_a_new_session_only_after_its_shell_has_printed() {
    let world = World::new();
    let proj = project(&world);
    bless_empty(&world);
    let seen = world.path().join("seen");
    world.stubs.set(
        "zellij",
        &format!(
            "case \"$1 $4\" in\n\
             '--version ') echo 'zellij 0.43.1' ;;\n\
             'list-sessions ') echo 'No active zellij sessions found.' >&2; exit 1 ;;\n\
             '--session dump-screen') echo look >> '{0}'; [ $(grep -c look '{0}') -ge 3 ] && echo '$ ' ;;\n\
             '--session write-chars') echo typed >> '{0}' ;;\n\
             esac\nexit 0",
            seen.display()
        ),
    );

    world
        .workon(&proj)
        .args(["--mux", "zellij", "run", "--name", "demo", "--config", "empty", "--command", "printf ready"])
        .assert()
        .success();

    assert_eq!(std::fs::read_to_string(&seen).expect("seen"), "look\nlook\nlook\ntyped\n");
}

#[test]
fn tmux_run_creates_a_detached_session_and_types_the_command() {
    let world = World::new();
    let proj = project(&world);
    bless_empty(&world);
    // Exit 0 from `has-session` would mean the session already exists.
    world.stubs.set("tmux", "case \"$1\" in\n  has-session) exit 1 ;;\n  --version) exit 1 ;;\nesac\nexit 0");

    world
        .workon(&proj)
        .args(["--mux", "tmux", "run", "--name", "demo", "--config", "empty", "--command", "printf ready"])
        .assert()
        .success();

    let created = calls_starting(&world, "tmux", "new-session");
    assert_eq!(created.len(), 1, "{created:?}");
    let dir = proj.display().to_string();
    assert_eq!(created[0].args, ["new-session", "-d", "-s", "demo", "-c", dir.as_str()]);

    let typed = calls_starting(&world, "tmux", "send-keys");
    assert_eq!(typed.len(), 2, "{typed:?}");
    assert_eq!(typed[0].args, ["send-keys", "-t", "=demo:", "-l", "--", "printf ready"]);
    assert_eq!(typed[1].args, ["send-keys", "-t", "=demo:", "Enter"]);
}

#[test]
fn zmx_run_starts_a_shell_and_sends_a_carriage_return() {
    let world = World::new();
    let proj = project(&world);
    bless_empty(&world);

    world
        .workon(&proj)
        .args(["--mux", "zmx", "run", "--name", "demo", "--config", "empty", "--command", "printf ready"])
        .assert()
        .success();

    let started = calls_starting(&world, "zmx", "run");
    assert_eq!(started.len(), 1, "{started:?}");
    assert_eq!(started[0].args, ["run", "demo", "-d", "true"]);

    let typed = calls_starting(&world, "zmx", "send");
    assert_eq!(typed.len(), 1, "{typed:?}");
    assert_eq!(typed[0].args, ["send", "demo", "printf ready\r"]);
}

#[test]
fn wait_times_out_when_the_text_never_appears() {
    let world = World::new();
    let proj = project(&world);
    world.stubs.set("tmux", "case \"$1\" in\n  has-session) exit 0 ;;\nesac\nexit 0");

    world
        .workon(&proj)
        .args(["--mux", "tmux", "wait", "--for", "marker", "--timeout", "0", "--name", "demo"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("timed out after 0s waiting for \"marker\" in session 'demo'"));
}

#[test]
fn wait_says_when_the_session_is_not_running() {
    let world = World::new();
    let proj = project(&world);
    world.stubs.set("tmux", "case \"$1\" in\n  has-session) exit 1 ;;\nesac\nexit 0");

    world
        .workon(&proj)
        .args(["--mux", "tmux", "wait", "--for", "marker", "--timeout", "0", "--name", "demo"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("session 'demo' is not running"));
}

/// The real binary, looked up in fixed directories. The test process's `PATH` is not read.
pub(super) fn installed(name: &str) -> Option<PathBuf> {
    let mut dirs = vec![
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/usr/bin"),
        PathBuf::from("/bin"),
    ];
    if let Ok(home) = std::env::var("HOME") {
        let home = PathBuf::from(home);
        dirs.push(home.join(".cargo/bin"));
        dirs.push(home.join(".local/bin"));
    }
    dirs.into_iter().map(|dir| dir.join(name)).find(|path| path.is_file())
}

fn require_installed(name: &str) -> Option<PathBuf> {
    if let Some(path) = installed(name) {
        return Some(path);
    }
    eprintln!("skipped: {name} is not installed");
    if std::env::var_os("CI").is_some() {
        panic!("{name} is not installed and CI must not skip");
    }
    None
}

pub(super) fn session_name(world: &World) -> String {
    let path = world.path();
    let raw = path.file_name().expect("a directory name").to_string_lossy();
    let mut name: String = raw.chars().map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' }).collect();
    name.insert(0, 's');
    name
}

/// Kills the session this test created, including when an assertion fails.
struct Stop {
    bin: PathBuf,
    mux: &'static str,
    name: String,
    socket: PathBuf,
}

impl Drop for Stop {
    fn drop(&mut self) {
        let mut cmd = Command::new(&self.bin);
        cmd.env_remove("TMUX").env_remove("TMUX_PANE").env_remove("ZELLIJ").env_remove("ZELLIJ_SESSION_NAME");
        cmd.env_remove("ZMX_SESSION");
        match self.mux {
            "tmux" => {
                cmd.env("TMUX_TMPDIR", &self.socket);
                cmd.args(["kill-session", "-t", &format!("={}:", self.name.replace(['.', ':'], "_"))]);
            }
            "zellij" => {
                cmd.env("ZELLIJ_SOCKET_DIR", &self.socket);
                cmd.args(["delete-session", &self.name, "--force"]);
            }
            "zmx" => {
                cmd.env("ZMX_DIR", &self.socket);
                cmd.args(["kill", &self.name, "--force"]);
            }
            _ => return,
        }
        let _ = cmd.output();
    }
}

/// Waits for `marker` in the session, then returns what `history` printed.
/// The typed command is echoed by the shell, so each command builds its marker
/// with `%s` and the marker only exists in the command's output.
pub(super) fn wait_and_read(world: &World, proj: &Path, mux: &'static str, name: &str, marker: &str) -> String {
    let shell = [("SHELL", "/bin/sh")];
    let mut wait =
        world.tui_with(proj, &["--mux", mux, "wait", "--for", marker, "--timeout", "10", "--name", name], &shell);
    let waited = wait.wait_for_exit();
    let wait_screen = wait.screen();
    let mut history = world.tui_with(proj, &["--mux", mux, "history", "--lines", "20", "--name", name], &shell);
    assert!(history.wait_for_exit(), "{}", history.screen());
    let seen = history.screen();
    assert!(waited, "wait for {marker} failed. history:\n{seen}\n---\n{wait_screen}");
    assert!(seen.contains(marker), "history:\n{seen}");
    seen
}

fn drive_real(mux: &'static str, bin: &Path) {
    let world = World::new();
    let name = session_name(&world);
    let socket = world.socket_dir(mux);
    let _stop = Stop { bin: bin.to_path_buf(), mux, name: name.clone(), socket: socket.clone() };
    let text = bin.display().to_string();
    assert!(!text.contains('\''), "{text}");
    world.stubs.set(mux, &format!("exec '{text}' \"$@\""));
    drive(&world, mux);
}

/// `run`, then `send`, each read back through `wait` and `history`.
pub(super) fn drive(world: &World, mux: &'static str) {
    let proj = project(world);
    bless_empty(world);
    let name = session_name(world);

    let shell = [("SHELL", "/bin/sh")];
    let mut run = world.tui_with(
        &proj,
        &["--mux", mux, "run", "--name", &name, "--config", "empty", "--command", "printf 'from-run-%s\\n' one"],
        &shell,
    );
    assert!(run.wait_for_exit(), "{}", run.screen());
    wait_and_read(world, &proj, mux, &name, "from-run-one");

    let mut send =
        world.tui_with(&proj, &["--mux", mux, "send", "--name", &name, "printf 'from-send-%s\\n' two"], &shell);
    assert!(send.wait_for_exit(), "{}", send.screen());
    wait_and_read(world, &proj, mux, &name, "from-send-two");
}

#[test]
fn zellij_run_send_and_history() {
    let Some(bin) = require_installed("zellij") else { return };
    drive_real("zellij", &bin);
}

#[test]
fn tmux_run_send_and_history() {
    let Some(bin) = require_installed("tmux") else { return };
    drive_real("tmux", &bin);
}

#[test]
fn zmx_run_send_and_history() {
    let Some(bin) = require_installed("zmx") else { return };
    drive_real("zmx", &bin);
}

/// tmux matches a bare target by prefix and reads `.` as a pane separator, so
/// `demo` would find `demo2` and `my.app` would never be found at all.
#[test]
fn tmux_matches_session_names_exactly() {
    let Some(bin) = require_installed("tmux") else { return };
    let world = World::new();
    let proj = project(&world);
    bless_empty(&world);
    let longer = format!("{}-longer", session_name(&world));
    let dotted = format!("{}.dotted", session_name(&world));
    let socket = world.socket_dir("tmux");
    let _longer = Stop { bin: bin.clone(), mux: "tmux", name: longer.clone(), socket: socket.clone() };
    let _dotted = Stop { bin: bin.clone(), mux: "tmux", name: dotted.clone(), socket };
    world.stubs.set("tmux", &format!("exec '{}' \"$@\"", bin.display()));
    let shell = [("SHELL", "/bin/sh")];

    for name in [&longer, &dotted] {
        let mut run = world.tui_with(&proj, &["--mux", "tmux", "run", "--name", name, "--config", "empty"], &shell);
        assert!(run.wait_for_exit(), "{}", run.screen());
    }
    let prefix = longer.trim_end_matches("-longer").to_string();
    world
        .workon(&proj)
        .args(["--mux", "tmux", "history", "--name", &prefix])
        .assert()
        .failure()
        .stderr(predicate::str::contains(format!("session '{prefix}' is not running")));

    let mut send =
        world.tui_with(&proj, &["--mux", "tmux", "send", "--name", &dotted, "printf 'dot-%s\\n' ok"], &shell);
    assert!(send.wait_for_exit(), "{}", send.screen());
    wait_and_read(&world, &proj, "tmux", &dotted, "dot-ok");
}

/// A `tmux` whose sessions are one file: `has-session` succeeds while it exists,
/// `new-session` creates it and `kill-session` removes it.
fn stateful_tmux(world: &World, session_exists: bool) {
    let state = world.path().join("tmux-session");
    if session_exists {
        std::fs::write(&state, "").expect("an existing session");
    }
    let body = format!(
        "state='{}'\ncase \"$1\" in\n  --version) exit 1 ;;\n  has-session) [ -e \"$state\" ]; exit $? ;;\n  \
         new-session) : > \"$state\" ;;\n  kill-session) /bin/rm -f \"$state\" ;;\nesac\nexit 0",
        state.display()
    );
    world.stubs.set("tmux", &body);
}

/// The first argument of each tmux call except the `has-session` and `--version` probes.
fn tmux_names(world: &World) -> Vec<String> {
    world
        .stubs
        .calls("tmux")
        .into_iter()
        .filter_map(|call| call.args.into_iter().next())
        .filter(|name| name != "has-session" && name != "--version")
        .collect()
}

#[test]
fn tmux_opens_a_missing_session_and_attaches() {
    let world = World::new();
    let proj = project(&world);
    bless_empty(&world);
    stateful_tmux(&world, false);

    world.workon(&proj).args(["--mux", "tmux", "--config", "empty"]).assert().success();

    let created = calls_starting(&world, "tmux", "new-session");
    assert_eq!(created.len(), 1, "{created:?}");
    let attached = calls_starting(&world, "tmux", "attach-session");
    assert_eq!(attached.len(), 1, "{attached:?}");
    assert_eq!(attached[0].args, ["attach-session", "-t", "=proj:"]);
    assert_eq!(attached[0].cwd, proj);
    assert!(!tmux_names(&world).contains(&"kill-session".to_string()), "{:?}", tmux_names(&world));
}

#[test]
fn tmux_attaches_to_a_running_session_without_touching_it() {
    let world = World::new();
    let proj = project(&world);
    bless_empty(&world);
    stateful_tmux(&world, true);

    world.workon(&proj).args(["--mux", "tmux", "--config", "empty"]).assert().success();

    let names = tmux_names(&world);
    assert!(names.contains(&"attach-session".to_string()), "{names:?}");
    assert!(!names.contains(&"new-session".to_string()), "{names:?}");
    assert!(!names.contains(&"kill-session".to_string()), "{names:?}");
}

#[test]
fn tmux_new_session_replaces_a_running_one() {
    let world = World::new();
    let proj = project(&world);
    bless_empty(&world);
    stateful_tmux(&world, true);

    world.workon(&proj).args(["--mux", "tmux", "--config", "empty", "--new-session"]).assert().success();

    let names = tmux_names(&world);
    assert_eq!(names, ["kill-session", "new-session", "attach-session"], "{names:?}");
}

#[test]
fn tmux_new_session_with_none_running_kills_nothing() {
    let world = World::new();
    let proj = project(&world);
    bless_empty(&world);
    stateful_tmux(&world, false);

    world.workon(&proj).args(["--mux", "tmux", "--config", "empty", "--new-session"]).assert().success();

    let names = tmux_names(&world);
    assert_eq!(names, ["new-session", "attach-session"], "{names:?}");
}

#[test]
fn a_missing_multiplexer_is_reported_before_anything_runs() {
    let world = World::new();
    let proj = project(&world);
    bless_empty(&world);
    world.stubs.remove("tmux");

    world
        .workon(&proj)
        .args(["--mux", "tmux", "--config", "empty"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("missing dependencies:"))
        .stderr(predicate::str::contains("tmux — not found. Install: brew install tmux"));
}

/// `WORKON_MUX` picks the multiplexer when no flag does; an empty one means the default.
#[test]
fn workon_mux_selects_the_multiplexer_unless_empty() {
    let world = World::new();
    let proj = project(&world);
    bless_empty(&world);
    stateful_tmux(&world, true);

    world.workon(&proj).env("WORKON_MUX", "tmux").args(["--config", "empty"]).assert().success();
    assert_eq!(calls_starting(&world, "tmux", "attach-session").len(), 1);
    assert!(calls_starting(&world, "zellij", "--new-session-with-layout").is_empty());

    let empty = World::new();
    let proj = project(&empty);
    bless_empty(&empty);
    empty.workon(&proj).env("WORKON_MUX", "").args(["--config", "empty"]).assert().success();
    assert_eq!(empty.stubs.call("zellij", "--new-session-with-layout").args[2..], ["--session", "proj"]);
    assert!(empty.stubs.calls("tmux").is_empty());
}

#[test]
fn send_takes_mux_on_either_side_of_text_that_starts_with_a_dash() {
    for argv in [
        ["send", "--mux", "tmux", "--name", "demo", "--", "-n"],
        ["--mux", "tmux", "send", "--name", "demo", "--", "-n"],
    ] {
        let world = World::new();
        let proj = project(&world);
        world.workon(&proj).args(argv).assert().success();
        let typed = calls_starting(&world, "tmux", "send-keys");
        assert_eq!(typed[0].args, ["send-keys", "-t", "=demo:", "-l", "--", "-n"], "{argv:?}");
    }
}

#[test]
fn exec_keeps_mux_out_of_the_command_it_runs() {
    let world = World::new();
    let proj = world.project(&[("README.md", "hello\n")]);
    let ws = world.workon(&proj).arg("create").assert().success();
    let path = String::from_utf8_lossy(&ws.get_output().stdout).trim().to_string();

    let out = world
        .workon(&proj)
        .args(["exec", "--mux", "tmux", path.as_str(), "--", "/bin/echo", "only"])
        .assert()
        .success();
    assert_eq!(String::from_utf8_lossy(&out.get_output().stdout), "only\n");
}

/// The commands `create` prints name the multiplexer the next one has to name too.
#[test]
fn create_prints_commands_that_name_the_multiplexer_unless_it_is_zellij() {
    for (mux, flag) in [("zellij", ""), ("tmux", " --mux tmux"), ("zmx", " --mux zmx"), ("rex", " --mux rex")] {
        let world = World::new();
        let proj = world.project(&[("README.md", "hello\n")]);
        let out = world.workon(&proj).args(["--mux", mux, "create"]).assert().success().get_output().clone();
        let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let ws_id = path.rsplit_once("proj-").map(|(_, id)| id).expect("a ws id");
        let stderr = String::from_utf8_lossy(&out.stderr);
        let attach = format!("  Attach:  workon attach {ws_id}{flag}\n");
        assert!(stderr.contains(&attach), "{mux}: missing {attach:?}:\n{stderr}");
    }
}

/// The resume line a finished `-w` prints is run later, in a shell that only has its words.
#[test]
fn w_prints_a_resume_command_that_names_the_multiplexer() {
    let world = World::new();
    let proj = world.project(&[("README.md", "hello\n")]);
    let out = world.workon(&proj).args(["--mux", "tmux", "-w"]).assert().success().get_output().clone();
    let stderr = String::from_utf8_lossy(&out.stderr);
    let line = stderr.lines().find(|line| line.contains("Resume with:")).unwrap_or_else(|| panic!("{stderr}"));
    assert!(line.ends_with(" --mux tmux"), "{line}");
}
