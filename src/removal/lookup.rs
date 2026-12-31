//! Which unfinished removal a `destroy` names, and saying which there are.

use std::path::{Path, PathBuf};

use anyhow::{bail, Result};

use super::{
    discard_files, error_line, errors_path, failure_lines, is_idle, records_under, reference_to, root, unreadable_under,
};
use super::{Pending, Record};
use crate::discover::{self, WsRef};
use crate::teardown_words::shell_word;
use crate::vcs::record::sanitize_single_line;

fn resolved(path: &Path) -> PathBuf {
    if let Ok(real) = std::fs::canonicalize(path) {
        return real;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => {
            let parent = if parent.as_os_str().is_empty() { Path::new(".") } else { parent };
            std::fs::canonicalize(parent).map_or_else(|_| path.to_path_buf(), |real| real.join(name))
        }
        _ => path.to_path_buf(),
    }
}

/// Whether a live workspace answers to `token`, which then wins over a removal's nickname.
fn names_a_live_workspace(token: &str) -> bool {
    !matches!(crate::registered::lookup_token(token), Ok(crate::registered::TokenLookup::NotFound))
}

/// The removal `reference` names, if one is under way. A removal whose workspace path is
/// taken again is reached only by the moved folder, so the new folder is never confused
/// with it.
pub(crate) fn find(reference: Option<&str>) -> Result<Option<Pending>> {
    let mut parents = vec![root()?];
    let classified = discover::classify_ref(reference);
    if let WsRef::Path(path) = &classified {
        // A workspace moved outside the workspaces folder is recorded beside itself.
        let path = resolved(path);
        for parent in path.ancestors().skip(1).take(2) {
            if !parents.iter().any(|known| known == parent) {
                parents.push(parent.to_path_buf());
            }
        }
    }
    let cwd = std::env::current_dir().and_then(std::fs::canonicalize).ok();
    let mut hits: Vec<Pending> = parents
        .iter()
        .flat_map(|parent| records_under(parent))
        .filter(|pending| {
            let Record { plan, moved } = &pending.record;
            let gone = !plan.folder.exists();
            match &classified {
                WsRef::Cwd => cwd.as_ref().is_some_and(|cwd| cwd.starts_with(moved)),
                WsRef::Path(path) => {
                    let path = resolved(path);
                    path == *moved || (gone && path == plan.folder)
                }
                // An id is one workspace's alone, so it reaches the moved folder even when
                // the old path is taken again.
                WsRef::Token(token) => {
                    (plan.ws_id == *token && (gone || moved.exists()))
                        || (gone
                            && (plan.folder.file_name().is_some_and(|name| name == token.as_str())
                                || (crate::workspace::token_matches(token, &plan.ws_id, plan.name.as_deref())
                                    && !names_a_live_workspace(token))))
                }
            }
        })
        .collect();
    if hits.len() > 1 {
        // By the moved folders: two of them may share the workspace path, which names neither.
        let listed: Vec<String> = hits
            .iter()
            .map(|hit| format!("workon destroy {}", shell_word(&hit.record.moved.display().to_string())))
            .collect();
        bail!("more than one unfinished removal matches; run one of:\n  {}", listed.join("\n  "));
    }
    if let (true, WsRef::Path(path)) = (hits.is_empty(), &classified) {
        let path = resolved(path);
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
        let record = parents
            .iter()
            .flat_map(|parent| unreadable_under(parent))
            .find(|record| !path.exists() && record.file_stem().is_some_and(|stem| stem == name));
        if let Some(record) = record {
            bail!("{}", unreadable_line(&record));
        }
    }
    Ok(hits.pop())
}

/// DRAFT wording.
fn unreadable_line(record: &Path) -> String {
    format!(
        "cannot read the removal record {}, so nothing was removed; its files may be under {}",
        sanitize_single_line(&record.display().to_string()),
        sanitize_single_line(
            &record
                .parent()
                .and_then(Path::parent)
                .map_or_else(String::new, |parent| { parent.join(discover::DELETING_DIR).display().to_string() })
        )
    )
}

/// Say which removals under the workspaces folder did not finish. With `tidy`, also drop
/// records that have nothing left to do.
pub fn report_unfinished(tidy: bool) {
    let Ok(root) = root() else {
        return;
    };
    for record in unreadable_under(&root) {
        crate::emit!("{}", unreadable_line(&record));
    }
    for Pending { path, record } in records_under(&root) {
        if !is_idle(&path) {
            continue;
        }
        if !record.moved.exists() && record.plan.folder.symlink_metadata().is_ok() {
            // Nobody holds it and the folder is where it was, so there is nothing to finish.
            if tidy {
                discard_files(&path);
            }
            continue;
        }
        let error = error_line(&errors_path(&path));
        if error.is_empty() {
            crate::emit!(
                "{} was not fully removed. Finish with: workon destroy {}",
                sanitize_single_line(&record.plan.folder.display().to_string()),
                reference_to(&record)
            );
        } else {
            crate::emit!("{}", failure_lines(&record, &error));
        }
    }
}
