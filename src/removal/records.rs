//! Reading the records under a workspaces folder.
//!
//! Inputs: the record files, which only workon writes, and their locks.

use std::fs::File;
use std::path::{Path, PathBuf};

use anyhow::Result;

use super::{Pending, Record};
use crate::discover;

/// The workspaces folder as records name it.
pub(super) fn root() -> Result<PathBuf> {
    let root = discover::worktrees_dir()?;
    Ok(std::fs::canonicalize(&root).unwrap_or(root))
}

/// The record at `path`, unless it cannot be read or names a folder workon would not have.
pub(super) fn read_record(parent: &Path, path: &Path) -> Option<Record> {
    let record: Record = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    (record.moved.parent() == Some(&parent.join(discover::DELETING_DIR))).then_some(record)
}

/// The records under `parent` that [`read_record`] refuses.
pub(super) fn unreadable_under(parent: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(parent.join(discover::REMOVALS_DIR)) else {
        return Vec::new();
    };
    let paths = entries.flatten().map(|entry| entry.path());
    let records = paths.filter(|path| path.extension().is_some_and(|ext| ext == "json"));
    // Read before looking for it, so one removed meanwhile is not called unreadable.
    records.filter(|path| read_record(parent, path).is_none() && path.exists()).collect()
}

/// Every readable record in the records folder under `parent`.
pub(super) fn records_under(parent: &Path) -> Vec<Pending> {
    let Ok(entries) = std::fs::read_dir(parent.join(discover::REMOVALS_DIR)) else {
        return Vec::new();
    };
    let mut found: Vec<Pending> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .filter_map(|path| {
            let record = read_record(parent, &path)?;
            Some(Pending { path, record })
        })
        .collect();
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found
}

/// `false` only when someone else is working on the record's removal.
pub(super) fn is_idle(record: &Path) -> bool {
    File::open(record).is_ok_and(|file| file.try_lock().is_ok())
}
