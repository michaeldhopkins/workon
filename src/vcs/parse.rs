//! Strict parsers for machine-readable VCS outputs used by teardown.
//!
//! Any unreadable, truncated, or inconsistent output returns an error so
//! teardown fails closed and keeps the workspace.

use std::collections::HashSet;

use anyhow::{bail, Result};

use super::record::{refused_snapshot_reason, sanitize_single_line};
use super::{Recording, StackCommit, StrandedCommit};

/// Confirm `text` looks like a hexadecimal commit or operation id.
pub(crate) fn validate_hex_id(text: &str, context: &str) -> Result<()> {
    if text.len() < 4 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("unexpected {context} id: {}", sanitize_single_line(text));
    }
    Ok(())
}

/// Parse newline-separated commit/operation ids, rejecting any non-hex line.
pub(crate) fn parse_hex_ids(output: &str, context: &str) -> Result<Vec<String>> {
    let mut ids = Vec::new();
    for raw in output.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        validate_hex_id(trimmed, context)?;
        ids.push(trimmed.to_string());
    }
    Ok(ids)
}

/// Verify `jj sparse list` reports only `.` (the full working-tree view).
pub(crate) fn check_full_sparse_tree(stdout: &str) -> Result<()> {
    let patterns: Vec<&str> = stdout.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    if patterns == ["."] {
        return Ok(());
    }
    if patterns.is_empty() {
        bail!("sparse workspace state is unknown (`jj sparse list` returned no patterns)");
    }
    bail!("sparse workspace patterns are active ({})", sanitize_single_line(&patterns.join(", ")));
}

/// Extract raw untracked paths from `jj status` stdout. Requires at least one
/// `? ` line after `Untracked paths:` so a tracked filename containing
/// `\nUntracked paths:` never triggers a false positive.
pub(crate) fn untracked_paths(stdout: &str) -> Vec<String> {
    let mut in_untracked = false;
    let mut paths = Vec::new();
    for raw in stdout.lines() {
        if !in_untracked {
            if raw == "Untracked paths:" {
                in_untracked = true;
            }
            continue;
        }
        if let Some(rest) = raw.strip_prefix("? ") {
            paths.push(rest.to_string());
        } else if !raw.trim().is_empty() {
            in_untracked = false;
        }
    }
    paths
}

/// The paths in jj's refused-snapshot warning when every one was refused for
/// its size. `None` for any other kind of refusal or an unreadable warning.
fn size_refused_paths(stderr: &str) -> Option<Vec<String>> {
    if stderr.to_ascii_lowercase().contains("failed to snapshot") {
        return None;
    }
    let mut lines = stderr.lines().skip_while(|l| !l.contains("Refused to snapshot some files:"));
    lines.next()?;
    let mut paths = Vec::new();
    for line in lines.take_while(|l| !l.starts_with("Hint:") && !l.starts_with("Warning:")) {
        let (path_and_size, _) = line.strip_prefix("  ")?.split_once("; the maximum size allowed is ")?;
        paths.push(path_and_size.rsplit_once(": ")?.0.to_string());
    }
    (!paths.is_empty()).then_some(paths)
}

/// Verify `jj status` refused nothing except files over the size limit, and
/// return those along with any raw untracked paths listed on stdout.
pub(crate) fn check_jj_status(stdout: &str, stderr: &str) -> Result<Recording> {
    let mut oversized = Vec::new();
    if let Some(reason) = refused_snapshot_reason(stderr) {
        let Some(paths) = size_refused_paths(stderr) else { bail!("{reason}") };
        oversized = paths;
    }
    Ok(Recording { untracked: untracked_paths(stdout), oversized })
}

/// Split NUL-terminated string fields, failing if non-empty output lacks a
/// trailing NUL terminator.
fn split_nul_terminated_str<'a>(output: &'a str, context: &str) -> Result<Vec<&'a str>> {
    if output.is_empty() {
        return Ok(Vec::new());
    }
    let Some(body) = output.strip_suffix('\0') else {
        bail!("truncated {context} output");
    };
    Ok(body.split('\0').collect())
}

/// Parse `jj diff -T` records of `status.escape_json() ++ "\0" ++ stringify(path).escape_json() ++ "\0"`.
pub(crate) fn parse_jj_diff_records(output: &str) -> Result<Vec<String>> {
    let fields = split_nul_terminated_str(output, "jj diff")?;
    let (pairs, rem) = fields.as_chunks::<2>();
    if !rem.is_empty() {
        bail!("unpaired fields in jj diff output");
    }
    let mut paths = Vec::with_capacity(pairs.len());
    for pair in pairs {
        let status: String = serde_json::from_str(pair[0]).map_err(|_| anyhow::anyhow!("unreadable jj diff status"))?;
        if !matches!(status.as_str(), "modified" | "added" | "removed" | "copied" | "renamed") {
            bail!("unexpected jj diff status: {}", sanitize_single_line(&status));
        }
        let path: String = serde_json::from_str(pair[1]).map_err(|_| anyhow::anyhow!("unreadable jj diff path"))?;
        if path.is_empty() {
            bail!("empty path in jj diff output");
        }
        paths.push(path);
    }
    Ok(paths)
}

/// Parse `jj log -T` records for unbookmarked stack commits:
/// `stringify(commit_id).escape_json() ++ "\0" ++ stringify(commit_id.shortest(8)).escape_json() ++ "\0" ++ description.escape_json() ++ "\0" ++ ("1"|"0") ++ "\0"`.
pub(crate) fn parse_jj_stack_commits(output: &str, ws_head_id: &str) -> Result<Vec<StackCommit>> {
    let fields = split_nul_terminated_str(output, "jj stack log")?;
    let (quads, rem) = fields.as_chunks::<4>();
    if !rem.is_empty() {
        bail!("unpaired fields in jj stack log output");
    }
    let mut commits = Vec::with_capacity(quads.len());
    for quad in quads {
        let full_id: String = serde_json::from_str(quad[0]).map_err(|_| anyhow::anyhow!("unreadable jj commit id"))?;
        validate_hex_id(&full_id, "jj commit")?;
        let short_id: String = serde_json::from_str(quad[1]).map_err(|_| anyhow::anyhow!("unreadable jj short id"))?;
        validate_hex_id(&short_id, "jj short commit")?;
        let desc: String = serde_json::from_str(quad[2]).map_err(|_| anyhow::anyhow!("unreadable jj description"))?;
        let single_parent = match quad[3] {
            "1" => true,
            "0" => false,
            other => bail!("unexpected jj commit flag: {}", sanitize_single_line(other)),
        };
        let is_jj_working_copy = full_id == ws_head_id;
        let can_leave_out_if_generated_only = is_jj_working_copy && single_parent && desc.is_empty();
        let summary = if desc.trim().is_empty() {
            "(no description set)".to_string()
        } else {
            desc.lines().next().unwrap_or("").to_string()
        };
        commits.push(StackCommit {
            id: short_id,
            summary,
            is_jj_working_copy,
            can_leave_out_if_generated_only,
            wc_changed_paths: Vec::new(),
        });
    }
    Ok(commits)
}

/// Parse `jj op log -T` lines listing parent operation IDs of merge operations
/// (`self.parents().len() > 1`), one comma-separated line per merge op.
pub(crate) fn parse_jj_merge_op_parents(output: &str) -> Result<Vec<Vec<String>>> {
    let mut groups = Vec::new();
    for raw in output.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parents = Vec::new();
        for piece in trimmed.split(',') {
            let id = piece.trim();
            validate_hex_id(id, "jj op")?;
            parents.push(id.to_string());
        }
        if parents.len() < 2 {
            bail!("expected at least two parent operations in jj op log: {}", sanitize_single_line(trimmed));
        }
        groups.push(parents);
    }
    Ok(groups)
}

/// Parse NUL-terminated `(commit_id, change_id)` pairs from `jj log -T`.
pub(crate) fn parse_jj_commit_and_change_ids(output: &str) -> Result<Vec<(String, String)>> {
    let fields = split_nul_terminated_str(output, "jj commit ids")?;
    let (pairs, rem) = fields.as_chunks::<2>();
    if !rem.is_empty() {
        bail!("unpaired fields in jj commit ids output");
    }
    let mut out = Vec::with_capacity(pairs.len());
    for pair in pairs {
        validate_hex_id(pair[0], "jj commit")?;
        if pair[1].len() < 4 || !pair[1].bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()) {
            bail!("unexpected jj change id: {}", sanitize_single_line(pair[1]));
        }
        out.push((pair[0].to_string(), pair[1].to_string()));
    }
    Ok(out)
}

/// Parse `jj log -T` records for stranded recovery commits:
/// `stringify(commit_id.shortest(8)).escape_json() ++ "\0" ++ description.escape_json() ++ "\0"`.
pub(crate) fn parse_jj_stranded_records(output: &str) -> Result<Vec<StrandedCommit>> {
    let fields = split_nul_terminated_str(output, "jj stranded log")?;
    let (pairs, rem) = fields.as_chunks::<2>();
    if !rem.is_empty() {
        bail!("unpaired fields in jj stranded log output");
    }
    let mut commits = Vec::with_capacity(pairs.len());
    for pair in pairs {
        let short_id: String = serde_json::from_str(pair[0]).map_err(|_| anyhow::anyhow!("unreadable jj short id"))?;
        validate_hex_id(&short_id, "jj short commit")?;
        let desc: String = serde_json::from_str(pair[1]).map_err(|_| anyhow::anyhow!("unreadable jj description"))?;
        let summary = if desc.trim().is_empty() {
            "(no description set)".to_string()
        } else {
            desc.lines().next().unwrap_or("").to_string()
        };
        commits.push(StrandedCommit { id: short_id, summary });
    }
    Ok(commits)
}

fn is_valid_git_status_code(b: u8) -> bool {
    matches!(b, b' ' | b'M' | b'T' | b'A' | b'D' | b'R' | b'C' | b'U' | b'?' | b'!')
}

fn split_nul_terminated_bytes<'a>(bytes: &'a [u8], context: &str) -> Result<Vec<&'a [u8]>> {
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    let Some(body) = bytes.strip_suffix(b"\0") else {
        bail!("truncated {context} output");
    };
    Ok(body.split(|&b| b == b'\0').collect())
}

/// One record from `git status --porcelain=v1 -uall -z`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitStatusEntry {
    pub x: u8,
    pub y: u8,
    pub path: String,
    pub old_path: Option<String>,
}

/// Parse `git status --porcelain=v1 -uall -z` bytes into structured records,
/// rejecting any malformed, non-UTF-8, or truncated entry.
pub(crate) fn parse_git_status_entries_z(bytes: &[u8]) -> Result<Vec<GitStatusEntry>> {
    let entries = split_nul_terminated_bytes(bytes, "git status")?;
    let mut out = Vec::new();
    let mut i = 0;
    while i < entries.len() {
        let entry = entries[i];
        if entry.len() < 4 || entry[2] != b' ' {
            bail!("unreadable git status record");
        }
        let (x, y) = (entry[0], entry[1]);
        if !is_valid_git_status_code(x) || !is_valid_git_status_code(y) || (x == b' ' && y == b' ') {
            bail!("unexpected git status code");
        }
        let path = std::str::from_utf8(&entry[3..]).map_err(|_| anyhow::anyhow!("non-utf-8 path in git status"))?;
        if path.is_empty() {
            bail!("empty path in git status");
        }
        i += 1;
        let old_path = if x == b'R' || x == b'C' {
            let Some(old_bytes) = entries.get(i) else {
                bail!("truncated rename in git status");
            };
            let old =
                std::str::from_utf8(old_bytes).map_err(|_| anyhow::anyhow!("non-utf-8 rename source in git status"))?;
            if old.is_empty() {
                bail!("empty rename source in git status");
            }
            i += 1;
            Some(old.to_string())
        } else {
            None
        };
        out.push(GitStatusEntry { x, y, path: path.to_string(), old_path });
    }
    Ok(out)
}

/// Parse zero or more `git log -z --format=%h%x00%s` commit records.
pub(crate) fn parse_git_commit_records(bytes: &[u8]) -> Result<Vec<StrandedCommit>> {
    let fields = split_nul_terminated_bytes(bytes, "git log")?;
    let (pairs, rem) = fields.as_chunks::<2>();
    if !rem.is_empty() {
        bail!("unexpected git log field count: {}", fields.len());
    }
    let mut commits = Vec::with_capacity(pairs.len());
    for pair in pairs {
        let id = std::str::from_utf8(pair[0]).map_err(|_| anyhow::anyhow!("non-utf-8 git commit id"))?.to_string();
        validate_hex_id(&id, "git commit")?;
        let desc = std::str::from_utf8(pair[1]).map_err(|_| anyhow::anyhow!("non-utf-8 git commit subject"))?;
        let summary = if desc.trim().is_empty() { "(no description set)".to_string() } else { desc.to_string() };
        commits.push(StrandedCommit { id, summary });
    }
    Ok(commits)
}

/// Parse `git log -z --format=%H%x00%P%x00%h%x00%s` and return only the maximal
/// commits (those with no descendant inside the same commit set). Saving each
/// tip keeps every ancestor commit in the subgraph reachable too.
pub(crate) fn parse_git_stranded_tips(bytes: &[u8]) -> Result<Vec<StrandedCommit>> {
    let fields = split_nul_terminated_bytes(bytes, "git stranded log")?;
    let (quads, rem) = fields.as_chunks::<4>();
    if !rem.is_empty() {
        bail!("unexpected git stranded log field count: {}", fields.len());
    }
    let mut parents = HashSet::new();
    let mut rows = Vec::with_capacity(quads.len());
    for quad in quads {
        let full = std::str::from_utf8(quad[0]).map_err(|_| anyhow::anyhow!("non-utf-8 git commit id"))?;
        validate_hex_id(full, "git commit")?;
        let parents_str = std::str::from_utf8(quad[1]).map_err(|_| anyhow::anyhow!("non-utf-8 git parents"))?;
        for parent in parents_str.split_whitespace() {
            validate_hex_id(parent, "git parent")?;
            parents.insert(parent);
        }
        let short = std::str::from_utf8(quad[2]).map_err(|_| anyhow::anyhow!("non-utf-8 git short id"))?;
        validate_hex_id(short, "git short commit")?;
        let desc = std::str::from_utf8(quad[3]).map_err(|_| anyhow::anyhow!("non-utf-8 git commit subject"))?;
        let summary = if desc.trim().is_empty() { "(no description set)".to_string() } else { desc.to_string() };
        rows.push((full, StrandedCommit { id: short.to_string(), summary }));
    }
    let mut seen = HashSet::new();
    let mut tips = Vec::new();
    for (full, commit) in rows {
        if !parents.contains(full) && seen.insert(full) {
            tips.push(commit);
        }
    }
    Ok(tips)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn sparse_tree_requires_only_dot() {
        assert!(check_full_sparse_tree(".\n").is_ok());
        assert!(check_full_sparse_tree("README.md\n").is_err());
        assert!(check_full_sparse_tree(".\nextra\n").is_err());
        assert!(check_full_sparse_tree("").is_err());
    }

    #[test]
    fn untracked_paths_reads_only_the_untracked_section() {
        assert!(untracked_paths("? before\nWorking copy : x\n").is_empty());
        assert_eq!(untracked_paths("Untracked paths:\n? a\n\n? b\nWorking copy : x\n? after\n"), ["a", "b"]);
    }

    #[test]
    fn a_git_status_record_with_any_one_fault_is_refused() {
        for record in [&b"ZM a\0"[..], b"MZ a\0", b"   a\0", b"MMxa\0"] {
            assert!(parse_git_status_entries_z(record).is_err(), "{:?}", String::from_utf8_lossy(record));
        }
    }

    #[test]
    fn check_jj_status_collects_untracked_requires_question_line_and_rejects_refused() {
        let check_jj_status = |stdout, stderr| check_jj_status(stdout, stderr).map(|r| r.untracked);
        assert_eq!(
            check_jj_status("The working copy has no changes.\nWorking copy  (@) : abcdef\n", "").unwrap(),
            Vec::<String>::new()
        );
        // Empty `Untracked paths:` heading (e.g. from filename "foo\nUntracked paths:") does not trigger.
        let fake_heading = "Working copy changes:\nA foo\nUntracked paths:\nWorking copy  (@) : abcdef\n";
        assert_eq!(check_jj_status(fake_heading, "").unwrap(), Vec::<String>::new());
        // Fake heading before a real Untracked paths section does not mask the real one.
        let fake_then_real = "Working copy changes:\nA foo\nUntracked paths:\nM bar\nUntracked paths:\n? real.txt\n";
        assert_eq!(check_jj_status(fake_then_real, "").unwrap(), vec!["real.txt"]);

        let untracked = "Working copy  (@) : abcdef\nUntracked paths:\n? new2.txt\n";
        assert_eq!(check_jj_status(untracked, "").unwrap(), vec!["new2.txt"]);
        let untracked_middle = "Untracked paths:\n? a.txt\n? b.txt\nWorking copy  (@) : abcdef\n";
        assert_eq!(check_jj_status(untracked_middle, "").unwrap(), vec!["a.txt", "b.txt"]);
        assert_eq!(check_jj_status("Untracked paths:\n?  \n", "").unwrap(), vec![" "]);
        assert!(check_jj_status("", "Warning: Refused to snapshot some files:\n  big.bin: too big\n").is_err());
    }

    #[test]
    fn only_refusals_for_size_are_reported_as_files_to_move() {
        let size = "Warning: Refused to snapshot some files:\n  new dir/a: b.sql: 2.0MiB (2097152 bytes); the maximum size allowed is 1.0MiB (1048576 bytes)\nHint: x\n  - y\n";
        assert_eq!(check_jj_status("", size).unwrap().oversized, vec!["new dir/a: b.sql"]);
        let mixed = "Warning: Refused to snapshot some files:\n  a: 2.0MiB; the maximum size allowed is 1.0MiB\n  b: unreadable\n";
        assert!(check_jj_status("", mixed).is_err());
    }

    #[test]
    fn jj_commit_and_change_ids_rejects_unpaired_and_invalid_change_id() {
        assert!(parse_jj_commit_and_change_ids("deadbeef\0").is_err());
        assert!(parse_jj_commit_and_change_ids("deadbeef\0BAD!\0").is_err());
        assert!(parse_jj_commit_and_change_ids("deadbeef\0abc\0").is_err());
    }

    #[test]
    fn jj_stranded_records_rejects_unpaired_fields_and_formats_blank_or_multiline_descriptions() {
        assert!(parse_jj_stranded_records("\"deadbeef\"\0").is_err());
        let raw = "\"deadbeef\"\0\"   \"\0\"cafebabe\"\0\"first line\\nsecond line\"\0";
        let got = parse_jj_stranded_records(raw).unwrap();
        assert_eq!(
            got,
            vec![
                StrandedCommit { id: "deadbeef".into(), summary: "(no description set)".into() },
                StrandedCommit { id: "cafebabe".into(), summary: "first line".into() },
            ]
        );
    }

    #[test]
    fn git_stranded_tips_rejects_truncation_and_keeps_only_maximal_commits() {
        let mut raw = Vec::new();
        for (full, parents, short, msg) in
            [("aaaa1111", "", "aaaa111", "first"), ("bbbb2222", "aaaa1111", "bbbb222", "child")]
        {
            for field in [full, parents, short, msg] {
                raw.extend_from_slice(field.as_bytes());
                raw.push(0);
            }
        }
        let tips = parse_git_stranded_tips(&raw).unwrap();
        assert_eq!(tips, vec![StrandedCommit { id: "bbbb222".into(), summary: "child".into() }]);
        if let Some(truncated) = raw.strip_suffix(b"\0") {
            assert!(parse_git_stranded_tips(truncated).is_err());
        }
    }

    proptest! {
        #[test]
        fn jj_diff_records_round_trip_arbitrary_paths_and_reject_truncation(
            entries in proptest::collection::vec(
                (prop::sample::select(vec!["modified", "added", "removed", "copied", "renamed"]), "[a-zA-Z0-9_./ {}\"=>-]{1,24}"),
                0..6,
            )
        ) {
            let mut raw = String::new();
            let mut expected = Vec::new();
            for (status, path) in &entries {
                raw.push_str(&serde_json::to_string(status).unwrap());
                raw.push('\0');
                raw.push_str(&serde_json::to_string(path).unwrap());
                raw.push('\0');
                expected.push(path.clone());
            }
            let parsed = parse_jj_diff_records(&raw).unwrap();
            prop_assert_eq!(parsed, expected);
            if let Some(truncated) = raw.strip_suffix('\0')
                && !truncated.is_empty()
            {
                prop_assert!(parse_jj_diff_records(truncated).is_err());
            }
        }

        #[test]
        fn git_status_z_round_trips_and_consumes_renames(
            items in proptest::collection::vec(
                (
                    prop::sample::select(vec![" M", "A ", " D", "??", "R "]),
                    "[a-zA-Z0-9_./ -]{1,20}",
                    "[a-zA-Z0-9_./ -]{1,20}",
                ),
                0..6,
            )
        ) {
            let mut raw = Vec::new();
            let mut expected = Vec::new();
            for (code, path, old) in &items {
                raw.extend_from_slice(code.as_bytes());
                raw.push(b' ');
                raw.extend_from_slice(path.as_bytes());
                raw.push(0);
                if code.starts_with('R') {
                    raw.extend_from_slice(old.as_bytes());
                    raw.push(0);
                }
                expected.push((path.clone(), code.starts_with('R').then(|| old.clone())));
            }
            let parsed: Vec<_> =
                parse_git_status_entries_z(&raw).unwrap().into_iter().map(|e| (e.path, e.old_path)).collect();
            prop_assert_eq!(parsed, expected);
        }

        #[test]
        fn git_commit_records_round_trip_and_reject_truncation(
            items in proptest::collection::vec(("[0-9a-f]{7,12}", "[a-zA-Z0-9 ._-]{0,24}"), 0..6)
        ) {
            let mut raw = Vec::new();
            for (id, subject) in &items {
                raw.extend_from_slice(id.as_bytes());
                raw.push(0);
                raw.extend_from_slice(subject.as_bytes());
                raw.push(0);
            }
            let parsed = parse_git_commit_records(&raw).unwrap();
            prop_assert_eq!(parsed.len(), items.len());
            for (got, (id, subject)) in parsed.iter().zip(&items) {
                prop_assert_eq!(&got.id, id);
                let expected = if subject.trim().is_empty() { "(no description set)" } else { subject.as_str() };
                prop_assert_eq!(&got.summary, expected);
            }
            if let Some(truncated) = raw.strip_suffix(b"\0")
                && !truncated.is_empty()
            {
                prop_assert!(parse_git_commit_records(truncated).is_err());
            }
        }

        #[test]
        fn jj_stack_commits_mark_only_undescribed_single_parent_working_copy_as_leavable(
            desc in "([a-z]{1,12})?",
            single_parent_clean in any::<bool>(),
            is_wc in any::<bool>(),
        ) {
            let wc_id = "0123456789abcdef";
            let cid = if is_wc { wc_id } else { "fedcba9876543210" };
            let raw = format!(
                "{}\0{}\0{}\0{}\0",
                serde_json::to_string(cid).unwrap(),
                serde_json::to_string(&cid[..8]).unwrap(),
                serde_json::to_string(&desc).unwrap(),
                if single_parent_clean { "1" } else { "0" },
            );
            let parsed = parse_jj_stack_commits(&raw, wc_id).unwrap();
            prop_assert_eq!(parsed.len(), 1);
            prop_assert_eq!(parsed[0].is_jj_working_copy, is_wc);
            prop_assert_eq!(
                parsed[0].can_leave_out_if_generated_only,
                is_wc && single_parent_clean && desc.is_empty()
            );
        }

        #[test]
        fn untracked_paths_captures_every_untracked_file(
            files in proptest::collection::vec("[a-z0-9_.-]{1,12}", 1..5),
        ) {
            let mut stdout = String::from("Working copy changes:\nM a.txt\nUntracked paths:\n");
            for f in &files {
                stdout.push_str("? ");
                stdout.push_str(f);
                stdout.push('\n');
            }
            stdout.push_str("Working copy  (@) : deadbeef\n");
            prop_assert_eq!(untracked_paths(&stdout), files);
        }

        #[test]
        fn untracked_paths_requires_question_line(prefix in "[a-zA-Z0-9 ._-]{0,20}") {
            let without_question =
                format!("Working copy changes:\nA {prefix}\nUntracked paths:\nWorking copy  (@) : deadbeef\n");
            prop_assert!(untracked_paths(&without_question).is_empty());
        }

        #[test]
        fn hex_id_parser_accepts_only_valid_ids(id in "[0-9a-f]{4,40}") {
            prop_assert_eq!(parse_hex_ids(&format!("{id}\n"), "commit").unwrap(), vec![id]);
            prop_assert!(parse_hex_ids("\x1b[31mdeadbeef\x1b[39m\n", "commit").is_err());
        }

        #[test]
        fn git_stranded_tips_returns_only_maximal_commits_and_rejects_truncation(
            count in 0usize..6,
            links in proptest::collection::vec(any::<usize>(), 0..6),
        ) {
            let ids: Vec<String> = (0..count).map(|i| format!("{i:08x}")).collect();
            let mut has_child = vec![false; count];
            let mut raw = Vec::new();
            for i in 0..count {
                let parents = if i > 0 && links.get(i).is_some_and(|v| v % 2 == 0) {
                    let p = links[i] % i;
                    has_child[p] = true;
                    ids[p].clone()
                } else {
                    String::new()
                };
                for field in [&ids[i], &parents, &ids[i][..7], "msg"] {
                    raw.extend_from_slice(field.as_bytes());
                    raw.push(0);
                }
            }
            let tips = parse_git_stranded_tips(&raw).unwrap();
            let expected: Vec<String> =
                (0..count).filter(|&i| !has_child[i]).map(|i| ids[i][..7].to_string()).collect();
            let got: Vec<String> = tips.into_iter().map(|c| c.id).collect();
            prop_assert_eq!(got, expected);
            if let Some(truncated) = raw.strip_suffix(b"\0")
                && !truncated.is_empty()
            {
                prop_assert!(parse_git_stranded_tips(truncated).is_err());
            }
        }

        #[test]
        fn jj_merge_op_parents_round_trip_and_require_two_hex_ids(
            groups in proptest::collection::vec(proptest::collection::vec("[0-9a-f]{4,16}", 2..4), 0..5),
            single in "[0-9a-f]{4,16}",
        ) {
            let raw: String = groups.iter().map(|g| format!("{}\n", g.join(","))).collect();
            prop_assert_eq!(parse_jj_merge_op_parents(&raw).unwrap(), groups);
            let one = format!("{single}\n");
            prop_assert!(parse_jj_merge_op_parents(&one).is_err());
            prop_assert!(parse_jj_merge_op_parents("not-hex,deadbeef\n").is_err());
        }

        #[test]
        fn jj_commit_and_change_ids_round_trip_and_reject_truncation(
            items in proptest::collection::vec(("[0-9a-f]{4,16}", "[k-z0-9]{4,16}"), 0..5),
        ) {
            let mut raw = String::new();
            for (commit_id, change_id) in &items {
                raw.push_str(commit_id);
                raw.push('\0');
                raw.push_str(change_id);
                raw.push('\0');
            }
            prop_assert_eq!(parse_jj_commit_and_change_ids(&raw).unwrap(), items);
            if let Some(truncated) = raw.strip_suffix('\0')
                && !truncated.is_empty()
            {
                prop_assert!(parse_jj_commit_and_change_ids(truncated).is_err());
            }
        }

        #[test]
        fn jj_stranded_records_round_trip_and_reject_truncation(
            items in proptest::collection::vec(("[0-9a-f]{4,12}", "[a-zA-Z0-9 ._\n-]{0,24}"), 0..5),
        ) {
            let mut raw = String::new();
            for (id, desc) in &items {
                raw.push_str(&serde_json::to_string(id).unwrap());
                raw.push('\0');
                raw.push_str(&serde_json::to_string(desc).unwrap());
                raw.push('\0');
            }
            let parsed = parse_jj_stranded_records(&raw).unwrap();
            prop_assert_eq!(parsed.len(), items.len());
            for (got, (id, desc)) in parsed.iter().zip(&items) {
                prop_assert_eq!(&got.id, id);
                let expected = if desc.trim().is_empty() {
                    "(no description set)"
                } else {
                    desc.lines().next().unwrap_or("")
                };
                prop_assert_eq!(&got.summary, expected);
            }
            if let Some(truncated) = raw.strip_suffix('\0')
                && !truncated.is_empty()
            {
                prop_assert!(parse_jj_stranded_records(truncated).is_err());
            }
        }
    }
}
