//! Whether a repository inside a folder holds anything its remote does not. Every doubt is
//! "it does". Its own configuration never gets to run anything: files are compared from a
//! throwaway git directory.

use std::path::Path;

use anyhow::{Context, Result};
use vcs_runner::RunError;

use super::reader::{self, git_text, Sandbox};

pub(crate) fn loses_nothing(root: &Path, repository: &Path) -> bool {
    check(root, repository).unwrap_or(false)
}

fn holds_files(dir: &Path, except: &str) -> Result<bool> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err.into()),
    };
    for entry in entries {
        if !entry?.file_name().to_string_lossy().ends_with(except) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether a command that answers "none" by exiting 1 answered so.
fn says_none(dir: &Path, args: &[&str]) -> Result<bool> {
    match reader::run(reader::git(dir, args), reader::LIMIT) {
        Ok(_) => Ok(false),
        Err(RunError::NonZeroExit { status, .. }) if status.code() == Some(1) => Ok(true),
        Err(err) => Err(reader::failed(err)),
    }
}

/// A remote on another machine, whose remote-tracking refs are taken at their word.
fn is_network(url: &str) -> bool {
    match url.split_once("://") {
        Some((scheme, _)) => matches!(scheme, "https" | "http" | "ssh" | "git"),
        None => url.split_once(':').is_some_and(|(host, _)| host.len() > 1 && !host.contains('/')),
    }
}

fn check(root: &Path, repository: &Path) -> Result<bool> {
    let dot = repository.join(".git");
    let bare = !dot.exists();
    let git_dir = if bare { repository.to_path_buf() } else { dot };
    if repository.join(".jj").exists() || !std::fs::symlink_metadata(&git_dir)?.is_dir() {
        return Ok(false);
    }
    for held in ["worktrees", "modules", "lfs"] {
        if holds_files(&git_dir.join(held), "/")? {
            return Ok(false);
        }
    }
    if holds_files(&git_dir.join("hooks"), ".sample")? {
        return Ok(false);
    }
    let named = git_dir.to_str().context("the path is not utf-8")?;
    let base = ["--git-dir", named, "-c", "core.fsmonitor=false"];
    let with = |args: &[&'static str]| [&base[..], args].concat();
    let git = |args: &[&'static str]| git_text(repository, &with(args));

    if !says_none(repository, &with(&["config", "--local", "--get", "core.worktree"]))? {
        return Ok(false);
    }
    let remotes = git(&["config", "--local", "--get-regexp", r"^remote\..*\.url$"])?;
    let refs = git(&["for-each-ref", "--format=%(refname) %(objecttype) %(objectname)"])?;
    let refs: Vec<(&str, &str, &str)> = refs
        .lines()
        .filter_map(|line| {
            let mut parts = line.split(' ');
            Some((parts.next()?, parts.next()?, parts.next()?))
        })
        .collect();
    for line in remotes.lines() {
        let (key, url) = line.split_once(' ').context("an unreadable remote")?;
        if is_network(url) {
            continue;
        }
        let there = std::fs::canonicalize(repository.join(url.strip_prefix("file://").unwrap_or(url)))?;
        if there.starts_with(std::fs::canonicalize(root)?) {
            return Ok(false);
        }
        let name = key.trim_start_matches("remote.").trim_end_matches(".url");
        let prefix = format!("refs/remotes/{name}/");
        for (_, _, tip) in refs.iter().filter(|(found, _, _)| found.starts_with(&prefix)) {
            if git_text(&there, &["for-each-ref", "--contains", tip])?.is_empty() {
                return Ok(false);
            }
        }
    }
    let branch_is_remote = |branch: &str| {
        refs.iter().any(|(name, _, _)| {
            name.strip_prefix("refs/remotes/").and_then(|rest| rest.split_once('/')).is_some_and(|(_, b)| b == branch)
        })
    };
    for (name, kind, _) in &refs {
        let known = if let Some(branch) = name.strip_prefix("refs/heads/") {
            branch_is_remote(branch)
        } else {
            // An annotated tag holds words of its own, and nothing here shows it was pushed.
            name.starts_with("refs/remotes/") || (name.starts_with("refs/tags/") && *kind == "commit")
        };
        if !known {
            return Ok(false);
        }
    }
    if !git(&["rev-list", "--max-count=1", "--all", "--reflog", "--not", "--remotes"])?.is_empty() {
        return Ok(false);
    }
    if bare {
        return Ok(true);
    }

    let head = git(&["rev-parse", "--verify", "HEAD^{commit}"])?.trim().to_string();
    let tree = repository.to_str().context("the path is not utf-8")?;
    let flags = git_text(repository, &[&base[..], &["--work-tree", tree, "ls-files", "-v"]].concat())?;
    // A file marked unchanged or left out of the checkout hides what was done to it.
    if flags.lines().any(|line| line.starts_with(|c: char| c.is_ascii_lowercase() || c == 'S')) {
        return Ok(false);
    }
    let staged = [&base[..], &["diff-index", "--cached", "--quiet", &head, "--"]].concat();
    if reader::run(reader::git(repository, &staged), reader::LIMIT).is_err() {
        return Ok(false);
    }
    let excludes = super::project::excludes_file(&git_dir)?;
    let sandbox = Sandbox::new(&git_dir.join("objects"), Some(&head), Some(&git_dir.join("info/exclude")))?;
    let found = sandbox.status(repository, excludes.as_deref())?;
    if !found.changed.is_empty() {
        return Ok(false);
    }
    Ok(crate::ignored::lost(repository, &found.ignored, None, crate::ignored::Wanted::First)?.is_empty())
}
