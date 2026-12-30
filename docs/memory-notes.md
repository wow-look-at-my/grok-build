# Memory notes

Memory-v2 needs no command. It has none for saving or consolidating. There is no `/flush` and no `/dream`: the shell's builtin table and the pager's registry hold neither. The `memory/flush` and `memory/dream` extension methods stay for an ACP client that wants to wait for a capture or force a Dream.

## Always on

- Memory has no switch. `MemoryConfig::resolve` reads no key, environment variable or remote setting that turns memory off or changes when it runs. The pager has no flag for it, and `/memory` has no key for it. `no_config_key_turns_memory_off_or_changes_how_it_runs` is the guard.
- `[memory_v2] capture_status_enabled` is the only v2 key. It shows capture notices and changes nothing else.
- A config file that still holds a former switch gets that key reported with the other unrecognized keys (`a_former_memory_switch_is_reported_as_unused`).
- Every session has memory. A working directory with no project shares one workspace scope, `workspaces/no-project` (`has_no_project` in `xai-grok-memory/src/storage.rs`): a temporary directory or the filesystem root. This also covers the home directory, or a path in its `Downloads` or `Desktop`. A checkout with a repository identity keeps the scope of its repository, also in a temporary directory.
- A session has no memory only when the store failed to open. `/memory` says so.
- Its main checkout names a repository with no remote (`main_checkout`). A subdirectory and a linked worktree of it share one workspace scope.

## The database is the store

- Every memory item is a row in the `memory_state.sqlite` of its scope. Each connection turns foreign keys on. `ensure_schema` in `xai-grok-memory/src/v2_consolidation.rs` creates the tables, and the capture store and the consolidation store both run it.
- A fact belongs to a section, and a section belongs to a topic. A fact names the observation rows it came from (`memory_fact_sources`). An observation names the capture job that wrote it and the operation that archived it (`memory_observations` in `v2_observation_rows.rs`). The database refuses a row that names a thing that is not there.
- Capture writes the observation row in the transaction that records its file (`persist_outcome`). The archive transaction marks the row (`mark_archived`).
- The Markdown files are a read-only mirror of the rows. Text from a file becomes rows at the first read of a scope and at `grok memory import`, and nowhere else. The legacy carry-over writes each carried topic into the rows in the transaction that writes its file (`take_in_host_topic`).
- A topic changes only as fact rows. `FactOperation` is the only plan a build of the product accepts. The whole-file plan (`TopicOperation`, `commit`) and `import_scope_rows` compile for tests only, where they set up a store.
- The tool-facing `MemoryV2Access` refuses a write to a topic or a note (`refuse_model_write` in `v2_access.rs`). The host writes through the typed functions of the policy.
- `bring_in_line` (`v2_observation_rows.rs`) reads a scope into rows one time and sets the `memory_rows_read` key in `meta`. After that it only repairs: it draws again each topic file and each pending note file whose hash is not the hash of its row. It runs at each claim and before each plan.
- `sync_memory_rows` runs it for every scope at session start. That first run reads a store that held only files into rows: its topics, its pending notes and its archived notes. A scope of another workspace is touched one time only.
- Readers trust a file only when it is the text of a row. `V2StateLedgers::mirror` holds the hash each file must have, and `is_memory_file` checks it for recall, the index and the `/memory` list. `state_ledgers_for_read` repairs the mirror first when a file differs. A file with no row is not memory.
- A claim takes a manual inbox note only when a pending row has its hash (`manual_inbox_notes`). `/remember` writes that row (`record_note_file`). A forget retires the rows (`forget_rows`), so nothing draws the file again.
- A leaves the inbox with no archive keeps its row and loses its text. An archived note whose file the retention removed does the same. The facts that name the note keep their reference.
- `grok memory export <dir>` writes the rows of every scope as a Markdown tree (`export_all_scope_rows`). The tree has the layout of the memory directory. `grok memory import <dir>` reads such a tree back (`import_tree`). A topic of the tree makes its rows state what its file states: a kept line keeps its row. A dropped line is retired. A topic or a note that the tree lacks stays as it is. Only a person at the terminal starts an import.
- `grok memory list` prints the topics, sections and facts of a scope with the fact ids (`list_facts` in `xai-grok-memory/src/v2_fact_edits.rs`). `grok memory fact add|replace|retire|restore` changes one fact in one transaction and draws its topic again. A replace and a restore write a new row and name the old one as `superseded_id`. Each edit is a row of `memory_fact_edits` with its `--source` and `--reason`.
- Every `grok memory` command takes `--grok-home <path>` and `--json`. A scope is `global` or `workspace:<name>`.
- `export --topics-only` writes the topics and no note. Each exported scope holds `tombstones.json` (`SyncSidecar`): the retired facts with `retired_at`, and the `created_at` of each live fact. `statement_key` names a fact, the SHA-256 of its text in lowercase with each run of white space as one space (`statement_key_hash`).
- `import --merge` is a union (`merge_topics`). A fact that only the tree states is added. A fact that only the rows state stays. A tombstone retires a live fact that is older than it. A fact that the rows retired comes back only when the tree wrote it after that. Within one topic, a fact is the same fact in any section.
- `import --create-missing-scopes` makes the database of a scope that the tree holds and the machine lacks. `--scope` limits an export or an import to the named scopes.
- `scripts/grok-memory-sync.ts` speaks the same tree for a store that holds its topics as files and has no fact commands. It changes only the lines of one fact, and it records each topic write in `memory_v2_changes`. It refuses a store whose change log has other columns. `node --test scripts/grok-memory-sync.test.ts` runs its tests. No CI job runs them, and no test runs it against such a store.
- The policy covers the file tools. The command sandbox covers shell commands: `memory` and `memory-v2` are in `GROK_HOME_PROTECTED_NAMES` (`xai-grok-sandbox/src/command/protected.rs`). A sandboxed command cannot write the files or the database.
- The shell tool refuses a command that names the memory directory, with or without a sandbox (`memory_command_violation` in `xai-grok-tools/src/implementations/grok_build/bash/memory_safety.rs`). It matches the text of the command. A command that reaches the directory another way gets past it, and only the sandbox stops that one. A file it changes reaches no row, no reader takes it, and the next repair draws the file again.

## Capture

- A capture job runs after every completed or stopped prompt turn (`enqueue_v2_turn_capture` in `acp_session_impl/memory_capture.rs`). The extractor has no tools. Its only write is the host's `V2CaptureStore::commit`.
- `EXTRACTION_SYSTEM_PROMPT` names what to keep, because the user never asks for a memory: where things are, user preferences, corrections, project facts. It refuses a limit that the user set for one request ("do not run it now"), because a later session reads a stored limit as a standing rule. The refusal covers a limit written as a clause of another fact. A change to it needs a new `PROMPT_VERSION` (`session/memory/v2_capture.rs`).
- Each writer of memory carries the refusal: capture and the Dream prompt (`V2_DREAM_SYSTEM_PROMPT`). The main agent is no writer. The `<memory>` section of `xai-grok-agent/templates/prompt.md` tells it that no tool writes a memory file. A request to remember or to forget reaches memory through capture: the extractor records it, and Dream adds or retires the fact.
- The request carries `recorded_memory_index`, the manifests of both scopes. The extractor skips a fact that the index lists. The index is rendered with `V2ManifestBudget::stored_facts()`: pending observations first, then every topic. An index that leaves out a pending note lets the extractor record the same fact on the next turn.
- The request carries `standing_instructions`, the headings of the loaded instruction files (`standing_instruction_headings`). The extractor does not record a rule that a heading names. Those files load in every session, so a stored copy only repeats them and goes stale.
- The extractor leaves out what holds for one task only. This covers a commit id, a pull request number, a branch made for one change, a scratch file. It leaves out a draft that the user rejected, and a preference that a heading of `standing_instructions` already states. It marks a fact that names a thing of the repository as `workspace`.
- `V2CaptureStore::without_recorded` runs before each commit, in both scopes. It drops an observation whose statement and body repeat a pending note word for word. A changed word is a new fact, because a correction differs from the fact it corrects by one word.
- Capture and Dream call the model that the `memory_flush` slot names (`memory_model_client` in `memory_control.rs`). An unset slot keeps the session model.
- Each observation has a `scope`. `parse_scoped_model_outcome` splits them. A `global` one holds in every repository and goes to the global scope. An absent scope is the workspace.
- `commit_global_observations` runs BEFORE the workspace commit, under the range of the workspace job. A crash between the two leaves the workspace job to run again. The finished global job then takes nothing more. The other order loses the global observations.

## Consolidation (Dream)

- `V2_DREAM_SCOPES` lists both scopes. Promotion, garbage collection and Dream loop over it. A new scope-bound step must use it, or the global inbox grows without limit.
- `evaluate_automatic_v2_dream` runs after a capture that wrote observations and at session start (`resume_v2_capture`). Nothing polls it. The gate is `V2_DREAM_MIN_PENDING_COUNT` or `V2_DREAM_MAX_PENDING_AGE`.
- A plan the store refuses does not end the pass. `plan_v2_dream_with_repairs` sends the plan back to the model with the reason from `V2ConsolidationStore::check_fact_plan`, up to `V2_DREAM_PLAN_REPAIR_ROUNDS` times. Without that, the next Dream gave the model the same input and got the same refusal. The lease covers every round (`V2_DREAM_LEASE_DURATION`).
- One pass claims at most `V2_DREAM_MAX_CLAIM` observations (`claim_at_most`). The claim leaves the trigger set while more pends, so the pass loop in `run_v2_dream_with_cancel` runs again after a commit. A failed pass leaves its notes pending. With no bound, each later pass was larger than the one that failed.
- The rows are the topics. `memory_state.sqlite` holds each topic as rows with foreign keys. A topic file is those rows drawn as Markdown (`render_topic`). Dream never writes a whole topic.
- The row code is `xai-grok-memory/src/v2_facts.rs`. A plan holds `FactOperation` values.
- A plan is a list. A fact that the plan does not name keeps its row and its line. A retired or replaced fact keeps its row, with `retired_at` set. One claimed path in `evidence` is enough: an incorrect path beside it is ignored.
- `fact_input` brings the rows in line with the files before each plan (`sync_files`). A file with no row is read in. A file that changed outside the rows is read again: a fact it still states keeps its id, and a fact it dropped is retired. A topic that the agent or a person edits by hand therefore stays valid. A file that holds only a stand-in changes no row.
- A plan changes only a fact that its input showed (`memory_facts_shown`). `views` shows every topic in full while the fact text fits `shown_fact_bytes` of the model window. Over that, it shows the topics that share the most terms with the claimed notes. The rest go to `other_topics` by name, and a topic listed there still takes a new fact.
- The store refuses a statement that is a stand-in or that holds a heading (`clean_statement`). It refuses a replacement that keeps under a quarter of a long fact. It refuses a plan that retires more than `RETIRE_MAX_PERCENT` of the facts it was shown. Each reason goes back to the model through the repair rounds.
- `merge` moves every row of its sources into one topic and keeps each old name in `memory_topic_redirects`. A later `add` to an old name lands in the topic that took it in. A fact that both topics state kepts one time.
- The store refuses a plan for a topic whose file changed after `fact_input` read it (`reject_outside_change`). The plan was made from the rows, so its text overwrites that change. The next pass reads the change first.
- The plan and the row changes commit in one transaction (`commit_facts`). The topic files are then written from `consolidation_topic_changes`. The next claim finishes a plan that a crash left after that transaction.
- `no_change` writes no topic. A plan of only `no_change` operations archives the claim. The store refuses a `no_change` for a note when the rows hold under half of the paths, versions and names it gives (`reject_unheld_notes`). An `add` of a fact that its topic states already counts as a `no_change`.
- `sweep_other_workspace_inboxes` runs at session start, after this session's own scopes. It runs Dream on other workspaces that hold overdue notes, a bounded number per start. A workspace otherwise gets a Dream only from a session that runs in it. The result of a swept workspace goes to the log, not to the client, which reports this session's own memory.
- There is no splice engine. A plan that an earlier version left in `batch_dream_batches` is released at the next claim (`release_whole_file_plans`). Its notes are still pending. That claim takes them.
- A claim puts back the last real text of a topic that holds only a placeholder (`restore_placeholder_topics`). The ledger keeps the text of every committed topic write.
- A claim fails every open operation that no live lease holds. An open operation keeps its notes out of later claims.
- Dream runs at medium effort where the model offers it (`resolve_dream_model_and_effort`). Capture stays at low effort.
- `MemoryDreamCompleted.detail` carries the cause of a pass that wrote nothing. The pager prints it in the "did not finish" line.
- A forced Dream (`memory/dream`) runs both scopes. `combine_scope_outcomes` reports the first failure, and a scope with no work never hides the other.

## Index

- `MEMORY.md` and the injected index never drop a topic while its file name fits (`render_two_tier` in `xai-grok-memory/src/v2.rs`). The most-read topics get a line with title and description. By file name under `## More topics`, the rest are listed.
- Pending observations take the room the topics leave, newest first. A closing line counts the ones that do not fit.
- After a compaction, the fresh index takes the place of the one in the system message (`with_memory_index` in `helpers/memory_context.rs`). The conversation never holds indexes that disagree.

## Recall

- The model also searches by itself. A v2 session offers `memory_search` and `memory_get` over `V2RecallBackend` (`xai-grok-memory/src/v2_recall_backend.rs`). That backend runs the recall engine with `V2RecallConfig::on_demand`: one matched word is enough. A short query is a query, and a note that automatic recall rests is still found. `memory_get` returns only a file that is the text of a row.
- A reminder and a search result say which relative paths in backticks are not under the session directory now (`missing_paths_note`). The note stays as it is. The reader learns that this part of it is out of date.
- `inject_memory_recall` (`acp_session_impl/memory_recall.rs`) is not a tool. It runs before each model round on the conversation items it has not read. A new prompt (`recall_prompt`: a person's message, an interjection or another agent's message) is the whole query.
- A round with no new prompt queries the model's own new prose (`recall_model_text`), with `V2RecallQuery::mid_task` set. Tool-call arguments and tool results stay out: they hold paths and code that share words with every note. Mid-task gates are stricter. A word match needs matched terms that name the note's subject and one more matched term. A semantic hit needs `MID_TASK_EXTRA_STANDARD_SCORE` more, and at most one note comes back. Without those gates a note matched on almost every round. A note of either scope also needs a path, a version or a name that the model's text holds (`specific_terms`).
- A note that mostly repeats the instruction files is not returned (`V2LoadedText`, `V2RecallQuery::loaded`). At least half of its word triples are in those files. The session builds that text one time from `agents_md_files`.
- An observation that the asking session captured is never returned (`V2RecallQuery::session_id`). Capture writes it from the conversation, so a reminder of it repeats what was just said.
- A file written since the live conversation began is never returned (`V2RecallQuery::conversation_start`, kept in `RecallState`). Consolidation turns the session's observations into a topic within minutes, and a topic names no session. A compaction clears the start time, because the conversation no longer holds what those files say.
- A subagent runs no recall. Its prompt is a brief its parent wrote.
- A file is returned one time for a conversation, one chunk for each recall. The reminder names the file, so its other chunks need no reminder. A recall returns at most `max_hits` files.
- A hit goes to the model as a `<memory-recall>` reminder and to the client as `MemoryRecalled`. Each line carries `ref <key>`. `seen_recall_keys` reads those keys back from the live conversation. That is the whole "one time for each conversation" rule. A compaction, a rewind, a fork or a resume needs no extra state.
- Only the first reminder of a live conversation carries the whole preamble (`format_recall_reminder`). A later one opens with one sentence that still says the notes are history. A conversation with no key in it counts as new, so the first reminder after a compaction carries the whole preamble again.
- `RecallState::reset` runs where `context_injected` is cleared. A conversation shorter than the cursor also resets it.
- The engine is `xai_grok_memory::V2Recall` (`v2_recall.rs`). It reads `topics/` and `observations/_inbox/` of both scopes into memory and reads a file again only when its size or modification time changes. It never reads a path that `excluded_manifest_paths` hides.
- Word matching needs no database. A chunk qualifies on the summed inverse document frequency of the query terms it holds, so a word that every chunk has adds nothing. Observation bookkeeping keys (session id, model name) are not searchable text.
- A word match must name the chunk's subject. One matched term sits in the file title, a heading of the chunk, or an observation's keywords and aliases (`subject_terms`). Terms that only the body shares say the prompt and the note use the same vocabulary. They do not say the prompt is about the note.
- A prompt with no content word recalls nothing. A prompt under `MIN_PROMPT_WORDS` words needs `MIN_PROMPT_TERMS` words that can name a thing (`MIN_NAMING_TERM_CHARS`). An acknowledgment says nothing about a note, and a short question still goes to the search by meaning.
- A subject term counts only when it is rare (`SUBJECT_MIN_WEIGHT_SHARE`). A word that most notes share names none of them.
- The search only finds what is near the prompt. A judge model says which of it is about the prompt (`judge_memory_recall` in `acp_session_impl/memory_recall_judge.rs`). The recall runs with `V2RecallQuery::judged`. The engine returns up to `JUDGE_CANDIDATES` candidates. The judge reads the prompt and each candidate and replies `{"show": [numbers]}`. An empty list shows nothing. The judge runs only when the search found a candidate.
- The judge's model is the `memory_recall` slot (`models.memory_recall`, `GROK_MODEL_MEMORY_RECALL`). Unset, it is the session's model. The turn waits on the call, so a small model belongs there. Its cost counts as recall cost.
- A judge that fails, runs past `JUDGE_TIMEOUT` or replies. This is with no such object costs the recall nothing but its candidates that do not stand alone (`V2Recall::without_judge`). A hit stands alone (`V2RecallHit::anchored`) when the prompt shares an anchor with the note, or the vector match is a full one (`FULL_MATCH_STANDARD_SCORE`). The log gets one warning for each such recall.
- An anchor (`is_anchor`) is a shared term that is rare in the corpus, is long enough to name a thing. It holds a digit or `_`, and is not in `COMMON_WORDS`. A word match needs one. A reminder line lists the anchors as what matched, not the other shared words.
- A chunk with under `MIN_RECALL_BODY_CHARS` characters outside its headings is not recalled. A title alone tells the reader nothing.
- A reminder line carries the date its file last changed and the terms that matched. A snippet ends between lines.
- `missing_paths` reports a path a note names only when it ends in a file extension and its own directory is in the workspace. A branch name, a config key, a flag and a file of another checkout are not files of this workspace.
- Recall counts each showing of a file in `memory_v2_recall_shown` (`record_recall_shown` in `v2_topic_reads.rs`). A file shown `UNOPENED_SHOWN_LIMIT` times in a row with no read is shown no more (`unopened_recall_paths`). A read of the file or a change to it starts the count again.
- Only the most distinctive query terms are matched (`max_query_terms`): frequent in the query, rare in the corpus.
- A standard score judges a semantic hit, not by a fixed cosine. Each embedding model puts cosines on its own scale: one model scores every pair high, another scores a true match low. `BASELINE_NOTES` are embedded once for each model. A chunk's cosine with the query is compared with the mean and the spread of the query's cosines with those notes. `min_standard_score` is the gate. `runner_up_fraction` drops a weaker chunk that sits beside a strong one.
- An embedding model is a provider's model. Each provider listing gives its embedding rows to `ModelsManager::embedding_models` and keeps them out of the chat catalog (`take_embedding_models` in `model_provider_discovery.rs`). A local runtime marks them itself. `is_embedding_row` judges an OpenAI-style row (`remote/client.rs`): a mark in the row first, then the model name. This is because the plain listing carries an id and nothing else.
- `[memory.embedding].model` holds `<provider id>/<slug>`. `pick_embedding_route` (`memory_state.rs`) resolves it at each recall. `resolve_provider_embedding_sampler_config` builds the call, the way a chat model of that provider is. So it carries the provider's key, headers and hops, and no key of another endpoint.
- With no model in the config, recall takes the first listed one. Discovery puts the models of a local runtime first, because they cost nothing. The lookup runs at each recall, so a session that started before the listing still gets the model.
- A config file can still name an endpoint by hand: `base_url`, with `api_key_env` for its key. The model then goes there as written (`embedding_endpoint` in `spawn.rs`), and the chat model's key never does. No settings row edits these keys.
- No request carries `dimensions` unless the config file sets a size (`request_dimensions`). Memory-v2 stores each vector at the size the model returns. Only the legacy index, which has one fixed vector size, still asks for its size.
- Missing texts go out in requests of `embed_batch_size`, the baseline first, and each request stores its vectors. A failed or late request keeps the ones before it. No new request starts after `embed_time_budget`. No chunk is judged while a baseline note has no vector.
- `EmbeddingFailures` (`memory_state.rs`) decides when `MemoryRecallDegraded` goes out, one time for a session. After failed recalls in a row, or at once for a provider with no credential. A local model misses one deadline while it loads. The pager prints the notice. Recall keeps its word matches.
- No listing is made for recall: a runtime that is no configured provider is never asked.
- The memory listing carries `recall_embedding`, the model in use. The memory browser draws it. An automatic choice is on screen.
- Vectors are optional. A cached vector is deleted when its chunk leaves the corpus. With `[memory.embedding].model` set, chunk vectors are cached in the `recall_embeddings` table of the scope's `index.sqlite`, keyed by text hash and model. A provider failure or a slow call returns the word matches and logs one error for the session. It never fails the turn.

## Cost

- Every memory model call is billed to the session ledger like any side call. Its client also carries a `MemoryUsageSink` (`session/billed_client.rs`), which adds the price of the call to one total in `MemoryV2TokenTotals`: capture, consolidation or recall. `memory_billed_client` wraps a chat client. Recall wraps the sink of its embedding provider.
- The totals come from the sink, not from a response. A retry, a backend switch and a call that failed after its usage arrived are all in them. `price_model_call` prices a call whose provider reports no cost.
- `report_memory_cost` sends `MemoryCost` with the totals and the new session total after each capture, each Dream pass and each recall that used a provider. An unchanged total sends nothing. The pager adopts the session total and shows the memory share in the status bar and in the `/memory` modal.
- A new kind of memory model call must go through `memory_billed_client` or `memory_usage_sink`. Otherwise it is billed but missing from the memory share.

## Settings

- `/settings` → Memory is a group row (`MEMORY_CHILDREN` in the pager's `settings/defs.rs`). Its only row is the embedding model. No row turns memory off, and no row asks for an endpoint, a key variable or a vector size.
- The model row is a picker (`DynamicEnumSource::EmbeddingModels`). Its choices are the embedding models the shell lists, after an automatic choice that names the model it resolves to. The list rides the `_meta` of each model state (`EMBEDDING_MODELS_META_KEY`, `ModelsManager::with_embedding_models`), so it reaches the pager with the chat catalog and changes with it.
- One action carries every row: `Action::SetMemorySetting { key, value }`. The shell's `MemorySetting` maps a key to its internal table path, and `apply_memory_setting` writes it. The automatic choice removes the key.
- A picked model names its provider. An endpoint key that the config file names by hand sends it elsewhere, so the model write clears each one (`EMBEDDING_ROUTE_KEYS` in `settings_writes.rs`). A model that only the config file names keeps a row in the picker, and an unchanged pick writes nothing.
- A typed name that no listing carries gets one picker row for each provider (`typed_embedding_model_choices`). The shell sends those providers in the same catalog (`EmbeddingCatalog::providers`). So a model that a listing leaves out still goes to an endpoint that is already configured.
- The agent reads the memory config at startup (`set_memory_config`).
- A new embedding model needs no restart. The config watcher's `ConfigUpdate::Memory` reaches `ModelsManager::set_configured_embedding` (`apply_reload` in `agent/config_reload.rs`). Each session reads that choice at its next recall, over the one it started with.
- The memory browser draws `recall_status_line` above the cost line: word matching alone, or the embedding model with its endpoint. It reads the options the pager started with (`AppView::memory_recall_line`), because the agent runs with those. A row edited since then does not change it.

## Tests

- `xai-grok-memory`: `v2_recall_tests.rs` drives the engine on real scope directories.
- `xai-grok-memory`: `v2_facts_tests.rs` drives the topic rows through real claims and commits. It reads the topic files back, and it checks that the database refuses a row that breaks the structure.
- `xai-grok-memory`: `v2_recall_live_tests.rs` runs recall against a served embedding model. Its tests are ignored, because CI serves no model. The prompts share no distinctive word with their note, and word matching is off, so each hit comes from the model alone. Run it when the gate or the query changes:

```bash
GROK_LIVE_EMBEDDING_BASE_URL=http://127.0.0.1:8791/v1 GROK_LIVE_EMBEDDING_MODEL=bge-small-en-v1.5 \
  cargo test -p xai-grok-memory --lib live_ -- --ignored --nocapture
```

```text
model                  paraphrases recalled   wrong note first   unrelated prompts that recalled a note
bge-small-en-v1.5      4 of 9                 0                  0 of 12
all-MiniLM-L6-v2       5 of 9                 0                  0 of 12
gte-small              4 of 9                 0                  0 of 12
nomic-embed-text-v1.5  5 of 9                 0                  1 of 12
bge-base-en-v1.5       4 of 9                 0                  0 of 12
bge-large-en-v1.5      7 of 9                 0                  0 of 12
bge-m3                 3 of 9                 0                  0 of 12
e5-large-v2            3 of 9                 0                  0 of 12
multilingual-e5-large  3 of 9                 0                  0 of 12
mxbai-embed-large-v1   7 of 9                 0                  2 of 12
all-mpnet-base-v2      7 of 9                 0                  2 of 12
```

On the last models a true match and a false one score the same (3.7 against 3.6), so no gate separates them. A false recall costs one reminder that the model can ignore.
- `xai-grok-pager-pty-harness`: `live_model::live_session_recalls_a_note_only_for_the_prompt_that_asks_about_it` runs the real pager through a session of several prompts against a live model, with tools and capture on. It prints the notes recalled for each prompt. Run it when a recall rule changes. It needs the `GROK_LIVE_*` variables that [background-waits-and-the-goal-check.md](background-waits-and-the-goal-check.md) names.
- `xai-grok-pager-pty-harness`: `live_model::live_later_session_knows_what_an_earlier_session_was_told_in_passing` runs the real pager through sessions in separate processes. The earlier one hears a preference and a location in passing. The later one must answer with the location and apply the preference. Only memory carries them over. The earlier session must show its memory spend: `mem $` in the status bar and `Memory cost:` in `/memory`.
- `xai-grok-pager-pty-harness`: `pty_e2e/memory_recall_uses_a_local_embedding_model.rs` runs the pager with a mock Ollama as a provider and no embedding config. A prompt that shares no word with a topic must recall it, and `/memory` must name the model.
- `xai-grok-pager-pty-harness`: `live_model::live_recall_matches_by_meaning_through_a_real_ollama` runs that same session against a real Ollama. It needs `GROK_LIVE_OLLAMA_URL` (the `/v1` base URL) and `GROK_LIVE_OLLAMA_EMBEDDING_MODEL` (the embedding model the runtime lists first). Run it when the listing code changes: the mock only repeats what the code expects of `/api/show`.
- `xai-grok-pager-pty-harness`: `live_model::live_a_note_is_recalled_again_after_a_compaction` runs the real pager against a live model. A note is recalled for the first prompt about it, not for the second, and again for the first prompt after `/compact`.
- `xai-grok-shell`: `tests/it/memory_recall_e2e.rs` drives a real agent against the mock model. It needs a workspace outside the system temp directory, because memory is off for a temp workspace.
- `xai-grok-pager-pty-harness`: `pty_e2e/memory_cost_is_visible.rs` runs the pager against a mock that reports a price. It asserts the `mem` figure in the status bar and the cost line in `/memory`.
- `xai-grok-pager-pty-harness`: `pty_e2e/memory_settings_pty.rs` runs the real pager with a mock Ollama as a provider. The model row must name the provider's embedding model, and its picker must list it. It reads `config.json` after each edit and opens the rows again after a restart.
- `xai-grok-shell`: `memory_recall_e2e.rs` has `recall_uses_the_embedding_model_a_provider_lists_with_that_providers_key`. The config names a provider and no embedding option. The embedding calls must carry that provider's key and no `dimensions`.
- `MvpAgent::new` does not read `Config::memory_config`. The binary's startup calls `set_memory_config` after it. The test harness does the same only through `connect_and_auth_with_memory`, so every other harness session runs with no memory.
