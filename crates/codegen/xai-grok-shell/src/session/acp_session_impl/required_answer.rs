//! Required-answer mode: a question the user asks mid-turn gets a text reply before any more tool calls. The reply does not end the turn.

use super::*;

/// The longest part of the question that a tool failure quotes.
const QUOTED_QUESTION_MAX_CHARS: usize = 400;
/// An empty reply is not an answer. After this many, the turn ends as it would without the mode.
const MAX_EMPTY_REPLIES: u32 = 2;

/// Follows the question into the conversation, so the model answers before it calls a tool.
pub(crate) const QUESTION_ASKED_REMINDER: &str = "The user asked a question while you were working. \
     Answer it now, in a plain text reply with no tool calls. Every tool call fails until you do. \
     The user did not ask you to stop. After your reply the turn continues and tools work again, \
     so you pick the work back up where you left it.";

/// Sent after the answer when the model was in the middle of work.
pub(crate) const RESUME_WORK_REMINDER: &str = "Your reply to the user's question was delivered. \
     The question was not a request to stop or to change course. Continue the work you were \
     doing before it, now. Do not ask whether to continue. If that work was already complete, \
     say so in one line.";

/// Sent when the model replies with no text and no tool call while an answer is owed.
pub(crate) const EMPTY_REPLY_REMINDER: &str = "Your reply was empty. The user's question still \
     has no answer. Answer it now, in a plain text reply with no tool calls.";

/// What a reply with no tool call did to an owed answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReplyStep {
    /// No answer was owed.
    NotOwed,
    /// The reply is the answer. `resume_work` says the model was mid-work when the question came.
    Answered { resume_work: bool },
    /// The reply had no text. `give_up` says the empty replies ran out.
    Unanswered { give_up: bool },
}

#[derive(Debug)]
struct Owed {
    question: String,
    resume_work: bool,
    empty_replies: u32,
}

/// The answer the model owes the user, if any. Lives for one turn.
#[derive(Debug, Default)]
pub(crate) struct RequiredAnswer(parking_lot::Mutex<Option<Owed>>);

impl RequiredAnswer {
    /// The user asked `question`. A second question while one is owed joins the first.
    pub(crate) fn owe(&self, question: &str) {
        let mut state = self.0.lock();
        match state.as_mut() {
            Some(owed) => {
                owed.question.push('\n');
                owed.question.push_str(question);
            }
            None => {
                *state = Some(Owed {
                    question: question.to_string(),
                    resume_work: true,
                    empty_replies: 0,
                });
            }
        }
    }

    /// The question arrived after the model's last reply of the turn. No work waits behind the answer.
    pub(crate) fn model_had_stopped(&self) {
        if let Some(owed) = self.0.lock().as_mut() {
            owed.resume_work = false;
        }
    }

    pub(crate) fn is_owed(&self) -> bool {
        self.0.lock().is_some()
    }

    pub(crate) fn clear(&self) {
        *self.0.lock() = None;
    }

    /// The failure text for a tool call made while an answer is owed.
    pub(crate) fn tool_failure(&self) -> Option<String> {
        let state = self.0.lock();
        let owed = state.as_ref()?;
        let quoted: String = owed
            .question
            .chars()
            .take(QUOTED_QUESTION_MAX_CHARS)
            .collect();
        Some(format!(
            "Not run. The user asked a question while you were working, and it has no answer \
             yet:\n\n{quoted}\n\nReply to the user in plain text, with no tool calls. Tools work \
             again after that reply and the turn continues. Send this call again then, if you \
             still need it."
        ))
    }

    /// The model replied with no tool call. `has_text` says the reply holds visible text.
    pub(crate) fn on_reply(&self, has_text: bool) -> ReplyStep {
        let mut state = self.0.lock();
        let Some(owed) = state.as_mut() else {
            return ReplyStep::NotOwed;
        };
        if has_text {
            let resume_work = owed.resume_work;
            *state = None;
            return ReplyStep::Answered { resume_work };
        }
        owed.empty_replies += 1;
        let give_up = owed.empty_replies > MAX_EMPTY_REPLIES;
        if give_up {
            *state = None;
        }
        ReplyStep::Unanswered { give_up }
    }
}

/// Whether `text` holds a sentence that ends as a question: with `?`, or with
/// `/` (a `?` typed without shift) when the sentence reads as a question.
pub(crate) fn asks_question(text: &str) -> bool {
    prose_lines(text)
        .iter()
        .any(|line| question_mark_ends_a_sentence(line) || slash_ends_a_question(line))
}

/// The lines of `text` that are the user's own prose. A fenced block and a `>` quote are dropped.
/// An inline code span becomes one word, so a `?` inside it is not read.
fn prose_lines(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut in_fence = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence || trimmed.starts_with('>') || trimmed.is_empty() {
            continue;
        }
        lines.push(without_code_spans(trimmed));
    }
    lines
}

fn without_code_spans(line: &str) -> String {
    let parts: Vec<&str> = line.split('`').collect();
    let mut out = String::with_capacity(line.len());
    for (index, part) in parts.iter().enumerate() {
        let after_a_backtick = index % 2 == 1;
        // An odd part is a span only when a second backtick closes it.
        if after_a_backtick && index + 1 < parts.len() {
            out.push_str("code");
            continue;
        }
        if after_a_backtick {
            out.push('`');
        }
        out.push_str(part);
    }
    out
}

fn is_closer(c: char) -> bool {
    matches!(c, ')' | ']' | '"' | '\'' | '”' | '’' | '*' | '_')
}

/// Characters that mark a token as code, a pattern or a URL query, not a word.
fn is_code_char(c: char) -> bool {
    matches!(
        c,
        '*' | '\\' | '[' | '{' | '^' | '$' | '|' | '=' | '&' | '<' | '>'
    )
}

fn question_mark_ends_a_sentence(line: &str) -> bool {
    let chars: Vec<char> = line.chars().collect();
    chars
        .iter()
        .enumerate()
        .any(|(at, c)| *c == '?' && mark_ends_a_sentence(&chars, at))
}

fn is_mark(c: &char) -> bool {
    matches!(c, '?' | '!')
}

fn mark_ends_a_sentence(chars: &[char], at: usize) -> bool {
    let Some((head, tail)) = chars.split_at_checked(at) else {
        return false;
    };
    // A sentence end has only more marks and closers before the next space.
    let mut rest = tail
        .iter()
        .skip_while(|c| is_mark(c))
        .skip_while(|c| is_closer(**c));
    let ends_line = match rest.next() {
        None => true,
        Some(next) if !next.is_whitespace() => return false,
        Some(_) => rest.all(|c| c.is_whitespace()),
    };
    let earlier_marks = head.iter().rev().take_while(|c| is_mark(c)).count();
    let Some((before_marks, _)) = head.split_at_checked(head.len() - earlier_marks) else {
        return false;
    };
    // A line of marks alone ("?", "??") asks for a reply.
    let Some(before) = before_marks.last() else {
        return ends_line;
    };
    if before.is_whitespace() {
        // "is it done ?" ends the line. "x ? y : z" does not.
        return ends_line && before_marks.iter().any(|c| c.is_alphanumeric());
    }
    if !(before.is_alphanumeric() || matches!(before, ')' | ']' | '"' | '\'' | '”' | '’' | '%'))
    {
        return false;
    }
    let token = before_marks
        .rsplit(|c| c.is_whitespace())
        .next()
        .unwrap_or(before_marks);
    !token.iter().any(|c| is_code_char(*c))
}

/// A line that ends `word/` is a question only when its last clause starts like one.
/// Without that check, a directory name at the end of a line reads as a question.
fn slash_ends_a_question(line: &str) -> bool {
    let line = line.trim();
    let Some(body) = line.strip_suffix('/') else {
        return false;
    };
    let last_word = body.rsplit(char::is_whitespace).next().unwrap_or_default();
    let is_plain_word = !last_word.is_empty()
        && last_word
            .chars()
            .all(|c| c.is_alphabetic() || matches!(c, '\'' | '’'));
    if !is_plain_word {
        return false;
    }
    let sentence = last_sentence(body);
    if sentence.split_whitespace().count() < 2 {
        return false;
    }
    let clause = sentence.rsplit([',', ';', ':']).next().unwrap_or(sentence);
    starts_like_a_question(clause)
}

/// The text after the last sentence end in `line`.
fn last_sentence(line: &str) -> &str {
    let mut sentence = line;
    for end in [". ", "! ", "? "] {
        if let Some((_, tail)) = sentence.rsplit_once(end) {
            sentence = tail;
        }
    }
    sentence
}

const FILLER_WORDS: &[&str] = &[
    "hey", "so", "wait", "and", "or", "but", "ok", "okay", "also", "well", "um", "hmm", "oh",
    "btw", "actually", "then", "now", "sorry",
];

const QUESTION_STARTS: &[&str] = &[
    "what", "whats", "whatre", "whatd", "why", "whys", "how", "hows", "howd", "who", "whos",
    "whom", "whose", "when", "whens", "where", "wheres", "whered", "which", "wtf", "is", "isnt",
    "are", "arent", "am", "was", "wasnt", "were", "werent", "does", "doesnt", "did", "didnt",
    "can", "cant", "could", "couldnt", "would", "wouldnt", "should", "shouldnt", "will", "wont",
    "has", "hasnt", "havent",
];

/// "do" and "have" also start an order ("do it in src/"), so they need a subject after them.
const NEEDS_SUBJECT: &[&str] = &["do", "have"];
const SUBJECTS: &[&str] = &["you", "we", "i", "they"];

fn starts_like_a_question(text: &str) -> bool {
    let mut words = text
        .split_whitespace()
        .map(|word| {
            word.chars()
                .filter(|c| c.is_alphabetic())
                .flat_map(char::to_lowercase)
                .collect::<String>()
        })
        .filter(|word| !word.is_empty())
        .skip_while(|word| FILLER_WORDS.contains(&word.as_str()));
    let Some(first) = words.next() else {
        return false;
    };
    if QUESTION_STARTS.contains(&first.as_str()) {
        return true;
    }
    NEEDS_SUBJECT.contains(&first.as_str())
        && words
            .next()
            .is_some_and(|second| SUBJECTS.contains(&second.as_str()))
}

impl SessionActor {
    /// Record the questions among `texts`, the user messages a drain put in
    /// the conversation.
    pub(super) fn note_mid_turn_questions(&self, texts: &[String]) {
        let questions: Vec<&String> = texts.iter().filter(|text| asks_question(text)).collect();
        if questions.is_empty() || !crate::util::config::required_answer_enabled() {
            return;
        }
        for question in &questions {
            self.required_answer.owe(question);
        }
        xai_grok_telemetry::unified_log::info(
            "shell.required_answer.owed",
            Some(self.session_info.id.0.as_ref()),
            Some(serde_json::json!({ "questions": questions.len() })),
        );
        self.push_system_reminder(QUESTION_ASKED_REMINDER);
    }

    /// Fail every call in `tool_calls` while an answer is owed. Returns the calls when none is.
    pub(super) async fn fail_tool_calls_while_answer_owed(
        &self,
        tool_calls: Vec<crate::sampling::types::ToolCallResponse>,
    ) -> Result<Option<Vec<crate::sampling::types::ToolCallResponse>>, acp::Error> {
        let Some(failure) = self.required_answer.tool_failure() else {
            return Ok(Some(tool_calls));
        };
        xai_grok_telemetry::unified_log::info(
            "shell.required_answer.tool_calls_failed",
            Some(self.session_info.id.0.as_ref()),
            Some(serde_json::json!({ "tool_calls": tool_calls.len() })),
        );
        for call in tool_calls {
            // The client needs the call registered before it can show the failure.
            let tool_call_id = acp::ToolCallId::new(std::sync::Arc::from(call.id.clone()));
            let raw_input =
                serde_json::from_str::<serde_json::Value>(&call.function.arguments).ok();
            self.send_update(
                acp::SessionUpdate::ToolCall(
                    acp::ToolCall::new(tool_call_id.clone(), call.function.name.clone())
                        .kind(acp::ToolKind::Other)
                        .status(acp::ToolCallStatus::Pending)
                        .raw_input(raw_input)
                        .meta(self.stamp_tool_meta(None, &call.function.name, None)),
                ),
                None,
            )
            .await;
            self.handle_tool_not_executed(&call.id, &tool_call_id, failure.clone())
                .await?;
        }
        Ok(None)
    }

    /// The model replied with no tool call. Returns whether the turn loop must make another request.
    pub(super) fn continue_after_reply(&self, reply_has_text: bool) -> bool {
        match self.required_answer.on_reply(reply_has_text) {
            ReplyStep::NotOwed
            | ReplyStep::Answered { resume_work: false }
            | ReplyStep::Unanswered { give_up: true } => false,
            ReplyStep::Answered { resume_work: true } => {
                xai_grok_telemetry::unified_log::info(
                    "shell.required_answer.resumed",
                    Some(self.session_info.id.0.as_ref()),
                    None,
                );
                self.push_system_reminder(RESUME_WORK_REMINDER);
                true
            }
            ReplyStep::Unanswered { give_up: false } => {
                self.push_system_reminder(EMPTY_REPLY_REMINDER);
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sentence_that_ends_with_a_question_mark_is_a_question() {
        for text in [
            "hey what's xyz for?",
            "why??",
            "really?!",
            "is it done ?",
            "?",
            "did you mean `foo`?",
            "can you call foo()?",
            "First do this. Then what happens? Thanks.",
            "(is that right?)",
            "\"is that right?\"",
            "keep going\n\nalso which branch is this?",
            "is 50% enough?",
        ] {
            assert!(asks_question(text), "{text:?} is a question");
        }
    }

    #[test]
    fn a_slash_typed_for_a_question_mark_is_a_question() {
        for text in [
            "hey what's xyz for/",
            "is it broken/",
            "so the thing, what is it for/",
            "is this right, or should it be in docs/",
            "do you know why/",
            "Stop that. How does it work/",
        ] {
            assert!(asks_question(text), "{text:?} is a question");
        }
    }

    #[test]
    fn a_query_string_a_path_and_code_are_not_questions() {
        for text in [
            "see https://example.com/search?q=rust&page=2",
            "run curl 'http://host/path?x=1'",
            "open https://example.com/?",
            "let v = map.get(k)?;",
            "x ? y : z",
            "match a.*? lazily",
            "the pattern is [a-z]? here",
            "ls file?.txt",
            "look in src/",
            "cd crates/codegen/",
            "use and/or",
            "https://example.com/",
            "the config is in etc/",
            "put it where the tests are, under tests/",
            "do it in src/",
            "when it finishes, move it to dist/",
            "```\nwhat?\n```",
            "> is this quoted?",
            "rename `what?` to `which`",
            "no question here.",
            "",
        ] {
            assert!(!asks_question(text), "{text:?} is not a question");
        }
    }

    #[test]
    fn tool_calls_fail_from_the_question_to_the_answer() {
        let answer = RequiredAnswer::default();
        assert_eq!(answer.tool_failure(), None);
        assert_eq!(answer.on_reply(true), ReplyStep::NotOwed);

        answer.owe("what's xyz for?");
        let failure = answer
            .tool_failure()
            .expect("an owed answer fails a tool call");
        assert!(failure.contains("what's xyz for?"), "{failure}");
        assert!(answer.tool_failure().is_some(), "it fails every call");

        assert_eq!(
            answer.on_reply(true),
            ReplyStep::Answered { resume_work: true }
        );
        assert_eq!(answer.tool_failure(), None);
        assert_eq!(answer.on_reply(true), ReplyStep::NotOwed);
    }

    #[test]
    fn a_question_after_the_last_reply_resumes_nothing() {
        let answer = RequiredAnswer::default();
        answer.owe("is it done?");
        answer.model_had_stopped();
        assert_eq!(
            answer.on_reply(true),
            ReplyStep::Answered { resume_work: false }
        );
    }

    #[test]
    fn an_empty_reply_is_not_an_answer() {
        let answer = RequiredAnswer::default();
        answer.owe("is it done?");
        for _ in 0..MAX_EMPTY_REPLIES {
            assert_eq!(
                answer.on_reply(false),
                ReplyStep::Unanswered { give_up: false }
            );
            assert!(answer.is_owed());
        }
        assert_eq!(
            answer.on_reply(false),
            ReplyStep::Unanswered { give_up: true }
        );
        assert!(!answer.is_owed());
    }

    #[test]
    fn a_long_question_is_quoted_in_part() {
        let answer = RequiredAnswer::default();
        answer.owe(&format!("{}?", "é".repeat(QUOTED_QUESTION_MAX_CHARS * 2)));
        let failure = answer.tool_failure().unwrap();
        assert!(failure.chars().filter(|c| *c == 'é').count() == QUOTED_QUESTION_MAX_CHARS);
    }
}
