//! What a folder's `HEAD` reflog says it has stood on. Git commits made and then left are
//! named nowhere else in the folder.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;

use super::history::is_commit_id;
use super::unknown::Unknown;

/// A commit that replaced the one before it where it stood. A rebase's start is not one:
/// it may be aborted.
const REWRITE: &str = "commit (amend)";

/// How git, and jj's export, word a line that only moves `HEAD` to a commit made elsewhere.
/// Any other line is taken to have made the commit it names.
const MOVES: &[&str] =
    &["checkout:", "reset:", "rebase (start)", "rebase (finish)", "rebase (abort)", "export from jj"];

/// Each commit `HEAD` has stood on, less those amended in place, with whether git made it
/// here. A line that cannot be read leaves the history unknown.
pub(super) fn parse(log: &str) -> Result<BTreeMap<String, bool>> {
    let mut live = BTreeSet::new();
    let mut made = BTreeSet::new();
    for line in log.lines() {
        let (ids, message) = line.split_once('\t').unwrap_or((line, ""));
        let mut ids = ids.split(' ');
        let (Some(from), Some(to)) = (ids.next(), ids.next()) else { return Err(unread()) };
        if !is_commit_id(from) || !is_commit_id(to) {
            return Err(unread());
        }
        live.insert(from);
        // In order, and only when the id changed: a later line may bring a commit back.
        if from != to && message.starts_with(REWRITE) {
            live.remove(from);
        }
        live.insert(to);
        if !MOVES.iter().any(|words| message.starts_with(words)) {
            made.insert(to);
        }
    }
    let real = live.into_iter().filter(|id| id.bytes().any(|byte| byte != b'0'));
    Ok(real.map(|id| (id.to_string(), made.contains(id))).collect())
}

fn unread() -> anyhow::Error {
    Unknown("history-unread").into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(digit: char) -> String {
        digit.to_string().repeat(40)
    }

    fn line(from: char, to: char, message: &str) -> String {
        format!("{} {} A <a@b> 1 +0000\t{message}\n", id(from), id(to))
    }

    fn live(log: &str) -> Vec<String> {
        parse(log).unwrap().into_keys().collect()
    }

    #[test]
    fn an_amended_commit_is_gone_and_its_successor_stays() {
        let log = line('0', 'a', "commit: one") + &line('a', 'b', "commit (amend): one");
        assert_eq!(live(&log), [id('b')]);
    }

    #[test]
    fn an_amend_that_changes_nothing_keeps_the_commit() {
        assert_eq!(live(&line('a', 'a', "commit (amend): one")), [id('a')]);
    }

    #[test]
    fn a_commit_returned_to_after_being_amended_stays() {
        let log = line('a', 'b', "commit (amend): x") + &line('b', 'a', "commit (amend): back");
        assert_eq!(live(&log), [id('a')]);
    }

    #[test]
    fn a_commit_only_ever_left_is_named() {
        assert_eq!(live(&line('a', 'b', "checkout: moving from x to y")), [id('a'), id('b')]);
    }

    #[test]
    fn only_a_line_that_made_a_commit_says_so() {
        let log = line('a', 'b', "checkout: moving") + &line('b', 'c', "cherry-pick: x") + &line('c', 'd', "");
        let made: Vec<bool> = parse(&log).unwrap().into_values().collect();
        assert_eq!(made, [false, false, true, true]);
    }

    #[test]
    fn a_line_without_two_commits_is_not_understood() {
        for log in ["junk\n", "\n", "abc def x\ty\n"] {
            assert!(parse(log).is_err(), "{log:?}");
        }
    }
}

#[cfg(test)]
mod proptests {
    use proptest::prelude::*;

    use super::*;

    const MESSAGES: &[&str] =
        &["commit: x", "commit (amend): x", "checkout: moving", "rebase (start): x", "reset: moving", ""];

    fn arb_line() -> impl Strategy<Value = (String, String, &'static str)> {
        let id = || "[0-9a-c]".prop_map(|digit| digit.repeat(40));
        (id(), id(), proptest::sample::select(MESSAGES))
    }

    proptest! {
        #[test]
        fn a_commit_is_dropped_only_after_an_amend_from_it(lines in proptest::collection::vec(arb_line(), 1..8)) {
            let log: String =
                lines.iter().map(|(from, to, said)| format!("{from} {to} A <a@b> 1 +0000\t{said}\n")).collect();
            let read = parse(&log).unwrap();
            let zero = "0".repeat(40);
            let amended = |id: &String| {
                lines.iter().any(|(from, to, said)| from == id && from != to && said.starts_with(REWRITE))
            };
            for id in lines.iter().flat_map(|(from, to, _)| [from, to]) {
                prop_assert!(*id == zero || read.contains_key(id) || amended(id), "{id} was lost");
            }
            let last = &lines[lines.len() - 1].1;
            prop_assert!(*last == zero || read.contains_key(last));
        }

        #[test]
        fn any_text_is_read_or_refused(log in ".{0,200}") {
            let _ = parse(&log);
        }
    }
}
