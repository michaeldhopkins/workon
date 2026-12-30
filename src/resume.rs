//! Whether a second `destroy` may finish a workspace whose jj working copy can
//! no longer be recorded.
//!
//! Inputs: the record failure's text (jj, via our code) and the clearance
//! record our last successful teardown wrote (the owner can also write that
//! file; it is trusted only when recording is impossible). Neither is parsed as
//! a command.
//!
//! The decision is [`recording_is_blocked`] then [`after_blocked`]. Unknown, a
//! timeout, a lock, or any other record failure is not blocked and stays a
//! refusal. A blocked workspace is finished only when [`matches`] says the
//! clearance names this workspace id and this directory. Otherwise it is kept,
//! and the existing footer tells the owner to look and then use `--no-save`.
//!
//! States, made only by `teardown`: open, then cleared (the record is written
//! after a save or an explicit discard and before `workspace forget`), then
//! forgotten, then removed (the directory and the record are both gone).

/// `true` only when the workspace can no longer be recorded at all: jj says
/// this workspace has no working-copy commit, or it has no `.jj` directory.
/// A timeout, a lock, a stale copy, or any other record failure stays open.
/// The check is the whole phrase, so "multiple working-copy commits" is not
/// this case.
pub(crate) fn recording_is_blocked(reason: &str) -> bool {
    let reason = reason.to_ascii_lowercase();
    let forgotten =
        reason.contains("doesn't have a working-copy commit") || reason.contains("does not have a working-copy commit");
    forgotten || reason.contains("missing .jj directory")
}

/// What to do once recording is known to be blocked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AfterBlocked {
    /// The clearance record names this workspace. Delete it.
    Finish,
    /// Nothing shows the work was saved. Keep the directory.
    Refuse,
}

/// Finish only on positive proof. Anything else, including a missing or
/// mismatched record, refuses.
pub(crate) fn after_blocked(clearance_matches: bool) -> AfterBlocked {
    if clearance_matches {
        AfterBlocked::Finish
    } else {
        AfterBlocked::Refuse
    }
}

/// The clearance file's two lines: the workspace id, then the directory.
/// A missing line or an extra line does not match.
pub(crate) fn parse(text: &str) -> Option<(&str, &str)> {
    let mut lines = text.lines();
    let ws_id = lines.next()?.trim();
    let path = lines.next()?.trim();
    if ws_id.is_empty() || path.is_empty() || lines.next().is_some() {
        return None;
    }
    Some((ws_id, path))
}

/// The record names this id and this directory. An empty id never matches.
pub(crate) fn matches(text: &str, ws_id: &str, path: &str) -> bool {
    let Some((stored_id, stored_path)) = parse(text) else {
        return false;
    };
    !ws_id.is_empty() && stored_id == ws_id && stored_path == path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_forgotten_workspace_is_blocked_and_a_lock_or_a_second_commit_is_not() {
        assert!(recording_is_blocked("Workspace \"x\" doesn't have a working-copy commit"));
        assert!(recording_is_blocked("does not have a working-copy commit"));
        assert!(recording_is_blocked("missing .jj directory in /tmp/ws"));
        assert!(!recording_is_blocked("multiple working-copy commits at operation abc"));
        assert!(!recording_is_blocked("timed out holding the lock"));
        assert!(!recording_is_blocked("The working copy is stale"));
        assert!(!recording_is_blocked("cannot record workspace"));
    }

    proptest::proptest! {
        #[test]
        fn recording_is_blocked_only_for_an_unrecordable_workspace(msg in "[ -~]{0,80}") {
            let blocked = recording_is_blocked(&msg);
            let lower = msg.to_ascii_lowercase();
            let forgotten = lower.contains("doesn't have a working-copy commit")
                || lower.contains("does not have a working-copy commit");
            let expect = forgotten || lower.contains("missing .jj directory");
            proptest::prop_assert_eq!(blocked, expect);
        }

        #[test]
        fn after_blocked_finishes_only_on_a_matching_clearance(clearance_matches in proptest::bool::ANY) {
            let finish = matches!(after_blocked(clearance_matches), AfterBlocked::Finish);
            proptest::prop_assert_eq!(finish, clearance_matches);
        }

        #[test]
        fn clearance_matches_only_the_same_id_and_directory(
            id in "[a-z0-9-]{1,12}",
            path in "/[a-z0-9/-]{1,24}",
            other in "[a-z0-9-]{1,12}",
        ) {
            let text = format!("{id}\n{path}\n");
            let longer = format!("{path}/extra");
            let extra_line = format!("{id}\n{path}\nextra\n");
            proptest::prop_assert!(matches(&text, &id, &path));
            proptest::prop_assert!(!matches(&text, "", &path));
            proptest::prop_assert!(!matches(&text, &id, &longer));
            proptest::prop_assert!(!matches(&extra_line, &id, &path));
            proptest::prop_assume!(other != id);
            proptest::prop_assert!(!matches(&text, &other, &path));
        }
    }
}
