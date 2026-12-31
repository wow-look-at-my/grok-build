//! The session's terminal in proxy mode. Its commands run on the remote machine.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use xai_grok_tools::computer::types::{
    BackgroundHandle, BackgroundedForeground, ComputerError, KillOutcome, KillSource, TaskSnapshot,
    TerminalBackend, TerminalRunRequest, TerminalRunResult,
};
use xai_grok_tools::types::resources::Terminal;

use super::RemoteWorkspace;
use crate::error::{WorkspaceError, WorkspaceResult};
use crate::handle::WorkspaceHandle;
use crate::workspace_ops::{RpcActivityClass, WorkspaceOp, WorkspaceRpc};

/// An interrupt must not wait for a machine that does not answer.
const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);

/// `workspace.terminal_control`: act on the commands of the session that sends it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalControlReq {
    KillForeground,
    /// Move one foreground command to the background, or all of them.
    Background {
        tool_call_id: Option<String>,
    },
    KillTask {
        task_id: String,
        from_client: bool,
    },
    KillTasks,
    ListTasks,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct TerminalControlData {
    #[serde(default)]
    pub backgrounded: Vec<String>,
    #[serde(default)]
    pub killed: Option<KillOutcome>,
    /// Without output.
    #[serde(default)]
    pub tasks: Vec<TaskSnapshot>,
}

impl WorkspaceRpc for TerminalControlReq {
    const METHOD: &'static str = "workspace.terminal_control";
    const ACTIVITY: RpcActivityClass = RpcActivityClass::Mutation;
    type Response = TerminalControlData;
}

#[async_trait::async_trait]
impl WorkspaceOp for TerminalControlReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        session_id: Option<&str>,
    ) -> WorkspaceResult<TerminalControlData> {
        let session_id =
            session_id.ok_or_else(|| WorkspaceError::HubError("no session is bound".into()))?;
        let terminal = ws.session_terminal(session_id).await?;
        let mut data = TerminalControlData::default();
        match self {
            Self::KillForeground => {
                terminal.kill_foreground_commands_by_owner(session_id).await;
            }
            Self::Background { tool_call_id: None } => {
                let moved = terminal
                    .background_foreground_commands(Some(session_id))
                    .await;
                data.backgrounded = moved.into_iter().map(|c| c.tool_call_id).collect();
            }
            Self::Background {
                tool_call_id: Some(id),
            } => {
                if terminal.background_foreground_command(id).await {
                    data.backgrounded.push(id.clone());
                }
            }
            Self::KillTask {
                task_id,
                from_client,
            } => {
                let source = if *from_client {
                    KillSource::ClientUi
                } else {
                    KillSource::ModelTool
                };
                data.killed = Some(terminal.kill_task_with_source(task_id, source).await);
            }
            Self::KillTasks => {
                terminal
                    .kill_all_background_tasks_by_owner(session_id)
                    .await;
            }
            Self::ListTasks => data.tasks = terminal.list_tasks_metadata().await,
        }
        Ok(data)
    }
}

impl WorkspaceHandle {
    pub(crate) async fn session_terminal(
        &self,
        session_id: &str,
    ) -> WorkspaceResult<Arc<dyn TerminalBackend>> {
        let session = self
            .session(session_id)
            .ok_or_else(|| WorkspaceError::SessionNotFound(session_id.to_owned()))?;
        let toolset = session.toolset();
        let resources = toolset.resources.lock().await;
        resources
            .get::<Terminal>()
            .map(|terminal| Arc::clone(&terminal.0))
            .ok_or_else(|| WorkspaceError::HubError("the session has no terminal".into()))
    }
}

pub struct RemoteTerminal {
    remote: Arc<RemoteWorkspace>,
    session_id: String,
}

impl RemoteTerminal {
    pub fn new(remote: Arc<RemoteWorkspace>, session_id: String) -> Self {
        Self { remote, session_id }
    }

    async fn control(&self, request: TerminalControlReq) -> TerminalControlData {
        // A session without a remote call has no command there.
        if !self.remote.is_bound(&self.session_id).await {
            return TerminalControlData::default();
        }
        let answer = tokio::time::timeout(
            CONTROL_TIMEOUT,
            self.remote.rpc(&request, Some(&self.session_id)),
        )
        .await;
        match answer {
            Ok(Ok(data)) => data,
            Ok(Err(e)) => {
                tracing::error!(session_id = %self.session_id, ?request, "the remote terminal refused: {e}");
                TerminalControlData::default()
            }
            Err(_) => {
                tracing::error!(session_id = %self.session_id, ?request, "the remote terminal did not answer");
                TerminalControlData::default()
            }
        }
    }
}

#[async_trait::async_trait]
impl TerminalBackend for RemoteTerminal {
    async fn run(&self, _: TerminalRunRequest) -> Result<TerminalRunResult, ComputerError> {
        Err(ComputerError::io(
            "in proxy mode, only the execute tool starts commands",
        ))
    }

    async fn run_background(
        &self,
        _: TerminalRunRequest,
    ) -> Result<BackgroundHandle, ComputerError> {
        Err(ComputerError::io(
            "in proxy mode, only the execute tool starts commands",
        ))
    }

    /// The output is on the remote machine, so the task tools ask there.
    async fn get_task(&self, _: &str) -> Option<TaskSnapshot> {
        None
    }

    async fn wait_for_completion(&self, _: &str, _: Option<Duration>) -> Option<TaskSnapshot> {
        None
    }

    async fn kill_task(&self, task_id: &str) -> KillOutcome {
        self.kill_task_with_source(task_id, KillSource::ModelTool)
            .await
    }

    async fn kill_task_with_source(&self, task_id: &str, source: KillSource) -> KillOutcome {
        let request = TerminalControlReq::KillTask {
            task_id: task_id.to_owned(),
            from_client: source == KillSource::ClientUi,
        };
        let data = self.control(request).await;
        data.killed.unwrap_or(KillOutcome::NotFound)
    }

    async fn kill_foreground_commands(&self) {
        self.control(TerminalControlReq::KillForeground).await;
    }

    async fn kill_foreground_commands_by_owner(&self, _: &str) {
        self.control(TerminalControlReq::KillForeground).await;
    }

    async fn kill_all_background_tasks(&self) {
        self.control(TerminalControlReq::KillTasks).await;
    }

    async fn kill_all_background_tasks_by_owner(&self, _: &str) {
        self.control(TerminalControlReq::KillTasks).await;
    }

    async fn background_foreground_command(&self, tool_call_id: &str) -> bool {
        let request = TerminalControlReq::Background {
            tool_call_id: Some(tool_call_id.to_owned()),
        };
        !self.control(request).await.backgrounded.is_empty()
    }

    async fn background_foreground_commands(&self, _: Option<&str>) -> Vec<BackgroundedForeground> {
        let request = TerminalControlReq::Background { tool_call_id: None };
        self.control(request)
            .await
            .backgrounded
            .into_iter()
            .map(|tool_call_id| BackgroundedForeground { tool_call_id })
            .collect()
    }

    async fn list_tasks(&self) -> Vec<TaskSnapshot> {
        self.control(TerminalControlReq::ListTasks).await.tasks
    }
}
