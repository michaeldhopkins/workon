//! The commits above the trunk, and which of them the trunk already holds. No program is
//! run here: it reads what `git log` and `git merge-tree` printed, and what `judge` made
//! of them.
//!
//! A commit is on the trunk when merging it in changes nothing. A commit that cannot be
//! shown to be is not.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{bail, Context, Result};

/// The tree of a commit with no files.
pub(super) const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// `%m %H %T %P %B`, each field ended by a NUL.
pub(super) const LOG_FORMAT: &str = "--format=%m%x00%H%x00%T%x00%P%x00%B%x00";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Commit {
    pub(super) tree: String,
    pub(super) parents: Vec<String>,
    pub(super) described: bool,
}

/// `commits` are those above the trunk; `edge` maps each parent just outside them to its tree.
#[derive(Debug, Default)]
pub(super) struct History {
    pub(super) commits: BTreeMap<String, Commit>,
    pub(super) edge: BTreeMap<String, String>,
}

/// One thing to find out.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Question {
    /// Whether what `theirs` changed since `base` changes anything on the trunk.
    Onto { base: String, theirs: String },
    /// The plain merge of two parents, to see whether a merge commit added anything.
    Join { ours: String, theirs: String },
}

impl Question {
    /// The line `git merge-tree --stdin` reads.
    pub(super) fn line(&self, trunk: &str) -> String {
        match self {
            Self::Onto { base, theirs } => format!("{base} -- {trunk} {theirs}\n"),
            Self::Join { ours, theirs } => format!("{ours} {theirs}\n"),
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct Answers {
    /// The `Onto` questions whose change the trunk already holds.
    pub(super) held: BTreeSet<Question>,
    /// The tree each `Join` merged to, `None` when it conflicted.
    pub(super) joins: BTreeMap<Question, Option<String>>,
    /// Those no program could answer, with the word for why.
    pub(super) unanswered: BTreeMap<Question, &'static str>,
}

pub(super) fn is_commit_id(text: &str) -> bool {
    text.len() == 40 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(super) fn parse_log(out: &str) -> Result<History> {
    let mut history = History::default();
    let mut fields = out.split('\0');
    loop {
        let mark = fields.next().unwrap_or("").trim_start_matches('\n');
        if mark.is_empty() {
            return Ok(history);
        }
        let (Some(id), Some(tree), Some(parents), Some(message)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            bail!("git log stopped in the middle of a commit");
        };
        if !is_commit_id(id) || !is_commit_id(tree) {
            bail!("git log printed something that is not a commit");
        }
        if mark == "-" {
            history.edge.insert(id.into(), tree.into());
            continue;
        }
        let commit = Commit {
            tree: tree.into(),
            parents: parents.split_whitespace().map(String::from).collect(),
            described: !message.trim().is_empty(),
        };
        history.commits.insert(id.into(), commit);
    }
}

/// `git merge-tree --write-tree --stdin`: for each of `count` merges a status, the tree,
/// any conflict records, and an empty field. The tree is `None` when it conflicted.
pub(super) fn parse_merges(out: &str, count: usize) -> Result<Vec<Option<String>>> {
    let mut fields = out.split('\0');
    let mut trees = Vec::new();
    for _ in 0..count {
        let status = fields.next().context("git merge-tree answered too few merges")?;
        let tree = fields.next().context("git merge-tree left out a tree")?;
        if !matches!(status, "0" | "1") || !is_commit_id(tree) {
            bail!("git merge-tree printed something that is not a merge");
        }
        while !fields.next().context("git merge-tree stopped in the middle of a merge")?.is_empty() {}
        trees.push((status == "1").then(|| tree.to_string()));
    }
    Ok(trees)
}

impl History {
    pub(super) fn tree_of(&self, id: &str) -> Option<&str> {
        self.commits.get(id).map(|c| c.tree.as_str()).or_else(|| self.edge.get(id).map(String::as_str))
    }

    /// The commits above the trunk that `heads` stand on, themselves included.
    pub(super) fn under<'a>(&'a self, heads: &[String]) -> BTreeSet<&'a str> {
        let mut seen = BTreeSet::new();
        let mut next: Vec<&str> = heads.iter().map(String::as_str).collect();
        while let Some(id) = next.pop() {
            if let Some((key, commit)) = self.commits.get_key_value(id)
                && seen.insert(key.as_str())
            {
                next.extend(commit.parents.iter().map(String::as_str));
            }
        }
        seen
    }

    /// Where the unbroken line of single parents under `id` leaves the commits above the
    /// trunk. A merge in the line has no such place.
    fn line_base(&self, id: &str) -> Option<&str> {
        let mut commit = self.commits.get(id)?;
        for _ in 0..=self.commits.len() {
            let [parent] = commit.parents.as_slice() else { return None };
            match self.commits.get(parent) {
                Some(below) => commit = below,
                None => return Some(parent),
            }
        }
        None
    }

    /// "Everything from the trunk up to `id`", asked when that is more than `id` alone and
    /// does not add up to no change.
    fn line_question(&self, id: &str) -> Option<Question> {
        let commit = self.commits.get(id)?;
        let base = self.line_base(id)?;
        let alone = commit.parents.first().is_some_and(|parent| parent == base);
        (!alone && self.tree_of(base) != Some(commit.tree.as_str()))
            .then(|| Question::Onto { base: base.into(), theirs: id.into() })
    }

    fn own_question(&self, id: &str) -> Option<Question> {
        match self.commits.get(id)?.parents.as_slice() {
            [base] => Some(Question::Onto { base: base.clone(), theirs: id.into() }),
            [ours, theirs] => Some(Question::Join { ours: ours.clone(), theirs: theirs.clone() }),
            _ => None,
        }
    }

    /// What has to be found out to judge `ids`.
    pub(super) fn questions<'a>(&'a self, ids: &'a BTreeSet<&str>) -> impl Iterator<Item = Question> + 'a {
        ids.iter().flat_map(|id| [self.own_question(id), self.line_question(id)]).flatten()
    }

    /// The word for why, when a question about one of `ids` went unanswered.
    pub(super) fn unanswered(&self, ids: &BTreeSet<&str>, answers: &Answers) -> Option<&'static str> {
        self.questions(ids).find_map(|question| answers.unanswered.get(&question).copied())
    }

    fn is_empty_commit(&self, id: &str, commit: &Commit, answers: &Answers) -> bool {
        let same = |tree: Option<&str>| tree == Some(commit.tree.as_str());
        match commit.parents.as_slice() {
            [] => commit.tree == EMPTY_TREE,
            [parent] => same(self.tree_of(parent)),
            [_, _] => self.own_question(id).is_some_and(|q| same(answers.joins.get(&q).and_then(Option::as_deref))),
            _ => false,
        }
    }

    /// The commits under `heads` that hold something the trunk does not.
    ///
    /// A squash is read only along these heads' own lines: a commit on another folder's
    /// line may have removed this one's work before being merged.
    pub(super) fn not_on_trunk<'a>(&'a self, mine: BTreeSet<&'a str>, answers: &Answers) -> BTreeSet<&'a str> {
        let changes_nothing = |q: Option<Question>| q.is_some_and(|q| answers.held.contains(&q));
        let squashed: BTreeSet<&str> = mine
            .iter()
            .filter(|id| changes_nothing(self.line_question(id)))
            .flat_map(|id| self.under(&[(*id).to_string()]))
            .collect();
        mine.into_iter()
            .filter(|id| !squashed.contains(id))
            .filter(|id| {
                let Some(commit) = self.commits.get(*id) else { return true };
                let on_trunk = commit.parents.len() == 1 && changes_nothing(self.own_question(id));
                !on_trunk && !self.is_empty_commit(id, commit, answers)
            })
            .collect()
    }
}

#[cfg(test)]
mod proptests {
    use proptest::prelude::*;

    use super::*;

    fn id(n: usize) -> String {
        format!("{n:040x}")
    }

    /// A straight line of commits on a trunk commit, each with a tree of its own or its
    /// parent's (an empty commit).
    fn line(changes: &[bool]) -> (History, Vec<String>) {
        let mut history = History::default();
        history.edge.insert(id(0), id(1000));
        let (mut parent, mut tree) = (id(0), id(1000));
        for (i, changes) in changes.iter().enumerate() {
            if *changes {
                tree = id(1001 + i);
            }
            let commit = Commit { tree: tree.clone(), parents: vec![parent], described: false };
            parent = id(i + 1);
            history.commits.insert(parent.clone(), commit);
        }
        (history, vec![parent])
    }

    proptest! {
        /// With nothing shown to be held, every commit that changed a file counts.
        #[test]
        fn a_commit_counts_unless_something_shows_it_need_not(changes in proptest::collection::vec(any::<bool>(), 0..20)) {
            let (history, heads) = line(&changes);
            let count = history.not_on_trunk(history.under(&heads), &Answers::default()).len();
            prop_assert_eq!(count, changes.iter().filter(|c| **c).count());
        }

        #[test]
        fn what_the_trunk_holds_is_not_counted(changes in proptest::collection::vec(any::<bool>(), 0..20)) {
            let (history, heads) = line(&changes);
            let mine = history.under(&heads);
            let held = history.questions(&mine).collect();
            let answers = Answers { held, ..Answers::default() };
            prop_assert!(history.not_on_trunk(mine.clone(), &answers).is_empty());
        }

        #[test]
        fn output_that_is_not_the_expected_shape_is_refused_never_read_as_nothing(text in ".{0,200}") {
            if let Ok(history) = parse_log(&text) {
                prop_assert!(history.commits.is_empty() || text.contains('\0'));
            }
            prop_assert!(parse_merges(&text, 1).is_err() || text.starts_with(['0', '1']));
        }
    }
}
