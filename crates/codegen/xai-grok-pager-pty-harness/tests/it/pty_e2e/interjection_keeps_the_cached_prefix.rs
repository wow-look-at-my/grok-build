//! PTY, over the Messages API: a message typed in a running turn must leave the cached part of the request as it was.
#![cfg(unix)]
#[allow(unused_imports)]
use super::common::*;
use xai_grok_test_support::{Conversation, MockToolCall, Tool};

const QUEUED_MARK: &str = "CACHE_QUEUED_MARK";
const SEND_NOW_MARK: &str = "CACHE_SEND_NOW_MARK";
const DONE: &str = "CACHE_ALL_DONE_MARK";

fn use_messages_model(content: &ContentController) {
    let grok_home = content.home().join(".grok");
    std::fs::create_dir_all(&grok_home).expect("create GROK_HOME");
    std::fs::write(
		grok_home.join("config.toml"),
		format!(
			"[model_providers.claude]\nbase_url = \"{}\"\napi_backend = \"messages\"\napi_key = \"sk-mock\"\nmodels_autodetect = false\n\n[model.opus]\nmodel = \"claude-opus-5-5\"\nmodel_provider = \"claude\"\n\n[models]\ndefault = \"opus\"\n",
			content.url()
		),
	)
	.expect("write config.toml");
}

fn shell(command: &str, description: &str, thinking: &str) -> MockToolCall {
    MockToolCall::new(
        Tool::Shell,
        json!({ "command": command, "description": description }),
    )
    .thinking(thinking)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; run with cargo test -p xai-grok-pager-pty-harness --test it -- --ignored"]
async fn an_interjection_keeps_the_cached_prefix() {
    let content = ContentController::start().await.expect("start content");
    use_messages_model(&content);
    content.server().set_keep_requests(true);
    content.server().set_conversations(vec![
        Conversation::nth(1)
            .calls([
                shell("/bin/sleep 6", "hold one", "the first step is slow"),
                shell("echo two", "step two", "the second step is quick"),
                shell("/bin/sleep 6", "hold three", "the third step is slow"),
                shell("echo four", "step four", "the fourth step is quick"),
            ])
            .reasoning("every step ran")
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

    let bodies = content.request_bodies();
    if let Ok(dir) = std::env::var("CACHE_PREFIX_DUMP_DIR") {
        for (index, body) in bodies.iter().enumerate() {
            std::fs::write(
                std::path::Path::new(&dir).join(format!("req{index:02}.json")),
                serde_json::to_vec_pretty(body).expect("serialize body"),
            )
            .expect("write body");
        }
    }
    harness.quit().expect("clean quit");
}
