//! One walk of a directory that holds a skip entry.
//!
//! The source is read first. The directory is created writable, its children are
//! copied, and it then takes the source mode. A child an entry names is left out.
//! A real directory with an entry under it is walked the same way. Anything else
//! is handed whole to the clone the default copy uses.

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
    // Read first. A mode applied before the children blocks every create, and a
    // failed read must not leave the new directory behind.
    let mut children = match std::fs::read_dir(src).and_then(|read| read.collect::<std::io::Result<Vec<_>>>()) {
        Ok(children) => children,
        Err(err) => {
            warn_unless_silent(ctx, &format!("could not clone dir {rel}: {err}"));
            return false;
        }
    };
    // A link already there is not entered: what is written under it would land where it points.
    if std::fs::symlink_metadata(dst).is_ok_and(|meta| meta.is_symlink()) {
        return false;
    }
    let created = std::fs::symlink_metadata(dst).is_err();
    if created && let Err(err) = create_writable(dst) {
        warn_unless_silent(ctx, &format!("could not clone dir {rel}: {err}"));
        return false;
    }
    children.sort_by_key(|child| child.file_name());
    for child in children {
        if ctx.cancelled.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        copy_child(ctx, rel, dst, &child);
    }
    if created && let Err(err) = std::fs::set_permissions(dst, meta.permissions()) {
        warn_unless_silent(ctx, &format!("could not clone dir {rel}: {err}"));
        return false;
    }
    true
}

fn copy_child(ctx: &mut CopyCtx<'_>, parent: &str, dst_dir: &Path, child: &std::fs::DirEntry) {
    // `rel` is only for matching and warnings. The copy uses the entry's own path.
    let rel = format!("{parent}/{}", child.file_name().to_string_lossy());
    let src = child.path();
    let dst = dst_dir.join(child.file_name());
    let meta = match std::fs::symlink_metadata(&src) {
        Ok(meta) => meta,
        Err(err) => {
            warn_unless_silent(ctx, &format!("could not copy {rel}: {err}"));
            return;
        }
    };
    if covered(&rel, ctx.entries) {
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
        if ctx.seal_links {
            return super::seal::copy_link(ctx, rel, src, dst);
        }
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

fn create_writable(dst: &Path) -> std::io::Result<()> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Readable only by us before the source mode goes on, so a private folder is never open to others.
    #[cfg(unix)]
    {
        let mut builder = std::fs::DirBuilder::new();
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(dst)
    }
    #[cfg(not(unix))]
    std::fs::create_dir(dst)
}

/// `path` lies inside something git listed whole (a nested repository), and it is in
/// `root`. A symlink is not entered, so a path through one
/// matches nothing. Both ways out of the copy ask this before the warning.
pub(super) fn in_source(root: &Path, listed: &[String], path: &str) -> bool {
    listed.iter().any(|file| crate::skip_copy::covers(file, path)) && exists_unfollowed(root, path)
}

fn exists_unfollowed(root: &Path, rel: &str) -> bool {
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
