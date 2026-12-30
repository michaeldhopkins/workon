//! Handling workspace folders that were renamed or moved aside (for example by
//! a cleanup process before invoking `workon destroy`).
//!
//! A moved workspace still carries its provenance in `.workon.json` (its `ws_id`
//! and original path under `~/.worktrees`) and, when git worktree plumbing is
//! present, in `<project>/.git/worktrees/<entry>/gitdir`. This module recovers
//! the project and workspace identity from those records, validates that
//! `destroy` may operate on the folder, and repairs a broken relative `.jj/repo`
//! pointer once destruction is permitted.

use std::path::{Component, Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::registered::{canonical, same_path, Registered};
use crate::{discover, forget_hint, generated};

/// Identity and provenance read from a workspace folder on disk.
#[derive(Debug, Default)]
pub(crate) struct WorkspaceRecord {
    pub(crate) has_meta: bool,
    pub(crate) ws_id: Option<String>,
    pub(crate) origin_dir: Option<PathBuf>,
    pub(crate) git_origin: Option<PathBuf>,
}

/// Result of resolving a renamed jj workspace against `jj workspace list`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ResolvedJj {
    pub(crate) ws_id: String,
    pub(crate) forget_name: Option<String>,
}

fn is_regular_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_file())
}

/// True only for a secondary workspace root (`.jj/repo` or `.git` is a regular
/// pointer file, never a main-repository directory or a symlink).
pub(crate) fn is_secondary_workspace_root(ws_dir: &Path) -> bool {
    is_regular_file(&ws_dir.join(".jj").join("repo")) || is_regular_file(&ws_dir.join(".git"))
}

/// Read `.workon.json` and git worktree origin metadata from `ws_dir`.
pub(crate) fn read_record(ws_dir: &Path) -> WorkspaceRecord {
    let has_meta = generated::has_regular_meta(ws_dir);
    let meta = generated::read_meta(ws_dir);
    let ws_id = meta.ws_id.filter(|s| !s.is_empty());
    let git_origin = git_worktree_origin(ws_dir);
    let recorded_dir = meta.ws_dir.filter(|s| !s.is_empty()).map(PathBuf::from);
    let origin_dir = recorded_dir.or_else(|| if has_meta { git_origin.clone() } else { None });
    WorkspaceRecord { has_meta, ws_id, origin_dir, git_origin }
}

/// Resolve the owning project directory for a workspace that may have been moved
/// to a different directory depth (breaking a relative `.jj/repo` pointer).
pub(crate) fn project_of_dir(ws_dir: &Path) -> Result<PathBuf> {
    let record = read_record(ws_dir);
    project_of(ws_dir, record.origin_dir.as_deref())
}

pub(crate) fn project_of(ws_dir: &Path, origin_dir: Option<&Path>) -> Result<PathBuf> {
    match discover::project_of(ws_dir) {
        Ok(project) => Ok(project),
        Err(err) => {
            jj_project_via_origin(ws_dir, origin_dir).or_else(|| project_of_unlinked_worktree(ws_dir)).ok_or(err)
        }
    }
}

/// The project of a git worktree whose entry under `.git/worktrees` is already gone: its
/// `.git` file still says where that entry was. Only `--no-save` gets further than this,
/// since nothing can be saved from such a folder.
fn project_of_unlinked_worktree(ws_dir: &Path) -> Option<PathBuf> {
    let admin = worktree_git_dir(ws_dir)?;
    let worktrees = admin.parent().filter(|_| !admin.exists())?;
    let common = worktrees.parent().filter(|_| worktrees.ends_with("worktrees"))?;
    let is_repository = common.ends_with(".git") && common.join("objects").is_dir();
    common.parent().filter(|_| is_repository).map(Path::to_path_buf)
}

fn jj_project_via_origin(ws_dir: &Path, origin_dir: Option<&Path>) -> Option<PathBuf> {
    let origin = origin_dir?;
    let marker = ws_dir.join(".jj").join("repo");
    if !is_regular_file(&marker) {
        return None;
    }
    let pointer = std::fs::read_to_string(&marker).ok()?;
    let trimmed = pointer.trim();
    if trimmed.is_empty() {
        return None;
    }
    let store = std::path::absolute(origin.join(".jj").join(trimmed)).ok()?;
    let store = std::fs::canonicalize(&store).ok()?;
    if !store.is_dir() {
        return None;
    }
    store.parent()?.parent().map(Path::to_path_buf)
}

/// Read the `<wt_git_dir>` pointed to by `ws_dir/.git` (when `.git` is a regular
/// worktree file), resolving relative targets against `ws_dir`.
fn worktree_git_dir(ws_dir: &Path) -> Option<PathBuf> {
    let dot_git = ws_dir.join(".git");
    if !is_regular_file(&dot_git) {
        return None;
    }
    let contents = std::fs::read_to_string(&dot_git).ok()?;
    let raw = discover::parse_gitdir_file(&contents)?;
    let path = Path::new(raw);
    Some(if path.is_absolute() { path.to_path_buf() } else { ws_dir.join(path) })
}

/// Read the original workspace directory recorded by git inside
/// `<project>/.git/worktrees/<entry>/gitdir` (stripping the trailing `/.git`).
pub(crate) fn git_worktree_origin(ws_dir: &Path) -> Option<PathBuf> {
    let wt_git = worktree_git_dir(ws_dir)?;
    let raw = std::fs::read_to_string(wt_git.join("gitdir")).ok()?;
    let line = raw.trim_end_matches(['\r', '\n']);
    if line.is_empty() || line.contains(['\r', '\n']) {
        return None;
    }
    let path = Path::new(line);
    if path.file_name().and_then(|n| n.to_str()) != Some(".git") {
        return None;
    }
    path.parent().map(Path::to_path_buf)
}

/// Return the canonical `<project>/.git/worktrees/<entry>` admin directory for
/// `ws_dir` only when it is a direct child of the project's `worktrees/` dir.
pub(crate) fn git_worktree_admin_dir(project_dir: &Path, ws_dir: &Path) -> Option<PathBuf> {
    let wt_git = worktree_git_dir(ws_dir)?;
    let wt_canon = std::fs::canonicalize(&wt_git).ok()?;
    let common_git = crate::discover::git_common_dir(project_dir).ok()?;
    let worktrees_meta = std::fs::canonicalize(common_git.join("worktrees")).ok()?;
    (wt_canon.parent() == Some(worktrees_meta.as_path()) && wt_canon.is_dir()).then_some(wt_canon)
}

/// Pure check: `origin` is an absolute path with no `.` or `..` components, a
/// non-empty final component other than `.kept`, and its parent equals `root`.
pub(crate) fn is_direct_child_path(root: &Path, origin: &Path) -> bool {
    if !origin.is_absolute() {
        return false;
    }
    if origin.components().any(|c| matches!(c, Component::CurDir | Component::ParentDir)) {
        return false;
    }
    let Some(name) = origin.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if name.is_empty() || discover::is_reserved_child(std::ffi::OsStr::new(name)) {
        return false;
    }
    origin.parent().is_some_and(|parent| same_path(parent, root))
}

/// Check that `origin` names a direct child of canonical `worktrees_root`,
/// resolving symlinks only on `origin`'s parent after rejecting `.` and `..`.
pub(crate) fn is_direct_child_origin(worktrees_root: &Path, origin: &Path) -> bool {
    if !origin.is_absolute() || origin.components().any(|c| matches!(c, Component::CurDir | Component::ParentDir)) {
        return false;
    }
    let Some(parent) = origin.parent() else {
        return false;
    };
    let Some(name) = origin.file_name() else {
        return false;
    };
    let Ok(canon_parent) = std::fs::canonicalize(parent) else {
        return false;
    };
    is_direct_child_path(worktrees_root, &canon_parent.join(name))
}

/// Canonicalize a path whose leaf may no longer exist (for example an original
/// workspace path after rename) by canonicalizing its existing parent.
fn canonicalize_missing(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
        && let Ok(canon_parent) = std::fs::canonicalize(parent)
    {
        return canon_parent.join(name);
    }
    path.to_path_buf()
}

/// Pure selector over `jj workspace list` entries for a renamed workspace whose
/// current directory is not registered. Matches first by original root path
/// (jj 0.46+), then by recorded `ws_id` against a rootless registration (jj
/// 0.45), or recognizes an already-forgotten workspace.
pub(crate) fn select_renamed_jj_name(
    project: &Path,
    regs: &[Registered],
    origin_canon: Option<&Path>,
    candidate_id: Option<&str>,
) -> Result<Option<ResolvedJj>> {
    if let Some(origin) = origin_canon {
        let hits: Vec<&Registered> = regs
            .iter()
            .filter(|reg| reg.root.as_deref().is_some_and(|root| same_path(&canonicalize_missing(root), origin)))
            .collect();
        let inexact: Vec<&str> = hits.iter().filter(|reg| !reg.exact).map(|reg| reg.name.as_str()).collect();
        if !inexact.is_empty() {
            bail!(forget_hint::inexact_root(project, origin, &inexact));
        }
        match hits.as_slice() {
            [one] => {
                return Ok(Some(ResolvedJj { ws_id: one.name.clone(), forget_name: Some(one.name.clone()) }));
            }
            [] => {}
            many => {
                let names: Vec<&str> = many.iter().map(|reg| reg.name.as_str()).collect();
                bail!(forget_hint::several_names(project, origin, &names));
            }
        }
    }

    let Some(cand) = candidate_id.filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let by_name: Vec<&Registered> = regs.iter().filter(|reg| reg.name == cand).collect();
    match by_name.as_slice() {
        [] => Ok(Some(ResolvedJj { ws_id: cand.to_string(), forget_name: None })),
        [one] if !one.exact => bail!(forget_hint::inexact_root(project, Path::new(cand), &[one.name.as_str()])),
        [one] if one.root.is_none() => {
            Ok(Some(ResolvedJj { ws_id: one.name.clone(), forget_name: Some(one.name.clone()) }))
        }
        [one] => {
            let other = one.root.as_deref().map_or_else(|| "another path".to_string(), |p| p.display().to_string());
            bail!("jj workspace {cand} is registered at {other}, not this moved folder");
        }
        _ => bail!("jj workspace {cand} appears more than once in jj workspace list"),
    }
}

/// Resolve a renamed jj workspace's identity and forget name from its on-disk
/// record and `jj workspace list`.
pub(crate) fn resolve_jj_identity(
    regs: &[Registered],
    project: &Path,
    project_name: &str,
    ws_dir: &Path,
) -> Result<Option<ResolvedJj>> {
    if !is_secondary_workspace_root(ws_dir) {
        return Ok(None);
    }
    let record = read_record(ws_dir);
    let origin_canon = record.origin_dir.as_deref().map(canonicalize_missing);
    let candidate_id = record
        .ws_id
        .or_else(|| record.origin_dir.as_deref().and_then(|origin| discover::ws_id_of(origin, project_name)));
    select_renamed_jj_name(project, regs, origin_canon.as_deref(), candidate_id.as_deref())
}

/// Resolve a renamed git-only worktree's `ws_id` from `.workon.json` or its
/// git worktree origin path.
pub(crate) fn resolve_git_identity(project_name: &str, ws_dir: &Path) -> Option<String> {
    if !is_secondary_workspace_root(ws_dir) {
        return None;
    }
    let record = read_record(ws_dir);
    record.ws_id.or_else(|| record.origin_dir.as_deref().and_then(|origin| discover::ws_id_of(origin, project_name)))
}

/// Validate that `destroy` may operate on `ws_dir` and, once permitted, repair
/// a broken relative `.jj/repo` pointer so teardown can snapshot unsaved edits.
pub(crate) fn prepare_destroy(project_dir: &Path, ws_dir: &Path) -> Result<()> {
    assert_destroy_allowed(project_dir, ws_dir)?;
    repair_jj_repo_pointer(project_dir, ws_dir)
}

/// Safety gate for `workon destroy`: accepts a direct child of `~/.worktrees`
/// (except `.kept`), or a folder outside `~/.worktrees` ONLY when it is a
/// secondary workspace with a regular `.workon.json` whose recorded original
/// path (and git worktree origin, if present) is a direct child of
/// `~/.worktrees` and jj does not register the folder at its current outside
/// path.
pub(crate) fn assert_destroy_allowed(project_dir: &Path, ws_dir: &Path) -> Result<()> {
    let worktrees = discover::worktrees_dir()?;
    assert_destroy_allowed_in(&worktrees, project_dir, ws_dir)
}

fn assert_destroy_allowed_in(worktrees: &Path, project_dir: &Path, ws_dir: &Path) -> Result<()> {
    let root = std::fs::canonicalize(worktrees).with_context(|| format!("{} does not exist", worktrees.display()))?;
    let target =
        std::fs::canonicalize(ws_dir).with_context(|| format!("cannot resolve workspace path {}", ws_dir.display()))?;
    let project = canonical(project_dir);
    let refuse = || bail!("refusing to operate on {} — not a workspace under {}", target.display(), root.display());

    if same_path(&target, &project)
        || same_path(&target, &root)
        || target.starts_with(root.join(discover::KEPT_DIR))
        || target.starts_with(root.join(discover::DELETING_DIR))
        || target.starts_with(root.join(discover::REMOVALS_DIR))
    {
        return refuse();
    }
    if target.starts_with(&root) {
        if target.parent() == Some(root.as_path()) {
            return Ok(());
        }
        return refuse();
    }

    if !is_secondary_workspace_root(&target) {
        return refuse();
    }
    let record = read_record(&target);
    if !record.has_meta {
        return refuse();
    }
    let Some(origin) = record.origin_dir.as_deref() else {
        return refuse();
    };
    if !is_direct_child_origin(&root, origin) {
        return refuse();
    }
    if let Some(git_origin) = record.git_origin.as_deref()
        && !is_direct_child_origin(&root, git_origin)
    {
        return refuse();
    }
    if project.join(".jj").is_dir() && crate::registered::name_at_root(&project, &target)?.is_some() {
        return refuse();
    }
    Ok(())
}

/// If `ws_dir` is a secondary jj workspace whose `.jj/repo` file no longer
/// resolves to `<project_dir>/.jj/repo` (because the folder was moved to another
/// depth), rewrite `.jj/repo` to the canonical project repo directory.
pub(crate) fn repair_jj_repo_pointer(project_dir: &Path, ws_dir: &Path) -> Result<()> {
    let marker = ws_dir.join(".jj").join("repo");
    if !is_regular_file(&marker) {
        return Ok(());
    }
    let expected = project_dir.join(".jj").join("repo");
    if !expected.is_dir() {
        return Ok(());
    }
    let expected_canon = std::fs::canonicalize(&expected).unwrap_or(expected);
    let points_to_expected = std::fs::read_to_string(&marker).ok().and_then(|raw| {
        let base = marker.parent()?;
        let resolved = std::fs::canonicalize(base.join(raw.trim())).ok()?;
        Some(same_path(&resolved, &expected_canon))
    });
    if points_to_expected == Some(true) {
        return Ok(());
    }
    let target = crate::workspace::path_str(&expected_canon);
    std::fs::write(&marker, target.as_bytes())
        .with_context(|| format!("failed to repair {} for moved workspace", marker.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn reg(name: &str, root: Option<&str>) -> Registered {
        Registered { name: name.to_string(), root: root.map(PathBuf::from), exact: true }
    }

    #[test]
    fn select_renamed_jj_name_handles_rooted_rootless_forgotten_and_conflicts() {
        let origin = Path::new("/wt/proj-ws-1");
        let regs = vec![reg("default", Some("/proj")), reg("ws-1", Some("/wt/proj-ws-1"))];
        assert_eq!(
            select_renamed_jj_name(Path::new("/p"), &regs, Some(origin), Some("ws-1")).unwrap(),
            Some(ResolvedJj { ws_id: "ws-1".into(), forget_name: Some("ws-1".into()) })
        );

        // jj 0.45.1: unreachable root comes back as None.
        let regs_45 = vec![reg("default", Some("/proj")), reg("ws-1", None)];
        assert_eq!(
            select_renamed_jj_name(Path::new("/p"), &regs_45, Some(origin), Some("ws-1")).unwrap(),
            Some(ResolvedJj { ws_id: "ws-1".into(), forget_name: Some("ws-1".into()) })
        );

        // Already forgotten: keeps ws_id, skips jj workspace forget.
        let regs_gone = vec![reg("default", Some("/proj"))];
        assert_eq!(
            select_renamed_jj_name(Path::new("/p"), &regs_gone, Some(origin), Some("ws-1")).unwrap(),
            Some(ResolvedJj { ws_id: "ws-1".into(), forget_name: None })
        );

        // Registered at a different path: refused so we never forget another workspace.
        let regs_other = vec![reg("ws-1", Some("/other/live"))];
        let err =
            select_renamed_jj_name(Path::new("/p"), &regs_other, Some(origin), Some("ws-1")).unwrap_err().to_string();
        assert!(err.contains("registered at /other/live"), "{err}");
    }

    #[test]
    fn assert_destroy_allowed_in_rejects_forged_git_origin_outside_worktrees() {
        let tmp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(tmp.path()).unwrap();
        let worktrees = base.join("worktrees");
        let proj = base.join("proj");
        let moved = base.join("moved");
        std::fs::create_dir_all(&worktrees).unwrap();
        std::fs::create_dir_all(proj.join(".git/worktrees/ext")).unwrap();
        std::fs::create_dir_all(&moved).unwrap();
        std::fs::write(proj.join(".git/worktrees/ext/gitdir"), format!("{}/ext/.git\n", base.display())).unwrap();
        std::fs::write(moved.join(".git"), format!("gitdir: {}/.git/worktrees/ext\n", proj.display())).unwrap();
        std::fs::write(
            moved.join(".workon.json"),
            serde_json::json!({
                "ws_id": "ws-fake",
                "ws_dir": worktrees.join("proj-ws-fake").display().to_string()
            })
            .to_string(),
        )
        .unwrap();

        let err = assert_destroy_allowed_in(&worktrees, &proj, &moved).unwrap_err().to_string();
        assert!(err.contains("not a workspace under"), "{err}");
    }

    proptest! {
        #[test]
        fn is_direct_child_path_accepts_only_clean_immediate_children_other_than_kept(
            root_parts in proptest::collection::vec("[a-z]{1,5}", 1..4),
            child in "[a-z0-9._-]{1,12}",
        ) {
            let root = root_parts.iter().fold(PathBuf::from("/"), |p, c| p.join(c));
            let direct = root.join(&child);
            let expected = child != "." && child != ".." && !discover::is_reserved_child(std::ffi::OsStr::new(&child));
            prop_assert_eq!(is_direct_child_path(&root, &direct), expected);

            // Deeper child, sibling of root, traversal, and relative paths are always rejected.
            prop_assert!(!is_direct_child_path(&root, &root.join("a").join("b")));
            prop_assert!(!is_direct_child_path(&root, &root.join("..").join("sibling")));
            prop_assert!(!is_direct_child_path(&root, Path::new(&child)));
            let sibling_root = PathBuf::from(format!("{}-evil", root.display()));
            prop_assert!(!is_direct_child_path(&root, &sibling_root.join("ws")));
        }

        #[test]
        fn select_renamed_jj_name_prefers_origin_root_then_unrooted_record(
            ws in "[a-z][a-z0-9-]{1,10}",
            other in "[a-z][a-z0-9-]{1,10}",
        ) {
            prop_assume!(ws != other);
            let origin = PathBuf::from("/wt").join(format!("proj-{ws}"));
            let regs_rooted = vec![
                reg(&other, Some("/wt/proj-other")),
                reg(&ws, Some(origin.to_str().unwrap())),
            ];
            let got = select_renamed_jj_name(Path::new("/p"), &regs_rooted, Some(&origin), None).unwrap();
            prop_assert_eq!(got, Some(ResolvedJj { ws_id: ws.clone(), forget_name: Some(ws.clone()) }));

            let regs_unrooted = vec![reg(&other, Some("/wt/proj-other")), reg(&ws, None)];
            let got_45 = select_renamed_jj_name(Path::new("/p"), &regs_unrooted, Some(&origin), Some(&ws)).unwrap();
            prop_assert_eq!(got_45, Some(ResolvedJj { ws_id: ws.clone(), forget_name: Some(ws) }));
        }
    }
}
