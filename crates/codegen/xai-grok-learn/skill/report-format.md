# The results of a run

`report.md` is for the user. `actions.json` is for the step that applies the changes. Every action is in both files. A verifier kept every claim in the first tables.

## report.md

```markdown
# /learn report: <today>

## Overview
Problem: what the user repeats, corrects or never uses.
Proposed change: the smallest set of edits that removes it.
Actions: <total>: <new skills>, <changed skills>, <enabled>, <retired>, <need a decision>

## Repeated phrases
| Phrase (quoted) | Sessions | Owner | Action |

## Skills to update
| Skill (path) | Stale line (quoted) | Evidence (session ids) | Replacement | Action |

## Unused surfaces
| Name | Kind | Count | Last used | What still does the job | Action |

## Memory facts
| Scope | Topic | Fact (id, quoted) | Evidence (session ids) | New text | Action |

## Gaps
Needs with no owner. They have no action.

## Unverified claims
Only when a verifier failed: the claims of its section.

## Dropped claims
Each claim, and the reason a verifier gave.

## Coverage
The sessions seen, kept and dropped by reason. The human prompts read. The notes that were lost. The window and the filters. How many of the kept sessions are subagent or headless. What the run cannot see: hook use and other machines.
```

## actions.json

```json
{
  "run_dir": "<run dir>",
  "actions": [
    {
      "id": "A1",
      "kind": "skill | plugin | mcp | workflow | hook | memory | group",
      "action": "create | edit | enable | disable | delete | propose | ask",
      "target": "<name>",
      "path": "<absolute path that the action touches>",
      "protected": "plugin | bundled | git-tracked | null",
      "referenced_by": [],
      "reversible": true,
      "requires_confirmation": false,
      "evidence": {"sessions": ["<id>"], "count": 0, "quote": "<exact text>"},
      "reason": "<one sentence>",
      "edit": {
        "mode": "replace | insert_after | append",
        "anchor": "<exact text of the current file, empty for create>",
        "replacement": "<new text, or the whole file for create>"
      }
    }
  ]
}
```

- The ids follow the order of the report.
- `protected` and `referenced_by` come from `surfaces.json`.
- A protected skill gets `propose` with `requires_confirmation: true`. The reason says where the fix belongs: a user skill of the same name, or a pull request.
- A delete of a skill that another skill names is an `ask`.
- `requires_confirmation` is true for `ask`, for `propose`, for a delete of the only copy of a job, and for an unverified claim.
- For a plugin or an MCP server, `path` is the config file. Write names and never values.
- An action that writes text to a file needs `edit`. The other actions have no `edit`.
- A `create` holds a complete `SKILL.md`. Its body has short imperative steps. It starts with this header:

```yaml
---
name: <name>
description: <what it does, with the quoted phrases as triggers>
user-invocable: true
origin: learn
---
```

- A `memory` action changes one stored fact. `create` adds a fact, `edit` gives the fact `fact_id` new text, and `delete` retires the fact `fact_id`. It has no `edit` and no `path`, its `target` is the topic, and `requires_confirmation` is true. It has this extra field, with `fact_id` and the scope as `memory.json` gives them:

```json
"memory": {"scope": "global | workspace:<name>", "topic": "<topic name>", "section": "<heading, for create>", "fact_id": 0, "text": "<the new text, for create and edit>"}
```

- Unused surfaces of one kind with one action become one `group` action. A surface with a use never goes in a group. A group has this extra field:

```json
"items": [{"name": "", "kind": "", "path": "", "protected": null, "referenced_by": [], "count": 0, "last_used": null}]
```

- When `disuse_evidence.sufficient` is false in `manifest.json`, the window cannot show disuse. The table then gets the title "Not seen in this window", its surfaces have no action, and the overview quotes the reasons.
