//! Copy of a project's gitignored files into a new workspace.
//!
//! Lines under `.jj/` are dropped before the skip list is applied, and a file
//! that already exists in the workspace is left alone. That is what keeps the
//! workspace's own `.jj` and `.git` as the VCS wrote them. The skip list only
//! removes paths from what this copy would otherwise bring across.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{bail, Context, Result};
use vcs_runner::run_git_utf8;

use crate::skip_copy::{self, Entry, SkipHit};

/// What `provision` asks the copy to do. `skip_all` is `--skip-copy-ignored`:
/// the list is not applied, and nothing gitignored is copied.
pub(crate) struct CopyIgnored<'a> {
    pub skip_all: bool,
    pub entries: &'a [Entry],
}

/// Flag paths plus the global config, cleaned. With `skip_all`, flag paths are
/// still checked and the list is then dropped, so the copy is unchanged.
pub(crate) fn resolve(skip_all: bool, flag: &[String]) -> Result<Vec<Entry>> {
    if skip_all {
        skip_copy::combine(flag, &[])?;
        return Ok(Vec::new());
    }
    skip_copy::combine(flag, &config_skip_paths()?)
}

/// `$XDG_CONFIG_HOME/workon/config.toml`, else `~/.config/workon/config.toml`.
pub(crate) fn config_file_from(env: impl Fn(&str) -> Option<String>) -> Result<PathBuf> {
    let base = env("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| env("HOME").map(|home| PathBuf::from(home).join(".config")))
        .context("cannot determine config directory")?;
    Ok(base.join("workon").join("config.toml"))
}

fn config_skip_paths() -> Result<Vec<String>> {
    let path = config_file_from(|name| std::env::var(name).ok())?;
    read_skip_paths(&path)
}

pub(crate) fn read_skip_paths(path: &Path) -> Result<Vec<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => skip_copy::parse_config(&text).with_context(|| format!("could not read {}", path.display())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => bail!("could not read {}: {err}", path.display()),
    }
}

pub(crate) fn copy_gitignored_files(project_dir: &Path, ws_dir: &Path, entries: &[Entry]) -> Result<Vec<SkipHit>> {
    let listed = enumerate_gitignored_files(project_dir)?;
    let hits = skip_copy::report(entries, &listed);
    for line in skip_copy::flag_warnings(entries, &hits) {
        eprintln!("{line}");
    }
    let files = skip_copy::without_skipped(&crate::stale::without_stale_output(&listed), entries);
    if files.is_empty() {
        return Ok(hits);
    }
    let total = files.len();
    // On macOS/APFS, clonefile handles ~20k files/sec. On other platforms
    // the per-file reflink fallback is closer to ~3k files/sec.
    let rate = if cfg!(target_os = "macos") { 20_000 } else { 3_000 };
    let est_secs = total / rate;
    if est_secs >= 2 {
        eprintln!("Cloning {total} gitignored files (~{est_secs}s, skip with --skip-copy-ignored)...");
    } else {
        eprintln!("Cloning {total} gitignored files (skip with --skip-copy-ignored)...");
    }
    let cancelled = AtomicBool::new(false);
    let silent = AtomicBool::new(false);
    do_copy_files(project_dir, ws_dir, &files, &cancelled, &silent, entries);
    Ok(hits)
}

pub(crate) fn enumerate_gitignored_files(project_dir: &Path) -> Result<Vec<String>> {
    let stdout = run_git_utf8(project_dir, &["ls-files", "--others", "--ignored", "--exclude-standard"])
        .map_err(|err| anyhow::anyhow!("failed to list gitignored files: {err}"))?;

    Ok(stdout
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with(".jj/"))
        .map(|line| line.strip_suffix('/').unwrap_or(line).to_string())
        .collect())
}

pub(crate) fn do_copy_files(
    project_dir: &Path,
    ws_dir: &Path,
    files: &[String],
    cancelled: &AtomicBool,
    silent: &AtomicBool,
    entries: &[Entry],
) {
    let total = files.len();

    // Collect unique first-level path components (dirs and root files).
    let mut top_level: Vec<String> = files
        .iter()
        .map(|line| match line.find('/') {
            Some(i) => line[..i].to_string(),
            None => line.clone(),
        })
        .collect();
    top_level.sort_unstable();
    top_level.dedup();

    let opts = clonetree::Options::new();
    let mut cloned: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for name in &top_level {
        if cancelled.load(Ordering::Relaxed) {
            return;
        }

        let src = project_dir.join(name);
        let dst = ws_dir.join(name);

        if dst.exists() {
            continue;
        }

        if src.is_dir() {
            // A whole-directory clone would copy skipped files that are no longer in `files`.
            if !skip_copy::blocks_clone(name, entries) && clonetree::clone_tree(&src, &dst, &opts).is_ok() {
                cloned.insert(name);
            }
        } else if src.is_file() && std::fs::copy(&src, &dst).is_ok() {
            cloned.insert(name);
        }
    }

    // Copy any stragglers whose top-level clone failed.
    let stragglers: Vec<&str> = files
        .iter()
        .filter(|line| {
            let top = match line.find('/') {
                Some(i) => &line[..i],
                None => line.as_str(),
            };
            !cloned.contains(top)
        })
        .map(String::as_str)
        .collect();

    let mut copied = 0usize;
    for rel_path in &stragglers {
        if cancelled.load(Ordering::Relaxed) {
            return;
        }

        let dst = ws_dir.join(rel_path);
        if dst.exists() {
            continue;
        }
        let src = project_dir.join(rel_path);
        if src.is_dir() {
            // Nested git repos (e.g. bundler git gem checkouts) appear as
            // directory entries in `git ls-files --others`. Clone them whole,
            // unless a skip entry is that directory or inside it.
            if skip_copy::blocks_clone(rel_path, entries) {
                continue;
            }
            if let Some(parent) = dst.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            match clonetree::clone_tree(&src, &dst, &opts) {
                Ok(()) => copied += 1,
                Err(err) => {
                    if !silent.load(Ordering::Relaxed) {
                        eprintln!("\rWarning: could not clone dir {rel_path}: {err}");
                    }
                }
            }
        } else if src.is_file() {
            if let Some(parent) = dst.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Err(err) = std::fs::copy(&src, &dst) {
                if !silent.load(Ordering::Relaxed) {
                    eprintln!("\rWarning: could not copy {rel_path}: {err}");
                }
            } else {
                copied += 1;
            }
        }
    }

    if !silent.load(Ordering::Relaxed) {
        eprintln!("Cloned {total} gitignored files ({} dirs cloned, {copied} copied individually)", cloned.len());
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;
    use std::path::Path;
    use std::process::{Command, Stdio};

    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(args)
            .current_dir(dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} in {}", dir.display());
    }

    /// A git repo with `gitignore` committed, ready for ignored files to be written.
    fn repo(root: &Path, gitignore: &str) -> PathBuf {
        let project = root.join("project");
        std::fs::create_dir_all(&project).unwrap();
        git(&project, &["init", "-q"]);
        git(&project, &["config", "user.email", "t@example.com"]);
        git(&project, &["config", "user.name", "Tester"]);
        std::fs::write(project.join(".gitignore"), gitignore).unwrap();
        std::fs::write(project.join("tracked.txt"), "tracked").unwrap();
        git(&project, &["add", ".gitignore", "tracked.txt"]);
        git(&project, &["commit", "-q", "-m", "init"]);
        project
    }

    fn write(path: &Path, body: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, body).unwrap();
    }

    fn copied(project: &Path, entries: &[String]) -> (tempfile::TempDir, PathBuf) {
        let ws_tmp = tempfile::tempdir().unwrap();
        let ws = ws_tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let list = skip_copy::combine(entries, &[]).unwrap();
        copy_gitignored_files(project, &ws, &list).unwrap();
        (ws_tmp, ws)
    }

    #[test]
    fn a_skipped_file_is_left_behind_and_its_sibling_is_copied() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "secret.key\nother.key\n");
        write(&project.join("secret.key"), "hidden");
        write(&project.join("other.key"), "kept");

        let (_hold, ws) = copied(&project, &["./secret.key/".into()]);
        assert!(!ws.join("secret.key").exists(), "the named file is not copied");
        assert_eq!(std::fs::read_to_string(ws.join("other.key")).unwrap(), "kept");
    }

    #[test]
    fn a_skipped_directory_is_left_behind() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "target/\nnotes.txt\n");
        write(&project.join("target/debug/app"), "binary");
        write(&project.join("notes.txt"), "note");

        let (_hold, ws) = copied(&project, &["target".into()]);
        assert!(!ws.join("target").exists(), "the directory and everything under it stay behind");
        assert_eq!(std::fs::read_to_string(ws.join("notes.txt")).unwrap(), "note");
    }

    #[test]
    fn target_does_not_match_target2() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "target/\ntarget2/\n");
        write(&project.join("target/app"), "no");
        write(&project.join("target2/app"), "yes");

        let (_hold, ws) = copied(&project, &["target".into()]);
        assert!(!ws.join("target").exists());
        assert_eq!(std::fs::read_to_string(ws.join("target2/app")).unwrap(), "yes");
    }

    #[test]
    fn a_nested_skip_leaves_the_sibling_file() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "build/\n");
        write(&project.join("build/out.o"), "object");
        write(&project.join("build/sub/lib.a"), "archive");

        let (_hold, ws) = copied(&project, &["build/sub".into()]);
        assert_eq!(std::fs::read_to_string(ws.join("build/out.o")).unwrap(), "object");
        assert!(!ws.join("build/sub").exists(), "the nested directory must not ride along in a clone of build/");
    }

    #[test]
    fn a_symlink_is_matched_by_its_own_path() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "secret.key\nlink\n");
        write(&project.join("secret.key"), "hidden");
        symlink("secret.key", project.join("link")).unwrap();

        let (_hold, ws) = copied(&project, &["secret.key".into()]);
        assert!(!ws.join("secret.key").exists());
        assert_eq!(std::fs::read_to_string(ws.join("link")).unwrap(), "hidden", "the link's path is not secret.key");
    }

    #[test]
    fn the_skip_list_does_not_copy_or_remove_jj() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), ".jj/\nsecret.key\n");
        write(&project.join(".jj/repo/store"), "source");
        write(&project.join("secret.key"), "hidden");
        let ws_tmp = tempfile::tempdir().unwrap();
        let ws = ws_tmp.path().join("ws");
        std::fs::create_dir_all(ws.join(".jj/working_copy")).unwrap();
        write(&ws.join(".jj/working_copy/checkout"), "workspace");

        let entries = skip_copy::combine(&["secret.key".into()], &[]).unwrap();
        copy_gitignored_files(&project, &ws, &entries).unwrap();

        assert!(!ws.join("secret.key").exists());
        assert!(!ws.join(".jj/repo").exists(), ".jj from the project is not copied");
        assert_eq!(std::fs::read_to_string(ws.join(".jj/working_copy/checkout")).unwrap(), "workspace");
    }

    #[test]
    fn a_missing_config_file_is_an_empty_list_and_a_written_one_is_read() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        assert!(read_skip_paths(&path).unwrap().is_empty());
        std::fs::write(&path, "skip_copy = [\"target\"]\n").unwrap();
        assert_eq!(read_skip_paths(&path).unwrap(), ["target"]);
        std::fs::write(&path, "skip_copy = [\"/tmp\"]\n").unwrap();
        let entries = skip_copy::combine(&["notes.txt".into()], &read_skip_paths(&path).unwrap());
        let err = entries.unwrap_err().to_string();
        assert!(err.contains("absolute"), "{err}");
    }

    #[test]
    fn config_dir_prefers_xdg_then_home() {
        let env = |name: &str| match name {
            "XDG_CONFIG_HOME" => Some("/xdg".into()),
            "HOME" => Some("/example-home".into()),
            _ => None,
        };
        assert_eq!(config_file_from(env).unwrap(), PathBuf::from("/xdg/workon/config.toml"));
        let home = |name: &str| (name == "HOME").then(|| "/example-home".into());
        assert_eq!(config_file_from(home).unwrap(), PathBuf::from("/example-home/.config/workon/config.toml"));
        let err = config_file_from(|_| None).unwrap_err().to_string();
        assert!(err.contains("cannot determine config directory"), "{err}");
    }

    #[test]
    fn skip_all_checks_a_flag_and_then_drops_the_list() {
        let err = resolve(true, &["../secret".into()]).unwrap_err().to_string();
        assert!(err.contains(".."), "{err}");
        assert!(resolve(true, &["target".into()]).unwrap().is_empty());
    }
}
