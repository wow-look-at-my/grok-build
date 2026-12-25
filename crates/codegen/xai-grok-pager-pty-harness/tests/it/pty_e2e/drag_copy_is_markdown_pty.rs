// Per-test-case module for the `pty_e2e` integration test crate.
#[allow(unused_imports)]
use super::common::*;

/// Greppable tokens: both ends of the formatted line, table cells, and the last line of the turn.
const LINE_START: &str = "MDCOPY_START";
const LINE_END: &str = "MDCOPY_END";
const CELL_FIRST: &str = "TBL_ALPHA";
const CELL_LAST: &str = "TBL_TWO";
const OUTRO: &str = "MDCOPY_OUTRO_DONE";

/// Returns every payload seen.
fn wait_for_payload_with(harness: &mut PtyHarness, needle: &str, timeout: Duration) -> Vec<String> {
    let deadline = Instant::now() + timeout;
    loop {
        harness.update(Duration::from_millis(200));
        let payloads = decode_osc52_payloads(harness.raw_output());
        if payloads.iter().any(|payload| payload.contains(needle)) || Instant::now() >= deadline {
            return payloads;
        }
    }
}

fn locate(harness: &PtyHarness, needle: &str) -> (u16, u16) {
    let screen = harness.screen_contents();
    locate_screen_text(&screen, needle)
        .unwrap_or_else(|| panic!("could not locate {needle:?}; screen:\n{screen}"))
}

/// A drag over rendered Markdown copies the Markdown source, not the drawn text.
/// `SSH_CONNECTION` makes the clipboard route write a later OSC on every platform.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; run with cargo test -p xai-grok-pager-pty-harness --test it -- --ignored"]
async fn drag_copy_is_markdown_pty() {
    let content = ContentController::start().await.expect("start content");
    content.set_response(format!(
        "intro line\n\n\
         {LINE_START} **bold** and `code` and *slanted* {LINE_END}\n\n\
         | Name | Value |\n\
         | --- | --- |\n\
         | {CELL_FIRST} | **TBL_ONE** |\n\
         | TBL_BRAVO | `{CELL_LAST}` |\n\n\
         {OUTRO} line"
    ));

    let binary = pager_binary().expect("resolve pager binary");
    let mut harness = PtyHarness::spawn_with_content_env_in_dir(
        &binary,
        DEFAULT_ROWS,
        DEFAULT_COLS,
        &content,
        &[],
        &[("SSH_CONNECTION", "scripted-test 1 127.0.0.1 2")],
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
        .wait_for_text(OUTRO, Duration::from_secs(45))
        .unwrap_or_else(|_| {
            panic!(
                "expected settled response with {OUTRO:?}; got:\n{}",
                harness.screen_contents()
            )
        });

    // The markers are hidden on screen, so the copy cannot come from the drawn cells.
    assert!(
        !harness.contains_text("**bold**") && !harness.contains_text("`code`"),
        "expected pretty mode to hide the markers\nscreen:\n{}",
        harness.screen_contents()
    );

    harness.inject_keys(b"\t").expect("focus scrollback");
    harness
        .wait_for_text("Space:prompt", Duration::from_secs(10))
        .expect("scrollback focused (Space:prompt hint) after Tab");
    // The turn-end relayout moves the content rows. Wait for it before any cell is located.
    harness.update(Duration::from_millis(1500));

    // Drag over the formatted line.
    let (line_row, line_start) = locate(&harness, LINE_START);
    let (end_row, end_col) = locate(&harness, LINE_END);
    assert_eq!(line_row, end_row, "the formatted line should not wrap");
    let line_end = end_col + LINE_END.chars().count() as u16 - 1;
    harness
        .inject_keys(mouse_drag_line(line_row, line_start, line_end).as_bytes())
        .expect("drag across the formatted line");

    let inline = format!("{LINE_START} **bold** and `code` and *slanted* {LINE_END}");
    let payloads = wait_for_payload_with(&mut harness, LINE_START, Duration::from_secs(10));
    assert!(
        payloads.iter().any(|payload| payload == &inline),
        "the clipboard should hold the Markdown source of the line; payloads={payloads:?}"
    );

    // Drag from the first body cell to the last one. The header row comes with the cells.
    let (first_row, first_col) = locate(&harness, CELL_FIRST);
    let (last_row, last_col) = locate(&harness, CELL_LAST);
    let last_end = last_col + CELL_LAST.chars().count() as u16 - 1;
    let mut drag = String::new();
    drag.push_str(&sgr_mouse(0, first_row, first_col, 'M'));
    drag.push_str(&sgr_mouse(32, first_row, first_col + 4, 'M'));
    drag.push_str(&sgr_mouse(32, last_row, last_end, 'M'));
    drag.push_str(&sgr_mouse(0, last_row, last_end, 'm'));
    harness
        .inject_keys(drag.as_bytes())
        .expect("drag across the table cells");

    let table = format!(
        "| Name | Value |\n| --- | --- |\n| {CELL_FIRST} | **TBL_ONE** |\n| TBL_BRAVO | `{CELL_LAST}` |"
    );
    let payloads = wait_for_payload_with(&mut harness, CELL_LAST, Duration::from_secs(10));
    assert!(
        payloads.iter().any(|payload| payload == &table),
        "the clipboard should hold a Markdown table; payloads={payloads:?}"
    );

    assert!(
        !harness.contains_text("panicked"),
        "pager panicked\nscreen:\n{}",
        harness.screen_contents()
    );

    harness.quit().expect("clean quit");
}
