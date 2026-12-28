//! PTY: structured todos in the real pager.
#[allow(unused_imports)]
use super::common::*;

const DONE_SENTINEL: &str = "STRUCTURED_TODOS_DONE";
const RULES: &str = "Structured todos are on for this session.";
const REFUSAL: &str = "no todo item is in progress";
const BUILD: &str = "build the parser";
const WIRE: &str = "wire the parser in";
const NOTES: &str = "write the release notes";

/// The columns of those todo rows, read from the last place the screen draws them on consecutive lines.
fn pane_columns(screen: &str) -> Option<(usize, usize, usize)> {
    let lines: Vec<&str> = screen.lines().collect();
    lines.windows(3).rev().find_map(|rows| {
        Some((
            rows[0].find(BUILD)?,
            rows[1].find(WIRE)?,
            rows[2].find(NOTES)?,
        ))
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; run with cargo test -p xai-grok-pager-pty-harness --test it -- --ignored"]
async fn structured_todos_refuse_a_change_and_indent_dependents() {
    let content = ContentController::start().await.expect("start content");
    let refused_marker = content.home().join("structured-refused.marker");
    let ran_marker = content.home().join("structured-ran.marker");
    let touch = |path: &std::path::Path| {
        json!({
            "command": format!("touch {}", path.display()),
            "description": "write the marker",
        })
        .to_string()
    };
    let plan = json!({
        "todos": [
            {"id": "build", "content": BUILD, "status": "in_progress"},
            {"id": "wire", "content": WIRE, "dependsOn": ["build"]},
            {"id": "notes", "content": NOTES, "dependsOn": ["wire"]},
        ]
    })
    .to_string();
    // The model changes a file before it has a todo item, then writes its list, then tries again.
    let _refused_turn = expect_tool_turn(
        &content,
        "call_touch_1",
        "run_terminal_command",
        touch(&refused_marker),
    );
    let _plan_turn = expect_tool_turn(&content, "call_todo_1", "todo_write", plan);
    let _ran_turn = expect_tool_turn(
        &content,
        "call_touch_2",
        "run_terminal_command",
        touch(&ran_marker),
    );
    content.set_response(DONE_SENTINEL);

    let binary = pager_binary().expect("resolve pager binary");
    // The test sandbox turns the rules off for every other test. This is the
    // test of them.
    let mut harness = PtyHarness::spawn_with_content_env(
        &binary,
        DEFAULT_ROWS,
        DEFAULT_COLS,
        &content,
        &["--yolo", "--trust"],
        &[("GROK_TODO_STRUCTURE", "1")],
    )
    .expect("spawn pager");
    harness
        .wait_for_text(WELCOME_SCREEN_SENTINEL, WELCOME_TIMEOUT)
        .expect("welcome");
    harness
        .inject_keys(format!("{PROMPT}\r").as_bytes())
        .expect("submit prompt");
    harness
        .wait_for_text(DONE_SENTINEL, Duration::from_secs(90))
        .unwrap_or_else(|_| {
            panic!(
                "expected the turn to settle; got:\n{}\n{}",
                harness.screen_contents(),
                dump_non_system_messages(&content.request_bodies())
            )
        });

    assert!(
        !refused_marker.exists(),
        "a command that changes something must not run with no todo item in progress"
    );
    assert!(
        ran_marker.exists(),
        "the same command must run once an item is in progress; got:\n{}\n{}",
        harness.screen_contents(),
        dump_non_system_messages(&content.request_bodies())
    );
    let bodies: Vec<String> = content
        .request_bodies()
        .iter()
        .map(|body| body.to_string())
        .collect();
    assert!(
        bodies.iter().any(|body| body.contains(RULES)),
        "a request must tell the model the rules\n{}",
        dump_non_system_messages(&content.request_bodies())
    );
    assert!(
        bodies.iter().any(|body| body.contains(REFUSAL)),
        "the refused call must get the refusal as its result\n{}",
        dump_non_system_messages(&content.request_bodies())
    );
    assert!(
        bodies
            .iter()
            .any(|body| body.contains("  - [pending] wire: wire the parser in (after: build)")),
        "the list the model reads back must indent an item under the item it waits for\n{}",
        dump_non_system_messages(&content.request_bodies())
    );

    // The pane draws each item one step to the right of the item it waits for.
    let drawn = wait_until(Duration::from_secs(20), || {
        harness.update(Duration::from_millis(100));
        pane_columns(&harness.screen_contents()).is_some()
    });
    let screen = harness.screen_contents();
    assert!(
        drawn,
        "the todo pane must draw the three rows; got:\n{screen}"
    );
    let (build, wire, notes) = pane_columns(&screen).expect("the three rows");
    assert!(
        build < wire && wire < notes,
        "each item must sit to the right of the item it waits for (columns {build}, {wire}, {notes}); got:\n{screen}"
    );
    assert_eq!(
        wire - build,
        notes - wire,
        "each level must take the same step; got:\n{screen}"
    );
}
