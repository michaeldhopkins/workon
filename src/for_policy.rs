//! Whether a workspace's `for` labels satisfy the user's config.
//!
//! workon does not take a regular expression. `for_prefix_number` is a literal
//! prefix, and each label must be that prefix followed by digits only.

use std::fmt;

use crate::labels::MAX_LABEL_CHARS;

/// What a user must add when a new workspace has no `--for` label.
pub const MISSING_FOR: &str = "Add --for TEXT to say what this workspace is for.";

/// A label the user's `for` settings refuse. Printed as its sentence, and the
/// process exits 2.
#[derive(Debug)]
pub struct Refusal {
    sentence: String,
}

impl Refusal {
    pub(crate) fn new(sentence: String) -> Self {
        Self { sentence }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.sentence)
    }
}

impl std::error::Error for Refusal {}

/// `Create` is a new workspace. `Add` is `workon for --add`, which does not
/// require a label just because `require_for` is set.
#[derive(Clone, Copy)]
pub enum When {
    Create,
    Add,
}

/// The user's top-level `for` settings. A project table never fills this.
#[derive(Clone, Debug)]
pub(crate) struct Policy {
    pub require_for: bool,
    pub prefix: Option<String>,
}

/// `label` is `prefix` plus one or more ASCII digits, and nothing else.
pub(crate) fn is_prefix_number(label: &str, prefix: &str) -> bool {
    let Some(rest) = label.strip_prefix(prefix) else {
        return false;
    };
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
}

/// The sentence to print, or nothing when the labels are allowed.
pub(crate) fn refusal(policy: &Policy, labels: &[String], when: When) -> Option<String> {
    if matches!(when, When::Create) && policy.require_for && labels.is_empty() {
        return Some(MISSING_FOR.to_string());
    }
    let prefix = policy.prefix.as_deref()?;
    let label = labels.iter().find(|label| !is_prefix_number(label, prefix))?;
    Some(format!("Label '{label}' must be '{prefix}' followed by digits only."))
}

/// Why `prefix` cannot be used, without the `workon config:` lead-in.
pub(crate) fn prefix_fault(prefix: &str) -> Option<&'static str> {
    if prefix.is_empty() {
        Some("for_prefix_number is empty")
    } else if prefix.chars().any(char::is_control) {
        Some("for_prefix_number contains a control character")
    } else if prefix.chars().count() >= MAX_LABEL_CHARS {
        Some("for_prefix_number leaves no room for a digit")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn prefix_fault_names_an_empty_control_or_overlong_prefix() {
        assert_eq!(prefix_fault(""), Some("for_prefix_number is empty"));
        assert_eq!(prefix_fault("P\n"), Some("for_prefix_number contains a control character"));
        assert_eq!(prefix_fault("P\u{0085}"), Some("for_prefix_number contains a control character"));
        assert_eq!(prefix_fault(&"P".repeat(MAX_LABEL_CHARS)), Some("for_prefix_number leaves no room for a digit"));
        assert_eq!(prefix_fault(&"P".repeat(MAX_LABEL_CHARS - 1)), None);
        assert_eq!(prefix_fault("GH-"), None);
    }

    #[test]
    fn a_refusal_prints_as_its_sentence() {
        let err = Refusal::new(MISSING_FOR.to_string());
        assert_eq!(err.to_string(), MISSING_FOR);
    }

    proptest! {
        #[test]
        fn a_label_matches_only_when_the_rest_is_digits(
            prefix in "[A-Za-z][A-Za-z-]{0,5}",
            digits in "[0-9]{1,8}",
            junk in "[A-Za-z]{0,3}",
        ) {
            let matched = format!("{prefix}{digits}");
            let with_junk = format!("{prefix}{digits}{junk}");
            let swapped = format!("{digits}{prefix}");
            let unicode = format!("{prefix}{digits}١");
            prop_assert!(is_prefix_number(&matched, &prefix));
            prop_assert!(!is_prefix_number(&prefix, &prefix));
            prop_assert_eq!(is_prefix_number(&with_junk, &prefix), junk.is_empty());
            prop_assert!(!is_prefix_number(&swapped, &prefix));
            prop_assert!(!is_prefix_number(&unicode, &prefix));
        }

        #[test]
        fn create_without_a_label_is_refused_only_when_required(
            require_for in proptest::bool::ANY,
            label in "[A-Za-z0-9]{1,8}",
        ) {
            let policy = Policy { require_for, prefix: None };
            let missing = refusal(&policy, &[], When::Create);
            if require_for {
                prop_assert_eq!(missing.as_deref(), Some(MISSING_FOR));
            } else {
                prop_assert!(missing.is_none());
            }
            prop_assert!(refusal(&policy, &[], When::Add).is_none());
            let one = vec![label];
            prop_assert!(refusal(&policy, &one, When::Create).is_none());
            prop_assert!(refusal(&policy, &one, When::Add).is_none());
        }

        #[test]
        fn a_usable_prefix_is_the_one_a_label_can_start_with(prefix in "\\PC{0,210}") {
            let usable = !prefix.is_empty()
                && !prefix.chars().any(char::is_control)
                && prefix.chars().count() < MAX_LABEL_CHARS;
            prop_assert_eq!(prefix_fault(&prefix).is_none(), usable);
        }

        #[test]
        fn the_first_label_that_misses_the_prefix_is_named(
            digits in "[0-9]{1,4}",
            bad in "[A-Za-z]{1,6}",
            when_add in proptest::bool::ANY,
        ) {
            let policy = Policy { require_for: true, prefix: Some("P".to_string()) };
            let good = format!("P{digits}");
            let labels = vec![good.clone(), bad.clone()];
            let when = if when_add { When::Add } else { When::Create };
            let sentence = refusal(&policy, &labels, when).unwrap();
            let expected = format!("Label '{bad}' must be 'P' followed by digits only.");
            prop_assert_eq!(sentence, expected);
            prop_assert!(refusal(&policy, std::slice::from_ref(&good), When::Create).is_none());
            let first = refusal(&policy, &[bad.clone(), good], When::Add).unwrap();
            let lead = format!("Label '{bad}'");
            prop_assert!(first.starts_with(&lead));
        }
    }
}
