//! Recording a workspace's working copy before teardown looks for unsaved work,
//! and collapsing VCS command failures into a single-line reason.

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use anyhow::{bail, Result};
use vcs_runner::{Cmd, RunError, RunOutput};

use super::parse;

/// Bound a hung `jj status` (such as a lock held by another process) while
/// still giving large working trees ample time to snapshot.
const JJ_RECORD_TIMEOUT: Duration = Duration::from_secs(30);

/// Maximum character length of a flattened failure reason so large stderr
/// output stays on one concise line.
const MAX_REASON_CHARS: usize = 400;

/// Global flags that keep jj's output machine-readable and independent of
/// user config (`ui.color`, `ui.pager`, `ui.paginate`, `ui.diff-formatter`).
const JJ_CLEAN_FLAGS: &[&str] = &[
    "--color=never",
    "--no-pager",
    r#"--config=ui.color="never""#,
    r#"--config=ui.paginate="never""#,
    r#"--config=ui.progress-indicator=false"#,
    r#"--config=ui.diff-formatter=":color-words""#,
];

const GIT_CLEAN_FLAGS: &[&str] = &[
    "--no-pager",
    "-c",
    "color.ui=never",
    "-c",
    "core.quotePath=false",
    "-c",
    "diff.external=",
    "-c",
    "diff.relative=false",
    "-c",
    "status.relativePaths=true",
    "-c",
    "status.showUntrackedFiles=all",
    "-c",
    "log.showSignature=false",
];

/// Record `ws_dir`'s own jj working copy (never the primary checkout) so
/// `--ignore-working-copy` checks see every unignored edit and new file.
pub(crate) fn record_jj_working_copy(ws_dir: &Path) -> Result<()> {
    record_jj_working_copy_with_timeout(ws_dir, JJ_RECORD_TIMEOUT)
}

/// [`record_jj_working_copy`] with an explicit timeout, for lock/hang tests.
pub(crate) fn record_jj_working_copy_with_timeout(ws_dir: &Path, timeout: Duration) -> Result<()> {
    // Refuse before invoking `jj`: without `.jj` here, `jj` walks parent
    // directories and could snapshot an enclosing repo.
    if !ws_dir.join(".jj").exists() {
        bail!("missing .jj directory in {}", sanitize_single_line(&ws_dir.display().to_string()));
    }
    let sparse_out = Cmd::new("jj")
        .in_dir(ws_dir)
        .env_remove("JJ_PAGER")
        .args(["sparse", "list", "--ignore-working-copy"])
        .args(JJ_CLEAN_FLAGS)
        .timeout(timeout)
        .run()
        .map_err(|err| anyhow::anyhow!("{}", one_line_run_error(&err)))?;
    let sparse_stdout =
        String::from_utf8(sparse_out.stdout).map_err(|_| anyhow::anyhow!("`jj sparse list` output was not utf-8"))?;
    parse::check_full_sparse_tree(&sparse_stdout)?;

    let output = Cmd::new("jj")
        .in_dir(ws_dir)
        .env_remove("JJ_PAGER")
        .args(["status"])
        .args(JJ_CLEAN_FLAGS)
        .arg(r#"--config=templates.commit_summary="self.commit_id()""#)
        .timeout(timeout)
        .run()
        .map_err(|err| anyhow::anyhow!("{}", one_line_run_error(&err)))?;
    let stdout = String::from_utf8(output.stdout).map_err(|_| anyhow::anyhow!("`jj status` output was not utf-8"))?;
    parse::check_jj_status(&stdout, &output.stderr, |rel| crate::generated::is_unmodified(ws_dir, rel))?;
    let _ = jj_working_copy_commit_id_with_timeout(ws_dir, timeout)?;
    Ok(())
}

/// Read `ws_dir`'s own working-copy commit id via jj's machine output (`-T`).
pub(crate) fn jj_working_copy_commit_id(ws_dir: &Path) -> Result<String> {
    jj_working_copy_commit_id_with_timeout(ws_dir, JJ_RECORD_TIMEOUT)
}

fn jj_working_copy_commit_id_with_timeout(ws_dir: &Path, timeout: Duration) -> Result<String> {
    if !ws_dir.join(".jj").exists() {
        bail!("missing .jj directory in {}", sanitize_single_line(&ws_dir.display().to_string()));
    }
    let out = Cmd::new("jj")
        .in_dir(ws_dir)
        .env_remove("JJ_PAGER")
        .args(["log", "--ignore-working-copy"])
        .args(JJ_CLEAN_FLAGS)
        .args(["--no-graph", "-r", "@", "-T", r#"self.commit_id() ++ "\n""#])
        .timeout(timeout)
        .run()
        .map_err(|err| anyhow::anyhow!("{}", one_line_run_error(&err)))?;
    let text = String::from_utf8(out.stdout).map_err(|_| anyhow::anyhow!("jj log output was not utf-8"))?;
    let mut ids = parse::parse_hex_ids(&text, "jj working copy")?;
    match ids.len() {
        1 => Ok(ids.remove(0)),
        0 => bail!("jj working copy resolved to no commit"),
        n => bail!("unexpected jj working copy commit count: {n}"),
    }
}

/// Run `jj` with `--ignore-working-copy` and output-isolation flags, returning raw output.
pub(crate) fn run_jj_clean_raw(dir: &Path, subcmd: &[&str], args: &[&str]) -> Result<RunOutput> {
    Cmd::new("jj")
        .in_dir(dir)
        .env_remove("JJ_PAGER")
        .args(subcmd)
        .arg("--ignore-working-copy")
        .args(JJ_CLEAN_FLAGS)
        .args(args)
        .run()
        .map_err(|err| anyhow::anyhow!("{}", one_line_run_error(&err)))
}

/// Run `jj` cleanly (`--ignore-working-copy`, no color, no pager, clean UI config),
/// surfacing any failure as a single-line error.
pub(crate) fn run_jj_clean(dir: &Path, subcmd: &[&str], args: &[&str]) -> Result<()> {
    run_jj_clean_raw(dir, subcmd, args).map(|_| ())
}

/// Run `jj` cleanly and return raw untrimmed UTF-8 stdout, failing on non-UTF-8.
pub(crate) fn run_jj_clean_utf8(dir: &Path, subcmd: &[&str], args: &[&str]) -> Result<String> {
    let output = run_jj_clean_raw(dir, subcmd, args)?;
    String::from_utf8(output.stdout).map_err(|_| anyhow::anyhow!("jj {} output was not utf-8", subcmd.join(" ")))
}

/// Run `jj` cleanly, prefixing any failure with sanitized `label`.
pub(crate) fn run_jj_raw_utf8_one_line(dir: &Path, args: &[&str], label: &str) -> Result<String> {
    let clean_label = sanitize_single_line(label);
    let output = Cmd::new("jj")
        .in_dir(dir)
        .env_remove("JJ_PAGER")
        .args(args)
        .args(JJ_CLEAN_FLAGS)
        .run()
        .map_err(|err| anyhow::anyhow!("{clean_label}: {}", one_line_run_error(&err)))?;
    String::from_utf8(output.stdout).map_err(|_| anyhow::anyhow!("{clean_label} was not utf-8"))
}

/// Walk `revset`'s commit history via `jj op log` and `--at-operation`, isolated from
/// user output config and failing closed on any unreadable id or command error.
pub(crate) fn jj_revset_history_clean(project_dir: &Path, revset: &str) -> Result<Vec<String>> {
    let op_stdout = run_jj_clean_utf8(project_dir, &["op", "log"], &["--no-graph", "-T", r#"self.id() ++ "\n""#])?;
    let op_ids = parse::parse_hex_ids(&op_stdout, "jj op")?;
    if op_ids.is_empty() {
        bail!("jj op log returned no operations");
    }
    let wrapped = format!("present({revset})");
    let mut seen = HashSet::new();
    let mut history = Vec::new();
    for op_id in &op_ids {
        let out = Cmd::new("jj")
            .in_dir(project_dir)
            .env_remove("JJ_PAGER")
            .args(["--at-operation", op_id, "log", "--ignore-working-copy"])
            .args(JJ_CLEAN_FLAGS)
            .args(["-r", &wrapped, "--no-graph", "-T", r#"self.commit_id() ++ "\n""#])
            .run()
            .map_err(|err| anyhow::anyhow!("{}", one_line_run_error(&err)))?;
        let text = String::from_utf8(out.stdout).map_err(|_| anyhow::anyhow!("jj log output was not utf-8"))?;
        let cids = parse::parse_hex_ids(&text, "jj commit")?;
        if cids.is_empty() {
            break;
        }
        for cid in cids {
            if seen.insert(cid.clone()) {
                history.push(cid);
            }
        }
    }
    Ok(history)
}

/// The one choke point every teardown/record `git` subprocess goes through.
/// Keeps user/system config intact (such as `core.excludesFile` and
/// `safe.directory`) while disabling pager, color, quoting, and signature text.
fn run_git_cmd(dir: &Path, args: &[&str], stdin: Option<&[u8]>) -> std::result::Result<RunOutput, RunError> {
    let mut cmd = Cmd::new("git").in_dir(dir).env_remove("GIT_PAGER").args(GIT_CLEAN_FLAGS).args(args);
    if let Some(bytes) = stdin {
        cmd = cmd.stdin(bytes);
    }
    cmd.run()
}

/// Run `git` with machine-output overrides, returning raw output.
pub(crate) fn run_git_clean_raw(dir: &Path, args: &[&str]) -> Result<RunOutput> {
    run_git_cmd(dir, args, None).map_err(|err| anyhow::anyhow!("{}", one_line_run_error(&err)))
}

/// Run `git` cleanly and decode UTF-8 stdout, failing on non-UTF-8.
pub(crate) fn run_git_clean_utf8(dir: &Path, args: &[&str]) -> Result<String> {
    let out = run_git_clean_raw(dir, args)?;
    String::from_utf8(out.stdout).map_err(|_| anyhow::anyhow!("git output was not utf-8"))
}

/// Run `git` cleanly with `stdin` bytes and decode UTF-8 stdout.
pub(crate) fn run_git_clean_stdin_utf8(dir: &Path, args: &[&str], stdin: &[u8]) -> Result<String> {
    let out = run_git_cmd(dir, args, Some(stdin)).map_err(|err| anyhow::anyhow!("{}", one_line_run_error(&err)))?;
    String::from_utf8(out.stdout).map_err(|_| anyhow::anyhow!("git output was not utf-8"))
}

/// Check `git merge-base --is-ancestor`, distinguishing exit 1 ("not an ancestor")
/// from real errors (e.g. exit 128 on corrupt objects).
pub(crate) fn run_git_clean_is_ancestor(dir: &Path, ancestor: &str, descendant: &str) -> Result<bool> {
    match run_git_cmd(dir, &["merge-base", "--is-ancestor", ancestor, descendant], None) {
        Ok(_) => Ok(true),
        Err(RunError::NonZeroExit { status, .. }) if status.code() == Some(1) => Ok(false),
        Err(err) => bail!("{}", one_line_run_error(&err)),
    }
}

/// Run mutating `git` (e.g. `commit`/`branch`) keeping user config while
/// disabling color and pager, surfacing any failure as a single-line error.
pub(crate) fn run_git_one_line(dir: &Path, args: &[&str]) -> Result<()> {
    run_git_cmd(dir, args, None).map(|_| ()).map_err(|err| anyhow::anyhow!("{}", one_line_run_error(&err)))
}

/// Format any subprocess failure as one clean terminal-safe line.
pub(crate) fn one_line_run_error(err: &RunError) -> String {
    match err {
        RunError::Spawn { command, source } => sanitize_single_line(&format!("failed to spawn `{command}`: {source}")),
        RunError::NonZeroExit { command, status, stderr, .. } => {
            let reason = flatten_stderr(stderr);
            if reason.is_empty() {
                sanitize_single_line(&format!("`{command}` exited with {status}"))
            } else {
                reason
            }
        }
        RunError::Timeout { command, elapsed, stderr, .. } => {
            let reason = flatten_stderr(stderr);
            if reason.is_empty() {
                sanitize_single_line(&format!("`{command}` timed out after {:.1}s", elapsed.as_secs_f64()))
            } else {
                sanitize_single_line(&format!("`{command}` timed out after {:.1}s: {reason}", elapsed.as_secs_f64()))
            }
        }
        RunError::Cancelled { command, stderr, .. } => {
            let reason = flatten_stderr(stderr);
            if reason.is_empty() {
                sanitize_single_line(&format!("`{command}` was canceled"))
            } else {
                sanitize_single_line(&format!("`{command}` was canceled: {reason}"))
            }
        }
        _ => sanitize_single_line(&err.to_string()),
    }
}

/// Detect jj's exit-0 stderr warning when files could not be snapshotted (for
/// example when a new file exceeds `snapshot.max-new-file-size`) and return a
/// single-line reason starting from that warning.
pub(crate) fn refused_snapshot_reason(stderr: &str) -> Option<String> {
    let lines: Vec<&str> = stderr.lines().collect();
    let start = lines.iter().position(|line| {
        let lower = sanitize_single_line(line).to_ascii_lowercase();
        lower.contains("refused to snapshot") || lower.contains("failed to snapshot")
    })?;
    let reason = flatten_lines(&lines[start..]);
    (!reason.is_empty()).then_some(reason)
}

/// Collapse multi-line jj/git stderr into one line, dropping trailing `Hint:`
/// blocks and preferring any `Error:`, `Internal error:`, or `fatal:` line over
/// preceding benign warnings.
pub(crate) fn flatten_stderr(stderr: &str) -> String {
    let lines: Vec<&str> = stderr.lines().collect();
    let start = lines
        .iter()
        .position(|line| {
            let lower = sanitize_single_line(line).to_ascii_lowercase();
            lower.starts_with("error:") || lower.starts_with("internal error:") || lower.starts_with("fatal:")
        })
        .unwrap_or(0);
    flatten_lines(&lines[start..])
}

fn flatten_lines(lines: &[&str]) -> String {
    let mut acc = String::new();
    let mut in_caused_by = false;
    for raw in lines {
        let clean = sanitize_single_line(raw);
        if clean.is_empty() {
            continue;
        }
        if clean == "Caused by:" {
            in_caused_by = true;
            continue;
        }
        if clean.to_ascii_lowercase().starts_with("hint:") || clean.starts_with("= ") {
            break;
        }
        let part = strip_prefixes(&clean, in_caused_by);
        if part.is_empty() {
            continue;
        }
        if acc.is_empty() {
            acc.push_str(part);
        } else if acc.ends_with(':') {
            acc.push(' ');
            acc.push_str(part);
        } else if !acc.contains(':') {
            acc.push_str(": ");
            acc.push_str(part);
        } else {
            acc.push_str("; ");
            acc.push_str(part);
        }
    }
    truncate_chars(&acc, MAX_REASON_CHARS)
}

fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &text[prefix.len()..])
}

fn strip_prefixes(line: &str, in_caused_by: bool) -> &str {
    let line = strip_prefix_ci(line, "error:")
        .or_else(|| strip_prefix_ci(line, "warning:"))
        .or_else(|| strip_prefix_ci(line, "fatal:"))
        .map(str::trim_start)
        .unwrap_or(line);
    if in_caused_by
        && let Some((head, tail)) = line.split_once(':')
        && !head.is_empty()
        && head.bytes().all(|b| b.is_ascii_digit())
    {
        return tail.trim_start();
    }
    line
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.char_indices();
    if let Some((idx, _)) = chars.nth(max_chars) {
        format!("{}...", &text[..idx])
    } else {
        text.to_string()
    }
}

/// Strip ANSI CSI escape sequences, invisible format characters, and replace
/// all whitespace/control characters with single spaces so output never breaks
/// onto extra lines or writes terminal escapes.
pub(crate) fn sanitize_single_line(text: &str) -> String {
    let mut stripped = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
            continue;
        }
        if c.is_control() {
            stripped.push(' ');
        } else if !is_invisible_format(c) {
            stripped.push(c);
        }
    }
    stripped.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_invisible_format(c: char) -> bool {
    matches!(
        c,
        '\u{061c}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2069}'
            | '\u{feff}'
    )
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use proptest::prelude::*;

    use super::*;

    #[test]
    fn flatten_stderr_handles_jj_error_chains_and_drops_hints() {
        let stale = "Error: The working copy is stale (not updated since operation abc123).\n\
                     Hint: Run `jj workspace update-stale` to update it.\n";
        assert_eq!(flatten_stderr(stale), "The working copy is stale (not updated since operation abc123).");

        let disk = "Warning: Name and email not configured.\n\
                    Error: Failed to snapshot the working copy\n\
                    Caused by:\n\
                    1: Writing tree failed\n\
                    2: No space left on device (os error 28)\n";
        assert_eq!(
            flatten_stderr(disk),
            "Failed to snapshot the working copy: Writing tree failed; No space left on device (os error 28)"
        );
    }

    #[test]
    fn refused_snapshot_reason_captures_filename_past_earlier_warnings() {
        let stderr = "Warning: Name and email not configured.\n\
                      Warning: Refused to snapshot some files:\n\
                        big.bin: 2.0MiB (2097152 bytes); the maximum size allowed is 1.0MiB (1048576 bytes)\n\
                      Hint: Add to .gitignore\n";
        assert_eq!(
            refused_snapshot_reason(stderr).as_deref(),
            Some(
                "Refused to snapshot some files: big.bin: 2.0MiB (2097152 bytes); the maximum size allowed is 1.0MiB (1048576 bytes)"
            )
        );
        assert_eq!(
            refused_snapshot_reason("Warning: Failed to snapshot some files:\n  x.bin: permission denied\n").as_deref(),
            Some("Failed to snapshot some files: x.bin: permission denied")
        );
        assert_eq!(
            refused_snapshot_reason("Warning: Refused to snapshot some files:\n  0: too big\n").as_deref(),
            Some("Refused to snapshot some files: 0: too big")
        );
        assert_eq!(refused_snapshot_reason("Warning: Name and email not configured.\n"), None);
    }

    #[test]
    fn one_line_run_error_handles_spawn_and_empty_stderr() {
        let spawn_err = vcs_runner::Cmd::new("/no/such/workon-binary-xyz").run().unwrap_err();
        let spawn_msg = one_line_run_error(&spawn_err);
        assert!(spawn_msg.contains("failed to spawn") && !spawn_msg.contains('\n'), "{spawn_msg}");

        let exit_err = vcs_runner::Cmd::new("false").run().unwrap_err();
        let exit_msg = one_line_run_error(&exit_err);
        assert!(exit_msg.contains("exited with") && !exit_msg.contains('\n'), "{exit_msg}");
    }

    #[test]
    fn record_jj_working_copy_rejects_missing_jj_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let err = record_jj_working_copy(tmp.path()).unwrap_err().to_string();
        assert!(err.contains("missing .jj directory"), "{err}");
    }

    #[test]
    fn jj_working_copy_commit_id_reads_commit_id_past_template_alias() {
        if !vcs_runner::jj_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        Command::new("jj")
            .args(["git", "init"])
            .current_dir(tmp.path())
            .env("HOME", tmp.path())
            .env("XDG_CONFIG_HOME", tmp.path())
            .env_remove("JJ_CONFIG")
            .output()
            .unwrap();
        Command::new("jj")
            .args(["config", "set", "--repo", "template-aliases.commit_id", "\"SHADOWED\""])
            .current_dir(tmp.path())
            .env("HOME", tmp.path())
            .env("XDG_CONFIG_HOME", tmp.path())
            .env_remove("JJ_CONFIG")
            .output()
            .unwrap();
        record_jj_working_copy(tmp.path()).unwrap();
        let first = jj_working_copy_commit_id(tmp.path()).unwrap();
        assert!(first.len() >= 4 && first.bytes().all(|b| b.is_ascii_hexdigit()), "{first}");

        std::fs::write(tmp.path().join("notes.txt"), "draft 1\n").unwrap();
        record_jj_working_copy(tmp.path()).unwrap();
        let second = jj_working_copy_commit_id(tmp.path()).unwrap();
        assert_ne!(first, second);

        std::fs::write(tmp.path().join("notes.txt"), "final version\n").unwrap();
        record_jj_working_copy(tmp.path()).unwrap();
        let third = jj_working_copy_commit_id(tmp.path()).unwrap();
        assert_ne!(second, third);
    }

    #[test]
    fn record_jj_working_copy_times_out_if_command_hangs() {
        if !vcs_runner::jj_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        Command::new("jj")
            .args(["git", "init"])
            .current_dir(tmp.path())
            .env("HOME", tmp.path())
            .env("XDG_CONFIG_HOME", tmp.path())
            .env_remove("JJ_CONFIG")
            .output()
            .unwrap();
        let err = record_jj_working_copy_with_timeout(tmp.path(), Duration::from_nanos(1)).unwrap_err().to_string();
        assert!(err.contains("timed out") || err.contains("missing"), "{err}");
    }

    #[test]
    fn run_jj_raw_utf8_one_line_sanitizes_label() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("no-such-dir");
        let err = run_jj_raw_utf8_one_line(&missing, &["status"], "jj workspace list in /tmp/bad\n\x1b[31mdir")
            .unwrap_err()
            .to_string();
        assert!(!err.contains('\n'), "{err:?}");
        assert!(!err.contains('\x1b'), "{err:?}");
    }

    #[test]
    fn flatten_stderr_finds_internal_error_and_fatal_past_earlier_hints() {
        let internal = "Warning: Name and email not configured.\n\
                        Hint: Configure user.name and user.email\n\
                        Internal error: Failed to snapshot working copy\n";
        let flat_internal = flatten_stderr(internal);
        assert!(flat_internal.contains("Failed to snapshot working copy"), "{flat_internal:?}");

        let fatal = "warning: something benign\n\
                     hint: ignore this hint\n\
                     fatal: Unable to create '/tmp/index.lock': File exists.\n";
        let flat_fatal = flatten_stderr(fatal);
        assert!(flat_fatal.contains("index.lock"), "{flat_fatal:?}");
    }

    proptest! {
        #[test]
        fn sanitize_single_line_strips_newlines_controls_and_escapes(raw in "\\PC{0,80}") {
            let clean = sanitize_single_line(&raw);
            prop_assert!(!clean.contains('\n'));
            prop_assert!(!clean.contains('\r'));
            prop_assert!(!clean.chars().any(char::is_control));
            prop_assert!(!clean.chars().any(is_invisible_format));
        }

        #[test]
        fn flattened_error_is_always_a_single_clean_line(
            lines in proptest::collection::vec("[ -~\n\t]{0,40}", 0..8),
        ) {
            let joined = lines.join("\n");
            let flat = flatten_stderr(&joined);
            prop_assert!(!flat.contains('\n'));
            prop_assert!(!flat.contains('\r'));
            prop_assert!(!flat.chars().any(char::is_control));
            prop_assert!(flat.chars().count() <= MAX_REASON_CHARS + 3);
        }

        #[test]
        fn refused_snapshot_reason_detects_refusals_past_earlier_warnings(
            prefix in "[a-zA-Z0-9 .]{0,30}",
            file in "[a-z0-9_.-]{1,15}",
        ) {
            let stderr = format!("Warning: {prefix}\nWarning: Refused to snapshot some files:\n  {file}: too big\nHint: ignore\n");
            let reason = refused_snapshot_reason(&stderr).expect("refusal detected");
            prop_assert!(reason.contains(&file));
            prop_assert!(!reason.contains("Hint:"));
            prop_assert!(!reason.contains('\n'));
        }
    }
}
