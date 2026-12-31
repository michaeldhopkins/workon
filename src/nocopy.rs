//! Folders a repository names as never copied into a workspace.
//!
//! Inputs: the text of `.workon-nocopy` at the repository root, written by the
//! repository (the owner). One relative path per line. No globs. Blank lines
//! and `#` comments are ignored, and so is a byte order mark.
//!
//! [`parse`] accepts only a cleaned relative path. An absolute path, `..`, or
//! `*` or `?` makes the whole file unusable, and the copy then copies nothing.
//! `[` is part of a name, since folders are called `[id]`; a name with one that
//! is not there may have been meant as a pattern, so it also copies nothing.
//! Each name takes the spelling the disk uses, so a disk that ignores case
//! refuses what it would open. A missing file adds no refusals. [`left_out`] is
//! which of those names matched an ignored path and stayed behind. [`crate::copy_policy::classify`] is the one
//! copy decision and applies the names first, so they win over
//! `.worktreeinclude`, a project `copy` entry, and a dependency tree.
//!
//! There is no size cap on a directory. A cap large enough to keep
//! `node_modules` or `vendor` would still copy a private dump if that tree
//! were admitted, and build output such as `target` is already an excluded
//! ancestor. The allowlist is what may be copied; this file is how a
//! repository refuses one of those.

use std::path::{Path, PathBuf};

use crate::skip_copy;
use crate::vcs::record::sanitize_single_line;

pub(crate) const FILE_NAME: &str = ".workon-nocopy";

const UNREADABLE: &str = "Warning: .workon-nocopy could not be read; copying nothing.";
const UNPARSED: &str = "Warning: .workon-nocopy could not be parsed; copying nothing.";

/// Names to refuse, or a warning when the file cannot be used. A missing file
/// is an empty list.
pub(crate) enum Load {
    Ready(Vec<String>),
    Unusable(String),
}

/// Read `.workon-nocopy`. A directory, a symlink that is not a file, or an
/// unreadable file copies nothing. So does a line that is not a relative path.
pub(crate) fn load(project_dir: &std::path::Path) -> Load {
    let path = project_dir.join(FILE_NAME);
    match std::fs::symlink_metadata(&path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Load::Ready(Vec::new()),
        Err(_) => return Load::Unusable(UNREADABLE.to_string()),
        Ok(_) => {}
    }
    if !std::fs::metadata(&path).is_ok_and(|meta| meta.is_file()) {
        return Load::Unusable(UNREADABLE.to_string());
    }
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(_) => return Load::Unusable(UNREADABLE.to_string()),
    };
    let Ok(names) = parse(&text) else {
        return Load::Unusable(UNPARSED.to_string());
    };
    let absent = |name: &&String| name.contains('[') && project_dir.join(name).symlink_metadata().is_err();
    if let Some(name) = names.iter().find(absent) {
        return Load::Unusable(format!(
            "Warning: .workon-nocopy names {}, which is not there. A name is a path, not a pattern; copying nothing.",
            sanitize_single_line(name)
        ));
    }
    Load::Ready(names.iter().map(|name| as_on_disk(project_dir, name)).collect())
}

/// `name` spelled as its folders are on disk. A part that is not there stays as written.
fn as_on_disk(root: &Path, name: &str) -> String {
    let mut spelled = PathBuf::new();
    for part in name.split('/') {
        let folder = root.join(&spelled);
        spelled.push(entry_name(&folder, part).unwrap_or_else(|| part.to_string()));
    }
    spelled.to_string_lossy().into_owned()
}

/// The name `folder` lists for what `part` opens: the same spelling, or the entry with the
/// same file behind it.
fn entry_name(folder: &Path, part: &str) -> Option<String> {
    let opened = folder.join(part).symlink_metadata().ok()?;
    let entries: Vec<_> = std::fs::read_dir(folder).ok()?.flatten().collect();
    let exact = entries.iter().find(|entry| entry.file_name() == part);
    let found = exact.or_else(|| entries.iter().find(|entry| same_file(entry, &opened, part)))?;
    found.file_name().into_string().ok()
}

#[cfg(unix)]
fn same_file(entry: &std::fs::DirEntry, opened: &std::fs::Metadata, _part: &str) -> bool {
    use std::os::unix::fs::MetadataExt;
    entry.metadata().is_ok_and(|meta| meta.dev() == opened.dev() && meta.ino() == opened.ino())
}

/// Windows gives no file number to compare; it ignores case, so that is the other spelling.
#[cfg(not(unix))]
fn same_file(entry: &std::fs::DirEntry, _opened: &std::fs::Metadata, part: &str) -> bool {
    entry.file_name().eq_ignore_ascii_case(part)
}

/// The names the file refuses, in order, without duplicates.
pub(crate) fn parse(text: &str) -> Result<Vec<String>, &'static str> {
    let mut names = Vec::new();
    for raw in text.trim_start_matches('\u{feff}').lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.contains(['*', '?']) {
            return Err("globs are not allowed");
        }
        let cleaned = skip_copy::clean(line).map_err(|_| "invalid path")?;
        if !names.contains(&cleaned) {
            names.push(cleaned);
        }
    }
    Ok(names)
}

/// Names that cover at least one ignored path and are not in the workspace, in file order.
pub(crate) fn left_out<'a>(names: &'a [String], paths: &[String], ws_dir: &Path) -> Vec<&'a str> {
    names
        .iter()
        .filter(|name| paths.iter().any(|path| skip_copy::covers(name, path)))
        .filter(|name| ws_dir.join(name).symlink_metadata().is_err())
        .map(String::as_str)
        .collect()
}

pub(crate) fn refusal_line(path: &str) -> String {
    format!("Left out {path} (named in .workon-nocopy)")
}

#[cfg(test)]
mod tests {
    use super::*;

    proptest::proptest! {
        #[test]
        fn a_refusal_covers_the_named_path_and_not_a_sibling(
            name in "[a-z]{1,8}",
            child in "[a-z]{1,6}",
            sibling in "[a-z]{1,8}",
        ) {
            proptest::prop_assume!(sibling != name);
            let names = vec![name.clone()];
            let paths = vec![format!("{name}/{child}"), format!("{sibling}/x"), name.clone()];
            let sibling_only = format!("{sibling}/x");
            let nowhere = std::path::Path::new("/nonexistent");
            proptest::prop_assert_eq!(left_out(&names, &paths, nowhere), vec![name.as_str()]);
            proptest::prop_assert!(left_out(&names, &[sibling_only], nowhere).is_empty());
        }

        #[test]
        fn parsing_keeps_relative_paths_and_rejects_a_glob_or_dotdot(name in "[a-z]{1,8}") {
            let text = format!("# note\n\n{name}/\n{name}\n");
            let parent = format!("../{name}");
            let absolute = format!("/{name}");
            let glob = format!("{name}/*");
            proptest::prop_assert_eq!(parse(&text).unwrap(), vec![name.clone()]);
            proptest::prop_assert!(parse(&parent).is_err());
            proptest::prop_assert!(parse(&absolute).is_err());
            proptest::prop_assert!(parse(&glob).is_err());
            proptest::prop_assert!(parse("").unwrap().is_empty());
        }
    }
}
