//! Why there is no number: the short word `unmerged_unknown` carries.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Unknown(pub(super) &'static str);

impl fmt::Display for Unknown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Unknown {}

/// The word for `err`: its own when it was given one, else that a read failed.
pub(super) fn reason(err: &anyhow::Error) -> &'static str {
    err.downcast_ref::<Unknown>().map_or("read-failed", |unknown| unknown.0)
}

#[cfg(test)]
mod proptests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #[test]
        fn its_word_survives_whatever_is_said_around_it(said in ".{0,40}") {
            let err = anyhow::Error::new(Unknown("no-repo")).context(said.clone());
            prop_assert_eq!(reason(&err), "no-repo");
            prop_assert_eq!(reason(&anyhow::anyhow!("{}", said)), "read-failed");
        }
    }
}
