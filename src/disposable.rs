//! What a project itself says is not work: the text of `.workon-disposable`, as committed on
//! its trunk. One exact path or name per line, no patterns. A line with a `/` is a path from
//! the repository root and covers what is under it; a line without one is a name, and covers
//! every file and directory called that. Blank lines and `#` comments are ignored.

use std::collections::BTreeSet;

pub(crate) const FILE_NAME: &str = ".workon-disposable";

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Entry {
    Path(String),
    Name(String),
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Disposable(BTreeSet<Entry>);

impl Disposable {
    /// Whether `rel`, relative to the repository root, is one of these or under one.
    pub(crate) fn covers(&self, rel: &str) -> bool {
        self.0.iter().any(|entry| match entry {
            Entry::Name(name) => rel.split('/').any(|part| part == name),
            Entry::Path(path) => {
                rel.strip_prefix(path.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            }
        })
    }

    /// Only what both say.
    pub(crate) fn and(mut self, other: &Self) -> Self {
        self.0.retain(|entry| other.0.contains(entry));
        self
    }
}

/// `None` when any line is not an exact path or name: a file read in part could mean more
/// than its writer did.
pub(crate) fn parse(text: &str) -> Option<Disposable> {
    let mut entries = BTreeSet::new();
    for line in text.trim_start_matches('\u{feff}').lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let trimmed = line.strip_suffix('/').unwrap_or(line);
        let anchored = trimmed.contains('/');
        let path = trimmed.strip_prefix('/').unwrap_or(trimmed);
        if line.contains(['*', '?', '!', '\\']) || path.split('/').any(|part| matches!(part, "" | "." | "..")) {
            return None;
        }
        let owned = path.to_string();
        entries.insert(if anchored { Entry::Path(owned) } else { Entry::Name(owned) });
    }
    Some(Disposable(entries))
}

#[cfg(test)]
mod tests {
    use super::*;

    proptest::proptest! {
        #[test]
        fn a_line_covers_what_it_names_and_no_longer_name(
            name in "[a-z]{1,8}",
            more in "[a-z]{1,4}",
            above in "[0-9]{1,4}",
        ) {
            let path = parse(&format!("/{}\n", name)).unwrap();
            let under = format!("{}/{}", name, more);
            let longer = format!("{}{}", name, more);
            let lower = format!("{}/{}", above, name);
            proptest::prop_assert!(path.covers(&name) && path.covers(&under));
            proptest::prop_assert!(!path.covers(&longer) && !path.covers(&lower));
            let named = parse(&name).unwrap();
            let deep = format!("{}/{}", lower, more);
            let other = format!("{}/{}", above, longer);
            proptest::prop_assert!(named.covers(&deep) && !named.covers(&other));
        }

        #[test]
        fn any_text_is_read_or_refused(text in "\\PC*") {
            let _ = parse(&text);
        }
    }

    #[test]
    fn a_line_that_is_not_exact_spoils_the_file() {
        for line in ["*.log", "a/?", "!keep", "../x", "a//b", "/", "./a", "a\\b"] {
            assert_eq!(parse(&format!("tmp\n{line}\n")), None, "{line}");
        }
        assert!(parse("# c\n\n a/b/ \n[id]\n").unwrap().covers("x/[id]/y"));
    }
}
