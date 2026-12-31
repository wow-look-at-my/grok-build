//! Runs a real server and a real client. Folders stand for both machines.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;
use xai_grok_tools::notification::types::{ToolNotification, ToolNotificationHandle};
use xai_grok_tools::registry::types::{ToolConfig, ToolServerConfig};
use xai_grok_tools::types::output::{ToolOutput, ToolRunResult};
use xai_grok_tools::types::resources::NotificationHandle;

use super::*;
use crate::WorkspaceOps;
use crate::file_system::AsyncFileSystem as _;
use crate::handle::WorkspaceHandle;

const SECRET: &str = "the-secret";
const SESSION: &str = "session-1";
const LIMIT: Duration = Duration::from_secs(20);

struct Rig {
    project: tempfile::TempDir,
    home: tempfile::TempDir,
    serving: Serving,
    remote: Arc<RemoteWorkspace>,
    ops: WorkspaceOps,
    events: UnboundedReceiver<ToolNotification>,
}

async fn serve_at(project: &Path, bind: &str) -> Serving {
    serve(ServeOptions {
        bind: bind.parse().unwrap(),
        cwd: project.to_path_buf(),
        secret: Some(SECRET.to_owned()),
    })
    .await
    .unwrap()
}

fn target(serving: &Serving, secret: &str) -> RemoteTarget {
    RemoteTarget::new(&format!("ws://{}", serving.addr), Some(secret.to_owned())).unwrap()
}

async fn rig() -> Rig {
    let project = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::fs::write(project.path().join("AGENTS.md"), "Use tabs.\n").unwrap();
    std::fs::write(project.path().join("main.rs"), "fn main() {}\n").unwrap();
    let serving = serve_at(project.path(), "127.0.0.1:0").await;
    let target = target(&serving, SECRET);
    let mirror = Mirror::for_url(home.path(), target.url());
    let remote = RemoteWorkspace::connect_with(&target, mirror)
        .await
        .unwrap();

    let local =
        WorkspaceHandle::new_minimal(remote.local_cwd().to_path_buf(), Default::default(), true)
            .unwrap();
    let config = ToolServerConfig {
        tools: [
            "GrokBuild:run_terminal_cmd",
            "GrokBuild:read_file",
            "GrokBuild:search_replace",
            "GrokBuild:get_task_output",
            "GrokBuild:kill_task",
            "GrokBuild:todo_write",
        ]
        .map(ToolConfig::from_id)
        .to_vec(),
        behavior_preset: None,
    };
    let session = local
        .create_session_with_config(
            SESSION,
            None,
            Some(config),
            crate::capability::CapabilityMode::All,
            None,
            false,
        )
        .unwrap();
    let toolset = session.toolset();
    let (events_tx, events) = ToolNotificationHandle::channel();
    toolset.update_resource(NotificationHandle(events_tx)).await;
    let ops = WorkspaceOps::proxy(Arc::clone(&remote), local);
    ops.bind_local_session(
        SESSION,
        remote.local_cwd().to_path_buf(),
        xai_hunk_tracker::HunkTrackerHandle::noop(),
        toolset,
        None,
    )
    .unwrap();
    Rig {
        project,
        home,
        serving,
        remote,
        ops,
        events,
    }
}

impl Rig {
    async fn call(&self, tool: &str, args: Value) -> ToolRunResult {
        tokio::time::timeout(
            LIMIT,
            self.ops.call_tool(tool, args, "call-1", Some(SESSION)),
        )
        .await
        .expect("the call hangs")
        .unwrap_or_else(|e| panic!("{tool} failed: {e}"))
    }

    async fn bash(&self, command: &str) -> String {
        let args = json!({"command": command, "description": "test"});
        match self.call("run_terminal_cmd", args).await.output {
            ToolOutput::Bash(bash) => String::from_utf8(bash.output).unwrap(),
            other => panic!("not a command result: {other:?}"),
        }
    }

    async fn event(&mut self, wanted: impl Fn(&ToolNotification) -> bool) -> ToolNotification {
        tokio::time::timeout(LIMIT, async {
            loop {
                let event = self.events.recv().await.expect("the events ended");
                if wanted(&event) {
                    return event;
                }
            }
        })
        .await
        .expect("the event did not arrive")
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn tools_run_in_the_served_folder() {
    let rig = rig().await;
    let served = dunce::canonicalize(rig.project.path()).unwrap();
    assert_eq!(rig.bash("pwd").await.trim(), served.to_str().unwrap());
    // The model can name a file by its remote path. A local component names it by its mirror path.
    for file in [
        served.join("main.rs"),
        rig.remote.local_cwd().join("main.rs"),
        "main.rs".into(),
    ] {
        let read = rig.call("read_file", json!({"target_file": file})).await;
        assert!(read.prompt_text.contains("fn main()"), "{file:?}: {read:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_mirror_holds_instructions_and_no_code() {
    let rig = rig().await;
    let cwd = rig.remote.local_cwd();
    assert!(cwd.starts_with(dunce::canonicalize(rig.home.path()).unwrap()));
    let read = |name: &str| std::fs::read_to_string(cwd.join(name));
    assert_eq!(read("AGENTS.md").unwrap(), "Use tabs.\n");
    assert!(read("main.rs").is_err());

    assert!(!rig.remote.refresh_context().await.unwrap());
    std::fs::write(rig.project.path().join("AGENTS.md"), "Use spaces.\n").unwrap();
    assert!(rig.remote.refresh_context().await.unwrap());
    assert_eq!(read("AGENTS.md").unwrap(), "Use spaces.\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_todo_list_stays_on_this_side() {
    let rig = rig().await;
    let args = json!({"merge": true, "todos": [
        {"id": "a", "content": "Write it", "status": "pending"},
    ]});
    let result = rig.call("todo_write", args).await;
    assert!(matches!(result.output, ToolOutput::Todo(_)), "{result:?}");
    let session = rig.ops.session_host().session(SESSION).unwrap();
    let resources = session.toolset();
    let resources = resources.resources.lock().await;
    use xai_grok_tools::implementations::grok_build::todo::TodoState;
    use xai_grok_tools::types::resources::State;
    let todos = resources.get::<State<TodoState>>().unwrap();
    assert_eq!(todos.0.todo_items_with_ids().count(), 1);
}

/// The agent's rewind needs the content before the write, for a file of any size.
#[tokio::test(flavor = "multi_thread")]
async fn a_write_reports_the_old_content_and_the_file_system_restores_it() {
    let mut rig = rig().await;
    for (name, old) in [
        ("small.txt", "one\n".to_owned()),
        ("large.txt", format!("one\n{}", "filler\n".repeat(100_000))),
    ] {
        let path = rig.project.path().join(name);
        std::fs::write(&path, &old).unwrap();
        rig.call("read_file", json!({"target_file": name, "limit": 3}))
            .await;
        let args = json!({"file_path": name, "old_string": "one", "new_string": "two"});
        rig.call("search_replace", args).await;
        let new = old.replace("one", "two");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), new);

        let event = rig
            .event(|e| matches!(e, ToolNotification::FileWritten(_)))
            .await;
        let ToolNotification::FileWritten(written) = event else {
            unreachable!()
        };
        let mirrored = rig.remote.local_cwd().join(name);
        assert_eq!(written.absolute_path, mirrored);
        assert_eq!(written.previous_content.as_deref(), Some(old.as_str()));
        assert!(written.content == new, "the new content differs");

        let fs = RemoteFs::new(
            Arc::clone(&rig.remote),
            rig.remote.local_cwd().to_path_buf(),
        );
        assert!(fs.read_file(&mirrored).await.unwrap() == new.as_bytes());
        fs.write_file(&mirrored, old.as_bytes()).await.unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), old);
        assert!(!mirrored.exists(), "the file landed in the mirror");
        fs.delete_file(&mirrored).await.unwrap();
        assert!(!fs.exists(&mirrored).await.unwrap() && !path.exists());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_background_command_reports_its_end_and_its_output() {
    let mut rig = rig().await;
    let args = json!({"command": "echo done-there", "description": "test", "is_background": true});
    let started = rig.call("run_terminal_cmd", args).await;
    let ToolOutput::BackgroundTaskStarted(task) = started.output else {
        panic!("not a background task: {started:?}");
    };
    let event = rig
        .event(|e| matches!(e, ToolNotification::TaskCompleted(_)))
        .await;
    let ToolNotification::TaskCompleted(done) = event else {
        unreachable!()
    };
    assert_eq!(
        (done.task_id.as_str(), done.exit_code),
        (task.task_id.as_str(), Some(0))
    );
    assert!(done.output.contains("done-there"));
    let output = rig
        .call("get_task_output", json!({"task_ids": [task.task_id]}))
        .await;
    assert!(output.prompt_text.contains("done-there"), "{output:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn dropping_a_call_stops_its_command() {
    let rig = rig().await;
    let marker = rig.project.path().join("marker");
    let args = json!({"command": "touch started; sleep 3; touch marker", "description": "test"});
    let call = rig
        .ops
        .call_tool("run_terminal_cmd", args, "call-1", Some(SESSION));
    let started = rig.project.path().join("started");
    tokio::select! {
        result = call => panic!("the command ended: {result:?}"),
        () = async {
            while !started.exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        } => {}
    }
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(!marker.exists(), "the command still ran");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restarted_server_gets_the_session_back() {
    let mut rig = rig().await;
    rig.bash("true").await;
    let addr = rig.serving.addr.to_string();
    rig.serving.stop().await;
    let args = json!({"command": "true", "description": "test"});
    let error = tokio::time::timeout(
        LIMIT,
        rig.ops
            .call_tool("run_terminal_cmd", args.clone(), "call-1", Some(SESSION)),
    )
    .await
    .expect("the call hangs without a server")
    .unwrap_err();
    assert!(error.to_string().contains("remote workspace"), "{error}");

    rig.serving = serve_at(rig.project.path(), &addr).await;
    let works = tokio::time::timeout(LIMIT, async {
        while rig
            .ops
            .call_tool("run_terminal_cmd", args.clone(), "call-1", Some(SESSION))
            .await
            .is_err()
        {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    works.await.expect("the session did not come back");
    rig.serving.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_secret_says_so() {
    let project = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let serving = serve_at(project.path(), "127.0.0.1:0").await;
    let target = target(&serving, "wrong");
    let mirror = Mirror::for_url(home.path(), target.url());
    let error = RemoteWorkspace::connect_with(&target, mirror)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("refused the secret"), "{error}");
}

#[test]
fn the_target_url_gets_the_hub_path_and_carries_no_credentials() {
    let new = |url: &str| RemoteTarget::new(url, Some("s".to_owned()));
    assert_eq!(
        new("ws://box:2420").unwrap().url().as_str(),
        "ws://box:2420/v1/tools"
    );
    assert_eq!(
        new("wss://box/grok").unwrap().url().as_str(),
        "wss://box/grok"
    );
    for bad in [
        "https://box",
        "box:2420",
        "ws://me:pw@box",
        "ws://box?secret=x",
    ] {
        assert!(new(bad).is_err(), "{bad} was accepted");
    }
    assert!(RemoteTarget::new("ws://box", None).is_err());
}
