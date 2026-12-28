//! `/todo` capture: a bounded side agent that turns one request into items on the session's todo list.

use super::side_call::{AuxCall, collect_aux_call, log_prompt_cache_usage};
use super::*;

use std::path::{Path, PathBuf};
use xai_grok_sampling_types::ToolCall;
use xai_grok_tools::types::tool::ToolKind;

/// Model calls the capture agent gets: enough to look at a few things and then write.
const MAX_MODEL_CALLS: usize = 4;
/// Read-only tool calls it gets across the whole run.
const MAX_TOOL_CALLS: usize = 8;
/// Bytes of a read-only tool's output it sees. Its job is to name the work, not to read a file into a todo item.
const TOOL_RESULT_BUDGET: usize = 4_000;
/// Room the loop's own turns need on top of the conversation snapshot: up to [`MAX_TOOL_CALLS`] results of [`TOOL_RESULT_BUDGET`] bytes each.
const LOOP_GROWTH_RESERVE_TOKENS: u64 = 16_000;

/// The canonical name of the append-capable task-list tool.
const TODO_WRITE: &str = "todo_write";

/// What a `/todo` run put on the list.
#[derive(Debug, Clone)]
pub struct TodoCaptureOutcome {
    /// Contents of the appended items, in the order they were added.
    pub added: Vec<String>,
    /// Read-only tool calls the capture agent spent getting there.
    pub tools_used: usize,
    /// The "the user assigned this" text to start a turn with, when no turn was running and nothing was put in front of the agent.
    pub wake_reminder: Option<String>,
    /// Paths of the request's images, as saved and linked to the added items.
    pub attachments: Vec<String>,
}

/// What the images of one `/todo` request became.
#[derive(Default)]
struct CaptureImages {
    /// Images the capture agent's request carries inline.
    inline: Vec<acp::ImageContent>,
    /// Where the images are saved. Every added item links these paths.
    paths: Vec<String>,
    /// Text for the end of the capture agent's request.
    note: String,
}

/// What the capture agent is told about the request's images.
fn capture_images_note(saved: usize, inline: bool) -> String {
    let seen = if inline {
        "You can see them above."
    } else {
        "This session cannot show them to you."
    };
    format!(
        "\n\nThe user attached {saved} image(s) to this request. {seen} They are saved, and every \
         item you add links them, so the main agent can open them later. It may not open them: \
         write each item so it stands without the image, and say what in the image matters."
    )
}

/// The ids of the items in append-only `todo_write` arguments.
fn todo_ids_in_args(args: &serde_json::Value) -> Vec<String> {
    args.get("todos")
        .and_then(serde_json::Value::as_array)
        .map(|todos| {
            todos
                .iter()
                .filter_map(|t| t.get("id")?.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// What one capture run appended, before anyone is told about it.
#[derive(Debug, Clone)]
pub(super) struct CapturedTodos {
    /// Contents of the appended items, in the order they were added.
    pub added: Vec<String>,
    /// Read-only tool calls the capture agent spent getting there.
    pub tools_used: usize,
    /// The name the session gives the todo tool.
    pub todo_tool: String,
    /// Paths of the request's images, linked to every added item.
    pub attachments: Vec<String>,
}

/// Failure surface of a `/todo` capture run. Typed to the ACP boundary so
/// model errors keep the canonical mapping (rate limits, auth) instead of a
/// flattened string, same as [`SideQuestionError`](crate::session::SideQuestionError).
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum TodoCaptureError {
    #[error("todo capture model call failed: {0}")]
    Sampling(#[from] SamplingError),
    #[error("failed to prepare client: {0}")]
    PrepareClient(String),
    #[error("/todo needs a task-list tool, and this session's agent has none")]
    NoTodoTool,
    #[error(
        "the capture agent finished without adding a todo ({reason}). Transcript: {transcript}"
    )]
    NothingAdded { reason: String, transcript: String },
    #[error("adding the todo failed: {0}")]
    TodoWriteFailed(String),
    #[error("the attached image(s) could not be saved, so nothing was added: {0}")]
    SaveImages(String),
}

/// Tool kinds the capture agent may run. Narrower than the main turn's
/// read-only set (`prepare_tool_call`): `EnterPlan`/`ExitPlan` change session
/// mode and `AskUser` blocks on a human, neither of which a side. Agent
/// nobody is watching may do.
fn is_capture_readable(kind: ToolKind) -> bool {
    matches!(
        kind,
        ToolKind::Read
            | ToolKind::Search
            | ToolKind::Lsp
            | ToolKind::ListDir
            | ToolKind::List
            | ToolKind::MemorySearch
            | ToolKind::MemoryGet
            | ToolKind::WebSearch
            | ToolKind::WebFetch
    )
}

/// Item contents from a `todo_write` call, in order. Everything else the
/// model asked for is dropped: ids, statuses, and `merge`. This is the gate
/// that holds the one-mutation rule. The capture agent is handed the
/// session's real todo tool (so the request stays byte-identical to the main
/// turn's and keeps its prompt cache). This means a `merge: false` replace,
/// a status flip, or a reworded existing item are all one argument away —
/// until they come through here.
fn contents_from_todo_write_args(args: &serde_json::Value) -> Vec<String> {
    args.get("todos")
        .and_then(serde_json::Value::as_array)
        .map(|todos| {
            todos
                .iter()
                .filter_map(|t| {
                    // `content` is optional in the tool's schema and falls back
                    // to the id there too.
                    let text = t
                        .get("content")
                        .and_then(serde_json::Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| t.get("id").and_then(serde_json::Value::as_str))?;
                    Some(text.trim().to_owned())
                })
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Tool-call arguments as JSON, tolerating what models emit. Mirrors the main
/// turn's `prepare_tool_call`: empty arguments mean `{}`, and a run of
/// concatenated objects (`{...}{...}`, which several models produce under
/// load) yields the first one rather than nothing. Anything still unparseable
/// becomes `{"raw": ...}`. The same shape the main turn hands a tool, so the
/// failure is the tool's to report, not a silent drop here.
fn parse_tool_arguments(arguments: &str) -> serde_json::Value {
    use crate::session::helpers::tool_input_parsing::{
        normalize_empty_arguments, try_extract_concatenated_json_objects,
    };
    let normalized = normalize_empty_arguments(arguments);
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(normalized) {
        return value;
    }
    if let Some(objects) = try_extract_concatenated_json_objects(arguments)
        && let Some(first) = objects.into_iter().next()
    {
        return first;
    }
    serde_json::json!({ "raw": arguments })
}

/// Append-only `todo_write` arguments for `contents`.
fn add_only_todo_args(contents: &[String], urgent: bool) -> serde_json::Value {
    add_only_todo_args_with_prefix(contents, urgent, CAPTURE_ID_PREFIX)
}

/// Item id prefix a `/todo` capture mints.
const CAPTURE_ID_PREFIX: &str = "capture";

/// Item id prefix the goal harness mints for the items it copies off the planner's own list.
pub(super) const PLAN_SEED_ID_PREFIX: &str = "plan";

/// [`add_only_todo_args`] with an explicit id prefix. So callers that append
/// their own kind of item (a `/todo` capture, the goal planner's seed) keep
/// their provenance while sharing one. Append-only argument shape.
pub(super) fn add_only_todo_args_with_prefix(
    contents: &[String],
    urgent: bool,
    id_prefix: &str,
) -> serde_json::Value {
    let todos: Vec<serde_json::Value> = contents
        .iter()
        .map(|content| {
            serde_json::json!({
                "id": format!("{id_prefix}-{}", &uuid::Uuid::new_v4().simple().to_string()[..6]),
                "content": content,
                "status": "pending",
            })
        })
        .collect();
    serde_json::json!({ "merge": true, "prepend": urgent, "todos": todos })
}

/// [`captured_todos_reminder_text`], plus where the images of the request are.
fn captured_todos_reminder(
    urgent: bool,
    todo_tool: &str,
    added: &[String],
    attachments: &[String],
) -> String {
    let mut text = captured_todos_reminder_text(urgent, todo_tool, added);
    if attachments.is_empty() {
        return text;
    }
    if urgent {
        text.push_str(
            "\nThe user attached image(s) to the request. Open one with the file read tool if \
             you need it:",
        );
        for path in attachments {
            text.push_str("\n- ");
            text.push_str(path);
        }
    } else {
        text.push_str(
            " The user attached image(s) to the request. The list names their paths under each \
             item, and you can open one with the file read tool if you need it.",
        );
    }
    text
}
/// What the main agent is told after a capture lands. The model treats an
/// item it did not write as somebody else's idea, and cancels it as out of
/// scope. Nothing on the list carries who put it there. The correction has to
/// arrive as its own message: the user assigned this, which makes it in scope
/// by definition. Both variants differ in what they carry, not in tone.
/// `/todo` is explicitly not-now, so naming the items would pull attention
/// onto work the user deferred. It reports the count and points at the list.
/// `/TODO` is "next", so the items ride along and the agent needs no second
/// call to know what it is about to do.
fn captured_todos_reminder_text(urgent: bool, todo_tool: &str, added: &[String]) -> String {
    let one = added.len() == 1;
    if urgent {
        let todo = if one { "a todo" } else { "todos" };
        let mut text = format!(
            "The user added {todo} they want you to handle once you're done with your current \
             step. Start doing it once you've completed your current unit of work, but do not \
             interrupt/abandon your current unit of work. The TODO(s) are:"
        );
        for item in added {
            text.push_str("\n- ");
            text.push_str(item);
        }
        return text;
    }
    let todos = if one { "a new todo" } else { "new todos" };
    format!(
        "The user has assigned {todos}, with the explicit intention that you handle them \
         *after* you've finished what you're currently working on (if they wanted it done now, \
         they would've said so instead of using the todo system). Check out the todo list with \
         `{todo_tool}` (empty `todos`) when you have a moment."
    )
}

/// One line of the capture agent's transcript, for the task window that shows
/// this run. Rendered here rather than client-side: the client never sees the
/// capture agent's conversation. A `ConversationItem` is not something the
/// tasks pane knows how to draw.
fn transcript_lines(items: &[ConversationItem]) -> String {
    let mut out = String::new();
    for item in items {
        match item {
            ConversationItem::Assistant(a) => {
                if !a.content.trim().is_empty() {
                    out.push_str(a.content.trim());
                    out.push('\n');
                }
                for call in &a.tool_calls {
                    out.push_str(&format!("→ {}({})\n", call.name, call.arguments.trim()));
                }
            }
            ConversationItem::ToolResult(r) => {
                out.push_str("← ");
                out.push_str(r.content.trim());
                out.push('\n');
            }
            // Reasoning is the model's scratch space and the snapshot is the parent conversation the user already read.
            _ => {}
        }
    }
    out
}

/// What the capture loop does with one tool call the model emitted.
#[derive(Debug, PartialEq, Eq)]
enum CaptureAction {
    /// Run it for real and feed the output back.
    Read,
    /// Sanitize it into an append and run it.
    Append,
    /// Never run it; feed this sentence back instead.
    Refuse(String),
}

/// What one dispatched call did.
struct CaptureToolOutcome {
    /// The tool result text the capture agent sees next turn.
    result_text: String,
    /// Contents that landed on the todo list.
    appended: Vec<String>,
    /// Whether this call came out of the read-only budget.
    spent_a_read: bool,
    /// Why the append failed, when one was attempted and refused.
    append_error: Option<String>,
}

impl CaptureToolOutcome {
    /// The common case: the call changed nothing and only produced text.
    fn said(result_text: String) -> Self {
        Self {
            result_text,
            appended: Vec::new(),
            spent_a_read: false,
            append_error: None,
        }
    }
}

/// Classify one tool call. This is the enforcement: a call that is neither the
/// todo tool nor a readable one never reaches dispatch. The refusals are
/// written to steer the next turn toward the write, because a refusal the
/// model cannot act on burns the turn budget. `todo_tool` is the name the todo
/// tool is advertised under in THIS session, which is the name. The model
/// calls it by — not the canonical `todo_write`, which a `name_override` can
/// rename out from under both.
fn capture_action(
    name: &str,
    kind: Option<ToolKind>,
    todo_tool: &str,
    tools_used: usize,
) -> CaptureAction {
    // The append is always available: it is the thing the run exists to do.
    // A spent read budget must not strand the agent with nothing to call.
    if name == todo_tool {
        return CaptureAction::Append;
    }
    if !kind.is_some_and(is_capture_readable) {
        return CaptureAction::Refuse(format!(
            "`{name}` was not run: adding todo items is the todo-capture agent's only \
             permitted mutation, and read-only tools are the only others it may call. \
             Put the work in a todo item with `{todo_tool}` instead."
        ));
    }
    if tools_used >= MAX_TOOL_CALLS {
        return CaptureAction::Refuse(format!(
            "Read-only budget spent ({MAX_TOOL_CALLS} calls). Call `{todo_tool}` now \
             with what you have."
        ));
    }
    CaptureAction::Read
}

/// Consider the items one model response.
fn echoed_response_items(
    items: Vec<ConversationItem>,
    strip_reasoning: bool,
) -> Vec<ConversationItem> {
    if strip_reasoning {
        xai_chat_state::compaction_utils::strip_reasoning_blocks(items)
    } else {
        items
    }
}

/// The nudge a run spends when the model answers with prose instead of
/// calling the todo tool. Cheaper models do this; a second empty answer is
/// taken as "this model will not call it" rather than nudged again.
fn no_tool_call_nudge(tag: &str, todo_tool: &str) -> ConversationItem {
    ConversationItem::user(format!(
        "<{tag}>Nothing was added: a todo only lands on the list through a \
         `{todo_tool}` call, and prose is not one. Call `{todo_tool}` now with the \
         item(s), and reply with nothing else.</{tag}>"
    ))
}

/// Last-chance user turn when the capture loop spent its budget without a
/// write. Reads are refused on the turn that follows (`tools_used` is forced
/// to the cap), so this is the one remaining action.
fn write_only_retry_nudge(tag: &str, todo_tool: &str, request: &str) -> ConversationItem {
    ConversationItem::user(format!(
        "<{tag}>You finished without calling `{todo_tool}`. That call is the ONLY \
         deliverable of this run — reads, refusals, empty replies, and prose do \
         not count. Call `{todo_tool}` NOW with the item(s) for this request, and \
         nothing else:\n{request}</{tag}>"
    ))
}

/// Best-effort capture-agent transcript under `{session_dir}/todo-captures/`.
/// A missed `todo_write` is diagnosable from this file instead of only
/// "Try sending again".
fn persist_todo_capture_transcript(
    session_dir: &Path,
    conv_id: &str,
    items: &[ConversationItem],
) -> Result<PathBuf, String> {
    let dir = session_dir.join("todo-captures");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("{conv_id}.jsonl"));
    let mut buf = Vec::new();
    for item in items {
        serde_json::to_writer(&mut buf, item).map_err(|e| e.to_string())?;
        buf.push(b'\n');
    }
    std::fs::write(&path, &buf).map_err(|e| e.to_string())?;
    Ok(path)
}

fn transcript_label(result: Result<PathBuf, String>) -> String {
    match result {
        Ok(path) => path.display().to_string(),
        Err(e) => format!("not written ({e})"),
    }
}

fn todo_capture_instruction_text(tag: &str, todo_tool: &str, request: &str) -> String {
    format!(
        "<{tag}>You are a todo-capture agent: a separate, lightweight agent \
         spawned to turn one request from the user into items on the shared \
         todo list.\n\n\
         CONTEXT:\n\
         - The main agent is NOT interrupted; it keeps working while you run\n\
         - You share its conversation context but are a separate instance\n\
         - Do NOT reference being interrupted or what you were \"previously doing\"\n\n\
         YOUR JOB, IN ORDER:\n\
         1. Spend a few READ-ONLY tool calls (read, search, list) if and only if \
         you need them to name the work concretely. Skip this entirely when the \
         request is already specific.\n\
         2. Call `{todo_tool}` with the item(s) to add, then stop. That call is \
         the ONLY deliverable: a run that ends without `{todo_tool}` has failed. \
         Do not answer in prose. Do not summarize. Do not stop after reading.\n\n\
         CONSTRAINTS, enforced outside this prompt — a call that breaks one is \
         refused and never runs, so do not spend a turn on it:\n\
         - Adding todo items is your ONLY permitted mutation. Every edit, write, \
         shell command, and subagent call is refused.\n\
         - Your `{todo_tool}` call APPENDS: the ids you send are replaced with \
         fresh ones, statuses are forced to pending, and existing items are \
         untouched. You cannot complete, reword, reorder, or drop the main \
         agent's work.\n\
         - You get at most {MAX_MODEL_CALLS} turns and {MAX_TOOL_CALLS} \
         read-only tool calls. Spend them on the write, not on investigation.\n\n\
         You MUST call `{todo_tool}` before you finish. Prose is not a todo.\n\n\
         Write items the main agent can act on later without you: state the \
         outcome, and name the file, symbol, or command when you have one. One \
         item per separable piece of work — do not inflate a single ask into a \
         checklist.\n\n\
         The user's request follows.</{tag}>\n\n\
         {request}"
    )
}

impl SessionActor {
    /// Run a `/todo` capture: a few read-only tool calls to name the work, then
    /// one append to the todo list. Never touches the parent conversation, and
    /// never interrupts the running turn.
    pub(super) async fn handle_todo_capture(
        &self,
        request: &str,
        images: Vec<acp::ImageContent>,
        urgent: bool,
        capture_id: &str,
    ) -> Result<TodoCaptureOutcome, TodoCaptureError> {
        let CapturedTodos {
            added,
            tools_used,
            todo_tool,
            attachments,
        } = self
            .run_todo_capture(request, images, urgent, capture_id)
            .await?;
        // The list alone does not say who wrote an item.
        let reminder = captured_todos_reminder(urgent, &todo_tool, &added, &attachments);
        let wake_reminder = if self.turn_is_running() {
            self.deliver_reminder_to_main_agent(reminder);
            None
        } else {
            Some(reminder)
        };
        Ok(TodoCaptureOutcome {
            added,
            tools_used,
            wake_reminder,
            attachments,
        })
    }

    /// Normalize the request's images, save them under the session's assets
    /// directory, and say what the capture agent is told about them.
    async fn prepare_capture_images(
        &self,
        images: Vec<acp::ImageContent>,
    ) -> Result<CaptureImages, TodoCaptureError> {
        if images.is_empty() {
            return Ok(CaptureImages::default());
        }
        use crate::session::image_normalize;
        let is_cursor = self.is_cursor_harness();
        let norm = image_normalize::normalize_images(images, is_cursor).await;
        let mut note = String::new();
        if let Some((notice, notes)) = image_normalize::dropped_to_envelope(norm.dropped, is_cursor)
        {
            note.push_str(&notice);
            self.send_xai_notification(
                crate::extensions::notification::SessionUpdate::ImageDropped { notes },
            )
            .await;
        }
        if norm.images.is_empty() {
            return Ok(CaptureImages {
                note,
                ..CaptureImages::default()
            });
        }
        let session_dir = crate::session::persistence::session_dir(&self.session_info);
        let paths: Vec<String> =
            crate::session::image_describe::persist_user_images(&session_dir, &norm.images)
                .map_err(|e| TodoCaptureError::SaveImages(e.to_string()))?
                .into_iter()
                .map(|image| image.path.to_string_lossy().into_owned())
                .collect();
        note.push_str(&capture_images_note(paths.len(), !is_cursor));
        Ok(CaptureImages {
            // Cursor cannot take an inline image.
            inline: if is_cursor { Vec::new() } else { norm.images },
            paths,
            note,
        })
    }

    /// The capture run alone: it appends the items and tells nobody. A lite `/goal` uses it to seed the list.
    pub(super) async fn run_todo_capture(
        &self,
        request: &str,
        images: Vec<acp::ImageContent>,
        urgent: bool,
        capture_id: &str,
    ) -> Result<CapturedTodos, TodoCaptureError> {
        let bridge = self.agent.borrow().tool_bridge().clone();
        let todo_tool = self.resolve_capture_todo_tool(&bridge).await?;
        let CaptureImages {
            inline: inline_images,
            paths: attachments,
            note: images_note,
        } = self.prepare_capture_images(images).await?;
        let request = format!("{request}{images_note}");
        let request = request.as_str();

        // A pinned `todo_capture` slot brings its own client and its own
        // window, so the capture reaches the endpoint that serves it.
        let setup = self
            .prepare_side_call("todo_capture")
            .await
            .map_err(|e| TodoCaptureError::PrepareClient(e.to_string()))?;
        let sampling_client = setup.client;

        // Only the Messages backend rejects thinking blocks it was not configured for; every other backend keeps reasoning verbatim.
        let strip_reasoning = setup.strip_reasoning;
        let reasoning_effort = setup.reasoning_effort;
        let context_window = setup.context_window;
        let model = setup.model;

        let tag = self.reminder_wrapper_tag();
        let conversation = self.chat_state_handle.get_conversation().await;
        // Fit the snapshot to THIS model's window rather than sending the
        // conversation whole. A small-window model would otherwise fail the
        // capture with a context-length error. This is deterministic and
        // never retried.
        let mut items = crate::session::helpers::session_recap::budget_instruction_items(
            conversation,
            self.todo_capture_instruction(&todo_tool, request),
            strip_reasoning,
            context_window.saturating_sub(LOOP_GROWTH_RESERVE_TOKENS),
        );
        // The instruction is the last item. The images ride on it, so the parent conversation stays as it was.
        if let Some(instruction) = items.last_mut() {
            for image in &inline_images {
                instruction.add_image(super::prompt_build::pick_user_image_url(image));
            }
        }
        if items.len() == 1 {
            // Only the instruction survived the budget.
            tracing::warn!(
                context_window,
                "todo capture: no conversation fit this model's window; capturing from the request alone"
            );
        }
        // Same tools as the main turn.
        let tool_specs = self.turn_base_tool_specs(&self.prepare_tool_definitions().await);
        let hosted_tools = self.hosted_tools_for_turn();
        // The client minted this id and named its task row after it.
        let conv_id = format!("todo-{capture_id}");
        // Everything after this index is the capture run itself.
        let run_start = items.len();
        let mut streamed = run_start;

        let mut added: Vec<String> = Vec::new();
        let mut tools_used = 0usize;
        // Why the last append attempt failed, if one did.
        let mut append_error: Option<String> = None;
        let mut nudges_left = 1usize;
        let mut turns_done = 0usize;
        let mut refuse_reads = false;
        let mut no_write_reason = format!("no `{todo_tool}` call");

        loop {
            if turns_done >= MAX_MODEL_CALLS {
                if added.is_empty() && append_error.is_none() && !refuse_reads {
                    // Budget spent (prose, refusals, or reads) without a write.
                    items.push(write_only_retry_nudge(tag, &todo_tool, request));
                    refuse_reads = true;
                    no_write_reason =
                        format!("ended after {MAX_MODEL_CALLS} turns without a `{todo_tool}` call");
                } else {
                    break;
                }
            }

            let base_request = self.parent_cached_request(AuxCall {
                items: items.clone(),
                tools: tool_specs.clone(),
                hosted_tools: hosted_tools.clone(),
                model: model.clone(),
                reasoning_effort,
                backend: sampling_client.api_backend(),
                conv_id: conv_id.clone(),
                req_id: format!("xai-todo-{}", uuid::Uuid::new_v4()),
            });
            // One capture is several model calls, so a transient failure on any
            // of them would otherwise throw away the whole run's work. Same
            // bounded budget `/btw` uses.
            let response =
                collect_aux_call(&sampling_client, &base_request, "todo", |e, backoff| {
                    tracing::warn!(
                        backoff_ms = backoff.as_millis() as u64,
                        error = %e,
                        "todo capture transient failure; retrying"
                    );
                })
                .await?;
            log_prompt_cache_usage("todo", sampling_client.api_backend(), &response);

            let calls: Vec<ToolCall> = response.tool_calls().to_vec();
            items.extend(echoed_response_items(response.items, strip_reasoning));
            turns_done += 1;
            self.stream_capture_transcript(capture_id, &items, &mut streamed)
                .await;

            if calls.is_empty() {
                no_write_reason = if refuse_reads {
                    format!("write-only retry answered in prose instead of calling `{todo_tool}`")
                } else {
                    format!("answered in prose instead of calling `{todo_tool}`")
                };
                // A model that answered in prose gets exactly one correction
                // inside the regular budget.
                if refuse_reads {
                    break;
                }
                if nudges_left == 0 {
                    turns_done = MAX_MODEL_CALLS;
                    continue;
                }
                nudges_left -= 1;
                items.push(no_tool_call_nudge(tag, &todo_tool));
                continue;
            }
            let dispatch_used = if refuse_reads {
                MAX_TOOL_CALLS
            } else {
                tools_used
            };
            let mut refused_only = true;
            for call in &calls {
                let outcome = self
                    .run_capture_tool(call, &todo_tool, dispatch_used, urgent, &attachments)
                    .await;
                if outcome.spent_a_read {
                    tools_used += 1;
                    refused_only = false;
                }
                if outcome.append_error.is_some() {
                    append_error = outcome.append_error;
                    refused_only = false;
                }
                if !outcome.appended.is_empty() {
                    refused_only = false;
                }
                added.extend(outcome.appended);
                items.push(ConversationItem::tool_result(
                    call.id.to_string(),
                    outcome.result_text,
                ));
            }
            self.stream_capture_transcript(capture_id, &items, &mut streamed)
                .await;
            if added.is_empty() && refused_only {
                no_write_reason =
                    format!("tool calls were refused and `{todo_tool}` was never invoked");
            }
            // The append is the end of the job.
            if !added.is_empty() {
                break;
            }
        }

        let transcript = transcript_label(persist_todo_capture_transcript(
            &crate::session::persistence::session_dir(&self.session_info),
            &conv_id,
            &items,
        ));
        if added.is_empty() {
            tracing::warn!(
                tools_used,
                turns_done,
                %transcript,
                "todo capture finished without adding a todo"
            );
            return Err(match append_error {
                Some(reason) => {
                    TodoCaptureError::TodoWriteFailed(format!("{reason}. Transcript: {transcript}"))
                }
                None => TodoCaptureError::NothingAdded {
                    reason: no_write_reason,
                    transcript,
                },
            });
        }
        tracing::info!(
            added = added.len(),
            tools_used,
            urgent,
            %transcript,
            "todo capture appended items"
        );
        Ok(CapturedTodos {
            added,
            tools_used,
            todo_tool,
            attachments,
        })
    }

    /// Push the capture run's new transcript lines to the client's task row
    /// for this capture. Advances `streamed` past what it sent, so each line
    /// is delivered once.
    async fn stream_capture_transcript(
        &self,
        capture_id: &str,
        items: &[ConversationItem],
        streamed: &mut usize,
    ) {
        if *streamed >= items.len() {
            return;
        }
        let text = transcript_lines(items.get(*streamed..).unwrap_or(&[]));
        *streamed = items.len();
        if text.is_empty() {
            return;
        }
        self.send_xai_notification(
            crate::extensions::notification::SessionUpdate::TodoCaptureProgress {
                capture_id: capture_id.to_owned(),
                text,
            },
        )
        .await;
    }

    /// The name this session advertises its todo tool under. Any tool of
    /// [`ToolKind::Plan`] serves: [`Self::append_capture_todos`] picks the
    /// append path that the tool's namespace supports.
    pub(super) async fn resolve_capture_todo_tool(
        &self,
        bridge: &xai_grok_tools::bridge::ToolBridge,
    ) -> Result<String, TodoCaptureError> {
        bridge
            .tool_for_kind(ToolKind::Plan)
            .await
            .ok_or(TodoCaptureError::NoTodoTool)
    }

    /// The capture agent's instruction, appended after the snapshot as the
    /// run's one user turn.
    fn todo_capture_instruction(&self, todo_tool: &str, request: &str) -> String {
        todo_capture_instruction_text(self.reminder_wrapper_tag(), todo_tool, request)
    }

    /// Dispatch one tool call from the capture loop.
    async fn run_capture_tool(
        &self,
        call: &ToolCall,
        todo_tool: &str,
        tools_used: usize,
        urgent: bool,
        attachments: &[String],
    ) -> CaptureToolOutcome {
        let args = parse_tool_arguments(&call.arguments);
        let kind = self.agent.borrow().tool_bridge().tool_kind(&call.name);
        match capture_action(&call.name, kind, todo_tool, tools_used) {
            CaptureAction::Refuse(message) => CaptureToolOutcome::said(message),
            CaptureAction::Append => {
                let contents = self.capture_todo_contents(todo_tool, &args).await;
                if contents.is_empty() {
                    return CaptureToolOutcome::said(format!(
                        "No item to add: the `{todo_tool}` call carried no todo content. \
                         Send `todos: [{{\"content\": \"...\"}}]`."
                    ));
                }
                match self
                    .append_capture_todos(
                        todo_tool,
                        &call.id,
                        add_only_todo_args(&contents, urgent),
                        attachments,
                    )
                    .await
                {
                    Ok(text) => CaptureToolOutcome {
                        appended: contents,
                        ..CaptureToolOutcome::said(text)
                    },
                    Err(e) => {
                        tracing::warn!(error = %e, "todo capture: append failed");
                        CaptureToolOutcome {
                            append_error: Some(e.to_string()),
                            ..CaptureToolOutcome::said(format!("Adding the todo failed: {e}"))
                        }
                    }
                }
            }
            CaptureAction::Read => {
                let text = match self
                    .workspace_ops
                    .call_tool(&call.name, args, &call.id, Some(&self.session_info.id.0))
                    .await
                {
                    Ok(result) => {
                        xai_grok_tools::util::truncate_str(&result.prompt_text, TOOL_RESULT_BUDGET)
                            .to_owned()
                    }
                    // A failed read still cost the budget it was given.
                    Err(e) => format!("`{}` failed: {e}", call.name),
                };
                CaptureToolOutcome {
                    spent_a_read: true,
                    ..CaptureToolOutcome::said(text)
                }
            }
        }
    }

    /// The item contents in a todo-tool call, whatever the model spelled
    /// them. Parses through the bridge first, which reverse-maps
    /// client-facing parameter names to canonical ones. A harness may rename
    /// `todos` the same way it renames the tool. It yields the typed input
    /// the tool itself would see. Falls back to reading the JSON directly, so
    /// a call the strict parser rejects (an extra field, a status the schema
    /// does not know) still contributes its content instead of being dropped.
    async fn capture_todo_contents(
        &self,
        todo_tool: &str,
        args: &serde_json::Value,
    ) -> Vec<String> {
        use xai_grok_tools::types::tool_io::ToolInput;
        let bridge = self.agent.borrow().tool_bridge().clone();
        if let Ok(ToolInput::TodoWrite(input)) = bridge.try_parse(todo_tool, args.clone()).await {
            let contents: Vec<String> = input
                .todos
                .iter()
                .filter_map(|t| {
                    let text = t
                        .content
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or(&t.id);
                    let text = text.trim();
                    (!text.is_empty()).then(|| text.to_owned())
                })
                .collect();
            if !contents.is_empty() {
                return contents;
            }
        }
        contents_from_todo_write_args(args)
    }

    /// Run the sanitized append through the session's own todo tool. Do this
    /// so the list, its persisted state. And the client's plan view all move
    /// the way they do when the main agent writes a todo. Dispatch is by the
    /// session's advertised name with canonical parameter names. The registry
    /// reverse-maps client names onto canonical ones and leaves everything
    /// else alone, so canonical keys arrive as themselves under any rename.
    /// A todo tool of another namespace takes no id and no position, so its
    /// append goes to the state itself.
    pub(super) async fn append_capture_todos(
        &self,
        todo_tool: &str,
        call_id: &str,
        args: serde_json::Value,
        attachments: &[String],
    ) -> Result<String, xai_tool_runtime::ToolError> {
        use xai_grok_tools::types::tool::ToolNamespace;
        let namespace = self.agent.borrow().tool_bridge().tool_namespace(todo_tool);
        let ids = todo_ids_in_args(&args);
        let mut text = if namespace != Some(ToolNamespace::GrokBuild) {
            self.append_todos_to_state(&args).await
        } else {
            let result = self
                .workspace_ops
                .call_tool(todo_tool, args, call_id, Some(&self.session_info.id.0))
                .await?;
            if let Some(plan) = crate::session::acp_conversion::acp_plan_update(&result.output) {
                self.send_update(acp::SessionUpdate::Plan(plan), None).await;
            }
            result.prompt_text
        };
        if !attachments.is_empty() {
            self.attach_images_to_todos(&ids, attachments).await;
            text.push_str(&format!(
                "\nLinked {} attached image(s) to the added item(s).",
                attachments.len()
            ));
        }
        Ok(text)
    }

    /// Link saved image paths to the items with `ids`. The model cannot set
    /// the link: no todo tool input carries it. The state is saved and the
    /// client gets the new list, because no tool call does so here.
    async fn attach_images_to_todos(&self, ids: &[String], attachments: &[String]) {
        use crate::tools::todo::{TodoState, plan_entry_from_todo_item};
        use xai_grok_tools::types::resources::State;
        let bridge = self.agent.borrow().tool_bridge().clone();
        let shared = bridge.shared_resources().await;
        let entries: Vec<acp::PlanEntry> = {
            let mut res = shared.lock().await;
            let state = res.get_or_default::<State<TodoState>>();
            for id in ids {
                if !state.0.add_attachments(id, attachments) {
                    tracing::error!(%id, "todo capture: no item to link the attached images to");
                }
            }
            state
                .0
                .todo_items()
                .cloned()
                .map(plan_entry_from_todo_item)
                .collect()
        };
        bridge.persist_state().await;
        self.send_update(acp::SessionUpdate::Plan(acp::Plan::new(entries)), None)
            .await;
    }

    /// Put `objective` on the todo list as one item, with no model call. A
    /// goal start uses this when the capture run adds nothing, so a model
    /// that will not call the todo tool cannot stop a goal.
    pub(super) async fn append_objective_todo(&self, objective: &str) -> Result<(), String> {
        let bridge = self.agent.borrow().tool_bridge().clone();
        let todo_tool = self
            .resolve_capture_todo_tool(&bridge)
            .await
            .map_err(|e| e.to_string())?;
        let call_id = format!("goal-objective-{}", uuid::Uuid::now_v7());
        self.append_capture_todos(
            &todo_tool,
            &call_id,
            add_only_todo_args(&[objective.trim().to_owned()], false),
            &[],
        )
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
    }

    /// Add the items of append-only `todo_write` arguments to the todo state
    /// itself. Every todo tool reads this state, so the session's own tool
    /// sees the items on its next call. No tool call saves the state here, so
    /// this saves it and sends the client the new list.
    async fn append_todos_to_state(&self, args: &serde_json::Value) -> String {
        use crate::tools::todo::{
            TodoItem, TodoPriority, TodoState, TodoStatus, plan_entry_from_todo_item,
        };
        use xai_grok_tools::types::resources::State;
        let prepend = args
            .get("prepend")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let items: Vec<(String, String)> = args
            .get("todos")
            .and_then(serde_json::Value::as_array)
            .map(|todos| {
                todos
                    .iter()
                    .filter_map(|t| {
                        let id = t.get("id")?.as_str()?;
                        let content = t.get("content")?.as_str()?;
                        Some((id.to_owned(), content.to_owned()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let bridge = self.agent.borrow().tool_bridge().clone();
        let shared = bridge.shared_resources().await;
        let entries: Vec<acp::PlanEntry> = {
            let mut res = shared.lock().await;
            let state = res.get_or_default::<State<TodoState>>();
            for (front, (id, content)) in items.iter().enumerate() {
                let item = TodoItem {
                    content: content.clone(),
                    priority: TodoPriority::default(),
                    status: TodoStatus::Pending,
                    meta: None,
                    verification: None,
                    verification_passed: false,
                    archived: false,
                    depends_on: Vec::new(),
                    indent: 0,
                };
                if prepend {
                    state.0.insert_at(front, id.clone(), item);
                } else {
                    state.0.push(id.clone(), item);
                }
            }
            state
                .0
                .todo_items()
                .cloned()
                .map(plan_entry_from_todo_item)
                .collect()
        };
        bridge.persist_state().await;
        self.send_update(acp::SessionUpdate::Plan(acp::Plan::new(entries)), None)
            .await;
        let mut text = String::from("Added to the todo list:");
        for (_, content) in &items {
            text.push_str("\n- ");
            text.push_str(content);
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_only_args_mint_ids_and_force_pending_merge() {
        let args = add_only_todo_args(&["wire the exporter".to_owned()], false);
        assert_eq!(args["merge"], serde_json::json!(true));
        assert_eq!(args["prepend"], serde_json::json!(false));
        let todo = &args["todos"][0];
        assert_eq!(todo["content"], serde_json::json!("wire the exporter"));
        assert_eq!(todo["status"], serde_json::json!("pending"));
        let id = todo["id"].as_str().unwrap();
        assert!(
            id.starts_with("capture-"),
            "{id} must be marked as captured"
        );
        // Calls with the same content must not collide on the list.
        let other = add_only_todo_args(&["wire the exporter".to_owned()], false);
        assert_ne!(id, other["todos"][0]["id"].as_str().unwrap());
    }

    /// `/TODO` differs from `/todo` in exactly one argument. Everything that
    /// holds the one-mutation rule — minted ids, forced pending, merge on. It
    /// is the same at the front of the list as at the back.
    #[test]
    fn urgent_args_prepend_and_change_nothing_else() {
        let args = add_only_todo_args(&["ship the fix".to_owned()], true);
        assert_eq!(args["prepend"], serde_json::json!(true));
        assert_eq!(args["merge"], serde_json::json!(true));
        let todo = &args["todos"][0];
        assert_eq!(todo["status"], serde_json::json!("pending"));
        assert!(todo["id"].as_str().unwrap().starts_with("capture-"));
    }

    /// The model's own ids, statuses and `merge: false` are the ways a
    /// `todo_write` call could touch existing items. All of them are
    /// dropped: only the content survives into [`add_only_todo_args`].
    #[test]
    fn a_replace_call_over_existing_items_survives_as_content_only() {
        let contents = contents_from_todo_write_args(&serde_json::json!({
            "merge": false,
            "todos": [
                {"id": "1", "content": "ship the release", "status": "completed"},
                {"id": "2", "status": "cancelled"},
            ],
        }));
        assert_eq!(contents, vec!["ship the release", "2"]);
        let args = add_only_todo_args(&contents, false);
        assert_eq!(args["merge"], serde_json::json!(true));
        for todo in args["todos"].as_array().unwrap() {
            assert_eq!(todo["status"], serde_json::json!("pending"));
            assert!(todo["id"].as_str().unwrap().starts_with("capture-"));
        }
    }

    #[test]
    fn blank_and_missing_content_do_not_become_items() {
        assert!(
            contents_from_todo_write_args(&serde_json::json!({"todos": [{"content": "   "}]}))
                .is_empty()
        );
        assert!(contents_from_todo_write_args(&serde_json::json!({"todos": []})).is_empty());
        assert!(contents_from_todo_write_args(&serde_json::json!({})).is_empty());
        assert!(contents_from_todo_write_args(&serde_json::Value::Null).is_empty());
    }

    #[test]
    fn the_append_is_reachable_even_with_the_read_budget_spent() {
        assert_eq!(
            capture_action(
                TODO_WRITE,
                Some(ToolKind::Plan),
                TODO_WRITE,
                MAX_TOOL_CALLS + 3
            ),
            CaptureAction::Append
        );
    }

    /// A harness that renames the todo tool renames it for the model too, so
    /// the append is recognized by the session's advertised name. Comparing
    /// against the canonical `todo_write` instead would refuse the call the
    /// run exists to make.
    #[test]
    fn the_append_is_recognized_under_a_renamed_todo_tool() {
        assert_eq!(
            capture_action("TodoWrite", Some(ToolKind::Plan), "TodoWrite", 0),
            CaptureAction::Append
        );
        // And the canonical name is then another unknown tool.
        assert!(matches!(
            capture_action(TODO_WRITE, None, "TodoWrite", 0),
            CaptureAction::Refuse(_)
        ));
    }

    /// A capture turn continues a tool call it made itself, so what the model
    /// returned has to go back verbatim. Dropping the reasoning that came with
    /// a call is what the Responses API rejects the continuation over. Dropping
    /// a hosted search's items leaves the next request describing a search that
    /// never happened.
    #[test]
    fn a_response_is_echoed_whole_unless_the_backend_strips() {
        let response = vec![
            ConversationItem::Reasoning(xai_grok_sampling_types::synthesized_reasoning_item(
                "which file owns the push",
            )),
            ConversationItem::assistant_tool_calls(vec![ToolCall {
                id: "call_todo_1".into(),
                name: "grep".to_string(),
                arguments: r#"{"pattern":"git push"}"#.into(),
                vendor: Default::default(),
            }]),
        ];

        let kept = echoed_response_items(response.clone(), false);
        assert_eq!(kept.len(), 2, "every item rides along by default");
        assert!(matches!(kept[0], ConversationItem::Reasoning(_)));

        // Messages is the backend that cannot take the reasoning.
        let stripped = echoed_response_items(response, true);
        assert!(
            !stripped
                .iter()
                .any(|i| matches!(i, ConversationItem::Reasoning(_))),
            "reasoning must be stripped where the backend rejects it"
        );
        assert!(
            stripped
                .iter()
                .any(|i| matches!(i, ConversationItem::Assistant(a) if !a.tool_calls.is_empty())),
            "stripping reasoning must not take the call with it"
        );
    }

    /// What models emit for arguments: nothing, a run of concatenated
    /// objects, or something that is not JSON at all. The main turn tolerates
    /// all of them; a capture that dropped them would silently lose the write.
    #[test]
    fn tool_arguments_survive_what_models_emit() {
        assert_eq!(parse_tool_arguments(""), serde_json::json!({}));
        assert_eq!(parse_tool_arguments("   "), serde_json::json!({}));
        assert_eq!(
            parse_tool_arguments(r#"{"todos":[{"content":"a"}]}"#),
            serde_json::json!({"todos": [{"content": "a"}]})
        );
        // Concatenated objects: the first one is the call, the rest are the
        // model repeating itself.
        assert_eq!(
            parse_tool_arguments(r#"{"todos":[{"content":"a"}]}{"todos":[{"content":"b"}]}"#),
            serde_json::json!({"todos": [{"content": "a"}]})
        );
        // Unparseable arguments reach the tool as `raw`, the same shape the
        // main turn hands it, so the tool reports the failure.
        assert_eq!(
            parse_tool_arguments("not json"),
            serde_json::json!({"raw": "not json"})
        );
    }

    #[test]
    fn a_mutating_or_unknown_tool_never_reaches_dispatch() {
        for (name, kind) in [
            ("search_replace", Some(ToolKind::Edit)),
            ("bash", Some(ToolKind::Execute)),
            ("spawn_subagent", Some(ToolKind::Task)),
            ("exit_plan_mode", Some(ToolKind::ExitPlan)),
            ("ask_user_question", Some(ToolKind::AskUser)),
            // A name the bridge cannot classify (a hallucinated tool, or one this session does not have) fails closed.
            ("definitely_not_a_tool", None),
        ] {
            match capture_action(name, kind, TODO_WRITE, 0) {
                CaptureAction::Refuse(message) => {
                    assert!(
                        message.contains(name),
                        "refusal must name the tool: {message}"
                    );
                    assert!(
                        message.contains(TODO_WRITE),
                        "refusal must point at the one thing it may do: {message}"
                    );
                }
                other => panic!("{name} must be refused, got {other:?}"),
            }
        }
    }

    #[test]
    fn reads_run_until_the_budget_is_spent_then_are_refused() {
        assert_eq!(
            capture_action(
                "read_file",
                Some(ToolKind::Read),
                TODO_WRITE,
                MAX_TOOL_CALLS - 1
            ),
            CaptureAction::Read
        );
        assert!(matches!(
            capture_action(
                "read_file",
                Some(ToolKind::Read),
                TODO_WRITE,
                MAX_TOOL_CALLS
            ),
            CaptureAction::Refuse(_)
        ));
    }

    #[test]
    fn only_read_kinds_are_runnable() {
        for kind in [
            ToolKind::Read,
            ToolKind::Search,
            ToolKind::Lsp,
            ToolKind::ListDir,
            ToolKind::List,
            ToolKind::MemorySearch,
            ToolKind::MemoryGet,
            ToolKind::WebSearch,
            ToolKind::WebFetch,
        ] {
            assert!(is_capture_readable(kind), "{kind:?} must be runnable");
        }
        // Mutations, and those the main turn counts as read-only but a
        // side agent must not have: plan-mode switches and asking a human.
        for kind in [
            ToolKind::Edit,
            ToolKind::Write,
            ToolKind::Delete,
            ToolKind::Move,
            ToolKind::Execute,
            ToolKind::Task,
            ToolKind::Monitor,
            ToolKind::Workflow,
            ToolKind::Plan,
            ToolKind::EnterPlan,
            ToolKind::ExitPlan,
            ToolKind::AskUser,
        ] {
            assert!(!is_capture_readable(kind), "{kind:?} must be refused");
        }
    }

    #[test]
    fn capture_instruction_requires_todo_write_as_the_deliverable() {
        let text = todo_capture_instruction_text("r", TODO_WRITE, "push to 2 git repos");
        assert!(
            text.contains("ONLY deliverable"),
            "prompt must name todo_write as the deliverable: {text}"
        );
        assert!(
            text.contains(&format!("MUST call `{TODO_WRITE}`")),
            "prompt must require the write: {text}"
        );
        assert!(
            text.contains("push to 2 git repos"),
            "prompt must carry the request: {text}"
        );
        let nudge = format!(
            "{:?}",
            write_only_retry_nudge("r", TODO_WRITE, "push to 2 git repos")
        );
        assert!(nudge.contains(TODO_WRITE), "{nudge}");
        assert!(nudge.contains("ONLY deliverable"), "{nudge}");
    }

    #[test]
    fn capture_transcript_is_written_under_todo_captures() {
        let dir = tempfile::tempdir().expect("tempdir");
        let items = vec![
            ConversationItem::user("add a second remote"),
            ConversationItem::assistant("calling todo_write"),
        ];
        let path = persist_todo_capture_transcript(dir.path(), "todo-abc123", &items)
            .expect("persist must succeed");
        assert_eq!(
            path,
            dir.path().join("todo-captures").join("todo-abc123.jsonl")
        );
        let body = std::fs::read_to_string(&path).expect("transcript readable");
        assert!(body.contains("add a second remote"), "{body}");
        assert!(body.contains("calling todo_write"), "{body}");
        assert_eq!(body.lines().count(), 2);
    }

    /// The bug this message exists for: the agent read a captured item as
    /// somebody else's idea and cancelled it. Both variants have to name the
    /// user as the one who assigned it. Neither may read as "do this now" —
    /// the whole point of the todo system is that it is for afterwards.
    #[test]
    fn both_reminders_name_the_user_and_defer_to_the_current_work() {
        let added = ["add a second remote".to_owned(), "document it".to_owned()];
        for urgent in [false, true] {
            let text = captured_todos_reminder_text(urgent, TODO_WRITE, &added);
            assert!(text.starts_with("The user "), "{text}");
        }
        let calm = captured_todos_reminder_text(false, TODO_WRITE, &added);
        assert!(calm.contains("has assigned new todos"), "{calm}");
        assert!(
            calm.contains("*after* you've finished what you're currently working on"),
            "{calm}"
        );
        assert!(
            calm.contains(TODO_WRITE),
            "the calm notice must say how to read the list: {calm}"
        );
        let urgent = captured_todos_reminder_text(true, TODO_WRITE, &added);
        assert!(
            urgent.contains("do not interrupt/abandon your current unit of work"),
            "{urgent}"
        );
        assert!(
            urgent.contains("once you've completed your current unit of work"),
            "{urgent}"
        );
    }

    /// The read-back the calm notice asks for is an empty `todos` array. It
    /// must not name `merge`: the schema leaves that field out, so the model
    /// cannot see it and must not be told to send it.
    #[test]
    fn the_calm_read_back_names_only_advertised_arguments() {
        let calm = captured_todos_reminder_text(false, TODO_WRITE, &["only one".to_owned()]);
        let tool_at = calm.find(TODO_WRITE).expect("names the tool");
        assert!(calm[tool_at..].contains("empty `todos`"), "{calm}");
        assert!(!calm.contains("merge"), "{calm}");
    }

    /// The items ride along on `/TODO` (it is the next thing the agent does,
    /// so it needs no second call to find out what) and are deliberately left
    /// off `/todo`, where naming them would pull attention onto work the user
    /// deferred.
    #[test]
    fn only_the_urgent_reminder_carries_the_items() {
        let added = ["add a second remote".to_owned()];
        assert!(
            !captured_todos_reminder_text(false, TODO_WRITE, &added)
                .contains("add a second remote")
        );
        assert!(
            captured_todos_reminder_text(true, TODO_WRITE, &added).contains("add a second remote")
        );
    }

    #[test]
    fn a_reminder_says_where_the_attached_images_are() {
        let added = ["match the mock".to_owned()];
        let paths = ["/s/assets/image-1.png".to_owned()];
        let urgent = captured_todos_reminder(true, TODO_WRITE, &added, &paths);
        assert!(urgent.contains("\n- /s/assets/image-1.png"), "{urgent}");
        let calm = captured_todos_reminder(false, TODO_WRITE, &added, &paths);
        assert!(calm.contains("The list names their paths"), "{calm}");
        assert!(!calm.contains("image-1.png"), "{calm}");
        assert_eq!(
            captured_todos_reminder(false, TODO_WRITE, &added, &[]),
            captured_todos_reminder_text(false, TODO_WRITE, &added),
            "no image, no extra text"
        );
    }

    #[test]
    fn one_captured_item_reads_as_singular() {
        let calm = captured_todos_reminder_text(false, TODO_WRITE, &["only one".to_owned()]);
        assert!(calm.contains("has assigned a new todo,"), "{calm}");
        let urgent = captured_todos_reminder_text(true, TODO_WRITE, &["only one".to_owned()]);
        assert!(urgent.contains("added a todo they want you"), "{urgent}");
    }

    /// What the task window shows is the capture agent's own run: what it
    /// said, what it called, and what came back. The parent conversation it
    /// was handed is not part of that — the user already read it.
    #[test]
    fn transcript_renders_the_runs_calls_and_results_only() {
        let items = vec![
            ConversationItem::user("the snapshot the capture agent was handed"),
            ConversationItem::Reasoning(xai_grok_sampling_types::synthesized_reasoning_item(
                "which file owns the push",
            )),
            ConversationItem::assistant("naming the work"),
            ConversationItem::assistant_tool_calls(vec![ToolCall {
                id: "call_1".into(),
                name: "grep".to_string(),
                arguments: r#"{"pattern":"git push"}"#.into(),
                vendor: Default::default(),
            }]),
            ConversationItem::tool_result("call_1".to_string(), "src/push.rs:12".to_string()),
        ];
        let text = transcript_lines(&items);
        assert!(text.contains("naming the work"), "{text}");
        assert!(text.contains(r#"→ grep({"pattern":"git push"})"#), "{text}");
        assert!(text.contains("← src/push.rs:12"), "{text}");
        assert!(
            !text.contains("the snapshot the capture agent was handed"),
            "the parent conversation is not this run: {text}"
        );
        assert!(
            !text.contains("which file owns the push"),
            "reasoning is scratch space, not the run: {text}"
        );
    }

    #[test]
    fn nothing_added_error_names_the_transcript() {
        let err = TodoCaptureError::NothingAdded {
            reason: "answered in prose instead of calling todo_write".into(),
            transcript: "/tmp/sess/todo-captures/todo-x.jsonl".into(),
        };
        let msg = err.to_string();
        assert!(
            msg.contains("the capture agent finished without adding a todo"),
            "{msg}"
        );
        assert!(msg.contains("answered in prose"), "{msg}");
        assert!(
            msg.contains("/tmp/sess/todo-captures/todo-x.jsonl"),
            "{msg}"
        );
    }
}
