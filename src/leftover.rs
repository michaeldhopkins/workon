//! What `destroy` does where saving cannot run: a folder jj has forgotten or whose
//! repository is gone, and ignored files that no save holds. Sentences marked DRAFT await
//! the owner's wording.

use std::cell::Cell;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::generated::read_meta;
use crate::ignored::{Known, Wanted};
use crate::kept::Moved;
use crate::predestroy::Gate;
use crate::removal::{Plan, Removal, Stamp};
use crate::teardown_words::kept_footer;
use crate::vcs::record::sanitize_single_line;
use crate::workspace::Workspace;

/// Files named in one message.
const NAMED: usize = 10;

fn named(files: &[String]) -> String {
    let mut text = files.iter().take(NAMED).map(|file| sanitize_single_line(file)).collect::<Vec<_>>().join(", ");
    if files.len() > NAMED {
        text = format!("{text} and {} more", files.len() - NAMED);
    }
    text
}

/// Whether jj has forgotten the workspace and removing it loses nothing, so there is nothing
/// to save. One that would lose something is an error naming it.
pub(crate) fn forgotten_without_work(
    ws: &Workspace,
    ws_dir: &Path,
    gate: &Gate,
    read_from: &Cell<Option<Stamp>>,
) -> Result<bool> {
    if !crate::unmerged::is_forgotten(ws_dir, &ws.project_dir).unwrap_or(false) {
        return Ok(false);
    }
    gate.check(&ws.project_dir, ws_dir)?;
    read_from.set(Some(crate::removal::stamp(ws_dir)?));
    let folder = ws_dir.to_path_buf();
    let count = crate::unmerged::count(std::slice::from_ref(&folder)).remove(&folder);
    if count == Some(Ok(0)) {
        return Ok(true);
    }
    let files = crate::unmerged::contents(ws_dir).map_or_else(|_| "not read".to_string(), |files| named(&files));
    let commits = match count {
        Some(Ok(number)) => number.to_string(),
        _ => "unknown".to_string(),
    };
    // DRAFT
    bail!(
        "jj has forgotten this workspace and removing it would lose work (unmerged: {commits}; files: {files}), so \
         it was kept.\n{}",
        kept_footer(ws_dir, ws_dir)
    )
}

/// Move the ignored files that exist nowhere else out of the folder, and say where.
pub(crate) fn keep_ignored(ws_id: &str, ws_dir: &Path) -> Result<Vec<String>> {
    // With no repository link there are no ignore rules, so no file is an ignored one.
    if [".git", ".jj"].iter().all(|link| !ws_dir.join(link).exists()) {
        return Ok(Vec::new());
    }
    let files = crate::unmerged::ignored_work(ws_dir)?;
    let mut moved = Moved::default();
    let done = crate::discover::worktrees_dir()
        .and_then(|root| crate::kept::move_out(&root, ws_dir, ws_id, &files, &mut moved));
    if !moved.files.is_empty() {
        // DRAFT
        crate::emit!("Kept ignored files in {}:", sanitize_single_line(&moved.folder.display().to_string()));
        for file in &moved.files {
            crate::emit!("    {}", sanitize_single_line(&file.name));
        }
    }
    done.context("cannot keep the ignored files")?;
    Ok(moved.paths())
}

/// Where the folder's link says its repository is, when nothing is there any more.
pub(crate) fn gone_repository(dir: &Path) -> Option<PathBuf> {
    let missing = |path: &Path| matches!(path.try_exists(), Ok(false));
    let jj = dir.join(".jj").join("repo");
    if let Ok(target) = std::fs::read_to_string(&jj) {
        let store = dir.join(".jj").join(target.trim_end_matches('\n'));
        return missing(&store).then_some(store);
    }
    if dir.join(".jj").exists() {
        return None;
    }
    let link = std::fs::read_to_string(dir.join(".git")).ok()?;
    let admin = dir.join(crate::discover::parse_gitdir_file(&link)?);
    let common = admin.parent()?.parent()?;
    missing(common).then(|| common.to_path_buf())
}

/// Remove a folder whose repository is gone. Nothing can show that a file in it is anywhere
/// else, so only one holding no file but build output goes, unless `no_save`.
pub(crate) fn remove_gone(dir: &Path, repository: &Path, no_save: bool) -> Result<String> {
    let name = dir.file_name().and_then(|name| name.to_str()).context("the folder has no name")?;
    let gate = Gate::load()?;
    gate.check(repository, dir)?;
    let read_from = Some(crate::removal::stamp(dir)?);
    if !no_save {
        let top = std::fs::read_dir(dir)?
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect::<std::io::Result<Vec<_>>>()?;
        let files = crate::ignored::lost(dir, &top, Known::Nothing, Wanted::All)?;
        crate::nested::must_hold_none(dir).map_err(anyhow::Error::msg)?;
        if !files.is_empty() {
            // DRAFT
            bail!(
                "its repository is gone, so nothing shows these files are anywhere else: {}. The folder was \
                 kept.\n{}",
                named(&files),
                kept_footer(dir, dir)
            );
        }
    }
    let meta = read_meta(dir);
    let for_labels = meta.for_labels.clone();
    let removal = Removal::begin(Plan {
        ws_id: name.to_string(),
        name: None,
        project: repository.to_path_buf(),
        folder: dir.to_path_buf(),
        forget: None,
        resources: meta.resources_or_legacy(),
        for_labels,
        read_from,
    })?;
    if let Err(err) = removal.move_aside() {
        removal.discard();
        return Err(err.context("the workspace was kept"));
    }
    removal.drop_databases();
    if !no_save {
        removal.hold_newer()?;
    }
    removal.delete(false)?;
    Ok(name.to_string())
}
