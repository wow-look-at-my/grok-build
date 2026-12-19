//! A `!` command starts when it arrives. Its queue row only holds its place among the messages the model reads.
use super::support::*;
use super::*;

/// A terminal that starts every command at once and ends it on release.
struct GatedTerminal {
    started: std::sync::atomic::AtomicUsize,
    release: tokio::sync::watch::Sender<bool>,
}

impl GatedTerminal {
    fn new(released: bool) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            started: std::sync::atomic::AtomicUsize::new(0),
            release: tokio::sync::watch::channel(released).0,
        })
    }

    fn started(&self) -> usize {
        self.started.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl crate::terminal::AsyncTerminalRunner for GatedTerminal {
    async fn run(
        &self,
        request: crate::terminal::runner::TerminalRunRequest,
    ) -> Result<crate::terminal::runner::TerminalRunResult, crate::terminal::runner::TerminalError>
    {
        self.started
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut release = self.release.subscribe();
        let _ = release.wait_for(|released| *released).await;
        Ok(crate::terminal::runner::TerminalRunResult {
            combined_output: format!("output of {}", request.command),
            exit_code: Some(0),
            truncated: false,
            signal: None,
            timed_out: false,
        })
    }
}

async fn actor_with(terminal: std::sync::Arc<GatedTerminal>) -> std::sync::Arc<SessionActor> {
    let (gateway_tx, _gateway_rx) =
        tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
    let (persistence_tx, _prx) = tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
    let (actor, _events) =
        create_test_actor_with_terminal(0, 256_000, 85, gateway_tx, persistence_tx, terminal).await;
    std::sync::Arc::new(actor)
}

fn bash_blocks(command: &str) -> Vec<acp::ContentBlock> {
    let meta = serde_json::to_value(crate::extensions::prompt_meta::PromptBlockMeta::bash(
        command,
    ))
    .unwrap()
    .as_object()
    .cloned();
    vec![acp::ContentBlock::Text(
        acp::TextContent::new(command.to_string()).meta(meta),
    )]
}

fn bash_row(id: &str, command: &str) -> InputItem {
    let mut item = user_item(id, "A");
    item.prompt_blocks = bash_blocks(command);
    let meta = item.queue_meta.as_mut().unwrap();
    meta.kind = "bash".to_string();
    meta.text = command.to_string();
    item
}

fn text_row(id: &str, text: &str) -> InputItem {
    let mut item = user_item(id, "A");
    item.prompt_blocks = vec![acp::ContentBlock::Text(acp::TextContent::new(
        text.to_string(),
    ))];
    item.queue_meta.as_mut().unwrap().text = text.to_string();
    item
}

async fn start_running_turn(actor: &SessionActor) {
    let mut state = actor.state.lock().await;
    state.pending_inputs.push_back(user_item("running", "A"));
    state.running_task = Some(running_task_stub("running"));
}

/// What the intake does for a `!` prompt: start it if the session is busy, then queue its row.
async fn submit_bash(actor: &std::sync::Arc<SessionActor>, id: &str, command: &str) -> bool {
    let blocks = bash_blocks(command);
    let origin = InputOrigin::new(crate::session::PromptOrigin::User);
    let early = actor.starts_user_bash_early(&origin, &blocks, false).await;
    let started = early.is_some();
    if let Some(command) = early {
        SessionActor::launch_user_bash(actor, id, command).await;
    }
    actor
        .state
        .lock()
        .await
        .pending_inputs
        .push_back(bash_row(id, command));
    started
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !done() {
        assert!(std::time::Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

fn buffered(actor: &SessionActor) -> Vec<String> {
    actor
        .pending_interjections
        .drain_all()
        .into_iter()
        .map(|entry| entry.text)
        .collect()
}

async fn queued_ids(actor: &SessionActor) -> Vec<String> {
    actor
        .state
        .lock()
        .await
        .pending_inputs
        .iter()
        .map(|item| item.prompt_id.clone())
        .collect()
}

#[tokio::test(flavor = "current_thread")]
async fn a_bang_command_behind_a_running_turn_starts_at_once() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let terminal = GatedTerminal::new(false);
            let actor = actor_with(terminal.clone()).await;
            start_running_turn(&actor).await;

            assert!(submit_bash(&actor, "b1", "make test").await);
            until("the command starts while the turn still runs", || {
                terminal.started() == 1
            })
            .await;
            assert_eq!(queued_ids(&actor).await, ["running", "b1"]);
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn an_idle_session_leaves_the_bang_command_to_its_own_turn() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let terminal = GatedTerminal::new(false);
            let actor = actor_with(terminal.clone()).await;

            assert!(!submit_bash(&actor, "b1", "make test").await);
            assert!(actor.user_bash_runs.borrow().is_empty());
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_running_bang_command_gives_one_notice_and_then_its_result() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let terminal = GatedTerminal::new(false);
            let actor = actor_with(terminal.clone()).await;
            start_running_turn(&actor).await;
            submit_bash(&actor, "b1", "make test").await;

            assert!(actor.harvest_queued_prompts_into_interjections(true).await);
            assert_eq!(
                buffered(&actor),
                [user_bash_running_notice("make test")],
                "the model learns that the command runs"
            );
            assert_eq!(queued_ids(&actor).await, ["running", "b1"]);
            assert!(
                !actor.harvest_queued_prompts_into_interjections(true).await,
                "the notice goes out one time"
            );

            terminal.release.send_replace(true);
            until("the command ends", || {
                !actor.settled_user_bash_ids().is_empty()
            })
            .await;
            assert!(actor.harvest_queued_prompts_into_interjections(true).await);
            let delivered = buffered(&actor);
            assert_eq!(delivered.len(), 1, "{delivered:?}");
            assert!(delivered[0].contains("I executed a terminal command: `make test`"));
            assert!(delivered[0].contains("output of make test"));
            assert!(delivered[0].contains("[exit code: 0]"));
            assert_eq!(queued_ids(&actor).await, ["running"]);
            assert!(actor.user_bash_runs.borrow().is_empty());
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_bang_result_keeps_its_place_among_the_queued_messages() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let terminal = GatedTerminal::new(true);
            let actor = actor_with(terminal.clone()).await;
            start_running_turn(&actor).await;
            actor
                .state
                .lock()
                .await
                .pending_inputs
                .push_back(text_row("t1", "first message"));
            submit_bash(&actor, "b1", "ls").await;
            actor
                .state
                .lock()
                .await
                .pending_inputs
                .push_back(text_row("t2", "second message"));

            assert!(actor.harvest_queued_prompts_into_interjections(true).await);
            let delivered = buffered(&actor);
            assert_eq!(delivered.len(), 3, "{delivered:?}");
            assert_eq!(delivered[0], "first message");
            assert!(delivered[1].contains("I executed a terminal command: `ls`"));
            assert_eq!(delivered[2], "second message");
            assert_eq!(queued_ids(&actor).await, ["running"]);
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn the_own_turn_of_a_bang_row_does_not_run_the_command_again() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let terminal = GatedTerminal::new(true);
            let actor = actor_with(terminal.clone()).await;
            start_running_turn(&actor).await;
            submit_bash(&actor, "b1", "ls").await;

            let result = actor
                .handle_direct_bash_command("b1", "ls".to_string(), &bash_blocks("ls"))
                .await;
            assert!(result.is_ok());
            assert_eq!(terminal.started(), 1);
            assert!(actor.user_bash_runs.borrow().is_empty());
            let history =
                serde_json::to_string(&actor.chat_state_handle.get_conversation().await).unwrap();
            assert!(history.contains("I executed a terminal command: `ls`"));
            assert!(history.contains("output of ls"));
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_cancel_of_the_own_turn_stops_the_early_command() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let terminal = GatedTerminal::new(false);
            let actor = actor_with(terminal.clone()).await;
            start_running_turn(&actor).await;
            submit_bash(&actor, "b1", "sleep 600").await;
            until("the command starts", || terminal.started() == 1).await;

            let turn_actor = actor.clone();
            let turn = xai_spawn::spawn_local(async move {
                let _ = turn_actor
                    .handle_direct_bash_command(
                        "b1",
                        "sleep 600".to_string(),
                        &bash_blocks("sleep 600"),
                    )
                    .await;
            });
            until("the turn takes the record", || {
                actor.user_bash_runs.borrow().is_empty()
            })
            .await;
            turn.abort();
            let _ = turn.await;
            until("the run is dropped with the turn", || {
                terminal.release.receiver_count() == 0
            })
            .await;
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_removed_row_stops_its_running_command() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let terminal = GatedTerminal::new(false);
            let actor = actor_with(terminal.clone()).await;
            start_running_turn(&actor).await;
            submit_bash(&actor, "b1", "sleep 600").await;
            until("the command starts", || terminal.started() == 1).await;

            assert!(actor.handle_remove_queued_prompt("b1", 0, None).await);
            assert!(actor.user_bash_runs.borrow().is_empty());
            until("the run is dropped with the row", || {
                terminal.release.receiver_count() == 0
            })
            .await;
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn an_edited_row_runs_its_new_command_in_place_of_the_old_one() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let terminal = GatedTerminal::new(false);
            let actor = actor_with(terminal.clone()).await;
            start_running_turn(&actor).await;
            submit_bash(&actor, "b1", "sleep 600").await;
            until("the first command starts", || terminal.started() == 1).await;

            assert!(
                actor
                    .handle_edit_queued_prompt("b1", "echo edited".to_string(), None)
                    .await
            );
            assert!(
                actor.user_bash_runs.borrow().is_empty(),
                "the run of the old text is retired"
            );
            SessionActor::launch_edited_user_bash(&actor, "b1").await;
            until("the edited command starts", || terminal.started() == 2).await;
            assert_eq!(
                actor
                    .user_bash_runs
                    .borrow()
                    .get("b1")
                    .map(|run| run.command.clone())
                    .as_deref(),
                Some("echo edited")
            );

            terminal.release.send_replace(true);
            until("the edited command ends", || {
                !actor.settled_user_bash_ids().is_empty()
            })
            .await;
            assert!(actor.harvest_queued_prompts_into_interjections(true).await);
            let delivered = buffered(&actor);
            assert_eq!(delivered.len(), 1, "{delivered:?}");
            assert!(delivered[0].contains("I executed a terminal command: `echo edited`"));
        })
        .await;
}
