//! The directory git keeps for one linked worktree, which goes when the folder does. Every
//! entry in it must be claimed here; one that is not holds something only this folder has.

use std::io::{Error, ErrorKind};
use std::path::{Path, PathBuf};

/// Files git writes there that are part of the folder's own state: its checkout, which is
/// judged with the folder, or its link to the repository. A lock is a copy being written.
const FILES: &[&str] = &[
    "HEAD",
    "HEAD.lock",
    "ORIG_HEAD",
    "FETCH_HEAD",
    "COMMIT_EDITMSG",
    "MERGE_MSG",
    "MERGE_HEAD",
    "MERGE_MODE",
    "MERGE_RR",
    "AUTO_MERGE",
    "SQUASH_MSG",
    "TAG_EDITMSG",
    "REBASE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "BISECT_ANCESTORS_OK",
    "BISECT_EXPECTED_REV",
    "BISECT_LOG",
    "BISECT_NAMES",
    "BISECT_RUN",
    "BISECT_START",
    "BISECT_TERMS",
    "commondir",
    "gitdir",
    "index",
    "index.lock",
    "config.worktree",
    "locked",
    "gitk.cache",
];

/// Whether everything under `dir` is a directory or a file `allowed` names, by its path
/// from `dir`.
fn holds_only(dir: &Path, allowed: &[&str]) -> Result<bool, Error> {
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                folders.push(entry.path());
            } else if !kind.is_file() || !allowed.iter().any(|name| entry.path() == dir.join(name)) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Whether every entry of `worktrees` belongs to a checkout that is gone and holds nothing
/// of its own.
fn only_gone_checkouts(worktrees: &Path) -> Result<bool, Error> {
    for entry in std::fs::read_dir(worktrees)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            return Ok(false);
        }
        let admin = entry.path();
        let checkout = std::fs::read_to_string(admin.join("gitdir"))?;
        if admin.join(checkout.trim_end_matches(['\r', '\n'])).try_exists()? || unclaimed(&admin)?.is_some() {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The first entry of `admin` that removing it would lose.
pub(crate) fn unclaimed(admin: &Path) -> Result<Option<PathBuf>, Error> {
    let entries = match std::fs::read_dir(admin) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        let name = entry.file_name();
        let claimed = match name.to_str() {
            // The socket and cookies of git's file watcher, there while it runs.
            Some("fsmonitor--daemon.ipc") if !kind.is_dir() => true,
            Some("fsmonitor--daemon") if kind.is_dir() => true,
            Some(name) if kind.is_file() => FILES.contains(&name) || name.starts_with("sharedindex."),
            Some("logs") if kind.is_dir() => holds_only(&path, &["HEAD"])?,
            // A ref of this worktree's own may be all that keeps a commit.
            Some("refs") if kind.is_dir() => holds_only(&path, &[])?,
            Some("info") if kind.is_dir() => holds_only(&path, &["exclude", "sparse-checkout"])?,
            // A submodule's repository, with whatever was committed in it.
            Some("modules") if kind.is_dir() => std::fs::read_dir(&path)?.next().is_none(),
            Some("worktrees") if kind.is_dir() => only_gone_checkouts(&path)?,
            _ => false,
        };
        if !claimed {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

/// [`unclaimed`] for the directory the `.git` file in `root` names, if it has one.
pub(crate) fn unclaimed_behind(root: &Path) -> Result<Option<PathBuf>, Error> {
    let link = root.join(".git");
    match std::fs::symlink_metadata(&link) {
        Ok(found) if !found.is_dir() => {}
        Ok(_) => return Ok(None),
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    }
    let text = std::fs::read_to_string(&link)?;
    match crate::discover::parse_gitdir_file(&text) {
        Some(named) => unclaimed(&root.join(named)),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(path: &str) -> bool {
        let admin = tempfile::tempdir().unwrap();
        let at = admin.path().join(path);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(at, "x").unwrap();
        unclaimed(admin.path()).unwrap().is_none()
    }

    #[test]
    fn only_what_git_keeps_of_the_checkout_itself_is_claimed() {
        for path in ["HEAD", "index", "sharedindex.abc", "logs/HEAD", "info/exclude", "info/sparse-checkout"] {
            assert!(with(path), "{path}");
        }
        for path in ["fsmonitor--daemon.ipc", "fsmonitor--daemon/cookies/1"] {
            assert!(with(path), "{path}");
        }
        for path in [
            "notes",
            "MERGE_AUTOSTASH",
            "rebase-merge/autostash",
            "modules/sub/HEAD",
            "refs/worktree/keep",
            "logs/refs/worktree/keep",
            "info/notes",
            "tool/cache",
        ] {
            assert!(!with(path), "{path}");
        }
    }

    #[test]
    fn another_worktrees_directory_goes_only_when_its_checkout_is_gone() {
        let tmp = tempfile::tempdir().unwrap();
        let child = tmp.path().join("admin/worktrees/child");
        std::fs::create_dir_all(&child).unwrap();
        let checkout = tmp.path().join("checkout");
        std::fs::write(child.join("gitdir"), format!("{}\n", checkout.display())).unwrap();
        let admin = tmp.path().join("admin");
        assert_eq!(unclaimed(&admin).unwrap(), None);
        std::fs::write(&checkout, "x").unwrap();
        assert_eq!(unclaimed(&admin).unwrap(), Some(admin.join("worktrees")));
    }
}
