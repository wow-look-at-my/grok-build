# Code index notes

`xai-code-index` answers code questions inside the agent process. No shell starts and no `rg` child starts. The `code_nav` tool, the `grep` tool and the search-command rewrite all read it.

## What the crate holds

| Part | File | What it does |
| --- | --- | --- |
| Catalog | `catalog.rs` | The list of files a search reads, kept between searches. |
| Search | `search.rs` | Regex search over that list, on every core. |
| Outline | `outline/` | The symbols of one file, from tree-sitter. |
| Store | `store.rs` | The outline of each file, kept while the file does not change, and saved to disk. |
| Render | `render.rs` | The answer as text for a model, with a byte budget. |

`Index::open(dir)` returns the index of the workspace that holds `dir`. Every session and every subagent of one agent process share it.

## The walk and the search are ripgrep's

- The catalog builds its walker with the flags `rg` uses: ignore files, hidden files, `--glob` overrides, `--type`. The search uses `grep-regex` and `grep-searcher` with the matcher settings `rg` uses. So a line matches here exactly when `rg` prints it.
- The next release of each needs a newer rustc than `rust-toolchain.toml` names.

## A kept file list is never stale

- A list is used again only while every directory of its walk has the modification time the walk saw. A new file, a removed file and a renamed file each change a directory, so each makes a new walk.
- An edited ignore file leaves its directory alone. The walk therefore records the ignore files it met and checks each too.
- A directory that changed before the walk is not trusted until it is walked again. A clock tick can hold a second change.
- `Catalog::set_change_source` takes a counter of file events. While the count stands still, the directory check is skipped.
- No file text is kept. The next search reads an edit of a listed file.

## Memory is bounded

One process serves every session. A repository can hold millions of files. Never add a cache here with no byte limit.

- A `grep` opens no index. It can name any folder of the machine, and a warm-up of each one held the symbols of every repository a session looked at. It uses `catalog::shared()`, which keeps file lists only.
- `Store` holds outlines up to `MAX_HELD_BYTES`. `find` and `refs` parse the files they name. The duplicate check reads the body table. A full store costs time and no answer.
- An index covers one checkout. A session can work in a folder that holds dozens of repositories. An edit warms the index of the repository of the edited file (`Index::open_for_file`), not the session folder. The walk leaves out other clones and worktrees below its root, and `dups` names what it left out. A submodule stays in.
- A folder that is no repository can be a whole drive. Its warm-up stops after `MAX_LOOSE_ENTRIES`, and the edit check then compares only the outlines in memory.
- The registry keeps `MAX_INDEXES` workspaces.
- A save removes cache files older than `MAX_CACHE_AGE`.
- The cache file is written and read as a stream, up to the same limit.
- The kept file lists share `MAX_LISTS_BYTES`. A tree with more than `MAX_FILES` files is an error that asks for a smaller folder, and `grep` then runs `rg`.
- A search takes no more than `max_results` match lines from one file.
- `code-index warm <root>` prints what the store holds.

## Outlines

- `outline/rules.rs` has one `visit_*` function for each grammar: Rust, Go, Python, TypeScript and TSX, JavaScript, C, C++, Java, C#, Bash and Ruby. `outline/text.rs` reads Markdown headings, and gives every other text file an outline from the shape of its lines.
- A walk goes into an `ERROR` node. The declarations the parser still read sit inside it. An unbalanced `#ifdef` therefore loses no later declaration.
- A symbol starts at `doc_line`: the comments and attributes right above it. `find` prints from there.
- A function body gets a `BodyPrint`: a hash of its tokens with names and literals taken out, and a sketch of its smallest window hashes. Equal hashes mean a renamed copy. Sketches estimate the overlap of multiple bodies.
- Bump `OUTLINE_VERSION` when a rule change makes a saved outline incorrect. A saved file from another version is ignored.

## Lookups need no current index

`find` and `refs` first search the file text for the name, then parse only the files that hold it. So the answer is right from the first call, and a file that changed is parsed again. The warm-up that parses every file runs on its own thread and makes later lookups cheaper. `dups` and the edit warning are the callers that need every outline. The warm-up uses half of the cores, up to `MAX_WARM_THREADS`, at the lowest priority (`background.rs`).

## The duplicate check must not cost what the repository costs

- `store/body_table.rs` keeps every function body of the workspace in one file on disk, next to the saved outlines. It covers a repository of any size, whatever the outline store has room for. Reads go to the file, so memory does not follow the number of functions.
- The file has a sorted section with the first sketch values of each body. Similar sketches share one of those values, so a lookup compares a body only with the bodies under its own values. `the_body_table_finds_what_a_comparison_with_every_body_finds` proves the answers equal.
- The warm-up writes a new table. It copies the bodies of each file that kept its size and time, and parses the others. The walk makes no list of files.
- A file that changed after the table was written is compared directly. The table is written again in the background after `REBUILD_AFTER` such files.
- `dups` compares a small scope in memory, and a larger one (`MAX_DUP_FUNCTIONS`) through the table. `a_scope_too_large_for_memory_gives_the_same_groups` proves the answers equal.
- `dups_of_file` reads from disk only the files it is about to name. Never add a check that touches each held file, such as `exists` or a glob match.
- `code-index edit <root> <file>` times the check of one edit.

## The tool

- Its kind is `ToolKind::CodeNav`. The prompt key is `tools.by_kind.code_nav`.
- The argument that names a file or a directory is `scope`, not `path`. The dispatcher runs the calls of one response one after another when they share a `path` argument, and lookups must run together.
- Read-deny globs go into every walk as `!glob` excludes, and into the warm-up. By hand, a file named as the scope is checked against them, because a named file is never walked.

## `grep` is served in process

- `LocalFs::offer_content_search` (`computer/local/native_search.rs`) answers a grep call from the index. It uses the `ContentSearchRequest` seam in `computer/content_search.rs`.
- The job fails, and `rg` runs, for what it cannot reproduce. A pattern `rg` rejects, an unreadable file, a file with a NUL byte after a match, and a binary file named as the root.
- `native_search_tests.rs` runs the grep tool both ways over a tree and compares the answers. Add a case there when the grep tool gains a flag.

## Hints

`CodeNavReminder` (`reminders/code_nav.rs`) adds a system reminder after multiple kinds of call:

- A grep whose pattern names a symbol, such as `fn\s+name` or a lone `snake_case` word. The reminder gives the declaration's location and the `code_nav` call that prints it. A session gets it a few times and then no more.
- An edit that adds a function whose body repeats a function elsewhere. Each copy is reported one time.

Both lookups run on the blocking pool. A tool result waits for its own lookup for `WAIT` and no longer. A later answer goes out with a later tool result, of any tool. An edit made before the index is warm stays on a list, and a later tool result starts its check.

## Search commands in the shell

[split-and-tee.md](split-and-tee.md) has the rules.
