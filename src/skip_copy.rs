//! Paths a user asked not to copy into a new workspace.
//!
//! An entry is a path relative to the repository root. It matches that file, or
//! that directory and everything under it, on whole components: `target` does
//! not match `target2`. No globs, and no symlink resolution — the comparison is
//! the path text, nothing else. The list is a convenience, not a boundary.

use std::collections::HashSet;
use std::path::{Component, Path};

use anyhow::{bail, Result};
use serde::Serialize;

/// One skip entry after lexical cleaning, and whether the user passed it as a flag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub path: String,
    pub from_flag: bool,
}

/// One skip entry in `create --json`: the cleaned path, and whether any gitignored file matched it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct SkipHit {
    pub entry: String,
    pub matched: bool,
}

/// Drop `.` and trailing slashes. Refuse an absolute path, an empty one, or one with `..`.
pub(crate) fn clean(raw: &str) -> Result<String> {
    if raw.is_empty() {
        bail!("skip-copy path is empty; give a path relative to the repository root");
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        bail!("skip-copy path '{raw}' is absolute; give a path relative to the repository root");
    }
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
            Component::CurDir => {}
            Component::ParentDir => {
                bail!("skip-copy path '{raw}' contains '..'; give a path relative to the repository root");
            }
            Component::RootDir | Component::Prefix(_) => {
                bail!("skip-copy path '{raw}' is absolute; give a path relative to the repository root");
            }
        }
    }
    if parts.is_empty() {
        bail!("skip-copy path '{raw}' is empty; give a path relative to the repository root");
    }
    Ok(parts.join("/"))
}

/// `entry` is `path`, or a directory that contains `path`. Both are cleaned relative paths.
pub(crate) fn covers(entry: &str, path: &str) -> bool {
    path == entry || path.strip_prefix(entry).is_some_and(|rest| rest.starts_with('/'))
}

/// Flag entries, then config entries. A bad path in either is an error.
pub(crate) fn combine(flag: &[String], config: &[String]) -> Result<Vec<Entry>> {
    let mut entries = Vec::with_capacity(flag.len() + config.len());
    for raw in flag {
        entries.push(Entry { path: clean(raw)?, from_flag: true });
    }
    for raw in config {
        entries.push(Entry { path: clean(raw)?, from_flag: false });
    }
    Ok(entries)
}

/// Files the copy keeps: those no entry covers. Order stays as given.
pub(crate) fn without_skipped(files: &[String], entries: &[Entry]) -> Vec<String> {
    files.iter().filter(|file| !entries.iter().any(|entry| covers(&entry.path, file))).cloned().collect()
}

/// One row per entry, against the gitignored paths the copy is choosing from.
pub(crate) fn report(entries: &[Entry], files: &[String]) -> Vec<SkipHit> {
    entries
        .iter()
        .map(|entry| SkipHit { entry: entry.path.clone(), matched: files.iter().any(|file| covers(&entry.path, file)) })
        .collect()
}

/// One warning per distinct flag entry that matched nothing. Config entries stay quiet.
pub(crate) fn flag_warnings(entries: &[Entry], hits: &[SkipHit]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut lines = Vec::new();
    for (entry, hit) in entries.iter().zip(hits) {
        if entry.from_flag && !hit.matched && seen.insert(entry.path.clone()) {
            lines.push(format!("Warning: --skip-copy '{}' matched no gitignored file", entry.path));
        }
    }
    lines
}

/// A top-level directory must be copied file by file when an entry is that directory or inside it.
/// Cloning it whole would bring the skipped paths along.
pub(crate) fn blocks_clone(top: &str, entries: &[Entry]) -> bool {
    entries.iter().any(|entry| covers(top, &entry.path))
}

/// `skip_copy` from the global workon config. An empty file is an empty list.
pub(crate) fn parse_config(text: &str) -> Result<Vec<String>> {
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let file: ConfigFile = toml::from_str(text).map_err(|err| anyhow::anyhow!("workon config: {err}"))?;
    Ok(file.skip_copy)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    #[serde(default)]
    skip_copy: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean_ok(raw: &str) -> String {
        clean(raw).unwrap_or_else(|err| panic!("clean {raw:?}: {err}"))
    }

    #[test]
    fn cleaning_drops_dot_and_a_trailing_slash() {
        assert_eq!(clean_ok("./target/"), "target");
        assert_eq!(clean_ok("foo/./bar/"), "foo/bar");
        assert_eq!(clean_ok("config/master.key"), "config/master.key");
    }

    #[test]
    fn cleaning_refuses_an_empty_absolute_or_parent_path() {
        let empty = clean("").unwrap_err().to_string();
        assert!(empty.contains("empty"), "{empty}");
        let dot = clean(".").unwrap_err().to_string();
        assert!(dot.contains("empty"), "{dot}");
        let dots = clean("./").unwrap_err().to_string();
        assert!(dots.contains("empty"), "{dots}");
        for raw in ["..", "foo/../bar", "foo/..", "./.."] {
            let err = clean(raw).unwrap_err().to_string();
            assert!(err.contains(".."), "{raw}: {err}");
        }
        for raw in ["/tmp/secret", "/target"] {
            let err = clean(raw).unwrap_err().to_string();
            assert!(err.contains("absolute"), "{raw}: {err}");
        }
    }

    #[test]
    fn an_entry_does_not_cover_a_longer_name_or_a_glob() {
        assert!(covers("target", "target"));
        assert!(covers("target", "target/debug/app"));
        assert!(!covers("target", "target2"));
        assert!(!covers("target", "target2/app"));
        assert!(!covers("target/*", "target/foo"));
        assert!(covers("build/sub", "build/sub"));
        assert!(covers("build/sub", "build/sub/lib.a"));
        assert!(!covers("build/sub", "build/out.o"));
        assert!(!covers("secret.key", "secret.key.bak"));
    }

    #[test]
    fn flag_entries_and_config_entries_add_and_a_flag_miss_warns_once() {
        let entries =
            combine(&["./secret.key/".into(), "gone".into(), "gone".into()], &["target".into(), "also-gone".into()])
                .unwrap();
        assert_eq!(
            entries,
            vec![
                Entry { path: "secret.key".into(), from_flag: true },
                Entry { path: "gone".into(), from_flag: true },
                Entry { path: "gone".into(), from_flag: true },
                Entry { path: "target".into(), from_flag: false },
                Entry { path: "also-gone".into(), from_flag: false },
            ]
        );
        let files = vec!["secret.key".into(), "target/app".into(), "target2/app".into()];
        let hits = report(&entries, &files);
        assert_eq!(
            hits,
            vec![
                SkipHit { entry: "secret.key".into(), matched: true },
                SkipHit { entry: "gone".into(), matched: false },
                SkipHit { entry: "gone".into(), matched: false },
                SkipHit { entry: "target".into(), matched: true },
                SkipHit { entry: "also-gone".into(), matched: false },
            ]
        );
        assert_eq!(
            flag_warnings(&entries, &hits),
            vec!["Warning: --skip-copy 'gone' matched no gitignored file".to_string()]
        );
        assert_eq!(without_skipped(&files, &entries), vec!["target2/app".to_string()]);
    }

    #[test]
    fn a_config_miss_does_not_warn_and_a_bad_config_path_is_an_error() {
        let entries = combine(&[], &["missing".into()]).unwrap();
        let hits = report(&entries, &[]);
        assert!(flag_warnings(&entries, &hits).is_empty());
        let err = combine(&[], &["../secret".into()]).unwrap_err().to_string();
        assert!(err.contains(".."), "{err}");
    }

    #[test]
    fn the_config_file_is_a_skip_copy_list() {
        assert!(parse_config("").unwrap().is_empty());
        assert_eq!(parse_config("skip_copy = [\"target\", \"node_modules\"]\n").unwrap(), ["target", "node_modules"]);
        let err = parse_config("skip-copy = [\"target\"]\n").unwrap_err().to_string();
        assert!(err.contains("unknown"), "{err}");
    }

    #[test]
    fn a_clone_is_blocked_when_an_entry_is_inside_the_directory() {
        let entries = combine(&["build/sub".into()], &["target".into()]).unwrap();
        assert!(blocks_clone("build", &entries));
        assert!(blocks_clone("target", &entries));
        assert!(!blocks_clone("target2", &entries));
        assert!(!blocks_clone("secret.key", &entries));
    }

    proptest::proptest! {
        /// Whole components only: the entry covers itself and paths under it, and a name that
        /// merely begins with those characters (`target` / `target2`) stays uncovered.
        #[test]
        fn an_entry_covers_its_path_and_children_not_a_longer_name(
            parts in proptest::collection::vec("[a-z][a-z0-9]{0,6}", 1..4),
            extra in "[a-z0-9]{1,6}",
            child in proptest::collection::vec("[a-z0-9]{1,6}", 0..3),
        ) {
            let entry = parts.join("/");
            let mut under = entry.clone();
            for part in &child {
                under.push('/');
                under.push_str(part);
            }
            proptest::prop_assert!(covers(&entry, &under));
            let longer = format!("{entry}{extra}");
            proptest::prop_assert!(!covers(&entry, &longer));
            let longer_child = format!("{longer}/x");
            proptest::prop_assert!(!covers(&entry, &longer_child));
        }

        /// `.` and a trailing slash do not change the path. `..` and a leading slash are refused,
        /// and cleaning a cleaned path changes nothing.
        #[test]
        fn cleaning_drops_dot_and_a_trailing_slash_and_refuses_dotdot(
            parts in proptest::collection::vec("[a-z][a-z0-9]{0,6}", 1..4),
            leading_dot in proptest::bool::ANY,
            trailing_slash in proptest::bool::ANY,
            dot_between in proptest::bool::ANY,
        ) {
            let mut raw = String::new();
            if leading_dot {
                raw.push_str("./");
            }
            for (i, part) in parts.iter().enumerate() {
                if i > 0 {
                    raw.push('/');
                    if dot_between {
                        raw.push_str("./");
                    }
                }
                raw.push_str(part);
            }
            if trailing_slash {
                raw.push('/');
            }
            let cleaned = clean(&raw).unwrap();
            proptest::prop_assert_eq!(&cleaned, &parts.join("/"));
            proptest::prop_assert_eq!(clean(&cleaned).unwrap(), cleaned);
            let parent = clean(&format!("{raw}/../x")).unwrap_err().to_string();
            proptest::prop_assert!(parent.contains(".."), "{}", parent);
            let absolute = clean(&format!("/{raw}")).unwrap_err().to_string();
            proptest::prop_assert!(absolute.contains("absolute"), "{}", absolute);
        }

        /// A path is left out exactly when some entry covers it, and the others keep their order.
        #[test]
        fn a_skipped_path_is_one_an_entry_covers(
            files in proptest::collection::vec("[a-z]{1,6}(/[a-z]{1,6}){0,2}", 0..6),
            paths in proptest::collection::vec("[a-z]{1,6}(/[a-z]{1,6}){0,2}", 0..4),
        ) {
            let entries: Vec<Entry> = paths.into_iter().map(|path| Entry { path, from_flag: false }).collect();
            let kept = without_skipped(&files, &entries);
            let expected: Vec<String> =
                files.iter().filter(|file| !entries.iter().any(|entry| covers(&entry.path, file))).cloned().collect();
            proptest::prop_assert_eq!(kept, expected);
        }
    }
}
