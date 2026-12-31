//! Which workspace teardown is saving, how, and from when its files are being read.

use std::cell::Cell;
use std::path::Path;

use super::{unknown_err, SaveVerdict};
use crate::removal::Stamp;
use crate::vcs::Vcs;

/// How teardown decides whether to rescue unsaved work. `Prompt` is the
/// interactive `[Y/n]` (ephemeral quit); `Save`/`NoSave` are the non-interactive
/// `destroy` choices, since a headless run can't block on stdin.
pub(crate) enum SaveMode {
    Prompt,
    Save,
    NoSave,
}

impl SaveMode {
    /// Whether teardown must record the workspace's working copy and preserve
    /// unsaved work rather than discarding it (`NoSave` stays as it is).
    pub(crate) fn preserves_work(&self) -> bool {
        !matches!(self, Self::NoSave)
    }
}

/// Coordinates needed to record, inspect, and save one workspace on teardown.
pub(crate) struct TeardownTarget<'a> {
    pub ws_id: &'a str,
    pub base: Option<&'a str>,
    pub project_dir: &'a Path,
    pub ws_dir: &'a Path,
    /// Set each time the folder is about to be read, for [`crate::removal::Plan::read_from`].
    pub read_from: &'a Cell<Option<Stamp>>,
}

/// Note that the folder is about to be read. Recorded first: bringing a stale workspace up
/// to date writes its files, which must not count as written after they were read.
pub(super) fn mark(
    target: &TeardownTarget<'_>,
    vcs: &dyn Vcs,
    ws_display: &str,
) -> std::result::Result<(), SaveVerdict> {
    vcs.record_working_copy(target.ws_dir).map_err(|err| unknown_err(ws_display, "cannot record workspace", err))?;
    let stamp =
        crate::removal::stamp(target.ws_dir).map_err(|err| unknown_err(ws_display, "cannot save workspace", err))?;
    target.read_from.set(Some(stamp));
    Ok(())
}
