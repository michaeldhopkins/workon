//! Which gitignored files removing a folder would lose. [`lost`] is the one answer to that,
//! and an ignored file is left out of it only if
//!
//! 1. it holds what the project's own copy holds now, and that copy is a real file outside
//!    the folder;
//! 2. workon's setup made it and it is unchanged since;
//! 3. it is in a directory its tool shows it rebuilds ([`crate::remade`]); or
//! 4. the project names it in a committed file ([`crate::disposable`]).
//!
//! Anything that cannot be read, or has gone since it was listed, is work or an error.

use std::collections::{BTreeMap, HashMap};
use std::fs::{File, FileType, Metadata};
use std::io::{Error, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::RwLock;

use crate::disposable::Disposable;
use crate::generated::{WorkspaceMeta, WORKON_JSON};
use crate::parallel::par_map_on;
use crate::remade;

/// How many of the lost files a caller asks for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wanted {
    /// Enough to know that there is work.
    First,
    All,
}

/// What there is to ask about a folder's files beyond the folder itself.
#[derive(Clone, Copy)]
pub(crate) enum Known<'a> {
    /// Nothing: its repository is gone, or it is a repository inside a folder. Only rule 3.
    Nothing,
    Repository {
        project: &'a Path,
        disposable: &'a Disposable,
    },
}

/// A larger file is not compared or recorded, so it is work.
const LARGEST: u64 = 256 * 1024 * 1024;

fn read_whole(path: &Path) -> Option<Vec<u8>> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    (meta.is_file() && meta.len() <= LARGEST).then(|| std::fs::read(path).ok()).flatten()
}

fn hash_of(path: &Path) -> Option<String> {
    read_whole(path).map(|bytes| crate::trust::sha256_hex(&bytes))
}

/// How much of each file [`same_bytes`] holds at a time.
const CHUNK: usize = 64 * 1024;

fn same_bytes(one: &Path, other: &Path) -> Result<bool, Error> {
    let (mut one, mut other) = (File::open(one)?, File::open(other)?);
    let (mut here, mut there) = (Vec::new(), Vec::new());
    loop {
        here.clear();
        there.clear();
        (&mut one).take(CHUNK as u64).read_to_end(&mut here)?;
        (&mut other).take(CHUNK as u64).read_to_end(&mut there)?;
        if here != there {
            return Ok(false);
        }
        if here.is_empty() {
            return Ok(true);
        }
    }
}

#[cfg(unix)]
fn is_within(path: &Path, folder: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let identity = |path: &Path| std::fs::metadata(path).ok().map(|meta| (meta.dev(), meta.ino()));
    let wanted = identity(folder);
    path.starts_with(folder) || path.ancestors().any(|above| identity(above) == wanted)
}

#[cfg(not(unix))]
fn is_within(path: &Path, folder: &Path) -> bool {
    path.starts_with(folder)
}

/// Where the project's `rel` really is, when that is outside the folder being asked about. A
/// project's link into the folder would be removed along with what it leads to.
struct Theirs<'a> {
    project: &'a Path,
    folder_real: PathBuf,
    /// What [`Theirs::above`] answered for each of the project's directories.
    above: RwLock<HashMap<String, Option<(PathBuf, bool)>>>,
}

impl Theirs<'_> {
    /// Where the project's directory `rel` really is, and whether that is in the folder.
    /// Kept: a directory holds many files, and resolving each one's path again costs more
    /// than looking at it.
    fn above(&self, rel: &str) -> Option<(PathBuf, bool)> {
        if let Some(known) = self.above.read().ok().and_then(|above| above.get(rel).cloned()) {
            return known;
        }
        let real = std::fs::canonicalize(self.project.join(rel)).ok();
        let answer = real.map(|real| {
            let inside = is_within(&real, &self.folder_real);
            (real, inside)
        });
        if let Ok(mut above) = self.above.write() {
            above.insert(rel.to_string(), answer.clone());
        }
        answer
    }

    fn real(&self, rel: &str) -> Option<(PathBuf, Metadata)> {
        let (dir, name) = rel.rsplit_once('/').unwrap_or(("", rel));
        let (above, inside) = self.above(dir)?;
        let at = above.join(name);
        let found = std::fs::symlink_metadata(&at).ok()?;
        if !found.is_symlink() {
            return (!inside).then_some((at, found));
        }
        let real = std::fs::canonicalize(&at).ok()?;
        let found = std::fs::symlink_metadata(&real).ok()?;
        (!is_within(&real, &self.folder_real)).then_some((real, found))
    }

    /// The project's `rel`, when both it and `path` are files of one size to compare.
    fn of_the_same_size(&self, path: &Path, rel: &str) -> Option<PathBuf> {
        let (theirs, found) = self.real(rel)?;
        let mine = std::fs::symlink_metadata(path).ok().filter(Metadata::is_file)?;
        (found.is_file() && mine.len() <= LARGEST && found.len() == mine.len()).then_some(theirs)
    }

    fn holds_the_same(&self, path: &Path, rel: &str) -> bool {
        self.of_the_same_size(path, rel).is_some_and(|theirs| same_bytes(path, &theirs).unwrap_or(false))
    }

    /// Whether an env file workon wrote holds, besides the lines workon sets, just what the
    /// project's copy holds now, or nothing when the project has none. workon merges into a
    /// copied file, so its hash alone would also vouch for what was copied.
    fn adds_only(&self, path: &Path, rel: &str, set: &BTreeMap<String, String>) -> bool {
        let others = |path: &Path| {
            let text = String::from_utf8(read_whole(path)?).ok()?;
            let is_set = |line: &str| line.split_once('=').is_some_and(|(key, _)| set.contains_key(key.trim()));
            Some(text.lines().filter(|line| !is_set(line)).map(String::from).collect::<Vec<_>>())
        };
        let theirs = match self.project.join(rel).symlink_metadata() {
            Err(err) if err.kind() == ErrorKind::NotFound => Some(Vec::new()),
            _ => self.real(rel).and_then(|(real, _)| others(&real)),
        };
        theirs.is_some() && others(path) == theirs
    }
}

/// Rules 1 and 2, and workon's own record of the folder.
fn excused(root: &Path, rel: &str, meta: &WorkspaceMeta, theirs: Option<&Theirs<'_>>) -> bool {
    if rel == WORKON_JSON {
        return crate::generated::is_unmodified(root, rel);
    }
    let Some(theirs) = theirs else { return false };
    let path = root.join(rel);
    (crate::generated::is_unmodified(root, rel) && theirs.adds_only(&path, rel, &meta.env))
        || theirs.holds_the_same(&path, rel)
        || meta.made.get(rel).is_some_and(|hash| hash_of(&path).as_ref() == Some(hash))
}

/// Whether [`excused`] could say yes, told without reading `rel`.
fn may_be_excused(root: &Path, rel: &str, meta: &WorkspaceMeta, theirs: Option<&Theirs<'_>>) -> bool {
    rel == WORKON_JSON
        || theirs.is_some_and(|theirs| {
            crate::generated::FILES.contains(&rel)
                || meta.made.contains_key(rel)
                || theirs.of_the_same_size(&root.join(rel), rel).is_some()
        })
}

/// Comparing files waits on the disk far more than it computes, so it gets more threads
/// than there are cores. Each holds two files open and folders are read eight at a time, so
/// this also keeps a listing within the 256 open files a macOS process starts with.
const COMPARING: usize = 8;

/// Those of `files` that `is_lost` names; with `first`, at most one, and no more is asked
/// once it is found.
fn lost_among(files: &[String], first: bool, is_lost: impl Fn(&str) -> bool + Sync) -> Vec<String> {
    let enough = AtomicBool::new(false);
    let lost = par_map_on(files, COMPARING, |rel| {
        if enough.load(Ordering::Relaxed) {
            return false;
        }
        let lost = is_lost(rel);
        if lost && first {
            enough.store(true, Ordering::Relaxed);
        }
        lost
    });
    let found = files.iter().zip(lost).filter(|(_, lost)| *lost).map(|(rel, _)| rel.clone());
    found.take(if first { 1 } else { usize::MAX }).collect()
}

/// The files of `files` that removing `root` would lose. With [`Wanted::First`] sizes are
/// asked first, over every file: one that nothing could excuse ends it unread.
fn judged(
    root: &Path,
    files: &[String],
    meta: &WorkspaceMeta,
    theirs: Option<&Theirs<'_>>,
    wanted: Wanted,
) -> Vec<String> {
    let first = wanted == Wanted::First;
    if first {
        let unread = lost_among(files, first, |rel| !may_be_excused(root, rel, meta, theirs));
        if !unread.is_empty() {
            return unread;
        }
    }
    let mut found = lost_among(files, first, |rel| !excused(root, rel, meta, theirs));
    found.sort();
    found
}

/// The files under the entries `listed` (relative to `root`, a directory ending in `/` or
/// not) that removing `root` would lose. Links are not followed, and removing one loses
/// nothing behind it. A repository inside is judged on its own, by [`crate::nested`].
pub(crate) fn lost(root: &Path, listed: &[String], known: Known<'_>, wanted: Wanted) -> Result<Vec<String>, Error> {
    let meta = crate::generated::read_meta(root);
    let (theirs, disposable) = match known {
        Known::Nothing => (None, None),
        Known::Repository { project, disposable } => {
            let folder_real = std::fs::canonicalize(root)?;
            (Some(Theirs { project, folder_real, above: RwLock::default() }), Some(disposable))
        }
    };
    let mut marked: HashMap<String, bool> = HashMap::new();
    let mut is_marked = |rel: &str| *marked.entry(rel.to_string()).or_insert_with(|| remade::directory(root, rel));
    let mut files = Vec::new();
    // A listed entry is asked what it is; one found by reading its directory has said.
    let mut waiting: Vec<(String, Option<FileType>)> =
        listed.iter().map(|entry| (entry.trim_end_matches('/').to_string(), None)).collect();
    while let Some((rel, known_kind)) = waiting.pop() {
        let parts: Vec<&str> = rel.split('/').collect();
        if parts.iter().any(|part| matches!(*part, ".git" | ".jj"))
            || disposable.is_some_and(|names| names.covers(&rel))
            // git lists a single file inside such a directory when the pattern names the file.
            || (1..parts.len()).any(|end| is_marked(&parts[..end].join("/")))
        {
            continue;
        }
        let path = root.join(&rel);
        let kind = match known_kind {
            Some(kind) => kind,
            None => std::fs::symlink_metadata(&path)?.file_type(),
        };
        if kind.is_dir() {
            if is_marked(&rel)
                || path.join(".git").exists()
                || path.join(".jj").exists()
                || crate::nested::is_bare(&path)?
            {
                continue;
            }
            for entry in std::fs::read_dir(&path)? {
                let entry = entry?;
                let name = entry.file_name();
                let name = name.to_str().ok_or_else(|| Error::other("a file name is not utf-8"))?;
                waiting.push((format!("{rel}/{name}"), Some(entry.file_type()?)));
            }
        } else if kind.is_file() {
            files.push(rel);
        }
    }
    Ok(judged(root, &files, &meta, theirs.as_ref(), wanted))
}

/// What each of `files` holds, to know later whether anyone changed it.
pub(crate) fn hashes<'a>(root: &Path, files: impl Iterator<Item = &'a String>) -> BTreeMap<String, String> {
    files.filter_map(|rel| Some((rel.clone(), hash_of(&root.join(rel))?))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, contents: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    struct Two {
        folder: tempfile::TempDir,
        project: tempfile::TempDir,
    }

    impl Two {
        fn new() -> Self {
            Self { folder: tempfile::tempdir().unwrap(), project: tempfile::tempdir().unwrap() }
        }

        fn lost(&self, rel: &str) -> Vec<String> {
            let none = Disposable::default();
            let known = Known::Repository { project: self.project.path(), disposable: &none };
            lost(self.folder.path(), &[rel.to_string()], known, Wanted::All).unwrap()
        }
    }

    #[test]
    fn files_of_one_size_are_read_to_the_end_of_both() {
        let two = Two::new();
        let long = "a".repeat(3 * CHUNK + 7);
        let other = format!("{}b", &long[1..]);
        for name in ["same", "last"] {
            write(two.project.path(), &format!("many/{name}"), &long);
        }
        write(two.folder.path(), "many/same", &long);
        write(two.folder.path(), "many/last", &other);
        for number in 0..100 {
            let name = format!("many/{number}");
            write(two.project.path(), &name, &name);
            write(two.folder.path(), &name, &name);
        }
        assert_eq!(two.lost("many"), ["many/last"]);
        let none = Disposable::default();
        let known = Known::Repository { project: two.project.path(), disposable: &none };
        let first = || lost(two.folder.path(), &["many".to_string()], known, Wanted::First).unwrap();
        assert_eq!(first(), ["many/last"]);
        write(two.folder.path(), "many/last", &long);
        assert!(first().is_empty());
        write(two.folder.path(), "many/7", "longer than the copy");
        assert_eq!(first(), ["many/7"]);
    }

    #[test]
    fn what_setup_made_is_not_work_until_changed_and_never_without_a_repository() {
        let two = Two::new();
        write(two.folder.path(), "made", "by setup");
        let made = hashes(two.folder.path(), ["made".to_string()].iter());
        let meta = WorkspaceMeta { made, ..Default::default() };
        crate::generated::write_meta(two.folder.path(), &meta).unwrap();
        assert!(two.lost("made").is_empty());
        let gone = lost(two.folder.path(), &["made".to_string()], Known::Nothing, Wanted::All).unwrap();
        assert_eq!(gone, ["made"]);
        write(two.folder.path(), "made", "by hand");
        assert_eq!(two.lost("made"), ["made"]);
    }

    #[test]
    fn a_merged_env_file_is_not_work_only_while_the_projects_copy_holds_the_rest() {
        let two = Two::new();
        let name = crate::generated::ENV_TESTING;
        write(two.project.path(), name, "SECRET=old\nDATABASE_URL=theirs\n");
        let text = "SECRET=old\nDATABASE_URL=mine\n";
        write(two.folder.path(), name, text);
        let meta = WorkspaceMeta {
            env: BTreeMap::from([("DATABASE_URL".to_string(), "mine".to_string())]),
            generated_hashes: BTreeMap::from([(name.to_string(), crate::trust::sha256_hex(text.as_bytes()))]),
            ..Default::default()
        };
        crate::generated::write_meta(two.folder.path(), &meta).unwrap();
        assert!(two.lost(name).is_empty());
        write(two.project.path(), name, "SECRET=rotated\n");
        assert_eq!(two.lost(name), [name]);
        std::fs::remove_file(two.project.path().join(name)).unwrap();
        assert_eq!(two.lost(name), [name], "SECRET is only here");
    }

    #[test]
    fn a_huge_file_is_work_and_a_vanished_one_is_an_error() {
        let two = Two::new();
        for root in [two.folder.path(), two.project.path()] {
            std::fs::File::create(root.join("huge")).unwrap().set_len(LARGEST + 1).unwrap();
        }
        assert_eq!(two.lost("huge"), ["huge"]);
        assert!(lost(two.folder.path(), &["gone".to_string()], Known::Nothing, Wanted::All).is_err());
    }
}
