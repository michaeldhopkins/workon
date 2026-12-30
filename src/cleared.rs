//! The clearance record for one workspace, kept beside the workspaces folder
//! so it is not an unsaved file inside the workspace.
//!
//! Written after teardown has decided the workspace may be deleted, and before
//! `jj workspace forget`. Removed when the directory is gone. A second destroy
//! reads it only through [`crate::resume::matches`].

use std::path::{Path, PathBuf};

use crate::delete_notice;
use crate::discover;
use crate::resume;

pub(crate) fn record_path(ws_dir: &Path) -> Option<PathBuf> {
    let parent = ws_dir.parent().filter(|parent| !parent.as_os_str().is_empty())?;
    let name = delete_notice::record_name(&ws_dir.to_string_lossy());
    Some(parent.join(discover::CLEARED_DIR).join(name))
}

/// Record that `ws_dir` may be deleted. A failed write is reported and does
/// not stop this teardown; the next one then has no proof.
pub(crate) fn write(ws_dir: &Path, ws_id: &str) {
    let Some(path) = record_path(ws_dir) else {
        return;
    };
    if let Some(parent) = path.parent()
        && std::fs::create_dir_all(parent).is_err()
    {
        crate::emit!("Warning: could not record that {ws_id} was cleared; a later destroy may ask for --no-save");
        return;
    }
    let body = format!("{ws_id}\n{}\n", ws_dir.display());
    if std::fs::write(&path, body).is_err() {
        crate::emit!("Warning: could not record that {ws_id} was cleared; a later destroy may ask for --no-save");
    }
}

pub(crate) fn matches_disk(ws_dir: &Path, ws_id: &str) -> bool {
    let Some(path) = record_path(ws_dir) else {
        return false;
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    resume::matches(&text, ws_id, &ws_dir.to_string_lossy())
}

pub(crate) fn remove(ws_dir: &Path) {
    if let Some(path) = record_path(ws_dir) {
        let _ = std::fs::remove_file(path);
    }
}

/// Drop records whose directory is already gone. An unreadable record is left
/// alone: it is not proof, and it is not success.
pub(crate) fn drop_finished(root: &Path) {
    let dir = root.join(discover::CLEARED_DIR);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Some((_, folder)) = resume::parse(&text) else {
            continue;
        };
        if !Path::new(folder).exists() {
            let _ = std::fs::remove_file(path);
        }
    }
}
