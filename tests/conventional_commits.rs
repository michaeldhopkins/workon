//! Release safety: every commit since the last `v*` tag must carry a
//! conventional commit type so `release.yml`'s `git-cliff` step never rejects
//! a release (as happened on v0.31.0 on 2026-12-22).

use std::path::Path;

const V0_31_0_COMMIT: &str = "1838d6b8d07f5fed7622746fecd1d4a92992eac2";
const ALLOWED_TYPES: &[&str] =
    &["feat", "fix", "docs", "doc", "perf", "refactor", "style", "test", "chore", "ci", "build", "revert"];

fn is_conventional_title(title: &str) -> bool {
    let title = title.trim();
    let Some((prefix, rest)) = title.split_once(": ") else {
        return false;
    };
    if rest.trim().is_empty() {
        return false;
    }
    let head = prefix.strip_suffix('!').unwrap_or(prefix);
    let kind = match head.split_once('(') {
        Some((k, scope)) => {
            let Some(inner) = scope.strip_suffix(')') else {
                return false;
            };
            if inner.is_empty() || inner.contains(['(', ')']) {
                return false;
            }
            k
        }
        None => head,
    };
    ALLOWED_TYPES.contains(&kind)
}

#[derive(Debug, PartialEq, Eq)]
struct CommitInfo {
    id: String,
    title: String,
    files: Vec<String>,
    uncommitted_wc: bool,
}

fn check_commits(commits: &[CommitInfo]) -> Vec<String> {
    let mut bad = Vec::new();
    for c in commits {
        // An uncommitted jj working copy (`@`) with no description yet is normal
        // while editing; once a title is set (or committed), it must be valid.
        if c.uncommitted_wc && c.title.is_empty() {
            continue;
        }
        // Empty commits and `TODO.md`-only commits are excluded by cliff.toml
        // (`exclude_paths = ["TODO.md"]`).
        if c.files.is_empty() || c.files.iter().all(|f| f == "TODO.md") {
            continue;
        }
        if !is_conventional_title(&c.title) {
            bad.push(format!("{}: {}", c.id, c.title));
        }
    }
    bad
}

fn commits_since_baseline_jj(root: &Path) -> Option<Vec<CommitInfo>> {
    if !root.join(".jj").exists() || !vcs_runner::jj_available() {
        return None;
    }
    let tags = vcs_runner::run_jj_utf8_ignore_wc(
        root,
        &["log", "--no-graph", "-r", "tags()", "-T", r#"tags ++ "\t" ++ commit_id ++ "\n""#],
    )
    .ok()?;
    let has_v031 = tags.lines().any(|l| l.split('\t').next().unwrap_or("").split_whitespace().any(|t| t == "v0.31.0"));
    let latest_tag =
        vcs_runner::run_jj_utf8_ignore_wc(root, &["log", "--no-graph", "-r", "latest(tags())", "-T", "commit_id"])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

    let baseline = if has_v031 {
        latest_tag
    } else if vcs_runner::run_jj_utf8_ignore_wc(root, &["log", "--no-graph", "-r", V0_31_0_COMMIT, "-T", "commit_id"])
        .is_ok()
    {
        Some(V0_31_0_COMMIT.to_string())
    } else {
        latest_tag
    };

    let revset = match baseline {
        Some(b) => format!("{b}..@"),
        None => return Some(Vec::new()),
    };
    let raw = vcs_runner::run_jj_utf8_ignore_wc(
        root,
        &[
            "log",
            "--no-graph",
            "-r",
            &revset,
            "-T",
            r#"commit_id.short(8) ++ "\x1f" ++ if(current_working_copy, "1", "0") ++ "\x1f" ++ description.first_line() ++ "\x1f" ++ diff.files().map(|f| f.path().display()).join("\x1e") ++ "\n""#,
        ],
    )
    .ok()?;
    Some(parse_records(&raw))
}

fn commits_since_baseline_git(root: &Path) -> Option<Vec<CommitInfo>> {
    let tags = vcs_runner::run_git_utf8(root, &["tag", "-l", "v*", "--sort=-v:refname"]).ok()?;
    let latest_tag = tags.lines().next().map(str::trim).filter(|s| !s.is_empty());
    let has_v031 = tags.lines().any(|l| l.trim() == "v0.31.0");
    let baseline = if has_v031 {
        latest_tag.map(str::to_string)
    } else if vcs_runner::run_git_utf8(root, &["cat-file", "-e", &format!("{V0_31_0_COMMIT}^{{commit}}")]).is_ok() {
        Some(V0_31_0_COMMIT.to_string())
    } else {
        latest_tag.map(str::to_string)
    };
    let Some(base) = baseline else {
        return Some(Vec::new());
    };
    let log = vcs_runner::run_git_utf8(root, &["log", "--format=%h%x1f%s", &format!("{base}..HEAD")]).ok()?;
    let mut out = Vec::new();
    for line in log.lines().filter(|l| !l.trim().is_empty()) {
        let Some((id, title)) = line.split_once('\x1f') else { continue };
        let files_raw = vcs_runner::run_git_utf8(root, &["diff-tree", "--no-commit-id", "--name-only", "-r", id])
            .unwrap_or_default();
        let files = files_raw.lines().map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect();
        out.push(CommitInfo { id: id.to_string(), title: title.to_string(), files, uncommitted_wc: false });
    }
    Some(out)
}

fn parse_records(raw: &str) -> Vec<CommitInfo> {
    raw.lines()
        .filter(|l| !l.is_empty())
        .filter_map(|line| {
            let mut parts = line.splitn(4, '\x1f');
            let id = parts.next()?.to_string();
            let uncommitted_wc = parts.next()? == "1";
            let title = parts.next()?.to_string();
            let files = parts
                .next()
                .unwrap_or("")
                .split('\x1e')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect();
            Some(CommitInfo { id, title, files, uncommitted_wc })
        })
        .collect()
}

#[test]
fn commits_since_last_tag_have_conventional_titles() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let commits = commits_since_baseline_jj(root).or_else(|| commits_since_baseline_git(root)).unwrap_or_default();
    let bad = check_commits(&commits);
    assert!(
        bad.is_empty(),
        "commits since the last tag lack a conventional commit type (release.yml's git-cliff will reject them):\n{}",
        bad.join("\n")
    );
}

#[test]
fn rejects_the_unconventional_titles_that_failed_0_31_0_and_accepts_valid_ones() {
    let bad_031 = vec![
        CommitInfo {
            id: "37290427".into(),
            title: "changelog for 0.31.0".into(),
            files: vec!["CHANGELOG.md".into()],
            uncommitted_wc: false,
        },
        CommitInfo {
            id: "75f7d4f8".into(),
            title: "create --skip-copy PATH and a skip_copy list in the config leave named gitignored paths out of the copy (#9)".into(),
            files: vec!["src/copy_ignored.rs".into()],
            uncommitted_wc: false,
        },
    ];
    let failures = check_commits(&bad_031);
    assert_eq!(failures.len(), 2, "{failures:?}");

    let good = vec![
        CommitInfo {
            id: "aaaa1111".into(),
            title: "feat(rails): isolate development and test databases per workspace".into(),
            files: vec!["src/provision/rails.rs".into()],
            uncommitted_wc: false,
        },
        CommitInfo {
            id: "bbbb2222".into(),
            title: "fix!: drop deprecated flag".into(),
            files: vec!["src/cli.rs".into()],
            uncommitted_wc: false,
        },
        CommitInfo {
            id: "cccc3333".into(),
            title: "unconventional title on todo only".into(),
            files: vec!["TODO.md".into()],
            uncommitted_wc: false,
        },
        CommitInfo { id: "dddd4444".into(), title: "".into(), files: vec![], uncommitted_wc: false },
        CommitInfo { id: "eeee5555".into(), title: "".into(), files: vec!["src/lib.rs".into()], uncommitted_wc: true },
    ];
    assert!(check_commits(&good).is_empty());
}
