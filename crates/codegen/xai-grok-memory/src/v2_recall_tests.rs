// v2_recall_tests.rs holds CrowdedProvider.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use tempfile::TempDir;

use super::*;
use crate::v2::ensure_scope_initialized;

struct Fixture {
    _temp: TempDir,
    global: PathBuf,
    workspace: PathBuf,
}

fn fixture() -> Fixture {
    let temp = TempDir::new().unwrap();
    let global = temp.path().join("global");
    let workspace = temp.path().join("workspace");
    ensure_scope_initialized(temp.path(), &global, V2MemoryScope::Global).unwrap();
    ensure_scope_initialized(temp.path(), &workspace, V2MemoryScope::Workspace).unwrap();
    Fixture {
        _temp: temp,
        global,
        workspace,
    }
}

impl Fixture {
    fn recall(&self, config: V2RecallConfig) -> V2Recall {
        V2Recall::new(&self.global, &self.workspace, config)
    }
}

fn write(dir: &Path, relative: &str, content: &str) -> PathBuf {
    let path = dir.join(relative);
    std::fs::write(&path, content).unwrap();
    path
}

fn seed_topics(dir: &Path) {
    write(
        dir,
        "topics/build.md",
        "# Build cache\nThese memory notes cover the build.\n\n## Sccache\nThe sccache daemon stores compiled artifacts keyed by the rustc hash.\n",
    );
    write(
        dir,
        "topics/cooking.md",
        "# Cooking\nThese memory notes cover recipes.\n\n## Sourdough\nThe sourdough starter needs flour and water daily.\n",
    );
    write(
        dir,
        "topics/editor.md",
        "# Editor\nThese memory notes cover the editor.\n\n## Keymaps\nVim keymaps use the leader key for buffers.\n",
    );
}

fn observation(statement: &str, keywords: &[&str], aliases: &[&str], body: Option<&str>) -> String {
    let mut rendered = format!(
        "---\nschema_version: 2\ntype: project\ntopic_hint: \"capture\"\nkeywords: {}\n\
         aliases: {}\nsession_id: \"sess-zebrafish-4471\"\nfrom_turn: 1\nthrough_turn: 2\n\
         extraction_model: \"grok-extractor-quasar\"\nprompt_version: \"v7\"\ncreated_at: 5\n\
         job_id: \"job-marmalade\"\nobservation_ordinal: 1\nobservation_count: 1\n---\n\n# {statement}\n",
        serde_json::to_string(keywords).unwrap(),
        serde_json::to_string(aliases).unwrap(),
    );
    if let Some(body) = body {
        rendered.push('\n');
        rendered.push_str(body);
        rendered.push('\n');
    }
    rendered
}

fn top(outcome: &V2RecallOutcome) -> &V2RecallHit {
    outcome.hits.first().unwrap()
}

async fn lexical(recall: &V2Recall, query: &str) -> V2RecallOutcome {
    recall.recall(query, None, &HashSet::new()).await.unwrap()
}

#[tokio::test]
async fn topic_matching_two_distinctive_terms_is_returned() {
    let fixture = fixture();
    seed_topics(&fixture.workspace);
    let recall = fixture.recall(V2RecallConfig::default());

    let outcome = lexical(&recall, "why does sccache rebuild after a rustc upgrade").await;

    assert_eq!(outcome.mode, V2RecallMode::Lexical);
    assert_eq!(outcome.corpus_chunks, 3);
    assert_eq!(outcome.hits.len(), 1, "{:?}", outcome.hits);
    let hit = top(&outcome);
    assert_eq!(hit.kind, V2RecallKind::Topic);
    assert_eq!(hit.title, "Build cache");
    assert_eq!(hit.path, fixture.workspace.join("topics/build.md"));
    assert_eq!(hit.matched_terms, vec!["rustc", "sccache"]);
    assert!(!hit.is_semantic);
    assert!(hit.score > 0.0 && hit.score <= 1.0);
    assert_eq!((hit.start_line, hit.end_line), (1, 5));
    assert_eq!(hit.key.len(), 16);
}

#[tokio::test]
async fn one_shared_term_does_not_qualify() {
    let fixture = fixture();
    seed_topics(&fixture.workspace);
    let recall = fixture.recall(V2RecallConfig::default());

    let outcome = lexical(&recall, "the sourdough compiler").await;

    assert!(outcome.hits.is_empty(), "{:?}", outcome.hits);
}

#[tokio::test]
async fn terms_in_every_chunk_carry_no_weight() {
    let fixture = fixture();
    seed_topics(&fixture.workspace);
    let recall = fixture.recall(V2RecallConfig::default());

    let outcome = lexical(&recall, "memory notes cover").await;

    assert!(outcome.hits.is_empty(), "{:?}", outcome.hits);
}

#[tokio::test]
async fn observation_frontmatter_terms_are_searchable_but_bookkeeping_is_not() {
    let fixture = fixture();
    seed_topics(&fixture.workspace);
    let path = write(
        &fixture.workspace,
        "observations/_inbox/obs.md",
        &observation(
            "Releases ship on Thursdays",
            &["cadence", "weekly_train"],
            &["shipday"],
            None,
        ),
    );
    let recall = fixture.recall(V2RecallConfig::default());

    let outcome = lexical(&recall, "what is the cadence of the weekly train shipday").await;
    assert_eq!(outcome.hits.len(), 1, "{:?}", outcome.hits);
    assert_eq!(top(&outcome).path, path);
    assert_eq!(top(&outcome).kind, V2RecallKind::Observation);
    assert_eq!(
        top(&outcome).matched_terms,
        vec!["cadence", "shipday", "train", "weekly"]
    );

    let outcome = lexical(
        &recall,
        "sess-zebrafish-4471 grok-extractor-quasar job-marmalade schema_version observation_ordinal",
    )
    .await;
    assert!(outcome.hits.is_empty(), "{:?}", outcome.hits);
}

#[tokio::test]
async fn an_observation_of_the_asking_session_is_never_returned() {
    let fixture = fixture();
    seed_topics(&fixture.workspace);
    let path = write(
        &fixture.workspace,
        "observations/_inbox/obs.md",
        &observation(
            "Releases ship on Thursdays",
            &["cadence", "weekly_train"],
            &["shipday"],
            None,
        ),
    );
    let recall = fixture.recall(V2RecallConfig::default());
    let text = "what is the cadence of the weekly train shipday";
    let asked_by = |session_id| V2RecallQuery {
        text,
        focus: Some(text),
        session_id: Some(session_id),
        conversation_start: None,
        mid_task: false,
        judged: false,
        loaded: None,
    };

    // The observation fixture names this session as its source.
    let own = recall
        .recall(asked_by("sess-zebrafish-4471"), None, &HashSet::new())
        .await
        .unwrap();
    assert!(
        own.hits.is_empty(),
        "a note captured from this conversation repeats it: {:?}",
        own.hits
    );

    let other = recall
        .recall(asked_by("sess-another"), None, &HashSet::new())
        .await
        .unwrap();
    assert_eq!(top(&other).path, path);
}

#[tokio::test]
async fn a_topic_written_since_the_conversation_began_is_never_returned() {
    let fixture = fixture();
    seed_topics(&fixture.workspace);
    let text = "keep my trailing newline rule";
    let asked_since = |conversation_start| V2RecallQuery {
        text,
        focus: Some(text),
        session_id: Some("sess-asking"),
        conversation_start: Some(conversation_start),
        mid_task: false,
        judged: false,
        loaded: None,
    };
    let recall = fixture.recall(V2RecallConfig::default());
    let before_the_write = SystemTime::now() - Duration::from_secs(60);

    // Consolidation writes this topic from the conversation's own observations. It names no session.
    let path = write(
        &fixture.workspace,
        "topics/trailing-newline.md",
        "# Trailing newline rule\nEvery text file ends with a trailing newline.\n",
    );

    let same_conversation = recall
        .recall(asked_since(before_the_write), None, &HashSet::new())
        .await
        .unwrap();
    assert!(
        same_conversation.hits.is_empty(),
        "the topic repeats what this conversation just said: {:?}",
        same_conversation.hits
    );

    let later_conversation = recall
        .recall(
            asked_since(SystemTime::now() + Duration::from_secs(60)),
            None,
            &HashSet::new(),
        )
        .await
        .unwrap();
    assert_eq!(top(&later_conversation).path, path);
}

#[tokio::test]
async fn words_that_only_the_body_shares_do_not_recall_a_note() {
    let fixture = fixture();
    seed_topics(&fixture.workspace);
    let path = write(
        &fixture.workspace,
        "topics/fonts.md",
        "# Glyph shaping\nThe harfbuzz shaper renders ligatures through the freetype rasterizer.\n",
    );
    let recall = fixture.recall(V2RecallConfig::default());

    let body_only = lexical(&recall, "harfbuzz freetype rasterizer ligatures").await;
    assert!(body_only.hits.is_empty(), "{:?}", body_only.hits);

    let names_subject = lexical(&recall, "glyph shaping with harfbuzz").await;
    assert_eq!(top(&names_subject).path, path);
}

/// Notes the way a repository's memory holds them: a title, headings, and facts in the body.
fn seed_repository_notes(fixture: &Fixture) {
    for (name, content) in [
        (
            "build",
            "# Build\n\n## Prerequisites\nA Linux build needs mold and protoc. Install both before the first cargo check.\n\n\
             ## Compile cache\nCI has no compile cache, so every job compiles the whole dependency graph.\n",
        ),
        (
            "testing",
            "# Testing\n\n## Integration tests\nThe integration tests of a crate build as one binary, tests/it/main.rs. Run them with nextest and select a test by module path.\n",
        ),
        (
            "release",
            "# Release\n\n## Version stamping\nThe release version is stamped at link time. The darwin binary is compiled on Linux and linked on macOS.\n",
        ),
        (
            "sandbox",
            "# Sandbox jail\n\n## Landlock\nThe jail denies every write but /dev/null. Landlock on Linux, sandbox-exec on macOS. Fix a failing write by adding the path to the allow list.\n",
        ),
    ] {
        write(&fixture.workspace, &format!("topics/{name}.md"), content);
    }
    for (name, content) in [
        (
            "preferences",
            "# Preferences\n\n## Code style\nThe user wants tabs for indentation and short comments in present tense. Rename a function only when asked.\n\n\
             ## Workflow\nThe user wants a commit and a push after every change, and never a force push. Undo a change with a revert.\n",
        ),
        (
            "git",
            "# Git workflow\n\n## Branches\nOne branch for each session. Pull requests are squashed on merge. Run the checks before a push.\n",
        ),
    ] {
        write(&fixture.global, &format!("topics/{name}.md"), content);
    }
}

#[tokio::test]
async fn everyday_prompts_recall_no_note() {
    let fixture = fixture();
    seed_repository_notes(&fixture);
    let recall = fixture.recall(V2RecallConfig::default());

    for prompt in [
        "yes, go ahead",
        "continue",
        "why is this failing?",
        "fix it and run it again",
        "make it faster",
        "undo that last change",
        "what does this function do?",
        "add a test for that function",
        "rename this function to something better",
        "ok, commit and push the change",
        "fix the failing write in the parser",
        "the binary crashes on Linux after the last change",
    ] {
        let outcome = lexical(&recall, prompt).await;
        assert!(
            outcome.hits.is_empty(),
            "`{prompt}` names no note's subject, and recalled {:?}",
            outcome
                .hits
                .iter()
                .map(|hit| (&hit.title, &hit.matched_terms))
                .collect::<Vec<_>>()
        );
    }
}

fn mid_task(text: &str) -> V2RecallQuery<'_> {
    V2RecallQuery {
        mid_task: true,
        ..V2RecallQuery::from(text)
    }
}

/// What a model writes between tool calls. It shares the repository's words with every note.
#[tokio::test]
async fn model_narration_mid_task_recalls_no_note() {
    let fixture = fixture();
    seed_repository_notes(&fixture);
    let recall = fixture.recall(V2RecallConfig::default());

    for text in [
        "Let me look at the failing test first.",
        "I'll run the build again to check the change.",
        "The function returns early when the list is empty. I'll add a test for that.",
        "Now I'll commit the change and push it.",
        "The write in the parser fails on Linux. Let me read the file.",
        "I'll check the tests for this crate.",
        "The release notes need a line for this fix.",
        "Let me search for where the sandbox is set up.",
    ] {
        let outcome = recall
            .recall(mid_task(text), None, &HashSet::new())
            .await
            .unwrap();
        assert!(
            outcome.hits.is_empty(),
            "`{text}` is narration, and recalled {:?}",
            outcome
                .hits
                .iter()
                .map(|hit| (&hit.title, &hit.matched_terms))
                .collect::<Vec<_>>()
        );
    }
}

/// Model text that names a note's subject in a couple of words of its title or headings recalls that note, and only it.
#[tokio::test]
async fn model_text_that_names_a_subject_mid_task_recalls_that_note() {
    let fixture = fixture();
    seed_repository_notes(&fixture);
    let recall = fixture.recall(V2RecallConfig::default());

    for (text, file) in [
        (
            "The Landlock sandbox jail denies this write to /dev/null. I need the allow list.",
            "sandbox.md",
        ),
        (
            "The version stamping happens at release link time on macOS, so I'll check the release step.",
            "release.md",
        ),
        (
            "I'll check the integration tests for this crate in tests/it/main.rs.",
            "testing.md",
        ),
    ] {
        let outcome = recall
            .recall(mid_task(text), None, &HashSet::new())
            .await
            .unwrap();
        assert_eq!(outcome.hits.len(), 1, "`{text}`: {:?}", outcome.hits);
        assert!(
            top(&outcome).path.ends_with(file),
            "`{text}`: {:?}",
            outcome.hits
        );
    }
}

#[tokio::test]
async fn a_prompt_that_names_a_notes_subject_recalls_that_note() {
    let fixture = fixture();
    seed_repository_notes(&fixture);
    let recall = fixture.recall(V2RecallConfig::default());

    for (prompt, file) in [
        ("run the integration tests with nextest", "testing.md"),
        ("the landlock sandbox denies my write", "sandbox.md"),
        ("where is the release version stamped?", "release.md"),
        (
            "what is my preferred code style for indentation?",
            "preferences.md",
        ),
    ] {
        let outcome = lexical(&recall, prompt).await;
        let first = outcome.hits.first().map(|hit| hit.path.clone());
        assert!(
            first.as_ref().is_some_and(|path| path.ends_with(file)),
            "`{prompt}` must recall {file} first, got {:?}",
            outcome.hits
        );
    }
}

#[tokio::test]
async fn a_file_is_returned_one_time_for_a_conversation() {
    let fixture = fixture();
    seed_topics(&fixture.workspace);
    let filler = "The mirror keeps one bucket for each region. ".repeat(30);
    let path = write(
        &fixture.workspace,
        "topics/mirror.md",
        &format!(
            "# Sccache mirror\n\n## Upload\nThe zanzibar walrus uploads objects. {filler}\n\n\
             ## Eviction\nThe quokka pelican names each object. {filler}\n"
        ),
    );
    let recall = fixture.recall(V2RecallConfig {
        max_hits: 8,
        ..V2RecallConfig::default()
    });
    // Each section holds words of its own, so more than one chunk of the file qualifies.
    let query = "sccache mirror zanzibar walrus quokka pelican";

    let first = lexical(&recall, query).await;
    assert!(first.corpus_chunks > 4, "the file must hold several chunks");
    let from_file: Vec<&V2RecallHit> = first.hits.iter().filter(|hit| hit.path == path).collect();
    assert_eq!(from_file.len(), 1, "{:?}", first.hits);

    let seen: HashSet<String> = first.hits.iter().map(|hit| hit.key.clone()).collect();
    let second = recall.recall(query, None, &seen).await.unwrap();
    assert!(
        second.hits.iter().all(|hit| hit.path != path),
        "the first reminder named the file: {:?}",
        second.hits
    );
}

#[tokio::test]
async fn observation_hit_has_statement_title_and_real_line_range() {
    let fixture = fixture();
    seed_topics(&fixture.workspace);
    let content = observation(
        "Releases ship on Thursdays",
        &["cadence"],
        &[],
        Some("The release   \n\n\n\ntrain leaves at noon."),
    );
    write(&fixture.workspace, "observations/_inbox/obs.md", &content);
    let recall = fixture.recall(V2RecallConfig::default());

    let outcome = lexical(&recall, "releases thursdays").await;

    assert_eq!(outcome.hits.len(), 1, "{:?}", outcome.hits);
    let hit = top(&outcome);
    assert_eq!(hit.title, "Releases ship on Thursdays");
    assert_eq!(
        hit.snippet,
        "# Releases ship on Thursdays\n\nThe release\n\ntrain leaves at noon."
    );
    let lines: Vec<&str> = content.lines().collect();
    let frontmatter_lines = lines
        .iter()
        .skip(1)
        .position(|line| *line == "---")
        .unwrap()
        + 2;
    assert!(hit.start_line > frontmatter_lines);
    assert_eq!(
        lines.get(hit.start_line - 1),
        Some(&"# Releases ship on Thursdays")
    );
    assert_eq!(lines.get(hit.end_line - 1), Some(&"train leaves at noon."));
    assert_eq!(hit.end_line, lines.len());
}

#[tokio::test]
async fn snippet_is_cut_on_a_char_boundary() {
    let fixture = fixture();
    seed_topics(&fixture.workspace);
    write(
        &fixture.workspace,
        "topics/unicode.md",
        "# Glyphs\nÆther ünïcödé glyphs render through the harfbuzz shaper ééééééééé.\n",
    );
    let recall = fixture.recall(V2RecallConfig {
        snippet_chars: 12,
        ..V2RecallConfig::default()
    });

    let outcome = lexical(&recall, "glyphs harfbuzz shaper").await;

    assert_eq!(outcome.hits.len(), 1);
    // The cut falls between lines: the long line does not fit, so none of it is shown.
    assert_eq!(top(&outcome).snippet, "# Glyphs\n…");

    // A single line over the whole budget is cut inside it, on a character.
    assert_eq!(super::snippet("Æther ünïcödé glyphs", 6), "Æther…");
    assert_eq!(
        super::snippet("first line\nsecond line\nthird line", 24),
        "first line\nsecond line\n…"
    );
}

#[tokio::test]
async fn seen_keys_are_skipped_without_using_up_max_hits() {
    let fixture = fixture();
    seed_topics(&fixture.workspace);
    write(
        &fixture.workspace,
        "topics/build2.md",
        "# Remote sccache\nThe sccache bucket shares artifacts; rustc upgrades invalidate it.\n",
    );
    let recall = fixture.recall(V2RecallConfig {
        max_hits: 1,
        ..V2RecallConfig::default()
    });

    let first = lexical(&recall, "sccache rustc artifacts").await;
    assert_eq!(first.hits.len(), 1);
    let seen: HashSet<String> = first.hits.iter().map(|hit| hit.key.clone()).collect();

    let second = recall
        .recall("sccache rustc artifacts", None, &seen)
        .await
        .unwrap();
    assert_eq!(second.hits.len(), 1);
    assert_ne!(top(&second).key, top(&first).key);
    assert_ne!(top(&second).path, top(&first).path);
}

#[tokio::test]
async fn edited_file_gets_a_new_key_and_deleted_file_leaves_the_corpus() {
    let fixture = fixture();
    seed_topics(&fixture.workspace);
    let path = write(
        &fixture.workspace,
        "topics/deploy.md",
        "# Deploy\nThe canary rollout uses helm charts.\n",
    );
    let recall = fixture.recall(V2RecallConfig::default());

    let before = lexical(&recall, "deploy canary helm").await;
    assert_eq!(before.hits.len(), 1);
    assert_eq!(before.corpus_chunks, 4);

    std::fs::write(
        &path,
        "# Deploy\nThe blue green rollout now uses kustomize overlays and argocd.\n",
    )
    .unwrap();
    let after = lexical(&recall, "deploy kustomize argocd").await;
    assert_eq!(after.hits.len(), 1);
    assert_ne!(top(&after).key, top(&before).key);
    assert!(lexical(&recall, "deploy canary helm").await.hits.is_empty());

    std::fs::remove_file(&path).unwrap();
    let gone = lexical(&recall, "deploy kustomize argocd").await;
    assert!(gone.hits.is_empty());
    assert_eq!(gone.corpus_chunks, 3);
}

#[tokio::test]
async fn hidden_observation_is_never_returned() {
    let fixture = fixture();
    seed_topics(&fixture.workspace);
    crate::V2CaptureStore::open(&fixture.workspace, V2MemoryScope::Workspace).unwrap();
    write(
        &fixture.workspace,
        "observations/_inbox/hidden.md",
        "# Hidden secret about the flamingo ledger\n",
    );
    let visible = write(
        &fixture.workspace,
        "observations/_inbox/visible.md",
        "# Visible note about the flamingo ledger\n",
    );
    let state_path = fixture.workspace.join("memory_state.sqlite");
    let connection = xai_sqlite_journal::JournalMode::for_db_path(&state_path)
        .open(&state_path)
        .unwrap();
    connection
        .execute(
            "INSERT INTO memory_v2_hidden_observations(relative_path)
             VALUES ('observations/_inbox/hidden.md')",
            [],
        )
        .unwrap();
    drop(connection);
    let recall = fixture.recall(V2RecallConfig::default());

    let outcome = lexical(&recall, "flamingo ledger").await;

    assert_eq!(outcome.corpus_chunks, 4);
    assert_eq!(outcome.hits.len(), 1, "{:?}", outcome.hits);
    assert_eq!(top(&outcome).path, visible);
}

struct TestProvider {
    texts: AtomicUsize,
}

#[async_trait]
impl crate::embedding::EmbeddingProvider for TestProvider {
    async fn embed_batch(
        &self,
        texts: &[&str],
    ) -> Result<Vec<Vec<f32>>, Box<dyn std::error::Error>> {
        self.texts.fetch_add(texts.len(), Ordering::SeqCst);
        Ok(texts
            .iter()
            .map(|text| {
                let text = text.to_lowercase();
                if text.contains("lighthouse") || text.contains("beacon") {
                    vec![1.0, 0.1, 0.0]
                } else {
                    vec![0.0, 1.0, 0.0]
                }
            })
            .collect())
    }

    fn model_name(&self) -> &str {
        "test-embed"
    }

    fn dimensions(&self) -> usize {
        3
    }
}

struct FailingProvider;

#[async_trait]
impl crate::embedding::EmbeddingProvider for FailingProvider {
    async fn embed_batch(
        &self,
        _texts: &[&str],
    ) -> Result<Vec<Vec<f32>>, Box<dyn std::error::Error>> {
        Err("embedding service offline".into())
    }

    fn model_name(&self) -> &str {
        "test-embed"
    }

    fn dimensions(&self) -> usize {
        3
    }
}

#[tokio::test]
async fn semantic_hit_without_lexical_overlap_and_cached_vectors() {
    let fixture = fixture();
    seed_topics(&fixture.workspace);
    let path = write(
        &fixture.global,
        "topics/coast.md",
        "# Lighthouse\nThe keeper trims the lamp wick nightly.\n",
    );
    let provider = TestProvider {
        texts: AtomicUsize::new(0),
    };
    let recall = fixture.recall(V2RecallConfig::default());
    let query = "a beacon guiding ships";

    let outcome = recall
        .recall(query, Some(&provider), &HashSet::new())
        .await
        .unwrap();

    assert_eq!(outcome.mode, V2RecallMode::Hybrid);
    assert_eq!(outcome.hits.len(), 1, "{:?}", outcome.hits);
    let hit = top(&outcome);
    assert_eq!(hit.path, path);
    assert_eq!(hit.scope, V2MemoryScope::Global);
    assert!(hit.is_semantic);
    assert!(hit.matched_terms.is_empty());
    assert!(hit.standard_score.is_some_and(|score| score >= 3.0));
    assert_eq!(hit.score, 1.0);
    // The first call embeds the baseline notes, the chunks and the query.
    let first_call = BASELINE_NOTES.len() + 4 + 1;
    assert_eq!(provider.texts.load(Ordering::SeqCst), first_call);

    let again = recall
        .recall(query, Some(&provider), &HashSet::new())
        .await
        .unwrap();
    assert_eq!(again.hits, outcome.hits);
    assert_eq!(provider.texts.load(Ordering::SeqCst), first_call + 1);

    let fresh = fixture.recall(V2RecallConfig::default());
    fresh
        .recall(query, Some(&provider), &HashSet::new())
        .await
        .unwrap();
    assert_eq!(
        provider.texts.load(Ordering::SeqCst),
        first_call + 1 + 1,
        "a new recall must read the vectors from index.sqlite"
    );
}

/// Puts the lighthouse note a little nearer to a beacon query than every other text.
struct NeighborProvider;

#[async_trait]
impl crate::embedding::EmbeddingProvider for NeighborProvider {
    async fn embed_batch(
        &self,
        texts: &[&str],
    ) -> Result<Vec<Vec<f32>>, Box<dyn std::error::Error>> {
        Ok(texts
            .iter()
            .map(|text| {
                let text = text.to_lowercase();
                if text.contains("beacon") {
                    vec![1.0, 0.1]
                } else if text.contains("lighthouse") {
                    vec![0.0513, 1.0]
                } else {
                    vec![0.0, 1.0]
                }
            })
            .collect())
    }

    fn model_name(&self) -> &str {
        "neighbor-embed"
    }

    fn dimensions(&self) -> usize {
        2
    }
}

#[tokio::test]
async fn a_near_note_is_recalled_only_when_the_prompt_shares_a_name_with_it() {
    let fixture = fixture();
    seed_topics(&fixture.workspace);
    let path = write(
        &fixture.global,
        "topics/coast.md",
        "# Lighthouse\nThe keeper sounds the foghorn before each build of the lamp.\n",
    );
    let recall = fixture.recall(V2RecallConfig::default());
    let ask = async |query: &'static str| {
        recall
            .recall(query, Some(&NeighborProvider), &HashSet::new())
            .await
            .unwrap()
    };

    let unrelated = ask("a beacon guiding ships home").await;
    assert_eq!(unrelated.mode, V2RecallMode::Hybrid);
    assert!(unrelated.hits.is_empty(), "{:?}", unrelated.hits);

    // A judge gets the near note to decide on. With no judge's answer it is not shown.
    let for_judge = recall
        .recall(
            V2RecallQuery {
                judged: true,
                ..V2RecallQuery::from("a beacon guiding ships home")
            },
            Some(&NeighborProvider),
            &HashSet::new(),
        )
        .await
        .unwrap();
    assert_eq!(for_judge.hits.len(), 1, "{:?}", for_judge.hits);
    assert!(!top(&for_judge).anchored);
    assert!(recall.without_judge(for_judge.hits, false).is_empty());

    // A word that most notes about software use ties the prompt to none of them.
    let common_word = ask("a beacon for the next build").await;
    assert!(common_word.hits.is_empty(), "{:?}", common_word.hits);

    let named = ask("a beacon and the foghorn signal").await;
    assert_eq!(named.hits.len(), 1, "{:?}", named.hits);
    let hit = top(&named);
    assert_eq!(hit.path, path);
    assert!(
        hit.standard_score
            .is_some_and(|score| score < FULL_MATCH_STANDARD_SCORE)
    );
    assert_eq!(hit.matched_terms, ["foghorn"]);
}

/// Puts every text at a high cosine with every other text, as some real models do.
struct CrowdedProvider;

#[async_trait]
impl crate::embedding::EmbeddingProvider for CrowdedProvider {
    async fn embed_batch(
        &self,
        texts: &[&str],
    ) -> Result<Vec<Vec<f32>>, Box<dyn std::error::Error>> {
        Ok(texts
            .iter()
            .map(|text| {
                let text = text.to_lowercase();
                if text.contains("lighthouse") || text.contains("beacon") {
                    vec![1.0, 0.0]
                } else {
                    vec![1.0, 0.3]
                }
            })
            .collect())
    }

    fn model_name(&self) -> &str {
        "crowded-embed"
    }

    fn dimensions(&self) -> usize {
        2
    }
}

#[tokio::test]
async fn a_high_cosine_alone_is_not_a_semantic_hit() {
    let fixture = fixture();
    seed_topics(&fixture.workspace);
    let path = write(
        &fixture.workspace,
        "topics/coast.md",
        "# Lighthouse\nThe keeper trims the lamp wick nightly.\n",
    );
    let recall = fixture.recall(V2RecallConfig::default());

    // The judge's candidates: what stands out from the baseline, with no shared name needed.
    let for_judge = |text| V2RecallQuery {
        judged: true,
        ..V2RecallQuery::from(text)
    };

    // Only one stands out from the baseline.
    let outcome = recall
        .recall(
            for_judge("a beacon guiding ships"),
            Some(&CrowdedProvider),
            &HashSet::new(),
        )
        .await
        .unwrap();
    assert_eq!(outcome.mode, V2RecallMode::Hybrid);
    assert_eq!(outcome.hits.len(), 1, "{:?}", outcome.hits);
    assert_eq!(top(&outcome).path, path);

    // This query sits with the baseline, so no chunk stands out.
    let outcome = recall
        .recall(
            for_judge("thanks, that looks good"),
            Some(&CrowdedProvider),
            &HashSet::new(),
        )
        .await
        .unwrap();
    assert_eq!(outcome.mode, V2RecallMode::Hybrid);
    assert!(outcome.hits.is_empty(), "{:?}", outcome.hits);
}

#[tokio::test]
async fn hit_on_both_paths_gets_the_bonus() {
    let fixture = fixture();
    seed_topics(&fixture.workspace);
    write(
        &fixture.workspace,
        "topics/coast.md",
        "# Lighthouse\nThe lighthouse keeper trims the lamp wick nightly.\n",
    );
    let provider = TestProvider {
        texts: AtomicUsize::new(0),
    };
    let recall = fixture.recall(V2RecallConfig::default());

    let outcome = recall
        .recall("lighthouse keeper", Some(&provider), &HashSet::new())
        .await
        .unwrap();

    assert_eq!(outcome.hits.len(), 1);
    assert!(top(&outcome).is_semantic);
    assert_eq!(top(&outcome).matched_terms, vec!["keeper", "lighthouse"]);
    assert_eq!(top(&outcome).score, 1.0);
}

#[tokio::test]
async fn failing_provider_falls_back_to_lexical_hits() {
    let fixture = fixture();
    seed_topics(&fixture.workspace);
    let recall = fixture.recall(V2RecallConfig::default());

    let outcome = recall
        .recall("sccache rustc", Some(&FailingProvider), &HashSet::new())
        .await
        .unwrap();

    match &outcome.mode {
        V2RecallMode::EmbeddingFailed(error) => {
            assert!(error.contains("embedding service offline"), "{error}");
        }
        other => panic!("expected EmbeddingFailed, got {other:?}"),
    }
    assert_eq!(outcome.hits.len(), 1);
    assert_eq!(top(&outcome).title, "Build cache");
    assert!(!top(&outcome).is_semantic);
}

/// Fails one request, by its position, and answers the others as `TestProvider` does.
struct FlakyProvider {
    inner: TestProvider,
    requests: AtomicUsize,
    failing_request: usize,
}

#[async_trait]
impl crate::embedding::EmbeddingProvider for FlakyProvider {
    async fn embed_batch(
        &self,
        texts: &[&str],
    ) -> Result<Vec<Vec<f32>>, Box<dyn std::error::Error>> {
        if self.requests.fetch_add(1, Ordering::SeqCst) + 1 == self.failing_request {
            return Err("embedding service timed out".into());
        }
        self.inner.embed_batch(texts).await
    }

    fn model_name(&self) -> &str {
        self.inner.model_name()
    }

    fn dimensions(&self) -> usize {
        self.inner.dimensions()
    }
}

#[tokio::test]
async fn a_failed_request_keeps_the_vectors_of_the_requests_before_it() {
    let fixture = fixture();
    seed_topics(&fixture.workspace);
    let path = write(
        &fixture.global,
        "topics/coast.md",
        "# Lighthouse\nThe keeper trims the lamp wick nightly.\n",
    );
    let provider = FlakyProvider {
        inner: TestProvider {
            texts: AtomicUsize::new(0),
        },
        requests: AtomicUsize::new(0),
        failing_request: 2,
    };
    let config = V2RecallConfig::default();
    let batch = config.embed_batch_size;
    let recall = fixture.recall(config);
    let query = "a beacon guiding ships";

    let failed = recall
        .recall(query, Some(&provider), &HashSet::new())
        .await
        .unwrap();

    assert!(
        matches!(failed.mode, V2RecallMode::EmbeddingFailed(_)),
        "{:?}",
        failed.mode
    );
    assert_eq!(provider.inner.texts.load(Ordering::SeqCst), batch);

    let outcome = recall
        .recall(query, Some(&provider), &HashSet::new())
        .await
        .unwrap();

    assert_eq!(outcome.mode, V2RecallMode::Hybrid);
    assert_eq!(top(&outcome).path, path);
    assert!(top(&outcome).is_semantic);
    // The second recall embeds only what the first one did not store.
    assert_eq!(
        provider.inner.texts.load(Ordering::SeqCst),
        BASELINE_NOTES.len() + 4 + 1
    );
}

#[tokio::test]
async fn a_model_slower_than_the_time_budget_finishes_over_several_recalls() {
    let fixture = fixture();
    seed_topics(&fixture.workspace);
    let path = write(
        &fixture.global,
        "topics/coast.md",
        "# Lighthouse\nThe keeper trims the lamp wick nightly.\n",
    );
    let provider = TestProvider {
        texts: AtomicUsize::new(0),
    };
    let config = V2RecallConfig {
        embed_time_budget: Duration::ZERO,
        ..V2RecallConfig::default()
    };
    let batch = config.embed_batch_size;
    let recall = fixture.recall(config);
    let query = "a beacon guiding ships";

    // One request for each recall. No chunk is judged before the baseline has its vectors.
    let baseline_recalls = BASELINE_NOTES.len().div_ceil(batch);
    for done in 1..=baseline_recalls {
        let outcome = recall
            .recall(query, Some(&provider), &HashSet::new())
            .await
            .unwrap();
        assert_eq!(outcome.mode, V2RecallMode::Hybrid);
        assert!(outcome.hits.is_empty(), "{:?}", outcome.hits);
        let embedded = provider.texts.load(Ordering::SeqCst);
        assert!(embedded >= (done * batch).min(BASELINE_NOTES.len()));
    }

    let outcome = recall
        .recall(query, Some(&provider), &HashSet::new())
        .await
        .unwrap();

    assert_eq!(top(&outcome).path, path);
    assert!(top(&outcome).is_semantic);
}

#[tokio::test]
async fn both_scopes_are_searched() {
    let fixture = fixture();
    seed_topics(&fixture.workspace);
    let global_path = write(
        &fixture.global,
        "topics/style.md",
        "# Style\nPrefer tabs for indentation in makefiles.\n",
    );
    let recall = fixture.recall(V2RecallConfig::default());

    let global = lexical(&recall, "style tabs makefiles").await;
    assert_eq!(global.corpus_chunks, 4);
    assert_eq!(global.hits.len(), 1);
    assert_eq!(top(&global).scope, V2MemoryScope::Global);
    assert_eq!(top(&global).path, global_path);

    let workspace = lexical(&recall, "sourdough flour").await;
    assert_eq!(workspace.hits.len(), 1);
    assert_eq!(top(&workspace).scope, V2MemoryScope::Workspace);
}

#[tokio::test]
async fn missing_scope_directory_is_empty() {
    let temp = TempDir::new().unwrap();
    let recall = V2Recall::new(
        temp.path().join("absent-global"),
        temp.path().join("absent-workspace"),
        V2RecallConfig::default(),
    );

    let outcome = lexical(&recall, "anything at all").await;

    assert_eq!(outcome.corpus_chunks, 0);
    assert!(outcome.hits.is_empty());
}

#[tokio::test]
async fn chunk_cap_keeps_topics_then_newest_observations() {
    let fixture = fixture();
    seed_topics(&fixture.workspace);
    let old = write(
        &fixture.workspace,
        "observations/_inbox/old.md",
        "# Old note about the pelican harbor\n",
    );
    let new = write(
        &fixture.workspace,
        "observations/_inbox/new.md",
        "# New note about the walrus glacier\n",
    );
    filetime::set_file_mtime(&old, filetime::FileTime::from_unix_time(1_000_000, 0)).unwrap();
    filetime::set_file_mtime(&new, filetime::FileTime::from_unix_time(2_000_000, 0)).unwrap();
    let recall = fixture.recall(V2RecallConfig {
        max_chunks: 4,
        ..V2RecallConfig::default()
    });

    let outcome = lexical(&recall, "walrus glacier").await;
    assert_eq!(outcome.corpus_chunks, 4);
    assert_eq!(outcome.hits.len(), 1);
    assert_eq!(top(&outcome).path, new);
    assert!(lexical(&recall, "pelican harbor").await.hits.is_empty());
    assert_eq!(lexical(&recall, "sccache rustc").await.hits.len(), 1);

    let topics_only = fixture.recall(V2RecallConfig {
        max_chunks: 3,
        ..V2RecallConfig::default()
    });
    assert!(
        lexical(&topics_only, "walrus glacier")
            .await
            .hits
            .is_empty()
    );
    assert_eq!(lexical(&topics_only, "sourdough flour").await.hits.len(), 1);
}

#[tokio::test]
async fn a_long_query_matches_on_its_most_distinctive_terms() {
    let fixture = fixture();
    seed_topics(&fixture.workspace);
    // The build words repeat. Every other topic has many words in the query too.
    let query = "sccache rustc sccache rustc sourdough starter flour water recipes cooking \
                 vim keymaps leader buffers editor";

    let every_term = fixture.recall(V2RecallConfig {
        max_query_terms: usize::MAX,
        max_hits: 8,
        ..V2RecallConfig::default()
    });
    assert_eq!(
        lexical(&every_term, query).await.hits.len(),
        3,
        "without the cut, a query with enough words matches every topic"
    );

    let distinctive = fixture.recall(V2RecallConfig {
        max_query_terms: 2,
        ..V2RecallConfig::default()
    });
    let outcome = lexical(&distinctive, query).await;
    assert_eq!(outcome.hits.len(), 1, "{:?}", outcome.hits);
    assert!(top(&outcome).path.ends_with("topics/build.md"));
    assert_eq!(top(&outcome).matched_terms, vec!["rustc", "sccache"]);
}

#[tokio::test]
async fn a_cached_vector_leaves_with_its_chunk() {
    let fixture = fixture();
    seed_topics(&fixture.workspace);
    let provider = TestProvider {
        texts: AtomicUsize::new(0),
    };
    let recall = fixture.recall(V2RecallConfig::default());
    let cached_rows = || {
        rusqlite::Connection::open(fixture.workspace.join("index.sqlite"))
            .unwrap()
            .query_row("SELECT COUNT(*) FROM recall_embeddings", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
    };

    recall
        .recall("a beacon guiding ships", Some(&provider), &HashSet::new())
        .await
        .unwrap();
    // The baseline vectors share the cache of the scope that holds the chunks.
    let baseline_rows = i64::try_from(BASELINE_NOTES.len()).unwrap();
    assert_eq!(cached_rows(), baseline_rows + 3);

    std::fs::remove_file(fixture.workspace.join("topics/cooking.md")).unwrap();
    recall
        .recall("a beacon guiding ships", Some(&provider), &HashSet::new())
        .await
        .unwrap();
    assert_eq!(
        cached_rows(),
        baseline_rows + 2,
        "the removed chunk's vector must be pruned"
    );
}

#[tokio::test]
async fn a_note_that_repeats_the_loaded_instructions_is_not_recalled() {
    let fixture = fixture();
    let rule = "Never push a branch unless the user tells you to push it.";
    write(
        &fixture.global,
        "topics/push-rule.md",
        &format!("# Push rule\nA standing rule about the push step.\n\n## Rule\n{rule}\n"),
    );
    write(
        &fixture.global,
        "topics/push-remote.md",
        "# Push remote\nWhere the push step sends a branch.\n\n## Remote\nThe push step sends each branch to the mirror named upstream-two.\n",
    );
    let recall = fixture.recall(V2RecallConfig::default());
    let about_rule = "what is the rule for the push step";
    let about_remote = "which remote mirror does the push step send a branch to";
    let names = |outcome: &V2RecallOutcome| {
        outcome
            .hits
            .iter()
            .map(|hit| hit.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect::<Vec<String>>()
    };
    let has = |outcome: &V2RecallOutcome, name: &str| names(outcome).iter().any(|n| n == name);

    let plain = recall
        .recall(about_rule, None, &HashSet::new())
        .await
        .unwrap();
    assert!(has(&plain, "push-rule.md"), "{:?}", names(&plain));

    let instructions = format!(
        "# Working rules\n\nA standing rule about the push step. {rule}\n\n## Style\nKeep replies short.\n"
    );
    let loaded = V2LoadedText::new([instructions.as_str()]);
    let with_loaded = |text| V2RecallQuery {
        loaded: Some(&loaded),
        ..V2RecallQuery::from(text)
    };
    let rule_asked = recall
        .recall(with_loaded(about_rule), None, &HashSet::new())
        .await
        .unwrap();
    assert!(
        !has(&rule_asked, "push-rule.md"),
        "the prompt already holds the rule: {:?}",
        names(&rule_asked)
    );
    let remote_asked = recall
        .recall(with_loaded(about_remote), None, &HashSet::new())
        .await
        .unwrap();
    assert!(
        has(&remote_asked, "push-remote.md"),
        "the prompt does not hold the remote: {:?}",
        names(&remote_asked)
    );
}

#[tokio::test]
async fn a_prompt_that_says_too_little_recalls_no_note() {
    let fixture = fixture();
    seed_repository_notes(&fixture);
    let recall = fixture.recall(V2RecallConfig::default());
    let provider = CrowdedProvider;

    for prompt in ["oh ok", "yes", "got it", "no"] {
        let outcome = recall
            .recall(prompt, Some(&provider), &HashSet::new())
            .await
            .unwrap();
        assert!(outcome.hits.is_empty(), "`{prompt}`: {:?}", outcome.hits);
        assert_eq!(
            outcome.mode,
            V2RecallMode::Lexical,
            "`{prompt}` must not reach the embedding model"
        );
    }

    // A short question is still a question: it goes to the search by meaning.
    for prompt in ["how do we deploy?", "Now tell me about the weather."] {
        let outcome = recall
            .recall(prompt, Some(&provider), &HashSet::new())
            .await
            .unwrap();
        assert_eq!(outcome.mode, V2RecallMode::Hybrid, "`{prompt}`");
    }
}

#[tokio::test]
async fn a_word_that_many_notes_use_names_none_of_them() {
    let fixture = fixture();
    // Every note has the word in a heading, so the word says nothing about which note is meant.
    for name in ["alpha", "bravo", "charlie", "delta", "echo", "foxtrot"] {
        write(
            &fixture.workspace,
            &format!("topics/{name}.md"),
            &format!(
                "# {name}\n\n## Build\nThe {name} service has its own build step and its own cache. Its queue is {name}queue.\n"
            ),
        );
    }
    let recall = fixture.recall(V2RecallConfig::default());

    let vague = lexical(&recall, "stop the build step now").await;
    assert!(vague.hits.is_empty(), "{:?}", vague.hits);

    let named = lexical(&recall, "the charlie service build step and charliequeue").await;
    assert_eq!(named.hits.len(), 1, "{:?}", named.hits);
    assert!(top(&named).path.ends_with("charlie.md"));
}

#[tokio::test]
async fn a_global_note_mid_task_needs_a_name_the_model_wrote() {
    let fixture = fixture();
    write(
        &fixture.global,
        "topics/sandbox.md",
        "# Sandbox jail\nHow the sandbox jail limits a write.\n\n## Allow list\nThe sandbox jail reads its allow list from `jail/allow.toml`.\n",
    );
    let recall = fixture.recall(V2RecallConfig::default());

    let narrated = "The sandbox jail denies this write. I need the allow list.";
    let outcome = recall
        .recall(mid_task(narrated), None, &HashSet::new())
        .await
        .unwrap();
    assert!(outcome.hits.is_empty(), "{:?}", outcome.hits);
    // The same words from a person recall the note.
    let asked = recall
        .recall(narrated, None, &HashSet::new())
        .await
        .unwrap();
    assert_eq!(asked.hits.len(), 1, "{:?}", asked.hits);

    let grounded = "The sandbox jail denies this write, so I will read jail/allow.toml.";
    let outcome = recall
        .recall(mid_task(grounded), None, &HashSet::new())
        .await
        .unwrap();
    assert_eq!(outcome.hits.len(), 1, "{:?}", outcome.hits);
}

const SCCACHE_QUERY: &str = "why does sccache rebuild after a rustc upgrade";

/// Recalls the note for one new conversation after another until it comes back no more.
async fn show_until_it_stops(recall: &V2Recall) -> usize {
    let mut shown = 0;
    while !lexical(recall, SCCACHE_QUERY).await.hits.is_empty() {
        shown += 1;
        assert!(shown <= 50, "a note that nobody reads must stop");
    }
    shown
}

#[tokio::test]
async fn a_note_shown_again_and_again_and_never_read_is_shown_no_more() {
    let fixture = fixture();
    seed_topics(&fixture.workspace);
    let recall = fixture.recall(V2RecallConfig::default());

    let shown = show_until_it_stops(&recall).await;
    assert!(shown >= 2, "one showing is no pattern: {shown}");

    // A read of the file says the note was of use.
    crate::v2_topic_reads::record_topic_read(&fixture.workspace, "topics/build.md").unwrap();
    assert_eq!(lexical(&recall, SCCACHE_QUERY).await.hits.len(), 1);
}

#[tokio::test]
async fn a_note_that_changed_is_shown_again() {
    let fixture = fixture();
    seed_topics(&fixture.workspace);
    let recall = fixture.recall(V2RecallConfig::default());
    show_until_it_stops(&recall).await;

    let path = write(
        &fixture.workspace,
        "topics/build.md",
        "# Build cache\nThese memory notes cover the build.\n\n## Sccache\nThe sccache daemon keys compiled artifacts by the rustc hash and by the target.\n",
    );
    let later = SystemTime::now() + std::time::Duration::from_secs(60);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(later)
        .unwrap();
    assert_eq!(lexical(&recall, SCCACHE_QUERY).await.hits.len(), 1);
}
