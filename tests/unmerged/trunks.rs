//! Which branches count as the trunk, what a folder left behind, and why there is no number.

use std::path::Path;

use serde_json::Value;

use super::{destroyed, git_folder, listed, replaced, Folder};
use crate::support::World;

/// The row `list --json` gives the folder `dir`.
fn row(world: &World, proj: &Path, dir: &Path) -> Value {
    let out = world.workon(proj).args(["list", "--json"]).assert().success().get_output().stdout.clone();
    let rows: Vec<Value> = serde_json::from_slice(&out).expect("a json array");
    rows.into_iter().find(|row| row["ws_dir"] == dir.to_str().unwrap()).expect("the folder is listed")
}

fn why(world: &World, proj: &Path, dir: &Path) -> Value {
    let row = row(world, proj, dir);
    assert_eq!(row["unmerged"], Value::Null);
    row["unmerged_unknown"].clone()
}

#[test]
fn a_number_has_no_reason() {
    let Some(f) = Folder::new() else { return };
    let row = row(&f.repo.world, &f.repo.proj, &f.dir);
    assert_eq!(row["unmerged"], 0);
    assert_eq!(row.get("unmerged_unknown"), Some(&Value::Null));
}

#[test]
fn a_commit_on_the_local_main_that_origin_lacks_is_merged() {
    let (world, proj, dir) = git_folder();
    std::fs::write(proj.join("app.txt"), replaced("2", "two")).unwrap();
    world.git(&proj, &["commit", "-qam", "only here"]);
    world.git(&dir, &["checkout", "-q", "--detach", "main"]);
    assert_eq!(listed(&world, &proj, &dir), 0);
}

#[test]
fn a_commit_on_origins_main_that_the_local_main_lacks_is_merged() {
    let (world, proj, dir) = git_folder();
    std::fs::write(proj.join("app.txt"), replaced("2", "two")).unwrap();
    world.git(&proj, &["commit", "-qam", "published"]);
    world.git(&proj, &["push", "-q", "origin", "main"]);
    world.git(&proj, &["reset", "-q", "--hard", "HEAD^"]);
    world.git(&dir, &["checkout", "-q", "--detach", "origin/main"]);
    assert_eq!(listed(&world, &proj, &dir), 0);
}

#[test]
fn in_a_jj_folder_the_local_main_counts_as_well_as_origins() {
    let Some(f) = Folder::new() else { return };
    let base = f.jj(&["log", "--ignore-working-copy", "--no-graph", "-r", "main", "-T", "commit_id"]);
    f.repo.world.git(&f.repo.proj, &["remote", "add", "origin", "/nonexistent"]);
    f.repo.world.git(&f.repo.proj, &["update-ref", "refs/remotes/origin/main", &base]);
    f.on_trunk(|proj| std::fs::write(proj.join("t.txt"), "t").unwrap());
    f.jj(&["new", "main"]);
    assert_eq!(f.unmerged(), 0);
}

#[test]
fn commits_left_behind_are_still_counted() {
    let Some(f) = Folder::new() else { return };
    f.commit("a.txt", "a");
    f.jj(&["describe", "-r", "@-", "-m", "reworded"]);
    f.jj(&["new", "main"]);
    assert_eq!(f.unmerged(), 1, "one commit, however often it was rewritten");
    f.on_trunk(|proj| std::fs::write(proj.join("a.txt"), "a").unwrap());
    assert_eq!(f.unmerged(), 0, "until the trunk has it");
}

#[test]
fn an_abandoned_commit_is_not_left_behind() {
    let Some(f) = Folder::new() else { return };
    f.commit("a.txt", "a");
    f.jj(&["abandon", "@-"]);
    assert_eq!(f.unmerged(), 0);
}

#[test]
fn a_git_worktree_counts_what_it_checked_out_away_from() {
    let (world, proj, dir) = git_folder();
    std::fs::write(dir.join("a.txt"), "a").unwrap();
    world.git(&dir, &["add", "a.txt"]);
    world.git(&dir, &["commit", "-qm", "a"]);
    world.git(&dir, &["commit", "-q", "--amend", "-m", "a, reworded"]);
    world.git(&dir, &["checkout", "-q", "--detach", "origin/main"]);
    assert_eq!(listed(&world, &proj, &dir), 1);
}

#[test]
fn a_folder_jj_has_forgotten_is_still_judged_by_its_own_files() {
    let Some(f) = Folder::new() else { return };
    f.jj(&["status"]);
    jj_forget(&f);
    assert_eq!(f.unmerged(), 0);
    f.write("b.txt", "b");
    assert_eq!(f.unmerged(), 1);
}

#[test]
fn a_forgotten_folders_commits_are_counted() {
    let Some(f) = Folder::new() else { return };
    f.commit("a.txt", "a");
    jj_forget(&f);
    assert_eq!(f.unmerged(), 1);
}

#[test]
fn a_forgotten_folder_with_no_readable_record_says_so() {
    let Some(f) = Folder::new() else { return };
    jj_forget(&f);
    std::fs::write(f.dir.join(".jj/working_copy/checkout"), "junk").unwrap();
    assert_eq!(why(&f.repo.world, &f.repo.proj, &f.dir), "forgotten");
}

fn jj_forget(f: &Folder) {
    super::jj_in(&f.repo.world, &f.repo.proj, &["workspace", "forget", "ws-one"]);
}

#[test]
fn a_jj_folder_whose_git_link_git_cannot_use_is_still_read() {
    let Some(f) = Folder::new() else { return };
    let admin = f.repo.proj.join(".git/worktrees");
    let nested = admin.join("gone-parent/worktrees/ws-one");
    std::fs::create_dir_all(nested.parent().unwrap()).unwrap();
    std::fs::rename(admin.join("ws-one"), &nested).unwrap();
    std::fs::write(f.dir.join(".git"), format!("gitdir: {}\n", nested.display())).unwrap();
    f.commit("a.txt", "a");
    assert_eq!(f.unmerged(), 1);
}

#[test]
fn one_folder_that_cannot_be_read_leaves_the_others_their_number() {
    let (world, proj, dir) = git_folder();
    let other = world.worktrees().join("proj-ws-other");
    world.git(&proj, &["worktree", "add", "-q", "--detach", other.to_str().unwrap(), "origin/main"]);
    std::fs::write(proj.join(".git/worktrees/proj-ws-other/HEAD"), format!("{}\n", "1".repeat(40))).unwrap();
    assert_eq!(listed(&world, &proj, &dir), 0);
    assert_eq!(why(&world, &proj, &other), "missing-commit");
}

#[test]
fn every_null_says_why() {
    let (world, proj, dir) = git_folder();
    let own = world.worktrees().join("own");
    world.git(&world.path(), &["clone", "-q", proj.to_str().unwrap(), own.to_str().unwrap()]);
    assert_eq!(why(&world, &world.path(), &own), "own-repo");
    std::fs::create_dir_all(proj.join(".git/worktrees/proj-ws-git/rebase-merge")).unwrap();
    assert_eq!(why(&world, &proj, &dir), "mid-operation");
}

#[test]
fn without_a_trunk_the_reason_is_no_trunk() {
    let Some(f) = Folder::new() else { return };
    super::jj_in(&f.repo.world, &f.repo.proj, &["bookmark", "delete", "main"]);
    assert_eq!(why(&f.repo.world, &f.repo.proj, &f.dir), "no-trunk");
}

#[test]
fn destroy_says_why_it_has_no_number() {
    let Some(f) = Folder::new() else { return };
    destroyed(&f.repo.world, &f.repo.proj, &f.dir);
    let out = f
        .repo
        .world
        .workon(&f.repo.proj)
        .args(["destroy", "--json", f.dir.to_str().unwrap()])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: Value = serde_json::from_slice(&out).expect("a json object");
    assert_eq!(report["already_gone"], true);
    assert_eq!(report["unmerged_unknown"], "gone");
}
