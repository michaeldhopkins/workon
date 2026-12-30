//! Validation, deduplication, and exact matching for workspace `for` labels.
//!
//! A workspace may carry up to [`MAX_LABELS`] short opaque labels recording what
//! it is for. workon attaches no semantics to the text; this module enforces
//! only the bounds and exact-match rules in one place.

use anyhow::{bail, Result};

/// Maximum number of Unicode scalar values in one label.
pub const MAX_LABEL_CHARS: usize = 200;

/// Maximum number of distinct labels stored on one workspace.
pub const MAX_LABELS: usize = 20;

/// Validate a single label: non-empty, no control characters, at most
/// [`MAX_LABEL_CHARS`] characters.
pub fn validate_label(label: &str) -> Result<()> {
    if label.is_empty() {
        bail!("label must not be empty");
    }
    if label.chars().any(char::is_control) {
        bail!("label must not contain control characters");
    }
    if label.chars().count() > MAX_LABEL_CHARS {
        bail!("label exceeds {MAX_LABEL_CHARS} characters");
    }
    Ok(())
}

/// Validate and deduplicate a list of labels, preserving first-seen order and
/// enforcing [`MAX_LABELS`].
pub fn normalize_labels(inputs: &[String]) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for label in inputs {
        validate_label(label)?;
        if !out.contains(label) {
            out.push(label.clone());
        }
    }
    if out.len() > MAX_LABELS {
        bail!("at most {MAX_LABELS} labels per workspace");
    }
    Ok(out)
}

/// Apply `--remove` then `--add` edits to an existing label list. Every added
/// label is validated up front; duplicates are stored once; the final list is
/// capped at [`MAX_LABELS`].
pub fn apply_label_changes(current: &[String], add: &[String], remove: &[String]) -> Result<Vec<String>> {
    for label in add {
        validate_label(label)?;
    }
    let mut out = Vec::new();
    for label in current {
        // A label both removed and added stays where it was, so the same edit twice changes nothing.
        if (add.contains(label) || !remove.contains(label)) && !out.contains(label) {
            out.push(label.clone());
        }
    }
    for label in add {
        if !out.contains(label) {
            out.push(label.clone());
        }
    }
    if out.len() > MAX_LABELS {
        bail!("at most {MAX_LABELS} labels per workspace");
    }
    Ok(out)
}

/// True when no `--for` filter was given, or when `labels` contains `filter`
/// by exact string equality.
pub fn matches_for_filter(labels: &[String], filter: Option<&str>) -> bool {
    match filter {
        None => true,
        Some(wanted) => labels.iter().any(|label| label == wanted),
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn validate_label_boundary_cases() {
        assert!(validate_label("").is_err());
        assert!(validate_label("ok").is_ok());
        assert!(validate_label(&"é".repeat(MAX_LABEL_CHARS)).is_ok());
        assert!(validate_label(&"é".repeat(MAX_LABEL_CHARS + 1)).is_err());
        for ctrl in ["\0", "\t", "\n", "\r", "\x1b", "\x7f", "\u{0085}"] {
            assert!(validate_label(&format!("a{ctrl}b")).is_err(), "{ctrl:?}");
        }
    }

    #[test]
    fn normalize_labels_deduplicates_and_enforces_cap() {
        let dupes: Vec<String> = ["a", "b", "a", "c", "b"].into_iter().map(String::from).collect();
        assert_eq!(normalize_labels(&dupes).unwrap(), vec!["a", "b", "c"]);

        let mut twenty_with_dupes: Vec<String> = (0..MAX_LABELS).map(|i| format!("l-{i}")).collect();
        twenty_with_dupes.push("l-0".to_string());
        assert_eq!(normalize_labels(&twenty_with_dupes).unwrap().len(), MAX_LABELS);

        let twenty_one: Vec<String> = (0..=MAX_LABELS).map(|i| format!("l-{i}")).collect();
        assert!(normalize_labels(&twenty_one).is_err());
    }

    #[test]
    fn apply_label_changes_swaps_at_cap_and_rejects_overflow() {
        let full: Vec<String> = (0..MAX_LABELS).map(|i| format!("l-{i}")).collect();
        // Adding an existing label at cap is a no-op.
        assert_eq!(apply_label_changes(&full, &["l-0".to_string()], &[]).unwrap(), full);
        // Adding a 21st distinct label fails.
        assert!(apply_label_changes(&full, &["extra".to_string()], &[]).is_err());
        // Removing one and adding one in the same call stays within cap.
        let swapped = apply_label_changes(&full, &["extra".to_string()], &["l-0".to_string()]).unwrap();
        assert_eq!(swapped.len(), MAX_LABELS);
        assert!(!swapped.contains(&"l-0".to_string()));
        assert!(swapped.contains(&"extra".to_string()));
    }

    fn valid_label_strategy() -> impl Strategy<Value = String> {
        "[a-zA-Z0-9 _.:/#-]{1,24}"
    }

    proptest! {
        #[test]
        fn validate_label_enforces_empty_control_and_char_limit(text in "\\PC{0,220}") {
            let expected = !text.is_empty()
                && !text.chars().any(char::is_control)
                && text.chars().count() <= MAX_LABEL_CHARS;
            prop_assert_eq!(validate_label(&text).is_ok(), expected);
        }

        #[test]
        fn normalize_labels_deduplicates_preserves_order_and_caps_at_twenty(
            labels in prop::collection::vec(valid_label_strategy(), 0..30),
        ) {
            let mut distinct = Vec::new();
            for l in &labels {
                if !distinct.contains(l) {
                    distinct.push(l.clone());
                }
            }
            let res = normalize_labels(&labels);
            if distinct.len() <= MAX_LABELS {
                let got = res.unwrap();
                prop_assert_eq!(&got, &distinct);
                prop_assert_eq!(normalize_labels(&got).unwrap(), got);
            } else {
                prop_assert!(res.is_err());
            }
        }

        #[test]
        fn apply_label_changes_preserves_invariants(
            current in prop::collection::vec(valid_label_strategy(), 0..10),
            add in prop::collection::vec(valid_label_strategy(), 0..10),
            remove in prop::collection::vec(valid_label_strategy(), 0..10),
        ) {
            let base = normalize_labels(&current).unwrap();
            let got = apply_label_changes(&base, &add, &remove).unwrap();
            // No duplicates and within cap.
            prop_assert_eq!(normalize_labels(&got).unwrap(), got.clone());
            // Every added label is present; every removed-only label is absent.
            for label in &add {
                prop_assert!(got.contains(label));
            }
            for label in &remove {
                if !add.contains(label) {
                    prop_assert!(!got.contains(label));
                }
            }
            // Re-applying the same edit is idempotent.
            prop_assert_eq!(apply_label_changes(&got, &add, &remove).unwrap(), got);
        }

        #[test]
        fn matches_for_filter_is_exact(
            labels in prop::collection::vec(valid_label_strategy(), 0..8),
            wanted in valid_label_strategy(),
        ) {
            prop_assert!(matches_for_filter(&labels, None));
            prop_assert_eq!(
                matches_for_filter(&labels, Some(&wanted)),
                labels.iter().any(|l| l == &wanted),
            );
            // A longer string containing `wanted` is not a match unless also present verbatim.
            let extended = format!("{wanted}-extra");
            prop_assert_eq!(
                matches_for_filter(&labels, Some(&extended)),
                labels.iter().any(|l| l == &extended),
            );
        }
    }
}
