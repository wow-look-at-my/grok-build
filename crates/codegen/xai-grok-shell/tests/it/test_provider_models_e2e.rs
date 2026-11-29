//! Runs the built binary against one `[model_providers.<id>]` setup: the provider lists its models.

use xai_grok_test_support::mock_server::LogEntry;
use xai_grok_test_support::*;

const PROVIDER_KEY: &str = "internal-provider-key";

/// The provider lists these. `slug-a` and `slug-b` also have a config block.
fn listed_models() -> Vec<MockModelEntry> {
    ["slug-a", "slug-b", "slug-c", "slug-d"]
        .into_iter()
        .map(MockModelEntry::new)
        .collect()
}

fn write_config(sandbox: &TestSandbox, provider_url: &str, default: Option<&str>) {
    let default = default
        .map(|d| format!("[models]\ndefault = \"{d}\"\n\n"))
        .unwrap_or_default();
    std::fs::write(
        sandbox.grok_home().join("config.toml"),
        format!(
            r#"{default}[model_providers.internal]
base_url = "{provider_url}"
api_key = "{PROVIDER_KEY}"

[model.my-model]
model = "slug-a"
model_provider = "internal"
context_window = 200000

[model.tuned-b]
model = "slug-b"
model_provider = "internal"
temperature = 0.2
"#
        ),
    )
    .expect("write config.toml");
}

/// Adds `authority` to the endpoint allowlist the sandbox already carries.
fn allow(sandbox: &mut TestSandbox, url: &str) {
    let authority = url
        .split_once("://")
        .map_or(url, |(_, rest)| rest)
        .split('/')
        .next()
        .unwrap_or_default()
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

async fn run_prompt(sandbox: &TestSandbox, model: Option<&str>) -> HeadlessResult {
    let mut cmd = tokio::process::Command::new(grok_binary());
    cmd.args(["-p", "say hi", "--yolo", "--max-turns", "1"]);
    if let Some(model) = model {
        cmd.args(["--model", model]);
    }
    cmd.args(["--output-format", "json"])
        .arg("--cwd")
        .arg(sandbox.workspace())
        .current_dir(sandbox.workspace())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    run_headless_in_sandbox_borrowed(cmd, sandbox).await
}

fn is_inference(e: &LogEntry) -> bool {
    e.method == "POST"
        && ["chat/completions", "/responses", "/messages"]
            .iter()
            .any(|p| e.path.contains(p))
}

/// The slugs the provider received, in order, from the request bodies.
fn inference_slugs(server: &MockInferenceServer) -> Vec<String> {
    server
        .request_bodies()
        .iter()
        .filter_map(|b| b.get("model").and_then(|m| m.as_str()).map(str::to_owned))
        .collect()
}

/// The first-party URLs point at a trap server, the way the default pointed
/// them at cli-chat-proxy. A model the user took from the provider must never
/// send its prompt there.
#[tokio::test]
async fn provider_listed_and_configured_models_send_only_to_the_provider() {
    let provider = MockInferenceServer::start_with_models(listed_models())
        .await
        .expect("start provider mock");
    let trap = MockInferenceServer::start().await.expect("start trap mock");

    // (model flag, slug the provider must receive)
    let cases = [
        (None, "slug-c"),
        (Some("my-model"), "slug-a"),
        (Some("tuned-b"), "slug-b"),
        (Some("internal/slug-d"), "slug-d"),
    ];
    for (model, slug) in cases {
        let mut sandbox = TestSandbox::builder().git().build();
        sandbox.set_mock_url(trap.url());
        allow(&mut sandbox, &provider.url());
        write_config(&sandbox, &provider.url(), Some("internal/slug-c"));

        let before = inference_slugs(&provider).len();
        let result = run_prompt(&sandbox, model).await;
        assert_headless_success(&result, &format!("model {model:?}"), Some(&provider));

        let sent = inference_slugs(&provider);
        assert!(
            sent[before..].iter().any(|s| s == slug),
            "model {model:?} must send slug {slug} to the provider; provider requests:\n{}",
            provider.request_log_summary()
        );
        let leaked: Vec<_> = trap.requests().into_iter().filter(is_inference).collect();
        assert!(
            leaked.is_empty(),
            "model {model:?} sent a prompt to the first-party URL; trap requests:\n{}\nleaked bodies:\n{:#?}",
            trap.request_log_summary(),
            leaked.iter().map(|e| &e.body).collect::<Vec<_>>()
        );
        for stream in [&result.stdout, &result.stderr] {
            assert!(
                !stream.contains("cli-chat-proxy"),
                "model {model:?} named cli-chat-proxy:\n{stream}"
            );
        }
    }
}

/// The provider lists an effort menu with no default, and nothing picks an
/// effort. The prompt must still carry one: no effort sends no thinking on the
/// Messages API. Only an explicit `none` turns reasoning off.
#[tokio::test]
async fn an_effort_capable_model_sends_an_effort_when_none_was_chosen() {
    let menu = ["none", "low", "medium", "high"]
        .into_iter()
        .map(serde_json::Value::from)
        .collect();
    let provider = MockInferenceServer::start_with_models(vec![
        MockModelEntry::new("effort-model")
            .with_supports_reasoning_effort(true)
            .with_reasoning_efforts(menu),
    ])
    .await
    .expect("start provider mock");
    let mut sandbox = TestSandbox::builder().git().build();
    allow(&mut sandbox, &provider.url());
    std::fs::write(
        sandbox.grok_home().join("config.toml"),
        format!(
            r#"[models]
default = "internal/effort-model"

[model_providers.internal]
base_url = "{url}"
api_key = "{PROVIDER_KEY}"
"#,
            url = provider.url()
        ),
    )
    .expect("write config.toml");

    let result = run_prompt(&sandbox, None).await;
    assert_headless_success(&result, "effort-capable default", Some(&provider));

    let bodies = provider.request_bodies();
    let sent = bodies
        .iter()
        .rev()
        .find(|b| b.get("model").and_then(|m| m.as_str()) == Some("effort-model"))
        .unwrap_or_else(|| {
            panic!(
                "the prompt must reach the provider:\n{}",
                provider.request_log_summary()
            )
        });
    let effort = sent.get("reasoning_effort").and_then(|e| e.as_str());
    assert!(
        effort.is_some_and(|e| e != "none"),
        "an effort-capable model must send a real effort when none was chosen, got {effort:?}; body:\n{sent:#}"
    );
}

/// The model slugs that reached the provider on one API path.
fn slugs_on(server: &MockInferenceServer, path: &str) -> Vec<String> {
    server
        .requests()
        .into_iter()
        .filter(|e| e.method == "POST" && e.path.contains(path))
        .filter_map(|e| {
            e.body
                .and_then(|b| b.get("model").and_then(|m| m.as_str()).map(str::to_owned))
        })
        .collect()
}

/// Providers share one gateway URL and pin different APIs. Each catalog holds
/// only the models its API serves: the Claude under Messages, the other model
/// under Chat Completions.
#[tokio::test]
async fn providers_on_one_url_route_each_model_to_the_api_that_serves_it() {
    let provider = MockInferenceServer::start_with_models(vec![
        MockModelEntry::new("claude-fable-5"),
        MockModelEntry::new("gpt-6"),
    ])
    .await
    .expect("start provider mock");
    let config = format!(
        r#"[model_providers.gw-messages]
base_url = "{url}"
api_key = "{PROVIDER_KEY}"
api_backend = "messages"

[model_providers.gw-chat]
base_url = "{url}"
api_key = "{PROVIDER_KEY}"
api_backend = "chat_completions"
"#,
        url = provider.url()
    );

    for (model, path, slug) in [
        ("gw-messages/claude-fable-5", "/messages", "claude-fable-5"),
        ("gw-chat/gpt-6", "chat/completions", "gpt-6"),
    ] {
        let mut sandbox = TestSandbox::builder().git().build();
        allow(&mut sandbox, &provider.url());
        std::fs::write(sandbox.grok_home().join("config.toml"), &config)
            .expect("write config.toml");
        let result = run_prompt(&sandbox, Some(model)).await;
        assert_headless_success(&result, model, Some(&provider));
        assert!(
            slugs_on(&provider, path).iter().any(|s| s == slug),
            "{model} must send {slug} on {path}; provider requests:\n{}",
            provider.request_log_summary()
        );
    }

    // The Messages provider does not list `gpt-6`, so no prompt reaches the Messages route with it.
    let mut sandbox = TestSandbox::builder().git().build();
    allow(&mut sandbox, &provider.url());
    std::fs::write(sandbox.grok_home().join("config.toml"), &config).expect("write config.toml");
    let _ = run_prompt(&sandbox, Some("gw-messages/gpt-6")).await;
    assert!(
        !slugs_on(&provider, "/messages")
            .iter()
            .any(|s| s == "gpt-6"),
        "gpt-6 was sent on the Messages API; provider requests:\n{}",
        provider.request_log_summary()
    );
    assert!(
        !slugs_on(&provider, "chat/completions")
            .iter()
            .any(|s| s == "claude-fable-5"),
        "claude-fable-5 was sent on Chat Completions; provider requests:\n{}",
        provider.request_log_summary()
    );
}

/// No first-party URL is set and no default is named. The session must start
/// on a provider model, because the built-in models have nowhere to go.
#[tokio::test]
async fn with_no_first_party_url_the_default_is_a_provider_model() {
    let provider = MockInferenceServer::start_with_models(listed_models())
        .await
        .expect("start provider mock");
    let mut sandbox = TestSandbox::builder().git().build();
    allow(&mut sandbox, &provider.url());
    write_config(&sandbox, &provider.url(), None);

    let result = run_prompt(&sandbox, None).await;
    assert_headless_success(&result, "no first-party url", Some(&provider));

    let sent = inference_slugs(&provider);
    assert!(
        sent.iter()
            .any(|s| ["slug-a", "slug-b", "slug-c", "slug-d"].contains(&s.as_str())),
        "the prompt must reach the provider; provider requests:\n{}",
        provider.request_log_summary()
    );
    for stream in [&result.stdout, &result.stderr] {
        assert!(
            !stream.contains("cli-chat-proxy") && !stream.contains("not in the catalog"),
            "startup picked a model that cannot answer:\n{stream}"
        );
    }
}
