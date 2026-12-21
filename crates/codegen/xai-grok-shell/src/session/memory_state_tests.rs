use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::{
    CaptureWorker, EmbeddingFailures, FlushLockGuard, RecallState, V2DreamWorkers,
    run_v2_initialization_blocking,
};

fn listed(provider: &str, model: &str, local: bool) -> super::ListedEmbeddingModel {
    super::ListedEmbeddingModel {
        provider_id: provider.to_owned(),
        model: model.to_owned(),
        base_url: format!("http://{provider}.test/v1"),
        local,
    }
}

fn providers_config() -> crate::agent::config::Config {
    let raw: toml::Value = toml::from_str(
        r#"
        [model_providers.gateway]
        base_url = "http://gateway.test/v1/"
        api_key = "k"

        [model_providers."gateway/eu"]
        base_url = "http://eu.gateway.test/v1"
        api_key = "k"

        [model_providers.ollama]
        base_url = "http://ollama.test:11434/v1"
        "#,
    )
    .expect("test config should parse");
    crate::agent::config::Config::new_from_toml_cfg(&raw).expect("test config should build")
}

/// With no model in the config, recall takes the first listed one. Discovery puts a local
/// runtime's model first.
#[test]
fn the_automatic_embedding_model_is_the_first_one_a_provider_lists() {
    let cfg = providers_config();
    let models = [
        listed("ollama", "nomic-embed-text", true),
        listed("gateway", "text-embedding-3-small", false),
    ];
    for unset in [None, Some(""), Some("  ")] {
        assert_eq!(
            super::pick_embedding_route(unset, false, &cfg, &models),
            Some(listed("ollama", "nomic-embed-text", true)),
            "{unset:?}"
        );
    }
    assert_eq!(super::pick_embedding_route(None, false, &cfg, &[]), None);
}

/// The picker stores `<provider id>/<slug>`. That value names its provider, so the model
/// goes there with the provider's credential.
#[test]
fn a_configured_embedding_model_goes_to_the_provider_its_id_names() {
    let cfg = providers_config();
    let models = [
        listed("ollama", "nomic-embed-text", true),
        listed("gateway", "text-embedding-3-small", false),
    ];
    let pick = |configured: &str, own_endpoint: bool| {
        super::pick_embedding_route(Some(configured), own_endpoint, &cfg, &models)
    };
    assert_eq!(
        pick("gateway/text-embedding-3-small", false),
        Some(listed("gateway", "text-embedding-3-small", false))
    );
    // A bare name that one provider lists goes to that provider.
    assert_eq!(
        pick("nomic-embed-text", false),
        Some(listed("ollama", "nomic-embed-text", true))
    );
    // A model that no listing names still goes to the provider its id names.
    // The route needs no listing, so it works before discovery ends.
    assert_eq!(
        pick("gateway/vendor/new-embed", false),
        Some(super::ListedEmbeddingModel {
            provider_id: "gateway".to_owned(),
            model: "vendor/new-embed".to_owned(),
            base_url: "http://gateway.test/v1".to_owned(),
            local: false,
        })
    );
    // The longest provider id wins.
    assert_eq!(
        pick("gateway/eu/embed-large", false).map(|found| (found.provider_id, found.model)),
        Some(("gateway/eu".to_owned(), "embed-large".to_owned()))
    );
    // A local runtime serves embeddings on its OpenAI-compatible base.
    assert_eq!(
        pick("ollama/mxbai-embed-large", false).map(|found| (found.base_url, found.local)),
        Some(("http://ollama.test:11434/v1".to_owned(), true))
    );
    // A name that no provider knows keeps the endpoint the memory config names.
    assert_eq!(pick("embed-large", false), None);
    // So does every model beside an endpoint that the config file names by hand.
    assert_eq!(pick("gateway/text-embedding-3-small", true), None);
}

/// A model picked in the settings while the session runs applies at the next recall.
#[test]
fn a_reloaded_embedding_choice_wins_over_the_one_the_session_started_with() {
    use crate::agent::model_provider_discovery::ConfiguredEmbedding;
    let cfg = providers_config();
    let models = [
        listed("ollama", "nomic-embed-text", true),
        listed("gateway", "text-embedding-3-small", false),
    ];
    let recall = super::SessionRecall {
        provider_embedding: Some(super::ProviderEmbedding {
            configured: ConfiguredEmbedding {
                model: None,
                own_endpoint: false,
            },
            usage_sink: xai_grok_sampler::no_session_sink("a test session"),
        }),
        ..Default::default()
    };
    let model_of = |reloaded: Option<&ConfiguredEmbedding>| {
        recall
            .embedding_route(&cfg, &models, reloaded)
            .map(|route| (route.model().to_owned(), route.base_url().to_owned()))
    };
    assert_eq!(
        model_of(None),
        Some((
            "nomic-embed-text".to_owned(),
            "http://ollama.test/v1".to_owned()
        ))
    );
    let picked = ConfiguredEmbedding {
        model: Some("gateway/text-embedding-3-small".to_owned()),
        own_endpoint: false,
    };
    assert_eq!(
        model_of(Some(&picked)),
        Some((
            "text-embedding-3-small".to_owned(),
            "http://gateway.test/v1".to_owned()
        ))
    );
    // A session whose recall cannot run has no route, whatever the config says.
    assert!(
        super::SessionRecall::default()
            .embedding_route(&cfg, &models, Some(&picked))
            .is_none()
    );
}

/// A model that no provider serves goes to the endpoint of the memory config. That endpoint
/// takes the model of a reload, also in a session that started with no model.
#[test]
fn a_reloaded_embedding_model_reaches_the_memory_config_endpoint() {
    use crate::agent::model_provider_discovery::ConfiguredEmbedding;
    let cfg = providers_config();
    let choice = |model: Option<&str>| ConfiguredEmbedding {
        model: model.map(str::to_owned),
        own_endpoint: false,
    };
    let recall_started_with = |model: Option<&str>| super::SessionRecall {
        embedding: Some(xai_grok_memory::backend::EmbeddingProviderParams {
            config: crate::config::MemoryEmbeddingConfig {
                model: model.map(str::to_owned),
                ..Default::default()
            },
            base_url: "http://chat.test/v1".to_owned(),
            api_key: None,
            credentials: xai_grok_memory::EndpointScopedCredentials::none(),
            usage_sink: xai_grok_sampler::no_session_sink("a test session"),
            provider_route: None,
        }),
        provider_embedding: Some(super::ProviderEmbedding {
            configured: choice(model),
            usage_sink: xai_grok_sampler::no_session_sink("a test session"),
        }),
        ..Default::default()
    };
    let route = |recall: &super::SessionRecall, reloaded: Option<&ConfiguredEmbedding>| {
        recall
            .embedding_route(&cfg, &[], reloaded)
            .map(|route| (route.model().to_owned(), route.base_url().to_owned()))
    };
    let at_endpoint = |model: &str| Some((model.to_owned(), "http://chat.test/v1".to_owned()));

    let recall = recall_started_with(Some("embed-at-start"));
    assert_eq!(route(&recall, None), at_endpoint("embed-at-start"));
    assert_eq!(
        route(&recall, Some(&choice(Some("embed-picked-later")))),
        at_endpoint("embed-picked-later")
    );
    assert_eq!(
        route(&recall, Some(&choice(None))),
        None,
        "a reload that removes the model must stop the calls for the old one"
    );

    let recall = recall_started_with(None);
    assert_eq!(route(&recall, None), None);
    assert_eq!(
        route(&recall, Some(&choice(Some("embed-picked-later")))),
        at_endpoint("embed-picked-later")
    );
}

/// A reloaded memory config reaches the cell that every session's memory backend reads.
#[test]
fn a_memory_config_reload_sets_the_model_the_legacy_backend_reads() {
    let home = tempfile::TempDir::new().unwrap();
    let manager = crate::agent::remote_config::ModelsManager::new(
        None,
        indexmap::IndexMap::new(),
        agent_client_protocol::ModelId::new("default"),
        std::sync::Arc::new(xai_grok_login::AuthManager::new(
            home.path(),
            Default::default(),
        )),
        crate::agent::config::Config::default(),
    );
    let backend_cell = manager.reloaded_embedding_model();
    let at_start = crate::config::MemoryEmbeddingConfig {
        model: Some("embed-at-start".to_owned()),
        ..Default::default()
    };
    let model_now = || backend_cell.apply(Some(&at_start)).and_then(|c| c.model);
    assert_eq!(model_now().as_deref(), Some("embed-at-start"));

    manager.set_configured_embedding(&crate::config::MemoryEmbeddingConfig {
        model: Some("embed-picked-later".to_owned()),
        ..Default::default()
    });
    assert_eq!(model_now().as_deref(), Some("embed-picked-later"));
}

/// A compaction calls this. Every note can then be shown again, and the conversation gets a new start time.
#[test]
fn a_reset_forgets_what_the_conversation_was_shown() {
    let mut state = RecallState {
        cursor: 12,
        seeded: true,
        conversation_start: Some(std::time::SystemTime::now()),
        ..RecallState::default()
    };
    state.seen.insert("ref-of-a-shown-note".to_owned());
    state.reset();
    assert_eq!(state.cursor, 0);
    assert!(state.seen.is_empty());
    assert!(!state.seeded);
    assert!(state.conversation_start.is_none());
}

#[test]
fn one_missed_embedding_call_is_not_reported_and_a_second_in_a_row_is_reported_once() {
    let mut failures = EmbeddingFailures::default();

    assert!(!failures.failed(), "a cold local model misses one deadline");
    failures.succeeded();
    assert!(!failures.failed(), "a success ends the run of failures");
    assert!(failures.failed());
    assert!(!failures.failed(), "the user hears it one time");
}

#[test]
fn a_call_that_can_never_run_is_reported_at_once_and_only_once() {
    let mut failures = EmbeddingFailures::default();

    assert!(failures.cannot_run());
    assert!(!failures.cannot_run());
    assert!(!failures.failed());
    assert!(!failures.failed());
}

#[tokio::test(flavor = "current_thread")]
async fn v2_initialization_crosses_the_blocking_boundary() {
    let actor_thread = std::thread::current().id();
    let initialization_thread = run_v2_initialization_blocking(|| Ok(std::thread::current().id()))
        .await
        .unwrap();

    assert_ne!(
        initialization_thread, actor_thread,
        "v2 filesystem initialization must not run on the actor thread"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn v2_initialization_preserves_typed_storage_failures() {
    let error = run_v2_initialization_blocking(|| {
        Err::<(), _>(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "denied",
        ))
    })
    .await
    .unwrap_err();

    assert!(matches!(
        error,
        super::MemoryInitializationError::Storage(ref source)
            if source.kind() == std::io::ErrorKind::PermissionDenied
    ));
}
#[tokio::test(flavor = "current_thread")]
async fn aborting_worker_drops_flush_guard() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let is_flushing = Arc::new(AtomicBool::new(false));
            let guard = FlushLockGuard::try_acquire(Arc::clone(&is_flushing)).unwrap();
            let task = xai_spawn::spawn_local(async move {
                let _guard = guard;
                std::future::pending::<()>().await;
            });
            assert!(is_flushing.load(Ordering::Acquire));

            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
            assert!(!is_flushing.load(Ordering::Acquire));
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn capture_worker_cancels_cooperatively_and_waits_for_join() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let cancel = tokio_util::sync::CancellationToken::new();
            let task_cancel = cancel.clone();
            let (cancelled_tx, cancelled_rx) = tokio::sync::oneshot::channel();
            let (release_tx, release_rx) = tokio::sync::oneshot::channel();
            let task = xai_spawn::spawn_local(async move {
                task_cancel.cancelled().await;
                let _ = cancelled_tx.send(());
                let _ = release_rx.await;
            });
            let worker = CaptureWorker::new(cancel, task);
            let stop = xai_spawn::spawn_local(worker.cancel_and_join());

            cancelled_rx.await.unwrap();
            assert!(
                !stop.is_finished(),
                "capture teardown must retain and await the joinable worker"
            );
            release_tx.send(()).unwrap();
            stop.await.unwrap();
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn dropping_capture_worker_cancels_and_aborts_it() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let cancel = tokio_util::sync::CancellationToken::new();
            let observed = cancel.clone();
            let task = xai_spawn::spawn_local(std::future::pending());
            let abort = task.abort_handle();
            let worker = CaptureWorker::new(cancel, task);

            drop(worker);
            tokio::task::yield_now().await;

            assert!(observed.is_cancelled());
            assert!(abort.is_finished());
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn dream_workers_are_cancelled_and_joined_on_teardown() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let workers = V2DreamWorkers::default();
            let cancel = workers.cancellation_token();
            let joined = std::rc::Rc::new(std::cell::Cell::new(false));
            let joined_from_task = std::rc::Rc::clone(&joined);
            let task = xai_spawn::spawn_local(async move {
                cancel.cancelled().await;
                tokio::task::yield_now().await;
                joined_from_task.set(true);
            });
            workers.track(task);

            workers.cancel_and_join().await;

            assert!(joined.get());
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn dropping_dream_workers_cancels_and_aborts_tasks() {
    tokio::task::LocalSet::new()
        .run_until(async {
            struct DropNotice(Option<tokio::sync::oneshot::Sender<()>>);

            impl Drop for DropNotice {
                fn drop(&mut self) {
                    if let Some(sender) = self.0.take() {
                        let _ = sender.send(());
                    }
                }
            }

            let workers = V2DreamWorkers::default();
            let cancel = workers.cancellation_token();
            let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel();
            let (started_tx, started_rx) = tokio::sync::oneshot::channel();
            let task = xai_spawn::spawn_local(async move {
                let _notice = DropNotice(Some(dropped_tx));
                let _ = started_tx.send(());
                std::future::pending::<()>().await;
            });
            workers.track(task);
            started_rx.await.unwrap();

            drop(workers);

            assert!(cancel.is_cancelled());
            dropped_rx.await.unwrap();
        })
        .await;
}
