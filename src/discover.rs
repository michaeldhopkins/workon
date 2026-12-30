//! Live inference of workspace structure from the filesystem plus git/jj, so the
//! headless subcommands need no registry. The worktrees under `~/.worktrees` are
//! the source of truth; this module reads facts back off them. Anything stored
//! (in `.workon.json`) is only what can't be inferred — see
//! specs/non-interactive-workspaces.md.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use vcs_runner::run_git_utf8;

/// How a workspace reference on the command line is interpreted.
#[derive(Debug, PartialEq, Eq)]
pub enum WsRef {
    /// No reference given — use the workspace the cwd sits inside.
    Cwd,
    /// A filesystem path to the worktree.
    Path(PathBuf),
    /// A ws_id or a `--name` nickname to look up under `~/.worktrees`.
    Token(String),
}

/// `~/.worktrees` — the flat directory every workon workspace lives under.
pub fn worktrees_dir() -> Result<PathBuf> {
    Ok(crate::home::home_dir()?.join(".worktrees"))
}

/// Classify a CLI reference. A value containing `/`, starting with `~`, naming `.`
/// or `..`, or starting with `.` and present in the current directory is a path;
/// anything else is a bare token (ws_id, nickname or folder name). `None` means cwd.
pub fn classify_ref(reference: Option<&str>) -> WsRef {
    match reference {
        None => WsRef::Cwd,
        Some(s) if looks_like_path(s) => WsRef::Path(PathBuf::from(s)),
        // A project whose name starts with a dot has workspace folders that do too, so such
        // a name is a path only when something of that name is in the current directory.
        Some(s) if s.starts_with('.') && Path::new(s).exists() => WsRef::Path(PathBuf::from(s)),
        Some(s) => WsRef::Token(s.to_string()),
    }
}

fn looks_like_path(s: &str) -> bool {
    s.contains('/') || s.starts_with('~') || s == "." || s == ".."
}

/// Recover the ws_id from a worktree dir by stripping the `<project_name>-`
/// prefix its name carries (e.g. `acme-ws-abc123-fix` under project `acme` ->
/// `ws-abc123-fix`). `None` if the name doesn't carry that prefix.
pub fn ws_id_of(ws_dir: &Path, project_name: &str) -> Option<String> {
    let base = ws_dir.file_name()?.to_str()?;
    base.strip_prefix(&format!("{project_name}-")).map(String::from)
}

/// The project directory a worktree belongs to: the parent of its common git
/// dir. Works for git worktrees and for jj workspaces, which workon backs with a
/// git worktree pointer so `git -C <ws> rev-parse` resolves to the main repo.
pub fn project_dir_of(ws_dir: &Path) -> Result<PathBuf> {
    let common = git_common_dir(ws_dir)?;
    common.parent().map(Path::to_path_buf).with_context(|| format!("git common dir {} has no parent", common.display()))
}

/// The repository's common git directory: the main `.git`, never a worktree's
/// own git directory. Resolves `.git` and `commondir` on disk, and asks
/// `git rev-parse --git-common-dir` for unusual layouts or when git environment
/// overrides are active.
pub(crate) fn git_common_dir(start: &Path) -> Result<PathBuf> {
    match fast_git_common_dir(start) {
        FastGitCommonDir::Found(common) => Ok(common),
        FastGitCommonDir::NotARepo => bail!("{} is not inside a git/jj worktree", start.display()),
        FastGitCommonDir::Fallback => {
            let raw = run_git_utf8(start, &["rev-parse", "--path-format=absolute", "--git-common-dir"])
                .with_context(|| format!("{} is not inside a git/jj worktree", start.display()))?;
            let path = PathBuf::from(raw.trim());
            if path.as_os_str().is_empty() {
                bail!("{} is not inside a git/jj worktree", start.display());
            }
            Ok(std::fs::canonicalize(&path).unwrap_or(path))
        }
    }
}

enum FastGitCommonDir {
    Found(PathBuf),
    NotARepo,
    Fallback,
}

fn has_git_env_override() -> bool {
    ["GIT_DIR", "GIT_COMMON_DIR", "GIT_WORK_TREE", "GIT_CEILING_DIRECTORIES", "GIT_OBJECT_DIRECTORY"]
        .iter()
        .any(|var| std::env::var_os(var).is_some())
}

fn fast_git_common_dir(ws_dir: &Path) -> FastGitCommonDir {
    if has_git_env_override() {
        return FastGitCommonDir::Fallback;
    }
    let Ok(start) = std::fs::canonicalize(ws_dir) else {
        return FastGitCommonDir::Fallback;
    };
    if !start.is_dir() {
        return FastGitCommonDir::Fallback;
    }
    for ancestor in start.ancestors() {
        let dot_git = ancestor.join(".git");
        if std::fs::symlink_metadata(&dot_git).is_ok() {
            return resolve_dot_git(ancestor, &dot_git);
        }
        // A bare repository has no `.git` child; let `git` handle it.
        if ancestor.join("HEAD").is_file() && ancestor.join("objects").is_dir() {
            return FastGitCommonDir::Fallback;
        }
    }
    FastGitCommonDir::NotARepo
}

fn resolve_dot_git(ancestor: &Path, dot_git: &Path) -> FastGitCommonDir {
    let Ok(meta) = std::fs::metadata(dot_git) else {
        return FastGitCommonDir::Fallback;
    };
    if meta.is_dir() {
        if dot_git.join("HEAD").exists() && dot_git.join("objects").is_dir() && !dot_git.join("commondir").exists() {
            return std::fs::canonicalize(dot_git).map_or(FastGitCommonDir::Fallback, FastGitCommonDir::Found);
        }
        return FastGitCommonDir::Fallback;
    }
    if !meta.is_file() {
        return FastGitCommonDir::Fallback;
    }
    let Ok(contents) = std::fs::read_to_string(dot_git) else {
        return FastGitCommonDir::Fallback;
    };
    let Some(raw_gitdir) = parse_gitdir_file(&contents) else {
        return FastGitCommonDir::Fallback;
    };
    let gitdir = resolve_against(ancestor, raw_gitdir);
    // Git stops at the first `.git` file and rejects targets without HEAD or objects.
    if !gitdir.join("HEAD").exists() {
        return FastGitCommonDir::NotARepo;
    }
    let commondir_file = gitdir.join("commondir");
    if commondir_file.is_file() {
        let Ok(raw_common) = std::fs::read_to_string(&commondir_file) else {
            return FastGitCommonDir::Fallback;
        };
        let Some(rel_common) = parse_commondir_file(&raw_common) else {
            return FastGitCommonDir::Fallback;
        };
        let common = resolve_against(&gitdir, rel_common);
        if common.join("objects").is_dir() {
            return std::fs::canonicalize(&common).map_or(FastGitCommonDir::Fallback, FastGitCommonDir::Found);
        }
        return FastGitCommonDir::NotARepo;
    }
    if gitdir.join("objects").is_dir() {
        return std::fs::canonicalize(&gitdir).map_or(FastGitCommonDir::Fallback, FastGitCommonDir::Found);
    }
    FastGitCommonDir::NotARepo
}

fn resolve_against(base: &Path, target: &str) -> PathBuf {
    let path = Path::new(target);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

/// Parse a `.git` file's single-line `gitdir: <path>` directive without stripping
/// significant trailing spaces from the path.
pub(crate) fn parse_gitdir_file(contents: &str) -> Option<&str> {
    let line = contents.trim_end_matches(['\r', '\n']);
    if line.contains(['\r', '\n']) {
        return None;
    }
    let path = line.strip_prefix("gitdir: ")?;
    (!path.is_empty()).then_some(path)
}

/// Parse a single-line `commondir` pointer file.
fn parse_commondir_file(contents: &str) -> Option<&str> {
    let line = contents.trim_end_matches(['\r', '\n']);
    if line.is_empty() || line.contains(['\r', '\n']) {
        return None;
    }
    Some(line)
}

/// The main repo that owns `start`. A secondary workspace's `.jj/repo` is a file
/// whose path is relative to the `.jj` directory; the store it names is
/// `<project>/.jj/repo`.
pub(crate) fn jj_project(start: &Path) -> Option<PathBuf> {
    for ancestor in start.ancestors() {
        let marker = ancestor.join(".jj").join("repo");
        if marker.is_dir() {
            return Some(std::fs::canonicalize(ancestor).unwrap_or_else(|_| ancestor.to_path_buf()));
        }
        if marker.is_file() {
            return project_from_repo_file(&marker);
        }
    }
    None
}

fn project_from_repo_file(marker: &Path) -> Option<PathBuf> {
    let pointer = std::fs::read_to_string(marker).ok()?;
    let base = marker.parent()?;
    let store = std::path::absolute(base.join(pointer.trim())).ok()?;
    let store = std::fs::canonicalize(&store).unwrap_or(store);
    store.parent()?.parent().map(Path::to_path_buf)
}

/// The project a worktree belongs to. Git's common dir wins when it resolves;
/// otherwise the `.jj/repo` pointer (a file in a secondary workspace, a directory
/// in the main repo). When both fail, the git error is the one returned.
pub(crate) fn project_of(ws_dir: &Path) -> Result<PathBuf> {
    match project_dir_of(ws_dir) {
        Ok(dir) => Ok(dir),
        Err(err) => jj_project(ws_dir).ok_or(err),
    }
}

pub(crate) struct WorktreeScan {
    /// Immediate subdirectories scanned under `worktrees`, sorted.
    pub(crate) dirs: Vec<PathBuf>,
    /// Resolved project directory for each resolvable worktree in `dirs`.
    pub(crate) projects: BTreeMap<PathBuf, PathBuf>,
    /// Unique in-scope `.jj` project directories (canonicalized).
    pub(crate) jj_projects: Vec<PathBuf>,
    pub(crate) worktrees_c: PathBuf,
}

/// Scan `worktrees` once, resolving each directory's project without invoking `jj`.
pub(crate) fn scan_worktrees(worktrees: &Path, cwd: &Path) -> WorktreeScan {
    let cwd_c = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let worktrees_c = std::fs::canonicalize(worktrees).unwrap_or_else(|_| worktrees.to_path_buf());
    let dirs = list_dirs_in(worktrees);
    let mut projects = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut jj_projects = Vec::new();
    let mut remember_jj = |project: &Path| {
        if !seen.insert(project.to_path_buf()) {
            return;
        }
        let project_c = std::fs::canonicalize(project).unwrap_or_else(|_| project.to_path_buf());
        if project_c != project && !seen.insert(project_c.clone()) {
            return;
        }
        if project_c.starts_with(&cwd_c) && project_c.join(".jj").is_dir() {
            jj_projects.push(project_c);
        }
    };
    if let Some(project) = jj_project(&cwd_c) {
        remember_jj(&project);
    }
    for dir in &dirs {
        if let Ok(project) = project_of(dir) {
            remember_jj(&project);
            projects.insert(dir.clone(), project);
        }
    }
    WorktreeScan { dirs, projects, jj_projects, worktrees_c }
}

/// The immediate directory entries under `~/.worktrees` (each a workspace).
/// Empty when the directory doesn't exist yet.
pub fn list_worktree_dirs() -> Result<Vec<PathBuf>> {
    Ok(list_dirs_in(&worktrees_dir()?))
}

/// Where `destroy` moves files too large to save. It is not a workspace.
pub(crate) const KEPT_DIR: &str = ".kept";

/// Workspace folders on their way out. Not a workspace.
pub(crate) const DELETING_DIR: &str = ".deleting";

/// The records of those removals. Not a workspace.
pub(crate) const REMOVALS_DIR: &str = ".teardown";

/// A direct child of the workspaces folder `root` that is not one of workon's own.
pub(crate) fn is_workspace_folder(dir: &Path, root: &Path) -> bool {
    dir.parent() == Some(root) && !dir.file_name().is_some_and(is_reserved_child)
}

/// `.kept`, `.deleting`, and `.teardown` are workon's own folders.
pub(crate) fn is_reserved_child(name: &std::ffi::OsStr) -> bool {
    name == KEPT_DIR || name == DELETING_DIR || name == REMOVALS_DIR
}

/// Immediate subdirectories of `root` other than workon's own folders, sorted. Empty if `root` is missing.
/// Split from `list_worktree_dirs` so callers (and tests) can scan an arbitrary
/// worktrees root.
pub fn list_dirs_in(root: &Path) -> Vec<PathBuf> {
    let entries = match std::fs::read_dir(root) {
        Ok(e) => e,
        Err(_) => return Vec::new(),
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| !is_reserved_child(&e.file_name()))
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs
}

/// Resolve `path` to its real canonical absolute path, distinguishing missing
/// directories from other resolution failures.
pub(crate) fn canonicalize_ws_path(path: &Path) -> Result<PathBuf> {
    match std::fs::canonicalize(path) {
        Ok(real) => Ok(real),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            bail!("workspace directory {} does not exist", path.display());
        }
        Err(err) => Err(err).with_context(|| format!("cannot resolve workspace path {}", path.display())),
    }
}

/// Refuse any path that isn't a proper subdirectory of the canonicalized
/// `~/.worktrees`. This is the guard that keeps `destroy` from `rm -rf`-ing an
/// arbitrary location: `..` segments and symlink escapes are resolved away
/// before the check. Requires `ws_dir` to exist (so it can be canonicalized).
pub fn assert_under_worktrees(ws_dir: &Path) -> Result<()> {
    assert_under(&worktrees_dir()?, ws_dir)
}

/// A workon workspace is a direct child of `~/.worktrees`. A directory inside
/// one is not a workspace, and destroy must not remove it.
pub(crate) fn is_worktree_dir(ws_dir: &Path) -> bool {
    worktrees_dir().ok().is_some_and(|root| is_direct_child(&root, ws_dir))
}

fn is_direct_child(worktrees: &Path, ws_dir: &Path) -> bool {
    let Ok(root) = std::fs::canonicalize(worktrees) else { return false };
    let Ok(target) = std::fs::canonicalize(ws_dir) else { return false };
    target.parent() == Some(root.as_path())
}

/// [`assert_under_worktrees`] against any root, so tests need not touch `$HOME`.
fn assert_under(worktrees: &Path, ws_dir: &Path) -> Result<()> {
    let root = std::fs::canonicalize(worktrees).with_context(|| format!("{} does not exist", worktrees.display()))?;
    let target =
        std::fs::canonicalize(ws_dir).with_context(|| format!("cannot resolve workspace path {}", ws_dir.display()))?;
    if !is_strictly_inside(&target, &root) || is_reserved_area(&root, &target) {
        bail!("refusing to operate on {} — not a workspace under {}", target.display(), root.display());
    }
    Ok(())
}

/// `target` is below `root` and is not `root` itself. `Path::starts_with`
/// compares whole components, so `/w/worktrees-evil` is not inside `/w/worktrees`.
fn is_reserved_area(root: &Path, target: &Path) -> bool {
    [KEPT_DIR, DELETING_DIR, REMOVALS_DIR].iter().any(|reserved| target.starts_with(root.join(reserved)))
}

fn is_strictly_inside(target: &Path, root: &Path) -> bool {
    target != root && target.starts_with(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_missing_path_is_reported_as_a_missing_directory() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("file"), "x").unwrap();

        let missing = canonicalize_ws_path(&root.path().join("gone")).unwrap_err().to_string();
        assert!(missing.ends_with("gone does not exist"), "{missing}");

        let unresolvable = canonicalize_ws_path(&root.path().join("file/child")).unwrap_err().to_string();
        assert!(unresolvable.starts_with("cannot resolve workspace path "), "{unresolvable}");
    }

    #[test]
    fn classify_ref_distinguishes_path_id_and_cwd() {
        assert_eq!(classify_ref(None), WsRef::Cwd);
        assert_eq!(classify_ref(Some("ws-abc123")), WsRef::Token("ws-abc123".into()));
        assert_eq!(classify_ref(Some("fix-bug")), WsRef::Token("fix-bug".into()));
        assert_eq!(classify_ref(Some("/abs/path")), WsRef::Path("/abs/path".into()));
        assert_eq!(classify_ref(Some("./rel")), WsRef::Path("./rel".into()));
        assert_eq!(classify_ref(Some("a/b")), WsRef::Path("a/b".into()));
        assert_eq!(classify_ref(Some("~/w")), WsRef::Path("~/w".into()));
        assert_eq!(classify_ref(Some("..")), WsRef::Path("..".into()), "a dot with no slash");
        assert_eq!(classify_ref(Some("~")), WsRef::Path("~".into()), "a tilde with no slash");
    }

    #[test]
    fn ws_id_of_strips_project_prefix() {
        assert_eq!(ws_id_of(Path::new("/w/acme-ws-abc123"), "acme"), Some("ws-abc123".to_string()));
        // Nickname suffix stays part of the ws_id.
        assert_eq!(ws_id_of(Path::new("/w/acme-ws-abc123-fix-bug"), "acme"), Some("ws-abc123-fix-bug".to_string()));
    }

    #[test]
    fn ws_id_of_none_when_prefix_absent() {
        // A hyphenated project name must still match as a whole prefix, not a
        // partial one.
        assert_eq!(ws_id_of(Path::new("/w/other-ws-abc"), "acme"), None);
        assert_eq!(ws_id_of(Path::new("/w/mb-ws-abc"), "acme"), None);
    }

    /// A fresh `worktrees` root with one workspace in it, plus a directory beside
    /// the root. Canonical paths, since macOS's temp dir is behind `/var` -> `/private/var`.
    fn worktrees_fixture() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(tmp.path()).unwrap();
        let root = base.join("worktrees");
        let ws = root.join("proj-ws-abc123");
        let outside = base.join("outside");
        for d in [&ws, &outside] {
            std::fs::create_dir_all(d).unwrap();
        }
        (tmp, root, ws, outside)
    }

    #[test]
    fn is_direct_child_is_only_an_immediate_subdirectory() {
        let (_tmp, root, ws, outside) = worktrees_fixture();
        assert!(is_direct_child(&root, &ws), "a workspace directory");
        let nested = ws.join("src");
        std::fs::create_dir(&nested).unwrap();
        assert!(!is_direct_child(&root, &nested), "a directory inside a workspace");
        assert!(!is_direct_child(&root, &outside), "a directory beside the root");
        assert!(!is_direct_child(&root, &root), "the worktrees root itself");
    }

    #[test]
    fn assert_under_accepts_a_workspace_and_refuses_the_root_itself() {
        let (_tmp, root, ws, _) = worktrees_fixture();
        assert!(assert_under(&root, &ws).is_ok(), "a workspace directly under the root");
        let nested = ws.join("src");
        std::fs::create_dir(&nested).unwrap();
        assert!(assert_under(&root, &nested).is_ok(), "anything below the root");
        let err = assert_under(&root, &root).unwrap_err().to_string();
        assert!(err.contains("refusing to operate"), "destroying the root would remove every workspace: {err}");
    }

    #[test]
    fn assert_under_refuses_outside_paths_siblings_and_escapes() {
        let (_tmp, root, ws, outside) = worktrees_fixture();
        let sibling = root.with_file_name("worktrees-evil").join("proj-ws-abc123");
        std::fs::create_dir_all(&sibling).unwrap();
        let escape = ws.join("..").join("..").join("outside");
        for (why, path) in [
            ("a directory beside the root", outside.clone()),
            ("a sibling sharing the root's name as a prefix", sibling),
            ("a `..` escape that lexically starts under the root", escape),
            ("the root's parent", root.parent().unwrap().to_path_buf()),
            ("the filesystem root", PathBuf::from("/")),
        ] {
            let err = assert_under(&root, &path).expect_err(why).to_string();
            assert!(err.contains("refusing to operate"), "{why}: {err}");
        }
    }

    #[test]
    #[cfg(unix)]
    fn assert_under_follows_symlinks_to_where_they_resolve() {
        let (_tmp, root, ws, outside) = worktrees_fixture();
        let link_out = root.join("link-out");
        std::os::unix::fs::symlink(&outside, &link_out).unwrap();
        assert!(assert_under(&root, &link_out).is_err(), "a link under the root pointing outside");
        let link_in = outside.join("link-in");
        std::os::unix::fs::symlink(&ws, &link_in).unwrap();
        assert!(assert_under(&root, &link_in).is_ok(), "a link outside pointing at a workspace");
    }

    #[test]
    fn assert_under_errors_when_either_path_is_missing() {
        let (_tmp, root, ws, _) = worktrees_fixture();
        assert!(assert_under(&root, &root.join("gone")).is_err());
        assert!(assert_under(&root.join("no-such-root"), &ws).is_err());
    }

    proptest::proptest! {
        /// Inside means: more components than the root, and the root's components
        /// as a prefix. A two-letter alphabet makes shared name prefixes
        /// (`ab` vs `abb`) common, which is the case a string prefix gets wrong.
        #[test]
        fn is_strictly_inside_is_a_proper_component_prefix(
            root in proptest::collection::vec("[ab]{1,3}", 0..4),
            target in proptest::collection::vec("[ab]{1,3}", 0..6),
        ) {
            let as_path = |parts: &[String]| parts.iter().fold(PathBuf::from("/"), |p, c| p.join(c));
            let expected = target.len() > root.len() && target[..root.len()] == root[..];
            proptest::prop_assert_eq!(is_strictly_inside(&as_path(&target), &as_path(&root)), expected);
        }

        #[test]
        fn parse_gitdir_file_round_trips_single_line_paths(
            path in "[^\r\n]{1,32}",
            ending in proptest::sample::select(vec!["", "\n", "\r\n"]),
        ) {
            let content = format!("gitdir: {path}{ending}");
            proptest::prop_assert_eq!(parse_gitdir_file(&content), Some(path.as_str()));
            let multi = format!("gitdir: {path}\nextra\n");
            proptest::prop_assert_eq!(parse_gitdir_file(&multi), None);
        }
    }

    #[test]
    fn fast_git_common_dir_resolves_worktree_main_repo_and_non_repo() {
        let tmp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(tmp.path()).unwrap();
        let proj = base.join("proj");
        std::fs::create_dir_all(proj.join(".git/objects")).unwrap();
        std::fs::write(proj.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        let wt_git = proj.join(".git/worktrees/ws-1");
        std::fs::create_dir_all(&wt_git).unwrap();
        std::fs::write(wt_git.join("HEAD"), "deadbeef\n").unwrap();
        std::fs::write(wt_git.join("commondir"), "../..\n").unwrap();

        let ws_abs = base.join("ws-abs");
        std::fs::create_dir(&ws_abs).unwrap();
        std::fs::write(ws_abs.join(".git"), format!("gitdir: {}\n", wt_git.display())).unwrap();
        assert_eq!(project_dir_of(&ws_abs).unwrap(), proj);
        assert_eq!(git_common_dir(&ws_abs).unwrap(), std::fs::canonicalize(proj.join(".git")).unwrap());

        let ws_rel = base.join("ws-rel");
        std::fs::create_dir(&ws_rel).unwrap();
        std::fs::write(ws_rel.join(".git"), "gitdir: ../proj/.git/worktrees/ws-1\n").unwrap();
        assert_eq!(project_dir_of(&ws_rel).unwrap(), proj);

        let nested = ws_abs.join("src/sub");
        std::fs::create_dir_all(&nested).unwrap();
        assert_eq!(project_dir_of(&nested).unwrap(), proj);
        assert_eq!(project_dir_of(&proj).unwrap(), proj);

        let plain = base.join("plain");
        std::fs::create_dir(&plain).unwrap();
        assert!(matches!(fast_git_common_dir(&plain), FastGitCommonDir::NotARepo));
        assert!(project_dir_of(&plain).is_err());

        // Broken gitdir pointer and nested commondir without objects/ are rejected
        // directly without spawning git.
        let broken = base.join("broken");
        std::fs::create_dir(&broken).unwrap();
        std::fs::write(broken.join(".git"), "gitdir: /nonexistent/path\n").unwrap();
        assert!(matches!(fast_git_common_dir(&broken), FastGitCommonDir::NotARepo));
        assert!(project_dir_of(&broken).is_err());

        let nested_git = wt_git.join("worktrees/ws-2");
        std::fs::create_dir_all(&nested_git).unwrap();
        std::fs::write(nested_git.join("HEAD"), "deadbeef\n").unwrap();
        std::fs::write(nested_git.join("commondir"), "../..\n").unwrap();
        let ws_nested = base.join("ws-nested");
        std::fs::create_dir(&ws_nested).unwrap();
        std::fs::write(ws_nested.join(".git"), format!("gitdir: {}\n", nested_git.display())).unwrap();
        assert!(matches!(fast_git_common_dir(&ws_nested), FastGitCommonDir::NotARepo));
        assert!(project_dir_of(&ws_nested).is_err());

        // Malformed `.git` file falls back to git.
        let weird = base.join("weird");
        std::fs::create_dir(&weird).unwrap();
        std::fs::write(weird.join(".git"), "not a gitdir line\n").unwrap();
        assert!(matches!(fast_git_common_dir(&weird), FastGitCommonDir::Fallback));
    }

    #[test]
    fn assert_under_worktrees_rejects_traversal_and_outside() {
        // Outside ~/.worktrees entirely.
        assert!(assert_under_worktrees(Path::new("/etc")).is_err());
        // A `..` escape that lexically looks nested but resolves outside — this
        // is the case a naive starts_with would wrongly allow.
        let escape = worktrees_dir().unwrap().join("..").join("..").join("etc");
        assert!(assert_under_worktrees(&escape).is_err());
    }
}
