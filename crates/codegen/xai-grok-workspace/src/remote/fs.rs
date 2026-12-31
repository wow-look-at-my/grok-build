//! The session's file system in proxy mode: the project is on the remote machine, and the agent's own files are here.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine as _;
use xai_grok_workspace_types::rpc::fs::{
    FsDeleteFileReq, FsExistsReq, FsReadEncoding, FsReadFileReq, FsWriteFileReq,
};

use super::RemoteWorkspace;
use crate::file_system::{AsyncFileSystem, FsError, LocalFs};

/// The server clamps a chunk to this much or less.
const CHUNK_BYTES: u64 = 1024 * 1024;

pub struct RemoteFs {
    remote: Arc<RemoteWorkspace>,
    local: LocalFs,
    root: PathBuf,
}

impl RemoteFs {
    pub fn new(remote: Arc<RemoteWorkspace>, root: PathBuf) -> Self {
        Self {
            local: LocalFs::new(root.clone()),
            remote,
            root,
        }
    }

    fn stays_here(&self, path: &Path) -> bool {
        self.remote.is_agent_file(&path.to_string_lossy())
    }
}

fn failed(e: impl std::fmt::Display) -> FsError {
    FsError::Other(e.to_string())
}

#[async_trait::async_trait]
impl AsyncFileSystem for RemoteFs {
    fn root(&self) -> &Path {
        &self.root
    }

    async fn exists(&self, path: &Path) -> Result<bool, FsError> {
        if self.stays_here(path) {
            return self.local.exists(path).await;
        }
        let request = FsExistsReq {
            path: self.remote.remote_path(path),
            cwd: None,
        };
        let found = self.remote.rpc(&request, None).await.map_err(failed)?;
        Ok(found.exists)
    }

    async fn read_file(&self, path: &Path) -> Result<Vec<u8>, FsError> {
        if self.stays_here(path) {
            return self.local.read_file(path).await;
        }
        let path = self.remote.remote_path(path);
        self.remote.read_whole_file(&path).await.map_err(failed)
    }

    async fn write_file(&self, path: &Path, data: &[u8]) -> Result<(), FsError> {
        if self.stays_here(path) {
            return self.local.write_file(path, data).await;
        }
        let request = FsWriteFileReq {
            path: self.remote.remote_path(path),
            cwd: None,
            content: String::from_utf8(data.to_vec()).map_err(failed)?,
            create_dirs: true,
        };
        self.remote.rpc(&request, None).await.map_err(failed)
    }

    async fn delete_file(&self, path: &Path) -> Result<(), FsError> {
        if self.stays_here(path) {
            return self.local.delete_file(path).await;
        }
        let request = FsDeleteFileReq {
            path: self.remote.remote_path(path),
            cwd: None,
        };
        self.remote.rpc(&request, None).await.map_err(failed)
    }
}

impl RemoteWorkspace {
    /// Read a file of the remote machine, in chunks that fit one frame.
    pub(crate) async fn read_whole_file(self: &Arc<Self>, path: &str) -> anyhow::Result<Vec<u8>> {
        let mut content = Vec::new();
        loop {
            let request = FsReadFileReq {
                path: path.to_owned(),
                cwd: None,
                offset: Some(content.len() as u64),
                length: None,
                max_bytes: CHUNK_BYTES,
                encoding: FsReadEncoding::Base64,
            };
            let chunk = self.rpc(&request, None).await?;
            let bytes = match chunk.content_base64 {
                Some(encoded) => base64::engine::general_purpose::STANDARD.decode(encoded)?,
                None => chunk.content.into_bytes(),
            };
            let end = bytes.is_empty();
            content.extend(bytes);
            if end || content.len() as u64 >= chunk.size {
                return Ok(content);
            }
        }
    }
}
