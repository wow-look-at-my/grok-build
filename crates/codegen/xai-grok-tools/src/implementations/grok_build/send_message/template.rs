//! `{{name}}` placeholders in one message that goes to several recipients.

use std::collections::{BTreeMap, BTreeSet};

/// Placeholder values, keyed by recipient and then by placeholder name.
pub type Vars = BTreeMap<String, BTreeMap<String, String>>;

/// The `vars` key whose values apply to every recipient that has no value of its own.
pub const EVERY_RECIPIENT: &str = "*";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplateError {
    /// A `vars` key names a recipient that `to` does not list.
    UnknownRecipient { key: String },
    /// The message uses a placeholder that one recipient has no value for.
    MissingValue { recipient: String, name: String },
}

impl std::fmt::Display for TemplateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownRecipient { key } => write!(
                f,
                "`vars` has an entry for `{key}`, which `to` does not list. Key each entry by a recipient from `to`, or by `*` for every recipient."
            ),
            Self::MissingValue { recipient, name } => write!(
                f,
                "the message uses `{{{{{name}}}}}`, and `vars` has no `{name}` for `{recipient}`. Add it under `{recipient}` or under `*`."
            ),
        }
    }
}

/// Render `message` one time for each recipient, in the order of `recipients`.
/// With no `vars` the message goes out as written. A placeholder whose name no
/// `vars` entry defines also stays as written, so text such as `${{ x }}` in a
/// message is safe.
pub fn render_for_each(
    message: &str,
    recipients: &[String],
    vars: Option<&Vars>,
) -> Result<Vec<String>, TemplateError> {
    let Some(vars) = vars.filter(|vars| !vars.is_empty()) else {
        return Ok(vec![message.to_owned(); recipients.len()]);
    };
    if let Some(key) = vars
        .keys()
        .find(|key| key.as_str() != EVERY_RECIPIENT && !recipients.contains(key))
    {
        return Err(TemplateError::UnknownRecipient { key: key.clone() });
    }
    let known: BTreeSet<&str> = vars
        .values()
        .flat_map(|values| values.keys().map(String::as_str))
        .collect();
    let shared = vars.get(EVERY_RECIPIENT);
    recipients
        .iter()
        .map(|recipient| {
            let own = vars.get(recipient);
            render(message, &known, |name| {
                own.and_then(|values| values.get(name))
                    .or_else(|| shared.and_then(|values| values.get(name)))
                    .map(String::as_str)
            })
            .map_err(|name| TemplateError::MissingValue {
                recipient: recipient.clone(),
                name,
            })
        })
        .collect()
}

/// Replace each `{{name}}` whose name is in `known`. The error is the first name with no value.
fn render<'a>(
    message: &str,
    known: &BTreeSet<&str>,
    value: impl Fn(&str) -> Option<&'a str>,
) -> Result<String, String> {
    let mut out = String::with_capacity(message.len());
    let mut rest = message;
    while let Some(open) = rest.find("{{") {
        let (before, from_open) = rest.split_at(open);
        out.push_str(before);
        let inner_and_after = from_open.get(2..).unwrap_or_default();
        let Some(close) = inner_and_after.find("}}") else {
            out.push_str(from_open);
            return Ok(out);
        };
        let (inner, after) = inner_and_after.split_at(close);
        let name = inner.trim();
        if known.contains(name) {
            out.push_str(value(name).ok_or_else(|| name.to_owned())?);
            rest = after.get(2..).unwrap_or_default();
        } else {
            // Not a placeholder of this call. Keep the braces and look again after them.
            out.push_str("{{");
            rest = inner_and_after;
        }
    }
    out.push_str(rest);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(entries: &[(&str, &[(&str, &str)])]) -> Vars {
        entries
            .iter()
            .map(|(recipient, values)| {
                (
                    (*recipient).to_owned(),
                    values
                        .iter()
                        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                        .collect(),
                )
            })
            .collect()
    }

    fn to(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn a_message_with_no_vars_goes_to_every_recipient_as_written() {
        let rendered = render_for_each("stop and report {{status}}", &to(&["a", "b"]), None);
        assert_eq!(
            rendered,
            Ok(vec![
                "stop and report {{status}}".to_owned(),
                "stop and report {{status}}".to_owned()
            ])
        );
    }

    #[test]
    fn each_recipient_gets_its_own_values() {
        let vars = vars(&[
            ("a", &[("area", "the parser")]),
            ("b", &[("area", "the lexer")]),
        ]);
        let rendered = render_for_each(
            "Stop work on {{area}}. Report what {{ area }} still needs.",
            &to(&["a", "b"]),
            Some(&vars),
        );
        assert_eq!(
            rendered,
            Ok(vec![
                "Stop work on the parser. Report what the parser still needs.".to_owned(),
                "Stop work on the lexer. Report what the lexer still needs.".to_owned(),
            ])
        );
    }

    #[test]
    fn the_star_entry_fills_a_recipient_that_has_no_value_of_its_own() {
        let vars = vars(&[
            ("*", &[("branch", "main")]),
            ("b", &[("branch", "release")]),
        ]);
        let rendered = render_for_each("rebase on {{branch}}", &to(&["a", "b"]), Some(&vars));
        assert_eq!(
            rendered,
            Ok(vec![
                "rebase on main".to_owned(),
                "rebase on release".to_owned()
            ])
        );
    }

    #[test]
    fn a_placeholder_one_recipient_has_no_value_for_is_an_error() {
        let vars = vars(&[("a", &[("area", "the parser")])]);
        let rendered = render_for_each("stop work on {{area}}", &to(&["a", "b"]), Some(&vars));
        assert_eq!(
            rendered,
            Err(TemplateError::MissingValue {
                recipient: "b".to_owned(),
                name: "area".to_owned()
            })
        );
    }

    #[test]
    fn a_vars_entry_for_a_recipient_not_in_to_is_an_error() {
        let vars = vars(&[("c", &[("area", "the parser")])]);
        let rendered = render_for_each("stop work on {{area}}", &to(&["a", "b"]), Some(&vars));
        assert_eq!(
            rendered,
            Err(TemplateError::UnknownRecipient {
                key: "c".to_owned()
            })
        );
    }

    #[test]
    fn braces_that_name_no_var_stay_as_written() {
        let vars = vars(&[("a", &[("area", "the parser")])]);
        let rendered = render_for_each(
            "in {{area}} keep `${{ github.sha }}` and {{other}} and {{ unclosed",
            &to(&["a"]),
            Some(&vars),
        );
        assert_eq!(
            rendered,
            Ok(vec![
                "in the parser keep `${{ github.sha }}` and {{other}} and {{ unclosed".to_owned()
            ])
        );
    }

    #[test]
    fn a_value_that_holds_braces_is_not_rendered_again() {
        let vars = vars(&[("a", &[("x", "{{y}}"), ("y", "no")])]);
        let rendered = render_for_each("{{x}}", &to(&["a"]), Some(&vars));
        assert_eq!(rendered, Ok(vec!["{{y}}".to_owned()]));
    }

    #[test]
    fn an_error_names_what_to_add() {
        let error = TemplateError::MissingValue {
            recipient: "web-2222".to_owned(),
            name: "area".to_owned(),
        };
        assert_eq!(
            error.to_string(),
            "the message uses `{{area}}`, and `vars` has no `area` for `web-2222`. Add it under `web-2222` or under `*`."
        );
    }
}
