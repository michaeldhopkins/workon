//! Work handed to a process that may outlive workon.
//!
//! These go through `std::process::Command`, not procpilot: since procpilot 0.9.0, dropping a
//! `SpawnedProcess` kills the child, which would stop a background deletion the moment its
//! handle went out of scope.
//!
//! The child is `sh`, in its own process group, and it runs `rm` from `PATH`. On success
//! it removes the removal's record, and the folders that held both once empty. On failure it
//! leaves the record and writes what `rm` said,
//! so the note is not lost when this process has already exited. Its standard input is the
//! locked record file, so the lock lasts as long as the delete does.

use std::fs::File;
use std::io;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;

/// `$1` is the directory, `$2` the removal's record, `$3` where `rm`'s errors go.
const DELETE_SCRIPT: &str = r#"
target=$1
record=$2
errors=$3
rm -rf -- "$target" 2>"$errors"
status=$?
if [ "$status" -eq 0 ] && [ ! -e "$target" ]; then
  /bin/rm -f -- "$errors" "$record"
  /bin/rmdir -- "${target%/*}" "${record%/*}" 2>/dev/null
  exit 0
fi
[ -s "$errors" ] || printf 'rm exited %s\n' "$status" >"$errors"
exit 1
"#;

/// Runs `rm -rf <dir>`. Without `wait` it returns `true` at once, so the user gets their
/// shell back, and the deletion carries on if workon exits first. With `wait` it returns
/// whether the directory is gone.
pub(crate) fn delete_dir(dir: &Path, record: &Path, errors: &Path, lock: &File, wait: bool) -> io::Result<bool> {
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(DELETE_SCRIPT).arg("workon-delete").arg(dir).arg(record).arg(errors);
    cmd.stdin(Stdio::from(lock.try_clone()?)).stdout(Stdio::null()).stderr(Stdio::null());
    // Leave `dir` before deleting it in case workon itself ran from inside it.
    let outside = dir.parent().and_then(Path::parent).filter(|p| !p.as_os_str().is_empty());
    cmd.current_dir(outside.unwrap_or_else(|| Path::new("/")));
    // Move the child out of a PTY session leader's foreground process group so
    // exiting `workon -w` does not SIGHUP the cleanup before it runs.
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd.spawn()?;
    if wait {
        return Ok(child.wait()?.success());
    }
    // Reaped on a side thread so a long-lived caller is not left with a zombie.
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(true)
}
