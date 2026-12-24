//! `--mux rex`.
//!
//! Stub tests record the argv workon passes. The rest start a private Rex server and
//! drive the real `rex` against it, and skip when Rex is not installed. `open` is a stub
//! and the real `rex` never sees `do`: those open and steer the Rex app, so showing a
//! session in the app is not covered here.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use predicates::prelude::*;

use super::mux::{bless, bless_empty, calls_starting, drive, installed, project, session_name, wait_and_read};
use crate::support::World;

/// The apps a server lists for an owner with a phone: it arrives over the network, this
/// machine's app over the Unix socket, beside a connection that has not said what it is.
const PHONE: &str = r#"{"client_id":"client:phone","info":{"kind":"app","platform":"ios"},"principal":{"kind":"peer","transport":"tailscale"}}"#;
const UNNAMED: &str = r#"{"client_id":"client:unnamed","principal":{"kind":"peer","transport":"unix"}}"#;
const LOCAL: &str = r#"{"client_id":"client:mac","info":{"kind":"app","platform":"macos"},"principal":{"kind":"peer","transport":"unix"}}"#;

/// What Rex 1.0.1 says with Remote Control off.
const REFUSAL: &str = "Rex.app is not accepting actions. Turn on Remote Control in its Settings under General.";

/// This machine's app is connected, as when Rex is already open.
fn connect_app(world: &World) {
    std::fs::write(world.path().join("rex-app"), "").expect("a connected app");
}

/// A `rex` with one session, which exists while its file does and takes its label from its
/// content (`demo` when it existed at the start). The first waiting listing after `do`
/// still has the terminal and the next is empty. A `rex-listing` stub replaces the
/// waiting listing, a `rex-anywhere` stub answers the listing of every session, a
/// `rex-blocks` stub replaces what the session holds, and `split` fails without a
/// `rex-split` stub. A `rex-app.late` file connects the app after one look for it.
fn stateful_rex(world: &World, session_exists: bool, show: &str) {
    let state = world.path().join("rex-session");
    let shown = world.path().join("rex-shown");
    let app = world.path().join("rex-app");
    if session_exists {
        std::fs::write(&state, "demo").expect("an existing session");
    }
    let body = format!(
        r#"state='{state}'
shown='{shown}'
app='{app}'
full='{{"blocks":[{{"block_id":"block:1"}}]}}'
made='{{"session_id":"session:1","initial_windows":[{{"block_ids":["block:1"]}}]}}'
if [ "$1" = -C ]; then shift 2; fi
case "$1 $2" in
  "client ls")
    if [ -e "$app" ]; then echo '{{"clients":[{PHONE},{UNNAMED},{LOCAL}]}}'
    else echo '{{"clients":[{PHONE},{UNNAMED}]}}'; fi
    if [ -e "$app.late" ]; then /bin/mv "$app.late" "$app"; fi ;;
  "ls --json")
    if [ -e "$state" ]; then printf '{{"sessions":[{{"session_id":"session:1","label":"%s"}}]}}' "$(cat "$state")"
    else echo '{{"sessions":[]}}'; fi ;;
  "block ls")
    case "$*" in
      *" -A "*) if command -v rex-anywhere >/dev/null; then rex-anywhere block; fi ;;
      *--autostart=false*)
        if command -v rex-listing >/dev/null; then exec rex-listing; fi
        if [ -e "$shown" ]; then /bin/rm -f "$shown"; echo "$full"; else echo '{{"blocks":[]}}'; fi ;;
      *) if command -v rex-blocks >/dev/null; then exec rex-blocks block; fi
         echo "$full" ;;
    esac ;;
  "new --json")
    : > "$state"
    echo "$made" ;;
  "new "*)
    printf %s "$2" > "$state"
    echo "$made" ;;
  "do session.select") {show} ;;
  "session kill") /bin/rm -f "$state" ;;
  "session rename") ;;
  "capture -s") echo ready ;;
  "split -b") if command -v rex-split >/dev/null; then rex-split split; else exit 1; fi ;;
  "send -s"|"send-key -s") ;;
  *) echo "Error: unknown command \"$1\" for \"rex\"" >&2; exit 1 ;;
esac"#,
        state = state.display(),
        shown = shown.display(),
        app = app.display(),
    );
    world.stubs.set("rex", &body);
    world.stubs.set("open", &format!(": > '{}'", app.display()));
}

fn shows(world: &World) -> String {
    format!(": > '{}'", world.path().join("rex-shown").display())
}

/// Each call's first two arguments.
fn verbs(world: &World) -> Vec<String> {
    world
        .stubs
        .calls("rex")
        .into_iter()
        .map(|call| call.args.iter().take(2).cloned().collect::<Vec<_>>().join(" "))
        .collect()
}

#[test]
fn rex_run_creates_a_session_and_types_the_command() {
    let world = World::new();
    let proj = project(&world);
    bless_empty(&world);
    stateful_rex(&world, false, ":");

    world
        .workon(&proj)
        .args(["--mux", "rex", "run", "--name", "demo", "--config", "empty", "--command", "printf ready"])
        .assert()
        .success();

    let dir = proj.display().to_string();
    let created = calls_starting(&world, "rex", "new");
    assert_eq!(created.len(), 1, "{created:?}");
    assert_eq!(created[0].args, ["new", "demo", "--json", "--cwd", dir.as_str()]);
    let typed = calls_starting(&world, "rex", "send");
    assert_eq!(typed[0].args, ["send", "-s", "session:1", "--", "printf ready"]);
    assert_eq!(calls_starting(&world, "rex", "send-key")[0].args, ["send-key", "-s", "session:1", "enter"]);
    assert!(world.stubs.calls("open").is_empty());
}

#[cfg(target_os = "macos")]
#[test]
fn rex_opens_the_app_on_the_session_and_waits_for_it_to_end() {
    let world = World::new();
    let proj = project(&world);
    bless_empty(&world);
    stateful_rex(&world, false, &shows(&world));

    world
        .workon(&proj)
        .args(["--mux", "rex", "--config", "empty", "--name", "demo"])
        .assert()
        .success()
        .stderr(predicate::str::contains("Session 'demo' is open in Rex. workon returns when the session ends."));

    let opened = world.stubs.calls("open");
    assert_eq!(opened.len(), 1, "{opened:?}");
    assert_eq!(opened[0].args, ["-b", "com.superlogical.rex"]);
    let verbs = verbs(&world);
    let select = verbs.iter().position(|verb| verb.starts_with("-C ")).expect("selected");
    // Two listings while waiting (one terminal, then none), a look for that terminal in
    // other sessions, then the empty session goes.
    assert_eq!(verbs[select + 1..], ["block ls", "block ls", "block ls", "session kill"], "{verbs:?}");
}

#[test]
fn rex_switches_only_this_machines_app_and_leaves_a_connected_one_open() {
    let world = World::new();
    let proj = project(&world);
    bless_empty(&world);
    stateful_rex(&world, true, &shows(&world));
    connect_app(&world);

    world.workon(&proj).args(["--mux", "rex", "--config", "empty", "--name", "demo"]).assert().success();

    assert!(world.stubs.calls("open").is_empty());
    assert!(calls_starting(&world, "rex", "new").is_empty());
    let selected = calls_starting(&world, "rex", "-C");
    assert_eq!(selected.len(), 1, "{selected:?}");
    assert_eq!(selected[0].args, ["-C", "client:mac", "do", "session.select", "session_id=session:1"]);
}

#[test]
fn rex_says_how_to_allow_the_app_when_it_refuses() {
    let world = World::new();
    let proj = project(&world);
    bless_empty(&world);
    stateful_rex(&world, true, &format!("echo 'Error: {REFUSAL}' >&2; exit 1"));
    connect_app(&world);

    world
        .workon(&proj)
        .args(["--mux", "rex", "--config", "empty", "--name", "demo"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Rex did not show session 'demo', which is still running."))
        .stderr(predicate::str::contains("Turn on Remote Control under General in the Rex app's settings"))
        .stderr(predicate::str::contains(REFUSAL))
        .stderr(predicate::str::contains("  Destroy: rex session kill session:1"));

    assert_eq!(calls_starting(&world, "rex", "-C").len(), 1, "a refusal is not retried");
    assert!(calls_starting(&world, "rex", "session").is_empty());
}

/// A private Rex server for one world, and the stub that points `workon` at it.
struct Server {
    bin: PathBuf,
    socket: String,
    child: Child,
}

impl Server {
    fn start(world: &World, bin: &Path) -> Self {
        let dir = world.socket_dir("rex");
        let socket = dir.join("s").display().to_string();
        let config = world.home().join("rex.lua");
        std::fs::write(&config, "").expect("an empty config");
        // Rex runs the account's login shell. A zsh with no startup file opens its
        // setup wizard, which swallows what is typed.
        std::fs::write(world.home().join(".zshrc"), "").expect("a zshrc");
        let child = Command::new(bin)
            .args(["server", "run", "--restore=false", "--listen", &socket, "--state-dir"])
            .arg(dir.join("state"))
            .env_clear()
            .env("HOME", world.home())
            .env("SHELL", "/bin/sh")
            .env("PATH", world.stubs.path())
            .env("REX_CONFIG", &config)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("a rex server");
        let server = Self { bin: bin.to_path_buf(), socket, child };
        let start = Instant::now();
        while !server.rex(&["ls"]).status.success() {
            assert!(start.elapsed() < Duration::from_secs(20), "the rex server did not start");
            std::thread::sleep(Duration::from_millis(100));
        }
        let text = bin.display().to_string();
        assert!(!text.contains('\''), "{text}");
        world.stubs.set(
            "rex",
            &format!(
                "case \"$1\" in -C|do) exit 0 ;; client) echo '{{\"clients\":[{}]}}'; exit 0 ;; esac\n\
                 REX_SERVER='{}' REX_AUTOSTART=0 exec '{text}' \"$@\"",
                LOCAL, server.socket
            ),
        );
        server
    }

    fn rex(&self, args: &[&str]) -> std::process::Output {
        Command::new(&self.bin)
            .args(args)
            .env_remove("REX_BLOCK")
            .env("REX_SERVER", &self.socket)
            .env("REX_AUTOSTART", "0")
            .output()
            .expect("rex runs")
    }

    fn json(&self, args: &[&str]) -> serde_json::Value {
        let out = self.rex(args);
        assert!(out.status.success(), "rex {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice(&out.stdout).expect("JSON")
    }

    /// `(id, label)` of every session.
    fn sessions(&self) -> Vec<(String, String)> {
        self.json(&["ls", "--json"])["sessions"]
            .as_array()
            .expect("sessions")
            .iter()
            .map(|s| (s["session_id"].as_str().expect("id").into(), s["label"].as_str().expect("label").into()))
            .collect()
    }

    fn terminals(&self, id: &str) -> usize {
        self.json(&["block", "ls", "-s", id, "--json"])["blocks"].as_array().expect("blocks").len()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // `rex server stop` needs the state directory to match, and waiting on a
        // server that stayed up would hang the run.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Rex has no CI package here, so unlike the others a missing one only skips.
fn real_rex() -> Option<PathBuf> {
    let found = installed("rex");
    if found.is_none() {
        eprintln!("skipped: rex is not installed");
    }
    found
}

fn run_session(world: &World, proj: &Path, name: &str, config: &str) {
    let mut run =
        world.tui_with(proj, &["--mux", "rex", "run", "--name", name, "--config", config], &[("SHELL", "/bin/sh")]);
    assert!(run.wait_for_exit(), "{}", run.screen());
}

fn send(world: &World, proj: &Path, name: &str, text: &str) {
    world.workon(proj).args(["--mux", "rex", "send", "--name", name, text]).assert().success();
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(30), "{what}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[test]
fn rex_run_send_and_history() {
    let Some(bin) = real_rex() else { return };
    let world = World::new();
    let _server = Server::start(&world, &bin);
    drive(&world, "rex");
}

#[test]
fn rex_matches_names_exactly_and_replaces_only_an_ended_session() {
    let Some(bin) = real_rex() else { return };
    let world = World::new();
    let proj = project(&world);
    bless_empty(&world);
    let server = Server::start(&world, &bin);
    let name = session_name(&world);

    run_session(&world, &proj, &name, "empty");
    let first = server.sessions();
    run_session(&world, &proj, &name, "empty");
    assert_eq!(server.sessions(), first, "a running session is left alone");

    // Rex itself matches labels without case.
    world
        .workon(&proj)
        .args(["--mux", "rex", "history", "--name", &name.to_uppercase()])
        .assert()
        .failure()
        .stderr(predicate::str::contains("is not running"));

    send(&world, &proj, &name, "exit");
    until("the shell did not exit", || server.terminals(&first[0].0) == 0);
    world
        .workon(&proj)
        .args(["--mux", "rex", "send", "--name", &name, "true"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(format!("session '{name}' is not running")));

    run_session(&world, &proj, &name, "empty");
    let after = server.sessions();
    assert_eq!(after.len(), 1, "{after:?}");
    assert_ne!(after[0].0, first[0].0);
    assert_eq!(server.terminals(&after[0].0), 1);
}

#[test]
fn rex_opens_every_pane_and_types_into_the_focused_one() {
    let Some(bin) = real_rex() else { return };
    let world = World::new();
    let proj = project(&world);
    bless(&world, "two", "layout {\n    pane\n    pane focus=true\n}\n");
    let server = Server::start(&world, &bin);
    let name = session_name(&world);

    run_session(&world, &proj, &name, "two");
    let id = server.sessions()[0].0.clone();
    assert_eq!(server.terminals(&id), 2);

    // Only the focused pane was split in after the first, so ending it leaves one.
    send(&world, &proj, &name, "printf 'pane-%s\\n' two");
    wait_and_read(&world, &proj, "rex", &name, "pane-two");
    let second =
        server.json(&["block", "ls", "-s", &id, "--json"])["blocks"][1]["block_id"].as_str().expect("id").to_string();
    let seen = server.rex(&["capture", "-b", &second]);
    assert!(String::from_utf8_lossy(&seen.stdout).contains("pane-two"), "typed into the other pane");
}

#[test]
fn rex_returns_from_attach_when_the_session_ends() {
    let Some(bin) = real_rex() else { return };
    let world = World::new();
    let proj = project(&world);
    bless_empty(&world);
    let server = Server::start(&world, &bin);
    let name = session_name(&world);

    let mut open =
        world.tui_with(&proj, &["--mux", "rex", "--config", "empty", "--name", &name], &[("SHELL", "/bin/sh")]);
    until("no session", || !server.sessions().is_empty());
    until("workon did not reach the wait", || open.screen().contains("returns when the session ends"));
    send(&world, &proj, &name, "exit");
    assert!(open.wait_for_exit(), "{}", open.screen());
    assert!(server.sessions().is_empty(), "the ended session is removed");
}

#[test]
fn rex_does_not_read_an_answer_without_a_list_as_no_sessions() {
    let world = World::new();
    let proj = project(&world);
    world.stubs.set("rex", "echo '{}'");

    world
        .workon(&proj)
        .args(["--mux", "rex", "history", "--name", "demo"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("rex ls did not print a list of sessions"));
}

#[test]
fn rex_does_not_read_an_answer_without_a_list_as_the_session_ending() {
    let world = World::new();
    let proj = project(&world);
    bless_empty(&world);
    stateful_rex(&world, true, &shows(&world));
    connect_app(&world);
    world.stubs.set("rex-listing", "echo '{}'");

    world
        .workon(&proj)
        .args(["--mux", "rex", "--config", "empty", "--name", "demo"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("rex block ls did not print a list of terminals"));

    assert!(calls_starting(&world, "rex", "session").is_empty());
}

#[test]
fn rex_waits_for_a_terminal_that_moved_to_another_session() {
    let world = World::new();
    let proj = project(&world);
    bless_empty(&world);
    stateful_rex(&world, true, &shows(&world));
    connect_app(&world);
    // Elsewhere for the first look, gone by the second.
    let elsewhere = world.path().join("rex-elsewhere");
    std::fs::write(&elsewhere, "").expect("a moved terminal");
    world
        .stubs
        .set("rex-anywhere", &format!("if [ -e '{0}' ]; then /bin/rm -f '{0}'; echo block:1; fi", elsewhere.display()));

    world.workon(&proj).args(["--mux", "rex", "--config", "empty", "--name", "demo"]).assert().success();

    let looks = calls_starting(&world, "rex-anywhere", "block").len();
    assert_eq!(looks, 2, "the session is kept while its terminal is elsewhere");
}

#[test]
fn w_keeps_the_workspace_and_says_how_to_reach_it_when_rex_does_not_show_it() {
    let world = World::new();
    let proj = world.project(&[("README.md", "hello\n")]);
    bless_empty(&world);
    stateful_rex(&world, false, &format!("echo 'Error: {REFUSAL}' >&2; exit 1"));
    connect_app(&world);

    let out = world.workon(&proj).args(["--mux", "rex", "-w", "--config", "empty"]).assert().failure();
    let stderr = String::from_utf8_lossy(&out.get_output().stderr).into_owned();

    let kept: Vec<_> = std::fs::read_dir(world.worktrees()).expect("worktrees").flatten().collect();
    assert_eq!(kept.len(), 1, "the workspace stays");
    let ws_id = kept[0].file_name().to_string_lossy().trim_start_matches("proj-").to_string();
    for line in [
        format!("Created workspace {ws_id}"),
        format!("  Attach:  workon attach {ws_id} --mux rex"),
        format!("  Destroy: workon destroy {ws_id}"),
        "  Destroy: rex session kill session:1".to_string(),
    ] {
        assert!(stderr.contains(&line), "missing {line:?}:\n{stderr}");
    }
    assert!(calls_starting(&world, "rex", "session").is_empty());
}

#[test]
fn rex_attach_does_not_need_zellij() {
    let world = World::new();
    let proj = world.project(&[("README.md", "hello\n")]);
    bless_empty(&world);
    stateful_rex(&world, false, &shows(&world));
    connect_app(&world);
    let created = world.workon(&proj).args(["create", "--config", "empty"]).assert().success();
    let path = String::from_utf8_lossy(&created.get_output().stdout).trim().to_string();
    world.stubs.remove("zellij");

    world.workon(Path::new(&path)).args(["--mux", "rex", "attach"]).assert().success();
}

#[test]
fn rex_names_a_session_that_starts_with_a_dash_after_creating_it() {
    let world = World::new();
    let proj = project(&world);
    bless_empty(&world);
    stateful_rex(&world, false, ":");

    world.workon(&proj).args(["--mux", "rex", "run", "--name=-demo", "--config", "empty"]).assert().success();

    let created = calls_starting(&world, "rex", "new");
    assert_eq!(&created[0].args[..3], ["new", "--json", "--cwd"]);
    let renamed = calls_starting(&world, "rex", "session");
    assert_eq!(renamed[0].args, ["session", "rename", "session:1", "--", "-demo"]);
}

#[test]
fn rex_removes_a_session_it_could_not_finish_creating() {
    let world = World::new();
    let proj = project(&world);
    bless(&world, "two", "layout {\n    pane\n    pane\n}\n");
    stateful_rex(&world, false, ":");

    world.workon(&proj).args(["--mux", "rex", "run", "--name", "demo", "--config", "two"]).assert().failure();

    let removed = calls_starting(&world, "rex", "session");
    assert_eq!(removed.len(), 1, "{removed:?}");
    assert_eq!(removed[0].args, ["session", "kill", "session:1"]);
}

#[test]
fn rex_run_takes_a_name_that_starts_with_a_dash() {
    let Some(bin) = real_rex() else { return };
    let world = World::new();
    let proj = project(&world);
    bless_empty(&world);
    let server = Server::start(&world, &bin);

    world.workon(&proj).args(["--mux", "rex", "run", "--name=-dash", "--config", "empty"]).assert().success();

    let labels: Vec<String> = server.sessions().into_iter().map(|session| session.1).collect();
    assert_eq!(labels, ["-dash"]);
}

#[test]
fn rex_attach_follows_a_terminal_moved_to_another_session() {
    let Some(bin) = real_rex() else { return };
    let world = World::new();
    let proj = project(&world);
    bless_empty(&world);
    let server = Server::start(&world, &bin);
    let name = session_name(&world);

    let mut open =
        world.tui_with(&proj, &["--mux", "rex", "--config", "empty", "--name", &name], &[("SHELL", "/bin/sh")]);
    until("no session", || !server.sessions().is_empty());
    until("workon did not reach the wait", || open.screen().contains("returns when the session ends"));

    let from = server.sessions()[0].0.clone();
    let block = server.json(&["block", "ls", "-s", &from, "--json"])["blocks"][0].clone();
    let to = server.json(&["new", "elsewhere", "--json"])["session_id"].as_str().expect("id").to_string();
    let request = serde_json::json!({"session_id": from, "window_id": block["window_id"], "to_session_id": to});
    server.json(&["api", "call", "session.transfer_window", &request.to_string()]);
    assert_eq!(server.terminals(&from), 0);

    // Watched for longer than two polls of the wait.
    let watched = Instant::now();
    until("the watch did not finish", || {
        assert!(server.sessions().iter().any(|session| session.0 == from), "returned while its terminal runs");
        watched.elapsed() > Duration::from_secs(3)
    });

    let block_id = block["block_id"].as_str().expect("id");
    assert!(server.rex(&["send", "-b", block_id, "--", "exit"]).status.success());
    assert!(server.rex(&["send-key", "-b", block_id, "enter"]).status.success());
    assert!(open.wait_for_exit(), "{}", open.screen());
    assert!(server.sessions().iter().all(|session| session.0 != from), "the ended session is removed");
}

/// `workon --mux rex` in the project, with a limit: a wait that never ends has to fail.
fn open_demo(world: &World, proj: &Path) -> assert_cmd::assert::Assert {
    world
        .workon(proj)
        .args(["--mux", "rex", "--config", "empty", "--name", "demo"])
        .timeout(Duration::from_secs(60))
        .assert()
}

#[test]
fn rex_does_not_count_a_session_without_a_terminal_as_running() {
    let world = World::new();
    let proj = project(&world);
    stateful_rex(&world, true, ":");
    world.stubs.set("rex-blocks", "echo '{\"blocks\":[]}'");

    world
        .workon(&proj)
        .args(["--mux", "rex", "history", "--name", "demo"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("session 'demo' is not running"));
}

#[test]
fn rex_waits_for_the_app_to_connect() {
    let world = World::new();
    let proj = project(&world);
    bless_empty(&world);
    stateful_rex(&world, true, &shows(&world));
    std::fs::write(world.path().join("rex-app.late"), "").expect("a slow app");

    open_demo(&world, &proj).success();

    let opened = world.stubs.calls("open").len();
    assert_eq!(opened, usize::from(cfg!(target_os = "macos")), "only macOS has the app to open");
}

#[test]
fn rex_asks_again_while_the_app_is_still_connecting() {
    let world = World::new();
    let proj = project(&world);
    bless_empty(&world);
    let tried = world.path().join("rex-tried");
    let show = format!(
        "if [ -e '{0}' ]; then {1}; else : > '{0}'; echo 'Error: no app client is connected' >&2; exit 1; fi",
        tried.display(),
        shows(&world)
    );
    stateful_rex(&world, true, &show);
    connect_app(&world);

    open_demo(&world, &proj).success();

    assert_eq!(calls_starting(&world, "rex", "-C").len(), 2);
}

#[test]
fn rex_returns_when_the_session_is_removed_while_it_waits() {
    let world = World::new();
    let proj = project(&world);
    bless_empty(&world);
    stateful_rex(&world, true, &shows(&world));
    connect_app(&world);
    world.stubs.set("rex-listing", "echo 'Error: session not found' >&2; exit 1");

    open_demo(&world, &proj).success();

    assert!(calls_starting(&world, "rex", "session").is_empty());
}

#[test]
fn rex_does_not_read_a_failed_listing_as_the_session_ending() {
    let world = World::new();
    let proj = project(&world);
    bless_empty(&world);
    stateful_rex(&world, true, &shows(&world));
    connect_app(&world);
    world.stubs.set("rex-listing", "echo 'Error: connection refused' >&2; exit 1");

    open_demo(&world, &proj).failure().stderr(predicate::str::contains("connection refused"));

    assert!(calls_starting(&world, "rex", "session").is_empty());
}

#[test]
fn rex_splits_every_later_pane_and_focuses_the_layouts_choice() {
    let world = World::new();
    let proj = project(&world);
    bless(&world, "three", "layout {\n    pane\n    pane focus=true\n    pane\n}\n");
    stateful_rex(&world, false, ":");
    world.stubs.set("rex-split", ":");

    world.workon(&proj).args(["--mux", "rex", "run", "--name", "demo", "--config", "three"]).assert().success();

    let focus: Vec<String> =
        calls_starting(&world, "rex", "split").into_iter().map(|call| call.args[3].clone()).collect();
    assert_eq!(focus, ["--focus=true", "--focus=false"]);
}

#[test]
fn rex_new_session_replaces_a_running_one() {
    let world = World::new();
    let proj = project(&world);
    bless_empty(&world);
    stateful_rex(&world, true, &shows(&world));
    connect_app(&world);

    world
        .workon(&proj)
        .args(["--mux", "rex", "--config", "empty", "--name", "demo", "--new-session"])
        .timeout(Duration::from_secs(60))
        .assert()
        .success();

    let verbs = verbs(&world);
    let removed = verbs.iter().position(|verb| verb == "session kill").expect("the old session is removed");
    let created = verbs.iter().position(|verb| verb.starts_with("new ")).expect("a new session");
    assert!(removed < created, "{verbs:?}");
}

#[test]
fn rex_history_prints_what_the_session_shows() {
    let world = World::new();
    let proj = project(&world);
    stateful_rex(&world, true, ":");

    world.workon(&proj).args(["--mux", "rex", "history", "--name", "demo"]).assert().success().stdout("ready\n");
}
