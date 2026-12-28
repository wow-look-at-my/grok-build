//! A harness model slot brings its own sampler to a side call.

use super::support::*;
use super::*;
use crate::session::harness_models::ResolvedHarnessModels;

/// The session's own model, as the side call would use it unpinned.
async fn session_model(actor: &SessionActor) -> String {
    actor
        .chat_state_handle
        .get_sampling_config()
        .await
        .map(|c| c.model)
        .unwrap_or_default()
}

fn catalog_entry(model_id: &str) -> crate::agent::config::ModelEntry {
    crate::agent::config::ModelEntry {
        info: crate::agent::config::ModelInfo {
            user_selectable: true,
            model: model_id.to_string(),
            context_window: std::num::NonZeroU64::new(128_000).unwrap(),
            base_url: "http://127.0.0.1:9/v1".to_string(),
            ..Default::default()
        },
        mtls_cert_dir: None,
        api_key: Some("test-key".to_string()),
        env_key: None,
        auth_provider: None,
        api_base_url: None,
    }
}

/// A slot change on a live session reaches its next compaction request.
/// The actor is never rebuilt here, which is the case a settings change
/// hits while a session runs.
#[tokio::test(flavor = "current_thread")]
async fn a_reload_moves_a_pinned_slot_on_a_live_session() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _grx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let (persistence_tx, _prx) = tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
            let mut actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            let tmp = tempfile::TempDir::new().unwrap();
            let mut catalog = indexmap::IndexMap::new();
            for id in ["slot-old", "slot-new"] {
                catalog.insert(id.to_string(), catalog_entry(id));
            }
            actor.models_manager = crate::agent::remote_config::ModelsManager::new(
                None,
                catalog,
                agent_client_protocol::ModelId::new("default"),
                std::sync::Arc::new(xai_grok_login::AuthManager::new(
                    tmp.path(),
                    Default::default(),
                )),
                crate::agent::config::Config::default(),
            );
            actor.harness_models = ResolvedHarnessModels::from_pairs(&[("compaction", "slot-old")]);

            let (_, cfg) = actor
                .resolve_slot_sampler("compaction")
                .await
                .expect("the pinned slot resolves to its own sampler");
            assert_eq!(cfg.model, "slot-old");

            let mut config = crate::agent::config::Config::default();
            config.models.compaction = Some("slot-new".to_owned());
            actor.harness_models.reload(&config);

            let (_, cfg) = actor
                .resolve_slot_sampler("compaction")
                .await
                .expect("the reloaded slot resolves to its own sampler");
            assert_eq!(
                cfg.model, "slot-new",
                "after a reload the running session must stop calling the old model"
            );
        })
        .await;
}

/// An unset slot changes nothing: the side call keeps the session's model
/// and the session's window, so a user who pinned no slot is unaffected.
#[tokio::test(flavor = "current_thread")]
async fn an_unset_slot_keeps_the_session_model_and_window() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _grx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let (persistence_tx, _prx) = tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
            let actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;

            let expected = session_model(&actor).await;
            for slot in ["recap", "turn_summary", "side_note", "todo_capture"] {
                let setup = actor
                    .prepare_side_call(slot)
                    .await
                    .unwrap_or_else(|e| panic!("`{slot}` side call setup failed: {e}"));
                assert_eq!(
                    setup.model, expected,
                    "an unset `{slot}` must keep the session model"
                );
                assert_eq!(
                    setup.context_window, 256_000,
                    "an unset `{slot}` must keep the session window"
                );
            }
        })
        .await;
}

/// A pin the session cannot reach falls back to the session model. This is
/// the defect: the path paired the pinned id with the session's own client.
/// An unreachable model reached the session model's endpoint under a name
/// that endpoint does not serve.
#[tokio::test(flavor = "current_thread")]
async fn an_unreachable_pin_falls_back_to_the_session_model() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _grx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let (persistence_tx, _prx) = tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
            let mut actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            actor.harness_models =
                ResolvedHarnessModels::from_pairs(&[("side_note", "no-such-model-anywhere")]);

            let expected = session_model(&actor).await;
            let setup = actor
                .prepare_side_call("side_note")
                .await
                .expect("side call setup");
            assert_eq!(
                setup.model, expected,
                "an unreachable pin must fall back to the session model, not ride the \
                 session's client under a name it cannot serve"
            );
        })
        .await;
}

/// Every compaction summary samples through `compaction_sampler`. The
/// `dense_summarization` group model must reach it, with that model's window,
/// even over a `[models] compaction` pin.
#[tokio::test(flavor = "current_thread")]
async fn compaction_samples_with_the_dense_summarization_group_model() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _grx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let (persistence_tx, _prx) = tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
            let mut actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            let tmp = tempfile::TempDir::new().unwrap();
            let mut catalog = indexmap::IndexMap::new();
            for id in ["dense-model", "own-pin"] {
                catalog.insert(id.to_string(), catalog_entry(id));
            }
            actor.models_manager = crate::agent::remote_config::ModelsManager::new(
                None,
                catalog,
                agent_client_protocol::ModelId::new("default"),
                std::sync::Arc::new(xai_grok_login::AuthManager::new(
                    tmp.path(),
                    Default::default(),
                )),
                crate::agent::config::Config::default(),
            );
            let mut config = crate::agent::config::Config::default();
            config.models.compaction = Some("own-pin".to_owned());
            config.model_groups.insert(
                "dense_summarization".to_owned(),
                xai_grok_models::ModelGroupConfig {
                    model: Some("dense-model".to_owned()),
                    ..Default::default()
                },
            );
            actor.harness_models.reload(&config);

            let (_, cfg) = actor
                .compaction_sampler()
                .await
                .expect("the compaction sampler resolves");
            assert_eq!(cfg.model, "dense-model");
            assert_eq!(
                cfg.context_window, 128_000,
                "the window belongs to the dense model, not to the session"
            );
        })
        .await;
}

/// Two-pass prefire one pass is an auto-compaction sample too. It must go
/// to the dense model's endpoint, not to the session's.
#[tokio::test(flavor = "current_thread")]
async fn two_pass_prefire_samples_with_the_dense_summarization_model() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let server = xai_grok_test_support::MockInferenceServer::start()
                .await
                .expect("mock inference server");
            let (gateway_tx, _grx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let (persistence_tx, _prx) = tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
            let mut actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            let tmp = tempfile::TempDir::new().unwrap();
            let mut dense = catalog_entry("dense-model");
            dense.info.base_url = server.url();
            let mut catalog = indexmap::IndexMap::new();
            catalog.insert("dense-model".to_string(), dense);
            actor.models_manager = crate::agent::remote_config::ModelsManager::new(
                None,
                catalog,
                agent_client_protocol::ModelId::new("default"),
                std::sync::Arc::new(xai_grok_login::AuthManager::new(
                    tmp.path(),
                    Default::default(),
                )),
                crate::agent::config::Config::default(),
            );
            let mut config = crate::agent::config::Config::default();
            config.model_groups.insert(
                "dense_summarization".to_owned(),
                xai_grok_models::ModelGroupConfig {
                    model: Some("dense-model".to_owned()),
                    ..Default::default()
                },
            );
            actor.harness_models.reload(&config);
            {
                let mut agent_slot = actor.agent.borrow_mut();
                let agent = &*agent_slot;
                let mut policy = agent.compaction_policy().clone();
                policy.two_pass_enabled = true;
                *agent_slot = xai_grok_agent::Agent::new(
                    agent.definition().clone(),
                    agent.prompt_context().clone(),
                    agent.system_prompt().to_string(),
                    std::sync::Arc::clone(agent.tool_bridge()),
                    agent.reminder_policy().clone(),
                    policy,
                    vec![],
                    false,
                );
            }
            use xai_grok_sampling_types::ConversationItem;
            actor.chat_state_handle.replace_conversation(vec![
                ConversationItem::system("you are a coding agent"),
                ConversationItem::user("q1"),
                ConversationItem::assistant("a1"),
                ConversationItem::user("q2"),
                ConversationItem::assistant("a2"),
            ]);
            let actor = std::sync::Arc::new(actor);

            actor.run_prefire_pass1().await;

            let models: Vec<String> = server
                .requests()
                .into_iter()
                .filter_map(|r| r.body?.get("model")?.as_str().map(str::to_owned))
                .collect();
            assert!(
                !models.is_empty() && models.iter().all(|m| m == "dense-model"),
                "pass 1 must sample with the dense model, got {models:?}"
            );
        })
        .await;
}

/// One reloaded web search sampler goes to every session. Each session takes a first-party
/// sampler only when its own model sends to the same endpoint.
#[tokio::test(flavor = "current_thread")]
async fn a_reloaded_web_search_sampler_is_checked_against_the_session_endpoint() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _grx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let (persistence_tx, _prx) = tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
            let actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            let session_base_url = actor
                .chat_state_handle
                .get_sampling_config()
                .await
                .expect("the session has a sampling config")
                .base_url;
            let sampler = |base_url: &str| xai_grok_sampler::SamplerConfig {
                base_url: base_url.to_owned(),
                model: "search-model".into(),
                ..Default::default()
            };
            let taken = async |base_url: &str, first_party_only: bool| {
                actor
                    .web_search_for_this_endpoint(Some(sampler(base_url)), first_party_only)
                    .await
                    .map(|config| config.model)
            };
            let elsewhere = "http://127.0.0.1:9/v1";
            assert_ne!(session_base_url, elsewhere);

            assert_eq!(
                taken(&session_base_url, true).await.as_deref(),
                Some("search-model")
            );
            assert_eq!(
                taken(elsewhere, true).await,
                None,
                "a first-party sampler must not serve a session on another endpoint"
            );
            assert_eq!(
                taken(elsewhere, false).await.as_deref(),
                Some("search-model"),
                "a model the user set serves a session on any endpoint"
            );
            assert_eq!(
                actor
                    .web_search_for_this_endpoint(None, false)
                    .await
                    .map(|c| c.model),
                None
            );
        })
        .await;
}

/// The Settings sheet stores a provider's model as `<provider>/<slug>`. A prompt
/// suggestion pinned to that key must send the slug to the endpoint of the provider.
#[tokio::test(flavor = "current_thread")]
async fn a_prompt_suggestion_pin_sends_the_wire_id_to_the_endpoint_of_its_model() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _grx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let (persistence_tx, _prx) = tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
            let mut actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            let tmp = tempfile::TempDir::new().unwrap();
            let mut entry = catalog_entry("slug-b");
            entry.info.base_url = "http://127.0.0.1:9/provider/v1".to_string();
            let mut catalog = indexmap::IndexMap::new();
            catalog.insert("prov/slug-b".to_string(), entry);
            actor.models_manager = crate::agent::remote_config::ModelsManager::new(
                None,
                catalog,
                agent_client_protocol::ModelId::new("default"),
                std::sync::Arc::new(xai_grok_login::AuthManager::new(
                    tmp.path(),
                    Default::default(),
                )),
                crate::agent::config::Config::default(),
            );
            let session = actor.reconstruct_full_config().await;
            assert_ne!(session.base_url, "http://127.0.0.1:9/provider/v1");

            let pinned = actor.prompt_suggest_sampler_config("prov/slug-b").await;
            assert_eq!(
                pinned.model, "slug-b",
                "the request names the model as its provider knows it, not as the catalog keys it"
            );
            assert_eq!(pinned.base_url, "http://127.0.0.1:9/provider/v1");
            assert_eq!(pinned.api_key.as_deref(), Some("test-key"));
            assert_eq!(pinned.reasoning_effort, None);

            let own = actor.prompt_suggest_sampler_config(&session.model).await;
            assert_eq!(own.model, session.model);
            assert_eq!(
                own.base_url, session.base_url,
                "the session model keeps the session endpoint"
            );
        })
        .await;
}

/// The main session follows the main priority, and so does each call its turn waits for.
/// A pinned slot and an inherited one take the same lane. Everything a subagent sends is background.
#[tokio::test(flavor = "current_thread")]
async fn each_request_follows_the_priority_of_its_lane() {
    use xai_grok_sampling_types::RequestLane::{Background, Main};
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _grx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let (persistence_tx, _prx) = tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
            let mut actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            let tmp = tempfile::TempDir::new().unwrap();
            let mut catalog = indexmap::IndexMap::new();
            catalog.insert("pinned".to_string(), catalog_entry("pinned"));
            actor.models_manager = crate::agent::remote_config::ModelsManager::new(
                None,
                catalog,
                agent_client_protocol::ModelId::new("default"),
                std::sync::Arc::new(xai_grok_login::AuthManager::new(
                    tmp.path(),
                    Default::default(),
                )),
                crate::agent::config::Config::default(),
            );

            let pins = [("side_note", "pinned"), ("thinking_summary", "pinned")];
            for (is_subagent, awaited) in [(false, Main), (true, Background)] {
                actor.startup_hints.is_subagent = is_subagent;
                assert_eq!(
                    actor.reconstruct_full_config().await.request_lane,
                    Some(awaited)
                );
                let (compaction, _) = actor.compaction_sampler().await.expect("compaction");
                assert_eq!(compaction.request_lane(), Some(awaited));
                let model = session_model(&actor).await;
                assert_eq!(
                    actor
                        .prompt_suggest_sampler_config(&model)
                        .await
                        .request_lane,
                    Some(Background)
                );
                for pins in [&[][..], &pins[..]] {
                    actor.harness_models = ResolvedHarnessModels::from_pairs(pins);
                    for (slot, lane) in [("side_note", awaited), ("thinking_summary", Background)] {
                        let setup = actor.prepare_side_call(slot).await.expect("side call");
                        assert_eq!(setup.model == "pinned", !pins.is_empty());
                        assert_eq!(
                            setup.client.request_lane(),
                            Some(lane),
                            "`{slot}`, subagent: {is_subagent}, pins: {pins:?}"
                        );
                    }
                }
            }
        })
        .await;
}

/// The dense model compacts when it has no API key, and when only its token command can give one.
#[tokio::test(flavor = "current_thread")]
async fn compaction_uses_a_dense_model_that_has_no_static_key() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _grx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let (persistence_tx, _prx) = tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
            let mut actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            let tmp = tempfile::TempDir::new().unwrap();
            let mut keyless = catalog_entry("keyless");
            keyless.api_key = None;
            keyless.info.auth_scheme = xai_grok_sampler::AuthScheme::None;
            let mut minted = catalog_entry("minted");
            minted.api_key = None;
            minted.auth_provider = Some(xai_grok_login::AuthProviderRef::new(
                "dense-slot-test".into(),
                xai_grok_login::AuthProviderConfig {
                    command: "printf dense-token".into(),
                    args: None,
                    token_ttl_secs: Some(3600),
                    timeout_secs: None,
                    cwd: None,
                },
            ));
            let mut catalog = indexmap::IndexMap::new();
            catalog.insert("prov/keyless".to_string(), keyless);
            catalog.insert("prov/minted".to_string(), minted);
            actor.models_manager = crate::agent::remote_config::ModelsManager::new(
                None,
                catalog,
                agent_client_protocol::ModelId::new("default"),
                std::sync::Arc::new(xai_grok_login::AuthManager::new(
                    tmp.path(),
                    Default::default(),
                )),
                crate::agent::config::Config::default(),
            );

            for (pin, wire_id, key) in [
                ("prov/keyless", "keyless", None),
                ("prov/minted", "minted", Some("dense-token")),
            ] {
                actor.harness_models = ResolvedHarnessModels::from_pairs(&[("compaction", pin)]);
                let (_, cfg) = actor
                    .compaction_sampler()
                    .await
                    .expect("the compaction sampler resolves");
                assert_eq!(cfg.model, wire_id);
                assert_eq!(cfg.base_url, "http://127.0.0.1:9/v1");
                assert_eq!(cfg.api_key.as_deref(), key);
            }
        })
        .await;
}

/// The dense model's catalog key can equal the id the session sends to its own provider.
/// The key still names the dense model's block, with its own id and endpoint.
#[tokio::test(flavor = "current_thread")]
async fn a_dense_model_key_that_equals_the_session_model_id_keeps_its_own_route() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _grx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let (persistence_tx, _prx) = tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
            let mut actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            let session = actor.reconstruct_full_config().await;
            let key: &'static str = Box::leak(session.model.clone().into_boxed_str());
            let tmp = tempfile::TempDir::new().unwrap();
            actor.models_manager = crate::agent::remote_config::ModelsManager::new(
                None,
                indexmap::IndexMap::from([(key.to_string(), catalog_entry("dense-wire"))]),
                agent_client_protocol::ModelId::new("default"),
                std::sync::Arc::new(xai_grok_login::AuthManager::new(
                    tmp.path(),
                    Default::default(),
                )),
                crate::agent::config::Config::default(),
            );
            actor.harness_models = ResolvedHarnessModels::from_pairs(&[("compaction", key)]);
            let (_, cfg) = actor.compaction_sampler().await.expect("sampler");
            assert_eq!(cfg.model, "dense-wire");
            assert_eq!(cfg.base_url, "http://127.0.0.1:9/v1");
        })
        .await;
}

/// Each compaction that switches to the session model says why. Another slot says it one time,
/// and again after a `[models]` reload.
#[tokio::test(flavor = "current_thread")]
async fn a_slot_that_switches_model_reports_the_reason() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, mut gateway_rx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
            let sink = sent.clone();
            tokio::task::spawn_local(async move {
                while let Some(message) = gateway_rx.recv().await {
                    if let xai_acp_lib::AcpClientMessage::ExtNotification(args) = message {
                        let params = args.request.params.get().to_owned();
                        if params.contains("model_fallback") {
                            sink.borrow_mut().push(params);
                        }
                        let _ = args.response_tx.send(Ok(()));
                    }
                }
            });
            let (persistence_tx, _prx) = tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
            let mut actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            let mut no_key = catalog_entry("no-key");
            no_key.api_key = None;
            no_key.env_key = Some(crate::agent::config::EnvKeys::single(
                "GROK_TEST_SLOT_KEY_THAT_IS_NEVER_SET",
            ));
            no_key.info.base_url = "https://vendor.example/v1".to_string();
            let tmp = tempfile::TempDir::new().unwrap();
            actor.models_manager = crate::agent::remote_config::ModelsManager::new(
                None,
                indexmap::IndexMap::from([("no-key".to_string(), no_key)]),
                agent_client_protocol::ModelId::new("default"),
                std::sync::Arc::new(xai_grok_login::AuthManager::new(
                    tmp.path(),
                    Default::default(),
                )),
                crate::agent::config::Config::default(),
            );
            actor.harness_models =
                ResolvedHarnessModels::from_pairs(&[("compaction", "no-key"), ("recap", "no-key")]);
            let expected = session_model(&actor).await;
            let count = async || {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                sent.borrow().len()
            };

            for _ in 0..2 {
                let (_, cfg) = actor.compaction_sampler().await.expect("session sampler");
                assert_eq!(cfg.model, expected);
            }
            assert_eq!(count().await, 2, "every compaction reports its switch");
            let first = sent.borrow()[0].clone();
            for part in [
                "Compaction model",
                "no-key",
                "GROK_TEST_SLOT_KEY_THAT_IS_NEVER_SET",
                &expected,
            ] {
                assert!(first.contains(part), "`{part}` is missing in {first}");
            }

            for _ in 0..2 {
                assert!(actor.resolve_slot_sampler("recap").await.is_none());
            }
            assert_eq!(count().await, 3, "the same switch is reported one time");
        })
        .await;
}

/// With no dense model set, compaction keeps the session's model and window.
#[tokio::test(flavor = "current_thread")]
async fn compaction_without_a_dense_model_keeps_the_session_model() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _grx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let (persistence_tx, _prx) = tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
            let actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            let expected = session_model(&actor).await;
            let (_, cfg) = actor
                .compaction_sampler()
                .await
                .expect("the compaction sampler resolves");
            assert_eq!(cfg.model, expected);
            assert_eq!(cfg.context_window, 256_000);
        })
        .await;
}
