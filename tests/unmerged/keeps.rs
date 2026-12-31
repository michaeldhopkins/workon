//! What must keep a folder: anything in it, or in its git admin directory, that nothing
//! shows to be anywhere else.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{git_folder, listed, replaced};
use crate::support::World;
use crate::JjRepo;

fn write(dir: &Path, name: &str, text: impl AsRef<[u8]>) {
    let path = dir.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// `destroy` refuses and `file` is still there.
fn destroy_keeps(world: &World, proj: &Path, dir: &Path, file: &Path) {
    world.workon(proj).arg("destroy").arg(dir).assert().failure();
    assert!(file.symlink_metadata().is_ok(), "{}", file.display());
}

#[cfg(unix)]
#[test]
fn a_bare_looking_folder_with_a_linked_part_is_judged() {
    for linked in ["objects", "refs"] {
        let (world, proj, dir) = git_folder();
        write(&proj, ".git/info/exclude", "d/\n");
        write(&dir, "d/HEAD", "x");
        write(&dir, "d/notes.md", "notes");
        let outside = world.worktrees().parent().unwrap().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(dir.join("d").join(if linked == "refs" { "objects" } else { "refs" })).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("d").join(linked)).unwrap();
        assert_eq!(listed(&world, &proj, &dir), Value::Null, "{linked}");
        destroy_keeps(&world, &proj, &dir, &dir.join("d/notes.md"));
    }
}

#[test]
fn a_deinitialized_submodules_commits_keep_the_folder() {
    let (world, proj, dir) = git_folder();
    let lib = world.worktrees().parent().unwrap().join("lib");
    std::fs::create_dir_all(&lib).unwrap();
    world.git(&lib, &["init", "-q", "-b", "main"]);
    write(&lib, "l", "l");
    world.git(&lib, &["add", "l"]);
    world.git(&lib, &["commit", "-qm", "l"]);
    const ALLOW: [&str; 2] = ["-c", "protocol.file.allow=always"];
    world.git(&proj, &[ALLOW[0], ALLOW[1], "submodule", "add", "-q", lib.to_str().unwrap(), "sub"]);
    world.git(&proj, &["commit", "-qm", "sub"]);
    world.git(&proj, &["push", "-q", "origin", "main"]);
    world.git(&dir, &["checkout", "-q", "--detach", "main"]);
    world.git(&dir, &[ALLOW[0], ALLOW[1], "submodule", "update", "-q", "--init"]);
    let sub = dir.join("sub");
    world.git(&sub, &["checkout", "-qb", "mine"]);
    write(&sub, "m", "mine");
    world.git(&sub, &["add", "m"]);
    world.git(&sub, &["commit", "-qm", "mine"]);
    world.git(&dir, &["submodule", "--quiet", "update"]);
    world.git(&dir, &["submodule", "--quiet", "deinit", "sub"]);
    assert_eq!(listed(&world, &proj, &dir), Value::Null);
    let modules = proj.join(".git/worktrees").join(dir.file_name().unwrap()).join("modules");
    destroy_keeps(&world, &proj, &dir, &modules.join("sub"));
}

#[test]
fn a_ref_of_the_worktrees_own_keeps_the_folder() {
    let (world, proj, dir) = git_folder();
    assert_eq!(listed(&world, &proj, &dir), 0);
    world.git(&dir, &["update-ref", "refs/worktree/keep", "HEAD"]);
    assert_eq!(listed(&world, &proj, &dir), Value::Null);
    destroy_keeps(&world, &proj, &dir, &dir.join("app.txt"));
}

/// Local `main` and `origin`'s, each with a commit the other lacks.
fn parted(world: &World, proj: &Path, theirs: &[(&str, &str)]) {
    world.git(proj, &["checkout", "-q", "-B", "side", "origin/main"]);
    for (name, text) in theirs {
        write(proj, name, text);
        world.git(proj, &["add", "-f", name]);
    }
    world.git(proj, &["commit", "-qm", "theirs"]);
    world.git(proj, &["push", "-q", "origin", "side:main"]);
    world.git(proj, &["checkout", "-q", "main"]);
}

#[test]
fn where_the_trunks_have_parted_a_line_counts_only_if_each_has_it() {
    let both = |theirs: &[(&str, &str)]| {
        let (world, proj, dir) = git_folder();
        write(&proj, ".git/info/exclude", "tmp/\n");
        write(&dir, "tmp/run.log", "o");
        write(&proj, ".workon-disposable", "/tmp\n");
        world.git(&proj, &["add", "-f", ".workon-disposable"]);
        world.git(&proj, &["commit", "-qm", "ours"]);
        parted(&world, &proj, theirs);
        listed(&world, &proj, &dir)
    };
    assert_eq!(both(&[("other", "o")]), 1);
    assert_eq!(both(&[(".workon-disposable", "/tmp\n")]), 0);
}

#[test]
fn a_disposable_file_that_cannot_be_used_names_nothing() {
    let long = format!("/tmp\n#{}\n", "a".repeat(64 * 1024));
    let cases: [(&str, &[u8]); 2] = [("too long", long.as_bytes()), ("not utf-8", b"/tmp\n#\xff\n")];
    for (what, text) in cases {
        let (world, proj, dir) = git_folder();
        write(&proj, ".git/info/exclude", "tmp/\n");
        write(&dir, "tmp/run.log", "o");
        write(&proj, ".workon-disposable", text);
        world.git(&proj, &["add", "-f", ".workon-disposable"]);
        world.git(&proj, &["commit", "-qm", "disposable"]);
        assert_eq!(listed(&world, &proj, &dir), 1, "{what}");
    }
}

#[cfg(unix)]
#[test]
fn a_disposable_file_that_is_a_link_names_nothing() {
    let (world, proj, dir) = git_folder();
    write(&proj, ".git/info/exclude", "tmp/\n");
    write(&dir, "tmp/run.log", "o");
    // A link is committed as its target's text, which would parse as a name.
    std::os::unix::fs::symlink("tmp", proj.join(".workon-disposable")).unwrap();
    world.git(&proj, &["add", "-f", ".workon-disposable"]);
    world.git(&proj, &["commit", "-qm", "disposable"]);
    assert_eq!(listed(&world, &proj, &dir), 1);
}

#[cfg(unix)]
#[test]
fn an_ignored_file_that_cannot_be_read_is_work() {
    use std::os::unix::fs::PermissionsExt;
    let (world, proj, dir) = git_folder();
    write(&proj, ".git/info/exclude", "secret\n");
    write(&proj, "secret", "same");
    write(&dir, "secret", "same");
    assert_eq!(listed(&world, &proj, &dir), 0);
    std::fs::set_permissions(dir.join("secret"), std::fs::Permissions::from_mode(0o000)).unwrap();
    // Root reads it anyway.
    if std::fs::read(dir.join("secret")).is_err() {
        assert_eq!(listed(&world, &proj, &dir), 1);
    }
}

/// A repository inside a folder with all it has on a remote elsewhere.
fn pushed_inside() -> (World, PathBuf, PathBuf, PathBuf) {
    let (world, proj, dir) = git_folder();
    write(&proj, ".git/info/exclude", "vendor/\n");
    let inner = dir.join("vendor/r");
    std::fs::create_dir_all(&inner).unwrap();
    world.git(&inner, &["init", "-q", "-b", "main"]);
    write(&inner, "a", replaced("2", "two"));
    world.git(&inner, &["add", "a"]);
    world.git(&inner, &["commit", "-qm", "a"]);
    world.git(&inner, &["remote", "add", "origin", "https://example.invalid/r.git"]);
    world.git(&inner, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    (world, proj, dir, inner)
}

#[test]
fn each_thing_only_a_repository_inside_has_keeps_the_folder() {
    let (world, proj, dir, _) = pushed_inside();
    assert_eq!(listed(&world, &proj, &dir), 0);
    type Change = fn(&World, &Path);
    let changes: [(&str, Change); 9] = [
        ("a tracking ref of no remote", |w, r| {
            w.git(r, &["update-ref", "refs/remotes/gone/main", "HEAD"]);
        }),
        ("an annotated tag", |w, r| {
            w.git(r, &["tag", "-a", "t", "-m", "words"]);
        }),
        ("a file assumed unchanged", |w, r| {
            w.git(r, &["update-index", "--assume-unchanged", "a"]);
        }),
        ("a file left out of the checkout", |w, r| {
            w.git(r, &["update-index", "--skip-worktree", "a"]);
        }),
        ("a staged change", |w, r| {
            let before = std::fs::read(r.join("a")).unwrap();
            write(r, "a", "staged");
            w.git(r, &["add", "a"]);
            write(r, "a", before);
        }),
        ("a hook", |_, r| write(r, ".git/hooks/pre-commit", "#!/bin/sh\n")),
        ("an LFS store", |_, r| write(r, ".git/lfs/objects/x", "x")),
        ("a linked worktree", |_, r| write(r, ".git/worktrees/w/HEAD", "x")),
        ("core.worktree", |w, r| {
            w.git(r, &["config", "core.worktree", r.to_str().unwrap()]);
        }),
    ];
    for (what, change) in changes {
        let (world, proj, dir, inner) = pushed_inside();
        change(&world, &inner);
        assert_eq!(listed(&world, &proj, &dir), Value::Null, "{what}");
    }
}

#[test]
fn a_worktree_without_jj_is_refused_before_anything_changes() {
    let Some(jj) = crate::jj_bin() else { return };
    let (world, proj, dir) = git_folder();
    world.stubs.set("jj", &format!("exec '{}' \"$@\"", jj.display()));
    let refused = world.workon(&proj).arg("destroy").arg(&dir).assert().failure();
    let said = String::from_utf8_lossy(&refused.get_output().stderr).into_owned();
    assert!(said.contains("missing .jj directory"), "{said}");
    assert!(dir.join("app.txt").exists());
    assert!(!proj.join(".jj").exists());
    world.workon(&proj).args(["destroy", "--no-save"]).arg(&dir).assert().success();
    assert!(!proj.join(".jj").exists());
    crate::assert_removed_soon(&dir);
}

/// The git directory a folder's `.git` file names.
fn admin_of(dir: &Path) -> PathBuf {
    let text = std::fs::read_to_string(dir.join(".git")).unwrap();
    PathBuf::from(text.trim_end().strip_prefix("gitdir: ").unwrap())
}

/// Until 0.33 a workspace made from inside another had its git directory inside the
/// other's.
#[test]
fn a_workspace_made_inside_another_can_go_and_then_so_can_the_other() {
    let Some(repo) = JjRepo::new() else { return };
    let create =
        |cwd: &Path, name: &str| PathBuf::from(crate::create_json(&repo.world, cwd, name)["path"].as_str().unwrap());
    let outer = create(&repo.proj, "outer");
    let inner = create(&outer, "inner");
    let made = admin_of(&inner);
    assert_eq!(made.parent(), admin_of(&outer).parent(), "registered with the project");

    let nested = admin_of(&outer).join("worktrees").join(made.file_name().unwrap());
    std::fs::create_dir_all(&nested).unwrap();
    for name in ["gitdir", "HEAD"] {
        std::fs::copy(made.join(name), nested.join(name)).unwrap();
    }
    std::fs::write(nested.join("commondir"), "../..\n").unwrap();
    std::fs::remove_dir_all(&made).unwrap();
    std::fs::write(inner.join(".git"), format!("gitdir: {}\n", nested.display())).unwrap();
    write(&inner, "edit.txt", "work");

    destroy_keeps(&repo.world, &repo.proj, &outer, &nested.join("gitdir"));
    let refused = repo.world.workon(&repo.proj).arg("destroy").arg(&outer).assert().failure();
    let said = String::from_utf8_lossy(&refused.get_output().stderr).into_owned();
    let first = format!("Remove that one first: workon destroy {}", inner.display());
    assert!(said.contains(&first), "{said}");
    assert!(outer.join(".git").exists() && inner.join("edit.txt").exists());
    for dir in [&inner, &outer] {
        repo.world.workon(&repo.proj).arg("destroy").arg(dir).assert().success();
        crate::assert_removed_soon(dir);
    }
}

/// The time a removal compares against is taken before the folder is read.
#[test]
fn a_file_written_while_a_forgotten_folder_is_read_keeps_it() {
    let Some(repo) = JjRepo::new() else { return };
    let made = crate::create_json(&repo.world, &repo.proj, "late");
    let dir = PathBuf::from(made["path"].as_str().unwrap());
    let name = dir.file_name().unwrap().to_str().unwrap().strip_prefix("proj-").unwrap().to_string();
    crate::jj_in(&repo.world, &repo.proj, &["workspace", "forget", &name]);
    assert!(!crate::jj_in(&repo.world, &repo.proj, &["workspace", "list"]).contains(&name), "{name}");
    // Written as git's answer about the folder's files is on its way back.
    let late = format!("[ -d '{0}' ] && [ ! -e '{0}/late.txt' ] && echo late > '{0}/late.txt'", dir.display());
    repo.world.stubs.set(
        "git",
        &format!("/usr/bin/git \"$@\"; code=$?\ncase \" $* \" in *' status '*) {late} ;; esac\nexit $code"),
    );
    let refused = repo.world.workon(&repo.proj).arg("destroy").arg(&dir).assert().failure();
    let said = String::from_utf8_lossy(&refused.get_output().stderr).into_owned();
    assert!(said.contains("late.txt was written after"), "{said}");
}

/// A removal of a folder whose repository is gone records when it was read.
#[cfg(unix)]
#[test]
fn a_gone_repositorys_removal_records_when_the_folder_was_read() {
    let (world, proj, dir) = git_folder();
    std::fs::remove_file(dir.join("app.txt")).unwrap();
    std::fs::rename(&proj, proj.with_extension("elsewhere")).unwrap();
    world.stubs.set("rm", "echo 'rm: held' >&2; exit 1");
    world.workon(&world.home()).arg("destroy").arg(&dir).assert().success();
    let records = world.worktrees().join(".teardown");
    let record = std::fs::read_dir(&records)
        .unwrap()
        .flatten()
        .find(|entry| entry.path().extension().is_some_and(|extension| extension == "json"));
    let text = std::fs::read_to_string(record.expect("the removal's record").path()).unwrap();
    let record: Value = serde_json::from_str(&text).unwrap();
    assert!(!record["read_from"].is_null(), "{text}");
}
