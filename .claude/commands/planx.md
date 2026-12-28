---
description: Write a self-contained, multi-slice execution plan to docs/plans/<YYYY>/<MM>/<DD>/<1NN>-<slug>/ for another agent to execute
argument-hint: <what you want done>
allowed-tools: Write, Read, Glob, Grep, Agent, Bash
---

# /planx

Write a plan another agent can execute with no other context. Plan only: no implementation, no edit outside the plan directory. For a small change use `/plan`.

## Goal
$ARGUMENTS

## Steps

1. **Path.** `docs/plans/$(date +%Y/%m/%d)/<1NN>-<slug>/`: `1NN` is the highest number already in that day's directory + 1, else `101`; the slug is at most 5 kebab-case words.
2. **Explore** with an `Explore` agent (skip it for a trivial ask), from `docs/module-map.md`: the files to touch (`file:line`), the pattern to follow, the tests (unit, `src/app_tests.rs`, `tests/e2e/`), the tool surface (`src/tools/`), the schema (`src/db/migrations.rs`), gotchas.
3. **Write** `overview.md`, one `<NN>-<aspect>.md` per separable area, and `status.yml`. Cut slices so that no two edit the same file: each may go to its own agent.

`overview.md`:

```markdown
# <Title>
## Goal
What and why, 1-2 sentences.
## Context
Only the facts the executor needs, and the pattern to follow: `src/<mod>.rs:12`.
## Plan files (execute in order)
1. [`01-<aspect>.md`](01-<aspect>.md): what it covers.
## Done when
- Checkable criteria for the whole feature.
## Risks / open questions
- What the executor must decide or watch.
```

`<NN>-<aspect>.md`:

```markdown
# <NN>: <Aspect>
> Part of [`overview.md`](overview.md). Depends on: <NN, or none>.
## Files to change
- `path:line`: what changes, and why.
## Steps
1. Ordered, concrete actions.
## Tests
- What to add, the failure case first, and the narrow command that runs it.
## Done when
- Checkable criteria for this slice.
```

`status.yml` (the only tracker; no checkboxes in the `.md` files):

```yaml
plan: <1NN>-<slug>
title: <title from overview.md>
status: not_started        # not_started | in_progress | blocked | complete | superseded
created_by: <git config user.name>
worked_by: ""              # empty = unclaimed; the executor fills in their git user.name
owner: <git config user.name>
percent: 0
current_focus: ""
slices:
  - file: 01-<aspect>.md
    status: not_started    # not_started | in_progress | complete
    percent: 0
evidence: []               # commits and PRs, e.g. ["#18", "abc1234"]
notes: ""
last_updated: <YYYY-MM-DD>
```

## Rules

- Point at code (`file:line`, `Type::method`); never paste or re-explain it. Fragments and tables over prose.
- The executor reads `CLAUDE.md` on its own: do not restate it. Do name the entry a slice comes near. One that touches auth, secrets, job ids or filenames says how a secret stays out of each id, log line and filename.
- A fourth MCP tool, or TLS, rate limiting or multi-host routing in `src/`, means the plan is wrong: use a param or an `action`, or document the proxy config.

End with the paths you wrote and `Next: run an executor on overview.md`.
