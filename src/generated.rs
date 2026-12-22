//! Files workon generates inside a workspace, and verification that their
//! on-disk content still matches what workon wrote.
//!
//! Every teardown check consults [`FILES`] through [`is_unmodified`]; a file
//! on that list is ignored only when its content matches what workon wrote,
//! so a user edit or user-created file with the same name is treated as user
//! work.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::provision::Resource;
use crate::trust::sha256_hex;

/// The per-workspace test DB env file. Workon writes it on setup and excludes
/// it from the VCS — it must never be tracked or auto-saved as a real change.
pub(crate) const ENV_TEST_LOCAL: &str = ".env.test.local";

/// Laravel's per-workspace test env file.
pub(crate) const ENV_TESTING: &str = ".env.testing";

/// Per-workspace provenance file, written by `provision` inside the worktree.
pub(crate) const WORKON_JSON: &str = ".workon.json";

/// The one list of files workon itself generates inside a workspace.
pub(crate) const FILES: &[&str] = &[ENV_TEST_LOCAL, ENV_TESTING, WORKON_JSON];

/// On-disk contents of `.workon.json`. Every field is written explicitly (as
/// `null` when absent) so the file is self-describing; missing fields on read
/// (an older or partial file) decode to `None`.
#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorkspaceMeta {
    #[serde(default)]
    pub base: Option<String>,
    #[serde(default)]
    pub config: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub resources: Vec<Resource>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Vars a provisioner asked to inject into the workspace session (not a
    /// file); merged with mise env on attach. See `provision::Setup::session_env`.
    #[serde(default)]
    pub session_env: BTreeMap<String, String>,
    /// Legacy single-DB field, read for back-compat and mapped to a
    /// `PostgresDb` resource on load; new files write `resources` instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_db: Option<String>,
    /// SHA-256 digests of generated env files written by workon in `ws_dir`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub generated_hashes: BTreeMap<String, String>,
    /// SHA-256 of the canonical pretty-printed JSON above (with `meta_sha256`
    /// omitted), used to tell an unmodified `.workon.json` apart from user edits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta_sha256: Option<String>,
}

/// Strict copy of [`WorkspaceMeta`] used only for integrity verification so
/// any unknown JSON key added by a user fails the unmodified check.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StrictMeta {
    #[serde(default)]
    base: Option<String>,
    #[serde(default)]
    config: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    resources: Vec<Resource>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    session_env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    created_db: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    generated_hashes: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    meta_sha256: Option<String>,
}

/// Serialize `meta` with its integrity digest `meta_sha256` computed over the
/// canonical pretty-printed JSON of all other fields.
pub(crate) fn seal_meta(meta: &WorkspaceMeta) -> Result<String> {
    let mut sealed = meta.clone();
    sealed.meta_sha256 = None;
    let canonical = serde_json::to_string_pretty(&sealed)?;
    sealed.meta_sha256 = Some(sha256_hex(canonical.as_bytes()));
    Ok(serde_json::to_string_pretty(&sealed)?)
}

/// Verify that `raw` is byte-for-byte what [`seal_meta`] wrote, returning the
/// recorded `generated_hashes` map on match.
pub(crate) fn verified_generated_hashes(raw: &[u8]) -> Option<BTreeMap<String, String>> {
    let mut strict: StrictMeta = serde_json::from_slice(raw).ok()?;
    let expected = strict.meta_sha256.take()?;
    let canonical = serde_json::to_string_pretty(&strict).ok()?;
    if sha256_hex(canonical.as_bytes()) != expected {
        return None;
    }
    strict.meta_sha256 = Some(expected);
    let reencoded = serde_json::to_string_pretty(&strict).ok()?;
    (reencoded.as_bytes() == raw).then_some(strict.generated_hashes)
}

/// Atomically write `.workon.json` into the worktree (temp file + rename, the
/// same recipe `claude_trust` uses) so a crash can't leave a torn file.
pub(crate) fn write_meta(ws_dir: &Path, meta: &WorkspaceMeta) -> Result<()> {
    let path = ws_dir.join(WORKON_JSON);
    let json = seal_meta(meta)?;
    let tmp = tempfile::NamedTempFile::new_in(ws_dir)?;
    std::fs::write(tmp.path(), json.as_bytes())?;
    tmp.persist(&path)?;
    Ok(())
}

/// Read `.workon.json` back. A missing file (older workspace, or none written)
/// or a malformed one decodes to all-`None` — teardown then skips save
/// detection rather than acting on bad provenance.
pub(crate) fn read_meta(ws_dir: &Path) -> WorkspaceMeta {
    let path = ws_dir.join(WORKON_JSON);
    let Ok(content) = std::fs::read_to_string(&path) else {
        return WorkspaceMeta::default();
    };
    serde_json::from_str(&content).unwrap_or_else(|e| {
        eprintln!("workon: ignoring malformed {}: {e}", path.display());
        WorkspaceMeta::default()
    })
}

fn read_regular_file(path: &Path) -> Option<Vec<u8>> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    std::fs::read(path).ok()
}

/// True only when `relpath` is in [`FILES`] and its regular file on disk in
/// `ws_dir` still matches byte-for-byte what workon generated.
pub(crate) fn is_unmodified(ws_dir: &Path, relpath: &str) -> bool {
    if !FILES.contains(&relpath) {
        return false;
    }
    let Some(raw) = read_regular_file(&ws_dir.join(relpath)) else {
        return false;
    };
    if relpath == WORKON_JSON {
        return verified_generated_hashes(&raw).is_some();
    }
    let Some(meta_raw) = read_regular_file(&ws_dir.join(WORKON_JSON)) else {
        return false;
    };
    let Some(hashes) = verified_generated_hashes(&meta_raw) else {
        return false;
    };
    hashes.get(relpath).is_some_and(|expected| sha256_hex(&raw) == *expected)
}

/// Classification of `.workon.json` on disk when `Workspace::base` is `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MetaPresence {
    /// No `.workon.json` directory entry exists in `ws_dir`.
    Absent,
    /// `.workon.json` parses as `WorkspaceMeta` with no `base` commit recorded.
    ValidWithoutBase,
    /// `.workon.json` exists on disk as a non-regular file, unreadable file, or
    /// malformed JSON (for example after manual edits).
    Unreadable(String),
}

/// Inspect `.workon.json` in `ws_dir` without modifying or discarding user data.
pub(crate) fn inspect_meta_entry(ws_dir: &Path) -> MetaPresence {
    let path = ws_dir.join(WORKON_JSON);
    let Ok(meta) = std::fs::symlink_metadata(&path) else {
        return MetaPresence::Absent;
    };
    if !meta.file_type().is_file() {
        return MetaPresence::Unreadable(format!("{WORKON_JSON} is not a regular file"));
    }
    let content = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) => return MetaPresence::Unreadable(err.to_string()),
    };
    match serde_json::from_str::<WorkspaceMeta>(&content) {
        Ok(_) => MetaPresence::ValidWithoutBase,
        Err(err) => MetaPresence::Unreadable(err.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn inspect_meta_entry_distinguishes_absent_valid_and_malformed() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(inspect_meta_entry(tmp.path()), MetaPresence::Absent);

        write_meta(tmp.path(), &WorkspaceMeta::default()).unwrap();
        assert_eq!(inspect_meta_entry(tmp.path()), MetaPresence::ValidWithoutBase);

        std::fs::write(tmp.path().join(WORKON_JSON), "{not json").unwrap();
        assert!(matches!(inspect_meta_entry(tmp.path()), MetaPresence::Unreadable(_)));
    }

    #[test]
    fn unmodified_checks_generated_files_by_content() {
        let tmp = tempfile::tempdir().unwrap();
        let env_body = "DATABASE_URL=postgres://localhost/test\n";
        std::fs::write(tmp.path().join(ENV_TESTING), env_body).unwrap();
        let mut hashes = BTreeMap::new();
        hashes.insert(ENV_TESTING.to_string(), sha256_hex(env_body.as_bytes()));
        let meta = WorkspaceMeta { base: Some("deadbeef".into()), generated_hashes: hashes, ..Default::default() };
        write_meta(tmp.path(), &meta).unwrap();

        assert!(is_unmodified(tmp.path(), WORKON_JSON));
        assert!(is_unmodified(tmp.path(), ENV_TESTING));
        assert!(!is_unmodified(tmp.path(), ENV_TEST_LOCAL), "unwritten generated file must not be ignored");
        assert!(!is_unmodified(tmp.path(), "notes.txt"));

        // Editing the env file turns it back into user work.
        std::fs::write(tmp.path().join(ENV_TESTING), format!("{env_body}USER=1\n")).unwrap();
        assert!(!is_unmodified(tmp.path(), ENV_TESTING));
        assert!(is_unmodified(tmp.path(), WORKON_JSON));

        // Editing .workon.json invalidates both .workon.json and env trust.
        std::fs::write(tmp.path().join(ENV_TESTING), env_body).unwrap();
        let meta_text = std::fs::read_to_string(tmp.path().join(WORKON_JSON)).unwrap();
        std::fs::write(tmp.path().join(WORKON_JSON), format!("{meta_text}\n")).unwrap();
        assert!(!is_unmodified(tmp.path(), WORKON_JSON));
        assert!(!is_unmodified(tmp.path(), ENV_TESTING));
    }

    #[cfg(unix)]
    #[test]
    fn symlink_to_generated_content_is_not_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("real.txt");
        std::fs::write(&target, "DATABASE_URL=x\n").unwrap();
        let mut hashes = BTreeMap::new();
        hashes.insert(ENV_TEST_LOCAL.to_string(), sha256_hex(b"DATABASE_URL=x\n"));
        write_meta(tmp.path(), &WorkspaceMeta { generated_hashes: hashes, ..Default::default() }).unwrap();
        std::os::unix::fs::symlink(&target, tmp.path().join(ENV_TEST_LOCAL)).unwrap();
        assert!(!is_unmodified(tmp.path(), ENV_TEST_LOCAL));
    }

    proptest! {
        #[test]
        fn sealed_meta_round_trips_and_rejects_any_edit(
            base in proptest::option::of("[0-9a-f]{8,40}"),
            name in proptest::option::of("[a-zA-Z0-9 _-]{1,20}"),
            key in "[A-Z_]{1,12}",
            val in "[a-zA-Z0-9:/._-]{1,24}",
            extra in "[^\n\"]{1,12}",
        ) {
            let mut env = BTreeMap::new();
            env.insert(key.clone(), val.clone());
            let mut hashes = BTreeMap::new();
            hashes.insert(ENV_TEST_LOCAL.to_string(), sha256_hex(val.as_bytes()));
            let meta = WorkspaceMeta {
                base,
                name,
                env,
                generated_hashes: hashes.clone(),
                ..Default::default()
            };
            let json = seal_meta(&meta).unwrap();
            prop_assert_eq!(verified_generated_hashes(json.as_bytes()), Some(hashes));
            // Trailing text or injected extra key breaks exact verification.
            prop_assert_eq!(verified_generated_hashes(format!("{json}\n").as_bytes()), None);
            let with_extra = json.replacen("{\n", &format!("{{\n  \"user_note\": \"{extra}\",\n"), 1);
            prop_assert_eq!(verified_generated_hashes(with_extra.as_bytes()), None);
        }
    }
}
