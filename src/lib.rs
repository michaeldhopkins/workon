//! Library surface of the `workon` crate. The binary (`main.rs`) is a thin
//! shim over these modules, and `examples/generate_assets.rs` reaches
//! `cli::Cli` through here to render the man page and completion scripts.

mod admin;
pub mod agent;
pub mod background;
pub mod claude_trust;
pub mod cli;
mod copy_ignored;
mod copy_policy;
pub mod emit;
mod worktree_include;
pub use copy_ignored::{check_for_labels, check_skip_copy};
pub mod deps;
mod destroy;
mod destroy_report;
pub mod discover;
mod disposable;
mod divergence;
mod evaluate;
pub mod exec;
mod for_cmd;
pub mod for_policy;
mod forget_hint;
mod generated;
pub mod home;
mod ignored;
mod kept;
pub mod labels;
pub mod layout;
mod leftover;
mod list;
pub mod mise_configs;
pub mod mise_env;
pub mod mux;
mod nested;
mod nocopy;
pub mod not_ready;
mod parallel;
pub mod predestroy;
pub mod provision;
pub mod rails_launch;
pub mod registered;
mod remade;
pub mod removal;
mod renamed;
pub mod resolve;
mod save_prompt;
pub mod session;
mod skip_copy;
mod spawn_retry;
mod stale;
mod teardown_words;
pub mod trust;
mod unmerged;
pub mod vcs;
pub mod workspace;
mod ws_write;
mod zellij_reply;

#[cfg(fuzzing)]
#[doc(hidden)]
pub mod fuzz_api;

/// The stand-in scripts tests write and then run, in one place so they are all
/// written clear of the fork race (see [`executable`]).
#[cfg(test)]
pub(crate) mod stand_in {
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::Command;

    /// An executable script at `path` holding `contents`, written by a
    /// short-lived `sh` of its own rather than by this process.
    ///
    /// Written by this process, the script would be open for writing inside it
    /// for a moment, and any child a sibling test thread forks in that window
    /// inherits the write descriptor and holds it until the child execs — so a
    /// stand-in run right away can fail with Linux's ETXTBSY, "Text file
    /// busy" (macOS does not show the race). No process forks from the writer,
    /// and a stand-in runs only after the writer has exited, so the descriptor
    /// is held by nothing a fork can carry it in: the race cannot happen.
    /// `printf` is a shell builtin, so the writer needs nothing but `/bin/sh`.
    pub(crate) fn write(path: &Path, contents: &str) {
        let status = Command::new("/bin/sh")
            .args(["-c", "printf %s \"$WORKON_STAND_IN\" > \"$1\"", "workon stand-in writer"])
            .arg(path)
            .env("WORKON_STAND_IN", contents)
            .status()
            .unwrap_or_else(|e| panic!("spawning the writer of {}: {e}", path.display()));
        assert!(status.success(), "writing {}: {status}", path.display());
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("making {} executable: {e}", path.display()));
    }
}
