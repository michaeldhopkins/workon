//! Planning which gitignored files to clone, copy individually, or skip, and
//! measuring what was left behind for the one-line summary.

use std::collections::HashMap;
use std::path::Path;

use crate::copy_policy::{self, CopyDecision};
use crate::skip_copy::{self, Entry};

pub(super) struct CopyPlan {
    pub clone_dirs: Vec<String>,
    pub kept_files: Vec<String>,
    pub skipped: Vec<String>,
    /// Include-mode copies keep symlinks as links and scrub the clone afterwards.
    pub seal_links: bool,
}

pub(super) fn build(
    project_dir: &Path,
    listed: &[String],
    entries: &[Entry],
    extra_copy: &[String],
    never_copy: &[String],
) -> CopyPlan {
    let mut manifest_cache: HashMap<(String, &'static str), bool> = HashMap::new();
    let mut clone_dirs: Vec<String> = Vec::new();
    let mut kept_files: Vec<String> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();

    for rel in listed {
        let decision = classify_one(project_dir, rel, extra_copy, entries, never_copy, &mut manifest_cache);
        match decision {
            CopyDecision::CloneDir(root) => {
                clone_dirs.push(root);
                kept_files.push(rel.clone());
            }
            CopyDecision::CopyFile => kept_files.push(rel.clone()),
            CopyDecision::Skip => {
                // A repository refusal is reported on its own line and is not walked.
                if never_copy.iter().any(|name| skip_copy::covers(name, rel)) {
                    continue;
                }
                // When every listed file inside an admitted directory was skipped by
                // `--skip-copy`, still walk that directory for unlisted empty subdirs.
                if super::covered(rel, entries)
                    && let CopyDecision::CloneDir(root) =
                        classify_one(project_dir, rel, extra_copy, &[], never_copy, &mut manifest_cache)
                    && !super::covered(&root, entries)
                    && super::entry_beneath(&root, entries)
                {
                    clone_dirs.push(root);
                }
                skipped.push(rel.clone());
            }
        }
    }

    clone_dirs.sort_unstable();
    clone_dirs.dedup();
    let clone_dirs = outermost_dirs(clone_dirs);
    CopyPlan { clone_dirs, kept_files, skipped, seal_links: false }
}

/// The include-file plan. Every path still goes through [`copy_policy::classify`].
/// Unlisted trees are not passed in, so measuring skips cannot walk them.
pub(super) fn build_included(
    chosen: &[(String, crate::worktree_include::Choice)],
    entries: &[Entry],
    never_copy: &[String],
) -> CopyPlan {
    let mut clone_dirs = Vec::new();
    let mut kept_files = Vec::new();
    let mut skipped = Vec::new();
    for (rel, choice) in chosen {
        match copy_policy::classify(rel, &[], entries, never_copy, |_, _| false, |_| None, Some(*choice)) {
            copy_policy::CopyDecision::CloneDir(root) => {
                clone_dirs.push(root);
                kept_files.push(rel.clone());
            }
            copy_policy::CopyDecision::CopyFile => kept_files.push(rel.clone()),
            copy_policy::CopyDecision::Skip => {
                if !never_copy.iter().any(|name| skip_copy::covers(name, rel)) {
                    skipped.push(rel.clone());
                }
            }
        }
    }
    clone_dirs.sort_unstable();
    clone_dirs.dedup();
    let clone_dirs = outermost_dirs(clone_dirs);
    CopyPlan { clone_dirs, kept_files, skipped, seal_links: true }
}

fn classify_one(
    project_dir: &Path,
    rel: &str,
    extra_copy: &[String],
    entries: &[Entry],
    never_copy: &[String],
    manifest_cache: &mut HashMap<(String, &'static str), bool>,
) -> CopyDecision {
    copy_policy::classify(
        rel,
        extra_copy,
        entries,
        never_copy,
        |prefix, manifests| {
            manifests.iter().any(|&name| {
                *manifest_cache.entry((prefix.to_string(), name)).or_insert_with(|| {
                    let base = if prefix.is_empty() { project_dir.to_path_buf() } else { project_dir.join(prefix) };
                    base.join(name).is_file()
                })
            })
        },
        |path| regular_file_size(&project_dir.join(path)),
        None,
    )
}

/// Drop any directory already covered by an outer directory in the sorted list.
fn outermost_dirs(sorted: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(sorted.len());
    for dir in sorted {
        if !out.iter().any(|outer| skip_copy::covers(outer, &dir)) {
            out.push(dir);
        }
    }
    out
}

/// Byte size of a regular file (or a symlink to a regular file), `None` for dirs/missing.
fn regular_file_size(path: &Path) -> Option<u64> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_file() {
        return Some(meta.len());
    }
    if meta.file_type().is_symlink() {
        let target = std::fs::metadata(path).ok()?;
        return target.is_file().then_some(target.len());
    }
    None
}

pub(super) fn measure_skipped(project_dir: &Path, skipped: &[String]) -> (usize, u64) {
    let mut count = 0usize;
    let mut bytes = 0u64;
    for rel in skipped {
        let path = project_dir.join(rel);
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_dir() {
            measure_dir(&path, &mut count, &mut bytes);
        } else {
            count += 1;
            bytes = bytes.saturating_add(meta.len());
        }
    }
    (count, bytes)
}

fn measure_dir(dir: &Path, count: &mut usize, bytes: &mut u64) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_dir() {
            measure_dir(&path, count, bytes);
        } else {
            *count += 1;
            *bytes = bytes.saturating_add(meta.len());
        }
    }
}
