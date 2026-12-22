mod git;
pub(crate) mod jj;
mod jj_stack;
pub(crate) mod parse;
pub(crate) mod record;
mod trunk;
pub use self::trunk::PinnedBase;

use std::path::Path;

use anyhow::{bail, Result};
use vcs_runner::{jj_available, run_git_utf8};

pub use self::git::GitBackend;
pub use self::jj::JjBackend;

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
    fn record_working_copy(&self, ws_dir: &Path) -> Result<()>;

    /// Content-based fingerprint of the entire workspace after recording it, used
    /// to detect any edit (including in-place edits to already-changed files)
    /// while waiting at the interactive save prompt.
    fn workspace_state(&self, ws_id: &str, project_dir: &Path, ws_dir: &Path) -> Result<String>;

    /// Files in the workspace whose work would be lost on teardown — i.e.
    /// changes not already reachable from a bookmark/branch or a remote. Work
    /// you've already named or pushed is excluded, so a clean "finish, bookmark,
    /// leave" flow reports nothing and the save prompt stays silent. `base` is
    /// the pinned branch-point commit returned by `create_workspace`.
    fn changed_files(&self, ws_id: &str, base: &str, project_dir: &Path, ws_dir: &Path) -> Result<Vec<String>>;

    /// Bookmark/branch the unsaved in-stack work under `workon/<ws_id>`,
    /// returning a single-line human confirmation on success.
    fn save_work(&self, ws_id: &str, base: &str, project_dir: &Path, ws_dir: &Path) -> Result<String>;
    fn forget_workspace(&self, ws_id: &str, project_dir: &Path, ws_dir: &Path) -> Result<()>;

    /// Unbranched commits ahead of `base` on the current stack that produced no
    /// changed file paths (such as empty or zero-diff merge commits on detached
    /// `HEAD`), so teardown branches `HEAD` to preserve them instead of refusing.
    fn unbranched_empty_commits(
        &self,
        ws_id: &str,
        base: &str,
        project_dir: &Path,
        ws_dir: &Path,
    ) -> Result<Vec<StrandedCommit>>;

    /// Stranded non-empty commits that **this workspace** abandoned off its
    /// stack and that are still unsaved (no bookmark/branch, not pushed,
    /// unreachable). Attribution is per-workspace via the workspace's own pointer
    /// history — jj's operation log, git's per-worktree HEAD reflog — so a
    /// concurrent workspace's orphans are never misattributed here. `base` is
    /// the pinned branch point. Default: none.
    fn stranded_work(
        &self,
        _ws_id: &str,
        _base: &str,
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
    let git_dir = run_git_utf8(project_dir, &["rev-parse", "--absolute-git-dir"])
        .map_err(|e| anyhow::anyhow!("could not locate .git directory: {e}"))?;
    let exclude = Path::new(git_dir.trim()).join("info").join("exclude");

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
        fn record_working_copy(&self, _: &Path) -> Result<()> {
            Ok(())
        }
        fn workspace_state(&self, _: &str, _: &Path, _: &Path) -> Result<String> {
            Ok(String::new())
        }
        fn changed_files(&self, _: &str, _: &str, _: &Path, _: &Path) -> Result<Vec<String>> {
            Ok(Vec::new())
        }
        fn save_work(&self, _: &str, _: &str, _: &Path, _: &Path) -> Result<String> {
            Ok(String::new())
        }
        fn forget_workspace(&self, _: &str, _: &Path, _: &Path) -> Result<()> {
            Ok(())
        }
        fn unbranched_empty_commits(&self, _: &str, _: &str, _: &Path, _: &Path) -> Result<Vec<StrandedCommit>> {
            Ok(Vec::new())
        }
        fn ignore_generated_file(&self, _: &Path, _: &Path, _: &str) {}
    }

    /// A backend that cannot find stranded work must report none, or teardown
    /// would offer to save commits that do not exist.
    #[test]
    fn stranded_work_defaults_to_none() {
        let dir = Path::new("/nonexistent");
        assert!(Minimal.stranded_work("ws", "base", dir, dir).unwrap().is_empty());
    }
}
