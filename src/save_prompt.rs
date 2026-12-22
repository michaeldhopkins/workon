//! Teardown's single decision gate for unsaved work, and its default-yes prompt.

use std::io::Write;
use std::path::Path;

use anyhow::Result;

use crate::vcs::record::sanitize_single_line;
use crate::vcs::{StrandedCommit, Vcs};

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

/// Outcome of the single teardown unsaved-work decision. Only `Saved` and
/// `NothingToSave` permit deleting the workspace; `Unknown` (the default) keeps
/// the workspace and carries the single-line reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SaveVerdict {
    Saved(Vec<String>),
    NothingToSave,
    Unknown(String),
}

impl Default for SaveVerdict {
    fn default() -> Self {
        Self::Unknown("unsaved work status is unknown".to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct UnsavedWork {
    meaningful: Vec<String>,
    unbranched: Vec<StrandedCommit>,
    stranded: Vec<StrandedCommit>,
    state: Option<String>,
}

fn keep_workspace_err(ws_display: &str, action: &str, err: &anyhow::Error) -> anyhow::Error {
    anyhow::anyhow!("{action} {ws_display}: {} (the workspace was kept)", sanitize_single_line(&err.to_string()))
}

fn unknown_err(ws_display: &str, action: &str, err: &anyhow::Error) -> SaveVerdict {
    SaveVerdict::Unknown(keep_workspace_err(ws_display, action, err).to_string())
}

fn inspect_unsaved<G>(
    target: &TeardownTarget<'_>,
    base: &str,
    vcs: &dyn Vcs,
    is_ignored_generated: &G,
    fail_closed: bool,
) -> std::result::Result<UnsavedWork, SaveVerdict>
where
    G: Fn(&str) -> bool,
{
    let ws_display = sanitize_single_line(&target.ws_dir.display().to_string());
    if fail_closed && let Err(err) = vcs.record_working_copy(target.ws_dir) {
        return Err(unknown_err(&ws_display, "cannot record workspace", &err));
    }
    let state = if fail_closed {
        match vcs.workspace_state(target.ws_id, target.project_dir, target.ws_dir) {
            Ok(state) => Some(state),
            Err(err) => return Err(unknown_err(&ws_display, "cannot check unsaved work in workspace", &err)),
        }
    } else {
        None
    };
    let changed = match vcs.changed_files(target.ws_id, base, target.project_dir, target.ws_dir) {
        Ok(files) => files,
        Err(err) if fail_closed => {
            return Err(unknown_err(&ws_display, "cannot check unsaved work in workspace", &err))
        }
        Err(_) => Vec::new(),
    };
    let meaningful = changed.into_iter().filter(|f| !is_ignored_generated(f)).collect();
    let unbranched = match vcs.unbranched_empty_commits(target.ws_id, base, target.project_dir, target.ws_dir) {
        Ok(commits) => commits,
        Err(err) if fail_closed => {
            return Err(unknown_err(&ws_display, "cannot check unsaved work in workspace", &err))
        }
        Err(_) => Vec::new(),
    };
    let stranded = match vcs.stranded_work(target.ws_id, base, target.project_dir, target.ws_dir) {
        Ok(commits) => commits,
        Err(err) if fail_closed => {
            return Err(unknown_err(&ws_display, "cannot check unsaved work in workspace", &err))
        }
        Err(_) => Vec::new(),
    };
    Ok(UnsavedWork { meaningful, unbranched, stranded, state })
}

fn print_unsaved_banner(work: &UnsavedWork) {
    eprintln!("Workspace has unsaved work that won't survive teardown:");
    for f in &work.meaningful {
        eprintln!("    changed:  {}", sanitize_single_line(f));
    }
    for c in &work.unbranched {
        eprintln!("    commit:   {}", c.display_line());
    }
    for s in &work.stranded {
        eprintln!("    stranded: {}", s.display_line());
    }
}

fn save_all(
    work: &UnsavedWork,
    target: &TeardownTarget<'_>,
    base: &str,
    vcs: &dyn Vcs,
    ws_display: &str,
) -> std::result::Result<(Vec<String>, Vec<String>), SaveVerdict> {
    let mut saved = Vec::new();
    let mut notices = Vec::new();
    let save_stack = !work.meaningful.is_empty() || !work.unbranched.is_empty();
    if save_stack {
        let notice = vcs
            .save_work(target.ws_id, base, target.project_dir, target.ws_dir)
            .map_err(|err| unknown_err(ws_display, "cannot save workspace", &err))?;
        saved.push(format!("workon/{}", target.ws_id));
        notices.push(notice);
    }
    for commit in &work.stranded {
        let notice = vcs
            .save_stranded(target.project_dir, target.ws_id, &commit.id)
            .map_err(|err| unknown_err(ws_display, "cannot save workspace", &err))?;
        saved.push(format!("workon/{}-{}", target.ws_id, commit.id));
        notices.push(notice);
    }
    let expected = usize::from(save_stack) + work.stranded.len();
    if saved.len() != expected {
        return Err(unknown_err(
            ws_display,
            "cannot save workspace",
            &anyhow::anyhow!("saved target count mismatch ({} != {expected})", saved.len()),
        ));
    }
    Ok((saved, notices))
}

/// The single teardown decision gate: positively confirm nothing unsaved
/// remains or everything unsaved was saved (unless `--no-save` or an explicit
/// `n` at `[Y/n]` discards it). Defaults to `Unknown`.
pub(crate) fn resolve_unsaved_work(target: &TeardownTarget<'_>, save: &SaveMode, vcs: &dyn Vcs) -> SaveVerdict {
    resolve_unsaved_work_with(
        target,
        save,
        vcs,
        |rel| crate::generated::is_unmodified(target.ws_dir, rel),
        |ws_id| should_save(save, ws_id),
    )
}

/// Resolve the base commit for unsaved-work detection. When `target.base` was
/// lost because `.workon.json` was manually edited (for instance with invalid
/// JSON) or stripped its `base` field, recover trunk from `vcs` and fail closed
/// if `.workon.json` is malformed and no trunk can be determined.
fn resolve_target_base<'a>(
    target: &'a TeardownTarget<'_>,
    save: &SaveMode,
    vcs: &dyn Vcs,
    ws_display: &str,
    storage: &'a mut Option<String>,
) -> std::result::Result<Option<&'a str>, SaveVerdict> {
    if let Some(base) = target.base {
        return Ok(Some(base));
    }
    if !save.preserves_work() {
        return Ok(None);
    }
    let presence = crate::generated::inspect_meta_entry(target.ws_dir);
    if matches!(presence, crate::generated::MetaPresence::Absent) {
        return Ok(None);
    }
    if let Ok(trunk) = vcs.detect_trunk(target.project_dir) {
        *storage = Some(trunk);
        return Ok(storage.as_deref());
    }
    if let crate::generated::MetaPresence::Unreadable(reason) = presence {
        return Err(unknown_err(
            ws_display,
            "cannot check unsaved work in workspace",
            &anyhow::anyhow!("{}: {reason}", crate::generated::WORKON_JSON),
        ));
    }
    Ok(None)
}

/// Injectable-prompt core of [`resolve_unsaved_work`].
pub(crate) fn resolve_unsaved_work_with<G, F>(
    target: &TeardownTarget<'_>,
    save: &SaveMode,
    vcs: &dyn Vcs,
    is_ignored_generated: G,
    ask_save: F,
) -> SaveVerdict
where
    G: Fn(&str) -> bool,
    F: FnOnce(&str) -> Result<bool>,
{
    let ws_display = sanitize_single_line(&target.ws_dir.display().to_string());
    let mut recovered_base = None;
    let base = match resolve_target_base(target, save, vcs, &ws_display, &mut recovered_base) {
        Ok(Some(base)) => base,
        Ok(None) => {
            eprintln!("Warning: no recorded base commit; skipping unsaved-work detection.");
            return SaveVerdict::NothingToSave;
        }
        Err(verdict) => return verdict,
    };

    if !save.preserves_work() {
        if let Ok(work) = inspect_unsaved(target, base, vcs, &is_ignored_generated, false)
            && (!work.meaningful.is_empty() || !work.unbranched.is_empty() || !work.stranded.is_empty())
        {
            print_unsaved_banner(&work);
            eprintln!("Not saved. Recover later with: jj log");
        }
        return SaveVerdict::NothingToSave;
    }

    let work = match inspect_unsaved(target, base, vcs, &is_ignored_generated, true) {
        Ok(work) => work,
        Err(verdict_err) => return verdict_err,
    };

    let is_prompt = matches!(save, SaveMode::Prompt);
    let has_unsaved = !work.meaningful.is_empty() || !work.unbranched.is_empty() || !work.stranded.is_empty();

    if is_prompt && has_unsaved {
        print_unsaved_banner(&work);
        let save_it = match ask_save(target.ws_id) {
            Ok(yes) => yes,
            Err(err) => return unknown_err(&ws_display, "cannot save workspace", &err),
        };
        let rechecked = match inspect_unsaved(target, base, vcs, &is_ignored_generated, true) {
            Ok(rechecked) => rechecked,
            Err(verdict_err) => return verdict_err,
        };
        if rechecked != work {
            return unknown_err(
                &ws_display,
                "cannot save workspace",
                &anyhow::anyhow!("workspace changed while waiting for confirmation"),
            );
        }
        if !save_it {
            eprintln!("Not saved. Recover later with: jj log");
            return SaveVerdict::NothingToSave;
        }
    }

    let (saved, notices) = if has_unsaved {
        match save_all(&work, target, base, vcs, &ws_display) {
            Ok(res) => res,
            Err(verdict_err) => return verdict_err,
        }
    } else {
        (Vec::new(), Vec::new())
    };

    let final_check = match inspect_unsaved(target, base, vcs, &is_ignored_generated, true) {
        Ok(final_check) => final_check,
        Err(verdict_err) => return verdict_err,
    };
    if !final_check.meaningful.is_empty() || !final_check.unbranched.is_empty() || !final_check.stranded.is_empty() {
        return unknown_err(
            &ws_display,
            "cannot save workspace",
            &anyhow::anyhow!("unsaved work still remains in workspace"),
        );
    }

    if !is_prompt && has_unsaved {
        print_unsaved_banner(&work);
    }
    for notice in notices {
        let clean = sanitize_single_line(&notice);
        if !clean.is_empty() {
            eprintln!("{clean}");
        }
    }
    if saved.is_empty() {
        SaveVerdict::NothingToSave
    } else {
        SaveVerdict::Saved(saved)
    }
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
            eprint!("Save under workon/{}? [Y/n] ", sanitize_single_line(ws_id));
            std::io::stderr().flush()?;
            let mut answer = String::new();
            std::io::stdin().read_line(&mut answer)?;
            Ok(is_affirmative(&answer))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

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

    #[test]
    fn save_verdict_defaults_to_unknown() {
        assert!(matches!(SaveVerdict::default(), SaveVerdict::Unknown(_)));
    }

    struct StubVcs {
        record_err: Option<&'static str>,
        save_err: Option<&'static str>,
        state_seq: Mutex<Vec<Result<String>>>,
        changed_seq: Mutex<Vec<Result<Vec<String>>>>,
        unbranched_seq: Mutex<Vec<Result<Vec<StrandedCommit>>>>,
        stranded_seq: Mutex<Vec<Result<Vec<StrandedCommit>>>>,
    }

    impl StubVcs {
        fn new(
            record_err: Option<&'static str>,
            save_err: Option<&'static str>,
            changed_seq: Vec<Result<Vec<String>>>,
            stranded_seq: Vec<Result<Vec<StrandedCommit>>>,
        ) -> Self {
            Self {
                record_err,
                save_err,
                state_seq: Mutex::new(vec![Ok("state-1".into())]),
                changed_seq: Mutex::new(changed_seq),
                unbranched_seq: Mutex::new(vec![Ok(vec![])]),
                stranded_seq: Mutex::new(stranded_seq),
            }
        }

        fn with_states(mut self, states: Vec<Result<String>>) -> Self {
            self.state_seq = Mutex::new(states);
            self
        }

        fn with_unbranched(mut self, seq: Vec<Result<Vec<StrandedCommit>>>) -> Self {
            self.unbranched_seq = Mutex::new(seq);
            self
        }
    }

    fn next_seq<T: Clone>(seq: &Mutex<Vec<Result<T>>>) -> Result<T> {
        let mut seq = seq.lock().unwrap();
        if seq.len() > 1 {
            seq.remove(0)
        } else {
            match seq.first() {
                Some(Ok(v)) => Ok(v.clone()),
                Some(Err(e)) => Err(anyhow::anyhow!("{e}")),
                None => unreachable!("test sequence is non-empty"),
            }
        }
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
        fn workspace_state(&self, _: &str, _: &Path, _: &Path) -> Result<String> {
            next_seq(&self.state_seq)
        }
        fn changed_files(&self, _: &str, _: &str, _: &Path, _: &Path) -> Result<Vec<String>> {
            next_seq(&self.changed_seq)
        }
        fn unbranched_empty_commits(&self, _: &str, _: &str, _: &Path, _: &Path) -> Result<Vec<StrandedCommit>> {
            next_seq(&self.unbranched_seq)
        }
        fn stranded_work(&self, _: &str, _: &str, _: &Path, _: &Path) -> Result<Vec<StrandedCommit>> {
            next_seq(&self.stranded_seq)
        }
        fn save_work(&self, _: &str, _: &str, _: &Path, _: &Path) -> Result<String> {
            match self.save_err {
                Some(msg) => anyhow::bail!("{msg}"),
                None => Ok("Bookmarked as workon/ws-1".into()),
            }
        }
        fn forget_workspace(&self, _: &str, _: &Path, _: &Path) -> Result<()> {
            Ok(())
        }
        fn ignore_generated_file(&self, _: &Path, _: &Path, _: &str) {}
    }

    #[test]
    fn resolve_unsaved_work_fails_closed_and_verifies_post_save() {
        let dir = Path::new("ws-test");
        let no_base = TeardownTarget { ws_id: "ws-1", base: None, project_dir: dir, ws_dir: dir };
        let vcs_err = StubVcs::new(Some("boom"), None, vec![Ok(vec![])], vec![Ok(vec![])]);
        assert_eq!(resolve_unsaved_work(&no_base, &SaveMode::Save, &vcs_err), SaveVerdict::NothingToSave);

        let with_base = TeardownTarget { ws_id: "ws-1", base: Some("abc"), project_dir: dir, ws_dir: dir };
        let rec_vcs = StubVcs::new(Some("line1\nline2"), None, vec![Ok(vec![])], vec![Ok(vec![])]);
        assert_eq!(
            resolve_unsaved_work(&with_base, &SaveMode::Save, &rec_vcs),
            SaveVerdict::Unknown("cannot record workspace ws-test: line1 line2 (the workspace was kept)".into())
        );

        // State computation failure -> fails closed and keeps workspace.
        assert_eq!(resolve_unsaved_work(&with_base, &SaveMode::NoSave, &rec_vcs), SaveVerdict::NothingToSave);

        let save_fail = StubVcs::new(None, Some("disk full"), vec![Ok(vec!["file.txt".into()])], vec![Ok(vec![])]);
        assert_eq!(
            resolve_unsaved_work(&with_base, &SaveMode::Save, &save_fail),
            SaveVerdict::Unknown("cannot save workspace ws-test: disk full (the workspace was kept)".into())
        );

        // Post-save check still sees unsaved files -> refuses deletion.
        let left_dirty = StubVcs::new(
            None,
            None,
            vec![Ok(vec!["file.txt".into()]), Ok(vec!["late.txt".into()])],
            vec![Ok(vec![]), Ok(vec![])],
        );
        assert_eq!(
            resolve_unsaved_work(&with_base, &SaveMode::Save, &left_dirty),
            SaveVerdict::Unknown(
                "cannot save workspace ws-test: unsaved work still remains in workspace (the workspace was kept)"
                    .into()
            )
        );

        // Prompt pauses while late.txt appears -> refuses deletion.
        let prompt_race = StubVcs::new(
            None,
            None,
            vec![Ok(vec!["first.txt".into()]), Ok(vec!["first.txt".into(), "late.txt".into()])],
            vec![Ok(vec![]), Ok(vec![])],
        );
        assert_eq!(
            resolve_unsaved_work_with(&with_base, &SaveMode::Prompt, &prompt_race, |_| false, |_| Ok(true)),
            SaveVerdict::Unknown(
                "cannot save workspace ws-test: workspace changed while waiting for confirmation (the workspace was kept)"
                    .into()
            )
        );

        // Stranded check error -> fails closed.
        let stranded_fail = StubVcs::new(None, None, vec![Ok(vec![])], vec![Err(anyhow::anyhow!("corrupt op log"))]);
        assert_eq!(
            resolve_unsaved_work(&with_base, &SaveMode::Save, &stranded_fail),
            SaveVerdict::Unknown(
                "cannot check unsaved work in workspace ws-test: corrupt op log (the workspace was kept)".into()
            )
        );

        // Clean save + clean post-save verification -> Saved.
        let ok_save =
            StubVcs::new(None, None, vec![Ok(vec!["file.txt".into()]), Ok(vec![])], vec![Ok(vec![]), Ok(vec![])]);
        assert_eq!(
            resolve_unsaved_work(&with_base, &SaveMode::Save, &ok_save),
            SaveVerdict::Saved(vec!["workon/ws-1".into()])
        );

        // Prompt declined on an unchanged workspace -> NothingToSave; race on decline -> Unknown.
        let clean_prompt = StubVcs::new(
            None,
            None,
            vec![Ok(vec!["a.txt".into()]), Ok(vec!["a.txt".into()])],
            vec![Ok(vec![]), Ok(vec![])],
        );
        assert_eq!(
            resolve_unsaved_work_with(&with_base, &SaveMode::Prompt, &clean_prompt, |_| false, |_| Ok(false)),
            SaveVerdict::NothingToSave
        );
        let prompt_race_decline = StubVcs::new(
            None,
            None,
            vec![Ok(vec!["first.txt".into()]), Ok(vec!["first.txt".into(), "late.txt".into()])],
            vec![Ok(vec![]), Ok(vec![])],
        );
        assert_eq!(
            resolve_unsaved_work_with(&with_base, &SaveMode::Prompt, &prompt_race_decline, |_| false, |_| Ok(false)),
            SaveVerdict::Unknown(
                "cannot save workspace ws-test: workspace changed while waiting for confirmation (the workspace was kept)"
                    .into()
            )
        );
        let commit = StrandedCommit { id: "abc\x1b[31m\ndef".into(), summary: "bad\x1b[31m\n\u{202E}msg".into() };
        let rendered = commit.display_line();
        assert!(
            !rendered.contains('\x1b') && !rendered.contains('\n') && !rendered.contains('\u{202E}'),
            "{rendered:?}"
        );
        let plain = StrandedCommit { id: "abc123".into(), summary: "fix the thing".into() };
        assert_eq!(plain.display_line(), "abc123  fix the thing");
    }

    #[test]
    fn resolve_unsaved_work_rejects_state_mismatch_and_state_error() {
        let dir = Path::new("ws-test");
        let with_base = TeardownTarget { ws_id: "ws-1", base: Some("abc"), project_dir: dir, ws_dir: dir };
        let state_err = StubVcs::new(None, None, vec![Ok(vec![])], vec![Ok(vec![])])
            .with_states(vec![Err(anyhow::anyhow!("unreadable file"))]);
        assert_eq!(
            resolve_unsaved_work(&with_base, &SaveMode::Save, &state_err),
            SaveVerdict::Unknown(
                "cannot check unsaved work in workspace ws-test: unreadable file (the workspace was kept)".into()
            )
        );

        for save_answer in [true, false] {
            let content_edit = StubVcs::new(
                None,
                None,
                vec![Ok(vec!["notes.txt".into()]), Ok(vec!["notes.txt".into()])],
                vec![Ok(vec![]), Ok(vec![])],
            )
            .with_states(vec![Ok("draft-1".into()), Ok("final-version".into())]);
            assert_eq!(
                resolve_unsaved_work_with(
                    &with_base,
                    &SaveMode::Prompt,
                    &content_edit,
                    |_| false,
                    |_| Ok(save_answer)
                ),
                SaveVerdict::Unknown(
                    "cannot save workspace ws-test: workspace changed while waiting for confirmation (the workspace was kept)"
                        .into()
                )
            );
        }
    }

    #[test]
    fn resolve_unsaved_work_saves_unbranched_empty_commit() {
        let dir = Path::new("ws-test");
        let with_base = TeardownTarget { ws_id: "ws-1", base: Some("abc"), project_dir: dir, ws_dir: dir };
        let empty_commit = StubVcs::new(None, None, vec![Ok(vec![])], vec![Ok(vec![])]).with_unbranched(vec![
            Ok(vec![StrandedCommit { id: "abc12345".into(), summary: "wip note".into() }]),
            Ok(vec![]),
        ]);
        assert_eq!(
            resolve_unsaved_work(&with_base, &SaveMode::Save, &empty_commit),
            SaveVerdict::Saved(vec!["workon/ws-1".into()])
        );
    }

    #[test]
    fn resolve_unsaved_work_recovers_base_when_workon_json_was_edited_to_invalid_json() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join(crate::generated::WORKON_JSON), "// user note\n").unwrap();
        let target = TeardownTarget { ws_id: "ws-1", base: None, project_dir: tmp.path(), ws_dir: tmp.path() };
        let dirty_meta = StubVcs::new(
            None,
            None,
            vec![Ok(vec![crate::generated::WORKON_JSON.into()]), Ok(vec![])],
            vec![Ok(vec![]), Ok(vec![])],
        );
        assert_eq!(
            resolve_unsaved_work(&target, &SaveMode::Save, &dirty_meta),
            SaveVerdict::Saved(vec!["workon/ws-1".into()])
        );
    }
}
