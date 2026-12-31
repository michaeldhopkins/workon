//! The commits above the trunk, and which of them the trunk already holds. No program is
//! run here: it reads what `git log` and `git merge-tree` printed.
//!
//! A commit is on the trunk when merging it in changes nothing. A commit that cannot be
//! shown to be is not.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{bail, Context, Result};

/// The tree of a commit with no files.
pub(super) const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// `%m %H %T %P %B`, each field ended by a NUL.
pub(super) const LOG_FORMAT: &str = "--format=%m%x00%H%x00%T%x00%P%x00%B%x00";

/// Past this a repository is not read: the answer is `null`, not a slow listing.
const MAX_COMMITS: usize = 5_000;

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

/// One merge to try.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Question {
    /// What `theirs` changed since `base`, merged into the trunk.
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

/// The tree each question merged to, `None` when it conflicted.
pub(super) type Answers = BTreeMap<Question, Option<String>>;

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
        if history.commits.len() > MAX_COMMITS {
            bail!("more than {MAX_COMMITS} commits above the trunk");
        }
    }
}

/// `git merge-tree --write-tree --stdin`: for each merge a status, the tree, any conflict
/// records, and an empty field.
pub(super) fn parse_merges(out: &str, questions: &[Question]) -> Result<Answers> {
    let mut fields = out.split('\0');
    let mut answers = Answers::new();
    for question in questions {
        let status = fields.next().context("git merge-tree answered too few merges")?;
        let tree = fields.next().context("git merge-tree left out a tree")?;
        if !matches!(status, "0" | "1") || !is_commit_id(tree) {
            bail!("git merge-tree printed something that is not a merge");
        }
        while !fields.next().context("git merge-tree stopped in the middle of a merge")?.is_empty() {}
        answers.insert(question.clone(), (status == "1").then(|| tree.to_string()));
    }
    Ok(answers)
}

impl History {
    fn tree_of(&self, id: &str) -> Option<&str> {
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

    pub(super) fn questions(&self) -> Vec<Question> {
        let all = self.commits.keys().flat_map(|id| [self.own_question(id), self.line_question(id)]);
        all.flatten().collect::<BTreeSet<_>>().into_iter().collect()
    }

    fn is_empty_commit(&self, id: &str, commit: &Commit, answers: &Answers) -> bool {
        let same = |tree: Option<&str>| tree == Some(commit.tree.as_str());
        match commit.parents.as_slice() {
            [] => commit.tree == EMPTY_TREE,
            [parent] => same(self.tree_of(parent)),
            [_, _] => self.own_question(id).is_some_and(|q| same(answers.get(&q).and_then(Option::as_deref))),
            _ => false,
        }
    }

    /// The commits under `heads` that hold something the trunk does not.
    ///
    /// A squash is read only along these heads' own lines: a commit on another folder's
    /// line may have removed this one's work before being merged.
    pub(super) fn not_on_trunk<'a>(
        &'a self,
        heads: &[String],
        answers: &Answers,
        trunk_tree: &str,
    ) -> BTreeSet<&'a str> {
        let changes_nothing = |q: Option<Question>| {
            q.and_then(|q| answers.get(&q).cloned().flatten()).is_some_and(|tree| tree == trunk_tree)
        };
        let mine = self.under(heads);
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
        /// With no merge shown to change nothing, every commit that changed a file counts.
        #[test]
        fn a_commit_counts_unless_something_shows_it_need_not(changes in proptest::collection::vec(any::<bool>(), 0..20)) {
            let (history, heads) = line(&changes);
            let count = history.not_on_trunk(&heads, &Answers::new(), &id(9999)).len();
            prop_assert_eq!(count, changes.iter().filter(|c| **c).count());
            let conflicted: Answers = history.questions().into_iter().map(|q| (q, None)).collect();
            prop_assert_eq!(history.not_on_trunk(&heads, &conflicted, &id(9999)).len(), count);
        }

        #[test]
        fn what_merges_to_the_trunk_is_not_counted(changes in proptest::collection::vec(any::<bool>(), 0..20)) {
            let (history, heads) = line(&changes);
            let answers: Answers = history.questions().into_iter().map(|q| (q, Some(id(9999)))).collect();
            prop_assert!(history.not_on_trunk(&heads, &answers, &id(9999)).is_empty());
        }

        #[test]
        fn output_that_is_not_the_expected_shape_is_refused_never_read_as_nothing(text in ".{0,200}") {
            if let Ok(history) = parse_log(&text) {
                prop_assert!(history.commits.is_empty() || text.contains('\0'));
            }
            let asked = [Question::Join { ours: id(1), theirs: id(2) }];
            prop_assert!(parse_merges(&text, &asked).is_err() || text.starts_with(['0', '1']));
        }
    }
}
