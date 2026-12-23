//! Read-only jj queries for unsaved stack commits, diffs, and per-workspace
//! stranded history.

use std::collections::HashSet;
use std::path::Path;

use anyhow::Result;

use super::{parse, record, StackCommit, StrandedCommit};

const DIFF_ENTRY_TEMPLATE: &str = r#"if(self.status() == "renamed", "\"removed\"\0" ++ stringify(self.source().path()).escape_json() ++ "\0", "") ++ self.status().escape_json() ++ "\0" ++ stringify(self.path()).escape_json() ++ "\0""#;
const STACK_COMMIT_TEMPLATE: &str = r#"stringify(self.commit_id()).escape_json() ++ "\0" ++ stringify(self.commit_id().shortest(8)).escape_json() ++ "\0" ++ self.description().escape_json() ++ "\0" ++ if(self.parents().len() <= 1 && !self.conflict(), "1", "0") ++ "\0""#;
const STRANDED_TEMPLATE: &str =
    "stringify(self.commit_id()).escape_json() ++ \"\\0\" ++ stringify(self.commit_id().shortest(8)).escape_json() ++ \"\\0\" ++ self.description().first_line().escape_json() ++ \"\\0\"";

/// Commit ids matching `revset` (validated as hex commit ids). Read-only.
pub(super) fn revset_commit_ids(project_dir: &Path, revset: &str) -> Result<Vec<String>> {
    let out = record::run_jj_clean_utf8(
        project_dir,
        &["log"],
        &["--no-graph", "-r", revset, "-T", r#"self.commit_id() ++ "\n""#],
    )?;
    parse::parse_hex_ids(&out, "jj commit")
}

/// Unbookmarked commits on `ws_id`'s stack ahead of `base`. Read-only.
pub(super) fn unbookmarked_commits(
    ws_id: &str,
    base: &str,
    project_dir: &Path,
    ws_head_id: &str,
) -> Result<Vec<StackCommit>> {
    let ws_head = format!("{}@", crate::divergence::quote_symbol(ws_id));
    let revset = format!("({base}..{ws_head}) & ~ancestors(bookmarks() | remote_bookmarks())");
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

/// Fetch structured `(short_id, summary)` records for `ids` via jj's template output.
pub(super) fn stranded_records(project_dir: &Path, ids: &[String]) -> Result<Vec<StrandedCommit>> {
    let revset = ids.join("|");
    let stdout =
        record::run_jj_clean_utf8(project_dir, &["log"], &["--no-graph", "-r", &revset, "-T", STRANDED_TEMPLATE])?;
    parse::parse_jj_stranded_records(&stdout, ids)
}

/// The repo's orphaned work, across all workspaces: non-empty commits that no
/// bookmark, remote, or working copy still reaches.
pub(super) fn repo_orphans(project_dir: &Path) -> Result<Vec<String>> {
    let revset = "~empty() & ~ancestors(bookmarks() | remote_bookmarks()) \
                  & ~working_copies() & ~ancestors(working_copies())";
    revset_commit_ids(project_dir, revset)
}

/// Which of `orphans` **this workspace's `@` ever pointed at** — via first-class
/// `<ws>@` op-log history, failing closed on any unreadable output.
pub(super) fn abandoned_by_workspace(ws_id: &str, project_dir: &Path, orphans: &[String]) -> Result<Vec<String>> {
    let want: HashSet<&str> = orphans.iter().map(String::as_str).collect();
    let ws_head = format!("{}@", crate::divergence::quote_symbol(ws_id));
    Ok(record::jj_revset_history_clean(project_dir, &ws_head)?
        .into_iter()
        .filter(|cid| want.contains(cid.as_str()))
        .collect())
}
