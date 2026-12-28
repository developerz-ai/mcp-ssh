# Changelog

Every release in one line, newest first. The version links to its page, which says what changed and how to upgrade; **Diff** links to the code. Versions follow [Semantic Versioning](https://semver.org/).

A pull request with a user-visible change adds its line to [`docs/changelog/unreleased.md`](docs/changelog/unreleased.md). `bin/release` writes the lines here.

- [Unreleased](docs/changelog/unreleased.md): merged, not in a release yet. [Diff](https://github.com/developerz-ai/mcp-ssh/compare/v2.3.1...HEAD)
- [2.3.1](docs/changelog/2.3.1.md) (2026-12-28): A rollback that goes wrong now undoes itself, and the dependencies are up to date. [Diff](https://github.com/developerz-ai/mcp-ssh/compare/v2.3.0...v2.3.1)
- [2.3.0](docs/changelog/2.3.0.md) (2026-12-28): Commands an agent runs no longer inherit the server's password, revoking a login also covers requests still being sent, agents can edit a file in place and wait for a job, and upgrades run unattended. [Diff](https://github.com/developerz-ai/mcp-ssh/compare/v2.2.0...v2.3.0)
- [2.2.0](docs/changelog/2.2.0.md) (2026-11-14): Agents that share a host can now see each other. [Diff](https://github.com/developerz-ai/mcp-ssh/compare/v2.1.0...v2.2.0)
- [2.1.0](docs/changelog/2.1.0.md) (2026-11-14): rmcp 3.9, and the follow-ups from the 2.0.0 audit. [Diff](https://github.com/developerz-ai/mcp-ssh/compare/v2.0.0...v2.1.0)
- [2.0.0](docs/changelog/2.0.0.md) (2026-11-14): A major release: the fixes from the deep-dive audit — bounded output, real kills, hashed tokens and a consent-page login, safe file ops. [Diff](https://github.com/developerz-ai/mcp-ssh/compare/v1.4.0...v2.0.0)
- [1.4.0](docs/changelog/1.4.0.md) (2026-07-21): Audit fixes across files, jobs, OAuth and auth, a `/healthz` endpoint, and the job engine split into focused modules. [Diff](https://github.com/developerz-ai/mcp-ssh/compare/v1.3.0...v1.4.0)
- [1.3.0](docs/changelog/1.3.0.md) (2026-07-02): GlitchTip error tracking and a round of correctness fixes in jobs, files, auth and config. [Diff](https://github.com/developerz-ai/mcp-ssh/compare/v1.2.4...v1.3.0)
- [1.2.4](docs/changelog/1.2.4.md) (2026-06-27): `job(action="poll")` is newest-first: the latest output is the first page. [Diff](https://github.com/developerz-ai/mcp-ssh/compare/v1.2.3...v1.2.4)
- [1.2.3](docs/changelog/1.2.3.md) (2026-06-27): Admin CLI: `mcp-ssh jobs`, `mcp-ssh job kill` and `mcp-ssh sessions`. [Diff](https://github.com/developerz-ai/mcp-ssh/compare/v1.2.2...v1.2.3)
- [1.2.2](docs/changelog/1.2.2.md) (2026-06-27): Clients no longer fail `job`/`file` with `invalid type ... expected string or map`. [Diff](https://github.com/developerz-ai/mcp-ssh/compare/v1.2.1...v1.2.2)
- [1.2.1](docs/changelog/1.2.1.md) (2026-06-27): A null or missing `job` action is tolerated. [Diff](https://github.com/developerz-ai/mcp-ssh/compare/v1.2.0...v1.2.1)
- [1.2.0](docs/changelog/1.2.0.md) (2026-06-27): Durable state: OAuth tokens and job metadata live in SQLite and survive a restart; refresh tokens. [Diff](https://github.com/developerz-ai/mcp-ssh/compare/v1.1.5...v1.2.0)
- [1.1.5](docs/changelog/1.1.5.md) (2026-06-27): File `write`, `append` and `move` create missing parent directories. [Diff](https://github.com/developerz-ai/mcp-ssh/compare/v1.1.4...v1.1.5)
- [1.1.4](docs/changelog/1.1.4.md) (2026-06-27): Tiered job-log compaction keeps disk use bounded over long uptime. [Diff](https://github.com/developerz-ai/mcp-ssh/compare/v1.1.3...v1.1.4)
- [1.1.3](docs/changelog/1.1.3.md) (2026-06-27): Job titles and bounded output everywhere. [Diff](https://github.com/developerz-ai/mcp-ssh/compare/v1.1.2...v1.1.3)
- [1.1.2](docs/changelog/1.1.2.md) (2026-06-27): The agent can self-manage the host through `sudo`. [Diff](https://github.com/developerz-ai/mcp-ssh/compare/v1.1.1...v1.1.2)
- [1.1.1](docs/changelog/1.1.1.md) (2026-06-27): The `job` action renders as a flat enum so Claude Desktop can call it. [Diff](https://github.com/developerz-ai/mcp-ssh/compare/v1.1.0...v1.1.1)
- [1.1.0](docs/changelog/1.1.0.md) (2026-06-27): Opt-in interactive bash and a one-shot installer. [Diff](https://github.com/developerz-ai/mcp-ssh/compare/v1.0.0...v1.1.0)
- [1.0.0](docs/changelog/1.0.0.md) (2026-06-26): First stable release: an MCP server giving an agent shell, file and job access to one host over authenticated Streamable HTTP. [Tag](https://github.com/developerz-ai/mcp-ssh/releases/tag/v1.0.0)
