mod git;
mod git_link;
pub(crate) mod jj;
mod jj_stack;
pub(crate) mod parse;
pub(crate) mod record;
pub(crate) mod trunk;
pub use self::trunk::PinnedBase;

use std::path::Path;

use anyhow::{bail, Result};
use vcs_runner::{jj_available, run_git_utf8};

pub use self::git::GitBackend;
pub use self::jj::JjBackend;

/// One unbranched commit on the current stack between `base` and the
/// workspace's head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackCommit {
    /// Short hexadecimal commit ID for display.
    pub id: String,
    /// Single-line commit summary (first line of the description).
    pub summary: String,
    /// True when this commit is jj's own working-copy commit (`<ws_id>@`).
    pub is_jj_working_copy: bool,
    /// True when `is_jj_working_copy` is undescribed and has at most one parent,
    /// so the single rule may leave it out when it changes nothing or only
    /// unmodified generated files (even if it inherits a conflict from its parent).
    pub can_leave_out_if_generated_only: bool,
    /// Changed paths in the working-copy commit (populated when
    /// `can_leave_out_if_generated_only` is true).
    pub wc_changed_paths: Vec<String>,
}

/// What recording a working copy left out, as paths relative to the workspace.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Recording {
    /// Untracked paths that the VCS did not snapshot (empty for git).
    pub untracked: Vec<String>,
    /// New files too large to save, which teardown moves out instead.
    pub oversized: Vec<String>,
}

/// Raw VCS facts for one workspace, evaluated by the single rule in `save_prompt`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorkspaceFacts {
    pub unbranched_commits: Vec<StackCommit>,
    pub status_paths: Vec<String>,
    pub unsnapshotted_paths: Vec<String>,
}

/// A non-empty commit stranded off the workspace's stack (still unsaved).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrandedCommit {
    /// Full hexadecimal commit ID.
    pub id: String,
    /// Single-line commit summary (first line of the description).
    pub summary: String,
}

impl StrandedCommit {
    pub(crate) fn display_line(&self) -> String {
        format!("{}  {}", record::sanitize_single_line(&self.id), record::sanitize_single_line(&self.summary))
    }
}

pub trait Vcs: Send + Sync {
    fn detect_trunk(&self, project_dir: &Path) -> Result<String>;

    /// Resolve `workon create --base REV` to the one commit it names.
    fn resolve_base(&self, _project_dir: &Path, _rev: &str) -> Result<String> {
        bail!("--base needs jj installed")
    }

    /// Create the workspace branched from `trunk` and return the **immutable
    /// commit id** it was branched from. Teardown diffs against this pinned base
    /// rather than re-resolving `trunk` — a long session can outlive several
    /// fetches, and a trunk bookmark that moved would otherwise make unrelated
    /// upstream commits show up as the workspace's own "changed" files.
    fn create_workspace(&self, project_dir: &Path, ws_dir: &Path, ws_id: &str, trunk: &str) -> Result<String>;
    fn pre_copy_sync(&self, project_dir: &Path);

    /// Record the workspace's own working copy before teardown checks for
    /// unsaved work (never the primary checkout).
    fn record_working_copy(&self, ws_dir: &Path) -> Result<Recording>;

    /// Files in the workspace that were never recorded, so deleting it loses them for
    /// good, or `None` where nothing uncommitted can be recovered at all. Listing them
    /// records none of them.
    fn never_recorded(&self, _ws_dir: &Path) -> Option<Vec<String>> {
        Some(Vec::new())
    }

    /// Content-based fingerprint of the entire workspace after recording it, used
    /// to detect any edit (including in-place edits to already-changed files)
    /// while waiting at the interactive save prompt.
    fn workspace_state(&self, ws_id: &str, project_dir: &Path, ws_dir: &Path) -> Result<String>;

    /// Raw unbranched stack commits and status paths for `ws_id` (`base` when
    /// recorded, or current commit / all refs when `None`). Backends report raw
    /// facts; `save_prompt` decides what is clean or unsaved.
    fn inspect_workspace(
        &self,
        ws_id: &str,
        base: Option<&str>,
        project_dir: &Path,
        ws_dir: &Path,
    ) -> Result<WorkspaceFacts>;

    /// Bookmark/branch the unsaved in-stack work under `workon/<ws_id>`,
    /// returning a single-line human confirmation on success. When
    /// `include_working_copy` is false (a jj workspace whose undescribed
    /// working copy holds no user work), only its unbookmarked ancestors are
    /// bookmarked.
    fn save_work(
        &self,
        ws_id: &str,
        base: Option<&str>,
        project_dir: &Path,
        ws_dir: &Path,
        include_working_copy: bool,
    ) -> Result<String>;
    /// What [`Vcs::forget_workspace`] takes for `ws_dir`, read while the folder is there.
    fn forget_target(&self, project_dir: &Path, ws_dir: &Path) -> Result<Option<String>>;

    /// Have the repository forget a workspace whose folder has been moved away. Doing it
    /// again is not an error, and a registration whose folder is there is left alone.
    fn forget_workspace(&self, project_dir: &Path, target: &str) -> Result<()>;

    /// Stranded non-empty commits that **this workspace** abandoned off its
    /// stack and that are still unsaved (no branch, tag, or remote reaches
    /// them). Default: none.
    fn stranded_work(
        &self,
        _ws_id: &str,
        _base: Option<&str>,
        _project_dir: &Path,
        _ws_dir: &Path,
    ) -> Result<Vec<StrandedCommit>> {
        Ok(Vec::new())
    }

    /// Bookmark a single stranded commit under `workon/<ws_id>-<id>` so it
    /// survives teardown, returning a single-line human confirmation. Default: no-op.
    fn save_stranded(&self, _project_dir: &Path, _ws_id: &str, _commit_id: &str) -> Result<String> {
        Ok(String::new())
    }

    /// Stop a workon-generated file (e.g. `.env.test.local`) from surfacing as
    /// a phantom change in the workspace. The file is per-workspace and must
    /// never be committed. Best-effort: failures are warned about, not fatal.
    fn ignore_generated_file(&self, project_dir: &Path, ws_dir: &Path, relpath: &str);
}

/// Detect VCS backend. jj preferred; git fallback when jj unavailable.
pub fn detect(project_dir: &Path) -> Result<Box<dyn Vcs>> {
    if project_dir.join(".jj").is_dir() {
        return Ok(Box::new(JjBackend));
    }

    let has_git = project_dir.join(".git").is_dir();
    if !has_git {
        bail!("not a git or jj repository");
    }

    if jj_available() {
        jj::init_jj(project_dir)?;
        return Ok(Box::new(JjBackend));
    }

    Ok(Box::new(GitBackend))
}

/// [`detect`] for taking a workspace apart, which may refuse it: a project without jj is
/// not given it. With `keep` the folder's work is saved first, which where jj is installed
/// takes the folder's own `.jj`; without one, saving fails and nothing has changed.
pub(crate) fn detect_for_removal(project_dir: &Path, keep: bool) -> Result<Box<dyn Vcs>> {
    let has_jj = project_dir.join(".jj").is_dir();
    if !has_jj && !project_dir.join(".git").is_dir() {
        bail!("not a git or jj repository");
    }
    if has_jj || (keep && jj_available()) {
        return Ok(Box::new(JjBackend));
    }
    Ok(Box::new(GitBackend))
}

pub(crate) fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Append `pattern` to the repo's shared `info/exclude` if not already present.
///
/// Worktrees and jj workspaces share the common git dir's `info/exclude`, so a
/// pattern added here applies to every workspace. That's exactly right for
/// per-workspace generated files like `.env.test.local` — they should never be
/// tracked anywhere. Idempotent: a pattern already on its own line is left alone.
pub(crate) fn append_git_exclude(project_dir: &Path, pattern: &str) -> Result<()> {
    let git_dir = crate::discover::git_common_dir(project_dir)
        .map_err(|e| anyhow::anyhow!("could not locate .git directory: {e}"))?;
    let exclude = git_dir.join("info").join("exclude");

    let existing = std::fs::read_to_string(&exclude).unwrap_or_default();
    if existing.lines().any(|l| l.trim() == pattern) {
        return Ok(());
    }

    if let Some(parent) = exclude.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut content = existing;
    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    content.push_str(pattern);
    content.push('\n');
    std::fs::write(&exclude, content)?;
    Ok(())
}

/// The canonical git remote. Prefers `origin` when present — `git remote` lists
/// alphabetically, so blindly taking the first would pick a deploy mirror like
/// `heroku_test` over `origin`, whose stale `master` then poisons trunk/base
/// resolution. Falls back to the first remote (single-remote repos with a
/// non-`origin` name), then to `origin` as a last resort.
pub(crate) fn detect_git_remote(project_dir: &Path) -> String {
    let remotes = run_git_utf8(project_dir, &["remote"]).unwrap_or_default();
    let names: Vec<&str> = remotes.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    if names.contains(&"origin") {
        return "origin".into();
    }
    names.first().map(|s| (*s).to_string()).unwrap_or_else(|| "origin".into())
}

/// Forget `ws` as a removal does: after its folder has gone.
#[cfg(test)]
pub(crate) fn forget_removed(vcs: &dyn Vcs, project: &Path, ws: &Path) -> Result<()> {
    let target = vcs.forget_target(project, ws)?;
    let _ = std::fs::remove_dir_all(ws);
    target.map_or(Ok(()), |target| vcs.forget_workspace(project, &target))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A backend that takes every default, as a third-party `Vcs` would.
    struct Minimal;
    impl Vcs for Minimal {
        fn detect_trunk(&self, _: &Path) -> Result<String> {
            Ok("main".into())
        }
        fn create_workspace(&self, _: &Path, _: &Path, _: &str, _: &str) -> Result<String> {
            Ok("base".into())
        }
        fn pre_copy_sync(&self, _: &Path) {}
        fn record_working_copy(&self, _: &Path) -> Result<Recording> {
            Ok(Recording::default())
        }
        fn workspace_state(&self, _: &str, _: &Path, _: &Path) -> Result<String> {
            Ok(String::new())
        }
        fn inspect_workspace(&self, _: &str, _: Option<&str>, _: &Path, _: &Path) -> Result<WorkspaceFacts> {
            Ok(WorkspaceFacts::default())
        }
        fn save_work(&self, _: &str, _: Option<&str>, _: &Path, _: &Path, _: bool) -> Result<String> {
            Ok(String::new())
        }
        fn forget_target(&self, _: &Path, _: &Path) -> Result<Option<String>> {
            Ok(None)
        }
        fn forget_workspace(&self, _: &Path, _: &str) -> Result<()> {
            Ok(())
        }
        fn ignore_generated_file(&self, _: &Path, _: &Path, _: &str) {}
    }

    /// `None` would tell the owner that nothing uncommitted can be recovered.
    #[test]
    fn a_backend_that_cannot_list_unrecorded_files_names_none() {
        assert_eq!(Minimal.never_recorded(Path::new("ws")), Some(Vec::new()));
    }

    /// A backend that cannot find stranded work must report none, or teardown
    /// would offer to save commits that do not exist.
    #[test]
    fn stranded_work_defaults_to_none() {
        let dir = Path::new("/nonexistent");
        assert!(Minimal.stranded_work("ws", None, dir, dir).unwrap().is_empty());
        assert_eq!(Minimal.save_stranded(dir, "ws", "abc").unwrap(), "");
    }
}
