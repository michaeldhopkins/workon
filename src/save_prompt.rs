//! Teardown's question about unsaved work, and its default-yes reading of the answer.

use std::io::Write;
use std::path::Path;

use anyhow::Result;

use crate::vcs::record::sanitize_single_line;
use crate::vcs::Vcs;

/// How teardown decides whether to rescue unsaved work. `Prompt` is the
/// interactive `[Y/n]` (ephemeral quit); `Save`/`NoSave` are the non-interactive
/// `destroy` choices, since a headless run can't block on stdin.
pub(crate) enum SaveMode {
    Prompt,
    Save,
    NoSave,
}

impl SaveMode {
    /// Whether teardown must record the workspace's working copy and preserve
    /// unsaved work rather than discarding it (`NoSave` stays as it is).
    pub(crate) fn preserves_work(&self) -> bool {
        !matches!(self, Self::NoSave)
    }
}

/// Coordinates needed to record, inspect, and save one workspace on teardown.
pub(crate) struct TeardownTarget<'a> {
    pub ws_id: &'a str,
    pub base: Option<&'a str>,
    pub project_dir: &'a Path,
    pub ws_dir: &'a Path,
}

pub(crate) struct UnsavedWork {
    pub meaningful: Vec<String>,
    pub stranded: Vec<String>,
    pub missing_base: bool,
}

fn keep_workspace_err(ws_display: &str, action: &str, err: &anyhow::Error) -> anyhow::Error {
    anyhow::anyhow!("{action} {ws_display}: {} (the workspace was kept)", sanitize_single_line(&err.to_string()))
}

/// Record the workspace's own working copy (when `save` preserves work) and
/// inspect for unsaved changes. Fails with one line and leaves the folder when
/// recording or inspection cannot complete under `Save`/`Prompt`.
pub(crate) fn prepare_unsaved(
    target: &TeardownTarget<'_>,
    save: &SaveMode,
    vcs: &dyn Vcs,
    generated_files: &[&str],
) -> Result<UnsavedWork> {
    let Some(base) = target.base else {
        return Ok(UnsavedWork { meaningful: Vec::new(), stranded: Vec::new(), missing_base: true });
    };
    let ws_display = sanitize_single_line(&target.ws_dir.display().to_string());
    if save.preserves_work()
        && let Err(err) = vcs.record_working_copy(target.ws_dir)
    {
        return Err(keep_workspace_err(&ws_display, "cannot record workspace", &err));
    }
    let changed = match vcs.changed_files(target.ws_id, base, target.project_dir, target.ws_dir) {
        Ok(files) => files,
        Err(err) if save.preserves_work() => {
            return Err(keep_workspace_err(&ws_display, "cannot check unsaved work in workspace", &err));
        }
        Err(_) => Vec::new(),
    };
    let meaningful = changed.into_iter().filter(|f| !generated_files.contains(&f.as_str())).collect();
    let stranded = vcs.stranded_work(target.ws_id, base, target.project_dir, target.ws_dir);
    Ok(UnsavedWork { meaningful, stranded, missing_base: false })
}

/// Rescue detected unsaved work per `save`, failing with one line (keeping the
/// folder) if saving fails.
pub(crate) fn rescue_unsaved(
    work: &UnsavedWork,
    target: &TeardownTarget<'_>,
    save: &SaveMode,
    vcs: &dyn Vcs,
) -> Result<Vec<String>> {
    let mut saved = Vec::new();
    if work.meaningful.is_empty() && work.stranded.is_empty() {
        return Ok(saved);
    }
    eprintln!("Workspace has unsaved work that won't survive teardown:");
    for f in &work.meaningful {
        eprintln!("    changed:  {f}");
    }
    for s in &work.stranded {
        eprintln!("    stranded: {s}");
    }

    if should_save(save, target.ws_id)? {
        let ws_display = sanitize_single_line(&target.ws_dir.display().to_string());
        if !work.meaningful.is_empty()
            && let Some(base) = target.base
        {
            vcs.save_work(target.ws_id, base, target.project_dir, target.ws_dir)
                .map_err(|err| keep_workspace_err(&ws_display, "cannot save workspace", &err))?;
            saved.push(format!("workon/{}", target.ws_id));
        }
        for s in &work.stranded {
            if let Some(id) = s.split_whitespace().next() {
                vcs.save_stranded(target.project_dir, target.ws_id, id)
                    .map_err(|err| keep_workspace_err(&ws_display, "cannot save workspace", &err))?;
                saved.push(format!("workon/{}-{}", target.ws_id, id));
            }
        }
    } else {
        eprintln!("Not saved. Recover later with: jj log");
    }
    Ok(saved)
}

/// Default-yes answer: empty input (bare Enter, or EOF from a closed
/// session) and any `y`/`yes` mean yes; only an explicit `n`/`no`/other
/// declines.
pub(crate) fn is_affirmative(answer: &str) -> bool {
    let a = answer.trim();
    a.is_empty() || a.eq_ignore_ascii_case("y") || a.eq_ignore_ascii_case("yes")
}

/// Decide whether teardown saves the unsaved work it found. `Save`/`NoSave` are
/// non-interactive; `Prompt` asks on stderr and reads stdin (default yes).
pub(crate) fn should_save(save: &SaveMode, ws_id: &str) -> Result<bool> {
    match save {
        SaveMode::Save => Ok(true),
        SaveMode::NoSave => Ok(false),
        SaveMode::Prompt => {
            // Default yes: the prompt only fires for work that would otherwise
            // be lost, so preserving is almost always what you want. Empty/EOF
            // (you closed the session without answering) counts as yes.
            eprint!("Save under workon/{ws_id}? [Y/n] ");
            std::io::stderr().flush()?;
            let mut answer = String::new();
            std::io::stdin().read_line(&mut answer)?;
            Ok(is_affirmative(&answer))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_affirmative_defaults_to_yes() {
        // Bare Enter and EOF (closed session) both arrive as empty -> save.
        assert!(is_affirmative(""));
        assert!(is_affirmative("\n"));
        assert!(is_affirmative("y"));
        assert!(is_affirmative("Y\n"));
        assert!(is_affirmative("yes"));
    }

    #[test]
    fn is_affirmative_explicit_no_declines() {
        assert!(!is_affirmative("n"));
        assert!(!is_affirmative("N\n"));
        assert!(!is_affirmative("no"));
        assert!(!is_affirmative("nope"));
    }

    #[test]
    fn non_interactive_modes_never_read_stdin() {
        assert!(should_save(&SaveMode::Save, "ws-1").unwrap());
        assert!(!should_save(&SaveMode::NoSave, "ws-1").unwrap());
        assert!(SaveMode::Save.preserves_work());
        assert!(SaveMode::Prompt.preserves_work());
        assert!(!SaveMode::NoSave.preserves_work());
    }

    struct StubVcs {
        record_err: Option<&'static str>,
        save_err: Option<&'static str>,
    }

    impl Vcs for StubVcs {
        fn detect_trunk(&self, _: &Path) -> Result<String> {
            Ok("main".into())
        }
        fn create_workspace(&self, _: &Path, _: &Path, _: &str, _: &str) -> Result<String> {
            Ok("base".into())
        }
        fn pre_copy_sync(&self, _: &Path) {}
        fn record_working_copy(&self, _: &Path) -> Result<()> {
            match self.record_err {
                Some(msg) => anyhow::bail!("{msg}"),
                None => Ok(()),
            }
        }
        fn changed_files(&self, _: &str, _: &str, _: &Path, _: &Path) -> Result<Vec<String>> {
            Ok(vec!["file.txt".into()])
        }
        fn save_work(&self, _: &str, _: &str, _: &Path, _: &Path) -> Result<()> {
            match self.save_err {
                Some(msg) => anyhow::bail!("{msg}"),
                None => Ok(()),
            }
        }
        fn forget_workspace(&self, _: &str, _: &Path, _: &Path) -> Result<()> {
            Ok(())
        }
        fn ignore_generated_file(&self, _: &Path, _: &Path, _: &str) {}
    }

    #[test]
    fn prepare_and_rescue_fail_closed_with_save_and_skip_missing_base() {
        let dir = Path::new("ws-test");
        let no_base = TeardownTarget { ws_id: "ws-1", base: None, project_dir: dir, ws_dir: dir };
        let work =
            prepare_unsaved(&no_base, &SaveMode::Save, &StubVcs { record_err: Some("boom"), save_err: None }, &[])
                .unwrap();
        assert!(work.missing_base && work.meaningful.is_empty());

        let with_base = TeardownTarget { ws_id: "ws-1", base: Some("abc"), project_dir: dir, ws_dir: dir };
        let err = prepare_unsaved(
            &with_base,
            &SaveMode::Save,
            &StubVcs { record_err: Some("line1\nline2"), save_err: None },
            &[],
        )
        .err()
        .unwrap()
        .to_string();
        assert_eq!(err, "cannot record workspace ws-test: line1 line2 (the workspace was kept)");

        // NoSave does not fail on record_err.
        let no_save_work =
            prepare_unsaved(&with_base, &SaveMode::NoSave, &StubVcs { record_err: Some("boom"), save_err: None }, &[])
                .unwrap();
        assert_eq!(no_save_work.meaningful, vec!["file.txt"]);

        let save_err = rescue_unsaved(
            &no_save_work,
            &with_base,
            &SaveMode::Save,
            &StubVcs { record_err: None, save_err: Some("disk full") },
        )
        .unwrap_err()
        .to_string();
        assert_eq!(save_err, "cannot save workspace ws-test: disk full (the workspace was kept)");
    }
}
