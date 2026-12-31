//! PTY, over the Messages API: a message typed in a running turn must leave the cached part of the request as it was.
#![cfg(unix)]
#[allow(unused_imports)]
use super::common::*;
use xai_grok_test_support::{Conversation, MockToolCall, Tool};

const QUEUED_MARK: &str = "CACHE_QUEUED_MARK";
const SEND_NOW_MARK: &str = "CACHE_SEND_NOW_MARK";
const DONE: &str = "CACHE_ALL_DONE_MARK";
const SECOND_DONE: &str = "CACHE_SECOND_TURN_MARK";
const THIRD_DONE: &str = "CACHE_THIRD_TURN_MARK";

/// The API the session talks to the model on.
#[derive(Clone, Copy, PartialEq)]
enum Wire {
    /// The API of the mock's own model.
    Default,
    /// A Gemini behind a gateway, which is a Chat Completions model.
    ChatCompletions,
    Messages,
}

impl Wire {
    fn configure(self, content: &ContentController) {
        let (api, model) = match self {
            Wire::Default => return,
            Wire::ChatCompletions => ("chat_completions", "google/gemini-4-neon"),
            Wire::Messages => ("messages", "claude-opus-5-5"),
        };
        let grok_home = content.home().join(".grok");
        std::fs::create_dir_all(&grok_home).expect("create GROK_HOME");
        std::fs::write(
            grok_home.join("config.toml"),
            format!(
                "[model_providers.gateway]\nbase_url = \"{}\"\napi_backend = \"{api}\"\napi_key = \"sk-mock\"\nmodels_autodetect = false\n\n[model.main]\nmodel = \"{model}\"\nmodel_provider = \"gateway\"\n\n[models]\ndefault = \"main\"\n",
                content.url()
            ),
        )
        .expect("write config.toml");
    }

    /// A shell call with text before it. The mock scripts a thinking block on the Messages API only.
    fn shell_saying(self, command: &str, description: &str, text: String) -> MockToolCall {
        let call = MockToolCall::new(
            Tool::Shell,
            json!({ "command": command, "description": description }),
        )
        .narrated(text);
        if self == Wire::Messages {
            call.thinking(format!("{description} is next"))
        } else {
            call
        }
    }

    fn shell(self, command: &str, description: &str) -> MockToolCall {
        self.shell_saying(command, description, format!("I run {description}."))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; run with cargo test -p xai-grok-pager-pty-harness --test it -- --ignored"]
async fn an_interjection_keeps_the_cached_prefix_over_messages() {
    interjections_and_later_turns(Wire::Messages).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; run with cargo test -p xai-grok-pager-pty-harness --test it -- --ignored"]
async fn an_interjection_keeps_the_cached_prefix() {
    interjections_and_later_turns(Wire::Default).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; run with cargo test -p xai-grok-pager-pty-harness --test it -- --ignored"]
async fn an_interjection_keeps_the_cached_prefix_over_chat_completions() {
    interjections_and_later_turns(Wire::ChatCompletions).await;
}

async fn interjections_and_later_turns(wire: Wire) {
    let content = ContentController::start().await.expect("start content");
    wire.configure(&content);
    content.server().set_keep_requests(true);
    content.server().set_conversations(vec![
        Conversation::nth(1)
            .calls([
                wire.shell("/bin/sleep 6", "hold one"),
                wire.shell("echo two", "step two"),
                wire.shell("/bin/sleep 6", "hold three"),
                wire.shell("echo four", "step four"),
            ])
            .reply(DONE)
            .calls([wire.shell("echo five", "step five")])
            .reply(SECOND_DONE)
            .reply(THIRD_DONE),
    ]);

    let binary = pager_binary().expect("resolve pager binary");
    let mut harness = PtyHarness::spawn_with_content_in_dir(
        &binary,
        DEFAULT_ROWS,
        DEFAULT_COLS,
        &content,
        &["--yolo", "--trust"],
        Some(content.home()),
    )
    .expect("spawn pager");
    harness
        .wait_for_text(WELCOME_SCREEN_SENTINEL, WELCOME_TIMEOUT)
        .expect("welcome");
    harness
        .inject_keys(format!("{PROMPT}\r").as_bytes())
        .expect("submit prompt");

    harness
        .wait_for_text("hold one", Duration::from_secs(45))
        .unwrap_or_else(|_| panic!("first hold never started\n{}", harness.screen_contents()));
    harness.update(Duration::from_millis(500));
    harness
        .inject_keys(format!("{QUEUED_MARK} also read the log").as_bytes())
        .expect("type the queued message");
    harness.update(Duration::from_millis(300));
    harness.inject_keys(b"\r").expect("queue the message");

    harness
        .wait_for_text("hold three", Duration::from_secs(45))
        .unwrap_or_else(|_| panic!("third hold never started\n{}", harness.screen_contents()));
    harness.update(Duration::from_millis(500));
    harness
        .inject_keys(format!("{SEND_NOW_MARK} and keep it short").as_bytes())
        .expect("type the send-now message");
    harness.update(Duration::from_millis(300));
    harness.inject_keys(CTRL_ENTER).expect("send now");

    harness
        .wait_for_text(DONE, Duration::from_secs(90))
        .unwrap_or_else(|_| {
            panic!(
                "the turn never finished\nscreen:\n{}\n{}",
                harness.screen_contents(),
                dump_non_system_messages(&content.request_bodies())
            )
        });
    harness.update(Duration::from_secs(2));

    for (prompt, done) in [
        ("now run the fifth step", SECOND_DONE),
        ("and say that it is over", THIRD_DONE),
    ] {
        harness
            .inject_keys(format!("{prompt}\r").as_bytes())
            .expect("submit a later prompt");
        harness
            .wait_for_text(done, Duration::from_secs(90))
            .unwrap_or_else(|_| {
                panic!(
                    "a later turn never finished\nscreen:\n{}\n{}",
                    harness.screen_contents(),
                    dump_non_system_messages(&content.request_bodies())
                )
            });
        harness.update(Duration::from_secs(2));
    }

    assert_each_request_extends_the_last(&content);
    harness.quit().expect("clean quit");
}

/// The parts of a request that a provider's prompt cache reads in order.
struct CachedParts {
    system: String,
    tools: String,
    settings: String,
    items: Vec<String>,
}

/// A cache mark moves with every request and is no part of the cached text.
fn without_cache_marks(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => serde_json::Value::Object(
            map.iter()
                .filter(|(key, _)| key.as_str() != "cache_control")
                .map(|(key, value)| (key.clone(), without_cache_marks(value)))
                .collect(),
        ),
        serde_json::Value::Array(values) => {
            serde_json::Value::Array(values.iter().map(without_cache_marks).collect())
        }
        other => other.clone(),
    }
}

fn is_system_role(message: &serde_json::Value) -> bool {
    matches!(message["role"].as_str(), Some("system" | "developer"))
}

fn cached_parts(body: &serde_json::Value) -> CachedParts {
    let body = without_cache_marks(body);
    // A change to one of these settings changes the cached text of the messages.
    let settings = json!({
        "tool_choice": body["tool_choice"],
        "thinking": body["thinking"],
        "effort": body["output_config"]["effort"],
        "reasoning": body["reasoning"],
        "reasoning_effort": body["reasoning_effort"],
        "model": body["model"],
    })
    .to_string();
    let messages = body["messages"]
        .as_array()
        .or_else(|| body["input"].as_array())
        .cloned()
        .unwrap_or_default();
    let (system_messages, rest): (Vec<_>, Vec<_>) = messages.into_iter().partition(is_system_role);
    // One Messages block is one cache position, so a longer message does not hide a changed block.
    let items = rest
        .iter()
        .flat_map(|message| match message["content"].as_array() {
            Some(blocks) if body.get("system").is_some() => blocks
                .iter()
                .map(|block| json!([message["role"], block]).to_string())
                .collect::<Vec<_>>(),
            _ => vec![message.to_string()],
        })
        .collect();
    CachedParts {
        system: json!([body["system"], body["instructions"], system_messages]).to_string(),
        tools: body["tools"].to_string(),
        settings,
        items,
    }
}

fn first_difference(before: &str, after: &str) -> String {
    let at = before
        .bytes()
        .zip(after.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    let show = |text: &str| {
        let from = (0..=at.min(text.len()))
            .rev()
            .find(|&i| text.is_char_boundary(i))
            .unwrap_or(0);
        text.get(from..)
            .unwrap_or_default()
            .chars()
            .take(240)
            .collect::<String>()
    };
    format!(
        "byte {at}\n  before: {}\n  after:  {}",
        show(before),
        show(after)
    )
}

/// Every foreground request of the first conversation must start with the whole request before it.
/// A provider reads its cache up to the first byte that changed, so one changed byte at the head costs the whole prompt.
fn assert_each_request_extends_the_last(content: &ContentController) {
    let requests = content
        .server()
        .conversation(1)
        .expect("the first conversation")
        .requests();
    let parts: Vec<CachedParts> = requests
        .iter()
        .filter_map(|entry| entry.body.as_ref())
        .map(cached_parts)
        .collect();
    assert!(
        parts.len() >= 4,
        "the run must make several model requests, got {}",
        parts.len()
    );
    for (index, pair) in parts.windows(2).enumerate() {
        let [before, after] = pair else { continue };
        let request = index + 2;
        assert!(
            before.system == after.system,
            "request {request} changed the system prompt at {}",
            first_difference(&before.system, &after.system)
        );
        assert!(
            before.tools == after.tools,
            "request {request} changed the tool list at {}",
            first_difference(&before.tools, &after.tools)
        );
        assert!(
            before.settings == after.settings,
            "request {request} changed a setting that the cache depends on\n  before: {}\n  after:  {}",
            before.settings,
            after.settings
        );
        let kept = before
            .items
            .iter()
            .zip(&after.items)
            .take_while(|(a, b)| a == b)
            .count();
        assert!(
            kept == before.items.len(),
            "request {request} changed message {kept} of the {} that request {} sent\n  before: {}\n  after:  {}",
            before.items.len(),
            request - 1,
            before
                .items
                .get(kept)
                .map_or("", String::as_str)
                .chars()
                .take(400)
                .collect::<String>(),
            after
                .items
                .get(kept)
                .map_or("(no such message)", String::as_str)
                .chars()
                .take(400)
                .collect::<String>(),
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; run with cargo test -p xai-grok-pager-pty-harness --test it -- --ignored"]
async fn a_send_now_that_cuts_a_stream_keeps_the_cached_prefix_over_messages() {
    send_now_cuts_a_stream(Wire::Messages).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; run with cargo test -p xai-grok-pager-pty-harness --test it -- --ignored"]
async fn a_send_now_that_cuts_a_stream_keeps_the_cached_prefix() {
    send_now_cuts_a_stream(Wire::Default).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; run with cargo test -p xai-grok-pager-pty-harness --test it -- --ignored"]
async fn a_send_now_that_cuts_a_stream_keeps_the_cached_prefix_over_chat_completions() {
    send_now_cuts_a_stream(Wire::ChatCompletions).await;
}

async fn send_now_cuts_a_stream(wire: Wire) {
    const SLOW: &str = "CACHE_SLOW_STREAM_MARK";
    let content = ContentController::start().await.expect("start content");
    wire.configure(&content);
    content.server().set_keep_requests(true);
    content.set_chunk_delay(Some(Duration::from_millis(150)));
    content.server().set_conversations(vec![
        Conversation::nth(1)
            .calls([
                wire.shell("echo one", "step one"),
                wire.shell_saying("echo two", "step two", slow_turn_text(SLOW)),
                wire.shell("echo three", "step three"),
                wire.shell("echo four", "step four"),
            ])
            .reply(DONE),
    ]);

    let binary = pager_binary().expect("resolve pager binary");
    let mut harness = PtyHarness::spawn_with_content_in_dir(
        &binary,
        DEFAULT_ROWS,
        DEFAULT_COLS,
        &content,
        &["--yolo", "--trust"],
        Some(content.home()),
    )
    .expect("spawn pager");
    harness
        .wait_for_text(WELCOME_SCREEN_SENTINEL, WELCOME_TIMEOUT)
        .expect("welcome");
    harness
        .inject_keys(format!("{PROMPT}\r").as_bytes())
        .expect("submit prompt");

    harness
        .wait_for_text(SLOW, Duration::from_secs(60))
        .unwrap_or_else(|_| panic!("slow stream never started\n{}", harness.screen_contents()));
    harness
        .inject_keys(format!("{SEND_NOW_MARK} and keep it short").as_bytes())
        .expect("type the send-now message");
    harness.update(Duration::from_millis(300));
    harness.inject_keys(CTRL_ENTER).expect("send now");

    harness
        .wait_for_text(DONE, Duration::from_secs(120))
        .unwrap_or_else(|_| {
            panic!(
                "the turn never finished\nscreen:\n{}\n{}",
                harness.screen_contents(),
                dump_non_system_messages(&content.request_bodies())
            )
        });
    harness.update(Duration::from_secs(2));
    assert_each_request_extends_the_last(&content);
    harness.quit().expect("clean quit");
}
