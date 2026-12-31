//! What removing a folder would lose that no commit holds: ignored files a person wrote,
//! repositories inside it, and folders jj or their repository no longer answer for.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{git_folder, listed, Folder};
use crate::support::World;
use crate::{assert_removed_soon, jj_bin, jj_in};

fn write(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn ignore(proj: &Path, patterns: &str) {
    write(proj, ".git/info/exclude", patterns);
}

fn destroy(world: &World, cwd: &Path, args: &[&str]) -> (bool, String, String) {
    let out = world.workon(cwd).arg("destroy").args(args).output().expect("destroy runs");
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (out.status.success(), text(&out.stdout), text(&out.stderr))
}

#[test]
fn an_ignored_note_is_work_in_a_jj_folder_and_a_git_worktree() {
    let Some(f) = Folder::new() else { return };
    ignore(&f.repo.proj, ".scratch/\nnotes.md\n");
    f.write("notes.md", "mine");
    assert_eq!(f.unmerged(), 1);
    std::fs::remove_file(f.dir.join("notes.md")).unwrap();
    write(&f.dir, ".scratch/deep/plan.txt", "mine");
    assert_eq!(f.unmerged(), 1);

    let (world, proj, dir) = git_folder();
    ignore(&proj, ".scratch/\n");
    write(&dir, ".scratch/plan.txt", "mine");
    assert_eq!(listed(&world, &proj, &dir), 1);
}

#[test]
fn build_output_and_unchanged_copies_are_not_work() {
    let (world, proj, dir) = git_folder();
    ignore(&proj, ".env\nCargo.toml\npackage.json\ntarget/\nnode_modules/\nodd/\n");
    write(&proj, ".env", "A=1");
    write(&dir, ".env", "A=1");
    write(&dir, "target/debug/out", "o");
    write(&dir, "web/node_modules/p/index.js", "o");
    write(&dir, "Cargo.toml", "m");
    write(&proj, "Cargo.toml", "m");
    write(&dir, "web/package.json", "m");
    write(&proj, "web/package.json", "m");
    write(&dir, "odd/CACHEDIR.TAG", "Signature: 8a477f597d28d172789f06886806bc55\n");
    write(&dir, "odd/blob", "o");
    assert_eq!(listed(&world, &proj, &dir), 0);
    write(&dir, ".env", "A=2");
    assert_eq!(listed(&world, &proj, &dir), 1, "an edited copy");
}

#[test]
fn destroy_moves_ignored_work_out_and_names_it() {
    let (world, proj, dir) = git_folder();
    ignore(&proj, ".scratch/\ntarget/\n");
    write(&dir, ".scratch/plan.txt", "mine");
    write(&dir, "target/CACHEDIR.TAG", "Signature: 8a477f597d28d172789f06886806bc55\n");
    write(&dir, "target/out", "o");
    let (ok, stdout, stderr) = destroy(&world, &proj, &["--json", dir.to_str().unwrap()]);
    assert!(ok, "{stderr}");
    let report: Value = serde_json::from_str(&stdout).unwrap();
    let kept = report["kept"].as_array().unwrap();
    assert_eq!(kept.len(), 1, "{report}");
    assert_eq!(std::fs::read_to_string(kept[0].as_str().unwrap()).unwrap(), "mine");
}

/// A clone at `dir/vendor/lib`, ignored by the folder, of a repository outside it.
pub(super) fn vendored(world: &World, proj: &Path, dir: &Path) -> PathBuf {
    let origin = world.path().join("lib-origin");
    std::fs::create_dir_all(&origin).unwrap();
    world.git(&origin, &["init", "-q", "-b", "main"]);
    world.git(&origin, &["commit", "-q", "--allow-empty", "-m", "lib"]);
    write(&origin, "lib.txt", "lib");
    world.git(&origin, &["add", "lib.txt"]);
    world.git(&origin, &["commit", "-q", "-m", "lib file"]);
    ignore(proj, "vendor/\n");
    std::fs::create_dir_all(dir.join("vendor")).unwrap();
    let clone = dir.join("vendor/lib");
    world.git(dir, &["clone", "-q", origin.to_str().unwrap(), clone.to_str().unwrap()]);
    // Only a remote on another machine counts as somewhere else.
    world.git(&clone, &["remote", "set-url", "origin", "https://example.invalid/lib.git"]);
    clone
}

#[test]
fn a_clone_with_nothing_of_its_own_loses_nothing_and_anything_else_is_kept() {
    let (world, proj, dir) = git_folder();
    let clone = vendored(&world, &proj, &dir);
    assert_eq!(listed(&world, &proj, &dir), 0, "a clean clone");
    let kept = |what: &str| assert_eq!(listed(&world, &proj, &dir), Value::Null, "{what}");

    write(&clone, "new.txt", "n");
    kept("an untracked file");
    std::fs::remove_file(clone.join("new.txt")).unwrap();

    write(&clone, "lib.txt", "changed");
    kept("a changed file");
    world.git(&clone, &["stash", "-q"]);
    kept("a stash");
    world.git(&clone, &["stash", "drop", "-q"]);
    assert_eq!(listed(&world, &proj, &dir), 0, "clean again");

    world.git(&clone, &["branch", "mine"]);
    kept("a branch the remote lacks");
    world.git(&clone, &["branch", "-qD", "mine"]);

    world.git(&clone, &["commit", "-q", "--allow-empty", "-m", "local"]);
    kept("a commit not on the remote");
    world.git(&clone, &["reset", "-q", "--hard", "origin/main"]);
    kept("that commit is still in the reflog");
    world.git(&clone, &["reflog", "expire", "--expire=all", "--all"]);
    assert_eq!(listed(&world, &proj, &dir), 0, "forgotten by git too");

    world.git(&clone, &["remote", "remove", "origin"]);
    kept("no remote");
}

#[test]
fn destroy_removes_a_folder_holding_only_a_clean_clone() {
    let (world, proj, dir) = git_folder();
    vendored(&world, &proj, &dir);
    let (ok, _, stderr) = destroy(&world, &proj, &[dir.to_str().unwrap()]);
    assert!(ok, "{stderr}");
}

#[test]
fn a_bare_repository_inside_is_noticed() {
    let (world, proj, dir) = git_folder();
    ignore(&proj, "mirror/\n");
    world.git(&dir, &["init", "-q", "--bare", "mirror"]);
    assert_eq!(listed(&world, &proj, &dir), Value::Null);
    let (ok, _, stderr) = destroy(&world, &proj, &[dir.to_str().unwrap()]);
    assert!(!ok, "{stderr}");
    assert!(dir.join("mirror/HEAD").exists());
}

#[test]
fn a_forgotten_workspace_is_removed_only_when_that_loses_nothing() {
    let Some(f) = Folder::new() else { return };
    jj_in(&f.repo.world, &f.repo.proj, &["workspace", "forget", "ws-one"]);
    f.write("new.txt", "only copy");
    let path = f.dir.to_str().unwrap().to_string();
    let (ok, _, stderr) = destroy(&f.repo.world, &f.repo.proj, &[&path]);
    assert!(!ok, "{stderr}");
    assert!(stderr.contains("new.txt") && stderr.contains("--no-save"), "{stderr}");
    assert!(f.dir.join("new.txt").exists());

    std::fs::remove_file(f.dir.join("new.txt")).unwrap();
    let (ok, _, stderr) = destroy(&f.repo.world, &f.repo.proj, &[&path]);
    assert!(ok, "{stderr}");
    assert_removed_soon(&f.dir);
}

#[test]
fn a_folder_whose_repository_is_gone_lists_its_files_and_goes_only_when_it_has_none() {
    let (world, proj, dir) = git_folder();
    std::fs::remove_dir_all(&proj).unwrap();
    let path = dir.to_str().unwrap().to_string();
    let cwd = world.path();
    let (ok, _, stderr) = destroy(&world, &cwd, &[&path]);
    assert!(!ok, "{stderr}");
    assert!(stderr.contains("app.txt") && stderr.contains("repository is gone"), "{stderr}");
    assert!(dir.join("app.txt").exists());

    std::fs::remove_file(dir.join("app.txt")).unwrap();
    write(&dir, "target/CACHEDIR.TAG", "Signature: 8a477f597d28d172789f06886806bc55\n");
    write(&dir, "target/out", "o");
    let (ok, _, stderr) = destroy(&world, &cwd, &[&path]);
    assert!(ok, "{stderr}");
    assert_removed_soon(&dir);
}

#[test]
fn a_jj_operation_made_while_the_folder_was_judged_says_it_changed() {
    let Some(f) = Folder::new() else { return };
    let jj = jj_bin().expect("jj");
    let mark = f.repo.world.path().join("described");
    let body = format!(
        "case \" $* \" in *\" status \"*) if [ ! -e '{mark}' ]; then : > '{mark}'; (\n\
         unset GIT_DIR GIT_WORK_TREE GIT_ATTR_SOURCE GIT_CONFIG_GLOBAL GIT_CONFIG_NOSYSTEM\n\
         cd '{dir}' && '{jj}' describe -m late && '{jj}' new\n\
         ) >/dev/null 2>&1; fi;; esac\n\
         exec /usr/bin/git \"$@\"",
        mark = mark.display(),
        dir = f.dir.display(),
        jj = jj.display(),
    );
    f.repo.world.stubs.set("git", &body);
    let out = f.repo.world.workon(&f.repo.proj).args(["list", "--json"]).assert().success().get_output().stdout.clone();
    let rows: Vec<Value> = serde_json::from_slice(&out).unwrap();
    let row = rows.iter().find(|row| row["ws_dir"] == f.dir.to_str().unwrap()).unwrap();
    assert_eq!(row["unmerged_unknown"], "changed", "{row}");
    assert!(mark.exists());
}

#[test]
fn what_create_copied_is_not_work_until_someone_changes_it() {
    let world = World::new();
    let proj = world.project(&[(".gitignore", ".env\n")]);
    write(&proj, ".env", "A=1\n");
    let report = crate::create_json(&world, &proj, "copy");
    let dir = PathBuf::from(report["path"].as_str().expect("path"));
    assert_eq!(std::fs::read_to_string(dir.join(".env")).expect("copied"), "A=1\n");

    write(&proj, ".env", "A=2\n");
    assert_eq!(listed(&world, &proj, &dir), 1, "the only copy of what was copied");
    write(&proj, ".env", "A=1\n");
    assert_eq!(listed(&world, &proj, &dir), 0, "as the project has it");

    write(&dir, ".env", "A=3\n");
    assert_eq!(listed(&world, &proj, &dir), 1, "changed in the folder");
}
