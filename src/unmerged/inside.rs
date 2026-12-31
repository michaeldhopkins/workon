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

/// What loopback is called in the hosts files of macOS and the common Linux systems.
const LOOPBACK: &[&str] = &[
    "localhost",
    "localhost.localdomain",
    "localhost4",
    "localhost4.localdomain4",
    "localhost6",
    "localhost6.localdomain6",
    "ip6-localhost",
    "ip6-loopback",
];

#[cfg(unix)]
fn hostname() -> Option<String> {
    let mut buffer = [0u8; 256];
    // SAFETY: the buffer is writable for the length given.
    let failed = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
    let name = std::ffi::CStr::from_bytes_until_nul(&buffer).ok()?.to_str().ok()?;
    (failed == 0 && !name.is_empty()).then(|| name.to_string())
}

#[cfg(not(unix))]
fn hostname() -> Option<String> {
    std::env::var("COMPUTERNAME").ok().filter(|name| !name.is_empty())
}

/// Whether `host` names this machine, whose hostname is `own`, or cannot be told not to. An
/// SSH alias, or a name only the machine's own lookups turn into this one, is not seen.
fn is_this_machine(host: &str, own: Option<&str>) -> bool {
    let plain = |name: &str| {
        let name = name.trim_end_matches('.').to_ascii_lowercase();
        name.strip_suffix(".local").map(str::to_string).unwrap_or(name)
    };
    let Some(own) = own else { return true };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    // A number not written the usual way still reaches what it spells.
    let numbers = host.bytes().all(|byte| byte.is_ascii_digit() || byte == b'.');
    match host.parse::<IpAddr>() {
        Ok(address) => address.to_canonical().is_loopback() || address.is_unspecified(),
        Err(_) => {
            numbers
                || LOOPBACK.contains(&host.as_str())
                || host.ends_with(".localhost")
                || host.contains('%')
                || plain(&host) == plain(own)
        }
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
    let own = hostname();
    address.is_some_and(|address| !is_this_machine(host_of(address), own.as_deref()))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_name_of_this_machine_is_known() {
        let here = LOOPBACK.iter().copied().chain(["Studio", "studio.local", "STUDIO.LOCAL.", "a.localhost", "127.1"]);
        for name in here {
            assert!(is_this_machine(name, Some("Studio.local")), "{name}");
            assert!(is_this_machine(name, Some("studio")), "{name}");
        }
        assert!(!is_this_machine("example.com", Some("studio")));
        assert!(is_this_machine("example.com", None), "not knowing this machine's name");
        let own = hostname().expect("a hostname");
        assert!(!is_network(&format!("ssh://me@{own}/r")), "{own}");
    }

    #[test]
    fn only_an_address_on_another_machine_is_elsewhere() {
        for url in ["https://example.com/r", "git@example.com:r.git", "ssh://[2001:db8::1]:22/r"] {
            assert!(is_network(url), "{url}");
        }
        let here = [
            "/tmp/r",
            "../r",
            "file:///tmp/r",
            "file://example.com/r",
            "helper::/tmp/r",
            "ext::sh -c x",
            "https://%6cocalhost/r",
            "git@%31:r",
            "ssh://ip6-localhost/r",
            "localhost.localdomain:r",
        ];
        for url in here {
            assert!(!is_network(url), "{url}");
        }
    }

    #[cfg(unix)]
    fn git(dir: &Path, args: &[&str]) {
        let settings = ["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "maintenance.auto=false"];
        let mut command = std::process::Command::new("git");
        command.args(settings).args(args).current_dir(dir).env("GIT_CONFIG_NOSYSTEM", "1");
        assert!(command.output().unwrap().status.success(), "git {args:?}");
    }

    /// Git's own entry for a worktree holds `gitdir`, `commondir` and `HEAD`. Whatever is
    /// left of one, or wrong with it, the repository that holds it is kept.
    #[cfg(unix)]
    #[test]
    fn a_repository_with_any_worktree_entry_is_kept() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let repository = tmp.path();
        git(repository, &["init", "-q", "-b", "main"]);
        std::fs::write(repository.join("a"), "a").unwrap();
        git(repository, &["add", "a"]);
        git(repository, &["commit", "-qm", "a"]);
        git(repository, &["remote", "add", "origin", "https://example.invalid/r.git"]);
        git(repository, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        assert!(loses_nothing(repository), "pushed, with no entry");

        type Change = fn(&Path);
        let changes: [(&str, Change); 12] = [
            ("HEAD alone", |entry| std::fs::write(entry.join("HEAD"), "x").unwrap()),
            ("nothing in it", |_| {}),
            ("no gitdir", |entry| std::fs::write(entry.join("commondir"), "../..\n").unwrap()),
            ("no commondir", |entry| std::fs::write(entry.join("gitdir"), "/nowhere/.git\n").unwrap()),
            ("an empty HEAD", |entry| std::fs::write(entry.join("HEAD"), "").unwrap()),
            ("a garbled HEAD", |entry| std::fs::write(entry.join("HEAD"), [0xff, 0xfe]).unwrap()),
            ("a gitdir to a missing folder", |entry| std::fs::write(entry.join("gitdir"), "/nowhere/.git\n").unwrap()),
            ("a gitdir to a folder that is no worktree", |entry| std::fs::write(entry.join("gitdir"), "/\n").unwrap()),
            ("a gitdir to itself", |entry| std::fs::write(entry.join("gitdir"), "gitdir\n").unwrap()),
            ("locked", |entry| std::fs::write(entry.join("locked"), "").unwrap()),
            ("an unreadable file", |entry| {
                std::fs::write(entry.join("HEAD"), "x").unwrap();
                std::fs::set_permissions(entry.join("HEAD"), std::fs::Permissions::from_mode(0o000)).unwrap();
            }),
            ("an unreadable entry", |entry| {
                std::fs::set_permissions(entry, std::fs::Permissions::from_mode(0o000)).unwrap();
            }),
        ];
        let entry = repository.join(".git/worktrees/w");
        for (what, change) in changes {
            std::fs::create_dir_all(&entry).unwrap();
            change(&entry);
            assert!(!loses_nothing(repository), "{what}");
            std::fs::set_permissions(&entry, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::remove_dir_all(&entry).unwrap();
        }
        assert!(loses_nothing(repository), "with the entries gone again");
    }
}
