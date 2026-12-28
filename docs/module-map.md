# Module map

Moved out of the root `CLAUDE.md`, which says when to read it.

## Module map

Keep this accurate — it's the navigation aid. One row per non-test file (`tests/module_map.rs` enforces it); extracted tests (`tests.rs`, `*_tests.rs`) need no row.

| Module | Owns |
|---|---|
| `src/main.rs` | entry: CLI parse, Sentry + tracing init, config load, serve (first closing `/proc/<pid>` to our own uid: `PR_SET_DUMPABLE` 0) with a 10s graceful drain (`DRAIN_DEADLINE`); dispatches `set-auth` (writes creds, then revokes every session) + the admin subcommands. Tests in `src/main_tests.rs` |
| `src/cli.rs` | clap command definitions (`serve`/`set-auth`/`jobs`/`job kill`/`sessions [--revoke [AGENT]]`/`backup <dest>`); an empty `--revoke` value is refused, never read as "everyone". Tests in `src/cli_tests.rs` |
| `src/app.rs` | builds the axum router: `/mcp` (rmcp `StreamableHttpService` behind `auth::require_auth`) + the OAuth routes, both behind the `Host` allowlist guard; `/healthz` outside it (503 when the database can't be read within 3s; one read at a time); the shutdown token ending every SSE stream. In-process router tests in `src/app_tests.rs` |
| `src/agent.rs` | `Agent`: the OAuth client behind a request or job — `client_id` + `ClientName` (the DCR `client_name`, untrusted: control/invisible chars stripped, whitespace collapsed, ≤32 chars), shown as `label()` = `<name>#<4-hex of SHA-256(client_id)>`; `Debug` shows only the label. Tests in `src/agent/tests.rs` |
| `src/admin.rs` | local admin subcommands (`jobs` with a `BY` owner column / `job kill`; the others in the files below): opens the existing DB (`Db::open_existing` — no create, no migration) through `jobs::JobRepo` / `oauth` — never builds a `JobStore` (that would start a reaper + reconcile and fail the live server's running rows); `job kill` only renders `jobs::kill_persisted`'s `KillOutcome`. `NotDone`: nothing was changed → exit 1, not error tracking |
| `src/admin/sessions.rs` | `sessions` (token counts + last activity per logged-in agent) and `sessions --revoke [AGENT]` (everyone, or one label; an unknown label is `NotDone`). Never prints token values |
| `src/admin/backup.rs` | `backup <dest>`: renders `Db::backup` |
| `src/notify.rs` | `sd_notify` to the service manager: `READY=1` once bound, `WATCHDOG=1` at half of `WATCHDOG_USEC`, `STOPPING=1` when draining starts; a no-op without `NOTIFY_SOCKET`. A ping never waits on the database or the blocking pool: a watchdog restart kills every job. Tests in `src/notify_tests.rs` |
| `src/config.rs` | env + TOML config; fails fast on missing/empty creds or a non-loopback bind without `MCP_SSH_ALLOWED_HOSTS`; clamps `inline_timeout` ≤60s; `Password` with redacted `Debug`; TOML parse errors scrubbed of the file's text; `db_path()` resolves the DB path alone for the cred-free admin commands |
| `src/config/set_auth.rs` | `set-auth`'s config write: atomic replace, 0600 from the first byte, owner adopted from the config dir |
| `src/db.rs` | SQLite connection (`rusqlite`, `bundled`): open/create (file 0600, WAL capped at 8 MiB once reused), `open_existing` for the admin CLI (its close never removes the WAL), `ping` for `/healthz`, one serialized connection driven via `spawn_blocking`, typed `DbError`; DB at `/var/lib/mcp-ssh/mcp-ssh.db`; queries live in the repositories (`src/jobs/store.rs`, `src/oauth/store.rs`) |
| `src/db/copy.rs` | consistent copies via `VACUUM INTO`, 0600, named only once complete: `backup` (never overwrites) and `before_upgrade` (the `<db>.v<N>.bak` snapshot, newest 2 kept) |
| `src/db/live.rs` | `LiveFiles`: whether a stat result is the live database, its `-wal`/`-shm` or a directory holding them (by device and inode). This process must never open them a second time: the close drops SQLite's POSIX locks |
| `src/db/migrations.rs` | the schema (`jobs` incl. `interactive` + the owner's `client_id`/`client_name`, `clients` incl. `client_name`/`last_used_unix`, hashed `access_tokens`/`refresh_tokens`/`refresh_tombstones`) as ordered forward-only steps versioned by `PRAGMA user_version`; the pending ones run in one `BEGIN IMMEDIATE` transaction, after a snapshot of a database that already has tables (no snapshot, no upgrade). Append only |
| `src/auth.rs` | bearer-only guard for `/mcp` (`require_auth`: checks the token before the body and again once it has all arrived (≤4 MiB, else 413), and puts the bearer's `Agent` in the request extensions; store outage → 503, not 401; a streaming response keeps re-checking its token — see `src/auth/revalidate.rs`) and `check_login`, the consent form's constant-time credential check. No HTTP Basic |
| `src/auth/revalidate.rs` | re-checks an open `/mcp` stream's token on an interval (`STREAM_REVALIDATE`, 30s), ending the body once it is revoked or expired; holds the token hash, never the bearer; a store outage keeps the stream |
| `src/oauth/mod.rs` | minimal OAuth 2.1 wiring: `AuthState` (creds, store, public URL, the stream re-check interval), the public routes (discovery, `/authorize` GET+POST, `/token`, `/register`) with a 64 KiB body limit |
| `src/oauth/metadata.rs` | RFC 8414 / RFC 9728 discovery documents; `base_url` from `MCP_SSH_PUBLIC_URL` else the allow-listed `Host` |
| `src/oauth/flow.rs` | `/authorize`: GET validates (registered `client_id` + its `redirect_uri`, else `invalid_request`; PKCE S256) and renders the consent page — never a code, never a redirect (errors are answered inline); POST takes the single-use CSRF nonce + credentials, only then redirecting with a code. Flat delay on a failed login |
| `src/oauth/redirect.rs` | the redirect-URI rules: `is_allowed_redirect` (`https`, or `http` to a loopback host) and `redirect_matches` (a request's URI against a registered one: exact, except a loopback URI's port, RFC 8252 §7.3) |
| `src/oauth/flow/token.rs` | `/token`: `authorization_code` (code + PKCE verifier) and `refresh_token` grants; `no-store`; store outage → 503 |
| `src/oauth/flow/register.rs` | `/register`: Dynamic Client Registration (RFC 7591), bounded URIs per client, optional `client_name` cleaned by `ClientName::parse` before it is stored |
| `src/oauth/consent.rs` | the consent page HTML: static template, escaped values, `no-store`, CSP `frame-ancestors 'none'`, `X-Frame-Options: DENY` |
| `src/oauth/pending.rs` | `Pending<T>`: bounded, TTL'd, single-use in-memory map for consent requests and auth codes (10 min); full, it drops its oldest entry |
| `src/oauth/secret.rs` | random 256-bit tokens, SHA-256 `hash_token` (how tokens are stored and looked up), PKCE S256 + verifier rules |
| `src/oauth/store.rs` | `Store`: the OAuth repository facade — lifetimes (access 24h, refresh 30d, family 90d, client grace 7d, ≤1000 clients), refresh + validate; typed `GrantError`/`StoreUnavailable`/`RegisterError`. Only token hashes reach the DB |
| `src/oauth/store/codes.rs` | one login up to its first tokens: consent parked, code issued, code redeemed (PKCE, redirect URI and client binding; no code without a registration, and none redeemed when the client was revoked or dropped since the approval) |
| `src/oauth/store/pair.rs` | token pairs: mint + insert within a login family; refresh rotation with reuse detection (a replayed refresh token revokes its whole family via tombstones) |
| `src/oauth/store/clients.rs` | registered clients: persist `client_id`→redirect URIs + cleaned name (no secrets), cap (a full table drops its oldest unused client), the redirect check for `/authorize`, `registered_at` |
| `src/oauth/store/presence.rs` | who is on the host: `authenticate` (bearer hash → `Agent`, noting last use at most once a minute per client), `active_agents` (used a bearer within `PRESENCE_WINDOW`, 15 min), `logged_in_agents` (for `mcp-ssh sessions`). Never reads a token |
| `src/oauth/store/revoke.rs` | `revoke_all` (`sessions --revoke`, `set-auth`) and `revoke_agent` (one agent, by its label): tokens and tombstones deleted, the client's registration renewed so codes approved earlier are void — counts only, never a token value |
| `src/oauth/store/sweep.rs` | the reaper's `sweep_expired_access`/`sweep_expired_refresh`/`sweep_stale_clients` — counts only, never a token value |
| `src/jobs/mod.rs` | job engine facade: `JobStore` wiring (`new` spawns the reaper), public types (`JobState`, `JobMeta` — title + owning `Agent`, `RunResult`, `JobSummary`, `JobList`, `JobError`), `list` (paged, ≤200), `owner` and `kill` |
| `src/jobs/run.rs` | launching: reserve id + 0600 log (`create_new`), spawn in its own process group (`sh -c` or `bash -ic`), hand to the supervisor, wait out the inline window |
| `src/jobs/supervise.rs` | the supervisor task: owns a job from spawn to its recorded final state (survives request cancellation), enforces the 256 MiB live log cap (`LOG_CAP`; `SIGKILL` past it) — on leftovers too, until the group is gone, when its id is dropped — maps exit/signal to `JobState` |
| `src/jobs/poll.rs` | poll: status + one newest-first page from the live log, else the tail saved in the row; `wait`: block until a tracked job finishes or a limit passes, so a caller need not poll in a loop |
| `src/jobs/id.rs` | `JobId` newtype: `<title>-HH-MM-SS` (normalized agent `title`, else `job`; `-<seq>` on collision); free of command text so secrets can't leak into an id, log line, or filename |
| `src/jobs/log.rs` | bounded backward log reads: `read_tail`/`tail_of_text` → `TailPage { lines, older }` (byte-offset cursor), under line/byte/scan budgets; long lines clamped to 8 KiB |
| `src/jobs/pgid.rs` | `ProcessGroupId`: holds only `2..=i32::MAX`, the only way a group id reaches a signal |
| `src/jobs/signal.rs` | process-group signalling: `kill(2)` via `libc`, errno tri-state `Probe` (`Alive` incl. `EPERM` / `Gone` = `ESRCH` / `Unknown`), boot-id gate on persisted pgids, `probe_leftovers` (a finished job's group: a reused number reads as gone), `escalate` (TERM → 2s → KILL, optional leader `SIGSTOP`) |
| `src/jobs/signal/kill.rs` | **the one kill semantics**: `kill_job` (live handle) / `kill_persisted` (a row's pgid — running-check, corrupt-pgid gate, `failed` transition) → `KillOutcome`, which the engine and `mcp-ssh job kill` only render |
| `src/jobs/reaper.rs` | reaper (startup + hourly), **never kills**: reconcile untracked `running` rows (→ `failed` only when the group probes gone), age out finished jobs 24h after they *finished* (running never; leftovers keep the row), orphan log files by mtime, OAuth sweeps on the same pass; settle finished jobs: record a finish the store refused, drop the ids of groups that are gone |
| `src/jobs/reaper/compact.rs` | log compaction: trim finished jobs' logs to their last 5000 lines (<3h since finish) / 500 after, ≤4 MiB, idempotent marker |
| `src/jobs/shell.rs` | `Shell`: how a user command is launched — bare `sh -c` (default) vs. interactive `bash -ic` (sources `~/.bashrc` for aliases/version managers); `scrub_env`: removes the server's own secrets and service-manager variables from every child started for an agent |
| `src/jobs/status.rs` | `JobStatus`: the bare `jobs.status` word (`running`/`exited`/`failed`); the one place the on-disk strings are spelled |
| `src/jobs/store.rs` | `JobRepo`: the `jobs` repository the engine, reaper and admin CLI call (insert with the owner, finish with the saved tail — 500 lines, ≤256 KiB — find, owner, paged summaries, listing). No `cmd` text reaches a query or a log line |
| `src/jobs/store/row.rs` | row⇄domain mapping: typed rows, `JobState` onto `(status, code, error)` and back |
| `src/jobs/store/fail.rs` | recording `failed` for a job this writer may not own (kill, reconcile) — only while the row still reads `running`, or replacing a bare `killed by signal N` the engine recorded; plus re-recording a finished job `failed` when the supervisor killed its leftovers over the log cap, and dropping a group id once the group was seen gone |
| `src/jobs/store/reap.rs` | the reaper's and reconcile's queries: untracked `running` rows, compaction/eviction candidates, deleting aged-out rows |
| `src/tools/mod.rs` | MCP tool surface (`#[tool_router]`/`#[tool]` from rmcp): 3 tools (`bash`/`job`/`file`), their descriptions and annotations, the server's identity and instructions, one tracing span per dispatch (with the caller's `agent` label). Thin adapters over jobs + files |
| `src/tools/file_action.rs` | the `file` tool's dispatch: which arguments each `action` needs (a missing one is refused here), and the op it runs |
| `src/tools/caller.rs` | the calling `Agent` (from the HTTP parts rmcp hands each tool), its span label, and `foreign_owner` — whose job `id` is, when not the caller's |
| `src/tools/args.rs` | arg structs for the 3 tools (`BashArgs`/`JobArgs`/`FileArgs`, all `deny_unknown_fields`; `JobAction`/`FileAction`) + `lenient_action` (non-string/missing `action` → `list`, unknown string → error) — schema shape only |
| `src/tools/render.rs` | agent-facing wording for `file`: `render_file`/`render_file_error` turn `FileOutcome`/`FileError` into sentences, markers and next-step hints |
| `src/tools/reject.rs` | the operator's log line for a `tools/call` refused before dispatch (args `Parameters<T>` rejects, or an unknown tool): tool + fixed reason word + `request_id` — never a key, value or serde message |
| `src/tools/job_render.rs` | agent-facing wording for `bash`/`job`: run/poll replies + the newest-first paging footer, list page (presence line, `by` per job) + cursor, each `KillOutcome`, the `[started by another agent: …]` note, `JobError` |
| `src/tools/files.rs` | file operations' shared types (`FileOutcome`, typed `FileError` — a failed shell op keeps its `ShError`) + `list`/`grep` (shelled-out `ls`/`find -maxdepth 20`/`grep`). Returns facts, never a sentence |
| `src/tools/files/guards.rs` | `FileGuards`, shared by every session: the live database (`LiveFiles`) and one lock per file being changed, keyed by directory inode + name, held from read to rename; `follow_symlinks` |
| `src/tools/files/access.rs` | `keep_access`: the group, POSIX ACL and mode a replacement takes over from the old file; an ACL that can't be kept fails the change |
| `src/tools/files/open.rs` | the only place the file ops open a file (a test enforces it): regular files only, never the live database, checked before and after the open; the temp sibling of an atomic replace |
| `src/tools/files/read.rs` | `read`: regular files only, forward by line, ≤1000 lines / 64 KiB a page, 8 KiB line clamp, 30s deadline |
| `src/tools/files/edit.rs` | `edit`: replace an exact string (its one occurrence, or every one with `replace_all`) in a UTF-8 file of ≤8 MiB; refuses a file changed from outside since it was read |
| `src/tools/files/write.rs` | `write` and `append`; `replace`, the atomic replacement `write` and `edit` share (temp sibling + rename, writes through a symlink, never replaces a FIFO/device/socket) |
| `src/tools/files/remove.rs` | `delete`: never follows a symlink (even `link/`); a non-empty directory only with `recursive=true` |
| `src/tools/files/rename.rs` | `move`: never overwrites, no stray dirs from a doomed move, cross-device copy for regular files only |
| `src/tools/files/shell.rs` | bounded runner behind `ls`/`find`/`grep`: a scrubbed environment (`jobs::scrub_env`), combined output streamed under a byte cap + 30s wall-clock deadline, killing the child on either |
| `src/sentry.rs` | GlitchTip (Sentry-protocol) error tracking: init + the fail-closed `before_send` credential scrubber. Unset DSN ⇒ no-op |

Files ≤300 **non-test** LOC; a module's tests go in a sibling `tests.rs` (`#[cfg(test)] mod tests;`, or `#[path]` for a top-level file) rather than counting against it. One responsibility per module — split when it grows a second reason to change.
