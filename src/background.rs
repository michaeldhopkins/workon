//! Work handed to a process that may outlive workon.
//!
//! These go through `std::process::Command`, not procpilot: since procpilot 0.9.0, dropping a
//! `SpawnedProcess` kills the child, which would stop a background deletion the moment its
//! handle went out of scope.
//!
//! The child is `/bin/sh`, in its own process group, and it runs `rm` from `PATH`. On success
//! it removes any earlier failure record and the clearance record. On failure it writes the
//! failure record itself, so the note is not lost when this process has already exited. The
//! waiter only reaps the child; it does not decide whether the delete worked.

use std::io;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;

/// `rm` from PATH, then record the outcome. `$1` is the directory, `$2` the
/// failure record, `$3` the clearance record (empty when there is none).
const DELETE_SCRIPT: &str = r#"
target=$1
fail_record=$2
clear_record=$3
err=$(rm -rf -- "$target" 2>&1)
status=$?
if [ "$status" -eq 0 ] && [ ! -e "$target" ]; then
  if [ -n "$fail_record" ]; then
    /bin/rm -f -- "$fail_record"
  fi
  if [ -n "$clear_record" ]; then
    /bin/rm -f -- "$clear_record"
  fi
  exit 0
fi
if [ -z "$fail_record" ]; then
  exit 0
fi
mkdir -p -- "$(dirname -- "$fail_record")"
tmp="${fail_record}.writing"
{
  printf '%s\n' "$target"
  printf '%s\n' "$err"
  if [ -z "$err" ]; then
    printf 'rm exited %s\n' "$status"
  fi
} > "$tmp"
mv -f "$tmp" "$fail_record"
exit 0
"#;

/// Starts `rm -rf <dir>` and returns without waiting, so the user gets their shell back while
/// the OS finishes the deletion. If workon exits first, the deletion carries on. A failure is
/// written beside the workspaces folder for the next command to show.
pub fn remove_dir_in_background(dir: &Path) -> io::Result<()> {
    let fail_record = crate::delete_failure::record_path(dir).unwrap_or_default();
    let clear_record = crate::cleared::record_path(dir).unwrap_or_default();
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg(DELETE_SCRIPT).arg("workon-delete").arg(dir).arg(&fail_record).arg(&clear_record);
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if dir.is_absolute() {
        // Leave `dir` before deleting it in case workon itself ran from inside it.
        cmd.current_dir(dir.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("/")));
    }
    // Move the child out of a PTY session leader's foreground process group so
    // exiting `workon -w` does not SIGHUP the cleanup before it runs.
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd.spawn()?;
    // Reaped on a side thread so a long-lived caller is not left with a zombie.
    // The script records a failure itself; this wait does not hide it.
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn the_directory_is_gone_after_the_call_returns() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("ws");
        std::fs::create_dir_all(dir.join("nested/deeper")).unwrap();
        std::fs::write(dir.join("nested/deeper/file"), "x").unwrap();

        remove_dir_in_background(&dir).unwrap();

        let deadline = Instant::now() + Duration::from_secs(10);
        while dir.exists() {
            assert!(Instant::now() < deadline, "{} was never removed", dir.display());
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn a_missing_directory_is_not_an_error() {
        let root = tempfile::tempdir().unwrap();
        remove_dir_in_background(&root.path().join("never-existed")).unwrap();
    }
}
