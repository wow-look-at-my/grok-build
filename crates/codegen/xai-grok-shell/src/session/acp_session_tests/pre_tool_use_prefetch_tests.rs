//! The PreToolUse hooks of the calls in one response run together, and each hook runs one time per call.

use super::split_chain_tests::{todo_call, tool_results};
use super::support::*;
use super::*;

/// An actor whose todo calls succeed, with one hook that logs its start and its end.
async fn actor_with_logging_hook(dir: &std::path::Path) -> SessionActor {
    let (gateway_tx, _gateway_rx) =
        tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
    let (persistence_tx, _persistence_rx) =
        tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
    let mut actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
    *actor.agent.borrow_mut() = test_grok_build_agent_with_todo().await;
    let log = dir.join("hook.log");
    let script = format!(
        "echo start >> '{log}'; sleep 0.5; echo end >> '{log}'",
        log = log.display()
    );
    install_pre_tool_use_hooks(
        &mut actor,
        vec![pre_tool_use_spec("test/slow", None, &script)],
    );
    actor
}

fn hook_log(dir: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("hook.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

#[tokio::test(flavor = "current_thread")]
async fn the_hooks_of_every_call_in_a_response_run_at_the_same_time() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let dir = tempfile::tempdir().expect("tempdir");
            let actor = actor_with_logging_hook(dir.path()).await;
            actor
                .execute_tool_calls(vec![todo_call("a"), todo_call("b"), todo_call("c")], None)
                .await
                .expect("execute_tool_calls must not error");

            assert_eq!(
                hook_log(dir.path()),
                ["start", "start", "start", "end", "end", "end"],
                "every hook starts before the first one ends, and none runs twice"
            );
            assert_eq!(tool_results(&actor).await.len(), 3);
            assert!(actor.pre_tool_use_prefetch.borrow().is_empty());
        })
        .await;
}

/// A call whose arguments do not parse never reaches its gate, so its hooks must not run early.
#[tokio::test(flavor = "current_thread")]
async fn an_unparseable_call_runs_no_hook() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let dir = tempfile::tempdir().expect("tempdir");
            let actor = actor_with_logging_hook(dir.path()).await;
            let mut broken = todo_call("broken");
            broken.function.arguments = r#"{"todos":"not a list"}"#.into();
            actor
                .execute_tool_calls(vec![todo_call("a"), broken, todo_call("b")], None)
                .await
                .expect("execute_tool_calls must not error");

            assert_eq!(hook_log(dir.path()), ["start", "start", "end", "end"]);
            assert_eq!(tool_results(&actor).await.len(), 3);
        })
        .await;
}

/// The answer to one call's permission prompt can change the mode the next call's hooks are told.
#[tokio::test(flavor = "current_thread")]
async fn a_changed_permission_mode_runs_the_waiting_hooks_again_at_the_same_time() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let dir = tempfile::tempdir().expect("tempdir");
            let actor = actor_with_logging_hook(dir.path()).await;
            let calls = [
                todo_call("a"),
                todo_call("b"),
                todo_call("c"),
                todo_call("d"),
            ];
            actor.prefetch_pre_tool_use(&calls).await;

            let registry = actor.hook_registry.borrow().clone().expect("registry");
            let gate = async |id: &str| {
                let input = serde_json::from_str(&calls[0].function.arguments).unwrap();
                let envelope = actor.make_pre_tool_use_envelope("todo_write", id, &input);
                let ctx = actor.hook_run_ctx();
                actor
                    .pre_tool_use_result(&registry, &ctx, id, "todo_write", &input, &envelope)
                    .await
            };
            gate("a").await;
            assert_eq!(hook_log(dir.path()).len(), 8, "the early result was used");

            activate_plan_mode(&actor);
            for id in ["b", "c", "d"] {
                assert_eq!(gate(id).await.results.len(), 1);
            }
            assert_eq!(
                hook_log(dir.path())[8..],
                ["start", "start", "start", "end", "end", "end"],
                "the hooks of the waiting calls run again together, and one time each"
            );
        })
        .await;
}
