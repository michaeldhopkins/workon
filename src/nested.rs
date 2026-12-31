//! A repository inside a workspace folder. Its history lives only there, so the folder is
//! kept unless everything in that repository is shown to be on its remote.

use std::io::{Error, ErrorKind};
use std::path::{Path, PathBuf};

/// Whether `dir` looks like a repository with no working folder.
pub(crate) fn is_bare(dir: &Path) -> bool {
    dir.file_name().is_some_and(|name| !name.eq_ignore_ascii_case(".git"))
        && dir.join("HEAD").is_file()
        && dir.join("objects").is_dir()
        && dir.join("refs").is_dir()
}

/// The first repository below `root` that removing `root` could lose something of, relative
/// to `root`. `root`'s own `.git` and `.jj` are the workspace's. Links are not followed:
/// removing one removes nothing behind it.
pub(crate) fn find(root: &Path) -> Result<Option<PathBuf>, Error> {
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) => return Err(err),
        };
        let mut repository = false;
        let mut bare_parts = 0;
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            // Stricter than the file system: git opens `.GIT` where case is ignored.
            if name.eq_ignore_ascii_case(".git") || name.eq_ignore_ascii_case(".jj") {
                repository |= folder != root;
            } else {
                let dir = entry.file_type()?.is_dir();
                bare_parts += usize::from(name == "HEAD" || (dir && (name == "objects" || name == "refs")));
                if dir {
                    folders.push(entry.path());
                }
            }
        }
        repository |= folder != root && bare_parts >= 3 && is_bare(&folder);
        if repository && !crate::unmerged::loses_nothing(root, &folder) {
            return Ok(Some(folder.strip_prefix(root).unwrap_or(&folder).to_path_buf()));
        }
    }
    Ok(None)
}

/// Why `destroy` must keep the folder at `root`: what is inside cannot be saved. Asked
/// after the `before-destroy` hook, which may clear the folders that hold one.
pub(crate) fn must_hold_none(root: &Path) -> Result<(), String> {
    match find(root) {
        Ok(None) => Ok(()),
        Ok(Some(at)) => Err(format!("it holds another repository at {}, which workon cannot save", at.display())),
        Err(err) => Err(format!("cannot look for repositories in it: {err}")),
    }
}
