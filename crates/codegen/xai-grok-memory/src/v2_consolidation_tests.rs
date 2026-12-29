use std::error::Error as _;
use std::time::Duration;

use super::*;
use crate::{
    CaptureOutcomeDraft, CaptureRange, ClaimRequest, ObservationDraft, ObservationType,
    V2CaptureStore, ensure_scope_initialized,
};
use tempfile::TempDir;
use xai_sqlite_journal::JournalMode;

struct Fixture {
    _temp: TempDir,
    global: PathBuf,
    workspace: PathBuf,
    capture: V2CaptureStore,
    dream: V2ConsolidationStore,
}

impl Fixture {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("memory-v2");
        let global = root.join("global");
        let workspace = root.join("workspaces/ws");
        std::fs::create_dir_all(root.join("workspaces")).unwrap();
        ensure_scope_initialized(&root, &global, V2MemoryScope::Global).unwrap();
        ensure_scope_initialized(&root, &workspace, V2MemoryScope::Workspace).unwrap();
        let capture = V2CaptureStore::open(&workspace, V2MemoryScope::Workspace).unwrap();
        let dream =
            V2ConsolidationStore::open(&workspace, V2MemoryScope::Workspace, &global, &workspace)
                .unwrap();
        Self {
            _temp: temp,
            global,
            workspace,
            capture,
            dream,
        }
    }

    fn add_observation(&self, session: &str, turn: u32, statement: &str, now: i64) -> PathBuf {
        self.add_observation_with_visibility(session, turn, statement, now, true)
    }

    fn add_observation_with_visibility(
        &self,
        session: &str,
        turn: u32,
        statement: &str,
        now: i64,
        is_exposed: bool,
    ) -> PathBuf {
        self.capture
            .enqueue_with_visibility(
                session,
                CaptureRange::try_new(turn, turn).unwrap(),
                is_exposed,
            )
            .unwrap();
        let lease = self
            .capture
            .claim(&ClaimRequest {
                owner: format!("capture-{session}-{turn}"),
                now,
                duration: Duration::from_secs(60),
            })
            .unwrap()
            .unwrap();
        self.capture
            .commit(
                &lease,
                &CaptureOutcomeDraft::Observations(vec![ObservationDraft {
                    observation_type: ObservationType::Project,
                    topic_hint: Some("dream".to_owned()),
                    statement: statement.to_owned(),
                    keywords: vec!["durable".to_owned()],
                    aliases: Vec::new(),
                    extraction_model: "fake".to_owned(),
                    prompt_version: "test".to_owned(),
                    created_at: now,
                    body: None,
                }]),
                now + 1,
            )
            .unwrap()
            .files
            .first()
            .expect("committed observation file")
            .clone()
    }

    fn claim(&self, owner: &str, now: i64, duration: u64) -> ConsolidationLease {
        self.dream
            .claim(&DreamClaimRequest {
                owner: owner.to_owned(),
                now,
                duration: Duration::from_secs(duration),
            })
            .unwrap()
            .unwrap()
    }
}

#[test]
fn fixed_snapshot_excludes_arrivals_and_capture_remains_concurrent() {
    let fixture = Fixture::new();
    let first = fixture.add_observation("one", 1, "First durable fact", 10);
    let lease = fixture.claim("dream-a", 20, 60);
    let second = fixture.add_observation("two", 2, "Arrived during Dream", 21);
    assert_eq!(
        lease
            .observations
            .iter()
            .map(|item| item.relative_path.clone())
            .collect::<Vec<_>>(),
        vec![first.clone()]
    );
    fixture
        .dream
        .commit(
            &lease,
            &[TopicOperation::Create {
                path: PathBuf::from("topics/first.md"),
                content: "# First\n\nFirst durable fact.".to_owned(),
                evidence: vec![first.clone()],
            }],
            22,
        )
        .unwrap();
    assert!(!fixture.workspace.join(first).exists());
    assert!(fixture.workspace.join(&second).exists());
    let next = fixture.claim("dream-b", 23, 60);
    assert_eq!(
        next.observations.first().map(|o| &o.relative_path),
        Some(&second)
    );
}

#[test]
fn independent_handles_are_exclusive_and_generation_fences_stale_workers() {
    let fixture = Fixture::new();
    let evidence = fixture.add_observation("one", 1, "Lock fact", 10);
    let old = fixture.claim("old", 20, 5);
    let other = V2ConsolidationStore::open(
        &fixture.workspace,
        V2MemoryScope::Workspace,
        &fixture.global,
        &fixture.workspace,
    )
    .unwrap();
    assert!(matches!(
        other.claim(&DreamClaimRequest {
            owner: "blocked".to_owned(),
            now: 21,
            duration: Duration::from_secs(5),
        }),
        Err(V2ConsolidationError::Busy)
    ));
    let replacement = other
        .claim(&DreamClaimRequest {
            owner: "replacement".to_owned(),
            now: 25,
            duration: Duration::from_secs(30),
        })
        .unwrap()
        .unwrap();
    assert!(replacement.generation > old.generation);
    assert!(matches!(
        fixture.dream.commit(
            &old,
            &[TopicOperation::Create {
                path: PathBuf::from("topics/stale.md"),
                content: "# Stale".to_owned(),
                evidence: vec![evidence],
            }],
            25,
        ),
        Err(V2ConsolidationError::StaleLease)
    ));
}

#[test]
fn create_update_rename_merge_split_and_delete_are_evidence_backed() {
    let fixture = Fixture::new();
    let evidence = fixture.add_observation("one", 1, "Topic evidence", 10);
    let lease = fixture.claim("dream", 20, 60);
    fixture
        .dream
        .commit(
            &lease,
            &[TopicOperation::Create {
                path: PathBuf::from("topics/a.md"),
                content: "# A\n\nFact A.".to_owned(),
                evidence: vec![evidence.clone()],
            }],
            21,
        )
        .unwrap();
    let a = std::fs::read_to_string(fixture.workspace.join("topics/a.md")).unwrap();
    assert_eq!(a, "# A\n\nFact A.");

    let evidence = fixture.add_observation("two", 2, "More evidence", 30);
    let lease = fixture.claim("dream", 40, 60);
    fixture
        .dream
        .commit(
            &lease,
            &[TopicOperation::Update {
                path: PathBuf::from("topics/a.md"),
                content: "# A\n\nUpdated A.".to_owned(),
                evidence: vec![evidence],
            }],
            41,
        )
        .unwrap();

    let evidence = fixture.add_observation("three", 3, "Structural evidence", 50);
    let lease = fixture.claim("dream", 60, 60);
    fixture
        .dream
        .commit(
            &lease,
            &[TopicOperation::Split {
                source: PathBuf::from("topics/a.md"),
                destinations: vec![
                    (PathBuf::from("topics/b.md"), "# B\n\nB.".to_owned()),
                    (PathBuf::from("topics/c.md"), "# C\n\nC.".to_owned()),
                ],
                evidence: vec![evidence],
            }],
            61,
        )
        .unwrap();
    assert!(!fixture.workspace.join("topics/a.md").exists());

    let evidence = fixture.add_observation("four", 4, "Merge evidence", 70);
    let lease = fixture.claim("dream", 80, 60);
    fixture
        .dream
        .commit(
            &lease,
            &[TopicOperation::Merge {
                sources: vec![PathBuf::from("topics/b.md"), PathBuf::from("topics/c.md")],
                destination: PathBuf::from("topics/d.md"),
                content: "# D\n\nMerged.".to_owned(),
                evidence: vec![evidence],
            }],
            81,
        )
        .unwrap();

    let evidence = fixture.add_observation("five", 5, "Rename evidence", 90);
    let lease = fixture.claim("dream", 100, 60);
    fixture
        .dream
        .commit(
            &lease,
            &[TopicOperation::Rename {
                from: PathBuf::from("topics/d.md"),
                to: PathBuf::from("topics/e.md"),
                content: "# E\n\nRenamed.".to_owned(),
                evidence: vec![evidence],
            }],
            101,
        )
        .unwrap();

    let evidence = fixture.add_observation("six", 6, "Delete evidence", 110);
    let lease = fixture.claim("dream", 120, 60);
    fixture
        .dream
        .commit(
            &lease,
            &[TopicOperation::Delete {
                path: PathBuf::from("topics/e.md"),
                evidence: vec![evidence],
            }],
            121,
        )
        .unwrap();
    assert!(!fixture.workspace.join("topics/e.md").exists());
}

#[test]
fn restricted_surface_rejects_protected_arbitrary_and_unclaimed_paths() {
    let fixture = Fixture::new();
    let evidence = fixture.add_observation("one", 1, "Safe evidence", 10);
    let lease = fixture.claim("dream", 20, 60);
    for path in [
        PathBuf::from("MEMORY.md"),
        PathBuf::from("../escape.md"),
        PathBuf::from("archive/nope.md"),
        PathBuf::from("topics/no-extension"),
    ] {
        assert!(matches!(
            fixture.dream.commit(
                &lease,
                &[TopicOperation::Create {
                    path,
                    content: "# Unsafe".to_owned(),
                    evidence: vec![evidence.clone()],
                }],
                21,
            ),
            Err(V2ConsolidationError::Invalid(_)) | Err(V2ConsolidationError::Access(_))
        ));
    }
    assert!(matches!(
        fixture.dream.commit(
            &lease,
            &[TopicOperation::Create {
                path: PathBuf::from("topics/safe.md"),
                content: "# Safe".to_owned(),
                evidence: vec![PathBuf::from("observations/_inbox/unclaimed.md")],
            }],
            21,
        ),
        Err(V2ConsolidationError::Invalid(_))
    ));
}

#[test]
fn failure_archives_nothing_retry_is_idempotent_and_outputs_converge() {
    let fixture = Fixture::new();
    let observation = fixture.add_observation("one", 1, "Quasar index token", 10);
    let failed = fixture.claim("failed", 20, 60);
    fixture
        .dream
        .fail_retryable(&failed, 21, "fake planner failed")
        .unwrap();
    assert!(fixture.workspace.join(&observation).exists());
    assert_eq!(
        std::fs::read_dir(fixture.workspace.join("archive"))
            .unwrap()
            .count(),
        0
    );

    let lease = fixture.claim("retry", 22, 60);
    let operations = [TopicOperation::Create {
        path: PathBuf::from("topics/quasar.md"),
        content: "# Quasar\n\nQuasar index token.".to_owned(),
        evidence: vec![observation],
    }];
    let first = fixture.dream.commit(&lease, &operations, 23).unwrap();
    let retry = fixture.dream.commit(&lease, &operations, 24).unwrap();
    assert_eq!(first.status, ConsolidationStatus::Committed);
    assert_eq!(retry.status, ConsolidationStatus::Reconciled);
    let archive_count = std::fs::read_dir(
        fixture
            .workspace
            .join("archive")
            .join(first.operation_id.unwrap()),
    )
    .unwrap()
    .count();
    assert_eq!(archive_count, 1);
    let manifest = std::fs::read_to_string(fixture.workspace.join("MEMORY.md")).unwrap();
    assert!(manifest.contains("topics/quasar.md"));
    assert!(!manifest.contains("Pending observations"));
    let storage = MemoryStorage::new_flat(&fixture.workspace, &fixture.workspace);
    let index = MemoryIndex::open_or_create(
        &fixture.workspace.join("index.sqlite"),
        storage,
        xai_grok_config_types::MemoryIndexConfig::default(),
        1,
    )
    .unwrap();
    assert!(!index.search_fts("quasar", 10).unwrap().is_empty());
    fixture.capture.reconcile().unwrap();
}

#[test]
fn repeated_failed_claims_do_not_duplicate_pending_observations() {
    let fixture = Fixture::new();
    let p = fixture.add_observation("one", 1, "Pending P", 10);
    let first = fixture.claim("dream", 20, 60);
    fixture
        .dream
        .fail_retryable(&first, 21, "planner failed")
        .unwrap();
    let q = fixture.add_observation("two", 2, "Pending Q", 22);
    let second = fixture.claim("dream", 23, 60);
    assert_ne!(second.operation_id, first.operation_id);
    fixture
        .dream
        .fail_retryable(&second, 24, "planner failed again")
        .unwrap();

    // P now has claim rows in two failed operations; it must be listed once.
    let third = fixture
        .dream
        .claim(&DreamClaimRequest {
            owner: "dream".to_owned(),
            now: 25,
            duration: Duration::from_secs(60),
        })
        .unwrap()
        .expect("observations pending after failed claims remain claimable");
    let mut expected = vec![p, q];
    expected.sort();
    assert_eq!(
        third
            .observations
            .iter()
            .map(|item| item.relative_path.clone())
            .collect::<Vec<_>>(),
        expected
    );
}

#[test]
fn empty_plan_preserves_claimed_observations() {
    let fixture = Fixture::new();
    let observation = fixture.add_observation("one", 1, "Keep this fact", 10);
    let lease = fixture.claim("dream", 20, 60);

    assert!(matches!(
        fixture.dream.commit(&lease, &[], 21),
        Err(V2ConsolidationError::Invalid(_))
    ));
    assert!(
        fixture.dream.resume_planned(&lease, 21).unwrap().is_none(),
        "rejected empty plans must not cross the durable-plan boundary"
    );
    assert!(fixture.workspace.join(&observation).is_file());
    fixture
        .dream
        .fail_retryable(&lease, 21, "empty model plan")
        .unwrap();

    // The rejected empty plan must not have reached the durable boundary,
    // otherwise the reclaim would replay it and fail forever.
    let retry = fixture.claim("dream", 22, 60);
    assert_eq!(retry.operation_id, lease.operation_id);
    assert!(fixture.dream.resume_planned(&retry, 23).unwrap().is_none());
    let result = fixture
        .dream
        .commit(
            &retry,
            &[TopicOperation::Create {
                path: PathBuf::from("topics/kept.md"),
                content: "# Kept\n\nKeep this fact.".to_owned(),
                evidence: vec![observation.clone()],
            }],
            24,
        )
        .unwrap();
    assert_eq!(result.status, ConsolidationStatus::Committed);
    assert!(fixture.workspace.join("topics/kept.md").is_file());
    assert!(!fixture.workspace.join(observation).exists());
}

fn install_reject_archive_trigger(fixture: &Fixture) {
    let state_path = fixture.workspace.join("memory_state.sqlite");
    let connection = JournalMode::for_db_path(&state_path)
        .open(&state_path)
        .unwrap();
    connection
        .execute_batch(
            "CREATE TRIGGER reject_consolidation_archive
             BEFORE INSERT ON consolidation_archives
             BEGIN SELECT RAISE(ABORT, 'injected archive failure'); END;",
        )
        .unwrap();
}

fn drop_reject_archive_trigger(fixture: &Fixture) {
    let state_path = fixture.workspace.join("memory_state.sqlite");
    let connection = JournalMode::for_db_path(&state_path)
        .open(&state_path)
        .unwrap();
    connection
        .execute_batch("DROP TRIGGER reject_consolidation_archive")
        .unwrap();
}

#[test]
fn failed_durable_plan_is_reclaimed_after_new_captures_arrive() {
    let fixture = Fixture::new();
    let p = fixture.add_observation("one", 1, "Durable P", 10);
    let first = fixture.claim("dream", 20, 60);
    install_reject_archive_trigger(&fixture);
    assert!(matches!(
        fixture.dream.commit(
            &first,
            &[TopicOperation::Create {
                path: PathBuf::from("topics/durable.md"),
                content: "# Durable\n\nDurable P.".to_owned(),
                evidence: vec![p.clone()],
            }],
            21,
        ),
        Err(V2ConsolidationError::Database(_))
    ));
    fixture
        .dream
        .fail_retryable(&first, 22, "archive failed")
        .unwrap();
    let q = fixture.add_observation("two", 2, "Later Q", 23);
    drop_reject_archive_trigger(&fixture);

    // The pending set is now {P, Q}, so a deterministic id would differ; the
    // durable plan for {P} must be re-leased instead of orphaned.
    let resumed = fixture.claim("dream", 24, 60);
    assert_eq!(resumed.operation_id, first.operation_id);
    assert_eq!(
        resumed
            .observations
            .iter()
            .map(|item| item.relative_path.clone())
            .collect::<Vec<_>>(),
        vec![p.clone()]
    );
    let result = fixture
        .dream
        .resume_planned(&resumed, 25)
        .unwrap()
        .expect("re-leased durable plan is resumable");
    assert_eq!(result.status, ConsolidationStatus::Reconciled);
    assert!(fixture.workspace.join("topics/durable.md").is_file());
    assert!(!fixture.workspace.join(&p).exists());
    assert_eq!(
        std::fs::read_dir(fixture.workspace.join("archive").join(&first.operation_id))
            .unwrap()
            .count(),
        1
    );
    assert!(fixture.workspace.join(&q).is_file());

    let next = fixture.claim("dream", 26, 60);
    assert_ne!(next.operation_id, first.operation_id);
    assert_eq!(
        next.observations
            .iter()
            .map(|item| item.relative_path.clone())
            .collect::<Vec<_>>(),
        vec![q]
    );
}

#[test]
fn a_claimed_note_that_changed_outside_is_drawn_again_and_its_plan_resumes() {
    let fixture = Fixture::new();
    let p = fixture.add_observation("one", 1, "Mutable P", 10);
    let first = fixture.claim("dream", 20, 60);
    install_reject_archive_trigger(&fixture);
    assert!(
        fixture
            .dream
            .commit(
                &first,
                &[TopicOperation::Create {
                    path: PathBuf::from("topics/mutable.md"),
                    content: "# Mutable\n\nMutable P.".to_owned(),
                    evidence: vec![p.clone()],
                }],
                21,
            )
            .is_err()
    );
    fixture
        .dream
        .fail_retryable(&first, 22, "archive failed")
        .unwrap();
    drop_reject_archive_trigger(&fixture);
    let note = fixture.workspace.join(&p);
    let recorded = std::fs::read_to_string(&note).unwrap();
    std::fs::write(&note, "edited after the plan").unwrap();

    // The edit reached no row. The claim draws the note again, so the plan still holds.
    let next = fixture.claim("dream", 24, 60);
    assert_eq!(next.operation_id, first.operation_id);
    assert_eq!(std::fs::read_to_string(&note).unwrap(), recorded);
    let result = fixture
        .dream
        .resume_planned(&next, 25)
        .unwrap()
        .expect("the durable plan is resumable");
    assert_eq!(result.status, ConsolidationStatus::Reconciled);
    assert!(fixture.workspace.join("topics/mutable.md").is_file());
    assert!(!note.exists());
}
#[test]
fn archive_database_failure_leaves_capture_source_recoverable() {
    let fixture = Fixture::new();
    let observation = fixture.add_observation("one", 1, "Recoverable archive", 10);
    let lease = fixture.claim("dream", 20, 60);
    let state_path = fixture.workspace.join("memory_state.sqlite");
    let connection = JournalMode::for_db_path(&state_path)
        .open(&state_path)
        .unwrap();
    connection
        .execute_batch(
            "CREATE TRIGGER reject_consolidation_archive
             BEFORE INSERT ON consolidation_archives
             BEGIN SELECT RAISE(ABORT, 'injected archive failure'); END;",
        )
        .unwrap();
    let revision_before = connection
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM meta WHERE key = 'capture_revision'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap();
    drop(connection);
    let operations = [TopicOperation::Create {
        path: PathBuf::from("topics/recoverable.md"),
        content: "# Recoverable".to_owned(),
        evidence: vec![observation.clone()],
    }];

    assert!(matches!(
        fixture.dream.commit(&lease, &operations, 21),
        Err(V2ConsolidationError::Database(_))
    ));
    assert!(fixture.workspace.join(&observation).is_file());
    let connection = JournalMode::for_db_path(&state_path)
        .open(&state_path)
        .unwrap();
    let status = connection
        .query_row(
            "SELECT status FROM consolidation_operations WHERE operation_id = ?1",
            params![lease.operation_id],
            |row| row.get::<_, String>(0),
        )
        .unwrap();
    let revision_after = connection
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM meta WHERE key = 'capture_revision'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap();
    assert_eq!(status, "topics_written");
    assert_eq!(revision_after, revision_before + 1);
    drop(connection);
    fixture.capture.reconcile().unwrap();

    let connection = JournalMode::for_db_path(&state_path)
        .open(&state_path)
        .unwrap();
    connection
        .execute_batch("DROP TRIGGER reject_consolidation_archive")
        .unwrap();
    drop(connection);
    fixture.dream.resume_planned(&lease, 22).unwrap().unwrap();
    assert!(!fixture.workspace.join(observation).exists());
}

#[test]
fn active_archived_operation_is_not_reconciled_by_another_handle() {
    let fixture = Fixture::new();
    let observation = fixture.add_observation("one", 1, "Active archive", 10);
    let lease = fixture.claim("dream", 20, 60);
    fixture
        .dream
        .commit(
            &lease,
            &[TopicOperation::Create {
                path: PathBuf::from("topics/active.md"),
                content: "# Active".to_owned(),
                evidence: vec![observation],
            }],
            21,
        )
        .unwrap();
    let state_path = fixture.workspace.join("memory_state.sqlite");
    let connection = JournalMode::for_db_path(&state_path)
        .open(&state_path)
        .unwrap();
    connection
        .execute(
            "UPDATE consolidation_operations SET status = 'archived'
             WHERE operation_id = ?1",
            params![lease.operation_id],
        )
        .unwrap();
    connection
        .execute(
            "UPDATE consolidation_lock SET owner = ?1, expires_at = ?2, generation = ?3
             WHERE singleton = 1",
            params![lease.owner, i64::MAX, lease.generation as i64],
        )
        .unwrap();
    drop(connection);

    assert!(fixture.dream.reconcile().unwrap().is_empty());
    fixture
        .dream
        .finish_operation(&lease, 22, ConsolidationStatus::Reconciled)
        .unwrap();
}

#[test]
fn topic_prompt_rejects_excess_file_count() {
    let fixture = Fixture::new();
    let _observation = fixture.add_observation("one", 1, "Bounded topics", 10);
    let lease = fixture.claim("dream", 20, 60);
    for index in 0..=MAX_TOPIC_INPUT_COUNT {
        std::fs::write(
            fixture
                .workspace
                .join("topics")
                .join(format!("{index:03}.md")),
            "# Topic",
        )
        .unwrap();
    }

    assert!(matches!(
        fixture.dream.consolidation_input(&lease, 21),
        Err(V2ConsolidationError::Invalid(_))
    ));
}

#[test]
fn dream_topic_reads_do_not_count_toward_the_read_ledger() {
    let fixture = Fixture::new();
    let _observation = fixture.add_observation("one", 1, "Ledger stays put", 10);
    std::fs::write(fixture.workspace.join("topics/rust.md"), "# Rust\n\nNotes.").unwrap();
    let lease = fixture.claim("dream", 20, 60);
    let input = fixture.dream.consolidation_input(&lease, 21).unwrap();
    assert_eq!(input.topics.len(), 1);

    let state_path = fixture.workspace.join("memory_state.sqlite");
    let connection = JournalMode::for_db_path(&state_path)
        .open_readonly(&state_path)
        .unwrap();
    let counted: i64 = connection
        .query_row("SELECT COUNT(*) FROM memory_v2_topic_reads", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(counted, 0);
}

#[test]
fn topic_prompt_rejects_excess_total_bytes() {
    let fixture = Fixture::new();
    let _observation = fixture.add_observation("one", 1, "Bounded topic bytes", 10);
    let lease = fixture.claim("dream", 20, 60);
    for index in 0..=MAX_TOPIC_INPUT_BYTES / MAX_TOPIC_BYTES {
        std::fs::write(
            fixture
                .workspace
                .join("topics")
                .join(format!("{index:03}.md")),
            vec![b'x'; MAX_TOPIC_BYTES],
        )
        .unwrap();
    }

    assert!(matches!(
        fixture.dream.consolidation_input(&lease, 21),
        Err(V2ConsolidationError::Invalid(_))
    ));
}

#[test]
fn dream_filters_match_legacy_backslash_paths() {
    let fixture = Fixture::new();
    let tombstoned = fixture.add_observation("tombstoned", 1, "Forgotten fact", 10);
    let hidden = fixture.add_observation_with_visibility("hidden", 1, "Hidden fact", 10, false);
    let quarantined = fixture.add_observation("quarantined", 1, "Quarantined fact", 10);
    let archived = fixture.add_observation("archived", 1, "Archived fact", 10);
    let legacy = |path: &Path| path_text(path).unwrap().replace('/', "\\");
    let state_path = fixture.workspace.join("memory_state.sqlite");
    let connection = JournalMode::for_db_path(&state_path)
        .open(&state_path)
        .unwrap();
    connection
        .execute(
            "INSERT INTO memory_v2_tombstones(
                tombstone_id, target_kind, relative_path, provenance_hash, created_at, reason
             ) VALUES ('legacy-tombstone', 'observation', ?1, ?2, 12, 'privacy')",
            params![legacy(&tombstoned), "0".repeat(64)],
        )
        .unwrap();
    connection
        .execute(
            "UPDATE memory_v2_hidden_observations SET relative_path = ?1
             WHERE REPLACE(relative_path, char(92), '/') = ?2",
            params![legacy(&hidden), path_text(&hidden).unwrap()],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO memory_v2_shadow_evaluations(source_path, operation_id, evaluated_at)
             VALUES (?1, 'legacy-shadow', 12)",
            params![legacy(&hidden)],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO memory_v2_quarantined_paths(
                relative_path, reason, expected_hash, observed_hash, quarantined_at
             ) VALUES (?1, 'committed_hash_mismatch', NULL, NULL, 12)",
            params![legacy(&quarantined)],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO consolidation_archives(
                source_path, operation_id, archive_path, content_hash
             ) VALUES (?1, 'legacy-archive', 'archive/legacy.md', ?2)",
            params![legacy(&archived), "0".repeat(64)],
        )
        .unwrap();
    drop(connection);

    assert!(
        fixture
            .dream
            .claim(&DreamClaimRequest {
                owner: "active-worker".to_owned(),
                now: 20,
                duration: Duration::from_secs(60),
            })
            .unwrap()
            .is_none()
    );
    assert!(
        fixture
            .dream
            .claim_shadow(&DreamClaimRequest {
                owner: "shadow-worker".to_owned(),
                now: 20,
                duration: Duration::from_secs(60),
            })
            .unwrap()
            .is_none()
    );
    assert_eq!(
        fixture
            .dream
            .on_capture_completed(
                20,
                DreamEligibilityConfig {
                    min_pending_count: 1,
                    max_pending_age: Duration::from_secs(1),
                },
            )
            .unwrap()
            .pending_count,
        0
    );
}

#[test]
fn capture_events_use_count_or_age_and_coalesce_while_active() {
    let fixture = Fixture::new();
    fixture.add_observation("one", 1, "Old pending fact", 10);
    let count_config = DreamEligibilityConfig {
        min_pending_count: 2,
        max_pending_age: Duration::from_secs(100),
    };
    assert_eq!(
        fixture
            .dream
            .on_capture_completed(20, count_config)
            .unwrap(),
        DreamEligibility {
            disposition: DreamTriggerDisposition::Ineligible,
            pending_count: 1,
            oldest_pending_at: Some(11),
        }
    );
    assert_eq!(
        fixture
            .dream
            .on_capture_completed(111, count_config)
            .unwrap()
            .disposition,
        DreamTriggerDisposition::Ready
    );
    fixture.add_observation("two", 2, "Count-triggering fact", 112);
    assert_eq!(
        fixture
            .dream
            .on_capture_completed(114, count_config)
            .unwrap()
            .disposition,
        DreamTriggerDisposition::Ready
    );
    let _lease = fixture.claim("active", 115, 60);
    assert_eq!(
        fixture
            .dream
            .on_capture_completed(116, count_config)
            .unwrap()
            .disposition,
        DreamTriggerDisposition::Coalesced
    );
    assert!(fixture.dream.has_coalesced_trigger().unwrap());
    fixture
        .dream
        .fail_retryable(&_lease, 117, "retry after coalescing")
        .unwrap();
    assert_eq!(
        fixture
            .dream
            .on_capture_completed(118, count_config)
            .unwrap()
            .disposition,
        DreamTriggerDisposition::Ready
    );
    assert!(!fixture.dream.has_coalesced_trigger().unwrap());
}

fn write_manual_note(fixture: &Fixture, name: &str, content: &str, modified_at: i64) -> PathBuf {
    let relative = PathBuf::from("observations/_inbox").join(name);
    let path = fixture.workspace.join(&relative);
    std::fs::write(&path, content).unwrap();
    let modified = std::time::UNIX_EPOCH + Duration::from_secs(modified_at as u64);
    std::fs::File::open(&path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    relative
}

#[test]
fn manual_inbox_notes_count_toward_eligibility_and_are_claimed() {
    let fixture = Fixture::new();
    let manual = write_manual_note(&fixture, "model-slug.md", "# Manual\n\nA fact.\n", 10);
    // Capture publishes files before it commits the outcome row.
    write_manual_note(&fixture, "sess__t000001-000001__n001.md", "in flight", 10);
    let config = DreamEligibilityConfig {
        min_pending_count: 2,
        max_pending_age: Duration::from_secs(100),
    };
    assert_eq!(
        fixture.dream.on_capture_completed(20, config).unwrap(),
        DreamEligibility {
            disposition: DreamTriggerDisposition::Ineligible,
            pending_count: 1,
            oldest_pending_at: Some(10),
        }
    );
    assert_eq!(
        fixture
            .dream
            .on_capture_completed(111, config)
            .unwrap()
            .disposition,
        DreamTriggerDisposition::Ready
    );
    let captured = fixture.add_observation("one", 1, "Captured fact", 30);
    let eligibility = fixture.dream.on_capture_completed(40, config).unwrap();
    assert_eq!(eligibility.pending_count, 2);
    assert_eq!(eligibility.oldest_pending_at, Some(10));
    assert_eq!(eligibility.disposition, DreamTriggerDisposition::Ready);

    let lease = fixture.claim("dream", 50, 60);
    let mut claimed = lease
        .observations
        .iter()
        .map(|item| item.relative_path.clone())
        .collect::<Vec<_>>();
    claimed.sort();
    let mut expected = vec![manual.clone(), captured];
    expected.sort();
    assert_eq!(claimed, expected);
    fixture
        .dream
        .commit(
            &lease,
            &[TopicOperation::Create {
                path: PathBuf::from("topics/manual.md"),
                content: "# Manual\n\nA fact.".to_owned(),
                evidence: vec![manual.clone()],
            }],
            51,
        )
        .unwrap();
    assert!(!fixture.workspace.join(&manual).exists());
    assert!(
        fixture
            .workspace
            .join("archive")
            .join(&lease.operation_id)
            .join("model-slug.md")
            .is_file()
    );
    assert_eq!(
        fixture.dream.on_capture_completed(60, config).unwrap(),
        DreamEligibility {
            disposition: DreamTriggerDisposition::Ineligible,
            pending_count: 0,
            oldest_pending_at: None,
        }
    );
}

#[test]
fn expired_worker_resumes_durable_plan_before_claiming_new_arrivals() {
    let fixture = Fixture::new();
    let observation = fixture.add_observation("one", 1, "Recoverable plan", 10);
    let old = fixture.claim("old", 20, 5);
    let content = format!(
        "# Recovered\n\nRecoverable plan.\n\n<!-- memory-v2 provenance: operation={}; evidence={} -->",
        old.operation_id,
        observation.display()
    );
    let connection = JournalMode::for_db_path(&fixture.workspace.join("memory_state.sqlite"))
        .open(&fixture.workspace.join("memory_state.sqlite"))
        .unwrap();
    connection
        .execute(
            "UPDATE consolidation_operations SET status = 'planned', plan_hash = 'durable'
             WHERE operation_id = ?1",
            params![old.operation_id],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO consolidation_topic_changes(operation_id, path, content_hash, content)
             VALUES (?1, 'topics/recovered.md', ?2, ?3)",
            params![
                old.operation_id,
                blake3::hash(content.as_bytes()).to_hex().to_string(),
                content
            ],
        )
        .unwrap();
    drop(connection);
    fixture
        .dream
        .fail_retryable(&old, 21, "retry durable plan")
        .unwrap();

    let later = fixture.add_observation("two", 2, "Later unplanned fact", 22);
    let replacement = fixture.claim("replacement", 25, 60);
    assert_eq!(replacement.operation_id, old.operation_id);
    assert_eq!(replacement.generation, old.generation + 1);
    assert_eq!(
        replacement
            .observations
            .iter()
            .map(|item| item.relative_path.clone())
            .collect::<Vec<_>>(),
        vec![observation.clone()]
    );
    assert!(matches!(
        fixture.dream.resume_planned(&old, 26),
        Err(V2ConsolidationError::StaleLease)
    ));
    let result = fixture
        .dream
        .resume_planned(&replacement, 26)
        .unwrap()
        .unwrap();
    assert_eq!(result.status, ConsolidationStatus::Reconciled);
    assert!(fixture.workspace.join("topics/recovered.md").is_file());
    assert!(!fixture.workspace.join(observation).exists());
    assert!(fixture.workspace.join(&later).is_file());

    let next = fixture.claim("next", 27, 60);
    assert_ne!(next.operation_id, old.operation_id);
    assert_eq!(
        next.observations.first().map(|o| &o.relative_path),
        Some(&later)
    );
}

#[test]
fn expired_worker_abandons_plan_with_tombstoned_topic_destination() {
    let fixture = Fixture::new();
    let observation = fixture.add_observation("one", 1, "Forgotten destination plan", 10);
    let old = fixture.claim("old", 20, 5);
    let state_path = fixture.workspace.join("memory_state.sqlite");
    let connection = JournalMode::for_db_path(&state_path)
        .open(&state_path)
        .unwrap();
    connection
        .execute(
            "UPDATE consolidation_operations SET status = 'planned', plan_hash = 'durable'
             WHERE operation_id = ?1",
            params![old.operation_id],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO consolidation_topic_changes(operation_id, path, content_hash, content)
             VALUES (?1, 'topics/forgotten.md', ?2, '# Forgotten')",
            params![
                old.operation_id,
                blake3::hash(b"# Forgotten").to_hex().to_string()
            ],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO memory_v2_tombstones(
                tombstone_id, target_kind, relative_path, provenance_hash, created_at, reason
             ) VALUES (
                'forgotten-topic', 'topic', 'topics/forgotten.md',
                'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
                24, 'privacy'
             )",
            [],
        )
        .unwrap();
    let later = fixture.add_observation("two", 2, "Later claim remains reachable", 24);

    let replacement = fixture.claim("replacement", 25, 60);
    assert_ne!(replacement.operation_id, old.operation_id);
    assert!(
        fixture
            .dream
            .resume_planned(&replacement, 26)
            .unwrap()
            .is_none()
    );
    let mut expected = vec![observation, later];
    expected.sort();
    assert_eq!(
        replacement
            .observations
            .iter()
            .map(|item| item.relative_path.clone())
            .collect::<Vec<_>>(),
        expected
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT plan_hash FROM consolidation_operations WHERE operation_id = ?1",
                params![old.operation_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .unwrap(),
        None
    );
}

#[test]
fn expired_worker_abandons_plan_with_tombstoned_observation() {
    let fixture = Fixture::new();
    let observation = fixture.add_observation("one", 1, "Forgotten evidence plan", 10);
    let old = fixture.claim("old", 20, 5);
    let state_path = fixture.workspace.join("memory_state.sqlite");
    let connection = JournalMode::for_db_path(&state_path)
        .open(&state_path)
        .unwrap();
    connection
        .execute(
            "UPDATE consolidation_operations SET status = 'planned', plan_hash = 'durable'
             WHERE operation_id = ?1",
            params![old.operation_id],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO consolidation_topic_changes(operation_id, path, content_hash, content)
             VALUES (?1, 'topics/recovered.md', ?2, '# Recovered')",
            params![
                old.operation_id,
                blake3::hash(b"# Recovered").to_hex().to_string()
            ],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO memory_v2_tombstones(
                tombstone_id, target_kind, relative_path, provenance_hash, created_at, reason
             ) VALUES ('forgotten-observation', 'observation', ?1, ?2, 24, 'privacy')",
            params![path_text(&observation).unwrap(), "0".repeat(64)],
        )
        .unwrap();

    assert!(
        fixture
            .dream
            .claim(&DreamClaimRequest {
                owner: "replacement".to_owned(),
                now: 25,
                duration: Duration::from_secs(60),
            })
            .unwrap()
            .is_none()
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT plan_hash FROM consolidation_operations WHERE operation_id = ?1",
                params![old.operation_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .unwrap(),
        None
    );
    assert!(fixture.workspace.join(observation).is_file());
}

#[test]
fn shadow_plan_is_validated_without_topics_or_archival() {
    let fixture = Fixture::new();
    let observation =
        fixture.add_observation_with_visibility("shadow", 1, "Shadow-only fact", 10, false);
    let lease = fixture
        .dream
        .claim_shadow(&DreamClaimRequest {
            owner: "shadow-worker".to_owned(),
            now: 20,
            duration: Duration::from_secs(60),
        })
        .unwrap()
        .unwrap();
    let result = fixture
        .dream
        .complete_shadow(
            &lease,
            &[TopicOperation::Create {
                path: PathBuf::from("topics/shadow.md"),
                content: "# Shadow\n\nShadow-only fact.".to_owned(),
                evidence: vec![observation.clone()],
            }],
            21,
        )
        .unwrap();
    assert_eq!(result.status, ConsolidationStatus::Shadow);
    assert_eq!(
        result.affected_topics,
        vec![PathBuf::from("topics/shadow.md")]
    );
    assert!(fixture.workspace.join(&observation).is_file());
    assert!(!fixture.workspace.join("topics/shadow.md").exists());
    assert!(
        fixture
            .dream
            .claim_shadow(&DreamClaimRequest {
                owner: "second-shadow-worker".to_owned(),
                now: 22,
                duration: Duration::from_secs(60),
            })
            .unwrap()
            .is_none()
    );
    assert_eq!(fixture.capture.promote_hidden_observations(23).unwrap(), 1);
    assert_eq!(
        fixture
            .claim("active-worker", 23, 60)
            .observations
            .first()
            .map(|o| &o.relative_path),
        Some(&observation)
    );
}

#[test]
fn empty_shadow_plan_is_retryable_without_consuming_observations() {
    let fixture = Fixture::new();
    let observation =
        fixture.add_observation_with_visibility("shadow-empty", 1, "Retry empty plan", 10, false);
    let lease = fixture
        .dream
        .claim_shadow(&DreamClaimRequest {
            owner: "empty-shadow-worker".to_owned(),
            now: 20,
            duration: Duration::from_secs(60),
        })
        .unwrap()
        .unwrap();

    let error = fixture.dream.complete_shadow(&lease, &[], 21).unwrap_err();
    assert!(matches!(error, V2ConsolidationError::Invalid(_)));
    let state = JournalMode::for_db_path(&fixture.workspace.join("memory_state.sqlite"))
        .open_readonly(&fixture.workspace.join("memory_state.sqlite"))
        .unwrap();
    assert_eq!(
        state
            .query_row(
                "SELECT COUNT(*) FROM memory_v2_shadow_evaluations",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
        0
    );
    drop(state);

    let replacement = fixture
        .dream
        .claim_shadow(&DreamClaimRequest {
            owner: "replacement-shadow-worker".to_owned(),
            now: 22,
            duration: Duration::from_secs(60),
        })
        .unwrap()
        .expect("an empty shadow plan must release its observation for retry");
    assert_eq!(
        replacement.observations.first().map(|o| &o.relative_path),
        Some(&observation)
    );
}

#[test]
fn rejected_shadow_plan_is_retryable_and_releases_lease() {
    let fixture = Fixture::new();
    let observation =
        fixture.add_observation_with_visibility("shadow-retry", 1, "Retry this fact", 10, false);
    let lease = fixture
        .dream
        .claim_shadow(&DreamClaimRequest {
            owner: "first-shadow-worker".to_owned(),
            now: 20,
            duration: Duration::from_secs(60),
        })
        .unwrap()
        .unwrap();

    let error = fixture
        .dream
        .complete_shadow(
            &lease,
            &[TopicOperation::Create {
                path: PathBuf::from("topics/retry.md"),
                content: "# Retry\n\nRetry this fact.".to_owned(),
                evidence: Vec::new(),
            }],
            21,
        )
        .unwrap_err();
    assert!(matches!(error, V2ConsolidationError::Invalid(_)));

    let state = JournalMode::for_db_path(&fixture.workspace.join("memory_state.sqlite"))
        .open(&fixture.workspace.join("memory_state.sqlite"))
        .unwrap();
    let (status, last_error) = state
        .query_row(
            "SELECT status, last_error FROM consolidation_operations WHERE operation_id = ?1",
            params![lease.operation_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .unwrap();
    assert_eq!(status, "failed");
    assert!(last_error.contains("evidence"));
    drop(state);

    let replacement = fixture
        .dream
        .claim_shadow(&DreamClaimRequest {
            owner: "replacement-shadow-worker".to_owned(),
            now: 22,
            duration: Duration::from_secs(60),
        })
        .unwrap()
        .expect("failed shadow plan must release its lease for retry");
    assert_eq!(
        replacement.observations.first().map(|o| &o.relative_path),
        Some(&observation)
    );
}

#[test]
fn retryable_failure_sanitizes_diagnostic_and_releases_lease() {
    let fixture = Fixture::new();
    fixture.add_observation("retry-diagnostic", 1, "Retry this fact", 10);
    let lease = fixture.claim("first-worker", 20, 60);
    let diagnostic = format!("\n{}\0", "é".repeat(MAX_FAILURE_BYTES));

    fixture
        .dream
        .fail_retryable(&lease, 21, &diagnostic)
        .unwrap();

    let state = JournalMode::for_db_path(&fixture.workspace.join("memory_state.sqlite"))
        .open(&fixture.workspace.join("memory_state.sqlite"))
        .unwrap();
    let (status, last_error) = state
        .query_row(
            "SELECT status, last_error
             FROM consolidation_operations
             WHERE operation_id = ?1",
            params![lease.operation_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .unwrap();
    assert_eq!(status, "failed");
    assert!(!last_error.is_empty());
    assert!(last_error.len() <= MAX_FAILURE_BYTES);
    assert!(!last_error.chars().any(char::is_control));
    drop(state);

    assert!(
        fixture
            .dream
            .claim(&DreamClaimRequest {
                owner: "replacement-worker".to_owned(),
                now: 22,
                duration: Duration::from_secs(60),
            })
            .unwrap()
            .is_some()
    );
}

#[test]
fn explicitly_forgotten_topic_path_cannot_be_recreated() {
    let fixture = Fixture::new();
    let observation = fixture.add_observation("one", 1, "Do not resurrect", 10);
    let state = JournalMode::for_db_path(&fixture.workspace.join("memory_state.sqlite"))
        .open(&fixture.workspace.join("memory_state.sqlite"))
        .unwrap();
    state
        .execute(
            "INSERT INTO memory_v2_tombstones(
                tombstone_id, target_kind, relative_path, provenance_hash, created_at, reason
             ) VALUES ('forgotten', 'topic', 'topics/forgotten.md', ?1, 15, 'user_request')",
            params!["0".repeat(64)],
        )
        .unwrap();
    let lease = fixture.claim("dream", 20, 60);
    assert!(matches!(
        fixture.dream.commit(
            &lease,
            &[TopicOperation::Create {
                path: PathBuf::from("topics/forgotten.md"),
                content: "# Forgotten\n\nDo not resurrect.".to_owned(),
                evidence: vec![observation],
            }],
            21,
        ),
        Err(V2ConsolidationError::Conflict(_))
    ));
    assert!(!fixture.workspace.join("topics/forgotten.md").exists());
}

#[test]
fn archived_operation_reconciles_index_and_manifest_idempotently() {
    let fixture = Fixture::new();
    let observation = fixture.add_observation("one", 1, "Boundary quasar", 10);
    let lease = fixture.claim("dream", 20, 60);
    let result = fixture
        .dream
        .commit(
            &lease,
            &[TopicOperation::Create {
                path: PathBuf::from("topics/boundary.md"),
                content: "# Boundary\n\nBoundary quasar.".to_owned(),
                evidence: vec![observation],
            }],
            21,
        )
        .unwrap();
    let operation_id = result.operation_id.unwrap();
    let connection = JournalMode::for_db_path(&fixture.workspace.join("memory_state.sqlite"))
        .open(&fixture.workspace.join("memory_state.sqlite"))
        .unwrap();
    connection
        .execute(
            "UPDATE consolidation_operations SET status = 'archived'
             WHERE operation_id = ?1",
            params![operation_id],
        )
        .unwrap();
    drop(connection);
    let storage = MemoryStorage::new_flat(&fixture.workspace, &fixture.workspace);
    let mut index = MemoryIndex::open_or_create(
        &fixture.workspace.join("index.sqlite"),
        storage,
        xai_grok_config_types::MemoryIndexConfig::default(),
        1,
    )
    .unwrap();
    index
        .delete_path(&fixture.workspace.join("topics/boundary.md"))
        .unwrap();
    std::fs::write(fixture.workspace.join("MEMORY.md"), "stale").unwrap();

    assert_eq!(fixture.dream.reconcile().unwrap(), vec![operation_id]);
    assert!(fixture.dream.reconcile().unwrap().is_empty());
    assert!(!index.search_fts("boundary quasar", 10).unwrap().is_empty());
    assert!(
        std::fs::read_to_string(fixture.workspace.join("MEMORY.md"))
            .unwrap()
            .contains("topics/boundary.md")
    );
}

#[test]
fn post_archive_convergence_failure_remains_recoverable_on_next_claim() {
    let fixture = Fixture::new();
    let observation = fixture.add_observation("one", 1, "Recover after convergence", 10);
    let lease = fixture.claim("dream", 20, 60);
    std::fs::remove_file(fixture.workspace.join("index.sqlite")).unwrap();
    std::fs::create_dir(fixture.workspace.join("index.sqlite")).unwrap();

    let error = fixture
        .dream
        .commit(
            &lease,
            &[TopicOperation::Create {
                path: PathBuf::from("topics/recovered.md"),
                content: "# Recovered\n\nRecover after convergence.".to_owned(),
                evidence: vec![observation.clone()],
            }],
            21,
        )
        .unwrap_err();
    assert!(matches!(&error, V2ConsolidationError::Convergence(_)));
    assert!(error.source().unwrap().is::<rusqlite::Error>());
    fixture
        .dream
        .fail_retryable(&lease, 21, "index convergence failed")
        .unwrap();
    assert!(!fixture.workspace.join(&observation).exists());
    let connection = JournalMode::for_db_path(&fixture.workspace.join("memory_state.sqlite"))
        .open(&fixture.workspace.join("memory_state.sqlite"))
        .unwrap();
    assert_eq!(
        connection
            .query_row(
                "SELECT status FROM consolidation_operations WHERE operation_id = ?1",
                params![lease.operation_id],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        "archived"
    );
    drop(connection);

    std::fs::remove_dir(fixture.workspace.join("index.sqlite")).unwrap();
    let reopened = V2ConsolidationStore::open(
        &fixture.workspace,
        V2MemoryScope::Workspace,
        &fixture.global,
        &fixture.workspace,
    )
    .unwrap();
    assert!(
        reopened
            .claim(&DreamClaimRequest {
                owner: "next".to_owned(),
                now: 22,
                duration: Duration::from_secs(60),
            })
            .unwrap()
            .is_none()
    );
    assert!(
        std::fs::read_to_string(fixture.workspace.join("MEMORY.md"))
            .unwrap()
            .contains("topics/recovered.md")
    );
}

#[test]
fn access_errors_retain_the_typed_source() {
    let temp = TempDir::new().unwrap();
    let global = temp.path().join("missing-global");
    let workspace = temp.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let error =
        V2ConsolidationStore::open(&workspace, V2MemoryScope::Workspace, &global, &workspace)
            .unwrap_err();
    assert!(matches!(&error, V2ConsolidationError::Access(_)));
    assert!(error.source().unwrap().is::<crate::V2AccessError>());
}

#[test]
fn structural_operations_do_not_overwrite_unrelated_destinations() {
    let fixture = Fixture::new();
    let evidence = fixture.add_observation("one", 1, "Structural collision", 10);
    for topic in ["a.md", "b.md", "c.md"] {
        std::fs::write(
            fixture.workspace.join("topics").join(topic),
            format!("# {topic}"),
        )
        .unwrap();
    }
    let lease = fixture.claim("dream", 20, 60);

    for operation in [
        TopicOperation::Rename {
            from: PathBuf::from("topics/a.md"),
            to: PathBuf::from("topics/b.md"),
            content: "# Renamed".to_owned(),
            evidence: vec![evidence.clone()],
        },
        TopicOperation::Merge {
            sources: vec![PathBuf::from("topics/a.md"), PathBuf::from("topics/c.md")],
            destination: PathBuf::from("topics/b.md"),
            content: "# Merged".to_owned(),
            evidence: vec![evidence.clone()],
        },
        TopicOperation::Split {
            source: PathBuf::from("topics/a.md"),
            destinations: vec![
                (PathBuf::from("topics/b.md"), "# B split".to_owned()),
                (PathBuf::from("topics/new.md"), "# New".to_owned()),
            ],
            evidence: vec![evidence.clone()],
        },
    ] {
        assert!(matches!(
            fixture.dream.prepare_changes(&lease, &[operation]),
            Err(V2ConsolidationError::Conflict(_))
        ));
    }

    assert!(
        fixture
            .dream
            .prepare_changes(
                &lease,
                &[TopicOperation::Rename {
                    from: PathBuf::from("topics/a.md"),
                    to: PathBuf::from("topics/a.md"),
                    content: "# Rewritten".to_owned(),
                    evidence: vec![evidence.clone()],
                }],
            )
            .is_ok()
    );
    assert!(
        fixture
            .dream
            .prepare_changes(
                &lease,
                &[TopicOperation::Merge {
                    sources: vec![PathBuf::from("topics/a.md"), PathBuf::from("topics/c.md")],
                    destination: PathBuf::from("topics/a.md"),
                    content: "# Rewritten merge".to_owned(),
                    evidence: vec![evidence.clone()],
                }],
            )
            .is_ok()
    );
    assert!(
        fixture
            .dream
            .prepare_changes(
                &lease,
                &[TopicOperation::Split {
                    source: PathBuf::from("topics/a.md"),
                    destinations: vec![
                        (PathBuf::from("topics/a.md"), "# Rewritten split".to_owned()),
                        (PathBuf::from("topics/new.md"), "# New".to_owned()),
                    ],
                    evidence: vec![evidence],
                }],
            )
            .is_ok()
    );
}

#[test]
fn topic_content_size_limit_is_enforced() {
    let at_limit = "x".repeat(MAX_TOPIC_BYTES);
    assert_eq!(
        normalize_topic_content(Path::new("topics/t.md"), &at_limit)
            .unwrap()
            .len(),
        MAX_TOPIC_BYTES
    );
    assert!(matches!(
        normalize_topic_content(Path::new("topics/t.md"), &format!("{at_limit}x")),
        Err(V2ConsolidationError::Invalid(_))
    ));
    assert!(matches!(
        normalize_topic_content(Path::new("topics/t.md"), "  \n"),
        Err(V2ConsolidationError::Invalid(_))
    ));
}

#[test]
fn a_size_refusal_names_the_topic_and_what_to_do() {
    let path = Path::new("topics/build.md");
    let empty = normalize_topic_content(path, "").unwrap_err().to_string();
    assert!(
        empty.contains("topics/build.md") && empty.contains("leave it out of the plan"),
        "{empty}"
    );
    let large = normalize_topic_content(path, &"x".repeat(MAX_TOPIC_BYTES + 1))
        .unwrap_err()
        .to_string();
    assert!(
        large.contains("topics/build.md") && large.contains("Split it"),
        "{large}"
    );
}

#[test]
fn a_write_with_no_text_leaves_the_topic_and_counts_as_no_change() {
    let fixture = Fixture::new();
    let first = fixture.add_observation("one", 1, "First fact", 10);
    let lease = fixture.claim("dream", 20, 60);
    let real = "# Build\n\n- The build runs from the repository root.";
    fixture
        .dream
        .commit(
            &lease,
            &[TopicOperation::Create {
                path: PathBuf::from("topics/build.md"),
                content: real.to_owned(),
                evidence: vec![first],
            }],
            21,
        )
        .unwrap();

    let second = fixture.add_observation("one", 2, "The build runs from the root", 30);
    let lease = fixture.claim("dream", 40, 60);
    let plan = [TopicOperation::Update {
        path: PathBuf::from("topics/build.md"),
        content: " \n".to_owned(),
        evidence: vec![second.clone()],
    }];
    fixture.dream.check_plan(&lease, &plan).unwrap();
    let result = fixture.dream.commit(&lease, &plan, 41).unwrap();

    assert_eq!(result.status, ConsolidationStatus::Committed);
    assert!(result.affected_topics.is_empty());
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("topics/build.md")).unwrap(),
        real
    );
    assert!(!fixture.workspace.join(&second).exists());
}

#[test]
fn legacy_provenance_comments_are_stripped_from_topic_content() {
    let content = "# Topic\nSummary.\n\n<!-- memory-v2 provenance: operation=old; evidence=a.md -->\n\
                   <!-- memory-v2 provenance: operation=older; evidence=b.md -->\n";
    assert_eq!(
        normalize_topic_content(Path::new("topics/t.md"), content).unwrap(),
        "# Topic\nSummary."
    );
}

#[test]
fn a_plan_that_mislabels_a_whole_topic_write_still_commits() {
    let fixture = Fixture::new();
    let first = fixture.add_observation("one", 1, "First durable fact", 10);
    let lease = fixture.claim("dream-a", 20, 60);
    // `update` of a topic that does not exist yet, with a wrong citation beside a claimed one.
    let operations = [TopicOperation::Update {
        path: PathBuf::from("topics/build.md"),
        content: "# Build\nHow the build runs.".to_owned(),
        evidence: vec![PathBuf::from("observations/_inbox/unclaimed.md"), first],
    }];
    fixture.dream.check_plan(&lease, &operations).unwrap();
    fixture.dream.commit(&lease, &operations, 21).unwrap();
    let topic = fixture.workspace.join("topics/build.md");
    assert_eq!(
        std::fs::read_to_string(&topic).unwrap().trim_end(),
        "# Build\nHow the build runs."
    );

    let second = fixture.add_observation("two", 2, "Second durable fact", 30);
    let lease = fixture.claim("dream-b", 40, 60);
    // `create` of a topic that exists.
    let operations = [TopicOperation::Create {
        path: PathBuf::from("topics/build.md"),
        content: "# Build\nHow the build runs.\n\n## Steps\n- Second durable fact.".to_owned(),
        evidence: vec![second],
    }];
    fixture.dream.check_plan(&lease, &operations).unwrap();
    fixture.dream.commit(&lease, &operations, 41).unwrap();
    assert!(
        std::fs::read_to_string(&topic)
            .unwrap()
            .contains("Second durable fact")
    );
}

#[test]
fn a_bounded_claim_leaves_the_rest_for_the_next_pass() {
    let fixture = Fixture::new();
    for turn in 1..=5 {
        fixture.add_observation("one", turn, &format!("Durable fact {turn}"), 10);
    }
    let request = |owner: &str, now| DreamClaimRequest {
        owner: owner.to_owned(),
        now,
        duration: Duration::from_secs(60),
    };
    let mut claimed = Vec::new();
    for (pass, expected, more) in [(0, 2, true), (1, 2, true), (2, 1, false)] {
        let now = 20 + pass * 10;
        let lease = fixture
            .dream
            .claim_at_most(&request("dream", now), 2)
            .unwrap()
            .expect("observations are pending");
        assert_eq!(lease.observations.len(), expected, "pass {pass}");
        let evidence: Vec<_> = lease
            .observations
            .iter()
            .map(|observation| observation.relative_path.clone())
            .collect();
        fixture
            .dream
            .commit(
                &lease,
                &[TopicOperation::Update {
                    path: PathBuf::from("topics/facts.md"),
                    content: format!("# Facts\nPass {pass}."),
                    evidence: evidence.clone(),
                }],
                now + 1,
            )
            .unwrap();
        assert_eq!(
            fixture.dream.has_coalesced_trigger().unwrap(),
            more,
            "pass {pass} must ask for another pass exactly while notes are pending"
        );
        claimed.extend(evidence);
    }
    claimed.sort();
    claimed.dedup();
    assert_eq!(claimed.len(), 5, "each note is claimed one time");
    assert!(
        fixture
            .dream
            .claim_at_most(&request("dream", 60), 2)
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_source_topic_that_does_not_exist_does_not_refuse_the_plan() {
    let fixture = Fixture::new();
    let evidence = fixture.add_observation("one", 1, "First durable fact", 10);
    std::fs::write(fixture.workspace.join("topics/kept.md"), "# Kept").unwrap();
    let lease = fixture.claim("dream", 20, 60);
    let missing = || PathBuf::from("topics/missing.md");
    let write = |path: &str| (PathBuf::from(path), Some(format!("# {path}")));

    // Each plan names `topics/missing.md` as a source. Its destinations are written,
    // also one that exists. No removal of the missing file is planned.
    let cases = [
        (
            TopicOperation::Rename {
                from: missing(),
                to: PathBuf::from("topics/kept.md"),
                content: "# topics/kept.md".to_owned(),
                evidence: vec![evidence.clone()],
            },
            vec![write("topics/kept.md")],
        ),
        (
            TopicOperation::Merge {
                sources: vec![missing(), PathBuf::from("topics/kept.md")],
                destination: PathBuf::from("topics/kept.md"),
                content: "# topics/kept.md".to_owned(),
                evidence: vec![evidence.clone()],
            },
            vec![write("topics/kept.md")],
        ),
        (
            TopicOperation::Merge {
                sources: vec![missing(), PathBuf::from("topics/kept.md")],
                destination: PathBuf::from("topics/new.md"),
                content: "# topics/new.md".to_owned(),
                evidence: vec![evidence.clone()],
            },
            vec![
                (PathBuf::from("topics/kept.md"), None),
                write("topics/new.md"),
            ],
        ),
        (
            TopicOperation::Split {
                source: missing(),
                destinations: vec![
                    (PathBuf::from("topics/a.md"), "# topics/a.md".to_owned()),
                    (PathBuf::from("topics/b.md"), "# topics/b.md".to_owned()),
                ],
                evidence: vec![evidence.clone()],
            },
            vec![write("topics/a.md"), write("topics/b.md")],
        ),
    ];
    for (operation, expected) in cases {
        let changes = fixture
            .dream
            .prepare_changes(&lease, std::slice::from_ref(&operation))
            .unwrap_or_else(|error| panic!("{operation:?}: {error}"));
        assert_eq!(
            changes.into_iter().collect::<Vec<_>>(),
            expected,
            "{operation:?}"
        );
    }

    // A delete of the missing file beside a real change is dropped, and the plan commits.
    let operations = [
        TopicOperation::Delete {
            path: missing(),
            evidence: vec![evidence.clone()],
        },
        TopicOperation::Update {
            path: PathBuf::from("topics/kept.md"),
            content: "# Kept\nFirst durable fact.".to_owned(),
            evidence: vec![evidence],
        },
    ];
    fixture.dream.check_plan(&lease, &operations).unwrap();
    fixture.dream.commit(&lease, &operations, 21).unwrap();
    assert!(
        std::fs::read_to_string(fixture.workspace.join("topics/kept.md"))
            .unwrap()
            .contains("First durable fact")
    );
    assert!(!fixture.workspace.join("topics/missing.md").exists());
}

#[test]
fn check_plan_names_the_defect_and_keeps_the_lease() {
    let fixture = Fixture::new();
    let first = fixture.add_observation("one", 1, "First durable fact", 10);
    let lease = fixture.claim("dream-a", 20, 60);
    let bad = [TopicOperation::Delete {
        path: PathBuf::from("topics/missing.md"),
        evidence: vec![first.clone()],
    }];
    let error = fixture.dream.check_plan(&lease, &bad).unwrap_err();
    assert!(
        error.to_string().contains("topics/missing.md"),
        "the error must name the path the model has to correct: {error}"
    );
    assert!(matches!(
        fixture.dream.check_plan(&lease, &[]),
        Err(V2ConsolidationError::Invalid(_))
    ));
    // The lease still holds: a corrected plan commits under it.
    fixture
        .dream
        .commit(
            &lease,
            &[TopicOperation::Create {
                path: PathBuf::from("topics/build.md"),
                content: "# Build".to_owned(),
                evidence: vec![first],
            }],
            21,
        )
        .unwrap();
}

#[test]
fn a_no_change_plan_archives_the_claim_and_writes_no_topic() {
    let fixture = Fixture::new();
    let observation = fixture.add_observation("one", 1, "A fact the topics already hold", 10);
    let lease = fixture.claim("dream", 20, 60);
    let plan = [TopicOperation::NoChange {
        evidence: vec![observation.clone()],
    }];

    fixture.dream.check_plan(&lease, &plan).unwrap();
    let result = fixture.dream.commit(&lease, &plan, 21).unwrap();

    assert_eq!(result.status, ConsolidationStatus::Committed);
    assert!(result.affected_topics.is_empty());
    assert!(!fixture.workspace.join(&observation).exists());
    let archived = fixture
        .workspace
        .join("archive")
        .join(&lease.operation_id)
        .join(observation.file_name().unwrap());
    assert!(archived.is_file(), "the claim must be archived");
    assert_eq!(
        std::fs::read_dir(fixture.workspace.join("topics"))
            .unwrap()
            .count(),
        0
    );
    assert!(
        fixture
            .dream
            .claim(&DreamClaimRequest {
                owner: "dream".to_owned(),
                now: 30,
                duration: Duration::from_secs(60),
            })
            .unwrap()
            .is_none(),
        "nothing may stay pending after a no-change plan"
    );
}

#[test]
fn a_no_change_operation_must_cite_a_claimed_observation() {
    let fixture = Fixture::new();
    fixture.add_observation("one", 1, "A fact", 10);
    let lease = fixture.claim("dream", 20, 60);
    let plan = [TopicOperation::NoChange {
        evidence: vec![PathBuf::from("observations/_inbox/other.md")],
    }];
    assert!(matches!(
        fixture.dream.check_plan(&lease, &plan),
        Err(V2ConsolidationError::Invalid(_))
    ));
}

#[test]
fn an_interrupted_no_change_plan_is_resumed() {
    let fixture = Fixture::new();
    let observation = fixture.add_observation("one", 1, "A fact the topics already hold", 10);
    let lease = fixture.claim("dream", 20, 60);
    install_reject_archive_trigger(&fixture);
    let plan = [TopicOperation::NoChange {
        evidence: vec![observation.clone()],
    }];
    assert!(fixture.dream.commit(&lease, &plan, 21).is_err());
    fixture
        .dream
        .fail_retryable(&lease, 21, "archive failed")
        .unwrap();
    drop_reject_archive_trigger(&fixture);

    let retry = fixture.claim("dream", 22, 60);
    assert_eq!(retry.operation_id, lease.operation_id);
    let resumed = fixture.dream.resume_planned(&retry, 23).unwrap();
    assert!(resumed.is_some(), "the durable no-change plan must replay");
    assert!(!fixture.workspace.join(observation).exists());
}

#[test]
fn text_that_stands_in_for_a_topic_is_refused() {
    let path = Path::new("topics/t.md");
    for stand_in in [
        "<content>",
        "...",
        "TBD",
        "# Build\n\n<content>\n",
        "# Build\n\n## Commands\n\n(unchanged)\n",
        "# Build\n\nRun the build from the root.\n\n[rest of the topic unchanged]\n",
        "# Build\n\nRun the build from the root.\n\n... existing content omitted ...\n",
    ] {
        let error = normalize_topic_content(path, stand_in).unwrap_err();
        assert!(
            matches!(error, V2ConsolidationError::Invalid(_)),
            "{stand_in:?} must be refused"
        );
        assert!(
            error.to_string().contains("topics/t.md"),
            "the error must name the topic: {error}"
        );
    }
    for real in [
        "# Build\n\nRun the build from the root.",
        "# Templates\n\nThe template tag is written as:\n\n<content>\n\nIt is replaced at render.",
        "# Logs\n\n```\n...\n(output omitted)\n```\n\nThe log is cut at the first error.",
        "# Notes\n\n(The parser is unchanged between the two releases, so one fixture serves both.)",
    ] {
        normalize_topic_content(path, real)
            .unwrap_or_else(|error| panic!("{real:?} must be accepted: {error}"));
    }
}

#[test]
fn a_write_that_drops_most_of_a_topic_is_refused() {
    let fixture = Fixture::new();
    let first = fixture.add_observation("one", 1, "First fact", 10);
    let lease = fixture.claim("dream", 20, 60);
    let fact = "- The build runs from the repository root with the release profile.\n";
    let large = format!("# Build\n\n{}", fact.repeat(40));
    fixture
        .dream
        .commit(
            &lease,
            &[TopicOperation::Create {
                path: PathBuf::from("topics/build.md"),
                content: large.clone(),
                evidence: vec![first],
            }],
            21,
        )
        .unwrap();

    let second = fixture.add_observation("one", 2, "Second fact", 30);
    let lease = fixture.claim("dream", 40, 60);
    let update = |content: String| {
        [TopicOperation::Update {
            path: PathBuf::from("topics/build.md"),
            content,
            evidence: vec![second.clone()],
        }]
    };
    let error = fixture
        .dream
        .check_plan(&lease, &update("# Build\n\n- Second fact.".to_owned()))
        .unwrap_err();
    assert!(matches!(error, V2ConsolidationError::Invalid(_)));
    assert!(
        error.to_string().contains("topics/build.md"),
        "the error must name the topic: {error}"
    );
    let renamed = [TopicOperation::Rename {
        from: PathBuf::from("topics/build.md"),
        to: PathBuf::from("topics/builds.md"),
        content: "# Builds\n\n- Second fact.".to_owned(),
        evidence: vec![second.clone()],
    }];
    assert!(fixture.dream.check_plan(&lease, &renamed).is_err());

    // A rewrite that keeps most of the text passes.
    fixture
        .dream
        .check_plan(
            &lease,
            &update(format!("# Build\n\n{}- Second fact.", fact.repeat(20))),
        )
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("topics/build.md")).unwrap(),
        large.trim_end(),
        "a refused plan must leave the topic as it was"
    );
}

#[test]
fn a_merge_is_measured_against_all_its_sources() {
    let fixture = Fixture::new();
    let first = fixture.add_observation("one", 1, "First fact", 10);
    let lease = fixture.claim("dream", 20, 60);
    let topic = |title: &str, fact: &str| format!("# {title}\n\n{}", fact.repeat(30));
    let build = topic("Build", "- The build runs from the repository root.\n");
    let tests = topic("Tests", "- The tests run one process for each test.\n");
    let release = topic("Release", "- The release is cut from the default branch.\n");
    let create = |path: &str, content: &str| TopicOperation::Create {
        path: PathBuf::from(path),
        content: content.to_owned(),
        evidence: vec![first.clone()],
    };
    fixture
        .dream
        .commit(
            &lease,
            &[
                create("topics/build.md", &build),
                create("topics/tests.md", &tests),
                create("topics/release.md", &release),
            ],
            21,
        )
        .unwrap();

    let second = fixture.add_observation("one", 2, "Second fact", 30);
    let lease = fixture.claim("dream", 40, 60);
    let merge = |content: String| {
        [TopicOperation::Merge {
            sources: vec![
                PathBuf::from("topics/build.md"),
                PathBuf::from("topics/tests.md"),
                PathBuf::from("topics/release.md"),
            ],
            destination: PathBuf::from("topics/workflow.md"),
            content,
            evidence: vec![second.clone()],
        }]
    };
    // A third of one source is over a quarter of it, and under a quarter of all of them.
    let kept = "- The build runs from the repository root.\n".repeat(10);
    let error = fixture
        .dream
        .check_plan(&lease, &merge(format!("# Workflow\n\n{kept}")))
        .unwrap_err();
    assert!(
        error.to_string().contains("topics/tests.md"),
        "the error must name the sources: {error}"
    );
    fixture
        .dream
        .check_plan(&lease, &merge(format!("{build}\n{tests}\n{release}")))
        .unwrap();
}

#[test]
fn an_open_operation_with_no_lease_gives_its_notes_back() {
    let fixture = Fixture::new();
    let observation = fixture.add_observation("one", 1, "First fact", 10);
    let abandoned = fixture.claim("dream", 20, 60);
    assert_eq!(abandoned.observations.len(), 1);

    // The lock is free, and the operation that held it never reached an end state.
    let state_path = fixture.workspace.join("memory_state.sqlite");
    let connection = JournalMode::for_db_path(&state_path)
        .open(&state_path)
        .unwrap();
    connection
        .execute(
            "UPDATE consolidation_lock SET owner = NULL, expires_at = NULL",
            [],
        )
        .unwrap();
    drop(connection);

    let lease = fixture.claim("dream", 30, 60);
    assert_eq!(
        lease
            .observations
            .iter()
            .map(|claimed| claimed.relative_path.clone())
            .collect::<Vec<_>>(),
        vec![observation],
        "a later claim must get the notes of the operation that nobody finishes"
    );
}

#[test]
fn a_topic_that_holds_only_a_placeholder_is_drawn_again_from_its_rows() {
    let fixture = Fixture::new();
    let first = fixture.add_observation("one", 1, "First fact", 10);
    let lease = fixture.claim("dream", 20, 60);
    let real = "# Build\n\n- The build runs from the repository root.";
    let create = |path: &str| TopicOperation::Create {
        path: PathBuf::from(path),
        content: real.to_owned(),
        evidence: vec![first.clone()],
    };
    fixture
        .dream
        .commit(
            &lease,
            &[create("topics/build.md"), create("topics/kept.md")],
            21,
        )
        .unwrap();
    let build = fixture.workspace.join("topics/build.md");
    let orphan = fixture.workspace.join("topics/orphan.md");

    // Something writes a stand-in over one topic and adds a file that no row backs.
    std::fs::write(&build, "<content>").unwrap();
    std::fs::write(&orphan, "TBD\n").unwrap();
    assert!(
        fixture
            .dream
            .restore_placeholder_topics(41)
            .unwrap()
            .is_empty(),
        "the rows are the store, so the ledger puts nothing back"
    );

    // The next claim draws the topic from its rows.
    fixture.add_observation("one", 2, "Second fact", 30);
    fixture.claim("dream", 40, 60);
    let drawn = std::fs::read_to_string(&build).unwrap();
    assert!(
        drawn.contains("The build runs from the repository root."),
        "{drawn}"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("topics/kept.md")).unwrap(),
        real
    );
    // No row backs this file, so nothing draws it.
    assert_eq!(std::fs::read_to_string(&orphan).unwrap(), "TBD\n");
}

#[test]
fn a_topic_in_use_cannot_be_deleted() {
    let fixture = Fixture::new();
    let first = fixture.add_observation("one", 1, "First fact", 10);
    let lease = fixture.claim("dream", 20, 60);
    let large = format!(
        "# Build\n\n{}",
        "- The build runs from the repository root.\n".repeat(40)
    );
    let create = |path: &str, content: &str| TopicOperation::Create {
        path: PathBuf::from(path),
        content: content.to_owned(),
        evidence: vec![first.clone()],
    };
    fixture
        .dream
        .commit(
            &lease,
            &[
                create("topics/build.md", &large),
                create("topics/ticket.md", "# Ticket\n\n- Closed."),
            ],
            21,
        )
        .unwrap();

    let second = fixture.add_observation("one", 2, "Second fact", 30);
    let lease = fixture.claim("dream", 40, 60);
    let delete = |path: &str| {
        [TopicOperation::Delete {
            path: PathBuf::from(path),
            evidence: vec![second.clone()],
        }]
    };
    let error = fixture
        .dream
        .check_plan(&lease, &delete("topics/build.md"))
        .unwrap_err();
    assert!(matches!(error, V2ConsolidationError::Invalid(_)));
    assert!(
        error.to_string().contains("topics/build.md") && error.to_string().contains("merge"),
        "the refusal names the topic and the operation to use: {error}"
    );
    // A short stub holds nothing to lose.
    fixture
        .dream
        .check_plan(&lease, &delete("topics/ticket.md"))
        .unwrap();

    // A topic that nothing changed for a long time is out of date, and a plan may delete it.
    let long_ago = std::time::SystemTime::now() - Duration::from_secs(90 * 24 * 60 * 60);
    std::fs::File::options()
        .write(true)
        .open(fixture.workspace.join("topics/build.md"))
        .unwrap()
        .set_modified(long_ago)
        .unwrap();
    fixture
        .dream
        .check_plan(&lease, &delete("topics/build.md"))
        .unwrap();
}

#[test]
fn a_no_change_for_a_note_that_names_new_things_is_refused() {
    let fixture = Fixture::new();
    let first = fixture.add_observation("one", 1, "The service reads config/app.toml", 10);
    let lease = fixture.claim("dream", 20, 60);
    fixture
        .dream
        .commit(
            &lease,
            &[TopicOperation::Create {
                path: PathBuf::from("topics/service.md"),
                content: "# Service\n\n- The service reads `config/app.toml` at start.".to_owned(),
                evidence: vec![first],
            }],
            21,
        )
        .unwrap();

    let known = fixture.add_observation("one", 2, "The service reads config/app.toml", 30);
    let new = fixture.add_observation(
        "one",
        3,
        "Release v2.4.1 moved the lookup to lib/README.md",
        31,
    );
    let lease = fixture.claim("dream", 40, 60);
    let no_change = |evidence: Vec<PathBuf>| [TopicOperation::NoChange { evidence }];

    // The topic holds what this note names.
    fixture
        .dream
        .check_plan(&lease, &no_change(vec![known.clone()]))
        .unwrap();
    let error = fixture
        .dream
        .check_plan(&lease, &no_change(vec![known.clone(), new.clone()]))
        .unwrap_err();
    assert!(matches!(error, V2ConsolidationError::Invalid(_)));
    let text = error.to_string();
    assert!(
        text.contains("v2.4.1") && text.contains("lib/readme.md"),
        "the refusal names what no topic holds: {text}"
    );

    // The same plan passes when it also writes the new facts.
    let plan = [
        TopicOperation::Update {
            path: PathBuf::from("topics/service.md"),
            content: "# Service\n\n- The service reads `config/app.toml` at start.\n\
                      - Release v2.4.1 moved the lookup to `lib/README.md`."
                .to_owned(),
            evidence: vec![new.clone()],
        },
        TopicOperation::NoChange {
            evidence: vec![known, new],
        },
    ];
    fixture.dream.check_plan(&lease, &plan).unwrap();
}

#[test]
fn a_whole_file_plan_from_an_earlier_version_is_released_and_its_notes_are_claimed() {
    let fixture = Fixture::new();
    let note = fixture.add_observation("one", 1, "Left behind", 10);
    let state_path = fixture.workspace.join("memory_state.sqlite");
    let connection = JournalMode::for_db_path(&state_path)
        .open(&state_path)
        .unwrap();
    connection
        .execute_batch(
            "CREATE TABLE batch_dream_batches (
                operation_id TEXT PRIMARY KEY,
                owner TEXT NOT NULL,
                generation INTEGER NOT NULL,
                expires_at INTEGER NOT NULL,
                status TEXT NOT NULL
                    CHECK(status IN ('claimed','planned','blocked','completed','released')),
                created_at INTEGER NOT NULL,
                completed_at INTEGER,
                cleanup_pending INTEGER NOT NULL DEFAULT 0,
                last_error TEXT
            );
            INSERT INTO batch_dream_batches(operation_id, owner, generation, expires_at,
                status, created_at) VALUES ('old-plan', 'old', 1, 5, 'planned', 1);",
        )
        .unwrap();

    let lease = fixture.claim("dream", 20, 60);
    assert_eq!(
        lease
            .observations
            .iter()
            .map(|item| item.relative_path.clone())
            .collect::<Vec<_>>(),
        vec![note]
    );
    let status: String = connection
        .query_row(
            "SELECT status FROM batch_dream_batches WHERE operation_id = 'old-plan'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(status, "released");
}
