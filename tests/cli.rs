//! The built `workon`, run piped in a cleared environment whose PATH is a stub directory
//! (`support::World`). The pseudo-terminal tests are in `tui/`, compiled into this crate so
//! they share the harness.

mod support;
mod teardown;
mod tui;
mod unmerged;

use std::path::{Path, PathBuf};
use std::process::Command;

use predicates::prelude::*;
use support::World;

/// End-to-end shell-completion check: with HOME pointed at a tempdir holding one
/// worktree, the dynamic completer must surface that workspace's id when
/// completing `workon attach <TAB>`. Guards the `add = ArgValueCandidates`
/// wiring and the CompleteEnv shim, not just the candidate function.
#[test]
fn dynamic_completion_offers_workspace_ids() {
    let world = World::new();
    let proj = world.path().join("proj");
    std::fs::create_dir(&proj).unwrap();
    world.git(&proj, &["init", "-q"]);
    world.git(&proj, &["commit", "-q", "--allow-empty", "-m", "init"]);

    std::fs::create_dir_all(world.worktrees()).unwrap();
    let wt = world.worktrees().join("proj-ws-abc123");
    world.git(&proj, &["worktree", "add", "-q", "--detach", wt.to_str().unwrap(), "HEAD"]);

    // clap_complete's request protocol: `workon -- workon attach <cursor>` with
    // the cursor word index in _CLAP_COMPLETE_INDEX.
    world
        .workon(&world.path())
        .env("COMPLETE", "zsh")
        .env("_CLAP_COMPLETE_INDEX", "2")
        .args(["--", "workon", "attach", ""])
        .assert()
        .success()
        .stdout(predicate::str::contains("ws-abc123"));
}

/// `workon` with `args`, from an empty directory in a fresh world.
fn workon(args: &[&str]) -> assert_cmd::assert::Assert {
    let world = World::new();
    world.workon(&world.path()).args(args).assert()
}

#[test]
fn version_flag() {
    workon(&["--version"]).success().stdout(predicate::str::contains("workon 0."));
}

#[test]
fn help_flag() {
    workon(&["--help"]).success().stdout(predicate::str::contains("Development workspace launcher"));
}

#[test]
fn skip_copy_ignored_requires_workspace() {
    workon(&["--skip-copy-ignored"]).failure().stderr(predicate::str::contains("--skip-copy-ignored"));
}

#[test]
fn help_lists_config_flag() {
    workon(&["--help"]).success().stdout(predicate::str::contains("--config"));
}

#[test]
fn help_lists_subcommands() {
    workon(&["--help"])
        .success()
        .stdout(predicate::str::contains("create"))
        .stdout(predicate::str::contains("attach"))
        .stdout(predicate::str::contains("destroy"))
        .stdout(predicate::str::contains("list"))
        .stdout(predicate::str::contains("path"));
}

#[test]
fn create_help_lists_its_flags() {
    workon(&["create", "--help"])
        .success()
        .stdout(predicate::str::contains("--name"))
        .stdout(predicate::str::contains("--skip-copy-ignored"))
        .stdout(predicate::str::contains("--skip-copy"))
        .stdout(predicate::str::contains("config.toml"))
        .stdout(predicate::str::contains("--base"))
        .stdout(predicate::str::contains("--json"));
}

#[test]
fn skip_copy_requires_workspace() {
    workon(&["--skip-copy", "target"]).failure().stderr(predicate::str::contains("--skip-copy"));
}

#[test]
fn path_unknown_reference_fails_cleanly() {
    workon(&["path", "definitely-no-such-ws"])
        .failure()
        .stderr(predicate::str::contains("no workspace matches 'definitely-no-such-ws'"));
}

#[test]
fn destroy_help_lists_no_save() {
    workon(&["destroy", "--help"]).success().stdout(predicate::str::contains("--no-save"));
}

/// A bare token that matches no workspace and no folder was not found.
#[test]
fn destroy_unknown_reference_says_it_was_not_found() {
    workon(&["destroy", "definitely-no-such-ws"])
        .failure()
        .stderr(predicate::str::contains("definitely-no-such-ws"))
        .stderr(predicate::str::contains("was not found"));
}

/// `--resume` is workspace-only. Guards the `requires = "workspace"` constraint
/// across the change of `-w` from an optional-value arg to a plain bool flag.
#[test]
fn resume_requires_workspace() {
    workon(&["--resume", "some-session-id"]).failure().stderr(predicate::str::contains("--resume"));
}

#[test]
fn help_lists_name_flag() {
    workon(&["--help"]).success().stdout(predicate::str::contains("--name"));
}

#[test]
fn help_lists_new_session_long_flag() {
    workon(&["--help"]).success().stdout(predicate::str::contains("--new-session"));
}

/// `-n` used to force a new session; it's now an inert no-op. It must still
/// *parse* (no "unexpected argument") — proven by reaching the config error
/// rather than a clap parse error.
#[test]
fn reserved_n_short_flag_is_accepted_as_noop() {
    workon(&["-n", "--config", "no-such-config"]).failure().stderr(predicate::str::contains("no-such-config"));
}

/// `-w` is now a pure boolean flag — it must not swallow the following
/// `--config` token as a value. If it did, config resolution wouldn't run and
/// we'd never see the "no-such-config" error.
#[test]
fn workspace_flag_takes_no_value() {
    workon(&["-w", "--config", "no-such-config"]).failure().stderr(predicate::str::contains("no-such-config"));
}

#[test]
fn missing_named_config_errors_cleanly() {
    workon(&["--config", "no-such-config"])
        .failure()
        .stderr(predicate::str::contains("no-such-config"))
        .stderr(predicate::str::contains("#creating-a-config"));
}

#[test]
fn invalid_config_name_with_path_traversal_is_rejected() {
    workon(&["--config", "../etc/hosts"]).failure().stderr(predicate::str::contains("invalid config name"));
}

/// A renamed failure record whose first line is a folder that is still there.
/// `workon create --name <name> --json` in `proj`. Returns the JSON report.
fn create_json(world: &World, proj: &Path, name: &str) -> serde_json::Value {
    let out =
        world.workon(proj).args(["create", "--name", name, "--json"]).assert().success().get_output().stdout.clone();
    serde_json::from_slice(&out).expect("create --json prints JSON")
}

/// `--name` becomes the ws_id's label, and `--name ""` means no name: a bare
/// `ws-xxxxxx` rather than one ending in an empty `-` label.
#[test]
fn create_name_labels_the_ws_id_and_empty_name_is_no_name() {
    let world = World::new();
    let proj = world.project(&[]);
    let labelled = create_json(&world, &proj, "Fix Bug");
    assert_eq!(labelled["failed_steps"], serde_json::json!([]), "nothing failed: {labelled}");
    let labelled = labelled["ws_id"].as_str().unwrap().to_string();
    assert!(labelled.starts_with("ws-") && labelled.ends_with("-fix-bug"), "{labelled}");
    assert_eq!(labelled.len(), "ws-abcdef-fix-bug".len(), "{labelled}");

    let unnamed = create_json(&world, &proj, "")["ws_id"].as_str().unwrap().to_string();
    assert_eq!(unnamed.len(), "ws-abcdef".len(), "{unnamed}");
    assert!(unnamed.starts_with("ws-") && !unnamed.ends_with('-'), "{unnamed}");
}

/// Creating a workspace pre-accepts Claude Code's trust dialog for it, in the
/// `~/.claude.json` under `$HOME`.
#[test]
fn create_trusts_the_worktree_in_claude_json() {
    let world = World::new();
    let proj = world.project(&[]);
    let report = create_json(&world, &proj, "");
    let path = report["path"].as_str().unwrap();

    let claude: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(world.home().join(".claude.json")).unwrap()).unwrap();
    assert_eq!(claude["projects"][path]["hasTrustDialogAccepted"], serde_json::Value::Bool(true), "{claude}");
}

/// `workon create` copies the project's allowed gitignored files into the worktree and
/// says what it did on stderr: the up-front notice (no time estimate for a
/// handful of files), a warning per file or nested repo it could not copy, and
/// a summary counting what was cloned whole and what was copied one by one.
/// Files under a tracked directory (`config/`) can't be cloned as a top-level
/// entry, so they are the ones copied individually.
#[test]
fn create_reports_the_gitignored_files_it_copies() {
    use std::os::unix::fs::PermissionsExt;

    let world = World::new();
    let proj = world
        .project(&[(".gitignore", ".env\nconfig/*.key\nconfig/gem/\nconfig/bad/\n"), ("config/app.yml", "tracked\n")]);
    write_workon_config(
        &world,
        &format!("[projects.{:?}]\ncopy = [\"config/gem\", \"config/bad\"]\n", proj.display().to_string()),
    );

    std::fs::write(proj.join(".env"), "SECRET=1\n").unwrap();
    std::fs::write(proj.join("config/master.key"), "key\n").unwrap();
    // Nested repos (a bundler git checkout) are listed as directories.
    for nested in ["config/gem", "config/bad"] {
        std::fs::create_dir_all(proj.join(nested)).unwrap();
        world.git(&proj.join(nested), &["init", "-q"]);
        std::fs::write(proj.join(nested).join("file"), "x\n").unwrap();
    }
    let unreadable = [proj.join("config/locked.key"), proj.join("config/bad/file")];
    for path in &unreadable {
        std::fs::write(path, "x\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
    }
    // Root reads anything, so it would see no failures to warn about.
    let can_fail = std::fs::File::open(&unreadable[0]).is_err();

    let output = world.workon(&proj).args(["create", "--json"]).output().unwrap();
    for path in &unreadable {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(stderr.contains("Cloning 5 gitignored files (skip with --skip-copy-ignored)..."), "{stderr}");
    if can_fail {
        assert!(stderr.contains("Warning: could not copy config/locked.key"), "{stderr}");
        assert!(stderr.contains("Warning: could not clone dir config/bad"), "{stderr}");
        assert!(stderr.contains("Cloned 5 gitignored files (0 dirs cloned, 3 copied individually)"), "{stderr}");
    }
}

fn write_workon_config(world: &World, body: &str) {
    let dir = world.home().join(".config/workon");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.toml"), body).unwrap();
}

fn ignored_file(proj: &Path, rel: &str, body: &str) {
    let path = proj.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

/// Flag entries and config entries add. `--json` reports each entry and whether it matched.
/// `target` does not take `target2`. A nested path leaves its sibling. A flag that matches
/// nothing warns once; a config entry that matches nothing does not.
#[test]
fn create_skip_copy_reports_flag_and_config_entries() {
    let world = World::new();
    let proj = world.project(&[(".gitignore", "secret.key\ntarget/\ntarget2/\nbuild/\n")]);
    ignored_file(&proj, "secret.key", "hidden");
    ignored_file(&proj, "target/app", "no");
    ignored_file(&proj, "target2/app", "yes");
    ignored_file(&proj, "build/out.o", "object");
    ignored_file(&proj, "build/sub/lib.a", "archive");
    write_workon_config(
        &world,
        &format!(
            "skip_copy = [\"target\", \"also-missing\"]\n\n[projects.{:?}]\ncopy = [\"secret.key\", \"target\", \"target2\", \"build\"]\n",
            proj.display().to_string()
        ),
    );

    let output = world
        .workon(&proj)
        .args(["create", "--json", "--skip-copy", "secret.key", "--skip-copy", "missing", "--skip-copy", "build/sub"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let ws = PathBuf::from(report["path"].as_str().unwrap());

    assert!(!ws.join("secret.key").exists(), "a skipped file stays behind");
    assert!(!ws.join("target").exists(), "a skipped directory stays behind");
    assert_eq!(std::fs::read_to_string(ws.join("target2/app")).unwrap(), "yes");
    assert_eq!(std::fs::read_to_string(ws.join("build/out.o")).unwrap(), "object");
    assert!(!ws.join("build/sub").exists(), "a nested skip must not ride along in the parent clone");
    assert_eq!(
        report["skip_copy"],
        serde_json::json!([
            {"entry": "secret.key", "matched": true},
            {"entry": "missing", "matched": false},
            {"entry": "build/sub", "matched": true},
            {"entry": "target", "matched": true},
            {"entry": "also-missing", "matched": false},
        ]),
        "{report}"
    );
    assert!(stderr.contains("Warning: --skip-copy 'missing' matched no gitignored file"), "{stderr}");
    assert_eq!(stderr.matches("matched no gitignored file").count(), 1, "{stderr}");
    assert!(!stderr.contains("also-missing"), "{stderr}");
}

/// A path that is absolute, empty, or contains `..` is refused before a workspace is created,
/// whether it came from the flag or the config file.
#[test]
fn create_refuses_a_skip_path_that_is_not_relative() {
    let world = World::new();
    let proj = world.project(&[]);
    for (args, needle) in [
        (vec!["create", "--skip-copy", "../secret"], ".."),
        (vec!["create", "--skip-copy", "/tmp/secret"], "absolute"),
        (vec!["create", "--skip-copy", ""], "empty"),
        (vec!["create", "--skip-copy-ignored", "--skip-copy", "/tmp/secret"], "absolute"),
    ] {
        let output = world.workon(&proj).args(&args).output().unwrap();
        assert!(!output.status.success(), "{args:?} {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(needle), "{args:?}: {stderr}");
    }
    write_workon_config(&world, "skip_copy = [\"/etc/passwd\"]\n");
    let output = world.workon(&proj).args(["create"]).output().unwrap();
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("absolute"), "{stderr}");
    let listed = std::fs::read_dir(world.worktrees());
    assert!(listed.is_err() || listed.unwrap().next().is_none(), "a refused path creates no workspace");
}

/// A git-only repository has no `.jj` until version control starts. A refused
/// skip path — flag or config, `create` or `-w` — must fail before that.
#[test]
fn a_refused_skip_in_a_git_repo_fails_before_jj_is_initialized() {
    // Stands in for jj, so the test runs where jj is not installed: `jj git init` leaves a `.jj`.
    let starts_jj = "case \"$1\" in --version) echo 'jj 0.38.0' ;; git) /bin/mkdir -p .jj ;; esac";
    let control = World::new();
    control.stubs.set("jj", starts_jj);
    let proj = control.project(&[]);
    control.workon(&proj).args(["create"]).output().unwrap();
    assert!(proj.join(".jj").exists(), "a create that refuses nothing must reach the init this test watches for");

    let cases: &[(&[&str], Option<&str>)] = &[
        (&["create", "--skip-copy", "../secret"], None),
        (&["create"], Some("skip_copy = [\"/etc/passwd\"]\n")),
        (&["-w", "--skip-copy", "../secret"], None),
        (&["-w"], Some("skip_copy = [\"../secret\"]\n")),
    ];
    for (args, config) in cases {
        let world = World::new();
        world.stubs.set("jj", starts_jj);
        if let Some(body) = config {
            write_workon_config(&world, body);
        }
        let proj = world.project(&[]);
        assert!(!proj.join(".jj").exists(), "the project starts git-only");

        let output = world.workon(&proj).args(*args).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{args:?} should fail: {stderr}");
        assert!(stderr.contains("..") || stderr.contains("absolute"), "{args:?} should refuse the skip path: {stderr}");
        assert!(!proj.join(".jj").exists(), "{args:?} initialized jj before refusing the skip path: {stderr}");
        let listed = std::fs::read_dir(world.worktrees());
        assert!(
            listed.is_err() || listed.unwrap().next().is_none(),
            "{args:?} created a workspace before refusing the skip path"
        );
    }
}

/// `--skip-copy-ignored` still copies nothing, and a skip list beside it changes nothing:
/// no `skip_copy` in the JSON, and no warning for a path that was not applied.
#[test]
fn create_skip_copy_ignored_still_skips_everything() {
    let world = World::new();
    let proj = world.project(&[(".gitignore", "secret.key\n")]);
    ignored_file(&proj, "secret.key", "hidden");
    write_workon_config(&world, "skip_copy = [\"secret.key\"]\n");

    let output = world
        .workon(&proj)
        .args(["create", "--json", "--skip-copy-ignored", "--skip-copy", "secret.key"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let ws = PathBuf::from(report["path"].as_str().unwrap());
    assert!(!ws.join("secret.key").exists());
    assert!(report.get("skip_copy").is_none(), "{report}");
    assert!(!stderr.contains("matched no gitignored file"), "{stderr}");
}

/// A missing skip list is an empty list: the copy runs and the gitignored config file
/// arrives. An unreadable one is an error, and the copy does not start.
#[test]
fn an_unreadable_skip_list_stops_the_copy_and_a_missing_one_does_not() {
    let world = World::new();
    let proj = world.project(&[(".gitignore", ".env\n")]);
    ignored_file(&proj, ".env", "hidden");
    assert!(!world.home().join(".config/workon/config.toml").exists());
    let output = world.workon(&proj).args(["create", "--json"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let ws = PathBuf::from(report["path"].as_str().unwrap());
    assert_eq!(std::fs::read_to_string(ws.join(".env")).unwrap(), "hidden");

    use std::os::unix::fs::PermissionsExt;
    let world = World::new();
    let proj = world.project(&[(".gitignore", ".env\n")]);
    ignored_file(&proj, ".env", "hidden");
    write_workon_config(&world, "skip_copy = [\".env\"]\n");
    let config = world.home().join(".config/workon/config.toml");
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o000)).unwrap();
    let output = world.workon(&proj).args(["create", "--json"]).output().unwrap();
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o644)).unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "an unreadable skip list must stop the copy: {stderr}");
    assert!(stderr.contains("could not read") && stderr.contains("config.toml"), "{stderr}");
    let listed = std::fs::read_dir(world.worktrees());
    assert!(listed.is_err() || listed.unwrap().next().is_none(), "the copy does not start: {stderr}");
}

/// The notice counts the gitignored files the copy keeps. A skipped file is not one of them.
#[test]
fn create_counts_only_the_gitignored_files_it_keeps() {
    let world = World::new();
    let proj = world.project(&[(".gitignore", ".env.secret\n.env.local\n.env\n")]);
    ignored_file(&proj, ".env.secret", "hidden");
    ignored_file(&proj, ".env.local", "kept");
    ignored_file(&proj, ".env", "note");

    let output = world.workon(&proj).args(["create", "--json", "--skip-copy", ".env.secret"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let ws = PathBuf::from(report["path"].as_str().unwrap());
    assert!(!ws.join(".env.secret").exists(), "the skipped file stays behind");
    assert_eq!(std::fs::read_to_string(ws.join(".env.local")).unwrap(), "kept");
    assert_eq!(std::fs::read_to_string(ws.join(".env")).unwrap(), "note");
    assert!(stderr.contains("Cloning 2 gitignored files (skip with --skip-copy-ignored)..."), "{stderr}");
    assert!(stderr.contains("Cloned 2 gitignored files (0 dirs cloned, 2 copied individually)"), "{stderr}");
}

/// Skipping a whole ignored tree copies nothing, and the clone notice stays quiet.
#[test]
fn skipping_a_whole_tree_does_not_announce_a_clone() {
    let world = World::new();
    let proj = world.project(&[(".gitignore", "node_modules/\n")]);
    ignored_file(&proj, "node_modules/pkg/index.js", "no\n");

    let output = world.workon(&proj).args(["create", "--json", "--skip-copy", "node_modules"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let ws = PathBuf::from(report["path"].as_str().unwrap());
    assert!(!ws.join("node_modules").exists(), "the skipped tree stays behind: {stderr}");
    assert!(!stderr.contains("Cloning ") && !stderr.contains("Cloned "), "{stderr}");
    assert_eq!(report["skip_copy"], serde_json::json!([{"entry": "node_modules", "matched": true}]));
}

/// workon#6: `workon create` skips stale build output (`public/packs-test`), logs,
/// caches, and non-config uploads, while copying dependency trees and small config files.
#[test]
fn create_skips_stale_build_output_and_keeps_its_siblings() {
    let world = World::new();
    let proj = world.project(&[
        (".gitignore", "node_modules/\n.env\npublic/packs-test/\npublic/uploads/\nlog/*\ntmp/cache/\n"),
        ("public/robots.txt", "tracked\n"),
    ]);
    for (rel, body) in [
        ("node_modules/leftpad/index.js", "module.exports = {}\n"),
        (".env", "APP_ENV=dev\n"),
        ("public/packs-test/js/manifest.js", "{}\n"),
        ("log/test.log.0", "old log\n"),
        ("tmp/cache/bootsnap/x.bin", "cache\n"),
        ("public/uploads/avatar.png", "\nPNG\n"),
    ] {
        let path = proj.join(rel);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("the parent dirs");
        std::fs::write(path, body).expect("the file");
    }

    let output = world.workon(&proj).args(["create", "--json"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let ws = PathBuf::from(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).expect("create --json prints JSON")["path"]
            .as_str()
            .expect("a path"),
    );

    assert!(ws.join("node_modules/leftpad/index.js").is_file(), "dependencies are cloned: {stderr}");
    assert!(ws.join(".env").is_file(), "small config is copied: {stderr}");
    assert!(!ws.join("public/packs-test").exists(), "stale build output must not be cloned");
    assert!(!ws.join("log/test.log.0").exists(), "log files must not be cloned");
    assert!(!ws.join("tmp/cache").exists(), "tmp/cache must not be cloned");
    assert!(!ws.join("public/uploads/avatar.png").exists(), "uploads must not be cloned by default");
    assert!(stderr.contains("Cloning 2 gitignored files (skip with --skip-copy-ignored)..."), "{stderr}");
    assert!(stderr.contains("Cloned 2 gitignored files (1 dirs cloned, 1 copied individually)"), "{stderr}");
}

/// `.scratch/` holds local throwaway checkouts and scratch data (including a nested
/// `node_modules` inside `.scratch/old-checkout`): never clone it into a new workspace.
#[test]
fn create_skips_scratch_dir_and_keeps_lookalikes() {
    let world = World::new();
    let proj = world.project(&[(".gitignore", ".scratch/\nnode_modules/\n")]);
    let nested = proj.join(".scratch/old-checkout");
    std::fs::create_dir_all(&nested).unwrap();
    let status = std::process::Command::new("git").args(["init", "-q"]).current_dir(&nested).status().unwrap();
    assert!(status.success(), "git init in nested scratch repo");
    std::fs::write(nested.join("big.bin"), "stale\n").unwrap();
    std::fs::write(proj.join(".scratch/notes.txt"), "local\n").unwrap();
    ignored_file(&proj, ".scratch/sub/node_modules/pkg/index.js", "ignored\n");
    ignored_file(&proj, "node_modules/pkg/index.js", "keep\n");

    let output = world.workon(&proj).args(["create", "--json"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let ws = PathBuf::from(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).expect("create --json prints JSON")["path"]
            .as_str()
            .expect("a path"),
    );

    assert!(!ws.join(".scratch").exists(), ".scratch/ must not be cloned: {stderr}");
    assert!(ws.join("node_modules/pkg/index.js").is_file(), "root node_modules must still be cloned: {stderr}");
}

/// workon#6: node_modules installed from the project's current lockfile are
/// cloned into a workspace whose own commit still has the previous lockfile.
/// That drift — a dependency tree that can no longer match the workspace's
/// build — now gets one warning line naming the tree, the lockfile and the
/// reinstall.
#[test]
fn create_warns_when_the_cloned_deps_came_from_a_different_lockfile() {
    let world = World::new();
    let proj = world.project(&[
        (".gitignore", "node_modules/\n"),
        ("package-lock.json", "{\"lockfileVersion\":3,\"state\":\"committed\"}\n"),
    ]);
    // The project moved on after the last commit: a new lockfile, and a
    // node_modules installed from it.
    std::fs::write(proj.join("package-lock.json"), "{\"lockfileVersion\":3,\"state\":\"working copy\"}\n").unwrap();
    std::fs::create_dir_all(proj.join("node_modules/leftpad")).unwrap();
    std::fs::write(proj.join("node_modules/leftpad/index.js"), "module.exports = {}\n").unwrap();

    let output = world.workon(&proj).args(["create", "--json"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "Warning: node_modules was cloned from a package-lock.json that differs from this workspace's; run 'npm install' in the workspace."
        ),
        "{stderr}"
    );
}

/// The same drift, with `node_modules` left out of the copy, is not a clone.
/// The warning names a folder that arrived in the workspace.
#[test]
fn create_does_not_warn_when_skipped_node_modules_were_not_copied() {
    let world = World::new();
    let proj = world.project(&[
        (".gitignore", "node_modules/\n"),
        ("package-lock.json", "{\"lockfileVersion\":3,\"state\":\"committed\"}\n"),
    ]);
    std::fs::write(proj.join("package-lock.json"), "{\"lockfileVersion\":3,\"state\":\"working copy\"}\n").unwrap();
    std::fs::create_dir_all(proj.join("node_modules/leftpad")).unwrap();
    std::fs::write(proj.join("node_modules/leftpad/index.js"), "module.exports = {}\n").unwrap();

    let output = world.workon(&proj).args(["create", "--json", "--skip-copy", "node_modules"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let ws = PathBuf::from(report["path"].as_str().unwrap());
    assert!(!ws.join("node_modules").exists(), "the skip left node_modules behind: {stderr}");
    assert!(!stderr.contains("was cloned from"), "{stderr}");
}

/// No drift — the tree was installed from the very lockfile the workspace
/// checks out — means no warning line.
#[test]
fn create_does_not_warn_when_the_cloned_deps_match_the_workspace_lockfile() {
    let world = World::new();
    let proj = world.project(&[
        (".gitignore", "node_modules/\n"),
        ("package-lock.json", "{\"lockfileVersion\":3,\"state\":\"committed\"}\n"),
    ]);
    std::fs::create_dir_all(proj.join("node_modules/leftpad")).unwrap();
    std::fs::write(proj.join("node_modules/leftpad/index.js"), "module.exports = {}\n").unwrap();

    let output = world.workon(&proj).args(["create", "--json"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("node_modules was cloned from"), "no drift, no warning: {stderr}");
}

/// workon#6: a tree installed from a lockfile the project never committed is
/// drift too — the workspace's commit has none to match it against — and the
/// warning says so.
#[test]
fn create_warns_when_the_workspace_has_no_lockfile() {
    let world = World::new();
    let proj = world.project(&[(".gitignore", "node_modules/\n")]);
    std::fs::write(proj.join("package-lock.json"), "{\"lockfileVersion\":3}\n").unwrap();
    std::fs::create_dir_all(proj.join("node_modules/leftpad")).unwrap();
    std::fs::write(proj.join("node_modules/leftpad/index.js"), "module.exports = {}\n").unwrap();

    let output = world.workon(&proj).args(["create", "--json"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "Warning: node_modules was cloned from the project's package-lock.json, which this workspace does not have; run 'npm install' in the workspace."
        ),
        "{stderr}"
    );
}

/// A project with a mise config, created by a user whose mise shims directory
/// exists but is not on PATH and who has no `mise activate`, gets the warning that
/// non-interactive shells will miss the pinned tool versions. The shims directory
/// is looked up under `$HOME`; the stub `mise` answers `--version`, so `mise trust`
/// runs and the shims check after it.
#[test]
fn create_warns_when_mise_shims_are_off_path() {
    let world = World::new();
    let proj = world.project(&[("mise.toml", "[tools]\n")]);
    std::fs::create_dir_all(world.home().join(".local/share/mise/shims")).unwrap();

    let output = world.workon(&proj).args(["create", "--json"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Warning: mise shims directory is not on your PATH"), "{stderr}");
    let trusted = Path::new(&world.stubs.call("mise", "trust").args[1]).to_path_buf();
    assert!(trusted.starts_with(world.worktrees()) && trusted.ends_with("mise.toml"), "{trusted:?}");
}

const RAILS: (&str, &str) = ("config/database.yml", "test:\n  adapter: postgresql\n");
const RAILS_APP: (&str, &str) = ("config/application.rb", "module WorkonCli\nend\n");

fn rails<'a>(extra: &'a [(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    let mut files = vec![RAILS, RAILS_APP];
    files.extend_from_slice(extra);
    files
}

/// A `rails runner` that reports two suffixed databases and says it saw two server rows.
const SUFFIXED_LISTING: &str = "\
if [ \"$3\" = runner ]; then\n\
 printf 'WORKON_DB\\tdevelopment\\tpostgresql\\tapp%s\\n' \"$WORKON_RAILS_DB_SUFFIX\"\n\
 printf 'WORKON_DB\\ttest\\tpostgresql\\tapp_test%s\\n' \"$WORKON_RAILS_DB_SUFFIX\"\n\
 printf 'WORKON_DB_SERVER\\t2\\n'\n\
 exit 0\n\
fi\n";

/// Runs `workon create` with `args` in a project holding `files`, where `stubs` replace the
/// default stand-ins; asserts exit 3 (not ready) and returns stdout and stderr.
fn create_not_ready(files: &[(&str, &str)], stubs: &[(&str, &str)], args: &[&str]) -> (World, String, String) {
    let world = World::new();
    let proj = world.project(files);
    for (name, body) in stubs {
        world.stubs.set(name, body);
    }
    let out = world.workon(&proj).arg("create").args(args).assert().code(3).get_output().clone();
    let (stdout, stderr) =
        (String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned());
    (world, stdout, stderr)
}

fn last_lines(text: &str, n: usize) -> Vec<&str> {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].to_vec()
}

/// Issue #2: a Rails command that fails is reported by `create`, in its JSON and in its last
/// lines, which name the command that opens the workspace anyway. It exits 3 and keeps the
/// workspace, so a script can tell it from a create that made nothing. The listing runs first,
/// so a Rails that will not boot fails there and never prepares.
#[test]
fn create_reports_a_failed_schema_load() {
    let failing = [("bundle", "echo 'bundler: cannot load' >&2; exit 1")];
    let (_world, stdout, stderr) = create_not_ready(&rails(&[]), &failing, &["--json"]);

    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["failed_steps"], serde_json::json!(["list rails databases"]), "{report}");
    let ws_id = report["ws_id"].as_str().unwrap();
    assert!(Path::new(report["path"].as_str().unwrap()).is_dir(), "the workspace is kept: {report}");
    assert!(stderr.contains("bundler: cannot load"), "the step's own error is shown: {stderr}");
    assert_eq!(
        last_lines(&stderr, 2),
        [
            "Warning: the workspace is not ready; failed (output above): list rails databases".to_string(),
            format!("Open it anyway with: workon attach {ws_id}"),
        ],
        "{stderr}"
    );
}

/// Without --json the path still goes to stdout, and the same two lines end stderr.
#[test]
fn create_without_json_ends_with_the_same_lines() {
    let failing = [("bundle", "exit 1")];
    let (_world, stdout, stderr) = create_not_ready(&rails(&[]), &failing, &[]);

    let path = stdout.trim();
    assert!(Path::new(path).is_dir(), "{stdout}");
    let ws_id = path.rsplit_once("proj-").map(|(_, id)| id).unwrap();
    assert_eq!(
        last_lines(&stderr, 2),
        [
            "Warning: the workspace is not ready; failed (output above): list rails databases".to_string(),
            format!("Open it anyway with: workon attach {ws_id}"),
        ],
        "{stderr}"
    );
}

/// The command that opens a not-ready workspace names the multiplexer in use.
#[test]
fn create_opens_a_not_ready_workspace_with_the_same_multiplexer() {
    for mux in ["tmux", "zmx", "rex"] {
        let failing = [("bundle", "exit 1")];
        let (_world, stdout, stderr) = create_not_ready(&rails(&[]), &failing, &["--mux", mux]);
        let ws_id = stdout.trim().rsplit_once("proj-").map(|(_, id)| id).unwrap();
        assert_eq!(last_lines(&stderr, 1), [format!("Open it anyway with: workon attach {ws_id} --mux {mux}")]);
    }
}

/// A Rails listing that cannot run (the server is down, the task fails) is a failed step,
/// and prepare does not run against the primary checkout's databases.
#[test]
fn create_reports_a_test_database_it_could_not_create() {
    let failing = [("bundle", "echo 'connection refused' >&2; exit 1")];
    let (_world, stdout, stderr) = create_not_ready(&rails(&[]), &failing, &["--json"]);

    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["failed_steps"], serde_json::json!(["list rails databases"]), "{report}");
    assert_eq!(report["dbs"], serde_json::json!([]), "nothing to drop: {report}");
    assert!(stderr.contains("connection refused"), "the reason is shown: {stderr}");
}

/// Issue #4: git-sourced gems live in a per-checkout bundler path the gitignored-file clone
/// does not cover, so a workspace with a Gemfile gets `bundle check || bundle install` before
/// the schema load. A passing check means the gems are already there: no install runs.
#[test]
fn create_checks_gems_before_loading_the_schema() {
    let world = World::new();
    let proj = world.project(&rails(&[("Gemfile", "source \"https://rubygems.org\"\n")]));
    world.stubs.set("bundle", &format!("{SUFFIXED_LISTING}exit 0\n"));

    let out = world.workon(&proj).args(["create", "--json"]).output().unwrap();
    assert!(out.status.success(), "{out:?}");

    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let ws = Path::new(report["path"].as_str().unwrap());
    let calls = world.stubs.calls("bundle");
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert_eq!(calls[0].args, ["check"], "the gems are checked first: {calls:?}");
    assert_eq!(&calls[0].cwd, ws, "in the new workspace: {calls:?}");
    assert_eq!(
        calls[1].args.first().map(String::as_str),
        Some("exec"),
        "the names are listed before prepare: {calls:?}"
    );
    assert_eq!(calls[1].args.get(2).map(String::as_str), Some("runner"), "{calls:?}");
    assert_eq!(calls[2].args, ["exec", "rails", "db:prepare"], "prepare follows a suffixed listing: {calls:?}");

    let meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(ws.join(".workon.json")).unwrap()).unwrap();
    let session = &meta["session_env"];
    assert!(session["WORKON_RAILS_DB_SUFFIX"].as_str().unwrap().starts_with("_ws_"), "{meta}");
    assert!(session["RUBYOPT"].as_str().unwrap().contains("-r"), "{meta}");
    assert!(session.get("DATABASE_URL").is_none(), "{meta}");
    assert!(meta["env"].as_object().unwrap().is_empty(), "no dotenv vars: {meta}");
    assert!(!ws.join(".env.test.local").exists(), "Rails writes no env file");
    let script = world.home().join(".local/share/workon/rails_db_suffix.rb");
    assert!(script.is_file(), "the suffix script is outside the workspace: {script:?}");
    assert!(!ws.join("rails_db_suffix.rb").exists());
}

/// A failing check (the git-sourced gem is not yet checked out) runs the install,
/// then the schema load.
#[test]
fn create_installs_gems_when_the_check_fails() {
    let world = World::new();
    let proj = world.project(&rails(&[("Gemfile", "source \"https://rubygems.org\"\n")]));
    world.stubs.set("bundle", &format!("{SUFFIXED_LISTING}if [ \"$1\" = check ]; then exit 1; fi\nexit 0\n"));

    let out = world.workon(&proj).args(["create", "--json"]).output().unwrap();
    assert!(out.status.success(), "{out:?}");

    let calls = world.stubs.calls("bundle");
    let args: Vec<Vec<&str>> = calls.iter().map(|c| c.args.iter().map(String::as_str).collect()).collect();
    assert_eq!(args.len(), 4, "{calls:?}");
    assert_eq!(args[0], ["check"], "{calls:?}");
    assert_eq!(args[1], ["install"], "{calls:?}");
    assert_eq!(&args[2][..3], ["exec", "rails", "runner"], "{calls:?}");
    assert_eq!(args[3], ["exec", "rails", "db:prepare"], "{calls:?}");
}

/// A failed install is a failed step, and the schema load it would have left half-run
/// does not run.
#[test]
fn create_reports_a_failed_bundle_install() {
    let failing = [(
        "bundle",
        "if [ \"$1\" = check ]; then exit 1; fi\n\
         if [ \"$1\" = install ]; then echo 'bundler: not yet checked out' >&2; exit 1; fi\nexit 0",
    )];
    let (world, stdout, stderr) =
        create_not_ready(&rails(&[("Gemfile", "source \"https://rubygems.org\"\n")]), &failing, &["--json"]);

    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["failed_steps"], serde_json::json!(["bundle install"]), "{report}");
    assert!(stderr.contains("bundler: not yet checked out"), "the step's own error is shown: {stderr}");
    let calls = world.stubs.calls("bundle");
    assert!(calls.iter().all(|c| c.args.first().is_some_and(|a| a != "exec")), "no schema load: {calls:?}");
}

/// Without a Gemfile there is nothing to check or install: the schema load is the only
/// bundle call.
#[test]
fn create_without_a_gemfile_skips_the_gem_check() {
    let world = World::new();
    let proj = world.project(&rails(&[]));
    world.stubs.set("bundle", &format!("{SUFFIXED_LISTING}exit 0\n"));

    world.workon(&proj).args(["create", "--json"]).assert().success();

    let calls = world.stubs.calls("bundle");
    let args: Vec<Vec<&str>> = calls.iter().map(|c| c.args.iter().map(String::as_str).collect()).collect();
    assert_eq!(args.len(), 2, "{calls:?}");
    assert_eq!(args[0][2], "runner", "{calls:?}");
    assert_eq!(args[1], ["exec", "rails", "db:prepare"], "{calls:?}");
}

/// A name that does not end with the workspace suffix is the primary checkout's
/// database. Prepare does not run, and nothing is recorded to drop.
#[test]
fn create_does_not_prepare_when_a_database_name_lacks_the_suffix() {
    let world = World::new();
    let proj = world.project(&rails(&[]));
    world.stubs.set(
        "bundle",
        "if [ \"$3\" = runner ]; then\n\
         printf 'WORKON_DB\\tdevelopment\\tpostgresql\\tapp_development\\n'\n\
         printf 'WORKON_DB_SERVER\\t1\\n'\n\
         exit 0\n\
         fi\n\
         echo 'prepare must not run' >&2\n\
         exit 1\n",
    );

    let out = world.workon(&proj).args(["create", "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["failed_steps"], serde_json::json!(["list rails databases"]), "{report}");
    assert_eq!(report["dbs"], serde_json::json!([]), "{report}");
    let calls = world.stubs.calls("bundle");
    assert!(calls.iter().all(|call| call.args.get(2).is_none_or(|arg| arg != "db:prepare")), "{calls:?}");
}

/// The names Rails reports, once they carry the suffix, are what teardown drops.
#[test]
fn create_records_the_suffixed_names_rails_reports() {
    let world = World::new();
    let proj = world.project(&rails(&[]));
    world.stubs.set("bundle", &format!("{SUFFIXED_LISTING}exit 0\n"));

    let out = world.workon(&proj).args(["create", "--json"]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let dbs = report["dbs"].as_array().unwrap();
    assert_eq!(dbs.len(), 2, "{report}");
    assert!(dbs.iter().all(|db| db.as_str().unwrap().contains("_ws_")), "{report}");
    let calls = world.stubs.calls("bundle");
    assert!(calls.iter().any(|call| call.args.get(2).is_some_and(|arg| arg == "db:prepare")), "{calls:?}");
}

/// Issue #10 / #11: a dotfiles git repository at `$HOME` that ignores the data
/// directory (`/*` in `.gitignore`) lets `create` create the directory, write
/// `rails_db_suffix.rb` under `~/.local/share/workon` and `$XDG_DATA_HOME/workon`,
/// and provision the workspace databases.
#[test]
fn create_installs_the_rails_suffix_when_home_is_a_git_repo_that_ignores_it() {
    let world = World::new();
    world.git(&world.home(), &["init", "-q"]);
    std::fs::write(world.home().join(".gitignore"), "/*\n").unwrap();
    let proj = world.project(&rails(&[]));
    world.stubs.set("bundle", &format!("{SUFFIXED_LISTING}exit 0\n"));

    let out = world.workon(&proj).args(["create", "--json"]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["failed_steps"], serde_json::json!([]), "{report}");
    assert_eq!(report["dbs"].as_array().map(Vec::len), Some(2), "{report}");
    let script = world.home().join(".local/share/workon/rails_db_suffix.rb");
    assert!(script.is_file(), "the suffix script is written: {script:?}");

    let xdg = world.home().join("xdg-data");
    let out = world.workon(&proj).env("XDG_DATA_HOME", &xdg).args(["create", "--json"]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let xdg_script = xdg.join("workon/rails_db_suffix.rb");
    assert!(xdg_script.is_file(), "the suffix script is written under XDG_DATA_HOME: {xdg_script:?}");
}

/// Workon's default data directory is guarded like any other path: a `$HOME`
/// repository that does not ignore `~/.local/share/workon` refuses it, and
/// nothing is created.
#[test]
fn create_refuses_the_default_rails_suffix_dir_when_home_repo_does_not_ignore_it() {
    let world = World::new();
    world.git(&world.home(), &["init", "-q"]);
    std::fs::write(world.home().join(".gitignore"), ".config/\n").unwrap();
    let proj = world.project(&rails(&[]));
    world.stubs.set("bundle", &format!("{SUFFIXED_LISTING}exit 0\n"));

    let out = world.workon(&proj).args(["create", "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("refusing to write"), "{out:?}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["failed_steps"], serde_json::json!(["install rails db suffix"]), "{report}");
    assert!(!world.home().join(".local").exists(), "nothing is created in the home repository");
}

/// A stow-style `~/.local/share/workon` linked into a repository that does not
/// ignore the target is refused: the tracked file there is not replaced.
#[test]
fn create_refuses_a_default_rails_suffix_dir_linked_into_a_repo_that_does_not_ignore_it() {
    let world = World::new();
    let dotfiles = world.path().join("dotfiles");
    let target = dotfiles.join("data/workon");
    std::fs::create_dir_all(&target).unwrap();
    world.git(&dotfiles, &["init", "-q"]);
    std::fs::write(dotfiles.join(".gitignore"), "/elsewhere/\n").unwrap();
    std::fs::write(target.join("rails_db_suffix.rb"), "# tracked\n").unwrap();
    world.git(&dotfiles, &["add", "-A"]);
    world.git(&dotfiles, &["commit", "-q", "-m", "dotfiles"]);
    link_default_data_dir(&world, &target);
    let proj = world.project(&rails(&[]));
    world.stubs.set("bundle", &format!("{SUFFIXED_LISTING}exit 0\n"));

    let out = world.workon(&proj).args(["create", "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("refusing to write"), "{out:?}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["failed_steps"], serde_json::json!(["install rails db suffix"]), "{report}");
    assert_eq!(std::fs::read_to_string(target.join("rails_db_suffix.rb")).unwrap(), "# tracked\n");
    assert_eq!(world.git(&dotfiles, &["status", "--porcelain"]), "");
}

/// The same link into a repository that ignores the target is allowed.
#[test]
fn create_installs_the_rails_suffix_in_a_default_dir_linked_into_a_repo_that_ignores_it() {
    let world = World::new();
    let dotfiles = world.path().join("dotfiles");
    let target = dotfiles.join("data/workon");
    std::fs::create_dir_all(&target).unwrap();
    world.git(&dotfiles, &["init", "-q"]);
    std::fs::write(dotfiles.join(".gitignore"), "/data/\n").unwrap();
    link_default_data_dir(&world, &target);
    let proj = world.project(&rails(&[]));
    world.stubs.set("bundle", &format!("{SUFFIXED_LISTING}exit 0\n"));

    let out = world.workon(&proj).args(["create", "--json"]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["failed_steps"], serde_json::json!([]), "{report}");
    assert!(target.join("rails_db_suffix.rb").is_file());
}

/// `~/.local/share/workon` as a symlink to `target`.
fn link_default_data_dir(world: &World, target: &Path) {
    let share = world.home().join(".local/share");
    std::fs::create_dir_all(&share).expect("create .local/share");
    std::os::unix::fs::symlink(target, share.join("workon")).expect("link .local/share/workon");
}

/// `XDG_DATA_HOME=./.data`, run from inside a project repository that does
/// not ignore it, is checked like any other path: refused, nothing created.
#[test]
fn create_refuses_a_relative_xdg_data_home_inside_the_project_repo() {
    let world = World::new();
    let proj = world.project(&rails(&[]));
    world.stubs.set("bundle", &format!("{SUFFIXED_LISTING}exit 0\n"));

    let out = world.workon(&proj).env("XDG_DATA_HOME", "./.data").args(["create", "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("refusing to write"), "{out:?}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["failed_steps"], serde_json::json!(["install rails db suffix"]), "{report}");
    assert!(!proj.join(".data").exists());
    assert_eq!(world.git(&proj, &["status", "--porcelain"]), "");
}

/// A data directory chosen with `WORKON_DATA_DIR` inside a repository that does
/// not ignore it is still refused (exit 3, nothing created); the same repository
/// ignoring it lets the script be written.
#[test]
fn create_refuses_a_chosen_rails_suffix_dir_in_a_repo_that_does_not_ignore_it() {
    let world = World::new();
    world.git(&world.home(), &["init", "-q"]);
    std::fs::write(world.home().join(".gitignore"), ".config/\n").unwrap();
    let proj = world.project(&rails(&[]));
    world.stubs.set("bundle", &format!("{SUFFIXED_LISTING}exit 0\n"));

    let chosen = world.home().join("kept/workon-data");
    let out = world.workon(&proj).env("WORKON_DATA_DIR", &chosen).args(["create", "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("refusing to write"), "{stderr}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["failed_steps"], serde_json::json!(["install rails db suffix"]), "{report}");
    assert_eq!(report["dbs"], serde_json::json!([]), "{report}");
    assert!(!world.home().join("kept").exists());

    let ignored = world.home().join(".config/workon-data");
    let out = world.workon(&proj).env("WORKON_DATA_DIR", &ignored).args(["create", "--json"]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(ignored.join("rails_db_suffix.rb").is_file());
}

/// When `db/structure.sql` exists without `db/schema.rb`, prepare runs and
/// `db:schema:load` carries `SCHEMA_FORMAT=sql` (`db:prepare` does not read it).
/// When `db/schema.rb` is present too, the schema load does not run and
/// `SCHEMA_FORMAT` stays unset.
#[test]
fn create_sets_schema_format_sql_for_structure_sql_without_schema_rb() {
    let sql_only = World::new();
    let proj_sql = sql_only.project(&rails(&[("db/structure.sql", "CREATE TABLE widgets (id bigint);\n")]));
    sql_only.stubs.set(
        "bundle",
        &format!(
            "{SUFFIXED_LISTING}\
             case \"$3\" in\n\
             db:schema:load) [ \"$SCHEMA_FORMAT\" = sql ] ;;\n\
             *) [ -z \"$SCHEMA_FORMAT\" ] ;;\n\
             esac"
        ),
    );
    sql_only.workon(&proj_sql).args(["create", "--json"]).assert().success();
    let sql_args: Vec<Vec<String>> = sql_only.stubs.calls("bundle").iter().map(|call| call.args.clone()).collect();
    assert!(sql_args.iter().any(|args| args.get(2).is_some_and(|arg| arg == "db:schema:load")), "{sql_args:?}");

    let both = World::new();
    let proj_both = both.project(&rails(&[
        ("db/structure.sql", "CREATE TABLE widgets (id bigint);\n"),
        ("db/schema.rb", "ActiveRecord::Schema[7.1].define(version: 1) {}\n"),
    ]));
    both.stubs.set("bundle", &format!("{SUFFIXED_LISTING}[ -z \"$SCHEMA_FORMAT\" ]\n"));
    both.workon(&proj_both).args(["create", "--json"]).assert().success();
    let both_args: Vec<Vec<String>> = both.stubs.calls("bundle").iter().map(|call| call.args.clone()).collect();
    assert!(both_args.iter().all(|args| args.get(2).is_none_or(|arg| arg != "db:schema:load")), "{both_args:?}");
}

/// An empty successful listing is not proof. Prepare does not run, and the
/// primary checkout's databases are not recorded.
#[test]
fn create_does_not_prepare_when_the_listing_is_empty() {
    let world = World::new();
    let proj = world.project(&rails(&[]));
    world.stubs.set("bundle", "exit 0\n");

    let out = world.workon(&proj).args(["create", "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("rails reported no development or test database"), "{stderr}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["failed_steps"], serde_json::json!(["list rails databases"]), "{report}");
    assert_eq!(report["dbs"], serde_json::json!([]), "{report}");
    let calls = world.stubs.calls("bundle");
    assert!(calls.iter().all(|call| call.args.get(2).is_none_or(|arg| arg != "db:prepare")), "{calls:?}");
}

/// `config/database.yml` without a Rails app is left alone.
#[test]
fn create_ignores_a_database_yml_that_is_not_rails() {
    let world = World::new();
    let proj = world.project(&[RAILS]);
    world.stubs.set("bundle", "echo 'bundle must not run' >&2; exit 1\n");

    let out = world.workon(&proj).args(["create", "--json"]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let calls = world.stubs.calls("bundle");
    assert!(calls.is_empty(), "{calls:?}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let ws = Path::new(report["path"].as_str().unwrap());
    let meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(ws.join(".workon.json")).unwrap()).unwrap();
    assert!(meta["session_env"].as_object().unwrap().is_empty(), "{meta}");
}

/// Create keeps the caller's `RUBYOPT` and mise's. The listing sees a database
/// URL. The file's `db:prepare` does not, and a second prepare does, because
/// that URL is the database the session opens. `bundle check` sees it too.
#[test]
fn create_merges_rubyopt_and_strips_database_urls_from_rails() {
    let world = World::new();
    let proj = world.project(&rails(&[("Gemfile", "source \"https://rubygems.org\"\n")]));
    world
        .stubs
        .set("mise", "if [ \"$1\" = env ]; then printf '%s\\n' '{\"RUBYOPT\":\"--yjit\"}'; exit 0; fi\nexit 0\n");
    world.stubs.set(
        "bundle",
        "if [ \"$3\" = runner ]; then\n\
           printf 'WORKON_DB\\tdevelopment\\tpostgresql\\tapp%s\\n' \"$WORKON_RAILS_DB_SUFFIX\"\n\
           printf 'WORKON_DB\\ttest\\tpostgresql\\tapp_test%s\\n' \"$WORKON_RAILS_DB_SUFFIX\"\n\
           printf 'WORKON_DB_SERVER\\t2\\n'\n\
           printf 'runner\\t%s\\t%s\\n' \"$DATABASE_URL\" \"$QUEUE_DATABASE_URL\" >> \"$HOME/exec-urls\"\n\
           exit 0\n\
         fi\n\
         if [ \"$1\" = check ]; then printf '%s' \"$DATABASE_URL\" > \"$HOME/check-url\"; exit 0; fi\n\
         if [ \"$1\" = exec ]; then\n\
           printf '%s\\t%s\\t%s\\n' \"$3\" \"$DATABASE_URL\" \"$QUEUE_DATABASE_URL\" >> \"$HOME/exec-urls\"\n\
           printf '%s' \"$RUBYOPT\" > \"$HOME/exec-rubyopt\"\n\
         fi\n\
         exit 0\n",
    );

    let out = world
        .workon(&proj)
        .env("RUBYOPT", "-W0")
        .env("DATABASE_URL", "postgres://localhost/primary")
        .env("QUEUE_DATABASE_URL", "postgres://localhost/queue")
        .args(["create", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");

    let home = world.home();
    assert_eq!(std::fs::read_to_string(home.join("check-url")).unwrap(), "postgres://localhost/primary");
    assert_eq!(
        std::fs::read_to_string(home.join("exec-urls")).unwrap(),
        "\
runner\tpostgres://localhost/primary\tpostgres://localhost/queue
runner\t\t
db:prepare\t\t
db:prepare\tpostgres://localhost/primary\tpostgres://localhost/queue
"
    );
    let rubyopt = std::fs::read_to_string(home.join("exec-rubyopt")).unwrap();
    assert!(rubyopt.split_whitespace().any(|token| token == "-W0"), "{rubyopt}");
    assert!(rubyopt.split_whitespace().any(|token| token == "--yjit"), "{rubyopt}");
    assert!(
        rubyopt.split_whitespace().any(|token| token.starts_with("-r") && token.ends_with("rails_db_suffix.rb")),
        "{rubyopt}"
    );

    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let ws = Path::new(report["path"].as_str().unwrap());
    let meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(ws.join(".workon.json")).unwrap()).unwrap();
    let stored = meta["session_env"]["RUBYOPT"].as_str().unwrap();
    assert!(stored.split_whitespace().any(|token| token == "-W0"), "{stored}");
    assert!(stored.split_whitespace().any(|token| token == "--yjit"), "{stored}");
    assert!(meta["session_env"].get("DATABASE_URL").is_none(), "{meta}");
}

/// A sqlite `database.yml` plus a server `DATABASE_URL` is the database the
/// app opens. The listing has to see the URL, and prepare runs with it.
#[test]
fn create_isolates_a_sqlite_file_when_database_url_is_a_server() {
    let world = World::new();
    let proj = world.project(&[
        ("config/database.yml", "development:\n  adapter: sqlite3\n  database: storage/development.sqlite3\n"),
        RAILS_APP,
    ]);
    world.stubs.set(
        "bundle",
        "if [ \"$3\" = runner ]; then\n\
           if [ -z \"$DATABASE_URL\" ]; then\n\
             printf 'WORKON_DB_SERVER\\t0\\n'\n\
           else\n\
             printf 'WORKON_DB\\tdevelopment\\tpostgresql\\tfrom_env%s\\n' \"$WORKON_RAILS_DB_SUFFIX\"\n\
             printf 'WORKON_DB_SERVER\\t1\\n'\n\
           fi\n\
           exit 0\n\
         fi\n\
         if [ \"$3\" = db:prepare ]; then\n\
           printf '%s\\n' \"$DATABASE_URL\" >> \"$HOME/prepares\"\n\
           exit 0\n\
         fi\n\
         echo 'unexpected bundle' >&2\n\
         exit 1\n",
    );

    let out = world
        .workon(&proj)
        .env("DATABASE_URL", "postgres://localhost/app_development")
        .args(["create", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        std::fs::read_to_string(world.home().join("prepares")).unwrap(),
        "postgres://localhost/app_development\n"
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let dbs = report["dbs"].as_array().unwrap();
    assert_eq!(dbs.len(), 1, "{report}");
    assert!(dbs[0].as_str().unwrap().starts_with("from_env_ws_"), "{report}");
    let ws = Path::new(report["path"].as_str().unwrap());
    let meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(ws.join(".workon.json")).unwrap()).unwrap();
    assert!(meta["session_env"]["RUBYOPT"].as_str().unwrap().contains("-r"), "{meta}");
    assert!(meta["session_env"].get("DATABASE_URL").is_none(), "{meta}");
}

/// A parent Rails workspace's hook does not ride into a plain session, or into
/// `workon run`. The caller's other `RUBYOPT` flags stay.
#[test]
fn a_plain_session_drops_a_leaked_rails_hook() {
    let world = World::new();
    let proj = world.project(&[]);
    world.stubs.set(
        "zellij",
        "case \"$1\" in\n\
         --version) echo 'zellij 0.43.1' ;;\n\
         list-sessions) echo 'No active zellij sessions found.' >&2; exit 1 ;;\n\
         --new-session-with-layout)\n\
           printf '%s' \"$RUBYOPT\" > \"$HOME/seen-rubyopt\"\n\
           printf '%s' \"$WORKON_RAILS_DB_SUFFIX\" > \"$HOME/seen-suffix\"\n\
           ;;\n\
         esac\n",
    );

    world
        .workon(&proj)
        .env("RUBYOPT", "-W0 -r/leak/rails_db_suffix.rb")
        .env("WORKON_RAILS_DB_SUFFIX", "_ws_leak")
        .assert()
        .success();

    let home = world.home();
    assert_eq!(std::fs::read_to_string(home.join("seen-rubyopt")).unwrap(), "-W0");
    assert_eq!(std::fs::read_to_string(home.join("seen-suffix")).unwrap(), "");
}

/// `workon run` is the same kind of session: the leaked hook is removed there too.
#[test]
fn a_background_session_drops_a_leaked_rails_hook() {
    let world = World::new();
    let proj = world.project(&[]);
    world.stubs.set(
        "zellij",
        "case \"$1\" in\n\
         --version) echo 'zellij 0.43.1' ;;\n\
         list-sessions) echo 'No active zellij sessions found.' >&2; exit 1 ;;\n\
         attach)\n\
           if [ \"$2\" = --create-background ]; then\n\
             printf '%s' \"$RUBYOPT\" > \"$HOME/seen-rubyopt\"\n\
             printf '%s' \"$WORKON_RAILS_DB_SUFFIX\" > \"$HOME/seen-suffix\"\n\
           fi\n\
           ;;\n\
         esac\n",
    );

    world
        .workon(&proj)
        .args(["run"])
        .env("RUBYOPT", "-r/leak/rails_db_suffix.rb")
        .env("WORKON_RAILS_DB_SUFFIX", "_ws_leak")
        .assert()
        .success();

    let home = world.home();
    assert_eq!(std::fs::read_to_string(home.join("seen-rubyopt")).unwrap(), "");
    assert_eq!(std::fs::read_to_string(home.join("seen-suffix")).unwrap(), "");
}

/// Every provisioner with a setup step carries its failure through to `failed_steps`.
#[test]
fn each_provisioner_reports_its_failed_steps() {
    let csproj = "<Project><ItemGroup><PackageReference Include=\"Npgsql.EntityFrameworkCore.PostgreSQL\" Version=\"9.0.0\" /></ItemGroup></Project>\n";
    // The project's files, the stand-in that fails, the steps it should report, and the variable
    // its Setup still records, and the env file the framework reads it from.
    type Case<'a> = (&'a [(&'a str, &'a str)], (&'a str, &'a str), &'a [&'a str], &'a str, Option<&'a str>);
    let cases: [Case<'_>; 4] = [
        (
            &[("artisan", "#!/usr/bin/env php\n"), ("phpunit.xml", "<env name=\"DB_CONNECTION\" value=\"pgsql\"/>\n")],
            ("php", "exit 1"),
            &["php artisan migrate"],
            "DB_URL",
            Some(".env.testing"),
        ),
        (
            &[("prisma/schema.prisma", "datasource db {\n  provider = \"postgresql\"\n}\n")],
            ("npx", "exit 1"),
            &["prisma schema apply", "prisma generate"],
            "DATABASE_URL",
            Some(".env.test.local"),
        ),
        (
            &[("App/App.csproj", csproj)],
            ("dotnet", "exit 1"),
            &["dotnet tool restore", "dotnet ef database update"],
            "ConnectionStrings__",
            Some(".env.test.local"),
        ),
        (
            &[("mix.exs", "def project do [app: :shop, deps: [{:ecto_sql, \"~> 3.10\"}]] end\n")],
            ("mix", "case \"$1\" in ecto.create) exit 0 ;; *) exit 1 ;; esac"),
            &["mix ecto.migrate"],
            "MIX_TEST_PARTITION",
            None,
        ),
    ];
    for (files, stub, expected, var, env_file) in cases {
        let (_world, stdout, _stderr) = create_not_ready(files, &[stub], &["--json"]);
        let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(report["failed_steps"], serde_json::json!(expected), "{} failing: {report}", stub.0);
        assert_eq!(report["dbs"].as_array().map(Vec::len), Some(1), "the database is kept for teardown: {report}");
        let meta = std::fs::read_to_string(Path::new(report["path"].as_str().unwrap()).join(".workon.json")).unwrap();
        assert!(meta.contains(var), "{} keeps {var} for the session: {meta}", stub.0);
        if let Some(file) = env_file {
            let written =
                std::fs::read_to_string(Path::new(report["path"].as_str().unwrap()).join(file)).unwrap_or_default();
            assert!(written.contains(var), "{} writes {var} to {file}: {written:?}", stub.0);
        }
    }
}

/// A running session for this project whose process tree lacks the layout's focused command
/// (`claude`) was started with another layout: plain `workon` refuses to attach to it rather
/// than silently giving the user the running layout.
#[test]
fn workon_refuses_to_attach_to_a_session_running_another_layout() {
    let world = World::new();
    let proj = world.project(&[]);
    world.stubs.set(
        "zellij",
        "case \"$1\" in --version) echo 'zellij 0.43.1' ;; list-sessions) echo 'proj [Created 1m ago]' ;; esac",
    );
    world.stubs.set("pgrep", "echo 4242");
    world.stubs.set("ps", "printf '4243 4242 /bin/zsh\\n4244 4243 /opt/homebrew/bin/opencode\\n'");

    let out = world.workon(&proj).assert().failure().get_output().clone();

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("zellij session 'proj' is already running in the main worktree with a different layout"),
        "{stderr}"
    );
    assert!(world.stubs.calls("zellij").iter().all(|c| c.args.first().is_none_or(|a| a != "attach")), "never attached");
}

/// With no reference, `path` finds the workspace the cwd is inside, from any depth, and
/// refuses outside one.
#[test]
fn path_without_a_reference_finds_the_enclosing_workspace() {
    let world = World::new();
    let proj = world.project(&[]);
    let created = create_json(&world, &proj, "deep");
    let ws = Path::new(created["path"].as_str().unwrap()).to_path_buf();
    let deep = ws.join("a/b");
    std::fs::create_dir_all(&deep).unwrap();

    for dir in [&ws, &deep] {
        let out = world.workon(dir).arg("path").assert().success().get_output().stdout.clone();
        assert_eq!(String::from_utf8_lossy(&out).trim(), ws.to_str().unwrap(), "from {}", dir.display());
    }
    world.workon(&proj).arg("path").assert().failure().stderr(predicate::str::contains("not inside a workspace"));
}

/// `create --base` is parsed and handed to the backend before any workspace is made: with no
/// jj on PATH the git backend refuses it and nothing is created.
#[test]
fn create_base_is_refused_before_anything_is_made_without_jj() {
    let world = World::new();
    let proj = world.project(&[]);
    world
        .workon(&proj)
        .args(["create", "--base", "main"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--base needs jj installed"));
    assert!(!world.worktrees().exists() || std::fs::read_dir(world.worktrees()).unwrap().next().is_none());
}

/// A jj repo whose workspaces are registered by jj, not by the `<project>-<name>`
/// directory convention. `None` when jj is not installed (the main CI job has no jj).
struct JjRepo {
    world: World,
    proj: PathBuf,
}

fn jj_bin() -> Option<PathBuf> {
    let out = Command::new("/bin/sh").arg("-c").arg("command -v jj").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let path = String::from_utf8(out.stdout).ok()?;
    let path = path.trim();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

fn jj_try(world: &World, dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(jj_bin().expect("jj"))
        .args(args)
        .current_dir(dir)
        .env("HOME", world.home())
        .env("XDG_CONFIG_HOME", world.home().join(".config"))
        .env_remove("JJ_CONFIG")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("jj runs")
}

fn jj_in(world: &World, dir: &Path, args: &[&str]) -> String {
    let out = jj_try(world, dir, args);
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "jj {args:?} in {} failed\n{stdout}{stderr}", dir.display());
    stdout
}

/// `destroy` removes the directory with a background `rm -rf`.
fn assert_removed_soon(dir: &Path) {
    let start = std::time::Instant::now();
    // The delete drops its record after the folder, and `destroy` still waits on it until then.
    let left: Vec<PathBuf> = dir
        .parent()
        .zip(dir.file_name())
        .map(|(parent, name)| {
            let record = format!("{}.json", name.to_string_lossy());
            vec![parent.join(".deleting").join(name), parent.join(".teardown").join(record)]
        })
        .unwrap_or_default();
    loop {
        if !dir.exists() && !left.iter().any(|path| path.exists()) {
            return;
        }
        assert!(start.elapsed() < std::time::Duration::from_secs(10), "{} was never removed", dir.display());
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

fn jj_names(world: &World, proj: &Path) -> Vec<String> {
    jj_in(world, proj, &["--ignore-working-copy", "--color=never", "workspace", "list", "-T", "name ++ \"\\n\""])
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

/// Give a jj workspace the git worktree pointer workon already writes, so
/// `project_dir_of` resolves and destroy reaches the name check.
fn link_git_worktree(world: &World, proj: &Path, ws: &Path, git_name: &str) {
    let git_dir = world.git(proj, &["rev-parse", "--absolute-git-dir"]);
    let git_dir = git_dir.trim();
    let wt = format!("{git_dir}/worktrees/{git_name}");
    std::fs::create_dir_all(&wt).expect("git worktree dir");
    let head = world.git(proj, &["rev-parse", "HEAD"]);
    std::fs::write(format!("{wt}/gitdir"), format!("{}/.git\n", ws.display())).expect("gitdir pointer");
    std::fs::write(format!("{wt}/commondir"), "../..\n").expect("commondir pointer");
    std::fs::write(format!("{wt}/HEAD"), head).expect("worktree HEAD");
    std::fs::write(ws.join(".git"), format!("gitdir: {wt}\n")).expect("workspace git file");
}

impl JjRepo {
    fn new() -> Option<Self> {
        let bin = jj_bin()?;
        let world = World::new();
        world.stubs.set("jj", &format!("exec '{}' \"$@\"", bin.display()));
        let proj = world.path().join("proj");
        std::fs::create_dir_all(&proj).expect("project dir");
        world.git(&proj, &["init", "-q", "-b", "main"]);
        world.git(&proj, &["commit", "-q", "--allow-empty", "-m", "init"]);
        jj_in(&world, &proj, &["git", "init", "--colocate"]);
        Some(Self { world, proj })
    }

    /// `jj workspace add` at `dir`, registered as `name`, with a git pointer back to the project.
    fn add(&self, dir: &Path, name: &str) {
        if let Some(parent) = dir.parent() {
            std::fs::create_dir_all(parent).expect("workspace parent");
        }
        let path = dir.to_str().expect("workspace path is utf-8");
        jj_in(&self.world, &self.proj, &["workspace", "add", path, "--name", name, "-r", "@"]);
        link_git_worktree(&self.world, &self.proj, dir, name);
    }
}

/// Issue #5, case 1. A workspace `list` shows whose directory is not
/// `<project>-<name>`: `path` and `destroy` of the name jj registered must
/// resolve it, and destroy by its path must not demand that directory spelling.
#[test]
fn listed_workspace_with_an_unprefixed_directory_can_be_pathed_and_destroyed() {
    let Some(repo) = JjRepo::new() else { return };
    let dir = repo.world.worktrees().join("customdir");
    repo.add(&dir, "odd");

    let listed = repo.world.workon(&repo.proj).arg("list").assert().success().get_output().stdout.clone();
    let listed = String::from_utf8_lossy(&listed);
    assert!(listed.contains("odd"), "list must show jj's registered name, not the directory's: {listed}");

    let path = repo.world.workon(&repo.proj).args(["path", "odd"]).assert().success().get_output().stdout.clone();
    assert_eq!(String::from_utf8_lossy(&path).trim(), dir.to_str().unwrap());

    let destroyed = repo
        .world
        .workon(&repo.proj)
        .args(["destroy", "--no-save", dir.to_str().unwrap()])
        .assert()
        .success()
        .get_output()
        .stderr
        .clone();
    let destroyed = String::from_utf8_lossy(&destroyed);
    assert!(destroyed.contains("Forgot jj workspace odd"), "{destroyed}");
    assert!(
        !jj_names(&repo.world, &repo.proj).iter().any(|n| n == "odd"),
        "jj still has odd: {:?}",
        jj_names(&repo.world, &repo.proj)
    );
}

/// A jj workspace name with a space is a `RefSymbol`. `list` quotes it, and
/// `forget` has to be given the name without those quotes.
#[test]
fn destroy_forgets_a_workspace_whose_name_has_a_space() {
    let Some(repo) = JjRepo::new() else { return };
    let dir = repo.world.worktrees().join("spaced");
    repo.add(&dir, "my workspace");

    let path =
        repo.world.workon(&repo.proj).args(["path", "my workspace"]).assert().success().get_output().stdout.clone();
    assert_eq!(String::from_utf8_lossy(&path).trim(), dir.to_str().unwrap());

    let destroyed = repo
        .world
        .workon(&repo.proj)
        .args(["destroy", "--no-save", dir.to_str().unwrap()])
        .assert()
        .success()
        .get_output()
        .stderr
        .clone();
    let destroyed = String::from_utf8_lossy(&destroyed);
    assert!(destroyed.lines().any(|line| line == "Forgot jj workspace my workspace"), "{destroyed}");
    let listed = jj_in(
        &repo.world,
        &repo.proj,
        &["--ignore-working-copy", "--color=never", "workspace", "list", "-T", "name.escape_json() ++ \"\\n\""],
    );
    assert!(!listed.lines().any(|line| line == "\"my workspace\""), "jj still has the workspace:\n{listed}");
}

/// `jj workspace forget` failed. The directory and the registration stay, and
/// workon does not say it forgot the workspace.
#[test]
fn destroy_leaves_the_directory_when_jj_forget_fails() {
    let Some(repo) = JjRepo::new() else { return };
    let dir = repo.world.worktrees().join("proj-feature");
    repo.add(&dir, "proj-feature");
    let bin = jj_bin().expect("jj");
    repo.world.stubs.set(
        "jj",
        &format!(
            "if [ \"$1\" = workspace ] && [ \"$2\" = forget ]; then echo 'Error: forget failed' >&2; exit 1; fi\n\
             exec '{}' \"$@\"",
            bin.display()
        ),
    );

    let destroyed = repo
        .world
        .workon(&repo.proj)
        .args(["destroy", "--no-save", dir.to_str().unwrap()])
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    let destroyed = String::from_utf8_lossy(&destroyed);
    assert!(destroyed.contains("forget failed"), "{destroyed}");
    assert!(destroyed.lines().all(|line| !line.starts_with("Forgot jj workspace")), "{destroyed}");
    assert!(dir.exists(), "deleted the directory after forget failed");
    assert!(jj_names(&repo.world, &repo.proj).iter().any(|n| n == "proj-feature"), "registration was removed");
}

/// `default` is the project's own checkout. `path` prints it. `destroy` leaves
/// the checkout and the registration where they are.
#[test]
fn path_and_destroy_default_leave_the_project_checkout() {
    let Some(repo) = JjRepo::new() else { return };
    std::fs::create_dir_all(repo.world.worktrees()).unwrap();

    let path = repo.world.workon(&repo.proj).args(["path", "default"]).assert().success().get_output().stdout.clone();
    assert_eq!(String::from_utf8_lossy(&path).trim(), repo.proj.to_str().unwrap());

    let destroyed = repo
        .world
        .workon(&repo.proj)
        .args(["destroy", "--no-save", "default"])
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    let destroyed = String::from_utf8_lossy(&destroyed);
    assert!(destroyed.contains("not a workspace under"), "{destroyed}");
    assert!(repo.proj.exists(), "deleted the project checkout");
    assert!(jj_names(&repo.world, &repo.proj).iter().any(|n| n == "default"), "registration was removed");
    assert!(destroyed.lines().all(|line| !line.starts_with("Forgot jj workspace")), "{destroyed}");
}

/// A registration whose root is a sibling of `~/.worktrees` (the name shares
/// the prefix) is not a workspace destroy may remove.
#[test]
fn destroy_of_a_worktrees_sibling_leaves_the_directory_and_registration() {
    let Some(repo) = JjRepo::new() else { return };
    std::fs::create_dir_all(repo.world.worktrees()).unwrap();
    let dir = repo.world.home().join(".worktrees-evil");
    repo.add(&dir, "beside");

    let destroyed = repo
        .world
        .workon(&repo.proj)
        .args(["destroy", "--no-save", dir.to_str().unwrap()])
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    let destroyed = String::from_utf8_lossy(&destroyed);
    assert!(destroyed.contains("not a workspace under"), "{destroyed}");
    assert!(dir.exists(), "deleted the sibling");
    assert!(jj_names(&repo.world, &repo.proj).iter().any(|n| n == "beside"), "registration was removed");
    assert!(destroyed.lines().all(|line| !line.starts_with("Forgot jj workspace")), "{destroyed}");
}

/// A registration outside `~/.worktrees` is reported, and destroy leaves it.
#[test]
fn destroy_of_an_outside_registration_leaves_the_directory_and_registration() {
    let Some(repo) = JjRepo::new() else { return };
    std::fs::create_dir_all(repo.world.worktrees()).unwrap();
    let dir = repo.world.path().join("outside").join("extra");
    repo.add(&dir, "extra");

    let destroyed = repo
        .world
        .workon(&repo.proj)
        .args(["destroy", "--no-save", "extra"])
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    let destroyed = String::from_utf8_lossy(&destroyed);
    assert!(destroyed.contains("not a workspace under"), "{destroyed}");
    assert!(dir.exists(), "deleted the outside workspace");
    assert!(jj_names(&repo.world, &repo.proj).iter().any(|n| n == "extra"), "registration was removed");
    assert!(destroyed.lines().all(|line| !line.starts_with("Forgot jj workspace")), "{destroyed}");
}

/// The registration was forgotten and the directory was not. A later destroy of
/// that directory, inside `~/.worktrees`, removes the directory.
#[test]
fn destroy_finishes_a_forgotten_workspace_by_its_directory() {
    let Some(repo) = JjRepo::new() else { return };
    let dir = repo.world.worktrees().join("proj-feature");
    let sibling = repo.world.worktrees().join("proj-other");
    repo.add(&dir, "proj-feature");
    repo.add(&sibling, "proj-other");
    jj_in(&repo.world, &repo.proj, &["workspace", "forget", "proj-feature"]);
    assert!(dir.exists(), "the fixture removed the directory");
    assert!(!jj_names(&repo.world, &repo.proj).iter().any(|n| n == "proj-feature"));

    let destroyed = repo
        .world
        .workon(&repo.proj)
        .args(["destroy", "--no-save", dir.to_str().unwrap()])
        .assert()
        .success()
        .get_output()
        .stderr
        .clone();
    let destroyed = String::from_utf8_lossy(&destroyed);
    assert!(destroyed.lines().all(|line| !line.starts_with("Forgot jj workspace")), "{destroyed}");
    assert_removed_soon(&dir);
    assert!(sibling.exists(), "destroyed the sibling");
    let names = jj_names(&repo.world, &repo.proj);
    assert!(names.iter().any(|n| n == "proj-other"), "jj lost the sibling: {names:?}");
    assert!(!names.iter().any(|n| n == "proj-feature"), "jj still has proj-feature: {names:?}");
}

/// The same without `--no-save`. jj 0.45.1 registers a forgotten workspace again when a
/// command reads its working copy, so destroy must not run one there.
#[test]
fn destroy_that_saves_does_not_register_a_forgotten_workspace_again() {
    let Some(repo) = JjRepo::new() else { return };
    let dir = repo.world.worktrees().join("proj-feature");
    repo.add(&dir, "proj-feature");
    jj_in(&repo.world, &repo.proj, &["workspace", "forget", "proj-feature"]);
    std::fs::write(dir.join("only-here.txt"), "x").unwrap();

    repo.world.workon(&repo.proj).args(["destroy", dir.to_str().unwrap()]).assert().failure();

    assert!(dir.exists(), "removed files it could not record");
    let names = jj_names(&repo.world, &repo.proj);
    assert!(!names.iter().any(|n| n == "proj-feature"), "jj has proj-feature again: {names:?}");
}

/// A path inside a workspace is not the workspace. Destroy leaves that subdirectory.
#[test]
fn destroy_of_a_subdirectory_inside_a_workspace_leaves_it() {
    let Some(repo) = JjRepo::new() else { return };
    let dir = repo.world.worktrees().join("proj-feature");
    repo.add(&dir, "proj-feature");
    let nested = dir.join("src");
    std::fs::create_dir(&nested).unwrap();

    let destroyed = repo
        .world
        .workon(&repo.proj)
        .args(["destroy", "--no-save", nested.to_str().unwrap()])
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    let destroyed = String::from_utf8_lossy(&destroyed);
    assert!(destroyed.contains("is not named"), "{destroyed}");
    assert!(nested.exists(), "deleted a subdirectory of the workspace: {destroyed}");
    assert!(dir.exists(), "deleted the workspace: {destroyed}");
    assert!(
        jj_names(&repo.world, &repo.proj).iter().any(|n| n == "proj-feature"),
        "registration was removed: {destroyed}"
    );
    assert!(destroyed.lines().all(|line| !line.starts_with("Forgot jj workspace")), "{destroyed}");
}

/// With no argument `destroy` takes the workspace it is run inside, from any depth,
/// and refuses anywhere else.
#[test]
fn destroy_without_a_reference_takes_the_enclosing_workspace() {
    let Some(repo) = JjRepo::new() else { return };
    let dir = repo.world.worktrees().join("proj-feature");
    repo.add(&dir, "proj-feature");
    let nested = dir.join("src/deeper");
    std::fs::create_dir_all(&nested).unwrap();

    repo.world
        .workon(&repo.proj)
        .args(["destroy", "--no-save"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not inside a workspace"));
    repo.world.workon(&nested).args(["destroy", "--no-save"]).assert().success();
    assert_removed_soon(&dir);
}

/// A forgotten registration outside `~/.worktrees` is not a directory destroy may remove.
#[test]
fn destroy_of_a_forgotten_outside_directory_leaves_it() {
    let Some(repo) = JjRepo::new() else { return };
    std::fs::create_dir_all(repo.world.worktrees()).unwrap();
    let dir = repo.world.path().join("outside").join("extra");
    repo.add(&dir, "extra");
    jj_in(&repo.world, &repo.proj, &["workspace", "forget", "extra"]);
    assert!(dir.exists(), "the fixture removed the directory");

    let destroyed = repo
        .world
        .workon(&repo.proj)
        .args(["destroy", "--no-save", dir.to_str().unwrap()])
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    let destroyed = String::from_utf8_lossy(&destroyed);
    assert!(dir.exists(), "deleted the outside directory: {destroyed}");
    assert!(destroyed.lines().all(|line| !line.starts_with("Forgot jj workspace")), "{destroyed}");
}

/// Issue #5, case 2. The directory and the jj registration are both
/// `<project>-<name>`. Destroying that directory must forget the registered
/// name, not the short name left after stripping the project prefix.
#[test]
fn destroy_forgets_the_jj_workspace_whose_root_is_the_directory() {
    let Some(repo) = JjRepo::new() else { return };
    let dir = repo.world.worktrees().join("proj-feature");
    let sibling = repo.world.worktrees().join("proj-other");
    repo.add(&dir, "proj-feature");
    repo.add(&sibling, "proj-other");

    let listed = repo.world.workon(&repo.proj).arg("list").assert().success().get_output().stdout.clone();
    let listed = String::from_utf8_lossy(&listed);
    assert!(listed.contains("proj-feature"), "list must show the registered name: {listed}");

    let destroyed = repo
        .world
        .workon(&repo.proj)
        .args(["destroy", "--no-save", dir.to_str().unwrap()])
        .assert()
        .success()
        .get_output()
        .stderr
        .clone();
    let destroyed = String::from_utf8_lossy(&destroyed);
    assert!(destroyed.lines().any(|line| line == "Forgot jj workspace proj-feature"), "{destroyed}");
    assert!(
        destroyed.lines().all(|line| line != "Forgot jj workspace feature"),
        "forgot the stripped name instead of the registered one: {destroyed}"
    );
    assert_removed_soon(&dir);
    assert!(sibling.exists(), "destroyed the sibling");
    let names = jj_names(&repo.world, &repo.proj);
    assert!(!names.iter().any(|n| n == "proj-feature"), "jj still has proj-feature: {names:?}");
    assert!(names.iter().any(|n| n == "proj-other"), "jj lost the sibling: {names:?}");
}

/// Issue #5, case 3. Registrations jj has and workon does not manage — a root
/// outside `~/.worktrees`, and one whose directory is already gone — are
/// reported. `path` still resolves the one that has a root.
#[test]
fn list_reports_jj_registrations_workon_does_not_manage() {
    let Some(repo) = JjRepo::new() else { return };
    let outside = repo.world.path().join("outside").join("extra");
    repo.add(&outside, "extra");
    let ghost = repo.world.worktrees().join("ghostdir");
    repo.add(&ghost, "ghost");
    std::fs::remove_dir_all(&ghost).unwrap();

    let listed = repo.world.workon(&repo.proj).arg("list").assert().success().get_output().clone();
    let stderr = String::from_utf8_lossy(&listed.stderr);
    assert!(stderr.contains("jj workspace extra is registered and workon does not manage it"), "{stderr}");
    assert!(stderr.contains("jj workspace ghost is registered and workon does not manage it"), "{stderr}");

    let path = repo.world.workon(&repo.proj).args(["path", "extra"]).assert().success().get_output().stdout.clone();
    assert_eq!(String::from_utf8_lossy(&path).trim(), outside.to_str().unwrap());
    assert!(jj_names(&repo.world, &repo.proj).iter().any(|n| n == "extra"), "reporting extra must not forget it");
}

/// Every jj repo registers a workspace named `default`, so that line would show
/// on every list. When `default` is the only registration workon does not
/// manage, neither text nor JSON mode prints it. Any other name still does.
#[test]
fn list_does_not_report_the_default_jj_workspace() {
    let Some(repo) = JjRepo::new() else { return };
    assert_eq!(jj_names(&repo.world, &repo.proj), ["default".to_string()], "the repo should register only default");

    for args in [&["list"][..], &["list", "--json"]] {
        let listed = repo.world.workon(&repo.proj).args(args).assert().success().get_output().clone();
        let stdout = String::from_utf8_lossy(&listed.stdout);
        let stderr = String::from_utf8_lossy(&listed.stderr);
        assert!(
            !stdout.contains("is registered and workon does not manage it"),
            "{args:?} printed it on stdout: {stdout}"
        );
        assert!(
            !stderr.contains("is registered and workon does not manage it"),
            "{args:?} printed it on stderr: {stderr}"
        );
    }

    let outside = repo.world.path().join("outside").join("extra");
    repo.add(&outside, "extra");
    for args in [&["list"][..], &["list", "--json"]] {
        let listed = repo.world.workon(&repo.proj).args(args).assert().success().get_output().clone();
        let stderr = String::from_utf8_lossy(&listed.stderr);
        assert!(
            stderr.contains("jj workspace extra is registered and workon does not manage it"),
            "{args:?} dropped the non-default registration: {stderr}"
        );
        assert!(
            !stderr.contains("jj workspace default is registered and workon does not manage it"),
            "{args:?} still reported default: {stderr}"
        );
    }
}

/// Colocated jj project with `origin/main` tracked so `trunk()` resolves cleanly.
fn init_jj_project(world: &World, name: &str) -> PathBuf {
    let proj = world.path().join(name);
    let origin = world.path().join(format!("{name}-origin.git"));
    std::fs::create_dir_all(&proj).expect("project dir");
    world.git(&proj, &["init", "-q", "-b", "main"]);
    std::fs::write(proj.join("README"), "hi\n").expect("readme");
    world.git(&proj, &["add", "."]);
    world.git(&proj, &["commit", "-q", "-m", "init"]);
    world.git(&world.path(), &["init", "-q", "--bare", origin.to_str().expect("utf-8")]);
    world.git(&proj, &["remote", "add", "origin", origin.to_str().expect("utf-8")]);
    world.git(&proj, &["push", "-q", "origin", "main"]);
    jj_in(world, &proj, &["git", "init", "--colocate"]);
    jj_in(world, &proj, &["bookmark", "track", "main@origin"]);
    proj
}

/// Rewrite the workspace's working copy at the prior op so it becomes divergent.
fn diverge_jj_workspace(world: &World, ws: &Path) {
    jj_in(world, ws, &["describe", "-m", "mine"]);
    let ops = jj_in(world, ws, &["op", "log", "--ignore-working-copy", "--no-graph", "-T", "id ++ \"\\n\""]);
    let before = ops.lines().nth(1).expect("op before describe");
    jj_in(world, ws, &["--at-operation", before, "describe", "-m", "FORKED"]);
    jj_in(world, ws, &["status"]);
}

fn add_jj_ws(world: &World, proj: &Path, dir: &Path, name: &str) {
    std::fs::create_dir_all(dir.parent().expect("parent")).expect("worktrees dir");
    jj_in(world, proj, &["workspace", "add", dir.to_str().expect("utf-8"), "--name", name, "-r", "main"]);
    link_git_worktree(world, proj, dir, name);
}

/// `workon list` must resolve project dirs and divergence per project (O(projects)),
/// not per workspace (O(workspaces)), while keeping status accuracy across clean,
/// divergent working-copy, divergent ancestor, unlisted, git-only and stale rows.
#[test]
fn list_scales_with_projects_not_workspaces_and_keeps_divergence_accurate() {
    let Some(bin) = jj_bin() else { return };
    let world = World::new();
    world.stubs.set("jj", &format!("exec '{}' \"$@\"", bin.display()));

    let proj_clean = init_jj_project(&world, "proj-clean");
    let proj_div = init_jj_project(&world, "proj-div");
    let proj_git = world.path().join("proj-git");
    std::fs::create_dir_all(&proj_git).unwrap();
    world.git(&proj_git, &["init", "-q", "-b", "main"]);
    world.git(&proj_git, &["commit", "-q", "--allow-empty", "-m", "init"]);

    let wt = world.worktrees();
    for i in 0..6 {
        let name = format!("clean-{i}");
        add_jj_ws(&world, &proj_clean, &wt.join(format!("proj-clean-{name}")), &name);
    }
    let div_wc = wt.join("proj-div-div-wc");
    add_jj_ws(&world, &proj_div, &div_wc, "div-wc");
    diverge_jj_workspace(&world, &div_wc);

    let div_anc = wt.join("proj-div-div-anc");
    add_jj_ws(&world, &proj_div, &div_anc, "div-anc");
    diverge_jj_workspace(&world, &div_anc);
    let side = jj_in(
        &world,
        &div_anc,
        &[
            "log",
            "--ignore-working-copy",
            "--no-graph",
            "-r",
            "divergent() & \"div-anc\"@",
            "-T",
            "commit_id ++ \"\\n\"",
        ],
    );
    jj_in(&world, &div_anc, &["new", side.lines().next().expect("divergent commit"), "-m", "child"]);

    let div_unlisted = wt.join("proj-div-div-unlisted");
    add_jj_ws(&world, &proj_div, &div_unlisted, "div-unlisted");
    jj_in(&world, &proj_div, &["workspace", "forget", "div-unlisted"]);

    for i in 0..4 {
        let name = format!("div-clean-{i}");
        add_jj_ws(&world, &proj_div, &wt.join(format!("proj-div-{name}")), &name);
    }
    for i in 0..4 {
        let dir = wt.join(format!("proj-git-git-{i}"));
        world.git(&proj_git, &["worktree", "add", "-q", "--detach", dir.to_str().unwrap(), "HEAD"]);
    }
    std::fs::create_dir_all(wt.join("stale-dir")).unwrap();

    let out = world.workon(&world.path()).args(["list", "--json"]).assert().success().get_output().stdout.clone();
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&out).expect("list --json");
    assert_eq!(rows.len(), 18, "all 18 worktree dirs should be listed: {rows:?}");
    let status_of = |id: &str| {
        rows.iter().find(|r| r["ws_id"].as_str() == Some(id)).unwrap_or_else(|| panic!("missing {id} in {rows:?}"))
            ["status"]
            .as_str()
            .unwrap()
            .to_string()
    };
    for i in 0..6 {
        assert_eq!(status_of(&format!("clean-{i}")), "active");
    }
    assert_eq!(status_of("div-wc"), "divergent");
    assert_eq!(status_of("div-anc"), "divergent");
    assert_eq!(status_of("proj-div-div-unlisted"), "divergent");
    for i in 0..4 {
        assert_eq!(status_of(&format!("div-clean-{i}")), "active");
    }
    for i in 0..4 {
        assert_eq!(status_of(&format!("git-{i}")), "active");
    }
    assert_eq!(status_of("stale-dir"), "stale");

    let non_version_jj = || {
        world.stubs.calls("jj").into_iter().filter(|c| c.args.first().map(String::as_str) != Some("--version")).count()
    };
    // `--json` also reads each folder for `unmerged`, so the listing itself is measured
    // with the table, which does not.
    let git = || world.stubs.calls("git").len();
    let (git_before, jj_before) = (git(), non_version_jj());
    world.workon(&world.path()).arg("list").assert().success();
    let (git_calls, jj_calls) = (git() - git_before, non_version_jj() - jj_before);
    assert!(git_calls <= 2, "expected O(1) git calls (fast .git resolution), got {git_calls}");
    assert!(jj_calls <= 5, "expected O(projects) jj calls across 2 jj projects, got {jj_calls}");
    let jj_before = non_version_jj();
    world.workon(&world.path()).args(["list", "--json"]).assert().success();
    let unmerged_jj = non_version_jj() - jj_before - jj_calls;
    assert!(unmerged_jj <= 2 * 6, "unmerged asks jj per project, never per workspace, got {unmerged_jj}");

    let (git_before, jj_before) = (git(), non_version_jj());
    let scoped = world.workon(&proj_clean).arg("list").assert().success().get_output().stdout.clone();
    let scoped = String::from_utf8_lossy(&scoped);
    assert_eq!(scoped.lines().count(), 8, "a heading, 6 clean workspaces and 1 stale dir: {scoped}");
    let (git_delta, jj_delta) = (git() - git_before, non_version_jj() - jj_before);
    assert!(git_delta <= 1, "expected <= 1 git call for scoped list, got {git_delta}");
    assert!(jj_delta <= 2, "expected <= 2 jj calls for 1 clean project in scope, got {jj_delta}");
}

/// A workspace whose `mise env` adds a variable and puts `tools` (holding `only-in-mise`) first on
/// PATH; returns the world, its ws_id and directory.
fn exec_world() -> (World, String, PathBuf) {
    let world = World::new();
    let proj = world.project(&[]);
    let tools = world.path().join("tools");
    std::fs::create_dir(&tools).expect("tools dir");
    write_script(&tools.join("only-in-mise"), "echo found on the mise PATH");
    let mise_env =
        serde_json::json!({ "FROM_MISE": "yes", "PATH": format!("{}:{}", tools.display(), world.stubs.path()) });
    world.stubs.set("mise", &format!("[ \"$1\" = env ] && printf '%s' '{mise_env}'; exit 0"));
    let created = create_json(&world, &proj, "exec");
    let ws_id = created["ws_id"].as_str().expect("ws_id").to_string();
    let ws_dir = PathBuf::from(created["path"].as_str().expect("path"));
    (world, ws_id, ws_dir)
}

fn write_script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).expect("write script");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod script");
}

/// `exec` runs the command in the workspace's directory with mise's environment, looks the
/// program up on mise's PATH, and exits with the command's status (workon#7).
#[test]
fn exec_runs_the_command_in_the_workspace_with_its_env_and_status() {
    let (world, ws_id, ws_dir) = exec_world();
    let out = world
        .workon(&world.path())
        .args(["exec", &ws_id, "--", "sh", "-c", "pwd -P; echo \"$FROM_MISE\"; only-in-mise; exit 7"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(7), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let expected = format!("{}\nyes\nfound on the mise PATH\n", std::fs::canonicalize(&ws_dir).unwrap().display());
    assert_eq!(stdout, expected);
}

/// A relative program such as `bin/rails` is the workspace's, not the caller's directory's.
#[test]
fn exec_resolves_a_relative_program_in_the_workspace() {
    let (world, ws_id, ws_dir) = exec_world();
    std::fs::create_dir(ws_dir.join("bin")).unwrap();
    write_script(&ws_dir.join("bin/hello"), "echo \"hello $1\"");
    world
        .workon(&world.path())
        .args(["exec", &ws_id, "--", "bin/hello", "there"])
        .assert()
        .success()
        .stdout("hello there\n");
}

/// With no reference, the workspace is the one the caller stands in, as for `path`.
#[test]
fn exec_without_a_reference_uses_the_enclosing_workspace() {
    let (world, _, ws_dir) = exec_world();
    let inside = ws_dir.join("sub");
    std::fs::create_dir(&inside).unwrap();
    let canonical = std::fs::canonicalize(&ws_dir).unwrap();
    world
        .workon(&inside)
        .args(["exec", "--", "pwd", "-P"])
        .assert()
        .success()
        .stdout(format!("{}\n", canonical.display()));
}

#[test]
fn exec_of_a_missing_command_exits_127() {
    let (world, ws_id, _) = exec_world();
    world
        .workon(&world.path())
        .args(["exec", &ws_id, "--", "no-such-command"])
        .assert()
        .code(127)
        .stderr(predicate::str::contains("workon exec: no-such-command: command not found"));
}

#[test]
fn exec_of_a_file_that_cannot_run_exits_126() {
    let (world, ws_id, ws_dir) = exec_world();
    std::fs::write(ws_dir.join("notes.txt"), "not a program\n").unwrap();
    world
        .workon(&world.path())
        .args(["exec", &ws_id, "--", "./notes.txt"])
        .assert()
        .code(126)
        .stderr(predicate::str::contains("workon exec: ./notes.txt: permission denied"));
}

#[test]
fn exec_needs_a_command_after_the_separator() {
    workon(&["exec", "some-ws"]).code(2).stderr(predicate::str::contains("COMMAND"));
}

#[test]
fn exec_of_a_workspace_path_that_is_gone_fails_cleanly() {
    let world = World::new();
    let gone = world.path().join("gone");
    world
        .workon(&world.path())
        .args(["exec", gone.to_str().unwrap(), "--", "true"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("does not exist"));
}

/// A home directory that is a repository ignoring everything (`/*`, with a few
/// re-includes) already covers the default data directory, which does not exist yet.
#[test]
fn create_installs_the_rails_suffix_in_an_ignore_everything_home_repo() {
    let world = World::new();
    world.git(&world.home(), &["init", "-q"]);
    std::fs::write(world.home().join(".gitignore"), "/*\n!/.gitignore\n!/.config/\n!/bin/\n").unwrap();
    std::fs::create_dir_all(world.home().join(".local/share")).unwrap();
    let proj = world.project(&rails(&[]));
    world.stubs.set("bundle", &format!("{SUFFIXED_LISTING}exit 0\n"));

    let out = world.workon(&proj).args(["create", "--json"]).output().unwrap();
    assert!(out.status.success(), "{out:?}\n{}", String::from_utf8_lossy(&out.stderr));
    assert!(world.home().join(".local/share/workon/rails_db_suffix.rb").is_file());
}

/// The `before-destroy` hook, through every route that removes a workspace. `destroy` is here;
/// `-w`'s two teardowns are in `tui/mod.rs`. The hook is a stub on PATH (`gate`) that records
/// how it was called.
fn world_with_a_workspace(declaration: &str, gate_body: &str) -> (World, PathBuf, PathBuf) {
    let world = World::new();
    let proj = world.project(&[]);
    let report = create_json(&world, &proj, "gated");
    let ws = PathBuf::from(report["path"].as_str().unwrap());
    world.stubs.set("gate", gate_body);
    world.default_config_declaring(declaration);
    (world, proj, ws)
}

fn destroy_args<'a>(ws: &'a Path, extra: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec!["destroy"];
    args.extend_from_slice(extra);
    args.push(ws.to_str().unwrap());
    args
}

#[test]
fn destroy_runs_the_before_destroy_command_with_the_path_last_and_then_removes() {
    let (world, proj, ws) = world_with_a_workspace("before-destroy \"gate\" \"--check\"", "exit 0");
    world.workon(&proj).args(destroy_args(&ws, &[])).assert().success();

    let call = world.stubs.call("gate", "--check");
    assert_eq!(call.args, ["--check".to_string(), ws.display().to_string()], "{call:?}");
    assert_eq!(call.cwd, proj.canonicalize().unwrap(), "it runs from the project directory");
    assert_removed_soon(&ws);
}

#[test]
fn destroy_is_refused_when_the_command_exits_non_zero_and_shows_its_output() {
    let (world, proj, ws) =
        world_with_a_workspace("before-destroy \"gate\"", "echo 'pull 12 uses this workspace'; echo 'bad' >&2; exit 1");
    let out = world.workon(&proj).args(destroy_args(&ws, &[])).assert().code(1).get_output().clone();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();

    assert!(stderr.contains("refusing to remove"), "{stderr}");
    assert!(stderr.contains("exited with status 1"), "{stderr}");
    assert!(stderr.contains("pull 12 uses this workspace") && stderr.contains("bad"), "{stderr}");
    assert!(stderr.contains("The workspace was kept."), "{stderr}");
    assert!(!stderr.contains("Cleaning up"), "nothing was started: {stderr}");
    assert!(ws.is_dir(), "the workspace is still there");
    assert!(world.git(&proj, &["worktree", "list"]).contains(ws.file_name().unwrap().to_str().unwrap()));
}

fn assert_kept_destroy_json(stdout: &[u8], expected_reason: &str, ctx: &str) {
    let report: serde_json::Value = serde_json::from_slice(stdout).unwrap_or_else(|e| {
        panic!("{ctx}: expected JSON on kept destroy: {e}; stdout={:?}", String::from_utf8_lossy(stdout))
    });
    assert_eq!(report["removed"], false, "{ctx}: {report}");
    assert_eq!(report["already_gone"], false, "{ctx}: {report}");
    assert_eq!(report["bookmark"], serde_json::Value::Null, "{ctx}: {report}");
    let reason = report["reason"].as_str().unwrap_or_else(|| panic!("{ctx}: missing reason in {report}"));
    assert!(reason.contains(expected_reason), "{ctx}: expected {expected_reason:?} in reason {reason:?}");
}

#[test]
fn destroy_no_save_and_json_are_gated_the_same_way() {
    let (world, proj, ws) = world_with_a_workspace("before-destroy \"gate\"", "exit 3");
    let out =
        world.workon(&proj).args(destroy_args(&ws, &["--no-save", "--json"])).assert().code(1).get_output().clone();
    assert_kept_destroy_json(&out.stdout, "exited with status 3", "refused removal");
    assert!(String::from_utf8_lossy(&out.stderr).contains("exited with status 3"));
    assert!(!String::from_utf8_lossy(&out.stderr).contains("--no-save"), "--no-save is refused too");
    assert!(ws.is_dir());
}

#[test]
fn destroy_is_refused_when_the_command_cannot_start() {
    let (world, proj, ws) = world_with_a_workspace("before-destroy \"no-such-gate\"", "exit 0");
    let stderr = String::from_utf8_lossy(
        &world.workon(&proj).args(destroy_args(&ws, &[])).assert().code(1).get_output().stderr.clone(),
    )
    .into_owned();
    assert!(stderr.contains("the before-destroy command (no-such-gate) could not be started"), "{stderr}");
    assert!(ws.is_dir());
}

#[test]
fn destroy_is_refused_when_the_command_is_killed() {
    let (world, proj, ws) = world_with_a_workspace("before-destroy \"gate\"", "kill -9 $$");
    let stderr = String::from_utf8_lossy(
        &world.workon(&proj).args(destroy_args(&ws, &[])).assert().code(1).get_output().stderr.clone(),
    )
    .into_owned();
    assert!(stderr.contains("was ended by signal 9"), "{stderr}");
    assert!(ws.is_dir());
}

#[test]
fn destroy_is_refused_when_the_command_times_out() {
    let (world, proj, ws) =
        world_with_a_workspace("before-destroy \"gate\" timeout-seconds=1", "echo waiting; sleep 30");
    let began = std::time::Instant::now();
    let stderr = String::from_utf8_lossy(
        &world.workon(&proj).args(destroy_args(&ws, &[])).assert().code(1).get_output().stderr.clone(),
    )
    .into_owned();
    assert!(stderr.contains("did not finish within 1 second and was stopped"), "{stderr}");
    assert!(stderr.contains("waiting"), "{stderr}");
    assert!(began.elapsed() < std::time::Duration::from_secs(20));
    assert!(ws.is_dir());
}

/// The hook comes from the default config, so a workspace made under another config cannot opt out.
#[test]
fn a_workspace_created_under_another_config_is_still_gated() {
    let world = World::new();
    let proj = world.project(&[]);
    world.trusted_config("other", include_str!("../layouts/workon.kdl"));
    let out =
        world.workon(&proj).args(["create", "-c", "other", "--json"]).assert().success().get_output().stdout.clone();
    let ws = PathBuf::from(serde_json::from_slice::<serde_json::Value>(&out).unwrap()["path"].as_str().unwrap());
    world.stubs.set("gate", "exit 1");
    world.default_config_declaring("before-destroy \"gate\"");

    let out = world.workon(&proj).args(destroy_args(&ws, &[])).assert().code(1).get_output().clone();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(stderr.contains("refusing to remove"), "{stderr}");
    assert!(ws.is_dir());
    assert_eq!(world.stubs.calls("gate").len(), 1);
}

/// A default config that cannot be read (here: edited since it was trusted) leaves the hook unknown.
#[test]
fn destroy_is_refused_when_the_default_config_cannot_be_read() {
    let (world, proj, ws) = world_with_a_workspace("before-destroy \"gate\"", "exit 0");
    let default = world.home().join(".config/workon/configs/default.kdl");
    let edited = std::fs::read_to_string(&default).unwrap().replace("before-destroy \"gate\"", "// edited");
    std::fs::write(&default, edited).unwrap();

    let stderr = String::from_utf8_lossy(
        &world.workon(&proj).args(destroy_args(&ws, &[])).assert().code(1).get_output().stderr.clone(),
    )
    .into_owned();
    assert!(stderr.contains("refusing to run an untrusted config"), "{stderr}");
    assert!(ws.is_dir());
    assert!(world.stubs.calls("gate").is_empty());
}

#[test]
fn a_malformed_declaration_refuses_the_removal_and_names_the_problem() {
    let (world, proj, ws) = world_with_a_workspace("before-destroy \"./relative\"", "exit 0");
    let stderr = String::from_utf8_lossy(
        &world.workon(&proj).args(destroy_args(&ws, &[])).assert().code(1).get_output().stderr.clone(),
    )
    .into_owned();
    assert!(stderr.contains("must be a name on PATH or an absolute path"), "{stderr}");
    assert!(ws.is_dir());
}

/// The hook lives in the default config, so a named config that declares one is an error where it
/// is used, not a hook that silently never runs.
#[test]
fn a_named_config_cannot_declare_before_destroy() {
    let world = World::new();
    let proj = world.project(&[]);
    let shipped = include_str!("../layouts/workon.kdl");
    world.trusted_config("team", &shipped.replacen("workon {\n", "workon {\n    before-destroy \"gate\"\n", 1));

    let out = world.workon(&proj).args(["run", "-c", "team"]).assert().code(1).get_output().clone();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        stderr.contains("workon config: before-destroy belongs in the default config; 'team' cannot declare one"),
        "{stderr}"
    );
}

/// `-c default` is the default config.
#[test]
fn the_default_config_may_be_named_default_and_declare_before_destroy() {
    let world = World::new();
    let proj = world.project(&[]);
    world.default_config_declaring("before-destroy \"gate\"");
    let out = world.workon(&proj).args(["run", "-c", "default"]).output().unwrap();
    assert!(!String::from_utf8_lossy(&out.stderr).contains("cannot declare one"));
}

fn jj_create_named(repo: &JjRepo, name: &str, base: Option<&str>) -> (String, PathBuf) {
    let mut args = vec!["create", "--name", name];
    if let Some(rev) = base {
        args.extend(["--base", rev]);
    }
    let out = repo.world.workon(&repo.proj).args(args).assert().success().get_output().stdout.clone();
    let path_line = String::from_utf8_lossy(&out).lines().last().expect("create prints workspace path").to_string();
    let ws_dir = PathBuf::from(&path_line);
    let ws_id = ws_dir
        .file_name()
        .expect("workspace dir name")
        .to_string_lossy()
        .strip_prefix("proj-")
        .expect("proj- prefix")
        .to_string();
    (ws_id, ws_dir)
}

fn jj_empty_flag(world: &World, repo_dir: &Path, rev: &str) -> String {
    jj_in(
        world,
        repo_dir,
        &["--ignore-working-copy", "--no-pager", "--color=never", "log", "--no-graph", "-r", rev, "-T", "empty"],
    )
    .trim()
    .to_string()
}

fn jj_commit_id(world: &World, repo_dir: &Path, rev: &str) -> String {
    jj_in(
        world,
        repo_dir,
        &["--ignore-working-copy", "--no-pager", "--color=never", "log", "--no-graph", "-r", rev, "-T", "commit_id"],
    )
    .trim()
    .to_string()
}

/// Why a workspace was kept: one reason line and any files it lists, joined, followed
/// only by how to look or delete.
fn single_error_line(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let [reason @ .., look, delete] = lines.as_slice() else { panic!("no footer:\n{text}") };
    assert!(look.starts_with("Look at the files: cd "), "{text}");
    assert!(delete.starts_with("Delete the workspace and these files: workon destroy "), "{text}");
    assert!(reason.iter().skip(1).all(|l| l.starts_with("    ")), "one reason line:\n{text}");
    assert!(!reason.is_empty(), "{text}");
    reason.join(" ")
}

#[test]
fn a_kept_workspace_lists_each_unrecorded_file_and_how_to_look_or_delete() {
    let Some(repo) = JjRepo::new() else { return };
    write_jj_user_config(&repo.world, "[snapshot]\nauto-track = \"none()\"\n");
    let (ws_id, ws_dir) = jj_create_named(&repo, "footer", Some("main"));
    std::fs::write(ws_dir.join("one.txt"), "1\n").unwrap();
    std::fs::write(ws_dir.join("two words.txt"), "2\n").unwrap();
    let folder = std::fs::canonicalize(&ws_dir).unwrap().display().to_string();

    let out = repo.world.workon(&repo.proj).args(["destroy", ws_dir.to_str().unwrap()]).assert().failure();
    let stderr = String::from_utf8_lossy(&out.get_output().stderr).into_owned();
    assert_eq!(
        stderr,
        format!(
            "Error: cannot record workspace {folder}: untracked files not snapshotted by jj (the workspace was kept):\n    \
             one.txt\n    two words.txt\n\
             Look at the files: cd {folder}\n\
             Delete the workspace and these files: workon destroy {folder} --no-save\n"
        )
    );

    repo.world.workon(&repo.proj).args(["destroy", &ws_id, "--no-save"]).assert().success();
    assert_removed_soon(&ws_dir);
}

/// The command `destroy` suggests keeps the multiplexer the person chose, including
/// the default one chosen over `WORKON_MUX`.
#[test]
fn a_kept_workspace_hint_names_the_multiplexer_in_use() {
    let Some(repo) = JjRepo::new() else { return };
    write_jj_user_config(&repo.world, "[snapshot]\nauto-track = \"none()\"\n");
    let (ws_id, ws_dir) = jj_create_named(&repo, "footer", Some("main"));
    std::fs::write(ws_dir.join("one.txt"), "1\n").unwrap();
    let folder = std::fs::canonicalize(&ws_dir).unwrap().display().to_string();

    for (flag, from_env) in [("rex", ""), ("zellij", "rex")] {
        repo.world
            .workon(&repo.proj)
            .env("WORKON_MUX", from_env)
            .args(["destroy", &ws_id, "--mux", flag])
            .assert()
            .failure()
            .stderr(predicate::str::contains(format!("workon destroy {folder} --no-save --mux {flag}\n")));
    }
}

/// Reproduces the 0.31.0 data loss bug: creating a file in a jj workspace without
/// running any jj command in it, then running `workon destroy` (Save). Teardown must
/// record only that workspace's working copy, save `workon/<ws_id>`, remove the
/// workspace, and leave the primary checkout (`default@`) unsnapshotted.
#[test]
fn destroy_records_and_saves_unrecorded_file_without_touching_primary() {
    let Some(repo) = JjRepo::new() else { return };
    let (ws_id, ws_dir) = jj_create_named(&repo, "t", Some("main"));
    std::fs::write(ws_dir.join("new.txt"), "x\n").unwrap();

    // Unsnapshotted file in the primary checkout must remain untouched by teardown.
    std::fs::write(repo.proj.join("primary.txt"), "primary\n").unwrap();
    let primary_before = jj_commit_id(&repo.world, &repo.proj, "default@");
    assert_eq!(jj_empty_flag(&repo.world, &repo.proj, "default@"), "true");

    let out = repo
        .world
        .workon(&repo.proj)
        .args(["destroy", ws_dir.to_str().unwrap(), "--json"])
        .write_stdin("")
        .assert()
        .success()
        .get_output()
        .clone();
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("destroy --json");
    let bookmark = format!("workon/{ws_id}");
    assert_eq!(report["saved"], serde_json::json!([bookmark]), "{report}");
    assert_removed_soon(&ws_dir);

    let rescued = jj_in(
        &repo.world,
        &repo.proj,
        &["--ignore-working-copy", "--no-pager", "file", "show", "new.txt", "-r", &bookmark],
    );
    assert_eq!(rescued, "x\n");
    assert_eq!(jj_empty_flag(&repo.world, &repo.proj, "default@"), "true", "primary checkout was snapshotted");
    assert_eq!(jj_commit_id(&repo.world, &repo.proj, "default@"), primary_before, "primary @ commit changed");
}

/// Session exit with closed stdin (`workon -w < /dev/null`) in a jj repo also records
/// the workspace's working copy before checking for unsaved work and leaves the primary
/// checkout unsnapshotted.
#[test]
fn w_session_exit_eof_records_and_saves_unrecorded_file_in_jj() {
    let Some(bin) = jj_bin() else { return };
    let world = World::new();
    world.stubs.set("jj", &format!("exec '{}' \"$@\"", bin.display()));
    let proj = world.project(&[("README.md", "hi\n")]);
    jj_in(&world, &proj, &["git", "init", "--colocate"]);
    jj_in(&world, &proj, &["bookmark", "track", "main@origin"]);
    // Record primary's clean state before attach, then write an unsnapshotted file
    // in primary *during* the session (after `provision`'s `pre_copy_sync`) so any
    // snapshot during teardown is caught.
    jj_in(&world, &proj, &["status"]);
    let primary_before = jj_commit_id(&world, &proj, "default@");
    let primary_file = proj.join("primary.txt");
    world.stubs.set(
        "zellij",
        &format!(
            "case \"$1\" in\n\
             --version) echo 'zellij 0.43.1' ;;\n\
             list-sessions) echo 'No active zellij sessions found.' >&2; exit 1 ;;\n\
             --new-session-with-layout) printf 'from-session\\n' > session.txt; printf 'keep-unsnapshotted\\n' > '{}' ;;\n\
             esac",
            primary_file.display()
        ),
    );

    world.workon(&proj).arg("-w").write_stdin("").assert().success();

    let ws_dir = world.stubs.call("zellij", "--new-session-with-layout").cwd;
    let ws_id = ws_dir.file_name().unwrap().to_string_lossy().strip_prefix("proj-").unwrap().to_string();
    let bookmark = format!("workon/{ws_id}");
    assert_removed_soon(&ws_dir);
    let rescued =
        jj_in(&world, &proj, &["--ignore-working-copy", "--no-pager", "file", "show", "session.txt", "-r", &bookmark]);
    assert_eq!(rescued, "from-session\n");
    assert_eq!(jj_empty_flag(&world, &proj, "default@"), "true", "primary @ was snapshotted by -w teardown");
    assert_eq!(jj_commit_id(&world, &proj, "default@"), primary_before, "primary @ commit changed");
}

/// Files written by a passing `before-destroy` command are recorded and saved too.
#[test]
fn destroy_records_files_written_by_before_destroy_hook() {
    let Some(repo) = JjRepo::new() else { return };
    let (ws_id, ws_dir) = jj_create_named(&repo, "hooked", Some("main"));
    repo.world.stubs.set("gate", "printf 'written by hook\\n' > \"$1/hook.txt\"\nexit 0");
    repo.world.default_config_declaring("before-destroy \"gate\"");

    let out = repo
        .world
        .workon(&repo.proj)
        .args(["destroy", ws_dir.to_str().unwrap(), "--json"])
        .assert()
        .success()
        .get_output()
        .clone();
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("destroy --json");
    let bookmark = format!("workon/{ws_id}");
    assert_eq!(report["saved"], serde_json::json!([bookmark]), "{report}");
    assert_removed_soon(&ws_dir);
    let rescued = jj_in(
        &repo.world,
        &repo.proj,
        &["--ignore-working-copy", "--no-pager", "file", "show", "hook.txt", "-r", &bookmark],
    );
    assert_eq!(rescued, "written by hook\n");
}

/// A stale jj working copy with no changes on disk is refreshed with
/// `jj workspace update-stale` and destroyed with nothing to save.
#[test]
fn destroy_recovers_stale_jj_workspace_with_no_changes() {
    let Some(repo) = JjRepo::new() else { return };
    let (_ws_id, ws_dir) = jj_create_named(&repo, "stale-clean", Some("main"));
    let op_before =
        jj_in(&repo.world, &repo.proj, &["op", "log", "--ignore-working-copy", "--no-graph", "-n1", "-T", "self.id()"])
            .trim()
            .to_string();
    std::fs::write(ws_dir.join("tmp.txt"), "one\n").unwrap();
    jj_in(&repo.world, &ws_dir, &["status"]);
    jj_in(&repo.world, &repo.proj, &["op", "restore", &op_before]);

    let status_out = jj_try(&repo.world, &ws_dir, &["status"]);
    assert!(!status_out.status.success(), "precondition: workspace must be stale");

    let out = repo
        .world
        .workon(&repo.proj)
        .args(["destroy", ws_dir.to_str().unwrap(), "--json"])
        .assert()
        .success()
        .get_output()
        .clone();
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("destroy --json");
    assert_eq!(report["saved"], serde_json::json!([]), "{report}");
    assert_removed_soon(&ws_dir);
}

/// A stale jj working copy with an edited tracked file or a new file is refreshed
/// with `jj workspace update-stale`, its recovery commit is bookmarked, and the
/// workspace is destroyed.
#[test]
fn destroy_recovers_stale_jj_workspace_and_saves_edited_and_new_files() {
    let Some(repo) = JjRepo::new() else { return };

    // 1. Stale workspace with an edited tracked file.
    let (ws_edit_id, ws_edit) = jj_create_named(&repo, "stale-edit", Some("main"));
    let op_before =
        jj_in(&repo.world, &repo.proj, &["op", "log", "--ignore-working-copy", "--no-graph", "-n1", "-T", "self.id()"])
            .trim()
            .to_string();
    std::fs::write(ws_edit.join("snap.txt"), "before\n").unwrap();
    jj_in(&repo.world, &ws_edit, &["status"]);
    jj_in(&repo.world, &repo.proj, &["op", "restore", &op_before]);
    std::fs::write(ws_edit.join("README.md"), "edited while stale\n").unwrap();

    let out = repo
        .world
        .workon(&repo.proj)
        .args(["destroy", ws_edit.to_str().unwrap(), "--json"])
        .assert()
        .success()
        .get_output()
        .clone();
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("destroy --json");
    let saved = report["saved"].as_array().expect("saved array");
    assert_eq!(saved.len(), 1, "{report}");
    let bm = saved[0].as_str().unwrap();
    assert!(bm.starts_with(&format!("workon/{ws_edit_id}")), "{bm}");
    assert_removed_soon(&ws_edit);
    assert_eq!(
        jj_in(&repo.world, &repo.proj, &["--ignore-working-copy", "--no-pager", "file", "show", "README.md", "-r", bm]),
        "edited while stale\n"
    );

    // 2. Stale workspace with a new file on disk.
    let (ws_new_id, ws_new) = jj_create_named(&repo, "stale-new", Some("main"));
    let op_before =
        jj_in(&repo.world, &repo.proj, &["op", "log", "--ignore-working-copy", "--no-graph", "-n1", "-T", "self.id()"])
            .trim()
            .to_string();
    std::fs::write(ws_new.join("first.txt"), "one\n").unwrap();
    jj_in(&repo.world, &ws_new, &["status"]);
    jj_in(&repo.world, &repo.proj, &["op", "restore", &op_before]);
    std::fs::write(ws_new.join("second.txt"), "two\n").unwrap();

    let out = repo
        .world
        .workon(&repo.proj)
        .args(["destroy", ws_new.to_str().unwrap(), "--json"])
        .assert()
        .success()
        .get_output()
        .clone();
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("destroy --json");
    let saved = report["saved"].as_array().expect("saved array");
    assert_eq!(saved.len(), 1, "{report}");
    let bm = saved[0].as_str().unwrap();
    assert!(bm.starts_with(&format!("workon/{ws_new_id}")), "{bm}");
    assert_removed_soon(&ws_new);
    assert_eq!(
        jj_in(&repo.world, &repo.proj, &["--ignore-working-copy", "--no-pager", "file", "show", "first.txt", "-r", bm]),
        "one\n"
    );
    assert_eq!(
        jj_in(
            &repo.world,
            &repo.proj,
            &["--ignore-working-copy", "--no-pager", "file", "show", "second.txt", "-r", bm]
        ),
        "two\n"
    );
}

/// When `jj workspace update-stale` itself fails, destroy still fails closed,
/// keeps the folder and unsaved files, and `--no-save` still removes it.
#[test]
fn destroy_keeps_jj_workspace_when_update_stale_fails_unless_no_save() {
    let Some(bin) = jj_bin() else { return };
    let Some(repo) = JjRepo::new() else { return };
    let (_ws_id, ws_dir) = jj_create_named(&repo, "stale-fail", Some("main"));
    let op_before =
        jj_in(&repo.world, &repo.proj, &["op", "log", "--ignore-working-copy", "--no-graph", "-n1", "-T", "self.id()"])
            .trim()
            .to_string();
    std::fs::write(ws_dir.join("first.txt"), "one\n").unwrap();
    jj_in(&repo.world, &ws_dir, &["status"]);
    jj_in(&repo.world, &repo.proj, &["op", "restore", &op_before]);
    std::fs::write(ws_dir.join("second.txt"), "two\n").unwrap();

    repo.world.stubs.set(
        "jj",
        &format!(
            "case \"$*\" in *\"workspace update-stale\"*) echo 'Error: update-stale refused' >&2; exit 1 ;; esac\n\
             exec '{}' \"$@\"",
            bin.display()
        ),
    );

    let out = repo
        .world
        .workon(&repo.proj)
        .args(["destroy", ws_dir.to_str().unwrap(), "--json"])
        .assert()
        .failure()
        .get_output()
        .clone();
    assert_kept_destroy_json(&out.stdout, "update-stale refused", "update-stale failure");
    let line = single_error_line(&out.stderr);
    assert!(line.contains("update-stale refused"), "expected failure reason in one line: {line}");
    assert!(ws_dir.join("second.txt").is_file(), "workspace and unsaved file must stay");

    repo.world.workon(&repo.proj).args(["destroy", "--no-save", ws_dir.to_str().unwrap()]).assert().success();
    assert_removed_soon(&ws_dir);
}

/// A non-stale `jj status` failure is returned directly without attempting
/// `jj workspace update-stale`.
#[test]
fn destroy_does_not_run_update_stale_on_non_stale_status_error() {
    let Some(bin) = jj_bin() else { return };
    let Some(repo) = JjRepo::new() else { return };
    let (_ws_id, ws_dir) = jj_create_named(&repo, "non-stale-err", Some("main"));
    repo.world.stubs.set(
        "jj",
        &format!(
            "case \"$*\" in\n\
             *\"workspace update-stale\"*) echo 'Error: update-stale must not run' >&2; exit 1 ;;\n\
             status\\ *) echo 'Error: permission denied on lock' >&2; exit 1 ;;\n\
             esac\n\
             exec '{}' \"$@\"",
            bin.display()
        ),
    );

    let out = repo
        .world
        .workon(&repo.proj)
        .args(["destroy", ws_dir.to_str().unwrap(), "--json"])
        .assert()
        .failure()
        .get_output()
        .clone();
    let line = single_error_line(&out.stderr);
    assert!(line.contains("permission denied on lock"), "{line}");
    assert!(!line.contains("update-stale must not run"), "{line}");
}

const BIG: usize = 2 * 1024 * 1024;

/// A file jj refuses for size is moved out before the workspace is deleted; the rest
/// is saved under the bookmark.
#[test]
fn destroy_moves_a_file_over_jj_new_file_size_limit_out_and_saves_the_rest() {
    let Some(repo) = JjRepo::new() else { return };
    let (ws_id, ws_dir) = jj_create_named(&repo, "big", Some("main"));
    std::fs::create_dir(ws_dir.join("new dir")).unwrap();
    std::fs::write(ws_dir.join("new dir/big dump.sql"), vec![b'x'; BIG]).unwrap();
    std::fs::write(ws_dir.join("note.txt"), "note\n").unwrap();

    let out = repo
        .world
        .workon(&repo.proj)
        .args(["destroy", ws_dir.to_str().unwrap(), "--json"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_removed_soon(&ws_dir);

    let folder = repo.world.worktrees().join(".kept").join(&ws_id);
    let kept = folder.join("new dir/big dump.sql");
    assert_eq!(std::fs::metadata(&kept).unwrap().len(), BIG as u64);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let said = format!("Kept large files in {}:\n    new dir/big dump.sql (2.0 MiB)\n", folder.display());
    assert!(stderr.contains(&said), "{stderr}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("destroy --json");
    assert_eq!(report["kept"], serde_json::json!([kept.to_str().unwrap()]), "{report}");

    let bookmark = format!("workon/{ws_id}");
    let files =
        jj_in(&repo.world, &repo.proj, &["--ignore-working-copy", "--no-pager", "file", "list", "-r", &bookmark]);
    assert!(files.contains("note.txt") && !files.contains("big dump"), "{files}");

    let list = repo.world.workon(&repo.proj).args(["list", "--json"]).assert().success().get_output().clone();
    assert!(!String::from_utf8_lossy(&list.stdout).contains(".kept"));
    for reference in [".kept", folder.to_str().unwrap()] {
        let dir = repo.world.worktrees();
        repo.world.workon(&dir).args(["destroy", "--no-save", reference]).assert().failure();
    }
    assert!(kept.is_file());
}

/// The user's own `snapshot.max-new-file-size` is the only limit for jj.
#[test]
fn destroy_saves_a_file_within_the_users_jj_size_limit() {
    let Some(repo) = JjRepo::new() else { return };
    jj_in(&repo.world, &repo.proj, &["config", "set", "--repo", "snapshot.max-new-file-size", "10MiB"]);
    let (ws_id, ws_dir) = jj_create_named(&repo, "big", Some("main"));
    std::fs::write(ws_dir.join("big.bin"), vec![b'x'; BIG]).unwrap();

    repo.world.workon(&repo.proj).args(["destroy", ws_dir.to_str().unwrap()]).assert().success();
    assert_removed_soon(&ws_dir);

    let bookmark = format!("workon/{ws_id}");
    let saved = jj_in(
        &repo.world,
        &repo.proj,
        &["--ignore-working-copy", "--no-pager", "file", "show", "big.bin", "-r", &bookmark],
    );
    assert_eq!(saved.len(), BIG);
    assert!(!repo.world.worktrees().join(".kept").exists());
}

/// Git would commit an untracked file of any size; over 1 MiB it is moved out instead.
#[test]
fn destroy_moves_a_large_untracked_file_out_of_a_git_worktree() {
    let world = World::new();
    let proj = world.project(&[("README.md", "hi\n")]);
    let out = world.workon(&proj).args(["create", "--name", "big"]).assert().success().get_output().stdout.clone();
    let ws_dir = PathBuf::from(String::from_utf8_lossy(&out).lines().last().unwrap());
    assert!(!ws_dir.join(".jj").exists(), "this test is about git worktrees");
    std::fs::write(ws_dir.join("big dump.sql"), vec![b'x'; BIG]).unwrap();
    std::fs::write(ws_dir.join("note.txt"), "note\n").unwrap();
    std::os::unix::fs::symlink("big dump.sql", ws_dir.join("link")).unwrap();

    world.workon(&proj).args(["destroy", ws_dir.to_str().unwrap()]).assert().success();
    assert_removed_soon(&ws_dir);

    let ws_id = ws_dir.file_name().unwrap().to_str().unwrap().strip_prefix("proj-").unwrap().to_string();
    let kept = world.worktrees().join(".kept").join(&ws_id).join("big dump.sql");
    assert_eq!(std::fs::metadata(kept).unwrap().len(), BIG as u64);
    let files = world.git(&proj, &["ls-tree", "-r", "--name-only", &format!("workon/{ws_id}")]);
    assert!(files.contains("note.txt") && files.contains("link") && !files.contains("big dump"), "{files}");
}

/// Missing `jj`, failing `jj`, full disk, lock held, or failing `save_work`: with Save,
/// teardown keeps the folder, says why in one line, and exits non-zero. `--no-save`
/// stays as it is when recording cannot run.
#[test]
fn destroy_keeps_jj_workspace_on_jj_missing_failing_full_disk_lock_and_save_error() {
    let Some(bin) = jj_bin() else { return };

    // 1. jj missing from PATH
    {
        let Some(repo) = JjRepo::new() else { return };
        let (_ws_id, ws_dir) = jj_create_named(&repo, "missing-jj", Some("main"));
        std::fs::write(ws_dir.join("new.txt"), "keep\n").unwrap();
        repo.world.stubs.remove("jj");

        let out = repo
            .world
            .workon(&repo.proj)
            .args(["destroy", ws_dir.to_str().unwrap()])
            .assert()
            .failure()
            .get_output()
            .clone();
        // Refused before teardown starts, so there is no footer.
        let line = String::from_utf8_lossy(&out.stderr).trim().to_string();
        assert_eq!(line.lines().count(), 1, "{line}");
        assert!(line.contains("jj"), "expected jj reason: {line}");
        assert!(ws_dir.join("new.txt").is_file());
    }

    // 2. jj failing, full disk, and lock held on `status`
    for (label, stderr_body, needle) in [
        ("fail", "Error: unexpected jj failure\nHint: check repo\n", "unexpected jj failure"),
        (
            "full-disk",
            "Error: Failed to snapshot the working copy\nCaused by:\n1: No space left on device (os error 28)\n",
            "No space left on device",
        ),
        (
            "lock",
            "Error: Failed to lock working copy\nCaused by:\n1: lock held by another process\n",
            "lock held by another process",
        ),
    ] {
        let Some(repo) = JjRepo::new() else { return };
        let (_ws_id, ws_dir) = jj_create_named(&repo, label, Some("main"));
        std::fs::write(ws_dir.join("new.txt"), "keep\n").unwrap();
        repo.world.stubs.set(
            "jj",
            &format!(
                "if [ \"$1\" = status ]; then printf '%b' '{stderr_body}' >&2; exit 1; fi\nexec '{}' \"$@\"",
                bin.display()
            ),
        );

        let out = repo
            .world
            .workon(&repo.proj)
            .args(["destroy", ws_dir.to_str().unwrap(), "--json"])
            .assert()
            .failure()
            .get_output()
            .clone();
        assert_kept_destroy_json(&out.stdout, needle, label);
        let line = single_error_line(&out.stderr);
        assert!(line.contains(needle), "{label}: expected {needle:?} in {line:?}");
        assert!(ws_dir.join("new.txt").is_file(), "{label}: folder must stay");

        repo.world.workon(&repo.proj).args(["destroy", "--no-save", ws_dir.to_str().unwrap()]).assert().success();
        assert_removed_soon(&ws_dir);
    }

    // 3. `save_work` (`jj bookmark set`) fails after recording: must NOT delete what could not be saved.
    {
        let Some(repo) = JjRepo::new() else { return };
        let (_ws_id, ws_dir) = jj_create_named(&repo, "save-fail", Some("main"));
        std::fs::write(ws_dir.join("new.txt"), "keep\n").unwrap();
        repo.world.stubs.set(
            "jj",
            &format!(
                "case \"$*\" in *\"bookmark set\"*) echo 'Error: No space left on device (os error 28)' >&2; exit 1 ;; esac\n\
                 exec '{}' \"$@\"",
                bin.display()
            ),
        );

        let out = repo
            .world
            .workon(&repo.proj)
            .args(["destroy", ws_dir.to_str().unwrap(), "--json"])
            .assert()
            .failure()
            .get_output()
            .clone();
        assert_kept_destroy_json(&out.stdout, "No space left on device", "save fails");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("No space left on device"),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(ws_dir.join("new.txt").is_file(), "must keep workspace when bookmark set fails");
    }
}

/// Git repository: an uncommitted file in a git worktree is saved by `workon destroy`,
/// and if git fails to commit/save it, the worktree is kept and destroy exits non-zero.
#[test]
fn destroy_saves_uncommitted_new_file_in_git_worktree() {
    let world = World::new();
    let proj = world.project(&[("README.md", "hi\n")]);
    let out = world.workon(&proj).args(["create", "--name", "t"]).assert().success().get_output().stdout.clone();
    let ws_dir = PathBuf::from(String::from_utf8_lossy(&out).lines().last().unwrap());
    let ws_id = ws_dir.file_name().unwrap().to_string_lossy().strip_prefix("proj-").unwrap().to_string();
    std::fs::write(ws_dir.join("new.txt"), "x\n").unwrap();

    let destroyed = world
        .workon(&proj)
        .args(["destroy", ws_dir.to_str().unwrap(), "--json"])
        .write_stdin("")
        .assert()
        .success()
        .get_output()
        .clone();
    let report: serde_json::Value = serde_json::from_slice(&destroyed.stdout).unwrap();
    let branch = format!("workon/{ws_id}");
    assert_eq!(report["saved"], serde_json::json!([branch]), "{report}");
    assert_removed_soon(&ws_dir);
    assert_eq!(world.git(&proj, &["show", &format!("{branch}:new.txt")]), "x\n");
}

/// Git repository: when saving an uncommitted file cannot succeed (e.g. an `index.lock`
/// blocks staging/committing), `workon destroy` keeps the worktree, says why in one line,
/// and exits non-zero.
#[test]
fn destroy_keeps_git_worktree_when_uncommitted_file_cannot_be_saved() {
    let world = World::new();
    let proj = world.project(&[("README.md", "hi\n")]);
    let out = world.workon(&proj).args(["create", "--name", "gitlock"]).assert().success().get_output().stdout.clone();
    let ws_dir = PathBuf::from(String::from_utf8_lossy(&out).lines().last().unwrap());
    std::fs::write(ws_dir.join("new.txt"), "x\n").unwrap();

    // Hold git's worktree index lock so `git add` refuses to write.
    let git_dir = world.git(&ws_dir, &["rev-parse", "--git-dir"]);
    std::fs::write(PathBuf::from(git_dir.trim()).join("index.lock"), "").unwrap();

    let out = world
        .workon(&proj)
        .args(["destroy", ws_dir.to_str().unwrap(), "--json"])
        .assert()
        .failure()
        .get_output()
        .clone();
    assert_kept_destroy_json(&out.stdout, "index.lock", "git index lock");
    assert!(ws_dir.join("new.txt").is_file(), "worktree and uncommitted file must stay");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("index.lock"),
        "expected lock reason: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn write_jj_user_config(world: &World, toml: &str) {
    let dir = world.home().join(".config/jj");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.toml"), toml).unwrap();
}

/// Finding 2 reproduction: when `snapshot.auto-track` excludes new files, `jj status`
/// leaves them untracked on stdout. `destroy` must keep the workspace and name them.
#[test]
fn destroy_keeps_jj_workspace_when_auto_track_excludes_new_file() {
    let Some(repo) = JjRepo::new() else { return };
    write_jj_user_config(&repo.world, "[snapshot]\nauto-track = \"none()\"\n");
    let (_ws_id, ws_dir) = jj_create_named(&repo, "autotrack", Some("main"));
    std::fs::write(ws_dir.join("new2.txt"), "untracked\n").unwrap();

    let out = repo
        .world
        .workon(&repo.proj)
        .args(["destroy", ws_dir.to_str().unwrap(), "--json"])
        .assert()
        .failure()
        .get_output()
        .clone();
    assert_kept_destroy_json(&out.stdout, "new2.txt", "auto-track excludes new file");
    let line = single_error_line(&out.stderr);
    assert!(line.contains("new2.txt"), "expected untracked path in error: {line}");
    assert!(ws_dir.join("new2.txt").is_file(), "untracked new2.txt must stay on disk");

    repo.world.workon(&repo.proj).args(["destroy", "--no-save", ws_dir.to_str().unwrap()]).assert().success();
    assert_removed_soon(&ws_dir);
}

/// Finding 3 reproduction: sparse jj workspace patterns hide files outside the sparse view
/// from `jj status`. `destroy` must keep the workspace and say why.
#[test]
fn destroy_keeps_sparse_jj_workspace() {
    let Some(repo) = JjRepo::new() else { return };
    let (_ws_id, ws_dir) = jj_create_named(&repo, "sparse", Some("main"));
    std::fs::write(repo.proj.join("README.md"), "hi\n").unwrap();
    jj_in(&repo.world, &ws_dir, &["sparse", "set", "--clear", "--add", "README.md"]);
    std::fs::create_dir_all(ws_dir.join("sub")).unwrap();
    std::fs::write(ws_dir.join("sub/unsaved.txt"), "hidden outside sparse\n").unwrap();

    let out = repo
        .world
        .workon(&repo.proj)
        .args(["destroy", ws_dir.to_str().unwrap(), "--json"])
        .assert()
        .failure()
        .get_output()
        .clone();
    assert_kept_destroy_json(&out.stdout, "sparse", "sparse jj workspace");
    let line = single_error_line(&out.stderr);
    assert!(line.to_ascii_lowercase().contains("sparse"), "expected sparse reason: {line}");
    assert!(ws_dir.join("sub/unsaved.txt").is_file(), "file outside sparse pattern must stay");

    repo.world.workon(&repo.proj).args(["destroy", "--no-save", ws_dir.to_str().unwrap()]).assert().success();
    assert_removed_soon(&ws_dir);
}

/// `[ui]\ncolor = "always"` in jj config must not break `inspect_workspace`,
/// `record_working_copy`, or `save_work`, and an earlier unbookmarked commit
/// remains in `jj log -r 'all()'` without creating extra guessing bookmarks.
#[test]
fn destroy_saves_jj_work_and_stranded_commit_under_ui_color_always() {
    let Some(repo) = JjRepo::new() else { return };
    let (ws_id, ws_dir) = jj_create_named(&repo, "color", Some("main"));
    std::fs::write(ws_dir.join("orphan.txt"), "stranded under color\n").unwrap();
    jj_in(&repo.world, &ws_dir, &["describe", "-m", "stranded commit"]);
    jj_in(&repo.world, &ws_dir, &["new", "main", "-m", "current work"]);
    std::fs::write(ws_dir.join("color3.txt"), "saved under color\n").unwrap();
    write_jj_user_config(&repo.world, "[ui]\ncolor = \"always\"\n");

    let out = repo
        .world
        .workon(&repo.proj)
        .args(["destroy", ws_dir.to_str().unwrap(), "--json"])
        .assert()
        .success()
        .get_output()
        .clone();
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("destroy --json");
    let bookmark = format!("workon/{ws_id}");
    assert_eq!(report["saved"], serde_json::json!([bookmark]), "{report}");
    assert_removed_soon(&ws_dir);

    assert_eq!(
        jj_in(
            &repo.world,
            &repo.proj,
            &["--ignore-working-copy", "--no-pager", "file", "show", "color3.txt", "-r", &bookmark]
        ),
        "saved under color\n"
    );
    assert_eq!(
        jj_in(
            &repo.world,
            &repo.proj,
            &[
                "--ignore-working-copy",
                "--no-pager",
                "file",
                "show",
                "orphan.txt",
                "-r",
                "description(substring:\"stranded commit\")",
            ]
        ),
        "stranded under color\n"
    );
}

/// `destroy` says once what it found and where jj keeps it, and says neither for a
/// workspace with nothing in it.
#[test]
fn destroy_names_the_unsaved_work_once_and_where_it_was_saved() {
    let Some(repo) = JjRepo::new() else { return };
    let (ws_id, ws_dir) = jj_create_named(&repo, "told", Some("main"));
    std::fs::write(ws_dir.join("kept.txt"), "kept\n").unwrap();
    jj_in(&repo.world, &ws_dir, &["describe", "-m", "kept summary"]);

    let out = repo.world.workon(&repo.proj).args(["destroy", ws_dir.to_str().unwrap()]).assert().success();
    let stderr = String::from_utf8_lossy(&out.get_output().stderr).into_owned();
    assert_eq!(stderr.matches("Workspace has unsaved work").count(), 1, "{stderr}");
    assert!(stderr.contains("    changed:  kept.txt"), "{stderr}");
    assert!(stderr.lines().any(|l| l.starts_with("    commit:   ") && l.ends_with("  kept summary")), "{stderr}");
    assert!(stderr.contains(&format!("Bookmarked as workon/{ws_id}")), "{stderr}");

    let (_, clean_dir) = jj_create_named(&repo, "clean", Some("main"));
    let out = repo.world.workon(&repo.proj).args(["destroy", clean_dir.to_str().unwrap()]).assert().success();
    let stderr = String::from_utf8_lossy(&out.get_output().stderr).into_owned();
    assert!(!stderr.contains("unsaved work"), "{stderr}");
    assert!(!stderr.contains("Bookmarked as"), "{stderr}");
}

/// Finding 5 reproduction: a jj workspace registered with a name requiring revset quoting
/// (`"my workspace"`) can be destroyed both when clean and when dirty without `--no-save`.
#[test]
fn destroy_handles_clean_and_dirty_jj_workspace_with_quoted_name() {
    let Some(repo) = JjRepo::new() else { return };
    let base = jj_commit_id(&repo.world, &repo.proj, "main");
    let git_dir = repo.world.git(&repo.proj, &["rev-parse", "--absolute-git-dir"]);
    std::fs::write(format!("{}/info/exclude", git_dir.trim()), ".workon.json\n").unwrap();

    // 1. Clean workspace registered as "my workspace"
    let clean_dir = repo.world.worktrees().join("spaced-clean");
    repo.add(&clean_dir, "my workspace");
    std::fs::write(clean_dir.join(".workon.json"), format!("{{\"base\":\"{base}\"}}")).unwrap();

    let clean_out = repo
        .world
        .workon(&repo.proj)
        .args(["destroy", clean_dir.to_str().unwrap(), "--json"])
        .assert()
        .success()
        .get_output()
        .clone();
    let clean_report: serde_json::Value = serde_json::from_slice(&clean_out.stdout).unwrap();
    assert_eq!(clean_report["saved"], serde_json::json!([]), "{clean_report}");
    assert_removed_soon(&clean_dir);

    // 2. Dirty workspace registered as "my workspace"
    let dirty_dir = repo.world.worktrees().join("spaced-dirty");
    repo.add(&dirty_dir, "my workspace");
    std::fs::write(dirty_dir.join(".workon.json"), format!("{{\"base\":\"{base}\"}}")).unwrap();
    std::fs::write(dirty_dir.join("notes.txt"), "quoted ws work\n").unwrap();

    let dirty_out = repo
        .world
        .workon(&repo.proj)
        .args(["destroy", dirty_dir.to_str().unwrap(), "--json"])
        .assert()
        .success()
        .get_output()
        .clone();
    let dirty_report: serde_json::Value = serde_json::from_slice(&dirty_out.stdout).unwrap();
    assert_eq!(dirty_report["saved"], serde_json::json!(["workon/my workspace"]), "{dirty_report}");
    assert_removed_soon(&dirty_dir);
    assert_eq!(
        jj_in(
            &repo.world,
            &repo.proj,
            &["--ignore-working-copy", "--no-pager", "file", "show", "notes.txt", "-r", r#""workon/my workspace""#],
        ),
        "quoted ws work\n"
    );
}

/// Finding 6a reproduction: when `save_work` fails, non-interactive `destroy` emits strictly
/// one sanitized error line (no `Cleaning up workspace` / `Workspace has unsaved work` banners).
#[test]
fn destroy_save_failure_emits_one_sanitized_line_without_banners() {
    let Some(bin) = jj_bin() else { return };
    let Some(repo) = JjRepo::new() else { return };
    let (_ws_id, ws_dir) = jj_create_named(&repo, "save-fail-clean", Some("main"));
    std::fs::write(ws_dir.join("file\x1b[31m.txt"), "keep\n").unwrap();
    repo.world.stubs.set(
        "jj",
        &format!(
            "case \"$*\" in *\"bookmark set\"*) echo 'Error: No space left on device' >&2; exit 1 ;; esac\n\
             exec '{}' \"$@\"",
            bin.display()
        ),
    );

    let out = repo
        .world
        .workon(&repo.proj)
        .args(["destroy", ws_dir.to_str().unwrap(), "--json"])
        .assert()
        .failure()
        .get_output()
        .clone();
    assert_kept_destroy_json(&out.stdout, "No space left on device", "sanitized save failure");
    let line = single_error_line(&out.stderr);
    assert!(line.contains("No space left on device"), "{line}");
    assert!(!line.contains('\x1b'), "raw escape in stderr: {line:?}");
    assert!(ws_dir.join("file\x1b[31m.txt").is_file());
}

#[derive(Clone, Copy, Debug)]
enum MatrixConfig {
    ColorAlways,
    CustomDiffFormat,
    Pager,
    TemplateOverride,
    AnotherDefaultRevset,
}

const ALL_MATRIX_CONFIGS: [MatrixConfig; 5] = [
    MatrixConfig::ColorAlways,
    MatrixConfig::CustomDiffFormat,
    MatrixConfig::Pager,
    MatrixConfig::TemplateOverride,
    MatrixConfig::AnotherDefaultRevset,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MatrixWorkKind {
    NewFile,
    Edited,
    Deleted,
    Renamed,
    IgnoredButListed,
    CommitNoBookmark,
    StaleWorkingCopy,
}

const ALL_MATRIX_WORK_KINDS: [MatrixWorkKind; 7] = [
    MatrixWorkKind::NewFile,
    MatrixWorkKind::Edited,
    MatrixWorkKind::Deleted,
    MatrixWorkKind::Renamed,
    MatrixWorkKind::IgnoredButListed,
    MatrixWorkKind::CommitNoBookmark,
    MatrixWorkKind::StaleWorkingCopy,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MatrixBackend {
    Jj,
    Git,
}

const RENAME_BODY: &str = "line 1\nline 2\nline 3\nline 4\nline 5\nline 6\n";

fn write_git_user_config_append(world: &World, extra: &str) {
    let path = world.home().join(".gitconfig");
    let base = std::fs::read_to_string(&path).unwrap_or_default();
    std::fs::write(path, format!("{base}\n{extra}")).unwrap();
}

fn apply_matrix_user_config(world: &World, backend: MatrixBackend, cfg: MatrixConfig) {
    match backend {
        MatrixBackend::Jj => {
            let toml = match cfg {
                MatrixConfig::ColorAlways => "[ui]\ncolor = \"always\"\n",
                MatrixConfig::CustomDiffFormat => "[ui]\ndiff-formatter = [\"sh\", \"-c\", \"echo CUSTOM_DIFF\"]\n",
                MatrixConfig::Pager => "[ui]\npager = \"false\"\npaginate = \"auto\"\n",
                MatrixConfig::TemplateOverride => concat!(
                    "[templates]\n",
                    "log = '\"OVERRIDDEN_LOG\\n\"'\n",
                    "commit_summary = '\"OVERRIDDEN_SUMMARY\"'\n",
                    "op_log = '\"OVERRIDDEN_OPLOG\\n\"'\n",
                    "workspace_list = '\"OVERRIDDEN_WS\\n\"'\n",
                    "bookmark_list = '\"OVERRIDDEN_BM\\n\"'\n",
                ),
                MatrixConfig::AnotherDefaultRevset => {
                    "[revsets]\nlog = \"none()\"\nlog-graph-prioritize = \"none()\"\n"
                }
            };
            write_jj_user_config(world, toml);
        }
        MatrixBackend::Git => {
            let ini = match cfg {
                MatrixConfig::ColorAlways => {
                    "[color]\n\tui = always\n[color \"status\"]\n\tadded = red\n\tchanged = red\n\tuntracked = red\n"
                }
                MatrixConfig::CustomDiffFormat => {
                    "[diff]\n\texternal = false\n\tmnemonicPrefix = true\n\tnoprefix = true\n"
                }
                MatrixConfig::Pager => {
                    "[core]\n\tpager = false\n[pager]\n\tstatus = true\n\tdiff = true\n\tlog = true\n\tbranch = true\n\trev-list = true\n"
                }
                MatrixConfig::TemplateOverride => {
                    "[format]\n\tpretty = format:OVERRIDDEN_%s\n[status]\n\tshort = true\n\tbranch = true\n"
                }
                MatrixConfig::AnotherDefaultRevset => {
                    "[status]\n\tshowUntrackedFiles = no\n[log]\n\tdecorate = full\n[diff]\n\trenames = false\n"
                }
            };
            write_git_user_config_append(world, ini);
        }
    }
}

fn setup_matrix_repo_and_ws(backend: MatrixBackend) -> Option<(World, PathBuf, String, PathBuf)> {
    let seed = [
        ("README.md", "base\n"),
        ("obsolete.txt", "to delete\n"),
        ("rename-src.txt", RENAME_BODY),
        (".gitignore", "*.ignored\n"),
    ];
    let world = match backend {
        MatrixBackend::Jj => {
            let bin = jj_bin()?;
            let world = World::new();
            world.stubs.set("jj", &format!("exec '{}' \"$@\"", bin.display()));
            world
        }
        MatrixBackend::Git => World::new(),
    };
    let proj = world.project(&seed);
    if backend == MatrixBackend::Jj {
        jj_in(&world, &proj, &["git", "init", "--colocate"]);
    }
    let create_out =
        world.workon(&proj).args(["create", "--name", "matrix"]).assert().success().get_output().stdout.clone();
    let ws_dir = PathBuf::from(String::from_utf8_lossy(&create_out).lines().last().unwrap());
    let ws_id = ws_dir.file_name().unwrap().to_string_lossy().strip_prefix("proj-").unwrap().to_string();
    Some((world, proj, ws_id, ws_dir))
}

fn apply_matrix_work(world: &World, proj: &Path, ws_dir: &Path, backend: MatrixBackend, kind: MatrixWorkKind) {
    match (backend, kind) {
        (_, MatrixWorkKind::NewFile) => std::fs::write(ws_dir.join("new-file.txt"), "matrix new\n").unwrap(),
        (_, MatrixWorkKind::Edited) => std::fs::write(ws_dir.join("README.md"), "base\nedited line\n").unwrap(),
        (_, MatrixWorkKind::Deleted) => std::fs::remove_file(ws_dir.join("obsolete.txt")).unwrap(),
        (_, MatrixWorkKind::Renamed) => {
            std::fs::rename(ws_dir.join("rename-src.txt"), ws_dir.join("rename-dst.txt")).unwrap();
        }
        (MatrixBackend::Jj, MatrixWorkKind::IgnoredButListed) => {
            std::fs::write(ws_dir.join("listed.ignored"), "ignored but listed\n").unwrap();
            jj_in(
                world,
                ws_dir,
                &["--no-pager", "--color=never", "file", "track", "--include-ignored", "listed.ignored"],
            );
        }
        (MatrixBackend::Git, MatrixWorkKind::IgnoredButListed) => {
            std::fs::write(ws_dir.join("listed.ignored"), "ignored but listed\n").unwrap();
            world.git(ws_dir, &["add", "-f", "listed.ignored"]);
        }
        (MatrixBackend::Jj, MatrixWorkKind::CommitNoBookmark) => {
            std::fs::write(ws_dir.join("committed.txt"), "unbookmarked commit\n").unwrap();
            jj_in(world, ws_dir, &["--no-pager", "--color=never", "commit", "-m", "unbookmarked work"]);
        }
        (MatrixBackend::Git, MatrixWorkKind::CommitNoBookmark) => {
            std::fs::write(ws_dir.join("committed.txt"), "unbookmarked commit\n").unwrap();
            world.git(ws_dir, &["add", "committed.txt"]);
            world.git(ws_dir, &["commit", "-q", "-m", "unbookmarked work"]);
        }
        (MatrixBackend::Jj, MatrixWorkKind::StaleWorkingCopy) => {
            let op_before = jj_in(
                world,
                proj,
                &[
                    "--ignore-working-copy",
                    "--no-pager",
                    "--color=never",
                    "op",
                    "log",
                    "--no-graph",
                    "-n1",
                    "-T",
                    "id.short()",
                ],
            )
            .trim()
            .to_string();
            std::fs::write(ws_dir.join("pre-stale.txt"), "before\n").unwrap();
            jj_in(world, ws_dir, &["--no-pager", "--color=never", "status"]);
            jj_in(world, proj, &["--no-pager", "--color=never", "op", "restore", &op_before]);
            std::fs::write(ws_dir.join("stale-unsaved.txt"), "must survive stale\n").unwrap();
        }
        (MatrixBackend::Git, MatrixWorkKind::StaleWorkingCopy) => {
            std::fs::write(ws_dir.join("stale-unsaved.txt"), "must survive stale\n").unwrap();
            let wt_git = world.git(ws_dir, &["rev-parse", "--absolute-git-dir"]);
            let idx = PathBuf::from(wt_git.trim()).join("index");
            assert!(idx.exists(), "expected worktree index at {}", idx.display());
            std::fs::write(idx, b"CORRUPT-INDEX\0").unwrap();
        }
    }
}

fn verify_saved_in_jj(world: &World, proj: &Path, bookmark: &str, kind: MatrixWorkKind) {
    let show = |file: &str| {
        jj_in(
            world,
            proj,
            &[
                "--ignore-working-copy",
                "--no-pager",
                "--color=never",
                "--config=templates.file_show=\"\"",
                "file",
                "show",
                file,
                "-r",
                bookmark,
            ],
        )
    };
    let list = || {
        jj_in(
            world,
            proj,
            &[
                "--ignore-working-copy",
                "--no-pager",
                "--color=never",
                "file",
                "list",
                "-T",
                "stringify(path) ++ \"\\n\"",
                "-r",
                bookmark,
            ],
        )
    };
    match kind {
        MatrixWorkKind::NewFile => assert_eq!(show("new-file.txt"), "matrix new\n"),
        MatrixWorkKind::Edited => assert_eq!(show("README.md"), "base\nedited line\n"),
        MatrixWorkKind::Deleted => {
            let files = list();
            assert!(!files.lines().any(|l| l == "obsolete.txt"), "{files}");
            assert!(files.lines().any(|l| l == "README.md"), "{files}");
        }
        MatrixWorkKind::Renamed => {
            let files = list();
            assert!(!files.lines().any(|l| l == "rename-src.txt"), "{files}");
            assert_eq!(show("rename-dst.txt"), RENAME_BODY);
        }
        MatrixWorkKind::IgnoredButListed => assert_eq!(show("listed.ignored"), "ignored but listed\n"),
        MatrixWorkKind::CommitNoBookmark => assert_eq!(show("committed.txt"), "unbookmarked commit\n"),
        MatrixWorkKind::StaleWorkingCopy => unreachable!(),
    }
}

fn verify_saved_in_git(world: &World, proj: &Path, branch: &str, kind: MatrixWorkKind) {
    let show =
        |file: &str| world.git(proj, &["--no-pager", "-c", "color.ui=never", "show", &format!("{branch}:{file}")]);
    let list = || world.git(proj, &["--no-pager", "-c", "color.ui=never", "ls-tree", "-r", "--name-only", branch]);
    match kind {
        MatrixWorkKind::NewFile => assert_eq!(show("new-file.txt"), "matrix new\n"),
        MatrixWorkKind::Edited => assert_eq!(show("README.md"), "base\nedited line\n"),
        MatrixWorkKind::Deleted => {
            let files = list();
            assert!(!files.lines().any(|l| l == "obsolete.txt"), "{files}");
            assert!(files.lines().any(|l| l == "README.md"), "{files}");
        }
        MatrixWorkKind::Renamed => {
            let files = list();
            assert!(!files.lines().any(|l| l == "rename-src.txt"), "{files}");
            assert_eq!(show("rename-dst.txt"), RENAME_BODY);
        }
        MatrixWorkKind::IgnoredButListed => assert_eq!(show("listed.ignored"), "ignored but listed\n"),
        MatrixWorkKind::CommitNoBookmark => assert_eq!(show("committed.txt"), "unbookmarked commit\n"),
        MatrixWorkKind::StaleWorkingCopy => unreachable!(),
    }
}

fn assert_matrix_cell(backend: MatrixBackend, cfg: MatrixConfig, kind: MatrixWorkKind) {
    let Some((world, proj, ws_id, ws_dir)) = setup_matrix_repo_and_ws(backend) else { return };
    apply_matrix_user_config(&world, backend, cfg);
    apply_matrix_work(&world, &proj, &ws_dir, backend, kind);

    let out = world.workon(&proj).args(["destroy", ws_dir.to_str().unwrap(), "--json"]).output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let ctx = format!("{backend:?}/{cfg:?}/{kind:?}");

    if kind == MatrixWorkKind::StaleWorkingCopy && backend == MatrixBackend::Git {
        assert!(!out.status.success(), "{ctx}: corrupt git index must fail, stdout={stdout:?} stderr={stderr:?}");
        assert_kept_destroy_json(&out.stdout, ws_dir.to_str().unwrap(), &ctx);
        let line = single_error_line(&out.stderr);
        assert!(line.contains(ws_dir.to_str().unwrap()), "{ctx}: error must name workspace path: {line}");
        assert_eq!(
            std::fs::read_to_string(ws_dir.join("stale-unsaved.txt")).unwrap(),
            "must survive stale\n",
            "{ctx}: stale work missing from {ws_dir:?}"
        );
        world.workon(&proj).args(["destroy", "--no-save", ws_dir.to_str().unwrap()]).assert().success();
        assert_removed_soon(&ws_dir);
        return;
    }

    assert!(out.status.success(), "{ctx}: destroy failed stdout={stdout:?} stderr={stderr:?}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("destroy --json");
    if kind == MatrixWorkKind::StaleWorkingCopy {
        let saved = report["saved"].as_array().expect("saved array");
        assert_eq!(saved.len(), 1, "{ctx}: {report}");
        let bm = saved[0].as_str().unwrap();
        assert!(bm.starts_with(&format!("workon/{ws_id}-")), "{ctx}: unexpected bookmark {bm}");
        assert!(stderr.contains(bm), "{ctx}: stderr notice did not name {bm}: {stderr:?}");
        assert_removed_soon(&ws_dir);
        assert_eq!(
            jj_in(
                &world,
                &proj,
                &[
                    "--ignore-working-copy",
                    "--no-pager",
                    "--color=never",
                    "--config=templates.file_show=\"\"",
                    "file",
                    "show",
                    "pre-stale.txt",
                    "-r",
                    bm,
                ],
            ),
            "before\n"
        );
        assert_eq!(
            jj_in(
                &world,
                &proj,
                &[
                    "--ignore-working-copy",
                    "--no-pager",
                    "--color=never",
                    "--config=templates.file_show=\"\"",
                    "file",
                    "show",
                    "stale-unsaved.txt",
                    "-r",
                    bm,
                ],
            ),
            "must survive stale\n"
        );
        return;
    }
    let expected = format!("workon/{ws_id}");
    assert_eq!(report["saved"], serde_json::json!([expected]), "{ctx}: {report}");
    assert!(stderr.contains(&expected), "{ctx}: stderr notice did not name {expected}: {stderr:?}");
    assert_removed_soon(&ws_dir);
    match backend {
        MatrixBackend::Jj => verify_saved_in_jj(&world, &proj, &expected, kind),
        MatrixBackend::Git => verify_saved_in_git(&world, &proj, &expected, kind),
    }
}

/// One test per config, so the cells of different configs run side by side.
macro_rules! jj_matrix {
    ($($name:ident: $cfg:ident,)*) => {
        $(
            #[test]
            fn $name() {
                if jj_bin().is_none() {
                    return;
                }
                for kind in ALL_MATRIX_WORK_KINDS {
                    assert_matrix_cell(MatrixBackend::Jj, MatrixConfig::$cfg, kind);
                }
            }
        )*

        #[test]
        fn destroy_matrix_jj_runs_every_config() {
            assert_eq!(format!("{:?}", [$(MatrixConfig::$cfg),*]), format!("{ALL_MATRIX_CONFIGS:?}"));
        }
    };
}

jj_matrix! {
    destroy_matrix_jj_color_always_by_work_kind: ColorAlways,
    destroy_matrix_jj_custom_diff_format_by_work_kind: CustomDiffFormat,
    destroy_matrix_jj_pager_by_work_kind: Pager,
    destroy_matrix_jj_template_override_by_work_kind: TemplateOverride,
    destroy_matrix_jj_another_default_revset_by_work_kind: AnotherDefaultRevset,
}

#[test]
fn destroy_matrix_git_user_config_by_work_kind() {
    for cfg in ALL_MATRIX_CONFIGS {
        for kind in ALL_MATRIX_WORK_KINDS {
            assert_matrix_cell(MatrixBackend::Git, cfg, kind);
        }
    }
}

/// Defect 1 reproduction: git teardown must honor the user's global `core.excludesFile`
/// (e.g. ignoring `.DS_Store`) consistently across `status`, `add`, and `commit`.
#[test]
fn destroy_respects_git_core_excludes_file_when_clean_and_dirty() {
    let world = World::new();
    let ignore = world.home().join(".gitignore_global");
    std::fs::write(&ignore, ".DS_Store\n").unwrap();
    write_git_user_config_append(&world, &format!("[core]\n\texcludesFile = {}\n", ignore.display()));
    let proj = world.project(&[("README.md", "hi\n")]);

    // 1. Clean git worktree containing only a globally ignored file (.DS_Store).
    let out = world.workon(&proj).args(["create", "--name", "ds-clean"]).assert().success().get_output().stdout.clone();
    let clean_ws = PathBuf::from(String::from_utf8_lossy(&out).lines().last().unwrap());
    std::fs::write(clean_ws.join(".DS_Store"), "finder\n").unwrap();

    let destroyed = world.workon(&proj).args(["destroy", clean_ws.to_str().unwrap(), "--json"]).output().unwrap();
    assert!(
        destroyed.status.success(),
        "clean worktree with .DS_Store failed: stdout={} stderr={}",
        String::from_utf8_lossy(&destroyed.stdout),
        String::from_utf8_lossy(&destroyed.stderr),
    );
    let report: serde_json::Value = serde_json::from_slice(&destroyed.stdout).unwrap();
    assert_eq!(report["saved"], serde_json::json!([]), "{report}");
    assert_removed_soon(&clean_ws);

    // 2. Dirty git worktree containing both .DS_Store and real.txt.
    let out = world.workon(&proj).args(["create", "--name", "ds-dirty"]).assert().success().get_output().stdout.clone();
    let dirty_ws = PathBuf::from(String::from_utf8_lossy(&out).lines().last().unwrap());
    let ws_id = dirty_ws.file_name().unwrap().to_string_lossy().strip_prefix("proj-").unwrap().to_string();
    std::fs::write(dirty_ws.join(".DS_Store"), "finder\n").unwrap();
    std::fs::write(dirty_ws.join("real.txt"), "keep\n").unwrap();

    let destroyed = world.workon(&proj).args(["destroy", dirty_ws.to_str().unwrap(), "--json"]).output().unwrap();
    assert!(
        destroyed.status.success(),
        "dirty worktree with .DS_Store failed: stdout={} stderr={}",
        String::from_utf8_lossy(&destroyed.stdout),
        String::from_utf8_lossy(&destroyed.stderr),
    );
    let report: serde_json::Value = serde_json::from_slice(&destroyed.stdout).unwrap();
    let branch = format!("workon/{ws_id}");
    assert_eq!(report["saved"], serde_json::json!([branch]), "{report}");
    assert_removed_soon(&dirty_ws);
    assert_eq!(world.git(&proj, &["show", &format!("{branch}:real.txt")]), "keep\n");
}

fn non_colocated_jj_world(bin: &Path) -> (World, PathBuf) {
    non_colocated_jj_world_with(bin, &[("README.md", "hi\n")], false)
}

fn non_colocated_jj_world_with(bin: &Path, seed_files: &[(&str, &str)], with_side: bool) -> (World, PathBuf) {
    let world = World::new();
    world.stubs.set("jj", &format!("exec '{}' \"$@\"", bin.display()));
    let bare = world.path().join("origin.git");
    let seed = world.path().join("seed");
    world.git(&world.path(), &["init", "-q", "--bare", "--initial-branch=main", bare.to_str().unwrap()]);
    world.git(&world.path(), &["clone", "-q", bare.to_str().unwrap(), seed.to_str().unwrap()]);
    for (rel, body) in seed_files {
        std::fs::write(seed.join(rel), body).unwrap();
    }
    world.git(&seed, &["add", "-A"]);
    world.git(&seed, &["commit", "-q", "-m", "init"]);
    world.git(&seed, &["push", "-q", "origin", "main"]);
    if with_side {
        world.git(&seed, &["checkout", "-q", "-b", "side"]);
        std::fs::write(seed.join("side.txt"), "from side\n").unwrap();
        world.git(&seed, &["add", "side.txt"]);
        world.git(&seed, &["commit", "-q", "-m", "side"]);
        world.git(&seed, &["push", "-q", "origin", "side"]);
    }
    let proj = world.path().join("proj");
    jj_in(&world, &world.path(), &["git", "clone", "--no-colocate", bare.to_str().unwrap(), proj.to_str().unwrap()]);
    jj_in(&world, &proj, &["bookmark", "track", "main@origin"]);
    if with_side {
        jj_in(&world, &proj, &["bookmark", "track", "side@origin"]);
    }
    assert!(!proj.join(".git").exists(), "expected non-colocated jj repo");
    (world, proj)
}

/// Defect 3 reproduction (non-colocated jj): clean workspaces destroy cleanly under both
/// `snapshot.auto-track = "none()"` and `"all()"`, while an edited `.workon.json` is kept/saved.
#[test]
fn destroy_non_colocated_jj_clean_and_edited_workon_json() {
    let Some(bin) = jj_bin() else { return };

    // 1. Clean non-colocated workspace under snapshot.auto-track = "none()"
    {
        let (world, proj) = non_colocated_jj_world(&bin);
        write_jj_user_config(&world, "[snapshot]\nauto-track = \"none()\"\n");
        let created = world.workon(&proj).args(["create", "--name", "noncoloc", "--json"]).output().unwrap();
        assert!(created.status.success(), "{}", String::from_utf8_lossy(&created.stderr));
        let info: serde_json::Value = serde_json::from_slice(&created.stdout).unwrap();
        let ws_dir = PathBuf::from(info["path"].as_str().unwrap());

        let destroyed = world.workon(&proj).args(["destroy", ws_dir.to_str().unwrap(), "--json"]).output().unwrap();
        assert!(
            destroyed.status.success(),
            "clean non-colocated auto-track=none() failed: stdout={} stderr={}",
            String::from_utf8_lossy(&destroyed.stdout),
            String::from_utf8_lossy(&destroyed.stderr),
        );
        let report: serde_json::Value = serde_json::from_slice(&destroyed.stdout).unwrap();
        assert_eq!(report["saved"], serde_json::json!([]), "{report}");
        assert_removed_soon(&ws_dir);
    }

    // 2. Edited .workon.json under snapshot.auto-track = "all()" must be saved, not dropped.
    {
        let (world, proj) = non_colocated_jj_world(&bin);
        let created = world.workon(&proj).args(["create", "--name", "edited-meta", "--json"]).output().unwrap();
        assert!(created.status.success(), "{}", String::from_utf8_lossy(&created.stderr));
        let info: serde_json::Value = serde_json::from_slice(&created.stdout).unwrap();
        let ws_id = info["ws_id"].as_str().unwrap().to_string();
        let ws_dir = PathBuf::from(info["path"].as_str().unwrap());
        let orig = std::fs::read_to_string(ws_dir.join(".workon.json")).unwrap();
        std::fs::write(ws_dir.join(".workon.json"), format!("{orig}\n// user note\n")).unwrap();

        let destroyed = world.workon(&proj).args(["destroy", ws_dir.to_str().unwrap(), "--json"]).output().unwrap();
        assert!(
            destroyed.status.success(),
            "edited .workon.json save failed: {}",
            String::from_utf8_lossy(&destroyed.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&destroyed.stdout).unwrap();
        let bookmark = format!("workon/{ws_id}");
        assert_eq!(report["saved"], serde_json::json!([bookmark]), "{report}");
        assert_removed_soon(&ws_dir);
        let saved_meta = jj_in(
            &world,
            &proj,
            &["--ignore-working-copy", "--no-pager", "file", "show", ".workon.json", "-r", &bookmark],
        );
        assert!(saved_meta.contains("// user note"), "{saved_meta}");
    }

    // 3. Edited .workon.json under snapshot.auto-track = "none()" must fail closed and keep workspace.
    {
        let (world, proj) = non_colocated_jj_world(&bin);
        write_jj_user_config(&world, "[snapshot]\nauto-track = \"none()\"\n");
        let created = world.workon(&proj).args(["create", "--name", "edited-untracked", "--json"]).output().unwrap();
        assert!(created.status.success(), "{}", String::from_utf8_lossy(&created.stderr));
        let info: serde_json::Value = serde_json::from_slice(&created.stdout).unwrap();
        let ws_dir = PathBuf::from(info["path"].as_str().unwrap());
        let orig = std::fs::read_to_string(ws_dir.join(".workon.json")).unwrap();
        let mut parsed: serde_json::Value = serde_json::from_str(&orig).unwrap();
        parsed["note"] = serde_json::json!("keep");
        std::fs::write(ws_dir.join(".workon.json"), serde_json::to_string_pretty(&parsed).unwrap()).unwrap();

        let out = world
            .workon(&proj)
            .args(["destroy", ws_dir.to_str().unwrap(), "--json"])
            .assert()
            .failure()
            .get_output()
            .clone();
        assert_kept_destroy_json(&out.stdout, ".workon.json", "edited workon.json");
        let line = single_error_line(&out.stderr);
        assert!(line.contains(".workon.json"), "{line}");
        assert!(std::fs::read_to_string(ws_dir.join(".workon.json")).unwrap().contains("\"keep\""));

        // Non-JSON edits also fail closed even though `.workon.json` fails JSON parsing.
        std::fs::write(ws_dir.join(".workon.json"), format!("{orig}\n// user note\n")).unwrap();
        let out_raw = world
            .workon(&proj)
            .args(["destroy", ws_dir.to_str().unwrap(), "--json"])
            .assert()
            .failure()
            .get_output()
            .clone();
        assert_kept_destroy_json(&out_raw.stdout, ".workon.json", "non-JSON workon.json");
        let stderr_raw = String::from_utf8_lossy(&out_raw.stderr);
        assert!(stderr_raw.contains(".workon.json") && stderr_raw.contains("untracked files"), "{stderr_raw}");
        assert!(std::fs::read_to_string(ws_dir.join(".workon.json")).unwrap().contains("// user note"));
    }
}

/// Defect 3 reproduction (env files): user-created `.env.testing` / `.env.test.local` in a repo
/// that did not generate them, and user edits to a generated tracked `.env.testing`, must be saved.
#[test]
fn destroy_saves_user_created_or_edited_generated_files() {
    // 1. Non-Laravel repo: user creates `.env.testing` and `.env.test.local` manually.
    {
        let world = World::new();
        let proj = world.project(&[("README.md", "plain repo\n")]);
        let out = world
            .workon(&proj)
            .args(["create", "--name", "userenv", "--json"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let info: serde_json::Value = serde_json::from_slice(&out).unwrap();
        let ws_id = info["ws_id"].as_str().unwrap().to_string();
        let ws_dir = PathBuf::from(info["path"].as_str().unwrap());
        std::fs::write(ws_dir.join(".env.testing"), "MY_TEST_KEY=keep\n").unwrap();
        std::fs::write(ws_dir.join(".env.test.local"), "LOCAL_KEY=keep\n").unwrap();

        let destroyed = world.workon(&proj).args(["destroy", ws_dir.to_str().unwrap(), "--json"]).output().unwrap();
        assert!(destroyed.status.success(), "{}", String::from_utf8_lossy(&destroyed.stderr));
        let report: serde_json::Value = serde_json::from_slice(&destroyed.stdout).unwrap();
        let branch = format!("workon/{ws_id}");
        assert_eq!(report["saved"], serde_json::json!([branch]), "{report}");
        assert_removed_soon(&ws_dir);
        assert_eq!(world.git(&proj, &["show", &format!("{branch}:.env.testing")]), "MY_TEST_KEY=keep\n");
        assert_eq!(world.git(&proj, &["show", &format!("{branch}:.env.test.local")]), "LOCAL_KEY=keep\n");
    }

    // 2. Laravel repo with tracked `.env.testing`: untouched is ignored; edited is saved.
    {
        let world = World::new();
        let proj = world.project(&[
            ("artisan", "#!/usr/bin/env php\n"),
            ("phpunit.xml", "<env name=\"DB_CONNECTION\" value=\"pgsql\"/>\n"),
            (".env.testing", "APP_ENV=testing\n"),
        ]);

        let clean_out = world
            .workon(&proj)
            .args(["create", "--name", "laravel-clean", "--json"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let clean_info: serde_json::Value = serde_json::from_slice(&clean_out).unwrap();
        let clean_ws = PathBuf::from(clean_info["path"].as_str().unwrap());
        let clean_destroy =
            world.workon(&proj).args(["destroy", clean_ws.to_str().unwrap(), "--json"]).output().unwrap();
        assert!(clean_destroy.status.success(), "{}", String::from_utf8_lossy(&clean_destroy.stderr));
        let clean_report: serde_json::Value = serde_json::from_slice(&clean_destroy.stdout).unwrap();
        assert_eq!(clean_report["saved"], serde_json::json!([]), "{clean_report}");
        assert_removed_soon(&clean_ws);

        let edit_out = world
            .workon(&proj)
            .args(["create", "--name", "laravel-edit", "--json"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let edit_info: serde_json::Value = serde_json::from_slice(&edit_out).unwrap();
        let edit_id = edit_info["ws_id"].as_str().unwrap().to_string();
        let edit_ws = PathBuf::from(edit_info["path"].as_str().unwrap());
        let mut content = std::fs::read_to_string(edit_ws.join(".env.testing")).unwrap();
        content.push_str("CUSTOM_VAR=from-user\n");
        std::fs::write(edit_ws.join(".env.testing"), &content).unwrap();

        let edit_destroy = world.workon(&proj).args(["destroy", edit_ws.to_str().unwrap(), "--json"]).output().unwrap();
        assert!(edit_destroy.status.success(), "{}", String::from_utf8_lossy(&edit_destroy.stderr));
        let edit_report: serde_json::Value = serde_json::from_slice(&edit_destroy.stdout).unwrap();
        let branch = format!("workon/{edit_id}");
        assert_eq!(edit_report["saved"], serde_json::json!([branch]), "{edit_report}");
        assert_removed_soon(&edit_ws);
        assert!(world.git(&proj, &["show", &format!("{branch}:.env.testing")]).contains("CUSTOM_VAR=from-user"));
    }
}

/// Defect 4 reproduction: git empty unbranched commits and zero-net-diff merge commits on detached
/// HEAD are saved by branching HEAD rather than refusing forever.
#[test]
fn destroy_saves_git_empty_and_merge_commits_on_detached_head() {
    let world = World::new();
    let proj = world.project(&[("README.md", "init\n")]);
    world.git(&proj, &["branch", "side"]);
    world.git(&proj, &["checkout", "-q", "side"]);
    world.git(&proj, &["commit", "-q", "--allow-empty", "-m", "empty side commit"]);
    world.git(&proj, &["branch", "side_with_file"]);
    world.git(&proj, &["checkout", "-q", "side_with_file"]);
    std::fs::write(proj.join("side.txt"), "from side\n").unwrap();
    world.git(&proj, &["add", "side.txt"]);
    world.git(&proj, &["commit", "-q", "-m", "side file"]);
    world.git(&proj, &["checkout", "-q", "main"]);

    // 1. Empty commit alone
    {
        let out = world
            .workon(&proj)
            .args(["create", "--name", "empty-only", "--json"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let info: serde_json::Value = serde_json::from_slice(&out).unwrap();
        let ws_id = info["ws_id"].as_str().unwrap().to_string();
        let ws_dir = PathBuf::from(info["path"].as_str().unwrap());
        world.git(&ws_dir, &["commit", "-q", "--allow-empty", "-m", "wip note"]);

        let destroyed = world.workon(&proj).args(["destroy", ws_dir.to_str().unwrap(), "--json"]).output().unwrap();
        assert!(destroyed.status.success(), "{}", String::from_utf8_lossy(&destroyed.stderr));
        let report: serde_json::Value = serde_json::from_slice(&destroyed.stdout).unwrap();
        let branch = format!("workon/{ws_id}");
        assert_eq!(report["saved"], serde_json::json!([branch]), "{report}");
        assert_removed_soon(&ws_dir);
        assert_eq!(world.git(&proj, &["log", "-1", "--format=%s", &branch]).trim(), "wip note");
    }

    // 2. Empty commit + uncommitted file
    {
        let out = world
            .workon(&proj)
            .args(["create", "--name", "empty-plus-file", "--json"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let info: serde_json::Value = serde_json::from_slice(&out).unwrap();
        let ws_id = info["ws_id"].as_str().unwrap().to_string();
        let ws_dir = PathBuf::from(info["path"].as_str().unwrap());
        world.git(&ws_dir, &["commit", "-q", "--allow-empty", "-m", "wip note 2"]);
        std::fs::write(ws_dir.join("notes.txt"), "extra\n").unwrap();

        let destroyed = world.workon(&proj).args(["destroy", ws_dir.to_str().unwrap(), "--json"]).output().unwrap();
        assert!(destroyed.status.success(), "{}", String::from_utf8_lossy(&destroyed.stderr));
        let report: serde_json::Value = serde_json::from_slice(&destroyed.stdout).unwrap();
        let branch = format!("workon/{ws_id}");
        assert_eq!(report["saved"], serde_json::json!([branch]), "{report}");
        assert_removed_soon(&ws_dir);
        assert_eq!(world.git(&proj, &["show", &format!("{branch}:notes.txt")]), "extra\n");
        assert_eq!(world.git(&proj, &["log", "-1", "--format=%s", &format!("{branch}~1")]).trim(), "wip note 2");
    }

    // 3. Zero-net-diff merge commit on detached HEAD
    {
        let out = world
            .workon(&proj)
            .args(["create", "--name", "empty-merge", "--json"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let info: serde_json::Value = serde_json::from_slice(&out).unwrap();
        let ws_id = info["ws_id"].as_str().unwrap().to_string();
        let ws_dir = PathBuf::from(info["path"].as_str().unwrap());
        world.git(&ws_dir, &["merge", "-q", "--no-ff", "side", "-m", "merge side"]);

        let destroyed = world.workon(&proj).args(["destroy", ws_dir.to_str().unwrap(), "--json"]).output().unwrap();
        assert!(destroyed.status.success(), "{}", String::from_utf8_lossy(&destroyed.stderr));
        let report: serde_json::Value = serde_json::from_slice(&destroyed.stdout).unwrap();
        let branch = format!("workon/{ws_id}");
        assert_eq!(report["saved"], serde_json::json!([branch]), "{report}");
        assert_removed_soon(&ws_dir);
        assert_eq!(world.git(&proj, &["log", "-1", "--format=%s", &branch]).trim(), "merge side");
    }

    // 4. Zero-net-diff merge commit (`-s ours`) of a branch with file changes (`diff-tree -m` finds diffs)
    {
        let out = world
            .workon(&proj)
            .args(["create", "--name", "ours-merge", "--json"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let info: serde_json::Value = serde_json::from_slice(&out).unwrap();
        let ws_id = info["ws_id"].as_str().unwrap().to_string();
        let ws_dir = PathBuf::from(info["path"].as_str().unwrap());
        world.git(&ws_dir, &["merge", "-q", "-s", "ours", "--no-ff", "side_with_file", "-m", "merge ours"]);

        let destroyed = world.workon(&proj).args(["destroy", ws_dir.to_str().unwrap(), "--json"]).output().unwrap();
        assert!(destroyed.status.success(), "{}", String::from_utf8_lossy(&destroyed.stderr));
        let report: serde_json::Value = serde_json::from_slice(&destroyed.stdout).unwrap();
        let branch = format!("workon/{ws_id}");
        assert_eq!(report["saved"], serde_json::json!([branch]), "{report}");
        assert_removed_soon(&ws_dir);
        assert_eq!(world.git(&proj, &["log", "-1", "--format=%s", &branch]).trim(), "merge ours");
    }
}

/// Defect 5 reproduction: a jj-tracked filename containing `\nUntracked paths:` without
/// following `? ` lines must not false-positive as untracked files.
#[test]
fn destroy_allows_jj_tracked_filename_containing_untracked_paths_heading() {
    let Some(repo) = JjRepo::new() else { return };
    let (ws_id, ws_dir) = jj_create_named(&repo, "heading-name", Some("main"));
    let weird = "foo\nUntracked paths:";
    std::fs::write(ws_dir.join(weird), "keep me\n").unwrap();

    let out = repo.world.workon(&repo.proj).args(["destroy", ws_dir.to_str().unwrap(), "--json"]).output().unwrap();
    assert!(
        out.status.success(),
        "false positive on filename containing newline heading: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let bookmark = format!("workon/{ws_id}");
    assert_eq!(report["saved"], serde_json::json!([bookmark]), "{report}");
    assert_removed_soon(&ws_dir);
    let list_json = jj_in(
        &repo.world,
        &repo.proj,
        &[
            "--ignore-working-copy",
            "--no-pager",
            "file",
            "list",
            "-r",
            &bookmark,
            "-T",
            r#"stringify(self.path()).escape_json() ++ "\n""#,
        ],
    );
    let paths: Vec<String> = list_json.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert!(paths.iter().any(|p| p == weird), "expected {weird:?} in {paths:?}");
    let saved_diff =
        jj_in(&repo.world, &repo.proj, &["--ignore-working-copy", "--no-pager", "show", &bookmark, "--git"]);
    assert!(saved_diff.contains("+keep me"), "{saved_diff}");
}

/// Defect 2 (fail-closed) reproduction: if the workspace state fingerprint cannot be
/// computed (e.g. `git hash-object` cannot read a `chmod 000` file, or `jj log` fails),
/// teardown refuses to delete the workspace even when the user would decline saving.
#[test]
fn destroy_keeps_workspace_when_state_cannot_be_computed() {
    use std::os::unix::fs::PermissionsExt;

    // 1. Git: unreadable file blocks `git hash-object`, keeping the workspace even on `-w` with `n`.
    {
        let world = World::new();
        let proj = world.project(&[("README.md", "hi\n")]);
        world.stubs.set(
            "zellij",
            "case \"$1\" in\n\
             --version) echo 'zellij 0.43.1' ;;\n\
             list-sessions) echo 'No active zellij sessions found.' >&2; exit 1 ;;\n\
             --new-session-with-layout) printf 'secret work\\n' > locked.txt && chmod 000 locked.txt ;;\n\
             esac",
        );
        let probe = world.path().join("perm_probe");
        std::fs::write(&probe, "x").unwrap();
        std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o000)).unwrap();
        let can_fail = std::fs::File::open(&probe).is_err();
        std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o644)).unwrap();

        if can_fail {
            let res = world.workon(&proj).arg("-w").write_stdin("n\n").output().unwrap();
            let ws_dir = world.stubs.call("zellij", "--new-session-with-layout").cwd;
            let locked = ws_dir.join("locked.txt");
            assert!(
                !res.status.success(),
                "expected failure when state cannot be computed, stderr={}",
                String::from_utf8_lossy(&res.stderr)
            );
            assert!(locked.is_file(), "locked.txt must be kept on disk");
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
    }

    // 2. jj: if `jj log` fails when computing the state id, destroy keeps the workspace.
    if let Some(bin) = jj_bin()
        && let Some(repo) = JjRepo::new()
    {
        let (_ws_id, ws_dir) = jj_create_named(&repo, "state-fail", Some("main"));
        std::fs::write(ws_dir.join("notes.txt"), "keep\n").unwrap();
        // Let `jj sparse list` and `jj status` run normally, then fail on reading `@`'s commit id.
        repo.world.stubs.set(
            "jj",
            &format!(
                "case \"$*\" in *\"self.commit_id()\"*|*\"-r @\"*) echo 'Error: cannot read working copy commit' >&2; exit 1 ;; esac\n\
                 exec '{}' \"$@\"",
                bin.display()
            ),
        );
        let res = repo
            .world
            .workon(&repo.proj)
            .args(["destroy", ws_dir.to_str().unwrap(), "--json"])
            .assert()
            .failure()
            .get_output()
            .clone();
        assert_kept_destroy_json(&res.stdout, "the workspace was kept", "state computation failure");
        assert!(ws_dir.join("notes.txt").is_file());
    }
}

fn destroy_json(world: &World, proj: &Path, ws_dir: &Path, ctx: &str) -> serde_json::Value {
    let out = world.workon(proj).args(["destroy", ws_dir.to_str().unwrap(), "--json"]).output().unwrap();
    assert!(
        out.status.success(),
        "{ctx}: destroy failed stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_removed_soon(ws_dir);
    serde_json::from_slice(&out.stdout).expect("destroy --json")
}

/// Round 3 Finding 1 (jj): in a non-colocated jj workspace with `auto-track = "all()"`,
/// `.workon.json` in `base..@` must not mask `@-` when `@` reverts a file added in `@-`.
#[test]
fn finding_1_jj_unmodified_workon_json_does_not_mask_reverted_commit() {
    let Some(bin) = jj_bin() else { return };
    let (world, proj) = non_colocated_jj_world(&bin);
    let info = create_json(&world, &proj, "f1-jj");
    let (ws_id, ws_dir) = (info["ws_id"].as_str().unwrap(), PathBuf::from(info["path"].as_str().unwrap()));

    std::fs::write(ws_dir.join("foo.txt"), "step 1 work\n").unwrap();
    jj_in(&world, &ws_dir, &["commit", "-m", "step 1"]);
    std::fs::remove_file(ws_dir.join("foo.txt")).unwrap();
    jj_in(&world, &ws_dir, &["status"]);

    let bookmark = format!("workon/{ws_id}");
    let report = destroy_json(&world, &proj, &ws_dir, "finding 1 jj");
    assert_eq!(report["saved"], serde_json::json!([bookmark]), "{report}");
    let log = jj_in(
        &world,
        &proj,
        &[
            "--ignore-working-copy",
            "--no-pager",
            "log",
            "--no-graph",
            "-r",
            &format!("ancestors({bookmark})"),
            "-T",
            "description.first_line() ++ \"\\n\"",
        ],
    );
    assert!(log.lines().any(|l| l == "step 1"), "lost step 1 commit: {log}");
    assert_eq!(
        jj_in(
            &world,
            &proj,
            &["--ignore-working-copy", "--no-pager", "file", "show", "foo.txt", "-r", &format!("{bookmark}-")]
        ),
        "step 1 work\n"
    );
}

/// Round 3 Finding 1 (git): committing unmodified generated `.env.testing` must not
/// mask a subsequent empty commit on detached HEAD.
#[test]
fn finding_1_git_unmodified_env_testing_does_not_mask_empty_commit() {
    let world = World::new();
    let proj = world.project(&[
        ("artisan", "#!/usr/bin/env php\n"),
        ("phpunit.xml", "<env name=\"DB_CONNECTION\" value=\"pgsql\"/>\n"),
        (".env.testing", "APP_ENV=testing\n"),
    ]);
    let info = create_json(&world, &proj, "f1-git");
    let (ws_id, ws_dir) = (info["ws_id"].as_str().unwrap(), PathBuf::from(info["path"].as_str().unwrap()));

    world.git(&ws_dir, &["commit", "-q", "-a", "-m", "temp"]);
    world.git(&ws_dir, &["commit", "-q", "--allow-empty", "-m", "wip note"]);

    let branch = format!("workon/{ws_id}");
    let report = destroy_json(&world, &proj, &ws_dir, "finding 1 git");
    assert_eq!(report["saved"], serde_json::json!([branch]), "{report}");
    assert_eq!(world.git(&proj, &["log", "-1", "--format=%s", &branch]).trim(), "wip note");
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TableBackend {
    Git,
    JjColocated,
    JjNotColocated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TableCase {
    EmptyCommit,
    RevertedCommit,
    Merge,
    GeneratedFileCommitted,
    GeneratedFileEdited,
    UntrackedFile,
}

fn setup_table_repo(backend: TableBackend, case: TableCase) -> Option<(World, PathBuf, String, PathBuf)> {
    let needs_laravel = matches!(case, TableCase::GeneratedFileCommitted | TableCase::GeneratedFileEdited);
    let needs_side = matches!(case, TableCase::Merge);
    let mut seed = vec![("README.md", "base\n"), (".gitignore", "*.ignored\n")];
    if needs_laravel {
        seed.extend([
            ("artisan", "#!/usr/bin/env php\n"),
            ("phpunit.xml", "<env name=\"DB_CONNECTION\" value=\"pgsql\"/>\n"),
            (".env.testing", "APP_ENV=testing\n"),
        ]);
    }
    let (world, proj) = if backend == TableBackend::JjNotColocated {
        non_colocated_jj_world_with(&jj_bin()?, &seed, needs_side)
    } else {
        let world = World::new();
        let proj = world.project(&seed);
        if needs_side {
            world.git(&proj, &["checkout", "-q", "-b", "side"]);
            std::fs::write(proj.join("side.txt"), "from side\n").unwrap();
            world.git(&proj, &["add", "side.txt"]);
            world.git(&proj, &["commit", "-q", "-m", "side"]);
            world.git(&proj, &["checkout", "-q", "main"]);
            world.git(&proj, &["push", "-q", "origin", "side"]);
        }
        if backend == TableBackend::JjColocated {
            let bin = jj_bin()?;
            world.stubs.set("jj", &format!("exec '{}' \"$@\"", bin.display()));
            jj_in(&world, &proj, &["git", "init", "--colocate"]);
            jj_in(&world, &proj, &["bookmark", "track", "main@origin"]);
            if needs_side {
                jj_in(&world, &proj, &["bookmark", "track", "side@origin"]);
            }
        }
        (world, proj)
    };
    let info = create_json(&world, &proj, "tbl");
    Some((world, proj, info["ws_id"].as_str().unwrap().into(), PathBuf::from(info["path"].as_str().unwrap())))
}

fn apply_table_case(world: &World, ws_dir: &Path, backend: TableBackend, clean: bool, case: TableCase) {
    let is_jj = backend != TableBackend::Git;
    if backend == TableBackend::JjNotColocated
        && matches!(case, TableCase::EmptyCommit | TableCase::RevertedCommit | TableCase::Merge)
    {
        jj_in(world, ws_dir, &["commit", "-m", "setup-meta"]);
        jj_in(world, ws_dir, &["bookmark", "set", "setup-meta", "-r", "@-"]);
    }
    match (is_jj, case) {
        (false, TableCase::EmptyCommit) => {
            if clean {
                world.git(ws_dir, &["checkout", "-q", "-b", "saved-empty"]);
            }
            world.git(ws_dir, &["commit", "-q", "--allow-empty", "-m", "empty wip"]);
        }
        (true, TableCase::EmptyCommit) => {
            jj_in(world, ws_dir, &["commit", "-m", "empty wip"]);
            if clean {
                jj_in(world, ws_dir, &["bookmark", "set", "saved-empty", "-r", "@-"]);
            }
        }
        (false, TableCase::RevertedCommit) => {
            if clean {
                world.git(ws_dir, &["checkout", "-q", "-b", "saved-rev"]);
            }
            std::fs::write(ws_dir.join("rev.txt"), "v1\n").unwrap();
            world.git(ws_dir, &["add", "rev.txt"]);
            world.git(ws_dir, &["commit", "-q", "-m", "add rev"]);
            world.git(ws_dir, &["rm", "-q", "rev.txt"]);
            world.git(ws_dir, &["commit", "-q", "-m", "revert rev"]);
        }
        (true, TableCase::RevertedCommit) => {
            std::fs::write(ws_dir.join("rev.txt"), "v1\n").unwrap();
            jj_in(world, ws_dir, &["commit", "-m", "add rev"]);
            std::fs::remove_file(ws_dir.join("rev.txt")).unwrap();
            jj_in(world, ws_dir, &["commit", "-m", "revert rev"]);
            if clean {
                jj_in(world, ws_dir, &["bookmark", "set", "saved-rev", "-r", "@-"]);
            }
        }
        (false, TableCase::Merge) => {
            if clean {
                world.git(ws_dir, &["checkout", "-q", "-b", "saved-merge"]);
            }
            world.git(ws_dir, &["merge", "-q", "-s", "ours", "--no-ff", "side", "-m", "merge side"]);
        }
        (true, TableCase::Merge) => {
            jj_in(world, ws_dir, &["new", "@", "side", "-m", "merge side"]);
            jj_in(world, ws_dir, &["new"]);
            if clean {
                jj_in(world, ws_dir, &["bookmark", "set", "saved-merge", "-r", "@-"]);
            }
        }
        (false, TableCase::GeneratedFileCommitted) => {
            if clean {
                world.git(ws_dir, &["checkout", "-q", "-b", "saved-gen"]);
            }
            world.git(ws_dir, &["commit", "-q", "-a", "-m", "commit gen"]);
        }
        (true, TableCase::GeneratedFileCommitted) => {
            jj_in(world, ws_dir, &["commit", "-m", "commit gen"]);
            if clean {
                jj_in(world, ws_dir, &["bookmark", "set", "saved-gen", "-r", "@-"]);
            }
        }
        (_, TableCase::GeneratedFileEdited) if !clean => {
            let p = ws_dir.join(".env.testing");
            std::fs::write(&p, format!("{}USER_EDIT=1\n", std::fs::read_to_string(&p).unwrap())).unwrap();
        }
        (_, TableCase::GeneratedFileEdited) => {}
        (_, TableCase::UntrackedFile) => {
            let name = if clean { "scratch.ignored" } else { "untracked.txt" };
            std::fs::write(ws_dir.join(name), "payload\n").unwrap();
        }
    }
}

fn verify_table_saved(world: &World, proj: &Path, backend: TableBackend, saved: &str, case: TableCase, ctx: &str) {
    let is_jj = backend != TableBackend::Git;
    let summary = if is_jj {
        jj_in(
            world,
            proj,
            &[
                "--ignore-working-copy",
                "--no-pager",
                "log",
                "--no-graph",
                "-r",
                saved,
                "-T",
                "description.first_line()",
            ],
        )
    } else {
        world.git(proj, &["log", "-1", "--format=%s", saved])
    };
    let show = |rel: &str, rev: &str| {
        if is_jj {
            jj_in(world, proj, &["--ignore-working-copy", "--no-pager", "file", "show", rel, "-r", rev])
        } else {
            world.git(proj, &["show", &format!("{rev}:{rel}")])
        }
    };
    match case {
        TableCase::EmptyCommit => assert_eq!(summary.trim(), "empty wip", "{ctx}"),
        TableCase::RevertedCommit => {
            assert_eq!(summary.trim(), "revert rev", "{ctx}");
            let parent = if is_jj { format!("{saved}-") } else { format!("{saved}~1") };
            assert_eq!(show("rev.txt", &parent), "v1\n", "{ctx}");
        }
        TableCase::Merge => assert_eq!(summary.trim(), "merge side", "{ctx}"),
        TableCase::GeneratedFileCommitted => assert_eq!(summary.trim(), "commit gen", "{ctx}"),
        TableCase::GeneratedFileEdited => assert!(show(".env.testing", saved).contains("USER_EDIT=1"), "{ctx}"),
        TableCase::UntrackedFile => assert_eq!(show("untracked.txt", saved), "payload\n", "{ctx}"),
    }
}

/// Clean or unsaved x (git, jj colocated, jj not colocated) x (empty commit,
/// reverted commit, merge, generated file committed, generated file edited, untracked file).
/// One test per backend and cleanliness, so they run side by side.
fn destroy_table(backend: TableBackend, clean: bool) {
    let cases = [
        TableCase::EmptyCommit,
        TableCase::RevertedCommit,
        TableCase::Merge,
        TableCase::GeneratedFileCommitted,
        TableCase::GeneratedFileEdited,
        TableCase::UntrackedFile,
    ];
    for case in cases {
        let ctx = format!("{}/{backend:?}/{case:?}", if clean { "Clean" } else { "Unsaved" });
        let Some((world, proj, ws_id, ws_dir)) = setup_table_repo(backend, case) else { continue };
        apply_table_case(&world, &ws_dir, backend, clean, case);
        let report = destroy_json(&world, &proj, &ws_dir, &ctx);
        if clean {
            assert_eq!(report["saved"], serde_json::json!([]), "{ctx}: {report}");
        } else {
            let expected = format!("workon/{ws_id}");
            assert_eq!(report["saved"], serde_json::json!([expected]), "{ctx}: {report}");
            verify_table_saved(&world, &proj, backend, &expected, case, &ctx);
        }
    }
}

macro_rules! destroy_table_tests {
    ($($name:ident: $backend:ident $clean:literal,)*) => {
        $(
            #[test]
            fn $name() {
                destroy_table(TableBackend::$backend, $clean);
            }
        )*
    };
}

destroy_table_tests! {
    destroy_table_git_clean: Git true,
    destroy_table_git_unsaved: Git false,
    destroy_table_jj_colocated_clean: JjColocated true,
    destroy_table_jj_colocated_unsaved: JjColocated false,
    destroy_table_jj_not_colocated_clean: JjNotColocated true,
    destroy_table_jj_not_colocated_unsaved: JjNotColocated false,
}

/// Described empty `@` and undescribed merge `@` in jj must both be treated as unsaved.
#[test]
fn destroy_saves_jj_described_empty_wc_and_undescribed_merge_wc() {
    let Some(repo) = JjRepo::new() else { return };
    let side_dir = repo.world.worktrees().join("side-prep");
    repo.add(&side_dir, "side-prep");
    std::fs::write(side_dir.join("side.txt"), "side\n").unwrap();
    jj_in(&repo.world, &side_dir, &["commit", "-m", "side"]);
    jj_in(&repo.world, &repo.proj, &["bookmark", "set", "side", "-r", "\"side-prep\"@-"]);

    let (ws_id1, ws_dir1) = jj_create_named(&repo, "desc-empty", Some("main"));
    jj_in(&repo.world, &ws_dir1, &["describe", "-m", "wip note"]);
    let bm1 = format!("workon/{ws_id1}");
    assert_eq!(destroy_json(&repo.world, &repo.proj, &ws_dir1, "desc empty")["saved"], serde_json::json!([bm1]));
    let desc = jj_in(
        &repo.world,
        &repo.proj,
        &["--ignore-working-copy", "--no-pager", "log", "--no-graph", "-r", &bm1, "-T", "description.first_line()"],
    );
    assert_eq!(desc.trim(), "wip note");

    let (ws_id2, ws_dir2) = jj_create_named(&repo, "undesc-merge", Some("main"));
    jj_in(&repo.world, &ws_dir2, &["new", "@", "side"]);
    let bm2 = format!("workon/{ws_id2}");
    assert_eq!(destroy_json(&repo.world, &repo.proj, &ws_dir2, "undesc merge")["saved"], serde_json::json!([bm2]));
    assert_eq!(
        jj_in(
            &repo.world,
            &repo.proj,
            &["--ignore-working-copy", "--no-pager", "file", "show", "side.txt", "-r", &bm2]
        ),
        "side\n"
    );
}

/// Round 3 Finding 2: git teardown handles a tracked file replaced by a directory
/// and an unmerged `DU` conflict without failing in `workspace_state`.
#[test]
fn destroy_handles_git_file_replaced_by_dir_and_du_conflict() {
    let world = World::new();
    let proj = world.project(&[("README.md", "base\n")]);
    world.git(&proj, &["checkout", "-q", "-b", "side"]);
    std::fs::write(proj.join("README.md"), "side edit\n").unwrap();
    world.git(&proj, &["commit", "-q", "-am", "side"]);
    world.git(&proj, &["checkout", "-q", "main"]);

    let c1 = create_json(&world, &proj, "dir-replace");
    let ws1 = PathBuf::from(c1["path"].as_str().unwrap());
    std::fs::remove_file(ws1.join("README.md")).unwrap();
    std::fs::create_dir(ws1.join("README.md")).unwrap();
    std::fs::write(ws1.join("README.md/a"), "inside\n").unwrap();
    let br1 = format!("workon/{}", c1["ws_id"].as_str().unwrap());
    assert_eq!(destroy_json(&world, &proj, &ws1, "dir replace")["saved"], serde_json::json!([br1]));
    assert_eq!(world.git(&proj, &["show", &format!("{br1}:README.md/a")]), "inside\n");

    let c2 = create_json(&world, &proj, "du-conflict");
    let ws2 = PathBuf::from(c2["path"].as_str().unwrap());
    world.git(&ws2, &["rm", "-q", "README.md"]);
    world.git(&ws2, &["commit", "-q", "-m", "delete readme"]);
    let merge = Command::new("/usr/bin/git")
        .args(["merge", "side"])
        .current_dir(&ws2)
        .env("HOME", world.home())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(!merge.status.success(), "expected merge conflict");
    assert!(world.git(&ws2, &["status", "--porcelain=v1"]).contains("DU README.md"));
    let br2 = format!("workon/{}", c2["ws_id"].as_str().unwrap());
    assert_eq!(destroy_json(&world, &proj, &ws2, "du conflict")["saved"], serde_json::json!([br2]));
}

fn setup_backend_repo(backend: TableBackend) -> Option<(World, PathBuf, String, PathBuf)> {
    setup_table_repo(backend, TableCase::UntrackedFile)
}

fn show_file_in_rev(world: &World, proj: &Path, backend: TableBackend, rev: &str, rel: &str) -> String {
    if backend == TableBackend::Git {
        world.git(proj, &["show", &format!("{rev}:{rel}")])
    } else {
        jj_in(world, proj, &["--ignore-working-copy", "--no-pager", "file", "show", rel, "-r", rev])
    }
}

/// Finding 1 across git, jj colocated, and jj not colocated: a missing
/// `.workon.json` must never skip unsaved-work detection.
#[test]
fn destroy_finding_1_missing_workon_json_still_checks_and_saves() {
    for backend in [TableBackend::Git, TableBackend::JjColocated, TableBackend::JjNotColocated] {
        // 1. Clean workspace without .workon.json still destroys cleanly.
        let Some((world, proj, _ws_id, ws_dir)) = setup_backend_repo(backend) else { continue };
        let meta = ws_dir.join(".workon.json");
        if meta.exists() {
            std::fs::remove_file(&meta).unwrap();
        }
        let clean = destroy_json(&world, &proj, &ws_dir, &format!("f1-clean-{backend:?}"));
        assert_eq!(clean["saved"], serde_json::json!([]), "{backend:?}: {clean}");

        // 2. Edited tracked file after removing .workon.json must be saved.
        let Some((world, proj, ws_id, ws_dir)) = setup_backend_repo(backend) else { continue };
        if ws_dir.join(".workon.json").exists() {
            std::fs::remove_file(ws_dir.join(".workon.json")).unwrap();
        }
        std::fs::write(ws_dir.join("README.md"), "edited without meta\n").unwrap();
        let edited = destroy_json(&world, &proj, &ws_dir, &format!("f1-edit-{backend:?}"));
        let expected = format!("workon/{ws_id}");
        assert_eq!(edited["saved"], serde_json::json!([expected]), "{backend:?}: {edited}");
        assert_eq!(show_file_in_rev(&world, &proj, backend, &expected, "README.md"), "edited without meta\n");
    }

    // 3. Git: `git clean -fdx` removes `.workon.json`, leaving committed work.
    {
        let Some((world, proj, ws_id, ws_dir)) = setup_backend_repo(TableBackend::Git) else { return };
        std::fs::write(ws_dir.join("work.txt"), "committed before clean\n").unwrap();
        world.git(&ws_dir, &["add", "work.txt"]);
        world.git(&ws_dir, &["commit", "-q", "-m", "important commit"]);
        world.git(&ws_dir, &["clean", "-fdx", "-q"]);
        assert!(!ws_dir.join(".workon.json").exists());
        let report = destroy_json(&world, &proj, &ws_dir, "f1-git-clean-fdx");
        let branch = format!("workon/{ws_id}");
        assert_eq!(report["saved"], serde_json::json!([branch]), "{report}");
        assert_eq!(world.git(&proj, &["show", &format!("{branch}:work.txt")]), "committed before clean\n");
    }

    // 4. JJ non-colocated: routine `jj new main` removes tracked `.workon.json`.
    if let Some(bin) = jj_bin() {
        let (world, proj) = non_colocated_jj_world(&bin);
        let info = create_json(&world, &proj, "f1-jjnc-newmain");
        let (ws_id, ws_dir) = (info["ws_id"].as_str().unwrap(), PathBuf::from(info["path"].as_str().unwrap()));
        jj_in(&world, &ws_dir, &["new", "main"]);
        assert!(!ws_dir.join(".workon.json").exists());
        std::fs::write(ws_dir.join("after_new.txt"), "must keep\n").unwrap();
        let report = destroy_json(&world, &proj, &ws_dir, "f1-jjnc-newmain");
        let bookmark = format!("workon/{ws_id}");
        assert_eq!(report["saved"], serde_json::json!([bookmark]), "{report}");
        assert_eq!(
            jj_in(
                &world,
                &proj,
                &["--ignore-working-copy", "--no-pager", "file", "show", "after_new.txt", "-r", &bookmark]
            ),
            "must keep\n"
        );
    }
}

fn setup_no_main_repo(backend: TableBackend) -> Option<(World, PathBuf, String, PathBuf)> {
    match backend {
        TableBackend::Git => {
            let (world, proj, ws_id, ws_dir) = setup_backend_repo(TableBackend::Git)?;
            // Migrate the repo off `main` after workspace creation so `detect_trunk` cannot find `main`.
            world.git(&proj, &["branch", "-m", "main", "trunk"]);
            let head_sha = world.git(&proj, &["rev-parse", "trunk"]);
            world.git(&proj, &["update-ref", "refs/remotes/origin/trunk", head_sha.trim()]);
            world.git(&proj, &["update-ref", "-d", "refs/remotes/origin/main"]);
            Some((world, proj, ws_id, ws_dir))
        }
        TableBackend::JjColocated => {
            let bin = jj_bin()?;
            let world = World::new();
            world.stubs.set("jj", &format!("exec '{}' \"$@\"", bin.display()));
            let proj = world.path().join("proj");
            std::fs::create_dir_all(&proj).unwrap();
            world.git(&proj, &["init", "-q", "-b", "trunk"]);
            std::fs::write(proj.join("README.md"), "base\n").unwrap();
            world.git(&proj, &["add", "README.md"]);
            world.git(&proj, &["commit", "-q", "-m", "init"]);
            jj_in(&world, &proj, &["git", "init", "--colocate"]);
            jj_in(&world, &proj, &["bookmark", "delete", "trunk"]);
            let out = world
                .workon(&proj)
                .args(["create", "--name", "nomain", "--base", "default@-", "--json"])
                .assert()
                .success()
                .get_output()
                .stdout
                .clone();
            let info: serde_json::Value = serde_json::from_slice(&out).unwrap();
            Some((world, proj, info["ws_id"].as_str().unwrap().into(), PathBuf::from(info["path"].as_str().unwrap())))
        }
        TableBackend::JjNotColocated => {
            let bin = jj_bin()?;
            let world = World::new();
            world.stubs.set("jj", &format!("exec '{}' \"$@\"", bin.display()));
            let proj = world.path().join("proj");
            std::fs::create_dir_all(&proj).unwrap();
            jj_in(&world, &proj, &["git", "init"]);
            std::fs::write(proj.join("README.md"), "base\n").unwrap();
            jj_in(&world, &proj, &["commit", "-m", "init"]);
            let out = world
                .workon(&proj)
                .args(["create", "--name", "nomain", "--base", "default@-", "--json"])
                .assert()
                .success()
                .get_output()
                .stdout
                .clone();
            let info: serde_json::Value = serde_json::from_slice(&out).unwrap();
            Some((world, proj, info["ws_id"].as_str().unwrap().into(), PathBuf::from(info["path"].as_str().unwrap())))
        }
    }
}

/// Finding 2 across git, jj colocated, and jj not colocated: an unreadable
/// `.workon.json` (chmod 000), a folder `.workon.json`, or a symlink
/// `.workon.json` only means `base` is not known — VCS checks still run,
/// ignored entries stay ignored, and unignored work is saved (or refused if
/// unreadable by the VCS itself).
#[test]
fn destroy_finding_2_unreadable_folder_or_symlink_meta_still_checks_vcs() {
    use std::os::unix::fs::PermissionsExt;

    for backend in [TableBackend::Git, TableBackend::JjColocated, TableBackend::JjNotColocated] {
        for kind in ["chmod000", "folder", "symlink"] {
            let Some((world, proj, ws_id, ws_dir)) = setup_no_main_repo(backend) else { continue };
            std::fs::write(ws_dir.join("work.txt"), "keep me\n").unwrap();
            let meta = ws_dir.join(".workon.json");
            match kind {
                "chmod000" => {
                    std::fs::set_permissions(&meta, std::fs::Permissions::from_mode(0o000)).unwrap();
                }
                "folder" => {
                    if meta.exists() {
                        std::fs::remove_file(&meta).unwrap();
                    }
                    std::fs::create_dir(&meta).unwrap();
                    std::fs::write(meta.join("secret.txt"), "hidden\n").unwrap();
                }
                "symlink" => {
                    if meta.exists() {
                        std::fs::remove_file(&meta).unwrap();
                    }
                    std::os::unix::fs::symlink("/etc/hosts", &meta).unwrap();
                }
                _ => unreachable!(),
            }

            let ctx = format!("f2-{backend:?}-{kind}");
            let report = destroy_json(&world, &proj, &ws_dir, &ctx);
            let saved_name = format!("workon/{ws_id}");
            assert_eq!(report["saved"], serde_json::json!([saved_name]), "{ctx}: {report}");
            assert_eq!(show_file_in_rev(&world, &proj, backend, &saved_name, "work.txt"), "keep me\n", "{ctx}");
        }
    }
}

/// Finding 4 across git, jj colocated, and jj not colocated: `workon destroy .`
/// from inside the workspace resolves `.` to its real absolute path, saves
/// unsaved work if any, and removes the workspace directory.
#[test]
fn destroy_finding_4_dot_from_inside_workspace() {
    for backend in [TableBackend::Git, TableBackend::JjColocated, TableBackend::JjNotColocated] {
        // 1. Clean workspace destroyed via `.`
        let Some((world, _proj, _ws_id, ws_dir)) = setup_backend_repo(backend) else { continue };
        let out = world.workon(&ws_dir).args(["destroy", ".", "--json"]).output().unwrap();
        assert!(
            out.status.success(),
            "clean destroy . ({backend:?}): stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("destroy --json");
        assert_eq!(report["saved"], serde_json::json!([]), "{backend:?}: {report}");
        assert_removed_soon(&ws_dir);

        // 2. Dirty workspace destroyed via `.`
        let Some((world, proj, ws_id, ws_dir)) = setup_backend_repo(backend) else { continue };
        std::fs::write(ws_dir.join("work.txt"), "from dot\n").unwrap();
        let out = world.workon(&ws_dir).args(["destroy", ".", "--json"]).output().unwrap();
        assert!(
            out.status.success(),
            "dirty destroy . ({backend:?}): stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("destroy --json");
        let saved_name = format!("workon/{ws_id}");
        assert_eq!(report["saved"], serde_json::json!([saved_name]), "{backend:?}: {report}");
        assert_removed_soon(&ws_dir);
        assert_eq!(show_file_in_rev(&world, &proj, backend, &saved_name, "work.txt"), "from dot\n");
    }
}

/// Proof that forgetting a jj workspace never drops committed work in jj,
/// orphaned or not: commit, `jj new main`, destroy, then find the commit in
/// `jj log -r 'all()'`.
#[test]
fn destroy_jj_forgetting_keeps_all_commits_in_repo_log() {
    for backend in [TableBackend::JjColocated, TableBackend::JjNotColocated] {
        let Some((world, proj, _ws_id, ws_dir)) = setup_backend_repo(backend) else { continue };
        std::fs::write(ws_dir.join("secret.txt"), "must not lose\n").unwrap();
        jj_in(&world, &ws_dir, &["commit", "-m", "c1 secret"]);
        jj_in(&world, &ws_dir, &["describe", "-m", "c2 orphan"]);
        std::fs::write(ws_dir.join("secret2.txt"), "also kept\n").unwrap();
        jj_in(&world, &ws_dir, &["new", "main"]);

        let report = destroy_json(&world, &proj, &ws_dir, &format!("jj-proof-{backend:?}"));
        assert_eq!(report["saved"], serde_json::json!([]), "{backend:?}: {report}");

        let all_log = jj_in(
            &world,
            &proj,
            &[
                "--ignore-working-copy",
                "--no-pager",
                "log",
                "--no-graph",
                "-r",
                "all()",
                "-T",
                "description.first_line() ++ \"\\n\"",
            ],
        );
        assert!(all_log.lines().any(|l| l == "c1 secret"), "{backend:?}: {all_log}");
        assert!(all_log.lines().any(|l| l == "c2 orphan"), "{backend:?}: {all_log}");
        assert_eq!(
            jj_in(
                &world,
                &proj,
                &[
                    "--ignore-working-copy",
                    "--no-pager",
                    "file",
                    "show",
                    "secret.txt",
                    "-r",
                    "description(substring:\"c1 secret\")"
                ]
            ),
            "must not lose\n"
        );
        assert_eq!(
            jj_in(
                &world,
                &proj,
                &[
                    "--ignore-working-copy",
                    "--no-pager",
                    "file",
                    "show",
                    "secret2.txt",
                    "-r",
                    "description(substring:\"c2 orphan\")"
                ]
            ),
            "also kept\n"
        );
    }
}

#[derive(Clone, Debug)]
enum HistoryAction {
    Edit { slot: u8, ignored: bool },
    Delete { slot: u8 },
    Commit { empty: bool },
    New,
    Reset { hard: bool },
    Tag { slot: u8 },
    Branch { slot: u8, delete: bool },
    DropMeta,
}

fn history_action_strategy() -> impl proptest::strategy::Strategy<Value = HistoryAction> {
    use proptest::prelude::*;
    prop_oneof![
        (0u8..3, any::<bool>()).prop_map(|(slot, ignored)| HistoryAction::Edit { slot, ignored }),
        (0u8..3).prop_map(|slot| HistoryAction::Delete { slot }),
        any::<bool>().prop_map(|empty| HistoryAction::Commit { empty }),
        Just(HistoryAction::New),
        any::<bool>().prop_map(|hard| HistoryAction::Reset { hard }),
        (0u8..2).prop_map(|slot| HistoryAction::Tag { slot }),
        (0u8..2, any::<bool>()).prop_map(|(slot, delete)| HistoryAction::Branch { slot, delete }),
        Just(HistoryAction::DropMeta),
    ]
}

fn git_repo_contains_token(world: &World, proj: &Path, token: &str) -> bool {
    let commits = world.git(proj, &["rev-list", "--branches", "--tags", "--remotes"]);
    for cid in commits.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let out = Command::new("/usr/bin/git")
            .args(["grep", "-F", "-q", token, cid])
            .current_dir(proj)
            .env("HOME", world.home())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()
            .unwrap();
        if out.success() {
            return true;
        }
    }
    false
}

fn jj_repo_contains_token(world: &World, proj: &Path, token: &str) -> bool {
    let diffs =
        jj_in(world, proj, &["--ignore-working-copy", "--no-pager", "log", "--no-graph", "-r", "all()", "-p", "--git"]);
    diffs.contains(token)
}

fn collect_git_reflog_tokens(world: &World, ws_dir: &Path, expected: &mut Vec<String>) {
    let shas = world.git(ws_dir, &["reflog", "show", "--format=%H", "HEAD"]);
    for sha in shas.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let tree = world.git(ws_dir, &["ls-tree", "-r", "--name-only", sha]);
        for name in tree.lines().map(str::trim).filter(|n| n.starts_with("work_")) {
            let content = world.git(ws_dir, &["show", &format!("{sha}:{name}")]);
            if !content.trim().is_empty() {
                expected.push(content.trim().to_string());
            }
        }
    }
}

/// Every commit but the workspace's own `@`. What `@` holds is only as new as
/// the last jj command: a file rewritten or removed since then replaces it at
/// the next one, and the files on disk are what must survive.
fn collect_jj_commit_tokens(world: &World, proj: &Path, ws_dir: &Path, expected: &mut Vec<String>) {
    let cids = jj_in(
        world,
        ws_dir,
        &["--ignore-working-copy", "--no-pager", "log", "--no-graph", "-r", "all() ~ @", "-T", "commit_id ++ \"\\n\""],
    );
    for cid in cids.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let files = jj_in(world, proj, &["--ignore-working-copy", "--no-pager", "file", "list", "-r", cid]);
        for name in files.lines().map(str::trim).filter(|n| n.starts_with("work_")) {
            let content = jj_in(world, proj, &["--ignore-working-copy", "--no-pager", "file", "show", name, "-r", cid]);
            if !content.trim().is_empty() {
                expected.push(content.trim().to_string());
            }
        }
    }
}

/// Git commands whose refusals the history ignores: nothing to reset, no such
/// branch.
fn git_quietly(world: &World, dir: &Path, args: &[&str]) {
    let _ = Command::new("/usr/bin/git")
        .args(args)
        .current_dir(dir)
        .env("HOME", world.home())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

fn apply_git_history_action(world: &World, ws_dir: &Path, step: usize, action: &HistoryAction) {
    let git = |args: &[&str]| git_quietly(world, ws_dir, args);
    let message = format!("step {step}");
    match action {
        HistoryAction::Commit { empty: true } => git(&["commit", "-q", "--allow-empty", "-m", &message]),
        HistoryAction::Commit { empty: false } => {
            git(&["add", "-A"]);
            git(&["commit", "-q", "-m", &message]);
        }
        HistoryAction::New => git(&["checkout", "-q", "--detach", "origin/main"]),
        HistoryAction::Reset { hard } => git(&["reset", "-q", if *hard { "--hard" } else { "--soft" }, "HEAD~1"]),
        HistoryAction::Tag { slot } => git(&["tag", "-f", &format!("tag_{slot}")]),
        HistoryAction::Branch { slot, delete: true } => git(&["branch", "-D", &format!("br_{slot}")]),
        HistoryAction::Branch { slot, delete: false } => git(&["checkout", "-q", "-B", &format!("br_{slot}")]),
        HistoryAction::Edit { .. } | HistoryAction::Delete { .. } | HistoryAction::DropMeta => {}
    }
}

fn apply_jj_history_action(world: &World, ws_dir: &Path, step: usize, action: &HistoryAction) {
    let jj = |args: &[&str]| {
        jj_in(world, ws_dir, args);
    };
    let message = format!("step {step}");
    match action {
        HistoryAction::Commit { empty: true } => {
            jj(&["describe", "-m", &message]);
            jj(&["new"]);
        }
        HistoryAction::Commit { empty: false } => jj(&["commit", "-m", &message]),
        HistoryAction::New | HistoryAction::Reset { .. } => jj(&["new", "main"]),
        HistoryAction::Branch { slot, delete: true } => {
            // Deleting a bookmark that was never set fails; that is fine.
            let _ = Command::new(jj_bin().unwrap())
                .args(["bookmark", "delete", &format!("br_{slot}")])
                .current_dir(ws_dir)
                .env("HOME", world.home())
                .env("XDG_CONFIG_HOME", world.home().join(".config"))
                .env_remove("JJ_CONFIG")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
        // jj refuses to move a bookmark sideways (set, `new main`, set again)
        // without the flag; this is the `checkout -B` of the Git side.
        HistoryAction::Branch { slot, delete: false } => {
            jj(&["bookmark", "set", "--allow-backwards", &format!("br_{slot}"), "-r", "@"]);
        }
        HistoryAction::Tag { .. }
        | HistoryAction::Edit { .. }
        | HistoryAction::Delete { .. }
        | HistoryAction::DropMeta => {}
    }
}

fn apply_history_action(world: &World, backend: TableBackend, ws_dir: &Path, step: usize, action: &HistoryAction) {
    match action {
        HistoryAction::Edit { slot, ignored } => {
            let name = if *ignored { format!("scratch_{slot}.ignored") } else { format!("work_{slot}.txt") };
            std::fs::write(ws_dir.join(name), format!("token-{step}-{slot}\n")).unwrap();
        }
        HistoryAction::Delete { slot } => {
            let _ = std::fs::remove_file(ws_dir.join(format!("work_{slot}.txt")));
        }
        HistoryAction::DropMeta => {
            let _ = std::fs::remove_file(ws_dir.join(".workon.json"));
        }
        _ if backend == TableBackend::Git => apply_git_history_action(world, ws_dir, step, action),
        _ => apply_jj_history_action(world, ws_dir, step, action),
    }
}

fn check_destroy_keeps_history(
    backend_idx: usize,
    actions: &[HistoryAction],
) -> Result<(), proptest::test_runner::TestCaseError> {
    let backend = match backend_idx {
        0 => TableBackend::Git,
        1 => TableBackend::JjColocated,
        _ => TableBackend::JjNotColocated,
    };
    let Some((world, proj, _ws_id, ws_dir)) = setup_backend_repo(backend) else {
        return Ok(());
    };
    for (step, action) in actions.iter().enumerate() {
        apply_history_action(&world, backend, &ws_dir, step, action);
    }

    let mut expected_tokens = Vec::new();
    for slot in 0u8..3 {
        let p = ws_dir.join(format!("work_{slot}.txt"));
        if p.is_file() {
            expected_tokens.push(std::fs::read_to_string(p).unwrap().trim().to_string());
        }
    }
    if backend == TableBackend::Git {
        collect_git_reflog_tokens(&world, &ws_dir, &mut expected_tokens);
    } else {
        collect_jj_commit_tokens(&world, &proj, &ws_dir, &mut expected_tokens);
    }
    expected_tokens.sort();
    expected_tokens.dedup();

    let out = world.workon(&proj).args(["destroy", ws_dir.to_str().unwrap(), "--json"]).output().unwrap();
    if !out.status.success() {
        proptest::prop_assert!(ws_dir.is_dir(), "refused destroy must keep workspace");
    } else {
        assert_removed_soon(&ws_dir);
        for token in &expected_tokens {
            let found = if backend == TableBackend::Git {
                git_repo_contains_token(&world, &proj, token)
            } else {
                jj_repo_contains_token(&world, &proj, token)
            };
            proptest::prop_assert!(found, "{backend:?}: lost token {token:?} across {actions:?}");
        }
    }
    Ok(())
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig {
        cases: 30,
        failure_persistence: None,
        ..proptest::prelude::ProptestConfig::default()
    })]
    #[test]
    fn destroy_preserves_all_unignored_worktree_and_reflog_contents_over_random_histories(
        backend_idx in 0usize..3,
        actions in proptest::collection::vec(history_action_strategy(), 1..8),
    ) {
        check_destroy_keeps_history(backend_idx, &actions)?;
    }
}

/// Histories the random test once misjudged: a bookmark moved sideways, whose
/// old commit must survive `destroy`, and a file rewritten after jj recorded
/// it, where only the newer content can.
#[test]
fn destroy_preserves_work_through_bookmark_moves_and_rewrites() {
    use HistoryAction::{Branch, Edit, New};
    let branch = || Branch { slot: 0, delete: false };
    let edit = || Edit { slot: 0, ignored: false };
    let histories =
        [vec![branch(), New, branch()], vec![edit(), branch(), New, branch()], vec![edit(), branch(), edit()]];
    for backend_idx in 0..3 {
        for actions in &histories {
            check_destroy_keeps_history(backend_idx, actions).unwrap();
        }
    }
}

fn sqlite_has_widgets_table(db: &Path) -> bool {
    let out = Command::new("/usr/bin/sqlite3")
        .args([db.to_str().unwrap(), "SELECT name FROM sqlite_master WHERE type='table' AND name='widgets';"])
        .output()
        .expect("sqlite3 runs");
    assert!(out.status.success(), "sqlite3 failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim() == "widgets"
}

/// Issue #8 scenario (SQLite, runnable locally without a DB server): an app whose
/// `config/database.yml` adds a suffix built from the folder name when `.git` is a
/// file. After `create`, the workspace's development database must exist, have the
/// schema, and belong only to this workspace; `destroy` must drop only it and leave
/// the primary checkout's database intact.
#[test]
#[ignore = "known gap: workon does not prepare a SQLite database whose name depends on the checkout"]
fn create_and_destroy_sqlite_app_with_dot_git_folder_suffix() {
    let world = World::new();
    let yml = "\
default: &default
  adapter: sqlite3
  pool: 5

development:
  <<: *default
  database: <%= File.file?(\".git\") ? \"storage/dev_#{File.basename(Dir.pwd)}.sqlite3\" : \"storage/dev.sqlite3\" %>

test:
  <<: *default
  database: <%= File.file?(\".git\") ? \"storage/test_#{File.basename(Dir.pwd)}.sqlite3\" : \"storage/test.sqlite3\" %>
";
    let schema = "\
ActiveRecord::Schema[7.1].define(version: 1) do
  create_table :widgets do |t|
    t.string :name
  end
end
";
    let proj = world.project(&[
        (".gitignore", "/storage/*.sqlite3\n"),
        ("config/application.rb", "module Issue8Sqlite\nend\n"),
        ("config/database.yml", yml),
        ("db/schema.rb", schema),
        ("storage/.keep", ""),
    ]);

    let primary_dev_db = proj.join("storage/dev.sqlite3");
    let status = Command::new("/usr/bin/sqlite3")
        .args([primary_dev_db.to_str().unwrap(), "CREATE TABLE widgets (id INTEGER PRIMARY KEY, name TEXT);"])
        .status()
        .expect("sqlite3 creates primary db");
    assert!(status.success());
    assert!(sqlite_has_widgets_table(&primary_dev_db));
    assert!(proj.join(".git").is_dir());

    let create_one = || {
        let out = world.workon(&proj).args(["create", "--json"]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["failed_steps"], serde_json::json!([]), "{report}");
        let ws = PathBuf::from(report["path"].as_str().unwrap());
        let ws_id = report["ws_id"].as_str().unwrap().to_string();
        assert!(ws.join(".git").is_file(), "workspace .git must be a file: {}", ws.display());
        let folder = ws.file_name().unwrap().to_str().unwrap();
        let dev_db = ws.join(format!("storage/dev_{folder}.sqlite3"));
        (ws, ws_id, dev_db)
    };

    let (ws1, ws1_id, ws1_dev_db) = create_one();
    let (_ws2, _ws2_id, ws2_dev_db) = create_one();

    assert_ne!(ws1_dev_db, primary_dev_db);
    assert_ne!(ws1_dev_db, ws2_dev_db);
    assert!(
        ws1_dev_db.is_file(),
        "workspace development database {} does not exist after create",
        ws1_dev_db.display()
    );
    assert!(sqlite_has_widgets_table(&ws1_dev_db), "workspace development database lacks widgets schema");
    assert!(ws2_dev_db.is_file(), "second workspace development database {} does not exist", ws2_dev_db.display());
    assert!(sqlite_has_widgets_table(&ws2_dev_db));

    world.workon(&proj).args(["destroy", &ws1_id, "--no-save", "--json"]).assert().success();
    assert_removed_soon(&ws1);
    assert!(!ws1_dev_db.exists(), "destroyed workspace development database still exists");
    assert!(ws2_dev_db.is_file(), "sibling workspace development database must survive destroy");
    assert!(primary_dev_db.is_file(), "primary development database must survive destroy");
    assert!(sqlite_has_widgets_table(&primary_dev_db));
}

#[test]
fn destroy_lists_unsaved_work_and_says_nothing_about_it_when_there_is_none() {
    let Some(repo) = JjRepo::new() else { return };
    let banner = "Workspace has unsaved work that won't survive teardown:";

    let (clean_id, _clean_dir) = jj_create_named(&repo, "clean", Some("main"));
    let out = repo.world.workon(&repo.proj).args(["destroy", &clean_id]).assert().success();
    let clean = String::from_utf8_lossy(&out.get_output().stderr).into_owned();
    assert!(!clean.contains(banner), "{clean}");

    let (ws_id, ws_dir) = jj_create_named(&repo, "kept", Some("main"));
    std::fs::write(ws_dir.join("new.txt"), "x\n").unwrap();
    jj_in(&repo.world, &ws_dir, &["commit", "-m", "kept note"]);
    let short = jj_in(&repo.world, &ws_dir, &["log", "--no-graph", "-r", "@-", "-T", "commit_id.shortest(8)"]);
    let out = repo.world.workon(&repo.proj).args(["destroy", &ws_id]).assert().success();
    let stderr = String::from_utf8_lossy(&out.get_output().stderr).into_owned();
    assert!(stderr.contains(banner), "{stderr}");
    assert!(stderr.contains(&format!("    commit:   {}  kept note", short.trim())), "{stderr}");
}

#[test]
fn destroy_no_save_names_the_files_jj_never_recorded() {
    let Some(repo) = JjRepo::new() else { return };
    let (_ws_id, ws_dir) = jj_create_named(&repo, "gone", Some("main"));
    std::fs::write(ws_dir.join("one.txt"), "1\n").unwrap();
    std::fs::write(ws_dir.join("two.txt"), "2\n").unwrap();

    let out = repo.world.workon(&repo.proj).args(["destroy", "--no-save", ws_dir.to_str().unwrap()]).assert().success();
    let stderr = String::from_utf8_lossy(&out.get_output().stderr).into_owned();
    let line = "Not saved. These files were never recorded by jj and can't be recovered: one.txt, two.txt\n";
    assert!(stderr.contains(line), "{stderr}");
    assert!(!stderr.contains("Recover later"), "{stderr}");
    let log = jj_in(&repo.world, &repo.proj, &["log", "--ignore-working-copy", "-r", "all()", "--summary"]);
    assert!(!log.contains("one.txt"), "listing them must not record them: {log}");
}

#[test]
fn destroy_no_save_in_a_git_worktree_does_not_point_at_jj() {
    let world = World::new();
    let proj = world.project(&[]);
    let report = create_json(&world, &proj, "gone");
    let ws_dir = PathBuf::from(report["path"].as_str().unwrap());
    std::fs::write(ws_dir.join("one.txt"), "1\n").unwrap();

    let out = world.workon(&proj).args(["destroy", "--no-save", ws_dir.to_str().unwrap()]).assert().success();
    let stderr = String::from_utf8_lossy(&out.get_output().stderr).into_owned();
    let project = std::fs::canonicalize(&proj).unwrap();
    let line = format!(
        "Not saved. Uncommitted and untracked files can't be recovered. Unbranched commits: git -C {} fsck --lost-found\n",
        project.display()
    );
    assert!(stderr.contains(&line), "{stderr}");
    assert!(!stderr.contains("jj log"), "{stderr}");
}

/// Default copy admits only installed dependency trees and small configuration files (<= 64 KiB).
/// Logs, databases, caches, temporary files, build output, oversized files, and unrelated ignored
/// directories stay behind, and stderr prints one skipped line with their count and size.
#[test]
fn create_copies_only_dependency_trees_and_small_config_files_by_default() {
    let world = World::new();
    let proj = world.project(&[
        (
            ".gitignore",
            concat!(
                "node_modules/\n",
                "vendor/bundle/\n",
                ".venv/\n",
                "sub/vendor/\n",
                "public/vendor/\n",
                ".env\n",
                ".env.huge\n",
                "config/master.key\n",
                ".tool/\n",
                "mise.local.toml\n",
                "deploy/terraform.tfvars\n",
                "log/\n",
                "web/log/\n",
                "app.db\n",
                "storage/\n",
                ".phpunit.cache/\n",
                "tmp/\n",
                ".scratch/\n",
                "target/\n",
                "dist/\n",
                "build/\n",
                ".build/\n",
                "dumps/\n",
                "feedback/\n",
            ),
        ),
        ("sub/composer.json", "{}\n"),
        ("public/robots.txt", "tracked\n"),
        ("config/app.yml", "tracked\n"),
        ("deploy/main.tf", "tracked\n"),
        ("web/app.rb", "tracked\n"),
    ]);

    // Kept: dependency trees and small config files.
    ignored_file(&proj, "node_modules/pkg/index.js", "module.exports = {}\n");
    ignored_file(&proj, "vendor/bundle/ruby/gem.rb", "module Gem; end\n");
    ignored_file(&proj, ".venv/pyvenv.cfg", "home = /usr/bin\n");
    ignored_file(&proj, ".venv/bin/activate", "VIRTUAL_ENV=\"/tmp/p/.venv\"\n");
    ignored_file(&proj, "sub/vendor/autoload.php", "<?php\n");
    ignored_file(&proj, ".env", "APP_ENV=dev\n");
    ignored_file(&proj, "config/master.key", "placeholder, not a key");
    ignored_file(&proj, ".tool/settings.local.json", "{\"permissions\":{}}\n");
    ignored_file(&proj, "mise.local.toml", "[env]\nFOO = \"bar\"\n");
    ignored_file(&proj, "deploy/terraform.tfvars", "region = \"us-east-1\"\n");

    // Skipped: logs, databases, caches, temp files, build output, oversized config, session logs, data.
    let big = "x".repeat(70 * 1024);
    let skipped = [
        ("log/development.log", "log line\n"),
        ("web/log/server.log", "server log\n"),
        ("app.db", "sqlite bytes"),
        ("storage/dev.sqlite3", "sqlite bytes"),
        ("storage/dev.sqlite3-wal", "wal bytes"),
        (".phpunit.cache/result", "cache"),
        ("tmp/cache/bootsnap.bin", "cache"),
        ("tmp/restart.txt", "1"),
        (".scratch/notes.txt", "scratch"),
        ("target/debug/app", "binary"),
        ("dist/bundle.js", "bundle"),
        ("build/out.o", "object"),
        (".build/swift.o", "swift"),
        ("dumps/backup.sql", "CREATE TABLE t (id INT);"),
        ("feedback/shot.png", "png"),
        ("public/vendor/asset.js", "published asset"),
        (".env.huge", big.as_str()),
        (".tool/sessions/session.jsonl", big.as_str()),
        (".tool/sessions/small.jsonl", "{\"msg\":\"hi\"}\n"),
    ];
    for (rel, body) in skipped {
        ignored_file(&proj, rel, body);
    }

    let output = world.workon(&proj).args(["create", "--json"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let ws = PathBuf::from(report["path"].as_str().unwrap());

    for rel in [
        "node_modules/pkg/index.js",
        "vendor/bundle/ruby/gem.rb",
        ".venv/pyvenv.cfg",
        "sub/vendor/autoload.php",
        ".env",
        "config/master.key",
        ".tool/settings.local.json",
        "mise.local.toml",
        "deploy/terraform.tfvars",
    ] {
        assert!(ws.join(rel).is_file(), "expected {rel} to be copied; stderr:\n{stderr}");
    }
    for (rel, _) in skipped {
        assert!(!ws.join(rel).exists(), "expected {rel} to be skipped; stderr:\n{stderr}");
    }
    let skipped_lines: Vec<&str> = stderr.lines().filter(|l| l.starts_with("Skipped ")).collect();
    assert_eq!(skipped_lines.len(), 1, "expected exactly one Skipped summary line; stderr:\n{stderr}");
    assert!(
        skipped_lines[0].contains(&format!("{} ignored files", skipped.len())) && skipped_lines[0].contains("KiB"),
        "expected skipped count and size, got: {}",
        skipped_lines[0]
    );
}

/// Even when nothing ignored is on the default list, create skips it cleanly, omits Cloning/Cloned,
/// and prints the one-line skipped summary with count and size.
#[test]
fn create_reports_skipped_ignored_files_even_when_nothing_is_copied() {
    let world = World::new();
    let proj = world.project(&[(".gitignore", "target/\n")]);
    ignored_file(&proj, "target/debug/app", &"a".repeat(4096));

    let output = world.workon(&proj).args(["create", "--json"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let ws = PathBuf::from(report["path"].as_str().unwrap());

    assert!(!ws.join("target").exists(), "target/ must not be copied");
    assert!(!stderr.contains("Cloning ") && !stderr.contains("Cloned "), "{stderr}");
    assert!(stderr.contains("Skipped 1 ignored file (4.0 KiB)"), "{stderr}");
}

/// A project that needs more ignored paths says so in `~/.config/workon/config.toml` under
/// `[projects."<path>"] copy = [...]`. It applies only to that project, allows large files and
/// directories, and `--skip-copy-ignored` still copies nothing.
#[test]
fn create_copies_project_configured_extra_paths_from_config_toml() {
    let world = World::new();
    let proj_a = world.project(&[(".gitignore", "data/\nbuild/\nlog/\n.env\n")]);
    let proj_b = world.path().join("proj-b");
    std::fs::create_dir_all(&proj_b).unwrap();
    world.git(&proj_b, &["init", "-q", "-b", "main"]);
    std::fs::write(proj_b.join(".gitignore"), "data/\nbuild/\nlog/\n.env\n").unwrap();
    world.git(&proj_b, &["add", "-A"]);
    world.git(&proj_b, &["commit", "-q", "-m", "init"]);
    let origin_b = world.path().join("origin-b.git");
    world.git(&world.path(), &["init", "-q", "--bare", origin_b.to_str().unwrap()]);
    world.git(&proj_b, &["remote", "add", "origin", origin_b.to_str().unwrap()]);
    world.git(&proj_b, &["push", "-q", "origin", "main"]);

    let large_seed = "s".repeat(100 * 1024);
    for proj in [&proj_a, &proj_b] {
        ignored_file(proj, "data/seed.sqlite3", &large_seed);
        ignored_file(proj, "build/out.o", "object");
        ignored_file(proj, "log/app.log", "log");
        ignored_file(proj, ".env", "KEY=1\n");
    }

    write_workon_config(
        &world,
        &format!("[projects.{:?}]\ncopy = [\"data/seed.sqlite3\", \"build\"]\n", proj_a.display().to_string()),
    );

    let out_a = world.workon(&proj_a).args(["create", "--json"]).output().unwrap();
    assert!(out_a.status.success(), "{out_a:?}");
    let stderr_a = String::from_utf8_lossy(&out_a.stderr);
    let ws_a =
        PathBuf::from(serde_json::from_slice::<serde_json::Value>(&out_a.stdout).unwrap()["path"].as_str().unwrap());
    assert_eq!(std::fs::read_to_string(ws_a.join("data/seed.sqlite3")).unwrap().len(), large_seed.len());
    assert_eq!(std::fs::read_to_string(ws_a.join("build/out.o")).unwrap(), "object");
    assert_eq!(std::fs::read_to_string(ws_a.join(".env")).unwrap(), "KEY=1\n");
    assert!(!ws_a.join("log/app.log").exists());
    assert!(stderr_a.contains("Skipped 1 ignored file (3 B)"), "{stderr_a}");

    let out_b = world.workon(&proj_b).args(["create", "--json"]).output().unwrap();
    assert!(out_b.status.success(), "{out_b:?}");
    let ws_b =
        PathBuf::from(serde_json::from_slice::<serde_json::Value>(&out_b.stdout).unwrap()["path"].as_str().unwrap());
    assert!(!ws_b.join("data/seed.sqlite3").exists(), "config for proj_a must not apply to proj_b");
    assert!(!ws_b.join("build").exists(), "config for proj_a must not apply to proj_b");
    assert_eq!(std::fs::read_to_string(ws_b.join(".env")).unwrap(), "KEY=1\n");

    let out_skip = world.workon(&proj_a).args(["create", "--json", "--skip-copy-ignored"]).output().unwrap();
    assert!(out_skip.status.success(), "{out_skip:?}");
    let ws_skip =
        PathBuf::from(serde_json::from_slice::<serde_json::Value>(&out_skip.stdout).unwrap()["path"].as_str().unwrap());
    assert!(!ws_skip.join("data/seed.sqlite3").exists());
    assert!(!ws_skip.join("build").exists());
    assert!(!ws_skip.join(".env").exists());
}

/// Invalid paths in `[projects."..."].copy` (relative project key, `..` or absolute copy entry)
/// are refused before creating a workspace or initializing jj.
#[test]
fn create_refuses_invalid_project_copy_config_before_jj_init() {
    let starts_jj = "case \"$1\" in --version) echo 'jj 0.38.0' ;; git) /bin/mkdir -p .jj ;; esac";
    for (body, needle) in [
        ("[projects.\"relative/proj\"]\ncopy = [\"build\"]\n", "absolute"),
        ("[projects.\"/tmp/proj\"]\ncopy = [\"../escape\"]\n", ".."),
        ("[projects.\"/tmp/proj\"]\ncopy = [\"/etc/passwd\"]\n", "absolute"),
    ] {
        let world = World::new();
        world.stubs.set("jj", starts_jj);
        write_workon_config(&world, body);
        let proj = world.project(&[]);
        let output = world.workon(&proj).args(["create"]).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{body}: should fail");
        assert!(stderr.contains(needle), "{body}: expected {needle:?} in {stderr}");
        assert!(!proj.join(".jj").exists(), "{body}: initialized jj before refusing config");
    }
}

/// `workon destroy` accepts a jj workspace folder that was renamed aside — both inside `~/.worktrees`
/// and moved outside `~/.worktrees` at a different directory depth — saves both commits and unsaved
/// edits under `workon/<ws_id>`, forgets the jj workspace by its recorded identity, and removes the folder.
#[test]
fn destroy_accepts_renamed_jj_workspace_inside_and_outside_worktrees_and_saves_work() {
    let Some(repo) = JjRepo::new() else { return };

    // Case 1: renamed aside inside ~/.worktrees
    let (ws_id_in, ws_dir_in) = jj_create_named(&repo, "aside-in", Some("main"));
    std::fs::write(ws_dir_in.join("committed.txt"), "committed work\n").unwrap();
    jj_in(&repo.world, &ws_dir_in, &["commit", "-m", "committed inside"]);
    std::fs::write(ws_dir_in.join("unsaved.txt"), "unsaved edit\n").unwrap();

    let renamed_in = repo.world.worktrees().join(".reaping-aside-in");
    std::fs::rename(&ws_dir_in, &renamed_in).unwrap();

    let out_in =
        repo.world.workon(&repo.proj).args(["destroy", "--json", renamed_in.to_str().unwrap()]).output().unwrap();
    assert!(out_in.status.success(), "stderr: {}", String::from_utf8_lossy(&out_in.stderr));
    let report_in: serde_json::Value = serde_json::from_slice(&out_in.stdout).unwrap();
    assert_eq!(report_in["ws_id"].as_str(), Some(ws_id_in.as_str()), "{report_in}");
    let bm_in = format!("workon/{ws_id_in}");
    assert_eq!(report_in["saved"], serde_json::json!([bm_in]), "{report_in}");
    assert!(!jj_names(&repo.world, &repo.proj).iter().any(|n| n == &ws_id_in));
    assert_removed_soon(&renamed_in);
    let saved_commit =
        jj_in(&repo.world, &repo.proj, &["log", "--no-graph", "-r", &format!("{bm_in}-"), "-T", "description"]);
    assert!(saved_commit.contains("committed inside"), "{saved_commit}");
    let saved_unsaved = jj_in(&repo.world, &repo.proj, &["file", "show", "-r", &bm_in, "unsaved.txt"]);
    assert_eq!(saved_unsaved, "unsaved edit\n");

    // Case 2: moved outside ~/.worktrees to a deeper staging directory
    let (ws_id_out, ws_dir_out) = jj_create_named(&repo, "aside-out", Some("main"));
    std::fs::write(ws_dir_out.join("committed2.txt"), "committed outside\n").unwrap();
    jj_in(&repo.world, &ws_dir_out, &["commit", "-m", "committed outside"]);
    std::fs::write(ws_dir_out.join("unsaved2.txt"), "unsaved outside\n").unwrap();

    let staging = repo.world.path().join("staging/deeper");
    std::fs::create_dir_all(&staging).unwrap();
    let moved_out = staging.join("moved-aside-ws");
    std::fs::rename(&ws_dir_out, &moved_out).unwrap();

    let out_out =
        repo.world.workon(&repo.proj).args(["destroy", "--json", moved_out.to_str().unwrap()]).output().unwrap();
    assert!(out_out.status.success(), "stderr: {}", String::from_utf8_lossy(&out_out.stderr));
    let report_out: serde_json::Value = serde_json::from_slice(&out_out.stdout).unwrap();
    assert_eq!(report_out["ws_id"].as_str(), Some(ws_id_out.as_str()), "{report_out}");
    let bm_out = format!("workon/{ws_id_out}");
    assert_eq!(report_out["saved"], serde_json::json!([bm_out]), "{report_out}");
    assert!(!jj_names(&repo.world, &repo.proj).iter().any(|n| n == &ws_id_out));
    assert_removed_soon(&moved_out);
    let saved_commit2 =
        jj_in(&repo.world, &repo.proj, &["log", "--no-graph", "-r", &format!("{bm_out}-"), "-T", "description"]);
    assert!(saved_commit2.contains("committed outside"), "{saved_commit2}");
    let saved_unsaved2 = jj_in(&repo.world, &repo.proj, &["file", "show", "-r", &bm_out, "unsaved2.txt"]);
    assert_eq!(saved_unsaved2, "unsaved outside\n");
}

/// `workon destroy` accepts a git-only worktree moved outside `~/.worktrees`, saves commits and
/// unsaved edits under `workon/<ws_id>`, prunes the worktree registration, and removes the folder.
#[test]
fn destroy_accepts_renamed_git_worktree_outside_worktrees_and_saves_work() {
    let world = World::new();
    let proj = world.project(&[("app.txt", "v1\n")]);
    let report = create_json(&world, &proj, "git-aside");
    let ws_id = report["ws_id"].as_str().unwrap().to_string();
    let ws_dir = PathBuf::from(report["path"].as_str().unwrap());

    std::fs::write(ws_dir.join("app.txt"), "v2\n").unwrap();
    world.git(&ws_dir, &["add", "app.txt"]);
    world.git(&ws_dir, &["commit", "-q", "-m", "git commit"]);
    std::fs::write(ws_dir.join("unsaved.txt"), "wip\n").unwrap();

    let staging = world.path().join("staging");
    std::fs::create_dir_all(&staging).unwrap();
    let moved = staging.join("moved-git-ws");
    std::fs::rename(&ws_dir, &moved).unwrap();

    let out = world.workon(&proj).args(["destroy", "--json", moved.to_str().unwrap()]).output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let destroyed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let branch = format!("workon/{ws_id}");
    assert_eq!(destroyed["ws_id"].as_str(), Some(ws_id.as_str()), "{destroyed}");
    assert_eq!(destroyed["saved"], serde_json::json!([branch]), "{destroyed}");
    assert_removed_soon(&moved);

    assert_eq!(world.git(&proj, &["show", &format!("{branch}:unsaved.txt")]), "wip\n");
    assert_eq!(world.git(&proj, &["show", &format!("{branch}:app.txt")]), "v2\n");
    let wt_list = world.git(&proj, &["worktree", "list", "--porcelain"]);
    assert!(!wt_list.contains(&ws_id), "stale worktree entry remained:\n{wt_list}");
}

/// `workon destroy` still refuses: a plain folder with a fake `.workon.json`, an outside jj
/// workspace with no record or a record pointing outside `~/.worktrees`, the main project
/// checkout even with a `.workon.json`, and a subdirectory inside a renamed workspace.
#[test]
fn destroy_refuses_non_workspace_and_outside_folder_without_worktrees_record() {
    let Some(repo) = JjRepo::new() else { return };
    std::fs::create_dir_all(repo.world.worktrees()).unwrap();

    // 1. Plain directory outside ~/.worktrees with a forged .workon.json pointing inside ~/.worktrees.
    let plain = repo.world.path().join("plain-dir");
    std::fs::create_dir_all(&plain).unwrap();
    let fake_origin = repo.world.worktrees().join("proj-ws-fake");
    std::fs::write(
        plain.join(".workon.json"),
        serde_json::json!({"ws_id": "ws-fake", "ws_dir": fake_origin.display().to_string()}).to_string(),
    )
    .unwrap();
    repo.world.workon(&repo.proj).args(["destroy", "--no-save", plain.to_str().unwrap()]).assert().failure();
    assert!(plain.exists(), "plain directory must not be removed");

    // 2. Real jj workspace created outside ~/.worktrees, with a record pointing outside ~/.worktrees.
    let outside_ws = repo.world.path().join("outside-ws");
    repo.add(&outside_ws, "outside-ws");
    std::fs::write(
        outside_ws.join(".workon.json"),
        serde_json::json!({"ws_id": "outside-ws", "ws_dir": outside_ws.display().to_string()}).to_string(),
    )
    .unwrap();
    repo.world.workon(&repo.proj).args(["destroy", "--no-save", outside_ws.to_str().unwrap()]).assert().failure();
    assert!(outside_ws.exists(), "outside workspace must not be removed");
    assert!(jj_names(&repo.world, &repo.proj).iter().any(|n| n == "outside-ws"));

    // 3. Main project checkout even if it holds a .workon.json naming a path inside ~/.worktrees.
    std::fs::write(
        repo.proj.join(".workon.json"),
        serde_json::json!({"ws_id": "ws-main", "ws_dir": fake_origin.display().to_string()}).to_string(),
    )
    .unwrap();
    repo.world.workon(&repo.proj).args(["destroy", "--no-save", repo.proj.to_str().unwrap()]).assert().failure();
    assert!(repo.proj.exists(), "main project checkout must not be removed");
    std::fs::remove_file(repo.proj.join(".workon.json")).unwrap();

    // 4. A subdirectory inside a renamed workspace is still refused.
    let (ws_id, ws_dir) = jj_create_named(&repo, "sub-guard", Some("main"));
    let renamed = repo.world.path().join("renamed-sub-guard");
    std::fs::rename(&ws_dir, &renamed).unwrap();
    let nested = renamed.join("nested");
    std::fs::create_dir(&nested).unwrap();
    repo.world.workon(&repo.proj).args(["destroy", "--no-save", nested.to_str().unwrap()]).assert().failure();
    assert!(nested.exists(), "subdirectory inside renamed workspace must not be removed");
    assert!(renamed.exists(), "renamed workspace must stay when destroy was given a subdirectory");
    assert!(jj_names(&repo.world, &repo.proj).iter().any(|n| n == &ws_id));
}

/// Set up two conflicting bookmarks `side-a` and `side-b` on `repo` that both edit
/// `a.txt` and `b.txt`, plus a two-hunk conflicting file `multi.txt`.
fn seed_conflicting_sides(repo: &JjRepo) {
    let base_multi = "top-0\n1\n2\n3\n4\n5\n6\n7\n8\n9\n10\nbot-0\n";
    let side_a_multi = "top-a\n1\n2\n3\n4\n5\n6\n7\n8\n9\n10\nbot-a\n";
    let side_b_multi = "top-b\n1\n2\n3\n4\n5\n6\n7\n8\n9\n10\nbot-b\n";

    jj_in(&repo.world, &repo.proj, &["new", "main", "-m", "seed conflict files"]);
    std::fs::write(repo.proj.join("a.txt"), "a-base\n").unwrap();
    std::fs::write(repo.proj.join("b.txt"), "b-base\n").unwrap();
    std::fs::write(repo.proj.join("multi.txt"), base_multi).unwrap();
    jj_in(&repo.world, &repo.proj, &["bookmark", "set", "main", "-r", "@"]);

    jj_in(&repo.world, &repo.proj, &["new", "main", "-m", "side a"]);
    std::fs::write(repo.proj.join("a.txt"), "a-from-a\n").unwrap();
    std::fs::write(repo.proj.join("b.txt"), "b-from-a\n").unwrap();
    std::fs::write(repo.proj.join("multi.txt"), side_a_multi).unwrap();
    jj_in(&repo.world, &repo.proj, &["bookmark", "set", "side-a", "-r", "@"]);

    jj_in(&repo.world, &repo.proj, &["new", "main", "-m", "side b"]);
    std::fs::write(repo.proj.join("a.txt"), "a-from-b\n").unwrap();
    std::fs::write(repo.proj.join("b.txt"), "b-from-b\n").unwrap();
    std::fs::write(repo.proj.join("multi.txt"), side_b_multi).unwrap();
    jj_in(&repo.world, &repo.proj, &["bookmark", "set", "side-b", "-r", "@"]);
    jj_in(&repo.world, &repo.proj, &["new", "main"]);
}

/// An empty `@` sitting on top of a saved conflicted merge only inherits the conflict
/// from its parent; it holds no new work and must be destroyed cleanly. An unsaved
/// conflicted merge is saved first, then its empty conflicted child passes the post-save check.
#[test]
fn destroy_removes_empty_commit_inheriting_conflict_on_saved_merge() {
    let Some(repo) = JjRepo::new() else { return };
    seed_conflicting_sides(&repo);

    // 1. `@` is an empty commit on top of an already-saved conflicted merge.
    let (ws_id, ws_dir) = jj_create_named(&repo, "empty-conflict", Some("main"));
    jj_in(&repo.world, &ws_dir, &["new", "side-a", "side-b"]);
    jj_in(&repo.world, &ws_dir, &["bookmark", "set", &format!("workon/{ws_id}"), "-r", "@"]);
    jj_in(&repo.world, &ws_dir, &["new"]);

    let out = repo
        .world
        .workon(&repo.proj)
        .args(["destroy", ws_dir.to_str().unwrap(), "--json"])
        .assert()
        .success()
        .get_output()
        .clone();
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("destroy --json");
    assert_eq!(report["saved"], serde_json::json!([]), "{report}");
    assert_removed_soon(&ws_dir);

    // 2. `@` is an unsaved conflicted merge: destroy saves it, runs `jj new` (creating an
    // empty child that inherits the conflict), and the post-save check accepts it.
    let (ws2_id, ws2_dir) = jj_create_named(&repo, "unsaved-conflict", Some("main"));
    jj_in(&repo.world, &ws2_dir, &["new", "side-a", "side-b"]);

    let out2 = repo
        .world
        .workon(&repo.proj)
        .args(["destroy", ws2_dir.to_str().unwrap(), "--json"])
        .assert()
        .success()
        .get_output()
        .clone();
    let report2: serde_json::Value = serde_json::from_slice(&out2.stdout).expect("destroy --json");
    assert_eq!(report2["saved"], serde_json::json!([format!("workon/{ws2_id}")]), "{report2}");
    assert_removed_soon(&ws2_dir);
}

/// When `@` sits on top of a saved conflicted merge and partly resolves the conflict
/// (either resolving one of two conflicted files, or resolving one of two conflicted
/// hunks in a single file so `@` itself remains conflicted), destroy saves `@` first
/// and then destroys the workspace.
#[test]
fn destroy_saves_partly_resolved_conflict_in_working_copy() {
    let Some(repo) = JjRepo::new() else { return };
    seed_conflicting_sides(&repo);

    // Case A: resolve `a.txt`, leave `b.txt` conflicted.
    let (ws_id, ws_dir) = jj_create_named(&repo, "part-file", Some("main"));
    let bm = format!("workon/{ws_id}");
    jj_in(&repo.world, &ws_dir, &["new", "side-a", "side-b"]);
    jj_in(&repo.world, &ws_dir, &["bookmark", "set", &bm, "-r", "@"]);
    jj_in(&repo.world, &ws_dir, &["new"]);
    std::fs::write(ws_dir.join("a.txt"), "a-resolved\n").unwrap();

    let out = repo
        .world
        .workon(&repo.proj)
        .args(["destroy", ws_dir.to_str().unwrap(), "--json"])
        .assert()
        .success()
        .get_output()
        .clone();
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("destroy --json");
    assert_eq!(report["saved"], serde_json::json!([bm]), "{report}");
    assert_removed_soon(&ws_dir);
    assert_eq!(
        jj_in(&repo.world, &repo.proj, &["--ignore-working-copy", "--no-pager", "file", "show", "a.txt", "-r", &bm]),
        "a-resolved\n"
    );

    // Case B: resolve only the top hunk of `multi.txt`, leaving the bottom hunk conflicted.
    let (ws2_id, ws2_dir) = jj_create_named(&repo, "part-hunk", Some("main"));
    let bm2 = format!("workon/{ws2_id}");
    jj_in(&repo.world, &ws2_dir, &["new", "side-a", "side-b"]);
    jj_in(&repo.world, &ws2_dir, &["bookmark", "set", &bm2, "-r", "@"]);
    jj_in(&repo.world, &ws2_dir, &["new"]);
    let orig = std::fs::read_to_string(ws2_dir.join("multi.txt")).unwrap();
    let mut resolved = String::new();
    let mut skipping = false;
    let mut replaced_first = false;
    for line in orig.lines() {
        if !replaced_first && line.starts_with("<<<<<<< ") {
            skipping = true;
            resolved.push_str("top-resolved\n");
            continue;
        }
        if skipping && line.starts_with(">>>>>>> ") {
            skipping = false;
            replaced_first = true;
            continue;
        }
        if !skipping {
            resolved.push_str(line);
            resolved.push('\n');
        }
    }
    assert!(replaced_first, "expected conflict markers in multi.txt:\n{orig}");
    std::fs::write(ws2_dir.join("multi.txt"), resolved).unwrap();

    let out2 = repo
        .world
        .workon(&repo.proj)
        .args(["destroy", ws2_dir.to_str().unwrap(), "--json"])
        .assert()
        .success()
        .get_output()
        .clone();
    let report2: serde_json::Value = serde_json::from_slice(&out2.stdout).expect("destroy --json");
    assert_eq!(report2["saved"], serde_json::json!([bm2]), "{report2}");
    assert_removed_soon(&ws2_dir);
    let saved_multi = jj_in(
        &repo.world,
        &repo.proj,
        &["--ignore-working-copy", "--no-pager", "file", "show", "multi.txt", "-r", &bm2],
    );
    assert!(saved_multi.contains("top-resolved\n"), "partial hunk resolution lost:\n{saved_multi}");
}

#[derive(Clone, Copy, Debug)]
enum DestroyOp {
    EditFile,
    NewFile,
    Commit,
    MergeConflict,
    MakeStaleByRebase,
    MakeStaleByOpRestore,
    SaveBookmark,
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(10))]

    /// Over random sequences of edits, commits, conflicted merges, changes made elsewhere
    /// (leaving the workspace stale), and saves, `workon destroy` succeeds and leaves every
    /// edited line reachable from a bookmark or remote bookmark.
    #[test]
    fn destroy_preserves_every_edited_line_across_random_jj_sequences(
        ops in proptest::collection::vec(
            proptest::sample::select(vec![
                DestroyOp::EditFile,
                DestroyOp::NewFile,
                DestroyOp::Commit,
                DestroyOp::MergeConflict,
                DestroyOp::MakeStaleByRebase,
                DestroyOp::MakeStaleByOpRestore,
                DestroyOp::SaveBookmark,
            ]),
            1..=6,
        )
    ) {
        let Some(repo) = JjRepo::new() else { return Ok(()) };

        // Seed `notes.txt` and `conflict.txt` on `main`, plus a conflicting `side` bookmark.
        jj_in(&repo.world, &repo.proj, &["new", "main", "-m", "seed prop"]);
        std::fs::write(repo.proj.join("notes.txt"), "base-note\n").unwrap();
        std::fs::write(repo.proj.join("conflict.txt"), "base-conflict\n").unwrap();
        jj_in(&repo.world, &repo.proj, &["bookmark", "set", "main", "-r", "@"]);
        let initial_base = jj_commit_id(&repo.world, &repo.proj, "main");

        jj_in(&repo.world, &repo.proj, &["new", "main", "-m", "side conflict"]);
        std::fs::write(repo.proj.join("conflict.txt"), "side-conflict\n").unwrap();
        jj_in(&repo.world, &repo.proj, &["bookmark", "set", "side", "-r", "@"]);
        jj_in(&repo.world, &repo.proj, &["new", "main"]);

        let git_dir = repo.world.git(&repo.proj, &["rev-parse", "--absolute-git-dir"]);
        std::fs::write(format!("{}/info/exclude", git_dir.trim()), ".workon.json\n").unwrap();
        let ws_id = "ws-prop".to_string();
        let ws_dir = repo.world.worktrees().join("proj-ws-prop");
        std::fs::create_dir_all(repo.world.worktrees()).unwrap();
        repo.add(&ws_dir, &ws_id);
        std::fs::write(ws_dir.join(".workon.json"), format!("{{\"base\":\"{initial_base}\"}}")).unwrap();

        let mut expected_lines: Vec<String> = Vec::new();
        let mut is_stale = false;

        for (step, op) in ops.iter().enumerate() {
            match op {
                DestroyOp::EditFile => {
                    let marker = format!("prop-edit-step-{step}");
                    let path = ws_dir.join("notes.txt");
                    let mut body = std::fs::read_to_string(&path).unwrap_or_default();
                    body.push_str(&marker);
                    body.push('\n');
                    std::fs::write(&path, body).unwrap();
                    expected_lines.push(marker);
                }
                DestroyOp::NewFile => {
                    let marker = format!("prop-new-step-{step}");
                    std::fs::write(ws_dir.join(format!("new-{step}.txt")), format!("{marker}\n")).unwrap();
                    expected_lines.push(marker);
                }
                DestroyOp::Commit => {
                    if !is_stale {
                        jj_in(&repo.world, &ws_dir, &["commit", "-m", &format!("commit step {step}")]);
                    }
                }
                DestroyOp::MergeConflict => {
                    if !is_stale {
                        // Ensure `@` differs on `conflict.txt` so merging with `side` conflicts.
                        let marker = format!("prop-conflict-step-{step}");
                        std::fs::write(ws_dir.join("conflict.txt"), format!("{marker}\n")).unwrap();
                        jj_in(&repo.world, &ws_dir, &["commit", "-m", &format!("pre-merge {step}")]);
                        expected_lines.push(marker);
                        jj_in(&repo.world, &ws_dir, &["new", "@-", "side"]);
                    }
                }
                DestroyOp::MakeStaleByRebase => {
                    // Advance `main` in the primary checkout and rebase the workspace's
                    // working-copy branch onto it, leaving the workspace stale without
                    // discarding any prior commits.
                    jj_in(&repo.world, &repo.proj, &["new", "main", "-m", &format!("upstream {step}")]);
                    std::fs::write(repo.proj.join(format!("upstream-{step}.txt")), format!("up-{step}\n")).unwrap();
                    jj_in(&repo.world, &repo.proj, &["bookmark", "set", "main", "-r", "@"]);
                    jj_in(&repo.world, &repo.proj, &["new", "main"]);
                    let rebase_out = jj_try(
                        &repo.world,
                        &repo.proj,
                        &["--no-pager", "--color=never", "rebase", "-b", &format!("{ws_id}@"), "-d", "main"],
                    );
                    if rebase_out.status.success() {
                        is_stale = true;
                    }
                }
                DestroyOp::MakeStaleByOpRestore => {
                    if !is_stale {
                        // Snapshot a scratch file, then restore the op before it: this makes
                        // the workspace stale while leaving all previously committed lines intact.
                        jj_in(&repo.world, &ws_dir, &["status"]);
                        let op_before = jj_in(
                            &repo.world,
                            &repo.proj,
                            &["op", "log", "--ignore-working-copy", "--no-graph", "-n1", "-T", "self.id()"],
                        )
                        .trim()
                        .to_string();
                        std::fs::write(ws_dir.join(format!("scratch-{step}.txt")), "scratch\n").unwrap();
                        jj_in(&repo.world, &ws_dir, &["status"]);
                        jj_in(&repo.world, &repo.proj, &["op", "restore", &op_before]);
                        is_stale = true;
                    }
                }
                DestroyOp::SaveBookmark => {
                    if !is_stale {
                        jj_in(
                            &repo.world,
                            &ws_dir,
                            &["bookmark", "set", &format!("saved-{step}"), "-r", "@"],
                        );
                        jj_in(&repo.world, &ws_dir, &["new"]);
                    }
                }
            }
        }

        let out = repo.world.workon(&repo.proj).args(["destroy", ws_dir.to_str().unwrap(), "--json"]).output().unwrap();
        proptest::prop_assert!(
            out.status.success(),
            "destroy failed on ops={ops:?}\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        assert_removed_soon(&ws_dir);
        let patch = jj_in(
            &repo.world,
            &repo.proj,
            &[
                "--ignore-working-copy",
                "--no-pager",
                "--color=never",
                "log",
                "--no-graph",
                "-r",
                &format!("ancestors(bookmarks() | remote_bookmarks()) ~ ::{initial_base}"),
                "-T",
                "\"\"",
                "--git",
            ],
        );
        for line in &expected_lines {
            proptest::prop_assert!(
                patch.contains(&format!("+{line}")),
                "edited line `{line}` missing from reachable bookmarks after destroy.\nops={ops:?}\nstdout={}\nstderr={}\npatch=\n{patch}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr),
            );
        }
    }
}

#[test]
fn create_for_stores_deduplicated_labels_and_keeps_meta_sealed() {
    let world = World::new();
    let proj = world.project(&[]);
    let out = world
        .workon(&proj)
        .args([
            "create",
            "--name",
            "labelled",
            "--for",
            "alpha",
            "--for",
            "bug #42: café / v2",
            "--for",
            "alpha",
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let created: serde_json::Value = serde_json::from_slice(&out).expect("create --json");
    assert_eq!(created["for"], serde_json::json!(["alpha", "bug #42: café / v2"]), "{created}");

    let ws_dir = PathBuf::from(created["path"].as_str().expect("path"));
    let meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(ws_dir.join(".workon.json")).unwrap()).unwrap();
    assert_eq!(meta["for"], serde_json::json!(["alpha", "bug #42: café / v2"]), "{meta}");
    assert!(meta["meta_sha256"].as_str().is_some_and(|s| s.len() == 64), "{meta}");

    // Clean destroy must succeed without treating `.workon.json` as user-edited.
    let destroyed = world
        .workon(&proj)
        .args(["destroy", ws_dir.to_str().unwrap(), "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: serde_json::Value = serde_json::from_slice(&destroyed).expect("destroy --json");
    assert_eq!(report["removed"], true, "{report}");
    assert_eq!(report["saved"], serde_json::json!([]), "{report}");
    assert_removed_soon(&ws_dir);
}

#[test]
fn create_for_enforces_bounds_before_creating_workspace() {
    let world = World::new();
    let proj = world.project(&[]);

    // Empty, control characters, and > 200 characters are rejected before creating a worktree.
    let too_long = "a".repeat(201);
    for bad in ["", "has\nnewline", "has\ttab", "has\x1besc", "has\x7fdel", too_long.as_str()] {
        world.workon(&proj).args(["create", "--for", bad]).assert().failure();
    }
    assert!(
        !world.worktrees().exists() || std::fs::read_dir(world.worktrees()).unwrap().next().is_none(),
        "invalid --for must fail before creating any worktree"
    );

    // 21 distinct labels are rejected before creating a worktree.
    let mut args = vec!["create".to_string()];
    for i in 0..21 {
        args.push("--for".to_string());
        args.push(format!("label-{i}"));
    }
    world.workon(&proj).args(&args).assert().failure();
    assert!(
        !world.worktrees().exists() || std::fs::read_dir(world.worktrees()).unwrap().next().is_none(),
        "21 distinct labels must fail before creating any worktree"
    );

    // 200 chars and 20 distinct labels (even with duplicates) succeed.
    let exact_200 = "é".repeat(200);
    let mut ok_args = vec!["create".to_string(), "--json".to_string(), "--for".to_string(), exact_200.clone()];
    for i in 1..20 {
        ok_args.push("--for".to_string());
        ok_args.push(format!("label-{i}"));
    }
    ok_args.push("--for".to_string());
    ok_args.push(exact_200.clone());
    let out = world.workon(&proj).args(&ok_args).assert().success().get_output().stdout.clone();
    let created: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(created["for"].as_array().unwrap().len(), 20);
}

fn assert_nothing_created(world: &World, proj: &Path) {
    assert!(!proj.join(".jj").exists(), "jj was initialized");
    let listed = std::fs::read_dir(world.worktrees());
    assert!(listed.is_err() || listed.unwrap().next().is_none(), "a workspace was created");
}

const MISSING_FOR: &str = "Add --for TEXT to say what this workspace is for.\n";

/// `jj git init` is the first thing version control does in a git-only repo.
/// A refused `for` must fail before that, on every path that makes a workspace.
fn jj_that_inits() -> &'static str {
    "case \"$1\" in --version) echo 'jj 0.38.0' ;; git) /bin/mkdir -p .jj ;; esac"
}

#[test]
fn require_for_refuses_a_workspace_with_no_for_before_anything_is_created() {
    for args in [["create"], ["-w"]] {
        let world = World::new();
        world.stubs.set("jj", jj_that_inits());
        write_workon_config(&world, "require_for = true\n");
        let proj = world.project(&[]);
        assert!(!proj.join(".jj").exists(), "the project starts git-only");

        world.workon(&proj).args(args).assert().code(2).stderr(MISSING_FOR);
        assert_nothing_created(&world, &proj);
        if args == ["-w"] {
            let started = world
                .stubs
                .calls("zellij")
                .iter()
                .any(|call| call.args.first().is_some_and(|arg| arg == "--new-session-with-layout"));
            assert!(!started, "a refused -w must not start a session");
        }
    }

    // A label is enough: create reaches the init this test watches for.
    let world = World::new();
    world.stubs.set("jj", jj_that_inits());
    write_workon_config(&world, "require_for = true\n");
    let proj = world.project(&[]);
    world.workon(&proj).args(["create", "--for", "notes"]).output().unwrap();
    assert!(proj.join(".jj").exists(), "a create that gives --for must reach jj init");

    // And with the git backend the workspace is actually recorded.
    let world = World::new();
    write_workon_config(&world, "require_for = true\n");
    let proj = world.project(&[]);
    let out =
        world.workon(&proj).args(["create", "--for", "notes", "--json"]).assert().success().get_output().stdout.clone();
    let created: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(created["for"], serde_json::json!(["notes"]));
}

#[test]
fn for_prefix_number_refuses_a_label_that_is_not_the_prefix_and_digits() {
    let world = World::new();
    let proj = world.project(&[]);
    write_workon_config(&world, "for_prefix_number = \"P\"\n");

    // The prefix applies even when a label is optional.
    world.workon(&proj).args(["create", "--name", "unlabelled", "--json"]).assert().success();

    for bad in ["issue-1", "P", "P1a", "p1", "P١"] {
        world
            .workon(&proj)
            .args(["create", "--for", bad])
            .assert()
            .code(2)
            .stderr(format!("Label '{bad}' must be 'P' followed by digits only.\n"));
    }
    world
        .workon(&proj)
        .args(["create", "--for", "P1", "--for", "nope"])
        .assert()
        .code(2)
        .stderr("Label 'nope' must be 'P' followed by digits only.\n");

    let out = world
        .workon(&proj)
        .args(["create", "--json", "--for", "P12", "--for", "P0", "--for", "P00", "--for", "P0"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let created: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(created["for"], serde_json::json!(["P12", "P0", "P00"]));

    write_workon_config(&world, "for_prefix_number = \"GH-\"\n");
    world
        .workon(&proj)
        .args(["create", "--for", "GH-"])
        .assert()
        .code(2)
        .stderr("Label 'GH-' must be 'GH-' followed by digits only.\n");
    let out = world
        .workon(&proj)
        .args(["create", "--json", "--for", "GH-9", "--for", "GH-10"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let created: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(created["for"], serde_json::json!(["GH-9", "GH-10"]));
}

#[test]
fn w_for_records_a_label_that_matches_the_prefix() {
    let world = World::new();
    write_workon_config(&world, "require_for = true\nfor_prefix_number = \"P\"\n");
    let proj = world.project(&[]);
    let seen = world.home().join("seen-for.json");
    world.stubs.set(
        "zellij",
        &format!(
            "case \"$1\" in\n\
             --version) echo 'zellij 0.43.1' ;;\n\
             list-sessions) echo 'No active zellij sessions found.' >&2; exit 1 ;;\n\
             --new-session-with-layout) cp .workon.json '{}' ;;\n\
             esac",
            seen.display()
        ),
    );

    world.workon(&proj).args(["-w", "--for", "P1"]).write_stdin("").assert().success();
    let meta: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&seen).unwrap()).unwrap();
    assert_eq!(meta["for"], serde_json::json!(["P1"]));

    // `--for` belongs to `-w`. A bare session does not take it.
    world.workon(&proj).args(["--for", "P1"]).assert().failure();
}

#[test]
fn a_project_table_cannot_turn_require_for_off() {
    let world = World::new();
    world.stubs.set("jj", jj_that_inits());
    let proj = world.project(&[]);
    write_workon_config(
        &world,
        &format!(
            "require_for = true\nfor_prefix_number = \"P\"\n\n[projects.{:?}]\nrequire_for = false\nfor_prefix_number = \"X\"\n",
            proj.display().to_string()
        ),
    );

    world.workon(&proj).args(["create"]).assert().code(2).stderr(MISSING_FOR);
    assert_nothing_created(&world, &proj);
    world
        .workon(&proj)
        .args(["create", "--for", "X1"])
        .assert()
        .code(2)
        .stderr("Label 'X1' must be 'P' followed by digits only.\n");
    assert!(!proj.join(".jj").exists(), "a rejected label must not initialize jj");

    let world = World::new();
    let proj = world.project(&[]);
    write_workon_config(
        &world,
        &format!(
            "require_for = true\nfor_prefix_number = \"P\"\n\n[projects.{:?}]\nrequire_for = false\nfor_prefix_number = \"X\"\n",
            proj.display().to_string()
        ),
    );
    let out =
        world.workon(&proj).args(["create", "--for", "P1", "--json"]).assert().success().get_output().stdout.clone();
    let created: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(created["for"], serde_json::json!(["P1"]));

    // A project table on its own cannot turn the setting on, and its prefix is not checked.
    let world = World::new();
    let proj = world.project(&[]);
    write_workon_config(
        &world,
        &format!("[projects.{:?}]\nrequire_for = true\nfor_prefix_number = \"\"\n", proj.display().to_string()),
    );
    let out = world
        .workon(&proj)
        .args(["create", "--for", "anything", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let created: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(created["for"], serde_json::json!(["anything"]));
    world.workon(&proj).args(["create", "--json"]).assert().success();
}

#[test]
fn a_for_prefix_number_that_cannot_be_used_names_the_config_file() {
    let long = "P".repeat(200);
    let cases = [
        ("for_prefix_number = \"\"\n".to_string(), "for_prefix_number is empty"),
        ("for_prefix_number = \"P\\t\"\n".to_string(), "for_prefix_number contains a control character"),
        (format!("for_prefix_number = \"{long}\"\n"), "for_prefix_number leaves no room for a digit"),
        ("for_prefix_number = 12\n".to_string(), "for_prefix_number"),
        ("require_for = \"yes\"\n".to_string(), "require_for"),
    ];
    for (body, needle) in cases {
        let world = World::new();
        world.stubs.set("jj", jj_that_inits());
        write_workon_config(&world, &body);
        let proj = world.project(&[]);
        let output = world.workon(&proj).args(["create", "--for", "P1"]).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{body}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("config.toml"), "{body}: {stderr}");
        assert!(stderr.contains(needle), "{body}: {stderr}");
        assert_nothing_created(&world, &proj);
    }
}

#[test]
fn for_add_refuses_a_label_the_prefix_rejects() {
    let world = World::new();
    let proj = world.project(&[]);
    let created = create_json(&world, &proj, "labelled");
    let ws_id = created["ws_id"].as_str().unwrap();
    write_workon_config(&world, "require_for = true\nfor_prefix_number = \"P\"\n");

    // Listing does not require a label, and require_for does not force an add.
    world.workon(&proj).args(["for", ws_id]).assert().success().stdout("");

    world
        .workon(&proj)
        .args(["for", ws_id, "--add", "issue"])
        .assert()
        .code(2)
        .stderr("Label 'issue' must be 'P' followed by digits only.\n");
    world.workon(&proj).args(["for", ws_id]).assert().success().stdout("");

    world
        .workon(&proj)
        .args(["for", ws_id, "--add", "P3", "--add", "bad"])
        .assert()
        .code(2)
        .stderr("Label 'bad' must be 'P' followed by digits only.\n");
    world.workon(&proj).args(["for", ws_id]).assert().success().stdout("");

    world.workon(&proj).args(["for", ws_id, "--add", "P2"]).assert().success();
    world.workon(&proj).args(["for", ws_id]).assert().success().stdout("P2\n");

    // A label already stored can be removed even when it would not match the prefix.
    write_workon_config(&world, "");
    world.workon(&proj).args(["for", ws_id, "--add", "legacy"]).assert().success();
    write_workon_config(&world, "for_prefix_number = \"P\"\n");
    world.workon(&proj).args(["for", ws_id, "--remove", "legacy"]).assert().success();
    world.workon(&proj).args(["for", ws_id]).assert().success().stdout("P2\n");

    write_workon_config(&world, "for_prefix_number = \"\"\n");
    let output = world.workon(&proj).args(["for", ws_id, "--add", "P4"]).output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("config.toml"), "{stderr}");
    assert!(stderr.contains("for_prefix_number is empty"), "{stderr}");
    world.workon(&proj).args(["for", ws_id]).assert().success().stdout("P2\n");
}

#[test]
fn attach_of_an_existing_workspace_does_not_ask_for_a_label() {
    let world = World::new();
    write_workon_config(&world, "require_for = true\nfor_prefix_number = \"P\"\n");
    let proj = world.project(&[]);
    let created =
        world.workon(&proj).args(["create", "--for", "P9", "--json"]).assert().success().get_output().stdout.clone();
    let created: serde_json::Value = serde_json::from_slice(&created).unwrap();
    let ws_id = created["ws_id"].as_str().unwrap();
    let ws_dir = PathBuf::from(created["path"].as_str().unwrap());

    world.workon(&proj).args(["attach", ws_id]).assert().success();
    assert!(ws_dir.exists(), "attach leaves the workspace in place");
    let meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(ws_dir.join(".workon.json")).unwrap()).unwrap();
    assert_eq!(meta["for"], serde_json::json!(["P9"]));
}

#[test]
fn for_subcommand_lists_adds_removes_and_preserves_meta_sha256() {
    let world = World::new();
    let proj = world.project(&[]);
    let created = create_json(&world, &proj, "for-edit");
    let ws_id = created["ws_id"].as_str().unwrap().to_string();
    let ws_dir = PathBuf::from(created["path"].as_str().unwrap());

    // Initially empty.
    world.workon(&proj).args(["for", &ws_id]).assert().success().stdout("");

    // Add labels (with duplicate) and read back one per line.
    world.workon(&proj).args(["for", &ws_id, "--add", "first", "--add", "second", "--add", "first"]).assert().success();
    world.workon(&proj).args(["for", &ws_id]).assert().success().stdout("first\nsecond\n");

    // Remove existing and absent labels.
    world.workon(&proj).args(["for", &ws_id, "--remove", "first", "--remove", "absent"]).assert().success();
    world.workon(&proj).args(["for", &ws_id]).assert().success().stdout("second\n");

    // Invalid add fails without altering stored labels.
    world.workon(&proj).args(["for", &ws_id, "--add", "bad\nline"]).assert().failure();
    world.workon(&proj).args(["for", &ws_id]).assert().success().stdout("second\n");

    // Non-workspace directory is refused.
    let plain = world.path().join("plain-dir");
    std::fs::create_dir(&plain).unwrap();
    world.workon(&proj).args(["for", plain.to_str().unwrap(), "--add", "x"]).assert().failure();
    assert!(!plain.join(".workon.json").exists());

    // Clean destroy proves `meta_sha256` stayed valid across `workon for` edits.
    let destroyed =
        world.workon(&proj).args(["destroy", &ws_id, "--json"]).assert().success().get_output().stdout.clone();
    let report: serde_json::Value = serde_json::from_slice(&destroyed).unwrap();
    assert_eq!(report["removed"], true, "{report}");
    assert_eq!(report["saved"], serde_json::json!([]), "{report}");
    assert_removed_soon(&ws_dir);
}

#[test]
fn for_subcommand_refuses_tampered_workon_json() {
    let world = World::new();
    let proj = world.project(&[]);
    let created = create_json(&world, &proj, "tampered");
    let ws_id = created["ws_id"].as_str().unwrap().to_string();
    let ws_dir = PathBuf::from(created["path"].as_str().unwrap());

    let meta_path = ws_dir.join(".workon.json");
    let orig = std::fs::read_to_string(&meta_path).unwrap();
    let mut parsed: serde_json::Value = serde_json::from_str(&orig).unwrap();
    parsed["user_note"] = serde_json::json!("do not erase");
    let edited = serde_json::to_string_pretty(&parsed).unwrap();
    std::fs::write(&meta_path, &edited).unwrap();

    world
        .workon(&proj)
        .args(["for", &ws_id, "--add", "task-1"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains(".workon.json"));
    assert_eq!(std::fs::read_to_string(&meta_path).unwrap(), edited, "user edit must remain untouched");
}

#[test]
fn for_subcommand_concurrent_writes_lose_no_labels() {
    let world = World::new();
    let proj = world.project(&[]);
    let created = create_json(&world, &proj, "concurrent");
    let ws_id = created["ws_id"].as_str().unwrap().to_string();
    let ws_dir = PathBuf::from(created["path"].as_str().unwrap());

    let mut commands = Vec::new();
    for i in 0..12 {
        let mut cmd = world.workon(&proj);
        cmd.args(["for", &ws_id, "--add", &format!("item-{i:02}")]);
        commands.push(cmd);
    }
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for mut cmd in commands {
            handles.push(scope.spawn(move || {
                cmd.assert().success();
            }));
        }
        for handle in handles {
            handle.join().expect("worker panicked");
        }
    });

    let out = world.workon(&proj).args(["for", &ws_id]).assert().success().get_output().stdout.clone();
    let mut got: Vec<String> = String::from_utf8(out).unwrap().lines().map(String::from).collect();
    got.sort();
    let expected: Vec<String> = (0..12).map(|i| format!("item-{i:02}")).collect();
    assert_eq!(got, expected, "every concurrent --add must survive");

    // Clean destroy verifies `.workon.json` is still validly sealed.
    let destroyed =
        world.workon(&proj).args(["destroy", &ws_id, "--json"]).assert().success().get_output().stdout.clone();
    let report: serde_json::Value = serde_json::from_slice(&destroyed).unwrap();
    assert_eq!(report["removed"], true, "{report}");
    assert_eq!(report["saved"], serde_json::json!([]), "{report}");
    assert_removed_soon(&ws_dir);
}

#[test]
fn list_json_includes_for_and_list_for_filters_exact_matches() {
    let world = World::new();
    let proj = world.project(&[]);

    let unset = create_json(&world, &proj, "unset");
    let unset_id = unset["ws_id"].as_str().unwrap().to_string();

    let out1 = world
        .workon(&proj)
        .args(["create", "--name", "one", "--for", "task-1", "--for", "shared", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let one_id = serde_json::from_slice::<serde_json::Value>(&out1).unwrap()["ws_id"].as_str().unwrap().to_string();

    let out2 = world
        .workon(&proj)
        .args(["create", "--name", "ten", "--for", "task-10", "--for", "shared", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let ten_id = serde_json::from_slice::<serde_json::Value>(&out2).unwrap()["ws_id"].as_str().unwrap().to_string();

    let all: Vec<serde_json::Value> =
        serde_json::from_slice(&world.workon(&proj).args(["list", "--json"]).assert().success().get_output().stdout)
            .unwrap();
    let for_of = |id: &str| {
        all.iter().find(|r| r["ws_id"].as_str() == Some(id)).unwrap_or_else(|| panic!("missing {id}"))["for"].clone()
    };
    assert_eq!(for_of(&unset_id), serde_json::json!([]));
    assert_eq!(for_of(&one_id), serde_json::json!(["task-1", "shared"]));
    assert_eq!(for_of(&ten_id), serde_json::json!(["task-10", "shared"]));

    // Exact match: "task-1" matches only `one`, never `ten` ("task-10").
    let exact: Vec<serde_json::Value> = serde_json::from_slice(
        &world.workon(&proj).args(["list", "--for", "task-1", "--json"]).assert().success().get_output().stdout,
    )
    .unwrap();
    assert_eq!(exact.len(), 1, "{exact:?}");
    assert_eq!(exact[0]["ws_id"].as_str(), Some(one_id.as_str()));

    // Shared label matches both.
    let shared: Vec<serde_json::Value> = serde_json::from_slice(
        &world.workon(&proj).args(["list", "--for", "shared", "--json"]).assert().success().get_output().stdout,
    )
    .unwrap();
    let mut shared_ids: Vec<&str> = shared.iter().filter_map(|r| r["ws_id"].as_str()).collect();
    shared_ids.sort();
    let mut want = vec![one_id.as_str(), ten_id.as_str()];
    want.sort();
    assert_eq!(shared_ids, want);

    // Case-sensitive and substring non-matches return empty.
    for miss in ["TASK-1", "task", "missing"] {
        let empty: Vec<serde_json::Value> = serde_json::from_slice(
            &world.workon(&proj).args(["list", "--for", miss, "--json"]).assert().success().get_output().stdout,
        )
        .unwrap();
        assert!(empty.is_empty(), "{miss}: {empty:?}");
    }

    // Human table mode filters too.
    let human = String::from_utf8(
        world.workon(&proj).args(["list", "--for", "task-1"]).assert().success().get_output().stdout.clone(),
    )
    .unwrap();
    assert!(human.contains(&one_id) && !human.contains(&ten_id) && !human.contains(&unset_id), "{human}");
    world
        .workon(&proj)
        .args(["list", "--for", "missing"])
        .assert()
        .success()
        .stderr(predicate::str::contains("No workspaces."));
}

#[test]
fn destroy_help_lists_exit_codes() {
    workon(&["destroy", "--help"])
        .success()
        .stdout(predicate::str::contains("Exit codes"))
        .stdout(predicate::str::contains("0"))
        .stdout(predicate::str::contains("1"))
        .stdout(predicate::str::contains("2"));
}

#[test]
fn destroy_json_reports_removed_bookmark_reason_and_already_gone() {
    // 1. Clean remove -> removed: true, bookmark: null, reason: null.
    let world = World::new();
    let proj = world.project(&[]);
    let clean = create_json(&world, &proj, "clean-json");
    let clean_id = clean["ws_id"].as_str().unwrap().to_string();
    let clean_dir = PathBuf::from(clean["path"].as_str().unwrap());

    let out = world.workon(&proj).args(["destroy", &clean_id, "--json"]).assert().success().get_output().clone();
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("clean destroy --json");
    assert_eq!(report["ws_id"], clean_id, "{report}");
    assert_eq!(report["removed"], true, "{report}");
    assert_eq!(report["already_gone"], false, "{report}");
    assert_eq!(report["bookmark"], serde_json::Value::Null, "{report}");
    assert_eq!(report["reason"], serde_json::Value::Null, "{report}");
    assert_removed_soon(&clean_dir);

    // 2. The same name, after the folder is gone, was not found. The path of a
    //    missing workspaces-folder child is still already gone.
    let again_token = world.workon(&proj).args(["destroy", &clean_id, "--json"]).assert().code(1).get_output().clone();
    let report_token: serde_json::Value = serde_json::from_slice(&again_token.stdout).expect("missing token");
    assert_eq!(report_token["ws_id"], clean_id, "{report_token}");
    assert_eq!(report_token["removed"], false, "{report_token}");
    assert_eq!(report_token["already_gone"], false, "{report_token}");
    assert!(report_token["reason"].as_str().is_some_and(|r| r.contains("was not found")), "{report_token}");

    let again_path = world
        .workon(&proj)
        .args(["destroy", clean_dir.to_str().unwrap(), "--json"])
        .assert()
        .success()
        .get_output()
        .clone();
    let report_path: serde_json::Value = serde_json::from_slice(&again_path.stdout).expect("already gone path");
    assert_eq!(report_path["removed"], false, "{report_path}");
    assert_eq!(report_path["already_gone"], true, "{report_path}");
    assert_eq!(report_path["reason"], serde_json::Value::Null, "{report_path}");

    // Without --json, a name that is not there exits 1 and says so.
    world.workon(&proj).args(["destroy", &clean_id]).assert().code(1).stderr(predicate::str::contains("was not found"));

    // 3. Dirty remove -> removed: true, bookmark: "workon/<ws_id>", reason: null.
    let dirty = create_json(&world, &proj, "dirty-json");
    let dirty_id = dirty["ws_id"].as_str().unwrap().to_string();
    let dirty_dir = PathBuf::from(dirty["path"].as_str().unwrap());
    std::fs::write(dirty_dir.join("notes.txt"), "save me\n").unwrap();

    let out_dirty = world.workon(&proj).args(["destroy", &dirty_id, "--json"]).assert().success().get_output().clone();
    let report_dirty: serde_json::Value = serde_json::from_slice(&out_dirty.stdout).expect("dirty destroy --json");
    let want_bookmark = format!("workon/{dirty_id}");
    assert_eq!(report_dirty["ws_id"], dirty_id, "{report_dirty}");
    assert_eq!(report_dirty["removed"], true, "{report_dirty}");
    assert_eq!(report_dirty["already_gone"], false, "{report_dirty}");
    assert_eq!(report_dirty["bookmark"], want_bookmark, "{report_dirty}");
    assert_eq!(report_dirty["saved"], serde_json::json!([want_bookmark]), "{report_dirty}");
    assert_eq!(report_dirty["reason"], serde_json::Value::Null, "{report_dirty}");
    assert_removed_soon(&dirty_dir);

    // 4. Kept workspace (refused by before-destroy) -> exit 1 + JSON object with removed: false and reason.
    let (gate_world, gate_proj, gate_ws) = world_with_a_workspace("before-destroy \"gate\"", "echo busy; exit 4");
    let out_kept = gate_world
        .workon(&gate_proj)
        .args(["destroy", gate_ws.to_str().unwrap(), "--json"])
        .assert()
        .code(1)
        .get_output()
        .clone();
    let report_kept: serde_json::Value = serde_json::from_slice(&out_kept.stdout).expect("kept destroy --json");
    assert_eq!(report_kept["removed"], false, "{report_kept}");
    assert_eq!(report_kept["already_gone"], false, "{report_kept}");
    assert_eq!(report_kept["bookmark"], serde_json::Value::Null, "{report_kept}");
    assert!(
        report_kept["reason"].as_str().is_some_and(|r| r.contains("exited with status 4")),
        "reason should explain why it was kept: {report_kept}"
    );
    assert!(gate_ws.is_dir(), "refused workspace must remain on disk");

    // 5. Missing path outside ~/.worktrees (e.g. a typo) is NOT treated as already gone: exit 1 + JSON reason.
    let out_typo =
        world.workon(&proj).args(["destroy", "./no-such-ws", "--json"]).assert().code(1).get_output().clone();
    let report_typo: serde_json::Value = serde_json::from_slice(&out_typo.stdout).expect("typo destroy --json");
    assert_eq!(report_typo["removed"], false, "{report_typo}");
    assert_eq!(report_typo["already_gone"], false, "{report_typo}");
    assert!(report_typo["reason"].as_str().is_some_and(|r| r.contains("does not exist")), "{report_typo}");
}

#[test]
fn old_workon_json_without_for_keeps_working() {
    let world = World::new();
    let proj = world.project(&[]);
    let created = create_json(&world, &proj, "legacy");
    let ws_id = created["ws_id"].as_str().unwrap().to_string();
    let ws_dir = PathBuf::from(created["path"].as_str().unwrap());

    // Simulate an older workon's `.workon.json` (no `for` key, no `meta_sha256`).
    let old_json = serde_json::json!({
        "base": "deadbeef",
        "config": null,
        "name": "legacy",
        "ws_id": ws_id,
        "ws_dir": ws_dir.to_string_lossy(),
        "resources": [],
        "env": {},
        "session_env": {}
    });
    std::fs::write(ws_dir.join(".workon.json"), serde_json::to_string_pretty(&old_json).unwrap()).unwrap();

    // `list --json` and `for` read empty labels.
    let rows: Vec<serde_json::Value> =
        serde_json::from_slice(&world.workon(&proj).args(["list", "--json"]).assert().success().get_output().stdout)
            .unwrap();
    let row = rows.iter().find(|r| r["ws_id"].as_str() == Some(ws_id.as_str())).expect("legacy row");
    assert_eq!(row["for"], serde_json::json!([]));
    world.workon(&proj).args(["for", &ws_id]).assert().success().stdout("");

    // `workon for --add` upgrades it cleanly with a valid `meta_sha256`, and destroy succeeds.
    world.workon(&proj).args(["for", &ws_id, "--add", "migrated"]).assert().success();
    world.workon(&proj).args(["for", &ws_id]).assert().success().stdout("migrated\n");
    let destroyed =
        world.workon(&proj).args(["destroy", &ws_id, "--json"]).assert().success().get_output().stdout.clone();
    let report: serde_json::Value = serde_json::from_slice(&destroyed).unwrap();
    assert_eq!(report["removed"], true, "{report}");
    assert_eq!(report["saved"], serde_json::json!([]), "{report}");
    assert_removed_soon(&ws_dir);
}

/// A project with a real `python3 -m venv` in `.venv`, or `None` without a
/// `python3` that can make one.
fn project_with_venv(world: &World, include: Option<&str>) -> Option<PathBuf> {
    let proj = world.project(&[(".gitignore", ".venv/\n")]);
    let made = std::process::Command::new("python3")
        .args(["-m", "venv", "--without-pip", ".venv"])
        .current_dir(&proj)
        .status();
    if !made.is_ok_and(|status| status.success()) {
        eprintln!("skipped: python3 cannot make a venv here");
        return None;
    }
    if let Some(include) = include {
        std::fs::write(proj.join(".worktreeinclude"), include).unwrap();
    }
    Some(proj)
}

/// The workspace's `bin/python` runs as that venv's interpreter, and is the
/// same link, or file, as the source's.
fn assert_copied_venv_runs(include: Option<&str>) {
    let world = World::new();
    let Some(proj) = project_with_venv(&world, include) else {
        return;
    };
    let report = create_json(&world, &proj, "");
    let venv = Path::new(report["path"].as_str().unwrap()).join(".venv");
    let python = venv.join("bin/python");
    assert_eq!(std::fs::read_link(&python).ok(), std::fs::read_link(proj.join(".venv/bin/python")).ok());
    let out = std::process::Command::new(&python).args(["-c", "import sys; print(sys.prefix)"]).output();
    let out = out.unwrap_or_else(|err| panic!("{} does not run: {err}", python.display()));
    assert!(out.status.success(), "{out:?}");
    let prefix = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    assert_eq!(prefix.canonicalize().unwrap(), venv.canonicalize().unwrap());
}

#[test]
fn a_venv_copied_by_default_runs_its_python() {
    assert_copied_venv_runs(None);
}

#[test]
fn a_venv_listed_in_worktreeinclude_runs_its_python() {
    assert_copied_venv_runs(Some(".venv/\n"));
}

/// A file outside the workspace, as it was before `create`.
struct Outside(PathBuf, Option<(Vec<u8>, u32, std::time::SystemTime)>);

impl Outside {
    fn seen(path: PathBuf) -> Self {
        let now = Self::read(&path);
        Self(path, now)
    }

    fn read(path: &Path) -> Option<(Vec<u8>, u32, std::time::SystemTime)> {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(path).ok()?;
        Some((std::fs::read(path).ok()?, meta.permissions().mode(), meta.modified().unwrap()))
    }

    fn assert_untouched(&self) {
        assert_eq!(Self::read(&self.0), self.1, "{} was written from the workspace", self.0.display());
    }
}

/// How `.env.testing`, which Laravel setup writes, reaches the file `beyond` the workspace.
enum EnvLink {
    IntoSource,
    Committed,
    RelativeOut,
    Chain,
    Dangling,
}

fn assert_env_link_is_replaced(kind: EnvLink) {
    use std::os::unix::fs::symlink;

    let world = World::new();
    let proj = world.project(&[
        (".gitignore", ".env.testing\nhop\nshared/\n"),
        ("artisan", "#!/usr/bin/env php\n"),
        ("phpunit.xml", "<env name=\"DB_CONNECTION\" value=\"pgsql\"/>\n"),
    ]);
    let in_source = proj.join("shared/testing.env");
    std::fs::create_dir_all(proj.join("shared")).unwrap();
    std::fs::write(&in_source, "SHARED=1\n").unwrap();
    let beyond = world.path().join("beyond.env");
    std::fs::write(&beyond, "SHARED=1\n").unwrap();
    let link = proj.join(".env.testing");
    let (outside, include) = match kind {
        EnvLink::IntoSource => {
            symlink(&in_source, &link).unwrap();
            (in_source, Some(".env.testing\n"))
        }
        EnvLink::Committed => {
            symlink(&beyond, &link).unwrap();
            world.git(&proj, &["add", "-f", ".env.testing"]);
            world.git(&proj, &["commit", "-q", "-m", "link"]);
            world.git(&proj, &["push", "-q", "origin", "main"]);
            (beyond, None)
        }
        EnvLink::RelativeOut => {
            symlink("../beyond.env", &link).unwrap();
            (beyond, Some(".env.testing\n"))
        }
        EnvLink::Chain => {
            symlink("../beyond.env", proj.join("hop")).unwrap();
            symlink("hop", &link).unwrap();
            (beyond, Some(".env.testing\nhop\n"))
        }
        EnvLink::Dangling => {
            let missing = proj.join("shared/missing.env");
            symlink(&missing, &link).unwrap();
            (missing, Some(".env.testing\n"))
        }
    };
    if let Some(include) = include {
        std::fs::write(proj.join(".worktreeinclude"), include).unwrap();
    }
    let had_contents = outside.exists();
    let outside = Outside::seen(outside);

    let report = create_json(&world, &proj, "");

    outside.assert_untouched();
    let env = Path::new(report["path"].as_str().unwrap()).join(".env.testing");
    assert!(std::fs::symlink_metadata(&env).unwrap().is_file(), "a regular file replaces the link");
    let written = std::fs::read_to_string(&env).unwrap();
    assert!(written.contains("DB_URL="), "{written}");
    assert_eq!(written.contains("SHARED=1"), had_contents, "{written}");
}

#[test]
fn an_env_link_into_the_source_checkout_is_replaced_not_written_through() {
    assert_env_link_is_replaced(EnvLink::IntoSource);
}

#[test]
fn a_committed_env_link_is_replaced_not_written_through() {
    assert_env_link_is_replaced(EnvLink::Committed);
}

#[test]
fn a_relative_env_link_out_is_replaced_not_written_through() {
    assert_env_link_is_replaced(EnvLink::RelativeOut);
}

#[test]
fn a_chained_env_link_is_replaced_not_written_through() {
    assert_env_link_is_replaced(EnvLink::Chain);
}

#[test]
fn a_dangling_env_link_is_replaced_not_written_through() {
    assert_env_link_is_replaced(EnvLink::Dangling);
}

/// A venv outside the workspace, reached through `.venv` or a `.pth` link, keeps
/// its files through venv repair and `destroy`.
fn assert_venv_link_is_not_repaired(listed: &str, link: &str, target: &str) {
    let world = World::new();
    let proj = world.project(&[(".gitignore", ".venv\nenvs/\n")]);
    let venv = proj.join("envs/main");
    let packages = venv.join("lib/python3/site-packages");
    std::fs::create_dir_all(venv.join("bin")).unwrap();
    std::fs::create_dir_all(&packages).unwrap();
    std::fs::write(venv.join("pyvenv.cfg"), "home = /usr/bin\n").unwrap();
    std::fs::write(venv.join("bin/activate"), format!("VIRTUAL_ENV=\"{}/.venv\"\n", proj.display())).unwrap();
    std::fs::write(proj.join("envs/shared.pth"), format!("{}/src\n", proj.display())).unwrap();
    let link = proj.join(link);
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    if link.starts_with(proj.join(".venv/lib")) {
        std::fs::create_dir_all(proj.join(".venv/bin")).unwrap();
        std::fs::write(proj.join(".venv/pyvenv.cfg"), "home = /usr/bin\n").unwrap();
        std::fs::copy(venv.join("bin/activate"), proj.join(".venv/bin/activate")).unwrap();
    }
    std::os::unix::fs::symlink(proj.join(target), &link).unwrap();
    std::fs::write(proj.join(".worktreeinclude"), listed).unwrap();
    let outside = [
        Outside::seen(venv.join("bin/activate")),
        Outside::seen(venv.join("pyvenv.cfg")),
        Outside::seen(proj.join("envs/shared.pth")),
    ];

    let report = create_json(&world, &proj, "");

    outside.iter().for_each(Outside::assert_untouched);
    let ws = PathBuf::from(report["path"].as_str().unwrap());
    assert_eq!(std::fs::read_link(ws.join(link.strip_prefix(&proj).unwrap())).unwrap(), proj.join(target));
    world.workon(&proj).args(["destroy", ws.to_str().unwrap(), "--json"]).assert().success();
    assert_removed_soon(&ws);
    outside.iter().for_each(Outside::assert_untouched);
}

#[test]
fn a_linked_venv_is_not_repaired_in_place() {
    assert_venv_link_is_not_repaired(".venv\n", ".venv", "envs/main");
}

#[test]
fn a_linked_pth_file_is_not_repaired_through() {
    assert_venv_link_is_not_repaired(".venv/\n", ".venv/lib/python3/site-packages/shared.pth", "envs/shared.pth");
}

#[test]
fn for_edits_a_workspace_that_was_moved_outside_the_worktrees_folder() {
    let world = World::new();
    let proj = world.project(&[("app.txt", "v1\n")]);
    let report = create_json(&world, &proj, "moved");
    let staging = world.path().join("staging");
    std::fs::create_dir_all(&staging).unwrap();
    let moved = staging.join("moved-ws");
    std::fs::rename(report["path"].as_str().unwrap(), &moved).unwrap();
    let moved = moved.to_str().unwrap();

    world.workon(&proj).args(["for", moved, "--add", "kept"]).assert().success();
    world.workon(&proj).args(["for", moved]).assert().success().stdout("kept\n");
}

#[test]
fn create_says_how_many_listed_files_it_copies() {
    let world = World::new();
    let proj = world.project(&[(".gitignore", ".env\nother\n")]);
    ignored_file(&proj, ".env", "A=1\n");
    ignored_file(&proj, "other", "x\n");
    ignored_file(&proj, ".worktreeinclude", ".env\n");

    let output = world.workon(&proj).args(["create", "--json"]).output().unwrap();

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("Cloning 1 gitignored files"), "{stderr}");
    assert!(!stderr.contains("Skipped"), "{stderr}");
}

/// Git is told to ignore case and workon's own matcher is not, so git lists a
/// file the patterns do not select. It stays behind and is counted.
#[test]
fn create_counts_a_file_git_matches_and_the_patterns_do_not_select() {
    let world = World::new();
    let proj = world.project(&[(".gitignore", "other\n")]);
    world.git(&proj, &["config", "core.ignorecase", "true"]);
    ignored_file(&proj, "other", "x\n");
    ignored_file(&proj, ".worktreeinclude", "OTHER\n");

    let output = world.workon(&proj).args(["create", "--json"]).output().unwrap();

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("Skipped 1 ignored file"), "{stderr}");
    assert!(!stderr.contains("Cloning"), "{stderr}");
}
