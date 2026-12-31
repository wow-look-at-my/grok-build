//! The project's context files (`workspace.context_snapshot`): what an agent on another machine needs to know the project.

use serde::{Deserialize, Serialize};

use super::{RpcActivityClass, WorkspaceRpc};

/// `workspace.context_snapshot`: the instruction files, skills, rules and settings of the workspace.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContextSnapshotReq {
    /// The fingerprint that the client has. The server sends no files when it still matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known: Option<String>,
}

impl WorkspaceRpc for ContextSnapshotReq {
    const METHOD: &'static str = "workspace.context_snapshot";
    const ACTIVITY: RpcActivityClass = RpcActivityClass::Read;
    type Response = ContextSnapshot;
}

/// `workspace.list_tree`: the files and folders under the workspace root, for completion in a client.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListTreeReq {
    /// Include the hidden and the ignored ones.
    #[serde(default)]
    pub hidden: bool,
}

impl WorkspaceRpc for ListTreeReq {
    const METHOD: &'static str = "workspace.list_tree";
    const ACTIVITY: RpcActivityClass = RpcActivityClass::Read;
    type Response = ListTreeData;
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListTreeData {
    /// Relative to the workspace root, with `/` separators. A folder ends with `/`.
    pub entries: Vec<String>,
    /// The list stops at the size limit of the server.
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextSnapshot {
    pub fingerprint: String,
    /// The directory that the file paths are relative to: the git root, or the workspace root without one.
    pub base: String,
    /// The workspace root relative to `base`, with `/` separators. Empty when they are the same.
    #[serde(default)]
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<ContextGit>,
    /// `None` when the request's fingerprint still matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<ContextFile>>,
    /// Context files that were too large to send.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextGit {
    /// The full name of the ref that HEAD points at. `None` for a detached HEAD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_ref: Option<String>,
    /// The URL of `origin`, without credentials.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextFile {
    /// Relative to the snapshot's `base`, with `/` separators.
    pub path: String,
    pub content_base64: String,
    #[serde(default)]
    pub executable: bool,
}
