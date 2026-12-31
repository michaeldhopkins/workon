//! The `.git` file a jj workspace needs so git commands work there.
//!
//! The admin directory is always a direct child of the repository's common git
//! directory (`<common>/worktrees/<id>`). A parent that is itself a worktree
//! still uses that common directory, never its own git directory.

use std::path::Path;

use anyhow::{bail, Context, Result};
use vcs_runner::run_git_utf8;

use super::path_str;

/// One line for `create` when the git link cannot be made or git cannot use it.
pub(crate) fn failure_line(err: &anyhow::Error) -> String {
    let detail = super::record::sanitize_single_line(&err.to_string());
    if detail.is_empty() {
        "git does not work in this workspace".to_string()
    } else {
        format!("git does not work in this workspace: {detail}")
    }
}

/// Point `ws_dir/.git` at a worktree admin directory under the common git dir,
/// detached at `base`. On failure, remove anything this wrote, including a
/// `.git` file that does not work.
pub(crate) fn setup(project_dir: &Path, ws_dir: &Path, ws_id: &str, base: &str) -> Result<()> {
    link(project_dir, ws_dir, ws_id, base).map_err(|err| anyhow::anyhow!("{}", failure_line(&err)))
}

fn link(project_dir: &Path, ws_dir: &Path, ws_id: &str, base: &str) -> Result<()> {
    let git_dir = crate::discover::git_common_dir(project_dir).context("could not determine .git directory")?;
    let wt_git_dir = git_dir.join("worktrees").join(ws_id);
    let written = write_link(&wt_git_dir, ws_dir, base);
    if written.is_err() {
        remove_link(ws_dir, &wt_git_dir);
    }
    written
}

/// `base` is the commit jj branched from. HEAD is that commit, not a remote
/// ref: a repo whose first remote is a stale deploy mirror used to pin every
/// worktree a thousand commits behind jj.
fn write_link(wt_git_dir: &Path, ws_dir: &Path, base: &str) -> Result<()> {
    std::fs::create_dir_all(wt_git_dir)?;
    std::fs::write(wt_git_dir.join("gitdir"), format!("{}/.git\n", path_str(ws_dir)))?;
    std::fs::write(wt_git_dir.join("commondir"), "../..\n")?;
    std::fs::write(wt_git_dir.join("HEAD"), format!("{base}\n"))?;
    std::fs::write(ws_dir.join(".git"), format!("gitdir: {}\n", path_str(wt_git_dir)))?;

    let head = run_git_utf8(ws_dir, &["rev-parse", "HEAD"]).context("git rev-parse HEAD failed")?;
    if head.trim() != base {
        bail!("git HEAD is {}, not {base}", head.trim());
    }
    Ok(())
}

fn remove_link(ws_dir: &Path, wt_git_dir: &Path) {
    let dot_git = ws_dir.join(".git");
    let points_here = std::fs::read_to_string(&dot_git)
        .ok()
        .and_then(|contents| crate::discover::parse_gitdir_file(&contents).map(str::to_string))
        .is_some_and(|raw| Path::new(&raw) == wt_git_dir);
    if points_here {
        let _ = std::fs::remove_file(dot_git);
    }
    let _ = std::fs::remove_dir_all(wt_git_dir);
}

/// Whether an admin directory can go with its folder. One that cannot stays, where
/// `git worktree prune` finds it; `destroy` has kept the folder before this is reached.
fn holds_nothing_else(admin: &Path) -> bool {
    matches!(crate::admin::unclaimed(admin), Ok(None))
}

/// Drop `<common>/.git/worktrees/<name>` when the workspace goes away.
pub(crate) fn remove_admin_dir(project_dir: &Path, name: &str) {
    if let Ok(git_dir) = crate::discover::git_common_dir(project_dir) {
        let admin = git_dir.join("worktrees").join(name);
        if holds_nothing_else(&admin) {
            let _ = std::fs::remove_dir_all(admin);
        }
    }
}

/// Remove a worktree admin directory whose checkout is no longer there. One whose checkout
/// is there belongs to someone else and stays.
pub(crate) fn remove_if_checkout_gone(admin: &Path) -> Result<()> {
    let checkout = std::fs::read_to_string(admin.join("gitdir")).ok();
    if checkout.is_some_and(|line| admin.join(line.trim_end_matches(['\r', '\n'])).exists()) {
        return Ok(());
    }
    if !holds_nothing_else(admin) {
        return Ok(());
    }
    match std::fs::remove_dir_all(admin) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
            Err(err).with_context(|| format!("cannot remove {}", admin.display()))
        }
        _ => Ok(()),
    }
}

/// [`remove_if_checkout_gone`] for the entry called `name` in `project_dir`.
pub(crate) fn remove_admin_dir_if_checkout_gone(project_dir: &Path, name: &str) -> Result<()> {
    let git_dir = crate::discover::git_common_dir(project_dir);
    git_dir.map_or(Ok(()), |git_dir| remove_if_checkout_gone(&git_dir.join("worktrees").join(name)))
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};

    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    /// `info/exclude` lives in the common git directory. A caller standing in a
    /// linked worktree must not write a private copy that git never reads.
    #[test]
    fn exclude_from_a_linked_worktree_is_written_in_the_common_git_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "--initial-branch=main"]);
        git(&repo, &["config", "user.email", "t@t.com"]);
        git(&repo, &["config", "user.name", "T"]);
        std::fs::write(repo.join("README"), "hi").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "init"]);
        let parent = tmp.path().join("parent");
        let parent_s = path_str(&parent);
        git(&repo, &["worktree", "add", "--detach", &parent_s, "HEAD"]);

        super::super::append_git_exclude(&parent, "only-here").unwrap();

        let exclude = std::fs::read_to_string(repo.join(".git/info/exclude")).unwrap();
        assert!(exclude.lines().any(|line| line.trim() == "only-here"), "{exclude}");
        let private = run_git_utf8(&parent, &["rev-parse", "--absolute-git-dir"]).unwrap();
        let private_exclude = Path::new(private.trim()).join("info").join("exclude");
        if private_exclude.is_file() {
            let text = std::fs::read_to_string(&private_exclude).unwrap();
            assert!(!text.lines().any(|line| line.trim() == "only-here"), "{text}");
        }
    }

    #[test]
    fn removing_an_admin_dir_takes_only_the_named_one() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "--initial-branch=main"]);
        let worktrees = repo.join(".git").join("worktrees");
        for name in ["gone", "kept"] {
            std::fs::create_dir_all(worktrees.join(name)).unwrap();
            std::fs::write(worktrees.join(name).join("HEAD"), "x").unwrap();
        }

        remove_admin_dir(&repo, "gone");

        assert!(!worktrees.join("gone").exists());
        assert!(worktrees.join("kept").join("HEAD").is_file());
    }

    #[test]
    fn a_directory_that_holds_something_else_is_not_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let admin = tmp.path().join(".git/worktrees/gone");
        std::fs::create_dir_all(tmp.path().join(".git/objects")).unwrap();
        std::fs::create_dir_all(admin.join("refs/worktree")).unwrap();
        std::fs::write(tmp.path().join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(admin.join("gitdir"), format!("{}\n", tmp.path().join("nowhere/.git").display())).unwrap();
        std::fs::write(admin.join("refs/worktree/keep"), "0".repeat(40)).unwrap();

        remove_admin_dir(tmp.path(), "gone");
        remove_if_checkout_gone(&admin).unwrap();
        assert!(admin.join("refs/worktree/keep").is_file());

        std::fs::remove_file(admin.join("refs/worktree/keep")).unwrap();
        remove_if_checkout_gone(&admin).unwrap();
        assert!(!admin.exists());
    }
}
