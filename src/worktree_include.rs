//! `.worktreeinclude` patterns: gitignore syntax, checked before anything is copied.
//!
//! A leading `/` anchors the pattern at the repository root. It is not a filesystem
//! path. A pattern that leaves the checkout (`..`, or a real absolute path such as
//! `//etc`) makes the whole file unusable. Matching uses the `ignore` crate, which
//! is the gitignore library already in the tree. A negation cannot bring back a
//! path whose parent directory the file excluded: that is git's rule.

use std::path::{Component, Path, PathBuf};

use ignore::gitignore::{Gitignore, GitignoreBuilder};

/// Why `.worktreeinclude` cannot be applied. The copy then uses the built-in policy.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Fault {
    Parse { line: usize },
    Escapes { line: usize },
}

/// What the include file says about one gitignored path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Choice {
    /// Not selected. The built-in policy does not apply either.
    Miss,
    /// Copy this file, with no size cap.
    File,
    /// Clone this directory. `nested` is a repository, a `.jj` root, or a path that
    /// must not be copied.
    WholeDir { nested: bool },
}

/// Patterns from one readable `.worktreeinclude`.
pub(crate) struct Rules {
    patterns: Vec<String>,
    gitignore: Gitignore,
}

impl Rules {
    pub(crate) fn patterns(&self) -> &[String] {
        &self.patterns
    }

    /// Whether git would ignore `rel` using only these patterns.
    ///
    /// A parent directory that is excluded stays excluded: a later `!` line cannot
    /// re-include a file inside it. File-level negations still drop a path.
    pub(crate) fn is_selected(&self, rel: &str, is_dir: bool) -> bool {
        if self.gitignore.is_empty() {
            return false;
        }
        let parts: Vec<&str> = rel.split('/').filter(|part| !part.is_empty()).collect();
        if parts.is_empty() {
            return false;
        }
        let mut acc = String::new();
        for (idx, part) in parts.iter().enumerate() {
            if !acc.is_empty() {
                acc.push('/');
            }
            acc.push_str(part);
            let last = idx + 1 == parts.len();
            match self.gitignore.matched(Path::new(&acc), !last || is_dir) {
                ignore::Match::Ignore(_) => return true,
                ignore::Match::Whitelist(_) if last => return false,
                ignore::Match::Whitelist(_) | ignore::Match::None => {}
            }
        }
        false
    }

    /// Whether a pattern may open the wholly ignored directory `dir`.
    ///
    /// Claude Code's rule: the directory itself matches, or a `**/` pattern's first
    /// name is a component of `dir`, or the pattern names `dir` (`vendor/**/config.json`).
    /// A bare `**/config.json` does not open `vendor`.
    pub(crate) fn reaches_into(&self, dir: &str) -> bool {
        if matches!(self.gitignore.matched(Path::new(dir), true), ignore::Match::Ignore(_)) {
            return true;
        }
        self.patterns.iter().any(|line| !is_negation(line) && pattern_reaches(line, dir))
    }
}

/// Parse `.worktreeinclude` text. A byte-order mark is ignored. Comments and blank
/// lines are kept out of the pattern list. The first pattern that escapes or does
/// not parse fails the whole file.
pub(crate) fn parse(text: &str) -> Result<Rules, Fault> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut builder = GitignoreBuilder::new(".");
    let mut patterns = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx + 1;
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        if pattern_escapes(line) {
            return Err(Fault::Escapes { line: line_no });
        }
        if builder.add_line(None, line).is_err() {
            return Err(Fault::Parse { line: line_no });
        }
        patterns.push(line.to_string());
    }
    let gitignore = builder.build().map_err(|_| Fault::Parse { line: 1 })?;
    Ok(Rules { patterns, gitignore })
}

fn is_negation(line: &str) -> bool {
    line.starts_with('!') && !line.starts_with("\\!")
}

fn pattern_body(line: &str) -> &str {
    if let Some(rest) = line.strip_prefix("\\!") {
        rest
    } else if let Some(rest) = line.strip_prefix("\\#") {
        rest
    } else if let Some(rest) = line.strip_prefix('!') {
        rest
    } else {
        line
    }
}

/// `true` when `line` is a pattern that leaves the repository.
///
/// `/name` is a root anchor and is not absolute. `//name` is absolute. `..` as a
/// path component is refused. Comments are not patterns.
pub(crate) fn pattern_escapes(line: &str) -> bool {
    if line.trim().is_empty() || line.starts_with('#') {
        return false;
    }
    let body = pattern_body(line);
    if body.starts_with("//") || body.starts_with("\\\\") {
        return true;
    }
    let relative = if let Some(rest) = body.strip_prefix('/') { rest } else { body };
    if relative.starts_with('/') || relative.starts_with('\\') {
        return true;
    }
    Path::new(relative)
        .components()
        .any(|component| matches!(component, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
}

fn pattern_reaches(line: &str, dir: &str) -> bool {
    let body = pattern_body(line.trim_end());
    let body = body.strip_prefix('/').unwrap_or(body);
    if let Some(rest) = body.strip_prefix("**/") {
        let name = rest.trim_start_matches('/').split(['/', '*', '?', '[']).next().unwrap_or("");
        if !name.is_empty() && dir.split('/').any(|component| component == name) {
            return true;
        }
    }
    let rest = body.strip_prefix("**/").unwrap_or(body).trim_start_matches('/');
    let literal = rest.split(['*', '?', '[']).next().unwrap_or("").trim_end_matches('/');
    if literal.is_empty() {
        return false;
    }
    literal == dir || literal.starts_with(&format!("{dir}/")) || dir.starts_with(&format!("{literal}/"))
}

/// `true` when the symlink `link_path` → `target` does not stay inside `root`.
///
/// The check is lexical. `root` does not contain a path that only shares its prefix
/// (`/proj` does not contain `/proj-evil`). An absolute target must itself stay inside.
pub(crate) fn link_escapes(root: &Path, link_path: &Path, target: &Path) -> bool {
    let root = lexical_normalize(root);
    let resolved = if target.is_absolute() {
        lexical_normalize(target)
    } else {
        let parent = link_path.parent().unwrap_or(Path::new("/"));
        lexical_normalize(&parent.join(target))
    };
    !resolved.starts_with(&root)
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;

    #[test]
    fn a_child_pattern_does_not_select_the_parent_directory() {
        let rules = parse("vendor/subrepo/\n").unwrap();
        assert!(!rules.is_selected("vendor", true));
        assert!(rules.is_selected("vendor/subrepo", true));
        assert!(rules.is_selected("vendor/subrepo/lib.rb", false));
    }

    #[test]
    fn a_negation_cannot_reinclude_a_file_inside_an_excluded_directory() {
        let rules = parse("certs/\n!certs/example.txt\n").unwrap();
        assert!(rules.is_selected("certs/example.txt", false));
        assert!(rules.is_selected("certs/keep.txt", false));
        let punched = parse("certs/**\n!certs/example.txt\n").unwrap();
        assert!(!punched.is_selected("certs/example.txt", false), "a file pattern can still be negated");
        assert!(punched.is_selected("certs/keep.txt", false));
    }

    #[test]
    fn a_bare_double_star_does_not_open_an_unrelated_directory() {
        let rules = parse("**/config.json\n").unwrap();
        assert!(!rules.reaches_into("vendor"));
        let named = parse("vendor/**/config.json\n").unwrap();
        assert!(named.reaches_into("vendor"));
        assert!(!named.reaches_into("other"));
        let hidden = parse("**/.tool/notes/*.md\n").unwrap();
        assert!(hidden.reaches_into(".tool"));
        assert!(hidden.reaches_into("pkg/.tool"));
        assert!(!hidden.reaches_into("vendor"));
    }

    #[test]
    fn a_trailing_escape_is_not_a_pattern() {
        assert!(matches!(parse("foo\\\n"), Err(Fault::Parse { line: 1 })));
    }

    #[test]
    fn a_byte_order_mark_is_ignored() {
        let rules = parse("\u{feff}.env\n").unwrap();
        assert!(rules.is_selected(".env", false));
    }

    proptest::proptest! {
        #[test]
        fn refuses_dotdot_and_true_absolute_patterns(seg in "[a-z]{1,6}") {
            let parent = format!("../{seg}\n");
            let absolute = format!("//{seg}\n");
            let nested = format!("{seg}/../../{seg}\n");
            let negated = format!("!../{seg}\n");
            let anchored_text = format!("/{seg}\n");
            proptest::prop_assert!(parse(&parent).is_err());
            proptest::prop_assert!(parse(&absolute).is_err());
            proptest::prop_assert!(parse(&nested).is_err());
            proptest::prop_assert!(parse(&negated).is_err());
            let anchored = parse(&anchored_text).unwrap();
            proptest::prop_assert!(anchored.is_selected(&seg, false));
            proptest::prop_assert!(parse("# ../nope\n").unwrap().patterns().is_empty());
        }

        #[test]
        fn negation_drops_a_path_a_positive_pattern_selected(
            ext in "[a-z]{1,3}",
            name in "[a-z]{1,6}",
        ) {
            proptest::prop_assume!(name != "keep");
            let rules = parse(&format!("*.{ext}\n!keep.{ext}\n")).unwrap();
            let kept = format!("{name}.{ext}");
            let dropped = format!("keep.{ext}");
            proptest::prop_assert!(rules.is_selected(&kept, false));
            proptest::prop_assert!(!rules.is_selected(&dropped, false));
        }

        #[test]
        fn a_listed_relative_path_matches_itself_and_not_a_longer_sibling(name in "[a-z]{1,8}") {
            let rules = parse(&format!("{name}\n")).unwrap();
            let sibling = format!("{name}2");
            proptest::prop_assert!(rules.is_selected(&name, false));
            proptest::prop_assert!(!rules.is_selected(&sibling, false));
        }

        #[test]
        fn a_safe_relative_pattern_round_trips(a in "[a-z]{1,6}", b in "[a-z]{1,6}") {
            let text = format!("# comment\n\n{a}\n/{b}/\n");
            let rules = parse(&text).unwrap();
            let anchored = format!("/{b}/");
            proptest::prop_assert_eq!(rules.patterns(), &[a, anchored]);
        }

        #[test]
        fn a_link_target_that_leaves_the_checkout_is_refused(seg in "[a-z]{1,4}", up in 2usize..6) {
            let root = PathBuf::from(format!("/{seg}"));
            let link = root.join("dir/link");
            let outside = format!("{}out", "../".repeat(up));
            proptest::prop_assert!(link_escapes(&root, &link, Path::new(&outside)));
            proptest::prop_assert!(!link_escapes(&root, &link, Path::new("inside")));
            let evil = PathBuf::from(format!("/{seg}-evil/x"));
            proptest::prop_assert!(link_escapes(&root, &link, &evil));
            proptest::prop_assert!(!link_escapes(&root, &link, &root.join("dir/file")));
        }

        #[test]
        fn a_double_star_pattern_reaches_a_named_directory_only(name in "[a-z]{1,6}") {
            let rules = parse(&format!("**/{name}/file.txt\n**/config.json\n")).unwrap();
            proptest::prop_assert!(rules.reaches_into(&name));
            proptest::prop_assert!(!rules.reaches_into("vendor"));
            let named = parse(&format!("vendor/**/{name}\n")).unwrap();
            proptest::prop_assert!(named.reaches_into("vendor"));
            proptest::prop_assert!(!named.reaches_into("other"));
        }
    }
}
