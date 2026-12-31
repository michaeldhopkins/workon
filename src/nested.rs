//! A repository inside a workspace folder. Its history lives only there, so the folder is
//! kept unless everything in that repository is shown to be on its remote.

use std::io::{Error, ErrorKind};
use std::path::{Path, PathBuf};

/// What removing a workspace folder would take with it that nothing here can save.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Held {
    /// A repository inside the folder, relative to it.
    Repository(PathBuf),
    /// Something in the git directory kept for this folder alone.
    Admin(PathBuf),
}

/// What `path` leads to, links followed; `None` when nothing is there.
fn leads_to(path: &Path) -> Result<Option<std::fs::Metadata>, Error> {
    match std::fs::metadata(path) {
        Ok(found) => Ok(Some(found)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// Whether `dir` looks like a repository with no working folder. The one answer for both
/// sides: what this says is judged by [`find`] is what [`crate::ignored::lost`] leaves to it,
/// so an error must keep the folder.
pub(crate) fn is_bare(dir: &Path) -> Result<bool, Error> {
    if dir.file_name().is_none_or(|name| name.eq_ignore_ascii_case(".git")) {
        return Ok(false);
    }
    // By the names as listed: a file system that ignores case also opens `head` as `HEAD`.
    let mut parts = 0;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let part = if name == "HEAD" {
            leads_to(&entry.path())?.is_some_and(|found| found.is_file())
        } else if name == "objects" || name == "refs" {
            leads_to(&entry.path())?.is_some_and(|found| found.is_dir())
        } else {
            false
        };
        parts += usize::from(part);
    }
    Ok(parts == 3)
}

/// The first repository below `root` that removing `root` could lose something of, or else
/// what its git directory holds that nothing else does. `root`'s own `.git` and `.jj` are the
/// workspace's. Links are not followed: removing one removes nothing behind it.
pub(crate) fn find(root: &Path) -> Result<Option<Held>, Error> {
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            // A directory that went while the folder was read is not one that holds nothing.
            Err(err) if err.kind() == ErrorKind::NotFound && folder == root => continue,
            Err(err) => return Err(err),
        };
        let mut repository = false;
        let mut bare_names = 0;
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            // Stricter than the file system: git opens `.GIT` where case is ignored.
            if name.eq_ignore_ascii_case(".git") || name.eq_ignore_ascii_case(".jj") {
                repository |= folder != root;
            } else {
                // Only a reason to ask: these are the names `is_bare` counts.
                bare_names += usize::from(name == "HEAD" || name == "objects" || name == "refs");
                if entry.file_type()?.is_dir() {
                    folders.push(entry.path());
                }
            }
        }
        repository |= folder != root && bare_names == 3 && is_bare(&folder)?;
        if repository && !crate::unmerged::loses_nothing(&folder) {
            return Ok(Some(Held::Repository(folder.strip_prefix(root).unwrap_or(&folder).to_path_buf())));
        }
    }
    Ok(crate::admin::unclaimed_behind(root)?.map(Held::Admin))
}

/// Why `destroy` must keep the folder at `root`: what is inside cannot be saved. Asked
/// after the `before-destroy` hook, which may clear the folders that hold one.
pub(crate) fn must_hold_none(root: &Path) -> Result<(), String> {
    match find(root) {
        Ok(None) => Ok(()),
        Ok(Some(Held::Repository(at))) => {
            Err(format!("it holds another repository at {}, which workon cannot save", at.display()))
        }
        // DRAFT
        Ok(Some(Held::Admin(at))) => Err(match crate::admin::live_checkout(&at) {
            Some(inner) => format!(
                "the workspace at {} keeps its git directory inside this one's. Remove that one first: workon destroy {}",
                inner.display(),
                crate::teardown_words::shell_word(&inner.display().to_string())
            ),
            None => format!("removing it would delete {}, which workon cannot save", at.display()),
        }),
        Err(err) => Err(format!("cannot look for repositories in it: {err}")),
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::ignored::{Known, Wanted};

    /// Put the `kind`th odd entry at `at`.
    fn make(kind: usize, at: &Path, outside: &Path) {
        use std::os::unix::fs::symlink;
        match kind {
            1 => std::fs::write(at, "x").unwrap(),
            2 => {
                std::fs::create_dir(at).unwrap();
                std::fs::write(at.join("kept"), "x").unwrap();
            }
            3 => symlink(outside.join("file"), at).unwrap(),
            4 => symlink(outside, at).unwrap(),
            5 => symlink(outside.join("nothing"), at).unwrap(),
            6 => symlink(at, at).unwrap(),
            _ => {}
        }
    }

    fn files_under(dir: &Path, root: &Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                files_under(&entry.path(), root, found);
            } else if entry.file_type().unwrap().is_file() {
                found.push(entry.path().strip_prefix(root).unwrap().to_string_lossy().into_owned());
            }
        }
    }

    /// Whatever a folder is made of, one that `find` does not hold has every file of it
    /// reported by `lost`: nothing is left to neither.
    #[test]
    fn every_file_is_claimed_by_one_of_the_two() {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("file"), "x").unwrap();
        for case in 0..7 * 7 * 7 {
            let root = tempfile::tempdir().unwrap();
            let odd = root.path().join("d");
            std::fs::create_dir(&odd).unwrap();
            std::fs::write(odd.join("notes"), "x").unwrap();
            for (place, name) in ["HEAD", "objects", "refs"].iter().enumerate() {
                make(case / 7usize.pow(u32::try_from(place).unwrap()) % 7, &odd.join(name), outside.path());
            }
            let Ok(None) = find(root.path()) else { continue };
            let mut every = Vec::new();
            files_under(&odd, root.path(), &mut every);
            every.sort();
            let lost = crate::ignored::lost(root.path(), &["d".to_string()], Known::Nothing, Wanted::All);
            // An error keeps the folder.
            let Ok(lost) = lost else { continue };
            assert_eq!(lost, every, "case {case}");
        }
    }
}
