---
name: mcp-ssh-agent
description: Use whenever the user wants to run work on a remote host through an mcp-ssh server — shell commands, reading/searching/editing files, launching long-running tasks and polling them, or kicking off autonomous coding tools (if installed) such as a multi-session orchestrator or a one-shot `claude -p`. Triggers on "run on the server/host", "do it on the VPS", "kick off the agent", "start the orchestrator", "use claude -p", "check progress", "is it still running", or any goal where work should happen on the remote host rather than inline.
---

# mcp-ssh Agent Skill

Execute work on a remote host via mcp-ssh tools (`bash`, `file`, `job`). Do real work — don't
describe it. Replace `<repo>` with the target project.

**Recommended pattern — dispatch, don't carry.** For heavy work, dispatch it to the host: call
`bash` with `bg=true` to launch an autonomous agent server-side (`claude -p ...` or an
orchestrator), then poll with `job action="poll"`. Work runs in the background; this session
stays light and responsive.

## Tools (three, constant)
- `bash` — run a command. `cmd`, `cwd?`, `timeout?`, `bg?`, `interactive?`, `title?`.
- `job` — manage background jobs. `action` (`poll`/`list`/`kill`), `id?`, `wait?`, `cursor?`, `limit?`.
- `file` — file ops. `action` (`read`/`edit`/`write`/`append`/`delete`/`list`/`grep`/`move`),
  `path?`, `old?`, `new?`, `replace_all?`, `content?`, `pattern?`, `recursive?`, `src?`, `dest?`,
  `cursor?`, `limit?`.

## Execution model
`bash` returns inline if the command finishes within the inline window (default 2s); slower
commands auto-background to a job id.

```
# fast / reads:    bash  cmd="..."
# long-running:    bash  bg=true  title="build"  cmd="cd <repo> && ..."   then:  job action="poll" id="<job-id>" wait=60
```

- Anything >2s ⇒ `bg=true`, then `job action="poll" wait=60`: it answers when the job finishes, or
  after 60s with the output so far. Never poll in a tight loop.
- **Paging is newest-first.** No `cursor` ⇒ the latest page (≤200 lines, ≤64 KiB) — what the job is
  doing now. Older output exists ⇒ the reply ends
  `[latest N lines shown; earlier output: job(action="poll", id="…", cursor=C)]`; make that exact
  call to page back. `C` is a byte offset — copy it, never invent one.
- First line of a poll = state JSON: `running`, `exited` + `code`, or `failed` + `error`.
- `job action="list"`: newest first, 200 per page; `[older jobs: job(action="list", cursor=N)]` ⇒ more.
- `job action="kill"` reports what really happened: only `killed <id>` (or "killed the processes it
  left running") means gone. "survived TERM then KILL" / "may still be running" ⇒ not confirmed —
  verify before moving on.
- `interactive=true` sources `~/.bashrc` (aliases, mise/nvm/rbenv); default is faster `sh -c`.
- `title="deploy-check"` labels the job id (`deploy-check-HH-MM-SS`). Keep titles secret-free.
- Output past 256 MiB kills the job — redirect huge output to a file. Finished jobs are kept 24h.
- Strict params: an unknown param or `action` is an error, never silently ignored.
- Use `file` for reads/edits/search (`grep` with `recursive=true`), not shelling out. To change part
  of a file use `edit`: `old` is the exact text and must occur once (else add context, or
  `replace_all=true`). `delete` of a
  non-empty directory needs `recursive=true` (symlinks are never followed); `move` never
  overwrites — `dest` is the full new path.

## Optional: autonomous coding tools (only if installed on the host)
**Not** part of mcp-ssh — external CLIs launched through `bash` (long-running ⇒ `bg=true` + poll).
An orchestrator (Claude Agent SDK based): opens PRs, monitors CI, loops until green and comments resolved.
For repo work, not arbitrary shell tasks.

### When to use what
| Reach for | When |
|---|---|
| orchestrator `start "<goal>"` | BIG coding task scoped to ONE repo — multi-step feature/refactor needing planning + PRs. |
| `claude -p "<prompt>"` | small one-off around the VPS — quick fix, script, single change, ops task; not just repos. |
| orchestrator `merge-pr` | a PR already exists (e.g. one a `claude -p`/agent run opened) — loop the orchestrator: monitor CI, resolve review comments, merge once green. |

1. **Pre-flight** — check status before launching:
   ```
   bash cmd="cd <repo> && <orchestrator> status"
   ```
2. **Launch** a big goal (multi-session, opens PRs, may auto-merge):
   ```
   bash bg=true cmd="cd <repo> && <orchestrator> start '<one tight imperative goal>'"
   ```
   One tight imperative goal. Confirm whether auto-merge defaults on.
3. **Monitor**:
   ```
   bash cmd="cd <repo> && <orchestrator> status && <orchestrator> progress"
   ```
4. **One-shot** task instead of a full session:
   ```
   bash bg=true cmd="cd <repo> && claude -p '<prompt>' --dangerously-skip-permissions"
   ```
   Flags: `--system-prompt`, `--add-dir`, `--bare`, `-c`.
   `--dangerously-skip-permissions` runs unattended with no permission prompts — only on a host
   you fully control.

## Multi-repo combo (only if these tools are installed)
Fan the **same** goal across many repos in one pass — keeps a fleet of repos in sync.

- **One-shot, many repos:** `claude -p "/goal ..."` invokes a slash-command goal
  non-interactively. Loop, one `bg=true` job per repo:
  ```
  for repo in <repo-a> <repo-b> <repo-c>; do
    bash bg=true cmd="cd $repo && claude -p '/goal <the goal>' --dangerously-skip-permissions"
  done
  ```
  Then poll each job id with `job action="poll"`.
- **End-to-end loop:** `<orchestrator> start "<goal>"` does the work and opens a PR per repo,
  then `<orchestrator> merge-pr` merges it — a full goal → PR → merge loop across many repos.

## QA after autonomous work — always
- Verify each acceptance criterion the goal defined.
- Review merged PRs + scan diffs (`gh pr list --state merged -L 20`).
- Run the repo check script (`bin/check`, `bin/test`).
- Verdict: pass / needs-attention / fail — one line, with PR numbers and test status.
