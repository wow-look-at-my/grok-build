#![allow(clippy::cast_lossless)] // Hits predate the gate
// lib.rs holds the lib code.
#![allow(clippy::cast_possible_truncation)] // Hits predate the gate
#![allow(clippy::cast_possible_wrap)] // Hits predate the gate
#![allow(clippy::cast_precision_loss)] // Hits predate the gate
#![allow(clippy::cast_sign_loss)] // Hits predate the gate
#![allow(clippy::unwrap_used)] // Hits predate the gate
//! Cross-session memory for Grok.
//!
//! Two isolated pipelines. They do not share files, search, flush, or Dream.
//! See the crate `AGENTS.md` before changing either path.
//!
//! - **Legacy:** markdown under `~/.grok/memory/` (tree below).
//! - **v2:** `~/.grok/memory-v2/` topics, observation inbox, and generated
//!   `MEMORY.md`. See `v2.rs`. v2 never reads or writes the legacy tree.
//!
//! ## Legacy data layout
//!
//! ```text
//! ~/.grok/memory/
//!   ├── MEMORY.md                         # Global curated knowledge
//!   └── {workspace_hash}/                 # Per-workspace (blake3(cwd)[..16])
//!       ├── MEMORY.md                     # Project-level curated knowledge
//!       └── sessions/
//!           └── YYYY-MM-DD-{slug}-{sid8}.md  # Session logs
//! ```
//!
//! ## Availability
//!
//! Memory is always on. `MemoryConfig::resolve_settings` resolves how it runs.
//! The host does not initialize this crate for a session that has no storage.

#![allow(clippy::string_slice)]
#![deny(clippy::indexing_slicing)]

pub mod archive;
pub mod backend;
pub mod chunker;
pub mod dream;
pub mod dream_lock;
pub mod embedding;
pub mod flush;
pub mod index;
pub mod mmr;
pub mod observation;
pub mod query_expansion;
pub mod schema;
pub mod search;
pub mod storage;
mod storage_v2;
pub mod text_utils;
pub mod v2;
mod v2_access;
pub mod v2_capture;
pub mod v2_carryover;
mod v2_clock;
pub mod v2_consolidation;
mod v2_maintenance;
pub mod v2_recall;
mod v2_recall_backend;
mod v2_topic_reads;
pub mod watcher;

pub use backend::{
    EndpointScopedCredentials, MemoryBackendImpl, MemoryBackendParams, ReloadedEmbeddingModel,
};
pub use index::{MemoryIndex, init_sqlite_vec};
pub use observation::*;
pub use storage::{MemoryScope, MemoryStorage, SHARED_WORKSPACE_DIR, SaveRememberNoteError};
pub use v2::{
    MAX_MANUAL_OBSERVATION_BYTES, V2Manifest, V2ManifestBudget, V2ManifestSource, V2MemoryScope,
    V2StorageError, collect_scope_manifest_source, ensure_scope_initialized,
    ensure_scope_initialized_with_journal_mode, persist_scope_manifest, regenerate_scope_manifest,
    render_manifest_from_source, render_scope_manifest, set_configured_manifest_budget,
};
pub use v2_access::{V2AccessError, V2MemoryAccessPolicy, V2PathClass};
pub use v2_capture::{
    CaptureCursors, CaptureJob, CaptureLease, CaptureOutcomeDraft, CaptureRange, CaptureWorkState,
    ClaimRequest, CommitResult, MAX_ALIASES, MAX_BODY_BYTES, MAX_KEYWORDS, MAX_OBSERVATIONS,
    MAX_STATEMENT_BYTES, MAX_TERM_BYTES, MAX_TOPIC_BYTES, ObservationDraft, ObservationType,
    V2CaptureError, V2CaptureStore,
};
pub use v2_carryover::{
    V2CarryoverError, V2CarryoverOutcome, V2CarryoverReport, carry_over_legacy_memory,
    default_legacy_memory_root, legacy_memory_file,
};
pub use v2_clock::{SharedV2Clock, SystemV2Clock, V2Clock, system_v2_clock};
#[cfg(test)]
pub use v2_consolidation::TopicOperation;
#[cfg(any(test, feature = "test-support"))]
pub use v2_consolidation::import_scope_rows;
pub use v2_consolidation::{
    ClaimedObservation, ConsolidationInput, ConsolidationLease, ConsolidationResult,
    ConsolidationStatus, DreamClaimRequest, DreamEligibility, DreamEligibilityConfig,
    DreamTriggerDisposition, FactInput, FactOperation, FactView, ScopeRowCounts, SectionView,
    TopicOutline, TopicView, V2ConsolidationError, V2ConsolidationStore, export_all_scope_rows,
    export_scope_rows, import_all_scope_rows, sync_all_scope_rows, sync_scope_rows,
};
pub use v2_consolidation::{
    ExportOptions, FactEditOutcome, FactStamp, ImportOptions, ImportedScope, ListedFact,
    ListedSection, ListedTopic, NewFact, SyncSidecar, TOMBSTONES_FILE, Tombstone, add_fact,
    export_scopes, import_scopes, list_facts, replace_fact, restore_fact, retire_fact_by_id,
    scope_names, statement_key_hash, stored_scopes,
};
pub use v2_maintenance::{
    DreamLeaseState, ForgetReason, ForgetRequest, ForgetResult, GcResult, MAX_FORGET_FILE_BYTES,
    RetentionPolicy, V2MaintenanceError, V2MaintenanceStore, V2ScopeStatus,
};
pub use v2_recall::{
    V2LoadedText, V2Recall, V2RecallConfig, V2RecallError, V2RecallHit, V2RecallKind, V2RecallMode,
    V2RecallOutcome, V2RecallQuery,
};
pub use v2_recall_backend::{V2RecallBackend, missing_paths, missing_paths_note};

pub(crate) const MEMORY_LOG_TARGET: &str = "xai_memory";

/// Embed all chunks that don't have embeddings yet.
/// Call after reindex, flush writes, or session-end writes.
pub async fn embed_missing_chunks(
    index: &MemoryIndex,
    provider: &dyn embedding::EmbeddingProvider,
) -> usize {
    let chunks = match index.chunks_without_embeddings() {
        Ok(c) if c.is_empty() => return 0,
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(
                target: MEMORY_LOG_TARGET,
                error = %e,
                "failed to query chunks without embeddings"
            );
            return 0;
        }
    };

    let total = chunks.len();
    let mut embedded = 0;

    // 32 is the provider's typical max batch size
    for batch in chunks.chunks(32) {
        let texts: Vec<&str> = batch.iter().map(|(_, text)| text.as_str()).collect();
        match provider.embed_batch(&texts).await {
            Ok(embeddings) => {
                for ((chunk_id, _), embedding) in batch.iter().zip(embeddings.iter()) {
                    if let Err(e) = index.upsert_embedding(chunk_id, embedding) {
                        tracing::warn!(
                            target: MEMORY_LOG_TARGET,
                            chunk_id,
                            error = %e,
                            "failed to upsert embedding"
                        );
                    } else {
                        embedded += 1;
                    }
                }
            }
            Err(e) => {
                tracing::warn!(
                    target: MEMORY_LOG_TARGET,
                    error = %e,
                    batch_size = texts.len(),
                    "embedding batch failed, skipping"
                );
            }
        }
    }

    if embedded > 0 {
        tracing::info!(
            target: MEMORY_LOG_TARGET,
            embedded,
            total,
            "embedded missing chunks"
        );
    }
    embedded
}
