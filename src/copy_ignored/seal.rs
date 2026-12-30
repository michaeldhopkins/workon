//! What keeps a copy inside the new workspace, and what its links say. A link
//! is copied as a link and never followed, nothing is written through a
//! workspace link that leaves the workspace, and only what this copy created is
//! ever removed.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use super::plan::CopyPlan;
use super::{
    clone_dir, copied_file, copy_file_straggler, covered, entry_beneath, make_link, walk, warn_unless_silent, CopyCtx,
    TopCopy,
};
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

/// `true` when the text of a relative link walks out of `root`. The last name is
/// not followed: a link there is copied too and says for itself where it goes.
fn text_leaves(root: &Path, link: &Path, target: &Path) -> bool {
    let (Some(folder), Some(name)) = (target.parent(), target.file_name()) else {
        return leads_out(root, link, target);
    };
    if link_escapes(root, link, target) {
        return true;
    }
    let (Ok(root), Some(Ok(parent))) = (root.canonicalize(), link.parent().map(Path::canonicalize)) else {
        return true;
    };
    resolve(parent, folder).is_none_or(|end| !end.join(name).starts_with(root))
}

/// What the copy of the link at `src` says: the same as the source, except that
/// a relative link out of the repository is written from the filesystem root,
/// because the workspace is in another folder. A dangling link is left alone.
fn link_text(root: &Path, src: &Path, target: PathBuf) -> PathBuf {
    if target.is_relative()
        && std::fs::metadata(src).is_ok()
        && text_leaves(root, src, &target)
        && let Some(Ok(parent)) = src.parent().map(Path::canonicalize)
    {
        return parent.join(target);
    }
    target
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

/// Drop from `plan`, and name, what would be written through a link out of the
/// workspace. Files under a dropped folder go unnamed: the folder was said.
pub(super) fn keep_inside(ws_dir: &Path, plan: &mut CopyPlan) {
    let mut folders: HashMap<PathBuf, bool> = HashMap::new();
    let mut inside = |rel: &str| {
        let folder = Path::new(rel).parent().unwrap_or(Path::new("")).to_path_buf();
        *folders.entry(folder).or_insert_with(|| lands_inside(ws_dir, rel))
    };
    let mut said = Vec::new();
    plan.clone_dirs.retain(|rel| {
        let keep = inside(rel);
        if !keep {
            said.push(rel.clone());
        }
        keep
    });
    plan.kept_files.retain(|rel| {
        let keep = inside(rel);
        if !keep && !said.iter().any(|folder| covered_by(folder, rel)) {
            said.push(rel.clone());
        }
        keep
    });
    for rel in said {
        super::warn(&format!("could not copy {rel}: its folder in the workspace leads outside it"));
    }
}

fn covered_by(folder: &str, rel: &str) -> bool {
    crate::skip_copy::covers(folder, rel)
}

pub(super) fn linked_folder(ctx: &CopyCtx<'_>, rel: &str, src: &Path, dst: &Path) -> TopCopy {
    if std::fs::symlink_metadata(dst).is_err() {
        let _ = copy_link(ctx, rel, src, dst);
    }
    TopCopy::Done
}

/// Recreate the link at `src` as a link. What it points at is not read.
pub(super) fn copy_link(ctx: &CopyCtx<'_>, rel: &str, src: &Path, dst: &Path) -> bool {
    let made = std::fs::read_link(src).and_then(|target| make_link(src, dst, &link_text(ctx.project_dir, src, target)));
    copied_file(ctx, rel, made)
}

/// Add what a listed folder holds to the folder the workspace already has. What
/// is there, a link included, is left as it is.
pub(super) fn fill(ctx: &mut CopyCtx<'_>, rel: &str) {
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
                fill(ctx, &rel);
            }
        } else if kind.is_symlink() {
            copy_link(ctx, &rel, &src, &dst);
        } else if kind.is_file() {
            copy_file_straggler(ctx, &rel, &src, &dst);
        } else if kind.is_dir() && !contains_vcs_marker(&src) {
            if entry_beneath(&rel, ctx.entries) {
                walk::copy_partial(ctx, &rel, &src, &dst);
            } else {
                clone_dir(ctx, &rel, &src, &dst);
            }
            finish(ctx, &rel);
        }
    }
}

/// In a folder this copy just created: take out any nested repository or other
/// workspace, and give each relative link out of the repository its new text.
pub(super) fn finish(ctx: &CopyCtx<'_>, rel: &str) {
    let root = ctx.ws_dir.join(rel);
    if !std::fs::symlink_metadata(&root).is_ok_and(|meta| meta.is_dir()) {
        return;
    }
    if contains_vcs_marker(&root) {
        remove_repository(ctx, &root);
        return;
    }
    finish_dir(ctx, &root);
}

fn finish_dir(ctx: &CopyCtx<'_>, dir: &Path) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            respell(ctx, &path);
        } else if meta.is_dir() {
            if contains_vcs_marker(&path) {
                remove_repository(ctx, &path);
            } else {
                finish_dir(ctx, &path);
            }
        }
    }
}

/// Rewrite the cloned link at `path` when its source's text would not do here.
fn respell(ctx: &CopyCtx<'_>, path: &Path) {
    let Ok(rel) = path.strip_prefix(ctx.ws_dir) else {
        return;
    };
    let src = ctx.project_dir.join(rel);
    let (Ok(target), Ok(here)) = (std::fs::read_link(&src), std::fs::read_link(path)) else {
        return;
    };
    let wanted = link_text(ctx.project_dir, &src, target);
    if wanted != here {
        let made = std::fs::remove_file(path).and_then(|()| make_link(&src, path, &wanted));
        copied_file(ctx, &rel.display().to_string(), made);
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

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    #[test]
    fn a_path_may_pass_through_so_many_links_and_no_more() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        for hop in 0..=LINK_HOPS {
            symlink(format!("l{}", hop + 1), root.join(format!("l{hop}"))).unwrap();
        }
        let end = root.join(format!("l{}", LINK_HOPS + 1));
        assert_eq!(resolve(root.clone(), Path::new("l1")), Some(end));
        assert_eq!(resolve(root.clone(), Path::new("l0")), None);
        symlink("loop", root.join("loop")).unwrap();
        assert_eq!(resolve(root, Path::new("loop")), None);
    }

    #[test]
    fn a_folder_link_is_written_through_only_when_it_is_a_folder_in_the_workspace() {
        let tmp = tempfile::tempdir().unwrap();
        let (ws, outside) = (tmp.path().join("ws"), tmp.path().join("outside"));
        std::fs::create_dir_all(ws.join("real")).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(ws.join("file"), "x").unwrap();
        symlink("real", ws.join("in")).unwrap();
        symlink("file", ws.join("to-file")).unwrap();
        symlink(&outside, ws.join("out")).unwrap();

        assert!(lands_inside(&ws, "in/new"));
        assert!(!lands_inside(&ws, "to-file/new"));
        assert!(!lands_inside(&ws, "out/new"));
    }

    #[test]
    fn a_folder_left_out_is_named_once_and_not_its_files() {
        let tmp = tempfile::tempdir().unwrap();
        let (ws, outside) = (tmp.path().join("ws"), tmp.path().join("outside"));
        std::fs::create_dir(&ws).unwrap();
        std::fs::create_dir(&outside).unwrap();
        symlink(&outside, ws.join("a")).unwrap();
        symlink(&outside, ws.join("b")).unwrap();
        let strings = |paths: &[&str]| paths.iter().map(|path| (*path).to_string()).collect::<Vec<_>>();
        let mut plan = CopyPlan {
            clone_dirs: strings(&["a/dir"]),
            kept_files: strings(&["a/dir/file", "b/file", "kept"]),
            skipped: Vec::new(),
            seal_links: true,
        };
        super::super::take_warnings();

        keep_inside(&ws, &mut plan);

        assert!(plan.clone_dirs.is_empty());
        assert_eq!(plan.kept_files, ["kept"]);
        let warnings = super::super::take_warnings().join("\n");
        for named in ["copy a/dir:", "copy b/file:"] {
            assert!(warnings.contains(named), "{named}: {warnings}");
        }
        assert!(!warnings.contains("a/dir/file"), "{warnings}");
    }
}
