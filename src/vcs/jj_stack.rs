//! Read-only jj queries for unsaved stack commits and diffs.

use std::collections::{BTreeSet, HashSet};
use std::path::Path;

use anyhow::{bail, Result};

use super::{parse, record, StackCommit, StrandedCommit};

const DIFF_ENTRY_TEMPLATE: &str = r#"if(self.status() == "renamed", "\"removed\"\0" ++ stringify(self.source().path()).escape_json() ++ "\0", "") ++ self.status().escape_json() ++ "\0" ++ stringify(self.path()).escape_json() ++ "\0""#;
const STACK_COMMIT_TEMPLATE: &str = r#"stringify(self.commit_id()).escape_json() ++ "\0" ++ stringify(self.commit_id().shortest(8)).escape_json() ++ "\0" ++ self.description().escape_json() ++ "\0" ++ if(self.parents().len() <= 1, "1", "0") ++ "\0""#;
const ORPHAN_REVSET: &str = "~empty() & ~ancestors(bookmarks() | remote_bookmarks()) & ~ancestors(working_copies())";
const MERGE_OP_PARENTS_TEMPLATE: &str =
    r#"if(self.parents().len() > 1, self.parents().map(|p| p.id()).join(",") ++ "\n", "")"#;
const STRANDED_TEMPLATE: &str =
    r#"stringify(self.commit_id().shortest(8)).escape_json() ++ "\0" ++ self.description().escape_json() ++ "\0""#;
const COMMIT_AND_CHANGE_TEMPLATE: &str = r#"self.commit_id() ++ "\0" ++ self.change_id() ++ "\0""#;

/// Commit ids matching `revset` (validated as hex commit ids). Read-only.
pub(super) fn revset_commit_ids(project_dir: &Path, revset: &str) -> Result<Vec<String>> {
    let out = record::run_jj_clean_utf8(
        project_dir,
        &["log"],
        &["--no-graph", "-r", revset, "-T", r#"self.commit_id() ++ "\n""#],
    )?;
    parse::parse_hex_ids(&out, "jj commit")
}

/// Resolve an optional base commit id if it is valid hex and still present in
/// the repository; otherwise `None` (so callers inspect the workspace's own
/// current commit without trusting stale `.workon.json` metadata).
pub(super) fn usable_base<'a>(project_dir: &Path, base: Option<&'a str>) -> Result<Option<&'a str>> {
    let Some(b) = base else { return Ok(None) };
    if parse::validate_hex_id(b, "jj base").is_err() {
        return Ok(None);
    }
    let found = revset_commit_ids(project_dir, &format!("present({b})"))?;
    Ok((!found.is_empty()).then_some(b))
}

/// Unbookmarked commits on `ws_id`'s stack ahead of `base` (or `ws_id`'s own
/// current commit when `base` is unknown). Read-only.
pub(super) fn unbookmarked_commits(
    ws_id: &str,
    base: Option<&str>,
    project_dir: &Path,
    ws_head_id: &str,
) -> Result<Vec<StackCommit>> {
    let ws_head = format!("{}@", crate::divergence::quote_symbol(ws_id));
    let scope = match usable_base(project_dir, base)? {
        Some(b) => format!("{b}..{ws_head}"),
        None => ws_head,
    };
    let revset = format!("({scope}) & ~ancestors(bookmarks() | remote_bookmarks())");
    let stdout =
        record::run_jj_clean_utf8(project_dir, &["log"], &["--no-graph", "-r", &revset, "-T", STACK_COMMIT_TEMPLATE])?;
    parse::parse_jj_stack_commits(&stdout, ws_head_id)
}

/// Changed paths in `ws_id`'s working copy commit relative to its parent(s). Read-only.
pub(super) fn working_copy_changed_paths(ws_id: &str, project_dir: &Path) -> Result<Vec<String>> {
    let ws_head = format!("{}@", crate::divergence::quote_symbol(ws_id));
    let stdout = record::run_jj_clean_utf8(project_dir, &["diff"], &["-r", &ws_head, "-T", DIFF_ENTRY_TEMPLATE])?;
    parse::parse_jj_diff_records(&stdout)
}

/// `(commit_id, change_id)` that `ws_rev` (`present(<ws_id>@)`) resolved to at `op_id`, if any.
fn ws_commit_at_op(project_dir: &Path, ws_rev: &str, op_id: &str) -> Result<Option<(String, String)>> {
    let out = record::run_jj_clean_utf8(
        project_dir,
        &["log"],
        &["--at-operation", op_id, "--no-graph", "-r", ws_rev, "-T", COMMIT_AND_CHANGE_TEMPLATE],
    )?;
    let mut ids = parse::parse_jj_commit_and_change_ids(&out)?;
    match ids.len() {
        0 => Ok(None),
        1 => Ok(Some(ids.remove(0))),
        _ => bail!("multiple working-copy commits at operation {op_id}"),
    }
}

/// Non-empty unbookmarked commits created when `jj workspace update-stale`
/// snapshotted differing files in `ws_id` into a concurrent operation and
/// reconciled it into the operation log. Read-only.
pub(super) fn recovered_commits(ws_id: &str, project_dir: &Path) -> Result<Vec<StrandedCommit>> {
    let orphan_out = record::run_jj_clean_utf8(
        project_dir,
        &["log"],
        &["--no-graph", "-r", ORPHAN_REVSET, "-T", COMMIT_AND_CHANGE_TEMPLATE],
    )?;
    let orphans = parse::parse_jj_commit_and_change_ids(&orphan_out)?;
    if orphans.is_empty() {
        return Ok(Vec::new());
    }
    let op_out =
        record::run_jj_clean_utf8(project_dir, &["op", "log"], &["--no-graph", "-T", MERGE_OP_PARENTS_TEMPLATE])?;
    let merge_parents = parse::parse_jj_merge_op_parents(&op_out)?;
    if merge_parents.is_empty() {
        return Ok(Vec::new());
    }

    let ws_rev = format!("present({}@)", crate::divergence::quote_symbol(ws_id));
    let mut diverged_changes: HashSet<String> = HashSet::new();
    for parent_ops in &merge_parents {
        let mut entries = Vec::with_capacity(parent_ops.len());
        for op_id in parent_ops {
            entries.push(ws_commit_at_op(project_dir, &ws_rev, op_id)?);
        }
        let diverged = entries.first().is_some_and(|first| entries.iter().any(|other| other != first));
        if !diverged {
            continue;
        }
        for (_, change_id) in entries.into_iter().flatten() {
            diverged_changes.insert(change_id);
        }
    }

    // Match orphans by `change_id`: when `reconcile divergent operations` rebases
    // the recovery commit onto a rewritten parent, its commit ID changes while its
    // change ID stays the same as at the snapshot parent operation.
    let recovered: BTreeSet<&str> = orphans
        .iter()
        .filter(|(_, change_id)| diverged_changes.contains(change_id))
        .map(|(commit_id, _)| commit_id.as_str())
        .collect();
    if recovered.is_empty() {
        return Ok(Vec::new());
    }

    let roots: Vec<&str> = recovered.into_iter().collect();
    let revset = format!("heads(({}):: & ({ORPHAN_REVSET}))", roots.join(" | "));
    let stdout =
        record::run_jj_clean_utf8(project_dir, &["log"], &["--no-graph", "-r", &revset, "-T", STRANDED_TEMPLATE])?;
    parse::parse_jj_stranded_records(&stdout)
}
