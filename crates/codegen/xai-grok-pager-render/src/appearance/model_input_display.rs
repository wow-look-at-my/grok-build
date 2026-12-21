//! It sets how a "Sent to the model" row shows: a user-role message that the shell sent to the model on its own.

/// How a "Sent to the model" row shows in the transcript.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ModelInputDisplay {
    /// The row takes no lines.
    Hidden,
    /// The row shows its header and a one-line summary. The user can open it. The default.
    #[default]
    Collapsed,
    /// The row shows its header and every line of the message.
    Expanded,
}

impl ModelInputDisplay {
    /// Canonical persisted string (matches the settings-registry choices).
    pub fn as_canonical(self) -> &'static str {
        match self {
            Self::Hidden => "hidden",
            Self::Collapsed => "collapsed",
            Self::Expanded => "expanded",
        }
    }

    /// Parse a canonical string. Unrecognized input gives `None`.
    pub fn from_canonical(value: &str) -> Option<Self> {
        match value {
            "hidden" => Some(Self::Hidden),
            "collapsed" => Some(Self::Collapsed),
            "expanded" => Some(Self::Expanded),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_round_trips() {
        for kind in [
            ModelInputDisplay::Hidden,
            ModelInputDisplay::Collapsed,
            ModelInputDisplay::Expanded,
        ] {
            assert_eq!(
                ModelInputDisplay::from_canonical(kind.as_canonical()),
                Some(kind)
            );
        }
    }

    #[test]
    fn rows_start_collapsed() {
        assert_eq!(ModelInputDisplay::default(), ModelInputDisplay::Collapsed);
    }

    #[test]
    fn unknown_canonical_is_none() {
        assert_eq!(ModelInputDisplay::from_canonical("off"), None);
        assert_eq!(ModelInputDisplay::from_canonical(""), None);
        assert_eq!(ModelInputDisplay::from_canonical("Hidden"), None);
    }
}
