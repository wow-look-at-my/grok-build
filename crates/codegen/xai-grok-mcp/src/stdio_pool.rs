//! One server process for the sessions that start the same stdio server the same way.

use std::cell::Cell;
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, LazyLock, Weak};

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use super::{ClientState, McpClient, McpClientEvent, McpError, SharedEventTx};
use xai_grok_config::McpServerShare;
use xai_grok_tools::util::{ProcessGroup, ProcessScope};

/// `0` gives every session its own server processes again.
const SHARE_ENV: &str = "GROK_MCP_SHARE";

/// Variables that name the terminal or the shell a session started from. They say nothing a server acts on, so sessions that differ only here share a process.
const TERMINAL_IDENTITY_VARS: &[&str] = &[
    "_",
    "ALACRITTY_LOG",
    "ALACRITTY_SOCKET",
    "ALACRITTY_WINDOW_ID",
    "COLORTERM",
    "COLUMNS",
    "GHOSTTY_BIN_DIR",
    "GHOSTTY_RESOURCES_DIR",
    "GPG_TTY",
    "GROK_SESSION_ID",
    "ITERM_PROFILE",
    "ITERM_SESSION_ID",
    "KITTY_LISTEN_ON",
    "KITTY_PID",
    "KITTY_WINDOW_ID",
    "LINES",
    "LaunchInstanceID",
    "OLDPWD",
    "P9K_SSH",
    "P9K_TTY",
    "PWD",
    "SECURITYSESSIONID",
    "SHLVL",
    "SSH_TTY",
    "STARSHIP_SESSION_KEY",
    "STY",
    "TERM",
    "TERMINFO",
    "TERM_PROGRAM",
    "TERM_PROGRAM_VERSION",
    "TERM_SESSION_ID",
    "TMUX",
    "TMUX_PANE",
    "TTY",
    "VTE_VERSION",
    "WEZTERM_EXECUTABLE",
    "WEZTERM_PANE",
    "WEZTERM_UNIX_SOCKET",
    "WINDOW",
    "WINDOWID",
    "WT_PROFILE_ID",
    "WT_SESSION",
    "ZELLIJ",
    "ZELLIJ_PANE_ID",
    "ZELLIJ_SESSION_NAME",
];

thread_local! {
    static ON_POOL_THREAD: Cell<bool> = const { Cell::new(false) };
}

/// Whether the caller runs on the pool's runtime.
pub(super) fn on_pool_thread() -> bool {
    ON_POOL_THREAD.with(Cell::get)
}

type EventSlot = parking_lot::Mutex<Option<UnboundedSender<McpClientEvent>>>;
type EventSinks = Arc<parking_lot::Mutex<Vec<Weak<EventSlot>>>>;

/// The connection that the clients of one pooled server share.
pub(super) struct PooledCore {
    pub(super) client_id: u64,
    pub(super) state: Arc<tokio::sync::Mutex<ClientState>>,
    pub(super) init_done: Arc<tokio::sync::Notify>,
    pub(super) request_tracker: Arc<crate::elicitation::RequestTracker>,
    /// The runtime that owns the server process and the protocol loop.
    pub(super) home: tokio::runtime::Handle,
    /// The handshake and the protocol loop report here. Each client's own sender gets a copy.
    pub(super) fanout: SharedEventTx,
    sinks: EventSinks,
    /// Whether the handshake offers the server `elicitation`. A request reaches the session whose call raised it.
    pub(super) advertise_elicitation: bool,
    handshake_waiters: parking_lot::Mutex<HandshakeWaiters>,
    /// The server's process group, to stop it when its last session leaves.
    process_group: Option<Arc<ProcessGroup>>,
    leases: parking_lot::Mutex<Leases>,
}

/// The sessions that use a connection.
#[derive(Default)]
struct Leases {
    next_id: u64,
    /// Each lease with the process scope of its session. A session that leaves closes its scope.
    held: Vec<(u64, Option<ProcessScope>)>,
    /// Set when the last lease goes. The process is stopped then, and no new session takes this connection.
    retired: bool,
}

/// One session's use of a pooled connection. The connection's process stops when its last lease goes.
pub(super) struct Lease {
    core: Weak<PooledCore>,
    id: u64,
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(core) = self.core.upgrade() {
            core.end_leases(|(id, _)| *id == self.id);
        }
    }
}

impl PooledCore {
    /// Call it on the pool's runtime: the event forwarder starts there.
    pub(super) fn new(
        client_id: u64,
        state: Arc<tokio::sync::Mutex<ClientState>>,
        init_done: Arc<tokio::sync::Notify>,
        request_tracker: Arc<crate::elicitation::RequestTracker>,
        advertise_elicitation: bool,
        process_group: Option<Arc<ProcessGroup>>,
    ) -> Arc<Self> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let sinks = EventSinks::default();
        xai_spawn::spawn(forward_events(rx, Arc::clone(&sinks)));
        Arc::new(Self {
            client_id,
            state,
            init_done,
            request_tracker,
            home: tokio::runtime::Handle::current(),
            fanout: Arc::new(parking_lot::Mutex::new(Some(tx))),
            sinks,
            advertise_elicitation,
            handshake_waiters: parking_lot::Mutex::default(),
            process_group,
            leases: parking_lot::Mutex::default(),
        })
    }

    /// A lease for one more session, or `None` when the connection is retired.
    fn try_lease(self: &Arc<Self>, scope: Option<ProcessScope>) -> Option<Lease> {
        let mut leases = self.leases.lock();
        if leases.retired {
            return None;
        }
        let id = leases.next_id;
        leases.next_id += 1;
        leases.held.push((id, scope));
        Some(Lease {
            core: Arc::downgrade(self),
            id,
        })
    }

    /// Ends the leases that `ended` names. The process stops with the last one.
    ///
    /// A client `Arc` can outlive its session. So the process does not wait for the last `Arc` to go.
    fn end_leases(&self, ended: impl Fn(&(u64, Option<ProcessScope>)) -> bool) {
        let mut leases = self.leases.lock();
        if leases.retired {
            return;
        }
        let before = leases.held.len();
        leases.held.retain(|lease| !ended(lease));
        if leases.held.len() == before || !leases.held.is_empty() {
            return;
        }
        leases.retired = true;
        drop(leases);
        if let Some(group) = &self.process_group
            && let Err(error) = group.kill()
        {
            tracing::warn!(%error, "a shared MCP server process did not stop");
        }
    }

    fn is_retired(&self) -> bool {
        self.leases.lock().retired
    }

    /// Registers the caller as a session that waits for the handshake `task` runs.
    pub(super) fn wait_for_handshake(
        self: &Arc<Self>,
        task: tokio::task::AbortHandle,
    ) -> HandshakeWaiter {
        let mut waiting = self.handshake_waiters.lock();
        waiting.count += 1;
        waiting.tasks.push(task);
        HandshakeWaiter {
            core: Arc::clone(self),
        }
    }

    /// Sends every later event of the connection to `slot` too, while its client lives.
    pub(super) fn add_sink(&self, slot: &SharedEventTx) {
        let mut sinks = self.sinks.lock();
        sinks.retain(|sink| sink.strong_count() > 0);
        sinks.push(Arc::downgrade(slot));
    }

    /// Whether a new session can still use this connection. A failed handshake and a closed transport both need a new process.
    async fn is_usable(&self) -> bool {
        if self.is_retired() {
            return false;
        }
        match &*self.state.lock().await {
            ClientState::Pending(_) | ClientState::Initializing => true,
            ClientState::Ready { service, .. } => !service.is_transport_closed(),
            ClientState::Empty => false,
        }
    }
}

/// Ends when the connection is dropped, because that drops every sender.
async fn forward_events(mut events: UnboundedReceiver<McpClientEvent>, sinks: EventSinks) {
    while let Some(event) = events.recv().await {
        let targets: Vec<UnboundedSender<McpClientEvent>> = {
            let mut sinks = sinks.lock();
            sinks.retain(|sink| sink.strong_count() > 0);
            sinks
                .iter()
                .filter_map(Weak::upgrade)
                .filter_map(|slot| slot.lock().clone())
                .collect()
        };
        for target in targets {
            let _ = target.send(event.clone());
        }
    }
}

type Entry = Arc<tokio::sync::Mutex<Weak<PooledCore>>>;

struct Pool {
    home: tokio::runtime::Handle,
    entries: parking_lot::Mutex<HashMap<String, Entry>>,
    /// Every connection that may still hold a lease.
    cores: parking_lot::Mutex<Vec<Weak<PooledCore>>>,
}

static POOL: LazyLock<Option<Pool>> = LazyLock::new(|| {
    let home = start_runtime()?;
    Some(Pool {
        home,
        entries: parking_lot::Mutex::new(HashMap::new()),
        cores: parking_lot::Mutex::new(Vec::new()),
    })
});

/// The pool's runtime lives on its own thread for the life of the process. A session's runtime ends with the session, and it would take the server with it.
fn start_runtime() -> Option<tokio::runtime::Handle> {
    let (handle_tx, handle_rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("mcp-pool".to_owned())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    tracing::error!(%error, "the shared MCP server runtime did not start");
                    return;
                }
            };
            ON_POOL_THREAD.with(|flag| flag.set(true));
            if handle_tx.send(runtime.handle().clone()).is_ok() {
                runtime.block_on(std::future::pending::<()>());
            }
        });
    if let Err(error) = spawned {
        tracing::error!(%error, "the shared MCP server thread did not start");
        return None;
    }
    handle_rx.recv().ok()
}

static DISABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Turns sharing off for the rest of this process.
pub(super) fn disable() {
    DISABLED.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Whether servers are shared in this process. When they are not, every session starts its own.
pub(super) fn enabled() -> bool {
    !DISABLED.load(std::sync::atomic::Ordering::SeqCst)
        && !std::env::var(SHARE_ENV).is_ok_and(|value| value.trim() == "0")
        && POOL.is_some()
}

/// Counts the sessions that wait for a connection's handshake. It stops the handshake when the last one leaves.
pub(super) struct HandshakeWaiter {
    core: Arc<PooledCore>,
}

impl Drop for HandshakeWaiter {
    fn drop(&mut self) {
        let mut waiting = self.core.handshake_waiters.lock();
        waiting.count = waiting.count.saturating_sub(1);
        if waiting.count == 0 {
            // A task that already ended ignores the abort.
            for task in waiting.tasks.drain(..) {
                task.abort();
            }
        }
    }
}

#[derive(Default)]
pub(super) struct HandshakeWaiters {
    count: usize,
    tasks: Vec<tokio::task::AbortHandle>,
}

/// The connection for `key`, and the caller's lease on it. It is the live connection, or a new one that `spawn` starts on the pool's runtime.
///
/// Sessions that ask for one key at the same time wait for the first spawn and then share it. `scope` is the caller's process scope.
pub(super) async fn acquire<F, Fut>(
    key: String,
    scope: Option<ProcessScope>,
    spawn: F,
) -> Result<(Arc<PooledCore>, Lease), McpError>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<McpClient, McpError>> + Send + 'static,
{
    let Some(pool) = POOL.as_ref() else {
        return Err(McpError::ClientError(
            "the shared MCP server runtime is not running".to_owned(),
        ));
    };
    let entry = {
        let mut entries = pool.entries.lock();
        entries.retain(|_, entry| {
            Arc::strong_count(entry) > 1
                || entry.try_lock().is_ok_and(|core| core.strong_count() > 0)
        });
        Arc::clone(entries.entry(key).or_default())
    };
    let mut current = entry.lock().await;
    if let Some(core) = current.upgrade()
        && core.is_usable().await
        && let Some(lease) = core.try_lease(scope.clone())
    {
        return Ok((core, lease));
    }
    let started = pool
        .home
        .spawn(async move {
            let fresh = spawn().await?;
            Ok::<_, McpError>(fresh.into_pooled_core(true))
        })
        .await
        .map_err(|error| {
            McpError::ClientError(format!(
                "the shared MCP server spawn did not finish: {error}"
            ))
        })??;
    let lease = started.try_lease(scope).ok_or_else(|| {
        McpError::ClientError("a new shared MCP server was retired before its first use".to_owned())
    })?;
    *current = Arc::downgrade(&started);
    let mut cores = pool.cores.lock();
    cores.retain(|core| core.strong_count() > 0);
    cores.push(Arc::downgrade(&started));
    Ok((started, lease))
}

/// Ends the leases of every session that left. A session that leaves closes its process scope.
pub(super) fn reap_closed_scopes() {
    let Some(pool) = POOL.as_ref() else {
        return;
    };
    let cores: Vec<Arc<PooledCore>> = pool.cores.lock().iter().filter_map(Weak::upgrade).collect();
    for core in cores {
        core.end_leases(|(_, scope)| scope.as_ref().is_some_and(ProcessScope::is_closed));
    }
}

/// What decides whether sessions start the same server the same way.
pub(super) struct Launch<'a> {
    pub(super) name: &'a str,
    pub(super) program: String,
    pub(super) args: &'a [String],
    /// The `env` block of the server's config.
    pub(super) configured_env: Vec<(&'a str, &'a str)>,
    /// The environment the process starts from, before `configured_env`.
    pub(super) base_env: HashMap<String, String>,
    pub(super) cwd: Option<std::path::PathBuf>,
    pub(super) share: McpServerShare,
}

impl Launch<'_> {
    /// Equal keys mean one process can serve both sessions. The key holds the environment, so it stays in this process and is never logged.
    pub(super) fn key(&self) -> String {
        let mut key = String::new();
        let mut field = |label: &str, value: &str| {
            key.push_str(label);
            key.push('\0');
            key.push_str(value);
            key.push('\0');
        };
        field("name", self.name);
        field("program", &self.program);
        for arg in self.args {
            field("arg", arg);
        }
        let mut configured = self.configured_env.clone();
        configured.sort_unstable();
        for (name, value) in configured {
            field("configured", name);
            field("=", value);
        }
        let mut base: Vec<(&String, &String)> = self
            .base_env
            .iter()
            .filter(|(name, _)| !is_terminal_identity(name))
            .collect();
        base.sort_unstable();
        for (name, value) in base {
            field("base", name);
            field("=", value);
        }
        if self.share == McpServerShare::Folder {
            let cwd = self.cwd.as_deref().map(std::path::Path::to_string_lossy);
            field("cwd", cwd.as_deref().unwrap_or(""));
        }
        key
    }
}

fn is_terminal_identity(name: &str) -> bool {
    TERMINAL_IDENTITY_VARS.contains(&name)
        || name.starts_with("VSCODE_")
        || name.starts_with("WARP_")
}

#[cfg(test)]
#[path = "stdio_pool_tests.rs"]
mod tests;
