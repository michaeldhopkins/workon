//! Files workon generates inside a workspace, and verification that their
//! on-disk content still matches what workon wrote.
//!
//! Every teardown check consults [`FILES`] through [`is_unmodified`]; a file
//! on that list is ignored only when its content matches what workon wrote,
//! so a user edit or user-created file with the same name is treated as user
//! work.

use std::collections::{BTreeMap, BTreeSet};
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
    /// Ignored files setup made, each with its hash. Never one that was copied in.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub made: BTreeMap<String, String>,
    #[serde(default)]
    pub base: Option<String>,
    #[serde(default)]
    pub config: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    /// Workspace identifier minted when workon created the workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ws_id: Option<String>,
    /// Canonical path where workon created the workspace under `~/.worktrees`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ws_dir: Option<String>,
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
    /// Short opaque labels recording what this workspace is for (`--for` / `workon for`).
    /// Omitted when empty so workspaces without labels write the same JSON shape older
    /// workon releases expect.
    #[serde(rename = "for", default, skip_serializing_if = "Vec::is_empty")]
    pub for_labels: Vec<String>,
    /// SHA-256 of the canonical pretty-printed JSON above (with `meta_sha256`
    /// omitted), used to tell an unmodified `.workon.json` apart from user edits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta_sha256: Option<String>,
}

impl WorkspaceMeta {
    /// External resources this workspace created (mapping legacy `created_db`
    /// to a Postgres database when `resources` is empty).
    pub(crate) fn resources_or_legacy(self) -> Vec<Resource> {
        if !self.resources.is_empty() {
            self.resources
        } else if let Some(name) = self.created_db {
            vec![Resource::PostgresDb { name }]
        } else {
            Vec::new()
        }
    }
}

/// Strict copy of [`WorkspaceMeta`] used only for integrity verification so
/// any unknown JSON key added by a user fails the unmodified check.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StrictMeta {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    made: BTreeMap<String, String>,
    #[serde(default)]
    base: Option<String>,
    #[serde(default)]
    config: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ws_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ws_dir: Option<String>,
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
    #[serde(rename = "for", default, skip_serializing_if = "Vec::is_empty")]
    for_labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    meta_sha256: Option<String>,
}

/// The record as workon 0.24 to 0.31 wrote it, before there was a digest: every one of these
/// fields, in this order, pretty-printed. `created_db` was never written by those releases.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct UndigestedMeta {
    base: Option<String>,
    config: Option<String>,
    name: Option<String>,
    resources: Vec<Resource>,
    env: BTreeMap<String, String>,
    session_env: BTreeMap<String, String>,
}

/// Whether writing `raw`'s values back as those releases did gives `raw` again. They wrote
/// their maps in no fixed order, so one with keys out of order is taken as edited.
fn is_undigested_original(raw: &[u8]) -> bool {
    let written = |meta: UndigestedMeta| serde_json::to_string_pretty(&meta).ok();
    serde_json::from_slice(raw).ok().and_then(written).is_some_and(|written| written.as_bytes() == raw)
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

/// Verify that `raw` is byte-for-byte what [`seal_meta`] wrote, or what an older release
/// wrote with no digest, returning the recorded `generated_hashes` map (none for the older).
pub(crate) fn verified_generated_hashes(raw: &[u8]) -> Option<BTreeMap<String, String>> {
    let mut strict: StrictMeta = serde_json::from_slice(raw).ok()?;
    let Some(expected) = strict.meta_sha256.take() else {
        return is_undigested_original(raw).then(BTreeMap::new);
    };
    let canonical = serde_json::to_string_pretty(&strict).ok()?;
    if sha256_hex(canonical.as_bytes()) != expected {
        return None;
    }
    strict.meta_sha256 = Some(expected);
    let reencoded = serde_json::to_string_pretty(&strict).ok()?;
    (reencoded.as_bytes() == raw).then_some(strict.generated_hashes)
}

/// Stamp `ws_id` and canonical `ws_dir` onto `meta` and atomically write
/// `.workon.json` into the worktree.
///
/// `before` is what [`crate::unmerged::not_rebuilt`] listed once the copy was done and before
/// setup ran; with none, nothing is recorded as made.
pub(crate) fn write_meta_for(
    ws_dir: &Path,
    ws_id: &str,
    mut meta: WorkspaceMeta,
    before: Option<&BTreeSet<String>>,
) -> Result<()> {
    let canonical = std::fs::canonicalize(ws_dir).unwrap_or_else(|_| ws_dir.to_path_buf());
    meta.ws_id = Some(ws_id.to_string());
    meta.ws_dir = Some(crate::workspace::path_str(&canonical));
    // Best effort: without it these files count as work, and the folder is kept.
    let after = before.and_then(|before| Some((before, crate::unmerged::not_rebuilt(ws_dir).ok()?)));
    if let Some((before, after)) = after {
        meta.made = crate::ignored::hashes(ws_dir, after.difference(before));
    }
    write_meta(ws_dir, &meta)
}

/// Atomically write `.workon.json` into the worktree, so a crash cannot leave a
/// torn file.
pub(crate) fn write_meta(ws_dir: &Path, meta: &WorkspaceMeta) -> Result<()> {
    let path = ws_dir.join(WORKON_JSON);
    let json = seal_meta(meta)?;
    crate::ws_write::write(ws_dir, &path, json.as_bytes(), 0o600)?;
    Ok(())
}

/// Update `.workon.json` under an exclusive cross-process lock and write it back
/// through [`write_meta`], keeping `meta_sha256` valid and preventing lost updates
/// when two commands edit the same workspace at once. Refuses to overwrite a
/// symlink, invalid JSON, or a file modified outside workon.
pub(crate) fn update_meta<F>(ws_dir: &Path, mutate: F) -> Result<WorkspaceMeta>
where
    F: FnOnce(&mut WorkspaceMeta) -> Result<()>,
{
    let _lock = lock_workspace(ws_dir)?;
    let mut meta = read_modifiable_meta(ws_dir)?;
    mutate(&mut meta)?;
    write_meta(ws_dir, &meta)?;
    Ok(meta)
}

fn lock_workspace(ws_dir: &Path) -> Result<std::fs::File> {
    #[cfg(unix)]
    let file = std::fs::File::open(ws_dir)?;
    // A directory cannot be opened as a file here, so the lock lives in the temp folder.
    #[cfg(not(unix))]
    let file = {
        let canonical = std::fs::canonicalize(ws_dir).unwrap_or_else(|_| ws_dir.to_path_buf());
        let digest = sha256_hex(canonical.to_string_lossy().as_bytes());
        let lock_path = std::env::temp_dir().join(format!("workon-meta-{digest}.lock"));
        std::fs::OpenOptions::new().create(true).write(true).open(lock_path)?
    };
    file.lock()?;
    Ok(file)
}

fn read_modifiable_meta(ws_dir: &Path) -> Result<WorkspaceMeta> {
    let path = ws_dir.join(WORKON_JSON);
    match std::fs::symlink_metadata(&path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(WorkspaceMeta::default()),
        Err(err) => return Err(err.into()),
        Ok(stat) if !stat.file_type().is_file() => {
            anyhow::bail!("refusing to update {}: not a regular file", path.display());
        }
        Ok(_) => {}
    }
    let raw = std::fs::read(&path)?;
    let strict: StrictMeta = serde_json::from_slice(&raw).map_err(|_| {
        anyhow::anyhow!("refusing to update {}: file was modified or is not valid JSON", path.display())
    })?;
    if strict.meta_sha256.is_some() && verified_generated_hashes(&raw).is_none() {
        anyhow::bail!("refusing to update {}: file was modified outside workon", path.display());
    }
    Ok(serde_json::from_slice(&raw)?)
}

/// True when `ws_dir/.workon.json` is a regular (non-symlink) JSON object file.
pub(crate) fn has_regular_meta(ws_dir: &Path) -> bool {
    let Some(bytes) = read_regular_file(&ws_dir.join(WORKON_JSON)) else {
        return false;
    };
    matches!(serde_json::from_slice::<serde_json::Value>(&bytes), Ok(serde_json::Value::Object(_)))
}

/// Read `.workon.json` back. A missing file, directory, symlink, or malformed
/// one decodes to all-`None` (`base` is unknown) — teardown still checks VCS.
pub(crate) fn read_meta(ws_dir: &Path) -> WorkspaceMeta {
    let path = ws_dir.join(WORKON_JSON);
    let Some(bytes) = read_regular_file(&path) else {
        return WorkspaceMeta::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_else(|e| {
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

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    /// Every field set, so one a reader does not know fails here. No `..Default::default()`:
    /// a new field has to be added to this list.
    #[test]
    fn every_reader_accepts_a_record_with_every_field_set() {
        let one = BTreeMap::from([("k".to_string(), "v".to_string())]);
        let meta = WorkspaceMeta {
            made: one.clone(),
            base: Some("deadbeef".into()),
            config: Some("c".into()),
            name: Some("n".into()),
            ws_id: Some("ws-111111".into()),
            ws_dir: Some("/w".into()),
            resources: vec![Resource::PostgresDb { name: "db".into() }],
            env: one.clone(),
            session_env: one.clone(),
            created_db: Some("old".into()),
            generated_hashes: one.clone(),
            for_labels: vec!["PR-1".into()],
            meta_sha256: None,
        };
        let tmp = tempfile::tempdir().unwrap();
        write_meta(tmp.path(), &meta).unwrap();
        let read = read_meta(tmp.path());
        assert_eq!(WorkspaceMeta { meta_sha256: None, ..read }, meta);
        assert!(has_regular_meta(tmp.path()));
        assert!(is_unmodified(tmp.path(), WORKON_JSON));
        let raw = std::fs::read(tmp.path().join(WORKON_JSON)).unwrap();
        assert_eq!(verified_generated_hashes(&raw), Some(one));
        assert_eq!(update_meta(tmp.path(), |_| Ok(())).unwrap().for_labels, meta.for_labels);
    }
    #[test]
    fn a_record_that_is_a_link_is_never_updated() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir(&real).unwrap();
        write_meta(&real, &WorkspaceMeta::default()).unwrap();
        std::os::unix::fs::symlink(real.join(WORKON_JSON), tmp.path().join(WORKON_JSON)).unwrap();
        let refused = read_modifiable_meta(tmp.path()).err().map(|err| err.to_string());
        assert!(refused.is_some_and(|message| message.contains("not a regular file")));
    }

    #[test]
    fn a_missing_record_can_be_started_and_an_unreachable_one_cannot() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(read_modifiable_meta(tmp.path()).is_ok());
        let file = tmp.path().join("file");
        std::fs::write(&file, "x").unwrap();
        assert!(read_modifiable_meta(&file).is_err());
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

    #[test]
    fn old_workon_reads_new_meta_without_failing() {
        // Exact 0.33.2 `WorkspaceMeta` (no `for` field) and `StrictMeta`.
        #[derive(Deserialize, Debug, PartialEq, Eq)]
        struct LegacyWorkspaceMeta {
            #[serde(default)]
            base: Option<String>,
            #[serde(default)]
            config: Option<String>,
            #[serde(default)]
            name: Option<String>,
            #[serde(default)]
            ws_id: Option<String>,
            #[serde(default)]
            ws_dir: Option<String>,
            #[serde(default)]
            resources: Vec<Resource>,
            #[serde(default)]
            env: BTreeMap<String, String>,
            #[serde(default)]
            session_env: BTreeMap<String, String>,
            #[serde(default)]
            created_db: Option<String>,
            #[serde(default)]
            generated_hashes: BTreeMap<String, String>,
            #[serde(default)]
            meta_sha256: Option<String>,
        }
        #[derive(Serialize, Deserialize)]
        #[serde(deny_unknown_fields)]
        struct LegacyStrictMeta {
            #[serde(default)]
            base: Option<String>,
            #[serde(default)]
            config: Option<String>,
            #[serde(default)]
            name: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            ws_id: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            ws_dir: Option<String>,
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

        // Without `for`, the sealed JSON is byte-compatible with 0.33.2's strict verifier.
        let unset = WorkspaceMeta {
            base: Some("deadbeef".into()),
            name: Some("plain".into()),
            ws_id: Some("ws-111111".into()),
            ..Default::default()
        };
        let unset_json = seal_meta(&unset).unwrap();
        assert!(!unset_json.contains("\"for\""), "{unset_json}");
        let mut strict_old: LegacyStrictMeta = serde_json::from_str(&unset_json).unwrap();
        let expected = strict_old.meta_sha256.take().unwrap();
        let canon = serde_json::to_string_pretty(&strict_old).unwrap();
        assert_eq!(sha256_hex(canon.as_bytes()), expected);

        // With `for`, 0.33.2's `WorkspaceMeta` still deserializes without error and keeps all fields.
        let mut labelled = unset.clone();
        labelled.for_labels = vec!["task-1".into(), "review".into()];
        let labelled_json = seal_meta(&labelled).unwrap();
        let parsed_old: LegacyWorkspaceMeta = serde_json::from_str(&labelled_json).unwrap();
        assert_eq!(parsed_old.base.as_deref(), Some("deadbeef"));
        assert_eq!(parsed_old.name.as_deref(), Some("plain"));
        assert_eq!(parsed_old.ws_id.as_deref(), Some("ws-111111"));
    }

    #[test]
    fn old_meta_without_for_verifies_and_updates_cleanly() {
        let tmp = tempfile::tempdir().unwrap();
        // Sealed old file (no `for` key).
        let old = WorkspaceMeta { base: Some("abcdef".into()), ..Default::default() };
        write_meta(tmp.path(), &old).unwrap();
        let raw = std::fs::read_to_string(tmp.path().join(WORKON_JSON)).unwrap();
        assert!(!raw.contains("\"for\""));
        assert!(is_unmodified(tmp.path(), WORKON_JSON));

        // Updating via `update_meta` adds `for` and keeps `meta_sha256` valid.
        let updated = update_meta(tmp.path(), |m| {
            m.for_labels.push("alpha".into());
            Ok(())
        })
        .unwrap();
        assert_eq!(updated.for_labels, vec!["alpha"]);
        assert!(is_unmodified(tmp.path(), WORKON_JSON));

        // Tampering fails `update_meta` without overwriting user data.
        let bad = format!("{}\n", std::fs::read_to_string(tmp.path().join(WORKON_JSON)).unwrap());
        std::fs::write(tmp.path().join(WORKON_JSON), &bad).unwrap();
        assert!(update_meta(tmp.path(), |m| {
            m.for_labels.push("beta".into());
            Ok(())
        })
        .is_err());
        assert_eq!(std::fs::read_to_string(tmp.path().join(WORKON_JSON)).unwrap(), bad);
    }

    #[test]
    fn update_meta_concurrent_threads_lose_no_updates() {
        let tmp = tempfile::tempdir().unwrap();
        write_meta(tmp.path(), &WorkspaceMeta::default()).unwrap();
        std::thread::scope(|scope| {
            for i in 0..16 {
                let dir = tmp.path();
                scope.spawn(move || {
                    update_meta(dir, |m| {
                        m.for_labels.push(format!("t-{i:02}"));
                        Ok(())
                    })
                    .unwrap();
                });
            }
        });
        let mut got = read_meta(tmp.path()).for_labels;
        got.sort();
        let expected: Vec<String> = (0..16).map(|i| format!("t-{i:02}")).collect();
        assert_eq!(got, expected);
        assert!(is_unmodified(tmp.path(), WORKON_JSON));
    }

    #[test]
    fn a_record_from_before_the_digest_is_unedited_only_byte_for_byte() {
        // As 0.24 to 0.31 wrote it.
        let written = r#"{
  "base": "598869a",
  "config": null,
  "name": "n",
  "resources": [
    {
      "type": "postgres_db",
      "name": "db"
    }
  ],
  "env": {
    "A": "1"
  },
  "session_env": {}
}"#;
        assert_eq!(verified_generated_hashes(written.as_bytes()), Some(BTreeMap::new()));
        let edits = [
            format!("{written}\n"),
            written.replace("\"config\": null", "\"config\":null"),
            written.replace("  \"config\": null,\n", ""),
            written.replace("\"config\": null,", "\"config\": null,\n  \"note\": \"mine\","),
            written.replace("\"name\": \"db\"", "\"name\": \"db\",\n      \"note\": \"mine\""),
            written.replace("\"A\": \"1\"", "\"A\": \"0\",\n    \"A\": \"1\""),
            written.replace("\"session_env\": {}", "\"session_env\": {},\n  \"created_db\": \"x\""),
        ];
        for edited in edits {
            assert_ne!(edited, written);
            assert_eq!(verified_generated_hashes(edited.as_bytes()), None, "{edited}");
        }
    }

    proptest! {
        #[test]
        fn sealed_meta_round_trips_and_rejects_any_edit(
            base in proptest::option::of("[0-9a-f]{8,40}"),
            name in proptest::option::of("[a-zA-Z0-9 _-]{1,20}"),
            key in "[A-Z_]{1,12}",
            val in "[a-zA-Z0-9:/._-]{1,24}",
            for_labels in proptest::collection::vec("[a-zA-Z0-9 _.:/-]{1,20}", 0..4),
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
                for_labels,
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
