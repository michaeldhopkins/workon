//! What is read once per repository: its trunk, its jj workspaces, its visible heads and
//! the commits each workspace has had checked out.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{anyhow, Context, Result};
use vcs_runner::RunError;

use super::history::is_commit_id;
use super::reader::{self, git_text, jj_text};
use super::unknown::Unknown;
use crate::disposable::Disposable;
use crate::vcs::trunk;

/// The name, root and working-copy commit of every jj workspace.
const HEADS_TEMPLATE: &str = r#"stringify(self.name()).escape_json() ++ "\0" ++ if(root, stringify(root).escape_json(), "null") ++ "\0" ++ self.target().commit_id() ++ "\0""#;

const LINE_TEMPLATE: &str = r#"commit_id ++ " " ++ conflict ++ "\n""#;

pub(super) struct Workspace {
    pub(super) name: String,
    /// `None` when jj no longer knows where it is.
    pub(super) root: Option<PathBuf>,
    pub(super) head: String,
}

pub(super) struct Project {
    pub(super) dir: PathBuf,
    pub(super) common: PathBuf,
    /// The commits that are the trunk. More than one when they have parted.
    pub(super) trunks: BTreeSet<String>,
    pub(super) workspaces: Vec<Workspace>,
    /// The heads jj shows; empty without jj.
    pub(super) visible: Vec<String>,
    /// What the trunk's `.workon-disposable` names.
    pub(super) disposable: Disposable,
    /// git's `core.excludesFile`, when set.
    pub(super) excludes: Option<String>,
    /// What each workspace has had checked out; `None` when jj's files could not be read.
    pub(super) checked_out: Option<BTreeMap<String, BTreeSet<String>>>,
}

/// Unlike `create`'s queries, a failure ends the search: a later candidate could name
/// another trunk.
struct Reading<'a>(&'a Path);

impl trunk::Queries for Reading<'_> {
    fn bookmark(&self, revset: &str) -> Result<Option<String>> {
        let out = jj_text(self.0, &["log", "--no-graph", "-r", revset, "-T", "bookmarks", "--limit", "1"])?;
        let name = crate::vcs::jj::first_real_bookmark(&out);
        Ok((!name.is_empty()).then(|| name.to_string()))
    }

    fn git_commit(&self) -> Result<Option<String>> {
        let common = common_dir(self.0)?;
        Ok(remote_of(&common)?.and_then(|remote| {
            let refs = refs(&common, &[remote_ref(&remote, "master"), remote_ref(&remote, "main")]).ok()?;
            refs.into_iter().next()
        }))
    }
}

/// The git directory holding the repository's commits. jj names its own, which need not
/// be a `.git` beside the project.
pub(super) fn common_dir(project: &Path) -> Result<PathBuf> {
    let store = project.join(".jj").join("repo").join("store");
    if !store.is_dir() {
        return crate::discover::git_common_dir(project);
    }
    let target = std::fs::read_to_string(store.join("git_target"))?;
    Ok(std::fs::canonicalize(store.join(target.trim_end_matches('\n')))?)
}

/// `origin`, else the first remote.
fn remote_of(common: &Path) -> Result<Option<String>> {
    let remotes = git_text(common, &["--git-dir", ".", "remote"])?;
    let names: Vec<&str> = remotes.lines().map(str::trim).filter(|name| !name.is_empty()).collect();
    Ok(names.iter().find(|name| **name == "origin").or(names.first()).map(|name| (*name).to_string()))
}

fn remote_ref(remote: &str, branch: &str) -> String {
    format!("refs/remotes/{remote}/{branch}")
}

/// The commits of those of `wanted` that exist, in the order asked.
fn refs(common: &Path, wanted: &[String]) -> Result<Vec<String>> {
    let mut args = vec!["--git-dir", ".", "for-each-ref", "--format=%(refname) %(objectname)"];
    args.extend(wanted.iter().map(String::as_str));
    let out = git_text(common, &args)?;
    let found = |name: &str| out.lines().find_map(|line| line.split_once(' ').filter(|(found, _)| *found == name));
    Ok(wanted.iter().filter_map(|name| found(name)).map(|(_, id)| id.to_string()).collect())
}

/// Every branch that counts as the trunk: the local `main` and `master`, the remote's, and
/// the one `create` branches from. A commit on any of them is in the repository for good.
pub(super) fn trunks(project: &Path, common: &Path) -> Result<BTreeSet<String>> {
    let mut wanted = vec!["refs/heads/main".to_string(), "refs/heads/master".to_string()];
    if let Some(remote) = remote_of(common)? {
        wanted.extend([remote_ref(&remote, "main"), remote_ref(&remote, "master")]);
    }
    let mut found: BTreeSet<String> = refs(common, &wanted)?.into_iter().collect();
    if project.join(".jj").is_dir() {
        let name = format!("present({})", trunk::find(&Reading(project))?);
        let out = jj_text(project, &["log", "--no-graph", "-r", &name, "-T", LINE_TEMPLATE, "--limit", "2"])?;
        if let [line] = out.lines().collect::<Vec<_>>().as_slice()
            && let Some((id, "false")) = line.split_once(' ')
            && is_commit_id(id)
        {
            found.insert(id.to_string());
        }
    }
    Ok(found)
}

/// The workspaces jj lists, at `operation` when given.
pub(super) fn workspaces(project: &Path, operation: Option<&str>) -> Result<Vec<Workspace>> {
    let mut args = vec!["workspace", "list", "-T", HEADS_TEMPLATE];
    if let Some(operation) = operation {
        args.extend(["--at-op", operation]);
    }
    let out = jj_text(project, &args)?;
    let mut fields = out.split('\0');
    let mut found = Vec::new();
    while let (Some(name), Some(root), Some(head)) = (fields.next(), fields.next(), fields.next()) {
        if !is_commit_id(head) {
            continue;
        }
        // `name()` alone quotes a name that holds a space; what is compared with it is raw.
        let name = serde_json::from_str::<String>(name).context("an unreadable workspace name")?;
        let root = serde_json::from_str::<Option<String>>(root).ok().flatten();
        let root = root.map(|root| crate::registered::canonical(Path::new(&root)));
        found.push(Workspace { name, root, head: head.to_string() });
    }
    Ok(found)
}

fn visible_heads(project: &Path) -> Result<Vec<String>> {
    let template = r#"commit_id ++ "\n""#;
    let out = jj_text(project, &["log", "--no-graph", "-r", "visible_heads()", "-T", template])?;
    Ok(out.lines().filter(|line| is_commit_id(line)).map(String::from).collect())
}

pub(super) fn excludes_file(common: &Path) -> Result<Option<String>> {
    let cmd = reader::git(common, &["--git-dir", ".", "config", "--path", "--get", "core.excludesFile"]);
    match reader::run(cmd, reader::LIMIT) {
        Ok(out) => {
            let path = String::from_utf8(out).map_err(|_| anyhow!("core.excludesFile is not utf-8"))?;
            Ok(Some(path.trim_end_matches('\n').to_string()))
        }
        Err(RunError::NonZeroExit { status, .. }) if status.code() == Some(1) => Ok(None),
        Err(err) => Err(reader::failed(err)),
    }
}

impl Project {
    /// `since` is when the oldest folder asked about was made.
    pub(super) fn load(dir: &Path, since: Option<SystemTime>) -> Result<Self> {
        let common = common_dir(dir)?;
        let jj = dir.join(".jj").is_dir();
        let trunks = trunks(dir, &common)?;
        if trunks.is_empty() {
            return Err(Unknown("no-trunk").into());
        }
        Ok(Self {
            dir: dir.to_path_buf(),
            disposable: super::committed::read(dir, &common, &trunks)?,
            trunks,
            workspaces: if jj { workspaces(dir, None)? } else { Vec::new() },
            visible: if jj { visible_heads(dir)? } else { Vec::new() },
            excludes: excludes_file(&common)?,
            checked_out: jj.then(|| super::oplog::checked_out(dir, since).ok()).flatten(),
            common,
        })
    }
}
