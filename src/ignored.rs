//! Which gitignored files removing a folder would lose: those no tool can be shown to write
//! again, that are not a copy still identical to the project's, and that have changed since
//! workon made the folder.

use std::io::{Error, ErrorKind};
use std::path::Path;

use crate::remade;

/// How many of the lost files a caller asks for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wanted {
    /// Enough to know that there is work.
    First,
    All,
}

fn same_contents(one: &Path, other: &Path) -> bool {
    let size = |path: &Path| std::fs::symlink_metadata(path).ok().filter(std::fs::Metadata::is_file).map(|m| m.len());
    let (Some(a), Some(b)) = (size(one), size(other)) else {
        return false;
    };
    a == b && matches!((std::fs::read(one), std::fs::read(other)), (Ok(a), Ok(b)) if a == b)
}

/// The files under the entries `listed` (relative to `root`, a directory ending in `/` or
/// not) that exist only here. Links are not followed, and removing one loses nothing behind
/// it. A repository inside is judged on its own, by [`crate::nested`].
pub(crate) fn lost(
    root: &Path,
    listed: &[String],
    project: Option<&Path>,
    wanted: Wanted,
) -> Result<Vec<String>, Error> {
    let made = crate::generated::read_meta(root).made;
    let mut judge = remade::Judge::new(root);
    let mut found = Vec::new();
    // Each with whether the directories above it are still to be judged.
    let mut waiting: Vec<(String, bool)> =
        listed.iter().map(|entry| (entry.trim_end_matches('/').to_string(), true)).collect();
    while let Some((rel, unjudged)) = waiting.pop() {
        let parts: Vec<&str> = rel.split('/').collect();
        if parts.iter().any(|part| matches!(*part, ".git" | ".jj")) {
            continue;
        }
        let path = root.join(&rel);
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) => return Err(err),
        };
        // git lists a single file inside an output folder when the pattern names the file.
        if unjudged && (1..parts.len()).any(|end| judge.directory(&parts[..end].join("/"))) {
            continue;
        }
        if meta.is_dir() {
            if judge.directory(&rel) || path.join(".git").exists() || path.join(".jj").exists() {
                continue;
            }
            if crate::nested::is_bare(&path) {
                continue;
            }
            for entry in std::fs::read_dir(&path)? {
                let name = entry?.file_name();
                let name = name.to_str().ok_or_else(|| Error::other("a file name is not utf-8"))?;
                waiting.push((format!("{rel}/{name}"), false));
            }
        } else if meta.is_file() {
            // workon's own record of the workspace.
            if rel == ".workon.json" || judge.file(&rel) {
                continue;
            }
            if crate::generated::is_unmodified(root, &rel)
                || project.is_some_and(|project| same_contents(&path, &project.join(&rel)))
                || made.get(&rel).is_some_and(|hash| hash_of(&path).as_ref() == Some(hash))
            {
                continue;
            }
            found.push(rel);
            if wanted == Wanted::First {
                break;
            }
        }
    }
    found.sort();
    Ok(found)
}

fn hash_of(path: &Path) -> Option<String> {
    std::fs::read(path).ok().map(|bytes| crate::trust::sha256_hex(&bytes))
}

/// What each of `files` holds, to know later whether anyone changed it.
pub(crate) fn hashes(root: &Path, files: &[String]) -> std::collections::BTreeMap<String, String> {
    files.iter().filter_map(|rel| Some((rel.clone(), hash_of(&root.join(rel))?))).collect()
}
