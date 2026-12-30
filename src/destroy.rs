//! `workon destroy`: deterministic workspace removal, already-gone detection,
//! and structured `--json` reporting.

use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::Serialize;

use crate::discover::{self, WsRef};
use crate::generated::read_meta;
use crate::mux;
use crate::predestroy::Gate;
use crate::registered::{self, TokenLookup};
use crate::save_prompt::{resolve_unsaved_work, SaveMode, TeardownTarget};
use crate::vcs::record::sanitize_single_line;
use crate::vcs::Vcs;
use crate::workspace::{self, Workspace};

/// What teardown did, for `destroy --json` and tests.
pub(crate) struct TeardownOutcome {
    /// Bookmark/branch names created to rescue work (`workon/<ws_id>[-<id>]`).
    pub(crate) saved: Vec<String>,
    /// Test databases (and other resources) dropped.
    pub(crate) dropped: Vec<String>,
    /// Where files too large to save were moved.
    pub(crate) kept: Vec<String>,
}

/// Failure details when teardown keeps the workspace.
pub(crate) struct TeardownFailure {
    pub(crate) reason: String,
    pub(crate) saved: Vec<String>,
    pub(crate) err: anyhow::Error,
}

/// Final phase: record, inspect, run the hook, save unsaved work, then forget
/// the workspace, drop its test DB, and remove the directory last. `session_id`
/// is `Some` only for the ephemeral flow, and only when workon knows the
/// agent's session id — it drives the resume hint.
pub(crate) fn teardown(
    ws: &Workspace,
    session_id: Option<&str>,
    save: SaveMode,
    vcs: &dyn Vcs,
    gate: &Gate,
) -> Result<TeardownOutcome> {
    teardown_detailed(ws, session_id, save, vcs, gate).map_err(|failure| failure.err)
}

pub(crate) fn teardown_detailed(
    ws: &Workspace,
    session_id: Option<&str>,
    save: SaveMode,
    vcs: &dyn Vcs,
    gate: &Gate,
) -> std::result::Result<TeardownOutcome, TeardownFailure> {
    let ws_dir = std::fs::canonicalize(&ws.ws_dir).unwrap_or_else(|_| ws.ws_dir.clone());
    let target =
        TeardownTarget { ws_id: &ws.ws_id, base: ws.base.as_deref(), project_dir: &ws.project_dir, ws_dir: &ws_dir };
    let (saved, kept) = resolve_unsaved_work(&target, &save, vcs, gate)
        .into_saved_and_moved_or_reason(&target)
        .map_err(|(reason, err)| TeardownFailure { reason, saved: Vec::new(), err })?;
    eprintln!();
    eprintln!("Cleaning up workspace {}...", sanitize_single_line(&ws.ws_id));
    if let Some(sid) = session_id {
        eprintln!("Agent session: {sid}");
        eprintln!("  Resume with: {}", mux::current().command(&format!("workon -w --resume {sid}")));
    }

    let meta_resources = read_meta(&ws_dir).resources_or_legacy();
    let resources = if meta_resources.is_empty() { &ws.resources } else { &meta_resources };

    if let Err(err) = vcs.forget_workspace(&ws.ws_id, &ws.project_dir, &ws_dir) {
        let reason = err.to_string();
        return Err(TeardownFailure { reason, saved, err });
    }

    let mut dropped = Vec::new();
    for resource in resources {
        resource.teardown();
        dropped.push(resource.db_name().to_string());
    }

    // Spawn rm -rf in the background so the user gets their shell back
    // immediately. The OS will finish the deletion asynchronously.
    match crate::background::remove_dir_in_background(&ws_dir) {
        Ok(_) => eprintln!("Removing workspace directory in background"),
        Err(_) => {
            let _ = std::fs::remove_dir_all(&ws_dir);
            eprintln!("Removed workspace directory");
        }
    }

    Ok(TeardownOutcome { saved, dropped, kept })
}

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
}

impl DestroyReport {
    fn removed(ws_id: String, saved: Vec<String>, dropped: Vec<String>, kept: Vec<String>) -> Self {
        let bookmark = saved.first().cloned();
        Self { ws_id: Some(ws_id), removed: true, already_gone: false, bookmark, reason: None, saved, dropped, kept }
    }

    fn already_gone(ws_id: String) -> Self {
        Self {
            ws_id: Some(ws_id),
            removed: false,
            already_gone: true,
            bookmark: None,
            reason: None,
            saved: Vec::new(),
            dropped: Vec::new(),
            kept: Vec::new(),
        }
    }

    fn kept(ws_id: Option<String>, reason: String, saved: Vec<String>) -> Self {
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
        }
    }
}

enum DestroyTarget {
    Found(PathBuf),
    AlreadyGone(String),
}

enum DestroyOutcome {
    Removed(DestroyReport),
    AlreadyGone(DestroyReport),
    Kept { report: DestroyReport, err: anyhow::Error },
}

/// `workon destroy [REF]`: tear down a workspace. Saves rescued work by default;
/// `--no-save` discards it. Destroying one that is already gone succeeds and
/// says so. With `--json`, prints one JSON report object on every outcome while
/// keeping exit codes unchanged.
pub fn cmd_destroy(reference: Option<&str>, no_save: bool, json: bool) -> Result<()> {
    match execute_destroy(reference, no_save) {
        DestroyOutcome::Removed(report) => {
            if json {
                println!("{}", serde_json::to_string(&report)?);
            }
            Ok(())
        }
        DestroyOutcome::AlreadyGone(report) => {
            if json {
                println!("{}", serde_json::to_string(&report)?);
            } else if let Some(id) = report.ws_id.as_deref() {
                eprintln!("Workspace {} is already gone.", sanitize_single_line(id));
            }
            Ok(())
        }
        DestroyOutcome::Kept { report, err } => {
            if json {
                println!("{}", serde_json::to_string(&report)?);
            }
            Err(err)
        }
    }
}

fn execute_destroy(reference: Option<&str>, no_save: bool) -> DestroyOutcome {
    let fallback_id = reference.map(String::from);
    let target = match resolve_for_destroy(reference) {
        Ok(t) => t,
        Err(err) => {
            let reason = err.to_string();
            return DestroyOutcome::Kept { report: DestroyReport::kept(fallback_id, reason, Vec::new()), err };
        }
    };
    let ws_dir = match target {
        DestroyTarget::AlreadyGone(id) => return DestroyOutcome::AlreadyGone(DestroyReport::already_gone(id)),
        DestroyTarget::Found(dir) => dir,
    };
    let ws = match workspace::load_workspace_at(ws_dir) {
        Ok(ws) => ws,
        Err(err) => {
            let reason = err.to_string();
            return DestroyOutcome::Kept { report: DestroyReport::kept(fallback_id, reason, Vec::new()), err };
        }
    };
    let ws_id = ws.ws_id.clone();
    if let Err(err) = crate::renamed::prepare_destroy(&ws.project_dir, &ws.ws_dir) {
        let reason = err.to_string();
        return DestroyOutcome::Kept { report: DestroyReport::kept(Some(ws_id), reason, Vec::new()), err };
    }
    let gate = match Gate::load() {
        Ok(gate) => gate,
        Err(err) => {
            let reason = err.to_string();
            return DestroyOutcome::Kept { report: DestroyReport::kept(Some(ws_id), reason, Vec::new()), err };
        }
    };
    let vcs = match crate::vcs::detect(&ws.project_dir) {
        Ok(vcs) => vcs,
        Err(err) => {
            let reason = err.to_string();
            return DestroyOutcome::Kept { report: DestroyReport::kept(Some(ws_id), reason, Vec::new()), err };
        }
    };
    let save = if no_save { SaveMode::NoSave } else { SaveMode::Save };
    match teardown_detailed(&ws, None, save, &*vcs, &gate) {
        Ok(outcome) => {
            DestroyOutcome::Removed(DestroyReport::removed(ws_id, outcome.saved, outcome.dropped, outcome.kept))
        }
        Err(TeardownFailure { reason, saved, err }) => {
            DestroyOutcome::Kept { report: DestroyReport::kept(Some(ws_id), reason, saved), err }
        }
    }
}

fn resolve_for_destroy(reference: Option<&str>) -> Result<DestroyTarget> {
    match discover::classify_ref(reference) {
        WsRef::Cwd => {
            let dir = workspace::find_enclosing_workspace()?;
            Ok(DestroyTarget::Found(discover::canonicalize_ws_path(&dir)?))
        }
        WsRef::Token(token) => {
            if token.is_empty() {
                bail!("workspace reference must not be empty");
            }
            match registered::lookup_token(&token)? {
                TokenLookup::Found(path) => Ok(DestroyTarget::Found(discover::canonicalize_ws_path(&path)?)),
                TokenLookup::NotFound => Ok(DestroyTarget::AlreadyGone(token)),
            }
        }
        WsRef::Path(path) => match std::fs::symlink_metadata(&path) {
            Ok(_) => Ok(DestroyTarget::Found(discover::canonicalize_ws_path(&path)?)),
            Err(err) if err.kind() == ErrorKind::NotFound => {
                let worktrees = discover::worktrees_dir()?;
                let cwd = std::env::current_dir()?;
                if let Some(name) = missing_worktree_child(&worktrees, &cwd, &path) {
                    Ok(DestroyTarget::AlreadyGone(name))
                } else {
                    bail!("workspace directory {} does not exist", path.display());
                }
            }
            Err(err) => Err(err).with_context(|| format!("cannot resolve workspace path {}", path.display())),
        },
    }
}

/// If a nonexistent `path` names a direct child of `worktrees` (other than
/// `.kept`), with no `..` traversal components, return that child's name so
/// `destroy` treats it as already gone. Any path outside `worktrees` returns
/// `None` so typos still fail.
fn missing_worktree_child(worktrees: &Path, cwd: &Path, path: &Path) -> Option<String> {
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    let abs = if path.is_absolute() { path.to_path_buf() } else { cwd.join(path) };
    let parent = abs.parent()?;
    let name = abs.file_name()?.to_str()?;
    if name == discover::KEPT_DIR {
        return None;
    }
    let root_canon = canonicalize_dir_or_parent(worktrees)?;
    let parent_canon = canonicalize_dir_or_parent(parent)?;
    (parent_canon == root_canon).then(|| name.to_string())
}

fn canonicalize_dir_or_parent(dir: &Path) -> Option<PathBuf> {
    if let Ok(canon) = std::fs::canonicalize(dir) {
        return Some(canon);
    }
    let parent = dir.parent()?;
    let name = dir.file_name()?;
    let canon_parent = std::fs::canonicalize(parent).ok()?;
    Some(canon_parent.join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_that_cannot_be_looked_at_is_not_called_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("file");
        std::fs::write(&file, "x").unwrap();
        let under_a_file = file.join("ws").display().to_string();
        let message = resolve_for_destroy(Some(&under_a_file)).err().map(|err| format!("{err:#}"));
        assert!(message.as_deref().is_some_and(|m| m.contains("cannot resolve workspace path")), "{message:?}");
    }

    #[test]
    fn missing_worktree_child_accepts_only_direct_children_other_than_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(tmp.path()).unwrap();
        let worktrees = base.join("worktrees");
        let project = base.join("project");
        std::fs::create_dir_all(&worktrees).unwrap();
        std::fs::create_dir_all(&project).unwrap();

        assert_eq!(
            missing_worktree_child(&worktrees, &project, &worktrees.join("proj-ws-abc")),
            Some("proj-ws-abc".to_string())
        );
        // Relative path from inside worktrees resolves to direct child too.
        assert_eq!(
            missing_worktree_child(&worktrees, &worktrees, Path::new("./proj-ws-abc")),
            Some("proj-ws-abc".to_string())
        );
        // Typos outside worktrees, `.kept`, nested paths, and `..` traversals are rejected.
        assert_eq!(missing_worktree_child(&worktrees, &project, Path::new("./proj-ws-abc")), None);
        assert_eq!(missing_worktree_child(&worktrees, &project, &worktrees.join(discover::KEPT_DIR)), None);
        assert_eq!(missing_worktree_child(&worktrees, &project, &worktrees.join("proj-ws-abc/sub")), None);
        assert_eq!(missing_worktree_child(&worktrees, &project, &worktrees.join("a/../proj-ws-abc")), None);
        assert_eq!(missing_worktree_child(&worktrees, &project, &base.join("other/proj-ws-abc")), None);
    }

    #[test]
    fn missing_worktree_child_works_before_worktrees_dir_exists() {
        let tmp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(tmp.path()).unwrap();
        let worktrees = base.join("worktrees");
        assert_eq!(
            missing_worktree_child(&worktrees, &base, &worktrees.join("proj-ws-abc")),
            Some("proj-ws-abc".to_string())
        );
    }

    #[test]
    fn destroy_report_constructors_populate_expected_fields() {
        let removed = DestroyReport::removed("ws-1".into(), vec!["workon/ws-1".into()], vec!["db".into()], vec![]);
        assert!(removed.removed && !removed.already_gone);
        assert_eq!(removed.bookmark.as_deref(), Some("workon/ws-1"));
        assert_eq!(removed.reason, None);

        let gone = DestroyReport::already_gone("ws-1".into());
        assert!(!gone.removed && gone.already_gone);
        assert_eq!(gone.bookmark, None);
        assert_eq!(gone.reason, None);

        let kept = DestroyReport::kept(Some("ws-1".into()), "hook refused".into(), vec![]);
        assert!(!kept.removed && !kept.already_gone);
        assert_eq!(kept.bookmark, None);
        assert_eq!(kept.reason.as_deref(), Some("hook refused"));
    }
}
