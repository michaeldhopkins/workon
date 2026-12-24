//! Teardown's single decision gate for unsaved work, and its default-yes prompt.

use std::io::Write;
use std::path::Path;

use anyhow::Result;

use crate::predestroy::Gate;
use crate::vcs::record::sanitize_single_line;
use crate::vcs::{StrandedCommit, Vcs, WorkspaceFacts};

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
/// `NothingToLose` permit deleting the workspace; `Unknown` (the default) keeps
/// the workspace and carries the single-line reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SaveVerdict {
    Saved(Vec<String>),
    NothingToLose,
    Unknown(String),
}

impl Default for SaveVerdict {
    fn default() -> Self {
        Self::Unknown("unsaved work status is unknown".to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EvaluatedWorkspace {
    pub unsaved_commits: Vec<StrandedCommit>,
    pub changed_paths: Vec<String>,
    pub unsnapshotted_paths: Vec<String>,
    pub include_working_copy: bool,
}

#[cfg(test)]
impl EvaluatedWorkspace {
    pub(crate) fn is_clean(&self) -> bool {
        self.unsaved_commits.is_empty() && self.changed_paths.is_empty() && self.unsnapshotted_paths.is_empty()
    }
}

/// The single clean-vs-unsaved rule called by every workspace-removal path:
/// a workspace is clean only when BOTH hold:
/// 1. There is no commit between base and head that no branch or bookmark names,
///    leaving out only jj's own undescribed single-parent non-conflicted
///    working-copy commit when it changes nothing or only unmodified generated
///    files (`is_unmodified`).
/// 2. Git's or jj's own status lists no changed or untracked path, leaving out
///    only unmodified generated files (`is_unmodified`).
pub(crate) fn evaluate_workspace<G>(facts: &WorkspaceFacts, is_unmodified: G) -> EvaluatedWorkspace
where
    G: Fn(&str) -> bool,
{
    let unsnapshotted_paths: Vec<String> =
        facts.unsnapshotted_paths.iter().filter(|p| !is_unmodified(p)).cloned().collect();
    let changed_paths: Vec<String> = facts.status_paths.iter().filter(|p| !is_unmodified(p)).cloned().collect();
    let mut unsaved_commits = Vec::new();
    let mut keep_jj_wc = false;
    for commit in &facts.unbranched_commits {
        let leave_out =
            commit.can_leave_out_if_generated_only && commit.wc_changed_paths.iter().all(|p| is_unmodified(p));
        if !leave_out {
            if commit.is_jj_working_copy {
                keep_jj_wc = true;
            }
            unsaved_commits.push(StrandedCommit { id: commit.id.clone(), summary: commit.summary.clone() });
        }
    }
    let include_working_copy = !changed_paths.is_empty() || keep_jj_wc;
    EvaluatedWorkspace { unsaved_commits, changed_paths, unsnapshotted_paths, include_working_copy }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct UnsavedWork {
    changed_paths: Vec<String>,
    commits: Vec<StrandedCommit>,
    stranded: Vec<StrandedCommit>,
    include_working_copy: bool,
    state: Option<String>,
}

impl UnsavedWork {
    fn has_unsaved(&self) -> bool {
        !self.changed_paths.is_empty() || !self.commits.is_empty() || !self.stranded.is_empty()
    }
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
    let (unsnapshotted, state) = if fail_closed {
        let unsnapshotted = vcs
            .record_working_copy(target.ws_dir)
            .map_err(|e| unknown_err(&ws_display, "cannot record workspace", e))?;
        let state = vcs
            .workspace_state(target.ws_id, target.project_dir, target.ws_dir)
            .map_err(|e| unknown_err(&ws_display, "cannot check unsaved work in workspace", e))?;
        (unsnapshotted, Some(state))
    } else {
        (Vec::new(), None)
    };
    let mut facts = check_or_default(
        vcs.inspect_workspace(target.ws_id, target.base, target.project_dir, target.ws_dir),
        fail_closed,
        &ws_display,
        "cannot check unsaved work in workspace",
    )?;
    facts.unsnapshotted_paths.extend(unsnapshotted);
    let eval = evaluate_workspace(&facts, is_unmodified);
    if fail_closed && !eval.unsnapshotted_paths.is_empty() {
        let joined: Vec<String> = eval
            .unsnapshotted_paths
            .iter()
            .map(|p| sanitize_single_line(p))
            .map(|p| if p.is_empty() { "(whitespace path)".to_string() } else { p })
            .collect();
        return Err(unknown_err(
            &ws_display,
            "cannot record workspace",
            format!("untracked files not snapshotted by jj: {}", joined.join(", ")),
        ));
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
    })
}

fn print_unsaved_banner(work: &UnsavedWork) {
    eprintln!("Workspace has unsaved work that won't survive teardown:");
    for f in &work.changed_paths {
        eprintln!("    changed:  {}", sanitize_single_line(f));
    }
    for c in &work.commits {
        eprintln!("    commit:   {}", c.display_line());
    }
    for s in &work.stranded {
        eprintln!("    stranded: {}", s.display_line());
    }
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
    F: FnOnce(&str) -> Result<bool>,
{
    match resolve_inner(target, save, vcs, gate, is_ignored_generated, ask_save) {
        Ok(verdict) | Err(verdict) => verdict,
    }
}

fn run_gate(gate: &Gate, target: &TeardownTarget<'_>) -> std::result::Result<(), SaveVerdict> {
    gate.check(target.project_dir, target.ws_dir).map_err(|err| SaveVerdict::Unknown(err.to_string()))
}

fn confirm_unchanged_prompt<G, F>(
    work: &UnsavedWork,
    target: &TeardownTarget<'_>,
    vcs: &dyn Vcs,
    is_ignored_generated: &G,
    ask_save: F,
    ws_display: &str,
) -> std::result::Result<bool, SaveVerdict>
where
    G: Fn(&str) -> bool,
    F: FnOnce(&str) -> Result<bool>,
{
    print_unsaved_banner(work);
    let save_it = ask_save(target.ws_id).map_err(|err| unknown_err(ws_display, "cannot save workspace", err))?;
    let rechecked = inspect_unsaved(target, vcs, is_ignored_generated, true)?;
    if rechecked != *work {
        return Err(unknown_err(
            ws_display,
            "cannot save workspace",
            "workspace changed while waiting for confirmation",
        ));
    }
    Ok(save_it)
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
    F: FnOnce(&str) -> Result<bool>,
{
    let ws_display = sanitize_single_line(&target.ws_dir.display().to_string());
    if !save.preserves_work() {
        run_gate(gate, target)?;
        if let Ok(work) = inspect_unsaved(target, vcs, &is_ignored_generated, false)
            && work.has_unsaved()
        {
            print_unsaved_banner(&work);
            eprintln!("Not saved. Recover later with: jj log");
        }
        return Ok(SaveVerdict::NothingToLose);
    }

    let mut work = inspect_unsaved(target, vcs, &is_ignored_generated, true)?;
    if matches!(gate, Gate::Hook(_)) {
        run_gate(gate, target)?;
        // Re-record and re-check in case a passing before-destroy hook created files.
        work = inspect_unsaved(target, vcs, &is_ignored_generated, true)?;
    }

    let is_prompt = matches!(save, SaveMode::Prompt);
    let has_unsaved = work.has_unsaved();
    if is_prompt
        && has_unsaved
        && !confirm_unchanged_prompt(&work, target, vcs, &is_ignored_generated, ask_save, &ws_display)?
    {
        eprintln!("Not saved. Recover later with: jj log");
        return Ok(SaveVerdict::NothingToLose);
    }

    let (saved, notices) =
        if has_unsaved { save_all(&work, target, vcs, &ws_display)? } else { (Vec::new(), Vec::new()) };

    if has_unsaved && inspect_unsaved(target, vcs, &is_ignored_generated, true)?.has_unsaved() {
        return Err(unknown_err(&ws_display, "cannot save workspace", "unsaved work still remains in workspace"));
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
    Ok(if saved.is_empty() { SaveVerdict::NothingToLose } else { SaveVerdict::Saved(saved) })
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

    use proptest::prelude::*;

    use super::*;
    use crate::vcs::StackCommit;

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
        fn record_working_copy(&self, _: &Path) -> Result<Vec<String>> {
            next_seq(&self.record_res)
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
        fn forget_workspace(&self, _: &str, _: &Path, _: &Path) -> Result<()> {
            Ok(())
        }
        fn ignore_generated_file(&self, _: &Path, _: &Path, _: &str) {}
    }

    #[test]
    fn resolve_unsaved_work_fails_closed_and_verifies_post_save() {
        let dir = Path::new("ws-test");
        // Missing base (.workon.json absent or unreadable) still checks VCS and fails closed.
        let no_base = TeardownTarget { ws_id: "ws-1", base: None, project_dir: dir, ws_dir: dir };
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

        let with_base = TeardownTarget { ws_id: "ws-1", base: Some("abc"), project_dir: dir, ws_dir: dir };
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

        // Prompt pauses while late.txt appears -> refuses deletion.
        let prompt_race = StubVcs::new(
            None,
            None,
            vec![Ok(status_facts(&["first.txt"])), Ok(status_facts(&["first.txt", "late.txt"]))],
            vec![Ok(vec![]), Ok(vec![])],
        );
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
        let with_base = TeardownTarget { ws_id: "ws-1", base: Some("abc"), project_dir: dir, ws_dir: dir };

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
        let prompt_race_decline = StubVcs::new(
            None,
            None,
            vec![Ok(status_facts(&["first.txt"])), Ok(status_facts(&["first.txt", "late.txt"]))],
            vec![Ok(vec![]), Ok(vec![])],
        );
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
        let with_base = TeardownTarget { ws_id: "ws-1", base: Some("abc"), project_dir: dir, ws_dir: dir };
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
            .with_states(vec![Ok("draft-1".into()), Ok("final-version".into())]);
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
    fn resolve_unsaved_work_saves_unbranched_commit() {
        let dir = Path::new("ws-test");
        let with_base = TeardownTarget { ws_id: "ws-1", base: Some("abc"), project_dir: dir, ws_dir: dir };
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
        let target = TeardownTarget { ws_id: "ws-1", base: None, project_dir: tmp.path(), ws_dir: tmp.path() };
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

    proptest! {
        #[test]
        fn workspace_is_clean_only_when_unbranched_commits_and_status_have_nothing_beyond_unmodified_generated(
            has_parent in any::<bool>(),
            wc_present in any::<bool>(),
            wc_leavable in any::<bool>(),
            wc_user in any::<bool>(),
            status_user in any::<bool>(),
            unsnap_user in any::<bool>(),
            with_gen in any::<bool>(),
        ) {
            let gen_name = ".workon.json";
            let mut facts = WorkspaceFacts::default();
            let mk = |id: &str, summary: &str, is_wc, leavable, wc_changed_paths| StackCommit {
                id: id.into(), summary: summary.into(), is_jj_working_copy: is_wc,
                can_leave_out_if_generated_only: leavable, wc_changed_paths,
            };
            if has_parent {
                facts.unbranched_commits.push(mk("11111111", "step 1", false, false, Vec::new()));
            }
            if wc_present {
                let paths = with_gen.then(|| gen_name.into()).into_iter().chain(wc_user.then(|| "foo.txt".into())).collect();
                facts.unbranched_commits.push(mk("22222222", "(no description set)", true, wc_leavable, paths));
            }
            if with_gen {
                facts.status_paths.push(gen_name.into());
                facts.unsnapshotted_paths.push(gen_name.into());
            }
            if status_user { facts.status_paths.push("bar.txt".into()); }
            if unsnap_user { facts.unsnapshotted_paths.push("untracked.txt".into()); }

            let eval = evaluate_workspace(&facts, |p| p == gen_name);
            let wc_unsaved = wc_present && (!wc_leavable || wc_user);
            let clean = !has_parent && !wc_unsaved && !status_user && !unsnap_user;
            prop_assert_eq!(eval.is_clean(), clean);
            prop_assert_eq!(eval.include_working_copy, wc_unsaved || status_user);
        }
    }
}
