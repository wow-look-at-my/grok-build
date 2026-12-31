# Cross-Session Memory

Memory lets Grok recall facts, decisions, and patterns from earlier sessions. Grok indexes the information you save and searches it automatically, so a new session can reuse relevant context.

---

## What Is Memory?

Without memory, each Grok session starts fresh: the model knows nothing about previous sessions. With memory, Grok can:

- Recall project conventions you explained before.
- Reuse debugging steps that worked.
- Carry architectural decisions forward across sessions.
- Avoid re-asking questions it already has answers to.

Memory is on by default and uses the v2 topic and observation pipeline.

### How memory is organized

Memory has two scopes. Global memory holds facts that apply across all your
projects; workspace memory holds facts about one repository. Clones and
worktrees of the same repository share one workspace scope.

Each scope keeps its knowledge as ordinary Markdown files. `topics/` holds curated notes, one file per subject, and is what Grok reads at the start of a session. New facts captured after each turn, including a turn you stop before it finishes, land as small observations. Those observations are ones that a later consolidation pass folds into topics. A bounded generated index of both scopes is injected into the model's context once per session so it can decide which topics to open.

### Where memory is stored

Each scope keeps its memory in a SQLite database, `memory_state.sqlite`, with foreign keys turned on. A topic has sections. A section has facts, and each fact names the notes it came from. Each note names the capture that wrote it and the consolidation that archived it. The database refuses a row that points at something that is not there.

The Markdown files beside the database are a read-only copy of it, for you to read. Nothing reads them back. The model has no tool that writes one. Its shell tool refuses a command that names the memory directory. A sandboxed command cannot write there at all. A file that something changed anyway is ignored, and Grok writes it again from the database.

A memory store from an earlier version, which held only files, is read into the database the first time a session starts.

To change memory by hand, export it, edit the export, and import it. See [CLI Commands](#cli-commands).

### Memory runs by itself

You do not tell Grok to remember. You do not run a command to save.

- **Capture.** After every turn, a background call reads the turn and records what a later session needs. Where things are (files, commands, URLs, config keys), your preferences, your corrections, and project facts with their reasons. It does not record a fact the memory index already lists.
- **Scope.** A fact that holds in every repository, such as how you like to work, goes to global memory and follows you to other projects. A fact about this repository goes to workspace memory.
- **Consolidation.** Observations become topics when enough of them wait, or when the oldest one waited a while. Grok checks this after each capture and when a session starts, so notes from yesterday are topics today.
- **Recall.** When you send a prompt, Grok searches stored memory with that prompt. In the middle of a task, Grok also searches with its own new text, under stricter rules and for at most one note. The text must name the note's subject. Tool calls and their output start no search. A note that matches is shown to the model with its file path, and the scrollback shows a `Recalled from memory` line. Each memory file is shown one time for each conversation. A note or topic that was written from the conversation you are in is never shown back to it. A compaction removes the reminders. A file can be shown again after it. A short reply such as "ok" starts no search. A note that was shown in several conversations and never opened is not shown again until someone reads it or it changes.

Recall matches on words by default, and a word match counts only when your prompt names what the note is about. This covers its title, a heading or its keywords. Set `memory.embedding.model` to an embedding model to add meaning-based matches. Recall then also finds a note that shares no word with what you typed. It adjusts to the model you chose, so no similarity threshold needs tuning.

A match is only a candidate. Before a note reaches the conversation, a model reads it beside your prompt and decides whether the prompt is about it. Most candidates are refused, and a short remark or a status question gets none. Pick that model in `/settings` → **Memory** → **Memory recall model** (`models.memory_recall`). Unset, it is the session's model. The turn waits for its answer, so a small, fast model is the right choice.

When it gives no answer in time, recall shows only a shares a specific name with your prompt.

There is no command for saving or consolidating: both run by themselves.

### What memory costs

Capture, consolidation and recall each call a model, and each call is billed to the session. These calls are part of the session total in the status bar. When memory spent anything, the status bar adds the memory share after the total, for example `$0.52 · mem $0.04`. The `/memory` modal shows the same share split into capture, consolidation and recall.

Notes you recorded with earlier versions of Grok Build are carried over automatically the first time a workspace is opened after updating. Each section of the earlier notes becomes a topic, and sections whose name already matches a topic are appended to it under a "From earlier sessions" heading. The earlier files are left in place unchanged.

Memory product telemetry contains only fixed enums, booleans, counts, and durations. It never includes prompts, statements, topic names, keywords, paths, model output, or free-form errors.

---

## Memory Is Always On

Memory needs no setup and has no off switch. No config key, environment variable, command-line flag or key in `/memory` turns it off, and no setting changes when it captures, consolidates or recalls.

The only choices are which models it uses: the embedding model, and the model that judges a recalled note. Recall works with neither set.

A session started in a directory that is no project still has memory. A temporary directory, your home directory and a download directory share one workspace scope. A checkout of a repository keeps the scope of that repository wherever it is.

---

## How Memory Is Stored

Files live under `~/.grok/memory-v2/`. `global/` holds global memory. `workspaces/` holds one directory for each repository.

---

## Working with Memory

### Remember

Ask Grok to remember something, and the capture after that turn records it:

```
> remember to always open PR links after pushing
```

A preference that holds everywhere goes to global memory. A fact about this repository goes to workspace memory. The next consolidation writes it into a topic.

You can also save a note directly with the `/remember` command:

```
/remember always open PR links after pushing
```

Run `/remember` with no text to enter remember mode, where the next line you type becomes the note. Either way, Grok opens a review panel showing the note (with an optional rewritten version you can toggle with `Tab`); the note is written only after you confirm. On save, Grok shows `Memory saved to ~/.grok/memory/MEMORY.md`.

### Forget

Ask Grok to forget something:

```
> forget the snake_case convention
```

The capture after that turn records the request, and the next consolidation retires the fact. A retired fact stays in the database and is shown nowhere.

To remove a whole note at once, open the `/memory` browser, select the note and forget it there. To remove one fact at once, export memory, delete the line, and import the export.

### Recall

Ask what Grok remembers:

```
> what do you remember?
```

Grok searches stored memory and summarizes what it knows. Use `/memory` to browse the files.

Grok also searches memory by itself in the middle of work, when the index does not show where a fact is. When a note names a file that is no longer in your project, the result says so. Grok treats that part of the note as out of date.

### Direct Editing

The files under `~/.grok/memory-v2/` are a read-only copy of the database. An edit to one changes nothing, and Grok writes the file again. Edit an export instead:

```bash
grok memory export ./memory-export
$EDITOR ./memory-export/global/topics/
grok memory import ./memory-export
```

---

## Browsing Memory with /memory

The `/memory` command opens a modal showing all memory files:

```
/memory
```

Files are grouped by scope:
- **Global** -- cross-project memory (`MEMORY.md`).
- **Workspace** -- project-specific memory (`MEMORY.md`).
- **Sessions** -- per-session summaries, in reverse chronological order.

The modal uses a split-pane layout: the file list on the left, a read-only content preview on the right. The preview updates as you move through the list.

### Keyboard Shortcuts

| Key | Action |
|-----|--------|
| `↑`/`↓` or `j`/`k` | Move through the file list |
| `PgUp`/`PgDn` | Jump 10 entries |
| `/` | Filter the file list |
| `Enter` | Read the selected note: the preview takes keyboard focus (arrows, `PgUp`/`PgDn`, `Home`/`End` scroll it) |
| `y` | Copy the selected file's path to the clipboard |
| `x` | Delete the selected note (press `x` again to confirm) |
| `Ctrl+F` | Toggle fullscreen |
| `Esc` | Close the modal, or leave filter or preview focus |

The filter matches note names and note contents; separate words all have to match. When you filter, the preview scrolls to the first match. If nothing matches, the list says so; `Backspace` clears the filter.

The preview pane is read-only. Scroll it with the mouse wheel, by dragging its scrollbar, or with the keyboard after `Enter`. Drag across the preview text to copy that text to the clipboard; a brief message under the file list confirms every copy. Generated `MEMORY.md` indexes cannot be deleted.

When the memory modal's content area is under 64 columns, the modal shows the file list only and hides the size column; press `Enter` to read the selected note full-width and `Esc` to return to the list.

You can also open `/memory` from the command palette.

---

## Memory Notifications

When you save a note with `/remember`, Grok confirms in the scrollback:

```
Memory saved to ~/.grok/memory/MEMORY.md
```

Background saves (capture, consolidation, and session-end) run silently. A failed consolidation posts one scrollback line. The captured notes stay pending, and consolidation runs again after the next capture or at the next session start. Use `/memory` at any time to browse what Grok stored.

---

## Consolidation

Consolidation (Dream) folds captured notes into a deduplicated set of topics, which reduces noise and improves search quality over time. It runs by itself. There is no command for it.

Grok keeps each topic as rows of facts in the scope's database, and draws the topic file from those rows. Consolidation changes single facts: it adds one, replaces one, or retires one. A fact it does not name stays as it is. A retired fact stays in the database. A merge moves every fact of a topic into another topic and loses none.

A topic file is never read back. Consolidation works on the rows, and writes the file again when it differs from them.

---

## CLI Commands

The `grok memory` command manages memory from the shell.

```bash
# Clear workspace memory (MEMORY.md, sessions/, and index.sqlite). This is the default scope.
grok memory clear

# The same scope, stated explicitly
grok memory clear --workspace

# Clear the global MEMORY.md
grok memory clear --global

# Clear both workspace and global memory
grok memory clear --all

# Skip the confirmation prompt (-y is the short form)
grok memory clear --yes
```

`export` writes everything memory holds as Markdown files:

```bash
# Write the memory database of every scope under ./memory-export
grok memory export ./memory-export
```

The export has one directory for each scope, with `topics/`, the pending notes and the archived notes inside. It has the layout of the memory directory. You can read it, keep it as a backup, or edit it.

`import` reads an export back into the database:

```bash
# Read ./memory-export back, with any edits you made to it
grok memory import ./memory-export
```

Each topic file in the directory replaces the topic of that name. A line you kept stays the same fact. A line you removed is retired, not deleted. A topic or a the directory does not hold stays as it is, so an old export removes nothing newer. Only this command reads memory from files. Run it yourself: Grok never runs it.

---

## Configuration Reference

### Embedding Settings (`memory.embedding`)

| Key | Default | Description |
|-----|---------|-------------|
| `provider` | `"api"` | Embedding provider (currently `"api"`) |
| `model` | unset | Embedding model, as `<provider id>/<model>`. Its provider gives the endpoint and the key. Unset or `""` is automatic: the first embedding model a configured provider lists, a local runtime first. With none, recall matches words alone. |
| `dimensions` | unset | Vector size to ask the model for. Leave it unset: the model returns its own size, and recall stores each vector at that size. |
| `base_url` | unset | For an endpoint that is no configured provider: an OpenAI-style base URL. `model` then goes there as written. |
| `api_key_env` | unset | Name of the environment variable that holds the key for `base_url`. |

`/settings` → **Memory** → **Memory embedding model** opens a picker. It lists every embedding model that your configured providers serve, with the provider and the endpoint of each. There is no endpoint, key or size to type: the provider you already use for chat gives the first two. The model gives the third. A picked model applies at the next prompt, in every running session.

A provider can serve a model that its listing leaves out. Type the model name in the picker: it then offers that name on each configured provider.

`/memory` shows what recall matches with in the running session: word matching alone, or the embedding model and its endpoint.

A provider's listing is where the choices come from. Add the endpoint under `models.providers` and its embedding models appear in the picker. For a local Ollama:

```json
{
  "models": {
    "providers": {
      "ollama": {}
    }
  }
}
```

Pull the model first (`ollama pull nomic-embed-text`). With no model picked, recall then uses it automatically. To pin it, pick it in the picker, which writes:

```json
{
  "memory": {
    "embedding": {
      "model": "ollama/nomic-embed-text"
    }
  }
}
```

An embedding call carries the key of the provider that serves the model, and no other key. A chat provider that speaks the Anthropic Messages API serves no embedding route and lists no embedding model. Recall needs a second provider that does.

`base_url` and `api_key_env` have no settings row. They stay for an embedding server that you do not want as a provider. Picking a model in the picker removes them.

A local model can be slow on its first call while it loads. Recall stores the vectors it gets, so a slow start costs a few turns of word-only matching and no repeated work. When the embedding lookup fails on multiple recalls in a row, the session says so one time on screen and recall keeps matching on words.

### Pruning Settings (`session.compaction.pruning`)

You configure pruning under `session.compaction`, not `memory`, because it is a compaction behavior. The session actor currently keeps tool-result pruning off regardless of these keys.

| Key | Default | Description |
|-----|---------|-------------|
| `enabled` | `true` | Enable tool-result pruning |
| `keep_last_n_turns` | `3` | Number of recent turns whose tool results are never pruned |
| `soft_trim_threshold` | `4000` | Character threshold above which old tool results are soft-trimmed |
| `soft_trim_head` | `1500` | Characters kept from the start of a soft-trimmed result |
| `soft_trim_tail` | `1500` | Characters kept from the end of a soft-trimmed result |
| `hard_clear_age_turns` | `10` | Turn age after which tool results are replaced with a placeholder |

---

## Troubleshooting

### Debug Logging

```bash
RUST_LOG=debug GROK_LOG_FILE=/tmp/grok.log grok
grep "memory" /tmp/grok.log
```
