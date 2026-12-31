//! Every program `unmerged` runs: bounded in time, and unable to record anything in the
//! repository or the folder.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use tempfile::TempDir;
use vcs_runner::{Cmd, RunError};

use super::history::EMPTY_TREE;
use super::unknown::Unknown;
use crate::vcs::record::{flatten_stderr, one_line_run_error};

/// Longer than any healthy read of one repository or folder; past it the answer is `null`.
pub(super) const LIMIT: Duration = Duration::from_secs(30);

/// Variables that would point git somewhere else, such as those a hook runs with.
const GIT_REDIRECTS: &[&str] = &[
    "GIT_DIR",
    "GIT_COMMON_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_ATTR_SOURCE",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_PARAMETERS",
];

pub(super) fn run(cmd: Cmd, limit: Duration) -> std::result::Result<Vec<u8>, RunError> {
    cmd.timeout(limit).run().map(|out| out.stdout)
}

pub(super) fn failed(err: RunError) -> anyhow::Error {
    match err {
        RunError::Timeout { .. } => Unknown("timeout").into(),
        err => anyhow!("{}", one_line_run_error(&err)),
    }
}

fn text(cmd: Cmd) -> Result<String> {
    String::from_utf8(run(cmd, LIMIT).map_err(failed)?).map_err(|_| anyhow!("output was not utf-8"))
}

fn git_command(dir: &Path) -> Cmd {
    let cmd = Cmd::new("git").in_dir(dir).env("GIT_OPTIONAL_LOCKS", "0");
    GIT_REDIRECTS.iter().fold(cmd, |cmd, name| cmd.env_remove(name))
}

/// git in the project or a folder, with the user's own configuration.
pub(super) fn git(dir: &Path, args: &[&str]) -> Cmd {
    git_command(dir).args(args)
}

pub(super) fn git_text(dir: &Path, args: &[&str]) -> Result<String> {
    text(git(dir, args))
}

/// jj, which never snapshots a working copy from here.
pub(super) fn jj_text(dir: &Path, args: &[&str]) -> Result<String> {
    let cmd = Cmd::new("jj").in_dir(dir).env_remove("JJ_PAGER");
    text(cmd.args(["--ignore-working-copy", "--color=never", "--no-pager"]).args(args))
}

/// A git directory outside the repository that borrows its objects. Merges written and
/// indexes built here are thrown away with it, and the repository's configuration, hooks,
/// merge drivers and attributes are not in it.
pub(super) struct Sandbox {
    dir: TempDir,
}

impl Sandbox {
    pub(super) fn new(objects: &Path, head: Option<&str>, exclude: Option<&Path>) -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        for sub in ["objects/info", "refs", "info"] {
            std::fs::create_dir_all(root.join(sub))?;
        }
        let objects = objects.to_str().ok_or_else(|| anyhow!("the object folder's path is not utf-8"))?;
        std::fs::write(root.join("objects/info/alternates"), format!("{objects}\n"))?;
        std::fs::write(root.join("HEAD"), format!("{}\n", head.unwrap_or("ref: refs/heads/none")))?;
        std::fs::write(root.join("config"), "[core]\n\trepositoryformatversion = 0\n\tbare = true\n")?;
        let mut excluded = match exclude.map(std::fs::read) {
            Some(Ok(bytes)) => bytes,
            Some(Err(err)) if err.kind() != std::io::ErrorKind::NotFound => return Err(err.into()),
            _ => Vec::new(),
        };
        // jj never records its own folder, and only some workspaces carry a `.gitignore` in it.
        excluded.extend_from_slice(b"\n.jj/\n");
        std::fs::write(root.join("info/exclude"), excluded)?;
        Ok(Self { dir })
    }

    fn git(&self, args: &[&str]) -> Cmd {
        git_command(self.dir.path())
            .env("GIT_DIR", self.dir.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            // A `.gitattributes` in the folder could name a merge driver, or turn a
            // changed line ending into no change.
            .env("GIT_ATTR_SOURCE", EMPTY_TREE)
            .args(["-c", "core.attributesFile=/dev/null", "-c", "merge.renames=false"])
            .args(args)
    }

    pub(super) fn git_bytes(&self, args: &[&str], stdin: Option<String>) -> Result<Vec<u8>> {
        let cmd = self.git(args);
        let cmd = match stdin {
            Some(input) => cmd.stdin(input.into_bytes()),
            None => cmd,
        };
        run(cmd, LIMIT).map_err(failed)
    }

    /// The contents of each of `ids` the repository has, by one `git cat-file --batch`.
    pub(super) fn objects<'a>(&self, ids: impl Iterator<Item = &'a [u8]>) -> Result<HashMap<Vec<u8>, Vec<u8>>> {
        let mut lines = String::new();
        for id in ids {
            lines.push_str(std::str::from_utf8(id)?);
            lines.push('\n');
        }
        parse_objects(&self.git_bytes(&["cat-file", "--batch"], Some(lines))?)
    }

    pub(super) fn git_text(&self, args: &[&str], stdin: Option<String>) -> Result<String> {
        let cmd = self.git(args);
        text(match stdin {
            Some(input) => cmd.stdin(input.into_bytes()),
            None => cmd,
        })
    }

    /// Fill the new index from the commit `HEAD` names.
    pub(super) fn read_head(&self) -> Result<()> {
        self.git_text(&["read-tree", "HEAD"], None).map(drop)
    }

    /// The paths in `folder` that differ from the commit this sandbox's `HEAD` names, and
    /// its ignored files and wholly ignored directories, from one walk. Every file's content
    /// is read: the index is new, so it has no timestamps to trust.
    pub(super) fn status(&self, folder: &Path, excludes: Option<&str>) -> Result<Status> {
        self.read_head()?;
        let excludes = excludes.map(|path| format!("core.excludesFile={path}"));
        let mut args = vec!["-c", "core.autocrlf=false", "-c", "core.precomposeunicode=true", "-c", "core.bare=false"];
        if let Some(excludes) = excludes.as_deref() {
            args.extend(["-c", excludes]);
        }
        args.extend([
            "status",
            "--porcelain",
            "-z",
            "--no-renames",
            "--untracked-files=all",
            "--ignored=matching",
            "--ignore-submodules=none",
        ]);
        let cmd = self.git(&args).in_dir(folder).env("GIT_WORK_TREE", folder);
        let out = cmd.timeout(LIMIT).run().map_err(failed)?;
        // git lists what it can and only warns about a directory it could not open.
        if !out.stderr.is_empty() {
            return Err(anyhow::Error::new(Unknown("unreadable")).context(flatten_stderr(&out.stderr)));
        }
        let listed = String::from_utf8(out.stdout).map_err(|_| anyhow!("a changed path is not utf-8"))?;
        let mut status = Status::default();
        for entry in listed.split('\0') {
            let Some(path) = entry.get(3..) else { continue };
            let into = if entry.starts_with("!!") { &mut status.ignored } else { &mut status.changed };
            into.push(path.to_string());
        }
        Ok(status)
    }
}

#[derive(Default)]
pub(super) struct Status {
    pub(super) changed: Vec<String>,
    pub(super) ignored: Vec<String>,
}

/// A line naming each object and its size, its bytes, a newline. A missing one has no size.
fn parse_objects(mut out: &[u8]) -> Result<HashMap<Vec<u8>, Vec<u8>>> {
    let mut objects = HashMap::new();
    while let Some(end) = out.iter().position(|byte| *byte == b'\n') {
        let header = std::str::from_utf8(&out[..end]).context("an unreadable object header")?;
        out = &out[end + 1..];
        let mut parts = header.split(' ');
        let (Some(id), Some(_), Some(size)) = (parts.next(), parts.next(), parts.next()) else { continue };
        let size: usize = size.parse().context("an unreadable object size")?;
        let (body, rest) = out.split_at_checked(size).context("git cat-file stopped early")?;
        out = rest.strip_prefix(b"\n").context("git cat-file stopped early")?;
        objects.insert(id.as_bytes().to_vec(), body.to_vec());
    }
    Ok(objects)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_that_runs_past_the_limit_is_an_error() {
        let slow = Cmd::new("sleep").args(["5"]);
        assert!(matches!(run(slow, Duration::from_millis(100)), Err(RunError::Timeout { .. })));
    }
}
