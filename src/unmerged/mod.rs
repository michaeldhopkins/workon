//! `unmerged`: how much in a workspace folder is not on the main branch. The design, and
//! what is counted when it cannot be told, is in `docs/design/unmerged.md`.
//!
//! [`count`] is the one place the number is made, for `list` and `destroy` alike. A number
//! means everything was read; anything that failed is a reason, never 0.

mod committed;
mod folder;
mod history;
mod inside;
mod judge;
mod judged;
mod oplog;
mod orphan;
mod project;
mod reader;
mod reflog;
mod unknown;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::Result;

use self::folder::Folder;
pub(crate) use self::inside::loses_nothing;
use self::judged::Judged;
pub(crate) use self::orphan::{before_setup, contents, ignored_work, is_forgotten, not_rebuilt};
use self::project::Project;
use self::unknown::reason;
use crate::parallel::par_map;

/// A folder's number, or the word for why there is none.
pub(crate) type Count = std::result::Result<u64, &'static str>;

struct Repository {
    project: Project,
    judged: Judged,
    folders: Vec<(PathBuf, Result<Folder, &'static str>)>,
    /// As they were before anything was read.
    operations: BTreeSet<std::ffi::OsString>,
    since: Option<SystemTime>,
}

/// When the folder was made, by the file jj wrote as it added the workspace.
fn made(dir: &Path) -> Option<SystemTime> {
    std::fs::metadata(dir.join(".jj").join("repo")).and_then(|meta| meta.created()).ok()
}

/// The operations jj is at: it changes with every operation recorded.
fn operations(dir: &Path) -> BTreeSet<std::ffi::OsString> {
    let heads = std::fs::read_dir(dir.join(".jj").join("repo").join("op_heads").join("heads"));
    heads.into_iter().flatten().flatten().map(|entry| entry.file_name()).collect()
}

/// The repository at `dir` with each of `asked`, opened or not. `asked` pairs the caller's
/// path with the canonical one.
fn read(dir: &Path, asked: &[(PathBuf, PathBuf)]) -> Result<Repository> {
    let jj = asked.iter().filter(|(_, dir)| dir.join(".jj").is_dir());
    let since: Option<Vec<SystemTime>> = jj.map(|(_, dir)| made(dir)).collect();
    let operations = operations(dir);
    let since = since.and_then(|times| times.into_iter().min());
    let project = Project::load(dir, since)?;
    let folders = par_map(asked, |(key, dir)| (key.clone(), Folder::open(dir, &project).map_err(|err| reason(&err))));
    let opened = folders.iter().filter_map(|(_, folder)| folder.as_ref().ok());
    let judged = judged::judge(&project, opened)?;
    Ok(Repository { project, judged, folders, operations, since })
}

/// The number for each of `dirs`, or why it could not be told.
pub(crate) fn count(dirs: &[PathBuf]) -> BTreeMap<PathBuf, Count> {
    let mut counts = BTreeMap::new();
    let mut owned: BTreeMap<PathBuf, Vec<(PathBuf, PathBuf)>> = BTreeMap::new();
    for dir in dirs {
        let canonical = crate::registered::canonical(dir);
        match folder::owner_of(&canonical) {
            Ok(owner) => owned.entry(owner).or_default().push((dir.clone(), canonical)),
            Err(err) => {
                counts.insert(dir.clone(), Err(reason(&err)));
            }
        }
    }
    let owned: Vec<_> = owned.into_iter().collect();
    // Said by the word alone: `destroy` promises one reason line on stderr, and it is not this.
    let repositories = par_map(&owned, |(owner, asked)| read(owner, asked).map_err(|err| reason(&err)));
    let mut readable = Vec::new();
    for ((_, asked), repository) in owned.iter().zip(&repositories) {
        match repository {
            Ok(repository) => readable.extend(repository.folders.iter().map(|folder| (repository, folder))),
            Err(word) => counts.extend(asked.iter().map(|(key, _)| (key.clone(), Err(*word)))),
        }
    }
    let numbers = par_map(&readable, |(repository, (_, folder))| {
        let folder = folder.as_ref().map_err(|word| *word)?;
        folder.count(&repository.project, &repository.judged).map_err(|err| reason(&err))
    });
    counts.extend(readable.iter().zip(numbers).map(|((_, (key, _)), number)| (key.clone(), number)));
    for ((owner, _), repository) in owned.iter().zip(&repositories) {
        let Ok(repository) = repository else { continue };
        if operations(owner) == repository.operations {
            continue;
        }
        // Something was recorded while the folders were judged; theirs may have moved.
        let after = Project::load(owner, repository.since);
        for (key, folder) in &repository.folders {
            if let Ok(folder) = folder
                && !after.as_ref().is_ok_and(|after| folder.stands(&repository.project, after))
            {
                counts.insert(key.clone(), Err("changed"));
            }
        }
    }
    counts
}
