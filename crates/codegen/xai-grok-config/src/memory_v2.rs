//! The memory-v2 pipeline stage and the raw `[memory_v2]` table.

use serde::{Deserialize, Serialize};

/// The stage a memory-v2 pipeline runs at. Every session runs `Active`. The stores and their
/// tests run a pipeline at the other stages.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum MemoryV2Rollout {
    /// Disable every v2 read, capture, Dream, and write path.
    Off,
    /// Persist extracted observations without exposing them in manifests or Dream.
    RecordOnly,
    /// Evaluate capture and Dream plans without committing curated topic changes.
    Shadow,
    /// Enable the complete v2 pipeline.
    #[default]
    Active,
}

impl MemoryV2Rollout {
    /// xai-codegen-lint: allow(manual_strum)
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::RecordOnly => "record_only",
            Self::Shadow => "shadow",
            Self::Active => "active",
        }
    }

    pub fn allows_capture(self) -> bool {
        self != Self::Off
    }

    pub fn exposes_memory(self) -> bool {
        self == Self::Active
    }

    pub fn commits_topics(self) -> bool {
        self == Self::Active
    }
}

/// Raw top-level `[memory_v2]` table. Memory has no switch, so it holds one display key.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct MemoryV2Settings {
    /// Emit capture lifecycle notifications to the user interface. Intended
    /// only for debugging; telemetry and tracing are always recorded.
    pub capture_status_enabled: Option<bool>,
}
