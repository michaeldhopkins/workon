use std::path::Path;

use anyhow::{bail, Context, Result};
use vcs_runner::{run_git, run_git_utf8, run_jj, run_jj_utf8, RunError};

use super::git_link::setup as setup_git_worktree;
use super::record::is_stale_working_copy;
use super::{
    detect_git_remote, git_link, jj_stack, path_str, record, trunk, Recording, StrandedCommit, Vcs, WorkspaceFacts,
};

pub struct JjBackend;

impl JjBackend {
    /// Resolve a revset to a single immutable commit id. Read-only
    /// (`--ignore-working-copy`), so it works even when the working copy is
    /// stale and returns nothing when the revset matches no commit — which is
    /// how we distinguish "no trunk yet" from other failures.
    fn resolve_commit(&self, project_dir: &Path, revset: &str) -> Result<String> {
        let out = run_jj_utf8(
            project_dir,
            &[
                "log",
                "--ignore-working-copy",
                "--no-graph",
                "-r",
                revset,
                "-T",
                "self.commit_id() ++ \"\\n\"",
                "--limit",
                "1",
            ],
        )?;
        let id = out.lines().next().unwrap_or("").trim().to_string();
        if id.is_empty() {
            bail!("revision `{revset}` resolved to no commit");
        }
        Ok(id)
    }

    /// `jj workspace add`, recovering once from a stale main working copy.
    ///
    /// `jj workspace add` snapshots the source working copy, so it aborts with
    /// "working copy is stale" when the main repo hasn't been refreshed since an
    /// operation elsewhere. It also creates the workspace entry *before* hitting
    /// that error, leaving an orphan behind — so on any failure we forget the
    /// partial workspace, and on the stale case we run `update-stale` and retry.
    ///
    /// There is deliberately no guard against a *concurrent op-log reconcile*
    /// here. `jj workspace add` rewrites no history — the corruption class that
    /// a reconcile enables is a bad rebase onto a reconciled state, which
    /// `workspace add` cannot produce — and jj preserves both sides of a fork
    /// regardless. Concurrency is safe; workon only needs to *surface* a
    /// divergence, which `workon list`'s status column does (see `workspace_status`
    /// in `divergence.rs`, scoped to that workspace's own stack).
    fn add_workspace(&self, project_dir: &Path, ws_dir: &Path, ws_id: &str, rev: &str) -> Result<()> {
        let add = || self.run_workspace_add(project_dir, ws_dir, ws_id, rev);

        match add() {
            Ok(()) => Ok(()),
            Err(e) if is_stale_working_copy(&e) => {
                eprintln!("Main repo working copy is stale; recovering with `jj workspace update-stale`...");
                self.cleanup_partial_workspace(ws_id, project_dir, ws_dir);
                run_jj(project_dir, &["workspace", "update-stale"]).context("failed to refresh stale working copy")?;
                add().map_err(|e2| {
                    self.cleanup_partial_workspace(ws_id, project_dir, ws_dir);
                    anyhow::Error::new(e2).context("failed to create jj workspace after update-stale")
                })
            }
            Err(e) => {
                self.cleanup_partial_workspace(ws_id, project_dir, ws_dir);
                Err(anyhow::Error::new(e).context("failed to create jj workspace"))
            }
        }
    }

    fn run_workspace_add(&self, project_dir: &Path, ws_dir: &Path, ws_id: &str, rev: &str) -> Result<(), RunError> {
        let args = ["workspace", "add", "--config", "git.colocate=false", &path_str(ws_dir)];
        run_jj(project_dir, &[&args[..], &["--name", ws_id, "-r", rev]].concat()).map(|_| ())
    }

    /// Remove a workspace `jj workspace add` left half-created on failure: forget
    /// the entry, drop the git worktree plumbing, and delete the directory so a
    /// retry (or the next run) starts clean. Every step is best-effort.
    /// Not gated by `before-destroy`: a workspace that failed to be created cannot be in use yet.
    fn cleanup_partial_workspace(&self, ws_id: &str, project_dir: &Path, ws_dir: &Path) {
        let _ = run_jj(project_dir, &["workspace", "forget", ws_id]);
        git_link::remove_admin_dir(project_dir, ws_id);
        let _ = std::fs::remove_dir_all(ws_dir);
    }
}

/// One-time jj initialization for a git repo that doesn't have .jj yet.
pub(crate) fn init_jj(project_dir: &Path) -> Result<()> {
    eprintln!("Initializing jj colocated repo in {}...", project_dir.display());
    run_jj(project_dir, &["git", "init", "--colocate"])?;

    let (main_branch, remote) = detect_trunk_git(project_dir);

    run_jj(project_dir, &["bookmark", "track", &format!("{main_branch}@{remote}")])?;

    let auto_track_key = format!("remotes.{remote}.auto-track-bookmarks");
    run_jj(project_dir, &["config", "set", "--repo", &auto_track_key, "glob:*"])?;

    eprintln!("jj initialized, tracking {main_branch}@{remote}");
    Ok(())
}

/// Extract the first non-@git bookmark from jj's `bookmarks` template output.
/// Returns the full form (e.g. "master@heroku") so it resolves as a jj revision
/// even when the bookmark isn't tracked locally.
///
/// Strips trailing `*` (out-of-sync with tracked remote) and `?` (conflict)
/// markers that jj's `bookmarks` template appends to the name.
pub(crate) fn first_real_bookmark(raw: &str) -> &str {
    raw.split_whitespace()
        .map(|b| b.trim_end_matches(['*', '?']))
        .find(|b| !b.is_empty() && !b.ends_with("@git"))
        .unwrap_or("")
}

fn detect_trunk_git(project_dir: &Path) -> (String, String) {
    let remote = detect_git_remote(project_dir);
    let has_master = run_git(project_dir, &["rev-parse", "--verify", &format!("{remote}/master")]).is_ok();

    let branch = if has_master { "master" } else { "main" };
    (branch.into(), remote)
}

/// Revset matching a bookmark by exact name on the `origin` remote only, so a
/// stale deploy-mirror remote can't shadow the canonical trunk.
fn remote_scoped(name: &str) -> String {
    format!(r#"remote_bookmarks(exact:"{name}", remote=exact:"origin")"#)
}

/// Resolve a single trunk revset to its first real bookmark, or `None` when the
/// revset is empty / errors. Kept separate so `detect_trunk` reads as a plain
/// priority list of candidates.
pub(super) fn jj_trunk_bookmark(project_dir: &Path, revset: &str) -> Option<String> {
    let output =
        run_jj_utf8(project_dir, &["log", "-r", revset, "--no-graph", "-T", "bookmarks", "--limit", "1"]).ok()?;
    let bookmark = first_real_bookmark(&output);
    (!bookmark.is_empty()).then(|| bookmark.to_string())
}

impl Vcs for JjBackend {
    fn detect_trunk(&self, project_dir: &Path) -> Result<String> {
        // Candidates in priority order. Every jj step is origin-scoped so a
        // deploy-mirror remote can never win: the old fallback ranked
        // `remote_bookmarks("master") | remote_bookmarks("main")` across *all*
        // remotes with `latest()`, i.e. by commit timestamp, so a deploy mirror
        // (e.g. a heroku remote) whose `main` was pushed after origin's `master`
        // froze every workspace on the wrong trunk. `trunk()` covers the common
        // case; the explicit origin/main|master|trunk lookups rescue repos where
        // jj's `trunk()` alias doesn't resolve but the bookmarks are known.
        let origin_revsets =
            ["trunk()".to_string(), remote_scoped("main"), remote_scoped("master"), remote_scoped("trunk")];
        for revset in &origin_revsets {
            if let Some(bookmark) = jj_trunk_bookmark(project_dir, revset) {
                return Ok(bookmark);
            }
        }

        // jj's bookmark view can lag git's: a repo first initialized against a
        // deploy mirror never learned origin's bookmark, so none of the revsets
        // above resolve. Consult git's remote-tracking refs directly
        // (origin-preferring, via detect_trunk_git) and pin to the commit id,
        // which resolves in jj even when the bookmark was never tracked.
        let (branch, remote) = detect_trunk_git(project_dir);
        if let Ok(cid) = run_git_utf8(project_dir, &["rev-parse", "--verify", &format!("{remote}/{branch}")]) {
            let cid = cid.trim();
            if !cid.is_empty() {
                return Ok(cid.to_string());
            }
        }

        // Last resort — any remote's master, then main. Only reached when
        // neither jj nor git can point at an origin/deploy trunk; a
        // single-non-origin-remote repo whose git refs weren't consulted above.
        for revset in [r#"latest(remote_bookmarks(exact:"master"))"#, r#"latest(remote_bookmarks(exact:"main"))"#] {
            if let Some(bookmark) = jj_trunk_bookmark(project_dir, revset) {
                return Ok(bookmark);
            }
        }

        Ok(trunk::local_trunk_bookmark(project_dir).unwrap_or_else(|| "main".into()))
    }

    fn resolve_base(&self, project_dir: &Path, rev: &str) -> Result<String> {
        trunk::resolve_single(project_dir, rev)
    }

    fn create_workspace(&self, project_dir: &Path, ws_dir: &Path, ws_id: &str, trunk: &str) -> Result<String> {
        eprintln!("Creating jj workspace {ws_id}...");

        // Pin the base before creating the workspace. Resolving here also gives a
        // far better error than jj's bare "Revision doesn't exist" when the repo
        // has no commits yet — the only way `trunk` fails to resolve.
        let base = self
            .resolve_commit(project_dir, trunk)
            .with_context(|| trunk::unresolved_trunk(trunk, trunk::repo_has_commits(project_dir)))?;

        // Branch from the pinned commit, not the `trunk` name — so the workspace's
        // actual branch point is provably the same commit teardown diffs against,
        // with no window where a moving trunk could desync the two.
        self.add_workspace(project_dir, ws_dir, ws_id, &base)?;

        // jj workspaces don't have a .git directory, so git commands
        // (branchdiff, git log, etc.) fail inside the workspace. Set up a
        // git worktree reference, detached at the same pinned base, so git works
        // alongside jj and the two can't disagree on where the workspace started.
        if let Err(e) = setup_git_worktree(project_dir, ws_dir, ws_id, &base) {
            eprintln!("{e}");
        }

        Ok(base)
    }

    fn pre_copy_sync(&self, project_dir: &Path) {
        // Running any jj command triggers an automatic snapshot in modern jj,
        // which ensures the git index is in sync with jj's working copy so
        // that git ls-files --ignored returns accurate results.
        let _ = run_jj(project_dir, &["status"]);
    }

    fn never_recorded(&self, ws_dir: &Path) -> Option<Vec<String>> {
        Some(record::never_recorded_jj(ws_dir).unwrap_or_default())
    }

    fn record_working_copy(&self, ws_dir: &Path) -> Result<Recording> {
        super::record::record_jj_working_copy(ws_dir)
    }

    fn workspace_state(&self, _ws_id: &str, _project_dir: &Path, ws_dir: &Path) -> Result<String> {
        record::jj_working_copy_commit_id(ws_dir)
    }

    fn inspect_workspace(
        &self,
        ws_id: &str,
        base: Option<&str>,
        project_dir: &Path,
        ws_dir: &Path,
    ) -> Result<WorkspaceFacts> {
        let ws_head_id = record::jj_working_copy_commit_id(ws_dir)?;
        let mut unbranched_commits = jj_stack::unbookmarked_commits(ws_id, base, project_dir, &ws_head_id)?;
        let status_paths = if unbranched_commits.iter().any(|c| c.is_jj_working_copy) {
            jj_stack::working_copy_changed_paths(ws_id, project_dir)?
        } else {
            Vec::new()
        };
        for commit in &mut unbranched_commits {
            if commit.can_leave_out_if_generated_only {
                commit.wc_changed_paths = status_paths.clone();
            }
        }
        Ok(WorkspaceFacts { unbranched_commits, status_paths, unsnapshotted_paths: Vec::new() })
    }

    fn save_work(
        &self,
        ws_id: &str,
        base: Option<&str>,
        project_dir: &Path,
        ws_dir: &Path,
        include_working_copy: bool,
    ) -> Result<String> {
        let ws_head = format!("{}@", crate::divergence::quote_symbol(ws_id));
        let target = if include_working_copy {
            ws_head.clone()
        } else if let Some(b) = jj_stack::usable_base(project_dir, base)? {
            let rev = format!("heads(({b}..{ws_head}) ~ {ws_head})");
            let heads = jj_stack::revset_commit_ids(project_dir, &rev)?;
            match heads.as_slice() {
                [single] => single.clone(),
                _ => ws_head,
            }
        } else {
            ws_head
        };

        let bookmark = format!("workon/{ws_id}");
        let quoted_bookmark = crate::divergence::quote_symbol(&bookmark);
        record::run_jj_clean(project_dir, &["bookmark", "set"], &["-r", &target, "--", &quoted_bookmark])?;
        if include_working_copy {
            record::run_jj_wc(ws_dir, &["new"])?;
        }
        Ok(format!("Bookmarked as {}", record::sanitize_single_line(&bookmark)))
    }

    fn forget_target(&self, project_dir: &Path, ws_dir: &Path) -> Result<Option<String>> {
        crate::registered::name_to_forget(project_dir, ws_dir)
    }

    fn forget_workspace(&self, project_dir: &Path, name: &str) -> Result<()> {
        let regs = crate::registered::list_registered(project_dir)?;
        if let Some(reg) = regs.into_iter().find(|reg| reg.name == name) {
            if reg.root.is_some_and(|root| root.exists()) {
                return Ok(());
            }
            record::run_jj_clean(project_dir, &["workspace", "forget"], &["--", name])?;
            crate::emit!("Forgot jj workspace {name}");
        }
        git_link::remove_admin_dir_if_checkout_gone(project_dir, name)
    }

    fn stranded_work(
        &self,
        ws_id: &str,
        _base: Option<&str>,
        project_dir: &Path,
        _ws_dir: &Path,
    ) -> Result<Vec<StrandedCommit>> {
        jj_stack::recovered_commits(ws_id, project_dir)
    }

    fn save_stranded(&self, project_dir: &Path, ws_id: &str, commit_id: &str) -> Result<String> {
        let name = format!("workon/{ws_id}-{commit_id}");
        let quoted_name = crate::divergence::quote_symbol(&name);
        record::run_jj_clean(project_dir, &["bookmark", "set"], &["-r", commit_id, "--", &quoted_name])?;
        Ok(format!(
            "Saved stranded commit {} as {}",
            record::sanitize_single_line(commit_id),
            record::sanitize_single_line(&name)
        ))
    }

    fn ignore_generated_file(&self, project_dir: &Path, ws_dir: &Path, relpath: &str) {
        let file_spec = format!("file:{}", crate::divergence::quote_symbol(relpath));
        if run_jj_utf8(ws_dir, &["file", "list", "-r", "@-", "--ignore-working-copy", "--", &file_spec])
            .is_ok_and(|out| !out.trim().is_empty())
        {
            return;
        }
        // The exclude has to land first: `jj file untrack` refuses to drop a
        // path unless it's already ignored, otherwise jj would re-snapshot it
        // on the next working-copy refresh.
        if let Err(e) = super::append_git_exclude(project_dir, relpath) {
            eprintln!("Warning: could not exclude {relpath} from git: {e}");
            return;
        }
        if let Err(e) = run_jj(ws_dir, &["file", "untrack", relpath]) {
            eprintln!("Warning: could not untrack {relpath} in jj: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    use super::*;

    #[test]
    fn first_real_bookmark_picks_non_git_entry() {
        assert_eq!(first_real_bookmark("master@heroku master@git"), "master@heroku");
    }

    #[test]
    fn first_real_bookmark_returns_bare_name() {
        assert_eq!(first_real_bookmark("main"), "main");
    }

    #[test]
    fn first_real_bookmark_skips_git_only() {
        assert_eq!(first_real_bookmark("main@git"), "");
    }

    #[test]
    fn first_real_bookmark_empty_input() {
        assert_eq!(first_real_bookmark(""), "");
        assert_eq!(first_real_bookmark("   "), "");
    }

    #[test]
    fn first_real_bookmark_strips_sync_markers() {
        // jj's `bookmarks` template appends `*` when a local bookmark is
        // out of sync with its tracked remote, and `?` for conflicts.
        // These suffixes are display indicators, not part of the revision name.
        assert_eq!(first_real_bookmark("master*"), "master");
        assert_eq!(first_real_bookmark("master?"), "master");
        assert_eq!(first_real_bookmark("master* master@heroku_test master@git"), "master");
        assert_eq!(first_real_bookmark("master*?"), "master");
    }

    fn git(repo: &Path, args: &[&str]) {
        let repo_path = path_str(repo);
        let mut full = vec!["-C", &*repo_path];
        full.extend_from_slice(args);
        Command::new("git").args(&full).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap();
    }

    /// Regression for the issue: `.env.test.local` written into a fresh jj
    /// *workspace* (not the main repo) must not surface as a phantom `A` change.
    /// Exercises the real topology — exclude lands in the main repo's git dir,
    /// untrack runs inside the separate workspace working copy.
    #[test]
    fn ignore_generated_file_drops_phantom_add_in_jj_workspace() {
        // Requires jj on PATH; CI doesn't install it, so skip there.
        if !vcs_runner::jj_available() {
            return;
        }

        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&repo).unwrap();

        git(&repo, &["init", "--initial-branch=main"]);
        git(&repo, &["config", "user.email", "t@t.com"]);
        git(&repo, &["config", "user.name", "T"]);
        std::fs::write(repo.join("README"), "hi").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "init"]);

        run_jj(&repo, &["git", "init", "--colocate"]).unwrap();
        run_jj(&repo, &["workspace", "add", &path_str(&ws), "--name", "testws", "-r", "main"]).unwrap();

        std::fs::write(ws.join(".env.test.local"), "DATABASE_URL=postgresql://localhost/x").unwrap();

        // Sanity: jj sees the generated file as a phantom add before we exclude it.
        let before = run_jj_utf8(&ws, &["status"]).unwrap();
        assert!(before.contains(".env.test.local"), "jj should track the file initially");

        JjBackend.ignore_generated_file(&repo, &ws, ".env.test.local");

        let after = run_jj_utf8(&ws, &["status"]).unwrap();
        assert!(
            !after.contains(".env.test.local"),
            "excluded + untracked file should not surface in jj status, got:\n{after}"
        );

        // An already-tracked file (like `.env.testing` committed in the repo) must
        // not be untracked/deleted from the workspace by ignore_generated_file.
        JjBackend.ignore_generated_file(&repo, &ws, "README");
        let readme = run_jj_utf8(&ws, &["file", "show", "README", "-r", "@"]).unwrap();
        assert_eq!(readme, "hi");
    }

    /// A colocated jj repo with one commit on `main`, or `None` without jj on PATH.
    fn jj_repo(tmp: &Path) -> Option<std::path::PathBuf> {
        if !vcs_runner::jj_available() {
            return None;
        }
        let repo = tmp.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "--initial-branch=main"]);
        git(&repo, &["config", "user.email", "t@t.com"]);
        git(&repo, &["config", "user.name", "T"]);
        std::fs::write(repo.join("README"), "hi").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "init"]);
        run_jj(&repo, &["git", "init", "--colocate"]).unwrap();
        Some(repo)
    }

    #[test]
    fn workspace_state_changes_with_the_files() {
        let tmp = tempfile::tempdir().unwrap();
        let Some(repo) = jj_repo(tmp.path()) else { return };
        let ws = tmp.path().join("ws");
        run_jj(&repo, &["workspace", "add", &path_str(&ws), "--name", "testws", "-r", "main"]).unwrap();

        let state_with = |text: &str| {
            std::fs::write(ws.join("notes.txt"), text).unwrap();
            JjBackend.record_working_copy(&ws).unwrap();
            JjBackend.workspace_state("testws", &repo, &ws).unwrap()
        };
        assert_ne!(state_with("draft"), state_with("final"));
    }

    #[test]
    fn a_base_that_is_absent_or_not_an_id_is_not_used() {
        let nowhere = Path::new("nowhere");
        assert_eq!(jj_stack::usable_base(nowhere, None).unwrap(), None);
        assert_eq!(jj_stack::usable_base(nowhere, Some("main")).unwrap(), None);
    }

    fn workspace_names(repo: &Path) -> String {
        run_jj_utf8(repo, &["workspace", "list", "--ignore-working-copy"]).unwrap()
    }

    /// The main working copy made stale from another workspace (an `op restore` to before its
    /// last snapshot): `jj workspace add` then fails, and `add_workspace` refreshes it and
    /// retries. jj recovers by itself from a plain rewrite of `default@`, so that is not enough.
    #[test]
    fn add_workspace_recovers_from_a_stale_main_working_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let Some(repo) = jj_repo(tmp.path()) else { return };
        let other = tmp.path().join("other");
        run_jj(&repo, &["workspace", "add", &path_str(&other), "--name", "other", "-r", "main"]).unwrap();
        let before =
            run_jj_utf8(&repo, &["op", "log", "--ignore-working-copy", "--no-graph", "-n1", "-T", "id.short()"])
                .unwrap();
        std::fs::write(repo.join("notes"), "work").unwrap();
        run_jj(&repo, &["status"]).unwrap();
        run_jj(&other, &["op", "restore", before.trim()]).unwrap();
        assert!(run_jj(&repo, &["status"]).is_err(), "the main working copy is stale");

        let ws = tmp.path().join("ws");
        JjBackend.add_workspace(&repo, &ws, "ws-stale", "main").unwrap();

        assert!(ws.is_dir());
        assert!(workspace_names(&repo).contains("ws-stale"), "{}", workspace_names(&repo));
    }

    /// Any other failure is not retried as a stale working copy: it is reported as it is.
    #[test]
    fn add_workspace_reports_another_failure_without_refreshing() {
        let tmp = tempfile::tempdir().unwrap();
        let Some(repo) = jj_repo(tmp.path()) else { return };

        let err = JjBackend.add_workspace(&repo, &tmp.path().join("ws"), "ws-bad", "no-such-rev").unwrap_err();

        assert_eq!(err.to_string(), "failed to create jj workspace", "{err:#}");
        assert!(!workspace_names(&repo).contains("ws-bad"));
    }

    /// A git repo whose only remote is `remote`, with `branch` pushed to it.
    fn git_repo_with_remote(tmp: &Path, remote: &str, branch: &str) -> std::path::PathBuf {
        let repo = tmp.join("repo");
        let bare = tmp.join("bare.git");
        std::fs::create_dir_all(&repo).unwrap();
        git(tmp, &["init", "--bare", "--initial-branch", branch, &path_str(&bare)]);
        git(&repo, &["init", "--initial-branch", branch]);
        git(&repo, &["config", "user.email", "t@t.com"]);
        git(&repo, &["config", "user.name", "T"]);
        git(&repo, &["commit", "--allow-empty", "-m", "init"]);
        git(&repo, &["remote", "add", remote, &path_str(&bare)]);
        git(&repo, &["push", remote, branch]);
        git(&repo, &["fetch", remote]);
        repo
    }

    #[test]
    fn detect_trunk_git_names_the_branch_and_the_only_remote() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = git_repo_with_remote(tmp.path(), "upstream", "master");
        assert_eq!(detect_trunk_git(&repo), ("master".to_string(), "upstream".to_string()));

        let tmp = tempfile::tempdir().unwrap();
        let repo = git_repo_with_remote(tmp.path(), "origin", "main");
        assert_eq!(detect_trunk_git(&repo), ("main".to_string(), "origin".to_string()), "no master falls back to main");
    }

    /// `init_jj` colocates jj, tracks the trunk on the remote, and auto-tracks the remote's
    /// other bookmarks.
    #[test]
    fn init_jj_tracks_the_trunk_and_auto_tracks_the_remote() {
        if !vcs_runner::jj_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let repo = git_repo_with_remote(tmp.path(), "origin", "main");

        init_jj(&repo).unwrap();

        assert!(repo.join(".jj").is_dir());
        let tracked = run_jj_utf8(
            &repo,
            &["bookmark", "list", "--tracked", "--ignore-working-copy", "-T", r#"name ++ "@" ++ remote ++ "\n""#],
        )
        .unwrap();
        assert!(tracked.lines().any(|l| l == "main@origin"), "{tracked}");
        let auto =
            run_jj_utf8(&repo, &["config", "get", "--ignore-working-copy", "remotes.origin.auto-track-bookmarks"])
                .unwrap();
        assert_eq!(auto.trim(), "glob:*");
    }

    /// When no jj bookmark names a trunk but git can (`origin/master` here is a local branch,
    /// which jj imports as an ordinary bookmark), `detect_trunk` pins git's commit.
    #[test]
    fn detect_trunk_falls_back_to_the_commit_git_names() {
        let tmp = tempfile::tempdir().unwrap();
        let Some(repo) = jj_repo(tmp.path()) else { return };
        git(&repo, &["branch", "origin/master"]);
        let commit = run_git_utf8(&repo, &["rev-parse", "origin/master"]).unwrap();

        assert_eq!(JjBackend.detect_trunk(&repo).unwrap(), commit.trim());
    }

    /// `pre_copy_sync` snapshots the working copy, so a new file is in `@` before the
    /// gitignored-file copy asks git what is ignored.
    #[test]
    fn pre_copy_sync_snapshots_the_working_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let Some(repo) = jj_repo(tmp.path()) else { return };
        std::fs::write(repo.join("new.txt"), "x").unwrap();
        let empty =
            || run_jj_utf8(&repo, &["log", "--ignore-working-copy", "--no-graph", "-r", "@", "-T", "empty"]).unwrap();
        assert_eq!(empty(), "true", "not snapshotted yet");

        JjBackend.pre_copy_sync(&repo);

        assert_eq!(empty(), "false");
    }

    #[test]
    fn forget_workspace_forgets_it_and_drops_its_git_worktree_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let Some(repo) = jj_repo(tmp.path()) else { return };
        let ws = tmp.path().join("ws");
        run_jj(&repo, &["workspace", "add", &path_str(&ws), "--name", "ws-gone", "-r", "main"]).unwrap();
        let git_entry = repo.join(".git/worktrees/ws-gone");
        std::fs::create_dir_all(&git_entry).unwrap();

        super::super::forget_removed(&JjBackend, &repo, &ws).unwrap();

        assert!(!workspace_names(&repo).contains("ws-gone"), "{}", workspace_names(&repo));
        assert!(!git_entry.exists());
    }

    #[test]
    fn cleanup_partial_workspace_forgets_it_and_removes_its_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let Some(repo) = jj_repo(tmp.path()) else { return };
        let ws = tmp.path().join("ws");
        run_jj(&repo, &["workspace", "add", &path_str(&ws), "--name", "ws-half", "-r", "main"]).unwrap();
        assert!(workspace_names(&repo).contains("ws-half"));

        JjBackend.cleanup_partial_workspace("ws-half", &repo, &ws);

        assert!(!workspace_names(&repo).contains("ws-half"), "{}", workspace_names(&repo));
        assert!(!ws.exists());
    }

    #[test]
    fn setup_git_worktree_enables_git_commands() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("project");
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();

        Command::new("git")
            .args(["init", "--initial-branch=main", &path_str(&project)])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        Command::new("git")
            .args(["-C", &path_str(&project), "config", "user.email", "t@t.com"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        Command::new("git")
            .args(["-C", &path_str(&project), "config", "user.name", "T"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        std::fs::write(project.join("README"), "hi").unwrap();
        Command::new("git")
            .args(["-C", &path_str(&project), "add", "."])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        Command::new("git")
            .args(["-C", &path_str(&project), "commit", "-m", "init"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();

        let base = run_git_utf8(&project, &["rev-parse", "HEAD"]).unwrap().trim().to_string();
        setup_git_worktree(&project, &ws, "test-ws", &base).unwrap();

        assert!(ws.join(".git").is_file(), ".git file should exist in workspace");

        let log = Command::new("git")
            .args(["-C", &path_str(&ws), "log", "--oneline", "-1"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .unwrap();
        assert!(log.status.success(), "git log should work in workspace");
        let output = String::from_utf8_lossy(&log.stdout);
        assert!(output.contains("init"), "should see the commit");
    }

    /// Regression for the heroku-remote bug: the git worktree HEAD must be the
    /// exact pinned base commit, never a re-resolved `<remote>/<trunk>`. A repo
    /// whose first-listed remote is a stale deploy mirror froze every worktree's
    /// git HEAD ~1000 commits behind jj's real `@`. setup_git_worktree no longer
    /// consults remotes at all; this proves the written HEAD equals `base`.
    #[test]
    fn setup_git_worktree_pins_head_to_base_not_a_remote_ref() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("project");
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();

        Command::new("git")
            .args(["init", "--initial-branch=main", &path_str(&project)])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        git(&project, &["config", "user.email", "t@t.com"]);
        git(&project, &["config", "user.name", "T"]);
        std::fs::write(project.join("README"), "hi").unwrap();
        git(&project, &["add", "."]);
        git(&project, &["commit", "-m", "init"]);

        // A stale "deploy mirror" ref that a buggy remote-guess could pick up.
        git(&project, &["update-ref", "refs/remotes/heroku/master", "HEAD"]);
        std::fs::write(project.join("README"), "real master moved on").unwrap();
        git(&project, &["commit", "-am", "advance real master"]);
        let base = run_git_utf8(&project, &["rev-parse", "HEAD"]).unwrap().trim().to_string();

        setup_git_worktree(&project, &ws, "ws-pin", &base).unwrap();

        let git_dir = run_git_utf8(&project, &["rev-parse", "--absolute-git-dir"]).unwrap();
        let head = std::fs::read_to_string(format!("{}/worktrees/ws-pin/HEAD", git_dir.trim())).unwrap();
        assert_eq!(head.trim(), base, "worktree HEAD must equal the pinned base commit");
    }

    /// Colocated jj repo with an origin remote (so `trunk()` resolves) and a
    /// named workspace branched from master. Returns (repo, workspace) dirs.
    fn setup_ws(tmp: &std::path::Path, ws_id: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let repo = tmp.join("repo");
        let origin = tmp.join("origin.git");
        let ws = tmp.join(format!("ws-{ws_id}"));
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "--initial-branch=master"]);
        git(&repo, &["config", "user.email", "t@t.com"]);
        git(&repo, &["config", "user.name", "T"]);
        std::fs::write(repo.join("app.rb"), "v1").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "init"]);
        Command::new("git")
            .args(["clone", "--bare", &path_str(&repo), &path_str(&origin)])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        git(&repo, &["remote", "add", "origin", &path_str(&origin)]);
        git(&repo, &["push", "origin", "master"]);
        run_jj(&repo, &["git", "init", "--colocate"]).unwrap();
        run_jj(&repo, &["bookmark", "track", "master@origin"]).unwrap();
        run_jj(&repo, &["workspace", "add", &path_str(&ws), "--name", ws_id, "-r", "master"]).unwrap();
        (repo, ws)
    }

    /// Regression for the deploy-mirror bug: a mirror remote (heroku) whose
    /// `main` was pushed *after* origin's `master` must not be chosen as trunk.
    /// The old fallback ranked `remote_bookmarks("master") | ("main")` across
    /// all remotes by commit timestamp, so the newer mirror `main` won. Here we
    /// disable jj's `trunk()` alias to force the fallback path (a repo where jj
    /// can't derive trunk from origin) and assert origin still wins over the
    /// newer mirror.
    #[test]
    fn detect_trunk_prefers_origin_over_newer_deploy_mirror() {
        if !vcs_runner::jj_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (repo, _ws) = setup_ws(tmp.path(), "wtrunk");

        // A deploy mirror with a `main` bookmark advanced past origin's master.
        let heroku = tmp.path().join("heroku.git");
        Command::new("git")
            .args(["init", "--bare", "--initial-branch=main", &path_str(&heroku)])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        git(&repo, &["checkout", "-b", "main"]);
        std::fs::write(repo.join("app.rb"), "mirror is newer").unwrap();
        git(&repo, &["commit", "-am", "newer on mirror main"]);
        git(&repo, &["remote", "add", "heroku", &path_str(&heroku)]);
        git(&repo, &["push", "heroku", "main"]);
        git(&repo, &["checkout", "master"]);
        // Make jj learn the mirror bookmark, then force the fallback path by
        // stubbing out `trunk()` (origin's default branch is undiscoverable).
        run_jj(&repo, &["git", "fetch", "--remote", "heroku"]).unwrap();
        run_jj(&repo, &["config", "set", "--repo", r#"revset-aliases."trunk()""#, "none()"]).unwrap();

        let trunk = JjBackend.detect_trunk(&repo).unwrap();
        assert_eq!(trunk, "master", "must pick origin's master, not the newer heroku main, got {trunk:?}");
    }

    /// The pinned base commit id (master) the workspaces in these tests branch
    /// from — the value `create_workspace` returns in production.
    fn jj_base(repo: &Path) -> String {
        run_jj_utf8(
            repo,
            &["log", "--ignore-working-copy", "--no-graph", "-r", "master", "-T", "commit_id", "--limit", "1"],
        )
        .unwrap()
        .trim()
        .to_string()
    }

    #[test]
    fn inspect_workspace_detects_committed_work() {
        if !vcs_runner::jj_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (repo, ws) = setup_ws(tmp.path(), "wsa");
        let base = jj_base(&repo);
        std::fs::write(ws.join("app.rb"), "agent change").unwrap();
        run_jj(&ws, &["commit", "-m", "implement feature"]).unwrap();

        let facts = JjBackend.inspect_workspace("wsa", Some(&base), &repo, &ws).unwrap();
        let eval = crate::save_prompt::evaluate_workspace(&facts, |_| false);
        assert!(
            eval.unsaved_commits.iter().any(|c| c.summary == "implement feature"),
            "should detect committed work, got {eval:?}"
        );
    }

    /// save_work must bookmark the committed stack tip, not the empty ws@ that
    /// a commit leaves behind — otherwise the bookmark would capture nothing.
    #[test]
    fn save_work_bookmarks_committed_stack_tip() {
        if !vcs_runner::jj_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (repo, ws) = setup_ws(tmp.path(), "wsb");
        let base = jj_base(&repo);
        std::fs::write(ws.join("app.rb"), "agent change").unwrap();
        run_jj(&ws, &["commit", "-m", "implement feature"]).unwrap();

        JjBackend.save_work("wsb", Some(&base), &repo, &ws, false).unwrap();

        let out = run_jj_utf8(
            &repo,
            &[
                "log",
                "--ignore-working-copy",
                "--no-graph",
                "-r",
                "workon/wsb",
                "-T",
                r#"description.first_line() ++ "|" ++ if(empty, "empty", "nonempty")"#,
            ],
        )
        .unwrap();
        assert!(out.contains("implement feature"), "bookmark should sit on the work commit, got {out}");
        assert!(out.contains("nonempty"), "bookmark target must be non-empty, got {out}");
    }

    /// The "finish, bookmark, leave" flow must stay silent — bookmarked work is
    /// findable, so it should not trigger the save prompt.
    #[test]
    fn inspect_workspace_clean_for_bookmarked_work() {
        if !vcs_runner::jj_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (repo, ws) = setup_ws(tmp.path(), "wse");
        let base = jj_base(&repo);
        std::fs::write(ws.join("app.rb"), "agent change").unwrap();
        run_jj(&ws, &["commit", "-m", "finish the PR"]).unwrap();
        run_jj(&ws, &["bookmark", "set", "my-feature", "-r", "@-"]).unwrap();

        let facts = JjBackend.inspect_workspace("wse", Some(&base), &repo, &ws).unwrap();
        let eval = crate::save_prompt::evaluate_workspace(&facts, |_| false);
        assert!(eval.is_clean(), "bookmarked work is already saved and must not prompt: {eval:?}");
    }

    #[test]
    fn inspect_workspace_without_or_with_bogus_base_checks_current_commit() {
        if !vcs_runner::jj_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (repo, ws) = setup_ws(tmp.path(), "wsnobase");

        // Clean current commit with no base -> clean.
        let clean = JjBackend.inspect_workspace("wsnobase", None, &repo, &ws).unwrap();
        assert!(crate::save_prompt::evaluate_workspace(&clean, |_| false).is_clean());

        // Bogus/nonexistent base falls back to checking the workspace's own commit.
        std::fs::write(ws.join("app.rb"), "edited").unwrap();
        JjBackend.record_working_copy(&ws).unwrap();
        for base in [None, Some("not-a-hex-revset)("), Some("deadbeefdeadbeef")] {
            let dirty = JjBackend.inspect_workspace("wsnobase", base, &repo, &ws).unwrap();
            let eval = crate::save_prompt::evaluate_workspace(&dirty, |_| false);
            assert!(!eval.is_clean(), "base={base:?}: {eval:?}");
            assert!(eval.changed_paths.contains(&"app.rb".to_string()));
        }

        // Bookmarked working copy is clean even without base.
        run_jj(&ws, &["bookmark", "set", "kept", "-r", "@"]).unwrap();
        let bookmarked = JjBackend.inspect_workspace("wsnobase", None, &repo, &ws).unwrap();
        assert!(crate::save_prompt::evaluate_workspace(&bookmarked, |_| false).is_clean());
    }

    /// The base-pinning fix: a long session can outlive a fetch that advances
    /// trunk. Teardown must diff against the pinned branch point, not the moved
    /// trunk — otherwise unrelated upstream commits surface as the workspace's
    /// own "changed" files (the "14 phantom files, only test.txt changed" bug).
    #[test]
    fn inspect_workspace_uses_pinned_base_not_moved_trunk() {
        if !vcs_runner::jj_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (repo, _other) = setup_ws(tmp.path(), "wsother");
        let ws = tmp.path().join("ws-pin");
        let base = JjBackend.create_workspace(&repo, &ws, "wspin", "master").unwrap();

        // Trunk advances in the main repo, as a mid-session fetch would.
        std::fs::write(repo.join("upstream.rb"), "upstream change").unwrap();
        run_jj(&repo, &["commit", "-m", "upstream work"]).unwrap();
        run_jj(&repo, &["bookmark", "set", "master", "-r", "@-"]).unwrap();
        let moved_trunk = jj_base(&repo);
        assert_ne!(base, moved_trunk, "precondition: trunk moved off the branch point");

        // The workspace does its own, unrelated work. The repo op above left this
        // workspace's copy stale — refresh it, just as the teardown path does.
        run_jj(&ws, &["workspace", "update-stale"]).unwrap();
        std::fs::write(ws.join("app.rb"), "agent change").unwrap();
        run_jj(&ws, &["commit", "-m", "agent work"]).unwrap();

        let pinned = JjBackend.inspect_workspace("wspin", Some(&base), &repo, &ws).unwrap();
        assert_eq!(pinned.unbranched_commits.iter().filter(|c| !c.can_leave_out_if_generated_only).count(), 1);
        assert!(pinned.unbranched_commits.iter().any(|c| c.summary == "agent work"), "{pinned:?}");

        // Sanity: re-resolving the now-moved trunk would not see `agent work` as a descendant of moved_trunk,
        // or would misclassify the base relation.
        let _ = moved_trunk;
    }

    /// jj 0.46 builds a git worktree of its own for a new workspace in a colocated repo, under the
    /// workspace directory's name. workon makes one under the workspace id, so without
    /// `git.colocate=false` the same directory is registered twice. Exactly one worktree must
    /// exist, detached at the base, as on 0.45.
    #[test]
    fn create_workspace_registers_one_git_worktree_pinned_at_the_base() {
        if !vcs_runner::jj_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "--initial-branch=main"]);
        git(&repo, &["config", "user.email", "t@t.com"]);
        git(&repo, &["config", "user.name", "T"]);
        std::fs::write(repo.join("README"), "hi").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "init"]);
        run_jj(&repo, &["git", "init", "--colocate"]).unwrap();

        let ws = tmp.path().join("ws-head");
        let base = JjBackend.create_workspace(&repo, &ws, "wshead", "main").unwrap();

        let listing = run_git_utf8(&repo, &["worktree", "list", "--porcelain"]).unwrap();
        let worktrees = listing.lines().filter(|l| l.starts_with("worktree ")).count();
        assert_eq!(worktrees, 2, "the repo and one workspace, got:\n{listing}");
        let head = run_git_utf8(&ws, &["rev-parse", "HEAD"]).unwrap();
        assert_eq!(head.trim(), base, "git HEAD must be pinned at the base");
    }

    /// A repo with no commits has no `main` to branch from. create_workspace must
    /// fail with an actionable hint (not jj's bare "Revision doesn't exist") and
    /// leave no half-created workspace behind.
    #[test]
    fn create_workspace_errors_helpfully_without_commits() {
        if !vcs_runner::jj_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("empty");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "--initial-branch=main"]);
        run_jj(&repo, &["git", "init", "--colocate"]).unwrap();

        let ws = tmp.path().join("ws-empty");
        let err = JjBackend.create_workspace(&repo, &ws, "wsempty", "main").unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("no commits"), "expected a no-commits hint, got: {msg}");
        assert!(!ws.exists(), "no workspace dir should be left behind, got one at {ws:?}");
    }

    /// Colocated jj repo with a few operations, so there's an older op to fork
    /// the log at when simulating a concurrent writer.
    fn setup_colocated(tmp: &Path) -> std::path::PathBuf {
        let repo = tmp.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "--initial-branch=main"]);
        git(&repo, &["config", "user.email", "t@t.com"]);
        git(&repo, &["config", "user.name", "T"]);
        std::fs::write(repo.join("f.txt"), "a").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "init"]);
        run_jj(&repo, &["git", "init", "--colocate"]).unwrap();
        run_jj(&repo, &["describe", "-m", "A"]).unwrap();
        run_jj(&repo, &["new", "-m", "B"]).unwrap();
        repo
    }

    /// Fork the operation log at an older op and let jj auto-reconcile the two
    /// heads — the exact sequence a second jj process racing us produces, and
    /// what leaves a persistent divergent change behind.
    fn force_op_divergence(repo: &Path) {
        let ops = run_jj_utf8(repo, &["op", "log", "--no-graph", "-T", "id ++ \"\\n\""]).unwrap();
        let earlier = ops.lines().nth(2).expect("an older op to fork at").to_string();
        run_jj(repo, &["--at-operation", &earlier, "describe", "-m", "FORKED"]).unwrap();
        let _ = run_jj(repo, &["status"]); // triggers the auto-reconcile
    }

    /// `jj_divergent_change_ids` is the repo-wide half of `workspace_status`.
    /// Its load-bearing property is that
    /// the read is working-copy-agnostic: it must detect a reconciled op-log
    /// fork AND never snapshot the user's in-progress edits (which would move
    /// `@` under them). Pinning both against real jj means a dependency
    /// regression — e.g. the pre-0.15 helper that shelled out without
    /// `--ignore-working-copy` — can't silently reintroduce the snapshot.
    #[test]
    fn divergence_read_detects_fork_without_snapshotting_wip() {
        if !vcs_runner::jj_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let repo = setup_colocated(tmp.path());

        assert!(vcs_runner::jj_divergent_change_ids(&repo).unwrap().is_empty(), "a clean repo reports no divergence");

        force_op_divergence(&repo);
        assert!(
            !vcs_runner::jj_divergent_change_ids(&repo).unwrap().is_empty(),
            "a reconciled op-log fork must surface as divergent"
        );

        // Dirty the working copy, then read `@` (itself working-copy-agnostic so
        // the read doesn't snapshot) before and after the divergence check.
        std::fs::write(repo.join("f.txt"), "uncommitted WIP").unwrap();
        let at = || {
            run_jj_utf8(
                &repo,
                &["log", "--ignore-working-copy", "--no-graph", "-r", "@", "-T", "commit_id", "--limit", "1"],
            )
            .unwrap()
            .trim()
            .to_string()
        };
        let before = at();
        let _ = vcs_runner::jj_divergent_change_ids(&repo);
        assert_eq!(before, at(), "the divergence read must not snapshot the working copy (@ must not move)");
    }

    fn git_head(dir: &Path) -> String {
        let dot_git = std::fs::read_to_string(dir.join(".git")).unwrap_or_default();
        let head = run_git_utf8(dir, &["rev-parse", "HEAD"])
            .unwrap_or_else(|err| panic!("git rev-parse HEAD in {} failed: {err}\n.git is {dot_git}", dir.display()));
        head.trim().to_string()
    }

    /// The admin directory named in `ws/.git` is `<repo>/.git/worktrees/<id>`, the
    /// common git directory's own worktree list.
    fn assert_link_uses_common_git_dir(repo: &Path, ws: &Path, ws_id: &str) {
        let common = run_git_utf8(repo, &["rev-parse", "--path-format=absolute", "--git-common-dir"]).unwrap();
        let expected = Path::new(common.trim()).join("worktrees").join(ws_id);
        let gitfile = std::fs::read_to_string(ws.join(".git")).unwrap_or_default();
        let gitdir = gitfile.trim().strip_prefix("gitdir: ").unwrap_or("");
        let got = std::fs::canonicalize(gitdir).unwrap_or_else(|_| PathBuf::from(gitdir));
        let want = std::fs::canonicalize(&expected).unwrap_or(expected);
        assert_eq!(got, want, "git link must use the common git dir, got {gitfile}");
    }

    /// A workspace made from the main checkout, then one from inside that, then
    /// one more. `git rev-parse HEAD` works in each and names the base commit.
    #[test]
    fn git_rev_parse_head_names_the_base_in_nested_workspaces() {
        if !vcs_runner::jj_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let Some(repo) = jj_repo(tmp.path()) else { return };
        let base = run_git_utf8(&repo, &["rev-parse", "HEAD"]).unwrap().trim().to_string();

        let mut parent = repo.clone();
        for id in ["level-one", "level-two", "level-three"] {
            let ws = tmp.path().join(id);
            let created = JjBackend.create_workspace(&parent, &ws, id, "main").unwrap();
            assert_eq!(created, base, "{id} branched from the base");
            assert_eq!(git_head(&ws), base, "{id}");
            assert_link_uses_common_git_dir(&repo, &ws, id);
            parent = ws;
        }
    }

    /// The parent is a git worktree, not the main checkout and not a jj workspace.
    #[test]
    fn git_rev_parse_head_names_the_base_when_the_parent_is_a_git_worktree() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "--initial-branch=main"]);
        git(&repo, &["config", "user.email", "t@t.com"]);
        git(&repo, &["config", "user.name", "T"]);
        std::fs::write(repo.join("README"), "hi").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "init"]);
        let base = run_git_utf8(&repo, &["rev-parse", "HEAD"]).unwrap().trim().to_string();

        let parent = tmp.path().join("parent");
        run_git(&repo, &["worktree", "add", "--detach", &path_str(&parent), "HEAD"]).unwrap();
        let child = tmp.path().join("child");
        std::fs::create_dir_all(&child).unwrap();
        setup_git_worktree(&parent, &child, "child-ws", &base).unwrap();

        assert_eq!(git_head(&child), base);
        assert_link_uses_common_git_dir(&repo, &child, "child-ws");
    }

    /// `workon destroy` drops the inner workspace's git link, then the outer one's.
    /// A workspace whose `.git` still names the old missing nested folder is
    /// forgotten too.
    #[test]
    fn forgetting_nested_workspaces_removes_both_git_links_and_a_dead_link() {
        if !vcs_runner::jj_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let Some(repo) = jj_repo(tmp.path()) else { return };
        let base = run_git_utf8(&repo, &["rev-parse", "HEAD"]).unwrap().trim().to_string();
        let outer = tmp.path().join("outer");
        let inner = tmp.path().join("inner");
        JjBackend.create_workspace(&repo, &outer, "outer-ws", "main").unwrap();
        JjBackend.create_workspace(&outer, &inner, "inner-ws", "main").unwrap();
        assert_eq!(git_head(&outer), base);
        assert_eq!(git_head(&inner), base);

        let common = run_git_utf8(&repo, &["rev-parse", "--path-format=absolute", "--git-common-dir"]).unwrap();
        let link = |id: &str| PathBuf::from(common.trim()).join("worktrees").join(id);
        assert!(link("inner-ws").is_dir());
        assert!(link("outer-ws").is_dir());

        super::super::forget_removed(&JjBackend, &repo, &inner).unwrap();
        assert!(!link("inner-ws").exists(), "the inner git link is removed");
        assert!(link("outer-ws").is_dir(), "the outer git link stays until that workspace is destroyed");
        assert_eq!(git_head(&outer), base);

        super::super::forget_removed(&JjBackend, &repo, &outer).unwrap();
        assert!(!link("outer-ws").exists(), "the outer git link is removed");

        let dead = tmp.path().join("dead");
        JjBackend.create_workspace(&repo, &dead, "dead-ws", "main").unwrap();
        let bogus = link("missing-parent").join("worktrees").join("dead-ws");
        assert!(!bogus.exists(), "the old nested folder was never created");
        std::fs::write(dead.join(".git"), format!("gitdir: {}\n", bogus.display())).unwrap();
        let _ = std::fs::remove_dir_all(link("dead-ws"));
        assert_eq!(crate::discover::project_of(&dead).unwrap(), std::fs::canonicalize(&repo).unwrap());
        super::super::forget_removed(&JjBackend, &repo, &dead).unwrap();
        assert!(!workspace_names(&repo).contains("dead-ws"), "{}", workspace_names(&repo));
        assert!(!link("dead-ws").exists());
        assert!(!bogus.exists());
    }

    /// The link is checked after it is written. When git cannot use it, the
    /// workspace is not left with a `.git` file pointing nowhere.
    #[test]
    fn a_broken_git_link_is_not_left_behind() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "--initial-branch=main"]);
        git(&repo, &["config", "user.email", "t@t.com"]);
        git(&repo, &["config", "user.name", "T"]);
        std::fs::write(repo.join("README"), "hi").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "init"]);

        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let err = setup_git_worktree(&repo, &ws, "broken-ws", "not-a-commit").unwrap_err();
        assert!(!ws.join(".git").exists(), "a dead .git file is removed");
        let common = run_git_utf8(&repo, &["rev-parse", "--path-format=absolute", "--git-common-dir"]).unwrap();
        assert!(!PathBuf::from(common.trim()).join("worktrees").join("broken-ws").exists());
        let line = err.to_string();
        assert_eq!(line.lines().count(), 1, "{line:?}");
        assert!(line.starts_with("git does not work in this workspace"), "{line}");

        let plain = tmp.path().join("plain");
        let nowhere = tmp.path().join("nowhere");
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::create_dir_all(&nowhere).unwrap();
        let missed = setup_git_worktree(&plain, &nowhere, "nope", "not-a-commit").unwrap_err();
        assert!(!nowhere.join(".git").exists(), "a link that cannot be made leaves no .git file");
        let missed = missed.to_string();
        assert_eq!(missed.lines().count(), 1, "{missed:?}");
        assert!(missed.starts_with("git does not work in this workspace"), "{missed}");
    }

    /// `stranded_work` returns only recovery commits created by a divergent op
    /// reconciliation for *this* workspace, not ordinary orphans or another workspace's
    /// recovery commits, and stops reporting a commit once `save_stranded` bookmarks it.
    #[test]
    fn stranded_work_scopes_stale_recovery_commits_to_their_own_workspace() {
        let tmp = tempfile::tempdir().unwrap();
        let Some(repo) = jj_repo(tmp.path()) else { return };

        // Workspace B creates an ordinary orphan commit (not from update-stale).
        let ws_b = tmp.path().join("ws-b");
        run_jj(&repo, &["workspace", "add", &path_str(&ws_b), "--name", "ws-b", "-r", "main"]).unwrap();
        std::fs::write(ws_b.join("orphan.txt"), "b orphan\n").unwrap();
        run_jj(&ws_b, &["describe", "-m", "b orphan"]).unwrap();

        // Workspace A becomes stale and recovers an edit into a recovery commit,
        // creating a merge op in the op log while ws-b@ stays put on its commit.
        let ws_a = tmp.path().join("ws-a");
        run_jj(&repo, &["workspace", "add", &path_str(&ws_a), "--name", "ws-a", "-r", "main"]).unwrap();
        let op_before =
            run_jj_utf8(&repo, &["op", "log", "--ignore-working-copy", "--no-graph", "-n1", "-T", "self.id()"])
                .unwrap();
        std::fs::write(ws_a.join("before.txt"), "before\n").unwrap();
        run_jj(&ws_a, &["status"]).unwrap();
        run_jj(&repo, &["op", "restore", op_before.trim()]).unwrap();
        std::fs::write(ws_a.join("stale.txt"), "from stale\n").unwrap();

        JjBackend.record_working_copy(&ws_a).unwrap();

        // Move ws-b off its commit so `b orphan` becomes an orphan in `all()` while
        // having been `ws-b@` at both parents of ws-a's merge op (not diverged).
        run_jj(&ws_b, &["new", "main"]).unwrap();

        // Workspace C created *after* the merge op (so ws-c@ was absent at its parents).
        let ws_c = tmp.path().join("ws-c");
        run_jj(&repo, &["workspace", "add", &path_str(&ws_c), "--name", "ws-c", "-r", "main"]).unwrap();

        let a_stranded = JjBackend.stranded_work("ws-a", None, &repo, &ws_a).unwrap();
        assert_eq!(a_stranded.len(), 1, "ws-a should find its recovery commit: {a_stranded:?}");
        assert!(
            JjBackend.stranded_work("ws-b", None, &repo, &ws_b).unwrap().is_empty(),
            "ws-b must not claim its ordinary orphan or ws-a's recovery commit"
        );
        assert!(
            JjBackend.stranded_work("ws-c", None, &repo, &ws_c).unwrap().is_empty(),
            "ws-c did not exist at the merge op and has no recovery commit"
        );

        let notice = JjBackend.save_stranded(&repo, "ws-a", &a_stranded[0].id).unwrap();
        let expected_bm = format!("workon/ws-a-{}", a_stranded[0].id);
        assert!(notice.contains(&expected_bm), "{notice}");
        assert!(
            JjBackend.stranded_work("ws-a", None, &repo, &ws_a).unwrap().is_empty(),
            "once bookmarked, the recovery commit is no longer stranded"
        );
        let saved = run_jj_utf8(&repo, &["file", "show", "stale.txt", "-r", &expected_bm]).unwrap();
        assert_eq!(saved, "from stale");
    }

    /// An empty `@` that inherits a conflict from a bookmarked merge is clean, while
    /// a partial resolution in `@` is still reported as unsaved work.
    #[test]
    fn inspect_workspace_treats_empty_inherited_conflict_as_clean_and_partial_resolution_as_unsaved() {
        let tmp = tempfile::tempdir().unwrap();
        let Some(repo) = jj_repo(tmp.path()) else { return };
        let base = run_jj_utf8(&repo, &["log", "--ignore-working-copy", "--no-graph", "-r", "main", "-T", "commit_id"])
            .unwrap()
            .trim()
            .to_string();

        run_jj(&repo, &["new", "main", "-m", "side-a"]).unwrap();
        std::fs::write(repo.join("README"), "side-a\n").unwrap();
        run_jj(&repo, &["bookmark", "set", "side-a", "-r", "@"]).unwrap();
        run_jj(&repo, &["new", "main", "-m", "side-b"]).unwrap();
        std::fs::write(repo.join("README"), "side-b\n").unwrap();
        run_jj(&repo, &["bookmark", "set", "side-b", "-r", "@"]).unwrap();

        let ws = tmp.path().join("ws-conf");
        run_jj(&repo, &["workspace", "add", &path_str(&ws), "--name", "ws-conf", "-r", "main"]).unwrap();
        run_jj(&ws, &["new", "side-a", "side-b"]).unwrap();
        run_jj(&ws, &["bookmark", "set", "workon/ws-conf", "-r", "@"]).unwrap();
        run_jj(&ws, &["new"]).unwrap();

        let clean_facts = JjBackend.inspect_workspace("ws-conf", Some(&base), &repo, &ws).unwrap();
        let clean_eval = crate::save_prompt::evaluate_workspace(&clean_facts, |_| false);
        assert!(clean_eval.is_clean(), "empty inherited conflict should be clean: {clean_eval:?}");

        std::fs::write(ws.join("README"), "resolved\n").unwrap();
        JjBackend.record_working_copy(&ws).unwrap();
        let dirty_facts = JjBackend.inspect_workspace("ws-conf", Some(&base), &repo, &ws).unwrap();
        let dirty_eval = crate::save_prompt::evaluate_workspace(&dirty_facts, |_| false);
        assert!(!dirty_eval.is_clean(), "partial/full resolution must be unsaved: {dirty_eval:?}");
        assert!(dirty_eval.changed_paths.contains(&"README".to_string()));
    }
}
