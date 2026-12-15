//! Runs the built binary in chat mode against a mock provider, once per API
//! dialect.

use xai_grok_test_support::mock_server::LogEntry;
use xai_grok_test_support::*;

const PROVIDER_KEY: &str = "chat-provider-key";
const MODEL: &str = "chat-model";
const REPLY: &str = "CHAT_REPLY_MARKER";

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

/// Runs one headless turn from `launch_dir`. No `--cwd` is passed, so the binary picks the session directory.
async fn run(
    sandbox: &TestSandbox,
    launch_dir: &std::path::Path,
    extra: &[&str],
) -> HeadlessResult {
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
    .current_dir(launch_dir)
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped())
    .kill_on_drop(true);
    run_headless_in_sandbox_borrowed(cmd, sandbox).await
}

/// One stored session: its id, the directory it runs in, its kind and its message count.
#[derive(Debug)]
struct Stored {
    id: String,
    cwd: std::path::PathBuf,
    kind: Option<String>,
    messages: u64,
}

/// Every session the sandbox stored, read from the `summary.json` files.
fn stored_sessions(sandbox: &TestSandbox) -> Vec<Stored> {
    let root = sandbox.grok_home().join("sessions");
    let mut found = Vec::new();
    for cwd_dir in std::fs::read_dir(&root).into_iter().flatten().flatten() {
        for session_dir in std::fs::read_dir(cwd_dir.path())
            .into_iter()
            .flatten()
            .flatten()
        {
            let Ok(text) = std::fs::read_to_string(session_dir.path().join("summary.json")) else {
                continue;
            };
            let summary: serde_json::Value =
                serde_json::from_str(&text).expect("summary.json is JSON");
            found.push(Stored {
                id: summary["info"]["id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                cwd: summary["info"]["cwd"].as_str().unwrap_or_default().into(),
                kind: summary["session_kind"].as_str().map(str::to_owned),
                messages: summary["num_messages"].as_u64().unwrap_or(0),
            });
        }
    }
    found
}

fn canonical(path: &std::path::Path) -> std::path::PathBuf {
    dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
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

    let home = canonical(sandbox.home());
    let project = canonical(sandbox.workspace());
    assert_ne!(home, project);

    // A chat session started inside a project runs from the home directory, with the agent's tools.
    let chat_id = uuid::Uuid::now_v7().to_string();
    let label = format!("{api_backend} chat");
    let result = run(
        &sandbox,
        &project,
        &["--chat", "--yolo", "--session-id", &chat_id],
    )
    .await;
    assert_headless_success(&result, &label, Some(&provider));
    assert!(
        result.stdout.contains(REPLY),
        "{label}: the reply must reach stdout:\n{}",
        result.stdout
    );
    let chat_bodies = inference_bodies(&provider);
    assert!(
        chat_bodies.iter().any(carries_tools),
        "{label}: a chat session keeps the agent's tools; bodies:\n{chat_bodies:#?}"
    );
    let stored = stored_sessions(&sandbox);
    let [chat] = stored.as_slice() else {
        panic!("{label}: expected one stored session, got {stored:#?}");
    };
    assert_eq!(chat.id, chat_id);
    assert_eq!(
        canonical(&chat.cwd),
        home,
        "{label}: a chat session must run from the home directory, not the launch directory"
    );
    assert_eq!(chat.kind.as_deref(), Some("chat"));
    let first_turn_messages = chat.messages;

    // `--chat -c` finds that chat from any directory, because no chat belongs to a project.
    let elsewhere = project.join("some").join("subdirectory");
    std::fs::create_dir_all(&elsewhere).expect("create a second launch directory");
    let label = format!("{api_backend} continued chat");
    let result = run(&sandbox, &elsewhere, &["--chat", "--yolo", "--continue"]).await;
    assert_headless_success(&result, &label, Some(&provider));
    let stored = stored_sessions(&sandbox);
    let [chat] = stored.as_slice() else {
        panic!("{label}: the turn must go to the same session, got {stored:#?}");
    };
    assert_eq!(chat.id, chat_id);
    assert!(
        chat.messages > first_turn_messages,
        "{label}: the continued turn must be stored in the same session: {chat:?}"
    );

    // A Build session of the same setup runs in the launch directory and is not a chat.
    let build_id = uuid::Uuid::now_v7().to_string();
    let label = format!("{api_backend} build");
    let result = run(&sandbox, &project, &["--yolo", "--session-id", &build_id]).await;
    assert_headless_success(&result, &label, Some(&provider));
    let stored = stored_sessions(&sandbox);
    let build = stored
        .iter()
        .find(|s| s.id == build_id)
        .unwrap_or_else(|| panic!("{label}: the Build session must be stored: {stored:#?}"));
    assert_eq!(canonical(&build.cwd), project);
    assert_ne!(build.kind.as_deref(), Some("chat"));

    // Chat mode does not open a Build session.
    let label = format!("{api_backend} chat refuses build");
    let result = run(&sandbox, &project, &["--chat", "--resume", &build_id]).await;
    assert!(
        !result.status.success(),
        "{label}: resuming a Build session under --chat must fail; stdout:\n{}",
        result.stdout
    );
    assert!(
        result
            .stderr
            .contains("cannot open a local Build session while --chat is active"),
        "{label}: the refusal must say why; stderr:\n{}",
        result.stderr
    );
}

#[tokio::test]
async fn a_chat_session_runs_from_home_on_chat_completions() {
    chat_round("chat_completions").await;
}

#[tokio::test]
async fn a_chat_session_runs_from_home_on_messages() {
    chat_round("messages").await;
}

#[tokio::test]
async fn a_chat_session_runs_from_home_on_responses() {
    chat_round("responses").await;
}
