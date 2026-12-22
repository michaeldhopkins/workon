//! Strict parsers for machine-readable VCS outputs used by teardown.
//!
//! Any unreadable, truncated, or inconsistent output returns an error so
//! teardown fails closed and keeps the workspace.

use std::collections::HashSet;

use anyhow::{bail, Result};

use super::record::{refused_snapshot_reason, sanitize_single_line};
use super::StrandedCommit;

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

/// Detect an `Untracked paths:` section in `jj status` stdout. Requires at
/// least one `? ` line after the heading so a tracked filename containing
/// `\nUntracked paths:` never triggers a false positive, and skips paths
/// matched by `is_unmodified_generated`.
pub(crate) fn untracked_paths_reason(
    stdout: &str,
    mut is_unmodified_generated: impl FnMut(&str) -> bool,
) -> Option<String> {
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
            if is_unmodified_generated(rest) {
                continue;
            }
            let path = sanitize_single_line(rest);
            paths.push(if path.is_empty() { "(whitespace path)".to_string() } else { path });
        } else if !raw.trim().is_empty() {
            in_untracked = false;
        }
    }
    (!paths.is_empty()).then(|| format!("untracked files not snapshotted by jj: {}", paths.join(", ")))
}

/// Verify `jj status` output completed cleanly with no refused snapshot or
/// untracked paths.
pub(crate) fn check_jj_status(
    stdout: &str,
    stderr: &str,
    is_unmodified_generated: impl FnMut(&str) -> bool,
) -> Result<()> {
    if let Some(reason) = refused_snapshot_reason(stderr) {
        bail!("{reason}");
    }
    if let Some(reason) = untracked_paths_reason(stdout, is_unmodified_generated) {
        bail!("{reason}");
    }
    Ok(())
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

/// Parse `jj log -T` records for stranded commits:
/// `stringify(commit_id).escape_json() ++ "\0" ++ stringify(commit_id.shortest(8)).escape_json() ++ "\0" ++ description.first_line().escape_json() ++ "\0"`.
/// Fails if any field is unreadable or if the returned commit count/ids do not
/// match `expected_ids`.
pub(crate) fn parse_jj_stranded_records(output: &str, expected_ids: &[String]) -> Result<Vec<StrandedCommit>> {
    let fields = split_nul_terminated_str(output, "jj stranded log")?;
    let (triples, rem) = fields.as_chunks::<3>();
    if !rem.is_empty() {
        bail!("unpaired fields in jj stranded log output");
    }
    let expected: HashSet<&str> = expected_ids.iter().map(String::as_str).collect();
    let mut seen = HashSet::new();
    let mut commits = Vec::with_capacity(triples.len());
    for triple in triples {
        let full_id: String =
            serde_json::from_str(triple[0]).map_err(|_| anyhow::anyhow!("unreadable jj commit id"))?;
        validate_hex_id(&full_id, "jj commit")?;
        if !expected.contains(full_id.as_str()) {
            bail!("unexpected commit id `{}` in stranded log", sanitize_single_line(&full_id));
        }
        if !seen.insert(full_id.clone()) {
            bail!("duplicate commit id `{}` in stranded log", sanitize_single_line(&full_id));
        }
        let short_id: String =
            serde_json::from_str(triple[1]).map_err(|_| anyhow::anyhow!("unreadable jj short id"))?;
        validate_hex_id(&short_id, "jj short commit")?;
        let desc: String = serde_json::from_str(triple[2]).map_err(|_| anyhow::anyhow!("unreadable jj description"))?;
        let summary = if desc.trim().is_empty() { "(no description set)".to_string() } else { desc };
        commits.push(StrandedCommit { id: short_id, summary });
    }
    if commits.len() != expected.len() {
        bail!("stranded commit count mismatch: expected {}, got {}", expected.len(), commits.len());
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

/// Parse `git status --porcelain=v1 -uall -z` paths, rejecting any malformed,
/// non-UTF-8, or truncated entry.
pub(crate) fn parse_git_status_z(bytes: &[u8]) -> Result<Vec<String>> {
    Ok(parse_git_status_entries_z(bytes)?.into_iter().map(|e| e.path).collect())
}

/// Parse `git diff --name-status -z` bytes, rejecting unknown status codes or
/// truncated entries.
pub(crate) fn parse_git_diff_name_status_z(bytes: &[u8]) -> Result<Vec<String>> {
    let fields = split_nul_terminated_bytes(bytes, "git diff")?;
    let mut paths = Vec::new();
    let mut i = 0;
    while i < fields.len() {
        let status = std::str::from_utf8(fields[i]).map_err(|_| anyhow::anyhow!("non-utf-8 status in git diff"))?;
        let Some(kind) = status.chars().next() else {
            bail!("empty status in git diff");
        };
        let rest_ok = status[kind.len_utf8()..].bytes().all(|b| b.is_ascii_digit());
        if !rest_ok || !matches!(kind, 'M' | 'A' | 'D' | 'T' | 'U' | 'R' | 'C') {
            bail!("unexpected git diff status: {}", sanitize_single_line(status));
        }
        i += 1;
        let Some(first_bytes) = fields.get(i) else {
            bail!("missing path in git diff");
        };
        let first = std::str::from_utf8(first_bytes).map_err(|_| anyhow::anyhow!("non-utf-8 path in git diff"))?;
        if first.is_empty() {
            bail!("empty path in git diff");
        }
        i += 1;
        if matches!(kind, 'R' | 'C') {
            let Some(second_bytes) = fields.get(i) else {
                bail!("missing destination path in git diff");
            };
            let second =
                std::str::from_utf8(second_bytes).map_err(|_| anyhow::anyhow!("non-utf-8 path in git diff"))?;
            if second.is_empty() {
                bail!("empty destination path in git diff");
            }
            paths.push(second.to_string());
            i += 1;
        } else {
            paths.push(first.to_string());
        }
    }
    Ok(paths)
}

/// Parse `git log -1 -z --format=%h%x00%s` bytes.
pub(crate) fn parse_git_stranded_record(bytes: &[u8]) -> Result<StrandedCommit> {
    let fields = split_nul_terminated_bytes(bytes, "git log")?;
    if fields.len() != 2 {
        bail!("unexpected git stranded log field count: {}", fields.len());
    }
    let id = std::str::from_utf8(fields[0]).map_err(|_| anyhow::anyhow!("non-utf-8 git commit id"))?.to_string();
    validate_hex_id(&id, "git commit")?;
    let desc = std::str::from_utf8(fields[1]).map_err(|_| anyhow::anyhow!("non-utf-8 git commit subject"))?;
    let summary = if desc.trim().is_empty() { "(no description set)".to_string() } else { desc.to_string() };
    Ok(StrandedCommit { id, summary })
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
    fn check_jj_status_rejects_untracked_refused_and_requires_question_line() {
        assert!(
            check_jj_status("The working copy has no changes.\nWorking copy  (@) : abcdef\n", "", |_| false).is_ok()
        );
        // Empty `Untracked paths:` heading (e.g. from filename "foo\nUntracked paths:") does not trigger.
        let fake_heading = "Working copy changes:\nA foo\nUntracked paths:\nWorking copy  (@) : abcdef\n";
        assert!(check_jj_status(fake_heading, "", |_| false).is_ok());
        // Fake heading before a real Untracked paths section does not mask the real one.
        let fake_then_real = "Working copy changes:\nA foo\nUntracked paths:\nM bar\nUntracked paths:\n? real.txt\n";
        let err = check_jj_status(fake_then_real, "", |_| false).unwrap_err().to_string();
        assert!(err.contains("real.txt"), "{err}");

        let untracked = "Working copy  (@) : abcdef\nUntracked paths:\n? new2.txt\n";
        let err = check_jj_status(untracked, "", |_| false).unwrap_err().to_string();
        assert!(err.contains("new2.txt"), "{err}");
        let untracked_middle = "Untracked paths:\n? a.txt\n? b.txt\nWorking copy  (@) : abcdef\n";
        let err = check_jj_status(untracked_middle, "", |_| false).unwrap_err().to_string();
        assert!(err.contains("a.txt") && err.contains("b.txt"), "{err}");
        // Unmodified generated file is ignored when predicate returns true.
        assert!(check_jj_status("Untracked paths:\n? .workon.json\n", "", |p| p == ".workon.json").is_ok());
        // Whitespace-only untracked path is still caught.
        let ws_err = check_jj_status("Untracked paths:\n?  \n", "", |_| false).unwrap_err().to_string();
        assert!(ws_err.contains("untracked files not snapshotted by jj:"), "{ws_err}");
    }

    #[test]
    fn parse_jj_stranded_records_checks_count_and_ids() {
        let full = "0123456789abcdef";
        let raw = format!(
            "{}\0{}\0{}\0",
            serde_json::to_string(full).unwrap(),
            serde_json::to_string("01234567").unwrap(),
            serde_json::to_string("wip").unwrap(),
        );
        let got = parse_jj_stranded_records(&raw, &[full.to_string()]).unwrap();
        assert_eq!(got, vec![StrandedCommit { id: "01234567".into(), summary: "wip".into() }]);

        assert!(parse_jj_stranded_records("", &[full.to_string()]).is_err());
        assert!(parse_jj_stranded_records(&raw, &[full.to_string(), "fedcba9876543210".into()]).is_err());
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
                expected.push(path.clone());
            }
            prop_assert_eq!(parse_git_status_z(&raw).unwrap(), expected);
        }

        #[test]
        fn git_diff_name_status_z_round_trips_entries(
            items in proptest::collection::vec(
                (
                    prop::sample::select(vec!["M", "A", "D", "R100", "C075"]),
                    "[a-zA-Z0-9_./ -]{1,20}",
                    "[a-zA-Z0-9_./ -]{1,20}",
                ),
                0..6,
            )
        ) {
            let mut raw = Vec::new();
            let mut expected = Vec::new();
            for (status, first, second) in &items {
                raw.extend_from_slice(status.as_bytes());
                raw.push(0);
                raw.extend_from_slice(first.as_bytes());
                raw.push(0);
                if status.starts_with('R') || status.starts_with('C') {
                    raw.extend_from_slice(second.as_bytes());
                    raw.push(0);
                    expected.push(second.clone());
                } else {
                    expected.push(first.clone());
                }
            }
            prop_assert_eq!(parse_git_diff_name_status_z(&raw).unwrap(), expected);
        }

        #[test]
        fn untracked_paths_reason_captures_every_untracked_file(
            files in proptest::collection::vec("[a-z0-9_.-]{1,12}", 1..5),
        ) {
            let mut stdout = String::from("Working copy changes:\nM a.txt\nUntracked paths:\n");
            for f in &files {
                stdout.push_str("? ");
                stdout.push_str(f);
                stdout.push('\n');
            }
            stdout.push_str("Working copy  (@) : deadbeef\n");
            let reason = untracked_paths_reason(&stdout, |_| false).expect("untracked detected");
            for f in &files {
                prop_assert!(reason.contains(f), "{reason} missing {f}");
            }
        }

        #[test]
        fn untracked_paths_requires_question_line_and_honors_ignore_predicate(
            prefix in "[a-zA-Z0-9 ._-]{0,20}",
            ignored in "[a-z0-9._-]{1,12}",
        ) {
            let without_question = format!("Working copy changes:\nA {prefix}\nUntracked paths:\nWorking copy  (@) : deadbeef\n");
            prop_assert_eq!(untracked_paths_reason(&without_question, |_| false), None);

            let only_ignored = format!("Untracked paths:\n? {ignored}\n");
            prop_assert_eq!(untracked_paths_reason(&only_ignored, |p| p == ignored), None);
            prop_assert!(untracked_paths_reason(&only_ignored, |_| false).is_some());
        }

        #[test]
        fn hex_id_parser_accepts_only_valid_ids(id in "[0-9a-f]{4,40}") {
            prop_assert_eq!(parse_hex_ids(&format!("{id}\n"), "commit").unwrap(), vec![id]);
            prop_assert!(parse_hex_ids("\x1b[31mdeadbeef\x1b[39m\n", "commit").is_err());
        }
    }
}
