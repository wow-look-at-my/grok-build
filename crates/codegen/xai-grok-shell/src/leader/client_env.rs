//! The environment of each client of a shared leader.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use parking_lot::Mutex;
use xai_grok_tools::util::BaseEnv;
use xai_grok_tools::util::session_base_env::{self, SessionBase};

/// `_meta` key the leader stamps on a session request with the id of the client that sent it.
pub(crate) const LEADER_CLIENT_ID_META: &str = "example.invalid/leaderClientId";

/// One client's environment. `Debug` prints the size only.
#[derive(Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct ClientEnv(BTreeMap<String, String>);

impl ClientEnv {
    /// This process's environment. A variable that is not UTF-8 is left out, as the tool spawner leaves it out.
    pub fn capture() -> Self {
        Self(
            std::env::vars_os()
                .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
                .collect(),
        )
    }

    pub fn from_vars(vars: impl IntoIterator<Item = (String, String)>) -> Self {
        Self(vars.into_iter().collect())
    }
}

impl std::fmt::Debug for ClientEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ClientEnv({} variables)", self.0.len())
    }
}

/// Each registered client's environment, in the form a session binds.
static CLIENT_ENVS: LazyLock<Mutex<HashMap<u64, BaseEnv>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Record the environment a client registered with.
pub(crate) fn register(client_id: u64, env: ClientEnv) {
    let base = BaseEnv::new(env.0.into_iter().collect());
    CLIENT_ENVS.lock().insert(client_id, base);
}

/// Forget a client that disconnected. A session it started keeps its binding.
pub(crate) fn forget(client_id: u64) {
    CLIENT_ENVS.lock().remove(&client_id);
}

/// The environment of the client that sent a session request, read from the id the leader stamped on its `_meta`.
/// `None` in a process that is not a leader, and for a client that sent no environment.
fn for_session_meta(meta: Option<&serde_json::Map<String, serde_json::Value>>) -> Option<BaseEnv> {
    let client_id = meta?.get(LEADER_CLIENT_ID_META)?.as_u64()?;
    CLIENT_ENVS.lock().get(&client_id).cloned()
}

/// Give a session the environment of the client that sent its request, and the session's folder.
/// The session keeps both after that client disconnects.
pub(crate) fn bind_session(
    session_id: &str,
    meta: Option<&serde_json::Map<String, serde_json::Value>>,
    cwd: &Path,
) {
    if let Some(env) = for_session_meta(meta) {
        session_base_env::bind(
            session_id,
            SessionBase {
                env,
                cwd: Some(cwd.to_path_buf()),
            },
        );
    }
}

/// Give a subagent session its parent's environment. The subagent keeps its own folder.
pub(crate) fn inherit_session(child_session_id: &str, parent_session_id: &str, child_cwd: PathBuf) {
    session_base_env::inherit(child_session_id, parent_session_id, Some(child_cwd));
}

/// The environment a session's children start from. `None` means this process's own.
pub(crate) fn base_env_for_session(session_id: &str) -> Option<BaseEnv> {
    session_base_env::get(session_id).map(|base| base.env)
}

/// Read one variable for a session: its client's value when the session has a client environment, else this process's.
pub(crate) fn var(session_id: Option<&str>, name: &str) -> Option<String> {
    session_base_env::var(session_id, name)
}

/// Read model credentials from `env` on this thread until the guard drops. `None` in, `None` out: the process environment
/// keeps answering.
fn credentials_from(env: Option<BaseEnv>) -> Option<xai_grok_sampler::env_source::EnvSourceGuard> {
    let env = env?;
    Some(xai_grok_sampler::env_source::scoped(std::rc::Rc::new(
        move |name| env.vars().get(name).cloned(),
    )))
}

/// [`credentials_from`] the client that sent a session request. For a request
/// whose session is not bound yet. The guard is for synchronous code.
pub(crate) fn credentials_for_meta(
    meta: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Option<xai_grok_sampler::env_source::EnvSourceGuard> {
    credentials_from(for_session_meta(meta))
}

/// [`credentials_from`] a bound session's client. A session's own thread holds the guard for its whole life.
pub(crate) fn credentials_for_session(
    session_id: &str,
) -> Option<xai_grok_sampler::env_source::EnvSourceGuard> {
    credentials_from(base_env_for_session(session_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_credentials_resolve_against_the_session_client() {
        let client = u64::MAX - 15;
        register(
            client,
            ClientEnv::from_vars([("ACME_KEY".into(), "key-b".into())]),
        );
        let request = meta(client);
        assert_eq!(xai_grok_sampler::env_source::overridden("ACME_KEY"), None);
        {
            let _env = credentials_for_meta(Some(&request));
            assert_eq!(
                xai_grok_login::auth_method::read_env_var("ACME_KEY")
                    .ok()
                    .as_deref(),
                Some("key-b")
            );
            // The client's environment is the whole answer: a variable only the leader has is unset.
            assert!(xai_grok_login::auth_method::read_env_var("PATH").is_err());
        }
        assert_eq!(xai_grok_sampler::env_source::overridden("ACME_KEY"), None);
        bind_session("cenv-cred", Some(&request), Path::new("/"));
        forget(client);
        {
            let _env = credentials_for_session("cenv-cred");
            assert_eq!(
                xai_grok_sampler::env_source::var("ACME_KEY").as_deref(),
                Some("key-b")
            );
        }
        session_base_env::unbind("cenv-cred");
        assert!(credentials_for_session("cenv-cred").is_none());
        assert!(credentials_for_meta(None).is_none());
    }

    fn meta(client_id: u64) -> serde_json::Map<String, serde_json::Value> {
        let mut meta = serde_json::Map::new();
        meta.insert(LEADER_CLIENT_ID_META.into(), serde_json::json!(client_id));
        meta
    }

    #[test]
    fn a_session_gets_the_environment_of_its_own_client() {
        let (first, second) = (u64::MAX - 11, u64::MAX - 12);
        register(first, ClientEnv::from_vars([("MARK".into(), "a".into())]));
        register(second, ClientEnv::from_vars([("MARK".into(), "b".into())]));
        bind_session("cenv-a", Some(&meta(first)), Path::new("/tmp"));
        bind_session("cenv-b", Some(&meta(second)), Path::new("/"));
        inherit_session("cenv-a-child", "cenv-a", PathBuf::from("/"));
        // The client can leave. Its session keeps the environment.
        forget(first);
        forget(second);
        assert_eq!(var(Some("cenv-a"), "MARK").as_deref(), Some("a"));
        assert_eq!(var(Some("cenv-b"), "MARK").as_deref(), Some("b"));
        assert_eq!(var(Some("cenv-a-child"), "MARK").as_deref(), Some("a"));
        // A bound session reads its client's environment only, so the leader's variables do not leak in.
        assert_eq!(var(Some("cenv-a"), "PATH"), None);
        let bound = session_base_env::get("cenv-a").expect("bound");
        assert_eq!(bound.cwd.as_deref(), Some(Path::new("/tmp")));
        assert!(base_env_for_session("cenv-b").is_some());
        for id in ["cenv-a", "cenv-b", "cenv-a-child"] {
            session_base_env::unbind(id);
        }
    }

    #[test]
    fn a_request_with_no_known_client_binds_nothing() {
        bind_session("cenv-none", None, Path::new("/"));
        bind_session("cenv-none", Some(&serde_json::Map::new()), Path::new("/"));
        bind_session("cenv-none", Some(&meta(u64::MAX - 14)), Path::new("/"));
        assert!(base_env_for_session("cenv-none").is_none());
        assert_eq!(var(Some("cenv-none"), "PATH"), std::env::var("PATH").ok());
    }

    #[test]
    fn debug_output_holds_no_value() {
        let env = ClientEnv::from_vars([("API_KEY".into(), "sk-secret".into())]);
        let printed = format!("{env:?}");
        assert!(!printed.contains("sk-secret"), "{printed}");
        assert!(!printed.contains("API_KEY"), "{printed}");
    }
}
