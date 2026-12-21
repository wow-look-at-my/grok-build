//! Prompt helpers for the one-line summary on a "Sent to the model" row.

use xai_grok_tools::util::{ceil_char_boundary, truncate_bytes};

/// A message of one line, this long or shorter, shows whole on the collapsed row and gets no summary call.
pub(crate) const MODEL_INPUT_SHOWN_WHOLE_MAX_CHARS: usize = 100;
/// Room for the answer plus the thinking of a model that cannot turn it off.
pub(crate) const MODEL_INPUT_SUMMARY_MAX_OUTPUT_TOKENS: u32 = 2048;
const INPUT_HEAD_CHARS: usize = 8_000;
const INPUT_TAIL_CHARS: usize = 4_000;

/// The text to summarize, or `None` when the collapsed row can show the whole message.
pub(crate) fn summarizable_model_input(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if !text.contains('\n') && text.chars().count() <= MODEL_INPUT_SHOWN_WHOLE_MAX_CHARS {
        return None;
    }
    if text.len() <= INPUT_HEAD_CHARS + INPUT_TAIL_CHARS {
        return Some(text.to_string());
    }
    let head = truncate_bytes(text, INPUT_HEAD_CHARS);
    let tail_start = ceil_char_boundary(text, text.len() - INPUT_TAIL_CHARS);
    #[allow(clippy::string_slice)] // `ceil_char_boundary` returns a char boundary
    let tail = &text[tail_start..];
    Some(format!(
        "{head}\n\n[... middle of the message omitted ...]\n\n{tail}"
    ))
}

/// The user message sent to the summary model. `source` is the row's label, such as "background task".
pub(crate) fn model_input_summary_instruction(source: &str, text: &str) -> String {
    let mut out = format!(
        "A coding assistant's harness sent the message below to the model on its own. \
		 Its kind is \"{source}\". Write a terse gist of what the message tells the model: \
		 5 to 15 words, a fragment, like a commit subject.\n\n\
		 Style:\n\
		 - Lead with the fact or the order. Never \"This message\", \"The harness\", \"The model\".\n\
		 - Name the concrete thing: task, file, check, error, count.\n\
		 - One idea. No hedging.\n\n\
		 Examples:\n\
		 - A finished background build -> \"cargo build finished, 2 warnings in parser.rs\"\n\
		 - A stop gate about red CI -> \"CI red on lint job, fix before stopping\"\n\
		 - A todo reminder -> \"3 open todos, next is wire up retry flag\"\n\n\
		 Plain text only. No preamble, labels, markdown or quotes. Do not call tools.\n\n"
    );
    out.push_str("<message>\n");
    out.push_str(text);
    out.push_str("\n</message>");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_single_line_message_needs_no_summary() {
        assert_eq!(summarizable_model_input("  "), None);
        assert_eq!(summarizable_model_input("keep going"), None);
        let exact = "x".repeat(MODEL_INPUT_SHOWN_WHOLE_MAX_CHARS);
        assert_eq!(summarizable_model_input(&exact), None);
    }

    #[test]
    fn a_long_or_multi_line_message_gets_a_summary() {
        let long = "x".repeat(MODEL_INPUT_SHOWN_WHOLE_MAX_CHARS + 1);
        assert_eq!(
            summarizable_model_input(&long).as_deref(),
            Some(long.as_str())
        );
        assert_eq!(
            summarizable_model_input("CI is red\nfix it").as_deref(),
            Some("CI is red\nfix it")
        );
    }

    #[test]
    fn a_huge_message_keeps_its_head_and_its_tail() {
        let text = format!(
            "START\n{}\nEND",
            "é".repeat(INPUT_HEAD_CHARS + INPUT_TAIL_CHARS)
        );
        let cut = summarizable_model_input(&text).expect("long enough");
        assert!(cut.starts_with("START"));
        assert!(cut.ends_with("END"));
        assert!(cut.contains("middle of the message omitted"));
        assert!(cut.len() < text.len());
    }

    #[test]
    fn instruction_names_the_source_and_carries_the_message() {
        let text = model_input_summary_instruction("background task", "build done\n0 errors");
        assert!(text.contains("\"background task\""));
        assert!(text.ends_with("<message>\nbuild done\n0 errors\n</message>"));
        assert!(text.contains("5 to 15 words"));
    }
}
