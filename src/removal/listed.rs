//! The removals `list` shows: every one the workspaces folder has a record of and that is
//! not finished.
//!
//! Inputs: the records, their locks and error files, the moved folders, and a moved
//! folder's `.workon.json` for what an older record lacks. Nothing is changed.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use super::{errors_path, is_idle, records_under, root, unreadable_under, Pending};
use crate::discover;
use crate::generated::{read_meta, WorkspaceMeta};

/// One removal that is not finished.
pub(crate) struct Listed {
    pub(crate) ws_id: String,
    pub(crate) name: Option<String>,
    pub(crate) project: Option<PathBuf>,
    /// The workspace's own path, which is what `destroy` takes, unless something else is
    /// there now: then the moved folder's.
    pub(crate) ws_dir: PathBuf,
    /// The workspace's own path.
    pub(crate) folder: PathBuf,
    /// Where the files are, or were.
    pub(crate) files: PathBuf,
    pub(crate) for_labels: Vec<String>,
    /// `unfinished`, `running` (a process holds it) or `unreadable`.
    pub(crate) state: &'static str,
    pub(crate) record: PathBuf,
}

fn meta_of(files: &Path) -> WorkspaceMeta {
    if files.is_dir() {
        read_meta(files)
    } else {
        WorkspaceMeta::default()
    }
}

fn offered(folder: &Path, files: &Path) -> PathBuf {
    let taken = folder.symlink_metadata().is_ok() && files.symlink_metadata().is_ok();
    if taken { files } else { folder }.to_path_buf()
}

fn readable(pending: Pending) -> Option<Listed> {
    let Pending { path, record } = pending;
    let (plan, moved) = (record.plan, record.moved);
    // In this order: a delete runs with its error file there, and the folder and the record
    // go when it is done, so they are looked at last.
    let idle = is_idle(&path);
    // A delete under way is a `destroy` that succeeded, not a removal left over.
    let deleting = !idle && errors_path(&path).exists();
    let moved_aside = moved.symlink_metadata().is_ok();
    // A folder still at its own path was never moved, or was put back.
    let never_moved = !moved_aside && plan.folder.symlink_metadata().is_ok();
    if deleting || never_moved || (!idle && !moved_aside) || !path.exists() {
        return None;
    }
    let meta = meta_of(&moved);
    Some(Listed {
        ws_id: plan.ws_id,
        name: plan.name.or(meta.name),
        project: Some(plan.project),
        ws_dir: offered(&plan.folder, &moved),
        folder: plan.folder,
        files: moved,
        for_labels: if plan.for_labels.is_empty() { meta.for_labels } else { plan.for_labels },
        state: if idle { "unfinished" } else { "running" },
        record: path,
    })
}

/// What a record that cannot be read still says by its name and place.
fn unreadable(parent: &Path, record: PathBuf) -> Listed {
    let stem = record.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
    let folder = parent.join(&stem);
    let files = parent.join(discover::DELETING_DIR).join(&stem);
    let meta = meta_of(&files);
    Listed {
        ws_id: meta.ws_id.unwrap_or(stem),
        name: meta.name,
        project: None,
        ws_dir: offered(&folder, &files),
        folder,
        files,
        for_labels: meta.for_labels,
        state: "unreadable",
        record,
    }
}

/// Fails when the records cannot be listed at all, so that none is taken to be finished.
pub(crate) fn listed() -> Result<Vec<Listed>> {
    let parent = root()?;
    let records = parent.join(discover::REMOVALS_DIR);
    match std::fs::read_dir(&records) {
        Ok(_) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err).with_context(|| format!("cannot read {}", records.display())),
    }
    let mut found: Vec<Listed> = records_under(&parent).into_iter().filter_map(readable).collect();
    found.extend(unreadable_under(&parent).into_iter().map(|record| unreadable(&parent, record)));
    Ok(found)
}
