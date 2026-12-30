//! `workon for`: read or edit the `for` labels recorded in a workspace's `.workon.json`.

use std::path::Path;

use anyhow::{bail, Context, Result};

use crate::{discover, generated, labels, renamed, workspace};

/// `workon for [REF] [--add TEXT]... [--remove TEXT]...`:
/// prints the workspace's labels one per line when neither flag is given;
/// otherwise updates `.workon.json` under a lock through the same sealing
/// writer that maintains `meta_sha256`.
pub fn cmd_for(reference: Option<&str>, add: &[String], remove: &[String]) -> Result<()> {
    for label in add {
        labels::validate_label(label)?;
    }
    if !add.is_empty() {
        crate::check_for_labels(add, crate::for_policy::When::Add)?;
    }
    let ws_dir = workspace::resolve_ws_dir(reference)?;
    assert_workspace_dir(&ws_dir)?;
    if add.is_empty() && remove.is_empty() {
        let meta = generated::read_meta(&ws_dir);
        for label in &meta.for_labels {
            println!("{label}");
        }
        return Ok(());
    }
    generated::update_meta(&ws_dir, |meta| {
        meta.for_labels = labels::apply_label_changes(&meta.for_labels, add, remove)?;
        Ok(())
    })?;
    Ok(())
}

/// Confirm `ws_dir` is a workon workspace (a direct child of `~/.worktrees`
/// other than `.kept`, or a moved secondary workspace whose `.workon.json`
/// records an origin directly under `~/.worktrees`).
fn assert_workspace_dir(ws_dir: &Path) -> Result<()> {
    let worktrees = discover::worktrees_dir()?;
    assert_workspace_dir_in(&worktrees, ws_dir)
}

fn assert_workspace_dir_in(worktrees: &Path, ws_dir: &Path) -> Result<()> {
    let root = std::fs::canonicalize(worktrees).with_context(|| format!("{} does not exist", worktrees.display()))?;
    let target =
        std::fs::canonicalize(ws_dir).with_context(|| format!("cannot resolve workspace path {}", ws_dir.display()))?;
    let refuse = || bail!("refusing to operate on {} — not a workspace under {}", target.display(), root.display());

    if target.parent() == Some(root.as_path()) && !target.file_name().is_some_and(discover::is_reserved_child) {
        return Ok(());
    }
    if target.starts_with(&root) {
        return refuse();
    }
    if !renamed::is_secondary_workspace_root(&target) {
        return refuse();
    }
    let record = renamed::read_record(&target);
    if !record.has_meta {
        return refuse();
    }
    let Some(origin) = record.origin_dir.as_deref() else {
        return refuse();
    };
    if !renamed::is_direct_child_origin(&root, origin) {
        return refuse();
    }
    if let Some(git_origin) = record.git_origin.as_deref()
        && !renamed::is_direct_child_origin(&root, git_origin)
    {
        return refuse();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assert_workspace_dir_in_accepts_direct_child_and_refuses_kept_nested_and_outside() {
        let tmp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(tmp.path()).unwrap();
        let root = base.join("worktrees");
        let ws = root.join("proj-ws-123456");
        let nested = ws.join("sub");
        let kept = root.join(discover::KEPT_DIR);
        let outside = base.join("outside");
        for dir in [&ws, &nested, &kept, &outside] {
            std::fs::create_dir_all(dir).unwrap();
        }

        assert!(assert_workspace_dir_in(&root, &ws).is_ok());
        assert!(assert_workspace_dir_in(&root, &root).is_err());
        assert!(assert_workspace_dir_in(&root, &nested).is_err());
        assert!(assert_workspace_dir_in(&root, &kept).is_err());
        assert!(assert_workspace_dir_in(&root, &outside).is_err());
    }
}
