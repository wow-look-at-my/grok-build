//! The environment each session's child processes start from, when it is not this process's own.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::LazyLock;

use parking_lot::Mutex;

use super::shell_env_policy::BaseEnv;

/// What a session's child processes start from.
#[derive(Clone, Debug)]
pub struct SessionBase {
    pub env: BaseEnv,
    /// The session's working directory. A child that names no directory of its own starts here, not in the leader's.
    pub cwd: Option<PathBuf>,
}

static SESSIONS: LazyLock<Mutex<HashMap<String, SessionBase>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub fn bind(session_id: &str, base: SessionBase) {
    SESSIONS.lock().insert(session_id.to_owned(), base);
}

/// Give a subagent session its parent's environment. The subagent keeps its own folder.
pub fn inherit(child_session_id: &str, parent_session_id: &str, child_cwd: Option<PathBuf>) {
    let mut sessions = SESSIONS.lock();
    if let Some(parent) = sessions.get(parent_session_id).cloned() {
        sessions.insert(
            child_session_id.to_owned(),
            SessionBase {
                env: parent.env,
                cwd: child_cwd.or(parent.cwd),
            },
        );
    }
}

pub fn get(session_id: &str) -> Option<SessionBase> {
    SESSIONS.lock().get(session_id).cloned()
}

pub fn unbind(session_id: &str) {
    SESSIONS.lock().remove(session_id);
}

/// Read one variable for a session: its own environment when it has one, else this process's.
pub fn var(session_id: Option<&str>, name: &str) -> Option<String> {
    match session_id.and_then(get) {
        Some(base) => base.env.vars().get(name).cloned(),
        None => std::env::var(name).ok(),
    }
}

/// Start `cmd` from the session's environment and folder in place of this process's. Call it before any other `env` call on `cmd`.
/// Returns `false`, and changes nothing, for a session with no environment of its own.
pub fn apply(cmd: &mut tokio::process::Command, session_id: Option<&str>) -> bool {
    let Some(base) = session_id.and_then(get) else {
        return false;
    };
    let inherited: Vec<OsString> = std::env::vars_os().map(|(name, _)| name).collect();
    for name in inherited {
        cmd.env_remove(name);
    }
    cmd.envs(base.env.vars());
    if let Some(cwd) = &base.cwd {
        cmd.current_dir(cwd);
    }
    true
}

/// Unbinds a session when its actor thread ends.
pub struct SessionBaseGuard {
    session_id: String,
    bound: Option<BaseEnv>,
}

pub fn guard(session_id: &str) -> SessionBaseGuard {
    SessionBaseGuard {
        session_id: session_id.to_owned(),
        bound: get(session_id).map(|base| base.env),
    }
}

impl Drop for SessionBaseGuard {
    fn drop(&mut self) {
        let Some(bound) = &self.bound else { return };
        let mut sessions = SESSIONS.lock();
        if sessions
            .get(&self.session_id)
            .is_some_and(|current| current.env.same_as(bound))
        {
            sessions.remove(&self.session_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base(mark: &str, cwd: Option<&str>) -> SessionBase {
        SessionBase {
            env: BaseEnv::new(HashMap::from([("MARK".to_owned(), mark.to_owned())])),
            cwd: cwd.map(PathBuf::from),
        }
    }

    fn envs_of(cmd: &tokio::process::Command) -> HashMap<String, Option<String>> {
        cmd.as_std()
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect()
    }

    #[test]
    fn a_bound_session_starts_children_from_its_own_environment() {
        bind("sbe-own", base("a", Some("/tmp")));
        let mut cmd = tokio::process::Command::new("true");
        assert!(apply(&mut cmd, Some("sbe-own")));
        let envs = envs_of(&cmd);
        assert_eq!(envs.get("MARK"), Some(&Some("a".to_owned())));
        // This process's own variables are removed, so none leaks into the child.
        assert_eq!(envs.get("PATH"), Some(&None));
        assert_eq!(
            cmd.as_std().get_current_dir(),
            Some(std::path::Path::new("/tmp"))
        );
        unbind("sbe-own");
    }

    #[test]
    fn an_unbound_session_leaves_the_command_untouched() {
        let mut cmd = tokio::process::Command::new("true");
        assert!(!apply(&mut cmd, Some("sbe-nobody")));
        assert!(!apply(&mut cmd, None));
        assert!(envs_of(&cmd).is_empty());
        assert_eq!(cmd.as_std().get_current_dir(), None);
        assert_eq!(var(Some("sbe-nobody"), "PATH"), std::env::var("PATH").ok());
    }

    #[test]
    fn a_subagent_keeps_the_environment_and_its_own_folder() {
        bind("sbe-parent", base("p", Some("/tmp")));
        inherit("sbe-child", "sbe-parent", Some(PathBuf::from("/")));
        inherit("sbe-child-2", "sbe-parent", None);
        assert_eq!(var(Some("sbe-child"), "MARK").as_deref(), Some("p"));
        assert_eq!(get("sbe-child").unwrap().cwd, Some(PathBuf::from("/")));
        assert_eq!(get("sbe-child-2").unwrap().cwd, Some(PathBuf::from("/tmp")));
        // A bound session reads its own environment only.
        assert_eq!(var(Some("sbe-child"), "PATH"), None);
        inherit("sbe-orphan", "sbe-no-parent", None);
        assert!(get("sbe-orphan").is_none());
        for id in ["sbe-parent", "sbe-child", "sbe-child-2"] {
            unbind(id);
        }
    }

    #[test]
    fn the_guard_removes_only_the_binding_it_started_with() {
        bind("sbe-guard", base("old", None));
        let old = guard("sbe-guard");
        bind("sbe-guard", base("new", None));
        drop(old);
        assert_eq!(var(Some("sbe-guard"), "MARK").as_deref(), Some("new"));
        drop(guard("sbe-guard"));
        assert!(get("sbe-guard").is_none());
    }
}
