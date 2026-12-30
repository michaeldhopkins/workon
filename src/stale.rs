//! Lockfile-drift checks for dependency trees cloned into a new workspace.
//!
//! `workon create` clones installed dependency trees (`node_modules`, …) from
//! the project into the fresh worktree so a workspace starts warm. When the
//! tree was installed from a lockfile that differs from the workspace's own
//! commit (workon#6), workon prints one warning line naming the reinstall.

use std::path::Path;

/// The lockfiles whose dependency trees workon clones: the lockfile, the
/// directory the installed tree lives in (a warning is worth giving only when
/// that directory was copied into the workspace), and the command that
/// reinstalls from the workspace's own lockfile.
const LOCKFILES: &[(&str, &str, &str)] = &[
    ("package-lock.json", "node_modules", "npm install"),
    ("npm-shrinkwrap.json", "node_modules", "npm install"),
    ("yarn.lock", "node_modules", "yarn install"),
    ("pnpm-lock.yaml", "node_modules", "pnpm install"),
];

/// What the drift check says about one lockfile: the cloned dependency tree
/// can no longer match what the workspace's build expects.
enum Drift {
    /// The lockfile the tree was installed from differs from the workspace's.
    Changed,
    /// The project has a lockfile behind its tree; the workspace's commit has none.
    Missing,
}

/// Drift between the lockfile the project's installed dependencies came from
/// (`installed`) and the workspace's (`workspace`), compared by hash. `None`
/// when there is nothing to warn about: no lockfile behind the tree to
/// compare, or the two agree.
fn lock_drift(installed: Option<&str>, workspace: Option<&str>) -> Option<Drift> {
    match (installed, workspace) {
        (None, _) => None,
        (Some(_), None) => Some(Drift::Missing),
        (Some(a), Some(b)) if a != b => Some(Drift::Changed),
        (Some(_), Some(_)) => None,
    }
}

/// Drift worth a warning: the dependency tree was copied, and the lockfile
/// behind it does not match the workspace. `None` when the tree was not copied.
fn drift_if_copied(copied: bool, installed: Option<&str>, workspace: Option<&str>) -> Option<Drift> {
    if !copied {
        return None;
    }
    lock_drift(installed, workspace)
}

/// The one warning line for one lockfile's drift (workon#6), or nothing.
fn drift_line(
    lock: &str,
    deps: &str,
    install: &str,
    copied: bool,
    installed: Option<&str>,
    workspace: Option<&str>,
) -> Option<String> {
    match drift_if_copied(copied, installed, workspace) {
        Some(Drift::Changed) => Some(format!(
            "Warning: {deps} was cloned from a {lock} that differs from this workspace's; run '{install}' in the workspace."
        )),
        Some(Drift::Missing) => Some(format!(
            "Warning: {deps} was cloned from the project's {lock}, which this workspace does not have; run '{install}' in the workspace."
        )),
        None => None,
    }
}

/// The sha256 of the lockfile at `path`, if there is one to hash.
fn lockfile_hash(path: &Path) -> Option<String> {
    std::fs::read(path).ok().map(|bytes| crate::trust::sha256_hex(&bytes))
}

/// The drift warnings for one project/workspace pair: one line per lockfile
/// whose project-side hash (what the cloned tree was installed from) no
/// longer matches the workspace's own commit. Silent when the tree was not
/// copied into the workspace, when the project has no lockfile behind its
/// tree, or when the two agree.
fn drift_lines(project_dir: &Path, ws_dir: &Path) -> Vec<String> {
    let mut lines = Vec::new();
    for &(lock, deps, install) in LOCKFILES {
        // The directory is in the workspace only when the copy brought it across.
        let copied = project_dir.join(deps).is_dir() && ws_dir.join(deps).is_dir();
        if !copied {
            continue;
        }
        let installed = lockfile_hash(&project_dir.join(lock));
        let workspace = lockfile_hash(&ws_dir.join(lock));
        if let Some(line) = drift_line(lock, deps, install, copied, installed.as_deref(), workspace.as_deref()) {
            lines.push(line);
        }
    }
    lines
}

/// `workon create`'s drift check, run after the gitignored files are cloned
/// into the fresh workspace: one warning line per lockfile the cloned
/// dependency trees were installed from but the workspace's own commit does
/// not share. A tree that was not copied into the workspace says nothing.
pub(crate) fn warn_lockfile_drift(project_dir: &Path, ws_dir: &Path) {
    for line in drift_lines(project_dir, ws_dir) {
        eprintln!("{line}");
    }
}

#[cfg(test)]
pub(crate) fn drift_lines_for(project_dir: &Path, ws_dir: &Path) -> Vec<String> {
    drift_lines(project_dir, ws_dir)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// A directory tree named `name` under `tmp` holding `files`.
    fn tree(tmp: &Path, name: &str, files: &[(&str, &str)]) -> PathBuf {
        let root = tmp.join(name);
        for (rel, body) in files {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().expect("a parent")).expect("the parent dirs");
            std::fs::write(path, body).expect("the file");
        }
        root
    }

    const LOCK_A: &str = "{\"lockfileVersion\":3,\"packages\":\"a\"}";
    const LOCK_B: &str = "{\"lockfileVersion\":3,\"packages\":\"b\"}";

    /// A project whose node_modules was installed from a different lockfile
    /// than the workspace's commit gets the one warning line, naming the
    /// tree, the lockfile and the reinstall (workon#6).
    #[test]
    fn drift_lines_warn_when_the_cloned_tree_came_from_a_different_lockfile() {
        let tmp = tempfile::tempdir().unwrap();
        let project =
            tree(tmp.path(), "project", &[("package-lock.json", LOCK_A), ("node_modules/leftpad/index.js", "x\n")]);
        let workspace =
            tree(tmp.path(), "workspace", &[("package-lock.json", LOCK_B), ("node_modules/leftpad/index.js", "x\n")]);

        assert_eq!(
            drift_lines(&project, &workspace),
            vec![
                "Warning: node_modules was cloned from a package-lock.json that differs from this workspace's; run 'npm install' in the workspace."
                    .to_string()
            ]
        );
    }

    /// Matching lockfiles — the tree was installed from the very lockfile the
    /// workspace checks out — mean nothing to warn about.
    #[test]
    fn drift_lines_are_silent_when_the_lockfiles_match() {
        let tmp = tempfile::tempdir().unwrap();
        let project =
            tree(tmp.path(), "project", &[("package-lock.json", LOCK_A), ("node_modules/leftpad/index.js", "x\n")]);
        let workspace =
            tree(tmp.path(), "workspace", &[("package-lock.json", LOCK_A), ("node_modules/leftpad/index.js", "x\n")]);

        assert!(drift_lines(&project, &workspace).is_empty());
    }

    /// A tree installed from a lockfile the workspace's commit does not have
    /// is drift too: the warning names it (workon#6).
    #[test]
    fn drift_lines_warn_when_the_workspace_has_no_lockfile() {
        let tmp = tempfile::tempdir().unwrap();
        let project =
            tree(tmp.path(), "project", &[("package-lock.json", LOCK_A), ("node_modules/leftpad/index.js", "x\n")]);
        let workspace = tree(tmp.path(), "workspace", &[("node_modules/leftpad/index.js", "x\n")]);

        assert_eq!(
            drift_lines(&project, &workspace),
            vec![
                "Warning: node_modules was cloned from the project's package-lock.json, which this workspace does not have; run 'npm install' in the workspace."
                    .to_string()
            ]
        );
    }

    /// node_modules left out of the copy (a skip list, or a copy that did not
    /// land) is not a tree this workspace was cloned, so the lockfile mismatch
    /// says nothing.
    #[test]
    fn drift_lines_stay_silent_when_the_tree_was_not_copied_into_the_workspace() {
        let tmp = tempfile::tempdir().unwrap();
        let project =
            tree(tmp.path(), "project", &[("package-lock.json", LOCK_A), ("node_modules/leftpad/index.js", "x\n")]);
        let workspace = tree(tmp.path(), "workspace", &[("package-lock.json", LOCK_B)]);

        assert!(
            drift_lines(&project, &workspace).is_empty(),
            "node_modules is only in the project, so it was not copied"
        );
    }

    /// Without a tree to have cloned, or without a lockfile behind the
    /// project's tree, there is nothing to compare and nothing to say.
    #[test]
    fn drift_lines_stay_silent_without_a_tree_or_a_project_lockfile() {
        let tmp = tempfile::tempdir().unwrap();
        // No node_modules in the project: nothing was cloned.
        let no_tree = tree(tmp.path(), "no-tree", &[("package-lock.json", LOCK_A)]);
        let workspace_a = tree(tmp.path(), "ws-a", &[("package-lock.json", LOCK_B)]);
        assert!(drift_lines(&no_tree, &workspace_a).is_empty());

        // No lockfile behind the project's tree: nothing to compare against.
        let no_lock = tree(tmp.path(), "no-lock", &[("node_modules/leftpad/index.js", "x\n")]);
        let workspace_b =
            tree(tmp.path(), "ws-b", &[("package-lock.json", LOCK_B), ("node_modules/leftpad/index.js", "x\n")]);
        assert!(drift_lines(&no_lock, &workspace_b).is_empty());
    }

    /// The other JavaScript package managers get their own line, with their own
    /// reinstall command (the yarn case is the one workon#6 reported).
    #[test]
    fn drift_lines_warn_per_package_manager() {
        let tmp = tempfile::tempdir().unwrap();

        for (lock, install) in [("yarn.lock", "yarn install"), ("pnpm-lock.yaml", "pnpm install")] {
            let project = tree(
                tmp.path(),
                &format!("project-{lock}"),
                &[(lock, "old"), ("node_modules/leftpad/index.js", "x\n")],
            );
            let workspace = tree(
                tmp.path(),
                &format!("workspace-{lock}"),
                &[(lock, "new"), ("node_modules/leftpad/index.js", "x\n")],
            );
            assert_eq!(
                drift_lines(&project, &workspace),
                vec![format!(
                    "Warning: node_modules was cloned from a {lock} that differs from this workspace's; run '{install}' in the workspace."
                )]
            );
        }
    }

    proptest::proptest! {
        /// The drift check fires exactly when the cloned tree cannot match the
        /// workspace: the lockfile hashes differ, or the workspace has no
        /// lockfile at all. (Regression, workon#6: node_modules installed from
        /// the project's package-lock.json used to be cloned into a workspace
        /// whose own package-lock.json differed, with no warning.)
        #[test]
        fn drift_fires_exactly_when_the_lockfiles_differ_or_the_workspace_lacks_one(
            hash in "[a-f0-9]{64}",
            other in "[a-f0-9]{64}",
            same in proptest::bool::ANY,
            locked in proptest::bool::ANY,
            workspace_locked in proptest::bool::ANY,
        ) {
            let installed = locked.then_some(hash.as_str());
            let workspace = workspace_locked.then_some(if same { hash.as_str() } else { other.as_str() });
            let drift = lock_drift(installed, workspace);
            match (installed, workspace) {
                (None, _) => proptest::prop_assert!(drift.is_none()),
                (Some(_), None) => proptest::prop_assert!(matches!(drift, Some(Drift::Missing))),
                (Some(a), Some(b)) if a == b => proptest::prop_assert!(drift.is_none()),
                (Some(_), Some(_)) => proptest::prop_assert!(matches!(drift, Some(Drift::Changed))),
            }
        }

        /// The warning needs the dependency tree to have been copied into the
        /// workspace. Once it has, the warning is the lockfile drift.
        #[test]
        fn a_warning_needs_a_copied_tree_and_then_the_lockfile_drift(
            copied in proptest::bool::ANY,
            hash in "[a-f0-9]{64}",
            other in "[a-f0-9]{64}",
            same in proptest::bool::ANY,
            locked in proptest::bool::ANY,
            workspace_locked in proptest::bool::ANY,
        ) {
            let installed = locked.then_some(hash.as_str());
            let workspace = workspace_locked.then_some(if same { hash.as_str() } else { other.as_str() });
            let got = drift_if_copied(copied, installed, workspace);
            if !copied {
                proptest::prop_assert!(got.is_none());
            } else {
                proptest::prop_assert!(drifts_match(got, lock_drift(installed, workspace)));
            }
        }
    }

    fn drifts_match(left: Option<Drift>, right: Option<Drift>) -> bool {
        matches!(
            (left, right),
            (None, None) | (Some(Drift::Changed), Some(Drift::Changed)) | (Some(Drift::Missing), Some(Drift::Missing))
        )
    }
}
