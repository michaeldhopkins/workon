//! The multiplexers workon knows by name.

/// Which program hosts the session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MuxKind {
    Zellij,
    Tmux,
    Zmx,
    Rex,
}

impl MuxKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Zellij => "zellij",
            Self::Tmux => "tmux",
            Self::Zmx => "zmx",
            Self::Rex => "rex",
        }
    }

    /// A `workon …` command to print for the user to run: it names this multiplexer
    /// unless it is the default. Every printed command that opens a session is built here.
    pub fn command(self, command: &str) -> String {
        match self {
            Self::Zellij => command.to_string(),
            _ => format!("{command} --mux {}", self.as_str()),
        }
    }

    /// `zellij`, `tmux`, `zmx`, or `rex`. Anything else is an error the CLI can show.
    pub fn from_name(name: &str) -> Result<Self, String> {
        match name {
            "zellij" => Ok(Self::Zellij),
            "tmux" => Ok(Self::Tmux),
            "zmx" => Ok(Self::Zmx),
            "rex" => Ok(Self::Rex),
            other => Err(format!("unknown multiplexer '{other}'. workon supports zellij, tmux, zmx, and rex.")),
        }
    }
}

/// clap value parser for `--mux`.
pub fn parse_mux(name: &str) -> Result<MuxKind, String> {
    MuxKind::from_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_known_name_reads_back() {
        for kind in [MuxKind::Zellij, MuxKind::Tmux, MuxKind::Zmx, MuxKind::Rex] {
            assert_eq!(MuxKind::from_name(kind.as_str()).unwrap(), kind);
        }
    }

    #[test]
    fn a_printed_command_names_every_multiplexer_but_the_default() {
        for (kind, printed) in [
            (MuxKind::Zellij, "workon attach x"),
            (MuxKind::Tmux, "workon attach x --mux tmux"),
            (MuxKind::Zmx, "workon attach x --mux zmx"),
            (MuxKind::Rex, "workon attach x --mux rex"),
        ] {
            assert_eq!(kind.command("workon attach x"), printed);
        }
    }

    proptest::proptest! {
        /// A name parses exactly when it is one of the four, and then reads back as itself.
        #[test]
        fn parse_succeeds_iff_the_name_is_known(name in "[a-z]{0,8}") {
            let known = matches!(name.as_str(), "zellij" | "tmux" | "zmx" | "rex");
            proptest::prop_assert_eq!(MuxKind::from_name(&name).is_ok(), known);
            if let Ok(kind) = MuxKind::from_name(&name) {
                proptest::prop_assert_eq!(kind.as_str(), name.as_str());
            }
        }
    }
}
