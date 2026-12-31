//! One folder: the commits it has checked out, and whether its files hold more than them.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use vcs_runner::RunError;

use super::history::is_commit_id;
use super::project::{Judged, Project};
use super::reader::{self, git_text, Sandbox};

pub(super) struct Folder {
    dir: PathBuf,
    /// The jj working-copy commit; `None` for a git worktree.
    working_copy: Option<String>,
    /// git's `HEAD` for the folder, when it has a git link.
    git_head: Option<String>,
}

const IN_PROGRESS: &[&str] =
    &["rebase-merge", "rebase-apply", "MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "sequencer"];

/// The repository that owns `dir`, canonical. A folder that is its own repository has
/// none: deleting it would delete every branch in it.
pub(super) fn owner_of(dir: &Path) -> Result<PathBuf> {
    if dir.join(".git").is_dir() || dir.join(".jj").join("repo").is_dir() {
        bail!("the folder is its own repository");
    }
    let project = crate::registered::canonical(&crate::discover::project_of(dir)?);
    if project == dir {
        bail!("the folder is its own repository");
    }
    Ok(project)
}

fn git_head(dir: &Path, common: &Path) -> Result<String> {
    if crate::discover::git_common_dir(dir)? != common {
        bail!("the folder's git link names another repository");
    }
    let link = std::fs::read_to_string(dir.join(".git"))?;
    let admin = dir.join(crate::discover::parse_gitdir_file(&link).context("an unreadable .git file")?);
    // Part way through one of these, `HEAD` is not the whole of what the folder holds.
    if IN_PROGRESS.iter().any(|name| admin.join(name).exists()) {
        bail!("a rebase or merge is in progress");
    }
    let head = std::fs::read_to_string(admin.join("HEAD"))?;
    if is_commit_id(head.trim_end()) {
        return Ok(head.trim_end().to_string());
    }
    let id = git_text(dir, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    Ok(id.trim().to_string())
}

impl Folder {
    pub(super) fn open(dir: &Path, project: &Project) -> Result<Self> {
        let is_jj = dir.join(".jj").is_dir();
        let working_copy = if is_jj {
            let linked = crate::discover::jj_project(dir).map(|p| crate::registered::canonical(&p));
            if linked.as_deref() != Some(project.dir.as_path()) {
                bail!("jj and git disagree about the folder's repository");
            }
            let here: Vec<_> = project.workspaces.iter().filter(|(root, _)| root == dir).collect();
            let [(_, head)] = here.as_slice() else { bail!("jj does not register one workspace here") };
            Some(head.clone())
        } else {
            None
        };
        let linked = dir.join(".git").exists();
        if !is_jj && !linked {
            bail!("neither a jj workspace nor a git worktree");
        }
        let git_head = linked.then(|| git_head(dir, &project.common)).transpose()?;
        Ok(Self { dir: dir.to_path_buf(), working_copy, git_head })
    }

    pub(super) fn heads(&self) -> Vec<String> {
        self.working_copy.iter().chain(&self.git_head).cloned().collect()
    }

    /// The number: the commits the trunk lacks, plus one for uncommitted work.
    pub(super) fn count(&self, project: &Project, judged: &Judged) -> Result<u64> {
        let mut commits = judged.history.not_on_trunk(&self.heads(), &judged.answers, &judged.trunk_tree);
        let uncommitted = match self.working_copy.as_deref() {
            Some(head) => {
                if self.holds_only_generated(project, judged, head, &commits)? {
                    commits.remove(head);
                }
                // A working copy already counted is the uncommitted work.
                !commits.contains(head) && self.files_differ(project, head)?
            }
            None => {
                let head = self.git_head.as_deref().context("no HEAD")?;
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
        let changed = sandbox.changed_paths(&self.dir, project.excludes.as_deref())?;
        Ok(changed.iter().any(|path| !crate::generated::is_unmodified(&self.dir, path)))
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
