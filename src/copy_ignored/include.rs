//! Copy the paths a repository's `.worktreeinclude` lists.
//!
//! The file is read from the source checkout on disk. Git lists the ignored paths
//! and the paths the patterns match; a wholly ignored directory is one entry, so a
//! listed folder is cloned once. A pattern opens such a directory only when
//! [`crate::worktree_include::Rules::reaches_into`] says so. After a clone, a
//! directory walk removes nested repositories. Links are copied as links.
//! File contents are not read.

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use vcs_runner::run_git_utf8;

use super::plan::{self, CopyPlan};
use super::{execute_plan, report, seal, CopyCtx};
use crate::copy_policy;
use crate::skip_copy::Entry;
use crate::worktree_include::{self, Choice, Fault, Rules};

const UNREADABLE: &str = "Warning: .worktreeinclude could not be read; using the default copy.";
const UNPARSED: &str = "Warning: .worktreeinclude could not be parsed; using the default copy.";

pub(super) enum Load {
    Absent,
    Unusable(String),
    Ready(Rules),
}

struct Listed {
    path: String,
    is_dir: bool,
}

pub(super) fn load(project_dir: &Path) -> Load {
    let path = project_dir.join(".worktreeinclude");
    match std::fs::symlink_metadata(&path) {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Load::Absent,
        Err(_) => return Load::Unusable(UNREADABLE.to_string()),
    }
    // A link is read through, and only a file is read: a device has no end.
    if !std::fs::metadata(&path).is_ok_and(|meta| meta.is_file()) {
        return Load::Unusable(UNREADABLE.to_string());
    }
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(_) => return Load::Unusable(UNREADABLE.to_string()),
    };
    match worktree_include::parse(&text) {
        Ok(rules) => Load::Ready(rules),
        Err(Fault::Parse { .. }) => Load::Unusable(UNPARSED.to_string()),
    }
}

pub(super) fn copy_listed(
    project_dir: &Path,
    ws_dir: &Path,
    entries: &[Entry],
    rules: &Rules,
    never_copy: &[String],
) -> anyhow::Result<Vec<crate::skip_copy::SkipHit>> {
    let ignored = list_ignored(project_dir)?;
    let matched = list_matched(project_dir, rules.patterns())?;
    let chosen = choose(project_dir, &ignored, &matched, rules);
    let listed: Vec<String> = ignored.iter().map(|entry| entry.path.clone()).collect();
    let mut copy_plan = plan::build_included(&chosen, entries, never_copy);
    copy_into(project_dir, ws_dir, &super::walked(entries, never_copy), &mut copy_plan);
    super::announce_left_out(never_copy, &listed, ws_dir);
    report_skipped(project_dir, &copy_plan);
    Ok(report(project_dir, &listed, entries))
}

fn copy_into(project_dir: &Path, ws_dir: &Path, entries: &[Entry], copy_plan: &mut CopyPlan) {
    let cancelled = AtomicBool::new(false);
    let silent = AtomicBool::new(false);
    let mut ctx = CopyCtx {
        project_dir,
        ws_dir,
        entries,
        cancelled: &cancelled,
        silent: &silent,
        opts: clonetree::Options::new(),
        seal_links: true,
    };
    seal::keep_inside(ws_dir, copy_plan);
    if !copy_plan.kept_files.is_empty() {
        super::announce_copy(copy_plan.kept_files.len());
    }
    // A folder the commit already put there is filled file by file and nothing in it is changed.
    let (there, new): (Vec<&String>, Vec<&String>) =
        copy_plan.clone_dirs.iter().partition(|dir| std::fs::symlink_metadata(ws_dir.join(dir)).is_ok());
    execute_plan(project_dir, ws_dir, copy_plan, &cancelled, &silent, entries);
    for dir in new {
        seal::finish(&ctx, dir);
    }
    for dir in there {
        if std::fs::symlink_metadata(ws_dir.join(dir)).is_ok_and(|meta| meta.is_dir()) {
            seal::fill(&mut ctx, dir);
        }
    }
}

fn report_skipped(project_dir: &Path, copy_plan: &CopyPlan) {
    let files: Vec<String> = copy_plan
        .skipped
        .iter()
        .filter(|rel| {
            std::fs::symlink_metadata(project_dir.join(rel)).ok().is_some_and(|meta| !meta.file_type().is_dir())
        })
        .cloned()
        .collect();
    let (count, bytes) = plan::measure_skipped(project_dir, &files);
    if count > 0 {
        eprintln!("{}", copy_policy::skipped_summary(count, bytes));
    }
}

fn list_ignored(project_dir: &Path) -> anyhow::Result<Vec<Listed>> {
    git_listed(project_dir, &["ls-files", "-z", "--others", "--ignored", "--exclude-standard", "--directory"])
}

/// Git reads the file itself, so a trailing space or a CRLF means what it means in
/// a `.gitignore`, and a long file is not an argument list.
fn list_matched(project_dir: &Path, patterns: &[String]) -> anyhow::Result<Vec<Listed>> {
    if patterns.is_empty() {
        return Ok(Vec::new());
    }
    git_listed(
        project_dir,
        &["ls-files", "-z", "--others", "--ignored", "--directory", "--exclude-from=.worktreeinclude"],
    )
}

fn git_listed(project_dir: &Path, args: &[&str]) -> anyhow::Result<Vec<Listed>> {
    let stdout =
        run_git_utf8(project_dir, args).map_err(|err| anyhow::anyhow!("failed to list gitignored files: {err}"))?;
    let mut listed = parse_listed(&stdout);
    // `git ls-files --directory` documents a trailing slash. A nested repository is
    // sometimes printed without one, and a real directory must not be copied as a file.
    for entry in &mut listed {
        if entry.is_dir {
            continue;
        }
        entry.is_dir =
            std::fs::symlink_metadata(project_dir.join(&entry.path)).ok().is_some_and(|meta| meta.file_type().is_dir());
    }
    Ok(listed)
}

fn parse_listed(stdout: &str) -> Vec<Listed> {
    stdout
        .split('\0')
        .filter(|line| !line.is_empty())
        .filter_map(|line| {
            let is_dir = line.ends_with('/');
            let path = line.trim_end_matches('/').to_string();
            if path.is_empty()
                || path == ".git"
                || path == ".jj"
                || path.starts_with(".git/")
                || path.starts_with(".jj/")
            {
                return None;
            }
            Some(Listed { path, is_dir })
        })
        .collect()
}

fn choose(project_dir: &Path, ignored: &[Listed], matched: &[Listed], rules: &Rules) -> Vec<(String, Choice)> {
    let ignored_dirs: HashSet<String> =
        ignored.iter().filter(|entry| entry.is_dir).map(|entry| entry.path.clone()).collect();
    let ignored_files: HashSet<String> =
        ignored.iter().filter(|entry| !entry.is_dir).map(|entry| entry.path.clone()).collect();
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    // Git names a folder that also holds unignored files without naming what is
    // inside it, so the ignored paths are asked about too.
    let under_a_pattern = ignored.iter().filter(|entry| rules.is_selected(&entry.path, entry.is_dir));
    for entry in matched.iter().chain(under_a_pattern) {
        if !seen.insert(entry.path.clone()) || !stays_relative(&entry.path) {
            continue;
        }
        if let Some(choice) = choice_for(project_dir, entry, &ignored_dirs, &ignored_files, rules) {
            out.push((entry.path.clone(), choice));
        }
    }
    out
}

/// `git ls-files --directory` also names a parent whose contents are all ignored.
/// That parent is [`Choice::Miss`] unless the pattern selects the parent itself.
/// `None` is a path the pattern names that is not gitignored, so it is not a skip.
fn choice_for(
    project_dir: &Path,
    entry: &Listed,
    ignored_dirs: &HashSet<String>,
    ignored_files: &HashSet<String>,
    rules: &Rules,
) -> Option<Choice> {
    if !rules.is_selected(&entry.path, entry.is_dir) {
        return Some(Choice::Miss);
    }
    let direct = if entry.is_dir { ignored_dirs.contains(&entry.path) } else { ignored_files.contains(&entry.path) };
    let inside = longest_ancestor(&entry.path, ignored_dirs);
    if !direct && !inside.is_some_and(|dir| rules.reaches_into(dir)) {
        return None;
    }
    let choice = if sits_in_nested_repo(project_dir, &entry.path, entry.is_dir) {
        Choice::WholeDir { nested: true }
    } else if entry.is_dir {
        Choice::WholeDir { nested: false }
    } else {
        Choice::File
    };
    Some(choice)
}

fn stays_relative(rel: &str) -> bool {
    let path = Path::new(rel);
    !path.is_absolute() && !path.components().any(|component| matches!(component, std::path::Component::ParentDir))
}

fn longest_ancestor<'a>(path: &str, dirs: &'a HashSet<String>) -> Option<&'a str> {
    let mut cursor = path;
    // Walking up from the path, the first folder found is the longest.
    while let Some((parent, _)) = cursor.rsplit_once('/') {
        if let Some(found) = dirs.get(parent) {
            return Some(found);
        }
        cursor = parent;
    }
    None
}

fn sits_in_nested_repo(project_dir: &Path, rel: &str, is_dir: bool) -> bool {
    if rel.split('/').any(|segment| matches!(segment, ".git" | ".jj" | "..")) {
        return true;
    }
    let parts: Vec<&str> = rel.split('/').filter(|part| !part.is_empty()).collect();
    let stop = if is_dir { parts.len() } else { parts.len().saturating_sub(1) };
    let mut acc = String::new();
    for part in parts.iter().take(stop) {
        if !acc.is_empty() {
            acc.push('/');
        }
        acc.push_str(part);
        if dir_is_nested(project_dir, &acc) {
            return true;
        }
    }
    false
}

fn dir_is_nested(project_dir: &Path, rel: &str) -> bool {
    let dir = project_dir.join(rel);
    [".git", ".jj"].iter().any(|name| std::fs::symlink_metadata(dir.join(name)).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_include_file_is_absent_and_one_that_cannot_be_looked_at_is_unusable() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(matches!(load(tmp.path()), Load::Absent));
        let file = tmp.path().join("file");
        std::fs::write(&file, "x").unwrap();
        assert!(matches!(load(&file), Load::Unusable(message) if message == UNREADABLE));
    }

    #[test]
    fn repository_metadata_is_never_listed() {
        let listed = parse_listed(".git\0.jj\0.git/config\0.jj/repo\0/\0\0cache/\0.env\0.gitmodules\0");
        let listed: Vec<(&str, bool)> = listed.iter().map(|entry| (entry.path.as_str(), entry.is_dir)).collect();
        assert_eq!(listed, [("cache", true), (".env", false), (".gitmodules", false)]);
    }

    #[test]
    fn only_a_path_that_stays_in_the_checkout_is_chosen() {
        assert!(stays_relative("a/b"));
        assert!(!stays_relative("/a"));
        assert!(!stays_relative("a/../../b"));
        assert!(!stays_relative("../b"));
    }

    #[test]
    fn the_longest_listed_folder_above_a_path_is_its_ancestor() {
        let dirs: HashSet<String> = ["a", "a/b"].map(String::from).into();
        assert_eq!(longest_ancestor("a/b/c/d", &dirs), Some("a/b"));
        assert_eq!(longest_ancestor("a/x", &dirs), Some("a"));
        assert_eq!(longest_ancestor("a", &dirs), None);
    }
}
