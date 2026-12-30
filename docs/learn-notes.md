# `/learn` notes

`/learn` reads the stored sessions and proposes changes to the setup. The binary carries all of it, and no part starts an interpreter. The crate is `xai-grok-learn`:

- `skill/` holds the skill text and the `learn-traces` workflow.
- `grok learn` runs the deterministic steps. Each prints JSON. The skill test parses every command in `SKILL.md` with clap. A renamed flag fails the build.

The server publishes its own `/learn` with interpreter scripts. Places keep it out:

- `xai-grok-bundle` never takes `skills/learn/` or `workflows/learn-traces.rhai` from a published bundle (`is_compiled_in`).
- `install_skill` runs at agent startup. Its first run moves an earlier server copy to `$GROK_HOME/learn/trash/`. `bundled/learn-manifest.json` records what it wrote, so a file that the user edited stays.
- `learn-traces` is a pinned builtin workflow. A bundled, project or user file of that name never replaces it.

A skill names the running binary with `${GROK_BIN}`. A slash launch replaces the token (`apply_substitutions` in `skills/skill.rs`). When the model reads the file itself, the variable of the tool shell gives the path (`agent_rebuild.rs`). `grok` is not always on `PATH`. An installed `grok` can be another version.

`collect` reads plugins, skills and MCP servers through `xai_grok_config`, so it follows `config.json`. An unreadable config stops the run, because an empty one makes every plugin look unlisted. A malformed `state.json` is also an error.

`wait` ends as soon as the workflow run stops. It reads the `state.json` of the run. A pause does not wait for the stall time. `trash` refuses to move anything while the run has no report.

`collect` writes `memory.json`, the stored memory facts of each scope with their ids (`memory_facts` in `collect.rs`). The workflow has a "Memory facts" section with its own verifier. A `memory` action of the report changes one fact. The skill applies it with `grok memory fact`. The pager test `every_memory_command_in_the_learn_skill_parses` parses those lines with clap.

`collect` keeps subagent and headless sessions. `--exclude-subagents` and `--exclude-headless` drop them. Such a session is kept with no human prompt when it holds a tool call, and its prompts make no repeated phrase (`usage::phrases`).

The other skills in the published bundle can still name an interpreter.
