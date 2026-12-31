//! Another repository inside a workspace folder. Its history lives only there, whether the
//! files around it are ignored or tracked, and workon can neither count nor save it.

use std::io::{Error, ErrorKind};
use std::path::{Path, PathBuf};

/// The first folder below `root` that holds a `.git` or `.jj`, relative to `root`.
/// `root`'s own are the workspace's. Links are not followed: removing one removes nothing
/// behind it.
pub(crate) fn find(root: &Path) -> Result<Option<PathBuf>, Error> {
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) => return Err(err),
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            // Stricter than the file system: git opens `.GIT` where case is ignored.
            if name.eq_ignore_ascii_case(".git") || name.eq_ignore_ascii_case(".jj") {
                if folder != root {
                    return Ok(Some(folder.strip_prefix(root).unwrap_or(&folder).to_path_buf()));
                }
            } else if entry.file_type()?.is_dir() {
                folders.push(entry.path());
            }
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
