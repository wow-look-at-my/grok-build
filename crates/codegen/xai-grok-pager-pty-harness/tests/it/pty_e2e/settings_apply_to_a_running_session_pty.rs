// settings_apply_to_a_running_session_pty.rs holds PROMPT_OPEN.

use super::common::*;

const TIMEOUT: Duration = Duration::from_secs(20);
/// A row of every permission prompt.
const PROMPT_OPEN: &str = "No, reject";
/// The row that `[ui].remember_tool_approvals` gates.
const REMEMBER_ROW: &str = "Always allow";
const FIRST_DONE: &str = "LIVE_SETTING_FIRST_TURN_DONE";
const SECOND_DONE: &str = "LIVE_SETTING_SECOND_TURN_DONE";

fn saved_config(content: &ContentController) -> serde_json::Value {
    let path = content.sandbox().grok_home().join("config.json");
    let text = std::fs::read_to_string(path).unwrap_or_default();
    serde_json::from_str(&text).unwrap_or(serde_json::Value::Null)
}

/// A turn that asks to run a command no rule allows, so the pager must prompt.
fn expect_prompting_command(content: &ContentController, call_id: &str) -> AgentTurnExpectation {
    expect_tool_turn(
        content,
        call_id,
        "run_terminal_command",
        json!({
            "command": "rm -rf ./a_directory_this_test_never_made",
            "description": "remove a directory",
        })
        .to_string(),
    )
}

/// Send `prompt` and wait for the permission prompt of the turn it starts.
fn prompt_until_permission_card(harness: &mut PtyHarness, prompt: &str) -> String {
    harness
        .inject_keys(format!("{prompt}\r").as_bytes())
        .expect("submit the prompt");
    harness
        .wait_for_text(PROMPT_OPEN, Duration::from_secs(60))
        .unwrap_or_else(|_| panic!("the permission prompt opens\n{}", harness.screen_contents()));
    harness.update(Duration::from_millis(300));
    harness.screen_contents()
}

/// Press the number of the "Yes, proceed" row of the prompt in `card`. The number changes with the rows above it.
fn allow_once(harness: &mut PtyHarness, card: &str) {
    let digit = card
        .lines()
        .find(|line| line.contains("Yes, proceed"))
        .and_then(|line| line.chars().find(char::is_ascii_digit))
        .unwrap_or_else(|| panic!("the prompt has a `Yes, proceed` row\n{card}"));
    harness
        .inject_keys(digit.to_string().as_bytes())
        .expect("allow once");
}

/// Turn the "Remember tool approvals" row off in `/settings`.
fn turn_remember_tool_approvals_off(harness: &mut PtyHarness, content: &ContentController) {
    harness.inject_keys(keys::F2).expect("open settings");
    harness
        .wait_for_text("Appearance", TIMEOUT)
        .expect("settings shown");
    harness.inject_keys(b"/").expect("search settings");
    harness
        .wait_for_text_absent("/ to search", TIMEOUT)
        .expect("search focused");
    harness
        .inject_keys(b"remember tool")
        .expect("type the search");
    harness
        .wait_until("search leaves the row", TIMEOUT, |harness| {
            let screen = harness.screen_contents();
            screen.contains("Remember tool approvals") && !screen.contains("Appearance")
        })
        .unwrap_or_else(|_| panic!("search finds the row\n{}", harness.screen_contents()));
    harness.inject_keys(keys::ENTER).expect("commit the search");
    harness.update(Duration::from_millis(300));
    harness.inject_keys(keys::ENTER).expect("toggle the row");
    harness
        .wait_until("the row is saved", TIMEOUT, |_| {
            saved_config(content)["ui"]["remember_tool_approvals"] == false
        })
        .unwrap_or_else(|_| {
            panic!(
                "the toggle writes config.json\nconfig.json:\n{:#}\nscreen:\n{}",
                saved_config(content),
                harness.screen_contents()
            )
        });
    harness.inject_keys(keys::F2).expect("close settings");
    harness.update(Duration::from_millis(300));
}

/// A Settings change reaches the session that is already running. With "Remember tool approvals" on, a
/// permission prompt has an "Always allow" row. After the row is turned off, the next prompt of the same
/// session has none. The pager is not restarted and no new session starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; requires a rebuilt pager binary"]
async fn a_settings_change_applies_to_the_running_session() {
    let content = ContentController::start().await.expect("mock server");
    let binary = pager_binary().expect("pager binary");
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
        .expect("welcome text");

    let _first_turn = expect_prompting_command(&content, "call_live_setting_first");
    content.set_response(FIRST_DONE);
    let first_card = prompt_until_permission_card(&mut harness, PROMPT);
    assert!(
        first_card.contains(REMEMBER_ROW),
        "with the setting on, the prompt must offer to remember the approval\n{first_card}"
    );
    allow_once(&mut harness, &first_card);
    harness
        .wait_for_text(FIRST_DONE, Duration::from_secs(90))
        .expect("the first turn settles");
    harness.wait_for_turn_idle(TIMEOUT).expect("idle session");

    turn_remember_tool_approvals_off(&mut harness, &content);

    let _second_turn = expect_prompting_command(&content, "call_live_setting_second");
    content.set_response(SECOND_DONE);
    // The agent takes the change from its config watcher, so a prompt right after the write can still have the row.
    let mut second_card = String::new();
    for attempt in 0..5 {
        if attempt > 0 {
            allow_once(&mut harness, &second_card);
            harness
                .wait_for_text_absent(PROMPT_OPEN, TIMEOUT)
                .expect("the prompt closes");
            harness.wait_for_turn_idle(TIMEOUT).expect("idle session");
            let _retry_turn =
                expect_prompting_command(&content, &format!("call_live_setting_retry_{attempt}"));
            content.set_response(SECOND_DONE);
        }
        second_card = prompt_until_permission_card(&mut harness, "run the command again");
        if !second_card.contains(REMEMBER_ROW) {
            break;
        }
    }
    assert!(
        !second_card.contains(REMEMBER_ROW),
        "the running session must take the change: the prompt still offers to remember\n{second_card}"
    );
    allow_once(&mut harness, &second_card);
    harness
        .wait_for_text(SECOND_DONE, Duration::from_secs(90))
        .expect("the second turn settles");

    assert!(
        !harness.contains_text("panicked"),
        "pager panicked\nscreen:\n{}",
        harness.screen_contents()
    );
    harness.quit().expect("clean quit");
}
