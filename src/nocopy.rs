//! Folders a repository names as never copied into a workspace.
//!
//! Inputs: the text of `.workon-nocopy` at the repository root, written by the
//! repository (the owner). One relative path per line. No globs. Blank lines
//! and `#` comments are ignored.
//!
//! [`parse`] accepts only a cleaned relative path. An absolute path, `..`, or
//! a glob character makes the whole file unusable, and the copy then copies
//! nothing. A missing file adds no refusals. [`left_out`] is which of those
//! names matched an ignored path. [`crate::copy_policy::classify`] is the one
//! copy decision and applies the names first, so they win over
//! `.worktreeinclude`, a project `copy` entry, and a dependency tree.
//!
//! There is no size cap on a directory. A cap large enough to keep
//! `node_modules` or `vendor` would still copy a private dump if that tree
//! were admitted, and build output such as `target` is already an excluded
//! ancestor. The allowlist is what may be copied; this file is how a
//! repository refuses one of those.

use crate::skip_copy;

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
    match parse(&text) {
        Ok(names) => Load::Ready(names),
        Err(_) => Load::Unusable(UNPARSED.to_string()),
    }
}

/// The names the file refuses, in order, without duplicates.
pub(crate) fn parse(text: &str) -> Result<Vec<String>, &'static str> {
    let mut names = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.contains(['*', '?', '[']) {
            return Err("globs are not allowed");
        }
        let cleaned = skip_copy::clean(line).map_err(|_| "invalid path")?;
        if !names.contains(&cleaned) {
            names.push(cleaned);
        }
    }
    Ok(names)
}

/// Names that cover at least one ignored path, in file order.
pub(crate) fn left_out<'a>(names: &'a [String], paths: &[String]) -> Vec<&'a str> {
    names.iter().filter(|name| paths.iter().any(|path| skip_copy::covers(name, path))).map(String::as_str).collect()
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
            proptest::prop_assert_eq!(left_out(&names, &paths), vec![name.as_str()]);
            proptest::prop_assert!(left_out(&names, &[sibling_only]).is_empty());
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
