//! Skip-list and per-project copy paths from `~/.config/workon/config.toml`.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::copy_policy::{self, CopyConfig};
use crate::skip_copy::{self, Entry};

/// What `provision` asks the copy to do. `skip_all` is `--skip-copy-ignored`:
/// neither the allowlist nor the skip list runs, and nothing gitignored is copied.
pub(crate) struct CopyIgnored<'a> {
    pub skip_all: bool,
    pub entries: &'a [Entry],
    pub extra_copy: &'a [String],
}

/// Flag paths plus the global config, cleaned, together with any per-project
/// extra copy paths for `project_dir`. With `skip_all`, flag paths are still
/// checked and both lists are then dropped, so the copy is unchanged.
pub(crate) fn resolve_for_project(
    skip_all: bool,
    flag: &[String],
    project_dir: &Path,
) -> Result<(Vec<Entry>, Vec<String>)> {
    if skip_all {
        skip_copy::combine(flag, &[])?;
        return Ok((Vec::new(), Vec::new()));
    }
    let config = read_config_from_default()?;
    let entries = skip_copy::combine(flag, &config.skip_copy)?;
    let home = crate::home::home_dir().ok();
    let extra = copy_policy::extra_copy_for_project(&config, project_dir, home.as_deref());
    Ok((entries, extra))
}

/// Refuse a skip path or project copy path that is invalid.
///
/// `create` and `-w` call this before version control is initialized, which
/// would otherwise create `.jj` in a git-only repository.
pub fn check_skip_copy(skip_all: bool, flag: &[String]) -> Result<()> {
    if skip_all {
        skip_copy::combine(flag, &[])?;
        return Ok(());
    }
    let config = read_config_from_default()?;
    skip_copy::combine(flag, &config.skip_copy)?;
    Ok(())
}

/// Refuse labels the user's `for` settings reject. This is the one check.
///
/// `create` and `-w` call it before version control is initialized, which
/// would otherwise create `.jj` in a git-only repository. Making a workspace
/// calls it again from `provision`, and `workon for --add` calls it for the
/// new labels. A project table cannot change the settings read here.
pub fn check_for_labels(labels: &[String], when: crate::for_policy::When) -> Result<()> {
    let path = config_file_from(|name| std::env::var(name).ok())?;
    let config = read_config(&path)?;
    let policy = crate::for_policy::Policy { require_for: config.require_for, prefix: config.for_prefix_number };
    if let Some(sentence) = crate::for_policy::refusal(&policy, labels, when) {
        return Err(crate::for_policy::Refusal::new(sentence).into());
    }
    Ok(())
}

/// `$XDG_CONFIG_HOME/workon/config.toml`, else `~/.config/workon/config.toml`.
pub(crate) fn config_file_from(env: impl Fn(&str) -> Option<String>) -> Result<PathBuf> {
    let base = env("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| env("HOME").map(|home| PathBuf::from(home).join(".config")))
        .context("cannot determine config directory")?;
    Ok(base.join("workon").join("config.toml"))
}

fn read_config_from_default() -> Result<CopyConfig> {
    let path = config_file_from(|name| std::env::var(name).ok())?;
    read_config(&path)
}

pub(crate) fn read_config(path: &Path) -> Result<CopyConfig> {
    match std::fs::read_to_string(path) {
        Ok(text) => copy_policy::parse_config(&text).with_context(|| format!("could not read {}", path.display())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(CopyConfig::default()),
        Err(err) => bail!("could not read {}: {err}", path.display()),
    }
}
