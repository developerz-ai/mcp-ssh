---
description: Take a feature or bug sweep from idea to merged - diagnose on the running service, explore, split into file-disjoint slices, build with parallel agents in this one checkout, gate, PR, squash-merge. For work bigger than one obvious fix.
argument-hint: <what you want built or fixed> [+ reference URLs]
allowed-tools: Read, Write, Edit, Glob, Grep, Bash, Agent, SendMessage, TaskCreate, TaskUpdate, TaskList, Skill, WebFetch, mcp__ulsp, mcp__sentry-mcp
---

# /feature

`CLAUDE.md` binds every step (NEVER list, conventions, tool surface); this page is only the workflow.

**Done** = merged, and the original symptom re-checked. A green local gate or an open PR is not done. Report what you verified, not what you assume.

## Request
$ARGUMENTS

Read the intent. "Just ship it": decide everything, merge on green, put the decisions in the PR body. A tentative ask: settle what is ambiguous and let the user review before the merge. Always stop for a NEVER entry, an auth-bypass or secret-leak risk, or a destructive action on a live host.

One concern per PR, merged one at a time, unless the user asks for one PR; its body then carries the ledger. Past about 40 files, say what one PR costs (a thin review, one red check holding every fix, one huge commit to bisect) and recommend a split.

## 1. Understand

- **Distrust the paperwork.** Check a doc claim against the code before you brief anyone from it, and `git log` the area. `CLAUDE.md` once named integration tests in a `tests/` that was empty, and a plan tracker read `not_started` long after its slices had merged.
- **Diagnose on the running service first**, read-only. GlitchTip through `mcp__sentry-mcp` (`***REDACTED***` means scrubbed, not empty). On a host: `systemctl status mcp-ssh`, `journalctl -u mcp-ssh -n 200`, `mcp-ssh jobs --all`, `mcp-ssh sessions`, `curl -fsS http://127.0.0.1:1337/healthz`. `mcp-ssh job kill` is not read-only. Locally: the `mcp-token` skill.
- A failure confirmed on a real host outranks one found by reading, also when it arrives mid-run.
- **Search issues before you create one**: `gh issue list --search "<area>" --state all`. A sweep gets one parent and a child per PR; a PR carries `Fixes #N`.

## 2. Explore

Do it yourself unless the search is broad or the work splits into independent parts worth hours; a brief and a report cost more than a small fix. For a sweep, send Explore agents over disjoint areas. Each finding needs: severity, `file:line`, the defect, a concrete failure (inputs → wrong outcome). Ask too which doc claims were false and which premises held. Several slices: `/planx` first.

## 3. Build

Branch while the tree is clean: `git fetch origin && git status --short`, then `git checkout -b <type>/<slug> origin/main`.

- **One checkout, never a worktree.** A worktree hides half-done work from the gate and needs its own cold `target/`, `.env` and database.
- **The file set is the lock.** Every brief names the agent's exclusive files and who else is live on which. An agent that needs a file it does not own stops and reports it; you hand it to the owner or re-cut. Cut along `docs/module-map.md`. Two agents that must both edit `src/tools/mod.rs` are one slice.
- **Dispatch every slice you name.** Three briefs once named an "agent C" that was never launched; two agents left it six items and all were lost. Check the roster against what you launched before you read a report.
- **Give every file an owner**, the ones between slices included: `src/main.rs`, `src/app.rs`, `Cargo.toml`, `deploy/`, `.env.example`, `.coderabbit.yaml`. A finding outside every slice is the one that gets dropped; assign it at once.
- **Settle shared interfaces first**: land the primitive before its callers, or put its exact signature and owner in every brief.
- New work in an area someone holds goes to that agent with `SendMessage`, never to a second agent on the same files.
- You coordinate: git, the ledger, the merge. Do not read what an agent will report, and do not take a slice yourself.
- Read the reports for chains: a reaper change that trims logs early shows up in someone else's report as a paging bug in `src/jobs/log.rs`.

**Give each Rust agent its own warm target dir.** Agents sharing `target/` queue on cargo's build lock. A copy stays warm because the source path does not change (about 2 GB each; delete them at the end):

```bash
cp -a target "$SCRATCH/targets/<slot>"                                      # you, before the launch
export CARGO_TARGET_DIR="$SCRATCH/targets/<slot>" CARGO_BUILD_JOBS=2        # the agent, in every shell call
```

Every brief carries:

1. its exclusive files, the full roster, the agreed interfaces;
2. the evidence first, then your hypothesis marked unverified, and permission to drop a finding the code contradicts;
3. tests ship with the code; a bug starts with a test that fails;
4. its checks: `cargo test --locked <module>::`, `rustfmt --edition 2024 <files it edited>`, one `cargo clippy --locked --all-targets -- -D warnings` at the end, never `bin/check`. A compile error in a file it does not own is another agent mid-edit: wait and retry;
5. a server it starts by hand gets its own port and temp state (`MCP_SSH_BIND`, `MCP_SSH_DB`, `MCP_SSH_JOB_DIR`);
6. no git operations at all;
7. it cannot ask you: decide and flag the assumption, or stop and report the evidence.

## 4. Verify

After every agent has finished: remove their leftovers (scratch files, `dbg!`, a copied `.env`), then the `verify-change` skill, once, in the background. Prove changed behaviour on the real binary over `/mcp`, and look for a secret in every response, log line, job id and filename it touches.

## 5. Commit and merge

- `git add <paths>`, never `-A`; read `git status --short` before the commit. Never commit while an agent is writing. Never `git stash`.
- **When main moved**, compare the files changed on main with yours. Merge a real overlap three ways (`git merge-file -p <ours> <base> <theirs>`); taking one side whole drops the other's lines with no conflict marker. For `Cargo.lock`, take main's and run `cargo check` without `--locked`.
- Watch with `gh pr checks <pr> --watch`, resolve every review comment, then `gh pr merge <pr> --squash` (the only method enabled).
- **Zero registered checks reads as a pass.** Right after a push, wait until the required ones are listed (`fmt`, `check`, `audit`, `builds`, `developerz.ai review`) and none is pending. A push cancels the PR's running checks: cancelled is not failed.

## 6. Close

- A merge does not ship. The weekly checkup cuts releases (`.dz/schedules/release-due.md`); cut one here only when the user asks, with the `release-cut` skill. A new env var goes in `.env.example` and in the PR body, for operators to copy.
- Repeat the step 1 command that showed the symptom. Confirm the issues closed; close the parent yourself.
- Correct every doc the change made false: `docs/module-map.md`, `docs/execution-model.md`, `docs/usage.md`, `docs/architecture.md`, the plan's `status.yml`.

## Output

```
Root cause:  <the mechanism, one line>
Fixed:       <n> findings in PRs #…
Deferred:    <n> - <what, and why not now>        (never omit: name every finding you did not fix)
Falsified:   <doc claims that were wrong, now corrected>
Verified:    <gate result, tool calls over /mcp, the symptom re-checked>
Release:     <vX.Y.Z, or waits for the weekly checkup>   env: <new variables, or none>
```
