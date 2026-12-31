// Per-test-case module for the `pty_e2e` integration test crate.
#[allow(unused_imports)]
use super::common::*;

use std::io::{BufRead as _, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};

use xai_grok_test_support::TestSandbox;

/// `grok workspace serve` in a home of its own, as on another machine.
struct Server {
    process: Child,
    url: String,
    _sandbox: TestSandbox,
}

const SECRET: &str = "pty-secret";

impl Server {
    fn start(binary: &Path, project: &Path) -> Self {
        let sandbox = TestSandbox::new();
        let mut command = Command::new(binary);
        sandbox.apply_to_std_command(&mut command);
        let mut process = command
            .args(["workspace", "serve", "--bind", "127.0.0.1:0"])
            .env("GROK_WORKSPACE_SECRET", SECRET)
            .current_dir(project)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("start the workspace server");
        let stdout = BufReader::new(process.stdout.take().expect("stdout"));
        let url = stdout
            .lines()
            .map_while(Result::ok)
            .find_map(|line| {
                let start = line.find("ws://")?;
                line.get(start..).map(|url| url.trim().to_owned())
            })
            .expect("the banner names a URL");
        Self {
            process,
            url,
            _sandbox: sandbox,
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

fn wait_for(harness: &mut PtyHarness, text: &str) {
    if harness
        .wait_for_text(text, Duration::from_secs(60))
        .is_err()
    {
        panic!(
            "{text:?} is not on the screen:\n{}",
            harness.screen_contents()
        );
    }
}

/// PTY. The TUI runs here, and the project is in a folder that only the workspace server reaches.
/// An edit, a background command, a `!` command and `@` completion all act on that folder.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; run with cargo test -p xai-grok-pager-pty-harness --test it -- --ignored"]
#[cfg(unix)]
async fn remote_workspace_pty() {
    let project = tempfile::tempdir().expect("project");
    let root = dunce::canonicalize(project.path()).expect("canonical project");
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::create_dir(root.join("docs")).unwrap();
    std::fs::write(root.join("docs/zebra_notes.md"), "notes\n").unwrap();
    std::fs::write(root.join("src/parser.rs"), "fn old_name() {}\n").unwrap();
    std::fs::write(root.join("AGENTS.md"), "RULE_FROM_THE_REMOTE\n").unwrap();
    let binary = pager_binary().expect("resolve pager binary");
    let server = Server::start(&binary, &root);

    let content = ContentController::start().await.expect("start content");
    let file = root.join("src/parser.rs");
    let read = json!({"target_file": file}).to_string();
    let edit = json!({"file_path": file, "old_string": "old_name", "new_string": "new_name"});
    let run = json!({
        "command": "sleep 1; pwd > where.txt; echo BACKGROUND_OUTPUT",
        "description": "Write the folder",
        "is_background": true,
    });
    let _read = expect_tool_turn(&content, "call_1", "read_file", read);
    let _edit = expect_tool_turn(&content, "call_2", "search_replace", edit.to_string());
    let _run = expect_tool_turn(&content, "call_3", "run_terminal_command", run.to_string());
    content.set_response("REMOTE_TURN_DONE");

    let mut harness = PtyHarness::spawn_with_content_env(
        &binary,
        DEFAULT_ROWS,
        DEFAULT_COLS,
        &content,
        &["--workspace", &server.url, "--yolo"],
        &[("GROK_WORKSPACE_SECRET", SECRET)],
    )
    .expect("spawn pager");
    harness
        .wait_for_text(WELCOME_SCREEN_SENTINEL, WELCOME_TIMEOUT)
        .unwrap_or_else(|_| panic!("no welcome screen:\n{}", harness.screen_contents()));
    harness
        .inject_keys(format!("{PROMPT}\r").as_bytes())
        .expect("submit");
    wait_for(&mut harness, "REMOTE_TURN_DONE");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "fn new_name() {}\n"
    );

    let bodies = || {
        let bodies = content.request_bodies();
        bodies.iter().map(|b| b.to_string()).collect::<String>()
    };
    let requests = bodies();
    assert!(requests.contains("RULE_FROM_THE_REMOTE"));
    assert!(requests.contains(root.to_str().unwrap()));
    // The session folder has the encoded path in its name. That file is really here.
    let leaks: Vec<String> = requests
        .match_indices("remote-workspaces/")
        .map(|(at, _)| {
            let from = requests.floor_char_boundary(at.saturating_sub(200));
            let to = requests.floor_char_boundary(at + 100);
            requests[from..to].to_owned()
        })
        .collect();
    assert!(
        leaks.is_empty(),
        "the model sees the mirror folder: {leaks:#?}"
    );

    // The end of the background command wakes the agent with the output.
    let woke = harness.wait_until("the agent wakes", Duration::from_secs(60), |_| {
        bodies().contains("task-completed") || bodies().contains("completed (exit code: 0)")
    });
    let where_there = std::fs::read_to_string(root.join("where.txt")).unwrap_or_default();
    let last = bodies();
    let answer = last.rfind("call_3").map(|at| {
        let from = last.floor_char_boundary(at.saturating_sub(1500));
        last[from..at].to_owned()
    });
    assert_eq!(
        where_there.trim(),
        root.to_str().unwrap(),
        "the background command did not run: {answer:?}"
    );
    woke.unwrap_or_else(|_| {
        panic!(
            "the background command did not wake the agent:\n{}",
            harness.screen_contents()
        )
    });

    harness
        .inject_keys(b"! ls src && echo BANG_\"OK\"\r")
        .expect("bang");
    wait_for(&mut harness, "BANG_OK");
    wait_for(&mut harness, "parser.rs");

    harness.inject_keys(b"@zebra").expect("mention");
    wait_for(&mut harness, "docs/zebra_notes.md");
    wait_for(&mut harness, &format!("127.0.0.1:{}", root.display()));
    let screen = harness.screen_contents();
    println!("{screen}");
    assert!(
        !screen.contains("remote-workspaces") && !screen.contains("/tree"),
        "the screen shows the mirror folder:\n{screen}"
    );
    harness.quit().expect("quit");
}

/// PTY. A URL without a server ends with a message and no TUI.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; run with cargo test -p xai-grok-pager-pty-harness --test it -- --ignored"]
async fn remote_workspace_without_a_server_pty() {
    let content = ContentController::start().await.expect("start content");
    let binary = pager_binary().expect("resolve pager binary");
    let mut harness = PtyHarness::spawn_with_content_env(
        &binary,
        DEFAULT_ROWS,
        DEFAULT_COLS,
        &content,
        &["--workspace", "ws://127.0.0.1:9"],
        &[("GROK_WORKSPACE_SECRET", SECRET)],
    )
    .expect("spawn pager");
    wait_for(&mut harness, "cannot reach the workspace");
}
