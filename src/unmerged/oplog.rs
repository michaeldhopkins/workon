//! What jj's own files say a workspace has had checked out. The working copy names its
//! workspace and last operation, and every view names each workspace's commit at that
//! point. Both are protocol buffers; only the fields read here are decoded.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{bail, Context, Result};

use crate::parallel::par_map;

/// `View.wc_commit_ids`, a map from workspace name to commit.
const WORKING_COPY_COMMITS: u64 = 8;
/// `Checkout.operation_id` and `Checkout.workspace_name`.
const OPERATION: u64 = 2;
const WORKSPACE: u64 = 3;

fn varint(bytes: &mut &[u8]) -> Result<u64> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let (&byte, rest) = bytes.split_first().context("a number is cut short")?;
        *bytes = rest;
        value |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Ok(value);
        }
    }
    bail!("a number is too long")
}

fn take<'a>(bytes: &mut &'a [u8], length: u64) -> Result<&'a [u8]> {
    let (field, rest) =
        usize::try_from(length).ok().and_then(|n| bytes.split_at_checked(n)).context("a field is cut short")?;
    *bytes = rest;
    Ok(field)
}

/// The length-delimited fields of one message, with their numbers.
fn fields(mut bytes: &[u8]) -> Result<Vec<(u64, &[u8])>> {
    let mut found = Vec::new();
    while !bytes.is_empty() {
        let tag = varint(&mut bytes)?;
        match tag & 7 {
            0 => {
                varint(&mut bytes)?;
            }
            1 => {
                take(&mut bytes, 8)?;
            }
            2 => {
                let length = varint(&mut bytes)?;
                found.push((tag >> 3, take(&mut bytes, length)?));
            }
            5 => {
                take(&mut bytes, 4)?;
            }
            _ => bail!("not a protocol buffer"),
        }
    }
    Ok(found)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

fn field<'a>(message: &[(u64, &'a [u8])], number: u64) -> Option<&'a [u8]> {
    message.iter().find(|(n, _)| *n == number).map(|(_, value)| *value)
}

/// The operation and workspace name the working copy in `folder` was last written for.
pub(super) fn checkout(folder: &Path) -> Result<(String, String)> {
    let bytes = std::fs::read(folder.join(".jj").join("working_copy").join("checkout"))?;
    let message = fields(&bytes)?;
    let operation = field(&message, OPERATION).filter(|id| !id.is_empty()).context("no operation recorded")?;
    let name = field(&message, WORKSPACE).filter(|name| !name.is_empty()).context("no workspace recorded")?;
    Ok((hex(operation), String::from_utf8(name.to_vec())?))
}

fn working_copy_commits(view: &[u8]) -> Result<Vec<(String, String)>> {
    let entries = fields(view)?.into_iter().filter(|(number, _)| *number == WORKING_COPY_COMMITS);
    entries
        .map(|(_, entry)| {
            let entry = fields(entry)?;
            let name = field(&entry, 1).context("a workspace without a name")?;
            let commit = field(&entry, 2).context("a workspace without a commit")?;
            Ok((String::from_utf8(name.to_vec())?, hex(commit)))
        })
        .collect()
}

/// Every commit each workspace of `project` has had checked out, from the views written
/// since `since` (all of them when `None`).
pub(super) fn checked_out(project: &Path, since: Option<SystemTime>) -> Result<BTreeMap<String, BTreeSet<String>>> {
    let store = project.join(".jj").join("repo").join("op_store");
    if std::fs::read_to_string(store.join("type"))?.trim() != "simple_op_store" {
        bail!("an operation store of another kind");
    }
    // A folder is written a moment before the first operation that names it.
    let since = since.and_then(|time| time.checked_sub(Duration::from_secs(60)));
    let mut views: Vec<PathBuf> = Vec::new();
    for entry in std::fs::read_dir(store.join("views"))? {
        let entry = entry?;
        let recent = match since {
            Some(since) => entry.metadata()?.modified()? >= since,
            None => true,
        };
        if recent {
            views.push(entry.path());
        }
    }
    let parts: Vec<_> = views.chunks(256).collect();
    let read = par_map(&parts, |part| -> Result<BTreeSet<(String, String)>> {
        let mut found = BTreeSet::new();
        for view in *part {
            found.extend(working_copy_commits(&std::fs::read(view)?)?);
        }
        Ok(found)
    });
    let mut all: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for part in read {
        for (name, commit) in part? {
            all.entry(name).or_default().insert(commit);
        }
    }
    Ok(all)
}

#[cfg(test)]
mod proptests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #[test]
        fn any_bytes_are_read_or_refused(bytes in proptest::collection::vec(any::<u8>(), 0..200)) {
            let _ = fields(&bytes);
            let _ = working_copy_commits(&bytes);
        }
    }
}
