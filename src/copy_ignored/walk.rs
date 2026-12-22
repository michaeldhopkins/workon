//! One walk of a directory that holds a skip entry.
//!
//! The directory is created first, with the source permissions. A child an entry
//! names is left out. A real directory with an entry under it is walked the same
//! way. Anything else is handed whole to the clone the default copy uses.

use std::path::Path;

use super::{
    clone_dir, copied_file, copy_file_straggler, copy_symlink, covered, entry_beneath, warn_unless_silent, CopyCtx,
};

pub(super) fn copy_partial(ctx: &mut CopyCtx<'_>, rel: &str, src: &Path, dst: &Path) -> bool {
    let meta = match std::fs::symlink_metadata(src) {
        Ok(meta) => meta,
        Err(err) => {
            warn_unless_silent(ctx, &format!("could not copy {rel}: {err}"));
            return false;
        }
    };
    if meta.is_dir() {
        return walk_skipped(ctx, rel, src, dst, &meta);
    }
    // A link is not opened. An entry written as though it were inside matches nothing.
    hand_whole(ctx, rel, src, dst, meta.file_type())
}

fn walk_skipped(ctx: &mut CopyCtx<'_>, rel: &str, src: &Path, dst: &Path, meta: &std::fs::Metadata) -> bool {
    if std::fs::symlink_metadata(dst).is_err() {
        match create_with_mode(dst, meta) {
            Ok(()) => {}
            Err(err) => {
                warn_unless_silent(ctx, &format!("could not clone dir {rel}: {err}"));
                return false;
            }
        }
    }
    let mut children = match std::fs::read_dir(src).and_then(|read| read.collect::<std::io::Result<Vec<_>>>()) {
        Ok(children) => children,
        Err(err) => {
            warn_unless_silent(ctx, &format!("could not clone dir {rel}: {err}"));
            return false;
        }
    };
    children.sort_by_key(|child| child.file_name());
    for child in children {
        if ctx.cancelled.load(std::sync::atomic::Ordering::Relaxed) {
            return true;
        }
        copy_child(ctx, rel, &child);
    }
    true
}

fn copy_child(ctx: &mut CopyCtx<'_>, parent: &str, child: &std::fs::DirEntry) {
    let rel = format!("{parent}/{}", child.file_name().to_string_lossy());
    let src = ctx.project_dir.join(&rel);
    let dst = ctx.ws_dir.join(&rel);
    let meta = match std::fs::symlink_metadata(&src) {
        Ok(meta) => meta,
        Err(err) => {
            warn_unless_silent(ctx, &format!("could not copy {rel}: {err}"));
            return;
        }
    };
    if covered(&rel, ctx.entries) {
        mark_skipped(ctx, &rel, &src);
        return;
    }
    if meta.is_dir() && entry_beneath(&rel, ctx.entries) {
        let _ = walk_skipped(ctx, &rel, &src, &dst, &meta);
        return;
    }
    if std::fs::symlink_metadata(&dst).is_ok() {
        return;
    }
    let _ = hand_whole(ctx, &rel, &src, &dst, meta.file_type());
}

/// A directory, empty or not, goes to `clone_tree`. A file is copied. A link,
/// dangling or not, is recreated as a link.
fn hand_whole(ctx: &CopyCtx<'_>, rel: &str, src: &Path, dst: &Path, ft: std::fs::FileType) -> bool {
    if ft.is_symlink() {
        return copied_file(ctx, rel, copy_symlink(src, dst));
    }
    if ft.is_dir() {
        return clone_dir(ctx, rel, src, dst);
    }
    if ft.is_file() {
        return copy_file_straggler(ctx, rel, src, dst);
    }
    false
}

fn create_with_mode(dst: &Path, meta: &std::fs::Metadata) -> std::io::Result<()> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::create_dir(dst)?;
    std::fs::set_permissions(dst, meta.permissions())
}

fn mark_skipped(ctx: &mut CopyCtx<'_>, rel: &str, src: &Path) {
    for (hit, entry) in ctx.matched.iter_mut().zip(ctx.entries.iter()) {
        if *hit {
            continue;
        }
        if crate::skip_copy::covers(&entry.path, rel) {
            *hit = true;
        } else if let Some(rest) = entry.path.strip_prefix(rel).and_then(|rest| rest.strip_prefix('/')) {
            *hit = lexical_exists(src, rest);
        }
    }
}

/// `rel` exists under `root` without following a symlink. A link along the way
/// is not a match, so an entry written inside a link matches nothing.
fn lexical_exists(root: &Path, rel: &str) -> bool {
    let mut cur = root.to_path_buf();
    let parts: Vec<&str> = rel.split('/').filter(|part| !part.is_empty()).collect();
    for (i, part) in parts.iter().enumerate() {
        cur.push(part);
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() && i + 1 != parts.len() => return false,
            Ok(_) => {}
            Err(_) => return false,
        }
    }
    !parts.is_empty()
}
