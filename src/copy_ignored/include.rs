//! Copy the paths a repository's `.worktreeinclude` lists.
//!
//! The file is read from the source checkout on disk. Git lists the ignored paths
//! and the paths the patterns match; a wholly ignored directory is one entry, so a
//! listed folder is cloned once. A pattern opens such a directory only when
//! [`crate::worktree_include::Rules::reaches_into`] says so. After a clone, a
//! directory walk removes nested repositories and, outside an installed dependency
//! tree, links that leave the workspace.
//! File contents are not read.

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use vcs_runner::run_git_utf8;

use super::plan::{self, CopyPlan};
use super::{execute_plan, report, seal, warn_unless_silent, CopyCtx};
use crate::copy_policy;
use crate::skip_copy::Entry;
use crate::worktree_include::{self, Choice, Fault, Rules};

const UNREADABLE: &str = "Warning: .worktreeinclude could not be read; using the default copy.";
const UNPARSED: &str = "Warning: .worktreeinclude could not be parsed; using the default copy.";
const ESCAPES: &str = "Warning: .worktreeinclude has a pattern that leaves the repository; using the default copy.";
const OUTSIDE: &str = "Warning: .worktreeinclude points outside the repository; using the default copy.";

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
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Load::Absent,
        Err(_) => return Load::Unusable(UNREADABLE.to_string()),
    };
    if meta.file_type().is_symlink() && !symlink_stays_inside(project_dir, &path) {
        return Load::Unusable(OUTSIDE.to_string());
    }
    if !meta.file_type().is_file() && !meta.file_type().is_symlink() {
        return Load::Unusable(UNREADABLE.to_string());
    }
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(_) => return Load::Unusable(UNREADABLE.to_string()),
    };
    match worktree_include::parse(&text) {
        Ok(rules) => Load::Ready(rules),
        Err(Fault::Parse { .. }) => Load::Unusable(UNPARSED.to_string()),
        Err(Fault::Escapes { .. }) => Load::Unusable(ESCAPES.to_string()),
    }
}

fn symlink_stays_inside(project_dir: &Path, path: &Path) -> bool {
    let Ok(target) = std::fs::read_link(path) else {
        return false;
    };
    if seal::leads_out(project_dir, path, &target) {
        return false;
    }
    match (std::fs::canonicalize(path), std::fs::canonicalize(project_dir)) {
        (Ok(canon), Ok(root)) => canon.starts_with(root),
        (Ok(_), Err(_)) => false,
        (Err(_), _) => false,
    }
}

pub(super) fn copy_listed(
    project_dir: &Path,
    ws_dir: &Path,
    entries: &[Entry],
    rules: &Rules,
) -> anyhow::Result<Vec<crate::skip_copy::SkipHit>> {
    let ignored = list_ignored(project_dir)?;
    let matched = list_matched(project_dir, rules.patterns())?;
    let chosen = choose(project_dir, &ignored, &matched, rules);
    let mut copy_plan = plan::build_included(&chosen, entries);
    if !copy_plan.kept_files.is_empty() || !copy_plan.clone_dirs.is_empty() {
        copy_into(project_dir, ws_dir, entries, &mut copy_plan);
    }
    report_skipped(project_dir, &copy_plan);
    let listed: Vec<String> = ignored.into_iter().map(|entry| entry.path).collect();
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
    keep_inside(&ctx, &mut copy_plan.kept_files);
    keep_inside(&ctx, &mut copy_plan.clone_dirs);
    if !copy_plan.kept_files.is_empty() {
        super::announce_copy(copy_plan.kept_files.len());
    }
    // A folder the commit already put there is filled file by file and never scrubbed.
    let (there, new): (Vec<&String>, Vec<&String>) =
        copy_plan.clone_dirs.iter().partition(|dir| std::fs::symlink_metadata(ws_dir.join(dir)).is_ok());
    execute_plan(project_dir, ws_dir, copy_plan, &cancelled, &silent, entries);
    for dir in new {
        seal::scrub(&ctx, dir, seal::dependency_tree(project_dir, dir));
    }
    for dir in there {
        if std::fs::symlink_metadata(ws_dir.join(dir)).is_ok_and(|meta| meta.is_dir()) {
            seal::fill(&mut ctx, dir, seal::dependency_tree(project_dir, dir));
        }
    }
}

/// Drop, and name, a path that would be written through a link out of the workspace.
fn keep_inside(ctx: &CopyCtx<'_>, paths: &mut Vec<String>) {
    paths.retain(|rel| {
        let inside = seal::lands_inside(ctx.ws_dir, rel);
        if !inside {
            warn_unless_silent(ctx, &format!("could not copy {rel}: its folder in the workspace leads outside it"));
        }
        inside
    });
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
    if files.is_empty() {
        return;
    }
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
    let mut best: Option<&str> = None;
    while let Some((parent, _)) = cursor.rsplit_once('/') {
        if let Some(found) = dirs.get(parent)
            && best.is_none_or(|current| found.len() > current.len())
        {
            best = Some(found.as_str());
        }
        cursor = parent;
    }
    best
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
