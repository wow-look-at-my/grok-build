//! The server side of `workspace.context_snapshot`: collects the project's context files.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use sha2::Digest as _;
use xai_grok_workspace_types::rpc::context::{
    ContextFile, ContextGit, ContextSnapshot, ListTreeData,
};

use crate::error::{WorkspaceError, WorkspaceResult};

/// Instruction files, in lower case. Discovery accepts any case.
const FILE_NAMES: &[&str] = &[
    "agents.md",
    "agent.md",
    "claude.md",
    "claude.local.md",
    "gemini.md",
    ".mcp.json",
    ".cursorrules",
];
/// Directories that hold rules, skills, hooks, agents and settings.
const DIR_NAMES: &[&str] = &[".grok", ".claude", ".cursor", ".agents"];
/// Parts of those directories that are state or checkouts, not context.
const NOT_CONTEXT: &[&str] = &["worktrees", "node_modules", ".git", "sessions", "logs"];
/// The path bytes of a tree listing, which also travels in one frame.
const MAX_LISTING_BYTES: usize = 6 * 1024 * 1024;
const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// The hub sends the snapshot in one frame, and base64 makes it larger.
const MAX_TOTAL_BYTES: u64 = 8 * 1024 * 1024;

/// The context of the workspace at `root`. Without files when `known` is still its fingerprint.
pub(crate) async fn snapshot(
    root: PathBuf,
    known: Option<String>,
) -> WorkspaceResult<ContextSnapshot> {
    let imported = crate::discovery::discover_agents_md(&root, true)
        .await
        .into_iter()
        .filter_map(|file| Some(PathBuf::from(file.get("file_path")?.as_str()?)))
        .collect::<Vec<_>>();
    xai_spawn::spawn_blocking(move || collect(&root, &imported, known.as_deref()))
        .await
        .map_err(|e| WorkspaceError::HubError(format!("context_snapshot failed: {e}")))
}

/// Read the context of the workspace at `root`. `imported` are instruction files that others import by path.
fn collect(root: &Path, imported: &[PathBuf], known: Option<&str>) -> ContextSnapshot {
    let repo = crate::git_repo::discover(root).ok();
    let base = repo
        .as_ref()
        .and_then(|repo| repo.workdir())
        .and_then(|dir| dunce::canonicalize(dir).ok())
        .filter(|dir| root.starts_with(dir))
        .unwrap_or_else(|| root.to_path_buf());

    let mut paths = BTreeSet::new();
    paths.extend(imported.iter().cloned());
    // Personal files such as CLAUDE.local.md are usually ignored by git, so these directories are read as they are.
    for dir in root.ancestors().take_while(|dir| dir.starts_with(&base)) {
        add_context_of(dir, &mut paths);
    }
    for entry in ignore::WalkBuilder::new(&base)
        .hidden(false)
        .build()
        .flatten()
    {
        if entry.file_type().is_some_and(|t| t.is_file()) {
            if is_named(entry.path(), FILE_NAMES) {
                paths.insert(entry.into_path());
            }
        } else if is_named(entry.path(), DIR_NAMES) {
            add_tree(entry.path(), &mut paths);
        }
    }

    let mut skipped = Vec::new();
    let mut total = 0;
    let mut files = BTreeMap::new();
    for path in paths {
        let Some(relative) = slash_path(&base, &path) else {
            continue;
        };
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        if meta.len() > MAX_FILE_BYTES || total + meta.len() > MAX_TOTAL_BYTES {
            skipped.push(relative);
            continue;
        }
        let Ok(content) = std::fs::read(&path) else {
            skipped.push(relative);
            continue;
        };
        total += meta.len();
        files.insert(relative, (content, is_executable(&meta)));
    }

    let git = repo.as_ref().map(|repo| ContextGit {
        head_ref: repo
            .head_name()
            .ok()
            .flatten()
            .map(|name| name.as_bstr().to_string()),
        origin: crate::git_repo::remote_url(repo, "origin".into()).and_then(public_url),
    });
    let cwd = slash_path(&base, root).unwrap_or_default();
    let fingerprint = fingerprint(&cwd, git.as_ref(), &files, &skipped);
    let files = (known != Some(fingerprint.as_str())).then(|| {
        files
            .into_iter()
            .map(|(path, (content, executable))| ContextFile {
                path,
                content_base64: base64::engine::general_purpose::STANDARD.encode(content),
                executable,
            })
            .collect()
    });
    ContextSnapshot {
        fingerprint,
        base: base.to_string_lossy().into_owned(),
        cwd,
        git,
        files,
        skipped,
    }
}

pub(crate) async fn list_tree(root: PathBuf, hidden: bool) -> WorkspaceResult<ListTreeData> {
    xai_spawn::spawn_blocking(move || walk_tree(&root, hidden, MAX_LISTING_BYTES))
        .await
        .map_err(|e| WorkspaceError::HubError(format!("list_tree failed: {e}")))
}

fn walk_tree(root: &Path, hidden: bool, max_bytes: usize) -> ListTreeData {
    let walk = ignore::WalkBuilder::new(root)
        .hidden(!hidden)
        .ignore(!hidden)
        .git_ignore(!hidden)
        .require_git(false)
        .filter_entry(|entry| entry.file_name() != ".git")
        .sort_by_file_name(|a, b| a.cmp(b))
        .build();
    let mut data = ListTreeData::default();
    let mut bytes = 0;
    for entry in walk.flatten() {
        let Some(kind) = entry.file_type().filter(|t| t.is_file() || t.is_dir()) else {
            continue;
        };
        let Some(mut path) = slash_path(root, entry.path()).filter(|path| !path.is_empty()) else {
            continue;
        };
        if kind.is_dir() {
            path.push('/');
        }
        bytes += path.len();
        if bytes > max_bytes {
            data.truncated = true;
            break;
        }
        data.entries.push(path);
    }
    data
}

fn is_named(path: &Path, names: &[&str]) -> bool {
    path.file_name()
        .is_some_and(|name| names.contains(&name.to_string_lossy().to_lowercase().as_str()))
}

fn add_context_of(dir: &Path, paths: &mut BTreeSet<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if is_named(&path, FILE_NAMES) {
            paths.insert(path);
        } else if is_named(&path, DIR_NAMES) {
            add_tree(&path, paths);
        }
    }
}

fn add_tree(dir: &Path, paths: &mut BTreeSet<PathBuf>) {
    let walk = ignore::WalkBuilder::new(dir)
        .standard_filters(false)
        .filter_entry(|entry| entry.depth() == 0 || !is_named(entry.path(), NOT_CONTEXT))
        .build();
    for entry in walk.flatten() {
        // A link can lead out of the project, so only its own files count.
        if entry.file_type().is_some_and(|t| t.is_file()) {
            paths.insert(entry.into_path());
        }
    }
}

/// `path` relative to `base` with `/` separators. `None` when it is not inside.
fn slash_path(base: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(base).ok()?;
    let parts: Option<Vec<&str>> = relative
        .components()
        .map(|part| match part {
            std::path::Component::Normal(part) => part.to_str(),
            _ => None,
        })
        .collect();
    Some(parts?.join("/"))
}

#[cfg(unix)]
fn is_executable(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    meta.permissions().mode() & 0o111 != 0
}
#[cfg(not(unix))]
fn is_executable(_meta: &std::fs::Metadata) -> bool {
    false
}

/// A remote URL can hold a token. It must not leave this machine.
fn public_url(url: String) -> Option<String> {
    match url::Url::parse(&url) {
        Ok(mut parsed) if parsed.has_host() => {
            if parsed.scheme().starts_with("http") {
                parsed.set_username("").ok()?;
            }
            parsed.set_password(None).ok()?;
            Some(parsed.to_string())
        }
        _ => Some(url),
    }
}

fn fingerprint(
    cwd: &str,
    git: Option<&ContextGit>,
    files: &BTreeMap<String, (Vec<u8>, bool)>,
    skipped: &[String],
) -> String {
    let mut hash = sha2::Sha256::new();
    let mut add = |bytes: &[u8]| {
        hash.update(bytes.len().to_le_bytes());
        hash.update(bytes);
    };
    add(cwd.as_bytes());
    add(serde_json::to_string(&git).unwrap_or_default().as_bytes());
    for (path, (content, executable)) in files {
        add(path.as_bytes());
        add(content);
        add(&[u8::from(*executable)]);
    }
    for path in skipped {
        add(path.as_bytes());
    }
    format!("{:x}", hash.finalize())
}
