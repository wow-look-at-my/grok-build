// v2_facts_tests.rs holds Fixture.

use std::time::Duration;

use tempfile::TempDir;

use super::*;
use crate::v2::V2MemoryScope;
use crate::v2_consolidation::DreamClaimRequest;
use crate::{
    CaptureOutcomeDraft, CaptureRange, ClaimRequest, ObservationDraft, ObservationType,
    V2CaptureStore, ensure_scope_initialized,
};

struct Fixture {
    _temp: TempDir,
    workspace: PathBuf,
    capture: V2CaptureStore,
    dream: V2ConsolidationStore,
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
        let capture = V2CaptureStore::open(&workspace, V2MemoryScope::Workspace).unwrap();
        let dream =
            V2ConsolidationStore::open(&workspace, V2MemoryScope::Workspace, &global, &workspace)
                .unwrap();
        Self {
            _temp: temp,
            workspace,
            capture,
            dream,
            turn: std::cell::Cell::new(1),
        }
    }

    fn write_topic(&self, slug: &str, text: &str) {
        std::fs::write(self.workspace.join(format!("topics/{slug}.md")), text).unwrap();
    }

    fn topic(&self, slug: &str) -> String {
        std::fs::read_to_string(self.workspace.join(format!("topics/{slug}.md"))).unwrap()
    }

    fn has_topic(&self, slug: &str) -> bool {
        self.workspace.join(format!("topics/{slug}.md")).exists()
    }

    /// One pass: a new observation, a claim, and the input of the claim.
    fn pass(&self, statement: &str) -> (ConsolidationLease, FactInput, PathBuf) {
        let turn = self.turn.get();
        self.turn.set(turn + 1);
        let now = i64::from(turn) * 100;
        self.capture
            .enqueue_with_visibility("session", CaptureRange::try_new(turn, turn).unwrap(), true)
            .unwrap();
        let lease = self
            .capture
            .claim(&ClaimRequest {
                owner: format!("capture-{turn}"),
                now,
                duration: Duration::from_secs(60),
            })
            .unwrap()
            .unwrap();
        let note = self
            .capture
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
            .clone();
        let lease = self
            .dream
            .claim(&DreamClaimRequest {
                owner: format!("dream-{turn}"),
                now: now + 2,
                duration: Duration::from_secs(60),
            })
            .unwrap()
            .unwrap();
        let input = self
            .dream
            .fact_input(&lease, now + 3, DEFAULT_SHOWN_FACT_BYTES)
            .unwrap();
        (lease, input, note)
    }

    fn commit(&self, lease: &ConsolidationLease, operations: &[FactOperation]) {
        self.dream
            .commit_facts(lease, operations, self.now())
            .unwrap();
    }

    fn refusal(&self, lease: &ConsolidationLease, operations: &[FactOperation]) -> String {
        self.dream
            .check_fact_plan(lease, operations)
            .unwrap_err()
            .to_string()
    }

    fn now(&self) -> i64 {
        i64::from(self.turn.get()) * 100 - 50
    }

    fn count(&self, sql: &str) -> i64 {
        self.dream
            .open_state()
            .unwrap()
            .query_row(sql, [], |row| row.get(0))
            .unwrap()
    }
}

fn fact_id(input: &FactInput, text: &str) -> i64 {
    input
        .topics
        .iter()
        .flat_map(|topic| &topic.sections)
        .flat_map(|section| &section.facts)
        .find(|fact| fact.statement.contains(text))
        .unwrap_or_else(|| panic!("no fact holds {text:?}: {:?}", input.topics))
        .fact
}

const BUILD: &str = "# Build\n\nHow the workspace builds.\n\n## Commands\n- `cargo check` \
    compiles one crate.\n- `cargo nextest run` runs the tests.\n";

#[test]
fn a_topic_file_becomes_rows_and_a_plan_adds_one_fact() {
    let fixture = Fixture::new();
    fixture.write_topic("build", BUILD);
    let (lease, input, note) = fixture.pass("The linker is mold, set in .cargo/config.toml.");

    assert_eq!(input.topics.len(), 1);
    assert_eq!(input.topics[0].topic, "build");
    assert_eq!(input.topics[0].summary, "How the workspace builds.");
    assert_eq!(input.topics[0].sections[0].facts.len(), 2);
    assert!(input.other_topics.is_empty());

    fixture.commit(
        &lease,
        &[FactOperation::Add {
            topic: "build".to_owned(),
            section: "Linker".to_owned(),
            statement: "The linker is mold, set in `.cargo/config.toml`.".to_owned(),
            evidence: vec![note.clone()],
        }],
    );

    assert_eq!(
        fixture.topic("build"),
        format!("{BUILD}\n## Linker\n- The linker is mold, set in `.cargo/config.toml`.\n")
    );
    assert_eq!(
        fixture.count("SELECT COUNT(*) FROM memory_fact_sources"),
        1,
        "the new fact names the note it came from"
    );
    assert!(
        !fixture.workspace.join(&note).exists(),
        "the note is archived"
    );
}

#[test]
fn a_fact_leaves_a_topic_only_when_a_row_says_so() {
    let fixture = Fixture::new();
    fixture.write_topic("build", BUILD);
    let (lease, input, note) = fixture.pass("Tests run with `cargo test --workspace` now.");
    let check = fact_id(&input, "cargo check");
    let nextest = fact_id(&input, "nextest");

    fixture.commit(
        &lease,
        &[FactOperation::Replace {
            fact: nextest,
            statement: "`cargo test --workspace` runs the tests.".to_owned(),
            evidence: vec![note],
        }],
    );

    let text = fixture.topic("build");
    assert!(text.contains("- `cargo check` compiles one crate.\n- `cargo test --workspace`"));
    assert!(!text.contains("nextest"));
    assert_eq!(
        fixture.count(&format!(
            "SELECT COUNT(*) FROM memory_facts
             WHERE fact_id = {nextest} AND retired_at IS NOT NULL AND replaced_by IS NOT NULL"
        )),
        1,
        "the old text stays as a retired row"
    );
    assert_eq!(
        fixture.count(&format!(
            "SELECT COUNT(*) FROM memory_facts WHERE fact_id = {check} AND retired_at IS NULL"
        )),
        1
    );
}

#[test]
fn a_merge_moves_every_fact_and_the_old_name_leads_to_the_new_topic() {
    let fixture = Fixture::new();
    fixture.write_topic("build", BUILD);
    fixture.write_topic(
        "linking",
        "# Linking\n\nHow the binary links.\n\n## Commands\n- `cargo check` compiles one \
         crate.\n\n## Linker\n- The linker is mold.\n",
    );
    let (lease, _, note) = fixture.pass("Linking is a part of the build.");
    fixture.commit(
        &lease,
        &[FactOperation::Merge {
            sources: vec!["linking".to_owned()],
            topic: "build".to_owned(),
            evidence: vec![note],
        }],
    );

    assert!(!fixture.has_topic("linking"));
    let text = fixture.topic("build");
    assert!(
        text.contains("## Linker\n- The linker is mold.\n"),
        "{text}"
    );
    assert_eq!(
        text.matches("`cargo check` compiles one crate.").count(),
        1,
        "a fact both topics state is kept one time: {text}"
    );
    assert_eq!(fixture.count("SELECT COUNT(*) FROM memory_topics"), 1);

    let (lease, _, note) = fixture.pass("The link step uses `-fuse-ld=mold`.");
    fixture.commit(
        &lease,
        &[FactOperation::Add {
            topic: "linking".to_owned(),
            section: "Linker".to_owned(),
            statement: "The link step passes `-fuse-ld=mold`.".to_owned(),
            evidence: vec![note],
        }],
    );
    assert!(!fixture.has_topic("linking"));
    assert!(fixture.topic("build").contains("`-fuse-ld=mold`"));
}

#[test]
fn a_new_topic_gets_a_file_with_its_first_fact() {
    let fixture = Fixture::new();
    let (lease, input, note) =
        fixture.pass("Releases are cut from `master` by the `release.sh` script.");
    assert!(input.topics.is_empty());

    let add = FactOperation::Add {
        topic: "releases".to_owned(),
        section: "Flow".to_owned(),
        statement: "`release.sh` cuts a release from `master`.".to_owned(),
        evidence: vec![note.clone()],
    };
    let refusal = fixture.refusal(&lease, std::slice::from_ref(&add));
    assert!(refusal.contains("does not exist"), "{refusal}");
    let refusal = fixture.refusal(
        &lease,
        &[FactOperation::Topic {
            topic: "Releases/One".to_owned(),
            title: "Releases".to_owned(),
            summary: "How a release is cut.".to_owned(),
            evidence: vec![note.clone()],
        }],
    );
    assert!(refusal.contains("topic"), "{refusal}");

    fixture.commit(
        &lease,
        &[
            FactOperation::Topic {
                topic: "releases".to_owned(),
                title: "Releases".to_owned(),
                summary: "How a release is cut.".to_owned(),
                evidence: vec![note],
            },
            add,
        ],
    );
    assert_eq!(
        fixture.topic("releases"),
        "# Releases\n\nHow a release is cut.\n\n## Flow\n- `release.sh` cuts a release from \
         `master`.\n"
    );
}

#[test]
fn a_plan_changes_only_a_fact_it_was_shown() {
    let fixture = Fixture::new();
    fixture.write_topic("build", BUILD);
    let (lease, input, note) = fixture.pass("The build uses `sccache`.");
    let check = fact_id(&input, "cargo check");

    let refusal = fixture.refusal(
        &lease,
        &[FactOperation::Retire {
            fact: check + 1000,
            evidence: vec![note.clone()],
        }],
    );
    assert!(refusal.contains("not a fact of the input"), "{refusal}");

    // The same id in operations: the second one names a fact that is retired.
    let refusal = fixture.refusal(
        &lease,
        &[
            FactOperation::Retire {
                fact: check,
                evidence: vec![note.clone()],
            },
            FactOperation::Replace {
                fact: check,
                statement: "`cargo check -p <crate>` compiles one crate.".to_owned(),
                evidence: vec![note],
            },
        ],
    );
    assert!(refusal.contains("not a fact of the input"), "{refusal}");
    assert_eq!(
        fixture.topic("build"),
        BUILD,
        "a refused plan writes nothing"
    );
    assert_eq!(
        fixture.count("SELECT COUNT(*) FROM memory_facts WHERE retired_at IS NOT NULL"),
        0,
        "a refused plan changes no row"
    );
}

#[test]
fn a_plan_retires_a_small_share_of_what_it_was_shown() {
    let fixture = Fixture::new();
    let mut text = "# Notes\n\nNotes of the work.\n\n## Items\n".to_owned();
    for index in 0..8 {
        text.push_str(&format!("- Item {index} holds value_{index}.\n"));
    }
    fixture.write_topic("notes", &text);
    let (lease, input, note) = fixture.pass("Items 0 to 3 are done.");
    let retire = |count: usize| -> Vec<FactOperation> {
        (0..count)
            .map(|index| FactOperation::Retire {
                fact: fact_id(&input, &format!("value_{index}")),
                evidence: vec![note.clone()],
            })
            .collect()
    };

    let refusal = fixture.refusal(&lease, &retire(4));
    assert!(refusal.contains("retires 4 facts"), "{refusal}");
    fixture.commit(&lease, &retire(3));
    let text = fixture.topic("notes");
    assert!(
        !text.contains("value_2") && text.contains("value_3"),
        "{text}"
    );
}

#[test]
fn a_statement_that_is_not_a_fact_is_refused() {
    let fixture = Fixture::new();
    fixture.write_topic("build", BUILD);
    let long = format!("`cargo check` {}", "compiles one crate and ".repeat(20));
    fixture.write_topic(
        "long",
        &format!("# Long\n\nA long fact.\n\n## One\n- {long}\n"),
    );
    let (lease, input, note) = fixture.pass("The build uses `sccache`.");
    let add = |statement: &str| FactOperation::Add {
        topic: "build".to_owned(),
        section: "Commands".to_owned(),
        statement: statement.to_owned(),
        evidence: vec![note.clone()],
    };

    for statement in [
        "[unchanged]",
        "TODO",
        "   ",
        "## Cache\nThe build uses sccache.",
    ] {
        let refusal = fixture.refusal(&lease, &[add(statement)]);
        assert!(refusal.contains("statement"), "{statement:?}: {refusal}");
    }
    let refusal = fixture.refusal(
        &lease,
        &[FactOperation::Replace {
            fact: fact_id(&input, "compiles one crate and"),
            statement: "`cargo check`.".to_owned(),
            evidence: vec![note],
        }],
    );
    assert!(refusal.contains("Repeat every part"), "{refusal}");
}

#[test]
fn a_no_change_holds_only_for_a_note_the_rows_state() {
    let fixture = Fixture::new();
    fixture.write_topic("build", BUILD);
    let (lease, _, note) = fixture.pass("The cache lives in `target/sccache_v3`.");
    let refusal = fixture.refusal(
        &lease,
        &[FactOperation::NoChange {
            evidence: vec![note.clone()],
        }],
    );
    assert!(refusal.contains("no topic holds"), "{refusal}");

    // A fact the topic states already is not written a second time.
    fixture.commit(
        &lease,
        &[
            FactOperation::Add {
                topic: "build".to_owned(),
                section: "Cache".to_owned(),
                statement: "The cache lives in `target/sccache_v3`.".to_owned(),
                evidence: vec![note.clone()],
            },
            FactOperation::Add {
                topic: "build".to_owned(),
                section: "Commands".to_owned(),
                statement: "`cargo  check` compiles one crate.".to_owned(),
                evidence: vec![note],
            },
        ],
    );
    let text = fixture.topic("build");
    assert_eq!(text.matches("compiles one crate").count(), 1, "{text}");
    assert!(text.contains("sccache_v3"));
}

#[test]
fn a_file_changed_by_hand_is_read_into_the_rows_again() {
    let fixture = Fixture::new();
    fixture.write_topic("build", BUILD);
    let (lease, input, note) = fixture.pass("The build uses `sccache`.");
    let check = fact_id(&input, "cargo check");
    let nextest = fact_id(&input, "nextest");
    fixture.commit(
        &lease,
        &[FactOperation::Add {
            topic: "build".to_owned(),
            section: "Cache".to_owned(),
            statement: "The build uses `sccache`.".to_owned(),
            evidence: vec![note],
        }],
    );

    // A person drops one fact and writes another.
    let edited = fixture.topic("build").replace(
        "- `cargo nextest run` runs the tests.\n",
        "- `make test` runs the tests.\n",
    );
    fixture.write_topic("build", &edited);
    let (lease, input, note) = fixture.pass("The cache holds `sccache` objects.");

    assert_eq!(
        fact_id(&input, "cargo check"),
        check,
        "a kept fact keeps its row"
    );
    assert_ne!(fact_id(&input, "make test"), nextest);
    assert_eq!(
        fixture.count(&format!(
            "SELECT COUNT(*) FROM memory_facts
             WHERE fact_id = {nextest} AND retired_at IS NOT NULL AND retired_by IS NULL"
        )),
        1,
        "the dropped fact is retired, not deleted"
    );

    // A file that is gone retires its facts and keeps their rows.
    fixture
        .dream
        .fail_retryable(&lease, fixture.now(), "test")
        .unwrap();
    let _ = note;
    std::fs::remove_file(fixture.workspace.join("topics/build.md")).unwrap();
    let (_, input, _) = fixture.pass("The cache holds `sccache` objects.");
    assert!(input.topics.is_empty());
    assert_eq!(
        fixture.count("SELECT COUNT(*) FROM memory_facts WHERE retired_at IS NULL"),
        0
    );
    assert!(fixture.count("SELECT COUNT(*) FROM memory_facts") >= 4);
}

#[test]
fn the_database_refuses_a_row_that_breaks_the_structure() {
    let fixture = Fixture::new();
    fixture.write_topic("build", BUILD);
    let _ = fixture.pass("The build uses `sccache`.");
    let connection = fixture.dream.open_state().unwrap();

    let no_section = connection.execute(
        "INSERT INTO memory_facts(section_id, statement, style, position, created_at)
         VALUES (987654, 'A fact with no section.', 'bullet', 0, 1)",
        [],
    );
    assert!(no_section.is_err(), "a fact must belong to a section");
    let empty = connection.execute(
        "INSERT INTO memory_facts(section_id, statement, style, position, created_at)
         SELECT section_id, '   ', 'bullet', 9, 1 FROM memory_sections LIMIT 1",
        [],
    );
    assert!(empty.is_err(), "a fact must hold text");
    let in_use = connection.execute("DELETE FROM memory_sections", []);
    assert!(in_use.is_err(), "a section with facts cannot go");
    let unknown_operation = connection.execute(
        "UPDATE memory_facts SET retired_at = 1, retired_by = 'no-such-operation'",
        [],
    );
    assert!(
        unknown_operation.is_err(),
        "a retirement names a real operation"
    );
}

#[test]
fn a_scope_over_the_budget_shows_the_topics_the_notes_name() {
    let fixture = Fixture::new();
    for (slug, marker) in [
        ("alpha", "alphaword"),
        ("bravo", "bravoword"),
        ("charlie", "charlieword"),
    ] {
        let mut text = format!("# {slug}\n\nThe {slug} notes.\n\n## Items\n");
        for index in 0..1800 {
            text.push_str(&format!(
                "- The {marker} item {index} keeps its own value and its own long description.\n"
            ));
        }
        fixture.write_topic(slug, &text);
    }
    let (lease, input, note) = fixture.pass("The charlieword item 7 moved to `items/seven.md`.");

    let shown: Vec<&str> = input
        .topics
        .iter()
        .map(|topic| topic.topic.as_str())
        .collect();
    assert!(shown.contains(&"charlie"), "{shown:?}");
    assert_eq!(input.topics.len() + input.other_topics.len(), 3);
    let listed = input
        .other_topics
        .first()
        .expect("one topic is listed by name");
    assert_eq!(listed.facts, 1800);
    assert_eq!(listed.sections, ["Items"]);

    // A topic listed by name takes a new fact. Its own facts are out of reach.
    let hidden: i64 = fixture.count(&format!(
        "SELECT f.fact_id FROM memory_facts f
         JOIN memory_sections s ON s.section_id = f.section_id
         JOIN memory_topics t ON t.topic_id = s.topic_id
         WHERE t.slug = '{}' LIMIT 1",
        listed.topic
    ));
    let refusal = fixture.refusal(
        &lease,
        &[FactOperation::Retire {
            fact: hidden,
            evidence: vec![note.clone()],
        }],
    );
    assert!(refusal.contains("not a fact of the input"), "{refusal}");
    let listed = listed.topic.clone();
    fixture.commit(
        &lease,
        &[FactOperation::Add {
            topic: listed.clone(),
            section: "Items".to_owned(),
            statement: "The charlieword item 7 moved to `items/seven.md`.".to_owned(),
            evidence: vec![note],
        }],
    );
    let text = fixture.topic(&listed);
    assert!(text.ends_with("moved to `items/seven.md`.\n"));
    assert_eq!(
        text.lines().filter(|line| line.starts_with("- ")).count(),
        1801
    );
}

#[test]
fn a_plan_that_is_committed_is_not_applied_a_second_time() {
    let fixture = Fixture::new();
    fixture.write_topic("build", BUILD);
    let (lease, _, note) = fixture.pass("The build uses `sccache`.");
    let plan = [FactOperation::Add {
        topic: "build".to_owned(),
        section: "Cache".to_owned(),
        statement: "The build uses `sccache`.".to_owned(),
        evidence: vec![note],
    }];
    fixture.commit(&lease, &plan);
    let again = fixture
        .dream
        .commit_facts(&lease, &plan, fixture.now())
        .unwrap();
    assert_eq!(again.status, ConsolidationStatus::Reconciled);
    assert_eq!(fixture.topic("build").matches("sccache").count(), 1);
}

#[test]
fn a_plan_does_not_overwrite_a_file_that_changed_during_the_pass() {
    let fixture = Fixture::new();
    fixture.write_topic("build", BUILD);
    let (lease, _, note) = fixture.pass("The build uses `sccache`.");
    let plan = [FactOperation::Add {
        topic: "build".to_owned(),
        section: "Cache".to_owned(),
        statement: "The build uses `sccache`.".to_owned(),
        evidence: vec![note],
    }];

    // The file changes after the pass read it and before the plan arrives.
    let edited = format!("{BUILD}- `make lint` runs the linters.\n");
    fixture.write_topic("build", &edited);
    let refusal = fixture
        .dream
        .commit_facts(&lease, &plan, fixture.now())
        .unwrap_err();
    assert!(
        matches!(refusal, V2ConsolidationError::Conflict(_)),
        "{refusal}"
    );
    assert_eq!(fixture.topic("build"), edited, "the edit is still there");

    // The next pass reads the edit and then takes the same plan.
    fixture
        .dream
        .fail_retryable(&lease, fixture.now(), "test")
        .unwrap();
    let lease = fixture
        .dream
        .claim(&DreamClaimRequest {
            owner: "dream-again".to_owned(),
            now: fixture.now(),
            duration: Duration::from_secs(60),
        })
        .unwrap()
        .unwrap();
    fixture
        .dream
        .fact_input(&lease, fixture.now(), DEFAULT_SHOWN_FACT_BYTES)
        .unwrap();
    fixture.commit(&lease, &plan);
    let text = fixture.topic("build");
    assert!(
        text.contains("make lint") && text.contains("sccache"),
        "{text}"
    );
}
