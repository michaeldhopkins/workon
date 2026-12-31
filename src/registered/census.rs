//! Every workspace folder, with the name jj registered for it.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Result;

use super::{classify_regs, list_registered, Census};
use crate::discover::{self, WorktreeScan};

/// Complete a [`WorktreeScan`] by querying `jj workspace list` for each in-scope `.jj` project.
/// A project jj cannot list is in `unlisted`, and its folders have no registered name.
pub(crate) fn finish_census(scan: WorktreeScan) -> Census {
    let listings = crate::parallel::par_map(&scan.jj_projects, |project| list_registered(project));
    let mut names = BTreeMap::new();
    let mut unmanaged = Vec::new();
    let mut unlisted = Vec::new();
    for (project, listing) in scan.jj_projects.iter().zip(listings) {
        match listing {
            Ok(regs) => classify_regs(project, &scan.worktrees_c, regs, &mut names, &mut unmanaged),
            Err(err) => unlisted.push(err),
        }
    }
    unmanaged.sort();
    unmanaged.dedup();
    Census { dirs: scan.dirs, projects: scan.projects, names, unmanaged, unlisted }
}

/// Names of workspaces workon manages (root strictly inside `worktrees`), and the
/// registrations in scope of `cwd` that it does not. A jj failure propagates: a name
/// looked up here must not fall back to a directory name when jj could not be asked.
pub(crate) fn census(worktrees: &Path, cwd: &Path) -> Result<Census> {
    let mut census = finish_census(discover::scan_worktrees(worktrees, cwd));
    match census.unlisted.pop() {
        Some(err) => Err(err),
        None => Ok(census),
    }
}
