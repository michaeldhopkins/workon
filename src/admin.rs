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

/// A file of a worktree entry without its line end. One that cannot be read is an error.
fn line_of(entry: &Path, name: &str) -> Result<String, Error> {
    Ok(std::fs::read_to_string(entry.join(name))?.trim_end_matches(['\r', '\n']).to_string())
}

/// The folder a worktree entry says it is checked out in.
fn checkout_of(entry: &Path) -> Result<Option<PathBuf>, Error> {
    let link = entry.join(line_of(entry, "gitdir")?);
    Ok(link.file_name().filter(|name| *name == ".git").and_then(|_| link.parent()).map(Path::to_path_buf))
}

/// Whether the worktree entry at `entry` can be read in full and says its checkout is gone.
/// Anything missing or odd is not known to be gone, and `locked` is git's word for a checkout
/// that may only be out of reach.
fn checkout_is_gone(entry: &Path) -> Result<bool, Error> {
    let head = line_of(entry, "HEAD")?;
    let commit = matches!(head.len(), 40 | 64) && head.bytes().all(|byte| byte.is_ascii_hexdigit());
    let common = line_of(entry, "commondir")?;
    Ok((commit || head.starts_with("ref: refs/"))
        && !common.is_empty()
        && entry.join(common).is_dir()
        && !entry.join("locked").try_exists()?
        // The whole folder: one without its `.git` is not known to be what went.
        && match checkout_of(entry)? {
            Some(checkout) => !checkout.try_exists()?,
            None => false,
        })
}

/// A checkout still there among the entries of `worktrees`, to name in a refusal.
pub(crate) fn live_checkout(worktrees: &Path) -> Option<PathBuf> {
    let mut checkouts =
        std::fs::read_dir(worktrees).ok()?.flatten().filter_map(|entry| checkout_of(&entry.path()).ok()?);
    checkouts.find(|checkout| checkout.join(".git").exists())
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
        if !checkout_is_gone(&admin)? || unclaimed(&admin)?.is_some() {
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

    /// The entry of a nested worktree whose checkout is gone, complete as git wrote it.
    fn entry(tmp: &Path) -> (PathBuf, PathBuf) {
        let admin = tmp.join("admin");
        let child = admin.join("worktrees/child");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::write(child.join("gitdir"), format!("{}\n", tmp.join("checkout/.git").display())).unwrap();
        std::fs::write(child.join("commondir"), "../..\n").unwrap();
        std::fs::write(child.join("HEAD"), format!("{}\n", "a".repeat(40))).unwrap();
        (admin, child)
    }

    fn set(child: &Path, name: &str, text: &[u8]) {
        std::fs::write(child.join(name), text).unwrap();
    }

    #[test]
    fn a_complete_entry_whose_checkout_is_gone_goes() {
        for head in ["a".repeat(40), "b".repeat(64), "ref: refs/heads/topic".to_string()] {
            let tmp = tempfile::tempdir().unwrap();
            let (admin, child) = entry(tmp.path());
            set(&child, "HEAD", format!("{head}\n").as_bytes());
            assert_eq!(unclaimed(&admin).unwrap(), None, "{head}");
        }
    }

    /// Unknown keeps: an error or a name, never `None`.
    #[test]
    fn an_entry_that_cannot_be_read_in_full_keeps_the_folder() {
        type Change = fn(&Path, &Path);
        let changes: [(&str, Change); 17] = [
            ("no gitdir", |_, c| std::fs::remove_file(c.join("gitdir")).unwrap()),
            ("an empty gitdir", |_, c| set(c, "gitdir", b"")),
            ("a garbled gitdir", |_, c| set(c, "gitdir", b"x\n")),
            ("a gitdir that is not text", |_, c| set(c, "gitdir", &[0xff, 0xfe])),
            ("a gitdir to a folder that is not a worktree", |t, _| {
                std::fs::create_dir_all(t.join("checkout")).unwrap();
            }),
            ("a gitdir to itself", |_, c| set(c, "gitdir", b"gitdir\n")),
            ("a gitdir to its own entry", |_, c| set(c, "gitdir", b".\n")),
            ("no commondir", |_, c| std::fs::remove_file(c.join("commondir")).unwrap()),
            ("an empty commondir", |_, c| set(c, "commondir", b"\n")),
            ("a commondir to nowhere", |_, c| set(c, "commondir", b"../nowhere\n")),
            ("no HEAD", |_, c| std::fs::remove_file(c.join("HEAD")).unwrap()),
            ("an empty HEAD", |_, c| set(c, "HEAD", b"")),
            ("a garbled HEAD", |_, c| set(c, "HEAD", b"x")),
            ("a HEAD cut short", |_, c| set(c, "HEAD", b"abc123\n")),
            ("a HEAD that is not text", |_, c| set(c, "HEAD", &[0xff, 0xfe])),
            ("locked", |_, c| set(c, "locked", b"on a drive that is not here\n")),
            ("a checkout that is there", |t, _| {
                std::fs::create_dir_all(t.join("checkout/.git")).unwrap();
            }),
        ];
        for (what, change) in changes {
            let tmp = tempfile::tempdir().unwrap();
            let (admin, child) = entry(tmp.path());
            change(tmp.path(), &child);
            assert!(!matches!(unclaimed(&admin), Ok(None)), "{what}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_file_in_an_entry_keeps_the_folder() {
        use std::os::unix::fs::PermissionsExt;
        for name in ["gitdir", "commondir", "HEAD"] {
            let tmp = tempfile::tempdir().unwrap();
            let (admin, child) = entry(tmp.path());
            std::fs::set_permissions(child.join(name), std::fs::Permissions::from_mode(0o000)).unwrap();
            // Root reads it anyway.
            if std::fs::read(child.join(name)).is_err() {
                assert!(!matches!(unclaimed(&admin), Ok(None)), "{name}");
            }
        }
    }

    #[test]
    fn another_worktrees_directory_goes_only_when_its_checkout_is_gone() {
        let tmp = tempfile::tempdir().unwrap();
        let (admin, _) = entry(tmp.path());
        assert_eq!(unclaimed(&admin).unwrap(), None);
        assert_eq!(live_checkout(&admin.join("worktrees")), None);
        std::fs::create_dir_all(tmp.path().join("checkout/.git")).unwrap();
        assert_eq!(unclaimed(&admin).unwrap(), Some(admin.join("worktrees")));
        assert_eq!(live_checkout(&admin.join("worktrees")), Some(tmp.path().join("checkout")));
    }
}
