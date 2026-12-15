//! Runs the built binary in chat mode against a mock provider, once per API
//! dialect.

use xai_grok_test_support::mock_server::LogEntry;
use xai_grok_test_support::*;

const PROVIDER_KEY: &str = "chat-provider-key";
const MODEL: &str = "chat-model";
const REPLY: &str = "CHAT_REPLY_MARKER";
/// A sentence of the chat agent's system prompt.
const CHAT_PROMPT_MARKER: &str = "You have no tools in this conversation";

/// Adds the provider to the endpoint allowlist the sandbox already carries.
fn allow(sandbox: &mut TestSandbox, origin: &str) {
    let authority = origin
        .split_once("://")
        .map_or(origin, |(_, rest)| rest)
        .to_owned();
    let current = sandbox
        .env()
        .into_iter()
        .find(|(k, _)| k == "GROK_ALLOWED_ENDPOINTS")
        .map(|(_, v)| v.to_string_lossy().into_owned());
    let allowed = match current {
        Some(existing) if !existing.is_empty() => format!("{existing},{authority}"),
        _ => authority,
    };
    sandbox.set_env("GROK_ALLOWED_ENDPOINTS", allowed);
}

fn is_inference(entry: &LogEntry) -> bool {
    entry.method == "POST"
        && ["chat/completions", "/responses", "/messages"]
            .iter()
            .any(|path| entry.path.contains(path))
}

/// The bodies of the model requests the provider received, in order.
fn inference_bodies(provider: &MockInferenceServer) -> Vec<serde_json::Value> {
    provider
        .requests()
        .into_iter()
        .filter(is_inference)
        .filter_map(|entry| entry.body)
        .collect()
}

fn carries_tools(body: &serde_json::Value) -> bool {
    body.get("tools")
        .and_then(|tools| tools.as_array())
        .is_some_and(|tools| !tools.is_empty())
}

async fn run(sandbox: &TestSandbox, extra: &[&str]) -> HeadlessResult {
    let mut cmd = tokio::process::Command::new(grok_binary());
    cmd.args([
        "-p",
        "say hi",
        "--max-turns",
        "1",
        "--output-format",
        "json",
    ])
    .args(extra)
    .arg("--cwd")
    .arg(sandbox.workspace())
    .current_dir(sandbox.workspace())
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped())
    .kill_on_drop(true);
    run_headless_in_sandbox_borrowed(cmd, sandbox).await
}

/// Every model request of a chat turn has the chat prompt and no tool.
fn assert_chat_requests(label: &str, provider: &MockInferenceServer, bodies: &[serde_json::Value]) {
    assert!(
        !bodies.is_empty(),
        "{label}: the provider must receive a model request; log:\n{}",
        provider.request_log_summary()
    );
    for body in bodies {
        assert!(
            !carries_tools(body),
            "{label}: a chat request must carry no tool, got:\n{body:#}"
        );
    }
    assert!(
        bodies
            .iter()
            .any(|body| body.to_string().contains(CHAT_PROMPT_MARKER)),
        "{label}: the chat prompt must reach the provider; bodies:\n{bodies:#?}"
    );
}

async fn chat_round(api_backend: &str) {
    let provider = MockInferenceServer::start_with_models(vec![
        MockModelEntry::new(MODEL).with_api_backend(api_backend),
    ])
    .await
    .expect("start provider mock");
    provider.set_keep_requests(true);
    provider.set_response(REPLY);

    let mut sandbox = TestSandbox::builder().git().build();
    allow(&mut sandbox, &provider.origin());
    std::fs::write(
        sandbox.grok_home().join("config.toml"),
        format!(
            "[models]\ndefault = \"chatp/{MODEL}\"\n\n[model_providers.chatp]\n\
             base_url = \"{origin}/v1\"\napi_key = \"{PROVIDER_KEY}\"\n",
            origin = provider.origin()
        ),
    )
    .expect("write config.toml");

    // A chat session.
    let session_id = uuid::Uuid::now_v7().to_string();
    let label = format!("{api_backend} chat");
    let result = run(&sandbox, &["--chat", "--session-id", &session_id]).await;
    assert_headless_success(&result, &label, Some(&provider));
    assert!(
        result.stdout.contains(REPLY),
        "{label}: the reply must reach stdout:\n{}",
        result.stdout
    );
    let chat_bodies = inference_bodies(&provider);
    assert_chat_requests(&label, &provider, &chat_bodies);

    // The stored session stays a chat when it is resumed without the flag.
    let label = format!("{api_backend} resumed chat");
    let result = run(&sandbox, &["--resume", &session_id]).await;
    assert_headless_success(&result, &label, Some(&provider));
    let resumed_bodies = inference_bodies(&provider).split_off(chat_bodies.len());
    assert_chat_requests(&label, &provider, &resumed_bodies);

    // A Build session of the same setup does carry tools, so the checks above can fail.
    let label = format!("{api_backend} build");
    let seen = chat_bodies.len() + resumed_bodies.len();
    let result = run(&sandbox, &["--yolo"]).await;
    assert_headless_success(&result, &label, Some(&provider));
    let build_bodies = inference_bodies(&provider).split_off(seen);
    assert!(
        build_bodies.iter().any(carries_tools),
        "{label}: a Build request must carry tools; bodies:\n{build_bodies:#?}"
    );
    assert!(
        !build_bodies
            .iter()
            .any(|body| body.to_string().contains(CHAT_PROMPT_MARKER)),
        "{label}: a Build session must not get the chat prompt"
    );
}

#[tokio::test]
async fn chat_mode_sends_no_tools_on_chat_completions() {
    chat_round("chat_completions").await;
}

#[tokio::test]
async fn chat_mode_sends_no_tools_on_messages() {
    chat_round("messages").await;
}

#[tokio::test]
async fn chat_mode_sends_no_tools_on_responses() {
    chat_round("responses").await;
}
