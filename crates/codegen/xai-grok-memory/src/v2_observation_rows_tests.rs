use std::time::Duration;

use tempfile::TempDir;

use super::*;
use crate::v2::V2MemoryScope;
use crate::v2_consolidation::{
    ConsolidationLease, DEFAULT_SHOWN_FACT_BYTES, DreamClaimRequest, FactOperation,
    V2ConsolidationStore,
};
use crate::{
    CaptureOutcomeDraft, CaptureRange, ClaimRequest, ObservationDraft, ObservationType,
    V2CaptureStore, ensure_scope_initialized,
};

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    global: PathBuf,
    workspace: PathBuf,
    turn: std::cell::Cell<u32>,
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
        Self {
            _temp: temp,
            root,
            global,
            workspace,
            turn: std::cell::Cell::new(1),
        }
    }

    fn dream(&self) -> V2ConsolidationStore {
        V2ConsolidationStore::open(
            &self.workspace,
            V2MemoryScope::Workspace,
            &self.global,
            &self.workspace,
        )
        .unwrap()
    }

    fn now(&self) -> i64 {
        i64::from(self.turn.get()) * 100
    }

    /// Captures one note the way a turn does and returns its path in the scope.
    fn capture(&self, statement: &str) -> PathBuf {
        let turn = self.turn.get();
        self.turn.set(turn + 1);
        let now = i64::from(turn) * 100;
        let capture = V2CaptureStore::open(&self.workspace, V2MemoryScope::Workspace).unwrap();
        capture
            .enqueue_with_visibility("session", CaptureRange::try_new(turn, turn).unwrap(), true)
            .unwrap();
        let lease = capture
            .claim(&ClaimRequest {
                owner: format!("capture-{turn}"),
                now,
                duration: Duration::from_secs(60),
            })
            .unwrap()
            .unwrap();
        capture
            .commit(
                &lease,
                &CaptureOutcomeDraft::Observations(vec![ObservationDraft {
                    observation_type: ObservationType::Project,
                    topic_hint: None,
                    statement: statement.to_owned(),
                    keywords: Vec::new(),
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
            .unwrap()
            .clone()
    }

    fn claim(&self, dream: &V2ConsolidationStore) -> ConsolidationLease {
        let lease = dream
            .claim(&DreamClaimRequest {
                owner: format!("dream-{}", self.turn.get()),
                now: self.now(),
                duration: Duration::from_secs(60),
            })
            .unwrap()
            .unwrap();
        dream
            .fact_input(&lease, self.now(), DEFAULT_SHOWN_FACT_BYTES)
            .unwrap();
        lease
    }

    fn connection(&self) -> rusqlite::Connection {
        open_state(&self.workspace).unwrap().unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.connection()
            .query_row(sql, [], |row| row.get(0))
            .unwrap()
    }
}

const BUILD: &str = "# Build\n\nHow the workspace builds.\n\n## Commands\n- `cargo check` \
    compiles one crate.\n";

fn add_fact(note: &Path) -> Vec<FactOperation> {
    vec![FactOperation::Add {
        topic: "build".to_owned(),
        section: "Cache".to_owned(),
        statement: "The build uses `sccache`.".to_owned(),
        evidence: vec![note.to_path_buf()],
    }]
}

#[test]
fn a_captured_note_is_a_row_that_names_its_capture_job() {
    let fixture = Fixture::new();
    let note = fixture.capture("The build uses `sccache`.");

    let (statement, has_job, text): (String, bool, String) = fixture
        .connection()
        .query_row(
            "SELECT o.statement, j.job_id IS NOT NULL, o.content
             FROM memory_observations o
             LEFT JOIN capture_jobs j ON j.job_id = o.job_id
             WHERE o.source_path = ?1",
            params![path_text(&note).unwrap()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(statement, "The build uses `sccache`.");
    assert!(has_job, "the row names the capture job that wrote the note");
    assert_eq!(
        text,
        std::fs::read_to_string(fixture.workspace.join(&note)).unwrap(),
        "the file is a mirror of the row"
    );
}

#[test]
fn an_archived_note_names_its_operation_and_a_fact_names_its_note() {
    let fixture = Fixture::new();
    std::fs::write(fixture.workspace.join("topics/build.md"), BUILD).unwrap();
    let note = fixture.capture("The build uses `sccache`.");
    let dream = fixture.dream();
    let lease = fixture.claim(&dream);
    assert_eq!(
        fixture.count(
            "SELECT COUNT(*) FROM consolidation_claim_items WHERE observation_id IS NOT NULL"
        ),
        1,
        "a claimed note is an observation row"
    );
    dream
        .commit_facts(&lease, &add_fact(&note), fixture.now())
        .unwrap();

    assert_eq!(
        fixture.count(
            "SELECT COUNT(*) FROM memory_observations o
             JOIN consolidation_operations op ON op.operation_id = o.archived_by
             WHERE o.archive_path IS NOT NULL AND o.content IS NOT NULL"
        ),
        1,
        "the archived note names the operation that archived it"
    );
    assert_eq!(
        fixture.count(
            "SELECT COUNT(*) FROM memory_facts f
             JOIN memory_fact_sources s ON s.fact_id = f.fact_id
             JOIN memory_observations o ON o.observation_id = s.observation_id
             WHERE f.statement LIKE '%sccache%' AND o.statement LIKE '%sccache%'"
        ),
        1,
        "the new fact names the note it came from"
    );
}

#[test]
fn a_store_that_held_only_files_is_read_into_rows() {
    let fixture = Fixture::new();
    std::fs::write(fixture.workspace.join("topics/build.md"), BUILD).unwrap();
    let archived = fixture.capture("The build uses `sccache`.");
    let dream = fixture.dream();
    let lease = fixture.claim(&dream);
    dream
        .commit_facts(&lease, &add_fact(&archived), fixture.now())
        .unwrap();
    std::fs::write(
        fixture
            .workspace
            .join("observations/_inbox/remember-by-hand.md"),
        "# The linker is mold.\n",
    )
    .unwrap();
    // The store as it was before any row: files and the ledger of archives.
    fixture
        .connection()
        .execute_batch(
            "DELETE FROM memory_fact_sources;
             DELETE FROM memory_facts_shown;
             UPDATE consolidation_claim_items SET observation_id = NULL;
             DELETE FROM memory_observations;
             DELETE FROM memory_facts;
             DELETE FROM memory_sections;
             DELETE FROM memory_topics;",
        )
        .unwrap();

    sync_scope_rows(&fixture.workspace, fixture.now()).unwrap();

    assert_eq!(
        fixture.count("SELECT COUNT(*) FROM memory_facts WHERE retired_at IS NULL"),
        2,
        "each line of the topic file is a fact"
    );
    assert_eq!(
        fixture.count(
            "SELECT COUNT(*) FROM memory_observations
             WHERE archived_at IS NULL AND statement = 'The linker is mold.'"
        ),
        1,
        "a note in the inbox is a pending row"
    );
    assert_eq!(
        fixture.count(
            "SELECT COUNT(*) FROM memory_observations o
             JOIN consolidation_operations op ON op.operation_id = o.archived_by
             WHERE o.content LIKE '%sccache%'"
        ),
        1,
        "an archived note is a row that names its operation"
    );

    // A second run changes nothing.
    sync_scope_rows(&fixture.workspace, fixture.now()).unwrap();
    assert_eq!(fixture.count("SELECT COUNT(*) FROM memory_observations"), 2);
    assert_eq!(fixture.count("SELECT COUNT(*) FROM memory_facts"), 2);
}

#[test]
fn a_note_that_leaves_the_inbox_keeps_its_row_and_loses_its_text() {
    let fixture = Fixture::new();
    let note = fixture.capture("The build uses `sccache`.");
    std::fs::remove_file(fixture.workspace.join(&note)).unwrap();
    sync_scope_rows(&fixture.workspace, fixture.now()).unwrap();

    assert_eq!(
        fixture.count(
            "SELECT COUNT(*) FROM memory_observations
             WHERE removed_at IS NOT NULL AND content IS NULL"
        ),
        1
    );
}

#[test]
fn the_database_refuses_an_observation_with_a_reference_to_nothing() {
    let fixture = Fixture::new();
    std::fs::write(fixture.workspace.join("topics/build.md"), BUILD).unwrap();
    fixture.capture("The build uses `sccache`.");
    sync_scope_rows(&fixture.workspace, fixture.now()).unwrap();
    let connection = fixture.connection();

    let no_job = connection.execute(
        "INSERT INTO memory_observations(source_path, content_hash, content, job_id, created_at)
         VALUES ('observations/_inbox/x.md', 'h', 'text', 'no-such-job', 1)",
        [],
    );
    assert!(no_job.is_err(), "a note names a real capture job or none");
    let no_operation = connection.execute(
        "UPDATE memory_observations SET archived_by = 'no-such-operation', archived_at = 1",
        [],
    );
    assert!(no_operation.is_err(), "an archive names a real operation");
    let no_note = connection.execute(
        "INSERT INTO memory_fact_sources(fact_id, observation_id)
         SELECT fact_id, 987654 FROM memory_facts LIMIT 1",
        [],
    );
    assert!(no_note.is_err(), "a source is a real observation");
    let in_use = connection.execute("DELETE FROM memory_topics", []);
    assert!(in_use.is_err(), "a topic with sections cannot go");
}

#[test]
fn the_export_writes_every_row_as_a_markdown_tree() {
    let fixture = Fixture::new();
    std::fs::write(fixture.workspace.join("topics/build.md"), BUILD).unwrap();
    let archived = fixture.capture("The build uses `sccache`.");
    let dream = fixture.dream();
    let lease = fixture.claim(&dream);
    dream
        .commit_facts(&lease, &add_fact(&archived), fixture.now())
        .unwrap();
    let pending = fixture.capture("The linker is mold.");

    let out = fixture.root.join("export");
    let counts = export_scope_rows(&fixture.workspace, &out).unwrap();
    assert_eq!(
        counts,
        ScopeRowCounts {
            topics: 1,
            facts: 2,
            retired_facts: 0,
            pending_observations: 1,
            archived_observations: 1,
        }
    );
    assert_eq!(
        std::fs::read_to_string(out.join("topics/build.md")).unwrap(),
        std::fs::read_to_string(fixture.workspace.join("topics/build.md")).unwrap(),
        "an exported topic is the topic as the scope draws it"
    );
    assert!(
        std::fs::read_to_string(out.join(&pending))
            .unwrap()
            .contains("The linker is mold.")
    );
    let archive_path: String = fixture
        .connection()
        .query_row(
            "SELECT archive_path FROM memory_observations WHERE archive_path IS NOT NULL",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        std::fs::read_to_string(out.join(archive_path))
            .unwrap()
            .contains("sccache")
    );
}

#[test]
fn every_scope_under_the_root_is_read_into_rows() {
    let fixture = Fixture::new();
    std::fs::write(fixture.workspace.join("topics/build.md"), BUILD).unwrap();
    std::fs::write(
        fixture.global.join("topics/style.md"),
        "# Style\n\nHow the user wants code written.\n\n## Indentation\n- Every indent is a tab.\n",
    )
    .unwrap();
    std::fs::write(
        fixture.global.join("observations/_inbox/by-hand.md"),
        "# Prefer short answers.\n",
    )
    .unwrap();
    // A directory with no database is no scope.
    std::fs::create_dir_all(fixture.root.join("workspaces/empty/topics")).unwrap();

    assert_eq!(sync_all_scope_rows(&fixture.root, &[], fixture.now()), 2);
    // A scope that was read is read again only for the session that works in it.
    assert_eq!(sync_all_scope_rows(&fixture.root, &[], fixture.now()), 0);
    let own = [fixture.workspace.clone()];
    assert_eq!(sync_all_scope_rows(&fixture.root, &own, fixture.now()), 1);

    let global = open_state(&fixture.global).unwrap().unwrap();
    let facts: i64 = global
        .query_row("SELECT COUNT(*) FROM memory_facts", [], |row| row.get(0))
        .unwrap();
    let notes: i64 = global
        .query_row("SELECT COUNT(*) FROM memory_observations", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!((facts, notes), (1, 1));
    assert_eq!(fixture.count("SELECT COUNT(*) FROM memory_facts"), 1);

    let out = fixture.root.join("export");
    let exported = export_all_scope_rows(&fixture.root, &out, fixture.now()).unwrap();
    let names: Vec<&str> = exported.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["global", "workspaces/ws"]);
    assert!(out.join("global/topics/style.md").is_file());
    assert!(out.join("global/observations/_inbox/by-hand.md").is_file());
    assert!(out.join("workspaces/ws/topics/build.md").is_file());
}

#[test]
fn a_file_the_agent_writes_is_a_row_at_once() {
    use xai_grok_tools::types::memory_v2::MemoryV2Access as _;

    let fixture = Fixture::new();
    let policy = crate::V2MemoryAccessPolicy::new(&fixture.global, &fixture.workspace).unwrap();
    policy
        .write_file(
            &fixture.workspace.join("topics/style.md"),
            b"# Style\n\nHow code is written here.\n\n## Rules\n- Use Rust.\n",
        )
        .unwrap();
    assert_eq!(
        fixture.count("SELECT COUNT(*) FROM memory_facts WHERE statement = 'Use Rust.'"),
        1
    );

    std::fs::remove_file(fixture.workspace.join("topics/style.md")).unwrap();
    sync_scope_rows(&fixture.workspace, fixture.now()).unwrap();
    assert_eq!(
        fixture.count("SELECT COUNT(*) FROM memory_facts WHERE retired_at IS NULL"),
        0,
        "a topic file that is gone retires its facts"
    );
    assert_eq!(fixture.count("SELECT COUNT(*) FROM memory_facts"), 1);
}
