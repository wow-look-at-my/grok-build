//! Which clients a leader serves.

use xai_grok_sandbox::leader_share;
use xai_grok_sandbox::peer::Confinement;

/// The error code of a refused registration. A client does not retry after it.
pub(crate) const ADMISSION_REFUSED_CODE: i32 = 4;

const WRONG_KEY: &str =
    "this leader serves one sandbox, and this client did not prove it runs in that sandbox";
const CONFINED_PEER: &str =
    "this leader is not confined, so it does not serve a client that runs in a sandbox";

/// The rule a leader applies before it registers a client.
#[derive(Clone)]
pub(crate) enum Admission {
    /// The leader is not confined. It refuses a client that the kernel reports as confined.
    Unconfined,
    /// The leader of one sandbox. It serves a client that presents that sandbox's key.
    Share { id: String, key: String },
}

impl std::fmt::Debug for Admission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unconfined => f.write_str("Unconfined"),
            Self::Share { id, .. } => f.debug_struct("Share").field("id", id).finish(),
        }
    }
}

impl Admission {
    /// The rule for a leader in this process. Call it after the sandbox startup.
    pub(crate) fn of_this_process() -> Self {
        match leader_share::usable() {
            Some(share) => Self::Share {
                id: share.id().to_owned(),
                key: share.key().to_owned(),
            },
            None => Self::Unconfined,
        }
    }

    /// The sandbox this leader serves, as a client can check it.
    pub(crate) fn share_id(&self) -> Option<&str> {
        match self {
            Self::Unconfined => None,
            Self::Share { id, .. } => Some(id),
        }
    }

    /// `Err` holds the reason for the refused client.
    pub(crate) fn check(
        &self,
        presented_key: Option<&str>,
        peer: Confinement,
    ) -> Result<(), &'static str> {
        match self {
            Self::Share { key, .. } => {
                if presented_key.is_some_and(|presented| leader_share::keys_match(key, presented)) {
                    Ok(())
                } else {
                    Err(WRONG_KEY)
                }
            }
            Self::Unconfined => {
                if peer == Confinement::Confined {
                    Err(CONFINED_PEER)
                } else {
                    Ok(())
                }
            }
        }
    }
}

/// The key a client of a sandbox leader sends before it registers. Its debug form withholds the value.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct AdmissionKey(String);

impl AdmissionKey {
    pub(crate) fn new(key: &str) -> Self {
        Self(key.to_owned())
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    /// The key of this process's sandbox, when it has a shared leader.
    pub(crate) fn of_this_process() -> Option<Self> {
        leader_share::usable().map(|share| Self::new(share.key()))
    }
}

impl std::fmt::Debug for AdmissionKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AdmissionKey(<withheld>)")
    }
}

#[cfg(test)]
#[path = "admission_tests.rs"]
mod tests;
