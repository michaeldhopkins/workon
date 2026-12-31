//! One repository's commits above the trunk, and what was found out about them.

use std::collections::{BTreeSet, HashMap, HashSet};

use anyhow::{Context, Result};

use super::folder::Folder;
use super::history::{self, is_commit_id, Answers, History};
use super::judge::{self, Tip};
use super::project::Project;
use super::reader::Sandbox;

pub(super) struct Judged {
    pub(super) history: History,
    pub(super) answers: Answers,
    /// Commits a folder names that the repository no longer has.
    pub(super) missing: HashSet<String>,
    /// The jj change id of each commit that records one: what stays the same when jj
    /// rewrites a commit.
    pub(super) changes: HashMap<String, String>,
}

/// The names among `ids` that the repository has no commit for.
fn missing(sandbox: &Sandbox, ids: &BTreeSet<&String>) -> Result<HashSet<String>> {
    let lines: String = ids.iter().map(|id| format!("{id}\n")).collect();
    let out = sandbox.git_text(&["cat-file", "--batch-check=%(objectname) %(objecttype)"], Some(lines))?;
    let gone = out.lines().filter(|line| !line.ends_with(" commit"));
    Ok(gone.filter_map(|line| line.split(' ').next()).map(String::from).collect())
}

/// The jj change id each commit among `objects` records.
pub(super) fn changes_of(objects: HashMap<Vec<u8>, Vec<u8>>) -> HashMap<String, String> {
    let change = |body: Vec<u8>| {
        let mut headers = body.split(|byte| *byte == b'\n').take_while(|line| !line.is_empty());
        headers.find_map(|line| line.strip_prefix(b"change-id ")).map(|c| String::from_utf8_lossy(c).into_owned())
    };
    let named = objects.into_iter().filter_map(|(id, body)| Some((String::from_utf8(id).ok()?, change(body)?)));
    named.collect()
}

fn independent(sandbox: &Sandbox, commits: &BTreeSet<String>) -> Result<Vec<Tip>> {
    let mut args = vec!["merge-base", "--independent"];
    args.extend(commits.iter().map(String::as_str));
    let tips = sandbox.git_text(&args, None)?;
    let lines: String = tips.lines().map(|id| format!("{id}\n")).collect();
    let out = sandbox.git_text(&["log", "--no-walk", "--stdin", "--format=%H %T"], Some(lines))?;
    out.lines()
        .map(|line| {
            let (commit, tree) = line.split_once(' ').filter(|(c, _)| is_commit_id(c)).context("an unreadable tip")?;
            Ok(Tip { commit: commit.to_string(), tree: tree.to_string() })
        })
        .collect()
}

/// A few git calls and the merges, however many folders.
pub(super) fn judge<'a>(project: &'a Project, folders: impl Iterator<Item = &'a Folder> + Clone) -> Result<Judged> {
    let sandbox = Sandbox::new(&project.common.join("objects"), None, None)?;
    let tips = independent(&sandbox, &project.trunks)?;
    let starts: BTreeSet<&String> = folders.clone().flat_map(Folder::starts).chain(&project.visible).collect();
    let missing = missing(&sandbox, &starts)?;

    let revisions: String = starts
        .iter()
        .filter(|id| !missing.contains(id.as_str()))
        .map(|id| format!("{id}\n"))
        .chain(tips.iter().map(|tip| format!("^{}\n", tip.commit)))
        .collect();
    let log = sandbox.git_text(&["log", "--stdin", "--boundary", history::LOG_FORMAT], Some(revisions))?;
    let history = history::parse_log(&log)?;

    let known = folders.clone().flat_map(Folder::known).cloned();
    let ids: BTreeSet<String> = known.chain(history.commits.keys().cloned()).collect();
    let changes = changes_of(sandbox.objects(ids.iter().map(String::as_bytes))?);

    let answers = {
        let mine: BTreeSet<&str> = folders.flat_map(|folder| folder.mine(&history, &changes)).collect();
        let questions = history.questions(&mine).collect();
        judge::answer(&sandbox, &history, &tips, questions)?
    };
    Ok(Judged { history, answers, missing, changes })
}
