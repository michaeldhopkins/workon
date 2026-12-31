//! Whether a repository inside a folder holds anything its remote does not. Every doubt is
//! "it does". Its own configuration never gets to run anything: files are compared from a
//! throwaway git directory.

use std::net::IpAddr;
use std::path::Path;

use anyhow::{Context, Result};
use vcs_runner::RunError;

use super::reader::{self, git_text, Sandbox};
use crate::ignored::{Known, Wanted};

pub(crate) fn loses_nothing(repository: &Path) -> bool {
    check(repository).unwrap_or(false)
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

/// What git writes in its own directory. Anything else in one was put there by somebody.
const OWN_FILES: &[&str] =
    &["HEAD", "config", "index", "packed-refs", "FETCH_HEAD", "ORIG_HEAD", "COMMIT_EDITMSG", "shallow"];
/// The last five are asked about on their own.
const OWN_FOLDERS: &[&str] = &["objects", "refs", "logs", "branches", "info", "hooks", "worktrees", "modules", "lfs"];

fn comments_only(path: &Path) -> Result<bool> {
    let text = std::fs::read_to_string(path)?;
    Ok(text.lines().all(|line| line.trim().is_empty() || line.starts_with('#')))
}

/// Whether `git_dir` holds no note or setting of somebody's own.
fn holds_only_gits_own(git_dir: &Path) -> Result<bool> {
    for entry in std::fs::read_dir(git_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { return Ok(false) };
        let kind = entry.file_type()?;
        let known = if kind.is_dir() {
            OWN_FOLDERS.contains(&name)
        } else if name == "description" {
            std::fs::read_to_string(entry.path())?.starts_with("Unnamed repository;")
        } else {
            kind.is_file() && OWN_FILES.contains(&name)
        };
        if !known {
            return Ok(false);
        }
    }
    let info = git_dir.join("info");
    if !info.try_exists()? {
        return Ok(true);
    }
    for entry in std::fs::read_dir(info)? {
        let entry = entry?;
        let known = match entry.file_name().to_str() {
            Some("exclude") => comments_only(&entry.path())?,
            Some("refs") => true,
            _ => false,
        };
        if !known {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether git itself sets `key` in a clone. A branch's description, and any section of a
/// person's own, is kept.
fn is_gits_own_setting(key: &str) -> bool {
    const SECTIONS: &[&str] = &[
        "core.",
        "remote.",
        "user.",
        "extensions.",
        "init.",
        "pull.",
        "push.",
        "fetch.",
        "gc.",
        "maintenance.",
        "submodule.",
        "lfs.",
    ];
    const OF_A_BRANCH: &[&str] = &[".remote", ".merge", ".rebase", ".pushremote", ".vscode-merge-base"];
    SECTIONS.iter().any(|section| key.starts_with(section))
        || (key.starts_with("branch.") && OF_A_BRANCH.iter().any(|end| key.ends_with(end)))
}

/// Whether `host` names this machine, or cannot be told not to. A name that only the
/// machine's own lookups turn into this one is not seen.
fn is_this_machine(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    // A number not written the usual way still reaches what it spells.
    let numbers = host.bytes().all(|byte| byte.is_ascii_digit() || byte == b'.');
    match host.parse::<IpAddr>() {
        Ok(address) => address.to_canonical().is_loopback() || address.is_unspecified(),
        Err(_) => numbers || host == "localhost" || host.ends_with(".localhost") || host.contains('%'),
    }
}

/// The host of `user@host:port/…`, with or without its brackets.
fn host_of(address: &str) -> &str {
    let authority = address.split('/').next().unwrap_or_default();
    let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    match host.strip_prefix('[') {
        Some(bracketed) => bracketed.split(']').next().unwrap_or_default(),
        None => host.split(':').next().unwrap_or_default(),
    }
}

/// A remote on another machine, whose remote-tracking refs are taken at their word.
fn is_network(url: &str) -> bool {
    let address = match url.split_once("://") {
        Some((scheme, address)) => matches!(scheme, "https" | "http" | "ssh" | "git").then_some(address),
        // `helper::path` hands the address to a program, which may read a local folder.
        // Only what is before the first `:` names the host.
        None => url
            .split_once(':')
            .filter(|(host, rest)| host.len() > 1 && !host.contains('/') && !rest.starts_with(':'))
            .map(|(host, _)| host),
    };
    address.is_some_and(|address| !is_this_machine(host_of(address)))
}

fn check(repository: &Path) -> Result<bool> {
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
    if !holds_only_gits_own(&git_dir)? {
        return Ok(false);
    }
    let named = git_dir.to_str().context("the path is not utf-8")?;
    let base = ["--git-dir", named, "-c", "core.fsmonitor=false"];
    let with = |args: &[&'static str]| [&base[..], args].concat();
    let git = |args: &[&'static str]| git_text(repository, &with(args));

    if !says_none(repository, &with(&["config", "--local", "--get", "core.worktree"]))? {
        return Ok(false);
    }
    if !git(&["config", "--local", "--name-only", "--list"])?.lines().all(is_gits_own_setting) {
        return Ok(false);
    }
    // Only the repository's own remotes left the tracking refs it has.
    let mut elsewhere = Vec::new();
    let named = git(&["config", "--local", "--get-regexp", r"^remote\..*\.url$"])?;
    for line in named.lines() {
        let key = line.split(' ').next().unwrap_or_default();
        let name = key.trim_start_matches("remote.").trim_end_matches(".url");
        elsewhere.push(format!("refs/remotes/{name}/"));
    }
    // Only another machine counts: a folder here may be the next one removed. Each address as
    // git would use it, `insteadOf` and `pushInsteadOf` applied.
    let remotes = git(&["remote", "-v"])?;
    let refs = git(&["for-each-ref", "--format=%(refname) %(objecttype) %(objectname)"])?;
    let refs: Vec<(&str, &str, &str)> = refs
        .lines()
        .filter_map(|line| {
            let mut parts = line.split(' ');
            Some((parts.next()?, parts.next()?, parts.next()?))
        })
        .collect();
    for line in remotes.lines() {
        let (_, rest) = line.split_once('\t').context("an unreadable remote")?;
        let (url, _) = rest.rsplit_once(" (").context("an unreadable remote")?;
        if !is_network(url) {
            return Ok(false);
        }
    }
    // A tracking ref left by a remote that is no longer named says nothing about where it was.
    let stale = |found: &str| found.starts_with("refs/remotes/") && !elsewhere.iter().any(|of| found.starts_with(of));
    if refs.iter().any(|(found, _, _)| stale(found)) {
        return Ok(false);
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
    let lost = crate::ignored::lost(repository, &found.ignored, Known::Nothing, Wanted::First)?;
    Ok(lost.is_empty())
}
