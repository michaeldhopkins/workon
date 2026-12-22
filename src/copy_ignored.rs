//! Copy of a project's gitignored files into a new workspace.
//!
//! Lines under `.jj/` are dropped before the skip list is applied, and a file
//! that already exists in the workspace is left alone. That is what keeps the
//! workspace's own `.jj` and `.git` as the VCS wrote them. The skip list only
//! removes paths from what this copy would otherwise bring across.

use std::collections::HashSet;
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

/// Refuse a skip path that is empty, absolute, or contains `..`.
///
/// `create` and `-w` call this before version control is initialized, which
/// would otherwise create `.jj` in a git-only repository.
pub fn check_skip_copy(skip_all: bool, flag: &[String]) -> Result<()> {
    resolve(skip_all, flag)?;
    Ok(())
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
    // One list for the report and the copy. A nested repository is one directory
    // in git's listing; open it only when a skip entry lies inside it.
    let (expanded, symlinks) = expand_listed(project_dir, &listed, entries);
    let hits = skip_copy::report(entries, &expanded);
    for line in skip_copy::flag_warnings(entries, &hits) {
        eprintln!("{line}");
    }
    let files = skip_copy::without_skipped(&crate::stale::without_stale_output(&expanded), entries);
    if files.is_empty() {
        return Ok(hits);
    }
    announce_copy(files.len());
    let cancelled = AtomicBool::new(false);
    let silent = AtomicBool::new(false);
    do_copy_files(project_dir, ws_dir, &files, &cancelled, &silent, entries, &symlinks);
    Ok(hits)
}

fn announce_copy(total: usize) {
    // On macOS/APFS, clonefile handles ~20k files/sec. On other platforms
    // the per-file reflink fallback is closer to ~3k files/sec.
    let rate = if cfg!(target_os = "macos") { 20_000 } else { 3_000 };
    let est_secs = total / rate;
    if est_secs >= 2 {
        eprintln!("Cloning {total} gitignored files (~{est_secs}s, skip with --skip-copy-ignored)...");
    } else {
        eprintln!("Cloning {total} gitignored files (skip with --skip-copy-ignored)...");
    }
}

/// `entry` is strictly inside `dir`. `vendor` does not contain `vendor2`.
fn lies_beneath(dir: &str, entry: &str) -> bool {
    entry.strip_prefix(dir).is_some_and(|rest| rest.starts_with('/'))
}

fn entry_beneath(dir: &str, entries: &[Entry]) -> bool {
    entries.iter().any(|entry| lies_beneath(dir, &entry.path))
}

/// Replace a listed real directory with the files inside it when a skip entry
/// lies strictly inside that directory. A symlink is never opened.
fn expand_listed(project: &Path, listed: &[String], entries: &[Entry]) -> (Vec<String>, HashSet<String>) {
    let mut files = Vec::new();
    let mut symlinks = HashSet::new();
    for path in listed {
        expand_one(project, path, entries, &mut files, &mut symlinks);
    }
    (files, symlinks)
}

fn expand_one(project: &Path, path: &str, entries: &[Entry], files: &mut Vec<String>, symlinks: &mut HashSet<String>) {
    let Ok(meta) = std::fs::symlink_metadata(project.join(path)) else {
        files.push(path.to_string());
        return;
    };
    if meta.file_type().is_symlink() {
        // An entry written as though it were inside the link matches nothing,
        // and the link itself is what gets copied.
        if entry_beneath(path, entries) {
            symlinks.insert(path.to_string());
        }
        files.push(path.to_string());
        return;
    }
    if meta.is_dir() && entry_beneath(path, entries) {
        match walk_real_dir(project, path) {
            Ok((walked, links)) => {
                files.extend(walked);
                symlinks.extend(links);
            }
            Err(_) => files.push(path.to_string()),
        }
        return;
    }
    files.push(path.to_string());
}

/// Files and symlinks under `rel`, which is a real directory. An empty directory
/// is kept as itself so a skip of that path still matches. Symlinks are leaves.
fn walk_real_dir(project: &Path, rel: &str) -> std::io::Result<(Vec<String>, HashSet<String>)> {
    let mut files = Vec::new();
    let mut symlinks = HashSet::new();
    walk_children(project, rel, &mut files, &mut symlinks)?;
    if files.is_empty() {
        files.push(rel.to_string());
    }
    Ok((files, symlinks))
}

fn walk_children(
    project: &Path,
    rel: &str,
    files: &mut Vec<String>,
    symlinks: &mut HashSet<String>,
) -> std::io::Result<()> {
    let mut entries = std::fs::read_dir(project.join(rel))?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        record_child(project, rel, &entry, files, symlinks)?;
    }
    Ok(())
}

fn record_child(
    project: &Path,
    parent: &str,
    entry: &std::fs::DirEntry,
    files: &mut Vec<String>,
    symlinks: &mut HashSet<String>,
) -> std::io::Result<()> {
    let child = format!("{parent}/{}", entry.file_name().to_string_lossy());
    let file_type = entry.file_type()?;
    if file_type.is_symlink() {
        symlinks.insert(child.clone());
        files.push(child);
        return Ok(());
    }
    if file_type.is_dir() {
        let before = files.len();
        walk_children(project, &child, files, symlinks)?;
        if files.len() == before {
            files.push(child);
        }
        return Ok(());
    }
    files.push(child);
    Ok(())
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
    symlinks: &HashSet<String>,
) {
    let total = files.len();
    let ctx = CopyCtx { project_dir, ws_dir, entries, symlinks, cancelled, silent, opts: clonetree::Options::new() };
    let top_level = top_level_names(files);
    let mut cloned: HashSet<&str> = HashSet::new();
    for name in &top_level {
        if ctx.cancelled.load(Ordering::Relaxed) {
            return;
        }
        if copy_top(&ctx, name) {
            cloned.insert(name);
        }
    }
    let Some(copied) = copy_stragglers(&ctx, files, &cloned) else {
        return;
    };
    if !ctx.silent.load(Ordering::Relaxed) {
        eprintln!("Cloned {total} gitignored files ({} dirs cloned, {copied} copied individually)", cloned.len());
    }
}

struct CopyCtx<'a> {
    project_dir: &'a Path,
    ws_dir: &'a Path,
    entries: &'a [Entry],
    symlinks: &'a HashSet<String>,
    cancelled: &'a AtomicBool,
    silent: &'a AtomicBool,
    opts: clonetree::Options,
}

fn top_level_names(files: &[String]) -> Vec<String> {
    let mut top_level: Vec<String> = files
        .iter()
        .map(|line| match line.find('/') {
            Some(i) => line[..i].to_string(),
            None => line.clone(),
        })
        .collect();
    top_level.sort_unstable();
    top_level.dedup();
    top_level
}

fn top_of(path: &str) -> &str {
    match path.find('/') {
        Some(i) => &path[..i],
        None => path,
    }
}

/// `true` when `name` was copied, so the paths under it are not copied again.
/// A path in `symlinks` is recreated as the link it is, and is never opened.
fn copy_top(ctx: &CopyCtx<'_>, name: &str) -> bool {
    let src = ctx.project_dir.join(name);
    let dst = ctx.ws_dir.join(name);
    if dst.exists() {
        return false;
    }
    if ctx.symlinks.contains(name) {
        // Failure falls through to the straggler pass, which prints the warning.
        // `is_dir` would follow the link, so this does not.
        return copy_symlink(&src, &dst).is_ok();
    }
    if src.is_dir() {
        // A whole-directory clone would copy skipped files that are no longer in `files`.
        return !skip_copy::blocks_clone(name, ctx.entries) && clonetree::clone_tree(&src, &dst, &ctx.opts).is_ok();
    }
    src.is_file() && std::fs::copy(&src, &dst).is_ok()
}

/// `None` when copying was cancelled before the summary line.
fn copy_stragglers(ctx: &CopyCtx<'_>, files: &[String], cloned: &HashSet<&str>) -> Option<usize> {
    let mut copied = 0usize;
    for rel_path in files {
        if ctx.cancelled.load(Ordering::Relaxed) {
            return None;
        }
        if cloned.contains(top_of(rel_path)) {
            continue;
        }
        if copy_straggler(ctx, rel_path) {
            copied += 1;
        }
    }
    Some(copied)
}

fn copy_straggler(ctx: &CopyCtx<'_>, rel_path: &str) -> bool {
    let dst = ctx.ws_dir.join(rel_path);
    if dst.exists() {
        return false;
    }
    let src = ctx.project_dir.join(rel_path);
    if ctx.symlinks.contains(rel_path) {
        return copied_file(ctx, rel_path, copy_symlink(&src, &dst));
    }
    if src.is_dir() {
        return copy_dir_straggler(ctx, rel_path, &src, &dst);
    }
    if src.is_file() {
        return copy_file_straggler(ctx, rel_path, &src, &dst);
    }
    false
}

fn copy_dir_straggler(ctx: &CopyCtx<'_>, rel_path: &str, src: &Path, dst: &Path) -> bool {
    // Nested git repos (e.g. bundler git gem checkouts) appear as directory
    // entries in `git ls-files --others`. Clone them whole, unless a skip
    // entry is that directory or inside it.
    if skip_copy::blocks_clone(rel_path, ctx.entries) {
        return false;
    }
    if let Some(parent) = dst.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match clonetree::clone_tree(src, dst, &ctx.opts) {
        Ok(()) => true,
        Err(err) => {
            warn_unless_silent(ctx, &format!("could not clone dir {rel_path}: {err}"));
            false
        }
    }
}

fn copy_file_straggler(ctx: &CopyCtx<'_>, rel_path: &str, src: &Path, dst: &Path) -> bool {
    if let Some(parent) = dst.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    copied_file(ctx, rel_path, std::fs::copy(src, dst).map(|_| ()))
}

fn copied_file(ctx: &CopyCtx<'_>, rel_path: &str, result: std::io::Result<()>) -> bool {
    match result {
        Ok(()) => true,
        Err(err) => {
            warn_unless_silent(ctx, &format!("could not copy {rel_path}: {err}"));
            false
        }
    }
}

fn warn_unless_silent(ctx: &CopyCtx<'_>, message: &str) {
    if !ctx.silent.load(Ordering::Relaxed) {
        eprintln!("\rWarning: {message}");
    }
}

fn copy_symlink(src: &Path, dst: &Path) -> std::io::Result<()> {
    let target = std::fs::read_link(src)?;
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    place_symlink(src, dst, &target)
}

#[cfg(unix)]
fn place_symlink(_src: &Path, dst: &Path, target: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, dst)
}

#[cfg(not(unix))]
fn place_symlink(src: &Path, dst: &Path, target: &Path) -> std::io::Result<()> {
    // The link does not exist yet, so the target is resolved from the source.
    let joined = src.parent().unwrap_or(Path::new(".")).join(target);
    if joined.is_dir() {
        std::os::windows::fs::symlink_dir(target, dst)
    } else {
        std::os::windows::fs::symlink_file(target, dst)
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

    /// A nested git repository, which `git ls-files` names as one directory.
    fn nested_repo(root: &Path) -> PathBuf {
        let project = repo(root, "vendor/subrepo/\n");
        let sub = project.join("vendor/subrepo");
        write(&sub.join("lib.rb"), "module Lib; end\n");
        write(&sub.join("extra.rb"), "kept\n");
        write(&sub.join("tmp/cache"), "temp\n");
        symlink("lib.rb", sub.join("link")).unwrap();
        git(&sub, &["init", "-q"]);
        project
    }

    fn copy_with(project: &Path, entries: &[String]) -> (tempfile::TempDir, PathBuf, Vec<SkipHit>) {
        let ws_tmp = tempfile::tempdir().unwrap();
        let ws = ws_tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let list = skip_copy::combine(entries, &[]).unwrap();
        let hits = copy_gitignored_files(project, &ws, &list).unwrap();
        (ws_tmp, ws, hits)
    }

    fn assert_link(path: &Path, target: &str) {
        let meta = std::fs::symlink_metadata(path).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
        assert!(meta.file_type().is_symlink(), "{} is a symlink", path.display());
        assert_eq!(std::fs::read_link(path).unwrap(), PathBuf::from(target));
    }

    /// `--skip-copy vendor/subrepo/tmp` leaves only `tmp` behind. Git listed the nested
    /// repository as one directory, so the copy has to open that directory first.
    #[test]
    fn a_skip_inside_a_nested_repository_leaves_only_that_path() {
        let tmp = tempfile::tempdir().unwrap();
        let project = nested_repo(tmp.path());
        let listed = enumerate_gitignored_files(&project).unwrap();
        assert_eq!(listed, ["vendor/subrepo"], "git lists the nested repository as one directory: {listed:?}");

        let (_hold, ws, hits) = copy_with(&project, &["vendor/subrepo/tmp".into()]);
        assert_eq!(hits, vec![SkipHit { entry: "vendor/subrepo/tmp".into(), matched: true }]);
        assert_eq!(std::fs::read_to_string(ws.join("vendor/subrepo/lib.rb")).unwrap(), "module Lib; end\n");
        assert_eq!(std::fs::read_to_string(ws.join("vendor/subrepo/extra.rb")).unwrap(), "kept\n");
        assert!(!ws.join("vendor/subrepo/tmp").exists(), "only the skipped path stays behind");
        assert_link(&ws.join("vendor/subrepo/link"), "lib.rb");
        let head = "vendor/subrepo/.git/HEAD";
        assert_eq!(
            std::fs::read_to_string(ws.join(head)).unwrap(),
            std::fs::read_to_string(project.join(head)).unwrap(),
            "the nested repository's own .git is copied"
        );
    }

    /// A path that is not there does not match, and it does not drop the repository.
    #[test]
    fn a_typo_inside_a_nested_repository_matches_nothing_and_drops_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let project = nested_repo(tmp.path());

        let (_hold, ws, hits) = copy_with(&project, &["vendor/subrepo/typo".into()]);
        assert_eq!(hits, vec![SkipHit { entry: "vendor/subrepo/typo".into(), matched: false }]);
        assert_eq!(std::fs::read_to_string(ws.join("vendor/subrepo/lib.rb")).unwrap(), "module Lib; end\n");
        assert_eq!(std::fs::read_to_string(ws.join("vendor/subrepo/extra.rb")).unwrap(), "kept\n");
        assert_eq!(std::fs::read_to_string(ws.join("vendor/subrepo/tmp/cache")).unwrap(), "temp\n");
        assert!(ws.join("vendor/subrepo/.git/HEAD").is_file(), "a typo leaves the nested .git in place");
        assert_link(&ws.join("vendor/subrepo/link"), "lib.rb");
    }

    /// No skip list: the nested repository is still cloned whole, including its symlink.
    #[test]
    fn a_nested_repository_with_nothing_skipped_is_copied_as_before() {
        let tmp = tempfile::tempdir().unwrap();
        let project = nested_repo(tmp.path());
        let (_hold, ws, hits) = copy_with(&project, &[]);
        assert!(hits.is_empty());
        assert_eq!(std::fs::read_to_string(ws.join("vendor/subrepo/lib.rb")).unwrap(), "module Lib; end\n");
        assert_eq!(std::fs::read_to_string(ws.join("vendor/subrepo/extra.rb")).unwrap(), "kept\n");
        assert_eq!(std::fs::read_to_string(ws.join("vendor/subrepo/tmp/cache")).unwrap(), "temp\n");
        assert_eq!(
            std::fs::read_to_string(ws.join("vendor/subrepo/.git/HEAD")).unwrap(),
            std::fs::read_to_string(project.join("vendor/subrepo/.git/HEAD")).unwrap(),
        );
        assert_link(&ws.join("vendor/subrepo/link"), "lib.rb");
    }

    /// The listed directory holds another nested repository, and the skip is inside that one.
    #[test]
    fn a_skip_two_repositories_down_leaves_only_that_path() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "vendor/subrepo/\n");
        let sub = project.join("vendor/subrepo");
        write(&sub.join("lib.rb"), "outer\n");
        let inner = sub.join("deeper");
        write(&inner.join("lib.rb"), "inner\n");
        write(&inner.join("keep.rb"), "keep\n");
        write(&inner.join("tmp/cache"), "temp\n");
        git(&inner, &["init", "-q"]);
        git(&sub, &["init", "-q"]);
        let listed = enumerate_gitignored_files(&project).unwrap();
        assert_eq!(listed, ["vendor/subrepo"], "the outer git still lists one directory: {listed:?}");

        let (_hold, ws, hits) = copy_with(&project, &["vendor/subrepo/deeper/tmp".into()]);
        assert_eq!(hits, vec![SkipHit { entry: "vendor/subrepo/deeper/tmp".into(), matched: true }]);
        assert_eq!(std::fs::read_to_string(ws.join("vendor/subrepo/lib.rb")).unwrap(), "outer\n");
        assert_eq!(std::fs::read_to_string(ws.join("vendor/subrepo/deeper/lib.rb")).unwrap(), "inner\n");
        assert_eq!(std::fs::read_to_string(ws.join("vendor/subrepo/deeper/keep.rb")).unwrap(), "keep\n");
        assert!(!ws.join("vendor/subrepo/deeper/tmp").exists(), "only the skipped path stays behind");
        for head in ["vendor/subrepo/.git/HEAD", "vendor/subrepo/deeper/.git/HEAD"] {
            assert_eq!(
                std::fs::read_to_string(ws.join(head)).unwrap(),
                std::fs::read_to_string(project.join(head)).unwrap(),
                "{head} is copied"
            );
        }
    }

    /// A listed symlink is not a directory to open. The link itself is copied, and a path
    /// written as though it were inside the link matches nothing.
    #[test]
    fn a_listed_symlink_is_copied_as_itself_and_matches_nothing_beneath() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "link\n");
        write(&project.join("real/inside.txt"), "body\n");
        symlink("real", project.join("link")).unwrap();
        let listed = enumerate_gitignored_files(&project).unwrap();
        assert_eq!(listed, ["link"], "git lists the symlink, not the directory it points at: {listed:?}");

        let (_hold, ws, hits) = copy_with(&project, &["link/inside.txt".into()]);
        assert_eq!(hits, vec![SkipHit { entry: "link/inside.txt".into(), matched: false }]);
        assert_link(&ws.join("link"), "real");
        assert!(!ws.join("link/inside.txt").exists(), "the link is not opened");
        assert!(!ws.join("real").exists(), "the target is not gitignored, so it is not copied");
    }
}
