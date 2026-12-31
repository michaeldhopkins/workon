//! Which of the commits above the trunk it already holds. Most questions are answered by
//! comparing the changed files' entries; only what that cannot settle is merged.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::{bail, Context, Result};

use super::history::{self, Answers, History, Question};
use super::reader::Sandbox;
use super::unknown::reason;
use crate::parallel::par_map;

/// Merges per `git merge-tree`, so that one that fails or runs on costs only its own.
const BATCH: usize = 32;

/// `(mode, object)` of a file.
type Object = (Vec<u8>, Vec<u8>);
/// Every file of a tree, by path.
type Files = HashMap<Vec<u8>, Object>;
/// `(mode, object)` of a file, `None` where there is none.
type Entry = Option<(Vec<u8>, Vec<u8>)>;

struct Change {
    path: Vec<u8>,
    before: Entry,
    after: Entry,
}

pub(super) struct Tip {
    pub(super) commit: String,
    pub(super) tree: String,
}

/// The objects of one file in dispute: the trunk's matches neither side of the change.
#[derive(Debug, PartialEq, Eq)]
struct Dispute {
    before: Option<Vec<u8>>,
    after: Vec<u8>,
    trunk: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Holds,
    Lacks,
    /// Only the files' contents, and then a merge, can tell.
    Merge(Vec<Dispute>),
}

fn compare(changes: &[Change], trunk: &Files) -> Verdict {
    let mut disputes = Vec::new();
    for change in changes {
        let here = trunk.get(&change.path).cloned();
        if here == change.after {
            continue;
        }
        if here == change.before {
            return Verdict::Lacks;
        }
        // Changed on one side and removed on the other is a conflict.
        let (Some(after), Some(here)) = (&change.after, here) else { return Verdict::Lacks };
        let before = change.before.as_ref().map(|(_, object)| object.clone());
        disputes.push(Dispute { before, after: after.1.clone(), trunk: here.1 });
    }
    if disputes.is_empty() {
        Verdict::Holds
    } else {
        Verdict::Merge(disputes)
    }
}

/// Whether a merge could leave the trunk's file as it is. It cannot when the change adds
/// a line the trunk's file has nowhere: a clean merge would add it, and anything else
/// conflicts.
fn may_hold(before: &[u8], after: &[u8], trunk: &[u8]) -> bool {
    let lines = |text| <[u8]>::split(text, |byte| *byte == b'\n');
    let old: HashSet<&[u8]> = lines(before).collect();
    let here: HashSet<&[u8]> = lines(trunk).collect();
    lines(after).all(|line| old.contains(line) || here.contains(line))
}

fn entry(mode: &[u8], object: &[u8]) -> Entry {
    (mode != b"000000").then(|| (mode.to_vec(), object.to_vec()))
}

/// `git diff-tree --stdin -z -r` for pairs of trees: a header line for each pair, then a
/// NUL-ended record and path for each file.
fn parse_diffs(mut out: &[u8]) -> Result<BTreeMap<(String, String), Vec<Change>>> {
    let mut diffs: BTreeMap<(String, String), Vec<Change>> = BTreeMap::new();
    let mut pair = None;
    let field = |out: &mut &[u8], end: u8| -> Result<Vec<u8>> {
        let at = out.iter().position(|byte| *byte == end).context("git diff-tree stopped early")?;
        let found = out[..at].to_vec();
        *out = &out[at + 1..];
        Ok(found)
    };
    while !out.is_empty() {
        if out.first() == Some(&b':') {
            let meta = field(&mut out, 0)?;
            let path = field(&mut out, 0)?;
            let parts: Vec<&[u8]> = meta[1..].split(|byte| *byte == b' ').collect();
            let [old_mode, new_mode, old, new, _] = parts.as_slice() else { bail!("an unreadable diff record") };
            let changes = pair.as_ref().and_then(|pair| diffs.get_mut(pair)).context("a record with no trees")?;
            changes.push(Change { path, before: entry(old_mode, old), after: entry(new_mode, new) });
        } else {
            let header = String::from_utf8(field(&mut out, b'\n')?)?;
            let (from, to) = header.split_once(' ').context("an unreadable diff header")?;
            let key = (from.to_string(), to.to_string());
            diffs.entry(key.clone()).or_default();
            pair = Some(key);
        }
    }
    Ok(diffs)
}

fn files(sandbox: &Sandbox, tip: &str) -> Result<Files> {
    let out = sandbox.git_bytes(&["ls-tree", "-r", "-z", "--full-tree", tip], None)?;
    out.split(|byte| *byte == 0)
        .filter(|line| !line.is_empty())
        .map(|line| {
            let tab = line.iter().position(|byte| *byte == b'\t').context("an unreadable tree entry")?;
            let parts: Vec<&[u8]> = line[..tab].split(|byte| *byte == b' ').collect();
            let [mode, _, object] = parts.as_slice() else { bail!("an unreadable tree entry") };
            Ok((line[tab + 1..].to_vec(), (mode.to_vec(), object.to_vec())))
        })
        .collect()
}

/// Runs `questions` through `run` a batch at a time. A batch that fails leaves only its
/// own questions without an answer, with the word for why.
fn in_batches<Q: Clone + Ord + Send + Sync, A: Send>(
    questions: &[Q],
    run: impl Fn(&[Q]) -> Result<Vec<A>> + Sync,
) -> (BTreeMap<Q, A>, BTreeMap<Q, &'static str>) {
    let batches: Vec<&[Q]> = questions.chunks(BATCH).collect();
    let results = par_map(&batches, |batch| run(batch).map_err(|err| reason(&err)));
    let (mut answers, mut failed) = (BTreeMap::new(), BTreeMap::new());
    for (batch, result) in batches.into_iter().zip(results) {
        match result {
            Ok(found) => answers.extend(batch.iter().cloned().zip(found)),
            Err(word) => failed.extend(batch.iter().cloned().map(|question| (question, word))),
        }
    }
    (answers, failed)
}

fn merge(sandbox: &Sandbox, questions: &[(Question, String)]) -> Result<Vec<Option<String>>> {
    let lines: String = questions.iter().map(|(question, trunk)| question.line(trunk)).collect();
    let out = sandbox.git_text(
        &["merge-tree", "--write-tree", "--stdin", "--no-messages", "--allow-unrelated-histories"],
        Some(lines),
    )?;
    history::parse_merges(&out, questions.len())
}

/// Answers every one of `questions` against the trunk's `tips`.
pub(super) fn answer(
    sandbox: &Sandbox,
    history: &History,
    tips: &[Tip],
    questions: BTreeSet<Question>,
) -> Result<Answers> {
    let mut answers = Answers::default();
    let mut joins = Vec::new();
    let mut onto = Vec::new();
    for question in questions {
        match &question {
            Question::Join { .. } => joins.push((question, String::new())),
            Question::Onto { base, theirs } => {
                let trees = history.tree_of(base).zip(history.tree_of(theirs)).context("a commit without a tree")?;
                onto.push((question, (trees.0.to_string(), trees.1.to_string())));
            }
        }
    }
    let pairs: BTreeSet<&(String, String)> = onto.iter().map(|(_, pair)| pair).collect();
    let lines: String = pairs.iter().map(|(from, to)| format!("{from} {to}\n")).collect();
    let args = ["diff-tree", "--stdin", "-r", "-z", "--no-renames", "--no-abbrev"];
    let diffs = parse_diffs(&sandbox.git_bytes(&args, Some(lines))?)?;
    let trunks: Vec<_> = tips.iter().map(|tip| files(sandbox, &tip.commit)).collect::<Result<_>>()?;

    let mut disputed = Vec::new();
    let mut merges = Vec::new();
    for (question, pair) in onto {
        let changes = diffs.get(&pair).context("git diff-tree left out a pair of trees")?;
        let verdicts: Vec<_> = trunks.iter().map(|trunk| compare(changes, trunk)).collect();
        if verdicts.contains(&Verdict::Holds) {
            answers.held.insert(question);
            continue;
        }
        for (tip, verdict) in tips.iter().zip(verdicts) {
            if let Verdict::Merge(files) = verdict {
                disputed.push((question.clone(), tip.commit.clone(), files));
            }
        }
    }

    let objects: BTreeSet<&[u8]> = disputed
        .iter()
        .flat_map(|(_, _, files)| files)
        .flat_map(|file| file.before.iter().chain([&file.after, &file.trunk]))
        .map(Vec::as_slice)
        .collect();
    let contents = sandbox.objects(objects.into_iter())?;
    // What cannot be looked up is left for the merge.
    let text = |object: &[u8]| contents.get(object).map(Vec::as_slice);
    merges.extend(
        disputed
            .iter()
            .filter(|(_, _, files)| {
                files.iter().all(|file| {
                    let before = file.before.as_deref().map_or(Some(&[][..]), text);
                    match (before, text(&file.after), text(&file.trunk)) {
                        (Some(before), Some(after), Some(trunk)) => may_hold(before, after, trunk),
                        _ => true,
                    }
                })
            })
            .map(|(question, tip, _)| (question.clone(), tip.clone())),
    );
    merges.extend(joins);
    let (merged, failed) = in_batches(&merges, |batch| merge(sandbox, batch));
    for ((question, trunk), tree) in merged {
        match tips.iter().find(|tip| tip.commit == trunk) {
            Some(tip) => {
                if tree.as_ref() == Some(&tip.tree) {
                    answers.held.insert(question);
                }
            }
            None => {
                answers.joins.insert(question, tree);
            }
        }
    }
    for ((question, _), word) in failed {
        if !answers.held.contains(&question) {
            answers.unanswered.insert(question, word);
        }
    }
    Ok(answers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unmerged::unknown::Unknown;

    #[test]
    fn a_line_the_trunk_has_nowhere_settles_it_without_a_merge() {
        assert!(may_hold(b"a\nb\n", b"a\nB\n", b"z\nB\n"));
        assert!(!may_hold(b"a\nb\n", b"a\nB\n", b"a\nc\n"));
        assert!(may_hold(b"a\nb\n", b"a\n", b"c\n"), "a removal is the merge's to judge");
    }

    #[test]
    fn a_batch_that_fails_leaves_only_its_own_questions_unanswered() {
        let questions: Vec<usize> = (0..BATCH * 3).collect();
        let (answers, failed) = in_batches(&questions, |batch| {
            if batch.contains(&BATCH) {
                return Err(Unknown("timeout").into());
            }
            Ok(batch.to_vec())
        });
        assert_eq!(answers.len(), BATCH * 2);
        assert_eq!(failed.keys().copied().collect::<Vec<_>>(), (BATCH..BATCH * 2).collect::<Vec<_>>());
        assert!(failed.values().all(|word| *word == "timeout"));
    }

    fn file(path: &str, object: &str) -> (Vec<u8>, (Vec<u8>, Vec<u8>)) {
        (path.into(), (b"100644".to_vec(), object.into()))
    }

    #[test]
    fn a_file_the_trunk_left_alone_settles_it_without_a_merge() {
        let side = |object: &str| entry(b"100644", object.as_bytes());
        let changes = [
            Change { path: b"a".to_vec(), before: side("1"), after: side("2") },
            Change { path: b"b".to_vec(), before: None, after: side("3") },
        ];
        let trunk = |files: &[(Vec<u8>, Object)]| files.iter().cloned().collect();
        assert_eq!(compare(&changes, &trunk(&[file("a", "2"), file("b", "3")])), Verdict::Holds);
        assert!(matches!(compare(&changes, &trunk(&[file("a", "9"), file("b", "3")])), Verdict::Merge(_)));
        assert_eq!(compare(&changes, &trunk(&[file("a", "9")])), Verdict::Lacks);
    }
}

#[cfg(test)]
mod proptests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #[test]
        fn a_file_the_trunk_has_as_the_change_left_it_may_be_held(before in ".{0,80}", after in ".{0,80}") {
            prop_assert!(may_hold(before.as_bytes(), after.as_bytes(), after.as_bytes()));
        }

        #[test]
        fn any_diff_output_is_read_or_refused(out in proptest::collection::vec(any::<u8>(), 0..200)) {
            let _ = parse_diffs(&out);
        }
    }
}
