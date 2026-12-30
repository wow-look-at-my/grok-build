//! Memory system shim.
//!
//! The memory "core engine" now lives in the standalone `xai-grok-memory` crate.
//! This module re-exports that crate's public API under the historical `crate::session::memory::*` paths.
//!
//! Only `hooks` stays here: it is session glue (depends on `crate::sampling` and `crate::session::helpers::session_compact`).

pub(crate) mod capture_transcript;
pub mod hooks;
pub(crate) mod v2_capture;

pub use xai_grok_memory::{
    EndpointScopedCredentials, ExportOptions, FactEditOutcome, ImportOptions, ImportedScope,
    ListedTopic, MemoryBackendImpl, MemoryBackendParams, MemoryIndex, MemoryScope,
    MemorySearchSource, MemoryStorage, NewFact, ScopeRowCounts, V2ManifestBudget,
    V2MemoryAccessPolicy, V2MemoryScope, add_fact, archive, backend, chunker, dream, dream_lock,
    embed_missing_chunks, embedding, export_all_scope_rows, export_scopes, import_all_scope_rows,
    import_scopes, index, init_sqlite_vec, list_facts, mmr, noop_memory_observation_sink,
    query_expansion, regenerate_scope_manifest, replace_fact, restore_fact, retire_fact_by_id,
    schema, scope_names, search, storage, stored_scopes, sync_all_scope_rows, text_utils, v2,
    watcher,
};
