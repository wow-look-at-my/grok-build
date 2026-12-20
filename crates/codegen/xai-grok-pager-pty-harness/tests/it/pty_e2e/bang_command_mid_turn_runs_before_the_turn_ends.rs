// Per-test-case module for the `pty_e2e` integration test crate.
#[allow(unused_imports)]
use super::common::*;

/// A `!` command typed mid-turn runs at once. The marker file and the rendered output both appear while the model turn is still held open.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
#[cfg(unix)]
async fn bang_command_mid_turn_runs_before_the_turn_ends() {
    let content = ContentController::start().await.expect("start content");
    let mut turn_one = content.expect_agent_turn_blocked(
        "turn held open while the bang command runs",
        "STEPONE holds the turn open.",
    );

    let project = tempfile::tempdir().expect("create project dir");
    std::fs::create_dir_all(project.path().join(".git")).expect("create .git");
    let cwd = dunce::canonicalize(project.path()).expect("canonicalize project");
    let marker = cwd.join("early_marker.txt");

    let binary = pager_binary().expect("resolve pager binary");
    let mut harness = PtyHarness::spawn_with_content_in_dir(
        &binary,
        DEFAULT_ROWS,
        DEFAULT_COLS,
        &content,
        &[],
        Some(cwd.as_path()),
    )
    .expect("spawn pager");

    harness
        .wait_for_text(WELCOME_SCREEN_SENTINEL, WELCOME_TIMEOUT)
        .expect("welcome text");
    harness
        .inject_keys(format!("{PROMPT}\r").as_bytes())
        .expect("submit prompt");
    tokio::time::timeout(Duration::from_secs(30), turn_one.wait_blocked())
        .await
        .unwrap_or_else(|_| {
            panic!(
                "turn 1 did not reach its terminal barrier: {}\nrequests:\n{}",
                turn_one.diagnostic(),
                content.server().request_log_summary(),
            )
        });

    // The row text shows `EARLY_%s_OK`. Only the command's own output holds `EARLY_RAN_OK`.
    harness
        .inject_keys(b"!printf 'EARLY_%s_OK\\n' RAN | tee early_marker.txt\r")
        .expect("submit bash-mode command mid-turn");

    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !marker.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "the command did not run while the turn was held open\nscreen:\n{}",
            harness.screen_contents()
        );
        harness.update(Duration::from_millis(100));
    }
    harness
        .wait_for_text("EARLY_RAN_OK", Duration::from_secs(15))
        .unwrap_or_else(|_| {
            panic!(
                "the output did not render while the turn was held open\nscreen:\n{}",
                harness.screen_contents()
            )
        });

    turn_one.release();
    harness.update(Duration::from_secs(3));

    let users = all_user_message_blobs(&content);
    assert!(
        !users.iter().any(|u| u.contains("EARLY")),
        "no model request follows, so nothing of the command reaches the model here: {users:#?}"
    );
    assert!(
        !harness.contains_text("panicked"),
        "pager panicked\nscreen:\n{}",
        harness.screen_contents()
    );
    harness.quit().expect("clean quit");
}
