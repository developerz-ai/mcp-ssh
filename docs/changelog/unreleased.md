# Unreleased

Commands an agent runs can no longer read the server's password, revoking a login really ends it,
agents can edit a file in place and wait for a job, and upgrades run unattended. The database schema
is the one of 2.2.0 (version 7). Read **Upgrading** first if you set the password in the
environment.

### Upgrading

1. **Change the password if `MCP_SSH_PASS` is set in the environment**: Docker's `-e`, a compose
   file, `/etc/mcp-ssh/mcp-ssh.env`. Earlier versions passed it on to every command an agent ran,
   so it may be in a transcript or a job's output. After upgrading, change it where it is set
   (`set-auth` doesn't override the variable), restart the service or recreate the container, then
   end every login: `sudo mcp-ssh sessions --revoke`, or
   `docker exec mcp-ssh mcp-ssh sessions --revoke`.
2. **The systemd unit is now `Type=notify`, with a watchdog.** `systemctl start` returns once the
   server answers and fails if it doesn't come up. A server that hangs for 5 minutes is restarted.
   The package brings the new unit. Your own copy in `/etc/systemd/system` still works as it is;
   if you take over `Type=notify`, a wrapper script must `exec` the server.
3. **Restarting the service ends running jobs**, as before. No client has to log in again, and
   going back to 2.2.0 needs no change to the database.

### Security

- **Commands no longer inherit the server's credentials.** `MCP_SSH_USER`, `MCP_SSH_PASS` and
  `SENTRY_DSN` are removed from the environment of everything started for an agent, and the server
  closes its own `/proc` entry to other processes of its user. The Docker image does the same for
  its init process; don't add Docker's own `--init`, which would show them again. An agent still
  runs as the service user and can read what that user can, the config file `set-auth` writes
  included.
- **Docker: pass the password with `--env-file`, not `-e`**, which leaves it in your shell history
  and the process list. With `no-new-privileges`, add `--no-healthcheck`: the health check could
  otherwise show it ([docs](../deploy.md#-docker)). Both base images are pinned by digest.
- **Revoking a login stops everything it had started to send.** A request still arriving when
  `sessions --revoke` or `set-auth` ran used to be carried out, and a login approved but not yet
  completed used to go through.
- **Reading the server's own database with `file` no longer undermines a revocation.** It dropped
  the server's locks, so another program closing the database could delete the write-ahead log still
  in use; `sessions --revoke` then reported success while the revoked login kept working. `file` now
  refuses to open, replace, move or delete the live database: run `mcp-ssh backup <dest>` and read
  the copy.
- **Replacing a file keeps its group and its ACL.** `write` and a `move` across filesystems dropped
  both, which could let the file's group read what the ACL withheld.
- **`/authorize` redirects only after a login.** A bad request is answered in place: a link to your
  host can't send a visitor on to another site.
- **The login page always shows the exact address the login is sent to**, and more kinds of
  invisible characters are removed from the names clients give themselves.
- **Killing a finished job no longer reaches processes that aren't its own.** Its process group
  number is dropped once the group is gone, and a number the system has given to another group is
  recognised ([the one case it can't tell](../execution-model.md#kill-semantics)). What a job left
  running (`server &`) can still be killed.
- **Config errors never quote the file**, where a password written without quotes could end up in
  the journal. Error tracking (`SENTRY_DSN`) redacts secrets in more shapes and drops every field
  the server doesn't fill in itself.
- **The transitive `url` dependency is bumped to 2.5.9.** This clears
  RUSTSEC-2026-0592, a stack overflow in `Url::origin()` on nested `blob:` URLs.
  No audit gate or advisory handling was changed.
- **The locked `serde_json` dependency is bumped to 1.0.157.** This clears
  RUSTSEC-2026-0649 (RawValue deserialized from Map skips JSON validation) and
  RUSTSEC-2026-0650 (nested RawValue stack overflow). No audit gate or advisory
  handling was changed.

### For agents: the tools

- **`file(action="edit")` replaces exact text in a file**: `old` with `new`, once, or everywhere
  with `replace_all=true`. It is atomic, takes UTF-8 files up to 8 MiB, and changes nothing when
  `old` is missing or ambiguous, or when the file changed meanwhile.
- **`job(action="poll", wait=N)` waits up to N seconds (at most 600) for the job to finish**, so an
  agent need not poll in a loop. The reply to a backgrounded `bash` names it.
- **The server introduces itself as `mcp-ssh`** with its own version, not as its MCP library. Each
  tool has a title and hints for clients that ask before a destructive call.
- `job(action="list")` prints one job per line, about a third shorter on a full page.
- **Parallel changes to one file no longer overwrite each other.** `edit`, `write`, `append`, `move`
  and `delete` on the same file wait their turn; other files are unaffected.
- `write` and `append` refuse a device, FIFO or socket. `write` used to replace it with a plain
  file, and `append` to a FIFO nobody reads hung.
- `list` on a symlink to a directory shows the directory, not the link.
- `poll` never says `running` for a job that has just finished, and a job killed for passing the
  256 MiB output cap always says so.
- **Saved job-log paging no longer hides failures as empty output.** Polling a
  finished job whose live log was trimmed or reaped now reports an unexpected
  saved-tail paging error instead of returning an empty page, so a failed retrieval
  is distinguishable from genuinely empty output.

### For operators

- **`mcp-ssh sessions --revoke [AGENT]` can end one agent's logins**, by the label `mcp-ssh sessions`
  shows (`"Claude Code#4f2a"`). A label nobody is logged in under is an error and revokes nothing.
  Without a label it still ends everyone's.
- **`mcp-ssh backup <dest>` copies the database while the server runs**, to a new file only you can
  read.
- **A schema upgrade can be undone.** The server first copies the database to `mcp-ssh.db.v<N>.bak`
  beside it (the newest two are kept), then applies all pending steps or none. If the copy can't be
  written, it refuses to start and leaves the database as it was.
- **The installer upgrades unattended**: `… | sudo bash -s -- --upgrade` keeps every setting, waits
  until the new version answers, and works from an agent's own shell. `--version X.Y.Z` picks a
  release, to pin or roll back.
- **The service recovers by itself.** The unit restarts the server however it exits, and a job the
  kernel kills for using too much memory no longer takes the server and every other job with it.
- **`/healthz` answers 503 when the database can't be read.** It used to say `ok` while every
  request was refused.
- **`set-auth` says what is left to do**: a running server accepts the old password until it
  restarts, so restart it and run `mcp-ssh sessions --revoke` once more.
- **A full disk does less harm.** A valid login is still accepted when its last use can't be
  recorded, and a job whose end couldn't be saved stops reading `running` at the next hourly pass.
- A relative `MCP_SSH_JOB_DIR` works for a `bash` call with `cwd`.
- **Releases can be verified.** The `.deb` files and the image carry signed build provenance
  (`gh attestation verify <file>.deb --repo developerz-ai/mcp-ssh`), and each GitHub release now
  carries its notes.

### Connecting a client

- **A native client can log in again on another local port.** A loopback callback
  (`http://localhost`, `127.0.0.1`, `[::1]`) now matches whatever its port; the rest must still be
  what the client registered.
- **Unused registrations and unfinished login pages can't lock out new logins.** At 1000 registered
  clients, a new one takes the place of one nobody is logged in with; past 1024 open login pages,
  the oldest is dropped. Both used to refuse the newcomer.
- Approving a login for a client that is no longer registered says so, and how to add it again.
- **`bin/mcp-token` uses the credentials you give it.** `.env` no longer overrides variables set in
  the environment (nor in `bin/dev`). It follows `MCP_SSH_PORT`, and `mcp-ssh sessions` lists its
  logins as `mcp-token#…`.

### Development

- **The development gate tells a refusal from a red change.** `bin/check` now exits
  75, running no grading command, when a prerequisite is unmet: cargo, rustc, `cargo
  fmt` or `cargo clippy` cannot run (a rustup proxy on PATH is not proof its selected
  toolchain or component works), or `PUBLIC_TREE_PRIVATE_WORDS_REQUIRED=1` while that
  input is unset, blank or delimiter-only. It exits 79 when the private-word coverage
  is optional and absent but `cargo fmt --check`, `cargo clippy --locked --all-targets
  -- -D warnings` and `cargo test --locked` all pass: a partial grade, deferred to CI.
  Any executed fmt, clippy or test failure is 1, including a child that itself exits 75
  or 79. The git hooks are gone: run the gate before a pull request, not on every
  commit.
- `bin/release X.Y.Z` prepares a release (version, notes, index) and never commits, tags or pushes.
- [SECURITY.md](../../SECURITY.md) says how to report a vulnerability and what counts as one.
