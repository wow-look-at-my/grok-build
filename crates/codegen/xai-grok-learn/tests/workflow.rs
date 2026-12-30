//! Runs the `learn-traces` script against a scripted host.

use serde_json::{Value, json};
use xai_workflow::{
    AgentResult, BudgetState, HostError, Journal, PauseKind, WorkflowHostRequest as Request,
    WorkflowOutcome, WorkflowRunParams, run_workflow,
};

/// Runs the script. An agent whose label starts with `failing` fails.
/// Returns the outcome and the labels in launch order.
fn run(args: Value, agents: u64, failing: &str) -> (WorkflowOutcome, Vec<String>) {
    let (host_tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let failing = failing.to_owned();
    let host = std::thread::spawn(move || {
        let mut labels = Vec::new();
        while let Some(request) = requests.blocking_recv() {
            match request {
                Request::ReserveAgentCalls { reply, .. }
                | Request::ReleaseAgentCalls { reply, .. } => {
                    let _ = reply.send(Ok(()));
                }
                Request::SpawnAgent { opts, reply } => {
                    let label = opts.label.unwrap_or_default();
                    let success = failing.is_empty() || !label.starts_with(&failing);
                    labels.push(label);
                    let _ = reply.send(Ok(AgentResult {
                        agent_id: "a".into(),
                        success,
                        output: json!({
                            "ok": success, "note": "", "overview": "two actions", "action_count": 2,
                        }),
                        cancelled: false,
                        tokens_used: 1,
                        duration_ms: 1,
                    }));
                }
                Request::BudgetQuery { reply } => {
                    let _ = reply.send(Ok(BudgetState {
                        total: Some(agents),
                        spent: 0,
                        reserved: 0,
                        remaining: Some(agents),
                    }));
                }
                Request::RenderTemplate { reply, .. }
                | Request::WriteScratchFile { reply, .. }
                | Request::ReadScratchFile { reply, .. }
                | Request::GitDiffSince { reply, .. } => {
                    let _ = reply.send(Err(HostError::Cancelled));
                }
                Request::Phase { .. } | Request::Log { .. } | Request::Telemetry { .. } => {}
            }
        }
        labels
    });
    let outcome = run_workflow(WorkflowRunParams {
        script: xai_grok_learn::WORKFLOW.to_owned(),
        args,
        journal: Journal::new(None),
        host_tx,
        cancel: tokio_util::sync::CancellationToken::new(),
        max_ops: 10_000_000,
    });
    (outcome, host.join().expect("the host ends"))
}

fn args(count: u64, batch: u64) -> Value {
    json!({ "run_dir": "/r", "skill_dir": "/s", "count": count, "batch": batch })
}

fn pause(outcome: WorkflowOutcome) -> (PauseKind, String) {
    match outcome {
        WorkflowOutcome::Paused { kind, message } => (kind, message),
        other => panic!("expected a pause: {other:?}"),
    }
}

#[test]
fn the_script_names_no_interpreter() {
    assert!(!xai_grok_learn::WORKFLOW.to_lowercase().contains("python"));
}

#[test]
fn a_run_maps_every_session_and_ends_with_the_report() {
    let (outcome, labels) = run(args(25, 10), 128, "");
    let WorkflowOutcome::Completed { result } = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(
        labels,
        [
            "map:0000-0009",
            "map:0010-0019",
            "map:0020-0024",
            "reduce:r1-0000",
            "verify:phrases",
            "verify:stale",
            "verify:retired",
            "verify:memory",
            "report",
        ]
    );
    assert_eq!(result["report_path"], "/r/report.md");
    assert_eq!(result["summary"], "two actions");
    assert_eq!(result["synthesis"], "/r/reduce/r1-0000.md");
}

#[test]
fn many_notes_reduce_in_rounds() {
    let (outcome, labels) = run(args(25, 1), 128, "");
    assert!(
        matches!(outcome, WorkflowOutcome::Completed { .. }),
        "{outcome:?}"
    );
    let reducers: Vec<&String> = labels.iter().filter(|l| l.starts_with("reduce")).collect();
    assert_eq!(
        reducers,
        [
            "reduce:r1-0000",
            "reduce:r1-0001",
            "reduce:r1-0002",
            "reduce:r2-0000"
        ]
    );
}

#[test]
fn a_lost_note_and_a_failed_verifier_are_in_the_result() {
    let (outcome, _) = run(args(25, 10), 128, "map:0010");
    let WorkflowOutcome::Completed { result } = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(result["lost"], json!(["map:0010-0019"]));
    let (outcome, _) = run(args(25, 10), 128, "verify:stale");
    let WorkflowOutcome::Completed { result } = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(result["unverified_sections"], json!(["Skills to update"]));
}

#[test]
fn a_wave_that_fails_whole_waits_for_the_user() {
    let (outcome, labels) = run(args(120, 10), 128, "map");
    let (kind, message) = pause(outcome);
    assert_eq!(kind, PauseKind::Infra);
    assert!(message.contains("Resume this run"), "{message}");
    assert_eq!(labels.len(), 10, "the second wave never starts");
}

#[test]
fn a_run_that_cannot_start_says_what_it_needs() {
    let (_, message) = pause(run(args(25, 10), 5, "").0);
    assert!(message.contains("agent_budget 8"), "{message}");
    for args in [json!("{\"run_dir\": \"/r\"}"), json!({}), args(0, 10)] {
        let (outcome, labels) = run(args, 128, "");
        assert!(pause(outcome).1.contains("/learn"));
        assert!(labels.is_empty());
    }
}
