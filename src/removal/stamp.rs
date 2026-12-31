//! When a file last changed, as the file system tells it.

use std::path::Path;

use anyhow::{Context, Result};

#[cfg(unix)]
pub(crate) type Stamp = (i64, i64);
#[cfg(not(unix))]
pub(crate) type Stamp = std::time::SystemTime;

/// Now, as the file system holding `folder` stamps a change. The process clock can run ahead
/// of it.
pub(crate) fn stamp(folder: &Path) -> Result<Stamp> {
    let beside = folder.parent().context("the workspace folder has no parent")?;
    let file =
        tempfile::NamedTempFile::new_in(beside).with_context(|| format!("cannot write in {}", beside.display()))?;
    Ok(changed_at(&file.as_file().metadata()?)?)
}

/// Whether a directory was itself moved or altered, as against only its entries: adding and
/// removing those sets both its times alike.
#[cfg(unix)]
pub(super) fn arrived(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    (meta.mtime(), meta.mtime_nsec()) != (meta.ctime(), meta.ctime_nsec())
}

#[cfg(not(unix))]
pub(super) fn arrived(_: &std::fs::Metadata) -> bool {
    false
}

#[cfg(unix)]
pub(super) fn changed_at(meta: &std::fs::Metadata) -> std::io::Result<Stamp> {
    use std::os::unix::fs::MetadataExt;
    Ok((meta.ctime(), meta.ctime_nsec()))
}

#[cfg(not(unix))]
pub(super) fn changed_at(meta: &std::fs::Metadata) -> std::io::Result<Stamp> {
    meta.modified()
}
