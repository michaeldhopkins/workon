//! Teardown's single decision gate for unsaved work, and its default-yes prompt.

use std::cell::Cell;
use std::path::Path;

use anyhow::Result;

pub(crate) use crate::evaluate::evaluate_workspace;
use crate::kept::Moved;
use crate::predestroy::Gate;
use crate::removal::Stamp;
use crate::teardown_words::{
    file_lines, kept_footer, not_saved_line, print_asking_again, print_kept_large_files, print_too_large,
    print_unsaved_banner, should_save,
};
use crate::vcs::record::sanitize_single_line;
use crate::vcs::{Recording, StrandedCommit, Vcs};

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
    /// Set each time the folder is about to be read, for [`crate::removal::Plan::read_from`].
    pub read_from: &'a Cell<Option<Stamp>>,
}

/// Note that the folder is about to be read.
fn mark(target: &TeardownTarget<'_>, ws_display: &str) -> std::result::Result<(), SaveVerdict> {
    let stamp = crate::removal::stamp(target.ws_dir)
        .map_err(|err| unknown_err(ws_display, "cannot save workspace", err))?;
    target.read_from.set(Some(stamp));
    Ok(())
}

/// Outcome of the single teardown unsaved-work decision. Only `Saved` and
/// `NothingToLose` permit deleting the workspace; `Unknown` (the default) keeps
/// the workspace and carries the single-line reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SaveVerdict {
    Saved(Vec<String>),
    /// Saved, after moving files too large to save to these paths.
    SavedAndMoved(Vec<String>, Vec<String>),
    NothingToLose,
    Unknown(String),
    /// The `before-destroy` command refused, which `--no-save` cannot get past either.
    Refused(String),
}

impl SaveVerdict {
    /// The bookmarks made and the files moved out, or `(reason, error)` when
    /// the workspace was kept so `destroy --json` carries a clean `reason`
    /// while stderr keeps the full footer.
    pub(crate) fn into_saved_and_moved_or_reason(
        self,
        target: &TeardownTarget<'_>,
    ) -> std::result::Result<(Vec<String>, Vec<String>), (String, anyhow::Error)> {
        match self {
            Self::Saved(names) => Ok((names, Vec::new())),
            Self::SavedAndMoved(names, moved) => Ok((names, moved)),
            Self::NothingToLose => Ok((Vec::new(), Vec::new())),
            Self::Unknown(reason) => {
                let err = anyhow::anyhow!("{reason}\n{}", kept_footer(target.ws_dir, target.ws_dir));
                Err((reason, err))
            }
            Self::Refused(reason) => {
                let err = anyhow::anyhow!("{reason}");
                Err((reason, err))
            }
        }
    }
}

impl Default for SaveVerdict {
    fn default() -> Self {
        Self::Unknown("unsaved work status is unknown".to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnsavedWork {
    pub changed_paths: Vec<String>,
    pub commits: Vec<StrandedCommit>,
    pub stranded: Vec<StrandedCommit>,
    include_working_copy: bool,
    state: Option<String>,
    pub oversized: Vec<String>,
}

impl UnsavedWork {
    fn has_unsaved(&self) -> bool {
        self.has_savable() || !self.oversized.is_empty()
    }

    fn has_savable(&self) -> bool {
        !self.changed_paths.is_empty() || !self.commits.is_empty() || !self.stranded.is_empty()
    }
}

/// Whether `untracked` is only there because of files that get moved out: one of
/// them, or a folder holding one. The check after the move catches anything else in it.
fn covered_by_oversized(untracked: &str, oversized: &[String]) -> bool {
    oversized.iter().any(|large| large == untracked || (untracked.ends_with('/') && large.starts_with(untracked)))
}

fn unknown_err(ws_display: &str, action: &str, reason: impl std::fmt::Display) -> SaveVerdict {
    SaveVerdict::Unknown(format!(
        "{action} {ws_display}: {} (the workspace was kept)",
        sanitize_single_line(&reason.to_string())
    ))
}

fn check_or_default<T: Default>(
    res: Result<T>,
    fail_closed: bool,
    ws_display: &str,
    action: &str,
) -> std::result::Result<T, SaveVerdict> {
    match res {
        Ok(v) => Ok(v),
        Err(err) if fail_closed => Err(unknown_err(ws_display, action, err)),
        Err(_) => Ok(T::default()),
    }
}

fn inspect_unsaved<G>(
    target: &TeardownTarget<'_>,
    vcs: &dyn Vcs,
    is_unmodified: &G,
    fail_closed: bool,
) -> std::result::Result<UnsavedWork, SaveVerdict>
where
    G: Fn(&str) -> bool,
{
    let ws_display = sanitize_single_line(&target.ws_dir.display().to_string());
    let (recording, state) = if fail_closed {
        let recording = vcs
            .record_working_copy(target.ws_dir)
            .map_err(|e| unknown_err(&ws_display, "cannot record workspace", e))?;
        let state = vcs
            .workspace_state(target.ws_id, target.project_dir, target.ws_dir)
            .map_err(|e| unknown_err(&ws_display, "cannot check unsaved work in workspace", e))?;
        (recording, Some(state))
    } else {
        (Recording::default(), None)
    };
    let mut facts = check_or_default(
        vcs.inspect_workspace(target.ws_id, target.base, target.project_dir, target.ws_dir),
        fail_closed,
        &ws_display,
        "cannot check unsaved work in workspace",
    )?;
    let Recording { untracked, oversized } = recording;
    facts.status_paths.retain(|p| !oversized.contains(p));
    facts.unsnapshotted_paths.extend(untracked.into_iter().filter(|p| !covered_by_oversized(p, &oversized)));
    let eval = evaluate_workspace(&facts, is_unmodified);
    if fail_closed && !eval.unsnapshotted_paths.is_empty() {
        return Err(SaveVerdict::Unknown(format!(
            "cannot record workspace {ws_display}: untracked files not snapshotted by jj (the workspace was kept):{}",
            file_lines(&eval.unsnapshotted_paths)
        )));
    }
    let stranded = check_or_default(
        vcs.stranded_work(target.ws_id, target.base, target.project_dir, target.ws_dir),
        fail_closed,
        &ws_display,
        "cannot check unsaved work in workspace",
    )?;
    Ok(UnsavedWork {
        changed_paths: eval.changed_paths,
        commits: eval.unsaved_commits,
        stranded,
        include_working_copy: eval.include_working_copy,
        state,
        oversized,
    })
}

fn save_all(
    work: &UnsavedWork,
    target: &TeardownTarget<'_>,
    vcs: &dyn Vcs,
    ws_display: &str,
) -> std::result::Result<(Vec<String>, Vec<String>), SaveVerdict> {
    let mut saved = Vec::new();
    let mut notices = Vec::new();
    let save_stack = !work.changed_paths.is_empty() || !work.commits.is_empty();
    if save_stack {
        let notice = vcs
            .save_work(target.ws_id, target.base, target.project_dir, target.ws_dir, work.include_working_copy)
            .map_err(|err| unknown_err(ws_display, "cannot save workspace", err))?;
        saved.push(format!("workon/{}", target.ws_id));
        notices.push(notice);
    }
    for commit in &work.stranded {
        let notice = vcs
            .save_stranded(target.project_dir, target.ws_id, &commit.id)
            .map_err(|err| unknown_err(ws_display, "cannot save workspace", err))?;
        saved.push(format!("workon/{}-{}", target.ws_id, commit.id));
        notices.push(notice);
    }
    Ok((saved, notices))
}

/// The single teardown decision gate: positively confirm nothing unsaved
/// remains or everything unsaved was saved (unless `--no-save` or an explicit
/// `n` at `[Y/n]` discards it). Defaults to `Unknown`.
pub(crate) fn resolve_unsaved_work(
    target: &TeardownTarget<'_>,
    save: &SaveMode,
    vcs: &dyn Vcs,
    gate: &Gate,
) -> SaveVerdict {
    resolve_unsaved_work_with(
        target,
        save,
        vcs,
        gate,
        |rel| crate::generated::is_unmodified(target.ws_dir, rel),
        |ws_id| should_save(save, ws_id),
    )
}

/// Injectable-prompt core of [`resolve_unsaved_work`].
pub(crate) fn resolve_unsaved_work_with<G, F>(
    target: &TeardownTarget<'_>,
    save: &SaveMode,
    vcs: &dyn Vcs,
    gate: &Gate,
    is_ignored_generated: G,
    ask_save: F,
) -> SaveVerdict
where
    G: Fn(&str) -> bool,
    F: FnMut(&str) -> Result<bool>,
{
    match resolve_inner(target, save, vcs, gate, is_ignored_generated, ask_save) {
        Ok(verdict) | Err(verdict) => verdict,
    }
}

/// [`Vcs::never_recorded`] without the files workon generated and nobody edited.
fn never_recorded<G>(target: &TeardownTarget<'_>, vcs: &dyn Vcs, is_unmodified: &G) -> Option<Vec<String>>
where
    G: Fn(&str) -> bool,
{
    let mut files = vcs.never_recorded(target.ws_dir)?;
    files.retain(|f| !is_unmodified(f));
    Some(files)
}

fn run_gate(gate: &Gate, target: &TeardownTarget<'_>) -> std::result::Result<(), SaveVerdict> {
    gate.check(target.project_dir, target.ws_dir).map_err(|err| SaveVerdict::Refused(err.to_string()))
}

/// How often the question is asked while the files keep changing under it.
const MAX_ASKS: usize = 3;

/// Ask until the answer is about the files that are still there, and return it with them.
fn confirm_unchanged_prompt<G, F>(
    mut work: UnsavedWork,
    target: &TeardownTarget<'_>,
    vcs: &dyn Vcs,
    is_ignored_generated: &G,
    mut ask_save: F,
    ws_display: &str,
) -> std::result::Result<(bool, UnsavedWork), SaveVerdict>
where
    G: Fn(&str) -> bool,
    F: FnMut(&str) -> Result<bool>,
{
    for ask in 1..=MAX_ASKS {
        print_unsaved_banner(&work);
        print_too_large(&work);
        let save_it = ask_save(target.ws_id).map_err(|err| unknown_err(ws_display, "cannot save workspace", err))?;
        mark(target, ws_display)?;
        let rechecked = inspect_unsaved(target, vcs, is_ignored_generated, true)?;
        if rechecked == work {
            return Ok((save_it, work));
        }
        work = rechecked;
        if ask < MAX_ASKS {
            if !work.has_unsaved() {
                return Ok((true, work));
            }
            print_asking_again();
        }
    }
    Err(unknown_err(ws_display, "cannot save workspace", "workspace changed while waiting for confirmation"))
}

fn resolve_inner<G, F>(
    target: &TeardownTarget<'_>,
    save: &SaveMode,
    vcs: &dyn Vcs,
    gate: &Gate,
    is_ignored_generated: G,
    ask_save: F,
) -> std::result::Result<SaveVerdict, SaveVerdict>
where
    G: Fn(&str) -> bool,
    F: FnMut(&str) -> Result<bool>,
{
    let ws_display = sanitize_single_line(&target.ws_dir.display().to_string());
    if !save.preserves_work() {
        run_gate(gate, target)?;
        // Listed first: it records edits to tracked files, which the check below then shows.
        let never_recorded = never_recorded(target, vcs, &is_ignored_generated);
        let work = inspect_unsaved(target, vcs, &is_ignored_generated, false).ok().filter(UnsavedWork::has_unsaved);
        if let Some(work) = &work {
            print_unsaved_banner(work);
        }
        if let Some(line) = not_saved_line(target.project_dir, never_recorded.as_deref(), work.is_some()) {
            crate::emit!("{line}");
        }
        return Ok(SaveVerdict::NothingToLose);
    }

    if matches!(gate, Gate::Hook(_)) {
        // Recorded first for the hook to see; what a passing hook creates is read after it.
        inspect_unsaved(target, vcs, &is_ignored_generated, true)?;
        run_gate(gate, target)?;
    }
    mark(target, &ws_display)?;
    let mut work = inspect_unsaved(target, vcs, &is_ignored_generated, true)?;

    crate::nested::must_hold_none(target.ws_dir)
        .map_err(|why| unknown_err(&ws_display, "cannot save workspace", why))?;
    let is_prompt = matches!(save, SaveMode::Prompt);
    if is_prompt && work.has_unsaved() {
        let (save_it, asked) =
            confirm_unchanged_prompt(work, target, vcs, &is_ignored_generated, ask_save, &ws_display)?;
        if !save_it {
            let never_recorded = never_recorded(target, vcs, &is_ignored_generated);
            if let Some(line) = not_saved_line(target.project_dir, never_recorded.as_deref(), true) {
                crate::emit!("{line}");
            }
            return Ok(SaveVerdict::NothingToLose);
        }
        work = asked;
    }

    let mut moved = Moved::default();
    let outcome = move_and_save(&work, target, vcs, &is_ignored_generated, &ws_display, &mut moved);
    let (saved, notices) = match outcome {
        Ok(done) => done,
        Err(verdict) => {
            print_kept_large_files(&moved);
            return Err(verdict);
        }
    };

    if !is_prompt && work.has_savable() {
        print_unsaved_banner(&work);
    }
    for notice in notices {
        let clean = sanitize_single_line(&notice);
        if !clean.is_empty() {
            crate::emit!("{clean}");
        }
    }
    print_kept_large_files(&moved);
    Ok(match (saved.is_empty(), moved.files.is_empty()) {
        (true, true) => SaveVerdict::NothingToLose,
        (false, true) => SaveVerdict::Saved(saved),
        (_, false) => SaveVerdict::SavedAndMoved(saved, moved.paths()),
    })
}

/// Move out what is too large to save, save the rest, and confirm nothing is left.
fn move_and_save<G>(
    work: &UnsavedWork,
    target: &TeardownTarget<'_>,
    vcs: &dyn Vcs,
    is_ignored_generated: &G,
    ws_display: &str,
    moved: &mut Moved,
) -> std::result::Result<(Vec<String>, Vec<String>), SaveVerdict>
where
    G: Fn(&str) -> bool,
{
    if !work.has_unsaved() {
        return Ok((Vec::new(), Vec::new()));
    }
    if !work.oversized.is_empty() {
        crate::discover::worktrees_dir()
            .and_then(|root| crate::kept::move_out(&root, target.ws_dir, target.ws_id, &work.oversized, moved))
            .map_err(|err| unknown_err(ws_display, "cannot save workspace", err))?;
    }
    let done = save_all(work, target, vcs, ws_display)?;
    if inspect_unsaved(target, vcs, is_ignored_generated, true)?.has_unsaved() {
        return Err(unknown_err(ws_display, "cannot save workspace", "unsaved work still remains in workspace"));
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::teardown_words::is_affirmative;
    use crate::vcs::{StackCommit, WorkspaceFacts};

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
        record_res: Mutex<Vec<Result<Vec<String>>>>,
        save_err: Option<&'static str>,
        state_seq: Mutex<Vec<Result<String>>>,
        facts_seq: Mutex<Vec<Result<WorkspaceFacts>>>,
        stranded_seq: Mutex<Vec<Result<Vec<StrandedCommit>>>>,
    }

    impl StubVcs {
        fn new(
            record_err: Option<&'static str>,
            save_err: Option<&'static str>,
            facts_seq: Vec<Result<WorkspaceFacts>>,
            stranded_seq: Vec<Result<Vec<StrandedCommit>>>,
        ) -> Self {
            let rec = match record_err {
                Some(msg) => vec![Err(anyhow::anyhow!("{msg}"))],
                None => vec![Ok(Vec::new())],
            };
            Self {
                record_res: Mutex::new(rec),
                save_err,
                state_seq: Mutex::new(vec![Ok("state-1".into())]),
                facts_seq: Mutex::new(facts_seq),
                stranded_seq: Mutex::new(stranded_seq),
            }
        }

        fn with_states(mut self, states: Vec<Result<String>>) -> Self {
            self.state_seq = Mutex::new(states);
            self
        }
    }

    fn status_facts(paths: &[&str]) -> WorkspaceFacts {
        WorkspaceFacts { status_paths: paths.iter().map(|s| (*s).to_string()).collect(), ..Default::default() }
    }

    /// Different files at the first look and after each of the three questions.
    fn ever_changing() -> Vec<Result<WorkspaceFacts>> {
        ["a.txt", "b.txt", "c.txt", "d.txt"].iter().map(|f| Ok(status_facts(&[f]))).collect()
    }

    fn commit_facts(summary: &str) -> WorkspaceFacts {
        WorkspaceFacts {
            unbranched_commits: vec![StackCommit {
                id: "abc12345".into(),
                summary: summary.into(),
                is_jj_working_copy: false,
                can_leave_out_if_generated_only: false,
                wc_changed_paths: Vec::new(),
            }],
            ..Default::default()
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
        fn record_working_copy(&self, _: &Path) -> Result<Recording> {
            next_seq(&self.record_res).map(|untracked| Recording { untracked, ..Default::default() })
        }
        fn workspace_state(&self, _: &str, _: &Path, _: &Path) -> Result<String> {
            next_seq(&self.state_seq)
        }
        fn inspect_workspace(&self, _: &str, _: Option<&str>, _: &Path, _: &Path) -> Result<WorkspaceFacts> {
            next_seq(&self.facts_seq)
        }
        fn stranded_work(&self, _: &str, _: Option<&str>, _: &Path, _: &Path) -> Result<Vec<StrandedCommit>> {
            next_seq(&self.stranded_seq)
        }
        fn save_work(&self, _: &str, _: Option<&str>, _: &Path, _: &Path, _: bool) -> Result<String> {
            self.save_err.map_or_else(|| Ok("Bookmarked as workon/ws-1".into()), |msg| anyhow::bail!("{msg}"))
        }
        fn forget_target(&self, _: &Path, _: &Path) -> Result<Option<String>> {
            Ok(None)
        }
        fn forget_workspace(&self, _: &Path, _: &str) -> Result<()> {
            Ok(())
        }
        fn ignore_generated_file(&self, _: &Path, _: &Path, _: &str) {}
    }

    #[test]
    fn resolve_unsaved_work_fails_closed_and_verifies_post_save() {
        let dir = Path::new("ws-test");
        // Missing base (.workon.json absent or unreadable) still checks VCS and fails closed.
        let no_base = TeardownTarget { ws_id: "ws-1", base: None, project_dir: dir, ws_dir: dir, read_from: &Cell::new(None) };
        let vcs_err = StubVcs::new(Some("boom"), None, vec![Ok(WorkspaceFacts::default())], vec![Ok(vec![])]);
        assert_eq!(
            resolve_unsaved_work(&no_base, &SaveMode::Save, &vcs_err, &Gate::Open),
            SaveVerdict::Unknown("cannot record workspace ws-test: boom (the workspace was kept)".into())
        );

        let clean_no_base = StubVcs::new(None, None, vec![Ok(WorkspaceFacts::default())], vec![Ok(vec![])]);
        assert_eq!(
            resolve_unsaved_work(&no_base, &SaveMode::Save, &clean_no_base, &Gate::Open),
            SaveVerdict::NothingToLose
        );

        let with_base = TeardownTarget { ws_id: "ws-1", base: Some("abc"), project_dir: dir, ws_dir: dir, read_from: &Cell::new(None) };
        let rec_vcs = StubVcs::new(Some("line1\nline2"), None, vec![Ok(WorkspaceFacts::default())], vec![Ok(vec![])]);
        assert_eq!(
            resolve_unsaved_work(&with_base, &SaveMode::Save, &rec_vcs, &Gate::Open),
            SaveVerdict::Unknown("cannot record workspace ws-test: line1 line2 (the workspace was kept)".into())
        );

        // NoSave bypasses recording failure.
        assert_eq!(
            resolve_unsaved_work(&with_base, &SaveMode::NoSave, &rec_vcs, &Gate::Open),
            SaveVerdict::NothingToLose
        );

        let save_fail = StubVcs::new(None, Some("disk full"), vec![Ok(status_facts(&["file.txt"]))], vec![Ok(vec![])]);
        assert_eq!(
            resolve_unsaved_work(&with_base, &SaveMode::Save, &save_fail, &Gate::Open),
            SaveVerdict::Unknown("cannot save workspace ws-test: disk full (the workspace was kept)".into())
        );

        // Post-save check still sees unsaved files -> refuses deletion.
        let left_dirty = StubVcs::new(
            None,
            None,
            vec![Ok(status_facts(&["file.txt"])), Ok(status_facts(&["late.txt"]))],
            vec![Ok(vec![]), Ok(vec![])],
        );
        assert_eq!(
            resolve_unsaved_work(&with_base, &SaveMode::Save, &left_dirty, &Gate::Open),
            SaveVerdict::Unknown(
                "cannot save workspace ws-test: unsaved work still remains in workspace (the workspace was kept)"
                    .into()
            )
        );

        // Files keep changing under every question -> refuses deletion.
        let prompt_race = StubVcs::new(None, None, ever_changing(), vec![Ok(vec![])]);
        assert_eq!(
            resolve_unsaved_work_with(&with_base, &SaveMode::Prompt, &prompt_race, &Gate::Open, |_| false, |_| Ok(true)),
            SaveVerdict::Unknown(
                "cannot save workspace ws-test: workspace changed while waiting for confirmation (the workspace was kept)"
                    .into()
            )
        );

        // Stranded check error -> fails closed.
        let stranded_fail =
            StubVcs::new(None, None, vec![Ok(WorkspaceFacts::default())], vec![Err(anyhow::anyhow!("corrupt op log"))]);
        assert_eq!(
            resolve_unsaved_work(&with_base, &SaveMode::Save, &stranded_fail, &Gate::Open),
            SaveVerdict::Unknown(
                "cannot check unsaved work in workspace ws-test: corrupt op log (the workspace was kept)".into()
            )
        );

        // Clean save + clean post-save verification -> Saved.
        let ok_save = StubVcs::new(
            None,
            None,
            vec![Ok(status_facts(&["file.txt"])), Ok(WorkspaceFacts::default())],
            vec![Ok(vec![]), Ok(vec![])],
        );
        assert_eq!(
            resolve_unsaved_work(&with_base, &SaveMode::Save, &ok_save, &Gate::Open),
            SaveVerdict::Saved(vec!["workon/ws-1".into()])
        );
    }

    #[test]
    fn resolve_unsaved_work_detects_prompt_decline_and_sanitizes_summary() {
        let dir = Path::new("ws-test");
        let with_base = TeardownTarget { ws_id: "ws-1", base: Some("abc"), project_dir: dir, ws_dir: dir, read_from: &Cell::new(None) };

        // Prompt declined on an unchanged workspace -> NothingToLose; race on decline -> Unknown.
        let clean_prompt = StubVcs::new(
            None,
            None,
            vec![Ok(status_facts(&["a.txt"])), Ok(status_facts(&["a.txt"]))],
            vec![Ok(vec![]), Ok(vec![])],
        );
        assert_eq!(
            resolve_unsaved_work_with(
                &with_base,
                &SaveMode::Prompt,
                &clean_prompt,
                &Gate::Open,
                |_| false,
                |_| Ok(false)
            ),
            SaveVerdict::NothingToLose
        );
        let prompt_race_decline = StubVcs::new(None, None, ever_changing(), vec![Ok(vec![])]);
        assert_eq!(
            resolve_unsaved_work_with(
                &with_base,
                &SaveMode::Prompt,
                &prompt_race_decline,
                &Gate::Open,
                |_| false,
                |_| Ok(false)
            ),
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
    fn a_failed_check_is_an_empty_answer_only_when_nothing_depends_on_it() {
        let failed = || -> Result<Vec<String>> { Err(anyhow::anyhow!("unreadable")) };
        assert_eq!(check_or_default(failed(), false, "ws", "cannot check"), Ok(Vec::new()));
        assert_eq!(
            check_or_default(failed(), true, "ws", "cannot check"),
            Err(SaveVerdict::Unknown("cannot check ws: unreadable (the workspace was kept)".into()))
        );
    }

    #[test]
    fn resolve_unsaved_work_rejects_state_mismatch_and_state_error() {
        let dir = Path::new("ws-test");
        let with_base = TeardownTarget { ws_id: "ws-1", base: Some("abc"), project_dir: dir, ws_dir: dir, read_from: &Cell::new(None) };
        let state_err = StubVcs::new(None, None, vec![Ok(WorkspaceFacts::default())], vec![Ok(vec![])])
            .with_states(vec![Err(anyhow::anyhow!("unreadable file"))]);
        assert_eq!(
            resolve_unsaved_work(&with_base, &SaveMode::Save, &state_err, &Gate::Open),
            SaveVerdict::Unknown(
                "cannot check unsaved work in workspace ws-test: unreadable file (the workspace was kept)".into()
            )
        );

        for save_answer in [true, false] {
            let content_edit = StubVcs::new(
                None,
                None,
                vec![Ok(status_facts(&["notes.txt"])), Ok(status_facts(&["notes.txt"]))],
                vec![Ok(vec![]), Ok(vec![])],
            )
            .with_states(["draft-1", "draft-2", "draft-3", "final-version"].map(|s| Ok(s.into())).into());
            assert_eq!(
                resolve_unsaved_work_with(
                    &with_base,
                    &SaveMode::Prompt,
                    &content_edit,
                    &Gate::Open,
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
    fn a_change_while_asking_asks_again_and_saves_what_is_there_then() {
        let dir = Path::new("ws-test");
        let with_base = TeardownTarget { ws_id: "ws-1", base: Some("abc"), project_dir: dir, ws_dir: dir, read_from: &Cell::new(None) };
        let late = || Ok(status_facts(&["first.txt", "late.txt"]));
        let one_change = StubVcs::new(
            None,
            None,
            vec![Ok(status_facts(&["first.txt"])), late(), late(), Ok(WorkspaceFacts::default())],
            vec![Ok(vec![])],
        );
        let mut asked = 0;
        let verdict = resolve_unsaved_work_with(
            &with_base,
            &SaveMode::Prompt,
            &one_change,
            &Gate::Open,
            |_| false,
            |_| {
                asked += 1;
                Ok(true)
            },
        );
        assert_eq!((asked, verdict), (2, SaveVerdict::Saved(vec!["workon/ws-1".into()])));
    }

    #[test]
    fn resolve_unsaved_work_saves_unbranched_commit() {
        let dir = Path::new("ws-test");
        let with_base = TeardownTarget { ws_id: "ws-1", base: Some("abc"), project_dir: dir, ws_dir: dir, read_from: &Cell::new(None) };
        let commit_only = StubVcs::new(
            None,
            None,
            vec![Ok(commit_facts("wip note")), Ok(WorkspaceFacts::default())],
            vec![Ok(vec![]), Ok(vec![])],
        );
        assert_eq!(
            resolve_unsaved_work(&with_base, &SaveMode::Save, &commit_only, &Gate::Open),
            SaveVerdict::Saved(vec!["workon/ws-1".into()])
        );
    }

    #[test]
    fn resolve_unsaved_work_recovers_base_when_workon_json_was_edited_to_invalid_json() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join(crate::generated::WORKON_JSON), "// user note\n").unwrap();
        let target = TeardownTarget { ws_id: "ws-1", base: None, project_dir: tmp.path(), ws_dir: tmp.path(), read_from: &Cell::new(None) };
        let dirty_meta = StubVcs::new(
            None,
            None,
            vec![Ok(status_facts(&[crate::generated::WORKON_JSON])), Ok(WorkspaceFacts::default())],
            vec![Ok(vec![]), Ok(vec![])],
        );
        assert_eq!(
            resolve_unsaved_work(&target, &SaveMode::Save, &dirty_meta, &Gate::Open),
            SaveVerdict::Saved(vec!["workon/ws-1".into()])
        );
    }

    /// Files that vanish while a question is open end the questions, but vanishing
    /// during the last one still keeps the workspace.
    #[test]
    fn vanished_files_end_the_questions_except_at_the_last_one() {
        let dir = Path::new("ws-test");
        let target = TeardownTarget { ws_id: "ws-1", base: Some("abc"), project_dir: dir, ws_dir: dir, read_from: &Cell::new(None) };
        let run = |looks: &[&[&str]]| {
            let facts = looks.iter().map(|paths| Ok(status_facts(paths))).collect();
            let vcs = StubVcs::new(None, None, facts, vec![Ok(vec![])]);
            let mut asked = 0;
            let verdict = resolve_unsaved_work_with(
                &target,
                &SaveMode::Prompt,
                &vcs,
                &Gate::Open,
                |_| false,
                |_| {
                    asked += 1;
                    Ok(true)
                },
            );
            (verdict, asked)
        };

        assert_eq!(run(&[&["a.txt"], &[]]).1, 1);
        let (verdict, asked) = run(&[&["a.txt"], &["b.txt"], &["c.txt"], &[]]);
        assert!(matches!(verdict, SaveVerdict::Unknown(_)), "{verdict:?}");
        assert_eq!(asked, 3);
    }

    #[test]
    fn only_a_large_file_or_a_folder_holding_one_is_covered_by_it() {
        let large = ["dumps/big.sql".to_string()];
        assert!(covered_by_oversized("dumps/big.sql", &large));
        assert!(covered_by_oversized("dumps/", &large));
        assert!(!covered_by_oversized("dumps", &large));
        assert!(!covered_by_oversized("other/", &large));
    }
}
