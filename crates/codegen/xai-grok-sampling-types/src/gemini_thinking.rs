//! Gemini thought summaries on the Chat Completions dialect.

use serde_json::{Map, Value, json};

/// Each open tag with its close tag. A whole-message reply uses `<think>`.
const TAGS: [(&str, &str); 2] = [("<thought>", "</thought>"), ("<think>", "</think>")];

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

/// True when OpenRouter serves the request: a gateway names it in the model id,
/// and a direct request names it in the host.
fn is_openrouter(model: &str, url: &str) -> bool {
    model.split('/').any(|part| part == "openrouter") || url.contains("://openrouter.ai/")
}

/// Ask a Gemini model for its thought summaries. Returns true when the body
/// now asks for them, so the caller knows to split the reply.
///
/// Gemini refuses `reasoning_effort` beside a `thinking_config`, so the effort
/// moves into the config. An effort of `none` asks for no thinking, and a
/// `thinking_config` the caller wrote is the caller's: both stay as written.
///
/// OpenRouter takes the effort in `reasoning` and returns thoughts in their own
/// field, so its replies need no split.
pub fn request_thoughts(body: &mut Value, url: &str) -> bool {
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

    if is_openrouter(&model, url) {
        if let Some(effort) = effort {
            object.remove("reasoning_effort");
            object
                .entry("reasoning")
                .or_insert_with(|| json!({ "effort": thinking_level(&model, &effort) }));
        }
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

/// The signature Gemini documents for a function call it did not make.
const SKIP_SIGNATURE: &str = "skip_thought_signature_validator";

fn has_thought_signature(call: &Value) -> bool {
    [
        "/extra_content/google/thought_signature",
        "/provider_specific_fields/thought_signature",
    ]
    .iter()
    .any(|path| {
        call.pointer(path)
            .and_then(Value::as_str)
            .is_some_and(|signature| !signature.is_empty())
    })
}

/// Give the first tool call of each assistant message a thought signature when
/// it has none. A call from another model, or one this client wrote into the
/// history, has none. Returns the number of calls it changed.
pub fn fill_thought_signatures(body: &mut Value) -> usize {
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !matches!(gemini_major(model), Some(major) if major.is_none_or(|major| major >= 3)) {
        return 0;
    }
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return 0;
    };
    let mut filled = 0;
    for message in messages {
        // The turn's own entries hold the real signature.
        if message
            .get("reasoning_details")
            .and_then(Value::as_array)
            .is_some_and(|details| !details.is_empty())
        {
            continue;
        }
        let Some(call) = message
            .get_mut("tool_calls")
            .and_then(Value::as_array_mut)
            .and_then(|calls| calls.first_mut())
        else {
            continue;
        };
        if has_thought_signature(call) {
            continue;
        }
        let Some(call) = call.as_object_mut() else {
            continue;
        };
        let extra = call
            .entry("extra_content")
            .or_insert_with(|| Value::Object(Map::new()));
        if !extra.is_object() {
            *extra = Value::Object(Map::new());
        }
        let google = extra
            .as_object_mut()
            .expect("set to an object above")
            .entry("google")
            .or_insert_with(|| Value::Object(Map::new()));
        if !google.is_object() {
            *google = Value::Object(Map::new());
        }
        google
            .as_object_mut()
            .expect("set to an object above")
            .insert("thought_signature".into(), json!(SKIP_SIGNATURE));
        filled += 1;
    }
    filled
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

/// Moves the text between `<thought>` or `<think>` tags out of a streamed answer.
#[derive(Debug, Default)]
pub struct ThoughtTagSplitter {
    place: Place,
    held: String,
    /// The close tag of the open block.
    close: &'static str,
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
                    if let Some(at) = rest.find(self.close) {
                        out.thought.push_str(&rest[..at]);
                        rest = rest[at + self.close.len()..].to_owned();
                        self.place = Place::BeforeAnswer;
                        continue;
                    }
                    let keep = tag_prefix_at_end(&rest, self.close);
                    out.thought.push_str(&rest[..rest.len() - keep]);
                    self.held = rest[rest.len() - keep..].to_owned();
                    return out;
                }
                Place::BeforeAnswer => {
                    let body = rest.trim_start();
                    if let Some((after, close)) = TAGS
                        .iter()
                        .find_map(|(open, close)| Some((body.strip_prefix(open)?, *close)))
                    {
                        rest = after.to_owned();
                        self.close = close;
                        self.place = Place::InThought;
                        continue;
                    }
                    if TAGS.iter().any(|(open, _)| open.starts_with(body)) {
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
    const GATEWAY: &str = "https://gateway.example/v1/chat/completions";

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

    /// Parse each chunk as it comes off the wire, split it, and join the parts.
    fn run_chunks(chunks: &[Value]) -> (String, String) {
        let mut splitter = ThoughtTagSplitter::default();
        let mut thought = String::new();
        let mut answer = String::new();
        for choices in chunks {
            let mut chunk: crate::ChatCompletionChunk = serde_json::from_value(json!({
                "id": "x", "object": "chat.completion.chunk", "created": 0,
                "model": "google/gemini-4-neon", "choices": choices,
            }))
            .expect("chunk parses");
            split_chunk(&mut splitter, &mut chunk);
            for choice in chunk.choices {
                thought.push_str(choice.delta.reasoning_content.as_deref().unwrap_or(""));
                answer.push_str(choice.delta.content.as_deref().unwrap_or(""));
            }
        }
        (thought, answer)
    }

    fn flagged(text: &str) -> Value {
        json!([{ "index": 0, "delta": { "role": "assistant", "content": text,
            "extra_content": { "google": { "thought": true } } } }])
    }

    fn plain(text: &str) -> Value {
        json!([{ "index": 0, "delta": { "role": "assistant", "content": text } }])
    }

    #[test]
    fn a_streamed_chunk_flagged_as_thought_is_thought_text() {
        let (thought, answer) = run_chunks(&[
            flagged("**Calculating Ball's Cost**\n\nI'm focused on the algebra.\n\n"),
            plain("To find the cost of the ball,"),
            plain(" let $x$ be the cost."),
        ]);
        assert_eq!(
            thought,
            "**Calculating Ball's Cost**\n\nI'm focused on the algebra.\n\n"
        );
        assert_eq!(answer, "To find the cost of the ball, let $x$ be the cost.");
    }

    #[test]
    fn a_thought_chunk_before_a_tool_call_leaves_no_answer() {
        let (thought, answer) = run_chunks(&[
            flagged("**Planning Seattle trip**\n\n"),
            json!([{ "index": 0, "delta": { "role": "assistant", "tool_calls": [{
                "index": 0, "id": "call_1", "type": "function",
                "extra_content": { "google": { "thought_signature": "AY89" } },
                "function": { "name": "get_weather", "arguments": "{\"city\":\"Seattle\"}" },
            }] } }]),
            json!([{ "index": 0, "delta": { "role": "assistant", "content": "",
                "extra_content": { "google": { "thought_signature": "AY89" } } },
                "finish_reason": "tool_calls" }]),
        ]);
        assert_eq!(thought, "**Planning Seattle trip**\n\n");
        assert_eq!(answer, "");
    }

    #[test]
    fn a_whole_message_splits_on_its_think_tags() {
        let message = |content: &str, finish: &str| {
            json!([{ "index": 0, "finish_reason": finish, "message": {
                "role": "assistant", "content": content,
                "extra_content": { "google": { "thought": true, "thought_signature": "AY89" } },
            } }])
        };
        let (thought, answer) = run_chunks(&[message(
            "<think>\n**My Thought Process**\n\nthe ball costs $0.05.\n\n \n</think>\n\nLet $x$ be the cost.",
            "stop",
        )]);
        assert_eq!(
            thought,
            "\n**My Thought Process**\n\nthe ball costs $0.05.\n\n \n"
        );
        assert_eq!(answer, "\n\nLet $x$ be the cost.");

        let (thought, answer) = run_chunks(&[message(
            "<think>\n**My Internal Monologue**\n\n\n</think>\n\n",
            "tool_calls",
        )]);
        assert_eq!(thought, "\n**My Internal Monologue**\n\n\n");
        assert_eq!(answer, "\n\n");
    }

    #[test]
    fn a_think_block_closes_only_on_its_own_tag() {
        let (thought, answer) = run(&["<thi", "nk>a </thought> b</th", "ink>c"]);
        assert_eq!(thought, "a </thought> b");
        assert_eq!(answer, "c");
    }

    #[test]
    fn a_gemini_3_request_moves_the_effort_into_the_thinking_config() {
        let mut body = json!({ "model": "google/gemini-4-neon", "reasoning_effort": "xhigh" });
        assert!(request_thoughts(&mut body, GATEWAY));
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
        assert!(request_thoughts(&mut body, GATEWAY));
        assert_eq!(
            body.pointer("/extra_body/google/thinking_config/thinking_level"),
            Some(&json!("high"))
        );

        let mut body = json!({ "model": "gemini-3.1-flash-lite", "reasoning_effort": "max" });
        assert!(request_thoughts(&mut body, GATEWAY));
        assert_eq!(
            body.pointer("/extra_body/google/thinking_config/thinking_level"),
            Some(&json!("high"))
        );
    }

    #[test]
    fn an_openrouter_request_carries_the_effort_in_reasoning() {
        for (model, url) in [
            ("openrouter/google/gemini-4-neon", GATEWAY),
            (
                "google/gemini-4-neon",
                "https://openrouter.ai/api/v1/chat/completions",
            ),
        ] {
            let mut body = json!({ "model": model, "reasoning_effort": "xhigh" });
            assert!(!request_thoughts(&mut body, url));
            assert_eq!(
                body,
                json!({ "model": model, "reasoning": { "effort": "xhigh" } })
            );
        }

        let mut body = json!({
            "model": "openrouter/google/gemini-4-neon",
            "reasoning_effort": "xhigh",
            "reasoning": { "effort": "low" }
        });
        request_thoughts(&mut body, GATEWAY);
        assert_eq!(
            body,
            json!({
                "model": "openrouter/google/gemini-4-neon",
                "reasoning": { "effort": "low" }
            }),
            "a configured reasoning object wins"
        );
    }

    #[test]
    fn a_gemini_2_request_gets_a_budget_in_place_of_a_level() {
        let mut body = json!({ "model": "models/gemini-2.5-pro", "reasoning_effort": "medium" });
        assert!(request_thoughts(&mut body, GATEWAY));
        assert_eq!(body.get("reasoning_effort"), None);
        assert_eq!(
            body.pointer("/extra_body/google/thinking_config"),
            Some(&json!({ "include_thoughts": true, "thinking_budget": 8192 }))
        );
    }

    #[test]
    fn a_request_with_no_effort_asks_for_thoughts_only() {
        let mut body = json!({ "model": "gemini-3-flash" });
        assert!(request_thoughts(&mut body, GATEWAY));
        assert_eq!(
            body.pointer("/extra_body/google/thinking_config"),
            Some(&json!({ "include_thoughts": true }))
        );
    }

    #[test]
    fn a_tool_call_with_no_signature_gets_the_skip_signature() {
        let real = json!({ "google": { "thought_signature": "CpcHAdHtim9" } });
        let mut body = json!({ "model": "google/gemini-3-pro-preview", "messages": [
            { "role": "user", "content": "hi" },
            { "role": "assistant", "content": "", "tool_calls": [
                { "id": "a", "type": "function", "function": { "name": "f", "arguments": "{}" } },
                { "id": "b", "type": "function", "function": { "name": "f", "arguments": "{}" } },
            ] },
            { "role": "tool", "tool_call_id": "a", "content": "ok" },
            { "role": "assistant", "content": "", "tool_calls": [
                { "id": "c", "type": "function", "function": { "name": "f", "arguments": "{}" },
                  "extra_content": real },
            ] },
            { "role": "assistant", "content": "", "tool_calls": [
                { "id": "d", "type": "function", "function": { "name": "f", "arguments": "{}" },
                  "provider_specific_fields": { "thought_signature": "sig" } },
            ] },
        ] });
        assert_eq!(fill_thought_signatures(&mut body), 1);
        assert_eq!(
            body.pointer("/messages/1/tool_calls/0/extra_content/google/thought_signature"),
            Some(&json!(SKIP_SIGNATURE))
        );
        // Gemini signs only the first call of a parallel step.
        assert_eq!(body.pointer("/messages/1/tool_calls/1/extra_content"), None);
        assert_eq!(
            body.pointer("/messages/3/tool_calls/0/extra_content"),
            Some(&real)
        );
        assert_eq!(body.pointer("/messages/4/tool_calls/0/extra_content"), None);
    }

    #[test]
    fn a_turn_that_carries_its_reasoning_details_gets_no_skip_signature() {
        let mut body = json!({ "model": "google/gemini-4-neon", "messages": [
            { "role": "assistant", "content": "",
              "reasoning_details": [{ "type": "reasoning.encrypted", "data": "c2ln" }],
              "tool_calls": [
                { "id": "a", "type": "function", "function": { "name": "f", "arguments": "{}" } },
            ] },
        ] });
        assert_eq!(fill_thought_signatures(&mut body), 0);
        assert_eq!(body.pointer("/messages/0/tool_calls/0/extra_content"), None);
    }

    #[test]
    fn only_gemini_3_and_later_get_the_skip_signature() {
        for model in ["gpt-5", "gemini-2.5-pro", "claude-opus-4-6"] {
            let body = json!({ "model": model, "messages": [
                { "role": "assistant", "content": "", "tool_calls": [
                    { "id": "a", "type": "function",
                      "function": { "name": "f", "arguments": "{}" } },
                ] },
            ] });
            let mut sent = body.clone();
            assert_eq!(fill_thought_signatures(&mut sent), 0, "{model}");
            assert_eq!(sent, body);
        }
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
            assert!(!request_thoughts(&mut sent, GATEWAY), "{body}");
            assert_eq!(sent, body);
        }

        let written = json!({ "model": "gemini-3-flash", "extra_body": {
			"google": { "thinking_config": { "include_thoughts": true } } } });
        let mut sent = written.clone();
        assert!(
            request_thoughts(&mut sent, GATEWAY),
            "the caller asked for thoughts itself"
        );
        assert_eq!(sent, written);
    }
}
