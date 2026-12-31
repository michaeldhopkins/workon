//! `workon list`: enumerate workspaces whose project sits at or under cwd, plus
//! stale (unresolvable) worktrees.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::discover;
use crate::divergence::ProjectDivergence;
use crate::generated::read_meta;
use crate::removal::Listed;
use crate::workspace::path_str;

pub(crate) struct WorkspaceRow {
    pub(crate) ws_id: String,
    pub(crate) name: Option<String>,
    pub(crate) age_seconds: u64,
    pub(crate) project: Option<String>,
    pub(crate) ws_dir: PathBuf,
    pub(crate) status: &'static str,
    pub(crate) for_labels: Vec<String>,
    /// Set for a removal that is not finished: its state and its record.
    pub(crate) removal: Option<(&'static str, PathBuf)>,
}

/// `workon list`: workspaces whose project is at or under cwd, plus any stale
/// (unresolvable) worktrees and unfinished removals, which are surfaced from anywhere so
/// leaks are visible. When `for_label` is given, keeps only exact matches. With `only`, the
/// workspaces it names by id or directory are counted and no other.
pub fn cmd_list(for_label: Option<&str>, json: bool, only: Option<&[String]>) -> Result<()> {
    let cwd = std::env::current_dir()?;
    let cwd_c = std::fs::canonicalize(&cwd).unwrap_or(cwd);
    let scan = discover::scan_worktrees(&discover::worktrees_dir()?, &cwd_c);
    let jj_projects = scan.jj_projects.clone();
    // Run `jj workspace list` and divergence probes concurrently across projects.
    let (census, divergence) = std::thread::scope(|scope| {
        let div = scope.spawn(|| crate::divergence::probe_projects(&jj_projects));
        let cen = crate::registered::finish_census(scan);
        (cen, div.join().expect("divergence worker panicked"))
    });
    // One repository jj cannot load must not hide every other folder.
    for err in &census.unlisted {
        eprintln!("{}", crate::vcs::record::sanitize_single_line(&format!("{err:#}")));
    }

    let mut rows: Vec<WorkspaceRow> = census
        .dirs
        .iter()
        .filter_map(|ws_dir| {
            let project_dir = census.projects.get(ws_dir).map(PathBuf::as_path);
            describe_workspace(ws_dir, project_dir, &cwd_c, &census.names, &divergence)
        })
        .collect();
    // Read after the folders, so one moved aside meanwhile is shown once, as a removal.
    let removals = crate::removal::listed()?;
    rows.retain(|row| !removals.iter().any(|removal| removal.folder == row.ws_dir && !row.ws_dir.exists()));
    rows.extend(removals.into_iter().map(removal_row));
    rows.retain(|row| crate::labels::matches_for_filter(&row.for_labels, for_label));
    // Before every return, including JSON and the empty table: the registrations
    // jj has that this list does not manage.
    crate::registered::report_unmanaged(&census.unmanaged);

    if json {
        let wanted = |r: &WorkspaceRow| {
            only.is_none_or(|only| only.iter().any(|ws| *ws == r.ws_id || *ws == path_str(&r.ws_dir)))
        };
        let counted = rows.iter().filter(|r| r.removal.is_none() && wanted(r)).map(|r| r.ws_dir.clone());
        let unmerged = crate::unmerged::count(&counted.collect::<Vec<_>>());
        let arr: Vec<serde_json::Value> = rows
            .iter()
            .map(|r| {
                // Part of a folder being removed may be gone, so what is left proves nothing.
                let count = match r.removal {
                    Some(_) => Some(Err("finishing")),
                    None if !wanted(r) => Some(Err("not-counted")),
                    None => unmerged.get(&r.ws_dir).copied(),
                };
                let mut row = serde_json::json!({
                    "ws_id": r.ws_id,
                    "name": r.name,
                    "age_seconds": r.age_seconds,
                    "project": r.project,
                    "ws_dir": path_str(&r.ws_dir),
                    "status": r.status,
                    "for": r.for_labels,
                    "unmerged": count.and_then(Result::ok),
                    "unmerged_unknown": count.and_then(Result::err),
                });
                if let Some((state, record)) = &r.removal {
                    row["removal"] = serde_json::json!(state);
                    row["record"] = serde_json::json!(path_str(record));
                }
                row
            })
            .collect();
        println!("{}", serde_json::Value::Array(arr));
        return Ok(());
    }

    if rows.is_empty() {
        eprintln!("No workspaces.");
        return Ok(());
    }
    println!("{}", list_row("WORKSPACE", "NAME", "AGE", "PROJECT", "STATUS"));
    for r in &rows {
        println!(
            "{}",
            list_row(
                &r.ws_id,
                r.name.as_deref().unwrap_or("-"),
                &humanize_age(r.age_seconds),
                r.project.as_deref().unwrap_or("-"),
                r.removal.as_ref().map_or(r.status, |(state, _)| state),
            )
        );
    }
    Ok(())
}

fn list_row(ws_id: &str, name: &str, age: &str, project: &str, status: &str) -> String {
    format!("{ws_id:<26}  {name:<16}  {age:>5}  {project:<20}  {status}")
}

/// Build a `list` row for one worktree from pre-resolved project and divergence maps.
/// Returns `None` for a resolvable workspace whose project isn't under cwd (not ours to
/// show here); stale worktrees (`project_dir == None`) are always returned.
pub(crate) fn describe_workspace(
    ws_dir: &Path,
    project_dir: Option<&Path>,
    cwd_c: &Path,
    names: &BTreeMap<PathBuf, String>,
    divergence: &BTreeMap<PathBuf, ProjectDivergence>,
) -> Option<WorkspaceRow> {
    let dir_basename = || ws_dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();

    let Some(project_dir) = project_dir else {
        let meta = read_meta(ws_dir);
        return Some(WorkspaceRow {
            ws_id: dir_basename(),
            name: meta.name,
            age_seconds: workspace_age_seconds(ws_dir),
            project: None,
            ws_dir: ws_dir.to_path_buf(),
            status: "stale",
            for_labels: meta.for_labels,
            removal: None,
        });
    };
    let project_dir_c = std::fs::canonicalize(project_dir).unwrap_or_else(|_| project_dir.to_path_buf());
    if !project_dir_c.starts_with(cwd_c) {
        return None;
    }
    let age_seconds = workspace_age_seconds(ws_dir);
    let meta = read_meta(ws_dir);
    let project_name = project_dir.file_name().map(|n| n.to_string_lossy().into_owned());
    let listed = crate::registered::listed_name(names, ws_dir, project_dir, project_name.as_deref());
    let status = divergence.get(&project_dir_c).map_or("active", |d| d.status(listed.as_deref()));
    let ws_id = listed.unwrap_or_else(dir_basename);
    Some(WorkspaceRow {
        ws_id,
        name: meta.name,
        age_seconds,
        project: project_name,
        ws_dir: ws_dir.to_path_buf(),
        status,
        for_labels: meta.for_labels,
        removal: None,
    })
}

/// `stale` is the status an older reader already knows for a folder no workspace answers for.
fn removal_row(removal: Listed) -> WorkspaceRow {
    WorkspaceRow {
        ws_id: removal.ws_id,
        name: removal.name,
        age_seconds: workspace_age_seconds(&removal.files),
        project: removal.project.and_then(|dir| dir.file_name().map(|n| n.to_string_lossy().into_owned())),
        ws_dir: removal.ws_dir,
        status: "stale",
        for_labels: removal.for_labels,
        removal: Some((removal.state, removal.record)),
    }
}

fn workspace_age_seconds(ws_dir: &Path) -> u64 {
    std::fs::metadata(ws_dir).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).map_or(0, |d| d.as_secs())
}

fn humanize_age(secs: u64) -> String {
    const MIN: u64 = 60;
    const HOUR: u64 = 60 * MIN;
    const DAY: u64 = 24 * HOUR;
    if secs < MIN {
        format!("{secs}s")
    } else if secs < HOUR {
        format!("{}m", secs / MIN)
    } else if secs < DAY {
        format!("{}h", secs / HOUR)
    } else {
        format!("{}d", secs / DAY)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_age_is_the_time_since_the_directory_changed() {
        let tmp = tempfile::tempdir().unwrap();
        let two_hours_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 60 * 60);
        std::fs::File::open(tmp.path()).unwrap().set_modified(two_hours_ago).unwrap();

        let age = workspace_age_seconds(tmp.path());
        assert!((7200..7260).contains(&age), "{age}");
        assert_eq!(workspace_age_seconds(&tmp.path().join("missing")), 0, "no directory, no age");
    }

    #[test]
    fn humanize_age_scales_by_unit() {
        assert_eq!(humanize_age(5), "5s");
        assert_eq!(humanize_age(59), "59s");
        assert_eq!(humanize_age(60), "1m");
        assert_eq!(humanize_age(3599), "59m");
        assert_eq!(humanize_age(3600), "1h");
        assert_eq!(humanize_age(86_399), "23h");
        assert_eq!(humanize_age(86_400), "1d");
        assert_eq!(humanize_age(200_000), "2d");
    }

    #[test]
    fn list_row_lines_up_its_columns() {
        assert_eq!(
            list_row("ws-a1b2c3", "fix", "3m", "proj", "active"),
            format!("ws-a1b2c3{}  fix{}     3m  proj{}  active", " ".repeat(17), " ".repeat(13), " ".repeat(16))
        );
    }
}
