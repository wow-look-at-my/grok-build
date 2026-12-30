use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex;

use crate::notification::MonitorEvent;
use crate::notification::types::ToolNotificationHandle;

use crate::computer::types::{TaskKind, TerminalBackend, TerminalRunRequest};
use crate::types::requirements::Expr;
use crate::types::resources::Terminal;
use crate::types::tool::{ToolKind, ToolNamespace};

use super::event;
use super::rate_limiter::{MonitorRateLimiter, RateLimitOutcome};
use super::types::{
    MonitorInput, MonitorMode, MonitorOutput, MonitorStatus, RATE_LIMIT_CAPACITY,
    RATE_LIMIT_REFILL_MS,
};
use super::watch::{self, RawLines, Wake, WakeKind, Watch, WatchState};

#[derive(Debug, Default)]
pub struct MonitorTool;

impl crate::types::tool_metadata::ToolMetadata for MonitorTool {
    fn kind(&self) -> ToolKind {
        ToolKind::Monitor
    }

    fn tool_namespace(&self) -> ToolNamespace {
        ToolNamespace::GrokBuild
    }

    fn description_template(&self) -> &str {
        r#"Watch an external condition in the background and wake when it is met${%- if system_reminders_enabled %} - you can keep working and notifications arrive in the chat${%- endif %}. You give `argv` and conditions. The tool runs the command, repeats it, captures stdout, stderr and the exit code, and decides. Never write a polling loop or a wrapper script for it.

**Modes**: `wait_exit` runs a command that blocks until the thing is done, and wakes you one time when it exits. Use it whenever a native waiter exists; its progress lines wake nobody. `json_poll` runs a command that prints JSON every `interval_s` and tests `done_when` / `fail_when`. `command_poll` does the same for plain text with `done_regex` / `fail_regex` / `done_exit_code`. `line_stream` follows one long-running command line by line.

**The first check runs before this call returns.** The result shows what it saw: the exit code, the keys of the document, the `extract` values and each condition. A command that fails, output that does not parse, or a path to a key that does not exist is `ARM_REJECTED`, and no watch runs. A condition that is already true returns `DONE` or `FAILED` at once. Read the report: it is the proof that the watch looks at real data.

**Wakes**: `DONE`, `FAILED`, `SCHEMA_ERROR` (a path stopped resolving), `PARSE_ERROR`, `WATCHER_ERROR` (polls kept failing, with stderr), `STALE` and `EXPECT_TIMEOUT` (nothing moved; the watch continues), and the end of `timeout_ms`. Silence means the watch polls without error and nothing changed. The status file in the result shows the last poll at any time.

Put every failure signal in `fail_when` / `fail_regex`, so a failure wakes you at once.

Set `persistent: true` for session-length watches (PR monitoring, log tails) -- the monitor runs${%- if tools.by_kind.kill_task_action %} until you call ${{ tools.by_kind.kill_task_action }} or${%- endif %} until the session ends. Otherwise it stops at `timeout_ms` (default 10h)."#
    }

    fn emitted_notifications(&self) -> &'static [&'static str] {
        &["BashExecutionBackgrounded", "MonitorEvent", "TaskCompleted"]
    }

    fn requires_expr(&self) -> Expr<crate::types::requirements::ToolRequirement> {
        Expr::True
    }
}

impl xai_tool_runtime::Tool for MonitorTool {
    type Args = MonitorInput;
    type Output = MonitorOutput;

    fn id(&self) -> xai_tool_protocol::ToolId {
        xai_tool_protocol::ToolId::new("monitor").expect("valid tool id")
    }

    fn description(
        &self,
        _ctx: &::xai_tool_runtime::ListToolsContext,
    ) -> xai_tool_types::ToolDescription {
        xai_tool_types::ToolDescription::new(
            "monitor",
            crate::types::tool_metadata::ToolMetadata::sanitized_description_template(self),
        )
    }

    fn capabilities(&self) -> xai_tool_protocol::ToolCapabilities {
        xai_tool_protocol::ToolCapabilities {
            is_read_only: false,
            tool_scope: Some(xai_tool_protocol::ToolScope::Write),
            ..Default::default()
        }
    }

    #[tracing::instrument(name = "tool.monitor", skip_all)]
    async fn run(
        &self,
        ctx: xai_tool_runtime::ToolCallContext,
        input: MonitorInput,
    ) -> Result<MonitorOutput, xai_tool_runtime::ToolError> {
        use crate::types::tool_metadata::shared_resources;
        let resources = shared_resources(&ctx)?;

        let watch = input
            .to_watch()
            .map_err(|e| xai_tool_runtime::ToolError::invalid_arguments(e.to_string()))?;
        let startup_check = Duration::from_millis(input.resolved_startup_check_ms());

        let (terminal, notification_handle, cwd, session_folder, owner_session_id) = {
            let res = resources.lock().await;
            let terminal = res.require::<Terminal>()?.0.clone();
            let notif = res
                .get::<crate::types::resources::NotificationHandle>()
                .map(|h| h.0.clone())
                .unwrap_or_default();
            let cwd = res
                .get::<crate::types::resources::Cwd>()
                .map(|c| c.0.clone())
                .unwrap_or_else(|| std::path::PathBuf::from("."));
            let session_folder = res
                .require::<crate::types::resources::SessionFolder>()?
                .0
                .clone();
            let owner = res
                .get::<crate::types::resources::OwnerSessionId>()
                .map(|o| o.0.clone());
            (terminal, notif, cwd, session_folder, owner)
        };

        // Output file lives in the session folder alongside bash terminal logs.
        let output_file = session_folder
            .join(crate::session_output_dirs::TERMINAL_OUTPUT_DIR)
            .join(format!("monitor-{}.log", ctx.call_id.as_str()));

        // Resources cannot cross the spawn boundary, so the kill tool name is resolved here.
        let kill_tool_name = crate::types::template_renderer::TemplateRenderer::resolve_tool_name(
            &resources,
            crate::types::tool::ToolKind::KillTaskAction,
        )
        .await;

        let output = arm_watch(
            ArmContext {
                terminal,
                notification_handle,
                cwd,
                output_file,
                call_id: ctx.call_id.as_str().to_owned(),
                owner_session_id,
                kill_tool_name,
                description: input.description,
            },
            watch,
            startup_check,
        )
        .await
        .map_err(|e| xai_tool_runtime::ToolError::custom("arm_rejected", e))?;

        tracing::info!(
            task_id = %output.task_id,
            status = ?output.status,
            timeout_ms = output.timeout_ms,
            "Monitor call answered"
        );
        Ok(output)
    }
}

/// What [`arm_watch`] needs from the session.
pub(crate) struct ArmContext {
    pub terminal: Arc<dyn TerminalBackend>,
    pub notification_handle: ToolNotificationHandle,
    pub cwd: std::path::PathBuf,
    pub output_file: std::path::PathBuf,
    pub call_id: String,
    pub owner_session_id: Option<String>,
    pub kill_tool_name: Option<String>,
    pub description: String,
}

const ARM_REJECTED: &str = "ARM_REJECTED. No watch runs. Fix the call and send it again.";

fn run_request(
    ctx: &ArmContext,
    command: String,
    timeout: Duration,
    output_file: std::path::PathBuf,
) -> TerminalRunRequest {
    TerminalRunRequest {
        command,
        working_directory: ctx.cwd.clone(),
        env: std::collections::HashMap::from([("PYTHONUNBUFFERED".to_string(), "1".to_string())]),
        timeout,
        output_byte_limit: 10 * 1024 * 1024,
        output_file,
        notification_handle: ctx.notification_handle.clone(),
        tool_call_id: ctx.call_id.clone(),
        display_command: Some(format!("[monitor] {}", ctx.description)),
        auto_background_on_timeout: false,
        foreground_block_budget: None,
        kind: TaskKind::Monitor,
        owner_session_id: ctx.owner_session_id.clone(),
        description: Some(ctx.description.clone()).filter(|d| !d.trim().is_empty()),
    }
}

/// Run the command of a poll watch one time, in the foreground, and judge the result.
/// `Ok(Some(_))` is a watch that ended on this poll. `Err` is a watch that must not be armed.
async fn first_poll(
    ctx: &ArmContext,
    watch: &Watch,
    state: &mut WatchState,
) -> Result<(String, Option<MonitorStatus>), String> {
    let started = std::time::Instant::now();
    let mut request = run_request(
        ctx,
        watch::probe_command(&watch.spec),
        Duration::from_secs(watch.spec.poll_timeout_s + 15),
        ctx.output_file.with_extension("probe.log"),
    );
    request.notification_handle = ToolNotificationHandle::noop();
    request.tool_call_id = format!("{}-probe", ctx.call_id);
    request.kind = TaskKind::Bash;
    let result = ctx
        .terminal
        .run(request)
        .await
        .map_err(|e| format!("{ARM_REJECTED}\nSPAWN_ERROR: {e}"))?;
    let text = if result.truncated {
        tokio::fs::read_to_string(&result.output_file)
            .await
            .unwrap_or(result.combined_output)
    } else {
        result.combined_output
    };
    let Some(line) = text.lines().rev().find(|l| l.starts_with("@@")) else {
        return Err(format!(
            "{ARM_REJECTED}\nWATCHER_ERROR: the first poll printed no result. exit code: {:?}, timed out: {}\noutput: {}",
            result.exit_code,
            result.timed_out,
            crate::util::truncate_str(text.trim(), 1500)
        ));
    };
    let frame =
        watch::parse_frame(line).map_err(|e| format!("{ARM_REJECTED}\nWATCHER_ERROR: {e}"))?;
    let wake = watch.poll(state, &frame, watch::unix_now(), true);
    let report = watch.probe_report(state, &frame, started.elapsed().as_millis());
    match wake {
        None => Ok((report, None)),
        Some(wake) if wake.kind == WakeKind::Done => Ok((
            format!("{}\n{report}", wake.text),
            Some(MonitorStatus::Done),
        )),
        Some(wake) if wake.kind == WakeKind::Failed => Ok((
            format!("{}\n{report}", wake.text),
            Some(MonitorStatus::Failed),
        )),
        Some(wake) => Err(format!("{ARM_REJECTED}\n{}\n{report}", wake.text)),
    }
}

/// Prove the watch on real data, then start it. A poll watch runs its first poll here.
/// A `wait_exit` or `line_stream` watch gets `startup_check` to fail before the call answers.
pub(crate) async fn arm_watch(
    ctx: ArmContext,
    watch: Watch,
    startup_check: Duration,
) -> Result<MonitorOutput, String> {
    let timeout_ms = watch.spec.timeout_ms;
    let polls = watch.spec.mode.polls();
    let mut state = WatchState::started(watch::unix_now());
    let ended = |status: MonitorStatus, report: String| MonitorOutput {
        task_id: String::new(),
        timeout_ms,
        persistent: timeout_ms == 0,
        status,
        report,
        status_file: None,
    };

    let mut report = String::new();
    if polls {
        let (text, verdict) = first_poll(&ctx, &watch, &mut state).await?;
        if let Some(status) = verdict {
            return Ok(ended(status, text));
        }
        report = text;
    }

    if let Some(parent) = ctx.output_file.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let spec_json = serde_json::to_string_pretty(&watch.spec).map_err(|e| e.to_string())?;
    tokio::fs::write(watch::spec_path(&ctx.output_file), spec_json)
        .await
        .map_err(|e| format!("cannot store the watch spec: {e}"))?;

    let command = if polls {
        watch::loop_command(&watch.spec)
    } else {
        watch::direct_command(&watch.spec)
    };
    let timeout = if timeout_ms == 0 {
        Duration::from_secs(86400 * 365) // long-running (until kill or session end)
    } else {
        Duration::from_millis(timeout_ms)
    };
    let bg_handle = ctx
        .terminal
        .run_background(run_request(&ctx, command, timeout, ctx.output_file.clone()))
        .await
        .map_err(|e| format!("{ARM_REJECTED}\nSPAWN_ERROR: {e}"))?;
    let task_id = bg_handle.task_id.clone();
    let tray_description = Some(ctx.description.clone()).filter(|d| !d.trim().is_empty());

    // Notify the pager so the monitor appears in the tasks pane
    // (same notification that bash background tasks send).
    ctx.notification_handle
        .send_backgrounded(crate::notification::BashExecutionBackgrounded {
            base: crate::notification::BashNotificationBase {
                tool_call_id: ctx.call_id.clone(),
                // The argv the model gave, not the poller script around it.
                command: watch::display_command(&watch.spec.argv),
                output: Vec::new(),
                total_bytes: 0,
                truncated: false,
                cwd: ctx.cwd.clone(),
            },
            output_file: bg_handle.output_file.clone(),
            task_id: task_id.clone(),
            monitor_description: tray_description.clone(),
            description: tray_description,
        });

    if !polls && !startup_check.is_zero() {
        // A waiter that got the result marks the task as waited on, so no completion wake repeats this answer.
        let early = ctx
            .terminal
            .wait_for_completion(&task_id, Some(startup_check))
            .await
            .filter(|snapshot| snapshot.completed);
        if let Some(snapshot) = early {
            let verdict = watch::task_verdict(&snapshot)
                .unwrap_or_else(|| "WATCHER_ERROR: the watch spec is missing".to_string());
            if verdict.starts_with("DONE") {
                return Ok(ended(MonitorStatus::Done, verdict));
            }
            return Err(format!(
                "The command ended during the startup check. No watch runs.\n{verdict}"
            ));
        }
        report = format!(
            "The command still runs after the {} ms startup check.",
            startup_check.as_millis()
        );
    }

    watch::write_status(
        &bg_handle.output_file,
        &watch.status(&state, "watching", None),
    )
    .await;

    // Weak handle: the pipeline must not keep the session's terminal backend.
    let pipeline_terminal = Arc::downgrade(&ctx.terminal);
    let pipeline_task_id = task_id.clone();
    let pipeline_output_file = bg_handle.output_file.clone();
    // Guarded: the tool has already told the caller that the watch runs, so a
    // pipeline that dies mid-run must say so. The log names the pipeline.
    #[allow(clippy::disallowed_methods)]
    xai_spawn::spawn(crate::util::detached::fire_and_forget(
        "monitor pipeline",
        async move {
            supervise_watch(
                &pipeline_task_id,
                &ctx.description,
                pipeline_terminal,
                &ctx.notification_handle,
                &pipeline_output_file,
                ctx.kill_tool_name,
                ctx.owner_session_id,
                0, // fresh pipeline — read from start
                Some((watch, state)),
            )
            .await;
        },
    ));

    Ok(MonitorOutput {
        task_id,
        timeout_ms,
        persistent: timeout_ms == 0,
        status: MonitorStatus::Armed,
        report,
        status_file: Some(
            watch::status_path(&bg_handle.output_file)
                .display()
                .to_string(),
        ),
    })
}

fn send_event(
    notification_handle: &ToolNotificationHandle,
    task_id: &str,
    description: &str,
    text: String,
    owner_session_id: Option<String>,
) {
    notification_handle.send_monitor_event(MonitorEvent {
        task_id: task_id.to_string(),
        description: description.to_string(),
        event_text: event::wrap_monitor_event(description, &text, task_id),
        raw_text: text,
        owner_session_id,
    });
}

/// The entry point of a pipeline that restarts: the watch is read back from the spec stored beside the output file.
pub(crate) async fn supervise_monitor_pipeline(
    task_id: &str,
    description: &str,
    terminal: std::sync::Weak<dyn TerminalBackend>,
    notification_handle: &ToolNotificationHandle,
    output_file: &std::path::Path,
    kill_tool_name: Option<String>,
    owner_session_id: Option<String>,
    start_offset: u64,
) {
    supervise_watch(
        task_id,
        description,
        terminal,
        notification_handle,
        output_file,
        kill_tool_name,
        owner_session_id,
        start_offset,
        None,
    )
    .await;
}

/// Run [`run_monitor_pipeline`] where its death is an event rather than a
/// silence. Every spawned site drops the handle: the monitor tool has already
/// answered by the time the pipeline starts. No caller is left to await it.
/// The reader of a monitor waits on the `MonitorEvent` notifications this
/// pipeline alone produces. A panic, or a spec that cannot be read back,
/// therefore arrives as one more event that names the cause.
/// `owner_session_id` is the session the events route to.
#[allow(clippy::too_many_arguments)]
async fn supervise_watch(
    task_id: &str,
    description: &str,
    terminal: std::sync::Weak<dyn TerminalBackend>,
    notification_handle: &ToolNotificationHandle,
    output_file: &std::path::Path,
    kill_tool_name: Option<String>,
    owner_session_id: Option<String>,
    start_offset: u64,
    armed: Option<(Watch, WatchState)>,
) {
    let loaded = match armed {
        Some(pair) => Ok(pair),
        None => watch::load_spec(output_file)
            .and_then(|spec| Watch::new(spec, None))
            .map(|watch| (watch, WatchState::started(watch::unix_now()))),
    };
    let (watch, state) = match loaded {
        Ok(pair) => pair,
        Err(error) => {
            tracing::error!(task_id, %error, "monitor pipeline cannot start");
            let text = format!("WATCHER_ERROR: the watch cannot continue: {error}");
            send_event(
                notification_handle,
                task_id,
                description,
                text,
                owner_session_id,
            );
            return;
        }
    };
    let round = crate::util::detached::guarded(
        "monitor event pipeline",
        run_monitor_pipeline(
            task_id,
            description,
            terminal,
            notification_handle,
            output_file,
            kill_tool_name,
            start_offset,
            &watch,
            state,
        ),
    )
    .await;
    let Err(panic) = round else {
        return;
    };
    tracing::error!(
        task_id,
        panic = %panic,
        "monitor event pipeline stopped; its task is still running and now streams no events"
    );
    let text = format!("monitor event pipeline stopped: {panic}");
    send_event(
        notification_handle,
        task_id,
        description,
        text,
        owner_session_id,
    );
}

/// Where a restarted pipeline reads from: the start of the line that holds `start_offset`.
/// It also returns the last stdout the poller printed in full, because a later frame can say "same as before".
async fn resume_point(output_file: &std::path::Path, start_offset: u64) -> (u64, Option<Vec<u8>>) {
    let Ok(bytes) = tokio::fs::read(output_file).await else {
        return (start_offset, None);
    };
    let end = (start_offset as usize).min(bytes.len());
    let prefix = bytes.get(..end).unwrap_or_default();
    let aligned = prefix
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |i| i + 1);
    let last_stdout = String::from_utf8_lossy(prefix.get(..aligned).unwrap_or_default())
        .lines()
        .rev()
        .filter_map(|line| watch::parse_frame(line).ok())
        .find_map(|frame| frame.stdout);
    (aligned as u64, last_stdout)
}

/// Background pipeline: reads the task output and judges it by the watch.
/// A poll watch prints one frame for each poll, and a stream prints its own lines.
/// [`supervise_watch`] is what every spawned site calls. Holds the backend as a
/// [`Weak`](std::sync::Weak), never a strong `Arc`: a persistent monitor loops
/// for the session's whole lifetime. A strong ref would pin the terminal actor
/// (and its process) and leak it across sessions on shared-runtime hosts. With
/// a `Weak` the pipeline stops once the session drops its backend, letting
/// `shutdown_all()` reap the process.
#[allow(clippy::too_many_arguments)]
async fn run_monitor_pipeline(
    task_id: &str,
    description: &str,
    terminal: std::sync::Weak<dyn TerminalBackend>,
    notification_handle: &ToolNotificationHandle,
    output_file: &std::path::Path,
    kill_tool_name: Option<String>,
    // Starting file offset. Pass 0 for fresh pipelines or the current file
    // size when re-spawning after reparent to avoid duplicate events.
    start_offset: u64,
    watch: &Watch,
    mut state: WatchState,
) {
    let rate_limiter = Arc::new(Mutex::new(
        MonitorRateLimiter::new(RATE_LIMIT_CAPACITY, RATE_LIMIT_REFILL_MS).with_kill_tool_name(
            kill_tool_name.unwrap_or_else(|| "kill_command_or_subagent".to_string()),
        ),
    ));
    let mode = watch.spec.mode;
    let mut lines = RawLines::default();
    let mut last_read_offset: u64 = start_offset;
    if start_offset > 0 {
        let (aligned, last_stdout) = resume_point(output_file, start_offset).await;
        last_read_offset = aligned;
        if state.last_stdout.is_none() {
            state.last_stdout = last_stdout;
        }
    }
    let mut last_owner: Option<String> = None;
    // A poller that prints no frame for this long is stuck. The clock is monotonic, so a suspended machine does not count.
    let frame_deadline =
        Duration::from_secs(watch.spec.interval_s + watch.spec.poll_timeout_s + 60);
    let mut last_frame = tokio::time::Instant::now();

    loop {
        // Strong handle for this tick only; `None` means the session dropped
        // the backend (torn down with the session), so stop streaming.
        let Some(terminal) = terminal.upgrade() else {
            break;
        };

        // Check if the task is still running.
        let snapshot = terminal.get_task(task_id).await;
        let completed = snapshot.is_none() || snapshot.as_ref().is_some_and(|s| s.completed);

        // Re-read each tick (a reparented monitor follows its new owner); keep
        // the last seen owner so an evicted-snapshot terminal event still routes.
        let snapshot_owner = snapshot.as_ref().and_then(|s| s.owner_session_id.clone());
        if snapshot_owner.is_some() {
            last_owner.clone_from(&snapshot_owner);
        }
        let owner_session_id = snapshot_owner.or_else(|| last_owner.clone());
        let emit = |text: String| {
            send_event(
                notification_handle,
                task_id,
                description,
                text,
                owner_session_id.clone(),
            );
        };

        let new_bytes = read_new_bytes(output_file, &mut last_read_offset).await;
        let mut new_lines = lines.push(&new_bytes);
        if completed && let Some(rest) = lines.flush() {
            new_lines.push(rest);
        }
        let now = watch::unix_now();
        let mut verdict: Option<Wake> = None;
        let progressed = !new_lines.is_empty();
        for line in new_lines {
            let wake = match mode {
                MonitorMode::JsonPoll | MonitorMode::CommandPoll => {
                    last_frame = tokio::time::Instant::now();
                    match watch::parse_frame(&line) {
                        Ok(frame) => watch.poll(&mut state, &frame, now, false),
                        Err(error) => Some(Wake {
                            kind: WakeKind::WatcherError,
                            text: format!("WATCHER_ERROR: {error}"),
                        }),
                    }
                }
                MonitorMode::LineStream => watch.line(&mut state, &line, now),
                MonitorMode::WaitExit => {
                    state.lines += 1;
                    state.last_change_at = now;
                    state.stale_reported = false;
                    None
                }
            };
            let Some(wake) = wake else { continue };
            // The completion message judges the output of a stream that has ended. A second verdict here would repeat it.
            if completed && mode == MonitorMode::LineStream && wake.kind.ends_watch() {
                continue;
            }
            if wake.kind == WakeKind::Event {
                process_event(
                    task_id,
                    description,
                    &wake.text,
                    &rate_limiter,
                    notification_handle,
                    owner_session_id.as_deref(),
                )
                .await;
                continue;
            }
            emit(wake.text.clone());
            if wake.kind.ends_watch() {
                verdict = Some(wake);
                break;
            }
        }

        if !completed && verdict.is_none() {
            if mode.polls() && last_frame.elapsed() > frame_deadline {
                let wake = Wake {
                    kind: WakeKind::WatcherError,
                    text: format!(
                        "WATCHER_ERROR: the poller printed no result for {} s. The watch is stopped.",
                        last_frame.elapsed().as_secs()
                    ),
                };
                emit(wake.text.clone());
                verdict = Some(wake);
            } else if !mode.polls()
                && let Some(wake) = watch.silence(&mut state, now)
            {
                emit(wake.text);
            }
        }

        let flooded = rate_limiter.lock().await.is_killed();
        let ending = completed || flooded || verdict.is_some();
        if progressed || ending {
            let phase = if ending { "ended" } else { "watching" };
            watch::write_status(output_file, &watch.status(&state, phase, verdict.as_ref())).await;
        }
        if !completed && (flooded || verdict.is_some()) {
            // The pipeline has already sent the verdict, and a model-tool kill sends no completion wake.
            terminal.kill_task(task_id).await;
        }
        if ending {
            // A process that ends by itself wakes the agent through `TaskCompleted`.
            break;
        }

        // Drop the strong handle so only the `Weak` is held between ticks.
        drop(terminal);
        tokio::time::sleep(Duration::from_millis(super::types::DEBOUNCE_MS)).await;
    }
}

async fn read_new_bytes(path: &std::path::Path, offset: &mut u64) -> Vec<u8> {
    use tokio::io::AsyncReadExt;

    let Ok(mut file) = tokio::fs::File::open(path).await else {
        return Vec::new();
    };

    let Ok(metadata) = file.metadata().await else {
        return Vec::new();
    };
    let file_len = metadata.len();
    if file_len <= *offset {
        return Vec::new();
    }

    use tokio::io::AsyncSeekExt;
    if file.seek(std::io::SeekFrom::Start(*offset)).await.is_err() {
        return Vec::new();
    }

    let to_read = (file_len - *offset) as usize;
    let mut buf = vec![0u8; to_read.min(1024 * 1024)]; // cap single read at 1MB
    let Ok(n) = file.read(&mut buf).await else {
        return Vec::new();
    };
    buf.truncate(n);
    *offset += n as u64;
    buf
}

async fn process_event(
    task_id: &str,
    description: &str,
    event_text: &str,
    rate_limiter: &Arc<Mutex<MonitorRateLimiter>>,
    notification_handle: &ToolNotificationHandle,
    owner_session_id: Option<&str>,
) {
    let owner = || owner_session_id.map(str::to_string);
    let mut rl = rate_limiter.lock().await;
    match rl.process_event(description) {
        RateLimitOutcome::Allowed { catch_up_notice } => {
            if let Some(notice) = catch_up_notice {
                let wrapped = event::wrap_monitor_event(description, &notice, task_id);
                notification_handle.send_monitor_event(MonitorEvent {
                    task_id: task_id.to_string(),
                    description: description.to_string(),
                    event_text: wrapped,
                    raw_text: notice,
                    owner_session_id: owner(),
                });
            }
            let wrapped = event::wrap_monitor_event(description, event_text, task_id);
            notification_handle.send_monitor_event(MonitorEvent {
                task_id: task_id.to_string(),
                description: description.to_string(),
                event_text: wrapped,
                raw_text: event_text.to_string(),
                owner_session_id: owner(),
            });
        }
        RateLimitOutcome::Suppressed => {
            // Silently dropped.
        }
        RateLimitOutcome::AutoKill { message } => {
            let wrapped = event::wrap_monitor_event(description, &message, task_id);
            notification_handle.send_monitor_event(MonitorEvent {
                task_id: task_id.to_string(),
                description: description.to_string(),
                event_text: wrapped,
                raw_text: message,
                owner_session_id: owner(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer::local::LocalTerminalBackend;
    use crate::computer::types::{TaskKind, TerminalBackend, TerminalRunRequest};
    use crate::notification::types::ToolNotification;
    use std::time::Duration;

    /// A stream watch that reports every line.
    fn every_line_spec() -> watch::WatchSpec {
        let mut spec = watch::test_spec(MonitorMode::LineStream, &["true"]);
        spec.event_regex = Some(".".to_string());
        spec
    }

    fn every_line() -> Watch {
        Watch::new(every_line_spec(), None).unwrap()
    }

    fn store_spec(output_file: &std::path::Path, spec: &watch::WatchSpec) {
        let text = serde_json::to_string(spec).unwrap();
        std::fs::write(watch::spec_path(output_file), text).unwrap();
    }

    struct Armed {
        _dir: tempfile::TempDir,
        backend: Arc<dyn TerminalBackend>,
        result: Result<MonitorOutput, String>,
        notifications: tokio::sync::mpsc::UnboundedReceiver<ToolNotification>,
    }

    /// Arm a watch on a real local terminal, the way `MonitorTool::run` does.
    async fn arm(input: MonitorInput) -> Armed {
        let dir = tempfile::tempdir().unwrap();
        let backend: Arc<dyn TerminalBackend> = Arc::new(LocalTerminalBackend::new());
        let (tx, notifications) = tokio::sync::mpsc::unbounded_channel();
        let startup_check = Duration::from_millis(input.resolved_startup_check_ms());
        let result = arm_watch(
            ArmContext {
                terminal: backend.clone(),
                notification_handle: ToolNotificationHandle::from_sender(tx),
                cwd: dir.path().to_path_buf(),
                output_file: dir.path().join("monitor-call.log"),
                call_id: "call".to_string(),
                owner_session_id: Some("session-A".to_string()),
                kill_tool_name: None,
                description: input.description.clone(),
            },
            input.to_watch().expect("a valid watch"),
            startup_check,
        )
        .await;
        Armed {
            _dir: dir,
            backend,
            result,
            notifications,
        }
    }

    /// The next monitor event, or `None` when none arrives in `wait`.
    async fn next_event(armed: &mut Armed, wait: Duration) -> Option<String> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let notification = tokio::time::timeout_at(deadline, armed.notifications.recv())
                .await
                .ok()??;
            if let ToolNotification::MonitorEvent(event) = notification {
                return Some(event.raw_text);
            }
        }
    }

    fn input(mode: MonitorMode, argv: &[&str]) -> MonitorInput {
        super::super::types::test_input(mode, argv)
    }

    const RUN_LIST: &str = r#"{"id": 4217, "runs": [{"number": 12, "status": "SUCCESS", "job": {"name": "package"}}]}"#;

    /// A condition on a key that the document does not have.
    /// The call must fail before anything runs in the background, and it must name the real keys.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_guessed_key_is_rejected_before_the_watch_is_armed() {
        let mut call = input(MonitorMode::JsonPoll, &["echo", RUN_LIST]);
        call.done_when =
            Some("any($.entries, b => b.title == 'package' && b.status == 'SUCCESS')".to_string());
        let armed = arm(call).await;
        let error = armed.result.expect_err("a guessed key must not arm");
        assert!(error.contains("ARM_REJECTED"), "{error}");
        assert!(error.contains("SCHEMA_ERROR"), "{error}");
        assert!(error.contains("key 'entries' does not exist"), "{error}");
        assert!(error.contains("runs"), "{error}");
        assert!(
            armed.backend.list_tasks().await.iter().all(|t| t.completed),
            "a rejected watch leaves nothing running"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_condition_that_is_already_true_answers_in_the_call() {
        let mut call = input(MonitorMode::JsonPoll, &["echo", RUN_LIST]);
        call.assert_initial = Some("$.id == 4217".to_string());
        call.done_when =
            Some("any($.runs, b => b.job.name == 'package' && b.status == 'SUCCESS')".to_string());
        let armed = arm(call).await;
        let output = armed.result.expect("the first poll is the answer");
        assert_eq!(output.status, MonitorStatus::Done);
        assert!(output.task_id.is_empty());
        assert!(
            output.report.starts_with("DONE: done_when is true"),
            "{}",
            output.report
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_command_that_fails_on_the_first_poll_is_rejected_with_its_stderr() {
        let mut call = input(
            MonitorMode::JsonPoll,
            &["sh", "-c", "echo 'not logged in' >&2; exit 4"],
        );
        call.done_when = Some("$.done == true".to_string());
        let error = arm(call)
            .await
            .result
            .expect_err("a failing command must not arm");
        assert!(error.contains("WATCHER_ERROR"), "{error}");
        assert!(error.contains("exit code: 4"), "{error}");
        assert!(error.contains("not logged in"), "{error}");

        let mut call = input(MonitorMode::JsonPoll, &["no-such-program-for-this-test"]);
        call.done_when = Some("$.done == true".to_string());
        let error = arm(call)
            .await
            .result
            .expect_err("a missing program must not arm");
        assert!(error.contains("exit code: 127"), "{error}");
    }

    /// The whole path of a poll watch: it arms on a pending state. The background poll that sees the change wakes the agent and stops the task.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_poll_watch_wakes_when_the_condition_turns_true() {
        let dir = tempfile::tempdir().unwrap();
        let state_file = dir.path().join("state.json");
        std::fs::write(&state_file, r#"{"jobs": []}"#).unwrap();
        let mut call = input(
            MonitorMode::JsonPoll,
            &["cat", state_file.to_str().unwrap()],
        );
        call.interval_s = Some(1);
        call.extract = Some(std::collections::BTreeMap::from([(
            "jobs".to_string(),
            "map($.jobs, j => [j.name, j.status])".to_string(),
        )]));
        call.done_when =
            Some("any($.jobs, j => j.name == 'package' && j.status == 'SUCCESS')".to_string());
        let mut armed = arm(call).await;
        let output = armed.result.clone().expect("a pending state arms");
        assert_eq!(output.status, MonitorStatus::Armed);
        assert!(
            output.report.contains("done_when: false"),
            "{}",
            output.report
        );
        assert!(
            output.report.contains("object with keys [jobs]"),
            "{}",
            output.report
        );

        assert_eq!(
            next_event(&mut armed, Duration::from_millis(2500)).await,
            None,
            "a pending poll wakes nobody"
        );
        std::fs::write(
            &state_file,
            r#"{"jobs": [{"name": "package", "status": "SUCCESS"}]}"#,
        )
        .unwrap();
        let event = next_event(&mut armed, Duration::from_secs(10))
            .await
            .expect("the poll that sees the change must wake the agent");
        assert!(event.starts_with("DONE: done_when is true"), "{event}");
        assert!(event.contains(r#"["package","SUCCESS"]"#), "{event}");

        let status_file = output
            .status_file
            .expect("an armed watch names its status file");
        let mut ended = false;
        for _ in 0..50 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let status: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&status_file).unwrap()).unwrap();
            let task = armed.backend.get_task(&output.task_id).await;
            if status.get("phase").and_then(|p| p.as_str()) == Some("ended")
                && task.is_none_or(|t| t.completed)
            {
                ended = true;
                break;
            }
        }
        assert!(
            ended,
            "the verdict must stop the poller and close the status file"
        );
    }

    /// A key that exists on no element yet cannot be checked at arm time. The first poll that has an element must end the watch.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_guessed_item_key_wakes_on_the_first_item() {
        let dir = tempfile::tempdir().unwrap();
        let state_file = dir.path().join("state.json");
        std::fs::write(&state_file, r#"{"jobs": []}"#).unwrap();
        let mut call = input(
            MonitorMode::JsonPoll,
            &["cat", state_file.to_str().unwrap()],
        );
        call.interval_s = Some(1);
        call.done_when = Some("any($.jobs, j => j.title == 'package')".to_string());
        let mut armed = arm(call).await;
        armed.result.clone().expect("an empty list arms");
        std::fs::write(
            &state_file,
            r#"{"jobs": [{"name": "package", "status": "RUNNING"}]}"#,
        )
        .unwrap();
        let event = next_event(&mut armed, Duration::from_secs(10))
            .await
            .expect("the first item must expose the wrong key");
        assert!(event.starts_with("SCHEMA_ERROR"), "{event}");
        assert!(event.contains("Available keys: [name, status]"), "{event}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn polls_that_keep_failing_end_the_watch_with_the_stderr() {
        let dir = tempfile::tempdir().unwrap();
        let state_file = dir.path().join("state.json");
        std::fs::write(&state_file, r#"{"done": false}"#).unwrap();
        let mut call = input(
            MonitorMode::JsonPoll,
            &["cat", state_file.to_str().unwrap()],
        );
        call.interval_s = Some(1);
        call.max_consecutive_errors = Some(2);
        call.done_when = Some("$.done == true".to_string());
        let mut armed = arm(call).await;
        armed.result.clone().expect("a readable file arms");
        std::fs::remove_file(&state_file).unwrap();
        let event = next_event(&mut armed, Duration::from_secs(10))
            .await
            .expect("failing polls must wake the agent");
        assert!(event.starts_with("WATCHER_ERROR"), "{event}");
        assert!(event.contains("No such file"), "{event}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_waiter_that_fails_at_once_is_reported_in_the_call() {
        let call = input(
            MonitorMode::WaitExit,
            &["sh", "-c", "echo 'unknown flag: --jobb' >&2; exit 2"],
        );
        let error = arm(call)
            .await
            .result
            .expect_err("an early failure must not arm");
        assert!(error.contains("ended during the startup check"), "{error}");
        assert!(error.contains("FAILED: it exited with code 2"), "{error}");
        assert!(error.contains("unknown flag: --jobb"), "{error}");

        let output = arm(input(MonitorMode::WaitExit, &["true"]))
            .await
            .result
            .expect("an early success is an answer");
        assert_eq!(output.status, MonitorStatus::Done);
    }

    /// A native waiter prints progress. None of it wakes the agent, and the exit carries the verdict.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_waiter_wakes_nobody_until_it_exits() {
        let mut call = input(
            MonitorMode::WaitExit,
            &["sh", "-c", "echo waiting; sleep 1; echo 'job done'; exit 3"],
        );
        call.startup_check_ms = Some(300);
        let mut armed = arm(call).await;
        let output = armed.result.clone().expect("a running waiter arms");
        assert_eq!(output.status, MonitorStatus::Armed);
        let mut completed = None;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while completed.is_none() {
            let notification = tokio::time::timeout_at(deadline, armed.notifications.recv())
                .await
                .expect("the exit of the waiter must be reported")
                .expect("the notification channel is open");
            match notification {
                ToolNotification::MonitorEvent(event) => {
                    panic!(
                        "progress output must not wake the agent: {}",
                        event.raw_text
                    )
                }
                ToolNotification::TaskCompleted(snapshot) => completed = Some(snapshot),
                _ => {}
            }
        }
        let snapshot = completed.unwrap();
        assert!(
            !snapshot.is_auto_wake_suppressed(),
            "the exit must wake the agent"
        );
        let message = crate::reminders::task_completion::format_monitor_completion(&snapshot, None);
        assert!(
            message.contains("FAILED: it exited with code 3"),
            "{message}"
        );
        assert!(message.contains("job done"), "{message}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stream_wakes_on_the_matching_line_and_is_stopped() {
        let mut call = input(
            MonitorMode::LineStream,
            &[
                "sh",
                "-c",
                "echo booting; sleep 1; echo 'server ready'; sleep 30",
            ],
        );
        call.startup_check_ms = Some(300);
        call.done_regex = Some("ready$".to_string());
        let mut armed = arm(call).await;
        let output = armed.result.clone().expect("a running stream arms");
        let event = next_event(&mut armed, Duration::from_secs(10))
            .await
            .expect("the matching line must wake the agent");
        assert_eq!(event, "DONE: done_regex matched: server ready");
        let mut stopped = false;
        for _ in 0..50 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if armed
                .backend
                .get_task(&output.task_id)
                .await
                .is_none_or(|t| t.completed)
            {
                stopped = true;
                break;
            }
        }
        assert!(stopped, "a verdict must stop the stream");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stream_that_ends_early_is_not_armed() {
        let mut call = input(
            MonitorMode::LineStream,
            &["sh", "-c", "echo 'connection refused'; exit 255"],
        );
        call.done_regex = Some("ready".to_string());
        let error = arm(call)
            .await
            .result
            .expect_err("a dead stream must not arm");
        assert!(error.contains("STREAM_ENDED_WITHOUT_MATCH"), "{error}");
        assert!(error.contains("connection refused"), "{error}");
    }

    /// A persistent monitor must not keep the session's terminal backend (and thus the monitored process) alive after the session releases its
    /// handle. The monitored process, the terminal actor, and the pipeline all leaked once the session ended. The interactive CLI only masked this
    /// because each session owns a dedicated thread+runtime that is torn down on session exit.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn persistent_monitor_released_when_session_drops_backend() {
        let tmp = tempfile::tempdir().unwrap();
        let output_file = tmp.path().join("monitor.log");
        store_spec(&output_file, &every_line_spec());

        // Session-owned terminal backend (mirrors multi-session hosts that
        // build one LocalTerminalBackend per session on a shared runtime).
        let backend: Arc<dyn TerminalBackend> = Arc::new(LocalTerminalBackend::new());
        let weak = Arc::downgrade(&backend);

        // Start a persistent monitor: a process that effectively never exits.
        let handle = backend
            .run_background(TerminalRunRequest {
                command: "while true; do echo tick; sleep 0.1; done".to_string(),
                working_directory: tmp.path().to_path_buf(),
                env: std::collections::HashMap::new(),
                timeout: Duration::from_secs(86_400 * 365),
                output_byte_limit: 10 * 1024 * 1024,
                output_file: output_file.clone(),
                notification_handle: ToolNotificationHandle::noop(),
                tool_call_id: "tc-monitor".to_string(),
                display_command: Some("[monitor] tick".to_string()),
                auto_background_on_timeout: false,
                foreground_block_budget: None,
                kind: TaskKind::Monitor,
                owner_session_id: Some("session-A".to_string()),
                description: None,
            })
            .await
            .expect("spawn monitor");
        let task_id = handle.task_id.clone();

        // Spawn the streaming pipeline exactly like `MonitorTool::run`.
        let pipeline_terminal = Arc::downgrade(&backend);
        let pipeline_output = output_file.clone();
        let pipeline_task_id = task_id.clone();
        xai_spawn::spawn(async move {
            run_monitor_pipeline(
                &pipeline_task_id,
                "tick",
                pipeline_terminal,
                &ToolNotificationHandle::noop(),
                &pipeline_output,
                None,
                0,
                &every_line(),
                WatchState::started(0),
            )
            .await;
        });

        // The monitor is running and visible.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            backend.get_task(&task_id).await.is_some(),
            "monitor task should be running before the session ends"
        );

        // Session ends: drop every session-owned reference to the backend.
        // Only the pipeline's (weak) reference remains.
        drop(handle);
        drop(backend);

        // The backend — and the monitored process it owns — must be reclaimed
        // promptly. If the pipeline holds a strong `Arc`, `weak.upgrade()` never
        // returns `None` and the actor's `shutdown_all` never reaps the process.
        let mut reclaimed = false;
        for _ in 0..50 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if weak.upgrade().is_none() {
                reclaimed = true;
                break;
            }
        }
        assert!(
            reclaimed,
            "monitor pipeline leaked the terminal backend past session end"
        );
    }

    /// On exit the pipeline must NOT emit a terminal `[monitor ended]` event (wake is owned by
    /// `TaskCompleted` auto-wake). Stdout lines still stream as MonitorEvents with the owner stamp
    /// so mid-run ticks reach the right session.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn monitor_exit_does_not_emit_terminal_ended_event() {
        let tmp = tempfile::tempdir().unwrap();
        let output_file = tmp.path().join("monitor.log");
        store_spec(&output_file, &every_line_spec());
        let backend: Arc<dyn TerminalBackend> = Arc::new(LocalTerminalBackend::new());

        let handle = backend
            .run_background(TerminalRunRequest {
                command: "echo done".to_string(),
                working_directory: tmp.path().to_path_buf(),
                env: std::collections::HashMap::new(),
                timeout: Duration::from_secs(60),
                output_byte_limit: 10 * 1024 * 1024,
                output_file: output_file.clone(),
                notification_handle: ToolNotificationHandle::noop(),
                tool_call_id: "tc-exit".to_string(),
                display_command: Some("[monitor] done".to_string()),
                auto_background_on_timeout: false,
                foreground_block_budget: None,
                kind: TaskKind::Monitor,
                owner_session_id: Some("session-A".to_string()),
                description: None,
            })
            .await
            .expect("spawn monitor");
        let task_id = handle.task_id.clone();

        tokio::time::sleep(Duration::from_millis(200)).await;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let capture = ToolNotificationHandle::from_sender(tx);
        run_monitor_pipeline(
            &task_id,
            "done",
            Arc::downgrade(&backend),
            &capture,
            &output_file,
            None,
            0,
            &every_line(),
            WatchState::started(0),
        )
        .await;

        let mut saw_stdout = false;
        while let Ok(n) = rx.try_recv() {
            if let crate::notification::types::ToolNotification::MonitorEvent(e) = n {
                assert!(
                    !e.raw_text.contains("monitor ended"),
                    "terminal ended event must not be emitted (TaskCompleted owns wake): {}",
                    e.raw_text
                );
                if e.raw_text.contains("done") {
                    saw_stdout = true;
                    assert_eq!(
                        e.owner_session_id.as_deref(),
                        Some("session-A"),
                        "stdout events must still carry the owner"
                    );
                }
            }
        }
        assert!(
            saw_stdout,
            "stdout line from the monitor command must still stream as a MonitorEvent"
        );
    }

    /// When a subagent dies, its monitor is reparented to the parent: the owner flips to the parent
    /// and the pipeline is re-spawned on the parent's handle. The re-spawned pipeline must stamp
    /// the PARENT owner so the parent's bridge delivers the events instead of dropping them.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reparented_monitor_emits_events_with_parent_owner() {
        let tmp = tempfile::tempdir().unwrap();
        let output_file = tmp.path().join("monitor.log");
        store_spec(&output_file, &every_line_spec());
        let backend: Arc<dyn TerminalBackend> = Arc::new(LocalTerminalBackend::new());

        // Monitor owned by the (soon-dead) child session, emitting over time.
        let handle = backend
            .run_background(TerminalRunRequest {
                command: "for i in $(seq 1 50); do echo tick $i; sleep 0.1; done".to_string(),
                working_directory: tmp.path().to_path_buf(),
                env: std::collections::HashMap::new(),
                timeout: Duration::from_secs(60),
                output_byte_limit: 10 * 1024 * 1024,
                output_file: output_file.clone(),
                notification_handle: ToolNotificationHandle::noop(),
                tool_call_id: "tc-reparent".to_string(),
                display_command: Some("[monitor] tick".to_string()),
                auto_background_on_timeout: false,
                foreground_block_budget: None,
                kind: TaskKind::Monitor,
                owner_session_id: Some("child-session".to_string()),
                description: None,
            })
            .await
            .expect("spawn monitor");
        let task_id = handle.task_id.clone();

        // Subagent dies -> reparent its monitor to the parent. This flips the
        // owner and re-spawns the pipeline on the parent's capture handle.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let parent_handle = ToolNotificationHandle::from_sender(tx);
        backend
            .reparent_notifications(
                "child-session",
                "parent-session",
                parent_handle,
                Arc::downgrade(&backend),
            )
            .await;

        // The re-spawned pipeline streams post-reparent ticks, all of which must
        // carry the parent owner.
        let mut saw_parent_owned_event = false;
        for _ in 0..50 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            while let Ok(n) = rx.try_recv() {
                if let crate::notification::types::ToolNotification::MonitorEvent(e) = n {
                    assert_eq!(
                        e.owner_session_id.as_deref(),
                        Some("parent-session"),
                        "reparented monitor events must carry the parent owner"
                    );
                    saw_parent_owned_event = true;
                }
            }
            if saw_parent_owned_event {
                break;
            }
        }
        assert!(
            saw_parent_owned_event,
            "re-spawned pipeline must emit monitor events to the parent after reparent"
        );

        backend.kill_task(&task_id).await;
    }

    /// A monitor's reader hears about the watch through this pipeline and
    /// nothing else. The tool answered with a task id before the pipeline ever
    /// ran. A pipeline that dies has no caller left to report to and the reader
    /// is left waiting on events that will not come. The death therefore has to
    /// arrive as an event of its own.
    #[tokio::test]
    async fn a_panicking_pipeline_reports_its_death_as_an_event() {
        struct DyingTerminal;

        #[async_trait::async_trait]
        impl TerminalBackend for DyingTerminal {
            async fn run(
                &self,
                _request: TerminalRunRequest,
            ) -> Result<
                crate::computer::types::TerminalRunResult,
                crate::computer::types::ComputerError,
            > {
                unreachable!("this pipeline never runs a command")
            }

            async fn run_background(
                &self,
                _request: TerminalRunRequest,
            ) -> Result<
                crate::computer::types::BackgroundHandle,
                crate::computer::types::ComputerError,
            > {
                unreachable!("this pipeline never starts a command")
            }

            async fn get_task(
                &self,
                _task_id: &str,
            ) -> Option<crate::computer::types::TaskSnapshot> {
                panic!("the terminal actor died while answering the pipeline")
            }

            async fn kill_task(&self, _task_id: &str) -> crate::computer::types::KillOutcome {
                unreachable!("this pipeline kills nothing")
            }

            async fn wait_for_completion(
                &self,
                _task_id: &str,
                _timeout: Option<Duration>,
            ) -> Option<crate::computer::types::TaskSnapshot> {
                unreachable!("this pipeline polls the task instead of waiting on it")
            }

            async fn list_tasks(&self) -> Vec<crate::computer::types::TaskSnapshot> {
                Vec::new()
            }
        }

        let backend: Arc<dyn TerminalBackend> = Arc::new(DyingTerminal);
        let (notification_handle, mut notifications) = ToolNotificationHandle::channel();
        let tmp = tempfile::tempdir().unwrap();
        let output_file = tmp.path().join("monitor.log");
        store_spec(&output_file, &every_line_spec());

        let round = tokio::time::timeout(
            Duration::from_secs(5),
            supervise_monitor_pipeline(
                "monitor-task",
                "watch the build",
                Arc::downgrade(&backend),
                &notification_handle,
                &output_file,
                None,
                Some("session-A".to_string()),
                0,
            ),
        )
        .await;
        assert!(
            round.is_ok(),
            "the supervisor must finish rather than unwind with the pipeline"
        );

        let delivered = tokio::time::timeout(Duration::from_secs(5), notifications.recv())
            .await
            .expect("a dead pipeline must speak up rather than leave its reader waiting")
            .expect("the notification half must still be open");
        let crate::notification::types::ToolNotification::MonitorEvent(event) = delivered else {
            panic!("the pipeline's death must arrive as a monitor event");
        };
        assert_eq!(event.task_id, "monitor-task");
        assert_eq!(
            event.owner_session_id.as_deref(),
            Some("session-A"),
            "the failure event has to route to the session that started the watch"
        );
        assert!(
            event.raw_text.contains("the terminal actor died"),
            "the event must say what the pipeline died of, got {:?}",
            event.raw_text
        );
        assert!(
            event.event_text.contains("<monitor-event"),
            "the model-facing text is wrapped like every other event, got {:?}",
            event.event_text
        );
    }
}
