//! Whether a failed background delete is still worth saying.
//!
//! Inputs: whether the folder is still on disk (the kernel) and the error text
//! the delete child wrote. An unreadable record is not a notice. A folder that
//! is gone is not a failure: the record is dropped. The notice is shown only
//! while the folder remains and the error is non-empty.

/// Show `error` only while the folder is still there.
pub(crate) fn notice(folder_exists: bool, error: &str) -> Option<&str> {
    if folder_exists && !error.is_empty() {
        Some(error)
    } else {
        None
    }
}

/// First line is the folder, the rest is the error. A blank side is not a record.
pub(crate) fn parse(text: &str) -> Option<(&str, &str)> {
    let (folder, error) = text.split_once('\n')?;
    let folder = folder.trim();
    let error = error.trim();
    if folder.is_empty() || error.is_empty() {
        return None;
    }
    Some((folder, error))
}

/// Stable file name for a directory path. The same path always maps to the
/// same name, and the name is only hex so it is a single path component.
pub(crate) fn record_name(path: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in path.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    proptest::proptest! {
        #[test]
        fn a_failure_is_shown_only_while_the_folder_remains(
            exists in proptest::bool::ANY,
            error in "[a-z ]{0,24}",
        ) {
            let got = notice(exists, &error);
            if exists && !error.is_empty() {
                proptest::prop_assert_eq!(got, Some(error.as_str()));
            } else {
                proptest::prop_assert!(got.is_none());
            }
        }

        #[test]
        fn a_record_name_is_stable_hex(path in "[a-z0-9/]{1,40}") {
            let name = record_name(&path);
            proptest::prop_assert_eq!(name.len(), 16);
            proptest::prop_assert!(name.chars().all(|c| c.is_ascii_hexdigit()));
            proptest::prop_assert_eq!(record_name(&path), name);
        }

        #[test]
        fn a_delete_record_needs_a_folder_and_an_error(folder in "[a-z0-9/]{0,20}", error in "[a-z ]{0,20}") {
            let text = format!("{folder}\n{error}\n");
            let got = parse(&text);
            let folder = folder.trim();
            let error = error.trim();
            if folder.is_empty() || error.is_empty() {
                proptest::prop_assert!(got.is_none());
            } else {
                proptest::prop_assert_eq!(got, Some((folder, error)));
            }
        }
    }
}
