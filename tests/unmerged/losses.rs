//! Ways removing a folder could lose work while it read 0, each with real git and jj.

use std::path::Path;

use serde_json::Value;

use super::{git_folder, listed, replaced, Folder};
use crate::jj_in;
use crate::support::World;

fn rows(world: &World, cwd: &Path) -> Vec<Value> {
    let out = world.workon(cwd).args(["list", "--json"]).assert().success().get_output().stdout.clone();
    serde_json::from_slice(&out).expect("a json array")
}

/// `(unmerged, unmerged_unknown)` of the folder `dir`.
fn answer(world: &World, cwd: &Path, dir: &Path) -> (Value, Value) {
    let row = rows(world, cwd).into_iter().find(|row| row["ws_dir"] == dir.to_str().unwrap());
    let row = row.expect("the folder is listed");
    (row["unmerged"].clone(), row["unmerged_unknown"].clone())
}

fn unknown(word: &str) -> (Value, Value) {
    (Value::Null, Value::from(word))
}

fn commit_with_git(world: &World, dir: &Path, name: &str) {
    std::fs::write(dir.join(name), name).unwrap();
    world.git(dir, &["add", name]);
    world.git(dir, &["commit", "-qm", name]);
}

fn leave(world: &World, dir: &Path) {
    world.git(dir, &["checkout", "-qf", "--detach", "main"]);
}

/// jj's commit under the working copy, checked out with git.
fn visit_jj_commit(f: &Folder) -> String {
    f.commit("a.txt", "a");
    let made = f.jj(&["log", "--ignore-working-copy", "--no-graph", "-r", "@-", "-T", "commit_id"]);
    f.repo.world.git(&f.dir, &["checkout", "-qf", "--detach", &made]);
    made
}

#[test]
fn a_plain_git_commit_left_behind_in_a_jj_folder_is_counted() {
    let Some(f) = Folder::new() else { return };
    commit_with_git(&f.repo.world, &f.dir, "by-git.txt");
    leave(&f.repo.world, &f.dir);
    assert_eq!(f.unmerged(), 1);
}

#[test]
fn a_jj_commit_amended_by_git_is_counted_though_it_keeps_the_change_id() {
    let Some(f) = Folder::new() else { return };
    let made = visit_jj_commit(&f);
    std::fs::write(f.dir.join("a.txt"), "amended").unwrap();
    f.repo.world.git(&f.dir, &["commit", "-qa", "--amend", "-m", "amended"]);
    let amended = f.repo.world.git(&f.dir, &["cat-file", "commit", "HEAD"]);
    assert!(amended.contains("\nchange-id "), "git kept jj's header: {amended}");
    leave(&f.repo.world, &f.dir);
    f.jj(&["abandon", &made]);
    assert_eq!(f.unmerged(), 1);
}

#[test]
fn a_commit_jj_abandoned_that_git_only_visited_is_not_counted() {
    let Some(f) = Folder::new() else { return };
    let made = visit_jj_commit(&f);
    leave(&f.repo.world, &f.dir);
    f.jj(&["abandon", &made]);
    assert_eq!(f.unmerged(), 0);
}

#[test]
fn a_rebase_that_was_aborted_keeps_its_commit() {
    let (world, proj, dir) = git_folder();
    commit_with_git(&world, &dir, "kept.txt");
    std::fs::write(proj.join("app.txt"), replaced("2", "two")).unwrap();
    world.git(&proj, &["commit", "-qam", "trunk moved"]);
    let stop = "sequence.editor=printf 'break\\n' >";
    world.git(&dir, &["-c", stop, "rebase", "-q", "-i", "main"]);
    world.git(&dir, &["rebase", "--abort"]);
    leave(&world, &dir);
    assert_eq!(listed(&world, &proj, &dir), 1);
}

#[test]
fn a_git_worktree_with_no_reflog_says_its_history_is_unread() {
    let (world, proj, dir) = git_folder();
    commit_with_git(&world, &dir, "kept.txt");
    leave(&world, &dir);
    std::fs::remove_file(proj.join(".git/worktrees/proj-ws-git/logs/HEAD")).unwrap();
    assert_eq!(answer(&world, &proj, &dir), unknown("history-unread"));
}

#[test]
fn a_reflog_line_that_cannot_be_read_says_the_history_is_unread() {
    let (world, proj, dir) = git_folder();
    std::fs::write(proj.join(".git/worktrees/proj-ws-git/logs/HEAD"), "junk\n").unwrap();
    assert_eq!(answer(&world, &proj, &dir), unknown("history-unread"));
}

/// A jj folder whose trunk ignores `secret/` and tracks `lib/code.txt`.
fn with_ignored_and_tracked() -> Option<Folder> {
    let f = Folder::new()?;
    f.on_trunk(|proj| {
        std::fs::write(proj.join(".gitignore"), "secret/\n").unwrap();
        std::fs::create_dir_all(proj.join("lib")).unwrap();
        std::fs::write(proj.join("lib/code.txt"), "code").unwrap();
    });
    f.jj(&["new", "main"]);
    assert_eq!(f.unmerged(), 0);
    Some(f)
}

#[test]
fn a_repository_anywhere_inside_the_folder_leaves_no_number() {
    for nested in ["secret/repo/.git", "secret/deep/er/.jj", "lib/.git", "lib/.jj", "secret/.GIT"] {
        let Some(f) = with_ignored_and_tracked() else { return };
        std::fs::create_dir_all(f.dir.join(nested)).unwrap();
        assert_eq!(answer(&f.repo.world, &f.repo.proj, &f.dir), unknown("nested-repo"), "{nested}");
    }
}

#[test]
fn ignored_plain_files_are_not_work() {
    let Some(f) = with_ignored_and_tracked() else { return };
    std::fs::create_dir_all(f.dir.join("secret")).unwrap();
    std::fs::write(f.dir.join("secret/notes.txt"), "notes").unwrap();
    assert_eq!(f.unmerged(), 0);
}

#[test]
fn destroy_keeps_a_folder_with_a_repository_in_it_and_says_why() {
    let Some(f) = with_ignored_and_tracked() else { return };
    f.repo.world.git(&f.dir, &["init", "-q", "secret/repo"]);
    let out = f.repo.world.workon(&f.repo.proj).args(["destroy", "--json", f.dir.to_str().unwrap()]).assert();
    let report: Value = serde_json::from_slice(&out.failure().code(1).get_output().stdout).unwrap();
    assert_eq!(report["removed"], false);
    assert_eq!(report["unmerged_unknown"], "nested-repo");
    let reason = report["reason"].as_str().unwrap();
    assert!(reason.contains("secret/repo") && reason.contains("repository"), "{reason}");
    assert!(f.dir.join("secret/repo/.git").is_dir());
}

#[test]
fn destroy_no_save_still_removes_a_folder_with_a_repository_in_it() {
    let Some(f) = with_ignored_and_tracked() else { return };
    f.repo.world.git(&f.dir, &["init", "-q", "secret/repo"]);
    f.repo.world.workon(&f.repo.proj).args(["destroy", "--no-save", f.dir.to_str().unwrap()]).assert().success();
    assert!(!f.dir.exists());
}

#[test]
fn one_repository_jj_cannot_load_does_not_empty_the_list() {
    let Some(f) = Folder::new() else { return };
    let world = &f.repo.world;
    let broken = world.path().join("broken");
    std::fs::create_dir_all(&broken).unwrap();
    world.git(&broken, &["init", "-q", "-b", "main"]);
    world.git(&broken, &["commit", "-q", "--allow-empty", "-m", "init"]);
    jj_in(world, &broken, &["git", "init", "--colocate"]);
    let other = world.worktrees().join("broken-ws-two");
    let path = other.to_str().unwrap();
    jj_in(world, &broken, &["workspace", "add", "--config", "git.colocate=false", path, "--name", "ws-two"]);
    for view in std::fs::read_dir(broken.join(".jj/repo/op_store/views")).unwrap() {
        std::fs::write(view.unwrap().path(), "junk").unwrap();
    }

    let cwd = world.path();
    assert_eq!(answer(world, &cwd, &f.dir), (Value::from(0), Value::Null));
    assert_eq!(answer(world, &cwd, &other), unknown("read-failed"));
}

/// git that, the first time workon compares files, commits in `dir` and leaves the commit.
fn commit_while_judged(world: &World, dir: &Path) {
    let mark = world.path().join("committed");
    let body = format!(
        "case \" $* \" in *\" status \"*) if [ ! -e '{mark}' ]; then : > '{mark}'; (\n\
         unset GIT_DIR GIT_WORK_TREE GIT_ATTR_SOURCE GIT_CONFIG_GLOBAL\n\
         cd '{dir}' && echo late > late.txt && /usr/bin/git add late.txt &&\n\
         /usr/bin/git commit -qm late && /usr/bin/git checkout -qf --detach main\n\
         ) >/dev/null 2>&1; fi;; esac\n\
         exec /usr/bin/git \"$@\"",
        mark = mark.display(),
        dir = dir.display(),
    );
    world.stubs.set("git", &body);
}

#[test]
fn a_git_worktree_committed_in_while_it_was_judged_says_it_changed() {
    let (world, proj, dir) = git_folder();
    commit_while_judged(&world, &dir);
    assert_eq!(answer(&world, &proj, &dir), unknown("changed"));
    assert!(world.path().join("committed").exists());
    assert_eq!(listed(&world, &proj, &dir), 1, "and the next listing counts it");
}

#[test]
fn a_jj_folder_committed_in_with_git_while_it_was_judged_says_it_changed() {
    let Some(f) = Folder::new() else { return };
    commit_while_judged(&f.repo.world, &f.dir);
    assert_eq!(answer(&f.repo.world, &f.repo.proj, &f.dir), unknown("changed"));
}
