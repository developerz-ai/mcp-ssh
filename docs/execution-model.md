# Execution model and kill semantics

Moved out of the root `CLAUDE.md`, which says when to read it.

## Execution model

- `bash` finishing within `MCP_SSH_INLINE_TIMEOUT_SECS` (default 2, clamped ≤60; per-call `timeout` clamped ≤600) returns its output inline; slower, or `bg=true`, auto-backgrounds to a **job id** whose live output streams to a per-job log file (0600).
- A job inherits the server's environment minus what is the server's alone: `MCP_SSH_USER`, `MCP_SSH_PASS`, `SENTRY_DSN`, and systemd's `NOTIFY_SOCKET`/`WATCHDOG_USEC`/`WATCHDOG_PID`. `scrub_env` (`src/jobs/shell.rs`) removes them, by name, from every process started for an agent, the `file` tool's helpers included. Everything else passes through, `MCP_SSH_DB` too: `mcp-ssh jobs` run from a job needs it. This covers what a child inherits, not what the service user can read elsewhere (its config file, say).
- A relative `MCP_SSH_JOB_DIR` is resolved once, at startup, against the server's own directory: a job opens its log from its own `cwd`.
- `job(action="poll")` pages that log **newest-first**: no cursor = the latest page (≤`limit` lines, default 200, ≤64 KiB); the footer `[latest N lines shown; earlier output: job(action="poll", id="…", cursor=C)]` names the older page, where `C` is the **byte offset** that page starts at (absolute, so a growing log never re-serves lines). Reads walk backwards under a line/byte/scan budget — never the whole log.
- `JobStore::wait` lets a poll wait for the job to finish instead of being repeated: it returns when the command exits or the limit passes, and at once for an unknown id or a job this process does not track (one left by a previous process). It does not wait for what a finished job left running. The supervisor wakes waiters before it writes the row, so a poll in between reports the end held in memory, never the row's stale `running`.
- Live log file missing (deleted, say) → poll falls back to the output tail saved in SQLite (500 lines, ≤256 KiB). Bounded output is the whole point: no context blowups, no server memory blowups.
- A live log is capped at 256 MiB (const) while its process group holds a process — the leader, or what it left running (`server &`); past it the group is `SIGKILL`ed and the job recorded `failed`, even one that had already `exited`. The cap is the supervisor's and ends with the server process: a group that outlives a restart is not watched.
- **Hybrid persistence:** structured state in SQLite (`src/db.rs`) — OAuth tokens + job metadata + output tail, durable across restarts; the append-heavy live output stays a per-job log file. SQLite only sees low-frequency writes (token issue/validate, job create/finish), so one serialized connection is ample.
- **Reaper** (startup + hourly) **never kills:** finished jobs (row + log) age out 24h after they *finished*; running jobs are never aged out; a finished job whose group still holds a process keeps its row until it exits; untracked `running` rows (left by a previous process) flip to `failed` only once their group probes gone. The same pass records a finish that could not be written when the job ended (a full disk), so `list` stops calling that job `running`.

### Kill semantics

One implementation, `src/jobs/signal/kill.rs` over `src/jobs/signal.rs`, behind both `job(action="kill")` and `mcp-ssh job kill`:

- Signals via `kill(2)` (`libc`) — never an external `kill` binary (the Docker image has none).
- Tri-state probe: delivered or `EPERM` = alive, `ESRCH` = gone, any other errno = **unknown** — never read as gone.
- Escalation: `SIGTERM`, 2s grace, `SIGKILL`, then probe; an interactive job's leader is `SIGSTOP`ped first — on both paths (the row's `interactive` column tells `kill_persisted`). A kill ending `Survived`/`NotSignalled` withdraws its reason, so a later exit is recorded as what it was. Success = the group probed gone, never "the leader exited".
- **A group id is used only while it is the job's.** The kernel may give the number to anyone once the group is empty, so it is dropped as soon as the group is seen gone, from the live handle and from the row (`pgid` becomes NULL): when the job ends with nothing left running, by the supervisor watching what it did leave, by a kill, and by each reaper pass. A new job's number is taken off every older row. A finished job with no group answers `NotRunning`.
- A finished job's leader has been reaped, so a process with that very pid proves the number was reused: the group reads as gone and is not signalled. This also covers rows from versions that never dropped the id. One case can't be told from real leftovers (`server &`), which must stay killable: a row nobody watched, whose number went to a group whose own leader has exited too.
- A persisted pgid outside `2..=i32::MAX` is refused; one recorded under another boot id is never signalled.
- Every path returns a `KillOutcome` — `Killed`, `KilledLeftovers`, `NotRunning`, `Unknown`, `NoProcessGroup`, `CorruptProcessGroup`, `Survived`, `NotSignalled` — that callers only render (`src/tools/job_render.rs`, `src/admin.rs`). `kill_persisted` writes `failed` only on `Killed`, and only while the row still reads `running` (a real exit recorded meanwhile wins) — except that a bare `killed by signal N` the engine recorded is replaced by the kill's reason, so the waiter/kill race can't decide whether the row says why.
