//! The one way workon writes a file in a workspace that the copy has filled.
//!
//! A workspace can hold links that lead anywhere: copied ones and committed
//! ones. A write therefore never opens its destination. It goes to a temporary
//! file beside it which is renamed over it, so a link there is replaced, and a
//! destination whose folder leads outside the workspace is refused.

use std::io::{self, Write};
use std::path::Path;

/// `true` when `path` exists and really lies in `ws_dir`, links followed.
pub(crate) fn lies_within(ws_dir: &Path, path: &Path) -> bool {
    match (path.canonicalize(), ws_dir.canonicalize()) {
        (Ok(path), Ok(root)) => path.starts_with(root),
        _ => false,
    }
}

/// Replace `path` with a regular file holding `bytes`. It takes the mode of the
/// file `path` showed before, or `new_mode` (less the umask) when there was none.
pub(crate) fn write(ws_dir: &Path, path: &Path, bytes: &[u8], new_mode: u32) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| lies_within(ws_dir, parent))
        .ok_or_else(|| io::Error::new(io::ErrorKind::PermissionDenied, "its folder leads outside the workspace"))?;
    #[cfg(unix)]
    let builder = {
        let mut builder = tempfile::Builder::new();
        builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(new_mode));
        builder
    };
    #[cfg(not(unix))]
    let builder = {
        let _ = new_mode;
        tempfile::Builder::new()
    };
    let mut file = builder.tempfile_in(parent)?;
    file.write_all(bytes)?;
    if let Ok(before) = std::fs::metadata(path)
        && before.is_file()
    {
        file.as_file().set_permissions(before.permissions())?;
    }
    file.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{symlink, PermissionsExt};

    use super::*;

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn a_link_is_replaced_by_a_file_with_the_mode_it_showed() {
        let tmp = tempfile::tempdir().unwrap();
        let (ws, target) = (tmp.path().join("ws"), tmp.path().join("target"));
        std::fs::create_dir(&ws).unwrap();
        std::fs::write(&target, "old").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).unwrap();
        symlink(&target, ws.join("file")).unwrap();

        write(&ws, &ws.join("file"), b"new", 0o600).unwrap();

        assert!(std::fs::symlink_metadata(ws.join("file")).unwrap().is_file());
        assert_eq!(std::fs::read_to_string(ws.join("file")).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
        assert_eq!(mode(&ws.join("file")), 0o640);
    }

    #[test]
    fn a_new_file_takes_the_mode_asked_for() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), &tmp.path().join("file"), b"x", 0o600).unwrap();
        assert_eq!(mode(&tmp.path().join("file")), 0o600);
    }

    #[test]
    fn a_folder_that_leads_outside_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let (ws, outside) = (tmp.path().join("ws"), tmp.path().join("outside"));
        std::fs::create_dir(&ws).unwrap();
        std::fs::create_dir(&outside).unwrap();
        symlink(&outside, ws.join("folder")).unwrap();

        let err = write(&ws, &ws.join("folder/file"), b"x", 0o600).unwrap_err();

        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert!(!outside.join("file").exists());
    }
}
