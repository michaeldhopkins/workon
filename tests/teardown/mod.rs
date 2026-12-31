//! `destroy` stopped or refused partway, run against the built binary. Each test works in a
//! temporary HOME (`support::World`) with a git or a jj project. A stub stops `workon`, or
//! the shell it started to delete, by signalling its own parent process.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use predicates::prelude::*;

use super::support::World;
use super::{assert_removed_soon, create_json, jj_bin, jj_in, jj_names, JjRepo};

mod unfinished;

/// The stub body that stops whoever ran the stub.
const STOP_CALLER: &str = "kill -9 $PPID; exit 1";

struct Project {
    world: World,
    proj: PathBuf,
    jj: bool,
}

struct Made {
    id: String,
    dir: PathBuf,
}

impl Project {
    fn git() -> Self {
        let world = World::new();
        let proj = world.project(&[]);
        Self { world, proj, jj: false }
    }

    fn jj() -> Option<Self> {
        let JjRepo { world, proj } = JjRepo::new()?;
        Some(Self { world, proj, jj: true })
    }

    /// Git always, jj where it is installed.
    fn both() -> Vec<Self> {
        std::iter::once(Self::git()).chain(Self::jj()).collect()
    }

    fn create(&self, name: &str) -> Made {
        let report = create_json(&self.world, &self.proj, name);
        Made {
            id: report["ws_id"].as_str().expect("ws_id").to_string(),
            dir: PathBuf::from(report["path"].as_str().expect("path")),
        }
    }

    fn destroy(&self, args: &[&str]) -> (bool, String) {
        let out = self.world.workon(&self.proj).arg("destroy").args(args).output().expect("destroy runs");
        (out.status.success(), String::from_utf8_lossy(&out.stderr).into_owned())
    }

    /// Make jj stop or fail at `workspace forget`, running `instead`.
    fn at_forget(&self, instead: &str) {
        let real = jj_bin().expect("jj");
        self.world.stubs.set(
            "jj",
            &format!("case \"$*\" in *'workspace forget'*) {instead} ;; esac\nexec '{}' \"$@\"", real.display()),
        );
    }

    /// Put the real program back after a test made its stub fail or stop.
    fn restore(&self, name: &str) {
        let real = match name {
            "jj" if self.jj => jj_bin().expect("jj").display().to_string(),
            "jj" => return self.world.stubs.set(name, "exit 1"),
            "rm" => "/bin/rm".to_string(),
            _ => return self.world.stubs.set(name, "exit 0"),
        };
        self.world.stubs.set(name, &format!("exec '{real}' \"$@\""));
    }

    fn knows(&self, made: &Made) -> bool {
        if self.jj {
            return jj_names(&self.world, &self.proj).contains(&made.id);
        }
        self.git_admin(made).exists()
    }

    fn git_admin(&self, made: &Made) -> PathBuf {
        let admins = self.proj.join(".git/worktrees");
        let by_folder = admins.join(made.dir.file_name().expect("name"));
        if by_folder.exists() {
            by_folder
        } else {
            admins.join(&made.id)
        }
    }

    fn saved_file(&self, made: &Made, file: &str) -> String {
        let branch = format!("workon/{}", made.id);
        if self.jj {
            return jj_in(&self.world, &self.proj, &["file", "show", "-r", &branch, file]);
        }
        self.world.git(&self.proj, &["show", &format!("{branch}:{file}")])
    }
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir).map(|read| read.flatten().map(|e| e.path()).collect()).unwrap_or_default()
}

fn poll(what: &str, mut done: impl FnMut() -> bool) {
    let start = std::time::Instant::now();
    while !done() {
        assert!(start.elapsed() < std::time::Duration::from_secs(10), "timed out: {what}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// The folder a removal moved the workspace to.
fn moved_folder(project: &Project) -> PathBuf {
    let found = entries(&project.world.worktrees().join(".deleting"));
    assert_eq!(found.len(), 1, "one folder being deleted: {found:?}");
    found[0].clone()
}

/// No folder, no record, and no registration is left.
fn assert_finished(project: &Project, made: &Made, context: &str) {
    assert_removed_soon(&made.dir);
    let worktrees = project.world.worktrees();
    poll(&format!("{context}: nothing left of the removal"), || {
        entries(&worktrees.join(".deleting")).is_empty() && entries(&worktrees.join(".teardown")).is_empty()
    });
    assert!(!project.knows(made), "{context}: the repository still lists the workspace");
}

fn copy_tree(from: &Path, to: &Path) {
    let status = Command::new("/bin/cp").arg("-Rp").arg(from).arg(to).stdin(Stdio::null()).status().expect("cp");
    assert!(status.success());
}

/// Where a removal can be stopped, in the order the steps run.
#[derive(Debug, Clone, Copy)]
enum Stop {
    BeforeTheFolderMoves,
    BeforeTheRepositoryForgets,
    BeforeDatabasesAreDropped,
    BeforeAnyFileIsDeleted,
    WithSomeFilesDeleted,
    AfterEveryFileIsDeleted,
}

const STOPS: [Stop; 6] = [
    Stop::BeforeTheFolderMoves,
    Stop::BeforeTheRepositoryForgets,
    Stop::BeforeDatabasesAreDropped,
    Stop::BeforeAnyFileIsDeleted,
    Stop::WithSomeFilesDeleted,
    Stop::AfterEveryFileIsDeleted,
];

fn add_database(made: &Made) {
    let path = made.dir.join(".workon.json");
    let mut meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("meta")).expect("json");
    meta["resources"] = serde_json::json!([{ "type": "postgres_db", "name": "stopped_db" }]);
    std::fs::write(&path, meta.to_string()).expect("meta");
}

/// Run `destroy` and stop it at `stop`. No program runs between the first two steps and the
/// next one, so those states are rebuilt from a run stopped at the delete.
fn stop_at(project: &Project, made: &Made, stop: Stop) {
    let early = matches!(stop, Stop::BeforeTheFolderMoves | Stop::BeforeTheRepositoryForgets);
    match stop {
        Stop::BeforeDatabasesAreDropped => {
            add_database(made);
            project.world.stubs.set("dropdb", STOP_CALLER);
        }
        Stop::WithSomeFilesDeleted => project
            .world
            .stubs
            .set("rm", &format!("/bin/rm -rf \"$3/.jj\" \"$3/.git\" \"$3/.workon.json\"; {STOP_CALLER}")),
        Stop::AfterEveryFileIsDeleted => project.world.stubs.set("rm", &format!("/bin/rm \"$@\"; {STOP_CALLER}")),
        _ => project.world.stubs.set("rm", STOP_CALLER),
    }
    let kept_admin = project.world.path().join("admin-before");
    let admin = (early && !project.jj).then(|| project.git_admin(made));
    if let Some(admin) = &admin {
        copy_tree(admin, &kept_admin);
    }
    if early && project.jj {
        project.at_forget(STOP_CALLER);
    }
    project.destroy(&[&made.id]);
    if !matches!(stop, Stop::BeforeDatabasesAreDropped) && !(early && project.jj) {
        poll("the delete ran", || !project.world.stubs.calls("rm").is_empty());
    }
    for name in ["rm", "jj", "dropdb"] {
        project.restore(name);
    }
    if let Some(admin) = &admin {
        copy_tree(&kept_admin, admin);
    }
    if matches!(stop, Stop::BeforeTheFolderMoves) {
        std::fs::rename(moved_folder(project), &made.dir).expect("move the folder back");
        if !project.jj {
            // The copied entry predates the save. A real stop here keeps the saved HEAD.
            project.world.git(&made.dir, &["reset", "-q", &format!("workon/{}", made.id)]);
        }
    }
}

#[test]
fn destroy_stopped_at_any_step_is_finished_by_the_same_command() {
    for stop in STOPS {
        for project in Project::both() {
            let context = format!("{stop:?}, jj: {}", project.jj);
            let made = project.create("work");
            std::fs::write(made.dir.join("notes.txt"), "keep me\n").expect("a new file");
            stop_at(&project, &made, stop);

            let (ok, stderr) = project.destroy(&[&made.id]);

            assert!(ok, "{context}: {stderr}");
            assert_finished(&project, &made, &context);
            assert_eq!(project.saved_file(&made, "notes.txt"), "keep me\n", "{context}");
        }
    }
}

#[test]
fn a_stopped_removal_is_also_finished_by_path_and_from_inside_the_folder() {
    for from_inside in [false, true] {
        let project = Project::git();
        let made = project.create("work");
        stop_at(&project, &made, Stop::WithSomeFilesDeleted);
        let out = if from_inside {
            project.world.workon(&moved_folder(&project)).arg("destroy").output().expect("destroy runs")
        } else {
            project.world.workon(&project.proj).arg("destroy").arg(&made.dir).output().expect("destroy runs")
        };
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_finished(&project, &made, "by path or from inside");
    }
}

#[test]
fn a_file_written_after_the_work_was_saved_is_not_deleted() {
    for project in Project::both() {
        let made = project.create("work");
        stop_at(&project, &made, Stop::BeforeAnyFileIsDeleted);
        let moved = moved_folder(&project);
        std::fs::write(moved.join("later.txt"), "new\n").expect("a later file");

        let (ok, stderr) = project.destroy(&[&made.id]);

        assert!(!ok, "{stderr}");
        assert!(moved.join("later.txt").exists(), "{stderr}");
        assert!(stderr.contains("later.txt"), "{stderr}");
        assert!(stderr.contains("--no-save"), "{stderr}");
        let (ok, stderr) = project.destroy(&[&made.id, "--no-save"]);
        assert!(ok, "{stderr}");
        assert_finished(&project, &made, "discarded");
    }
}

/// The record of a save must not outlive a failed forget and let the next destroy delete
/// whatever has been written since.
#[test]
fn a_second_destroy_after_a_failed_forget_keeps_new_work() {
    for first in [&[][..], &["--no-save"][..]] {
        let Some(project) = Project::jj() else { return };
        let made = project.create("work");
        project.at_forget("echo 'Error: forget failed' >&2; exit 1");
        let mut args = vec![made.id.as_str()];
        args.extend_from_slice(first);
        let (ok, stderr) = project.destroy(&args);
        assert!(!ok, "{stderr}");
        assert!(made.dir.join(".workon.json").exists(), "the folder is where it was: {stderr}");
        project.restore("jj");
        std::fs::write(made.dir.join("new-work.txt"), "only copy\n").expect("new work");
        jj_in(&project.world, &project.proj, &["workspace", "forget", &made.id]);

        let (ok, stderr) = project.destroy(&[made.dir.to_str().expect("utf-8")]);

        assert!(!ok, "destroy removed unsaved work: {stderr}");
        assert!(made.dir.join("new-work.txt").exists(), "{stderr}");
        assert!(stderr.contains("--no-save"), "{stderr}");
    }
}

/// An `rm` that leaves 300 locked files, after taking what workon reads to know a workspace.
const RM_REFUSES: &str = "/bin/rm -rf \"$3/.jj\" \"$3/.git\" \"$3/.workon.json\"\n\
    i=0; while [ $i -lt 300 ]; do printf 'rm: \\033[31m%s/locked-%s: Operation not permitted\\n' \"$3\" $i >&2; \
    i=$((i+1)); done; exit 1";

/// Wait for the delete shell to write its error and let go of the record.
fn wait_for_errors(project: &Project) {
    let records = project.world.worktrees().join(".teardown");
    poll("a delete error was recorded", || {
        entries(&records).iter().any(|path| {
            path.extension().is_some_and(|ext| ext == "err") && std::fs::metadata(path).is_ok_and(|m| m.len() > 0)
        })
    });
    for record in entries(&records).iter().filter(|p| p.extension().is_some_and(|ext| ext == "json")) {
        std::fs::File::open(record).expect("record").lock().expect("lock");
    }
}

#[test]
fn a_failed_delete_is_reported_briefly_and_finished_by_the_same_command() {
    for project in Project::both() {
        let made = project.create("stuck");
        project.world.stubs.set("rm", RM_REFUSES);
        let (ok, stderr) = project.destroy(&[&made.id]);
        assert!(ok, "{stderr}");
        wait_for_errors(&project);

        let listed = project.world.workon(&project.proj).arg("list").output().expect("list runs");
        let report = String::from_utf8_lossy(&listed.stderr).into_owned();
        let about: Vec<&str> =
            report.lines().filter(|line| line.contains("could not delete") || line.contains("locked-")).collect();
        assert_eq!(about.len(), 1, "one line per folder: {report}");
        assert!(about[0].len() < 600 && !report.contains('\x1b'), "{report}");
        assert!(report.contains(&format!("workon destroy {}", made.dir.display())), "{report}");

        let (ok, stderr) = project.destroy(&[&made.id]);
        assert!(!ok, "a delete that fails again says so: {stderr}");
        assert!(stderr.lines().count() < 12, "{stderr}");

        project.restore("rm");
        let (ok, stderr) = project.destroy(&[&made.id]);
        assert!(ok, "{stderr}");
        assert_finished(&project, &made, "after the files were unlocked");
        project
            .world
            .workon(&project.proj)
            .arg("list")
            .assert()
            .success()
            .stderr(predicate::str::contains("could not delete").not());
    }
}

#[test]
fn a_destroy_during_the_background_delete_waits_for_it() {
    let project = Project::git();
    let made = project.create("slow");
    project.world.stubs.set("rm", "/bin/sleep 1; exec /bin/rm \"$@\"");
    let (ok, stderr) = project.destroy(&[&made.id]);
    assert!(ok, "{stderr}");

    let (ok, stderr) = project.destroy(&[&made.id]);

    assert!(ok, "{stderr}");
    assert!(entries(&project.world.worktrees().join(".deleting")).is_empty(), "returned before the delete: {stderr}");
}

/// The commands on `text`'s lines: what follows a label such as `Destroy:`.
fn printed_commands(text: &str) -> Vec<String> {
    let labels = [
        "Attach:  ",
        "Destroy: ",
        "Look at the files: ",
        "Delete the workspace and these files: ",
        "then run: ",
        "Finish with: ",
        "Recover later with: ",
        "Unbranched commits: ",
        "Resume with: ",
    ];
    text.lines()
        .filter_map(|line| labels.iter().find_map(|label| line.split_once(label).map(|(_, rest)| rest.to_string())))
        .collect()
}

/// Run `command` as a shell would, from a directory that is not the project.
fn type_it(project: &Project, command: &str) {
    let bin = project.world.path().join("bin");
    std::fs::create_dir_all(&bin).expect("bin");
    let link = bin.join("workon");
    if !link.exists() {
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_workon"), &link).expect("a workon on PATH");
    }
    let mut env = project.world.env();
    for (key, value) in &mut env {
        if key == "PATH" {
            *value = format!("{}:{value}", bin.display());
        }
    }
    let out = Command::new("/bin/sh")
        .args(["-c", command])
        .env_clear()
        .envs(env)
        .current_dir(project.world.path())
        .stdin(Stdio::null())
        .output()
        .expect("sh runs");
    assert!(out.status.success(), "`{command}` failed: {}", String::from_utf8_lossy(&out.stderr));
}

fn type_all(project: &Project, text: &str, ran: &mut Vec<String>) {
    for command in printed_commands(text) {
        type_it(project, &command);
        ran.push(command);
    }
}

#[test]
fn every_printed_command_works_as_typed() {
    for project in Project::both() {
        let mut ran = Vec::new();

        // What `create` prints.
        let out = project.world.workon(&project.proj).args(["create", "--name", "typed"]).output().expect("create");
        type_all(&project, &String::from_utf8_lossy(&out.stderr), &mut ran);

        // What a kept workspace prints after its repository has already forgotten it.
        let made = project.create("kept");
        std::fs::write(made.dir.join("new.txt"), "x\n").expect("new");
        if project.jj {
            jj_in(&project.world, &project.proj, &["workspace", "forget", &made.id]);
        } else {
            std::fs::remove_dir_all(project.git_admin(&made)).expect("half removed");
        }
        let (ok, stderr) = project.destroy(&[made.dir.to_str().expect("utf-8")]);
        assert!(!ok, "{stderr}");
        type_all(&project, &stderr, &mut ran);
        assert_removed_soon(&made.dir);

        // What a discard prints.
        let made = project.create("discard");
        std::fs::write(made.dir.join("gone.txt"), "x\n").expect("new");
        let (ok, stderr) = project.destroy(&[&made.id, "--no-save"]);
        assert!(ok, "{stderr}");
        type_all(&project, &stderr, &mut ran);

        // What `-w` prints when its session ends.
        let out = project.world.workon(&project.proj).arg("-w").write_stdin("").output().expect("-w");
        type_all(&project, &String::from_utf8_lossy(&out.stderr), &mut ran);

        // What a failed delete prints.
        let made = project.create("locked");
        project.world.stubs.set("rm", "echo 'Operation not permitted' >&2; exit 1");
        project.destroy(&[&made.id]);
        wait_for_errors(&project);
        project.restore("rm");
        let listed = project.world.workon(&project.proj).arg("list").output().expect("list");
        type_all(&project, &String::from_utf8_lossy(&listed.stderr), &mut ran);
        assert_removed_soon(&made.dir);

        for start in ["workon attach", "workon destroy", "cd ", "&& workon -w --resume"] {
            assert!(ran.iter().any(|c| c.contains(start)), "no `{start}` command was printed: {ran:?}");
        }
    }
}

#[test]
fn a_folder_whose_name_starts_with_a_dot_is_found_by_that_name() {
    let project = Project::git();
    let dotted = project.world.path().join(".dotted");
    std::fs::rename(&project.proj, &dotted).expect("rename");
    let project = Project { proj: dotted, ..project };
    let made = project.create("work");
    let name = made.dir.file_name().expect("name").to_str().expect("utf-8");
    assert!(name.starts_with(".dotted-ws-"), "{name}");

    let (ok, stderr) = project.destroy(&[name]);

    assert!(ok, "{stderr}");
    assert_removed_soon(&made.dir);
}

/// `create` in a project that ignores `ignored` and lists `nocopy` in `.workon-nocopy`.
fn create_with_nocopy(nocopy: &str, files: &[&str]) -> (World, PathBuf, PathBuf, String) {
    let world = World::new();
    let proj = world.project(&[(".gitignore", "node_modules/\napp/\n.env\n")]);
    for file in files {
        let path = proj.join(file);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        std::fs::write(path, "x\n").expect("file");
    }
    std::fs::write(proj.join(".workon-nocopy"), nocopy).expect("nocopy");
    let out = world.workon(&proj).args(["create"]).output().expect("create");
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{stderr}");
    let ws = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    (world, proj, ws, stderr)
}

#[test]
fn a_named_path_deep_inside_a_cloned_folder_is_not_copied() {
    let (_world, _proj, ws, stderr) = create_with_nocopy(
        "node_modules/a/private\n",
        &["node_modules/a/private/secret", "node_modules/a/public", "node_modules/b/index"],
    );
    assert!(!ws.join("node_modules/a/private").exists(), "{stderr}");
    assert!(ws.join("node_modules/a/public").exists(), "{stderr}");
    assert!(ws.join("node_modules/b/index").exists(), "{stderr}");
    assert!(stderr.contains("Left out node_modules/a/private (named in .workon-nocopy)"), "{stderr}");
}

#[test]
fn a_nocopy_file_with_a_byte_order_mark_is_read() {
    let (_world, _proj, ws, stderr) = create_with_nocopy("\u{feff}node_modules\n", &["node_modules/a/index"]);
    assert!(!ws.join("node_modules").exists(), "{stderr}");
}

#[test]
fn a_name_in_the_wrong_case_refuses_the_folder_the_disk_would_open() {
    let (_world, proj, ws, stderr) = create_with_nocopy("Node_Modules/A\n", &["node_modules/a/index", ".env"]);
    // Only a disk that ignores case opens `node_modules` for `Node_Modules`.
    if proj.join("Node_Modules").exists() {
        assert!(!ws.join("node_modules/a").exists(), "{stderr}");
        assert!(stderr.contains("Left out node_modules/a (named in .workon-nocopy)"), "{stderr}");
    }
}

#[test]
fn a_bracket_in_a_name_is_part_of_the_name() {
    let (_world, _proj, ws, stderr) = create_with_nocopy("app/[id]\n", &["app/[id]/private", ".env"]);
    assert!(ws.join(".env").exists(), "{stderr}");
    assert!(!ws.join("app/[id]").exists(), "{stderr}");
}

#[test]
fn a_bracket_name_that_is_not_there_copies_nothing_and_says_why() {
    let (_world, _proj, ws, stderr) = create_with_nocopy("[Nn]ode_modules\n", &["node_modules/a/index", ".env"]);
    assert!(!ws.join(".env").exists() && !ws.join("node_modules").exists(), "{stderr}");
    assert!(stderr.contains("[Nn]ode_modules") && stderr.contains("copying nothing"), "{stderr}");
}

/// Closing the pipes (`workon destroy … | head`) must not stop the removal.
#[test]
fn closed_output_still_removes_the_workspace() {
    let world = World::new();
    let proj = world.project(&[]);
    let created = create_json(&world, &proj, "pipe");
    let id = created["ws_id"].as_str().unwrap().to_string();
    let dir = PathBuf::from(created["path"].as_str().unwrap());

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_workon"));
    cmd.env_clear().envs(world.env()).current_dir(&proj).args(["destroy", &id]);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn destroy");
    drop(child.stdout.take());
    drop(child.stderr.take());
    let status = child.wait().expect("wait for destroy");
    assert!(status.success(), "a closed pipe must not fail teardown: {status}");
    assert_removed_soon(&dir);
}

/// A name that matches nothing, and no folder of that name, was not found.
#[test]
fn an_unknown_name_is_reported_as_not_found() {
    let world = World::new();
    let proj = world.project(&[]);
    let out =
        world.workon(&proj).args(["destroy", "definitely-no-such-ws", "--json"]).assert().code(1).get_output().clone();
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(report["removed"], false, "{report}");
    assert_eq!(report["already_gone"], false, "{report}");
    assert!(report["reason"].as_str().is_some_and(|r| r.contains("was not found")), "{report}");
    world
        .workon(&proj)
        .args(["destroy", "definitely-no-such-ws"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("was not found"));
}

/// A folder sitting under the workspaces directory is found by its own name,
/// even when no registration names it.
#[test]
fn a_bare_folder_name_is_found() {
    let world = World::new();
    let proj = world.project(&[]);
    std::fs::create_dir_all(world.worktrees().join("orphan-folder")).unwrap();
    let out = world.workon(&proj).args(["destroy", "orphan-folder", "--json"]).assert().code(1).get_output().clone();
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(report["already_gone"], false, "{report}");
    assert!(report["reason"].as_str().is_some_and(|r| !r.contains("already gone")), "{report}");
    assert!(world.worktrees().join("orphan-folder").is_dir(), "the folder is still there");
}

/// Every ending, including two removals at once, leaves the workspaces folder as it was.
#[test]
fn nothing_is_left_in_the_workspaces_folder_after_removals() {
    for project in Project::both() {
        let first = project.create("first");
        let second = project.create("second");
        project.world.stubs.set("rm", "/bin/sleep 0.5; exec /bin/rm \"$@\"");
        for made in [&first, &second] {
            let (ok, stderr) = project.destroy(&[&made.id]);
            assert!(ok, "{stderr}");
        }
        poll("the workspaces folder is empty", || entries(&project.world.worktrees()).is_empty());
    }
}

#[test]
fn the_forget_commands_for_a_folder_registered_twice_work_as_typed() {
    // The message says to forget one of the two, so each is tried on its own.
    for choice in 0..2 {
        let Some(repo) = JjRepo::new() else { return };
        let project = Project { world: repo.world, proj: repo.proj, jj: true };
        let made = project.create("twice");
        std::fs::remove_dir_all(&made.dir).expect("remove");
        let _ = std::fs::remove_dir_all(project.git_admin(&made));
        let dir = made.dir.to_str().expect("utf-8");
        jj_in(&project.world, &project.proj, &["workspace", "add", "--name", "again", "-r", "main", dir]);
        std::fs::write(made.dir.join("notes.txt"), "only here\n").expect("a new file");
        let (ok, stderr) = project.destroy(&[dir]);
        assert!(!ok, "{stderr}");
        let commands: Vec<&str> = stderr.lines().filter_map(|line| line.strip_prefix("  jj -R ")).collect();
        assert_eq!(commands.len(), 2, "{stderr}");
        let command = format!("jj -R {}", commands[choice]);
        type_it(&project, &command);

        let (ok, stderr) = project.destroy(&[dir]);

        // The folder is checked out as `again`. Without that registration its files cannot
        // be saved, so it is kept and the printed commands are the way out.
        assert_eq!(ok, command.ends_with(&made.id), "after `{command}`: {stderr}");
        if !ok {
            assert!(made.dir.exists(), "{stderr}");
            type_all(&project, &stderr, &mut Vec::new());
        }
        assert_removed_soon(&made.dir);
    }
}

#[test]
fn a_file_moved_in_with_an_old_time_is_not_deleted_by_a_resumed_removal() {
    for project in Project::both() {
        let made = project.create("work");
        stop_at(&project, &made, Stop::BeforeAnyFileIsDeleted);
        let moved = moved_folder(&project);
        let file = std::fs::File::create(moved.join("old-time.txt")).expect("a file");
        file.set_modified(std::time::SystemTime::UNIX_EPOCH).expect("an old time");

        let (ok, stderr) = project.destroy(&[&made.id]);

        assert!(!ok, "{stderr}");
        assert!(moved.join("old-time.txt").exists(), "{stderr}");
    }
}

#[test]
fn a_file_written_while_the_repository_forgets_is_not_deleted() {
    let Some(project) = Project::jj() else { return };
    let made = project.create("work");
    let deleting = project.world.worktrees().join(".deleting");
    let late = format!("for d in '{}'/*; do echo late > \"$d/late.txt\"; done", deleting.display());
    project.at_forget(&late);

    let (ok, stderr) = project.destroy(&[&made.id]);

    assert!(!ok, "{stderr}");
    assert!(moved_folder(&project).join("late.txt").exists(), "{stderr}");
}

#[test]
fn a_failed_restore_keeps_the_record() {
    let Some(project) = Project::jj() else { return };
    let made = project.create("work");
    let again = format!("mkdir -p '{}/log'; echo 'Error: forget failed' >&2; exit 1", made.dir.display());
    project.at_forget(&again);

    let (ok, stderr) = project.destroy(&[&made.id]);

    assert!(!ok, "{stderr}");
    let records = entries(&project.world.worktrees().join(".teardown"));
    assert!(records.iter().any(|p| p.extension().is_some_and(|e| e == "json")), "{records:?}: {stderr}");
}

#[test]
fn a_record_that_cannot_be_read_is_named_and_not_taken_as_gone() {
    let project = Project::git();
    let made = project.create("work");
    stop_at(&project, &made, Stop::BeforeAnyFileIsDeleted);
    let records = project.world.worktrees().join(".teardown");
    for record in entries(&records).iter().filter(|p| p.extension().is_some_and(|e| e == "json")) {
        std::fs::write(record, "{\"ws_id\":").expect("truncate");
    }

    let (ok, stderr) = project.destroy(&[made.dir.to_str().expect("utf-8")]);

    assert!(!ok, "{stderr}");
    assert!(stderr.contains(".teardown"), "{stderr}");
}

#[test]
fn a_record_naming_a_folder_outside_deleting_is_not_followed() {
    let project = Project::git();
    let made = project.create("work");
    stop_at(&project, &made, Stop::BeforeAnyFileIsDeleted);
    let elsewhere = project.world.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("a folder");
    std::fs::write(elsewhere.join("keep"), "k").expect("a file");
    let records = project.world.worktrees().join(".teardown");
    for record in entries(&records).iter().filter(|p| p.extension().is_some_and(|e| e == "json")) {
        let mut body: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(record).expect("read")).expect("json");
        body["moved"] = serde_json::json!(elsewhere);
        std::fs::write(record, body.to_string()).expect("write");
    }

    let (ok, stderr) = project.destroy(&[made.dir.to_str().expect("utf-8"), "--no-save"]);

    assert!(!ok, "{stderr}");
    assert!(elsewhere.join("keep").exists(), "{stderr}");
}

#[test]
fn a_nickname_two_live_workspaces_share_does_not_reach_an_old_removal() {
    let project = Project::git();
    let old = project.create("fix");
    stop_at(&project, &old, Stop::BeforeAnyFileIsDeleted);
    let moved = moved_folder(&project);
    let live = [project.create("fix"), project.create("fix")];

    let (ok, stderr) = project.destroy(&["fix", "--no-save"]);

    assert!(!ok, "{stderr}");
    assert!(moved.exists() && live.iter().all(|made| made.dir.exists()), "{stderr}");
}

#[test]
fn two_removals_of_one_folder_are_offered_as_two_different_commands() {
    let project = Project::git();
    let made = project.create("work");
    stop_at(&project, &made, Stop::BeforeAnyFileIsDeleted);
    let records = project.world.worktrees().join(".teardown");
    let record = entries(&records).into_iter().find(|p| p.extension().is_some_and(|e| e == "json")).expect("a record");
    let mut second: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&record).expect("record")).expect("json");
    let moved = project.world.worktrees().join(".deleting").join("second");
    std::fs::create_dir(&moved).expect("a second folder");
    second["moved"] = serde_json::json!(moved);
    std::fs::write(records.join("second.json"), second.to_string()).expect("a second record");

    let (ok, stderr) = project.destroy(&[made.dir.to_str().expect("utf-8")]);

    assert!(!ok, "{stderr}");
    let commands: std::collections::BTreeSet<&str> =
        stderr.lines().filter(|line| line.trim_start().starts_with("workon destroy ")).collect();
    assert_eq!(commands.len(), 2, "{stderr}");
}
