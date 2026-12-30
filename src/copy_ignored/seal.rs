//! What keeps a `.worktreeinclude` copy inside the source checkout and the new
//! workspace. A repository's author chooses the listed paths, so a link is
//! judged by where it really leads, nothing is written through a workspace link
//! that leaves the workspace, and only what this copy created is ever removed.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use super::{
    clone_dir, copied_file, copy_file_straggler, copy_symlink, covered, entry_beneath, walk, warn_unless_silent,
    CopyCtx, TopCopy,
};
use crate::copy_policy::dependency_tree_root;
use crate::worktree_include::link_escapes;

/// How many links one path may pass through before it counts as leading out.
const LINK_HOPS: usize = 32;

/// `true` when `target`, read from the link at `link`, ends outside `root`.
///
/// The lexical check alone misses `here/../x` where `here` is itself a link, so
/// each existing link on the way is followed, including toward a missing file.
pub(super) fn leads_out(root: &Path, link: &Path, target: &Path) -> bool {
    if link_escapes(root, link, target) {
        return true;
    }
    let (Ok(root), Some(Ok(parent))) = (root.canonicalize(), link.parent().map(Path::canonicalize)) else {
        return true;
    };
    resolve(parent, target).is_none_or(|end| !end.starts_with(root))
}

fn resolve(mut at: PathBuf, target: &Path) -> Option<PathBuf> {
    let parts = |path: &Path| path.components().map(|c| c.as_os_str().to_os_string()).collect::<Vec<OsString>>();
    let mut pending: VecDeque<OsString> = parts(target).into();
    let mut hops = 0;
    while let Some(part) = pending.pop_front() {
        match Path::new(&part).components().next() {
            Some(Component::Normal(_)) => {
                at.push(&part);
                if let Ok(next) = std::fs::read_link(&at) {
                    hops += 1;
                    if hops > LINK_HOPS {
                        return None;
                    }
                    at.pop();
                    for part in parts(&next).into_iter().rev() {
                        pending.push_front(part);
                    }
                }
            }
            Some(Component::ParentDir) => {
                at.pop();
            }
            Some(Component::RootDir | Component::Prefix(_)) => at.push(&part),
            Some(Component::CurDir) | None => {}
        }
    }
    Some(at)
}

/// `true` when writing `rel` under `ws_dir` stays there: no folder already on the
/// way is a link that leaves the workspace.
pub(super) fn lands_inside(ws_dir: &Path, rel: &str) -> bool {
    let mut at = ws_dir.to_path_buf();
    let parents = Path::new(rel).parent().into_iter().flat_map(Path::components);
    for part in parents {
        let parent = at.clone();
        at.push(part);
        match std::fs::read_link(&at) {
            Ok(target) if leads_out(ws_dir, &parent.join(part), &target) || !at.is_dir() => return false,
            _ => {}
        }
    }
    true
}

/// `true` when `rel` is, or lies inside, a folder the default policy knows as an
/// installed dependency tree. Its links belong to the tree (a venv's `bin/python`
/// leads to the interpreter), so they are kept as the default copy keeps them.
pub(super) fn dependency_tree(project_dir: &Path, rel: &str) -> bool {
    dependency_tree_root(rel, |prefix, manifests| {
        manifests.iter().any(|name| project_dir.join(prefix).join(name).is_file())
    })
    .is_some()
}

pub(super) fn sealed_directory_link(ctx: &CopyCtx<'_>, rel: &str, src: &Path, dst: &Path) -> TopCopy {
    if std::fs::symlink_metadata(dst).is_err() {
        let _ = copy_sealed_file(ctx, rel, src, dst, false);
    }
    TopCopy::Done
}

pub(super) fn copy_sealed_file(ctx: &CopyCtx<'_>, rel: &str, src: &Path, dst: &Path, in_tree: bool) -> bool {
    let Ok(target) = std::fs::read_link(src) else {
        warn_unless_silent(ctx, &format!("could not copy {rel}: unreadable link"));
        return false;
    };
    if !in_tree && leads_out(ctx.project_dir, src, &target) {
        warn_unless_silent(ctx, &format!("could not copy {rel}: the link leads outside the repository"));
        return false;
    }
    copied_file(ctx, rel, copy_symlink(src, dst))
}

/// Add what a listed folder holds to the folder the workspace already has. What
/// is there, a link included, is left as it is.
pub(super) fn fill(ctx: &mut CopyCtx<'_>, rel: &str, in_tree: bool) {
    let Ok(read) = std::fs::read_dir(ctx.project_dir.join(rel)) else {
        warn_unless_silent(ctx, &format!("could not copy {rel}: unreadable folder"));
        return;
    };
    for child in read.flatten() {
        let name = child.file_name();
        if name == ".git" || name == ".jj" {
            continue;
        }
        let rel = format!("{rel}/{}", name.to_string_lossy());
        if covered(&rel, ctx.entries) {
            continue;
        }
        let (src, dst) = (child.path(), ctx.ws_dir.join(&rel));
        let Ok(kind) = child.file_type() else {
            continue;
        };
        if let Ok(there) = std::fs::symlink_metadata(&dst) {
            if there.is_dir() && kind.is_dir() {
                fill(ctx, &rel, in_tree);
            }
        } else if kind.is_symlink() {
            copy_sealed_file(ctx, &rel, &src, &dst, in_tree);
        } else if kind.is_file() {
            copy_file_straggler(ctx, &rel, &src, &dst);
        } else if kind.is_dir() && !contains_vcs_marker(&src) {
            if entry_beneath(&rel, ctx.entries) {
                walk::copy_partial(ctx, &rel, &src, &dst);
            } else {
                clone_dir(ctx, &rel, &src, &dst);
            }
            scrub(ctx, &rel, in_tree);
        }
    }
}

/// Take out of a folder this copy just created any nested repository or other
/// workspace, and any link that leads outside the new workspace. In a dependency
/// tree the links stay.
pub(super) fn scrub(ctx: &CopyCtx<'_>, rel: &str, in_tree: bool) {
    let root = ctx.ws_dir.join(rel);
    if !std::fs::symlink_metadata(&root).is_ok_and(|meta| meta.is_dir()) {
        return;
    }
    if contains_vcs_marker(&root) {
        remove_repository(ctx, &root);
        return;
    }
    let mut links = Vec::new();
    scrub_dir(ctx, &root, in_tree, &mut links);
    if links.is_empty() {
        return;
    }
    links.sort();
    let shown: Vec<String> =
        links.iter().take(3).map(|path| path.strip_prefix(ctx.ws_dir).unwrap_or(path).display().to_string()).collect();
    let more = links.len() - shown.len();
    let rest = if more > 0 { format!(" and {more} more") } else { String::new() };
    warn_unless_silent(ctx, &format!("left out links that lead outside the workspace: {}{rest}", shown.join(", ")));
}

fn scrub_dir(ctx: &CopyCtx<'_>, dir: &Path, in_tree: bool, removed: &mut Vec<PathBuf>) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            if !in_tree
                && let Ok(target) = std::fs::read_link(&path)
                && leads_out(ctx.ws_dir, &path, &target)
                && std::fs::remove_file(&path).is_ok()
            {
                removed.push(path);
            }
        } else if meta.is_dir() {
            let name = entry.file_name();
            if name == ".git" || name == ".jj" || contains_vcs_marker(&path) {
                remove_repository(ctx, &path);
            } else {
                scrub_dir(ctx, &path, in_tree, removed);
            }
        }
    }
}

fn remove_repository(ctx: &CopyCtx<'_>, path: &Path) {
    if let Err(err) = std::fs::remove_dir_all(path) {
        warn_unless_silent(ctx, &format!("could not remove the copied repository {}: {err}", path.display()));
    }
}

fn contains_vcs_marker(dir: &Path) -> bool {
    let Ok(read) = std::fs::read_dir(dir) else {
        return false;
    };
    read.flatten().any(|entry| entry.file_name() == ".git" || entry.file_name() == ".jj")
}
