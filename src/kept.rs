//! Moving files too large to save out of a workspace before it is deleted, into
//! `~/.worktrees/.kept/<ws_id>/`.

use std::path::{Component, Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::discover::KEPT_DIR;
use crate::vcs::record::sanitize_single_line;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Moved {
    pub folder: PathBuf,
    pub files: Vec<MovedFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MovedFile {
    /// Path relative to the workspace, and to [`Moved::folder`].
    pub name: String,
    pub bytes: u64,
}

impl Moved {
    pub(crate) fn paths(&self) -> Vec<String> {
        self.files.iter().map(|f| self.folder.join(&f.name).to_string_lossy().into_owned()).collect()
    }
}

/// Move `files` (relative to `ws_dir`) into a new folder under `worktrees`.
/// `moved` lists what has left the workspace even when a later move fails.
pub(crate) fn move_out(
    worktrees: &Path,
    ws_dir: &Path,
    ws_id: &str,
    files: &[String],
    moved: &mut Moved,
) -> Result<()> {
    move_with(worktrees, ws_dir, ws_id, files, moved, |from, to| std::fs::rename(from, to))
}

fn move_with(
    worktrees: &Path,
    ws_dir: &Path,
    ws_id: &str,
    files: &[String],
    moved: &mut Moved,
    rename: impl Fn(&Path, &Path) -> std::io::Result<()>,
) -> Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    moved.folder = new_folder(&worktrees.join(KEPT_DIR), ws_id)?;
    for name in files {
        let shown = sanitize_single_line(name);
        if !Path::new(name).components().all(|c| matches!(c, Component::Normal(_))) {
            bail!("cannot move {shown}: it is not a path inside the workspace");
        }
        let from = ws_dir.join(name);
        let meta = std::fs::symlink_metadata(&from).with_context(|| format!("cannot move {shown}"))?;
        if meta.is_dir() {
            bail!("cannot move {shown}: it is a directory");
        }
        let to = moved.folder.join(name);
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).with_context(|| format!("cannot move {shown}"))?;
        }
        if let Err(err) = rename(&from, &to) {
            if moved.files.is_empty() {
                let _ = std::fs::remove_dir(&moved.folder);
            }
            let folder = sanitize_single_line(&moved.folder.display().to_string());
            if err.kind() == std::io::ErrorKind::CrossesDevices {
                bail!("cannot move {shown} to {folder}: it is on another disk");
            }
            bail!("cannot move {shown} to {folder}: {err}");
        }
        moved.files.push(MovedFile { name: name.clone(), bytes: meta.len() });
    }
    Ok(())
}

/// A folder that did not exist before, so nothing kept earlier is overwritten.
fn new_folder(root: &Path, ws_id: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(root).with_context(|| format!("cannot create {}", root.display()))?;
    let base = ws_id.replace('/', "-");
    let mut number = 1_u32;
    loop {
        let folder = root.join(if number == 1 { base.clone() } else { format!("{base}-{number}") });
        match std::fs::create_dir(&folder) {
            Ok(()) => return Ok(folder),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => number += 1,
            Err(err) => return Err(err).with_context(|| format!("cannot create {}", folder.display())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace(root: &Path, name: &str, body: &str) -> PathBuf {
        let ws = root.join(name);
        std::fs::create_dir_all(ws.join("new dir")).unwrap();
        std::fs::write(ws.join("new dir/big dump.sql"), body).unwrap();
        ws
    }

    #[test]
    fn a_second_destroy_of_the_same_name_does_not_overwrite() {
        let root = tempfile::tempdir().unwrap();
        let files = ["new dir/big dump.sql".to_string()];
        let mut first = Moved::default();
        move_out(root.path(), &workspace(root.path(), "a", "one"), "ws", &files, &mut first).unwrap();
        let mut second = Moved::default();
        move_out(root.path(), &workspace(root.path(), "b", "two"), "ws", &files, &mut second).unwrap();
        assert_eq!(second.folder, root.path().join(".kept/ws-2"));
        assert_eq!(std::fs::read_to_string(first.folder.join(&files[0])).unwrap(), "one");
        assert_eq!(std::fs::read_to_string(second.folder.join(&files[0])).unwrap(), "two");
    }

    #[test]
    fn a_folder_that_cannot_be_made_is_an_error_not_another_number() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().to_path_buf();
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || send.send(new_folder(&path, &"n".repeat(300)).is_err()));
        assert_eq!(receive.recv_timeout(std::time::Duration::from_secs(10)), Ok(true));
    }

    #[test]
    fn a_symlink_is_moved_and_its_target_is_left_where_it_is() {
        let root = tempfile::tempdir().unwrap();
        let ws = workspace(root.path(), "a", "body");
        let target = root.path().join("target");
        std::fs::write(&target, "outside").unwrap();
        std::os::unix::fs::symlink(&target, ws.join("link")).unwrap();
        let mut moved = Moved::default();
        move_out(root.path(), &ws, "ws", &["link".to_string()], &mut moved).unwrap();
        assert_eq!(std::fs::read_link(moved.folder.join("link")).unwrap(), target);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "outside");
        assert!(std::fs::symlink_metadata(ws.join("link")).is_err());
    }

    #[test]
    fn another_disk_is_an_error_that_leaves_the_file() {
        let root = tempfile::tempdir().unwrap();
        let ws = workspace(root.path(), "a", "body");
        let files = ["new dir/big dump.sql".to_string()];
        let mut moved = Moved::default();
        let err =
            move_with(
                root.path(),
                &ws,
                "ws",
                &files,
                &mut moved,
                |_, _| Err(std::io::ErrorKind::CrossesDevices.into()),
            )
            .unwrap_err()
            .to_string();
        assert!(err.contains("it is on another disk"), "{err}");
        assert!(ws.join(&files[0]).is_file() && moved.files.is_empty());
    }

    #[test]
    fn a_path_leading_outside_the_workspace_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let ws = workspace(root.path(), "a", "body");
        let mut moved = Moved::default();
        assert!(move_out(root.path(), &ws, "ws", &["../a".to_string()], &mut moved).is_err());
    }
}
