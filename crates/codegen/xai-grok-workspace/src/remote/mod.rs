//! Proxy mode: the agent runs here, and the project is on a machine that runs `grok workspace serve`.

pub(crate) mod context;
mod fs;
mod mirror;
mod route;
mod serve;

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use dashmap::DashMap;
use serde_json::{Value, json};
use xai_computer_hub_sdk::pool::HubConnectionPool;
use xai_computer_hub_sdk::{
    AuthCredential, CancelOnDrop, ClientError, HubNotification, ToolHarness, ToolHarnessBuilder,
};
use xai_grok_tools::notification::types::{ToolNotification, ToolNotificationHandle};
use xai_grok_tools::registry::types::FinalizedToolset;
use xai_grok_tools::types::output::ToolRunResult;
use xai_grok_tools::types::resources::NotificationHandle;
use xai_grok_tools::types::tool::ToolKind;
use xai_grok_workspace_client::{WorkspaceClient, consume_stream_terminal};
use xai_grok_workspace_types::rpc::WorkspaceRpc;
use xai_grok_workspace_types::rpc::context::{ContextSnapshot, ContextSnapshotReq};
use xai_grok_workspace_types::rpc::workspace::WorkspaceInfo;
use xai_tool_protocol::{SessionId, ToolId};
use xai_tool_runtime::{ToolCallContext, ToolError};

use crate::error::{WorkspaceError, WorkspaceResult};
pub use fs::RemoteFs;
pub use mirror::Mirror;
pub use serve::{ServeOptions, Serving, serve};
pub(crate) use route::Side;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

static ACTIVE: OnceLock<Arc<RemoteWorkspace>> = OnceLock::new();

/// The remote workspace of this process, or `None` outside proxy mode.
pub fn active() -> Option<&'static Arc<RemoteWorkspace>> {
    ACTIVE.get()
}

/// Put this process in proxy mode. It cannot leave it.
pub fn activate(remote: Arc<RemoteWorkspace>) -> anyhow::Result<()> {
    ACTIVE
        .set(remote)
        .map_err(|_| anyhow::anyhow!("this process already uses a remote workspace"))
}

/// Where a workspace server listens, and the secret it wants.
#[derive(Clone)]
pub struct RemoteTarget {
    url: url::Url,
    secret: String,
}

impl std::fmt::Debug for RemoteTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteTarget")
            .field("url", &self.url.as_str())
            .finish_non_exhaustive()
    }
}

impl RemoteTarget {
    pub fn new(url: &str, secret: Option<String>) -> anyhow::Result<Self> {
        let mut url: url::Url = url.trim().parse().map_err(|e| {
            anyhow::anyhow!("--workspace is not a URL such as wss://host or ws://host:2420: {e}")
        })?;
        anyhow::ensure!(
            matches!(url.scheme(), "ws" | "wss") && url.has_host(),
            "--workspace needs a ws:// or wss:// URL"
        );
        anyhow::ensure!(
            url.username().is_empty() && url.password().is_none() && url.query().is_none(),
            "--workspace takes no user name, password or query; use --workspace-secret"
        );
        url.set_fragment(None);
        if matches!(url.path(), "" | "/") {
            url.set_path(xai_computer_hub_server::HUB_PATH);
        }
        let secret = secret
            .filter(|secret| !secret.trim().is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "--workspace needs the secret that `grok workspace serve` printed; \
                     pass --workspace-secret or set GROK_WORKSPACE_SECRET"
                )
            })?;
        Ok(Self { url, secret })
    }

    pub fn url(&self) -> &url::Url {
        &self.url
    }

    pub fn mirror(&self) -> Mirror {
        Mirror::for_url(&xai_grok_tools::util::grok_home::grok_home(), &self.url)
    }
}

/// The hub credential for a self-hosted secret. A bearer credential of the SDK is an xAI login, which only xAI hosts get.
pub fn hub_credential(secret: &str) -> anyhow::Result<AuthCredential> {
    AuthCredential::headers([("authorization", format!("Bearer {secret}"))])
        .map_err(|e| anyhow::anyhow!("the workspace secret cannot be sent: {e}"))
}

/// A connected remote workspace.
pub struct RemoteWorkspace {
    url: url::Url,
    credential: AuthCredential,
    pool: Arc<HubConnectionPool>,
    server_id: String,
    info: WorkspaceInfo,
    /// The remote directory that the mirror's tree stands for.
    base: String,
    skipped: Vec<String>,
    mirror: Mirror,
    /// The mirror's folder for the workspace root. The local session runs in it.
    local_cwd: PathBuf,
    control: WorkspaceClient,
    sessions: DashMap<String, Arc<RemoteSession>>,
}

struct RemoteSession {
    cwd: String,
    toolset: parking_lot::Mutex<Arc<FinalizedToolset>>,
    bound: tokio::sync::Mutex<Option<Bound>>,
}

struct Bound {
    harness: ToolHarness,
    config: Value,
    _events: tokio_util::task::AbortOnDropHandle<()>,
}

impl std::fmt::Debug for RemoteWorkspace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteWorkspace")
            .field("url", &self.url.as_str())
            .field("cwd", &self.info.cwd)
            .finish_non_exhaustive()
    }
}

impl RemoteWorkspace {
    /// Connect, and bring the mirror up to date.
    pub async fn connect(target: &RemoteTarget) -> anyhow::Result<Arc<Self>> {
        tokio::time::timeout(CONNECT_TIMEOUT, Self::connect_unbounded(target))
            .await
            .map_err(|_| anyhow::anyhow!("no answer from the workspace at {}", target.url))?
    }

    async fn connect_unbounded(target: &RemoteTarget) -> anyhow::Result<Arc<Self>> {
        let credential = hub_credential(&target.secret)?;
        let pool = HubConnectionPool::new();
        let session = format!("control-{}", uuid::Uuid::new_v4());
        let harness = harness(&pool, &target.url, &credential, &session)
            .await
            .map_err(|e| match e {
                ClientError::HandshakeAuthFailed { .. } => anyhow::anyhow!(
                    "the workspace at {} refused the secret; use the one that `grok workspace serve` printed",
                    target.url
                ),
                e => anyhow::anyhow!("cannot reach the workspace at {}: {e}", target.url),
            })?;
        let servers = harness.list_servers().await?;
        let server = servers
            .first()
            .ok_or_else(|| anyhow::anyhow!("the workspace at {} is still starting", target.url))?;
        let server_id = server.server_id.as_str().to_owned();
        harness
            .session_bind(&server_id, None, Some(json!({"rpc_only": true})))
            .await?;
        let control = WorkspaceClient::new(harness);
        let info = control.info().await?;
        let mirror = target.mirror();
        let snapshot = control
            .rpc(&ContextSnapshotReq {
                known: mirror.fingerprint(),
            })
            .await?;
        let local_cwd = apply(mirror.clone(), snapshot.clone()).await?;
        Ok(Arc::new(Self {
            url: target.url.clone(),
            credential,
            pool,
            server_id,
            info,
            base: snapshot.base,
            skipped: snapshot.skipped,
            mirror,
            local_cwd,
            control,
            sessions: DashMap::new(),
        }))
    }

    pub fn url(&self) -> &url::Url {
        &self.url
    }

    /// The operating system and the shell of the remote machine, and the workspace root there.
    pub fn info(&self) -> &WorkspaceInfo {
        &self.info
    }

    /// The local folder that stands for the remote workspace root.
    pub fn local_cwd(&self) -> &Path {
        &self.local_cwd
    }

    /// Context files that are too large for the mirror. The agent does not see them.
    pub fn skipped_context(&self) -> &[String] {
        &self.skipped
    }

    pub fn control(&self) -> &WorkspaceClient {
        &self.control
    }

    /// The path that the remote machine uses for `path`, a path in the mirror. Other paths stay as they are.
    pub fn remote_path(&self, path: &Path) -> String {
        self.to_remote_text(&path.to_string_lossy())
    }

    fn to_remote_text(&self, text: &str) -> String {
        text.replace(&*self.mirror.tree().to_string_lossy(), &self.base)
    }

    /// Replace each mirror path inside `value` with the remote one.
    pub(crate) fn to_remote(&self, value: Value) -> Value {
        match value {
            Value::String(text) => Value::String(self.to_remote_text(&text)),
            Value::Array(items) => items.into_iter().map(|v| self.to_remote(v)).collect(),
            Value::Object(fields) => fields
                .into_iter()
                .map(|(key, v)| (key, self.to_remote(v)))
                .collect(),
            other => other,
        }
    }

    /// Fetch the project's context again. Returns whether it changed.
    pub async fn refresh_context(&self) -> anyhow::Result<bool> {
        let snapshot = self
            .control
            .rpc(&ContextSnapshotReq {
                known: self.mirror.fingerprint(),
            })
            .await?;
        let changed = snapshot.files.is_some();
        apply(self.mirror.clone(), snapshot).await?;
        Ok(changed)
    }

    pub(crate) fn track(&self, session_id: &str, cwd: &Path, toolset: Arc<FinalizedToolset>) {
        match self.sessions.entry(session_id.to_owned()) {
            dashmap::Entry::Occupied(session) => *session.get().toolset.lock() = toolset,
            dashmap::Entry::Vacant(slot) => {
                slot.insert(Arc::new(RemoteSession {
                    cwd: self.remote_path(cwd),
                    toolset: parking_lot::Mutex::new(toolset),
                    bound: tokio::sync::Mutex::new(None),
                }));
            }
        }
    }

    /// End the remote session, which ends its background commands.
    pub(crate) fn end(&self, session_id: &str) {
        let Some((id, session)) = self.sessions.remove(session_id) else {
            return;
        };
        if tokio::runtime::Handle::try_current().is_err() {
            tracing::warn!(session_id = %id, "no runtime to close the remote session; the server ends it later");
            return;
        }
        xai_spawn::spawn(async move {
            if let Some(bound) = session.bound.lock().await.take()
                && let Err(e) = bound.harness.session_close().await
            {
                tracing::warn!(session_id = %id, "the remote session did not close: {e}");
            }
        });
    }

    /// The remote half of `session_id`, bound with the machine tools of its current toolset.
    async fn bound(self: &Arc<Self>, session_id: &str) -> Result<ToolHarness, ToolError> {
        let session = self
            .sessions
            .get(session_id)
            .map(|session| Arc::clone(&session))
            .ok_or_else(|| {
                ToolError::custom("session_not_found", format!("no session {session_id}"))
            })?;
        let toolset = Arc::clone(&session.toolset.lock());
        let config = json!({"tools": toolset.configs_of_kinds(route::runs_on_the_remote)});
        let mut slot = session.bound.lock().await;
        if let Some(bound) = slot.as_ref()
            && bound.config == config
        {
            return Ok(bound.harness.clone());
        }
        let (harness, events) = match slot.take() {
            Some(bound) => (bound.harness, bound._events),
            None => {
                let harness = harness(&self.pool, &self.url, &self.credential, session_id)
                    .await
                    .map_err(connection_error)?;
                // Before the bind, because the hub sends the events of an earlier connection right after it.
                let events = harness
                    .subscribe_notifications()
                    .await
                    .map_err(connection_error)?;
                let task = xai_spawn::spawn(pass_events(
                    events,
                    Arc::clone(self),
                    Arc::downgrade(&session),
                ));
                (harness, tokio_util::task::AbortOnDropHandle::new(task))
            }
        };
        let report = harness
            .session_bind_with_report(
                &self.server_id,
                Some(&session.cwd),
                Some(json!({"tool_config": config, "system_notifications": true})),
            )
            .await
            .map_err(connection_error)?;
        if let Some(reason) = report.resolve_error {
            return Err(ToolError::custom(
                "remote_toolset",
                format!("the workspace server cannot provide the session's tools: {reason}"),
            ));
        }
        *slot = Some(Bound {
            harness: harness.clone(),
            config,
            _events: events,
        });
        Ok(harness)
    }

    pub(crate) fn is_agent_file(&self, text: &str) -> bool {
        let home = xai_grok_tools::util::grok_home::grok_home();
        route::is_agent_file(text, &home, &self.mirror.tree())
    }

    /// The mirror path that stands for `path` of the remote machine. Other paths stay as they are.
    fn mirror_path(&self, path: &Path) -> PathBuf {
        match path.strip_prefix(&self.base) {
            Ok(relative) => self.mirror.tree().join(relative),
            Err(_) => path.to_path_buf(),
        }
    }

    pub(crate) fn side_of(&self, kind: Option<ToolKind>, args: &Value) -> Side {
        let home = xai_grok_tools::util::grok_home::grok_home();
        route::side_of(kind, args, &home, &self.mirror.tree())
    }

    pub(crate) async fn call(
        self: &Arc<Self>,
        name: &str,
        args: Value,
        session_id: &str,
        ctx: &ToolCallContext,
    ) -> Result<ToolRunResult, ToolError> {
        let harness = self.bound(session_id).await?;
        let tool_id = ToolId::new(name)
            .map_err(|e| ToolError::custom("invalid_tool", format!("invalid tool name: {e}")))?;
        let mut remote_ctx = ToolCallContext::new(ctx.call_id.clone());
        remote_ctx.extensions.insert(CancelOnDrop(true));
        let mut stream = harness
            .call(tool_id, self.to_remote(args), remote_ctx)
            .await;
        let output = consume_stream_terminal(&mut stream)
            .await
            .map_err(|e| match e.kind {
                xai_tool_runtime::ToolErrorKind::NetworkError => connection_error(e),
                _ => e,
            })?;
        serde_json::from_value(output.value).map_err(|e| {
            ToolError::custom(
                "tool_result_deserialize",
                format!("the workspace server sent a result this version cannot read: {e}"),
            )
        })
    }

    /// A `workspace.*` request. A request about a session must come from that session.
    pub(crate) async fn rpc_raw(
        self: &Arc<Self>,
        method: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> WorkspaceResult<Value> {
        let params = self.to_remote(params);
        let client = match session_id.filter(|id| self.sessions.contains_key(*id)) {
            Some(id) => WorkspaceClient::new(
                self.bound(id)
                    .await
                    .map_err(|e| WorkspaceError::HubError(e.to_string()))?,
            ),
            // A fresh latch: the SDK reconnects by itself, so one failure must not fail every later request.
            None => WorkspaceClient::new(self.control.harness().clone()),
        };
        client
            .rpc_raw(method, params)
            .await
            .map_err(|e| WorkspaceError::HubError(e.to_string()))
    }

    pub async fn rpc<R: WorkspaceRpc>(
        self: &Arc<Self>,
        request: &R,
        session_id: Option<&str>,
    ) -> WorkspaceResult<R::Response> {
        let params = serde_json::to_value(request)
            .map_err(|e| WorkspaceError::HubError(format!("serialize failed: {e}")))?;
        let raw = self.rpc_raw(R::METHOD, params, session_id).await?;
        let envelope: crate::rpc_envelope::RpcEnvelope<R::Response> =
            serde_json::from_value(raw)
                .map_err(|e| WorkspaceError::HubError(format!("envelope parse failed: {e}")))?;
        envelope
            .into_result()
            .map_err(crate::rpc_envelope::rpc_error_to_workspace)
    }
}

fn connection_error(e: impl std::fmt::Display) -> ToolError {
    ToolError::network_error(format!(
        "The connection to the remote workspace failed: {e}. \
         grok reconnects by itself, so the same call can work in a moment. \
         A command that was running may have been cancelled."
    ))
}

async fn harness(
    pool: &Arc<HubConnectionPool>,
    url: &url::Url,
    credential: &AuthCredential,
    session: &str,
) -> Result<ToolHarness, ClientError> {
    let session = SessionId::new(session).map_err(|e| ClientError::InvalidConfig(e.to_string()))?;
    ToolHarnessBuilder::default()
        .pool(Arc::clone(pool))
        .url(url.clone())
        .auth(credential.clone())
        .session(session)
        // The user chose the URL. The docs say that ws:// sends the secret in clear text.
        .allow_insecure_ws(true)
        .build()
        .await
}

async fn apply(mirror: Mirror, snapshot: ContextSnapshot) -> anyhow::Result<PathBuf> {
    xai_spawn::spawn_blocking(move || {
        mirror.apply(&snapshot)?;
        let cwd = mirror.cwd(&snapshot)?;
        Ok(dunce::canonicalize(&cwd).unwrap_or(cwd))
    })
    .await?
}

/// Hand each tool event of the remote session to the local one, as if the tool ran here.
async fn pass_events(
    mut events: tokio::sync::mpsc::Receiver<HubNotification>,
    remote: Arc<RemoteWorkspace>,
    session: std::sync::Weak<RemoteSession>,
) {
    while let Some(event) = events.recv().await {
        let HubNotification::Unknown { method, mut params } = event else {
            continue;
        };
        if method != "system.notify" {
            continue;
        }
        let notification = params
            .get_mut("payload")
            .map(Value::take)
            .ok_or_else(|| "no payload".to_owned())
            .and_then(|v| serde_json::from_value::<ToolNotification>(v).map_err(|e| e.to_string()));
        let notification = match notification {
            Ok(notification) => notification,
            Err(e) => {
                tracing::error!("ignored a tool event of the remote workspace: {e}");
                continue;
            }
        };
        let Some(session) = session.upgrade() else {
            return;
        };
        let toolset = Arc::clone(&session.toolset.lock());
        match local_notifications(&toolset).await {
            Some(handle) => {
                let _ = handle.send(notification);
            }
            None => tracing::error!("the session has no receiver for remote tool events"),
        }
    }
}

async fn local_notifications(toolset: &FinalizedToolset) -> Option<ToolNotificationHandle> {
    toolset
        .get_resource_cloned::<NotificationHandle>()
        .await
        .map(|handle| handle.0)
}
