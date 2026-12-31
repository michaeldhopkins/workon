//! What `destroy` asks of one folder: what in it no commit holds.

use std::path::Path;

use anyhow::{Context, Result};

use super::folder;
use super::project::{self, Project};
use super::reader::{git_text, jj_text, Sandbox};
use crate::ignored::Wanted;

/// Whether jj no longer registers a workspace at `dir`.
pub(crate) fn is_forgotten(dir: &Path, project: &Path) -> Result<bool> {
    if !dir.join(".jj").is_dir() {
        return Ok(false);
    }
    // By name, not path: a folder moved by hand keeps its name.
    let (_, name) = super::oplog::checkout(dir)?;
    Ok(!project::workspaces(project, None)?.iter().any(|ws| ws.name == name))
}

fn sandbox_at(dir: &Path) -> Result<(Sandbox, Option<String>, std::path::PathBuf)> {
    let owner = folder::owner_of(dir)?;
    let common = project::common_dir(&owner)?;
    let commit = if dir.join(".jj").is_dir() {
        if is_forgotten(dir, &owner)? {
            folder::forgotten(dir, &Project::load(&owner, None)?)?.1
        } else {
            jj_text(dir, &["log", "--no-graph", "-r", "@", "-T", "commit_id"])?
        }
    } else {
        git_text(dir, &["rev-parse", "--verify", "HEAD^{commit}"])?
    };
    let exclude = common.join("info/exclude");
    let sandbox = Sandbox::new(&common.join("objects"), Some(commit.trim()), Some(&exclude))?;
    Ok((sandbox, project::excludes_file(&common)?, owner))
}

/// The ignored files of `dir` that exist nowhere else.
pub(crate) fn ignored_work(dir: &Path) -> Result<Vec<String>> {
    let (sandbox, excludes, owner) = sandbox_at(dir)?;
    let ignored = sandbox.status(dir, excludes.as_deref())?.ignored;
    crate::ignored::lost(dir, &ignored, Some(&owner), Wanted::All).context("cannot read the ignored files")
}

/// Every ignored file of a folder just made that no tool can be shown to write again: what
/// workon copied into it or its setup made. The project's copy is not asked, so these stay
/// no one's work after the project's changes.
pub(crate) fn made_at_create(dir: &Path) -> Result<Vec<String>> {
    let (sandbox, excludes, _) = sandbox_at(dir)?;
    let ignored = sandbox.status(dir, excludes.as_deref())?.ignored;
    crate::ignored::lost(dir, &ignored, None, Wanted::All).context("cannot read the ignored files")
}

/// Every file of `dir` that differs from its commit or is ignored work.
pub(crate) fn contents(dir: &Path) -> Result<Vec<String>> {
    let (sandbox, excludes, owner) = sandbox_at(dir)?;
    let found = sandbox.status(dir, excludes.as_deref())?;
    let (mut files, ignored) = (found.changed, found.ignored);
    files.extend(crate::ignored::lost(dir, &ignored, Some(&owner), Wanted::All)?);
    files.retain(|file| !crate::generated::is_unmodified(dir, file));
    Ok(files)
}
