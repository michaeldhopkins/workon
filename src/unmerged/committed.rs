//! `.workon-disposable` as the trunk has it committed. A work folder's own copy of the file
//! is never read.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Context, Result};

use super::reader::{self, git_text};
use crate::disposable::{self, Disposable, FILE_NAME};
use crate::vcs::record::sanitize_single_line;

const LARGEST: u64 = 64 * 1024;

/// What `commit` says, or `None` when it has the file and it cannot be used.
fn named_at(common: &Path, commit: &str) -> Result<Option<Disposable>> {
    let listed = git_text(common, &["--git-dir", ".", "ls-tree", commit, "--", FILE_NAME])?;
    let Some(line) = listed.lines().next() else { return Ok(Some(Disposable::default())) };
    let mut fields = line.split_whitespace();
    let (Some("100644" | "100755"), Some("blob"), Some(id)) = (fields.next(), fields.next(), fields.next()) else {
        return Ok(None);
    };
    let size = git_text(common, &["--git-dir", ".", "cat-file", "-s", id])?;
    if size.trim().parse::<u64>().context("an unreadable object size")? > LARGEST {
        return Ok(None);
    }
    let cmd = reader::git(common, &["--git-dir", ".", "cat-file", "blob", id]);
    let bytes = reader::run(cmd, reader::LIMIT).map_err(reader::failed)?;
    Ok(String::from_utf8(bytes).ok().and_then(|text| disposable::parse(&text)))
}

/// What every one of `trunks` names. A commit behind another is not asked, and where they
/// have parted a line counts only if each has it.
pub(super) fn read(project: &Path, common: &Path, trunks: &BTreeSet<String>) -> Result<Disposable> {
    if trunks.is_empty() {
        return Ok(Disposable::default());
    }
    let mut args = vec!["--git-dir", ".", "merge-base", "--independent"];
    args.extend(trunks.iter().map(String::as_str));
    let mut said: Option<Disposable> = None;
    for tip in git_text(common, &args)?.lines() {
        let Some(named) = named_at(common, tip)? else {
            // DRAFT
            eprintln!(
                "workon: {FILE_NAME} committed in {} cannot be used, so nothing it names is left out",
                sanitize_single_line(&project.display().to_string())
            );
            return Ok(Disposable::default());
        };
        said = Some(match said {
            Some(before) => before.and(&named),
            None => named,
        });
    }
    Ok(said.unwrap_or_default())
}
