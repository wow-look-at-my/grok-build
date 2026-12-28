# What to look for

The sections are in the order of what they cost the user. Every claim names the sessions that show it.

## Instructions the user types by hand

Text in `turns` that says how to work: an order of steps, a tool to use, a check to run, a style. Quote it exactly. The task itself ("fix the test in X") is not an instruction.

Look for an owner in `surfaces.json`. When a loaded skill already covers the job, that skill is the owner. When none does, the owner is NEW. One session makes a candidate. A second session makes a habit.

## Friction

A turn where the user corrects the agent, repeats an earlier instruction, or rejects a result. Quote it briefly. Friction in several sessions points at a missing or an unclear skill line.

## Stale skill lines

A line of a loaded skill that a session shows to be incorrect: a path that does not exist, a flag that failed. A step the user told the agent to skip. Quote the line from the file as it is now, and quote the session. When the line is not in the file, there is no claim.

## Unused surfaces

Never count these by hand. `usage.json` holds the counts, and `unused_loaded_skills` lists the skills with no use. For each surface, say what still does the job: a second copy, a bundled copy, or nothing. When nothing does, the action is `ask` and not `delete`.

- A skill with names in `referenced_by` is an `ask` that lists those names.
- A skill with a value in `protected` is never removed or edited in place.
- A hook has no count, because a session does not show hook use.

## Gaps

A job the user did by hand in several sessions, with no skill, MCP server or workflow for it. A gap is a subject to discuss. It has no action.

## The record of one session

```markdown
### <index> <session id>: <title>
- area: the repository and the top directories
- task: feature, bug fix, debugging, operations, research, configuration, writing or other
- used: the skills and the MCP servers, from the session file
- instructions: each one quoted, with its owner or NEW
- friction: quoted
- stale lines: the skill, the quoted line, the quoted evidence
- gaps
```

End a note with `## Candidates`. Write one bullet for each candidate: `- [phrase|stale|gap] <text> | sessions: <ids> | owner: <skill or NEW>`.
