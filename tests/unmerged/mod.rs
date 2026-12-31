//! `unmerged` in `list --json` and `destroy --json`: 0 only when nothing in the folder is
//! missing from the trunk, a count otherwise, `null` when it could not be told.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::support::World;
use super::{jj_in, JjRepo};

/// The `unmerged` that `list --json` gives the one folder `dir`.
fn listed(world: &World, proj: &Path, dir: &Path) -> Value {
    let out = world.workon(proj).args(["list", "--json"]).assert().success().get_output().stdout.clone();
    let rows: Vec<Value> = serde_json::from_slice(&out).expect("a json array");
    let row = rows.iter().find(|row| row["ws_dir"] == dir.to_str().unwrap()).expect("the folder is listed");
    row.get("unmerged").expect("an unmerged field").clone()
}

fn destroyed(world: &World, proj: &Path, dir: &Path) -> Value {
    let out = world
        .workon(proj)
        .args(["destroy", "--json", dir.to_str().unwrap()])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: Value = serde_json::from_slice(&out).expect("a json object");
    report.get("unmerged").expect("an unmerged field").clone()
}

/// A jj project whose trunk is the local `main`, with `app.txt` of ten lines on it, and one
/// workspace on top.
struct Folder {
    repo: JjRepo,
    dir: PathBuf,
}

const LINES: &str = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n";

impl Folder {
    fn new() -> Option<Self> {
        let repo = JjRepo::new()?;
        std::fs::write(repo.proj.join("app.txt"), LINES).unwrap();
        jj_in(&repo.world, &repo.proj, &["commit", "-m", "lines"]);
        jj_in(&repo.world, &repo.proj, &["bookmark", "set", "main", "-r", "@-"]);
        std::fs::create_dir_all(repo.world.worktrees()).unwrap();
        let dir = repo.world.worktrees().join("proj-ws-one");
        let path = dir.to_str().unwrap().to_string();
        let add = ["workspace", "add", "--config", "git.colocate=false", &path, "--name", "ws-one", "-r", "main"];
        jj_in(&repo.world, &repo.proj, &add);
        // workon's own layout: a git link with a detached `HEAD` at the commit it began from.
        super::link_git_worktree(&repo.world, &repo.proj, &dir, "ws-one");
        let base = jj_in(
            &repo.world,
            &repo.proj,
            &["log", "--ignore-working-copy", "--no-graph", "-r", "main", "-T", "commit_id"],
        );
        std::fs::write(repo.proj.join(".git/worktrees/ws-one/HEAD"), format!("{base}\n")).unwrap();
        Some(Self { repo, dir })
    }

    fn jj(&self, args: &[&str]) -> String {
        jj_in(&self.repo.world, &self.dir, args)
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.dir.join(name), text).unwrap();
    }

    fn commit(&self, name: &str, text: &str) {
        self.write(name, text);
        self.jj(&["commit", "-m", &format!("change {name}")]);
    }

    /// A commit made on top of the trunk, in the main checkout, which becomes the trunk.
    fn on_trunk(&self, edit: impl FnOnce(&Path)) {
        let proj = &self.repo.proj;
        jj_in(&self.repo.world, proj, &["new", "main"]);
        edit(proj);
        jj_in(&self.repo.world, proj, &["commit", "-m", "trunk moved"]);
        jj_in(&self.repo.world, proj, &["bookmark", "set", "main", "-r", "@-"]);
    }

    fn unmerged(&self) -> Value {
        listed(&self.repo.world, &self.repo.proj, &self.dir)
    }

    fn operation(&self) -> String {
        jj_in(
            &self.repo.world,
            &self.repo.proj,
            &["op", "log", "--ignore-working-copy", "--no-graph", "-n1", "-T", "id"],
        )
    }
}

fn replaced(line: &str, with: &str) -> String {
    LINES.replace(&format!("\n{line}\n"), &format!("\n{with}\n"))
}

#[test]
fn an_untouched_folder_has_nothing() {
    let Some(f) = Folder::new() else { return };
    assert_eq!(f.unmerged(), 0);
}

#[test]
fn work_jj_has_not_recorded_counts_as_one_and_listing_records_nothing() {
    let Some(f) = Folder::new() else { return };
    let before = f.operation();
    f.write("notes.txt", "draft");
    assert_eq!(f.unmerged(), 1, "a new file");
    std::fs::remove_file(f.dir.join("notes.txt")).unwrap();
    f.write("app.txt", &replaced("5", "five"));
    assert_eq!(f.unmerged(), 1, "an edit");
    std::fs::remove_file(f.dir.join("app.txt")).unwrap();
    assert_eq!(f.unmerged(), 1, "a deletion");
    f.write("app.txt", LINES);
    assert_eq!(f.unmerged(), 0, "put back as it was");
    assert_eq!(f.operation(), before, "listing ran no jj operation");
}

#[test]
fn an_edit_that_keeps_size_and_mtime_is_still_seen() {
    let Some(f) = Folder::new() else { return };
    f.jj(&["status"]);
    let file = std::fs::File::options().write(true).open(f.dir.join("app.txt")).unwrap();
    let mtime = file.metadata().unwrap().modified().unwrap();
    f.write("app.txt", &replaced("5", "x"));
    file.set_modified(mtime).unwrap();
    assert_eq!(f.unmerged(), 1);
}

#[test]
fn commits_count_one_each_and_the_working_copy_one_more() {
    let Some(f) = Folder::new() else { return };
    f.commit("a.txt", "a");
    assert_eq!(f.unmerged(), 1, "the empty working-copy commit is not counted");
    f.commit("b.txt", "b");
    f.write("c.txt", "c");
    assert_eq!(f.unmerged(), 3, "unrecorded");
    f.jj(&["status"]);
    assert_eq!(f.unmerged(), 3, "recorded");
    f.write("d.txt", "d");
    assert_eq!(f.unmerged(), 3, "uncommitted work is one however much there is");
}

#[test]
fn empty_commits_are_not_counted() {
    let Some(f) = Folder::new() else { return };
    f.jj(&["commit", "-m", "nothing in it"]);
    assert_eq!(f.unmerged(), 0);
}

#[test]
fn a_copy_on_the_trunk_is_not_counted_even_when_the_trunk_edits_the_file_elsewhere() {
    let Some(f) = Folder::new() else { return };
    f.commit("app.txt", &replaced("2", "two"));
    f.on_trunk(|proj| std::fs::write(proj.join("app.txt"), replaced("2", "two")).unwrap());
    assert_eq!(f.unmerged(), 0, "the same patch");
    f.on_trunk(|proj| std::fs::write(proj.join("app.txt"), replaced("2", "two").replace("\n9\n", "\nnine\n")).unwrap());
    assert_eq!(f.unmerged(), 0, "a later change to other lines");
    f.on_trunk(|proj| std::fs::write(proj.join("app.txt"), replaced("2", "deux")).unwrap());
    assert_eq!(f.unmerged(), 1, "the lines changed since: cannot be told from replaced work");
}

#[test]
fn a_change_the_trunk_reverted_is_counted() {
    let Some(f) = Folder::new() else { return };
    f.commit("app.txt", &replaced("2", "two"));
    f.on_trunk(|proj| std::fs::write(proj.join("app.txt"), replaced("2", "two")).unwrap());
    f.on_trunk(|proj| std::fs::write(proj.join("app.txt"), LINES).unwrap());
    assert_eq!(f.unmerged(), 1);
}

#[test]
fn a_squashed_stack_is_not_counted_and_work_after_it_is() {
    let Some(f) = Folder::new() else { return };
    f.commit("app.txt", &replaced("2", "two"));
    f.commit("app.txt", &replaced("2", "deux"));
    f.commit("a.txt", "a");
    f.on_trunk(|proj| {
        std::fs::write(proj.join("app.txt"), replaced("2", "deux")).unwrap();
        std::fs::write(proj.join("a.txt"), "a").unwrap();
    });
    assert_eq!(f.unmerged(), 0, "one commit holds all three");
    f.commit("b.txt", "b");
    assert_eq!(f.unmerged(), 1);
    f.write("a.txt", "more");
    assert_eq!(f.unmerged(), 2);
}

#[test]
fn a_squashed_working_copy_is_not_counted_but_an_edit_on_it_is() {
    let Some(f) = Folder::new() else { return };
    f.write("a.txt", "a");
    f.jj(&["status"]);
    f.on_trunk(|proj| std::fs::write(proj.join("a.txt"), "a").unwrap());
    assert_eq!(f.unmerged(), 0);
    f.write("a.txt", "changed, unrecorded");
    assert_eq!(f.unmerged(), 1);
}

#[test]
fn a_stack_that_undoes_itself_is_never_nothing() {
    let Some(f) = Folder::new() else { return };
    f.commit("a.txt", "a");
    std::fs::remove_file(f.dir.join("a.txt")).unwrap();
    f.jj(&["commit", "-m", "take it back"]);
    assert_eq!(f.unmerged(), 1, "the commit that added what the trunk never had");
}

#[test]
fn an_empty_merge_is_not_counted_and_a_merge_of_unmerged_work_counts_its_commits() {
    let Some(f) = Folder::new() else { return };
    f.commit("a.txt", "a");
    f.on_trunk(|proj| std::fs::write(proj.join("t.txt"), "t").unwrap());
    f.jj(&["new", "@-", "main"]);
    assert_eq!(f.unmerged(), 1);
}

#[test]
fn a_merge_driver_in_the_repository_takes_no_part() {
    let Some(f) = Folder::new() else { return };
    f.commit("app.txt", &replaced("2", "two"));
    f.on_trunk(|proj| std::fs::write(proj.join("app.txt"), replaced("2", "deux")).unwrap());
    let git_dir = f.repo.proj.join(".git");
    std::fs::create_dir_all(git_dir.join("info")).unwrap();
    std::fs::write(git_dir.join("info/attributes"), "app.txt merge=ours\n").unwrap();
    f.repo.world.git(&f.repo.proj, &["config", "merge.ours.driver", "true"]);
    assert_eq!(f.unmerged(), 1);
}

#[test]
fn ignored_files_are_not_work() {
    let Some(f) = Folder::new() else { return };
    std::fs::create_dir_all(f.repo.proj.join(".git/info")).unwrap();
    std::fs::write(f.repo.proj.join(".git/info/exclude"), "secret\n").unwrap();
    let global = f.repo.world.home().join("global-ignore");
    std::fs::write(&global, "scratch\n").unwrap();
    f.repo.world.git(&f.repo.proj, &["config", "core.excludesFile", global.to_str().unwrap()]);
    f.write("secret", "s");
    f.write("scratch", "s");
    assert_eq!(f.unmerged(), 0);
}

#[test]
fn a_commit_made_with_git_in_a_jj_folder_is_counted() {
    let Some(f) = Folder::new() else { return };
    f.repo.world.git(&f.dir, &["read-tree", "HEAD"]);
    f.repo.world.git(&f.dir, &["commit", "-q", "--allow-empty", "-m", "by git"]);
    assert_eq!(f.unmerged(), 0, "an empty git commit");
    f.write("a.txt", "a");
    f.repo.world.git(&f.dir, &["add", "a.txt"]);
    f.repo.world.git(&f.dir, &["commit", "-q", "-m", "by git"]);
    std::fs::remove_file(f.dir.join("a.txt")).unwrap();
    assert_eq!(f.unmerged(), 1);
}

#[test]
fn without_a_trunk_it_is_null() {
    let Some(f) = Folder::new() else { return };
    jj_in(&f.repo.world, &f.repo.proj, &["bookmark", "delete", "main"]);
    assert_eq!(f.unmerged(), Value::Null);
}

#[test]
fn a_folder_jj_has_forgotten_is_null() {
    let Some(f) = Folder::new() else { return };
    jj_in(&f.repo.world, &f.repo.proj, &["workspace", "forget", "ws-one"]);
    assert_eq!(f.unmerged(), Value::Null);
}

#[test]
fn destroy_gives_the_number_list_gave() {
    let Some(f) = Folder::new() else { return };
    f.commit("a.txt", "a");
    f.commit("b.txt", "b");
    f.write("c.txt", "c");
    let before = f.unmerged();
    assert_eq!(before, 3);
    assert_eq!(destroyed(&f.repo.world, &f.repo.proj, &f.dir), before);
}

#[test]
fn a_folder_workon_has_just_made_has_nothing() {
    let Some(repo) = JjRepo::new() else { return };
    std::fs::write(repo.proj.join("app.txt"), LINES).unwrap();
    jj_in(&repo.world, &repo.proj, &["commit", "-m", "lines"]);
    jj_in(&repo.world, &repo.proj, &["bookmark", "set", "main", "-r", "@-"]);
    let out = repo.world.workon(&repo.proj).args(["create", "--json"]).assert().success().get_output().stdout.clone();
    let made: Value = serde_json::from_slice(&out).unwrap();
    let dir = PathBuf::from(made["path"].as_str().unwrap());
    assert_eq!(listed(&repo.world, &repo.proj, &dir), 0);
    assert_eq!(destroyed(&repo.world, &repo.proj, &dir), 0);
}

/// A workspace someone added with jj alone: colocated, its `HEAD` moved by jj.
#[test]
fn a_workspace_added_with_jj_alone_is_read_too() {
    let Some(f) = Folder::new() else { return };
    let dir = f.repo.world.worktrees().join("by-hand");
    jj_in(&f.repo.world, &f.repo.proj, &["workspace", "add", dir.to_str().unwrap(), "--name", "hand", "-r", "main"]);
    assert_eq!(listed(&f.repo.world, &f.repo.proj, &dir), 0);
    std::fs::write(dir.join("a.txt"), "a").unwrap();
    jj_in(&f.repo.world, &dir, &["commit", "-m", "a"]);
    assert_eq!(listed(&f.repo.world, &f.repo.proj, &dir), 1);
}

/// A git project with an `origin`, no jj anywhere, and one worktree of it.
fn git_folder() -> (World, PathBuf, PathBuf) {
    let world = World::new();
    let proj = world.project(&[("app.txt", LINES)]);
    std::fs::create_dir_all(world.worktrees()).unwrap();
    let dir = world.worktrees().join("proj-ws-git");
    world.git(&proj, &["worktree", "add", "-q", "--detach", dir.to_str().unwrap(), "origin/main"]);
    (world, proj, dir)
}

#[test]
fn a_git_worktree_counts_commits_and_uncommitted_work() {
    let (world, proj, dir) = git_folder();
    assert_eq!(listed(&world, &proj, &dir), 0);

    std::fs::write(dir.join("new.txt"), "n").unwrap();
    assert_eq!(listed(&world, &proj, &dir), 1, "untracked");
    std::fs::remove_file(dir.join("new.txt")).unwrap();

    std::fs::write(dir.join("app.txt"), replaced("2", "two")).unwrap();
    world.git(&dir, &["add", "app.txt"]);
    std::fs::write(dir.join("app.txt"), LINES).unwrap();
    assert_eq!(listed(&world, &proj, &dir), 1, "staged only");

    std::fs::write(dir.join("app.txt"), replaced("2", "two")).unwrap();
    world.git(&dir, &["commit", "-qam", "two"]);
    assert_eq!(listed(&world, &proj, &dir), 1, "committed");
    std::fs::write(dir.join("new.txt"), "n").unwrap();
    assert_eq!(listed(&world, &proj, &dir), 2);
    std::fs::remove_file(dir.join("new.txt")).unwrap();

    std::fs::write(proj.join("app.txt"), replaced("2", "two")).unwrap();
    world.git(&proj, &["commit", "-qam", "the same on main"]);
    assert_eq!(listed(&world, &proj, &dir), 1, "nothing is fetched or guessed: origin has not moved");
    world.git(&proj, &["push", "-q", "origin", "main"]);
    assert_eq!(listed(&world, &proj, &dir), 0);
}

#[test]
fn a_folder_that_is_its_own_repository_is_null() {
    let (world, proj, _) = git_folder();
    let own = world.worktrees().join("own");
    world.git(&world.path(), &["clone", "-q", proj.to_str().unwrap(), own.to_str().unwrap()]);
    assert_eq!(listed(&world, &world.path(), &own), Value::Null);
}

#[test]
fn an_attribute_committed_to_the_repository_takes_no_part() {
    let Some(f) = Folder::new() else { return };
    f.on_trunk(|proj| std::fs::write(proj.join(".gitattributes"), "app.txt merge=union\n").unwrap());
    f.jj(&["new", "main"]);
    f.commit("app.txt", &LINES.replace("\n5\n", "\n"));
    f.on_trunk(|proj| std::fs::write(proj.join("app.txt"), replaced("5", "five")).unwrap());
    assert_eq!(f.unmerged(), 1);
}

#[test]
fn a_part_of_the_folder_that_cannot_be_read_is_null() {
    use std::os::unix::fs::PermissionsExt;
    let Some(f) = Folder::new() else { return };
    let closed = f.dir.join("closed");
    std::fs::create_dir(&closed).unwrap();
    f.write("closed/work.txt", "w");
    std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o000)).unwrap();
    let got = f.unmerged();
    std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(got, Value::Null);
}

#[test]
fn another_folders_squash_does_not_clear_this_one() {
    let Some(f) = Folder::new() else { return };
    f.commit("a.txt", "a");
    let other = f.repo.world.worktrees().join("other");
    let shared = f.jj(&["log", "--ignore-working-copy", "--no-graph", "-r", "@-", "-T", "commit_id"]);
    let add = ["workspace", "add", "--config", "git.colocate=false", other.to_str().unwrap(), "--name", "other"];
    jj_in(&f.repo.world, &f.repo.proj, &[&add[..], &["-r", &shared]].concat());
    std::fs::remove_file(other.join("a.txt")).unwrap();
    std::fs::write(other.join("b.txt"), "b").unwrap();
    jj_in(&f.repo.world, &other, &["commit", "-m", "b instead of a"]);
    f.on_trunk(|proj| std::fs::write(proj.join("b.txt"), "b").unwrap());
    assert_eq!(listed(&f.repo.world, &f.repo.proj, &other), 0);
    assert_eq!(f.unmerged(), 1);
}

#[test]
fn a_git_worktree_in_the_middle_of_a_rebase_is_null() {
    let (world, proj, dir) = git_folder();
    std::fs::create_dir_all(proj.join(".git/worktrees/proj-ws-git/rebase-merge")).unwrap();
    assert_eq!(listed(&world, &proj, &dir), Value::Null);
}

#[test]
fn a_jj_project_without_a_git_directory_beside_it_is_read_too() {
    let Some(bin) = super::jj_bin() else { return };
    let (world, proj) = super::non_colocated_jj_world(&bin);
    let out = world.workon(&proj).args(["create", "--json"]).assert().success().get_output().stdout.clone();
    let made: Value = serde_json::from_slice(&out).unwrap();
    let dir = PathBuf::from(made["path"].as_str().unwrap());
    assert_eq!(listed(&world, &proj, &dir), 0);
    std::fs::write(dir.join("a.txt"), "a").unwrap();
    assert_eq!(listed(&world, &proj, &dir), 1);
}
