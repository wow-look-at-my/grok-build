//! The local copy of a remote project's context files.

use std::path::{Component, Path, PathBuf};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::Digest as _;
use xai_grok_workspace_types::rpc::context::{ContextFile, ContextGit, ContextSnapshot};

const STATE_FILE: &str = "mirror.json";
pub(super) const MIRRORS_DIR: &str = "remote-workspaces";

/// `<home>/<host>-<hash>/tree` holds the files, and `mirror.json` next to it lists them.
#[derive(Debug, Clone)]
pub struct Mirror {
    dir: PathBuf,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    fingerprint: String,
    files: Vec<String>,
}

impl Mirror {
    /// The mirror of the workspace that `url` serves. The path depends on the URL alone, so sessions find it again.
    pub fn for_url(home: &Path, url: &url::Url) -> Self {
        let mut address = url.clone();
        address.set_query(None);
        address.set_fragment(None);
        let hash = format!("{:x}", sha2::Sha256::digest(address.as_str()));
        let host: String = address
            .host_str()
            .unwrap_or("workspace")
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '.' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        let short = hash.get(..12).unwrap_or(&hash);
        Self {
            dir: home.join(MIRRORS_DIR).join(format!("{host}-{short}")),
        }
    }

    /// The directory that stands for the snapshot's `base`.
    pub fn tree(&self) -> PathBuf {
        self.dir.join("tree")
    }

    /// The directory that stands for the remote workspace root.
    pub fn cwd(&self, snapshot: &ContextSnapshot) -> std::io::Result<PathBuf> {
        Ok(match snapshot.cwd.as_str() {
            "" => self.tree(),
            cwd => self.tree().join(safe_path(cwd)?),
        })
    }

    pub fn fingerprint(&self) -> Option<String> {
        let state = self.state();
        (!state.fingerprint.is_empty()).then_some(state.fingerprint)
    }

    fn state(&self) -> State {
        std::fs::read(self.dir.join(STATE_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Make the mirror equal to `snapshot`. Returns whether something changed.
    pub fn apply(&self, snapshot: &ContextSnapshot) -> std::io::Result<bool> {
        let cwd = self.cwd(snapshot)?;
        std::fs::create_dir_all(&cwd)?;
        let Some(files) = &snapshot.files else {
            return Ok(false);
        };
        let decoded = files
            .iter()
            .map(decode)
            .collect::<std::io::Result<Vec<_>>>()?;
        let tree = self.tree();
        for old in self.state().files {
            if !files.iter().any(|file| file.path == old)
                && let Ok(path) = safe_path(&old)
            {
                remove_file_and_empty_parents(&tree, &path);
            }
        }
        for (path, content, executable) in &decoded {
            write_file(&tree.join(path), content, *executable)?;
        }
        write_git_stub(&tree, snapshot.git.as_ref())?;
        let state = State {
            fingerprint: snapshot.fingerprint.clone(),
            files: files.iter().map(|file| file.path.clone()).collect(),
        };
        // Written last: a mirror that is half written keeps its old fingerprint and is written again.
        write_file(
            &self.dir.join(STATE_FILE),
            &serde_json::to_vec(&state)?,
            false,
        )?;
        std::fs::create_dir_all(cwd)?;
        Ok(true)
    }
}

fn invalid(message: String) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, message)
}

/// The server names these paths, so each must stay inside the tree and outside the `.git` stub.
fn safe_path(path: &str) -> std::io::Result<PathBuf> {
    let parsed = PathBuf::from_iter(path.split('/'));
    let inside = path.split('/').all(|part| !part.is_empty())
        && parsed.components().all(|part| match part {
            Component::Normal(name) => {
                !name.eq_ignore_ascii_case(".git") && !name.to_string_lossy().contains(['\\', ':'])
            }
            _ => false,
        });
    inside
        .then_some(parsed)
        .ok_or_else(|| invalid(format!("the workspace sent an unsafe path: {path:?}")))
}

fn decode(file: &ContextFile) -> std::io::Result<(PathBuf, Vec<u8>, bool)> {
    let content = base64::engine::general_purpose::STANDARD
        .decode(&file.content_base64)
        .map_err(|e| invalid(format!("{}: {e}", file.path)))?;
    Ok((safe_path(&file.path)?, content, file.executable))
}

fn write_file(path: &Path, content: &[u8], executable: bool) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or(path);
    std::fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    std::io::Write::write_all(&mut file, content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = if executable { 0o700 } else { 0o600 };
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = executable;
    file.persist(path)?;
    Ok(())
}

fn remove_file_and_empty_parents(tree: &Path, path: &Path) {
    let _ = std::fs::remove_file(tree.join(path));
    for parent in path
        .ancestors()
        .skip(1)
        .filter(|p| !p.as_os_str().is_empty())
    {
        if std::fs::remove_dir(tree.join(parent)).is_err() {
            return;
        }
    }
}

/// Enough for discovery: no objects, no index. Memory, the branch in the
/// status bar and `gh` read it.
fn write_git_stub(tree: &Path, git: Option<&ContextGit>) -> std::io::Result<()> {
    let dir = tree.join(".git");
    let Some(git) = git else {
        return match std::fs::remove_dir_all(&dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    };
    std::fs::create_dir_all(dir.join("objects"))?;
    std::fs::create_dir_all(dir.join("refs").join("heads"))?;
    let head = git
        .head_ref
        .as_deref()
        .filter(|name| name.starts_with("refs/") && !name.contains(char::is_control))
        .unwrap_or("refs/heads/detached");
    write_file(
        &dir.join("HEAD"),
        format!("ref: {head}\n").as_bytes(),
        false,
    )?;
    let mut config = String::from("[core]\n\trepositoryformatversion = 0\n\tbare = false\n");
    if let Some(origin) = git.origin.as_deref().filter(|url| is_plain_remote(url)) {
        config.push_str(&format!(
            "[remote \"origin\"]\n\turl = \"{origin}\"\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n"
        ));
    }
    write_file(&dir.join("config"), config.as_bytes(), false)
}

/// Git runs a command for some remote forms, such as `ext::`. The server must not plant one.
fn is_plain_remote(url: &str) -> bool {
    let known = ["https://", "http://", "ssh://", "git://"]
        .iter()
        .any(|scheme| url.starts_with(scheme));
    let scp_like = !url.starts_with('-')
        && !url.contains("::")
        && url
            .split_once(':')
            .is_some_and(|(host, _)| host.contains('@') && !host.contains('/'));
    (known || scp_like) && !url.contains(['"', '\\']) && !url.contains(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(files: &[(&str, &str)]) -> ContextSnapshot {
        ContextSnapshot {
            fingerprint: format!("{files:?}"),
            base: "/srv/app".to_owned(),
            cwd: String::new(),
            git: None,
            files: Some(
                files
                    .iter()
                    .map(|(path, content)| ContextFile {
                        path: (*path).to_owned(),
                        content_base64: base64::engine::general_purpose::STANDARD.encode(content),
                        executable: false,
                    })
                    .collect(),
            ),
            skipped: Vec::new(),
        }
    }

    fn mirror(home: &Path) -> Mirror {
        Mirror::for_url(home, &"wss://box.example/v1/tools".parse().unwrap())
    }

    #[test]
    fn a_new_snapshot_replaces_the_old_files() {
        let home = tempfile::tempdir().unwrap();
        let mirror = mirror(home.path());
        let first = snapshot(&[("AGENTS.md", "one"), (".grok/skills/a/SKILL.md", "a")]);
        assert!(mirror.apply(&first).unwrap());
        assert_eq!(mirror.fingerprint().as_deref(), Some(&*first.fingerprint));

        mirror.apply(&snapshot(&[("AGENTS.md", "two")])).unwrap();
        let tree = mirror.tree();
        assert_eq!(
            std::fs::read_to_string(tree.join("AGENTS.md")).unwrap(),
            "two"
        );
        assert!(
            !tree.join(".grok").exists(),
            "the empty folder stays behind"
        );

        let mut unchanged = snapshot(&[]);
        unchanged.files = None;
        assert!(!mirror.apply(&unchanged).unwrap());
        assert!(tree.join("AGENTS.md").exists());
    }

    #[test]
    fn a_path_that_leaves_the_tree_is_refused() {
        let home = tempfile::tempdir().unwrap();
        for path in [
            "../outside",
            "/etc/passwd",
            "a/../../b",
            ".git/hooks/post-checkout",
            "sub/.GIT/config",
            "",
        ] {
            let error = mirror(home.path()).apply(&snapshot(&[(path, "x")]));
            assert!(error.is_err(), "{path:?} was accepted");
        }
        assert!(!home.path().join("outside").exists());
    }

    #[test]
    fn the_git_stub_names_the_repository_and_the_branch() {
        let home = tempfile::tempdir().unwrap();
        let mirror = mirror(home.path());
        let mut with_git = snapshot(&[]);
        with_git.git = Some(ContextGit {
            head_ref: Some("refs/heads/topic/x".to_owned()),
            origin: Some("git@github.com:acme/app.git".to_owned()),
        });
        mirror.apply(&with_git).unwrap();
        let repo = crate::git_repo::discover(&mirror.tree()).unwrap();
        assert_eq!(
            repo.head_name().unwrap().unwrap().as_bstr().to_string(),
            "refs/heads/topic/x"
        );
        assert_eq!(
            repo.config_snapshot()
                .string("remote.origin.url")
                .unwrap()
                .to_string(),
            "git@github.com:acme/app.git"
        );
    }

    #[test]
    fn a_remote_that_runs_a_command_is_refused() {
        for bad in [
            "ext::sh -c touch% /tmp/x",
            "-oProxyCommand=x@y:z",
            "https://x/\"\n[core]\n\tsshCommand = x",
        ] {
            assert!(!is_plain_remote(bad), "{bad}");
        }
        assert!(is_plain_remote("https://github.com/acme/app"));
    }
}
