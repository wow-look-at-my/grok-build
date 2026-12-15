//! Decode `example.invalid/leader/notice` into toast text.

use std::borrow::Cow;

use crate::glyphs::sanitize_toast_message;

#[derive(serde::Deserialize)]
struct LeaderNoticeParams<'a> {
    #[serde(borrow, default)]
    source: Option<Cow<'a, str>>,
    #[serde(borrow)]
    message: Option<Cow<'a, str>>,
}

/// The toast for a leader notice, or `None` when it carries no text.
pub(crate) fn leader_notice_banner(params: &str) -> Option<String> {
    let parsed: LeaderNoticeParams<'_> = serde_json::from_str(params).ok()?;
    let message = sanitize_toast_message(parsed.message.as_deref()?);
    if message.chars().all(char::is_whitespace) {
        return None;
    }
    let source = parsed
        .source
        .as_deref()
        .map(sanitize_toast_message)
        .filter(|source| !source.chars().all(char::is_whitespace));
    Some(match source {
        Some(source) => format!("{}: {}", source.trim(), message.trim()),
        None => message.trim().to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notice_names_its_source() {
        let banner = leader_notice_banner(
            r#"{"source":"Sign-in","message":"Open https://example.com/device and enter ABCD"}"#,
        );
        assert_eq!(
            banner.as_deref(),
            Some("Sign-in: Open https://example.com/device and enter ABCD")
        );
    }

    #[test]
    fn a_notice_without_a_source_is_the_message() {
        assert_eq!(
            leader_notice_banner(r#"{"message":"  config error  "}"#).as_deref(),
            Some("config error")
        );
    }

    #[test]
    fn a_notice_without_text_shows_nothing() {
        assert_eq!(leader_notice_banner(r#"{"source":"Sign-in"}"#), None);
        assert_eq!(leader_notice_banner(r#"{"message":"   "}"#), None);
        assert_eq!(leader_notice_banner("not json"), None);
        assert_eq!(leader_notice_banner(r#"{"message":7}"#), None);
    }

    #[test]
    fn control_characters_do_not_reach_the_toast() {
        let banner = leader_notice_banner(r#"{"message":"a\u001b[31mb"}"#).expect("text");
        assert!(!banner.contains('\u{1b}'), "{banner:?}");
    }
}
