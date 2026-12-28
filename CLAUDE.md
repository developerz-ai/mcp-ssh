# CLAUDE.md

`mcp-ssh` — a single Rust binary. An MCP server giving an AI agent remote shell + file access to **one** host (the box it runs on), over authenticated MCP Streamable HTTP at `/mcp`. Executes commands **locally** as the service user. Runs as a systemd service. "ssh, but over `/mcp` from any MCP client."

## NEVER

- Log or return the password / token — not in responses, errors, or logs.
- Run as root. Dedicated service user, full stop.
- Serve without TLS. Always behind a TLS-terminating reverse proxy.
- Ship without `MCP_SSH_ALLOWED_HOSTS` set.
- Weaken or bypass the auth middleware.
- Add more MCP tools to dodge a param. Parametrize the existing surface.
- Force-push `main`.

## Response Rules

- Execute, no preamble, no restating the task. Lead with action or answer; reasoning after, only if non-obvious.
- Parallel tool calls when independent. Read before speculating.
- Disagree when the user is wrong — state the correction.
- Terse; fragments OK. Code/commands/paths verbatim; only prose compresses.
- End-of-turn summary: 1–2 sentences.

## Stack

| Concern | Choice |
|---|---|
| Lang | Rust 2024, toolchain pinned to 1.100.0 (`rust-toolchain.toml` = `Cargo.toml` `rust-version` = Dockerfile base; bump together) |
| Runtime | tokio |
| HTTP | axum 0.8 |
| MCP | rmcp 3 (Streamable HTTP server transport) |
| Durable state | SQLite via `rusqlite` (`bundled` — compiled in, no system libsqlite). OAuth tokens (hashed) + clients + job metadata durable across restarts; schema versioned by `PRAGMA user_version` |
| Errors | thiserror (domain) + anyhow (main boundary) |
| Logging | tracing |
| Auth | OAuth 2.1 (MCP spec) only: `/mcp` is bearer-only; the operator logs in on the `/authorize` consent page. No HTTP Basic anywhere |
| TLS | reverse proxy — **not** in the binary |
| Health | `/healthz`: no auth, outside the `Host` allowlist; 200, or 503 when the database cannot be read |
| CLI | `mcp-ssh serve [--port N]`, `mcp-ssh set-auth <user>` (revokes every session), `mcp-ssh jobs [--all]`, `mcp-ssh job kill <id>`, `mcp-ssh sessions [--revoke [AGENT]]` (every session, or one agent's by its label), `mcp-ssh backup <dest>` (copies the live database) |

`Cargo.lock` holds the exact versions; build with `--locked`.

## Finding code: ulsp

Ask the `ulsp` MCP server before a grep and read loop: `explore` for where something is and how it works, `relations` for who calls it. Before you change a symbol run `impact`, and fix the cause its callers share. Grep stays right for strings, comments and config.

## Commands

| Task | Command |
|---|---|
| First-time setup (`cargo build --locked`; seeds `.env` from `.env.example` if absent) | `bin/setup` |
| Full gate (fmt --check + clippy --locked --all-targets -D warnings + cargo test --locked, e2e included). Exit 0 or 79 = green (79: the private-word check is left to CI), 75 = could not grade, 1 = red | `bin/check` |
| Run locally (watch + reload, loads `.env`, state in `.local/`) | `bin/dev` |
| Stop `bin/dev` (targets the pid in `.local/dev.pid` and its children only, args-checked — never a name-based hunt for `mcp-ssh serve`) | `bin/stop` |
| End-to-end suite only (real binary over HTTP, `--test-threads=1`) | `bin/e2e` |
| Mint a bearer for a headless client (OAuth PKCE, creds from the environment or `.env`) | `bin/mcp-token` |
| Prepare a release: bump the version, roll the changelog; never commits, tags or pushes | `bin/release X.Y.Z` |
| Build / test / single test / format + lint | `cargo build` / `cargo test` / `cargo test <pattern>` / `cargo fmt && cargo clippy` |
| Run the binary | `cargo run -- serve` |

No git hooks: run `bin/check` before opening a pull request. CI runs the same three commands, plus `cargo audit`, shellcheck, and the image and `.deb` builds.
Secrets and local config: copy `.env.example` → `.env`; `.env` is gitignored.

## Module map

One row per source file, with what it owns: [`docs/module-map.md`](docs/module-map.md). Read it before you look for or add a file.

Keep it accurate: one row per non-test file (`tests/module_map.rs` enforces it); extracted tests (`tests.rs`, `*_tests.rs`) need no row.

Files ≤300 **non-test** LOC; a module's tests go in a sibling `tests.rs` (`#[cfg(test)] mod tests;`, or `#[path]` for a top-level file) rather than counting against it. One responsibility per module — split when it grows a second reason to change.

## Execution model

Read [`docs/execution-model.md`](docs/execution-model.md) before you change job execution, paging, persistence, the reaper or kill (`src/jobs/`). The reaper **never kills**; a persisted pgid outside `2..=i32::MAX` is refused, and one recorded under another boot id is never signalled.

## MCP tool design

**Constant, heavily-parametrized surface — 3 resource-oriented tools.** Group by resource; push composition into params (`action`, `cursor`, `limit`, `recursive`, `timeout`, `wait`, `bg`, `interactive`) — do **NOT** add more tools; new capability = a new param or `action`, almost always.

Args are strict: `#[serde(deny_unknown_fields)]` on all three; a `job` `action` *string* naming no action is an error listing `poll|list|kill` (only a non-string placeholder or a missing `action` falls back to `list`). Agent-facing wording lives only in `src/tools/` (`render.rs`, `job_render.rs`, the tool descriptions in `mod.rs`).

Current tools (three, constant):

| Tool | Params | Does |
|---|---|---|
| `bash` | `cmd`, `cwd?`, `timeout?`, `bg?`, `interactive?`, `title?` | run a command; inline if fast, else a job id (`bg` backgrounds at once; `timeout` ≤600; `interactive` sources `~/.bashrc` via `bash -ic` for aliases/version managers, default fast `sh -c`; `title` labels the job id as `<title>-HH-MM-SS`) |
| `job` | `action?`, `id?`, `cursor?`, `limit?`, `wait?` | jobs by `action`: `poll` (newest-first page, byte cursor; `wait=N` first waits up to N seconds for the job to finish), `list` (default; presence line of agents active in 15 min, then newest first with `by` = `you`/agent label, ≤200 per page, offset cursor), `kill` (typed outcome). Another agent's job is pollable/killable; the reply names its owner |
| `file` | `action`, `path?`, `content?`, `pattern?`, `recursive?`, `old?`, `new?`, `replace_all?`, `src?`, `dest?`, `cursor?`, `limit?` | file ops by `action`: `read` (by line, ≤1000/64 KiB a page)/`write` (atomic)/`edit` (atomic; swaps the exact text `old` for `new`; more than one match needs `replace_all=true`)/`append`/`delete` (non-empty dir needs `recursive=true`; symlinks never followed)/`list`/`grep`/`move` (never overwrites) |

## Conventions

The bar: idiomatic, boring, readable Rust — SOLID, SRP, tested code; no spaghetti, no premature abstraction; a function reads top to bottom without chasing state; equally-correct options → the one easier to delete; `clippy -D warnings` is the floor, not the ceiling.

- Errors typed: `thiserror` for domain, `anyhow` only at the `main.rs` boundary. No `unwrap`/`expect` outside `main` and tests — panic in the request path crashes every client; propagate with `?`; branch with `match`/`if let`/`let ... else`.
- Newtype over bare primitives when a value has meaning (`JobId(String)`, not `String`); make illegal states unrepresentable — `enum` over contradictory `bool`+`Option`; validate input into a type once at the edge.
- Borrow by default (`&str` over `String`, `&[T]` over `Vec<T>`); `.clone()` only when ownership must move — non-obvious clone gets a one-line `// why`; `Arc<T>` for shared read-only; lock only when mutating shared state, critical section tiny.
- Functions do one thing — need "and" to describe it → split. Concrete first; a trait when the **second** impl arrives. No abstractions for single-use code; 200 lines that could be 50 → write 50.
- Async end-to-end: no `std::sync::Mutex` on the request path — use `tokio::sync`; never hold a `std::sync` guard across `.await`; no `block_on` — offload blocking I/O with `spawn_blocking`.
- `tracing`, not `println`: every tool dispatch is a span with `request_id`, tool name and the caller's `agent` label (never a `client_id`); a call refused before dispatch logs one `rejected` WARN (tool + reason word) instead.
- Derive, don't hand-roll (`Debug`, `Clone`, serde); every public type derives `Debug`; keep the `pub` surface minimal.
- Comment the non-obvious *why*, never the *what* — rename until the code doesn't need the *what*.
- Think before coding: state assumptions; uncertain → ask, don't guess; multiple interpretations → present them, don't pick silently; a simpler approach exists → say so.
- Surgical changes: touch only what the task requires; no drive-by refactors/reformatting; match existing style; every changed line traces to the request; pre-existing dead code — flag, don't delete.
- Goal-driven: bug → reproducing test first, then the fix; new param → test the new behavior first; refactor → tests green before AND after.

## Testing

- Unit: pure logic (config validation, job pagination, path handling) under `#[cfg(test)]` — in the file, or a sibling `tests.rs` once that keeps the file under the LOC limit.
- In-process: `src/app_tests.rs` drives the axum router (auth, host guard, OAuth, MCP JSON-RPC) with `tower::ServiceExt::oneshot`, no socket.
- End-to-end: `tests/e2e/` (`bin/e2e`, also part of `bin/check` and CI) boots the real `mcp-ssh serve` binary per test on an ephemeral port with tempdir state, driven over HTTP — one file per area.
- Public tree: `tests/public_tree.rs` scans every tracked file (minus `.dz/`) for facts about our own infrastructure; a failure names the file, never the value.
- Tested code is the default, not the exception. New behavior ships with the test that proves it. Never an unbounded writer (`yes`) in a test — use sparse files.

## Changelog

`CHANGELOG.md` is the index; each release's notes are `docs/changelog/<version>.md`. A pull request with a user-visible change adds its line to `docs/changelog/unreleased.md`; `bin/release` rolls it into the release's page.

## Context (not in code)

- One host, one service user. Targets the box it runs on; not a fan-out / multi-host tool.
- Many agents may share the host at once (one OAuth client each). They see each other (presence, job owners) but are not isolated from each other: awareness, not multi-tenancy.
- TLS, multi-host routing, and rate limiting live in the reverse proxy, not here.
- NOT building: an SSH client, a fleet orchestrator, a job scheduler, a secrets vault.

## Note

No git worktrees — work directly in this checkout. A task big enough for subagents runs them as a team in this same checkout, split so no two agents touch the same files; `/feature` has the workflow.
