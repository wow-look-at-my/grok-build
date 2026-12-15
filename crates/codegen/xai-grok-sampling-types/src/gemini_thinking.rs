//! Gemini thought summaries on the Chat Completions dialect.

use serde_json::{Map, Value, json};

const OPEN_TAG: &str = "<thought>";
const CLOSE_TAG: &str = "</thought>";

/// The generation in a Gemini model id. A gateway prefix and a `models/`
/// prefix are read through. `None` is not a Gemini.
fn gemini_major(model: &str) -> Option<Option<u32>> {
    let name = model.rsplit('/').next()?.to_ascii_lowercase();
    let tail = name.strip_prefix("gemini")?;
    let digits: String = tail
        .trim_start_matches(['-', '_'])
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    Some(digits.parse().ok())
}

/// True when the id names a Gemini model.
pub fn is_gemini_model(model: &str) -> bool {
    gemini_major(model).is_some()
}

/// The `thinking_level` for an effort word. Gemini rejects a level the model
/// does not have, so each word maps to a level every model of its line has.
fn thinking_level(model: &str, effort: &str) -> &'static str {
    let name = model.to_ascii_lowercase();
    let deepest = if name.contains("neon") || name.contains("hydrogen") {
        "xhigh"
    } else {
        "high"
    };
    let two_levels = name.contains("gemini-3-pro");
    match effort {
        "minimal" | "low" => "low",
        "medium" if two_levels => "high",
        "medium" => "medium",
        "high" => "high",
        _ => deepest,
    }
}

/// The `thinking_budget` Gemini 2.x takes in place of a level.
fn thinking_budget(effort: &str) -> u32 {
    match effort {
        "minimal" | "low" => 1_024,
        "medium" => 8_192,
        _ => 24_576,
    }
}

/// Ask a Gemini model for its thought summaries. Returns true when the body
/// now asks for them, so the caller knows to split the reply.
///
/// Gemini refuses `reasoning_effort` beside a `thinking_config`, so the effort
/// moves into the config. An effort of `none` asks for no thinking, and a
/// `thinking_config` the caller wrote is the caller's: both stay as written.
pub fn request_thoughts(body: &mut Value) -> bool {
    let Some(object) = body.as_object_mut() else {
        return false;
    };
    let Some(model) = object
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_owned)
    else {
        return false;
    };
    let Some(major) = gemini_major(&model) else {
        return false;
    };

    let written = object
        .get("extra_body")
        .and_then(|extra| extra.get("google"))
        .and_then(|google| google.get("thinking_config"));
    if let Some(config) = written {
        return config.get("include_thoughts").and_then(Value::as_bool) == Some(true);
    }

    let effort = object
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if effort.as_deref() == Some("none") {
        return false;
    }

    let mut config = Map::new();
    config.insert("include_thoughts".into(), json!(true));
    if let Some(effort) = effort {
        object.remove("reasoning_effort");
        if major.is_some_and(|major| major < 3) {
            config.insert("thinking_budget".into(), json!(thinking_budget(&effort)));
        } else {
            config.insert(
                "thinking_level".into(),
                json!(thinking_level(&model, &effort)),
            );
        }
    }

    let extra = object
        .entry("extra_body")
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(extra) = extra.as_object_mut() else {
        return false;
    };
    let google = extra
        .entry("google")
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(google) = google.as_object_mut() else {
        return false;
    };
    google.insert("thinking_config".into(), Value::Object(config));
    true
}

/// One piece of streamed text, split into its thought part and its answer part.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SplitText {
    pub thought: String,
    pub answer: String,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// No answer text yet. A thought block may open here.
    #[default]
    BeforeAnswer,
    InThought,
    /// Answer text has begun. A tag from here on is the model's own text.
    InAnswer,
}

/// Moves the text between `<thought>` tags out of a streamed answer.
#[derive(Debug, Default)]
pub struct ThoughtTagSplitter {
    place: Place,
    held: String,
}

impl ThoughtTagSplitter {
    /// Split the next piece of the stream.
    pub fn push(&mut self, text: &str) -> SplitText {
        let mut out = SplitText::default();
        let mut rest = std::mem::take(&mut self.held);
        rest.push_str(text);

        loop {
            match self.place {
                Place::InAnswer => {
                    out.answer.push_str(&rest);
                    return out;
                }
                Place::InThought => {
                    if let Some(at) = rest.find(CLOSE_TAG) {
                        out.thought.push_str(&rest[..at]);
                        rest = rest[at + CLOSE_TAG.len()..].to_owned();
                        self.place = Place::BeforeAnswer;
                        continue;
                    }
                    let keep = tag_prefix_at_end(&rest, CLOSE_TAG);
                    out.thought.push_str(&rest[..rest.len() - keep]);
                    self.held = rest[rest.len() - keep..].to_owned();
                    return out;
                }
                Place::BeforeAnswer => {
                    let body = rest.trim_start();
                    if let Some(after) = body.strip_prefix(OPEN_TAG) {
                        rest = after.to_owned();
                        self.place = Place::InThought;
                        continue;
                    }
                    if OPEN_TAG.starts_with(body) {
                        // Blank so far, or the start of a tag: the next piece decides.
                        self.held = rest;
                        return out;
                    }
                    self.place = Place::InAnswer;
                }
            }
        }
    }

    /// The text still held when the stream ends. It never became a tag.
    pub fn finish(&mut self) -> SplitText {
        let held = std::mem::take(&mut self.held);
        match self.place {
            Place::InThought => SplitText {
                thought: held,
                answer: String::new(),
            },
            Place::BeforeAnswer | Place::InAnswer => SplitText {
                thought: String::new(),
                answer: held,
            },
        }
    }
}

/// Move the tagged thought text of a chunk from `content` to
/// `reasoning_content`. The chunk that ends the choice also gets the held text.
pub fn split_chunk(splitter: &mut ThoughtTagSplitter, chunk: &mut crate::ChatCompletionChunk) {
    for choice in &mut chunk.choices {
        let mut part = match choice.delta.content.take() {
            Some(text) => splitter.push(&text),
            None => SplitText::default(),
        };
        if choice.finish_reason.is_some() {
            let last = splitter.finish();
            part.thought.push_str(&last.thought);
            part.answer.push_str(&last.answer);
        }
        if !part.answer.is_empty() {
            choice.delta.content = Some(part.answer);
        }
        if !part.thought.is_empty() {
            choice
                .delta
                .reasoning_content
                .get_or_insert_default()
                .push_str(&part.thought);
        }
    }
}

/// The length of the longest end of `text` that is a proper start of `tag`.
fn tag_prefix_at_end(text: &str, tag: &str) -> usize {
    (1..tag.len())
        .rev()
        .find(|&len| text.ends_with(&tag[..len]))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(pieces: &[&str]) -> (String, String) {
        let mut splitter = ThoughtTagSplitter::default();
        let mut thought = String::new();
        let mut answer = String::new();
        let mut take = |part: SplitText| {
            thought.push_str(&part.thought);
            answer.push_str(&part.answer);
        };
        for piece in pieces {
            take(splitter.push(piece));
        }
        take(splitter.finish());
        (thought, answer)
    }

    #[test]
    fn a_thought_block_before_the_answer_is_moved_out() {
        let (thought, answer) = run(&["<thought>plan the reply", "</thought>Hello", " there"]);
        assert_eq!(thought, "plan the reply");
        assert_eq!(answer, "Hello there");
    }

    #[test]
    fn tags_cut_at_every_byte_still_split() {
        let whole = "<thought>one</thought>\n<thought>two</thought>answer <b>";
        let pieces: Vec<String> = whole.chars().map(String::from).collect();
        let pieces: Vec<&str> = pieces.iter().map(String::as_str).collect();
        let (thought, answer) = run(&pieces);
        assert_eq!(thought, "onetwo");
        assert_eq!(answer, "answer <b>");
    }

    #[test]
    fn a_tag_after_the_answer_began_is_answer_text() {
        let (thought, answer) = run(&["The tag is <thought>x</thought>."]);
        assert_eq!(thought, "");
        assert_eq!(answer, "The tag is <thought>x</thought>.");
    }

    #[test]
    fn text_that_only_looks_like_a_tag_start_is_kept() {
        let (thought, answer) = run(&["<tho", "rough> stays"]);
        assert_eq!(thought, "");
        assert_eq!(answer, "<thorough> stays");

        let (thought, answer) = run(&["<thought>a </tho", "rn> b </thought>c"]);
        assert_eq!(thought, "a </thorn> b ");
        assert_eq!(answer, "c");
    }

    #[test]
    fn text_held_at_the_end_of_the_stream_is_not_lost() {
        let (thought, answer) = run(&["<tho"]);
        assert_eq!((thought.as_str(), answer.as_str()), ("", "<tho"));

        let (thought, answer) = run(&["<thought>never closed </th"]);
        assert_eq!(
            (thought.as_str(), answer.as_str()),
            ("never closed </th", "")
        );
    }

    #[test]
    fn a_gemini_3_request_moves_the_effort_into_the_thinking_config() {
        let mut body = json!({ "model": "google/gemini-4-neon", "reasoning_effort": "xhigh" });
        assert!(request_thoughts(&mut body));
        assert_eq!(
            body,
            json!({
                "model": "google/gemini-4-neon",
                "extra_body": { "google": { "thinking_config": {
                    "include_thoughts": true, "thinking_level": "xhigh"
                } } }
            })
        );

        let mut body = json!({ "model": "gemini-3-pro-preview", "reasoning_effort": "medium" });
        assert!(request_thoughts(&mut body));
        assert_eq!(
            body.pointer("/extra_body/google/thinking_config/thinking_level"),
            Some(&json!("high"))
        );

        let mut body = json!({ "model": "gemini-3.1-flash-lite", "reasoning_effort": "max" });
        assert!(request_thoughts(&mut body));
        assert_eq!(
            body.pointer("/extra_body/google/thinking_config/thinking_level"),
            Some(&json!("high"))
        );
    }

    #[test]
    fn a_gemini_2_request_gets_a_budget_in_place_of_a_level() {
        let mut body = json!({ "model": "models/gemini-2.5-pro", "reasoning_effort": "medium" });
        assert!(request_thoughts(&mut body));
        assert_eq!(body.get("reasoning_effort"), None);
        assert_eq!(
            body.pointer("/extra_body/google/thinking_config"),
            Some(&json!({ "include_thoughts": true, "thinking_budget": 8192 }))
        );
    }

    #[test]
    fn a_request_with_no_effort_asks_for_thoughts_only() {
        let mut body = json!({ "model": "gemini-3-flash" });
        assert!(request_thoughts(&mut body));
        assert_eq!(
            body.pointer("/extra_body/google/thinking_config"),
            Some(&json!({ "include_thoughts": true }))
        );
    }

    #[test]
    fn requests_that_must_stay_as_written_are_not_changed() {
        for body in [
            json!({ "model": "gpt-5", "reasoning_effort": "high" }),
            json!({ "model": "gemini-2.5-flash", "reasoning_effort": "none" }),
            json!({ "model": "gemini-3-flash", "reasoning_effort": "low", "extra_body": {
				"google": { "thinking_config": { "thinking_budget": 512 } } } }),
        ] {
            let mut sent = body.clone();
            assert!(!request_thoughts(&mut sent), "{body}");
            assert_eq!(sent, body);
        }

        let written = json!({ "model": "gemini-3-flash", "extra_body": {
			"google": { "thinking_config": { "include_thoughts": true } } } });
        let mut sent = written.clone();
        assert!(
            request_thoughts(&mut sent),
            "the caller asked for thoughts itself"
        );
        assert_eq!(sent, written);
    }
}
