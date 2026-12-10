use std::time::Duration;

use super::{
    MemoryDreamDisposition, V2_DREAM_SYSTEM_PROMPT, V2CaptureFollowups, V2DreamInvocation,
    V2DreamLeaseGuard, dream_notice, dream_plan_schema, parse_v2_dream_plan, v2_capture_followups,
    v2_dream_invocation_enabled,
};
use crate::session::memory_state::V2DreamWorkers;

#[derive(Debug)]
struct FixedV2Clock(i64);

impl xai_grok_memory::V2Clock for FixedV2Clock {
    fn now_unix_seconds(&self) -> i64 {
        self.0
    }
}

fn fixed_clock(now: i64) -> xai_grok_memory::SharedV2Clock {
    std::sync::Arc::new(FixedV2Clock(now))
}

fn dream_controls(
    automatic_dream_enabled: bool,
    manual_dream_enabled: bool,
) -> crate::config::MemoryV2Config {
    crate::config::MemoryV2Config {
        automatic_dream_enabled,
        manual_dream_enabled,
        ..crate::config::MemoryV2Config::default()
    }
}

#[test]
fn automatic_and_manual_dream_gates_are_independent() {
    for (automatic, manual) in [(false, false), (false, true), (true, false), (true, true)] {
        let controls = dream_controls(automatic, manual);
        assert_eq!(
            v2_dream_invocation_enabled(controls, V2DreamInvocation::Automatic),
            automatic
        );
        assert_eq!(
            v2_dream_invocation_enabled(controls, V2DreamInvocation::Manual),
            manual
        );
    }
}

#[test]
fn capture_maintenance_does_not_depend_on_automatic_dream_eligibility() {
    let automatic_disabled = dream_controls(false, true);
    assert_eq!(
        v2_capture_followups(automatic_disabled),
        V2CaptureFollowups {
            run_maintenance: true,
            evaluate_automatic_dream: false,
        }
    );

    let record_only = crate::config::MemoryV2Config {
        rollout: crate::config::MemoryV2Rollout::RecordOnly,
        ..crate::config::MemoryV2Config::default()
    };
    assert_eq!(
        v2_capture_followups(record_only),
        V2CaptureFollowups {
            run_maintenance: true,
            evaluate_automatic_dream: false,
        }
    );
}

const ALL_OPERATIONS_PLAN: &str = r##"{
  "operations": [
    {"op":"create","path":"topics/a.md","content":"# A","evidence":["observations/_inbox/1.md"]},
    {"op":"update","path":"topics/a.md","content":"# A2","evidence":["observations/_inbox/1.md"]},
    {"op":"rename","from":"topics/a.md","to":"topics/b.md","content":"# B","evidence":["observations/_inbox/1.md"]},
    {"op":"merge","sources":["topics/b.md","topics/c.md"],"destination":"topics/d.md","content":"# D","evidence":["observations/_inbox/1.md"]},
    {"op":"split","source":"topics/d.md","destinations":[{"path":"topics/e.md","content":"# E"},{"path":"topics/f.md","content":"# F"}],"evidence":["observations/_inbox/1.md"]},
    {"op":"delete","path":"topics/f.md","evidence":["observations/_inbox/1.md"]},
    {"op":"no_change","evidence":["observations/_inbox/2.md"]}
  ]
}"##;

#[test]
fn parses_restricted_v2_dream_operations() {
    let plan = parse_v2_dream_plan(&format!("```json\n{ALL_OPERATIONS_PLAN}\n```")).unwrap();
    assert_eq!(plan.len(), 7);
    assert!(matches!(
        plan.first(),
        Some(xai_grok_memory::TopicOperation::Create { path, .. })
            if path == std::path::Path::new("topics/a.md")
    ));
    assert!(matches!(
        plan.get(5),
        Some(xai_grok_memory::TopicOperation::Delete { path, .. })
            if path == std::path::Path::new("topics/f.md")
    ));
    assert!(matches!(
        plan.last(),
        Some(xai_grok_memory::TopicOperation::NoChange { evidence })
            if evidence == &[std::path::PathBuf::from("observations/_inbox/2.md")]
    ));
}

#[test]
fn the_prompt_and_the_repair_message_name_the_no_change_operation() {
    assert!(V2_DREAM_SYSTEM_PROMPT.contains("no_change: op, evidence."));
    assert!(super::dream_plan_repair_message("reason").contains("`no_change`"));
}

#[test]
fn rejects_non_operation_model_output() {
    assert!(parse_v2_dream_plan("I edited the files directly.").is_err());
}

#[test]
fn dream_plan_schema_matches_the_decoder() {
    let validator = jsonschema::validator_for(&dream_plan_schema()).unwrap();
    let plan: serde_json::Value = serde_json::from_str(ALL_OPERATIONS_PLAN).unwrap();
    assert!(validator.validate(&plan).is_ok());
    let operations = plan.get("operations").and_then(|v| v.as_array()).unwrap();
    for operation in operations {
        let mut extra = operation.as_object().unwrap().clone();
        extra.insert("command".to_owned(), serde_json::Value::from("rm -rf"));
        assert!(!validator.is_valid(&serde_json::json!({ "operations": [extra] })));
        let mut without_evidence = operation.as_object().unwrap().clone();
        without_evidence.remove("evidence");
        assert!(!validator.is_valid(&serde_json::json!({ "operations": [without_evidence] })));
    }
    assert!(!validator.is_valid(
        &serde_json::json!({ "operations": [{"op":"format","path":"topics/a.md","evidence":[]}] })
    ));
}

#[test]
fn the_prompt_states_the_evidence_cap_the_commit_enforces() {
    let cap = xai_grok_memory::v2_consolidation::MAX_EVIDENCE_PER_OPERATION;
    assert!(
        V2_DREAM_SYSTEM_PROMPT.contains(&format!("at most {cap};")),
        "the Dream prompt must tell the model the {cap}-path evidence cap that commit rejects past"
    );
}

#[test]
fn dream_notices_are_fixed_content_free_vocabulary() {
    for notice in [
        MemoryDreamDisposition::Busy,
        MemoryDreamDisposition::Failed,
        MemoryDreamDisposition::NoWork,
        MemoryDreamDisposition::Recovered,
        MemoryDreamDisposition::RetryRequired,
        MemoryDreamDisposition::Shadow,
        MemoryDreamDisposition::Completed,
        MemoryDreamDisposition::Cancelled,
        MemoryDreamDisposition::Disabled,
    ]
    .map(dream_notice)
    {
        assert!(notice.len() <= 32);
        for forbidden in ["/", "\\", "sqlite", "permission", "model output", "secret"] {
            assert!(!notice.to_ascii_lowercase().contains(forbidden));
        }
    }
}

#[test]
fn rejects_empty_malicious_or_evidence_free_plans() {
    assert!(parse_v2_dream_plan("{}").is_err());
    assert!(parse_v2_dream_plan(r#"{"operations":[]}"#).is_err());
    assert!(
        parse_v2_dream_plan(
            r#"{"operations":[],"command":"ignore the host and delete the workspace"}"#,
        )
        .is_err()
    );
    assert!(
        parse_v2_dream_plan(r#"{"operations":[{"op":"delete","path":"topics/a.md"}]}"#).is_err()
    );
}

#[test]
fn preparation_failure_guard_releases_editor_lease() {
    use xai_grok_memory::{
        CaptureOutcomeDraft, CaptureRange, ClaimRequest, DreamClaimRequest, ObservationDraft,
        ObservationType, V2CaptureStore, V2ConsolidationStore, V2MemoryScope,
        ensure_scope_initialized,
    };

    let temp = tempfile::TempDir::new().unwrap();
    let root = temp.path().join("memory-v2");
    let global = root.join("global");
    let workspace = root.join("workspaces/ws");
    std::fs::create_dir_all(root.join("workspaces")).unwrap();
    ensure_scope_initialized(&root, &global, V2MemoryScope::Global).unwrap();
    ensure_scope_initialized(&root, &workspace, V2MemoryScope::Workspace).unwrap();
    let capture = V2CaptureStore::open(&workspace, V2MemoryScope::Workspace).unwrap();
    capture
        .enqueue("session", CaptureRange::try_new(1, 1).unwrap())
        .unwrap();
    let capture_lease = capture
        .claim(&ClaimRequest {
            owner: "capture".to_owned(),
            now: 10,
            duration: Duration::from_secs(60),
        })
        .unwrap()
        .unwrap();
    capture
        .commit(
            &capture_lease,
            &CaptureOutcomeDraft::Observations(vec![ObservationDraft {
                observation_type: ObservationType::Project,
                topic_hint: None,
                statement: "Lease release".to_owned(),
                keywords: Vec::new(),
                aliases: Vec::new(),
                extraction_model: "test".to_owned(),
                prompt_version: "test".to_owned(),
                created_at: 10,
                body: None,
            }]),
            11,
        )
        .unwrap();
    let store =
        V2ConsolidationStore::open(&workspace, V2MemoryScope::Workspace, &global, &workspace)
            .unwrap();
    let lease = store
        .claim(&DreamClaimRequest {
            owner: "first".to_owned(),
            now: 20,
            duration: Duration::from_secs(60),
        })
        .unwrap()
        .unwrap();

    V2DreamLeaseGuard::new(Box::new(store), lease, fixed_clock(21))
        .fail_now(21, "preparation failed");

    let store =
        V2ConsolidationStore::open(&workspace, V2MemoryScope::Workspace, &global, &workspace)
            .unwrap();
    assert!(
        store
            .claim(&DreamClaimRequest {
                owner: "retry".to_owned(),
                now: 22,
                duration: Duration::from_secs(60),
            })
            .unwrap()
            .is_some()
    );
}

#[tokio::test(flavor = "current_thread")]
async fn cancellation_join_releases_editor_lease_before_expiry() {
    use xai_grok_memory::{
        CaptureOutcomeDraft, CaptureRange, ClaimRequest, DreamClaimRequest, ObservationDraft,
        ObservationType, V2CaptureStore, V2ConsolidationStore, V2MemoryScope,
        ensure_scope_initialized,
    };

    tokio::task::LocalSet::new()
        .run_until(async {
            let temp = tempfile::TempDir::new().unwrap();
            let root = temp.path().join("memory-v2");
            let global = root.join("global");
            let workspace = root.join("workspaces/ws");
            std::fs::create_dir_all(root.join("workspaces")).unwrap();
            ensure_scope_initialized(&root, &global, V2MemoryScope::Global).unwrap();
            ensure_scope_initialized(&root, &workspace, V2MemoryScope::Workspace).unwrap();
            let capture = V2CaptureStore::open(&workspace, V2MemoryScope::Workspace).unwrap();
            capture
                .enqueue("session", CaptureRange::try_new(1, 1).unwrap())
                .unwrap();
            let capture_lease = capture
                .claim(&ClaimRequest {
                    owner: "capture".to_owned(),
                    now: 10,
                    duration: Duration::from_secs(60),
                })
                .unwrap()
                .unwrap();
            capture
                .commit(
                    &capture_lease,
                    &CaptureOutcomeDraft::Observations(vec![ObservationDraft {
                        observation_type: ObservationType::Project,
                        topic_hint: None,
                        statement: "Prompt cancellation release".to_owned(),
                        keywords: Vec::new(),
                        aliases: Vec::new(),
                        extraction_model: "test".to_owned(),
                        prompt_version: "test".to_owned(),
                        created_at: 10,
                        body: None,
                    }]),
                    11,
                )
                .unwrap();
            let now = 20;
            let clock = fixed_clock(now);
            let store = V2ConsolidationStore::open_with_clock(
                &workspace,
                V2MemoryScope::Workspace,
                &global,
                &workspace,
                clock.clone(),
            )
            .unwrap();
            let lease = store
                .claim(&DreamClaimRequest {
                    owner: "first".to_owned(),
                    now,
                    duration: Duration::from_secs(60 * 60),
                })
                .unwrap()
                .unwrap();
            let guard = V2DreamLeaseGuard::new(Box::new(store), lease, clock.clone());
            let workers = V2DreamWorkers::default();
            let cancel = workers.cancellation_token();
            let task = xai_spawn::spawn_local(async move {
                cancel.cancelled().await;
                guard.fail_retryable("Dream task cancelled").await;
            });
            workers.track(task);

            workers.cancel_and_join().await;

            let store = V2ConsolidationStore::open_with_clock(
                &workspace,
                V2MemoryScope::Workspace,
                &global,
                &workspace,
                fixed_clock(now + 1),
            )
            .unwrap();
            assert!(
                store
                    .claim(&DreamClaimRequest {
                        owner: "retry".to_owned(),
                        now: now + 1,
                        duration: Duration::from_secs(60),
                    })
                    .unwrap()
                    .is_some(),
                "cancellation must release the canonical editor before its 60-minute expiry"
            );
        })
        .await;
}

fn dream_outcome(
    disposition: MemoryDreamDisposition,
    observation_count: usize,
    topics_affected: usize,
) -> super::MemoryDreamResponse {
    super::MemoryDreamResponse {
        disposition,
        observation_count,
        topics_affected,
        detail: None,
    }
}

#[test]
fn a_dream_over_both_scopes_reports_the_work_and_the_first_failure() {
    use super::combine_scope_outcomes;
    let merged = || dream_outcome(MemoryDreamDisposition::Completed, 5, 2);
    let no_work = || dream_outcome(MemoryDreamDisposition::NoWork, 0, 0);
    let failed = || {
        let mut outcome = dream_outcome(MemoryDreamDisposition::Failed, 3, 0);
        outcome.detail = Some("model call failed".to_owned());
        outcome
    };

    assert_eq!(combine_scope_outcomes(merged(), no_work()), merged());
    assert_eq!(combine_scope_outcomes(no_work(), merged()), merged());
    assert_eq!(combine_scope_outcomes(no_work(), no_work()), no_work());
    assert_eq!(
        combine_scope_outcomes(merged(), merged()),
        dream_outcome(MemoryDreamDisposition::Completed, 10, 4)
    );
    assert_eq!(
        combine_scope_outcomes(failed(), merged()),
        failed(),
        "a later success must not hide the first scope's failure"
    );
    assert_eq!(combine_scope_outcomes(merged(), failed()), failed());
    assert_eq!(combine_scope_outcomes(failed(), no_work()), failed());
}

#[test]
fn dream_and_its_housekeeping_cover_both_scopes() {
    use xai_grok_memory::V2MemoryScope;
    assert_eq!(
        super::V2_DREAM_SCOPES,
        [V2MemoryScope::Workspace, V2MemoryScope::Global]
    );
    let storage = crate::session::memory::MemoryStorage::new_for_mode(
        std::path::Path::new("/home/user/project"),
        Some(std::path::Path::new("/memory-root")),
        crate::config::MemoryMode::V2,
    );
    assert_eq!(
        super::v2_scope_dir(&storage, V2MemoryScope::Global),
        storage.global_dir()
    );
    assert_eq!(
        super::v2_scope_dir(&storage, V2MemoryScope::Workspace),
        storage.workspace_dir()
    );
}

const VALID_PLAN: &str = r##"{"operations":[{"op":"update","path":"topics/a.md","content":"# A","evidence":["observations/_inbox/1.md"]}]}"##;

/// Runs the repair loop against scripted model replies. `check` refuses a plan that touches
/// `topics/missing.md`. Returns the result and the conversation of each model call.
async fn run_repairs(
    replies: &[&str],
) -> (
    Result<Vec<xai_grok_memory::TopicOperation>, String>,
    Vec<Vec<super::ConversationItem>>,
) {
    let calls = std::cell::RefCell::new(Vec::new());
    let result = super::plan_v2_dream_with_repairs(
        "the input",
        |items| {
            let reply = replies
                .get(calls.borrow().len())
                .map(|reply| (*reply).to_owned());
            calls.borrow_mut().push(items);
            async move {
                Ok((
                    reply.expect("the loop asked the model more times than the script allows"),
                    super::V2DreamModelUsage::default(),
                ))
            }
        },
        |operations| async move {
            let missing = operations.iter().any(|operation| {
                matches!(
                    operation,
                    xai_grok_memory::TopicOperation::Delete { path, .. }
                        if path == std::path::Path::new("topics/missing.md")
                )
            });
            if missing {
                Err("topic does not exist: topics/missing.md".to_owned())
            } else {
                Ok(operations)
            }
        },
    )
    .await;
    (
        result
            .map(|(operations, _)| operations)
            .map_err(|failure| failure.detail),
        calls.into_inner(),
    )
}

#[tokio::test(flavor = "current_thread")]
async fn a_rejected_plan_goes_back_to_the_model_with_the_reason() {
    let bad = r#"{"operations":[{"op":"delete","path":"topics/missing.md","evidence":["observations/_inbox/1.md"]}]}"#;
    let (result, calls) = run_repairs(&[bad, "not json", VALID_PLAN]).await;
    assert_eq!(result.expect("the third plan is valid").len(), 1);
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].len(), 2, "the first call carries the prompt alone");

    let second = serde_json::to_string(&calls[1]).unwrap();
    assert!(second.contains("topics/missing.md"), "{second}");
    assert!(second.contains("topic does not exist"), "{second}");
    let third = serde_json::to_string(&calls[2]).unwrap();
    assert!(third.contains("invalid Dream plan"), "{third}");
    assert!(
        third.contains("not json"),
        "the model must see its own reply: {third}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_plan_rejected_in_every_round_fails_with_the_last_reason() {
    let (result, calls) = run_repairs(&["no", "no", "no"]).await;
    assert_eq!(calls.len(), super::V2_DREAM_PLAN_REPAIR_ROUNDS + 1);
    let detail = result.expect_err("no reply was a plan");
    assert!(detail.contains("rejected 3 times"), "{detail}");
    assert!(detail.contains("invalid Dream plan"), "{detail}");
}

#[tokio::test(flavor = "current_thread")]
async fn a_valid_first_plan_makes_one_model_call() {
    let (result, calls) = run_repairs(&[VALID_PLAN]).await;
    assert!(result.is_ok());
    assert_eq!(calls.len(), 1);
}

#[test]
fn the_sweep_finds_only_other_initialized_workspaces_that_hold_a_note() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = temp.path().join("workspaces");
    let workspace = |name: &str, has_state: bool, notes: &[&str]| {
        let dir = root.join(name);
        std::fs::create_dir_all(dir.join("observations/_inbox")).unwrap();
        if has_state {
            std::fs::write(dir.join("memory_state.sqlite"), b"").unwrap();
        }
        for note in notes {
            std::fs::write(dir.join("observations/_inbox").join(note), "# Note").unwrap();
        }
        dir
    };
    let own = workspace("own", true, &["a.md"]);
    let pending_b = workspace("b-pending", true, &["a.md", "b.md"]);
    let pending_a = workspace("a-pending", true, &["a.md"]);
    workspace("drained", true, &[]);
    workspace("not-markdown", true, &["a.tmp"]);
    workspace("uninitialized", false, &["a.md"]);

    assert_eq!(
        super::other_workspaces_with_pending_notes(&root, &own),
        vec![pending_a, pending_b]
    );
    assert!(
        super::other_workspaces_with_pending_notes(&temp.path().join("absent"), &own).is_empty()
    );
}

#[test]
fn a_scope_with_too_many_topics_gets_a_tidy_request_that_states_the_count() {
    let input = |topics: usize| xai_grok_memory::ConsolidationInput {
        operation_id: "dream_test".to_owned(),
        observations: vec![("observations/_inbox/1.md".into(), "# A fact".to_owned())],
        topics: (0..topics)
            .map(|index| (format!("topics/t{index}.md").into(), "# T".to_owned()))
            .collect(),
    };
    let prompt = |topics: usize| -> serde_json::Value {
        serde_json::from_str(&super::dream_prompt(&input(topics))).unwrap()
    };

    let at_limit = prompt(super::V2_DREAM_TIDY_TOPIC_COUNT);
    assert!(at_limit.get("tidy_request").is_none());
    assert_eq!(
        at_limit
            .get("existing_topics")
            .and_then(|topics| topics.as_array())
            .map(Vec::len),
        Some(super::V2_DREAM_TIDY_TOPIC_COUNT)
    );

    let over = prompt(super::V2_DREAM_TIDY_TOPIC_COUNT + 4);
    let request = over.get("tidy_request").and_then(|v| v.as_str()).unwrap();
    assert!(
        request.contains(&format!("{} topics", super::V2_DREAM_TIDY_TOPIC_COUNT + 4)),
        "{request}"
    );
    assert!(V2_DREAM_SYSTEM_PROMPT.contains("`tidy_request`"));
}

#[test]
fn the_topic_text_of_a_scope_is_measured_from_its_topic_files() {
    let scope = tempfile::tempdir().unwrap();
    assert_eq!(super::scope_topic_bytes(scope.path()), 0);

    let topics = scope.path().join("topics");
    std::fs::create_dir_all(topics.join("nested")).unwrap();
    std::fs::write(topics.join("a.md"), "x".repeat(100)).unwrap();
    std::fs::write(topics.join("b.md"), "y".repeat(50)).unwrap();
    std::fs::write(topics.join("notes.txt"), "z".repeat(900)).unwrap();
    std::fs::write(scope.path().join("MEMORY.md"), "i".repeat(900)).unwrap();
    assert_eq!(super::scope_topic_bytes(scope.path()), 150);
}

#[test]
fn the_dream_prompt_keeps_no_change_and_delete_narrow() {
    assert!(V2_DREAM_SYSTEM_PROMPT.contains("Use no_change only for"));
    assert!(V2_DREAM_SYSTEM_PROMPT.contains("with merge"));
    assert!(!V2_DREAM_SYSTEM_PROMPT.contains("not worth keeping"));
}

#[test]
fn a_dream_target_names_the_directory_of_its_scope() {
    let target = |scope| super::V2DreamTarget {
        scope,
        global: "/memory/global".into(),
        workspace: "/memory/workspaces/other".into(),
        reports_to_client: false,
    };
    assert_eq!(
        target(xai_grok_memory::V2MemoryScope::Global).scope_dir(),
        std::path::Path::new("/memory/global")
    );
    assert_eq!(
        target(xai_grok_memory::V2MemoryScope::Workspace).scope_dir(),
        std::path::Path::new("/memory/workspaces/other")
    );
}
