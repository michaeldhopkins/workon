//! `workon destroy`: deterministic workspace removal, already-gone detection,
//! and structured `--json` reporting.

use crate::unmerged::Count;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::Serialize;

use crate::discover::{self, WsRef};
use crate::generated::read_meta;
use crate::mux;
use crate::predestroy::Gate;
use crate::registered::{self, TokenLookup};
use crate::removal::{self, Pending, Plan, Removal};
use crate::save_prompt::{resolve_unsaved_work, SaveMode, TeardownTarget};
use crate::teardown_words::shell_word;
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
    let verdict = resolve_unsaved_work(&target, &save, vcs, gate);
    let (saved, kept) = verdict.into_saved_and_moved_or_reason(&target).map_err(|(reason, err)| TeardownFailure {
        reason,
        saved: Vec::new(),
        err,
    })?;
    match remove_saved(ws, &ws_dir, session_id, vcs) {
        Ok(dropped) => Ok(TeardownOutcome { saved, dropped, kept }),
        Err(err) => Err(TeardownFailure { reason: err.to_string(), saved, err }),
    }
}

/// Everything after the work is safe: record the removal, move the folder aside, have the
/// repository forget it, drop its databases, and delete it. A failure before the delete
/// leaves the folder where it was.
fn remove_saved(ws: &Workspace, ws_dir: &Path, session_id: Option<&str>, vcs: &dyn Vcs) -> Result<Vec<String>> {
    let meta_resources = read_meta(ws_dir).resources_or_legacy();
    let plan = Plan {
        ws_id: ws.ws_id.clone(),
        name: ws.name.clone(),
        project: ws.project_dir.clone(),
        folder: ws_dir.to_path_buf(),
        forget: vcs.forget_target(&ws.project_dir, ws_dir)?,
        resources: if meta_resources.is_empty() { ws.resources.clone() } else { meta_resources },
    };
    crate::emit!("");
    crate::emit!("Cleaning up workspace {}...", sanitize_single_line(&ws.ws_id));
    if let Some(sid) = session_id {
        let resume = mux::current().command(&format!("workon -w --resume {sid}"));
        crate::emit!("Agent session: {sid}");
        crate::emit!("  Resume with: cd {} && {resume}", shell_word(&ws.project_dir.display().to_string()));
    }

    let removal = Removal::begin(plan)?;
    if let Err(err) = removal.move_aside() {
        removal.discard();
        return Err(err.context("the workspace was kept"));
    }
    if let Err(err) = removal.forget(vcs) {
        return match removal.restore() {
            Ok(()) => Err(err),
            Err(stuck) => Err(err.context(format!("{stuck:#}"))),
        };
    }
    let dropped = removal.drop_databases();
    removal.delete(false)?;
    crate::emit!("Removing workspace directory in background");
    Ok(dropped)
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
    /// As `list` gives it, read before anything was saved or moved.
    pub(crate) unmerged: Option<u64>,
    /// Why `unmerged` is null.
    pub(crate) unmerged_unknown: Option<&'static str>,
}

impl DestroyReport {
    fn removed(ws_id: String, saved: Vec<String>, dropped: Vec<String>, kept: Vec<String>) -> Self {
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
            unmerged: None,
            unmerged_unknown: None,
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
            unmerged: None,
            unmerged_unknown: None,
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

impl DestroyOutcome {
    fn report_mut(&mut self) -> &mut DestroyReport {
        match self {
            Self::Removed(report) | Self::AlreadyGone(report) | Self::Kept { report, .. } => report,
        }
    }
}

/// `workon destroy [REF]`: tear down a workspace. Saves rescued work by default;
/// `--no-save` discards it. Destroying one that is already gone succeeds and
/// says so. With `--json`, prints one JSON report object on every outcome while
/// keeping exit codes unchanged.
pub fn cmd_destroy(reference: Option<&str>, no_save: bool, json: bool) -> Result<()> {
    let mut counted = None;
    let mut outcome = execute_destroy(reference, no_save, json.then_some(&mut counted));
    let report = outcome.report_mut();
    let unread = if report.already_gone { "gone" } else { "not-read" };
    match counted.filter(|_| !report.already_gone).unwrap_or(Err(unread)) {
        Ok(number) => report.unmerged = Some(number),
        Err(word) => report.unmerged_unknown = Some(word),
    }
    match outcome {
        DestroyOutcome::Removed(report) => {
            if json {
                crate::emit_out!("{}", serde_json::to_string(&report)?);
            }
            Ok(())
        }
        DestroyOutcome::AlreadyGone(report) => {
            if json {
                crate::emit_out!("{}", serde_json::to_string(&report)?);
            } else if let Some(id) = report.ws_id.as_deref() {
                crate::emit!("Workspace {} is already gone.", sanitize_single_line(id));
            }
            Ok(())
        }
        DestroyOutcome::Kept { report, err } => {
            if json {
                crate::emit_out!("{}", serde_json::to_string(&report)?);
            }
            Err(err)
        }
    }
}

/// `unmerged`, when asked for, is filled in while the folder is still as it was found.
fn execute_destroy(reference: Option<&str>, no_save: bool, counted: Option<&mut Option<Count>>) -> DestroyOutcome {
    let fallback_id = reference.map(String::from);
    match removal::find(reference) {
        Ok(Some(pending)) => {
            if let Some(counted) = counted {
                *counted = Some(Err("finishing"));
            }
            return finish_recorded(pending, no_save);
        }
        Ok(None) => {}
        Err(err) => {
            let reason = err.to_string();
            return DestroyOutcome::Kept { report: DestroyReport::kept(fallback_id, reason, Vec::new()), err };
        }
    }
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
    if let Some(counted) = counted {
        *counted = crate::unmerged::count(std::slice::from_ref(&ws_dir)).remove(&ws_dir);
    }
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

/// Carry on a removal an earlier `destroy` recorded and did not finish.
fn finish_recorded(pending: Pending, no_save: bool) -> DestroyOutcome {
    let ws_id = pending.ws_id().to_string();
    match removal::finish(pending, no_save) {
        Ok(Some(dropped)) => DestroyOutcome::Removed(DestroyReport::removed(ws_id, Vec::new(), dropped, Vec::new())),
        Ok(None) => DestroyOutcome::AlreadyGone(DestroyReport::already_gone(ws_id)),
        Err(err) => {
            let reason = err.to_string();
            DestroyOutcome::Kept { report: DestroyReport::kept(Some(ws_id), reason, Vec::new()), err }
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
                TokenLookup::NotFound => match directory_named(&token)? {
                    Some(path) => Ok(DestroyTarget::Found(path)),
                    None => bail!("workspace '{token}' was not found"),
                },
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

/// A direct child of the workspaces folder whose name is exactly `token`.
/// Reserved folders (`.kept`, `.delete-failed`, `.cleared`) are not workspaces.
/// A name that is not there is `None`, which the caller reports as not found.
fn directory_named(token: &str) -> Result<Option<PathBuf>> {
    if token.is_empty()
        || token.contains('/')
        || token == "."
        || token == ".."
        || discover::is_reserved_child(std::ffi::OsStr::new(token))
    {
        return Ok(None);
    }
    let candidate = discover::worktrees_dir()?.join(token);
    match std::fs::symlink_metadata(&candidate) {
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("cannot resolve workspace path {}", candidate.display())),
        Ok(_) if candidate.is_dir() => Ok(Some(discover::canonicalize_ws_path(&candidate)?)),
        Ok(_) => Ok(None),
    }
}

/// If a nonexistent `path` names a direct child of `worktrees` (other than
/// workon's own folders), with no `..` traversal components, return that child's name so
/// `destroy` treats it as already gone. Any path outside `worktrees` returns
/// `None` so typos still fail.
fn missing_worktree_child(worktrees: &Path, cwd: &Path, path: &Path) -> Option<String> {
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    let abs = if path.is_absolute() { path.to_path_buf() } else { cwd.join(path) };
    let parent = abs.parent()?;
    let name = abs.file_name()?.to_str()?;
    if discover::is_reserved_child(std::ffi::OsStr::new(name)) {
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
        assert_eq!(missing_worktree_child(&worktrees, &project, &worktrees.join(discover::DELETING_DIR)), None);
        assert_eq!(missing_worktree_child(&worktrees, &project, &worktrees.join(discover::REMOVALS_DIR)), None);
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

    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::vcs::{Recording, WorkspaceFacts};

    /// A working copy this test can record, or not, and can mark dirty until saved.
    struct Script {
        record_err: Option<&'static str>,
        dirty_until_saved: bool,
        saves: AtomicUsize,
    }

    impl Script {
        fn err(msg: &'static str) -> Self {
            Self { record_err: Some(msg), dirty_until_saved: false, saves: AtomicUsize::new(0) }
        }

        fn dirty_note() -> Self {
            Self { record_err: None, dirty_until_saved: true, saves: AtomicUsize::new(0) }
        }
    }

    impl Vcs for Script {
        fn detect_trunk(&self, _: &Path) -> Result<String> {
            Ok("main".into())
        }
        fn create_workspace(&self, _: &Path, _: &Path, _: &str, _: &str) -> Result<String> {
            Ok("base".into())
        }
        fn pre_copy_sync(&self, _: &Path) {}
        fn record_working_copy(&self, _: &Path) -> Result<Recording> {
            match self.record_err {
                Some(msg) => anyhow::bail!("{msg}"),
                None => Ok(Recording::default()),
            }
        }
        fn workspace_state(&self, _: &str, _: &Path, _: &Path) -> Result<String> {
            Ok("state".into())
        }
        fn inspect_workspace(&self, _: &str, _: Option<&str>, _: &Path, _: &Path) -> Result<WorkspaceFacts> {
            if self.dirty_until_saved && self.saves.load(Ordering::SeqCst) == 0 {
                return Ok(WorkspaceFacts { status_paths: vec!["notes.txt".into()], ..WorkspaceFacts::default() });
            }
            Ok(WorkspaceFacts::default())
        }
        fn save_work(&self, _: &str, _: Option<&str>, _: &Path, _: &Path, _: bool) -> Result<String> {
            self.saves.fetch_add(1, Ordering::SeqCst);
            Ok("Bookmarked as workon/ws-1".into())
        }
        fn forget_target(&self, _: &Path, _: &Path) -> Result<Option<String>> {
            Ok(None)
        }
        fn forget_workspace(&self, _: &Path, _: &str) -> Result<()> {
            Ok(())
        }
        fn ignore_generated_file(&self, _: &Path, _: &Path, _: &str) {}
    }

    fn fresh_workspace() -> (tempfile::TempDir, Workspace) {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("ws");
        std::fs::create_dir(&dir).unwrap();
        let dir = std::fs::canonicalize(&dir).unwrap();
        let ws = Workspace {
            ws_id: "ws-1".into(),
            name: None,
            project_dir: dir.clone(),
            project_name: "proj".into(),
            ws_dir: dir,
            base: None,
            config: None,
            resources: Vec::new(),
            failed_steps: Vec::new(),
            skip_copy: Vec::new(),
            for_labels: Vec::new(),
        };
        (tmp, ws)
    }

    fn assert_removed(dir: &Path, result: std::result::Result<TeardownOutcome, TeardownFailure>) {
        if let Err(failure) = result {
            panic!("{}", failure.err);
        }
        let start = std::time::Instant::now();
        while dir.exists() {
            assert!(start.elapsed() < std::time::Duration::from_secs(10), "directory was not removed");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    fn assert_kept(dir: &Path, result: std::result::Result<TeardownOutcome, TeardownFailure>) {
        let failure = match result {
            Err(failure) => failure,
            Ok(_) => panic!("destroy removed a workspace it should have kept"),
        };
        let message = format!("{:#}", failure.err);
        assert!(message.contains("--no-save"), "{message}");
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(dir.is_dir(), "the workspace directory must stay");
    }

    #[test]
    fn a_workspace_that_cannot_be_recorded_is_kept() {
        let (_tmp, ws) = fresh_workspace();
        let vcs = Script::err("Error: the workspace doesn't have a working-copy commit");
        assert_kept(&ws.ws_dir, teardown_detailed(&ws, None, SaveMode::Save, &vcs, &Gate::Open));
    }

    #[test]
    fn unsaved_work_is_saved_once_before_the_folder_goes() {
        let (_tmp, ws) = fresh_workspace();
        let vcs = Script::dirty_note();
        assert_removed(&ws.ws_dir, teardown_detailed(&ws, None, SaveMode::Save, &vcs, &Gate::Open));
        assert_eq!(vcs.saves.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn no_save_deletes_a_blocked_workspace_without_clearance() {
        let (_tmp, ws) = fresh_workspace();
        let vcs = Script::err("Error: the workspace doesn't have a working-copy commit");
        assert_removed(&ws.ws_dir, teardown_detailed(&ws, None, SaveMode::NoSave, &vcs, &Gate::Open));
    }
}
