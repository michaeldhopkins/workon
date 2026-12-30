//! A background `rm` that failed, recorded where the next command can read it.
//!
//! The record lives under the workspaces folder's `.delete-failed` directory,
//! which is not itself a workspace. The child that runs `rm` writes it, so the
//! note survives this process. [`report_pending`] prints one line per folder
//! that is still there. A folder that is gone drops its record.

use std::path::{Path, PathBuf};

use crate::delete_notice;
use crate::discover;

pub(crate) fn record_path(ws_dir: &Path) -> Option<PathBuf> {
    let parent = ws_dir.parent().filter(|parent| !parent.as_os_str().is_empty())?;
    // The name is the real path, so a symlink spelling and the canonical one share one record.
    let real = std::fs::canonicalize(ws_dir).unwrap_or_else(|_| ws_dir.to_path_buf());
    let name = delete_notice::record_name(&real.to_string_lossy());
    Some(parent.join(discover::DELETE_FAILED_DIR).join(name))
}

/// The error to show for `ws_dir`, if its folder is still there.
pub(crate) fn pending_error(ws_dir: &Path) -> Option<String> {
    if let Some(path) = record_path(ws_dir)
        && let Some(error) = error_in(&path, ws_dir)
    {
        return Some(error);
    }
    // A record written for another spelling of this folder still names it.
    let parent = ws_dir.parent().filter(|parent| !parent.as_os_str().is_empty())?;
    let entries = std::fs::read_dir(parent.join(discover::DELETE_FAILED_DIR)).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "writing") {
            continue;
        }
        if let Some(error) = error_in(&path, ws_dir) {
            return Some(error);
        }
    }
    None
}

fn error_in(path: &Path, ws_dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let (folder, error) = delete_notice::parse(&text)?;
    if !same_dir(Path::new(folder), ws_dir) {
        return None;
    }
    delete_notice::notice(ws_dir.exists(), error).map(str::to_string)
}

fn same_dir(recorded: &Path, ws_dir: &Path) -> bool {
    if recorded == ws_dir {
        return true;
    }
    match (std::fs::canonicalize(recorded), std::fs::canonicalize(ws_dir)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Print every pending failure under the workspaces folder, and drop records
/// whose folder is gone or that name no folder. Unreadable records are skipped.
pub fn report_pending() {
    let Ok(root) = discover::worktrees_dir() else {
        return;
    };
    crate::cleared::drop_finished(&root);
    let dir = root.join(discover::DELETE_FAILED_DIR);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    let mut pending = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "writing") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Some((folder, error)) = delete_notice::parse(&text) else {
            continue;
        };
        let folder_path = PathBuf::from(folder);
        if delete_notice::notice(folder_path.exists(), error).is_none() {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        pending.push((folder_path, error.to_string()));
    }
    pending.sort();
    for (folder, error) in pending {
        crate::emit!("could not delete {}: {error}", folder.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_different_spelling_of_the_same_folder_still_shows_the_error() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("ws");
        std::fs::create_dir_all(&dir).unwrap();
        let real = std::fs::canonicalize(&dir).unwrap();
        let path = record_path(&real).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("{}\npermission-denied\n", real.display())).unwrap();
        assert_eq!(pending_error(&dir).as_deref(), Some("permission-denied"));
    }
}
