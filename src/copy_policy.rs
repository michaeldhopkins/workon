//! Default allowlist and per-project configuration for copying gitignored files.
//!
//! A new workspace gets installed dependency trees (`node_modules`, `vendor/bundle`,
//! Composer/Go/Cargo `vendor`, `.venv`/`venv`, Mix `deps`, CocoaPods `Pods`) and
//! small ignored configuration files (`.env*`, `config/master.key`, local settings
//! up to 64 KiB). Logs, databases, caches, temporary files, build output, and
//! anything large stay behind unless the project opts in under
//! `[projects."<path>"].copy` in `~/.config/workon/config.toml`.
//!
//! There is no size cap on a directory: build output is already left behind, and
//! a repository names a folder it never wants copied in `.workon-nocopy`.
//! [`classify`] applies those names first.

use std::collections::{BTreeMap, HashSet};
use std::path::{Component, Path, PathBuf};

use anyhow::{bail, Result};

use crate::skip_copy::{self, Entry};

/// Maximum size (64 KiB) for a default-copied configuration file. Hand-edited
/// `.env` and local settings files are a few hundred bytes to a few kilobytes;
/// capping at 64 KiB keeps unexpected dumps, transcripts, or generated blobs out.
pub(crate) const MAX_CONFIG_FILE_BYTES: u64 = 64 * 1024;

/// Ancestor directory names that never hold a default-copied dependency tree or
/// configuration file (build output, logs, caches, scratch dirs, databases, fuzz
/// corpora, and captures).
const EXCLUDED_ANCESTORS: &[&str] = &[
    "target",
    "build",
    ".build",
    "dist",
    "tmp",
    "temp",
    "cache",
    "log",
    "logs",
    "storage",
    "mutants.out",
    ".scratch",
    "work",
    "feedback",
    "fuzz",
    "dumps",
    "backups",
    ".playwright-mcp",
    ".preview",
    ".terraform",
];

/// Parsed `~/.config/workon/config.toml`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct CopyConfig {
    pub skip_copy: Vec<String>,
    pub projects: BTreeMap<String, Vec<String>>,
    pub require_for: bool,
    pub for_prefix_number: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfigFile {
    #[serde(default)]
    skip_copy: Vec<String>,
    #[serde(default)]
    projects: BTreeMap<String, RawProjectConfig>,
    #[serde(default)]
    require_for: bool,
    #[serde(default)]
    for_prefix_number: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProjectConfig {
    #[serde(default)]
    copy: Vec<String>,
    #[serde(default)]
    require_for: bool,
    #[serde(default)]
    for_prefix_number: Option<String>,
}

/// Parse and validate `~/.config/workon/config.toml`. An empty file is an empty
/// config. Every project key must be absolute (or start with `~/`), with no `..`;
/// every `skip_copy` and `copy` path must be a valid relative path.
pub(crate) fn parse_config(text: &str) -> Result<CopyConfig> {
    if text.trim().is_empty() {
        return Ok(CopyConfig::default());
    }
    let raw: RawConfigFile = toml::from_str(text).map_err(|err| anyhow::anyhow!("workon config: {err}"))?;
    let mut skip_copy = Vec::with_capacity(raw.skip_copy.len());
    for entry in &raw.skip_copy {
        skip_copy.push(skip_copy::clean(entry)?);
    }
    let mut projects = BTreeMap::new();
    for (project_key, section) in raw.projects {
        validate_project_key(&project_key)?;
        let mut copy = Vec::with_capacity(section.copy.len());
        for entry in &section.copy {
            copy.push(clean_copy_path(entry)?);
        }
        // Named here so a project table cannot change the user's setting.
        let _ = (section.require_for, section.for_prefix_number.as_deref());
        projects.insert(project_key, copy);
    }
    if let Some(fault) = raw.for_prefix_number.as_deref().and_then(crate::for_policy::prefix_fault) {
        bail!("workon config: {fault}");
    }
    Ok(CopyConfig { skip_copy, projects, require_for: raw.require_for, for_prefix_number: raw.for_prefix_number })
}

fn validate_project_key(raw: &str) -> Result<()> {
    if raw.is_empty() {
        bail!("workon config: project path is empty; give an absolute path or one starting with '~/'");
    }
    let stripped = if let Some(rest) = raw.strip_prefix("~/") {
        rest
    } else if raw == "~" {
        ""
    } else {
        let path = Path::new(raw);
        if !path.is_absolute() {
            bail!("workon config: project path '{raw}' must be absolute or start with '~/'");
        }
        raw
    };
    if Path::new(stripped).components().any(|c| matches!(c, Component::ParentDir)) {
        bail!("workon config: project path '{raw}' contains '..'");
    }
    Ok(())
}

fn clean_copy_path(raw: &str) -> Result<String> {
    skip_copy::clean(raw).map_err(|err| anyhow::anyhow!("{}", err.to_string().replace("skip-copy", "copy")))
}

/// Extra copy paths configured for `project_dir` in `config`, preserving order
/// and deduplicating matches across equivalent spellings (such as `~/` or symlinks).
pub(crate) fn extra_copy_for_project(config: &CopyConfig, project_dir: &Path, home: Option<&Path>) -> Vec<String> {
    let target_canon = std::fs::canonicalize(project_dir).ok();
    let target_lex = lexical_clean(project_dir);
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (key, paths) in &config.projects {
        let Some(expanded) = expand_project_key(key, home) else {
            continue;
        };
        let key_canon = std::fs::canonicalize(&expanded).ok();
        let key_lex = lexical_clean(&expanded);
        let matches = match (&target_canon, &key_canon) {
            (Some(a), Some(b)) => a == b,
            _ => target_lex == key_lex,
        };
        if matches {
            for path in paths {
                if seen.insert(path.clone()) {
                    out.push(path.clone());
                }
            }
        }
    }
    out
}

fn expand_project_key(raw: &str, home: Option<&Path>) -> Option<PathBuf> {
    if let Some(rest) = raw.strip_prefix("~/") {
        Some(home?.join(rest))
    } else if raw == "~" {
        Some(home?.to_path_buf())
    } else {
        Some(PathBuf::from(raw))
    }
}

fn lexical_clean(path: &Path) -> PathBuf {
    path.components().filter(|c| !matches!(c, Component::CurDir)).collect()
}

/// How one gitignored path should be handled during workspace creation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CopyDecision {
    /// Clone this directory root whole (subject to `skip_entries` beneath it).
    CloneDir(String),
    /// Copy this single file on its own without cloning its parent directory.
    CopyFile,
    /// Leave this path behind.
    Skip,
}

/// The one decision function for whether a gitignored path is copied.
///
/// Precedence:
/// 1. `never_copy` (`.workon-nocopy`) skips covered paths, ahead of every admit.
/// 2. `skip_entries` (`--skip-copy` + global `skip_copy`) always skips covered paths.
/// 3. When `include` is set, it replaces the built-in policy and `extra_copy`.
///    A selected file is copied, a selected directory is cloned, and anything else
///    is skipped. `.git`, `.jj`, `..`, and a nested repository root are skipped too.
/// 4. Project-configured `extra_copy` admits covered paths without the size cap.
/// 5. Default installed dependency trees are cloned whole at their root.
/// 6. Default small configuration files (`<= 64 KiB`) are copied individually.
/// 7. Everything else is skipped.
pub(crate) fn classify(
    rel: &str,
    extra_copy: &[String],
    skip_entries: &[Entry],
    never_copy: &[String],
    has_manifest: impl FnMut(&str, &[&'static str]) -> bool,
    file_size: impl Fn(&str) -> Option<u64>,
    include: Option<crate::worktree_include::Choice>,
) -> CopyDecision {
    let decision = if never_copy.iter().any(|entry| skip_copy::covers(entry, rel)) {
        CopyDecision::Skip
    } else if let Some(choice) = include {
        classify_included(rel, skip_entries, choice)
    } else {
        classify_builtin(rel, extra_copy, skip_entries, has_manifest, file_size)
    };
    #[cfg(test)]
    ADMISSIONS.with(|admissions| admissions.borrow_mut().push((rel.to_string(), decision.clone())));
    decision
}

fn classify_included(rel: &str, skip_entries: &[Entry], choice: crate::worktree_include::Choice) -> CopyDecision {
    use crate::worktree_include::Choice;
    if rel.is_empty()
        || std::path::Path::new(rel).is_absolute()
        || rel.split('/').any(|segment| matches!(segment, ".git" | ".jj" | ".."))
        || skip_entries.iter().any(|entry| skip_copy::covers(&entry.path, rel))
    {
        return CopyDecision::Skip;
    }
    match choice {
        Choice::Miss | Choice::WholeDir { nested: true } => CopyDecision::Skip,
        Choice::File => CopyDecision::CopyFile,
        Choice::WholeDir { nested: false } => CopyDecision::CloneDir(rel.to_string()),
    }
}

fn classify_builtin(
    rel: &str,
    extra_copy: &[String],
    skip_entries: &[Entry],
    has_manifest: impl FnMut(&str, &[&'static str]) -> bool,
    file_size: impl Fn(&str) -> Option<u64>,
) -> CopyDecision {
    if skip_entries.iter().any(|entry| skip_copy::covers(&entry.path, rel)) {
        return CopyDecision::Skip;
    }
    if let Some(entry) = extra_copy.iter().find(|entry| skip_copy::covers(entry, rel)) {
        return if rel == entry.as_str() { CopyDecision::CopyFile } else { CopyDecision::CloneDir(entry.clone()) };
    }
    if let Some(dep_root) = dependency_tree_root(rel, has_manifest) {
        return CopyDecision::CloneDir(dep_root);
    }
    if is_small_config_path(rel) && file_size(rel).is_some_and(|bytes| bytes <= MAX_CONFIG_FILE_BYTES) {
        return CopyDecision::CopyFile;
    }
    CopyDecision::Skip
}

#[cfg(test)]
thread_local! {
    static ADMISSIONS: std::cell::RefCell<Vec<(String, CopyDecision)>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
pub(crate) fn clear_admissions() {
    ADMISSIONS.with(|admissions| admissions.borrow_mut().clear());
}

#[cfg(test)]
pub(crate) fn admissions() -> Vec<(String, CopyDecision)> {
    ADMISSIONS.with(|admissions| admissions.borrow().clone())
}

/// If `rel` is or lies inside an installed dependency tree (and not beneath an
/// excluded ancestor such as `.scratch` or `target`), return that tree's root.
pub(crate) fn dependency_tree_root(
    rel: &str,
    mut has_manifest: impl FnMut(&str, &[&'static str]) -> bool,
) -> Option<String> {
    let parts: Vec<&str> = rel.split('/').filter(|p| !p.is_empty()).collect();
    for (idx, &seg) in parts.iter().enumerate() {
        let prefix = parts[..idx].join("/");
        if matches!(seg, "node_modules" | ".venv" | "venv") {
            return Some(join_rel(&prefix, seg));
        }
        if seg == "vendor" {
            if parts.get(idx + 1) == Some(&"bundle") {
                return Some(join_rel(&prefix, "vendor/bundle"));
            }
            if has_manifest(&prefix, &["composer.json", "go.mod", "Cargo.toml"]) {
                return Some(join_rel(&prefix, "vendor"));
            }
        }
        if seg == "deps" && has_manifest(&prefix, &["mix.exs"]) {
            return Some(join_rel(&prefix, "deps"));
        }
        if seg == "Pods" && has_manifest(&prefix, &["Podfile"]) {
            return Some(join_rel(&prefix, "Pods"));
        }
        if EXCLUDED_ANCESTORS.contains(&seg) || seg.starts_with('.') {
            return None;
        }
    }
    None
}

/// Whether `rel` names a configuration file eligible for default copying (still
/// subject to [`MAX_CONFIG_FILE_BYTES`]).
pub(crate) fn is_small_config_path(rel: &str) -> bool {
    let parts: Vec<&str> = rel.split('/').filter(|p| !p.is_empty()).collect();
    let Some((&base, ancestors)) = parts.split_last() else {
        return false;
    };
    if ancestors
        .iter()
        .any(|seg| EXCLUDED_ANCESTORS.contains(seg) || matches!(*seg, "node_modules" | "vendor" | ".venv" | "venv"))
    {
        return false;
    }
    if is_deep_in_hidden_dir(ancestors) {
        return false;
    }
    if base == ".env" || base.starts_with(".env.") || base.ends_with(".env") {
        return true;
    }
    if ancestors.last() == Some(&".vscode") {
        return matches!(base, "settings.json" | "launch.json");
    }
    if ancestors.last() == Some(&".bundle") && base == "config" {
        return true;
    }
    if ancestors.last() == Some(&".kamal")
        && (base == "secrets" || base.starts_with("secrets.") || base.starts_with("secrets-"))
    {
        return true;
    }
    if is_key_config(ancestors, base) {
        return true;
    }
    if matches!(
        base,
        ".mise.local.toml"
            | "mise.local.toml"
            | ".npmrc"
            | ".yarnrc"
            | ".yarnrc.yml"
            | ".envrc"
            | "local_settings.py"
            | "appsettings.Development.json"
            | "appsettings.Local.json"
            | "terraform.tfvars"
            | "backend.hcl"
    ) {
        return true;
    }
    base.ends_with(".auto.tfvars") || has_local_config_suffix(base)
}

/// Tools keep whole checkouts, sessions and caches further down in their hidden
/// folders, so only files directly inside one can be project configuration.
fn is_deep_in_hidden_dir(ancestors: &[&str]) -> bool {
    ancestors.iter().position(|seg| seg.starts_with('.')).is_some_and(|at| at + 1 < ancestors.len())
}

fn is_key_config(ancestors: &[&str], base: &str) -> bool {
    let last = ancestors.last().copied();
    let prev = ancestors.len().checked_sub(2).map(|i| ancestors[i]);
    if last == Some("config") && base.ends_with(".key") {
        return true;
    }
    if prev == Some("config") && last == Some("credentials") && base.ends_with(".key") {
        return true;
    }
    last == Some("private_keys") && (base.ends_with(".p8") || base.ends_with(".pem") || base.ends_with(".key"))
}

fn has_local_config_suffix(base: &str) -> bool {
    [".local.json", ".local.yml", ".local.yaml", ".local.toml", ".local.ini", ".local.xml"]
        .iter()
        .any(|suffix| base.ends_with(suffix))
}

fn join_rel(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}/{name}")
    }
}

/// Format the one-line summary of skipped ignored files.
pub(crate) fn skipped_summary(count: usize, bytes: u64) -> String {
    let noun = if count == 1 { "file" } else { "files" };
    format!("Skipped {count} ignored {noun} ({})", crate::teardown_words::human_size(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_manifest(_: &str, _: &[&str]) -> bool {
        false
    }

    #[test]
    fn default_dependency_trees_are_cloned_and_nested_junk_is_not() {
        let composer = |dir: &str, names: &[&str]| dir == "site" && names.contains(&"composer.json");
        assert_eq!(dependency_tree_root("node_modules/pkg/index.js", no_manifest).as_deref(), Some("node_modules"));
        assert_eq!(
            dependency_tree_root("web/node_modules/a/node_modules/b/x.js", no_manifest).as_deref(),
            Some("web/node_modules")
        );
        assert_eq!(dependency_tree_root("vendor/bundle/ruby/gem.rb", no_manifest).as_deref(), Some("vendor/bundle"));
        assert_eq!(dependency_tree_root("site/vendor/autoload.php", composer).as_deref(), Some("site/vendor"));
        assert_eq!(dependency_tree_root("public/vendor/asset.js", composer), None);
        assert_eq!(dependency_tree_root(".venv/bin/python", no_manifest).as_deref(), Some(".venv"));
        assert_eq!(dependency_tree_root(".scratch/old/node_modules/a.js", no_manifest), None);
        assert_eq!(dependency_tree_root("target/debug/node_modules/a.js", no_manifest), None);
        assert_eq!(dependency_tree_root(".tool/worktrees/copy/node_modules/a.js", no_manifest), None);
    }

    #[test]
    fn small_config_allowlist_admits_config_and_rejects_logs_dbs_caches_and_session_logs() {
        for kept in [
            ".env",
            ".env.local",
            "site/.env",
            "deploy/keys/node.env",
            "config/master.key",
            "web/config/credentials/production.key",
            ".tool/settings.local.json",
            ".vscode/settings.json",
            "mise.local.toml",
            ".mise.local.toml",
            ".ddev/config.local.yaml",
            "deploy/terraform.tfvars",
            "deploy/prod.auto.tfvars",
            "deploy/backend.hcl",
            ".kamal/secrets",
            "private_keys/key.p8",
            ".bundle/config",
        ] {
            assert!(is_small_config_path(kept), "expected {kept} to be admitted");
        }
        for skipped in [
            "log/development.log",
            "tmp/.env",
            ".scratch/.env",
            "target/.env",
            ".tool/sessions/abc/session.jsonl",
            ".tool/tasks.lock",
            ".tool/worktrees/copy/.env",
            ".tool/worktrees/copy/config/master.key",
            "app.db",
            "storage/dev.sqlite3",
            "deploy/terraform.tfstate",
            ".DS_Store",
            "public/assets/app.js",
            "fuzz/corpus/target/seed",
            "mutants.out/outcomes.json",
            "dumps/backup.sql",
        ] {
            assert!(!is_small_config_path(skipped), "expected {skipped} to be skipped");
        }
    }

    #[test]
    fn size_cap_boundary_admits_exact_limit_and_skips_one_byte_over() {
        assert_eq!(
            classify(".env", &[], &[], &[], no_manifest, |_| Some(MAX_CONFIG_FILE_BYTES), None),
            CopyDecision::CopyFile
        );
        assert_eq!(
            classify(".env", &[], &[], &[], no_manifest, |_| Some(MAX_CONFIG_FILE_BYTES + 1), None),
            CopyDecision::Skip
        );
    }

    #[test]
    fn project_extra_copy_matches_by_path_and_tilde() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let proj = home.join("projects/app");
        std::fs::create_dir_all(&proj).unwrap();
        let cfg = parse_config("[projects.\"~/projects/app\"]\ncopy = [\"./data/seed.db\", \"build/\"]\n").unwrap();
        assert_eq!(extra_copy_for_project(&cfg, &proj, Some(home)), vec!["data/seed.db", "build"]);
        assert!(extra_copy_for_project(&cfg, &home.join("projects/other"), Some(home)).is_empty());
    }

    #[test]
    fn project_for_fields_are_kept_out_of_the_user_policy() {
        let cfg = parse_config("[projects.\"/app\"]\nrequire_for = true\nfor_prefix_number = \"\"\n").unwrap();
        assert!(!cfg.require_for);
        assert_eq!(cfg.for_prefix_number, None);

        let err = parse_config("for_prefix_number = \"\"\n").unwrap_err().to_string();
        assert_eq!(err, "workon config: for_prefix_number is empty");
        let err = parse_config("for_prefix_number = \"a\\nb\"\n").unwrap_err().to_string();
        assert_eq!(err, "workon config: for_prefix_number contains a control character");
        let long = "p".repeat(crate::labels::MAX_LABEL_CHARS);
        let err = parse_config(&format!("for_prefix_number = \"{long}\"\n")).unwrap_err().to_string();
        assert_eq!(err, "workon config: for_prefix_number leaves no room for a digit");
        let ok = "p".repeat(crate::labels::MAX_LABEL_CHARS - 1);
        let cfg = parse_config(&format!("require_for = true\nfor_prefix_number = \"{ok}\"\n")).unwrap();
        assert!(cfg.require_for);
        assert_eq!(cfg.for_prefix_number.as_deref(), Some(ok.as_str()));
    }

    #[test]
    fn skipped_summary_uses_singular_and_plural() {
        assert_eq!(skipped_summary(1, 4096), "Skipped 1 ignored file (4.0 KiB)");
        assert_eq!(skipped_summary(2, 2 * 1024 * 1024), "Skipped 2 ignored files (2.0 MiB)");
    }

    proptest::proptest! {
        /// Any config-named file strictly above MAX_CONFIG_FILE_BYTES is skipped by the default
        /// policy, and any file at or below it is copied.
        #[test]
        fn config_files_above_the_size_limit_are_always_skipped(
            suffix in "[a-z0-9_]{0,10}",
            size in 0u64..(MAX_CONFIG_FILE_BYTES * 2),
        ) {
            let rel = if suffix.is_empty() { ".env".to_string() } else { format!(".env.{suffix}") };
            let got = classify(&rel, &[], &[], &[], no_manifest, |_| Some(size), None);
            let expected = if size <= MAX_CONFIG_FILE_BYTES { CopyDecision::CopyFile } else { CopyDecision::Skip };
            proptest::prop_assert_eq!(got, expected);
        }

        /// No path beneath an excluded ancestor (target, tmp, log, storage, .scratch, etc.) is
        /// ever admitted by the default policy, even if it looks like a config file or dep tree.
        #[test]
        fn paths_under_excluded_ancestors_are_never_admitted_by_default(
            anc in proptest::sample::select(EXCLUDED_ANCESTORS),
            tail in proptest::sample::select(vec![
                ".env",
                "config/master.key",
                ".tool/settings.local.json",
                "node_modules/pkg/index.js",
                ".venv/pyvenv.cfg",
                "vendor/bundle/gem.rb",
            ]),
        ) {
            let rel = format!("{anc}/{tail}");
            let got = classify(&rel, &[], &[], &[], |_, _| true, |_| Some(16), None);
            proptest::prop_assert_eq!(got, CopyDecision::Skip);
        }

        /// Project-configured `copy` paths admit any covered path (even large or under excluded
        /// dirs), and `skip_copy` always overrides it.
        #[test]
        fn explicit_project_copy_admits_any_covered_path_unless_skipped(
            dir in "[a-z]{1,8}",
            file in "[a-z]{1,8}\\.bin",
            skipped in proptest::bool::ANY,
        ) {
            let rel = format!("{dir}/{file}");
            let extra = vec![dir.clone()];
            let skips = if skipped {
                vec![Entry { path: rel.clone(), from_flag: true }]
            } else {
                Vec::new()
            };
            let got = classify(&rel, &extra, &skips, &[], no_manifest, |_| Some(MAX_CONFIG_FILE_BYTES * 100), None);
            let expected = if skipped { CopyDecision::Skip } else { CopyDecision::CloneDir(dir) };
            proptest::prop_assert_eq!(got, expected);
        }

        /// Valid project config entries round-trip through TOML parsing, while relative project
        /// keys and `..` copy paths are refused.
        #[test]
        fn project_config_round_trips_valid_entries_and_rejects_relative_or_dotdot(
            proj_seg in "[a-z]{1,8}",
            copy_seg in "[a-z]{1,8}",
        ) {
            let abs_key = format!("/{proj_seg}/app");
            let toml = format!("[projects.\"{abs_key}\"]\ncopy = [\"{copy_seg}\"]\n");
            let parsed = parse_config(&toml).unwrap();
            proptest::prop_assert_eq!(parsed.projects.get(&abs_key), Some(&vec![copy_seg.clone()]));

            let rel_toml = format!("[projects.\"{proj_seg}/app\"]\ncopy = [\"{copy_seg}\"]\n");
            proptest::prop_assert!(parse_config(&rel_toml).is_err());

            let dotdot_toml = format!("[projects.\"{abs_key}\"]\ncopy = [\"../{copy_seg}\"]\n");
            proptest::prop_assert!(parse_config(&dotdot_toml).is_err());
        }

        /// `--skip-copy` wins over a path `.worktreeinclude` selected, including one the
        /// project config would also have copied.
        #[test]
        fn skip_wins_over_an_include_match(name in "[a-z]{1,8}", file in "[a-z]{1,6}") {
            let rel = format!("{name}/{file}");
            let skips = vec![Entry { path: name.clone(), from_flag: true }];
            let got = classify(
                &rel,
                &[name],
                &skips,
                &[],
                no_manifest,
                |_| Some(u64::MAX),
                Some(crate::worktree_include::Choice::File),
            );
            proptest::prop_assert_eq!(got, CopyDecision::Skip);
        }

        /// With an include file, a dependency path the file does not list is skipped,
        /// even when the built-in policy and a project `copy` entry would take it.
        #[test]
        fn an_unmatched_include_path_is_skipped_even_when_the_builtin_policy_would_copy(
            tail in "[a-z]{1,8}",
        ) {
            let rel = format!("node_modules/{tail}");
            let got = classify(
                &rel,
                &["node_modules".to_string()],
                &[],
                &[],
                no_manifest,
                |_| Some(1),
                Some(crate::worktree_include::Choice::Miss),
            );
            proptest::prop_assert_eq!(got, CopyDecision::Skip);
        }

        /// Include mode never admits `.git`, `.jj`, or `..`, and a nested repository
        /// root is refused even when the pattern selected the directory.
        #[test]
        fn paths_with_git_or_jj_components_are_never_admitted(
            head in proptest::sample::select(vec![".git", ".jj", ".."]),
            tail in "[a-z]{0,6}",
            name in "[a-z]{1,8}",
        ) {
            let rel = if tail.is_empty() { head.to_string() } else { format!("{head}/{tail}") };
            let got = classify(&rel, &[], &[], &[], no_manifest, |_| Some(1), Some(crate::worktree_include::Choice::File));
            proptest::prop_assert_eq!(got, CopyDecision::Skip);
            let nested = classify(
                &format!("vendor/{rel}"),
                &[],
                &[],
                &[],
                no_manifest,
                |_| Some(1),
                Some(crate::worktree_include::Choice::WholeDir { nested: false }),
            );
            proptest::prop_assert_eq!(nested, CopyDecision::Skip);
            let root = classify(
                &name,
                &[],
                &[],
                &[],
                no_manifest,
                |_| Some(1),
                Some(crate::worktree_include::Choice::WholeDir { nested: true }),
            );
            proptest::prop_assert_eq!(root, CopyDecision::Skip);
        }

        /// A name in `.workon-nocopy` is skipped even when include, a project copy
        /// entry, or a dependency tree would otherwise admit it.
        #[test]
        fn a_named_refusal_skips_a_path_the_other_rules_would_copy(name in "[a-z]{1,8}", tail in "[a-z]{1,6}") {
            let rel = format!("{name}/{tail}");
            let never = vec![name.clone()];
            let got = classify(
                &rel,
                std::slice::from_ref(&name),
                &[],
                &never,
                no_manifest,
                |_| Some(1),
                Some(crate::worktree_include::Choice::WholeDir { nested: false }),
            );
            proptest::prop_assert_eq!(got, CopyDecision::Skip);
            let dep = classify(
                "node_modules/pkg/index.js",
                &[],
                &[],
                &["node_modules".to_string()],
                no_manifest,
                |_| Some(1),
                None,
            );
            proptest::prop_assert_eq!(dep, CopyDecision::Skip);
        }

        /// A `[projects]` table may repeat `require_for` and `for_prefix_number`.
        /// Only the top-level values are kept, and a project prefix is not validated.
        #[test]
        fn project_for_settings_do_not_change_the_user_policy(
            user_requires in proptest::bool::ANY,
            project_requires in proptest::bool::ANY,
            has_prefix in proptest::bool::ANY,
            letters in "[A-Z]{1,4}",
            project_prefix in "[A-Z0-9]{0,6}",
        ) {
            let mut toml = String::new();
            if user_requires {
                toml.push_str("require_for = true\n");
            }
            let user_prefix = has_prefix.then_some(letters);
            if let Some(prefix) = &user_prefix {
                toml.push_str(&format!("for_prefix_number = \"{prefix}\"\n"));
            }
            toml.push_str("[projects.\"/app\"]\n");
            toml.push_str(&format!("require_for = {project_requires}\n"));
            toml.push_str(&format!("for_prefix_number = \"{project_prefix}\"\n"));
            let parsed = parse_config(&toml).unwrap();
            proptest::prop_assert_eq!(parsed.require_for, user_requires);
            proptest::prop_assert_eq!(parsed.for_prefix_number.as_deref(), user_prefix.as_deref());
        }
    }
}
