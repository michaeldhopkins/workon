//! One folder: the commits it has checked out, and whether its files hold more than them.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use vcs_runner::RunError;

use super::history::{is_commit_id, History};
use super::judged::{self, Judged};
use super::project::{self, Project};
use super::reader::{self, git_text, Sandbox};
use super::reflog;
use super::unknown::Unknown;
use crate::ignored::{Known, Wanted};

/// What git records of where a folder stands, read before judging and again after it.
#[derive(PartialEq, Eq)]
struct GitState {
    head_file: Vec<u8>,
    /// `HEAD`, resolved.
    head: String,
    reflog: Option<Vec<u8>>,
}

impl GitState {
    fn read(dir: &Path, admin: &Path) -> Result<Self> {
        let reflog = match std::fs::read(admin.join("logs").join("HEAD")) {
            Ok(log) => Some(log),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => return Err(err.into()),
        };
        let head_file = std::fs::read(admin.join("HEAD"))?;
        Ok(Self { head: head_of(dir, admin)?, head_file, reflog })
    }
}

pub(super) struct Folder {
    pub(super) dir: PathBuf,
    /// The jj working-copy commit; `None` for a git worktree.
    working_copy: Option<String>,
    /// The git admin directory and what it said, when the folder has a git link.
    git: Option<(PathBuf, GitState)>,
    /// What jj recorded the folder as having checked out before.
    earlier: Vec<String>,
    /// Commits only the reflog keeps.
    left: Vec<String>,
}

const IN_PROGRESS: &[&str] =
    &["rebase-merge", "rebase-apply", "MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "sequencer"];

fn is_jj(dir: &Path) -> bool {
    dir.join(".jj").is_dir()
}

/// The repository that owns `dir`, canonical. A folder that is its own repository has
/// none: deleting it would delete every branch in it.
pub(super) fn owner_of(dir: &Path) -> Result<PathBuf> {
    if dir.join(".git").is_dir() || dir.join(".jj").join("repo").is_dir() {
        return Err(Unknown("own-repo").into());
    }
    // jj names the repository itself; an old git link may be one git can no longer follow.
    let found = if is_jj(dir) { crate::discover::jj_project(dir) } else { crate::discover::project_of(dir).ok() };
    let project = crate::registered::canonical(&found.ok_or(Unknown("no-repo"))?);
    if project == dir {
        return Err(Unknown("own-repo").into());
    }
    if !project.is_dir() {
        return Err(Unknown("no-repo").into());
    }
    Ok(project)
}

/// The git admin directory `dir`'s link names, when it is one of `project`'s and is there.
fn admin_of(dir: &Path, project: &Project) -> Result<Option<PathBuf>> {
    if !dir.join(".git").exists() {
        return Ok(None);
    }
    let link = std::fs::read_to_string(dir.join(".git"))?;
    let named = crate::discover::parse_gitdir_file(&link).context("an unreadable .git file")?;
    let admin = dir.join(named);
    if !admin.exists() {
        return Ok(None);
    }
    let admin = std::fs::canonicalize(admin)?;
    if !admin.starts_with(project.common.join("worktrees")) {
        return Err(Unknown("git-link").into());
    }
    Ok(Some(admin))
}

fn head_of(dir: &Path, admin: &Path) -> Result<String> {
    // Part way through one of these, `HEAD` is not the whole of what the folder holds.
    if IN_PROGRESS.iter().any(|name| admin.join(name).exists()) {
        return Err(Unknown("mid-operation").into());
    }
    let head = std::fs::read_to_string(admin.join("HEAD"))?;
    if is_commit_id(head.trim_end()) {
        return Ok(head.trim_end().to_string());
    }
    let id = git_text(dir, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    Ok(id.trim().to_string())
}

/// The workspace name and working-copy commit of a jj folder. One jj has forgotten still
/// records the operation it was last written at, and jj can be asked as of then.
fn jj_workspace(dir: &Path, project: &Project) -> Result<(String, String)> {
    let mut here = project.workspaces.iter().filter(|ws| ws.root.as_deref() == Some(dir));
    match (here.next(), here.next()) {
        (Some(ws), None) => Ok((ws.name.clone(), ws.head.clone())),
        (Some(_), Some(_)) => Err(Unknown("registered-twice").into()),
        (None, _) => forgotten(dir, project).map_err(|_| Unknown("forgotten").into()),
    }
}

pub(super) fn forgotten(dir: &Path, project: &Project) -> Result<(String, String)> {
    let (operation, name) = super::oplog::checkout(dir)?;
    let then = project::workspaces(&project.dir, Some(&operation))?;
    let ws = then.into_iter().find(|ws| ws.name == name).context("not a workspace at that operation")?;
    // Registered somewhere else now, the name is not this folder's any more.
    let taken = project.workspaces.iter().any(|now| now.name == name && now.root.as_deref().is_some_and(Path::exists));
    anyhow::ensure!(!taken, "another folder has the name");
    Ok((name, ws.head))
}

/// The commits only a git worktree's reflog keeps: all of them. Without it, what the
/// folder held before is not known.
fn left_by_git(log: Option<&[u8]>) -> Result<Vec<String>> {
    let log = log.filter(|log| !log.is_empty()).ok_or(Unknown("history-unread"))?;
    Ok(reflog::parse(&String::from_utf8_lossy(log))?.into_keys().collect())
}

/// Those a jj folder's reflog keeps that jj did not make or does not account for: git made
/// them here, or they record no change id. A commit jj wrote and git only visited is jj's
/// to keep or abandon. No reflog is usual here.
fn left_in_jj(log: Option<&[u8]>, project: &Project) -> Result<Vec<String>> {
    let Some(log) = log else { return Ok(Vec::new()) };
    let commits = reflog::parse(&String::from_utf8_lossy(log))?;
    if commits.is_empty() {
        return Ok(Vec::new());
    }
    let sandbox = Sandbox::new(&project.common.join("objects"), None, None)?;
    let changes = judged::changes_of(sandbox.objects(commits.keys().map(String::as_bytes))?);
    let left = commits.into_iter().filter(|(id, made)| *made || !changes.contains_key(id));
    Ok(left.map(|(id, _)| id).collect())
}

impl Folder {
    pub(super) fn open(dir: &Path, project: &Project) -> Result<Self> {
        let jj = is_jj(dir);
        if !jj && !dir.join(".git").exists() {
            return Err(Unknown("no-repo").into());
        }
        let git = match admin_of(dir, project)? {
            Some(admin) => {
                let state = GitState::read(dir, &admin)?;
                Some((admin, state))
            }
            None => None,
        };
        let log = git.as_ref().and_then(|(_, state)| state.reflog.as_deref());
        let (working_copy, earlier, left) = if jj {
            let (name, head) = jj_workspace(dir, project)?;
            let checked_out = project.checked_out.as_ref().ok_or(Unknown("history-unread"))?;
            // Every operation that wrote this head also wrote a view that names it, so a
            // record without it is one that was not understood.
            let earlier = checked_out.get(&name).filter(|seen| seen.contains(&head));
            let earlier = earlier.ok_or(Unknown("history-unread"))?.iter().cloned().collect();
            (Some(head), earlier, left_in_jj(log, project)?)
        } else {
            if git.is_none() {
                return Err(Unknown("git-link").into());
            }
            (None, Vec::new(), left_by_git(log)?)
        };
        Ok(Self { dir: dir.to_path_buf(), working_copy, git, earlier, left })
    }

    fn git_head(&self) -> Option<&String> {
        self.git.as_ref().map(|(_, state)| &state.head)
    }

    pub(super) fn heads(&self) -> impl Iterator<Item = &String> {
        self.working_copy.iter().chain(self.git_head())
    }

    /// The commits to show `git log`: also those the folder has left, which only its reflog
    /// keeps. jj's earlier commits matter only while jj still shows them.
    pub(super) fn starts(&self) -> impl Iterator<Item = &String> {
        self.heads().chain(&self.left)
    }

    /// Every commit named for this folder, past or present.
    pub(super) fn known(&self) -> impl Iterator<Item = &String> {
        self.heads().chain(&self.earlier).chain(&self.left)
    }

    /// The commits above the trunk that are this folder's: under what it has checked out,
    /// and under what it had before that is still there, as it was or rewritten.
    pub(super) fn mine<'a>(&self, history: &'a History, changes: &HashMap<String, String>) -> BTreeSet<&'a str> {
        let had: HashSet<&String> = self.known().filter_map(|id| changes.get(id)).collect();
        let rewritten = history.commits.keys().filter(|id| changes.get(*id).is_some_and(|c| had.contains(c)));
        let heads: Vec<String> = self.known().chain(rewritten).cloned().collect();
        history.under(&heads)
    }

    /// Whether jj has this folder checked out as it did `before`, and has named no other
    /// commit for it since.
    pub(super) fn stands(&self, before: &Project, after: &Project) -> bool {
        let Some(head) = &self.working_copy else { return true };
        let here = |project: &Project| {
            let ws = project.workspaces.iter().find(|ws| ws.root.as_deref() == Some(self.dir.as_path()));
            ws.map(|ws| (ws.name.clone(), ws.head.clone()))
        };
        let Some((name, _)) = here(before) else { return here(after).is_none() };
        let seen = |project: &Project| project.checked_out.as_ref().and_then(|all| all.get(&name).cloned());
        let new = seen(after).zip(seen(before)).is_none_or(|(now, then)| {
            now.iter().any(|id| !then.contains(id) && !self.earlier.contains(id) && id != head)
        });
        here(after).is_some_and(|(_, now)| now == *head) && !new
    }

    /// The number, when the folder holds no other repository and git says what it said
    /// before the judging, which takes long enough for a commit to be made and left.
    pub(super) fn count(&self, project: &Project, judged: &Judged) -> Result<u64> {
        if crate::nested::find(&self.dir).map_err(|_| Unknown("unreadable"))?.is_some() {
            return Err(Unknown("nested-repo").into());
        }
        let number = self.tally(project, judged)?;
        if let Some((admin, seen)) = &self.git
            && GitState::read(&self.dir, admin)? != *seen
        {
            return Err(Unknown("changed").into());
        }
        Ok(number)
    }

    /// The commits the trunk lacks, plus one for uncommitted work.
    fn tally(&self, project: &Project, judged: &Judged) -> Result<u64> {
        if self.heads().any(|head| judged.missing.contains(head)) {
            return Err(Unknown("missing-commit").into());
        }
        // jj records the change in every commit it writes; without it, earlier commits
        // that were since rewritten could not be found.
        if self.working_copy.as_ref().is_some_and(|head| !judged.changes.contains_key(head)) {
            return Err(Unknown("history-unread").into());
        }
        let mine = self.mine(&judged.history, &judged.changes);
        if mine.len() > MAX_COMMITS {
            return Err(Unknown("too-many").into());
        }
        if let Some(word) = judged.history.unanswered(&mine, &judged.answers) {
            return Err(Unknown(word).into());
        }
        let mut commits = judged.history.not_on_trunk(mine, &judged.answers);
        let uncommitted = match self.working_copy.as_deref() {
            Some(head) => {
                if self.holds_only_generated(project, judged, head, &commits)? {
                    commits.remove(head);
                }
                // A working copy already counted is the uncommitted work.
                !commits.contains(head) && self.files_differ(project, head)?
            }
            None => {
                let head = self.git_head().context("no HEAD")?;
                self.index_differs(head)? || self.files_differ(project, head)?
            }
        };
        Ok(u64::try_from(commits.len())? + u64::from(uncommitted))
    }

    /// An undescribed working copy whose only changes are files workon generated and nobody
    /// edited holds no work, as for `destroy`.
    fn holds_only_generated(
        &self,
        project: &Project,
        judged: &Judged,
        head: &str,
        commits: &BTreeSet<&str>,
    ) -> Result<bool> {
        let Some(commit) = judged.history.commits.get(head).filter(|_| commits.contains(head)) else {
            return Ok(false);
        };
        let ([parent], false) = (commit.parents.as_slice(), commit.described) else {
            return Ok(false);
        };
        let sandbox = Sandbox::new(&project.common.join("objects"), None, None)?;
        let out = sandbox.git_text(&["diff-tree", "-r", "-z", "--no-renames", "--name-only", parent, head], None)?;
        let mut paths = out.split('\0').filter(|path| !path.is_empty()).peekable();
        Ok(paths.peek().is_some() && paths.all(|path| crate::generated::is_unmodified(&self.dir, path)))
    }

    fn files_differ(&self, project: &Project, commit: &str) -> Result<bool> {
        let exclude = project.common.join("info/exclude");
        let sandbox = Sandbox::new(&project.common.join("objects"), Some(commit), Some(&exclude))?;
        let found = sandbox.status(&self.dir, project.excludes.as_deref())?;
        if found.changed.iter().any(|path| !crate::generated::is_unmodified(&self.dir, path)) {
            return Ok(true);
        }
        // Ignored files no commit holds are uncommitted work too.
        let known = Known::Repository { project: &project.dir, disposable: &project.disposable };
        let lost =
            crate::ignored::lost(&self.dir, &found.ignored, known, Wanted::First).map_err(|_| Unknown("unreadable"))?;
        Ok(!lost.is_empty())
    }

    fn index_differs(&self, head: &str) -> Result<bool> {
        let args = ["diff-index", "--cached", "--quiet", "--ignore-submodules=none", head, "--"];
        match reader::run(reader::git(&self.dir, &args), reader::LIMIT) {
            Ok(_) => Ok(false),
            Err(RunError::NonZeroExit { status, .. }) if status.code() == Some(1) => Ok(true),
            Err(err) => Err(reader::failed(err)),
        }
    }
}

/// Past this a folder is not judged: the answer is `null`, not a slow listing.
const MAX_COMMITS: usize = 5_000;
