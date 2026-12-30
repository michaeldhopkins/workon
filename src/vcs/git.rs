use std::io::ErrorKind;
use std::path::Path;

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use vcs_runner::{run_git, run_git_utf8};

use super::{detect_git_remote, parse, path_str, record, Recording, StackCommit, StrandedCommit, Vcs, WorkspaceFacts};

const HASH_OBJECT_BATCH: usize = 256;

/// jj's default `snapshot.max-new-file-size`, applied to git's untracked files.
const MAX_UNTRACKED_BYTES: u64 = 1024 * 1024;

fn is_oversized_untracked(ws_dir: &Path, entry: &parse::GitStatusEntry) -> bool {
    entry.x == b'?'
        && std::fs::symlink_metadata(ws_dir.join(&entry.path))
            .is_ok_and(|meta| !meta.is_dir() && meta.len() > MAX_UNTRACKED_BYTES)
}

pub struct GitBackend;

fn feed_field(hasher: &mut Sha256, tag: &[u8], data: &[u8]) {
    hasher.update(tag);
    hasher.update((data.len() as u64).to_le_bytes());
    hasher.update(data);
}

fn hash_regular_paths(ws_dir: &Path, paths: &[&str], hasher: &mut Sha256) -> Result<()> {
    for chunk in paths.chunks(HASH_OBJECT_BATCH) {
        let mut args = vec!["hash-object", "--no-filters", "--"];
        args.extend(chunk);
        let out = record::run_git_clean_utf8(ws_dir, &args)?;
        let oids: Vec<&str> = out.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        if oids.len() != chunk.len() {
            bail!("could not read the state of the workspace's files");
        }
        for (path, oid) in chunk.iter().zip(oids) {
            parse::validate_hex_id(oid, "git hash-object")?;
            feed_field(hasher, b"file", path.as_bytes());
            feed_field(hasher, b"oid", oid.as_bytes());
        }
    }
    Ok(())
}

/// Point branch `name` at `commit`. A branch already there or behind it is moved forward,
/// so saving again after a removal that stopped succeeds; one that holds anything else is
/// refused.
fn branch_at(project_dir: &Path, name: &str, commit: &str) -> Result<()> {
    let Err(err) = record::run_git_one_line(project_dir, &["branch", name, commit]) else {
        return Ok(());
    };
    let branch = format!("refs/heads/{name}");
    if record::run_git_one_line(project_dir, &["merge-base", "--is-ancestor", &branch, commit]).is_err() {
        return Err(err);
    }
    record::run_git_one_line(project_dir, &["branch", "-f", name, commit])?;
    Ok(())
}

impl Vcs for GitBackend {
    fn detect_trunk(&self, project_dir: &Path) -> Result<String> {
        let remote = detect_git_remote(project_dir);
        let ok = run_git(project_dir, &["rev-parse", "--verify", &format!("{remote}/master")]).is_ok();

        Ok(if ok { "master".into() } else { "main".into() })
    }

    fn create_workspace(&self, project_dir: &Path, ws_dir: &Path, ws_id: &str, trunk: &str) -> Result<String> {
        eprintln!("Creating git worktree {ws_id}...");
        let remote = detect_git_remote(project_dir);
        // Pin the branch point to a SHA so teardown diffs against exactly where
        // the worktree started, even if the remote ref advances mid-session.
        let base = run_git_utf8(project_dir, &["rev-parse", &format!("{remote}/{trunk}")])
            .map(|s| s.trim().to_string())
            .with_context(|| {
                format!("trunk ref `{remote}/{trunk}` doesn't resolve — the repo may have no commits on {trunk} yet")
            })?;
        run_git(project_dir, &["worktree", "add", "--detach", &path_str(ws_dir), &base])
            .context("failed to create git worktree")?;
        Ok(base)
    }

    fn pre_copy_sync(&self, _project_dir: &Path) {
        // git worktrees have their own index; no sync needed.
    }

    fn never_recorded(&self, _ws_dir: &Path) -> Option<Vec<String>> {
        None
    }

    fn record_working_copy(&self, ws_dir: &Path) -> Result<Recording> {
        let out = record::run_git_clean_raw(ws_dir, &["status", "--porcelain=v1", "-uall", "-z"])?;
        let oversized = parse::parse_git_status_entries_z(&out.stdout)?
            .into_iter()
            .filter(|entry| is_oversized_untracked(ws_dir, entry))
            .map(|entry| entry.path)
            .collect();
        Ok(Recording { untracked: Vec::new(), oversized })
    }

    fn workspace_state(&self, _ws_id: &str, _project_dir: &Path, ws_dir: &Path) -> Result<String> {
        let head_raw = record::run_git_clean_utf8(ws_dir, &["rev-parse", "HEAD"])?;
        let head = head_raw.trim();
        parse::validate_hex_id(head, "git HEAD")?;

        let status_out = record::run_git_clean_raw(ws_dir, &["status", "--porcelain=v1", "-uall", "-z"])?;
        let entries = parse::parse_git_status_entries_z(&status_out.stdout)?;

        let mut hasher = Sha256::new();
        feed_field(&mut hasher, b"head", head.as_bytes());
        feed_field(&mut hasher, b"status", &status_out.stdout);

        if entries.iter().any(|e| e.x != b' ' && e.x != b'?') {
            let staged = record::run_git_clean_raw(ws_dir, &["diff-index", "--cached", "--raw", "-z", "HEAD"])?;
            feed_field(&mut hasher, b"staged", &staged.stdout);
        }

        let mut regular_paths: Vec<&str> = Vec::new();
        for entry in &entries {
            let full = ws_dir.join(&entry.path);
            let is_deleted = entry.y == b'D' || entry.x == b'D';
            match std::fs::symlink_metadata(&full) {
                Err(err) if err.kind() == ErrorKind::NotFound && is_deleted => {
                    feed_field(&mut hasher, b"deleted", entry.path.as_bytes());
                }
                Err(err) => {
                    bail!("cannot read {}: {err}", record::sanitize_single_line(&entry.path));
                }
                Ok(meta) if meta.file_type().is_dir() && is_deleted => {
                    feed_field(&mut hasher, b"deleted-dir", entry.path.as_bytes());
                }
                Ok(meta) if meta.file_type().is_symlink() => {
                    let target = std::fs::read_link(&full)?;
                    let out = record::run_git_clean_stdin_utf8(
                        ws_dir,
                        &["hash-object", "--stdin"],
                        target.as_os_str().as_encoded_bytes(),
                    )?;
                    let oid = out.trim();
                    parse::validate_hex_id(oid, "git hash-object")?;
                    feed_field(&mut hasher, b"symlink", entry.path.as_bytes());
                    feed_field(&mut hasher, b"oid", oid.as_bytes());
                }
                // Never saved, only moved: its size and time show a change without reading it.
                Ok(meta) if is_oversized_untracked(ws_dir, entry) => {
                    feed_field(&mut hasher, b"large", entry.path.as_bytes());
                    feed_field(&mut hasher, b"stat", format!("{} {:?}", meta.len(), meta.modified().ok()).as_bytes());
                }
                Ok(meta) if meta.file_type().is_file() => regular_paths.push(&entry.path),
                Ok(meta) if meta.file_type().is_dir() => {
                    bail!("{} is a directory", record::sanitize_single_line(&entry.path));
                }
                Ok(_) => bail!("{} is a special file", record::sanitize_single_line(&entry.path)),
            }
        }
        hash_regular_paths(ws_dir, &regular_paths, &mut hasher)?;
        Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
    }

    fn inspect_workspace(
        &self,
        _ws_id: &str,
        _base: Option<&str>,
        _project_dir: &Path,
        ws_dir: &Path,
    ) -> Result<WorkspaceFacts> {
        let status_out = record::run_git_clean_raw(ws_dir, &["status", "--porcelain=v1", "-uall", "-z"])?;
        let entries = parse::parse_git_status_entries_z(&status_out.stdout)?;
        let mut status_paths = Vec::with_capacity(entries.len());
        for entry in entries {
            status_paths.push(entry.path);
            if entry.x == b'R'
                && let Some(old_path) = entry.old_path
            {
                status_paths.push(old_path);
            }
        }
        status_paths.sort();
        status_paths.dedup();

        let log_out = record::run_git_clean_raw(
            ws_dir,
            &["log", "-z", "--format=%h%x00%s", "HEAD", "--not", "--branches", "--tags", "--remotes"],
        )?;
        let unbranched_commits = parse::parse_git_commit_records(&log_out.stdout)?
            .into_iter()
            .map(|c| StackCommit {
                id: c.id,
                summary: c.summary,
                is_jj_working_copy: false,
                can_leave_out_if_generated_only: false,
                wc_changed_paths: Vec::new(),
            })
            .collect();

        Ok(WorkspaceFacts { unbranched_commits, status_paths, unsnapshotted_paths: Vec::new() })
    }

    fn save_work(
        &self,
        ws_id: &str,
        _base: Option<&str>,
        project_dir: &Path,
        ws_dir: &Path,
        include_working_copy: bool,
    ) -> Result<String> {
        if include_working_copy {
            let status = record::run_git_clean_raw(ws_dir, &["status", "--porcelain=v1", "-uall", "-z"])?;
            if !parse::parse_git_status_entries_z(&status.stdout)?.is_empty() {
                record::run_git_one_line(ws_dir, &["add", "-A"])?;
                record::run_git_one_line(ws_dir, &["commit", "-m", &format!("wip: workon/{ws_id}")])?;
            }
        }

        let hash_raw = record::run_git_clean_utf8(ws_dir, &["rev-parse", "HEAD"])?;
        let hash = hash_raw.trim();
        parse::validate_hex_id(hash, "git HEAD")?;

        branch_at(project_dir, &format!("workon/{ws_id}"), hash)?;

        Ok(format!("Saved as branch workon/{}", record::sanitize_single_line(ws_id)))
    }

    fn stranded_work(
        &self,
        _ws_id: &str,
        _base: Option<&str>,
        _project_dir: &Path,
        ws_dir: &Path,
    ) -> Result<Vec<StrandedCommit>> {
        let reflog_raw = record::run_git_clean_utf8(ws_dir, &["reflog", "show", "--format=%H", "HEAD"])?;
        let shas = parse::parse_hex_ids(&reflog_raw, "git reflog")?;
        let mut seen = std::collections::HashSet::new();
        let mut stdin = String::new();
        for sha in shas {
            if !sha.bytes().all(|b| b == b'0') && seen.insert(sha.clone()) {
                stdin.push_str(&sha);
                stdin.push('\n');
            }
        }
        if stdin.is_empty() {
            return Ok(Vec::new());
        }
        let log_out = record::run_git_clean_stdin_raw(
            ws_dir,
            &[
                "log",
                "-z",
                "--format=%H%x00%P%x00%h%x00%s",
                "--not",
                "HEAD",
                "--branches",
                "--tags",
                "--remotes",
                "--not",
                "--stdin",
            ],
            stdin.as_bytes(),
        )?;
        parse::parse_git_stranded_tips(&log_out.stdout)
    }

    fn save_stranded(&self, project_dir: &Path, ws_id: &str, commit_id: &str) -> Result<String> {
        let name = format!("workon/{ws_id}-{commit_id}");
        branch_at(project_dir, &name, commit_id)?;
        Ok(format!(
            "Saved stranded commit {} as branch {}",
            record::sanitize_single_line(commit_id),
            record::sanitize_single_line(&name)
        ))
    }

    fn forget_target(&self, project_dir: &Path, ws_dir: &Path) -> Result<Option<String>> {
        Ok(crate::renamed::git_worktree_admin_dir(project_dir, ws_dir).map(|admin| path_str(&admin)))
    }

    fn forget_workspace(&self, _project_dir: &Path, admin: &str) -> Result<()> {
        super::git_link::remove_if_checkout_gone(Path::new(admin))?;
        crate::emit!("Removed git worktree");
        Ok(())
    }

    fn ignore_generated_file(&self, project_dir: &Path, _ws_dir: &Path, relpath: &str) {
        if let Err(e) = super::append_git_exclude(project_dir, relpath) {
            eprintln!("Warning: could not exclude {relpath} from git: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};

    use super::*;

    /// Pinned base SHA the worktree branches from, as `create_workspace` returns.
    fn base_of(dir: &Path, reff: &str) -> String {
        run_git_utf8(dir, &["rev-parse", reff]).unwrap().trim().to_string()
    }

    fn init_repo_with_remote(tmp: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
        let origin = tmp.join("origin.git");
        let repo = tmp.join("repo");

        Command::new("git")
            .args(["init", "--bare", "--initial-branch=main", &path_str(&origin)])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();

        Command::new("git")
            .args(["clone", &path_str(&origin), &path_str(&repo)])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();

        Command::new("git")
            .args(["-C", &path_str(&repo), "config", "user.email", "test@test.com"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        Command::new("git")
            .args(["-C", &path_str(&repo), "config", "user.name", "Test"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();

        std::fs::write(repo.join("README.md"), "hello").unwrap();
        Command::new("git")
            .args(["-C", &path_str(&repo), "add", "."])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        Command::new("git")
            .args(["-C", &path_str(&repo), "commit", "-m", "init"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        Command::new("git")
            .args(["-C", &path_str(&repo), "push"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();

        (origin, repo)
    }

    fn init_repo_with_named_remote(
        tmp: &Path,
        remote_name: &str,
        branch: &str,
    ) -> (std::path::PathBuf, std::path::PathBuf) {
        let origin = tmp.join("origin.git");
        let repo = tmp.join("repo");

        Command::new("git")
            .args(["init", "--bare", &format!("--initial-branch={branch}"), &path_str(&origin)])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();

        Command::new("git")
            .args(["clone", "-o", remote_name, &path_str(&origin), &path_str(&repo)])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();

        Command::new("git")
            .args(["-C", &path_str(&repo), "config", "user.email", "test@test.com"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        Command::new("git")
            .args(["-C", &path_str(&repo), "config", "user.name", "Test"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();

        std::fs::write(repo.join("README.md"), "hello").unwrap();
        Command::new("git")
            .args(["-C", &path_str(&repo), "add", "."])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        Command::new("git")
            .args(["-C", &path_str(&repo), "commit", "-m", "init"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        Command::new("git")
            .args(["-C", &path_str(&repo), "push"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();

        (origin, repo)
    }

    /// The heroku-remote bug: `git remote` lists alphabetically, so a deploy
    /// mirror like `heroku_test` sorts ahead of `origin`. detect_git_remote must
    /// still pick `origin` when it exists, not the first-listed remote.
    #[test]
    fn detect_git_remote_prefers_origin_over_alphabetically_first() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        Command::new("git")
            .args(["init", &path_str(&repo)])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        Command::new("git")
            .args(["-C", &path_str(&repo), "remote", "add", "heroku_test", "https://git.heroku.com/x.git"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        Command::new("git")
            .args(["-C", &path_str(&repo), "remote", "add", "origin", "git@github.com:o/r.git"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();

        assert_eq!(detect_git_remote(&repo), "origin");
    }

    #[test]
    fn detect_git_remote_falls_back_to_sole_remote_when_no_origin() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        Command::new("git")
            .args(["init", &path_str(&repo)])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        Command::new("git")
            .args(["-C", &path_str(&repo), "remote", "add", "heroku", "https://git.heroku.com/x.git"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();

        assert_eq!(detect_git_remote(&repo), "heroku");
    }

    #[test]
    fn detect_trunk_with_non_origin_remote() {
        let tmp = tempfile::tempdir().unwrap();
        let (_origin, repo) = init_repo_with_named_remote(tmp.path(), "heroku", "master");

        let backend = GitBackend;
        let trunk = backend.detect_trunk(&repo).unwrap();
        assert_eq!(trunk, "master");
    }

    #[test]
    fn create_worktree_with_non_origin_remote() {
        let tmp = tempfile::tempdir().unwrap();
        let (_origin, repo) = init_repo_with_named_remote(tmp.path(), "heroku", "master");
        let ws_dir = tmp.path().join("worktree");

        let backend = GitBackend;
        backend.create_workspace(&repo, &ws_dir, "ws-test", "master").unwrap();
        assert!(ws_dir.join("README.md").exists());

        super::super::forget_removed(&backend, &repo, &ws_dir).unwrap();
    }

    /// The git analog of the jj no-commits guard: when the trunk ref can't be
    /// resolved (here: no commits, no remote), create_workspace fails up front —
    /// before `git worktree add` — and leaves no worktree directory behind.
    #[test]
    fn create_workspace_errors_without_resolvable_trunk() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        Command::new("git")
            .args(["init", "--initial-branch=main", &path_str(&repo)])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();

        let ws = tmp.path().join("ws");
        let err = GitBackend.create_workspace(&repo, &ws, "ws-x", "main").unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("doesn't resolve"), "expected an unresolved-trunk error, got: {msg}");
        assert!(!ws.exists(), "no worktree dir should be left behind, got one at {ws:?}");
    }

    #[test]
    fn inspect_workspace_clean_repo() {
        let tmp = tempfile::tempdir().unwrap();
        let (_origin, repo) = init_repo_with_remote(tmp.path());

        let backend = GitBackend;
        let base = base_of(&repo, "origin/main");
        let facts = backend.inspect_workspace("ws-test", Some(&base), &repo, &repo).unwrap();
        assert!(facts.status_paths.is_empty() && facts.unbranched_commits.is_empty());
    }

    #[test]
    fn inspect_workspace_dirty_repo() {
        let tmp = tempfile::tempdir().unwrap();
        let (_origin, repo) = init_repo_with_remote(tmp.path());

        std::fs::write(repo.join("new_file.txt"), "dirty").unwrap();

        let backend = GitBackend;
        let base = base_of(&repo, "origin/main");
        let facts = backend.inspect_workspace("ws-test", Some(&base), &repo, &repo).unwrap();
        assert_eq!(facts.status_paths, vec!["new_file.txt"]);
    }

    /// Regression: `git status --porcelain` emits " M path" (leading space) for
    /// modified-unstaged files. Earlier versions trimmed the whole stdout, eating
    /// the leading space and corrupting line.get(3..).
    #[test]
    fn inspect_workspace_modified_unstaged_preserves_leading_space() {
        let tmp = tempfile::tempdir().unwrap();
        let (_origin, repo) = init_repo_with_remote(tmp.path());

        // README.md was committed by init_repo_with_remote — modify it without staging.
        std::fs::write(repo.join("README.md"), "modified content").unwrap();

        let backend = GitBackend;
        let base = base_of(&repo, "origin/main");
        let facts = backend.inspect_workspace("ws-test", Some(&base), &repo, &repo).unwrap();
        assert_eq!(facts.status_paths, vec!["README.md"]);
    }

    #[test]
    fn create_and_forget_worktree() {
        let tmp = tempfile::tempdir().unwrap();
        let (_origin, repo) = init_repo_with_remote(tmp.path());
        let ws_dir = tmp.path().join("worktree");

        let backend = GitBackend;
        backend.create_workspace(&repo, &ws_dir, "ws-test", "main").unwrap();

        assert!(ws_dir.join("README.md").exists());

        super::super::forget_removed(&backend, &repo, &ws_dir).unwrap();
        assert!(!ws_dir.exists());
    }

    #[test]
    fn ignore_generated_file_excludes_from_git_status() {
        let tmp = tempfile::tempdir().unwrap();
        let (_origin, repo) = init_repo_with_remote(tmp.path());

        std::fs::write(repo.join(".env.test.local"), "DATABASE_URL=postgresql://localhost/x").unwrap();
        // Before excluding, the generated file shows up as a change.
        let backend = GitBackend;
        let base = base_of(&repo, "origin/main");
        assert_eq!(
            backend.inspect_workspace("ws-test", Some(&base), &repo, &repo).unwrap().status_paths,
            vec![".env.test.local"]
        );

        backend.ignore_generated_file(&repo, &repo, ".env.test.local");

        let after = backend.inspect_workspace("ws-test", Some(&base), &repo, &repo).unwrap();
        assert!(after.status_paths.is_empty(), "excluded file should not surface in git status");
    }

    #[test]
    fn ignore_generated_file_is_idempotent() {
        let tmp = tempfile::tempdir().unwrap();
        let (_origin, repo) = init_repo_with_remote(tmp.path());

        let backend = GitBackend;
        backend.ignore_generated_file(&repo, &repo, ".env.test.local");
        backend.ignore_generated_file(&repo, &repo, ".env.test.local");

        let exclude = std::fs::read_to_string(repo.join(".git/info/exclude")).unwrap();
        let occurrences = exclude.lines().filter(|l| l.trim() == ".env.test.local").count();
        assert_eq!(occurrences, 1, "pattern should be written exactly once");
    }

    /// A pattern lands on its own line: after an existing last line that lacks
    /// a newline, and with no blank line ahead of it in an empty file.
    #[test]
    fn ignore_generated_file_writes_the_pattern_on_its_own_line() {
        let tmp = tempfile::tempdir().unwrap();
        let (_origin, repo) = init_repo_with_remote(tmp.path());
        let exclude = repo.join(".git/info/exclude");

        std::fs::write(&exclude, "*.log").unwrap();
        GitBackend.ignore_generated_file(&repo, &repo, ".env.test.local");
        assert_eq!(std::fs::read_to_string(&exclude).unwrap(), "*.log\n.env.test.local\n");

        std::fs::write(&exclude, "").unwrap();
        GitBackend.ignore_generated_file(&repo, &repo, ".env.test.local");
        assert_eq!(std::fs::read_to_string(&exclude).unwrap(), ".env.test.local\n");
    }

    #[test]
    fn save_work_creates_branch() {
        let tmp = tempfile::tempdir().unwrap();
        let (_origin, repo) = init_repo_with_remote(tmp.path());
        let ws_dir = tmp.path().join("worktree");

        let backend = GitBackend;
        backend.create_workspace(&repo, &ws_dir, "ws-abc123", "main").unwrap();

        std::fs::write(ws_dir.join("work.txt"), "important work").unwrap();

        let base = base_of(&repo, "origin/main");
        backend.save_work("ws-abc123", Some(&base), &repo, &ws_dir, true).unwrap();

        let output = Command::new("git")
            .args(["-C", &path_str(&repo), "branch", "--list", "workon/ws-abc123"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .unwrap();
        let branches = String::from_utf8_lossy(&output.stdout);
        assert!(branches.contains("workon/ws-abc123"), "branch should exist in main repo");

        super::super::forget_removed(&backend, &repo, &ws_dir).unwrap();
    }

    fn git_c(dir: &Path, args: &[&str]) {
        let dir_path = path_str(dir);
        let mut full = vec!["-C", &*dir_path];
        full.extend_from_slice(args);
        Command::new("git").args(&full).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap();
    }

    /// Regression for the git analog of the jj bug: an agent that commits in a
    /// worktree leaves a clean tree, so the old `git status` check saw nothing
    /// and `git worktree remove --force` would orphan the commit.
    #[test]
    fn inspect_workspace_detects_unnamed_committed_work() {
        let tmp = tempfile::tempdir().unwrap();
        let (_origin, repo) = init_repo_with_remote(tmp.path());
        let ws = tmp.path().join("wt");
        let backend = GitBackend;
        backend.create_workspace(&repo, &ws, "ws-x", "main").unwrap();

        let base = base_of(&repo, "origin/main");
        git_c(&ws, &["commit", "--allow-empty", "-m", "empty note"]);
        std::fs::write(ws.join("feature.txt"), "work").unwrap();
        git_c(&ws, &["add", "."]);
        git_c(&ws, &["commit", "-m", "feature work"]);

        let facts = backend.inspect_workspace("ws-x", Some(&base), &repo, &ws).unwrap();
        assert!(facts.unbranched_commits.iter().any(|c| c.summary == "empty note"), "{facts:?}");
        assert!(
            facts.unbranched_commits.iter().any(|c| c.summary == "feature work"),
            "unnamed committed work should be detected, got {facts:?}"
        );

        super::super::forget_removed(&backend, &repo, &ws).unwrap();
    }

    /// Branch-aware: committed work that's been put on a branch is saved, so it
    /// must not prompt — the git analog of jj's bookmark-aware silence.
    #[test]
    fn inspect_workspace_silent_for_branched_work() {
        let tmp = tempfile::tempdir().unwrap();
        let (_origin, repo) = init_repo_with_remote(tmp.path());
        let ws = tmp.path().join("wt");
        let backend = GitBackend;
        backend.create_workspace(&repo, &ws, "ws-x", "main").unwrap();

        let base = base_of(&repo, "origin/main");
        std::fs::write(ws.join("feature.txt"), "work").unwrap();
        git_c(&ws, &["add", "."]);
        git_c(&ws, &["commit", "-m", "feature work"]);
        git_c(&ws, &["checkout", "-b", "feature"]);

        let facts = backend.inspect_workspace("ws-x", Some(&base), &repo, &ws).unwrap();
        assert!(facts.unbranched_commits.is_empty() && facts.status_paths.is_empty(), "work on a branch is saved");

        super::super::forget_removed(&backend, &repo, &ws).unwrap();
    }

    /// save_work must handle a clean tree (work already committed) without
    /// failing on "nothing to commit", and still branch the committed work.
    #[test]
    fn save_work_branches_already_committed_work() {
        let tmp = tempfile::tempdir().unwrap();
        let (_origin, repo) = init_repo_with_remote(tmp.path());
        let ws = tmp.path().join("wt");
        let backend = GitBackend;
        backend.create_workspace(&repo, &ws, "ws-y", "main").unwrap();

        std::fs::write(ws.join("feature.txt"), "work").unwrap();
        git_c(&ws, &["add", "."]);
        git_c(&ws, &["commit", "-m", "feature work"]);
        let head = run_git_utf8(&ws, &["rev-parse", "HEAD"]).unwrap();

        let base = base_of(&repo, "origin/main");
        backend.save_work("ws-y", Some(&base), &repo, &ws, false).unwrap();

        let branch_sha = run_git_utf8(&repo, &["rev-parse", "workon/ws-y"]).unwrap();
        assert_eq!(branch_sha.trim(), head.trim(), "branch should point at the committed work");

        super::super::forget_removed(&backend, &repo, &ws).unwrap();
    }

    /// Commit work on a worktree's detached HEAD, then move HEAD off it — the
    /// commit is now reflog-only. changed_files can't see it (HEAD isn't ahead);
    /// stranded_work recovers it from the per-worktree reflog.
    fn strand_via_reflog(ws: &Path, content: &str, msg: &str) {
        std::fs::write(ws.join("orphan.txt"), content).unwrap();
        git_c(ws, &["add", "."]);
        git_c(ws, &["commit", "-m", msg]);
        git_c(ws, &["checkout", "--detach", "origin/main"]); // HEAD no longer ahead -> orphan
    }

    /// Only the all-zero id means "no commit", so an id without a single zero digit is work
    /// like any other. About one id in thirteen is such an id, hence the loop.
    #[test]
    fn stranded_work_finds_a_commit_whose_id_has_no_zero_digit() {
        let tmp = tempfile::tempdir().unwrap();
        let (_origin, repo) = init_repo_with_remote(tmp.path());
        let ws = tmp.path().join("wt");
        GitBackend.create_workspace(&repo, &ws, "ws-z", "main").unwrap();

        let tip = (0..1000)
            .find_map(|attempt| {
                git_c(&ws, &["commit", "--allow-empty", "-m", &format!("try {attempt}")]);
                let id = base_of(&ws, "HEAD");
                (!id.contains('0')).then_some(id)
            })
            .unwrap();
        git_c(&ws, &["checkout", "--detach", "origin/main"]);

        let stranded = GitBackend.stranded_work("ws-z", None, &repo, &ws).unwrap();
        assert!(stranded.iter().any(|c| tip.starts_with(&c.id)), "{tip} missing from {stranded:?}");
    }

    #[test]
    fn stranded_work_detects_and_excludes_branched_and_tagged() {
        let tmp = tempfile::tempdir().unwrap();
        let (_origin, repo) = init_repo_with_remote(tmp.path());
        let ws = tmp.path().join("wt");
        let backend = GitBackend;
        backend.create_workspace(&repo, &ws, "ws-r", "main").unwrap();

        strand_via_reflog(&ws, "lost work", "stranded feature");
        let s = backend.stranded_work("ws-r", None, &repo, &ws).unwrap();
        assert_eq!(s.len(), 1, "the reflog orphan should be detected without base, got {s:?}");
        assert!(s[0].summary.contains("stranded feature"), "got {s:?}");

        // Once it's on a tag, it's saved — no longer stranded.
        git_c(&repo, &["tag", "tagged-save", &s[0].id]);
        assert!(
            backend.stranded_work("ws-r", None, &repo, &ws).unwrap().is_empty(),
            "a tagged commit is saved, not stranded"
        );
        git_c(&repo, &["tag", "-d", "tagged-save"]);

        // Once it's on a branch, it's saved — no longer stranded.
        git_c(&repo, &["branch", "rescued", &s[0].id]);
        assert!(
            backend.stranded_work("ws-r", None, &repo, &ws).unwrap().is_empty(),
            "a branched commit is saved, not stranded"
        );

        super::super::forget_removed(&backend, &repo, &ws).unwrap();
    }

    /// No double-counting: a commit still on the current HEAD stack (HEAD ahead,
    /// unbranched) is handled by `inspect_workspace`, so `stranded_work` must leave
    /// it alone — otherwise teardown would branch the same work twice.
    #[test]
    fn stranded_work_excludes_current_stack() {
        let tmp = tempfile::tempdir().unwrap();
        let (_origin, repo) = init_repo_with_remote(tmp.path());
        let ws = tmp.path().join("wt");
        let backend = GitBackend;
        backend.create_workspace(&repo, &ws, "ws-c", "main").unwrap();

        // Commit and stay on it (HEAD ahead, unbranched) — do NOT switch away.
        std::fs::write(ws.join("feature.txt"), "work").unwrap();
        git_c(&ws, &["add", "."]);
        git_c(&ws, &["commit", "-m", "in-progress work"]);

        assert!(
            !backend.inspect_workspace("ws-c", None, &repo, &ws).unwrap().unbranched_commits.is_empty(),
            "current-stack work is handled by inspect_workspace"
        );
        assert!(
            backend.stranded_work("ws-c", None, &repo, &ws).unwrap().is_empty(),
            "stranded_work must not also claim the current stack (would double-branch)"
        );

        super::super::forget_removed(&backend, &repo, &ws).unwrap();
    }

    #[test]
    fn save_stranded_branches_the_commit() {
        let tmp = tempfile::tempdir().unwrap();
        let (_origin, repo) = init_repo_with_remote(tmp.path());
        let ws = tmp.path().join("wt");
        let backend = GitBackend;
        backend.create_workspace(&repo, &ws, "ws-s", "main").unwrap();

        strand_via_reflog(&ws, "lost work", "stranded feature");
        let s = backend.stranded_work("ws-s", None, &repo, &ws).unwrap();

        backend.save_stranded(&repo, "ws-s", &s[0].id).unwrap();
        let branches = run_git_utf8(&repo, &["branch", "--list", &format!("workon/ws-s-{}", s[0].id)]).unwrap();
        assert!(branches.contains("workon/ws-s-"), "branch should exist, got {branches:?}");

        super::super::forget_removed(&backend, &repo, &ws).unwrap();
    }

    #[test]
    fn inspect_and_stranded_respect_tags_and_orphan_roots_without_base() {
        let tmp = tempfile::tempdir().unwrap();
        let (_origin, repo) = init_repo_with_remote(tmp.path());
        let ws = tmp.path().join("wt");
        let backend = GitBackend;
        backend.create_workspace(&repo, &ws, "ws-tag", "main").unwrap();

        // A tagged commit on detached HEAD is not unbranched work.
        std::fs::write(ws.join("tagged.txt"), "tagged\n").unwrap();
        git_c(&ws, &["add", "tagged.txt"]);
        git_c(&ws, &["commit", "-m", "tagged commit"]);
        git_c(&ws, &["tag", "v1"]);
        assert!(backend.inspect_workspace("ws-tag", None, &repo, &ws).unwrap().unbranched_commits.is_empty());

        // An orphan root commit later abandoned via checkout --detach + branch -D is recovered from reflog.
        git_c(&ws, &["checkout", "--orphan", "solo"]);
        std::fs::write(ws.join("solo.txt"), "solo\n").unwrap();
        git_c(&ws, &["add", "solo.txt"]);
        git_c(&ws, &["commit", "-m", "orphan root"]);
        git_c(&ws, &["checkout", "--detach", "origin/main"]);
        git_c(&ws, &["branch", "-D", "solo"]);
        let s = backend.stranded_work("ws-tag", None, &repo, &ws).unwrap();
        assert_eq!(s.len(), 1, "{s:?}");
        assert_eq!(s[0].summary, "orphan root");
        super::super::forget_removed(&backend, &repo, &ws).unwrap();
    }

    #[test]
    fn workspace_state_tracks_edits_symlinks_deletes_and_rejects_unreadable() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let (_origin, repo) = init_repo_with_remote(tmp.path());
        let ws = tmp.path().join("wt");
        let backend = GitBackend;
        backend.create_workspace(&repo, &ws, "ws-state", "main").unwrap();

        let s_clean = backend.workspace_state("ws-state", &repo, &ws).unwrap();
        std::fs::write(ws.join("notes.txt"), "draft 1\n").unwrap();
        let s_draft = backend.workspace_state("ws-state", &repo, &ws).unwrap();
        assert_ne!(s_clean, s_draft);

        // Same path, different content -> state must change.
        std::fs::write(ws.join("notes.txt"), "final version\n").unwrap();
        let s_final = backend.workspace_state("ws-state", &repo, &ws).unwrap();
        assert_ne!(s_draft, s_final);

        // Dangling symlink and retargeted symlink hash cleanly and differ.
        std::os::unix::fs::symlink("missing-a", ws.join("dangling")).unwrap();
        let s_sym_a = backend.workspace_state("ws-state", &repo, &ws).unwrap();
        std::fs::remove_file(ws.join("dangling")).unwrap();
        std::os::unix::fs::symlink("missing-b", ws.join("dangling")).unwrap();
        let s_sym_b = backend.workspace_state("ws-state", &repo, &ws).unwrap();
        assert_ne!(s_sym_a, s_sym_b);

        // Deleted tracked file hashes cleanly without failing.
        std::fs::remove_file(ws.join("README.md")).unwrap();
        let s_deleted = backend.workspace_state("ws-state", &repo, &ws).unwrap();
        assert_ne!(s_sym_b, s_deleted);

        // Staged-only change while keeping worktree content identical -> state changes.
        git_c(&ws, &["add", "notes.txt"]);
        let s_staged = backend.workspace_state("ws-state", &repo, &ws).unwrap();
        assert_ne!(s_deleted, s_staged);

        // Unreadable file fails closed.
        let locked = ws.join("locked.txt");
        std::fs::write(&locked, "secret").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::File::open(&locked).is_err() {
            assert!(backend.workspace_state("ws-state", &repo, &ws).is_err());
        }
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o644)).unwrap();
        super::super::forget_removed(&backend, &repo, &ws).unwrap();
    }

    /// Finding 2: workspace_state handles a tracked file replaced by a directory
    /// (empty or containing files) and an unmerged `DU` conflict.
    #[test]
    fn workspace_state_handles_file_replaced_by_dir_and_du_conflict() {
        let tmp = tempfile::tempdir().unwrap();
        let (_origin, repo) = init_repo_with_remote(tmp.path());
        git_c(&repo, &["checkout", "-b", "side"]);
        std::fs::write(repo.join("README.md"), "side change\n").unwrap();
        git_c(&repo, &["commit", "-am", "side"]);
        git_c(&repo, &["checkout", "main"]);

        let backend = GitBackend;
        let ws = tmp.path().join("wt-dir");
        backend.create_workspace(&repo, &ws, "ws-dir", "main").unwrap();
        std::fs::remove_file(ws.join("README.md")).unwrap();
        std::fs::create_dir(ws.join("README.md")).unwrap();
        let s_empty = backend.workspace_state("ws-dir", &repo, &ws).unwrap();
        std::fs::write(ws.join("README.md/a"), "inside\n").unwrap();
        assert_ne!(s_empty, backend.workspace_state("ws-dir", &repo, &ws).unwrap());

        let ws2 = tmp.path().join("wt-du");
        backend.create_workspace(&repo, &ws2, "ws-du", "main").unwrap();
        git_c(&ws2, &["rm", "README.md"]);
        git_c(&ws2, &["commit", "-m", "delete readme"]);
        let _ = Command::new("git").args(["-C", &path_str(&ws2), "merge", "side"]).output().unwrap();
        assert!(run_git_utf8(&ws2, &["status", "--porcelain=v1"]).unwrap().contains("DU README.md"));
        let s_du = backend.workspace_state("ws-du", &repo, &ws2).unwrap();
        std::fs::write(ws2.join("extra.txt"), "edited\n").unwrap();
        assert_ne!(s_du, backend.workspace_state("ws-du", &repo, &ws2).unwrap());

        super::super::forget_removed(&backend, &repo, &ws).unwrap();
        super::super::forget_removed(&backend, &repo, &ws2).unwrap();
    }

    fn workspace(tmp: &Path, ws_id: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let (_origin, repo) = init_repo_with_remote(tmp);
        let ws = tmp.join("wt");
        GitBackend.create_workspace(&repo, &ws, ws_id, "main").unwrap();
        (repo, ws)
    }

    #[test]
    fn a_folder_git_cannot_report_on_is_not_recorded() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(GitBackend.record_working_copy(tmp.path()).is_err());
    }

    /// Status codes and the file on disk can stay the same while what is staged changes.
    #[test]
    fn a_change_to_only_the_staged_content_changes_the_state() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, ws) = workspace(tmp.path(), "ws-staged");
        let stage = |staged: &str| {
            std::fs::write(ws.join("README.md"), staged).unwrap();
            git_c(&ws, &["add", "README.md"]);
            std::fs::write(ws.join("README.md"), "on disk").unwrap();
            GitBackend.workspace_state("ws-staged", &repo, &ws).unwrap()
        };
        assert_ne!(stage("first"), stage("second"));
    }

    #[test]
    fn a_repository_nested_in_the_workspace_is_reported_as_a_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, ws) = workspace(tmp.path(), "ws-nested");
        let nested = ws.join("nested");
        std::fs::create_dir(&nested).unwrap();
        git_c(&nested, &["init"]);
        std::fs::write(nested.join("a"), "inside").unwrap();
        let err = GitBackend.workspace_state("ws-nested", &repo, &ws).unwrap_err();
        assert!(err.to_string().ends_with("is a directory"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn a_tracked_file_replaced_by_a_pipe_is_reported_as_a_special_file() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, ws) = workspace(tmp.path(), "ws-pipe");
        std::fs::remove_file(ws.join("README.md")).unwrap();
        assert!(Command::new("mkfifo").arg(ws.join("README.md")).status().unwrap().success());
        let err = GitBackend.workspace_state("ws-pipe", &repo, &ws).unwrap_err();
        assert_eq!(err.to_string(), "README.md is a special file");
    }

    /// A file that cannot be looked at is not the same as a deleted one.
    #[test]
    fn a_tracked_file_behind_what_is_now_a_file_cannot_be_read() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, ws) = workspace(tmp.path(), "ws-enotdir");
        std::fs::create_dir(ws.join("dir")).unwrap();
        std::fs::write(ws.join("dir/file"), "tracked").unwrap();
        git_c(&ws, &["add", "dir/file"]);
        git_c(&ws, &["commit", "-m", "add dir"]);
        std::fs::remove_dir_all(ws.join("dir")).unwrap();
        std::fs::write(ws.join("dir"), "now a file").unwrap();
        let err = GitBackend.workspace_state("ws-enotdir", &repo, &ws).unwrap_err();
        assert!(err.to_string().starts_with("cannot read dir/file: "), "{err}");
    }

    #[test]
    fn a_staged_rename_lists_both_the_old_and_the_new_path() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, ws) = workspace(tmp.path(), "ws-mv");
        git_c(&ws, &["mv", "README.md", "MOVED.md"]);
        let facts = GitBackend.inspect_workspace("ws-mv", None, &repo, &ws).unwrap();
        assert_eq!(facts.status_paths, ["MOVED.md", "README.md"]);
    }

    #[test]
    fn an_untracked_file_is_oversized_only_above_one_mebibyte() {
        let tmp = tempfile::tempdir().unwrap();
        let file = std::fs::File::create(tmp.path().join("dump")).unwrap();
        let entry = parse::GitStatusEntry { x: b'?', y: b'?', path: "dump".into(), old_path: None };
        file.set_len(1024 * 1024).unwrap();
        assert!(!is_oversized_untracked(tmp.path(), &entry));
        file.set_len(1024 * 1024 + 1).unwrap();
        assert!(is_oversized_untracked(tmp.path(), &entry));
    }

    #[test]
    fn workspace_state_does_not_read_a_file_too_large_to_save() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let (repo, ws) = workspace(tmp.path(), "ws-large");
        let file = std::fs::File::create(ws.join("dump")).unwrap();
        file.set_len(MAX_UNTRACKED_BYTES + 1).unwrap();
        std::fs::set_permissions(ws.join("dump"), std::fs::Permissions::from_mode(0o000)).unwrap();

        GitBackend.workspace_state("ws-large", &repo, &ws).unwrap();
    }
}
