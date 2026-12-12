//! Restricted memory-v2 consolidation runner and model-plan decoder.

use super::*;

const V2_DREAM_MODEL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30 * 60);
const V2_DREAM_MODEL_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15 * 60);
const V2_DREAM_MIN_PENDING_COUNT: usize = 12;
/// Short enough that the notes of one working session are topics before the next one starts.
const V2_DREAM_MAX_PENDING_AGE: std::time::Duration = std::time::Duration::from_secs(2 * 60 * 60);
/// Observations one pass takes.
const V2_DREAM_MAX_CLAIM: usize = xai_grok_memory::v2_consolidation::MAX_EVIDENCE_PER_OPERATION;
/// How many times one pass sends a rejected plan back to the model with the reason.
const V2_DREAM_PLAN_REPAIR_ROUNDS: usize = 2;
/// The lease outlives every model call of one pass, and the commit after them.
const V2_DREAM_LEASE_DURATION: std::time::Duration =
    V2_DREAM_MODEL_TIMEOUT.saturating_mul(V2_DREAM_PLAN_REPAIR_ROUNDS as u32 + 2);
/// Other workspaces one session start consolidates. The rest wait for a later start.
const V2_SWEEP_MAX_WORKSPACES: usize = 2;
const V2_SWEEP_MAX_SCANNED_WORKSPACES: usize = 4_096;
const V2_PROMOTION_RETRY_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);
const V2_PROMOTION_MAX_RETRIES: usize = 120;

// The evidence cap must equal `xai_grok_memory::v2_consolidation::MAX_EVIDENCE_PER_OPERATION`.
const V2_DREAM_SYSTEM_PROMPT: &str = "Consolidate only the supplied claimed observations \
    into the supplied topics. Topics are reference notes for a future agent that has not seen \
    any conversation and will read them before starting related work. \
    The host keeps each topic as rows: a topic has sections, a section has facts, and every \
    fact has an id. The topic file is drawn from those rows, so you never write a whole topic. \
    You change single facts, and a fact you do not name stays as it is. \
    `topics` lists each topic with its sections and facts. `other_topics` lists more topics by \
    name only: you can add a fact to one of them, and you cannot change a fact it holds. \
    A topic covers one broad subject area (a system, a repository area, a tool, a person, or a \
    workflow); its sub-areas are sections, not separate topics. Treat `topic_hint` as a section \
    suggestion; add to the existing topic whose area covers an observation rather than making a \
    new one. \
    A fact is one short standalone statement that reads true with no conversation beside it: a \
    file path, a constant, a command, an invariant, a decision, or a user preference. A fact \
    that says where something lives goes in the section `Files` of its topic, one path per \
    fact. Do not narrate conversations. Do not record what holds for one task only: a commit \
    id, a pull request or ticket number, a branch made for one change, a scratch file, a count \
    of lines. A limit the user set for one request (\"do not run it now\", \"do not create \
    it\") is not a durable fact: leave it out, also as a clause inside another fact. Do not \
    record a draft or an approach that the user rejected: record what the user chose. \
    When an observation contradicts a fact, replace that fact, and never keep both. When \
    observations disagree, the newest one holds. Retire a fact only when an observation says \
    it is finished or wrong, or says that the user wants it forgotten. An observation that only \
    asks to forget a fact adds no fact.The host refuses a plan that retires many facts. \
    Return one JSON object with an `operations` array. \
    Every operation must have an `op` field identifying its type: add, replace, retire, move, \
    topic, merge, or no_change. Use exactly the fields listed for each type; do not add other \
    fields. \
    add: op, topic, section, statement, evidence. replace: op, fact, statement, evidence. \
    retire: op, fact, evidence. move: op, fact, topic, section, evidence. \
    topic: op, topic, title, summary, evidence. merge: op, sources, topic, evidence. \
    no_change: op, evidence. \
    `fact` is a fact id from `topics`, used in one operation only. `topic` is a topic name as \
    the input gives it, with no directory and no extension. evidence and sources are arrays of \
    strings. All other fields are strings. \
    The `topic` operation makes a new topic, or sets the title and the one-sentence summary of \
    one that exists; an index shows only those two. A new topic name is lowercase letters, \
    digits, and hyphens, for example `preferences`. Put the `topic` operation before the first \
    add to a new topic. merge moves every fact of the `sources` topics into `topic` and loses \
    none of them; to rename a topic, make the new one and merge the old one into it. \
    A `statement` is the whole text of one fact, with no list marker and no heading. replace \
    needs the whole new text: repeat every part of the fact that still holds, and never write \
    a marker in place of text. \
    Use no_change only for a claimed observation whose facts the topics already state. An \
    observation that names a path, a command, a version or another exact thing that no topic \
    holds is new: add it. The host checks this and refuses such a plan. \
    Example: {\"operations\":[{\"op\":\"topic\",\"topic\":\"preferences\",\"title\":\"Reply \
    preferences\",\"summary\":\"How the user wants answers written.\",\"evidence\":\
    [\"observations/_inbox/example.md\"]},{\"op\":\"add\",\"topic\":\"preferences\",\
    \"section\":\"Style\",\"statement\":\"Prefer concise answers.\",\"evidence\":\
    [\"observations/_inbox/example.md\"]}]}. \
    The example is illustrative; use only facts and exact evidence paths supplied in the input. \
    Every operation must cite one or more exact claimed observation paths in `evidence`, and at \
    most 64; when more support one fact, cite the 64 most relevant. \
    Do not mention or attempt tools, shell, workspace files, MEMORY.md, databases, archive, \
    extraction, or another Dream.";

/// Content-free `MemoryDreamCompleted.result` vocabulary; the disposition is the typed form.
pub(super) fn dream_notice(disposition: MemoryDreamDisposition) -> &'static str {
    match disposition {
        MemoryDreamDisposition::Busy => "busy",
        MemoryDreamDisposition::Failed => "failed",
        MemoryDreamDisposition::NoWork => "no work",
        MemoryDreamDisposition::Recovered => "recovered",
        MemoryDreamDisposition::RetryRequired => "retry required",
        MemoryDreamDisposition::Shadow => "shadow complete",
        MemoryDreamDisposition::Completed => "completed",
        MemoryDreamDisposition::Cancelled => "cancelled",
        MemoryDreamDisposition::Disabled => "disabled",
    }
}

/// One `execute_v2_dream` pass: its outcome, and whether a coalesced trigger wants another pass.
struct V2DreamPass {
    outcome: MemoryDreamResponse,
    coalesced: bool,
    /// The pass reached a result the client must hear about as `MemoryDreamCompleted`.
    notify: bool,
}

struct V2DreamModelFailure {
    class: xai_grok_telemetry::memory_telemetry::MemoryV2FailureClass,
    detail: String,
    usage: xai_grok_telemetry::memory_telemetry::MemoryV2ModelUsage,
}

fn classify_consolidation_error(
    error: &xai_grok_memory::V2ConsolidationError,
) -> xai_grok_telemetry::memory_telemetry::MemoryV2FailureClass {
    use xai_grok_memory::V2ConsolidationError;
    use xai_grok_telemetry::memory_telemetry::MemoryV2FailureClass;
    match error {
        V2ConsolidationError::Busy | V2ConsolidationError::StaleLease => {
            MemoryV2FailureClass::Lease
        }
        V2ConsolidationError::Access(_) => MemoryV2FailureClass::AccessPolicy,
        V2ConsolidationError::Invalid(_) => MemoryV2FailureClass::MalformedOutput,
        V2ConsolidationError::Conflict(_) | V2ConsolidationError::Convergence(_) => {
            MemoryV2FailureClass::Convergence
        }
        V2ConsolidationError::Database(_) | V2ConsolidationError::Io { .. } => {
            MemoryV2FailureClass::Storage
        }
    }
}

// chunk_b.rs holds dream_plan_schema.

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct V2DreamPlan {
    operations: Vec<V2DreamPlanOperation>,
}

#[derive(serde::Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum V2DreamPlanOperation {
    Add {
        topic: String,
        section: String,
        statement: String,
        evidence: Vec<String>,
    },
    Replace {
        fact: i64,
        statement: String,
        evidence: Vec<String>,
    },
    Retire {
        fact: i64,
        evidence: Vec<String>,
    },
    Move {
        fact: i64,
        topic: String,
        section: String,
        evidence: Vec<String>,
    },
    Topic {
        topic: String,
        title: String,
        summary: String,
        evidence: Vec<String>,
    },
    Merge {
        sources: Vec<String>,
        topic: String,
        evidence: Vec<String>,
    },
    NoChange {
        evidence: Vec<String>,
    },
}

/// Bare JSON schema for `ConversationRequest::json_schema`, mirroring `V2DreamPlan`. The sampling
/// client adds the `{name, strict, schema}` envelope.
fn dream_plan_schema() -> serde_json::Value {
    let strings = serde_json::json!({ "type": "array", "items": { "type": "string" } });
    let operation = |op: &str, fields: &[(&str, serde_json::Value)]| {
        let mut properties = serde_json::Map::new();
        properties.insert(
            "op".to_owned(),
            serde_json::json!({ "type": "string", "enum": [op] }),
        );
        let mut required = vec![serde_json::Value::from("op")];
        for (name, schema) in fields {
            properties.insert((*name).to_owned(), schema.clone());
            required.push(serde_json::Value::from(*name));
        }
        properties.insert("evidence".to_owned(), strings.clone());
        required.push(serde_json::Value::from("evidence"));
        serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "required": required,
            "properties": properties
        })
    };
    let string = serde_json::json!({ "type": "string" });
    let fact = serde_json::json!({ "type": "integer" });
    serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["operations"],
        "properties": {
            "operations": {
                "type": "array",
                "items": {
                    "anyOf": [
                        operation("add", &[("topic", string.clone()), ("section", string.clone()), ("statement", string.clone())]),
                        operation("replace", &[("fact", fact.clone()), ("statement", string.clone())]),
                        operation("retire", &[("fact", fact.clone())]),
                        operation("move", &[("fact", fact.clone()), ("topic", string.clone()), ("section", string.clone())]),
                        operation("topic", &[("topic", string.clone()), ("title", string.clone()), ("summary", string.clone())]),
                        operation("merge", &[("sources", strings.clone()), ("topic", string.clone())]),
                        operation("no_change", &[]),
                    ]
                }
            }
        }
    })
}

enum V2DreamClaimOutcome {
    NoWork,
    Resumed(xai_grok_memory::ConsolidationResult),
    Fresh {
        guard: V2DreamLeaseGuard,
        input: xai_grok_memory::FactInput,
    },
}

struct V2DreamLeaseGuard {
    resources: Option<(
        Box<xai_grok_memory::V2ConsolidationStore>,
        xai_grok_memory::ConsolidationLease,
    )>,
    clock: xai_grok_memory::SharedV2Clock,
}

struct V2DreamCancellationGuard(tokio_util::sync::CancellationToken);

impl Drop for V2DreamCancellationGuard {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

impl V2DreamLeaseGuard {
    fn new(
        store: Box<xai_grok_memory::V2ConsolidationStore>,
        lease: xai_grok_memory::ConsolidationLease,
        clock: xai_grok_memory::SharedV2Clock,
    ) -> Self {
        Self {
            resources: Some((store, lease)),
            clock,
        }
    }

    fn store(&self) -> &xai_grok_memory::V2ConsolidationStore {
        let Some((store, _)) = self.resources.as_ref() else {
            unreachable!("an armed Dream lease guard always owns its store");
        };
        store
    }

    fn lease(&self) -> &xai_grok_memory::ConsolidationLease {
        let Some((_, lease)) = self.resources.as_ref() else {
            unreachable!("an armed Dream lease guard always owns its lease");
        };
        lease
    }

    fn into_parts(
        mut self,
    ) -> (
        Box<xai_grok_memory::V2ConsolidationStore>,
        xai_grok_memory::ConsolidationLease,
    ) {
        let Some(resources) = self.resources.take() else {
            unreachable!("an armed Dream lease guard always owns its resources");
        };
        resources
    }

    fn fail_now(mut self, now: i64, error: &str) {
        if let Some((store, lease)) = self.resources.take()
            && let Err(release_error) = store.fail_retryable(&lease, now, error)
        {
            tracing::warn!(error = %release_error, "memory-v2 Dream lease release failed");
        }
    }

    async fn fail_retryable(mut self, error: impl Into<String>) {
        let Some((store, lease)) = self.resources.take() else {
            return;
        };
        let error = error.into();
        let clock = self.clock.clone();
        match xai_spawn::spawn_blocking(move || {
            store.fail_retryable(&lease, clock.now_unix_seconds(), &error)
        })
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(release_error)) => {
                tracing::warn!(error = %release_error, "memory-v2 Dream lease release failed");
            }
            Err(join_error) => {
                tracing::warn!(error = %join_error, "memory-v2 Dream lease release task failed");
            }
        }
    }
}

impl Drop for V2DreamLeaseGuard {
    fn drop(&mut self) {
        let Some((store, lease)) = self.resources.take() else {
            return;
        };
        let clock = self.clock.clone();
        let release = move || {
            if let Err(error) =
                store.fail_retryable(&lease, clock.now_unix_seconds(), "Dream task cancelled")
            {
                tracing::warn!(error = %error, "cancelled memory-v2 Dream lease release failed");
            }
        };
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            xai_spawn::spawn_blocking_on(&runtime, release);
        } else {
            release();
        }
    }
}

#[derive(Clone, Copy)]
enum V2DreamInvocation {
    Automatic,
    Manual,
}

/// Capture feeds both scopes, so promotion, garbage collection and Dream cover both.
const V2_DREAM_SCOPES: [xai_grok_memory::V2MemoryScope; 2] = [
    xai_grok_memory::V2MemoryScope::Workspace,
    xai_grok_memory::V2MemoryScope::Global,
];

/// One answer for a forced Dream over both scopes. A scope with nothing to do never hides what
/// the other scope did, and the first failure is the one reported.
fn combine_scope_outcomes(
    first: MemoryDreamResponse,
    second: MemoryDreamResponse,
) -> MemoryDreamResponse {
    if second.disposition == MemoryDreamDisposition::NoWork {
        first
    } else if first.disposition == MemoryDreamDisposition::NoWork {
        second
    } else if !first.succeeded() {
        first
    } else {
        first.then(second)
    }
}

fn v2_scope_dir(
    storage: &crate::session::memory::MemoryStorage,
    scope: xai_grok_memory::V2MemoryScope,
) -> std::path::PathBuf {
    match scope {
        xai_grok_memory::V2MemoryScope::Global => storage.global_dir().to_path_buf(),
        xai_grok_memory::V2MemoryScope::Workspace => storage.workspace_dir().to_path_buf(),
    }
}

/// What one Dream works on: the scope it consolidates and both roots its store may touch.
/// The workspace root is this session's, or another workspace that the sweep found.
#[derive(Clone)]
pub(super) struct V2DreamTarget {
    pub(super) scope: xai_grok_memory::V2MemoryScope,
    pub(super) global: std::path::PathBuf,
    pub(super) workspace: std::path::PathBuf,
    /// False for a workspace the sweep found: the client shows this session's own memory.
    pub(super) reports_to_client: bool,
}

impl V2DreamTarget {
    fn of_session(
        storage: &crate::session::memory::MemoryStorage,
        scope: xai_grok_memory::V2MemoryScope,
    ) -> Self {
        Self {
            scope,
            global: storage.global_dir().to_path_buf(),
            workspace: storage.workspace_dir().to_path_buf(),
            reports_to_client: true,
        }
    }

    pub(super) fn scope_dir(&self) -> &std::path::Path {
        match self.scope {
            xai_grok_memory::V2MemoryScope::Global => &self.global,
            xai_grok_memory::V2MemoryScope::Workspace => &self.workspace,
        }
    }
}

/// The other workspaces under `workspaces_root` that hold a pending note, by name.
fn other_workspaces_with_pending_notes(
    workspaces_root: &std::path::Path,
    own_workspace: &std::path::Path,
) -> Vec<std::path::PathBuf> {
    let Ok(entries) = std::fs::read_dir(workspaces_root) else {
        return Vec::new();
    };
    let mut found: Vec<std::path::PathBuf> = entries
        .take(V2_SWEEP_MAX_SCANNED_WORKSPACES)
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path != own_workspace && path.join("memory_state.sqlite").is_file())
        .filter(|path| {
            std::fs::read_dir(path.join("observations/_inbox")).is_ok_and(|notes| {
                notes.filter_map(Result::ok).any(|note| {
                    note.path().extension().is_some_and(|ext| ext == "md")
                        && note.file_type().is_ok_and(|kind| kind.is_file())
                })
            })
        })
        .collect();
    found.sort();
    found
}

fn v2_dream_invocation_enabled(
    config: crate::config::MemoryV2Config,
    invocation: V2DreamInvocation,
) -> bool {
    match invocation {
        V2DreamInvocation::Automatic => config.can_run_automatic_dream(),
        V2DreamInvocation::Manual => config.can_run_manual_dream(),
    }
}

#[derive(Debug, PartialEq, Eq)]
struct V2CaptureFollowups {
    run_maintenance: bool,
    evaluate_automatic_dream: bool,
}

fn v2_capture_followups(config: crate::config::MemoryV2Config) -> V2CaptureFollowups {
    V2CaptureFollowups {
        run_maintenance: config.can_run_maintenance(),
        evaluate_automatic_dream: config.can_run_automatic_dream(),
    }
}

fn emit_v2_dream_lifecycle(
    disposition: xai_grok_telemetry::memory_telemetry::MemoryV2DreamDisposition,
    observation_count: usize,
    topic_change_count: usize,
    started_at: std::time::Instant,
    failure_class: Option<xai_grok_telemetry::memory_telemetry::MemoryV2FailureClass>,
) {
    xai_grok_telemetry::session_ctx::log_event(
        xai_grok_telemetry::memory_telemetry::MemoryV2DreamLifecycle {
            disposition,
            observation_count,
            topic_change_count,
            latency_ms: started_at.elapsed().as_millis() as u64,
            failure_class,
            usage: xai_grok_telemetry::memory_telemetry::MemoryV2ModelUsage::default(),
        },
    );
}

fn emit_v2_dream_lifecycle_with_usage(
    session: &SessionActor,
    disposition: xai_grok_telemetry::memory_telemetry::MemoryV2DreamDisposition,
    observation_count: usize,
    topic_change_count: usize,
    started_at: std::time::Instant,
    failure_class: Option<xai_grok_telemetry::memory_telemetry::MemoryV2FailureClass>,
    usage: xai_grok_telemetry::memory_telemetry::MemoryV2ModelUsage,
) {
    session.memory.record_dream_usage(&usage);
    xai_grok_telemetry::session_ctx::log_event(
        xai_grok_telemetry::memory_telemetry::MemoryV2DreamLifecycle {
            disposition,
            observation_count,
            topic_change_count,
            latency_ms: started_at.elapsed().as_millis() as u64,
            failure_class,
            usage,
        },
    );
}

/// The fact text one plan shows in full to a model with this context window, in tokens.
/// One token is a few bytes. Half the window stays free for the notes and the plan.
fn shown_fact_bytes(context_window: u64) -> usize {
    const MIN_SHOWN_BYTES: usize = 32 * 1024;
    let max = xai_grok_memory::v2_consolidation::DEFAULT_SHOWN_FACT_BYTES;
    match usize::try_from(context_window.saturating_mul(2)) {
        Ok(bytes) if bytes > 0 => bytes.clamp(MIN_SHOWN_BYTES, max),
        // The window is not known.
        _ => max / 2,
    }
}

/// A topic name as the store knows it. A model can write the path of the topic file.
fn topic_name(name: &str) -> String {
    let name = name.trim();
    let name = name.strip_prefix("topics/").unwrap_or(name);
    name.strip_suffix(".md").unwrap_or(name).to_owned()
}

fn parse_v2_dream_plan(response: &str) -> Result<Vec<xai_grok_memory::FactOperation>, String> {
    use xai_grok_memory::FactOperation;
    let response = response.trim();
    let response = response
        .strip_prefix("```json")
        .or_else(|| response.strip_prefix("```"))
        .unwrap_or(response);
    let response = response.strip_suffix("```").unwrap_or(response).trim();
    let plan: V2DreamPlan =
        serde_json::from_str(response).map_err(|error| format!("invalid Dream plan: {error}"))?;
    if plan.operations.is_empty() {
        return Err("invalid Dream plan: operations must not be empty".to_owned());
    }
    let paths = |values: Vec<String>| values.into_iter().map(std::path::PathBuf::from).collect();
    Ok(plan
        .operations
        .into_iter()
        .map(|operation| match operation {
            V2DreamPlanOperation::Add {
                topic,
                section,
                statement,
                evidence,
            } => FactOperation::Add {
                topic: topic_name(&topic),
                section,
                statement,
                evidence: paths(evidence),
            },
            V2DreamPlanOperation::Replace {
                fact,
                statement,
                evidence,
            } => FactOperation::Replace {
                fact,
                statement,
                evidence: paths(evidence),
            },
            V2DreamPlanOperation::Retire { fact, evidence } => FactOperation::Retire {
                fact,
                evidence: paths(evidence),
            },
            V2DreamPlanOperation::Move {
                fact,
                topic,
                section,
                evidence,
            } => FactOperation::Move {
                fact,
                topic: topic_name(&topic),
                section,
                evidence: paths(evidence),
            },
            V2DreamPlanOperation::Topic {
                topic,
                title,
                summary,
                evidence,
            } => FactOperation::Topic {
                topic: topic_name(&topic),
                title,
                summary,
                evidence: paths(evidence),
            },
            V2DreamPlanOperation::Merge {
                sources,
                topic,
                evidence,
            } => FactOperation::Merge {
                sources: sources.iter().map(|source| topic_name(source)).collect(),
                topic: topic_name(&topic),
                evidence: paths(evidence),
            },
            V2DreamPlanOperation::NoChange { evidence } => FactOperation::NoChange {
                evidence: paths(evidence),
            },
        })
        .collect())
}

/// The user message of one pass: the claimed observations and the topic rows.
fn dream_prompt(input: &xai_grok_memory::FactInput) -> String {
    serde_json::json!({
        "operation_id": input.operation_id,
        "claimed_observations": input.observations,
        "topics": input.topics,
        "other_topics": input.other_topics,
    })
    .to_string()
}

/// What the model is told about a plan the host refused. The reason names the part at fault.
fn dream_plan_repair_message(reason: &str) -> String {
    format!(
        "The host rejected that plan and wrote nothing. Reason: {reason}. Return the whole \
         corrected JSON object and nothing else. Name a topic by its exact `topic` name in the \
         input. Use only a `fact` id that `topics` lists, and use each id in one operation. Cite \
         only exact paths from `claimed_observations`. A `statement` holds the whole text of one \
         fact. When nothing needs a change, return one `no_change` operation that cites the \
         observations."
    )
}

type V2DreamModelUsage = xai_grok_telemetry::memory_telemetry::MemoryV2ModelUsage;

/// Ask for a plan until `check` accepts one. A refused plan goes back to the model with the
/// reason, up to `V2_DREAM_PLAN_REPAIR_ROUNDS` times. A failed model call ends it at once.
async fn plan_v2_dream_with_repairs<Call, CallFuture, Check, CheckFuture>(
    prompt: &str,
    mut call: Call,
    mut check: Check,
) -> Result<(Vec<xai_grok_memory::FactOperation>, V2DreamModelUsage), V2DreamModelFailure>
where
    Call: FnMut(Vec<ConversationItem>) -> CallFuture,
    CallFuture: Future<Output = Result<(String, V2DreamModelUsage), V2DreamModelFailure>>,
    Check: FnMut(Vec<xai_grok_memory::FactOperation>) -> CheckFuture,
    CheckFuture: Future<Output = Result<Vec<xai_grok_memory::FactOperation>, String>>,
{
    let mut items = vec![
        ConversationItem::system(V2_DREAM_SYSTEM_PROMPT),
        ConversationItem::user(prompt),
    ];
    let mut round = 0;
    loop {
        let (text, usage) = call(items.clone()).await?;
        let checked = match parse_v2_dream_plan(&text) {
            Ok(operations) => check(operations).await,
            Err(reason) => Err(reason),
        };
        let reason = match checked {
            Ok(operations) => return Ok((operations, usage)),
            Err(reason) => reason,
        };
        if round == V2_DREAM_PLAN_REPAIR_ROUNDS {
            return Err(V2DreamModelFailure {
                class: xai_grok_telemetry::memory_telemetry::MemoryV2FailureClass::MalformedOutput,
                detail: format!(
                    "the model's plan was rejected {} times; last reason: {reason}",
                    round + 1
                ),
                usage,
            });
        }
        round += 1;
        tracing::warn!(error = %reason, round, "memory-v2 Dream plan rejected; asking again");
        items.push(ConversationItem::assistant(text));
        items.push(ConversationItem::user(dream_plan_repair_message(&reason)));
    }
}

impl SessionActor {
    pub(super) async fn promote_v2_hidden_observations(
        &self,
        retry_deferred: bool,
        clock: xai_grok_memory::SharedV2Clock,
    ) {
        if !self.memory.can_expose_v2() {
            return;
        }
        let Some(storage) = self.memory.storage() else {
            return;
        };
        for scope in V2_DREAM_SCOPES {
            self.promote_v2_hidden_observations_in(
                v2_scope_dir(&storage, scope),
                scope,
                retry_deferred,
                clock.clone(),
            )
            .await;
        }
    }

    async fn promote_v2_hidden_observations_in(
        &self,
        scope_dir: std::path::PathBuf,
        scope: xai_grok_memory::V2MemoryScope,
        retry_deferred: bool,
        clock: xai_grok_memory::SharedV2Clock,
    ) {
        let cancel = self.memory.dream_workers.cancellation_token();
        for attempt in 0..=V2_PROMOTION_MAX_RETRIES {
            if cancel.is_cancelled() {
                return;
            }
            let attempt_scope_dir = scope_dir.clone();
            let attempt_clock = clock.clone();
            match xai_spawn::spawn_blocking(move || {
                xai_grok_memory::V2CaptureStore::open_with_clock(
                    &attempt_scope_dir,
                    scope,
                    attempt_clock,
                )?
                .promote_hidden_observations_now()
            })
            .await
            {
                Ok(Ok(_)) => return,
                Ok(Err(error))
                    if retry_deferred
                        && attempt < V2_PROMOTION_MAX_RETRIES
                        && matches!(
                            error,
                            xai_grok_memory::V2CaptureError::Conflict(_)
                                | xai_grok_memory::V2CaptureError::Database(_)
                                | xai_grok_memory::V2CaptureError::Io { .. }
                        ) =>
                {
                    tokio::select! {
                        biased;
                        () = cancel.cancelled() => return,
                        () = tokio::time::sleep(V2_PROMOTION_RETRY_INTERVAL) => {}
                    }
                }
                Ok(Err(error)) => {
                    tracing::warn!(error = %error, "memory-v2 active promotion deferred");
                    return;
                }
                Err(error) => {
                    tracing::warn!(error = %error, "memory-v2 active promotion task panicked");
                    return;
                }
            }
        }
    }

    pub(super) async fn on_v2_capture_completed(
        self: &Arc<Self>,
        cancel: tokio_util::sync::CancellationToken,
        clock: xai_grok_memory::SharedV2Clock,
    ) {
        use xai_grok_telemetry::memory_telemetry::{
            MemoryV2Component, MemoryV2FailClosed, MemoryV2FailureClass,
        };
        let followups = v2_capture_followups(self.memory.v2_config);
        let Some(storage) = self.memory.storage() else {
            return;
        };
        let global = storage.global_dir().to_path_buf();
        let workspace = storage.workspace_dir().to_path_buf();
        for scope in V2_DREAM_SCOPES {
            if !followups.run_maintenance {
                break;
            }
            let retention = xai_grok_memory::RetentionPolicy {
                archived_observation_days: self.memory.v2_config.archived_retention_days,
                terminal_job_days: self.memory.v2_config.job_retention_days,
            };
            let maintenance_scope_dir = v2_scope_dir(&storage, scope);
            let maintenance_global = global.clone();
            let maintenance_workspace = workspace.clone();
            let maintenance_clock = clock.clone();
            match xai_spawn::spawn_blocking(move || {
                let maintenance = xai_grok_memory::V2MaintenanceStore::open_with_clock(
                    &maintenance_scope_dir,
                    scope,
                    &maintenance_global,
                    &maintenance_workspace,
                    maintenance_clock,
                )?;
                maintenance.gc_now(retention)
            })
            .await
            {
                Ok(Ok(result)) => {
                    xai_grok_telemetry::session_ctx::log_event(
                        xai_grok_telemetry::memory_telemetry::MemoryV2GcCompleted {
                            archived_observations_removed: result.archived_observations_removed,
                            terminal_jobs_removed: result.terminal_jobs_removed,
                        },
                    );
                }
                Ok(Err(error)) => {
                    let reason = match &error {
                        xai_grok_memory::V2MaintenanceError::ActiveLease => {
                            MemoryV2FailureClass::Lease
                        }
                        xai_grok_memory::V2MaintenanceError::Access(_) => {
                            MemoryV2FailureClass::AccessPolicy
                        }
                        xai_grok_memory::V2MaintenanceError::Index(_)
                        | xai_grok_memory::V2MaintenanceError::Manifest(_) => {
                            MemoryV2FailureClass::Convergence
                        }
                        _ => MemoryV2FailureClass::Storage,
                    };
                    tracing::warn!(error = %error, "memory-v2 maintenance failed");
                    xai_grok_telemetry::session_ctx::log_event(MemoryV2FailClosed {
                        component: MemoryV2Component::GarbageCollection,
                        reason,
                    });
                }
                Err(error) => {
                    tracing::warn!(error = %error, "memory-v2 maintenance task panicked");
                    xai_grok_telemetry::session_ctx::log_event(MemoryV2FailClosed {
                        component: MemoryV2Component::GarbageCollection,
                        reason: MemoryV2FailureClass::Convergence,
                    });
                }
            }
        }
        if followups.evaluate_automatic_dream {
            self.evaluate_automatic_v2_dream(cancel, clock).await;
        }
    }

    /// Run Dream when the pending observations meet the count or age gate. Nothing polls it:
    /// a finished capture and a session start call it, so no backlog waits for a command.
    pub(super) async fn evaluate_automatic_v2_dream(
        self: &Arc<Self>,
        cancel: tokio_util::sync::CancellationToken,
        clock: xai_grok_memory::SharedV2Clock,
    ) {
        let Some(storage) = self.memory.storage() else {
            return;
        };
        for scope in V2_DREAM_SCOPES {
            if cancel.is_cancelled() {
                return;
            }
            self.evaluate_automatic_v2_dream_in(
                V2DreamTarget::of_session(&storage, scope),
                cancel.clone(),
                clock.clone(),
            )
            .await;
        }
    }

    /// Consolidate the overdue notes of other workspaces. A workspace gets a Dream only from
    /// a session that runs in it. Without this, the notes of a workspace that nobody opens
    /// again stay pending. One call runs at most `V2_SWEEP_MAX_WORKSPACES` Dreams.
    /// Brings the memory rows of every scope in line with its files. A store that held only
    /// files becomes rows here, for this workspace and for every other one.
    pub(super) async fn sync_memory_rows(&self) {
        let Some(storage) = self.memory.storage() else {
            return;
        };
        let global = storage.global_dir().to_path_buf();
        let workspace = storage.workspace_dir().to_path_buf();
        let now = xai_grok_memory::system_v2_clock().now_unix_seconds();
        let synced = xai_spawn::spawn_blocking(move || {
            // Only the layout `<root>/global` beside `<root>/workspaces/<name>` has siblings.
            let root = global
                .parent()
                .filter(|root| workspace.parent().and_then(std::path::Path::parent) == Some(*root));
            match root {
                Some(root) => xai_grok_memory::sync_all_scope_rows(
                    root,
                    &[global.clone(), workspace.clone()],
                    now,
                ),
                None => [&global, &workspace]
                    .into_iter()
                    .filter(|scope_dir| {
                        xai_grok_memory::sync_scope_rows(scope_dir, now)
                            .inspect_err(|error| {
                                tracing::warn!(%error, "memory rows could not be read from files");
                            })
                            .is_ok()
                    })
                    .count(),
            }
        })
        .await;
        match synced {
            Ok(scopes) => tracing::info!(
                target: xai_grok_telemetry::memory_log::TARGET,
                scopes,
                "MEMORY_ROWS: every scope is in line with its files"
            ),
            Err(error) => tracing::warn!(%error, "memory row sync task panicked"),
        }
    }

    pub(super) async fn sweep_other_workspace_inboxes(
        self: &Arc<Self>,
        cancel: tokio_util::sync::CancellationToken,
        clock: xai_grok_memory::SharedV2Clock,
    ) {
        if self.memory.v2_config.rollout != crate::config::MemoryV2Rollout::Active
            || !self.memory.v2_config.can_run_automatic_dream()
        {
            return;
        }
        let Some(storage) = self.memory.storage() else {
            return;
        };
        let global = storage.global_dir().to_path_buf();
        let own_workspace = storage.workspace_dir().to_path_buf();
        // Only the layout `<root>/global` beside `<root>/workspaces/<name>` has siblings.
        let Some(workspaces_root) = own_workspace
            .parent()
            .filter(|root| root.parent().is_some() && root.parent() == global.parent())
            .map(std::path::Path::to_path_buf)
        else {
            return;
        };
        let mut candidates = xai_spawn::spawn_blocking(move || {
            other_workspaces_with_pending_notes(&workspaces_root, &own_workspace)
        })
        .await
        .unwrap_or_default();
        if candidates.is_empty() {
            return;
        }
        // Each session starts at another workspace, so one that fails does not block the rest.
        let start = blake3::hash(self.session_info.id.to_string().as_bytes()).as_bytes()[0]
            as usize
            % candidates.len();
        candidates.rotate_left(start);
        let mut ran = 0;
        for workspace in candidates {
            if cancel.is_cancelled() || ran == V2_SWEEP_MAX_WORKSPACES {
                return;
            }
            let target = V2DreamTarget {
                scope: xai_grok_memory::V2MemoryScope::Workspace,
                global: global.clone(),
                workspace,
                reports_to_client: false,
            };
            if self
                .evaluate_automatic_v2_dream_in(target, cancel.clone(), clock.clone())
                .await
            {
                ran += 1;
            }
        }
    }

    /// Notes the model writes with file tools produce no capture outcome, so
    /// the turn end is the event that lets them count toward the trigger.
    pub(super) fn schedule_v2_dream_check_after_turn(self: &Arc<Self>) {
        if !self.memory.v2_config.can_run_automatic_dream()
            || self.startup_hints.is_subagent
            || self.memory.storage().is_none()
        {
            return;
        }
        let cancel = self.memory.dream_workers.cancellation_token();
        if cancel.is_cancelled() {
            return;
        }
        let session = Arc::clone(self);
        let task = xai_grok_telemetry::session_ctx::spawn_local_in_session_ctx(async move {
            session
                .evaluate_automatic_v2_dream(cancel, xai_grok_memory::system_v2_clock())
                .await;
        });
        self.memory.dream_workers.track(task);
    }

    /// Runs Dream on `target` when its pending notes meet the gate. True when a Dream ran.
    async fn evaluate_automatic_v2_dream_in(
        self: &Arc<Self>,
        target: V2DreamTarget,
        cancel: tokio_util::sync::CancellationToken,
        clock: xai_grok_memory::SharedV2Clock,
    ) -> bool {
        if !self.memory.v2_config.can_run_automatic_dream() {
            return false;
        }
        let is_shadow = self.memory.v2_config.rollout == crate::config::MemoryV2Rollout::Shadow;
        let started_at = std::time::Instant::now();
        let eligibility_clock = clock.clone();
        let eligibility_target = target.clone();
        let eligibility = xai_spawn::spawn_blocking(move || {
            let store = xai_grok_memory::V2ConsolidationStore::open_with_clock(
                eligibility_target.scope_dir(),
                eligibility_target.scope,
                &eligibility_target.global,
                &eligibility_target.workspace,
                eligibility_clock.clone(),
            )?;
            let now = eligibility_clock.now_unix_seconds();
            let config = xai_grok_memory::DreamEligibilityConfig {
                min_pending_count: V2_DREAM_MIN_PENDING_COUNT,
                max_pending_age: V2_DREAM_MAX_PENDING_AGE,
            };
            let eligibility = if is_shadow {
                store.on_capture_completed_shadow(now, config)
            } else {
                store.on_capture_completed(now, config)
            }?;
            Ok::<_, xai_grok_memory::V2ConsolidationError>(eligibility)
        })
        .await;
        if cancel.is_cancelled() {
            return false;
        }
        match eligibility {
            Ok(Ok(eligibility))
                if eligibility.disposition == xai_grok_memory::DreamTriggerDisposition::Ready =>
            {
                emit_v2_dream_lifecycle(
                    xai_grok_telemetry::memory_telemetry::MemoryV2DreamDisposition::Ready,
                    eligibility.pending_count,
                    0,
                    started_at,
                    None,
                );
                self.run_v2_dream_with_cancel(V2DreamInvocation::Automatic, target, cancel, clock)
                    .await;
                return true;
            }
            Ok(Ok(eligibility)) => {
                let disposition = match eligibility.disposition {
                    xai_grok_memory::DreamTriggerDisposition::Ineligible => {
                        xai_grok_telemetry::memory_telemetry::MemoryV2DreamDisposition::Ineligible
                    }
                    xai_grok_memory::DreamTriggerDisposition::Coalesced => {
                        xai_grok_telemetry::memory_telemetry::MemoryV2DreamDisposition::Coalesced
                    }
                    xai_grok_memory::DreamTriggerDisposition::Ready => {
                        xai_grok_telemetry::memory_telemetry::MemoryV2DreamDisposition::Ready
                    }
                };
                emit_v2_dream_lifecycle(
                    disposition,
                    eligibility.pending_count,
                    0,
                    started_at,
                    None,
                );
            }
            Ok(Err(error)) => {
                tracing::warn!(error = %error, "memory-v2 Dream eligibility update failed");
            }
            Err(error) => {
                tracing::warn!(error = %error, "memory-v2 Dream eligibility task panicked");
            }
        }
        false
    }

    pub(super) async fn run_v2_dream_slash_command(self: &Arc<Self>) -> MemoryDreamResponse {
        let Some(storage) = self.memory.storage() else {
            return MemoryDreamResponse::new(MemoryDreamDisposition::Disabled);
        };
        let mut outcome: Option<MemoryDreamResponse> = None;
        for scope in V2_DREAM_SCOPES {
            let pass = self
                .run_v2_dream_with_cancel(
                    V2DreamInvocation::Manual,
                    V2DreamTarget::of_session(&storage, scope),
                    self.memory.dream_workers.cancellation_token(),
                    xai_grok_memory::system_v2_clock(),
                )
                .await;
            outcome = Some(match outcome {
                Some(earlier) => combine_scope_outcomes(earlier, pass),
                None => pass,
            });
        }
        outcome.unwrap_or(MemoryDreamResponse::new(MemoryDreamDisposition::Disabled))
    }

    /// Runs Dream passes until no coalesced trigger remains; the last pass's outcome is returned.
    async fn run_v2_dream_with_cancel(
        self: &Arc<Self>,
        invocation: V2DreamInvocation,
        target: V2DreamTarget,
        cancel: tokio_util::sync::CancellationToken,
        clock: xai_grok_memory::SharedV2Clock,
    ) -> MemoryDreamResponse {
        use xai_grok_telemetry::memory_telemetry::{
            MemoryV2Component, MemoryV2FailClosed, MemoryV2FailureClass,
        };
        if !v2_dream_invocation_enabled(self.memory.v2_config, invocation) {
            xai_grok_telemetry::session_ctx::log_event(MemoryV2FailClosed {
                component: MemoryV2Component::Dream,
                reason: MemoryV2FailureClass::Disabled,
            });
            return MemoryDreamResponse::new(MemoryDreamDisposition::Disabled);
        }
        let cancel = cancel.child_token();
        if cancel.is_cancelled() {
            return MemoryDreamResponse::new(MemoryDreamDisposition::Cancelled);
        }
        let cancel_on_drop = V2DreamCancellationGuard(cancel.clone());
        let (completed_tx, completed_rx) = tokio::sync::oneshot::channel();
        let session = Arc::clone(self);
        let task = xai_grok_telemetry::session_ctx::spawn_local_in_session_ctx(async move {
            let mut outcome = MemoryDreamResponse::new(MemoryDreamDisposition::Cancelled);
            loop {
                if cancel.is_cancelled() {
                    break;
                }
                let pass = session
                    .execute_v2_dream(&target, &cancel, clock.clone())
                    .await;
                session.report_memory_cost().await;
                if pass.notify && !target.reports_to_client {
                    // The client reports this session's own memory. The log names the other
                    // workspace and what its Dream did.
                    tracing::info!(
                        target: xai_grok_telemetry::memory_log::TARGET,
                        workspace = %target.workspace.display(),
                        result = dream_notice(pass.outcome.disposition),
                        detail = pass.outcome.detail.as_deref().unwrap_or_default(),
                        "memory-v2 Dream of another workspace ended"
                    );
                } else if pass.notify {
                    session
                        .send_xai_notification(XaiSessionUpdate::MemoryDreamCompleted {
                            result: dream_notice(pass.outcome.disposition).to_owned(),
                            path: None,
                            automatic: matches!(invocation, V2DreamInvocation::Automatic),
                            detail: pass.outcome.detail.clone(),
                        })
                        .await;
                }
                outcome = outcome.then(pass.outcome);
                // Promotion can be deferred by the lease this Dream just released.
                // Retrying here makes rollout activation converge without requiring
                // a session restart or another completed turn.
                session
                    .promote_v2_hidden_observations(false, clock.clone())
                    .await;
                if !pass.coalesced {
                    break;
                }
            }
            let _ = completed_tx.send(outcome);
        });
        self.memory.dream_workers.track(task);
        let outcome = completed_rx
            .await
            .unwrap_or(MemoryDreamResponse::new(MemoryDreamDisposition::Failed));
        drop(cancel_on_drop);
        outcome
    }

    /// Packages the pass result. The caller sends the completion notification.
    async fn finish_v2_dream(
        &self,
        disposition: MemoryDreamDisposition,
        observation_count: usize,
        topics_affected: usize,
        coalesced: bool,
    ) -> V2DreamPass {
        V2DreamPass {
            notify: true,
            outcome: MemoryDreamResponse {
                disposition,
                observation_count,
                topics_affected,
                detail: None,
            },
            coalesced,
        }
    }

    /// `finish_v2_dream` for a pass that wrote nothing, with the cause the summary reports.
    async fn fail_v2_dream(
        &self,
        disposition: MemoryDreamDisposition,
        observation_count: usize,
        detail: String,
    ) -> V2DreamPass {
        let mut pass = self
            .finish_v2_dream(disposition, observation_count, 0, false)
            .await;
        pass.outcome.detail = Some(detail);
        pass
    }

    /// Execute one claim. `coalesced` is set when a trigger that arrived during
    /// the pass requires another iteration in the same tracked caller task.
    async fn execute_v2_dream(
        &self,
        target: &V2DreamTarget,
        cancel: &tokio_util::sync::CancellationToken,
        clock: xai_grok_memory::SharedV2Clock,
    ) -> V2DreamPass {
        use xai_grok_telemetry::memory_telemetry::{
            MemoryV2DreamDisposition, MemoryV2FailureClass,
        };
        let scope = target.scope;
        let cancelled = |coalesced| V2DreamPass {
            outcome: MemoryDreamResponse::new(MemoryDreamDisposition::Cancelled),
            coalesced,
            notify: false,
        };
        let started_at = std::time::Instant::now();
        if cancel.is_cancelled() {
            return cancelled(false);
        }
        // A splice plan that is durable and not applied blocks every other claim of the scope.
        // The splice engine finishes it.
        let has_splice_plan = xai_spawn::spawn_blocking({
            let scope_dir = target.scope_dir().to_path_buf();
            move || xai_grok_memory::v2_consolidation::has_pending_splice_plan(&scope_dir)
        })
        .await
        .unwrap_or(false);
        if has_splice_plan
            && self.memory.v2_config.rollout == crate::config::MemoryV2Rollout::Active
        {
            // The splice engine writes topic files itself.
            let scope_dir = target.scope_dir().to_path_buf();
            let now = clock.now_unix_seconds();
            let in_line = xai_spawn::spawn_blocking({
                let scope_dir = scope_dir.clone();
                move || xai_grok_memory::sync_scope_rows(&scope_dir, now)
            })
            .await;
            if !matches!(in_line, Ok(Ok(()))) {
                tracing::warn!("memory rows could not be brought in line before a splice plan");
            }
            let outcome = self
                .execute_batch_v2_dream(target, cancel.clone(), clock.clone())
                .await;
            let now = clock.now_unix_seconds();
            let imported = xai_spawn::spawn_blocking(move || {
                xai_grok_memory::import_scope_rows(&scope_dir, now)
            })
            .await;
            if !matches!(imported, Ok(Ok(()))) {
                tracing::warn!("memory rows could not take in the topics of a splice plan");
            }
            return self
                .finish_v2_dream(
                    outcome.disposition,
                    outcome.observation_count,
                    outcome.topics_affected,
                    false,
                )
                .await;
        }
        // A Dream of another workspace is this session's housekeeping: the client hears none of it.
        if target.reports_to_client {
            self.send_xai_notification(XaiSessionUpdate::MemoryDreamQueued)
                .await;
        }
        let owner = format!("session-{}", self.session_info.id);
        let now = clock.now_unix_seconds();
        let global = target.global.clone();
        let workspace = target.workspace.clone();
        let is_shadow = self.memory.v2_config.rollout == crate::config::MemoryV2Rollout::Shadow;
        let shown_bytes = shown_fact_bytes(
            self.memory_model_client()
                .await
                .map_or(0, |client| client.context_window),
        );
        let claimed = xai_spawn::spawn_blocking({
            let scope_dir = target.scope_dir().to_path_buf();
            let global = global.clone();
            let workspace = workspace.clone();
            let store_clock = clock.clone();
            move || {
                let store = xai_grok_memory::V2ConsolidationStore::open_with_clock(
                    &scope_dir,
                    scope,
                    &global,
                    &workspace,
                    store_clock.clone(),
                )?;
                let request = xai_grok_memory::DreamClaimRequest {
                    owner,
                    now,
                    duration: V2_DREAM_LEASE_DURATION,
                };
                let lease = if is_shadow {
                    store.claim_shadow(&request)?
                } else {
                    store.claim_at_most(&request, V2_DREAM_MAX_CLAIM)?
                };
                let Some(lease) = lease else {
                    return Ok::<_, xai_grok_memory::V2ConsolidationError>(
                        V2DreamClaimOutcome::NoWork,
                    );
                };
                let guard = V2DreamLeaseGuard::new(Box::new(store), lease, store_clock);
                let resumed = guard.store().resume_planned(guard.lease(), now);
                let resumed = match resumed {
                    Ok(resumed) => resumed,
                    Err(error) => {
                        guard.fail_now(now, "Dream plan recovery failed");
                        return Err(error);
                    }
                };
                if let Some(result) = resumed {
                    return Ok(V2DreamClaimOutcome::Resumed(result));
                }
                let input = match guard.store().fact_input(guard.lease(), now, shown_bytes) {
                    Ok(input) => input,
                    Err(error) => {
                        guard.fail_now(now, "Dream input preparation failed");
                        return Err(error);
                    }
                };
                Ok(V2DreamClaimOutcome::Fresh { guard, input })
            }
        })
        .await;
        let outcome = match claimed {
            Ok(Ok(claimed)) => claimed,
            Ok(Err(xai_grok_memory::V2ConsolidationError::Busy)) => {
                emit_v2_dream_lifecycle(
                    MemoryV2DreamDisposition::Busy,
                    0,
                    0,
                    started_at,
                    Some(MemoryV2FailureClass::Lease),
                );
                return self
                    .finish_v2_dream(MemoryDreamDisposition::Busy, 0, 0, false)
                    .await;
            }
            Ok(Err(error)) => {
                emit_v2_dream_lifecycle(
                    MemoryV2DreamDisposition::Failed,
                    0,
                    0,
                    started_at,
                    Some(classify_consolidation_error(&error)),
                );
                tracing::warn!(error = %error, "memory-v2 Dream claim failed");
                return self
                    .fail_v2_dream(
                        MemoryDreamDisposition::Failed,
                        0,
                        format!("Dream claim failed: {error}"),
                    )
                    .await;
            }
            Err(error) => {
                emit_v2_dream_lifecycle(
                    MemoryV2DreamDisposition::Failed,
                    0,
                    0,
                    started_at,
                    Some(MemoryV2FailureClass::Convergence),
                );
                tracing::warn!(error = %error, "memory-v2 Dream claim task panicked");
                return self
                    .fail_v2_dream(
                        MemoryDreamDisposition::Failed,
                        0,
                        format!("Dream claim task panicked: {error}"),
                    )
                    .await;
            }
        };
        let (guard, input) = match outcome {
            V2DreamClaimOutcome::NoWork => {
                emit_v2_dream_lifecycle(MemoryV2DreamDisposition::Noop, 0, 0, started_at, None);
                self.memory.record_dream_neutral();
                return self
                    .finish_v2_dream(MemoryDreamDisposition::NoWork, 0, 0, false)
                    .await;
            }
            V2DreamClaimOutcome::Resumed(result) => {
                emit_v2_dream_lifecycle(
                    MemoryV2DreamDisposition::Reconciled,
                    0,
                    result.affected_topics.len(),
                    started_at,
                    None,
                );
                self.memory.record_dream_result(true);
                return self
                    .finish_v2_dream(
                        MemoryDreamDisposition::Recovered,
                        0,
                        result.affected_topics.len(),
                        false,
                    )
                    .await;
            }
            V2DreamClaimOutcome::Fresh { guard, input } => (guard, input),
        };
        if cancel.is_cancelled() {
            guard.fail_retryable("Dream task cancelled").await;
            return cancelled(true);
        }
        if target.reports_to_client {
            self.send_xai_notification(XaiSessionUpdate::MemoryDreamStarted {
                observation_count: input.observations.len(),
            })
            .await;
        }

        let prompt = dream_prompt(&input);
        let check_plan = {
            let scope_dir = target.scope_dir().to_path_buf();
            let lease = guard.lease().clone();
            let clock = clock.clone();
            move |operations: Vec<xai_grok_memory::FactOperation>| {
                let (scope_dir, global, workspace) =
                    (scope_dir.clone(), global.clone(), workspace.clone());
                let (lease, clock) = (lease.clone(), clock.clone());
                async move {
                    xai_spawn::spawn_blocking(move || {
                        let store = xai_grok_memory::V2ConsolidationStore::open_with_clock(
                            &scope_dir, scope, &global, &workspace, clock,
                        )
                        .map_err(|error| error.to_string())?;
                        match store.check_fact_plan(&lease, &operations) {
                            Ok(()) => Ok(operations),
                            Err(error) => Err(error.to_string()),
                        }
                    })
                    .await
                    .unwrap_or_else(|error| Err(format!("Dream plan check panicked: {error}")))
                }
            }
        };
        let response = tokio::select! {
            biased;
            () = cancel.cancelled() => None,
            response = plan_v2_dream_with_repairs(
                &prompt,
                |items| self.run_v2_dream_model_call(items),
                check_plan,
            ) => Some(response),
        };
        let Some(response) = response else {
            guard.fail_retryable("Dream task cancelled").await;
            return cancelled(true);
        };
        let (operations, usage) = match response {
            Ok(result) => result,
            Err(error) => {
                let observation_count = guard.lease().observations.len();
                emit_v2_dream_lifecycle_with_usage(
                    self,
                    MemoryV2DreamDisposition::Retry,
                    observation_count,
                    0,
                    started_at,
                    Some(error.class),
                    error.usage,
                );
                let detail = error.detail;
                guard.fail_retryable(detail.clone()).await;
                self.memory.record_dream_result(false);
                tracing::warn!(error = %detail, "memory-v2 Dream model or plan failed");
                return self
                    .fail_v2_dream(
                        MemoryDreamDisposition::RetryRequired,
                        observation_count,
                        detail,
                    )
                    .await;
            }
        };
        if cancel.is_cancelled() {
            guard.fail_retryable("Dream task cancelled").await;
            return cancelled(true);
        }
        let (store, lease) = guard.into_parts();
        let observation_count = lease.observations.len();
        if self.memory.v2_config.rollout == crate::config::MemoryV2Rollout::Shadow {
            let shadow_clock = clock.clone();
            let shadow_result = xai_spawn::spawn_blocking(move || {
                let now = shadow_clock.now_unix_seconds();
                let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    store.complete_shadow_facts(&lease, &operations, now)
                })) {
                    Ok(result) => result,
                    Err(payload) => {
                        // A blocking-task panic must not strand the lease until
                        // expiry. Release it before preserving panic semantics.
                        let _ = store.fail_retryable(&lease, now, "shadow completion panicked");
                        std::panic::resume_unwind(payload);
                    }
                };
                let coalesced = result
                    .as_ref()
                    .is_ok_and(|_| store.has_coalesced_trigger().unwrap_or(false));
                (result, coalesced)
            })
            .await;
            return match shadow_result {
                Ok((Ok(_), coalesced)) => {
                    self.memory.record_dream_result(true);
                    emit_v2_dream_lifecycle_with_usage(
                        self,
                        MemoryV2DreamDisposition::Shadow,
                        observation_count,
                        0,
                        started_at,
                        None,
                        usage.clone(),
                    );
                    self.finish_v2_dream(
                        MemoryDreamDisposition::Shadow,
                        observation_count,
                        0,
                        coalesced,
                    )
                    .await
                }
                Ok((Err(error), _)) => {
                    self.memory.record_dream_result(false);
                    emit_v2_dream_lifecycle_with_usage(
                        self,
                        MemoryV2DreamDisposition::Retry,
                        observation_count,
                        0,
                        started_at,
                        Some(classify_consolidation_error(&error)),
                        usage.clone(),
                    );
                    tracing::warn!(error = %error, "memory-v2 shadow completion failed");
                    self.fail_v2_dream(
                        MemoryDreamDisposition::RetryRequired,
                        observation_count,
                        format!("Dream shadow completion failed: {error}"),
                    )
                    .await
                }
                Err(error) => {
                    self.memory.record_dream_result(false);
                    emit_v2_dream_lifecycle_with_usage(
                        self,
                        MemoryV2DreamDisposition::Failed,
                        observation_count,
                        0,
                        started_at,
                        Some(MemoryV2FailureClass::Convergence),
                        usage.clone(),
                    );
                    tracing::warn!(error = %error, "memory-v2 shadow completion task panicked");
                    self.fail_v2_dream(
                        MemoryDreamDisposition::Failed,
                        observation_count,
                        format!("Dream shadow completion task panicked: {error}"),
                    )
                    .await
                }
            };
        }
        let commit_clock = clock;
        let committed = xai_spawn::spawn_blocking(move || {
            let now = commit_clock.now_unix_seconds();
            let result = store.commit_facts(&lease, &operations, now);
            if let Err(error) = &result {
                let _ = store.fail_retryable(&lease, now, &format!("Dream commit failed: {error}"));
            }
            let coalesced = result
                .as_ref()
                .is_ok_and(|_| store.has_coalesced_trigger().unwrap_or(false));
            (result, coalesced)
        })
        .await;
        match committed {
            Ok((Ok(result), coalesced)) => {
                emit_v2_dream_lifecycle_with_usage(
                    self,
                    MemoryV2DreamDisposition::Committed,
                    observation_count,
                    result.affected_topics.len(),
                    started_at,
                    None,
                    usage.clone(),
                );
                self.memory.record_dream_result(true);
                self.finish_v2_dream(
                    MemoryDreamDisposition::Completed,
                    observation_count,
                    result.affected_topics.len(),
                    coalesced,
                )
                .await
            }
            Ok((Err(error), _)) => {
                emit_v2_dream_lifecycle_with_usage(
                    self,
                    MemoryV2DreamDisposition::Retry,
                    observation_count,
                    0,
                    started_at,
                    Some(classify_consolidation_error(&error)),
                    usage.clone(),
                );
                self.memory.record_dream_result(false);
                tracing::warn!(error = %error, "memory-v2 Dream commit failed");
                self.fail_v2_dream(
                    MemoryDreamDisposition::RetryRequired,
                    observation_count,
                    format!("Dream commit failed: {error}"),
                )
                .await
            }
            Err(error) => {
                emit_v2_dream_lifecycle_with_usage(
                    self,
                    MemoryV2DreamDisposition::Failed,
                    observation_count,
                    0,
                    started_at,
                    Some(MemoryV2FailureClass::Convergence),
                    usage,
                );
                self.memory.record_dream_result(false);
                tracing::warn!(error = %error, "memory-v2 Dream commit task panicked");
                self.fail_v2_dream(
                    MemoryDreamDisposition::Failed,
                    observation_count,
                    format!("Dream commit task panicked: {error}"),
                )
                .await
            }
        }
    }

    async fn run_v2_dream_model_call(
        &self,
        items: Vec<ConversationItem>,
    ) -> Result<
        (
            String,
            xai_grok_telemetry::memory_telemetry::MemoryV2ModelUsage,
        ),
        V2DreamModelFailure,
    > {
        use xai_grok_telemetry::memory_telemetry::MemoryV2FailureClass;
        let super::memory_control::MemoryModelClient {
            client: sampling_client,
            model,
            ..
        } = self
            .memory_model_client()
            .await
            .map_err(|error| V2DreamModelFailure {
                class: MemoryV2FailureClass::Model,
                detail: error.to_string(),
                usage: xai_grok_telemetry::memory_telemetry::MemoryV2ModelUsage::default(),
            })?;
        let sampling_client = self.memory_billed_client(
            sampling_client,
            &self.memory.token_totals.dream_cost_usd_ticks,
        );
        let (model, reasoning_effort) =
            super::memory_capture::resolve_dream_model_and_effort(&self.models_manager, model);
        let request = ConversationRequest {
            items,
            tools: vec![],
            model: Some(model.clone()),
            reasoning_effort,
            json_schema: Some(dream_plan_schema()),
            x_grok_conv_id: Some(format!("dream-v2-{}", uuid::Uuid::new_v4())),
            x_grok_req_id: Some(format!("xai-dream-v2-{}", uuid::Uuid::new_v4())),
            x_grok_session_id: Some(self.session_info.id.to_string()),
            x_grok_agent_id: Some(xai_grok_telemetry::id::agent_id()),
            ..Default::default()
        };
        xai_grok_sampler::timeout_excluding_queue(
            V2_DREAM_MODEL_TIMEOUT,
            sampling_client
                .conversation_collect_with_idle_timeout(request, V2_DREAM_MODEL_IDLE_TIMEOUT),
        )
        .await
        .map_err(|_| V2DreamModelFailure {
            class: MemoryV2FailureClass::Timeout,
            detail: "v2 Dream model call timed out".to_owned(),
            usage: xai_grok_telemetry::memory_telemetry::MemoryV2ModelUsage::default(),
        })?
        .map(|response| {
            let usage =
                crate::session::memory_observation::memory_v2_model_usage(&model, &response);
            (response.assistant_text(), usage)
        })
        .map_err(|error| V2DreamModelFailure {
            class: MemoryV2FailureClass::Model,
            detail: format!("v2 Dream model call failed: {error}"),
            usage: xai_grok_telemetry::memory_telemetry::MemoryV2ModelUsage::default(),
        })
    }
}

#[cfg(test)]
#[path = "v2_memory_dream_tests.rs"]
mod tests;
