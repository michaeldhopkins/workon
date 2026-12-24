//! The built `workon` on a pseudo-terminal, for each place it hands the terminal to zellij
//! or reads an answer from it. `tests/tui.toml` lists them; zellij is a stub that records
//! how it was called (`support::Stubs`).

mod mux;
mod rex;

use crate::support::World;

/// zellij's stub, answering as the default does and also doing `on_launch` (a shell
/// snippet, run in the session's directory) when asked for a new session.
fn zellij_that(on_launch: &str, listing: &str) -> String {
    format!(
        "case \"$1\" in\n\
         --version) echo 'zellij 0.43.1' ;;\n\
         list-sessions) {listing} ;;\n\
         --new-session-with-layout) {on_launch} ;;\n\
         esac"
    )
}

/// Wait until the save question has been shown `count` times.
fn wait_for_question(tui: &mut crate::support::pty::Tui, count: usize) {
    let start = std::time::Instant::now();
    while tui.screen().matches("? [Y/n]").count() < count {
        assert!(start.elapsed().as_secs() < 30, "question {count} never came:\n{}", tui.screen());
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

const NO_SESSIONS: &str = "echo 'No active zellij sessions found.' >&2; exit 1";

fn workon_branches(world: &World, proj: &std::path::Path) -> String {
    world.git(proj, &["branch", "--list", "workon/*"])
}

/// Waits (bounded) for the background `rm -rf` teardown starts.
fn assert_removed_soon(dir: &std::path::Path) {
    let start = std::time::Instant::now();
    loop {
        if !dir.exists() {
            return;
        }
        assert!(start.elapsed() < std::time::Duration::from_secs(10), "{} was never removed", dir.display());
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn w_hands_a_new_workspace_to_zellij_and_removes_it_on_quit() {
    let world = World::new();
    let proj = world.project(&[("README.md", "hello\n")]);
    // The worktree is removed once zellij returns, so look at it while the session runs.
    world.stubs.set("zellij", &zellij_that("cp README.md \"$HOME/seen-at-launch\"", NO_SESSIONS));

    let mut tui = world.tui(&proj, &["-w"]);
    assert!(tui.wait_for_exit(), "{}", tui.screen());

    let launch = world.stubs.call("zellij", "--new-session-with-layout");
    assert_eq!(launch.args[2], "--session", "{launch:?}");
    assert!(launch.args[3].starts_with("proj-ws-"), "{launch:?}");
    assert!(launch.cwd.starts_with(world.worktrees()), "zellij runs in the new worktree: {launch:?}");
    let seen = std::fs::read_to_string(world.home().join("seen-at-launch")).unwrap_or_default();
    assert_eq!(seen, "hello\n", "the worktree holds the project when zellij starts");
    assert!(!tui.screen().contains("Save under"), "nothing changed, so nothing to ask");
    assert_removed_soon(&launch.cwd);
    assert_eq!(workon_branches(&world, &proj), "");
}

#[test]
fn save_prompt_yes_keeps_the_work_on_a_branch() {
    let world = World::new();
    let proj = world.project(&[("README.md", "hello\n")]);
    world.stubs.set("zellij", &zellij_that("echo work > notes.txt", NO_SESSIONS));

    let mut tui = world.tui(&proj, &["-w"]);
    tui.wait_for_text("changed:  notes.txt");
    tui.wait_for_text("? [Y/n]");
    tui.press("y\r");
    assert!(tui.wait_for_exit(), "{}", tui.screen());

    let ws_dir = world.stubs.call("zellij", "--new-session-with-layout").cwd;
    let ws_id = ws_dir.file_name().unwrap().to_string_lossy().trim_start_matches("proj-").to_string();
    assert_eq!(workon_branches(&world, &proj).trim(), format!("workon/{ws_id}"));
    let saved = world.git(&proj, &["show", &format!("workon/{ws_id}:notes.txt")]);
    assert_eq!(saved, "work\n");
    assert_removed_soon(&ws_dir);
}

#[test]
fn save_prompt_no_discards_the_work() {
    let world = World::new();
    let proj = world.project(&[("README.md", "hello\n")]);
    world.stubs.set("zellij", &zellij_that("echo work > notes.txt", NO_SESSIONS));

    let mut tui = world.tui(&proj, &["-w"]);
    tui.wait_for_text("? [Y/n]");
    tui.press("n\r");
    assert!(tui.wait_for_exit(), "{}", tui.screen());

    assert_eq!(workon_branches(&world, &proj), "");
    assert_removed_soon(&world.stubs.call("zellij", "--new-session-with-layout").cwd);
}

#[test]
fn workon_launches_a_session_named_for_the_project_in_the_project() {
    let world = World::new();
    let proj = world.project(&[]);

    let mut tui = world.tui(&proj, &[]);
    assert!(tui.wait_for_exit(), "{}", tui.screen());

    let launch = world.stubs.call("zellij", "--new-session-with-layout");
    assert_eq!(launch.args[2..], ["--session", "proj"]);
    assert_eq!(launch.cwd, proj);
}

#[test]
fn workon_attaches_to_the_projects_running_session() {
    let world = World::new();
    let proj = world.project(&[]);
    world.stubs.set("zellij", &zellij_that("exit 0", "echo 'proj [Created 1m ago]'"));

    let mut tui = world.tui(&proj, &[]);
    assert!(tui.wait_for_exit(), "{}", tui.screen());

    let attach = world.stubs.call("zellij", "attach");
    assert_eq!(attach.args, ["attach", "proj"]);
    assert_eq!(attach.cwd, proj);
    assert!(world.stubs.calls("zellij").iter().all(|c| c.args[0] != "--new-session-with-layout"));
}

#[test]
fn new_session_deletes_the_running_session_and_launches_anew() {
    let world = World::new();
    let proj = world.project(&[]);
    world.stubs.set("zellij", &zellij_that("exit 0", "echo 'proj [Created 1m ago]'"));

    let mut tui = world.tui(&proj, &["--new-session"]);
    assert!(tui.wait_for_exit(), "{}", tui.screen());

    assert_eq!(world.stubs.call("zellij", "delete-session").args, ["delete-session", "proj", "--force"]);
    assert_eq!(world.stubs.call("zellij", "--new-session-with-layout").cwd, proj);
}

#[test]
fn attach_hands_an_existing_workspace_to_zellij_and_keeps_it() {
    let world = World::new();
    let proj = world.project(&[]);
    let created = world.workon(&proj).args(["create", "--json"]).assert().success().get_output().stdout.clone();
    let created: serde_json::Value = serde_json::from_slice(&created).unwrap();
    let ws_id = created["ws_id"].as_str().unwrap();

    let mut tui = world.tui(&proj, &["attach", ws_id]);
    assert!(tui.wait_for_exit(), "{}", tui.screen());

    let launch = world.stubs.call("zellij", "--new-session-with-layout");
    assert_eq!(launch.cwd.to_str(), created["path"].as_str());
    assert!(launch.cwd.exists(), "attach leaves the workspace in place");
}

/// Issue #2: a Rails app whose database listing fails, so `-w` stops to ask before zellij.
fn world_whose_schema_load_fails() -> (World, std::path::PathBuf) {
    let world = World::new();
    let proj = world.project(&[
        ("config/database.yml", "test:\n  adapter: postgresql\n"),
        ("config/application.rb", "module WorkonCli\nend\n"),
    ]);
    world.stubs.set("bundle", "echo 'bundler: cannot load' >&2; exit 1");
    (world, proj)
}

#[test]
fn not_ready_pause_enter_opens_the_session_anyway() {
    let (world, proj) = world_whose_schema_load_fails();

    let mut tui = world.tui(&proj, &["-w"]);
    tui.wait_for_text("Open it anyway? [Y/n]");
    assert!(world
        .stubs
        .calls("zellij")
        .iter()
        .all(|c| c.args.first().is_none_or(|a| a != "--new-session-with-layout")));
    tui.press("\r");
    assert!(tui.wait_for_exit(), "{}", tui.screen());

    let launch = world.stubs.call("zellij", "--new-session-with-layout");
    assert!(launch.cwd.starts_with(world.worktrees()), "{launch:?}");
    assert_removed_soon(&launch.cwd);
}

#[test]
fn not_ready_pause_n_removes_the_workspace_without_launching() {
    let (world, proj) = world_whose_schema_load_fails();

    let mut tui = world.tui(&proj, &["-w"]);
    tui.wait_for_text("Open it anyway? [Y/n]");
    tui.press("n\r");
    assert_eq!(tui.wait_for_exit_code(), 3, "{}", tui.screen());

    assert!(world
        .stubs
        .calls("zellij")
        .iter()
        .all(|c| c.args.first().is_none_or(|a| a != "--new-session-with-layout")));
    assert!(tui.screen().contains("Cleaning up workspace"), "{}", tui.screen());
    assert!(!tui.screen().contains("Save under"), "declining asks nothing more");
    assert_eq!(world.stubs.calls("dropdb").len(), 0, "a failed listing records no database to drop");
    let left: Vec<_> = std::fs::read_dir(world.worktrees()).unwrap().flatten().map(|e| e.path()).collect();
    for dir in &left {
        assert_removed_soon(dir);
    }
}

/// `-w --resume` copies the agent's transcript, found anywhere under the home directory's
/// `.claude` `projects` directory, into the new workspace's project directory, so `claude --resume` finds
/// it there.
#[test]
fn w_resume_carries_the_transcript_into_the_new_workspace() {
    let world = World::new();
    let proj = world.project(&[]);
    let session = "0b7c9a52-3f1e-4d2b-9a8e-5c6d7e8f9a0b";
    let old = world.home().join(".claude").join("projects").join("-elsewhere");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join(format!("{session}.jsonl")), "{\"transcript\":1}\n").unwrap();

    let mut tui = world.tui(&proj, &["-w", "--resume", session]);
    assert!(tui.wait_for_exit(), "{}", tui.screen());

    assert!(tui.screen().contains("Migrated Claude session to new workspace"), "{}", tui.screen());
    let projects = world.home().join(".claude").join("projects");
    let copies: Vec<_> = std::fs::read_dir(&projects)
        .unwrap()
        .flatten()
        .map(|e| e.path().join(format!("{session}.jsonl")))
        .filter(|p| p.is_file() && !p.starts_with(&old))
        .collect();
    assert_eq!(copies.len(), 1, "one copy beside the original: {copies:?}");
    assert_eq!(std::fs::read_to_string(&copies[0]).unwrap(), "{\"transcript\":1}\n");
}

/// `-w`'s teardown after the session ends goes through the `before-destroy` hook: a refusal keeps
/// the workspace and exits 1 with the command's output, and no cleanup starts.
#[test]
fn w_keeps_the_workspace_when_the_before_destroy_command_refuses() {
    let world = World::new();
    let proj = world.project(&[("README.md", "hello\n")]);
    world.stubs.set("zellij", &zellij_that("echo work > notes.txt", NO_SESSIONS));
    world.stubs.set("gate", "echo 'pull 12 uses this workspace'; exit 1");
    world.default_config_declaring("before-destroy \"gate\"");

    let mut tui = world.tui(&proj, &["-w"]);
    assert_eq!(tui.wait_for_exit_code(), 1, "{}", tui.screen());

    let screen = tui.screen();
    assert!(screen.contains("refusing to remove") && screen.contains("pull 12 uses this workspace"), "{screen}");
    assert!(!screen.contains("Cleaning up") && !screen.contains("Save under"), "{screen}");
    let ws_dir = world.stubs.call("zellij", "--new-session-with-layout").cwd;
    assert!(ws_dir.join("notes.txt").is_file(), "the workspace and its work are untouched");
    assert_eq!(world.stubs.call("gate", ws_dir.to_str().unwrap()).args, [ws_dir.display().to_string()]);
}

#[test]
fn w_removes_the_workspace_when_the_before_destroy_command_allows() {
    let world = World::new();
    let proj = world.project(&[("README.md", "hello\n")]);
    world.stubs.set("zellij", &zellij_that("true", NO_SESSIONS));
    world.stubs.set("gate", "exit 0");
    world.default_config_declaring("before-destroy \"gate\"");

    let mut tui = world.tui(&proj, &["-w"]);
    assert!(tui.wait_for_exit(), "{}", tui.screen());

    let ws_dir = world.stubs.call("zellij", "--new-session-with-layout").cwd;
    assert_eq!(world.stubs.calls("gate").len(), 1);
    assert_eq!(world.stubs.calls("gate")[0].args, [ws_dir.display().to_string()]);
    assert_removed_soon(&ws_dir);
}

/// Declining the not-ready pause removes the workspace through the same teardown, so the hook gates it too.
#[test]
fn not_ready_pause_n_is_refused_when_the_before_destroy_command_refuses() {
    let (world, proj) = world_whose_schema_load_fails();
    world.stubs.set("gate", "echo 'in use'; exit 1");
    world.default_config_declaring("before-destroy \"gate\"");

    let mut tui = world.tui(&proj, &["-w"]);
    tui.wait_for_text("Open it anyway? [Y/n]");
    tui.press("n\r");
    assert_eq!(tui.wait_for_exit_code(), 1, "{}", tui.screen());

    let screen = tui.screen();
    assert!(screen.contains("refusing to remove") && screen.contains("in use"), "{screen}");
    let kept: Vec<_> = std::fs::read_dir(world.worktrees()).unwrap().flatten().collect();
    assert_eq!(kept.len(), 1, "the workspace is kept");
    assert!(kept[0].path().is_dir());
}

/// Waits (bounded) for `path` to exist.
fn wait_for_file(path: &std::path::Path) {
    let start = std::time::Instant::now();
    while !path.exists() {
        assert!(start.elapsed() < std::time::Duration::from_secs(10), "{} never appeared", path.display());
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// The hook is read again when the session ends, not once at its start: a declaration added while
/// the session is open still gates the removal.
#[test]
fn w_reads_the_hook_again_at_teardown() {
    let world = World::new();
    let proj = world.project(&[("README.md", "hello\n")]);
    world.stubs.set(
        "zellij",
        &zellij_that("touch \"$HOME/launched\"; while [ ! -f \"$HOME/go\" ]; do sleep 0.1; done", NO_SESSIONS),
    );
    world.stubs.set("gate", "echo 'in use'; exit 1");

    let mut tui = world.tui(&proj, &["-w"]);
    wait_for_file(&world.home().join("launched"));
    world.default_config_declaring("before-destroy \"gate\"");
    std::fs::write(world.home().join("go"), "").unwrap();
    assert_eq!(tui.wait_for_exit_code(), 1, "{}", tui.screen());

    let screen = tui.screen();
    assert!(screen.contains("refusing to remove") && screen.contains("in use"), "{screen}");
    let kept: Vec<_> = std::fs::read_dir(world.worktrees()).unwrap().flatten().collect();
    assert_eq!(kept.len(), 1, "the workspace is kept");
}

/// An unreadable default config stops `-w` before anything is created.
#[test]
fn w_does_not_start_under_an_untrusted_default_config() {
    let world = World::new();
    let proj = world.project(&[("README.md", "hello\n")]);
    let configs = world.home().join(".config/workon/configs");
    std::fs::create_dir_all(&configs).unwrap();
    std::fs::write(configs.join("default.kdl"), include_str!("../../layouts/workon.kdl")).unwrap();

    let mut tui = world.tui(&proj, &["-w"]);
    assert_eq!(tui.wait_for_exit_code(), 1, "{}", tui.screen());
    assert!(tui.screen().contains("refusing to run an untrusted config"), "{}", tui.screen());
    assert!(world
        .stubs
        .calls("zellij")
        .iter()
        .all(|c| c.args.first().is_none_or(|a| a != "--new-session-with-layout")));
    assert!(!world.worktrees().exists() || std::fs::read_dir(world.worktrees()).unwrap().next().is_none());
}

fn jj_bin() -> Option<std::path::PathBuf> {
    let out = std::process::Command::new("/bin/sh").arg("-c").arg("command -v jj").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let path = String::from_utf8(out.stdout).ok()?;
    let path = path.trim();
    (!path.is_empty()).then(|| std::path::PathBuf::from(path))
}

fn run_jj(world: &World, dir: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new(jj_bin().expect("jj"))
        .args(args)
        .current_dir(dir)
        .env("HOME", world.home())
        .env("XDG_CONFIG_HOME", world.home().join(".config"))
        .env_remove("JJ_CONFIG")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("jj runs");
    assert!(out.status.success(), "jj {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn jj_world() -> Option<(World, std::path::PathBuf)> {
    let bin = jj_bin()?;
    let world = World::new();
    world.stubs.set("jj", &format!("exec '{}' \"$@\"", bin.display()));
    let proj = world.project(&[("README.md", "hello\n")]);
    run_jj(&world, &proj, &["git", "init", "--colocate"]);
    run_jj(&world, &proj, &["bookmark", "track", "main@origin"]);
    Some((world, proj))
}

#[test]
fn w_jj_save_prompt_records_new_file_and_keeps_primary_clean() {
    let Some((world, proj)) = jj_world() else { return };
    run_jj(&world, &proj, &["status"]);
    let primary_empty_before =
        run_jj(&world, &proj, &["log", "--ignore-working-copy", "--no-graph", "-r", "default@", "-T", "empty"]);
    assert_eq!(primary_empty_before.trim(), "true");
    let primary_file = proj.join("primary.txt");
    world.stubs.set(
        "zellij",
        &zellij_that(
            &format!("echo work > notes.txt; printf 'unsnapshotted\\n' > '{}'", primary_file.display()),
            NO_SESSIONS,
        ),
    );

    let mut tui = world.tui(&proj, &["-w"]);
    tui.wait_for_text("changed:  notes.txt");
    tui.wait_for_text("? [Y/n]");
    tui.press("y\r");
    assert!(tui.wait_for_exit(), "{}", tui.screen());

    let ws_dir = world.stubs.call("zellij", "--new-session-with-layout").cwd;
    let ws_id = ws_dir.file_name().unwrap().to_string_lossy().trim_start_matches("proj-").to_string();
    let bookmark = format!("workon/{ws_id}");
    assert_eq!(
        run_jj(&world, &proj, &["--ignore-working-copy", "--no-pager", "file", "show", "notes.txt", "-r", &bookmark]),
        "work\n"
    );
    assert_eq!(
        run_jj(&world, &proj, &["log", "--ignore-working-copy", "--no-graph", "-r", "default@", "-T", "empty"]).trim(),
        "true",
        "primary checkout was snapshotted by -w teardown"
    );
    assert_removed_soon(&ws_dir);
}

#[test]
fn w_jj_save_prompt_no_discards_new_file() {
    let Some((world, proj)) = jj_world() else { return };
    world.stubs.set("zellij", &zellij_that("echo work > notes.txt", NO_SESSIONS));

    let mut tui = world.tui(&proj, &["-w"]);
    tui.wait_for_text("changed:  notes.txt");
    tui.wait_for_text("? [Y/n]");
    tui.press("n\r");
    assert!(tui.wait_for_exit(), "{}", tui.screen());

    let ws_dir = world.stubs.call("zellij", "--new-session-with-layout").cwd;
    let ws_id = ws_dir.file_name().unwrap().to_string_lossy().trim_start_matches("proj-").to_string();
    let bookmarks = run_jj(&world, &proj, &["--ignore-working-copy", "--no-pager", "bookmark", "list"]);
    assert!(!bookmarks.contains(&format!("workon/{ws_id}")), "{bookmarks}");
    assert_removed_soon(&ws_dir);
}

#[test]
fn w_jj_keeps_workspace_when_recording_fails() {
    let Some((world, proj)) = jj_world() else { return };
    run_jj(&world, &proj, &["config", "set", "--repo", "snapshot.auto-track", "none()"]);
    world.stubs.set("zellij", &zellij_that("echo x > new.txt", NO_SESSIONS));

    let mut tui = world.tui(&proj, &["-w"]);
    assert_ne!(tui.wait_for_exit_code(), 0, "{}", tui.screen());
    let screen = tui.screen();
    assert!(screen.contains("new.txt"), "{screen}");
    let ws_dir = world.stubs.call("zellij", "--new-session-with-layout").cwd;
    assert!(ws_dir.join("new.txt").is_file(), "workspace and new.txt must stay");
}

#[test]
fn w_jj_save_prompt_keeps_late_file_written_at_prompt() {
    let Some((world, proj)) = jj_world() else { return };
    world.stubs.set("zellij", &zellij_that("echo first > first.txt", NO_SESSIONS));

    let mut tui = world.tui(&proj, &["-w"]);
    tui.wait_for_text("changed:  first.txt");
    tui.wait_for_text("? [Y/n]");
    let ws_dir = world.stubs.call("zellij", "--new-session-with-layout").cwd;
    std::fs::write(ws_dir.join("late.txt"), "do not lose me\n").unwrap();
    tui.press("y\r");
    wait_for_question(&mut tui, 2);
    tui.wait_for_text("changed:  late.txt");
    tui.press("y\r");

    assert!(tui.wait_for_exit(), "{}", tui.screen());
    let branches = workon_branches(&world, &proj);
    let saved = branches.trim().trim_start_matches(['*', '+', ' ']);
    assert_eq!(world.git(&proj, &["show", &format!("{saved}:late.txt")]), "do not lose me\n", "{branches}");
}

#[test]
fn w_git_save_prompt_keeps_late_file_written_at_stranded_prompt() {
    let world = World::new();
    let proj = world.project(&[("README.md", "hello\n")]);
    world.stubs.set(
        "zellij",
        &zellij_that(
            "echo orphan > orphan.txt && git add orphan.txt && git commit -m stranded && git checkout --detach origin/main",
            NO_SESSIONS,
        ),
    );

    let mut tui = world.tui(&proj, &["-w"]);
    tui.wait_for_text("stranded:");
    tui.wait_for_text("? [Y/n]");
    let ws_dir = world.stubs.call("zellij", "--new-session-with-layout").cwd;
    std::fs::write(ws_dir.join("late.txt"), "do not lose me\n").unwrap();
    tui.press("y\r");
    wait_for_question(&mut tui, 2);
    tui.wait_for_text("The files changed while the question was open. Asking again.");
    tui.wait_for_text("changed:  late.txt");
    tui.press("y\r");

    assert!(tui.wait_for_exit(), "{}", tui.screen());
    let id = ws_dir.file_name().unwrap().to_str().unwrap().trim_start_matches("proj-");
    assert_eq!(world.git(&proj, &["show", &format!("workon/{id}:late.txt")]), "do not lose me\n");
}

#[test]
fn w_prompt_edit_in_place_keeps_workspace_jj() {
    if jj_bin().is_none() {
        return;
    }
    for (with_parent, answer) in [(false, "y\r"), (false, "n\r"), (true, "y\r"), (true, "n\r")] {
        let Some((world, proj)) = jj_world() else { return };
        let on_launch = if with_parent {
            "printf 'prior\\n' > prior.txt && jj commit -m prior && printf 'draft 1\\n' > notes.txt"
        } else {
            "printf 'draft 1\\n' > notes.txt"
        };
        world.stubs.set("zellij", &zellij_that(on_launch, NO_SESSIONS));

        let mut tui = world.tui(&proj, &["-w"]);
        if with_parent {
            tui.wait_for_text("commit:");
        }
        tui.wait_for_text("changed:  notes.txt");
        tui.wait_for_text("? [Y/n]");
        let ws_dir = world.stubs.call("zellij", "--new-session-with-layout").cwd;
        for (asked, text) in [(1, "draft 2\n"), (2, "draft 3\n"), (3, "final version\n")] {
            wait_for_question(&mut tui, asked);
            std::fs::write(ws_dir.join("notes.txt"), text).unwrap();
            tui.press(answer);
        }

        assert_ne!(tui.wait_for_exit_code(), 0, "with_parent={with_parent} answer={answer:?}\n{}", tui.screen());
        assert_eq!(
            std::fs::read_to_string(ws_dir.join("notes.txt")).unwrap(),
            "final version\n",
            "with_parent={with_parent} answer={answer:?}: edited file lost"
        );
    }
}

#[test]
fn w_prompt_edit_in_place_keeps_workspace_git() {
    for (stranded, answer) in [(false, "y\r"), (false, "n\r"), (true, "y\r"), (true, "n\r")] {
        let world = World::new();
        let proj = world.project(&[("README.md", "hello\n")]);
        let on_launch = if stranded {
            "printf 'orphan\\n' > orphan.txt && git add orphan.txt && git commit -m stranded && git checkout --detach origin/main && printf 'draft 1\\n' > notes.txt"
        } else {
            "printf 'draft 1\\n' > notes.txt"
        };
        world.stubs.set("zellij", &zellij_that(on_launch, NO_SESSIONS));

        let mut tui = world.tui(&proj, &["-w"]);
        if stranded {
            tui.wait_for_text("stranded:");
        }
        tui.wait_for_text("changed:  notes.txt");
        tui.wait_for_text("? [Y/n]");
        let ws_dir = world.stubs.call("zellij", "--new-session-with-layout").cwd;
        for (asked, text) in [(1, "draft 2\n"), (2, "draft 3\n"), (3, "final version\n")] {
            wait_for_question(&mut tui, asked);
            std::fs::write(ws_dir.join("notes.txt"), text).unwrap();
            tui.press(answer);
        }

        assert_ne!(tui.wait_for_exit_code(), 0, "stranded={stranded} answer={answer:?}\n{}", tui.screen());
        assert_eq!(
            std::fs::read_to_string(ws_dir.join("notes.txt")).unwrap(),
            "final version\n",
            "stranded={stranded} answer={answer:?}: edited file lost"
        );
    }
}

#[test]
fn w_jj_declining_when_only_large_files_are_unsaved_names_them() {
    let Some((world, proj)) = jj_world() else { return };
    world.stubs.set("zellij", &zellij_that("head -c 2097152 /dev/zero > big.bin", NO_SESSIONS));

    let mut tui = world.tui(&proj, &["-w"]);
    tui.wait_for_text("large:    big.bin");
    tui.wait_for_text("? [Y/n]");
    tui.press("n\r");

    assert!(tui.wait_for_exit(), "{}", tui.screen());
    tui.wait_for_text("Not saved. These files were never recorded by jj and can't be recovered: big.bin");
}
