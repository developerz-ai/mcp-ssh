# Unreleased

A rollback that goes wrong now undoes itself, and the dependencies are up to date. The database
schema is the one of 2.3.0 (version 7), so going back needs no restore.

### For operators

- **A rollback that doesn't come up is undone.** The installer puts the version that was running
  back, waits until it answers, and exits non-zero. It downloads that package first, and refuses
  the rollback if it can't while the server is up.
- **Dependencies are up to date**, each release at least 14 days old: the bundled SQLite is 3.55.0
  (`rusqlite` 0.44), the MCP library `rmcp` 3.13, `tokio` 1.54.2.

### Development

- The Claude Code settings in `.claude/` keep an agent from reading `.env` with its file tool and
  from force-pushing.
