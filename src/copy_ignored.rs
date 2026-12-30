//! Copy of a project's needed gitignored files into a new workspace.
//!
//! By default, only installed dependency trees and small configuration files
//! (`copy_policy`) are copied; everything else is left behind and reported in
//! one skipped line with a count and size. A project that needs more lists
//! paths under `[projects."<path>"].copy` in `~/.config/workon/config.toml`.
//!
//! Lines under `.jj/` are dropped before classification, and a file or
//! directory that already exists in the workspace is left alone (preserving
//! `.jj`, `.git`, and tracked directories).
//!
//! A `.worktreeinclude` file at the source checkout's root replaces this
//! policy for that repository. It is read from disk, not from the new workspace.
//!
//! A directory that holds a skip entry is walked once. Each child is left out
//! when an entry names it, entered when it is a real directory with an entry
//! under it, or handed whole to the same clone the default copy uses. The
//! source is read before that directory is created, and its mode is applied
//! after the children.

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(test)]
thread_local! {
    static LISTED_OPENS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static WARNINGS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    static CLONE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static FILE_COPIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A stat or directory read of a listed path done while deciding how to copy it.
/// The default copy, and a skip that lies under no listed path, never calls this:
/// the entry check comes before any stat.
fn note_listed_open() {
    #[cfg(test)]
    LISTED_OPENS.with(|n| n.set(n.get() + 1));
}

#[cfg(test)]
fn reset_listed_opens() {
    LISTED_OPENS.with(|n| n.set(0));
}

#[cfg(test)]
fn listed_opens() -> usize {
    LISTED_OPENS.with(|n| n.get())
}

#[cfg(test)]
fn clear_warnings() {
    WARNINGS.with(|w| w.borrow_mut().clear());
}

#[cfg(test)]
fn take_warnings() -> Vec<String> {
    WARNINGS.with(|w| std::mem::take(&mut *w.borrow_mut()))
}

#[cfg(test)]
fn note_clone() {
    CLONE_CALLS.with(|n| n.set(n.get() + 1));
}

#[cfg(test)]
fn note_file_copy() {
    FILE_COPIES.with(|n| n.set(n.get() + 1));
}

#[cfg(test)]
pub(super) fn reset_copy_counts() {
    CLONE_CALLS.with(|n| n.set(0));
    FILE_COPIES.with(|n| n.set(0));
}

#[cfg(test)]
pub(super) fn clone_calls() -> usize {
    CLONE_CALLS.with(|n| n.get())
}

#[cfg(test)]
pub(super) fn file_copies() -> usize {
    FILE_COPIES.with(|n| n.get())
}

use anyhow::Result;
use vcs_runner::run_git_utf8;

use crate::copy_policy;
use crate::skip_copy::{self, Entry, SkipHit};

mod config;
mod include;
mod plan;
mod seal;
mod walk;

pub use config::{check_for_labels, check_skip_copy};
pub(crate) use config::{resolve_for_project, CopyIgnored};

#[cfg(test)]
pub(crate) fn read_skip_paths(path: &Path) -> Result<Vec<String>> {
    Ok(config::read_config(path)?.skip_copy)
}

pub(crate) fn copy_gitignored_files(
    project_dir: &Path,
    ws_dir: &Path,
    entries: &[Entry],
    extra_copy: &[String],
) -> Result<Vec<SkipHit>> {
    let never = match crate::nocopy::load(project_dir) {
        crate::nocopy::Load::Ready(names) => names,
        crate::nocopy::Load::Unusable(line) => {
            eprintln!("{line}");
            #[cfg(test)]
            WARNINGS.with(|warnings| warnings.borrow_mut().push(line));
            return Ok(Vec::new());
        }
    };
    match include::load(project_dir) {
        include::Load::Absent => copy_builtin(project_dir, ws_dir, entries, extra_copy, &never),
        include::Load::Unusable(line) => {
            eprintln!("{line}");
            #[cfg(test)]
            WARNINGS.with(|warnings| warnings.borrow_mut().push(line));
            copy_builtin(project_dir, ws_dir, entries, extra_copy, &never)
        }
        include::Load::Ready(rules) => include::copy_listed(project_dir, ws_dir, entries, &rules, &never),
    }
}

fn copy_builtin(
    project_dir: &Path,
    ws_dir: &Path,
    entries: &[Entry],
    extra_copy: &[String],
    never_copy: &[String],
) -> Result<Vec<SkipHit>> {
    let listed = enumerate_gitignored_files(project_dir)?;
    let mut copy_plan = plan::build(project_dir, &listed, entries, extra_copy, never_copy);
    seal::keep_inside(ws_dir, &mut copy_plan);
    if !copy_plan.kept_files.is_empty() || !copy_plan.clone_dirs.is_empty() {
        if !copy_plan.kept_files.is_empty() {
            announce_copy(copy_plan.kept_files.len());
        }
        let cancelled = AtomicBool::new(false);
        let silent = AtomicBool::new(false);
        execute_plan(project_dir, ws_dir, &copy_plan, &cancelled, &silent, &walked(entries, never_copy));
    }
    announce_left_out(never_copy, &listed, ws_dir);
    if !copy_plan.skipped.is_empty() {
        let (count, bytes) = plan::measure_skipped(project_dir, &copy_plan.skipped);
        if count > 0 {
            eprintln!("{}", copy_policy::skipped_summary(count, bytes));
        }
    }
    Ok(report(project_dir, &listed, entries))
}

fn report(project_dir: &Path, listed: &[String], entries: &[Entry]) -> Vec<SkipHit> {
    let mut hits = skip_copy::report(entries, listed);
    for (hit, entry) in hits.iter_mut().zip(entries) {
        if !hit.matched {
            hit.matched = walk::in_source(project_dir, listed, &entry.path);
        }
    }
    for line in skip_copy::flag_warnings(entries, &hits) {
        eprintln!("{line}");
    }
    hits
}

fn covered(path: &str, entries: &[Entry]) -> bool {
    entries.iter().any(|entry| skip_copy::covers(&entry.path, path))
}

/// The paths the copy walks around: the user's skips and the repository's refusals, so a
/// cloned folder is entered, not cloned whole, when either lies beneath it.
fn walked(entries: &[Entry], never_copy: &[String]) -> Vec<Entry> {
    let refused = never_copy.iter().map(|path| Entry { path: path.clone(), from_flag: false });
    entries.iter().cloned().chain(refused).collect()
}

fn announce_left_out(names: &[String], paths: &[String], ws_dir: &Path) {
    for name in crate::nocopy::left_out(names, paths, ws_dir) {
        eprintln!("{}", crate::nocopy::refusal_line(name));
    }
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

pub(crate) fn enumerate_gitignored_files(project_dir: &Path) -> Result<Vec<String>> {
    let stdout = run_git_utf8(project_dir, &["ls-files", "--others", "--ignored", "--exclude-standard"])
        .map_err(|err| anyhow::anyhow!("failed to list gitignored files: {err}"))?;

    Ok(stdout
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with(".jj/"))
        .map(|line| line.strip_suffix('/').unwrap_or(line).to_string())
        .collect())
}

#[cfg(test)]
pub(crate) fn do_copy_files(
    project_dir: &Path,
    ws_dir: &Path,
    files: &[String],
    cancelled: &AtomicBool,
    silent: &AtomicBool,
    entries: &[Entry],
) {
    let copy_plan = plan::build(project_dir, files, entries, &[], &[]);
    execute_plan(project_dir, ws_dir, &copy_plan, cancelled, silent, entries);
}

fn execute_plan(
    project_dir: &Path,
    ws_dir: &Path,
    plan: &plan::CopyPlan,
    cancelled: &AtomicBool,
    silent: &AtomicBool,
    entries: &[Entry],
) {
    let total = plan.kept_files.len();
    let mut ctx = CopyCtx {
        project_dir,
        ws_dir,
        entries,
        cancelled,
        silent,
        opts: clonetree::Options::new(),
        seal_links: plan.seal_links,
    };
    let mut cloned: HashSet<&str> = HashSet::new();
    let mut done: Vec<&str> = Vec::new();
    for dir in &plan.clone_dirs {
        if ctx.cancelled.load(Ordering::Relaxed) {
            return;
        }
        match copy_dir_root(&mut ctx, dir) {
            TopCopy::Cloned => {
                cloned.insert(dir.as_str());
                done.push(dir.as_str());
            }
            TopCopy::Done => done.push(dir.as_str()),
            TopCopy::Open => {}
        }
    }
    let Some(copied) = copy_stragglers(&mut ctx, &plan.kept_files, &done) else {
        return;
    };
    if !ctx.silent.load(Ordering::Relaxed) && total > 0 {
        eprintln!("Cloned {total} gitignored files ({} dirs cloned, {copied} copied individually)", cloned.len());
    }
}

/// `Cloned` counts in the summary. `Done` is a skip or a walk, and is not copied again.
/// `Open` leaves the paths under this root to the per-file pass, as a directory that
/// already exists in the workspace does.
enum TopCopy {
    Cloned,
    Done,
    Open,
}

struct CopyCtx<'a> {
    project_dir: &'a Path,
    ws_dir: &'a Path,
    entries: &'a [Entry],
    cancelled: &'a AtomicBool,
    silent: &'a AtomicBool,
    opts: clonetree::Options,
    seal_links: bool,
}

/// Clone or walk an admitted directory root (`node_modules`, `site/vendor`, or a
/// project-configured directory). The entry check comes before any stat.
fn copy_dir_root(ctx: &mut CopyCtx<'_>, dir: &str) -> TopCopy {
    let src = ctx.project_dir.join(dir);
    let dst = ctx.ws_dir.join(dir);
    if ctx.seal_links
        && let Ok(meta) = std::fs::symlink_metadata(&src)
        && meta.file_type().is_symlink()
    {
        if covered(dir, ctx.entries) {
            return TopCopy::Done;
        }
        return seal::linked_folder(ctx, dir, &src, &dst);
    }
    if covered(dir, ctx.entries) {
        return TopCopy::Done;
    }
    if std::fs::symlink_metadata(&dst).is_ok() {
        return TopCopy::Open;
    }
    if !entry_beneath(dir, ctx.entries) {
        if src.is_dir() {
            if let Some(parent) = dst.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            return if clonetree::clone_tree(&src, &dst, &ctx.opts).is_ok() {
                #[cfg(test)]
                note_clone();
                TopCopy::Cloned
            } else {
                TopCopy::Open
            };
        }
        return TopCopy::Open;
    }
    note_listed_open();
    if walk::copy_partial(ctx, dir, &src, &dst) {
        TopCopy::Cloned
    } else {
        TopCopy::Done
    }
}

/// `None` when copying was cancelled before the summary line.
fn copy_stragglers(ctx: &mut CopyCtx<'_>, files: &[String], done: &[&str]) -> Option<usize> {
    let mut copied = 0usize;
    for rel_path in files {
        if ctx.cancelled.load(Ordering::Relaxed) {
            return None;
        }
        if done.iter().any(|root| skip_copy::covers(root, rel_path)) {
            continue;
        }
        if copy_straggler(ctx, rel_path) {
            copied += 1;
        }
    }
    Some(copied)
}

fn copy_straggler(ctx: &mut CopyCtx<'_>, rel_path: &str) -> bool {
    if covered(rel_path, ctx.entries) {
        return false;
    }
    let dst = ctx.ws_dir.join(rel_path);
    let src = ctx.project_dir.join(rel_path);
    // A nested repository git listed as one directory, or a symlink.
    // The entry check still comes before the stat.
    if entry_beneath(rel_path, ctx.entries) {
        if dst.exists() {
            return false;
        }
        note_listed_open();
        return walk::copy_partial(ctx, rel_path, &src, &dst);
    }
    if std::fs::symlink_metadata(&dst).is_ok() {
        return false;
    }
    if let Ok(meta) = std::fs::symlink_metadata(&src)
        && meta.file_type().is_symlink()
    {
        if ctx.seal_links {
            return seal::copy_link(ctx, rel_path, &src, &dst);
        }
        if src.is_file() {
            return copy_file_straggler(ctx, rel_path, &src, &dst);
        }
        return copied_file(ctx, rel_path, copy_symlink(&src, &dst));
    }
    if src.is_dir() {
        return clone_dir(ctx, rel_path, &src, &dst);
    }
    if src.is_file() {
        return copy_file_straggler(ctx, rel_path, &src, &dst);
    }
    false
}

fn clone_dir(ctx: &CopyCtx<'_>, rel_path: &str, src: &Path, dst: &Path) -> bool {
    if std::fs::symlink_metadata(dst).is_ok_and(|meta| meta.is_symlink()) {
        return false;
    }
    #[cfg(test)]
    note_clone();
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
    if std::fs::symlink_metadata(dst).is_ok_and(|meta| meta.is_symlink()) {
        return false;
    }
    #[cfg(test)]
    note_file_copy();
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

fn warn(message: &str) {
    eprintln!("\rWarning: {message}");
    #[cfg(test)]
    WARNINGS.with(|w| w.borrow_mut().push(message.to_string()));
}

fn warn_unless_silent(ctx: &CopyCtx<'_>, message: &str) {
    if !ctx.silent.load(Ordering::Relaxed) {
        warn(message);
    }
}

fn copy_symlink(src: &Path, dst: &Path) -> std::io::Result<()> {
    let target = std::fs::read_link(src)?;
    make_link(src, dst, &target)
}

fn make_link(src: &Path, dst: &Path, target: &Path) -> std::io::Result<()> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    place_symlink(src, dst, target)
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
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    use super::*;

    #[test]
    fn a_walk_is_needed_only_for_a_folder_that_is_kept_with_something_skipped_inside() {
        let tmp = tempfile::tempdir().unwrap();
        let entries = |paths: &[&str]| -> Vec<Entry> {
            paths.iter().map(|path| Entry { path: (*path).to_string(), from_flag: false }).collect()
        };
        let files = vec!["node_modules/pkg/app".to_string()];
        assert_eq!(
            plan::build(tmp.path(), &files, &entries(&["node_modules/pkg"]), &[], &[]).clone_dirs,
            ["node_modules"]
        );
        assert!(plan::build(tmp.path(), &files, &entries(&["node_modules", "node_modules/pkg"]), &[], &[])
            .clone_dirs
            .is_empty());
        assert_eq!(plan::build(tmp.path(), &files, &entries(&["vendor/cache"]), &[], &[]).clone_dirs, ["node_modules"]);
    }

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
        copied_extra(project, entries, &[])
    }

    fn copied_extra(project: &Path, entries: &[String], extra: &[&str]) -> (tempfile::TempDir, PathBuf) {
        let ws_tmp = tempfile::tempdir().unwrap();
        let ws = ws_tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let list = skip_copy::combine(entries, &[]).unwrap();
        let extra: Vec<String> = extra.iter().map(|s| (*s).to_string()).collect();
        copy_gitignored_files(project, &ws, &list, &extra).unwrap();
        (ws_tmp, ws)
    }

    /// Libtest keeps `eprintln` inside the test process, including on threads it
    /// spawns. Re-run `test` with `--nocapture` and return that child's stderr,
    /// which is where the clone notice actually appears.
    fn captured_notice(test: &str, child_var: &str, project: &Path, ws: &Path) -> String {
        let out = Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", test, "--nocapture"])
            .env(child_var, "1")
            .env("WORKON_TEST_PROJECT", project)
            .env("WORKON_TEST_WS", ws)
            .output()
            .expect("re-run the test binary");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{stdout}{stderr}");
        assert!(stdout.contains("1 passed"), "the child test did not run: {stdout}{stderr}");
        stderr.into_owned()
    }

    fn child_copy_paths() -> (PathBuf, PathBuf) {
        (
            PathBuf::from(std::env::var("WORKON_TEST_PROJECT").unwrap()),
            PathBuf::from(std::env::var("WORKON_TEST_WS").unwrap()),
        )
    }

    #[test]
    fn a_skipped_file_is_left_behind_and_its_sibling_is_copied() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "config/secret.key\nconfig/other.key\n");
        write(&project.join("config/secret.key"), "hidden");
        write(&project.join("config/other.key"), "kept");

        let (_hold, ws) = copied(&project, &["./config/secret.key/".into()]);
        assert!(!ws.join("config/secret.key").exists(), "the named file is not copied");
        assert_eq!(std::fs::read_to_string(ws.join("config/other.key")).unwrap(), "kept");
    }

    #[test]
    fn a_skipped_directory_is_left_behind() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "node_modules/\n.env\n");
        write(&project.join("node_modules/pkg/index.js"), "pkg");
        write(&project.join(".env"), "KEY=1");

        let (_hold, ws) = copied(&project, &["node_modules".into()]);
        assert!(!ws.join("node_modules").exists(), "the directory and everything under it stay behind");
        assert_eq!(std::fs::read_to_string(ws.join(".env")).unwrap(), "KEY=1");
    }

    #[test]
    fn target_does_not_match_target2() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "target/\ntarget2/\n");
        write(&project.join("target/app"), "no");
        write(&project.join("target2/app"), "yes");

        let (_hold, ws) = copied_extra(&project, &["target".into()], &["target", "target2"]);
        assert!(!ws.join("target").exists());
        assert_eq!(std::fs::read_to_string(ws.join("target2/app")).unwrap(), "yes");
    }

    #[test]
    fn a_nested_skip_leaves_the_sibling_file() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "build/\n");
        write(&project.join("build/out.o"), "object");
        write(&project.join("build/sub/lib.a"), "archive");

        let (_hold, ws) = copied_extra(&project, &["build/sub".into()], &["build"]);
        assert_eq!(std::fs::read_to_string(ws.join("build/out.o")).unwrap(), "object");
        assert!(!ws.join("build/sub").exists(), "the nested directory must not ride along in a clone of build/");
    }

    #[test]
    fn a_symlink_is_matched_by_its_own_path() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "config/secret.key\n.env\n");
        write(&project.join("config/secret.key"), "hidden");
        symlink("config/secret.key", project.join(".env")).unwrap();

        let (_hold, ws) = copied(&project, &["config/secret.key".into()]);
        assert!(!ws.join("config/secret.key").exists());
        assert_eq!(std::fs::read_to_string(ws.join(".env")).unwrap(), "hidden", "the link's path is not secret.key");
    }

    #[test]
    fn the_skip_list_does_not_copy_or_remove_jj() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), ".jj/\n.env\n");
        write(&project.join(".jj/repo/store"), "source");
        write(&project.join(".env"), "hidden");
        let ws_tmp = tempfile::tempdir().unwrap();
        let ws = ws_tmp.path().join("ws");
        std::fs::create_dir_all(ws.join(".jj/working_copy")).unwrap();
        write(&ws.join(".jj/working_copy/checkout"), "workspace");

        let entries = skip_copy::combine(&[".env".into()], &[]).unwrap();
        copy_gitignored_files(&project, &ws, &entries, &[]).unwrap();

        assert!(!ws.join(".env").exists());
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
        let err = read_skip_paths(&path).unwrap_err();
        assert!(format!("{err:#}").contains("absolute"), "{err:#}");
    }

    /// A missing skip list is empty, so the copy runs. One that cannot be read is
    /// an error: `check_skip_copy` returns it and create never starts the copy.
    #[test]
    fn an_unreadable_skip_list_is_an_error_and_a_missing_one_is_empty() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        assert!(read_skip_paths(&path).unwrap().is_empty(), "a missing skip list does not stop the copy");

        std::fs::write(&path, "skip_copy = [\"secret.key\"]\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        let still_readable = std::fs::read_to_string(&path).is_ok();
        if still_readable {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            std::fs::remove_file(&path).unwrap();
            std::fs::create_dir(&path).unwrap();
        }
        let err = read_skip_paths(&path).unwrap_err().to_string();
        if !still_readable {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        assert!(err.contains("could not read"), "{err}");
        assert!(err.contains("config.toml"), "{err}");
    }

    #[test]
    fn config_dir_prefers_xdg_then_home() {
        let env = |name: &str| match name {
            "XDG_CONFIG_HOME" => Some("/xdg".into()),
            "HOME" => Some("/example-home".into()),
            _ => None,
        };
        assert_eq!(super::config::config_file_from(env).unwrap(), PathBuf::from("/xdg/workon/config.toml"));
        let home = |name: &str| (name == "HOME").then(|| "/example-home".into());
        assert_eq!(
            super::config::config_file_from(home).unwrap(),
            PathBuf::from("/example-home/.config/workon/config.toml")
        );
        let err = super::config::config_file_from(|_| None).unwrap_err().to_string();
        assert!(err.contains("cannot determine config directory"), "{err}");
    }

    #[test]
    fn skip_all_checks_a_flag_and_then_drops_the_list() {
        let err = resolve_for_project(true, &["../secret".into()], Path::new("/tmp")).unwrap_err().to_string();
        assert!(err.contains(".."), "{err}");
        let (entries, extra) = resolve_for_project(true, &["target".into()], Path::new("/tmp")).unwrap();
        assert!(entries.is_empty() && extra.is_empty());
    }

    /// A nested git repository inside a Composer `vendor/` tree, which `git ls-files` names as one directory.
    fn nested_repo(root: &Path) -> PathBuf {
        let project = repo(root, "vendor/subrepo/\n");
        write(&project.join("composer.json"), "{}\n");
        git(&project, &["add", "composer.json"]);
        git(&project, &["commit", "-q", "-m", "composer"]);
        let sub = project.join("vendor/subrepo");
        write(&sub.join("lib.rb"), "module Lib; end\n");
        write(&sub.join("extra.rb"), "kept\n");
        write(&sub.join("tmp/cache"), "temp\n");
        symlink("lib.rb", sub.join("link")).unwrap();
        git(&sub, &["init", "-q"]);
        project
    }

    fn copy_with(project: &Path, entries: &[String]) -> (tempfile::TempDir, PathBuf, Vec<SkipHit>) {
        copy_with_extra(project, entries, &[])
    }

    fn copy_with_extra(
        project: &Path,
        entries: &[String],
        extra: &[&str],
    ) -> (tempfile::TempDir, PathBuf, Vec<SkipHit>) {
        let ws_tmp = tempfile::tempdir().unwrap();
        let ws = ws_tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let list = skip_copy::combine(entries, &[]).unwrap();
        let extra: Vec<String> = extra.iter().map(|s| (*s).to_string()).collect();
        let hits = copy_gitignored_files(project, &ws, &list, &extra).unwrap();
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
        write(&project.join("composer.json"), "{}\n");
        git(&project, &["add", "composer.json"]);
        git(&project, &["commit", "-q", "-m", "composer"]);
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

        let (_hold, ws, hits) = copy_with_extra(&project, &["link/inside.txt".into()], &["link"]);
        assert_eq!(hits, vec![SkipHit { entry: "link/inside.txt".into(), matched: false }]);
        assert_link(&ws.join("link"), "real");
        assert!(!ws.join("link/inside.txt").exists(), "the link is not opened");
        assert!(!ws.join("real").exists(), "the target is not gitignored, so it is not copied");
    }

    /// An empty skip list, or a skip that lies under no listed path, clones each
    /// gitignored directory whole. It does not stat the files inside first.
    #[test]
    fn an_empty_list_or_a_skip_elsewhere_does_not_stat_listed_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "node_modules/\n.env\n");
        write(&project.join(".env"), "note");
        for i in 0..6 {
            write(&project.join(format!("node_modules/pkg{i}/index.js")), "module.exports = {}\n");
        }
        std::fs::create_dir_all(project.join("node_modules/empty")).unwrap();
        symlink("index.js", project.join("node_modules/pkg0/link")).unwrap();

        reset_listed_opens();
        let (_hold, ws) = copied(&project, &[]);
        assert_eq!(listed_opens(), 0, "the default copy stats nothing before the clone");
        assert_eq!(std::fs::read_to_string(ws.join("node_modules/pkg0/index.js")).unwrap(), "module.exports = {}\n");
        assert_link(&ws.join("node_modules/pkg0/link"), "index.js");
        assert!(ws.join("node_modules/empty").is_dir());
        assert_eq!(std::fs::read_to_string(ws.join(".env")).unwrap(), "note");

        reset_listed_opens();
        let (_hold, ws) = copied(&project, &[".env".into()]);
        assert_eq!(listed_opens(), 0, "a skip elsewhere still clones node_modules with no stat per file");
        assert!(!ws.join(".env").exists());
        assert_eq!(std::fs::read_to_string(ws.join("node_modules/pkg3/index.js")).unwrap(), "module.exports = {}\n");
        assert_link(&ws.join("node_modules/pkg0/link"), "index.js");
        assert!(ws.join("node_modules/empty").is_dir());
    }

    /// A skip inside a listed directory opens that directory once. The fast path,
    /// covered above, opens nothing; this is the walk that applies the skip.
    #[test]
    fn a_skip_inside_a_listed_directory_opens_that_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "node_modules/\n");
        write(&project.join("node_modules/keep.txt"), "keep\n");
        write(&project.join("node_modules/secret.txt"), "no\n");

        reset_listed_opens();
        let (_hold, ws) = copied(&project, &["node_modules/secret.txt".into()]);
        assert_eq!(listed_opens(), 1, "the listed directory is opened once so the skip can be applied");
        assert!(!ws.join("node_modules/secret.txt").exists(), "the named file stays behind");
        assert_eq!(std::fs::read_to_string(ws.join("node_modules/keep.txt")).unwrap(), "keep\n");
    }

    /// Every listed file under `node_modules/` is skipped. Git does not list an empty
    /// directory, so the copy still walks `node_modules/` and brings that directory across.
    #[test]
    fn skipping_every_listed_file_still_copies_an_unlisted_empty_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "node_modules/\n");
        write(&project.join("node_modules/secret.txt"), "no\n");
        std::fs::create_dir(project.join("node_modules/empty")).unwrap();
        let listed = enumerate_gitignored_files(&project).unwrap();
        assert_eq!(listed, ["node_modules/secret.txt"], "git does not list the empty directory: {listed:?}");

        let (_hold, ws, hits) = copy_with(&project, &["node_modules/secret.txt".into()]);
        assert_eq!(hits, vec![SkipHit { entry: "node_modules/secret.txt".into(), matched: true }]);
        assert!(!ws.join("node_modules/secret.txt").exists(), "the skipped file stays behind");
        assert!(ws.join("node_modules/empty").is_dir(), "the empty directory git did not list is copied");
    }

    /// The notice counts files the copy keeps. A skipped file is not one of them.
    #[test]
    fn the_notice_counts_the_files_the_copy_keeps() {
        const CHILD: &str = "WORKON_TEST_NOTICE_COUNT";
        if std::env::var_os(CHILD).is_some() {
            let (project, ws) = child_copy_paths();
            let list = skip_copy::combine(&[".env.secret".into()], &[]).unwrap();
            copy_gitignored_files(&project, &ws, &list, &[]).unwrap();
            return;
        }

        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), ".env.secret\n.env.local\n.env\n");
        write(&project.join(".env.secret"), "hidden");
        write(&project.join(".env.local"), "kept");
        write(&project.join(".env"), "note");
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();

        let stderr =
            captured_notice("copy_ignored::tests::the_notice_counts_the_files_the_copy_keeps", CHILD, &project, &ws);
        assert!(!ws.join(".env.secret").exists(), "the skipped file stays behind");
        assert_eq!(std::fs::read_to_string(ws.join(".env.local")).unwrap(), "kept");
        assert_eq!(std::fs::read_to_string(ws.join(".env")).unwrap(), "note");
        assert!(stderr.contains("Cloning 2 gitignored files (skip with --skip-copy-ignored)..."), "{stderr}");
        assert!(stderr.contains("Cloned 2 gitignored files (0 dirs cloned, 2 copied individually)"), "{stderr}");
        assert!(!stderr.contains("Cloning 3") && !stderr.contains("Cloned 3"), "{stderr}");
    }

    /// A named folder deep inside a tree that is copied whole still stays behind.
    #[test]
    fn a_named_folder_inside_a_copied_tree_stays_behind() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "node_modules/\n");
        write(&project.join("node_modules/pkg/index.js"), "pkg\n");
        write(&project.join("node_modules/pkg/private/session.jsonl"), "private\n");
        write(&project.join(".workon-nocopy"), "node_modules/pkg/private\n");
        let (_hold, ws) = copied(&project, &[]);
        assert!(ws.join("node_modules/pkg/index.js").is_file(), "the rest of the tree is copied");
        assert!(!ws.join("node_modules/pkg/private").exists(), "the named folder is not");
    }

    /// A repository names folders that are never copied, ahead of the allowlist.
    #[test]
    fn nocopy_leaves_the_named_folder() {
        const CHILD: &str = "WORKON_TEST_NOCOPY_LINE";
        if std::env::var_os(CHILD).is_some() {
            let (project, ws) = child_copy_paths();
            copy_gitignored_files(&project, &ws, &[], &[]).unwrap();
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "node_modules/\n.env\n");
        write(&project.join("node_modules/pkg/index.js"), "pkg\n");
        write(&project.join(".env"), "KEY=1\n");
        write(&project.join(".workon-nocopy"), "node_modules\n");
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let stderr = captured_notice("copy_ignored::tests::nocopy_leaves_the_named_folder", CHILD, &project, &ws);
        assert!(!ws.join("node_modules").exists(), "the named folder stays behind: {stderr}");
        assert_eq!(std::fs::read_to_string(ws.join(".env")).unwrap(), "KEY=1\n");
        assert!(stderr.contains("Left out node_modules (named in .workon-nocopy)"), "{stderr}");
    }

    /// `.worktreeinclude` cannot override a folder the repository refused.
    #[test]
    fn include_cannot_override_nocopy() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "node_modules/\n");
        write(&project.join("node_modules/pkg/index.js"), "pkg\n");
        include_file(&project, "node_modules/\n");
        write(&project.join(".workon-nocopy"), "node_modules\n");
        let (_hold, ws) = copied(&project, &[]);
        assert!(!ws.join("node_modules").exists(), "include does not override a refusal");
    }

    /// A never-copy file that cannot be understood copies nothing.
    #[test]
    fn bad_nocopy_copies_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), ".env\n");
        write(&project.join(".env"), "KEY=1\n");
        std::fs::create_dir(project.join(".workon-nocopy")).unwrap();
        let (_hold, ws) = copied(&project, &[]);
        assert!(!ws.join(".env").exists(), "an unusable never-copy file copies nothing");
    }

    /// Skipping the whole ignored tree copies nothing, and the clone notice stays quiet.
    #[test]
    fn skipping_a_whole_tree_copies_nothing_and_says_nothing() {
        const CHILD: &str = "WORKON_TEST_NOTICE_QUIET";
        if std::env::var_os(CHILD).is_some() {
            let (project, ws) = child_copy_paths();
            let list = skip_copy::combine(&["node_modules".into()], &[]).unwrap();
            let hits = copy_gitignored_files(&project, &ws, &list, &[]).unwrap();
            assert_eq!(hits, vec![SkipHit { entry: "node_modules".into(), matched: true }]);
            return;
        }

        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "node_modules/\n");
        write(&project.join("node_modules/pkg/index.js"), "no\n");
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();

        let stderr = captured_notice(
            "copy_ignored::tests::skipping_a_whole_tree_copies_nothing_and_says_nothing",
            CHILD,
            &project,
            &ws,
        );
        assert!(!ws.join("node_modules").exists(), "the skipped tree stays behind: {stderr}");
        assert!(!stderr.contains("Cloning ") && !stderr.contains("Cloned "), "{stderr}");
    }

    /// A skip written as a path inside a symlink matches nothing. The link is not
    /// opened: a dangling link is copied as itself, and the sibling file still arrives.
    #[test]
    fn a_path_written_through_a_dangling_symlink_still_copies_the_link() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "vendor/\n");
        write(&project.join("composer.json"), "{}\n");
        git(&project, &["add", "composer.json"]);
        git(&project, &["commit", "-q", "-m", "composer"]);
        write(&project.join("vendor/keep.txt"), "keep\n");
        symlink("missing", project.join("vendor/link")).unwrap();

        let (_hold, ws, hits) = copy_with(&project, &["vendor/link/inside".into()]);
        assert_eq!(hits, vec![SkipHit { entry: "vendor/link/inside".into(), matched: false }]);
        assert_link(&ws.join("vendor/link"), "missing");
        assert!(!ws.join("vendor/link/inside").exists(), "the link is not opened");
        assert_eq!(std::fs::read_to_string(ws.join("vendor/keep.txt")).unwrap(), "keep\n");
    }

    /// A skip inside a gitignored directory must not switch that directory onto
    /// the per-file copier. Sibling links stay links, dangling ones included,
    /// and a link to `..` is not followed.
    #[test]
    fn a_skip_inside_a_directory_copies_sibling_links_as_links() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "node_modules/\n");
        let modules = project.join("node_modules");
        write(&modules.join("pkg/cli.js"), "module.exports = {}\n");
        write(&modules.join("keep.txt"), "keep\n");
        write(&modules.join("unwanted/secret"), "no\n");
        std::fs::create_dir_all(modules.join(".bin")).unwrap();
        symlink("../pkg/cli.js", modules.join(".bin/tool")).unwrap();
        symlink("..", modules.join("up")).unwrap();
        symlink("missing", modules.join("gone")).unwrap();
        std::fs::create_dir_all(modules.join("empty")).unwrap();

        let (_hold, ws, hits) = copy_with(&project, &["node_modules/unwanted".into()]);
        assert_eq!(hits, vec![SkipHit { entry: "node_modules/unwanted".into(), matched: true }]);
        assert!(!ws.join("node_modules/unwanted").exists(), "the named path stays behind");
        assert_eq!(std::fs::read_to_string(ws.join("node_modules/keep.txt")).unwrap(), "keep\n");
        assert_eq!(std::fs::read_to_string(ws.join("node_modules/pkg/cli.js")).unwrap(), "module.exports = {}\n");
        assert_link(&ws.join("node_modules/.bin/tool"), "../pkg/cli.js");
        assert_link(&ws.join("node_modules/up"), "..");
        assert_link(&ws.join("node_modules/gone"), "missing");
        assert!(ws.join("node_modules/empty").is_dir(), "an empty sibling directory is copied");
        assert!(!ws.join("node_modules/up/.git").exists(), "the directory link is copied as a link");
    }

    /// A skip that names nothing under an empty directory still leaves that
    /// directory in place, with its permissions. A directory that cannot be
    /// read is warned about, the same way a clone that fails is warned about.
    #[test]
    fn a_missed_skip_under_an_empty_directory_keeps_the_directory() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let project = nested_repo(tmp.path());
        let empty = project.join("vendor/subrepo/tmp");
        std::fs::remove_file(empty.join("cache")).unwrap();
        std::fs::set_permissions(&empty, std::fs::Permissions::from_mode(0o750)).unwrap();

        let (_hold, ws, hits) = copy_with(&project, &["vendor/subrepo/tmp/typo".into()]);
        assert_eq!(hits, vec![SkipHit { entry: "vendor/subrepo/tmp/typo".into(), matched: false }]);
        assert!(ws.join("vendor/subrepo/tmp").is_dir(), "the empty directory stays");
        let mode = std::fs::metadata(ws.join("vendor/subrepo/tmp")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o750, "the walked directory keeps the source permissions");
        assert_eq!(std::fs::read_to_string(ws.join("vendor/subrepo/lib.rb")).unwrap(), "module Lib; end\n");
        assert!(ws.join("vendor/subrepo/tmp").read_dir().unwrap().next().is_none(), "tmp is empty");
        assert_link(&ws.join("vendor/subrepo/link"), "lib.rb");
        assert!(ws.join("vendor/subrepo/.git/HEAD").is_file(), "the nested .git is copied");
        assert!(ws.join("vendor/subrepo/.git/refs/tags").is_dir(), "an empty directory inside .git stays");

        let tmp = tempfile::tempdir().unwrap();
        let project = nested_repo(tmp.path());
        let locked = project.join("vendor/subrepo/locked");
        write(&locked.join("file"), "x\n");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let cannot_read = std::fs::read_dir(&locked).is_err();
        clear_warnings();
        let (_hold, ws, hits) = copy_with(&project, &["vendor/subrepo/locked/typo".into()]);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _ = std::fs::set_permissions(ws.join("vendor/subrepo/locked"), std::fs::Permissions::from_mode(0o755));
        assert!(!hits[0].matched, "an unreadable directory confirms no match: {hits:?}");
        if cannot_read {
            let warnings = take_warnings();
            assert!(
                warnings.iter().any(|line| line.contains("could not clone dir") && line.contains("locked")),
                "a directory that cannot be read is reported: {warnings:?}"
            );
        }
        assert_eq!(std::fs::read_to_string(ws.join("vendor/subrepo/lib.rb")).unwrap(), "module Lib; end\n");
        assert_eq!(std::fs::read_to_string(ws.join("vendor/subrepo/extra.rb")).unwrap(), "kept\n");
    }

    /// A directory mode of `0o555` is readable and not writable, as in a Go
    /// module cache. The copy has to read it before giving the new directory
    /// that mode, or every child fails to land. `0o000` cannot be read: that is
    /// reported, and the new directory is not created.
    #[test]
    fn a_read_only_directory_keeps_its_children_and_an_unreadable_one_leaves_nothing() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "cache/\n");
        let cache = project.join("cache");
        write(&cache.join("pkg/mod.txt"), "module\n");
        std::fs::set_permissions(&cache, std::fs::Permissions::from_mode(0o555)).unwrap();

        let (_hold, ws, _) = copy_with_extra(&project, &["cache/pkg/typo".into()], &["cache"]);
        let copied = std::fs::read_to_string(ws.join("cache/pkg/mod.txt"));
        let mode = std::fs::symlink_metadata(ws.join("cache")).map(|meta| meta.permissions().mode() & 0o777);
        std::fs::set_permissions(&cache, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _ = std::fs::set_permissions(ws.join("cache"), std::fs::Permissions::from_mode(0o755));
        assert_eq!(copied.unwrap(), "module\n");
        assert_eq!(mode.unwrap(), 0o555, "the walked directory keeps the source mode");

        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "cache/\n");
        let cache = project.join("cache");
        write(&cache.join("keep.txt"), "keep\n");
        let locked = cache.join("locked");
        write(&locked.join("file"), "x\n");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let cannot_read = std::fs::read_dir(&locked).is_err();
        clear_warnings();
        let (_hold, ws, hits) = copy_with_extra(&project, &["cache/locked/typo".into()], &["cache"]);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _ = std::fs::set_permissions(ws.join("cache/locked"), std::fs::Permissions::from_mode(0o755));
        assert!(!hits[0].matched, "{hits:?}");
        assert_eq!(std::fs::read_to_string(ws.join("cache/keep.txt")).unwrap(), "keep\n");
        if cannot_read {
            assert!(!ws.join("cache/locked").exists(), "an unreadable directory leaves nothing behind");
            let warnings = take_warnings();
            assert!(
                warnings.iter().any(|line| line.contains("could not clone dir") && line.contains("locked")),
                "{warnings:?}"
            );
        }
    }

    /// Linux allows a file name that is not UTF-8. The copy has to use that
    /// name, not the replacement character `to_string_lossy` writes.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_child_whose_name_is_not_utf8_is_copied() {
        use std::os::unix::ffi::OsStrExt;

        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "cache/\n");
        let cache = project.join("cache");
        write(&cache.join("keep.txt"), "keep\n");
        git(&cache, &["init", "-q"]);
        let name = std::ffi::OsStr::from_bytes(b"caf\xff.txt");
        std::fs::write(cache.join(name), b"bytes\n").unwrap();

        let (_hold, ws, _) = copy_with_extra(&project, &["cache/typo".into()], &["cache"]);
        assert_eq!(std::fs::read(ws.join("cache").join(name)).unwrap(), b"bytes\n");
        assert_eq!(std::fs::read_to_string(ws.join("cache/keep.txt")).unwrap(), "keep\n");
    }

    /// The link and a path written through it are both listed. The path is not
    /// there: `link` is not a directory, and the target is not followed.
    #[test]
    fn a_path_through_a_skipped_symlink_matches_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "w/\n");
        write(&project.join("w/real/a"), "body\n");
        symlink("real", project.join("w/link")).unwrap();

        let (_hold, ws, hits) = copy_with_extra(&project, &["w/link".into(), "w/link/a".into()], &["w"]);
        assert!(!ws.join("w/link").exists(), "the named link stays behind");
        assert_eq!(std::fs::read_to_string(ws.join("w/real/a")).unwrap(), "body\n");
        assert_eq!(
            hits,
            vec![
                SkipHit { entry: "w/link".into(), matched: true },
                SkipHit { entry: "w/link/a".into(), matched: false },
            ]
        );
    }

    /// A tracked file beside an ignored one is not copied by this step, so naming it
    /// skips nothing, and the caller is told so.
    #[test]
    fn a_tracked_path_beside_an_ignored_one_matches_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "config/master.key\n");
        write(&project.join("config/database.yml"), "tracked\n");
        write(&project.join("config/master.key"), "key\n");
        git(&project, &["add", "config/database.yml"]);

        let (_hold, ws, hits) = copy_with(&project, &["config/database.yml".into()]);
        assert!(!hits[0].matched, "{hits:?}");
        assert!(ws.join("config/master.key").exists());
    }

    /// Skipping a nested repository covers a path inside it. That path still
    /// matched, whether the repository was the top name or a straggler.
    #[test]
    fn a_path_inside_a_skipped_directory_still_matches() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "subrepo/\n");
        let sub = project.join("subrepo");
        write(&sub.join("tmp/cache"), "temp\n");
        git(&sub, &["init", "-q"]);
        let (_hold, ws, hits) = copy_with_extra(&project, &["subrepo".into(), "subrepo/tmp".into()], &["subrepo"]);
        assert!(!ws.join("subrepo").exists());
        assert!(hits.iter().all(|hit| hit.matched), "{hits:?}");

        let tmp = tempfile::tempdir().unwrap();
        let project = nested_repo(tmp.path());
        let ws_tmp = tempfile::tempdir().unwrap();
        let ws = ws_tmp.path().join("ws");
        std::fs::create_dir_all(ws.join("vendor")).unwrap();
        let list = skip_copy::combine(&["vendor/subrepo".into(), "vendor/subrepo/tmp".into()], &[]).unwrap();
        let hits = copy_gitignored_files(&project, &ws, &list, &[]).unwrap();
        assert!(!ws.join("vendor/subrepo").exists());
        assert!(hits.iter().all(|hit| hit.matched), "{hits:?}");
    }

    /// What one copied path is. Symlinks are not followed.
    #[derive(Debug, PartialEq, Eq)]
    enum Snap {
        File { bytes: Vec<u8>, mode: u32 },
        Dir { mode: u32 },
        Link { target: PathBuf },
    }

    fn mode_of(meta: &std::fs::Metadata) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o777
    }

    fn inventory(root: &Path) -> std::collections::BTreeMap<String, Snap> {
        let mut out = std::collections::BTreeMap::new();
        inventory_at(root, root, &mut out);
        out
    }

    fn inventory_at(root: &Path, dir: &Path, out: &mut std::collections::BTreeMap<String, Snap>) {
        let Ok(read) = std::fs::read_dir(dir) else {
            return;
        };
        let mut children = read.collect::<std::io::Result<Vec<_>>>().unwrap_or_default();
        children.sort_by_key(|entry| entry.file_name());
        for entry in children {
            let path = entry.path();
            let rel = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                let target = std::fs::read_link(&path).unwrap_or_default();
                out.insert(rel, Snap::Link { target });
                continue;
            }
            if meta.is_dir() {
                out.insert(rel.clone(), Snap::Dir { mode: mode_of(&meta) });
                inventory_at(root, &path, out);
                continue;
            }
            let bytes = std::fs::read(&path).unwrap_or_default();
            out.insert(rel, Snap::File { bytes, mode: mode_of(&meta) });
        }
    }

    fn without_entries(
        tree: std::collections::BTreeMap<String, Snap>,
        entries: &[Entry],
    ) -> std::collections::BTreeMap<String, Snap> {
        tree.into_iter().filter(|(path, _)| !entries.iter().any(|entry| skip_copy::covers(&entry.path, path))).collect()
    }

    /// Build `w/` from `items`. Each item is path components and a kind: 0 file,
    /// 1 empty directory, 2 dangling link, 3 link to `sib`, 4 nested repository.
    /// An ancestor is a file or a link, so a child cannot be created under it.
    fn parent_is_not_dir(path: &Path) -> bool {
        let mut cursor = path.parent();
        while let Some(dir) = cursor {
            if let Ok(meta) = std::fs::symlink_metadata(dir)
                && !meta.is_dir()
            {
                return true;
            }
            cursor = dir.parent();
        }
        false
    }

    fn build_random_tree(project: &Path, items: &[(Vec<String>, u8)]) {
        let root = project.join("w");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(root.join("empty")).unwrap();
        write(&root.join("file.txt"), "body\n");
        symlink("file.txt", root.join("link")).unwrap();
        symlink("missing", root.join("gone")).unwrap();
        let nested = root.join("vendor/sub");
        write(&nested.join("lib.txt"), "lib\n");
        write(&nested.join("keep.txt"), "keep\n");
        std::fs::create_dir_all(nested.join("empty")).unwrap();
        symlink("lib.txt", nested.join("link")).unwrap();
        symlink("nowhere", nested.join("gone")).unwrap();
        git(&nested, &["init", "-q"]);
        // Read-only, with a file inside. Neither path is a skip prefix (`a`/`b`/`c`
        // and the fixed skips), so both copies hand the folder to the same clone.
        use std::os::unix::fs::PermissionsExt;
        for ro in [root.join("ro"), nested.join("ro")] {
            write(&ro.join("kept.txt"), "kept\n");
            std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o555)).unwrap();
        }
        for (parts, kind) in items {
            if parts.is_empty() || parts.iter().any(|part| part.is_empty()) {
                continue;
            }
            let rel = parts.join("/");
            let path = root.join(&rel);
            if std::fs::symlink_metadata(&path).is_ok() || parent_is_not_dir(&path) {
                continue;
            }
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            match kind % 5 {
                0 => write(&path, &rel),
                1 => std::fs::create_dir_all(&path).unwrap(),
                2 => symlink("missing", &path).unwrap(),
                3 => symlink("sib", &path).unwrap(),
                _ => {
                    std::fs::create_dir_all(&path).unwrap();
                    write(&path.join("inside.txt"), &rel);
                    git(&path, &["init", "-q"]);
                }
            }
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(16))]
        /// Copying with a skip list is the default copy with those paths removed:
        /// links, dangling links, empty directories and nested repositories included.
        #[test]
        fn copy_with_a_skip_list_matches_the_default_copy_without_those_paths(
            items in proptest::collection::vec(
                (proptest::collection::vec("[a-c]", 1..4), proptest::num::u8::ANY),
                0..6,
            ),
            skip_at in proptest::collection::vec(0..8usize, 0..3),
            typo in proptest::bool::ANY,
        ) {
            let tmp = tempfile::tempdir().unwrap();
            let project = repo(tmp.path(), "w/\n");
            build_random_tree(&project, &items);
            let mut skips = vec!["w/file.txt".to_string(), "w/vendor/sub/keep.txt".to_string()];
            if typo {
                skips.push("w/empty/typo".to_string());
                skips.push("w/vendor/sub/empty/typo".to_string());
            }
            for at in skip_at {
                if let Some((parts, _)) = items.get(at % items.len().max(1))
                    && !parts.is_empty()
                {
                    skips.push(format!("w/{}", parts.join("/")));
                }
            }
            let entries = skip_copy::combine(&skips, &[]).unwrap();
            let (_default_hold, default_ws) = copied_extra(&project, &[], &["w"]);
            let (_skip_hold, skip_ws, _) = copy_with_extra(&project, &skips, &["w"]);
            let expected = without_entries(inventory(&default_ws), &entries);
            let got = inventory(&skip_ws);
            use std::os::unix::fs::PermissionsExt;
            for root in [&project, &default_ws, &skip_ws] {
                for rel in ["w/ro", "w/vendor/sub/ro"] {
                    let _ = std::fs::set_permissions(root.join(rel), std::fs::Permissions::from_mode(0o755));
                }
            }
            proptest::prop_assert_eq!(got, expected);
        }
    }

    fn include_file(project: &Path, body: &str) {
        write(&project.join(".worktreeinclude"), body);
    }

    fn fresh_ws(project: &Path) -> (tempfile::TempDir, PathBuf) {
        clear_warnings();
        crate::copy_policy::clear_admissions();
        let ws_tmp = tempfile::tempdir().unwrap();
        let ws = ws_tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        copy_gitignored_files(project, &ws, &[], &[]).unwrap();
        (ws_tmp, ws)
    }

    #[test]
    fn an_empty_include_file_copies_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), ".env\nnode_modules/\nnotes.log\n");
        write(&project.join(".env"), "KEY=1");
        write(&project.join("node_modules/pkg/index.js"), "pkg");
        write(&project.join("notes.log"), "log");
        include_file(&project, "");
        let (_hold, ws) = fresh_ws(&project);
        assert!(!ws.join(".env").exists());
        assert!(!ws.join("node_modules").exists());
        assert!(!ws.join("notes.log").exists());
        assert!(take_warnings().is_empty());
    }

    #[test]
    fn a_comment_only_include_file_copies_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), ".env\n");
        write(&project.join(".env"), "KEY=1");
        include_file(&project, "# nothing to copy\n\n");
        let (_hold, ws) = fresh_ws(&project);
        assert!(!ws.join(".env").exists());
    }

    #[test]
    fn an_unreadable_include_file_warns_and_uses_the_builtin_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), ".env\nnotes.log\n");
        write(&project.join(".env"), "KEY=1");
        write(&project.join("notes.log"), "log");
        std::fs::create_dir(project.join(".worktreeinclude")).unwrap();
        let (_hold, ws) = fresh_ws(&project);
        let warnings = take_warnings();
        assert!(warnings.iter().any(|line| line.contains("could not be read")), "{warnings:?}");
        assert_eq!(std::fs::read_to_string(ws.join(".env")).unwrap(), "KEY=1");
        assert!(!ws.join("notes.log").exists(), "the built-in policy still skips logs");
    }

    #[test]
    fn an_unparseable_include_file_warns_and_uses_the_builtin_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), ".env\nnotes.log\n");
        write(&project.join(".env"), "KEY=1");
        write(&project.join("notes.log"), "log");
        include_file(&project, "foo\\\n");
        let (_hold, ws) = fresh_ws(&project);
        let warnings = take_warnings();
        assert!(warnings.iter().any(|line| line.contains("could not be parsed")), "{warnings:?}");
        assert_eq!(std::fs::read_to_string(ws.join(".env")).unwrap(), "KEY=1");
        assert!(!ws.join("notes.log").exists());
    }

    #[test]
    fn a_pattern_that_leaves_the_repository_matches_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), ".env\nother.env\n");
        write(&project.join(".env"), "KEY=1");
        write(&project.join("other.env"), "o");
        include_file(&project, "../x\n.env\n");
        let (_hold, ws) = fresh_ws(&project);
        assert!(take_warnings().is_empty());
        assert_eq!(std::fs::read_to_string(ws.join(".env")).unwrap(), "KEY=1");
        assert!(!ws.join("other.env").exists(), "the other lines apply, not the default copy");
    }

    #[test]
    fn a_pattern_that_matches_nothing_is_not_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), ".env\n");
        write(&project.join(".env"), "KEY=1");
        include_file(&project, "no-such-file\n");
        let (_hold, ws) = fresh_ws(&project);
        assert!(!ws.join(".env").exists());
        assert!(take_warnings().is_empty());
    }

    #[test]
    fn an_include_file_copies_only_gitignored_matches() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), ".env\n");
        write(&project.join(".env"), "KEY=1");
        write(&project.join("notes.txt"), "plain");
        include_file(&project, ".env\nnotes.txt\ntracked.txt\n");
        let (_hold, ws) = fresh_ws(&project);
        assert_eq!(std::fs::read_to_string(ws.join(".env")).unwrap(), "KEY=1");
        assert!(!ws.join("notes.txt").exists(), "an untracked file that is not ignored stays behind");
        assert!(!ws.join("tracked.txt").exists(), "a tracked file already comes from the commit");
    }

    #[test]
    fn skip_still_wins_when_an_include_file_lists_the_path() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "node_modules/\n.env\n");
        write(&project.join("node_modules/pkg/index.js"), "pkg");
        write(&project.join(".env"), "KEY=1");
        include_file(&project, "node_modules/\n.env\n");
        clear_warnings();
        let (_hold, ws) = copied(&project, &["node_modules".into()]);
        assert!(!ws.join("node_modules").exists());
        assert_eq!(std::fs::read_to_string(ws.join(".env")).unwrap(), "KEY=1");
    }

    #[test]
    fn project_extra_copy_is_ignored_when_an_include_file_exists() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), ".env\ntarget/\n");
        write(&project.join(".env"), "KEY=1");
        write(&project.join("target/debug/app"), "bin");
        include_file(&project, ".env\n");
        let (_hold, ws) = copied_extra(&project, &[], &["target/debug"]);
        assert_eq!(std::fs::read_to_string(ws.join(".env")).unwrap(), "KEY=1");
        assert!(!ws.join("target").exists(), "a project copy entry does not add paths the file left out");
    }

    #[test]
    fn the_source_checkout_on_disk_wins_over_the_committed_include_file() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), ".env\nother.dat\n");
        write(&project.join(".env"), "from-disk");
        write(&project.join("other.dat"), "from-commit");
        include_file(&project, "other.dat\n");
        git(&project, &["add", ".worktreeinclude"]);
        git(&project, &["commit", "-q", "-m", "include"]);
        include_file(&project, ".env\n");
        let committed =
            Command::new("git").args(["show", "HEAD:.worktreeinclude"]).current_dir(&project).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&committed.stdout), "other.dat\n");

        let ws_tmp = tempfile::tempdir().unwrap();
        let ws = ws_tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        write(&ws.join(".worktreeinclude"), "other.dat\n");
        copy_gitignored_files(&project, &ws, &[], &[]).unwrap();
        assert_eq!(std::fs::read_to_string(ws.join(".env")).unwrap(), "from-disk");
        assert!(!ws.join("other.dat").exists());
        assert_eq!(std::fs::read_to_string(ws.join(".worktreeinclude")).unwrap(), "other.dat\n");
    }

    #[test]
    fn every_copied_path_was_admitted_by_classify() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), ".env\ncerts/\nnode_modules/\n");
        write(&project.join(".env"), "KEY=1");
        write(&project.join("certs/local.pem"), "pem");
        write(&project.join("node_modules/pkg/index.js"), "pkg");
        include_file(&project, ".env\ncerts/\n");
        let (_hold, ws) = fresh_ws(&project);
        assert_eq!(std::fs::read_to_string(ws.join(".env")).unwrap(), "KEY=1");
        assert_eq!(std::fs::read_to_string(ws.join("certs/local.pem")).unwrap(), "pem");
        assert!(!ws.join("node_modules").exists());
        let admitted = crate::copy_policy::admissions();
        let mut files = Vec::new();
        collect_files(&ws, &ws, &mut files);
        assert!(!files.is_empty());
        for rel in files {
            let covered = admitted.iter().any(|(path, decision)| match decision {
                crate::copy_policy::CopyDecision::CopyFile => path == &rel,
                crate::copy_policy::CopyDecision::CloneDir(root) => skip_copy::covers(root, &rel),
                crate::copy_policy::CopyDecision::Skip => false,
            });
            assert!(covered, "{rel} was copied without classify admitting it: {admitted:?}");
        }
    }

    fn collect_files(root: &Path, dir: &Path, out: &mut Vec<String>) {
        let read = std::fs::read_dir(dir).unwrap();
        for entry in read.flatten() {
            let path = entry.path();
            let rel = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            let meta = std::fs::symlink_metadata(&path).unwrap();
            if meta.file_type().is_symlink() || meta.is_file() {
                out.push(rel);
            } else if meta.is_dir() {
                collect_files(root, &path, out);
            }
        }
    }

    #[test]
    fn links_are_copied_as_links_wherever_they_point() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "leak\ninside/\n");
        symlink("/etc/passwd", project.join("leak")).unwrap();
        write(&project.join("inside/keep.txt"), "keep");
        symlink("/etc/passwd", project.join("inside/leak")).unwrap();
        include_file(&project, "leak\ninside/\n");
        let (_hold, ws) = fresh_ws(&project);
        assert_link(&ws.join("leak"), "/etc/passwd");
        assert_link(&ws.join("inside/leak"), "/etc/passwd");
        assert_eq!(std::fs::read_to_string(ws.join("inside/keep.txt")).unwrap(), "keep");
        assert!(take_warnings().is_empty());
    }

    #[test]
    fn an_in_repo_symlink_is_copied_as_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), ".env\nlink\n");
        write(&project.join(".env"), "KEY=1");
        symlink(".env", project.join("link")).unwrap();
        include_file(&project, ".env\nlink\n");
        let (_hold, ws) = fresh_ws(&project);
        assert_link(&ws.join("link"), ".env");
    }

    #[test]
    fn a_nested_repository_under_a_listed_directory_is_left_behind() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "vendor/\n");
        write(&project.join("vendor/pkg/index.js"), "pkg");
        let sub = project.join("vendor/subrepo");
        write(&sub.join("lib.rb"), "module Lib; end\n");
        git(&sub, &["init", "-q"]);
        include_file(&project, "vendor/\n");
        let (_hold, ws) = fresh_ws(&project);
        assert_eq!(std::fs::read_to_string(ws.join("vendor/pkg/index.js")).unwrap(), "pkg");
        assert!(!ws.join("vendor/subrepo").exists(), "a nested repository is not copied");
        assert!(!ws.join("vendor/.git").exists());
    }

    #[test]
    fn a_listed_nested_repository_itself_is_not_copied() {
        let tmp = tempfile::tempdir().unwrap();
        let project = nested_repo(tmp.path());
        include_file(&project, "vendor/subrepo/\n");
        let (_hold, ws) = fresh_ws(&project);
        assert!(!ws.join("vendor/subrepo").exists());
        assert!(!ws.join("vendor").exists());
    }

    #[test]
    fn dot_jj_is_not_copied_when_an_include_file_names_it() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), ".jj/\n.env\n");
        write(&project.join(".jj/repo/store"), "secret");
        write(&project.join(".env"), "KEY=1");
        include_file(&project, ".jj/\n.env\n");
        let (_hold, ws) = fresh_ws(&project);
        assert_eq!(std::fs::read_to_string(ws.join(".env")).unwrap(), "KEY=1");
        assert!(!ws.join(".jj").exists());
    }

    #[test]
    fn a_double_star_pattern_does_not_pull_files_out_of_an_ignored_vendor() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "vendor/\nconfig.json\n");
        write(&project.join("config.json"), "root");
        write(&project.join("vendor/a/config.json"), "inner");
        write(&project.join("vendor/b/other.txt"), "no");
        include_file(&project, "**/config.json\n");
        let (_hold, ws) = fresh_ws(&project);
        assert_eq!(std::fs::read_to_string(ws.join("config.json")).unwrap(), "root");
        assert!(!ws.join("vendor").exists(), "**/config.json does not open an ignored vendor/");
    }

    #[test]
    fn naming_the_directory_copies_a_file_inside_an_ignored_vendor() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "vendor/\n");
        write(&project.join("vendor/a/config.json"), "inner");
        write(&project.join("vendor/b/other.txt"), "no");
        include_file(&project, "vendor/**/config.json\n");
        let (_hold, ws) = fresh_ws(&project);
        assert_eq!(std::fs::read_to_string(ws.join("vendor/a/config.json")).unwrap(), "inner");
        assert!(!ws.join("vendor/b/other.txt").exists());
    }

    #[test]
    fn a_linked_include_file_is_read_wherever_it_points() {
        let tmp = tempfile::tempdir().unwrap();
        write(&tmp.path().join("shared-include"), "local.cfg\n");
        let project = repo(tmp.path(), "local.cfg\n.env\n");
        write(&project.join("local.cfg"), "c");
        write(&project.join(".env"), "KEY=1");
        symlink(tmp.path().join("shared-include"), project.join(".worktreeinclude")).unwrap();
        let (_hold, ws) = fresh_ws(&project);
        assert_eq!(std::fs::read_to_string(ws.join("local.cfg")).unwrap(), "c");
        assert!(!ws.join(".env").exists(), "the linked file is what applies");
        assert!(take_warnings().is_empty());
    }

    #[test]
    fn a_linked_include_file_that_is_not_a_file_cannot_be_read() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), ".env\n");
        write(&project.join(".env"), "KEY=1");
        symlink("/dev/null", project.join(".worktreeinclude")).unwrap();
        let (_hold, ws) = fresh_ws(&project);
        let warnings = take_warnings();
        assert!(warnings.iter().any(|line| line.contains("could not be read")), "{warnings:?}");
        assert_eq!(std::fs::read_to_string(ws.join(".env")).unwrap(), "KEY=1");
    }

    #[test]
    fn a_symlink_include_file_pointing_inside_is_read() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "custom.env\n");
        write(&project.join("custom.env"), "custom");
        write(&project.join("includes/worktree"), "custom.env\n");
        symlink("includes/worktree", project.join(".worktreeinclude")).unwrap();
        let (_hold, ws) = fresh_ws(&project);
        assert_eq!(std::fs::read_to_string(ws.join("custom.env")).unwrap(), "custom");
        assert!(take_warnings().is_empty());
    }

    #[test]
    fn an_include_file_listing_node_modules_still_warns_when_the_lockfile_differs() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "node_modules/\n");
        write(&project.join("package-lock.json"), "{\"v\":1}");
        write(&project.join("node_modules/pkg/index.js"), "pkg");
        include_file(&project, "node_modules/\n");
        let (_hold, ws) = fresh_ws(&project);
        write(&ws.join("package-lock.json"), "{\"v\":2}");
        let lines = crate::stale::drift_lines_for(&project, &ws);
        assert!(
            lines.iter().any(|line| line.contains("package-lock.json") && line.contains("node_modules")),
            "{lines:?}"
        );
    }

    #[test]
    fn a_listed_directory_of_many_large_files_is_one_clone() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "payload/\n");
        let payload = project.join("payload");
        std::fs::create_dir_all(&payload).unwrap();
        // Over the 64 KiB cap of the default copy, and small: a filesystem without
        // clones writes every byte.
        let each = 128 * 1024;
        for idx in 0..256 {
            let file = std::fs::File::create(payload.join(format!("f{idx}"))).unwrap();
            file.set_len(each).unwrap();
        }
        include_file(&project, "payload/\n");
        reset_copy_counts();
        let (_hold, ws) = fresh_ws(&project);
        assert_eq!(clone_calls(), 1, "the directory is one clone");
        assert_eq!(file_copies(), 0, "files inside a cloned directory are not copied one by one");
        assert_eq!(std::fs::metadata(ws.join("payload/f0")).unwrap().len(), each);
    }

    #[test]
    fn filling_a_folder_leaves_what_is_there_and_takes_no_repository() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "payload/\n");
        for file in ["payload/linked/a", "payload/was-file", "payload/sub/new", "payload/sub/.jj/x"] {
            write(&project.join(file), "from source");
        }
        write(&project.join("payload/nested/.git/config"), "x");
        include_file(&project, "payload/\n");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        reset_copy_counts();

        let (_hold, ws) = ws_with(&project, |ws| {
            std::fs::create_dir_all(ws.join("payload/sub")).unwrap();
            std::fs::create_dir_all(ws.join("payload/was-file")).unwrap();
            symlink(&outside, ws.join("payload/linked")).unwrap();
        });

        assert!(!outside.join("a").exists(), "written through a link");
        assert_eq!(std::fs::read_to_string(ws.join("payload/sub/new")).unwrap(), "from source");
        assert!(!ws.join("payload/sub/.jj").exists());
        assert!(!ws.join("payload/nested").exists());
        assert_eq!(clone_calls(), 0, "a repository is not cloned and then removed");
        let warnings = take_warnings();
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn a_name_does_not_copy_a_longer_sibling() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "cache/\ncache2/\n");
        write(&project.join("cache/a.txt"), "yes");
        write(&project.join("cache2/a.txt"), "no");
        include_file(&project, "cache\n");
        let (_hold, ws) = fresh_ws(&project);
        assert_eq!(std::fs::read_to_string(ws.join("cache/a.txt")).unwrap(), "yes");
        assert!(!ws.join("cache2").exists());
    }

    /// A workspace prepared by `setup` before the copy, as a commit's tracked tree would be.
    fn ws_with(project: &Path, setup: impl FnOnce(&Path)) -> (tempfile::TempDir, PathBuf) {
        clear_warnings();
        let ws_tmp = tempfile::tempdir().unwrap();
        let ws = ws_tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        setup(&ws);
        copy_gitignored_files(project, &ws, &[], &[]).unwrap();
        (ws_tmp, ws)
    }

    #[test]
    fn a_listed_folder_with_an_unignored_file_still_copies_its_ignored_files() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "*.key\n");
        write(&project.join("secrets/a.key"), "key");
        write(&project.join("secrets/notes.txt"), "not ignored");
        include_file(&project, "secrets/\n");
        let (_hold, ws) = fresh_ws(&project);
        assert_eq!(std::fs::read_to_string(ws.join("secrets/a.key")).unwrap(), "key");
        assert!(!ws.join("secrets/notes.txt").exists());
    }

    #[test]
    fn a_listed_name_git_would_quote_is_copied() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "*.env\n");
        write(&project.join("caf\u{e9}.env"), "KEY=1");
        include_file(&project, "*.env\n");
        let (_hold, ws) = fresh_ws(&project);
        assert!(ws.join("caf\u{e9}.env").exists());
    }

    #[test]
    fn a_trailing_space_and_a_windows_line_ending_match_as_git_reads_them() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), ".env\nlocal.cfg\n");
        write(&project.join(".env"), "KEY=1");
        write(&project.join("local.cfg"), "a");
        include_file(&project, ".env   \r\nlocal.cfg\r\n");
        let (_hold, ws) = fresh_ws(&project);
        assert!(ws.join(".env").exists());
        assert!(ws.join("local.cfg").exists());
    }

    #[test]
    fn a_listed_folder_the_workspace_already_has_gains_the_missing_files_only() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "local/\n");
        write(&project.join("local/a.txt"), "from-source");
        write(&project.join("local/deep/b.txt"), "deep");
        write(&project.join("local/kept.txt"), "from-source");
        include_file(&project, "local/\n");
        let (_hold, ws) = ws_with(&project, |ws| write(&ws.join("local/kept.txt"), "from-commit"));
        assert_eq!(std::fs::read_to_string(ws.join("local/a.txt")).unwrap(), "from-source");
        assert_eq!(std::fs::read_to_string(ws.join("local/deep/b.txt")).unwrap(), "deep");
        assert_eq!(std::fs::read_to_string(ws.join("local/kept.txt")).unwrap(), "from-commit");
    }

    #[test]
    fn what_the_workspace_already_holds_is_never_scrubbed() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        write(&outside, "o");
        let project = repo(tmp.path(), "local/\n");
        write(&project.join("local/a.txt"), "a");
        include_file(&project, "local/\n");
        let (_hold, ws) = ws_with(&project, |ws| {
            write(&ws.join("local/module/.git"), "gitdir: elsewhere");
            write(&ws.join("local/module/code"), "tracked");
            symlink(&outside, ws.join("local/tracked-link")).unwrap();
        });
        assert!(ws.join("local/module/code").exists(), "a tracked submodule stays");
        assert!(std::fs::symlink_metadata(ws.join("local/tracked-link")).is_ok(), "a tracked link stays");
    }

    #[test]
    fn nothing_is_written_through_a_workspace_link_that_leads_outside() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let project = repo(tmp.path(), "cfg/sub/\ncfg/one.env\n");
        write(&project.join("cfg/sub/secret"), "s");
        write(&project.join("cfg/one.env"), "e");
        include_file(&project, "cfg/sub/\ncfg/one.env\n");
        let (_hold, _ws) = ws_with(&project, |ws| symlink(&outside, ws.join("cfg")).unwrap());
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0, "nothing was written outside the workspace");
        let warnings = take_warnings();
        assert!(warnings.iter().any(|line| line.contains("leads outside")), "{warnings:?}");
    }

    #[test]
    fn a_link_that_escapes_through_another_link_opens_the_same_file() {
        let tmp = tempfile::tempdir().unwrap();
        write(&tmp.path().join("secret"), "s");
        let project = repo(tmp.path(), "here\nchain\nbox/\n");
        symlink(".", project.join("here")).unwrap();
        symlink("here/../secret", project.join("chain")).unwrap();
        std::fs::create_dir_all(project.join("box")).unwrap();
        symlink(".", project.join("box/here")).unwrap();
        symlink("here/../../secret", project.join("box/chain")).unwrap();
        include_file(&project, "here\nchain\nbox/\n");
        let (_hold, ws) = fresh_ws(&project);
        assert_eq!(std::fs::read_to_string(ws.join("chain")).unwrap(), "s");
        assert_eq!(std::fs::read_to_string(ws.join("box/chain")).unwrap(), "s");
    }

    #[test]
    fn a_relative_link_out_of_the_repository_opens_the_same_file_from_the_workspace() {
        let tmp = tempfile::tempdir().unwrap();
        write(&tmp.path().join("shared/.env"), "SHARED");
        let project = repo(tmp.path(), ".env\ntools/\n");
        symlink("../shared/.env", project.join(".env")).unwrap();
        std::fs::create_dir_all(project.join("tools/deep")).unwrap();
        symlink("../../../shared/.env", project.join("tools/deep/env")).unwrap();
        include_file(&project, ".env\ntools/\n");
        let (_hold, ws) = fresh_ws(&project);
        for rel in [".env", "tools/deep/env"] {
            assert!(std::fs::read_link(ws.join(rel)).unwrap().is_absolute(), "{rel}");
            assert_eq!(std::fs::read_to_string(ws.join(rel)).unwrap(), "SHARED", "{rel}");
        }
    }

    #[test]
    fn inside_absolute_and_dangling_links_keep_their_text() {
        let tmp = tempfile::tempdir().unwrap();
        let project = repo(tmp.path(), "tools/\n");
        write(&project.join("tools/real"), "r");
        let links = [("tools/near", "real"), ("tools/absolute", "/usr/bin/true"), ("tools/gone", "../../no/such")];
        for (rel, target) in links {
            symlink(target, project.join(rel)).unwrap();
        }
        include_file(&project, "tools/\n");
        let (_hold, ws) = fresh_ws(&project);
        for (rel, target) in links {
            assert_link(&ws.join(rel), target);
        }
        assert!(take_warnings().is_empty());
    }

    #[test]
    fn a_link_chain_opens_the_same_file() {
        let tmp = tempfile::tempdir().unwrap();
        write(&tmp.path().join("shared/.env"), "SHARED");
        let project = repo(tmp.path(), ".env\nhop\n");
        symlink("../shared/.env", project.join("hop")).unwrap();
        symlink("hop", project.join(".env")).unwrap();
        include_file(&project, ".env\nhop\n");
        let (_hold, ws) = fresh_ws(&project);
        assert_link(&ws.join(".env"), "hop");
        assert_eq!(std::fs::read_to_string(ws.join(".env")).unwrap(), "SHARED");
    }

    #[test]
    fn a_link_is_not_written_through_two_workspace_links() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let project = repo(tmp.path(), "cfg/one.env\n");
        write(&project.join("cfg/one.env"), "e");
        include_file(&project, "cfg/one.env\n");
        let (_hold, _ws) = ws_with(&project, |ws| {
            symlink(&outside, ws.join("inner")).unwrap();
            symlink("inner", ws.join("cfg")).unwrap();
        });
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
        let warnings = take_warnings();
        assert!(warnings.iter().any(|line| line.contains("leads outside it")), "{warnings:?}");
    }

    #[test]
    fn the_default_copy_writes_nothing_through_a_workspace_link_that_leads_outside() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let project = repo(tmp.path(), "cfg/local.env\ncfg/node_modules/\n");
        write(&project.join("cfg/local.env"), "e");
        write(&project.join("cfg/node_modules/a.js"), "a");
        let (_hold, _ws) = ws_with(&project, |ws| symlink(&outside, ws.join("cfg")).unwrap());
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0, "nothing was written outside the workspace");
        let warnings = take_warnings();
        assert!(warnings.iter().any(|line| line.contains("leads outside it")), "{warnings:?}");
    }

    #[test]
    fn a_copy_never_writes_through_a_dangling_link_already_there() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside.env");
        let project = repo(tmp.path(), "cfg.env\n");
        write(&project.join("cfg.env"), "e");
        include_file(&project, "cfg.env\n");
        let (_hold, _ws) = ws_with(&project, |ws| symlink(&outside, ws.join("cfg.env")).unwrap());
        assert!(!outside.exists());
    }
}
