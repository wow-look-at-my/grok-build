//! A subagent turn past its auto-compact threshold compacts, whatever the two-pass flag says.
use super::support::*;
use super::*;
use std::sync::Arc;
use std::time::Duration;
use xai_grok_test_support::MockInferenceServer;

/// `SessionActor` turn futures overflow the default test thread stack.
fn block_on_session(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(f)
        .expect("spawn large-stack test thread")
        .join()
        .expect("test thread");
}

fn current_thread_local<F>(f: F)
where
    F: std::future::Future<Output = ()> + 'static,
{
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");
    tokio::task::LocalSet::new().block_on(&rt, f);
}

const CONTEXT_WINDOW: u64 = 100_000;

/// A subagent-shaped actor on the Chat Completions backend of `server`, with the two-pass flag set to `two_pass`.
async fn subagent_actor(server: &MockInferenceServer, two_pass: bool) -> Arc<SessionActor> {
    let sampling_cfg = xai_grok_sampler::SamplerConfig {
        api_key: Some("test-key".to_string()),
        base_url: server.url(),
        model: "test".to_string(),
        api_backend: xai_grok_sampling_types::ApiBackend::ChatCompletions,
        context_window: CONTEXT_WINDOW,
        max_retries: Some(0),
        idle_timeout_secs: Some(30),
        ..Default::default()
    };
    let (sampler_event_tx, sampler_event_rx) =
        tokio::sync::mpsc::unbounded_channel::<xai_grok_sampler::SamplingEvent>();
    let sampler_handle = xai_grok_sampler::SamplerActor::spawn(
        sampling_cfg,
        xai_grok_sampler::RetryPolicy {
            max_retries: 0,
            ..Default::default()
        },
        sampler_event_tx,
    );
    let (gateway_tx, gateway_rx) =
        tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
    drain_gateway(gateway_rx);
    let (persistence_tx, persistence_rx) = tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
    drain_persistence(persistence_rx);
    let mut actor = create_test_actor(0, CONTEXT_WINDOW, 85, gateway_tx, persistence_tx).await;
    actor.sampler_handle = sampler_handle;
    actor.startup_hints.is_subagent = true;
    {
        let mut agent = actor.agent.borrow_mut();
        agent.compaction_policy_mut().two_pass_enabled = two_pass;
    }
    let mut cfg = actor
        .chat_state_handle
        .get_sampling_config()
        .await
        .expect("test actor has sampling config");
    cfg.base_url = server.url();
    cfg.api_backend = xai_grok_sampling_types::ApiBackend::ChatCompletions;
    cfg.model = "test".to_string();
    actor.chat_state_handle.update_sampling_config(cfg);
    let mut creds = actor.chat_state_handle.get_credentials().await;
    creds.api_key = Some("test-key".to_string());
    actor.chat_state_handle.update_credentials(creds);
    actor
        .workspace_ops
        .bind_local_session(
            &actor.session_id_string(),
            actor.tool_context.cwd.as_path().to_path_buf(),
            actor.tool_context.hunk_tracker_handle.clone(),
            actor.agent.borrow().tool_bridge().toolset(),
            None,
        )
        .expect("bind_local_session");
    let actor = Arc::new(actor);
    {
        let drainer = actor.clone();
        let mut sampler_event_rx = sampler_event_rx;
        xai_spawn::spawn_local(async move {
            while let Some(event) = sampler_event_rx.recv().await {
                drainer.handle_sampling_event(event).await;
            }
        });
    }
    actor
}

async fn run_prompt(actor: &Arc<SessionActor>, prompt_id: &str) -> PromptTurnResult {
    *actor
        .current_prompt_id
        .lock()
        .expect("current_prompt_id mutex poisoned") = Some(prompt_id.to_string());
    let prompt_blocks = vec![acp::ContentBlock::Text(acp::TextContent::new(
        "continue the task".to_string(),
    ))];
    tokio::time::timeout(
        Duration::from_secs(60),
        actor.handle_prompt(
            prompt_id,
            prompt_blocks,
            PromptMode::Agent,
            None,
            None,
            None,
            None,
            true,
            false,
            None,
            None,
            None,
        ),
    )
    .await
    .expect("turn must finish within timeout")
}

async fn seed_over_threshold(actor: &SessionActor) -> usize {
    use xai_grok_sampling_types::ConversationItem;
    let filler = "x".repeat(8_000);
    let mut conv = vec![ConversationItem::system("you are a subagent")];
    for i in 0..22 {
        conv.push(ConversationItem::user(format!("u{i} {filler}")));
        conv.push(ConversationItem::assistant(format!("a{i} {filler}")));
    }
    let len = conv.len();
    actor.chat_state_handle.replace_conversation(conv);
    let total = actor.chat_state_handle.get_estimated_total_tokens().await;
    assert!(
        total > CONTEXT_WINDOW * 85 / 100,
        "seed must exceed the threshold: {total}"
    );
    len
}

fn assert_subagent_turn_compacts(two_pass: bool) {
    block_on_session(move || {
        current_thread_local(async move {
            let server = MockInferenceServer::start().await.expect("mock server");
            server.set_response("Summary of the subagent's prior work. ".repeat(40));
            let actor = subagent_actor(&server, two_pass).await;
            let seeded_len = seed_over_threshold(&actor).await;
            let outcome = run_prompt(&actor, "subagent-compact").await;
            assert!(outcome.is_ok(), "turn must finish: {outcome:?}");
            let after = actor.chat_state_handle.get_conversation_len().await;
            assert!(
                after < seeded_len,
                "two_pass={two_pass}: a subagent over its threshold must compact \
				 (history stayed at {after} items, seeded {seeded_len})"
            );
        });
    });
}

#[test]
fn subagent_compacts_with_two_pass_off() {
    assert_subagent_turn_compacts(false);
}

#[test]
fn subagent_compacts_with_two_pass_on() {
    assert_subagent_turn_compacts(true);
}
