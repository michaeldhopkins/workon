//! Whether a workspace's stack holds a divergent change.
//!
//! A workspace `w`'s stack is `(trunk()..w@) | w@`, which touches a divergent change
//! if and only if `w@` is in `divergent() | (divergent() ~ ::trunk())::`. Computing
//! `divergent()` once per unique `.jj` project lets clean repos skip stack queries
//! completely and lets divergent repos resolve all workspaces in one batched query.
//! A jj error reads as `active`. Reads pass `--ignore-working-copy`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use vcs_runner::{jj_divergent_change_ids, run_jj_utf8_ignore_wc};

const DIVERGENT_WORKSPACES_TEMPLATE: &str =
    r#"if(target.contained_in("divergent() | (divergent() ~ ::trunk())::"), name.escape_json() ++ "\n", "")"#;

/// Divergence facts for one `.jj` project, computed once per unique project.
#[derive(Debug, Default)]
pub(crate) struct ProjectDivergence {
    repo_divergent: bool,
    divergent_workspaces: BTreeSet<String>,
}

impl ProjectDivergence {
    /// `"divergent"` when a listed workspace's stack touches a divergent change, or when an
    /// unlisted workspace belongs to a repo with any divergent change; otherwise `"active"`.
    pub(crate) fn status(&self, listed: Option<&str>) -> &'static str {
        match listed {
            Some(name) if self.divergent_workspaces.contains(name) => "divergent",
            Some(_) => "active",
            None if self.repo_divergent => "divergent",
            None => "active",
        }
    }
}

/// Probe divergence once per unique `.jj` project in parallel. Projects without any
/// divergent change finish in a single `jj_divergent_change_ids` call.
pub(crate) fn probe_projects(projects: &[PathBuf]) -> BTreeMap<PathBuf, ProjectDivergence> {
    let results = crate::parallel::par_map(projects, |project| probe_project(project));
    projects.iter().cloned().zip(results).collect()
}

pub(crate) fn probe_project(project_dir: &Path) -> ProjectDivergence {
    // `.jj` marks the repo root. Without that check, jj walks up to a parent
    // repo and reports that repo's divergence for a directory that is not one.
    if !project_dir.join(".jj").is_dir() {
        return ProjectDivergence::default();
    }
    let repo_divergent = jj_divergent_change_ids(project_dir).is_ok_and(|ids| !ids.is_empty());
    if !repo_divergent {
        return ProjectDivergence::default();
    }
    let divergent_workspaces = batched_divergent_workspaces(project_dir).unwrap_or_default();
    ProjectDivergence { repo_divergent, divergent_workspaces }
}

fn batched_divergent_workspaces(project_dir: &Path) -> Option<BTreeSet<String>> {
    // Query via `workspace list` rather than `log`'s `working_copies` template:
    // jj hides `working_copies` on commits in single-workspace repos.
    let out = run_jj_utf8_ignore_wc(
        project_dir,
        &["workspace", "list", "--color=never", "-T", DIVERGENT_WORKSPACES_TEMPLATE],
    )
    .ok()?;
    Some(parse_workspace_names(&out))
}

fn parse_workspace_names(output: &str) -> BTreeSet<String> {
    output
        .lines()
        .filter_map(|line| serde_json::from_str::<String>(line).ok())
        .filter(|name| !name.is_empty())
        .collect()
}

/// A listed workspace is scoped to its own stack. One jj does not list by name has no stack to
/// scope by, so it reads the whole repo.
#[cfg(test)]
pub(crate) fn listed_status(project_dir: &Path, listed: Option<&str>) -> &'static str {
    probe_project(project_dir).status(listed)
}

/// `"divergent"` when `workspace`'s stack holds a divergent change, otherwise `"active"`.
#[cfg(test)]
pub(crate) fn workspace_status(project_dir: &Path, workspace: &str) -> &'static str {
    listed_status(project_dir, Some(workspace))
}

/// A jj double-quoted symbol. `\` and `"` are escaped.
pub(crate) fn quote_symbol(name: &str) -> String {
    let mut out = String::from("\"");
    for c in name.chars() {
        if c == '\\' || c == '"' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unlisted_workspace_in_a_clean_repo_reads_active() {
        if !vcs_runner::jj_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        vcs_runner::run_jj(tmp.path(), &["git", "init"]).unwrap();
        assert_eq!(listed_status(tmp.path(), None), "active");
        assert_eq!(listed_status(tmp.path(), Some("default")), "active");
    }

    #[test]
    fn quote_symbol_escapes_quotes_and_backslashes() {
        assert_eq!(quote_symbol("a\"b\\c"), r#""a\"b\\c""#);
    }

    /// Jj's string literal, decoded. An unknown escape is refused, so a quote
    /// or backslash that was not escaped does not round-trip.
    fn unquote_symbol(quoted: &str) -> Option<String> {
        let body = quoted.strip_prefix('"')?.strip_suffix('"')?;
        let mut out = String::new();
        let mut chars = body.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next()? {
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    _ => return None,
                }
            } else if c == '"' {
                return None;
            } else {
                out.push(c);
            }
        }
        Some(out)
    }

    proptest::proptest! {
        #[test]
        fn a_workspace_name_round_trips_through_quote_symbol(name in "[ -~]{0,24}") {
            let quoted = quote_symbol(&name);
            proptest::prop_assert_eq!(unquote_symbol(&quoted), Some(name));
        }

        #[test]
        fn parse_workspace_names_round_trips_json_lines(
            names in proptest::collection::btree_set("[a-z0-9 _\"\\\\-]{1,16}", 0..12),
        ) {
            let raw = names
                .iter()
                .map(|n| serde_json::to_string(n).unwrap())
                .collect::<Vec<_>>()
                .join("\n");
            proptest::prop_assert_eq!(parse_workspace_names(&raw), names);
        }

        #[test]
        fn project_divergence_status_scopes_listed_and_falls_back_for_unlisted(
            divergent in proptest::collection::btree_set("[a-z]{1,8}", 0..8),
            other in "[a-z]{1,8}",
            repo_divergent in proptest::bool::ANY,
        ) {
            let info = ProjectDivergence { repo_divergent, divergent_workspaces: divergent.clone() };
            for name in &divergent {
                proptest::prop_assert_eq!(info.status(Some(name)), "divergent");
            }
            if !divergent.contains(&other) {
                proptest::prop_assert_eq!(info.status(Some(&other)), "active");
            }
            proptest::prop_assert_eq!(info.status(None), if repo_divergent { "divergent" } else { "active" });
        }
    }
}
