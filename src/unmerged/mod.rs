//! `unmerged`: how much in a workspace folder is not on the main branch. The design, and
//! what is counted when it cannot be told, is in `docs/design/unmerged.md`.
//!
//! [`count`] is the one place the number is made, for `list` and `destroy` alike. A number
//! means everything was read; anything that failed is `None`, never 0.

mod folder;
mod history;
mod project;
mod reader;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::Result;

use self::folder::Folder;
use self::project::{Judged, Project};
use crate::parallel::par_map;

struct Repository {
    project: Project,
    judged: Judged,
    folders: Vec<(PathBuf, Folder)>,
}

/// The repository at `dir` with those of `asked` that could be opened. `asked` pairs the
/// caller's path with the canonical one.
fn read(dir: &Path, asked: &[(PathBuf, PathBuf)]) -> Result<Repository> {
    let project = Project::load(dir)?;
    let folders: Vec<_> = asked
        .iter()
        .filter_map(|(key, dir)| Folder::open(dir, &project).ok().map(|folder| (key.clone(), folder)))
        .collect();
    let heads: Vec<String> = folders.iter().flat_map(|(_, folder)| folder.heads()).collect();
    let judged = project.judge(&heads)?;
    Ok(Repository { project, judged, folders })
}

/// The number for each of `dirs`, `None` where it could not be told.
pub(crate) fn count(dirs: &[PathBuf]) -> BTreeMap<PathBuf, Option<u64>> {
    let mut counts: BTreeMap<PathBuf, Option<u64>> = dirs.iter().map(|dir| (dir.clone(), None)).collect();
    let mut owned: BTreeMap<PathBuf, Vec<(PathBuf, PathBuf)>> = BTreeMap::new();
    for dir in dirs {
        let canonical = crate::registered::canonical(dir);
        if let Ok(owner) = folder::owner_of(&canonical) {
            owned.entry(owner).or_default().push((dir.clone(), canonical));
        }
    }
    let owned: Vec<_> = owned.into_iter().collect();
    // Said by `null` alone: `destroy` promises one reason line on stderr, and it is not this.
    let repositories = par_map(&owned, |(owner, asked)| read(owner, asked).ok());
    let all: Vec<_> = repositories.iter().flatten().flat_map(|r| r.folders.iter().map(move |f| (r, f))).collect();
    let numbers = par_map(&all, |(repository, (_, folder))| folder.count(&repository.project, &repository.judged).ok());
    counts.extend(all.iter().zip(numbers).map(|((_, (key, _)), number)| (key.clone(), number)));
    counts
}
