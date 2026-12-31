//! What `list` costs: a fixed number of jj calls per repository, a fixed number of git calls
//! per folder counted, and none for a folder that is not.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{jj_in, Folder};

struct Listing {
    rows: Vec<Value>,
    jj: usize,
    git: Vec<Vec<String>>,
}

impl Listing {
    fn of(f: &Folder, args: &[&str]) -> Self {
        let world = &f.repo.world;
        let (jj, git) = (world.stubs.calls("jj").len(), world.stubs.calls("git").len());
        let out = world.workon(&f.repo.proj).args(["list", "--json"]).args(args).assert().success();
        Self {
            rows: serde_json::from_slice(&out.get_output().stdout).expect("a json array"),
            jj: world.stubs.calls("jj").len() - jj,
            git: world.stubs.calls("git").split_off(git).into_iter().map(|call| call.args).collect(),
        }
    }

    fn ran(&self, command: &str) -> usize {
        self.git.iter().filter(|args| args.iter().any(|arg| arg == command)).count()
    }

    /// Each folder's number, or the word for why it has none, in the order of their ids.
    fn counts(&self) -> Vec<(&str, String)> {
        let mut counts: Vec<_> = self
            .rows
            .iter()
            .map(|row| {
                let count = row["unmerged_unknown"].as_str().map_or_else(|| row["unmerged"].to_string(), String::from);
                (row["ws_id"].as_str().expect("an id"), count)
            })
            .collect();
        counts.sort();
        counts
    }
}

/// Another folder of `f`'s repository, with a new file in it.
fn another(f: &Folder, name: &str) -> PathBuf {
    let dir = f.repo.world.worktrees().join(format!("proj-{name}"));
    let path = dir.to_str().expect("utf-8");
    let add = ["workspace", "add", "--config", "git.colocate=false", path, "--name", name, "-r", "main"];
    jj_in(&f.repo.world, &f.repo.proj, &add);
    std::fs::write(dir.join("new.txt"), name).expect("a new file");
    dir
}

fn words(counts: &[(&str, &str)]) -> Vec<(String, String)> {
    counts.iter().map(|(id, count)| ((*id).to_string(), (*count).to_string())).collect()
}

fn owned(listing: &Listing) -> Vec<(String, String)> {
    listing.counts().into_iter().map(|(id, count)| (id.to_string(), count)).collect()
}

#[test]
fn a_listing_without_counts_runs_no_git_and_the_same_jj_however_many_folders() {
    let Some(f) = Folder::new() else { return };
    let one = Listing::of(&f, &["--no-count"]);
    for name in ["ws-two", "ws-three", "ws-four"] {
        another(&f, name);
    }
    let four = Listing::of(&f, &["--no-count"]);
    assert_eq!(four.jj, one.jj, "jj is asked once per repository");
    assert!(four.jj <= 3, "{}", four.jj);
    assert!(four.git.is_empty(), "{:?}", four.git);
    assert_eq!(
        owned(&four),
        words(&[
            ("ws-four", "not-counted"),
            ("ws-one", "not-counted"),
            ("ws-three", "not-counted"),
            ("ws-two", "not-counted")
        ])
    );
    assert!(four.rows.iter().all(|row| row["unmerged"].is_null()), "never 0");
}

#[test]
fn a_counted_listing_asks_jj_per_repository_and_git_twice_per_folder() {
    let Some(f) = Folder::new() else { return };
    another(&f, "ws-two");
    let two = Listing::of(&f, &[]);
    for name in ["ws-three", "ws-four"] {
        another(&f, name);
    }
    let four = Listing::of(&f, &[]);
    assert_eq!(four.jj, two.jj, "no jj call is made for a folder");
    assert!(four.git.len() <= two.git.len() + 2 * 3, "{} then {}", two.git.len(), four.git.len());
    assert_eq!(four.ran("status"), 4);
}

#[test]
fn only_the_folders_named_are_counted_by_id_or_directory() {
    let Some(f) = Folder::new() else { return };
    let two = another(&f, "ws-two");
    another(&f, "ws-three");
    for named in ["ws-two", two.to_str().expect("utf-8")] {
        let listing = Listing::of(&f, &["--count", named]);
        assert_eq!(listing.ran("status"), 1, "{named}: {:?}", listing.git);
        let expected = words(&[("ws-one", "not-counted"), ("ws-three", "not-counted"), ("ws-two", "1")]);
        assert_eq!(owned(&listing), expected, "{named}");
    }
    let both = Listing::of(&f, &["--count", "ws-one", "--count", "ws-three"]);
    assert_eq!(owned(&both), words(&[("ws-one", "0"), ("ws-three", "1"), ("ws-two", "not-counted")]));
    let all = Listing::of(&f, &[]);
    assert_eq!(owned(&all), words(&[("ws-one", "0"), ("ws-three", "1"), ("ws-two", "1")]));
}

#[test]
fn choosing_what_is_counted_needs_json_and_one_choice() {
    let Some(f) = Folder::new() else { return };
    let list = |args: &[&str]| f.repo.world.workon(Path::new(&f.repo.proj)).arg("list").args(args).assert();
    list(&["--no-count"]).code(2);
    list(&["--count", "ws-one"]).code(2);
    list(&["--json", "--no-count", "--count", "ws-one"]).code(2);
}
