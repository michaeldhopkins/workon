//! What `destroy --json` prints.

use serde::Serialize;

/// Single JSON object printed by `workon destroy --json` on every outcome:
/// removed, already gone, or kept.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub(crate) struct DestroyReport {
    pub(crate) ws_id: Option<String>,
    pub(crate) removed: bool,
    pub(crate) already_gone: bool,
    pub(crate) bookmark: Option<String>,
    pub(crate) reason: Option<String>,
    pub(crate) saved: Vec<String>,
    pub(crate) dropped: Vec<String>,
    pub(crate) kept: Vec<String>,
    /// As `list` gives it, read before anything was saved or moved.
    pub(crate) unmerged: Option<u64>,
    /// Why `unmerged` is null.
    pub(crate) unmerged_unknown: Option<&'static str>,
}

impl DestroyReport {
    pub(crate) fn removed(ws_id: String, saved: Vec<String>, dropped: Vec<String>, kept: Vec<String>) -> Self {
        let bookmark = saved.first().cloned();
        Self {
            ws_id: Some(ws_id),
            removed: true,
            already_gone: false,
            bookmark,
            reason: None,
            saved,
            dropped,
            kept,
            unmerged: None,
            unmerged_unknown: None,
        }
    }

    pub(crate) fn already_gone(ws_id: String) -> Self {
        Self {
            ws_id: Some(ws_id),
            removed: false,
            already_gone: true,
            bookmark: None,
            reason: None,
            saved: Vec::new(),
            dropped: Vec::new(),
            kept: Vec::new(),
            unmerged: None,
            unmerged_unknown: None,
        }
    }

    pub(crate) fn kept(ws_id: Option<String>, reason: String, saved: Vec<String>) -> Self {
        let bookmark = saved.first().cloned();
        Self {
            ws_id,
            removed: false,
            already_gone: false,
            bookmark,
            reason: Some(reason),
            saved,
            dropped: Vec::new(),
            kept: Vec::new(),
            unmerged: None,
            unmerged_unknown: None,
        }
    }
}
