//! The environment of each client of a shared leader.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock};

use parking_lot::Mutex;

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

    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.get(name).map(String::as_str)
    }

    pub fn to_map(&self) -> HashMap<String, String> {
        self.0.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }
}

impl std::fmt::Debug for ClientEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ClientEnv({} variables)", self.0.len())
    }
}

static CLIENT_ENVS: LazyLock<Mutex<HashMap<u64, Arc<ClientEnv>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Record the environment a client registered with.
pub(crate) fn register(client_id: u64, env: ClientEnv) {
    CLIENT_ENVS.lock().insert(client_id, Arc::new(env));
}

/// Forget a client that disconnected. A session it started keeps its own copy.
pub(crate) fn forget(client_id: u64) {
    CLIENT_ENVS.lock().remove(&client_id);
}

/// The environment of the client that sent a session request, read from the id the leader stamped on its `_meta`.
/// `None` in a process that is not a leader, and for a client that sent no environment.
pub(crate) fn for_session_meta(
    meta: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Option<Arc<ClientEnv>> {
    let client_id = meta?.get(LEADER_CLIENT_ID_META)?.as_u64()?;
    CLIENT_ENVS.lock().get(&client_id).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let env = |id| for_session_meta(Some(&meta(id))).expect("registered");
        assert_eq!(env(first).get("MARK"), Some("a"));
        assert_eq!(env(second).get("MARK"), Some("b"));
        forget(first);
        assert!(for_session_meta(Some(&meta(first))).is_none());
        assert_eq!(env(second).get("MARK"), Some("b"));
        forget(second);
    }

    #[test]
    fn a_request_with_no_client_id_gets_no_environment() {
        assert!(for_session_meta(None).is_none());
        assert!(for_session_meta(Some(&serde_json::Map::new())).is_none());
    }

    #[test]
    fn debug_output_holds_no_value() {
        let env = ClientEnv::from_vars([("API_KEY".into(), "sk-secret".into())]);
        let printed = format!("{env:?}");
        assert!(!printed.contains("sk-secret"), "{printed}");
        assert!(!printed.contains("API_KEY"), "{printed}");
    }
}
