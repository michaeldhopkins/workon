//! What is read once per repository: its trunk, its jj workspaces, and the commits its
//! folders stand on.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use vcs_runner::RunError;

use super::history::{self, is_commit_id, Answers, History, Question};
use super::reader::{self, git_text, jj_text, Sandbox};
use crate::vcs::trunk;

/// The root and working-copy commit of every jj workspace.
const HEADS_TEMPLATE: &str =
    r#"if(root, stringify(root).escape_json(), "null") ++ "\0" ++ self.target().commit_id() ++ "\0""#;

pub(super) struct Project {
    pub(super) dir: PathBuf,
    pub(super) common: PathBuf,
    pub(super) trunk: String,
    /// `(root, working-copy commit)` of each jj workspace.
    pub(super) workspaces: Vec<(PathBuf, String)>,
    /// git's `core.excludesFile`, when set.
    pub(super) excludes: Option<String>,
}

/// The commits above the trunk for one repository's folders, and what merging them showed.
pub(super) struct Judged {
    pub(super) history: History,
    pub(super) answers: Answers,
    pub(super) trunk_tree: String,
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
        git_trunk(&common_dir(self.0)?)
    }
}

/// The git directory holding the repository's commits. jj names its own, which need not
/// be a `.git` beside the project.
fn common_dir(project: &Path) -> Result<PathBuf> {
    let store = project.join(".jj").join("repo").join("store");
    if !store.is_dir() {
        return crate::discover::git_common_dir(project);
    }
    let target = std::fs::read_to_string(store.join("git_target"))?;
    Ok(std::fs::canonicalize(store.join(target.trim_end_matches('\n')))?)
}

/// The commit of the remote's `master`, else its `main`.
fn git_trunk(common: &Path) -> Result<Option<String>> {
    let remotes = git_text(common, &["--git-dir", ".", "remote"])?;
    let names: Vec<&str> = remotes.lines().map(str::trim).filter(|name| !name.is_empty()).collect();
    let Some(remote) = names.iter().find(|name| **name == "origin").or(names.first()) else {
        return Ok(None);
    };
    let (master, main) = (format!("refs/remotes/{remote}/master"), format!("refs/remotes/{remote}/main"));
    let refs =
        git_text(common, &["--git-dir", ".", "for-each-ref", "--format=%(refname) %(objectname)", &master, &main])?;
    let found = |wanted: &str| refs.lines().find_map(|line| line.split_once(' ').filter(|(name, _)| *name == wanted));
    Ok(found(&master).or_else(|| found(&main)).map(|(_, id)| id.to_string()))
}

fn trunk_commit(project: &Path) -> Result<String> {
    if !project.join(".jj").is_dir() {
        return git_trunk(&common_dir(project)?)?.context("no trunk on a remote");
    }
    let name = trunk::find(&Reading(project))?;
    let template = r#"commit_id ++ " " ++ conflict ++ "\n""#;
    let out = jj_text(project, &["log", "--no-graph", "-r", &name, "-T", template, "--limit", "2"])?;
    match out.lines().collect::<Vec<_>>().as_slice() {
        [line] => match line.split_once(' ') {
            Some((id, "false")) if is_commit_id(id) => Ok(id.to_string()),
            _ => bail!("the trunk `{name}` is conflicted"),
        },
        _ => bail!("the trunk `{name}` does not name one commit"),
    }
}

fn workspaces(project: &Path) -> Result<Vec<(PathBuf, String)>> {
    if !project.join(".jj").is_dir() {
        return Ok(Vec::new());
    }
    let out = jj_text(project, &["workspace", "list", "-T", HEADS_TEMPLATE])?;
    let mut fields = out.split('\0');
    let mut found = Vec::new();
    while let (Some(root), Some(head)) = (fields.next(), fields.next()) {
        if let Ok(Some(root)) = serde_json::from_str::<Option<String>>(root)
            && is_commit_id(head)
        {
            found.push((crate::registered::canonical(Path::new(&root)), head.to_string()));
        }
    }
    Ok(found)
}

fn excludes_file(common: &Path) -> Result<Option<String>> {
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
    pub(super) fn load(dir: &Path) -> Result<Self> {
        Ok(Self {
            dir: dir.to_path_buf(),
            common: common_dir(dir)?,
            trunk: trunk_commit(dir)?,
            workspaces: workspaces(dir)?,
            excludes: excludes_file(&common_dir(dir)?)?,
        })
    }

    /// Two git calls, however many folders: the commits above the trunk that `heads`
    /// stand on, then every merge that could show one is already there.
    pub(super) fn judge(&self, heads: &[String]) -> Result<Judged> {
        let sandbox = Sandbox::new(&self.common.join("objects"), None, None)?;
        let trunk = &self.trunk;
        let revisions: String = heads.iter().map(|head| format!("{head}\n")).chain([format!("^{trunk}\n")]).collect();
        let log = sandbox.git_text(&["log", "--stdin", "--boundary", history::LOG_FORMAT], Some(revisions))?;
        let history = history::parse_log(&log)?;

        // The first merge is the trunk with itself, which is how its tree is learnt.
        let own = Question::Onto { base: trunk.clone(), theirs: trunk.clone() };
        let questions: Vec<_> = std::iter::once(own.clone()).chain(history.questions()).collect();
        let lines: String = questions.iter().map(|question| question.line(trunk)).collect();
        let out = sandbox.git_text(
            &["merge-tree", "--write-tree", "--stdin", "--no-messages", "--allow-unrelated-histories"],
            Some(lines),
        )?;
        let answers = history::parse_merges(&out, &questions)?;
        let trunk_tree = answers.get(&own).cloned().flatten().context("the trunk did not merge with itself")?;
        Ok(Judged { history, answers, trunk_tree })
    }
}
