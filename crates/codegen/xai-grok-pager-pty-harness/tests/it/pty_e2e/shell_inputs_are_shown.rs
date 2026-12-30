//! PTY: a reminder and an output-limit continue prompt each get a row, above the reply they caused.
#[allow(unused_imports)]
use super::common::*;
use xai_grok_pager_pty_harness::{InferenceEndpoint, InferenceRequestMatcher};

const CUT: &str = "CUT_REPLY_MARK";
const REST: &str = "REST_REPLY_MARK";
const PLAN_REPLY: &str = "PLAN_REPLY_MARK";

fn row_of(screen: &str, needle: &str) -> Option<usize> {
    screen.lines().position(|line| line.contains(needle))
}

fn quit(harness: &mut PtyHarness) {
    harness.update(Duration::from_millis(500));
    harness.inject_keys(b"\x11").expect("ctrl-q once");
    harness.update(Duration::from_millis(200));
    harness.inject_keys(b"\x11").expect("ctrl-q confirm");
    harness.quit().expect("reap pager");
}

/// A reply the output limit cuts off, on both wires.
fn expect_cut_reply(content: &ContentController, text: &str) {
    for (endpoint, response) in [
        (
            InferenceEndpoint::Responses,
            ScriptedResponse::sse(sse::responses_api_script_exact_length(text, "test-model")),
        ),
        (
            InferenceEndpoint::ChatCompletions,
            ScriptedResponse::sse(sse::chat_completion_script_exact_length(text, "test-model")),
        ),
    ] {
        let _ = content.expect_response(
            format!("cut reply ({endpoint:?})"),
            InferenceRequestMatcher::foreground(endpoint),
            response,
        );
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; run with cargo test -p xai-grok-pager-pty-harness --test it -- --ignored"]
async fn length_continue_prompt_is_shown() {
    let content = ContentController::start().await.expect("start content");
    expect_cut_reply(&content, CUT);
    let _rest = content.expect_agent_turn("rest of the reply", REST);
    content.set_response("LENGTH_FALLBACK");

    let binary = pager_binary().expect("resolve pager binary");
    let mut harness = PtyHarness::spawn_with_content_env_in_dir(
        &binary,
        DEFAULT_ROWS,
        DEFAULT_COLS,
        &content,
        &["--yolo", "--trust"],
        &[("GROK_LENGTH_SALVAGE", "1")],
        Some(content.home()),
    )
    .expect("spawn pager");
    harness
        .wait_for_text(WELCOME_SCREEN_SENTINEL, WELCOME_TIMEOUT)
        .expect("welcome");
    harness
        .inject_keys(format!("{PROMPT}\r").as_bytes())
        .expect("submit prompt");
    harness
        .wait_for_text("Worked for", Duration::from_secs(60))
        .unwrap_or_else(|_| panic!("turn never ended; screen:\n{}", harness.screen_contents()));

    let screen = harness.screen_contents();
    let cut = row_of(&screen, CUT);
    let row = row_of(&screen, "Sent to the model · output-limit continue");
    let rest = row_of(&screen, REST);
    assert!(
        cut.is_some() && row.is_some() && rest.is_some(),
        "the cut reply, the continue prompt and the rest must all show; screen:\n{screen}"
    );
    assert!(
        cut < row && row < rest,
        "order must be: cut reply, continue prompt, rest; screen:\n{screen}"
    );
    quit(&mut harness);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; run with cargo test -p xai-grok-pager-pty-harness --test it -- --ignored"]
async fn plan_mode_reminder_is_shown() {
    let content = ContentController::start().await.expect("start content");
    let _reply = content.expect_agent_turn("plan reply", PLAN_REPLY);
    content.set_response("PLAN_FALLBACK");

    let binary = pager_binary().expect("resolve pager binary");
    let mut harness = PtyHarness::spawn_with_content_in_dir(
        &binary,
        DEFAULT_ROWS,
        DEFAULT_COLS,
        &content,
        &["--trust"],
        Some(content.home()),
    )
    .expect("spawn pager");
    harness
        .wait_for_text(WELCOME_SCREEN_SENTINEL, WELCOME_TIMEOUT)
        .expect("welcome");
    let in_plan = wait_until(Duration::from_secs(10), || {
        harness.inject_keys(b"\x1b[Z").expect("shift-tab");
        harness.update(Duration::from_millis(300));
        harness.screen_contents().to_lowercase().contains("plan")
    });
    assert!(
        in_plan,
        "Shift+Tab must reach plan mode; screen:\n{}",
        harness.screen_contents()
    );
    harness
        .inject_keys(format!("{PROMPT}\r").as_bytes())
        .expect("submit prompt");
    harness
        .wait_for_text(PLAN_REPLY, Duration::from_secs(60))
        .unwrap_or_else(|_| panic!("no reply; screen:\n{}", harness.screen_contents()));
    harness.update(Duration::from_millis(500));

    let screen = harness.screen_contents();
    let row = row_of(&screen, "Sent to the model · system reminder");
    let reply = row_of(&screen, PLAN_REPLY);
    assert!(
        row.is_some() && row < reply,
        "the plan-mode reminder must show above the reply it caused; screen:\n{screen}"
    );
    quit(&mut harness);
}

/// A background command finishes while the session is idle. The wake prompt that reports it gets a row above the wake reply.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; run with cargo test -p xai-grok-pager-pty-harness --test it -- --ignored"]
async fn wake_prompt_is_shown() {
    let content = ContentController::start().await.expect("start content");
    let flag = content.home().join("wake_row_flag");
    let gated = json!({
        "command": format!("while [ ! -e {} ]; do /bin/sleep 0.2; done; echo WAKE_OUTPUT_MARK", flag.display()),
        "description": "flag-gated command",
        "is_background": true
    })
    .to_string();
    let _background = expect_tool_turn(&content, "call_bg_wake", "run_terminal_command", gated);
    let _settled = content.expect_agent_turn("turn settles", "WAKE_SETTLED_MARK");
    let _wake = content.expect_agent_turn("wake reply", "WAKE_REPLY_MARK");
    content.set_response("WAKE_FALLBACK");

    let binary = pager_binary().expect("resolve pager binary");
    let mut harness = PtyHarness::spawn_with_content_in_dir(
        &binary,
        80,
        DEFAULT_COLS,
        &content,
        &["--yolo", "--trust"],
        Some(content.home()),
    )
    .expect("spawn pager");
    harness
        .wait_for_text(WELCOME_SCREEN_SENTINEL, WELCOME_TIMEOUT)
        .expect("welcome");
    harness
        .inject_keys(format!("{PROMPT}\r").as_bytes())
        .expect("submit prompt");
    harness
        .wait_for_text("WAKE_SETTLED_MARK", Duration::from_secs(60))
        .expect("first turn settled");

    std::fs::write(&flag, b"done").expect("release flag");
    harness
        .wait_for_text("WAKE_REPLY_MARK", Duration::from_secs(60))
        .unwrap_or_else(|_| panic!("no wake reply; screen:\n{}", harness.screen_contents()));
    harness.update(Duration::from_millis(500));

    let screen = harness.screen_contents();
    let settled = row_of(&screen, "WAKE_SETTLED_MARK");
    let row = screen
        .lines()
        .enumerate()
        .skip(settled.unwrap_or(0))
        .find(|(_, line)| line.contains("Sent to the model ·"))
        .map(|(i, _)| i);
    let reply = row_of(&screen, "WAKE_REPLY_MARK");
    assert!(
        row.is_some() && row < reply,
        "the wake prompt must have a row above the wake reply; screen:\n{screen}"
    );
    quit(&mut harness);
}

/// A monitor prints an event while the session is idle. The drain prompt that delivers it gets a row above the reply.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; run with cargo test -p xai-grok-pager-pty-harness --test it -- --ignored"]
async fn notification_drain_prompt_is_shown() {
    let content = ContentController::start().await.expect("start content");
    let flag = content.home().join("drain_row_flag");
    let watch = json!({
        "mode": "line_stream",
        "argv": ["sh", "-c", format!(
            "while [ ! -e {} ]; do /bin/sleep 0.2; done; echo MONITOR_EVENT_MARK; /bin/sleep 30",
            flag.display()
        )],
        "event_regex": "MONITOR_EVENT_MARK",
        "description": "flag watch"
    })
    .to_string();
    let _monitor = expect_tool_turn(&content, "call_monitor", "monitor", watch);
    let _settled = content.expect_agent_turn("turn settles", "DRAIN_SETTLED_MARK");
    let _drain = content.expect_agent_turn("drain reply", "DRAIN_REPLY_MARK");
    content.set_response("DRAIN_FALLBACK");

    let binary = pager_binary().expect("resolve pager binary");
    let mut harness = PtyHarness::spawn_with_content_in_dir(
        &binary,
        80,
        DEFAULT_COLS,
        &content,
        &["--yolo", "--trust"],
        Some(content.home()),
    )
    .expect("spawn pager");
    harness
        .wait_for_text(WELCOME_SCREEN_SENTINEL, WELCOME_TIMEOUT)
        .expect("welcome");
    harness
        .inject_keys(format!("{PROMPT}\r").as_bytes())
        .expect("submit prompt");
    harness
        .wait_for_text("DRAIN_SETTLED_MARK", Duration::from_secs(60))
        .expect("first turn settled");

    std::fs::write(&flag, b"done").expect("release flag");
    harness
        .wait_for_text("DRAIN_REPLY_MARK", Duration::from_secs(60))
        .unwrap_or_else(|_| panic!("no drain reply; screen:\n{}", harness.screen_contents()));
    harness.update(Duration::from_millis(500));

    let screen = harness.screen_contents();
    let row = row_of(&screen, "Sent to the model · notifications");
    let event = row.and_then(|r| {
        screen
            .lines()
            .enumerate()
            .skip(r + 1)
            .find(|(_, line)| line.contains("MONITOR_EVENT_MARK"))
            .map(|(i, _)| i)
    });
    let reply = row_of(&screen, "DRAIN_REPLY_MARK");
    assert!(
        row.is_some() && event.is_some(),
        "the drain prompt must have a row that carries the monitor event; screen:\n{screen}"
    );
    assert!(
        event < reply,
        "the drain row must sit above the reply; screen:\n{screen}"
    );
    quit(&mut harness);
}

/// An agent profile whose completion tool the mock never calls, so the shell sends one recovery prompt.
fn write_recovery_profile(dir: &Path) -> PathBuf {
    let path = dir.join("recovery-agent.md");
    std::fs::write(
        &path,
        "---\nname: recovery-test\ndescription: Recovery row test\ncompletionRequirement:\n  tool: never_called_tool\n  reminder: RECOVERY_PROMPT_MARK call the tool\n  recovery:\n    maxRetries: 1\n    baseDelayMs: 10\n    maxDelayMs: 10\n---\nYou are a test agent.\n",
    )
    .expect("write agent profile");
    path
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; run with cargo test -p xai-grok-pager-pty-harness --test it -- --ignored"]
async fn auto_recovery_prompt_is_shown() {
    let content = ContentController::start().await.expect("start content");
    let _first = content.expect_agent_turn("reply without the tool", "BEFORE_RECOVERY_MARK");
    let _second = content.expect_agent_turn("reply to the recovery prompt", "AFTER_RECOVERY_MARK");
    content.set_response("RECOVERY_FALLBACK");
    let profile = write_recovery_profile(content.home());
    let profile_arg = profile.to_string_lossy().into_owned();

    let binary = pager_binary().expect("resolve pager binary");
    let mut harness = PtyHarness::spawn_with_content_env_in_dir(
        &binary,
        DEFAULT_ROWS,
        DEFAULT_COLS,
        &content,
        &["--yolo", "--trust"],
        &[("GROK_AGENT", &profile_arg)],
        Some(content.home()),
    )
    .expect("spawn pager");
    harness
        .wait_for_text(WELCOME_SCREEN_SENTINEL, WELCOME_TIMEOUT)
        .expect("welcome");
    harness
        .inject_keys(format!("{PROMPT}\r").as_bytes())
        .expect("submit prompt");
    let shown = wait_until(Duration::from_secs(60), || {
        harness.update(Duration::from_millis(100));
        harness.screen_contents().contains("AFTER_RECOVERY_MARK")
    });
    harness.update(Duration::from_millis(500));
    let screen = harness.screen_contents();
    assert!(
        shown,
        "the reply to the recovery prompt never came; screen:\n{screen}"
    );

    let before = row_of(&screen, "BEFORE_RECOVERY_MARK");
    let row = row_of(&screen, "Sent to the model · auto-recovery");
    let body = row.and_then(|r| {
        screen
            .lines()
            .enumerate()
            .skip(r + 1)
            .find(|(_, line)| line.contains("RECOVERY_PROMPT_MARK"))
            .map(|(i, _)| i)
    });
    let after = row_of(&screen, "AFTER_RECOVERY_MARK");
    assert!(
        row.is_some() && body.is_some(),
        "the recovery prompt must have a row with its text; screen:\n{screen}"
    );
    assert!(
        before < row && body < after,
        "order must be: first reply, recovery prompt, reply to it; screen:\n{screen}"
    );
    quit(&mut harness);
}
