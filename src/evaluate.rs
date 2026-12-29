//! The rule that decides whether a workspace holds unsaved work.

use crate::vcs::{StrandedCommit, WorkspaceFacts};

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
///    leaving out only jj's own undescribed single-parent working-copy commit
///    when it changes nothing or only unmodified generated files (`is_unmodified`),
///    whether or not it inherits a conflict from its parent.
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

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::vcs::StackCommit;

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
