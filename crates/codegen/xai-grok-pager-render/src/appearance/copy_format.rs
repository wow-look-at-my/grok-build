//! It sets what a mouse selection in the transcript copies.

/// What a mouse selection in the transcript copies.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum CopyFormat {
    /// The Markdown source of the selected text. The default.
    #[default]
    Markdown,
    /// The plain text as drawn.
    Text,
}

impl CopyFormat {
    /// Canonical persisted string (matches the settings-registry choices).
    pub fn as_canonical(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::Text => "text",
        }
    }

    /// Parse a canonical string. Unrecognized input gives `None`.
    pub fn from_canonical(value: &str) -> Option<Self> {
        match value {
            "markdown" => Some(Self::Markdown),
            "text" => Some(Self::Text),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_round_trips() {
        for kind in [CopyFormat::Markdown, CopyFormat::Text] {
            assert_eq!(CopyFormat::from_canonical(kind.as_canonical()), Some(kind));
        }
    }

    #[test]
    fn copy_starts_as_markdown() {
        assert_eq!(CopyFormat::default(), CopyFormat::Markdown);
    }

    #[test]
    fn unknown_canonical_is_none() {
        assert_eq!(CopyFormat::from_canonical("plain"), None);
        assert_eq!(CopyFormat::from_canonical(""), None);
        assert_eq!(CopyFormat::from_canonical("Markdown"), None);
    }
}
