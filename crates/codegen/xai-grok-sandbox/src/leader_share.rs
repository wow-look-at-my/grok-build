//! One shared leader for each confinement.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use sha2::{Digest, Sha256};

use crate::ProfileName;
use crate::paths::grok_home;

/// Carries the key into the image a bwrap re-exec produces, and into the leader a confined client starts.
pub const KEY_ENV: &str = "__GROK_SANDBOX_LEADER_KEY";
/// Set on the leader a confined client starts. That leader inherits its confinement from the client.
pub const INHERITED_ENV: &str = "__GROK_SANDBOX_INHERITED";

const KEY_BYTES: usize = 32;
const ID_HEX_CHARS: usize = 16;

static SHARE: OnceLock<LeaderShare> = OnceLock::new();
static USABLE: OnceLock<bool> = OnceLock::new();

/// The leader that sessions with this process's confinement share.
pub struct LeaderShare {
    id: String,
    key: String,
}

impl std::fmt::Debug for LeaderShare {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LeaderShare")
            .field("id", &self.id)
            .field("key", &"<withheld>")
            .finish()
    }
}

impl LeaderShare {
    /// Names the profile and folder. It is not a secret.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The secret a client presents to the leader.
    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn dir(&self) -> PathBuf {
        leaders_root().join(&self.id)
    }

    pub fn socket_path(&self) -> PathBuf {
        self.dir().join("leader.sock")
    }

    pub fn log_path(&self) -> PathBuf {
        self.dir().join("leader.log")
    }

    /// Whether `presented` is this share's key.
    pub fn admits(&self, presented: Option<&str>) -> bool {
        presented.is_some_and(|presented| keys_match(&self.key, presented))
    }
}

/// Whether keys are equal. The comparison takes the same time for every wrong key of the right length.
pub fn keys_match(ours: &str, presented: &str) -> bool {
    let (ours, theirs) = (ours.as_bytes(), presented.as_bytes());
    if ours.len() != theirs.len() {
        return false;
    }
    ours.iter()
        .zip(theirs)
        .fold(0u8, |diff, (a, b)| diff | (a ^ b))
        == 0
}

/// Holds the key files. Every profile denies it, so only an unconfined process reads a key.
pub fn auth_dir() -> PathBuf {
    grok_home().join("leader-auth")
}

/// Holds one directory for each confined leader: its socket, lock and log.
pub fn leaders_root() -> PathBuf {
    grok_home().join("sandbox-leaders")
}

/// The sockets of unconfined leaders. A confined process must not reach one, because that leader runs commands outside the confinement.
pub(crate) fn unconfined_leader_sockets() -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(grok_home()) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("leader") && name.ends_with(".sock"))
        })
        .collect()
}

/// The share id for a profile on a folder. A custom profile's own settings are part of it, so a changed profile gets a new leader.
pub fn share_id(profile: &ProfileName, workspace: &Path) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"grok-sandbox-leader-v1\0");
    hasher.update(profile.to_string().as_bytes());
    hasher.update(b"\0");
    hasher.update(workspace.as_os_str().as_encoded_bytes());
    hasher.update(b"\0");
    if let ProfileName::Custom(name) = profile {
        let config = crate::profiles::load_sandbox_config(workspace);
        if let Some(custom) = config.profiles.get(name)
            && let Ok(json) = serde_json::to_string(custom)
        {
            hasher.update(json.as_bytes());
        }
    }
    let digest = hasher.finalize();
    let mut id = String::with_capacity(ID_HEX_CHARS);
    for byte in digest.iter().take(ID_HEX_CHARS / 2) {
        id.push_str(&format!("{byte:02x}"));
    }
    id
}

/// Loads this confinement's key. Call it before the confinement is installed, and again in each image an exec produces.
///
/// A failure leaves no share, and the session then keeps its own agent.
pub fn prepare(profile: &ProfileName, workspace: &Path) {
    if SHARE.get().is_some() || matches!(profile, ProfileName::Off | ProfileName::Pathbox) {
        return;
    }
    let id = share_id(profile, workspace);
    let key = match std::env::var(KEY_ENV) {
        Ok(key) if !key.is_empty() => key,
        _ => match load_or_create_key(&auth_dir(), &id) {
            Ok(key) => key,
            Err(error) => {
                tracing::debug!(%error, "no shared leader for this sandbox: its key could not be read");
                return;
            }
        },
    };
    if let Err(error) = create_private_dir(&leaders_root().join(&id)) {
        tracing::debug!(%error, "no shared leader for this sandbox: its directory could not be made");
        return;
    }
    let _ = SHARE.set(LeaderShare { id, key });
}

/// The share this process loaded, usable or not.
pub fn loaded() -> Option<&'static LeaderShare> {
    SHARE.get()
}

/// The share, when this process is confined and its confinement hides the key from every other confinement.
///
/// Call it after the confinement is installed. The first answer stands for the life of the process.
pub fn usable() -> Option<&'static LeaderShare> {
    let share = SHARE.get()?;
    let usable = *USABLE.get_or_init(|| {
        let hidden = std::fs::read(key_path(&auth_dir(), &share.id)).is_err();
        crate::is_active() && hidden
    });
    usable.then_some(share)
}

fn key_path(auth_dir: &Path, id: &str) -> PathBuf {
    auth_dir.join(id)
}

fn load_or_create_key(auth_dir: &Path, id: &str) -> std::io::Result<String> {
    create_private_dir(auth_dir)?;
    let path = key_path(auth_dir, id);
    if let Some(key) = read_key(&path)? {
        return Ok(key);
    }
    let key = random_key()?;
    let staged = auth_dir.join(format!(".{id}.{}", std::process::id()));
    write_private_file(&staged, key.as_bytes())?;
    // A hard link fails when the name exists, so first clients agree on one key.
    let linked = std::fs::hard_link(&staged, &path);
    let _ = std::fs::remove_file(&staged);
    match linked {
        Ok(()) => Ok(key),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => read_key(&path)?
            .ok_or_else(|| std::io::Error::other("the sandbox leader key file is empty")),
        Err(error) => Err(error),
    }
}

fn read_key(path: &Path) -> std::io::Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let key = text.trim();
            Ok((key.len() == KEY_BYTES * 2).then(|| key.to_owned()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn random_key() -> std::io::Result<String> {
    let mut bytes = [0u8; KEY_BYTES];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

fn write_private_file(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(contents)?;
    file.sync_all()
}

#[cfg(test)]
#[path = "leader_share_tests.rs"]
mod tests;
