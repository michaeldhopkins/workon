//! One workspace removal, recorded so the same `destroy` can finish it.
//!
//! Inputs: the record, which only workon writes, beside the workspaces folder; the folder's
//! own files (their modification times); and the delete's error output, which is shown and
//! never parsed.
//!
//! The rule: a folder is deleted only after workon has moved it off its own path. A record
//! permits nothing about a folder still at that path, so a new file written there is never
//! covered by an earlier save. Anything unsure keeps the folder.
//!
//! States, and what makes each:
//! - recorded (`Removal::begin`): the folder is where it was; the next `destroy` starts over.
//! - moved (`Removal::move_aside`): under `.deleting`; the repository forgetting it, its
//!   databases and the delete remain. `Removal::restore` goes back if forgetting fails.
//! - gone (`Removal::delete`): the delete removes the folder, then the record.
//!
//! Whoever is working on a removal holds a lock on its record, which the delete shell
//! inherits, so "still running" is never guessed.

use std::fs::{File, TryLockError};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::discover;
use crate::predestroy::Gate;
use crate::provision::Resource;
use crate::teardown_words::{kept_footer, shell_word};
use crate::vcs::record::sanitize_single_line;
use crate::vcs::Vcs;

mod lookup;

pub(crate) use lookup::find;
pub use lookup::report_unfinished;

/// What a removal still has to do once the folder has moved.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub(crate) struct Plan {
    pub(crate) ws_id: String,
    pub(crate) name: Option<String>,
    pub(crate) project: PathBuf,
    /// The workspace's own path, canonical.
    pub(crate) folder: PathBuf,
    /// What [`Vcs::forget_target`] found while the folder was still there.
    pub(crate) forget: Option<String>,
    pub(crate) resources: Vec<Resource>,
    /// From before the folder's files were read, so one written while they were is newer.
    #[serde(default)]
    pub(crate) read_from: Option<Stamp>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
struct Record {
    #[serde(flatten)]
    plan: Plan,
    moved: PathBuf,
}

/// A recorded removal nobody has locked yet.
pub(crate) struct Pending {
    path: PathBuf,
    record: Record,
}

/// A removal this process holds the lock on.
pub(crate) struct Removal {
    path: PathBuf,
    record: Record,
    lock: File,
}

fn errors_path(record: &Path) -> PathBuf {
    record.with_extension("err")
}

/// Drop a record, and the records and deleting folders when nothing is left in them.
fn discard_files(record: &Path) {
    let _ = std::fs::remove_file(errors_path(record));
    let _ = std::fs::remove_file(record);
    if let Some(parent) = record.parent().and_then(Path::parent) {
        remove_folders_if_empty(parent);
    }
}

fn remove_folders_if_empty(parent: &Path) {
    let _ = std::fs::remove_dir(parent.join(discover::DELETING_DIR));
    let _ = std::fs::remove_dir(parent.join(discover::REMOVALS_DIR));
}

/// Make `folder` and run `then` in it, again if a finishing removal took the empty folder
/// away in between.
fn in_folder<T>(folder: &Path, mut then: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    let mut tries = 0;
    loop {
        let done = std::fs::create_dir_all(folder).and_then(|()| then());
        match done {
            Err(err) if err.kind() == ErrorKind::NotFound && tries < 20 => tries += 1,
            other => return other,
        }
    }
}

/// The record at `path`, unless it cannot be read or names a folder workon would not have.
fn read_record(parent: &Path, path: &Path) -> Option<Record> {
    let record: Record = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    (record.moved.parent() == Some(&parent.join(discover::DELETING_DIR))).then_some(record)
}

/// The records under `parent` that [`read_record`] refuses.
fn unreadable_under(parent: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(parent.join(discover::REMOVALS_DIR)) else {
        return Vec::new();
    };
    let paths = entries.flatten().map(|entry| entry.path());
    let records = paths.filter(|path| path.extension().is_some_and(|ext| ext == "json"));
    records.filter(|path| path.exists() && read_record(parent, path).is_none()).collect()
}

/// Every readable record in the records folder under `parent`.
fn records_under(parent: &Path) -> Vec<Pending> {
    let Ok(entries) = std::fs::read_dir(parent.join(discover::REMOVALS_DIR)) else {
        return Vec::new();
    };
    let mut found: Vec<Pending> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .filter_map(|path| {
            let record = read_record(parent, &path)?;
            Some(Pending { path, record })
        })
        .collect();
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found
}

/// `false` only when someone else is working on the record's removal.
fn is_idle(record: &Path) -> bool {
    File::open(record).is_ok_and(|file| file.try_lock().is_ok())
}

impl Removal {
    /// Record a removal of `plan.folder`, choosing where it will be moved.
    pub(crate) fn begin(plan: Plan) -> Result<Self> {
        let parent = plan.folder.parent().context("the workspace folder has no parent")?.to_path_buf();
        let name = plan.folder.file_name().context("the workspace folder has no name")?.to_string_lossy().into_owned();
        // An earlier run that stopped before moving the folder left a record that says nothing.
        for old in records_under(&parent) {
            if old.record.plan.folder == plan.folder && !old.record.moved.exists() && is_idle(&old.path) {
                discard_files(&old.path);
            }
        }
        let records = parent.join(discover::REMOVALS_DIR);
        let draft = records.join(format!("{name}.{}.draft", std::process::id()));
        for attempt in 0..100 {
            let free = if attempt == 0 { name.clone() } else { format!("{name}-{attempt}") };
            let path = records.join(format!("{free}.json"));
            let moved = parent.join(discover::DELETING_DIR).join(&free);
            if moved.symlink_metadata().is_ok() {
                continue;
            }
            let record = Record { plan: plan.clone(), moved };
            let body = serde_json::to_vec(&record)?;
            in_folder(&records, || std::fs::write(&draft, &body))
                .with_context(|| format!("cannot write {}", draft.display()))?;
            let lock = File::open(&draft)?;
            lock.lock()?;
            // A link, not a rename, so a record another removal holds is never replaced.
            let claimed = std::fs::hard_link(&draft, &path);
            let _ = std::fs::remove_file(&draft);
            match claimed {
                Ok(()) => return Ok(Self { path, record, lock }),
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
                Err(err) => return Err(err).with_context(|| format!("cannot write {}", path.display())),
            }
        }
        bail!("no free name for the removal of {} under {}", plan.folder.display(), records.display());
    }

    pub(crate) fn move_aside(&self) -> Result<()> {
        let Record { plan, moved } = &self.record;
        let deleting = moved.parent().context("the moved folder has no parent")?;
        in_folder(deleting, || std::fs::rename(&plan.folder, moved))
            .with_context(|| format!("cannot move {} to {}", plan.folder.display(), moved.display()))
    }

    /// Put the folder back and drop the record, so nothing remembers this attempt.
    pub(crate) fn restore(self) -> Result<()> {
        let Record { plan, moved } = &self.record;
        let back = if plan.folder.symlink_metadata().is_ok() {
            Err(std::io::Error::from(ErrorKind::AlreadyExists))
        } else {
            std::fs::rename(moved, &plan.folder)
        };
        if back.is_ok() {
            discard_files(&self.path);
        }
        back.with_context(|| format!("the files are now in {}", moved.display()))
    }

    pub(crate) fn discard(self) {
        discard_files(&self.path);
    }

    pub(crate) fn forget(&self, vcs: &dyn Vcs) -> Result<()> {
        let plan = &self.record.plan;
        plan.forget.as_deref().map_or(Ok(()), |target| vcs.forget_workspace(&plan.project, target))
    }

    /// [`Self::forget`] for a later run. A project that is no longer there has nothing to
    /// forget, and must not keep the folder for good.
    fn forget_if_project_remains(&self) -> Result<()> {
        let project = &self.record.plan.project;
        if project.exists() {
            self.forget(&*crate::vcs::detect(project)?)?;
        }
        Ok(())
    }

    pub(crate) fn drop_databases(&self) -> Vec<String> {
        self.record
            .plan
            .resources
            .iter()
            .map(|resource| {
                resource.teardown();
                resource.db_name().to_string()
            })
            .collect()
    }

    /// The first file or folder in the moved folder that changed after this removal was
    /// recorded. By change time where there is one: `mv` and `cp -p` keep the old
    /// modification time. Nothing is excused here, whatever it is called or where it is.
    pub(crate) fn written_since(&self) -> Result<Option<PathBuf>> {
        let recorded = match self.record.plan.read_from {
            Some(stamp) => stamp,
            None => changed_at(&std::fs::metadata(&self.path)?)?,
        };
        let moved = &self.record.moved;
        let mut folders = vec![moved.clone()];
        while let Some(folder) = folders.pop() {
            let entries = match std::fs::read_dir(&folder) {
                Ok(entries) => entries,
                Err(err) if err.kind() == ErrorKind::NotFound => continue,
                Err(err) => return Err(err).with_context(|| format!("cannot read {}", folder.display())),
            };
            for entry in entries {
                let path = entry?.path();
                let meta = path.symlink_metadata()?;
                let newer = changed_at(&meta)? > recorded;
                if meta.is_dir() {
                    // The repository's own bookkeeping is not the user's work.
                    if folder == *moved && (path.ends_with(".jj") || path.ends_with(".git")) {
                        continue;
                    }
                    if newer && arrived(&meta) {
                        return Ok(Some(path));
                    }
                    folders.push(path);
                } else if newer {
                    return Ok(Some(path));
                }
            }
        }
        Ok(None)
    }

    /// Delete the moved folder. With `wait`, a failure is returned; without, the delete runs
    /// on after workon exits and the next command reports a failure.
    pub(crate) fn delete(self, wait: bool) -> Result<()> {
        let errors = errors_path(&self.path);
        let moved = &self.record.moved;
        match crate::background::delete_dir(moved, &self.path, &errors, &self.lock, wait) {
            Ok(true) => Ok(()),
            Ok(false) => bail!("{}", failure_lines(&self.record, &error_line(&errors))),
            Err(err) => {
                std::fs::remove_dir_all(moved)
                    .with_context(|| format!("could not delete {}: {err}", moved.display()))?;
                discard_files(&self.path);
                Ok(())
            }
        }
    }
}

#[cfg(unix)]
pub(crate) type Stamp = (i64, i64);
#[cfg(not(unix))]
pub(crate) type Stamp = std::time::SystemTime;

/// Now, as the file system holding `folder` stamps a change. The process clock can run ahead
/// of it.
pub(crate) fn stamp(folder: &Path) -> Result<Stamp> {
    let beside = folder.parent().context("the workspace folder has no parent")?;
    let file =
        tempfile::NamedTempFile::new_in(beside).with_context(|| format!("cannot write in {}", beside.display()))?;
    Ok(changed_at(&file.as_file().metadata()?)?)
}

/// Whether a directory was itself moved or altered, as against only its entries: adding and
/// removing those sets both its times alike.
#[cfg(unix)]
fn arrived(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    (meta.mtime(), meta.mtime_nsec()) != (meta.ctime(), meta.ctime_nsec())
}

#[cfg(not(unix))]
fn arrived(_: &std::fs::Metadata) -> bool {
    false
}

#[cfg(unix)]
fn changed_at(meta: &std::fs::Metadata) -> std::io::Result<Stamp> {
    use std::os::unix::fs::MetadataExt;
    Ok((meta.ctime(), meta.ctime_nsec()))
}

#[cfg(not(unix))]
fn changed_at(meta: &std::fs::Metadata) -> std::io::Result<Stamp> {
    meta.modified()
}

impl Removal {
    /// Keep the moved folder, and its record, when something in it changed after the save.
    pub(crate) fn hold_newer(&self) -> Result<()> {
        let reason = match self.written_since() {
            Ok(None) => return Ok(()),
            Ok(Some(file)) => format!(
                "{} was written after workon saved this workspace, so it was kept.",
                sanitize_single_line(&file.display().to_string())
            ),
            Err(err) => format!(
                "cannot check for newer files, so the workspace was kept: {}",
                sanitize_single_line(&format!("{err:#}"))
            ),
        };
        bail!("{reason}\n{}", kept_footer(&self.record.moved, path_to(&self.record)))
    }
}

impl Pending {
    pub(crate) fn ws_id(&self) -> &str {
        &self.record.plan.ws_id
    }

    /// Take the lock, waiting for whoever has it. `None` when they finished the removal.
    pub(crate) fn lock(self) -> Result<Option<Removal>> {
        let Ok(lock) = File::open(&self.path) else {
            return Ok(None);
        };
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                crate::emit!("Waiting for the removal of {} to finish...", sanitize_single_line(self.ws_id()));
                lock.lock()?;
            }
            Err(TryLockError::Error(err)) => return Err(err.into()),
        }
        if !self.path.exists() && self.record.plan.folder.symlink_metadata().is_ok() {
            bail!("another removal of this workspace gave up, so it was kept; run destroy again");
        }
        Ok(self.path.exists().then_some(Removal { path: self.path, record: self.record, lock }))
    }
}

/// The path `destroy` takes to reach a removal: the workspace's own, unless something else
/// is there now.
fn path_to(record: &Record) -> &Path {
    let folder = &record.plan.folder;
    if folder.exists() {
        &record.moved
    } else {
        folder
    }
}

fn reference_to(record: &Record) -> String {
    shell_word(&path_to(record).display().to_string())
}

/// Carry a recorded removal through: the repository forgets the workspace, then its
/// databases and files go. Returns the databases dropped, or `None` if it had already
/// finished. Without `no_save`, a file written since the work was saved keeps the folder.
pub(crate) fn finish(pending: Pending, no_save: bool) -> Result<Option<Vec<String>>> {
    let Some(removal) = pending.lock()? else {
        return Ok(None);
    };
    let Record { plan, moved } = &removal.record;
    Gate::load()?.check(&plan.project, moved)?;
    if !no_save {
        removal.hold_newer()?;
    }
    crate::emit!("Finishing the removal of workspace {}...", sanitize_single_line(&plan.ws_id));
    removal.forget_if_project_remains()?;
    let dropped = removal.drop_databases();
    if !no_save {
        removal.hold_newer()?;
    }
    removal.delete(true)?;
    crate::emit!("Removed workspace directory");
    Ok(Some(dropped))
}

/// The longest error line shown.
const ERROR_CHARS: usize = 200;

fn error_line(errors: &Path) -> String {
    let mut head = [0; 4096];
    let read = File::open(errors).and_then(|mut file| file.read(&mut head)).unwrap_or(0);
    let text = String::from_utf8_lossy(&head[..read]);
    let line = text.lines().map(sanitize_single_line).find(|line| !line.trim().is_empty()).unwrap_or_default();
    line.chars().take(ERROR_CHARS).collect()
}

fn failure_lines(record: &Record, error: &str) -> String {
    format!(
        "could not delete {}: {error}\n  Fix that, then run: workon destroy {}",
        sanitize_single_line(&record.moved.display().to_string()),
        reference_to(record)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_written_after_the_save_stays_whatever_it_is_called() {
        for name in ["tmp/handoff.md", "build/plan.md", "target/x.pyc"] {
            let parent = tempfile::tempdir().unwrap();
            let folder = parent.path().join("ws");
            std::fs::create_dir_all(&folder).unwrap();
            let plan = Plan {
                ws_id: "ws".into(),
                name: None,
                project: parent.path().join("proj"),
                folder: folder.clone(),
                forget: None,
                resources: Vec::new(),
                read_from: None,
            };
            let removal = Removal::begin(plan).unwrap();
            removal.move_aside().unwrap();
            let written = removal.record.moved.join(name);
            std::thread::sleep(std::time::Duration::from_millis(20));
            std::fs::create_dir_all(written.parent().unwrap()).unwrap();
            std::fs::write(&written, "after").unwrap();
            assert_eq!(removal.written_since().unwrap(), Some(written), "{name}");
        }
    }
}

#[cfg(all(test, unix))]
mod reference_time {
    use super::*;

    /// A removal whose folder was read at the returned moment and changed by `after`.
    fn newer(after: impl Fn(&Path, &Path)) -> Option<PathBuf> {
        let parent = tempfile::tempdir().unwrap();
        let folder = parent.path().join("ws");
        let elsewhere = parent.path().join("elsewhere");
        std::fs::create_dir_all(folder.join("sub")).unwrap();
        std::fs::create_dir_all(elsewhere.join("in")).unwrap();
        std::fs::write(folder.join("sub/a"), "a").unwrap();
        std::fs::write(folder.join("sub/b"), "b").unwrap();
        std::fs::write(elsewhere.join("in/old"), "old").unwrap();
        let tick = std::time::Duration::from_millis(20);
        std::thread::sleep(tick);
        let read_from = Some(stamp(&folder).unwrap());
        std::thread::sleep(tick);
        after(&folder, &elsewhere);
        let plan = Plan {
            ws_id: "ws".into(),
            name: None,
            project: parent.path().join("proj"),
            folder: folder.clone(),
            forget: None,
            resources: Vec::new(),
            read_from,
        };
        let removal = Removal::begin(plan).unwrap();
        removal.move_aside().unwrap();
        let found = removal.written_since().unwrap();
        found.map(|path| path.strip_prefix(&removal.record.moved).unwrap().to_path_buf())
    }

    #[test]
    fn what_changed_while_the_folder_was_read_is_newer() {
        let edited = newer(|folder, _| std::fs::write(folder.join("sub/a"), "edited").unwrap());
        assert_eq!(edited, Some(PathBuf::from("sub/a")));
        let moved_in = newer(|folder, elsewhere| std::fs::rename(elsewhere.join("in"), folder.join("in")).unwrap());
        assert_eq!(moved_in, Some(PathBuf::from("in")));
    }

    #[test]
    fn a_directory_that_only_lost_a_file_is_not() {
        let taken = newer(|folder, elsewhere| {
            std::fs::rename(folder.join("sub/a"), elsewhere.join("a")).unwrap();
        });
        assert_eq!(taken, None);
    }
}
