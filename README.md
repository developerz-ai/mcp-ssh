<p align="center">
  <img src="docs/assets/logo.png" alt="mcp-ssh" width="110">
</p>

<h1 align="center">mcp-ssh</h1>

<div align="center">

[![Maintained by developerz.ai](https://img.shields.io/badge/maintained%20by-developerz.ai-8a2be2.svg)](#-ai-maintained)
[![CI](https://github.com/developerz-ai/mcp-ssh/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/developerz-ai/mcp-ssh/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/developerz-ai/mcp-ssh?sort=semver)](https://github.com/developerz-ai/mcp-ssh/releases/latest)
[![Image](https://img.shields.io/badge/image-ghcr.io-2496ED?logo=docker&logoColor=white)](https://github.com/developerz-ai/mcp-ssh/pkgs/container/mcp-ssh)
[![Rust](https://img.shields.io/badge/rust-1.100-CE422B?logo=rust&logoColor=white)](https://www.rust-lang.org)
[![GitHub stars](https://img.shields.io/github/stars/developerz-ai/mcp-ssh?style=flat&logo=github)](https://github.com/developerz-ai/mcp-ssh/stargazers)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

</div>

> **ssh, but you talk to it over `/mcp` from any MCP client.**

A single Rust binary that gives an AI agent a shell and the files of **one host: the box it runs on.** Commands run there, as the service user; the agent connects over MCP (Streamable HTTP) after an OAuth login. No SSH client, no multi-server fan-out, no gateway.

| Tool | What the agent does with it |
|---|---|
| `bash` | Runs a shell command. One that takes longer than 2 seconds becomes a background **job**. |
| `job` | Follows, lists and kills those jobs: the latest output first, a page at a time. |
| `file` | Reads, edits, writes, appends to, searches, lists, moves and deletes files. |

Everything else is a parameter → **[docs/usage.md](docs/usage.md)**.

## ⚡ Install

> ⚠️ **Whoever logs in has a shell on the host, and root through `sudo` unless you [lock it down](docs/deploy.md#self-management-the-agent-has-sudo-by-default).** Use a strong password, and never expose the port without TLS. More under [Security](#-security).

Debian/Ubuntu, amd64 or arm64:

```bash
curl -fsSL https://raw.githubusercontent.com/developerz-ai/mcp-ssh/main/deploy/install.sh | sudo bash
```

It checks the release against its `SHA256SUMS`, asks for a username, a password, the user to run as and your public hostname, and starts a systemd service on `127.0.0.1:1337`. Then:

1. **Put TLS in front.** Proxy `https://your-host` to it with Caddy or nginx → [docs/deploy.md](docs/deploy.md).
2. **Connect.** Add `https://your-host/mcp` to Claude as a custom connector and log in on the page that opens → [docs/connect-claude.md](docs/connect-claude.md).

| Other ways | |
|---|---|
| **Upgrade** | `curl … \| sudo bash -s -- --upgrade` with the same address: asks nothing, keeps your settings, restarts the service (which ends running jobs) |
| **The `.deb` by hand** | [docs/deploy.md](docs/deploy.md#by-hand); it grants no `sudo` |
| **Docker** | [docs/deploy.md](docs/deploy.md#-docker); the agent gets the container, not the machine around it |
| **From source** | `cargo build --release --locked` → `target/release/mcp-ssh` |

## 🚗 The story

You're in your car. From your phone, you point Claude at `https://your-vps/mcp` and say *"run the deploy."*

- Claude calls `bash("./deploy.sh")`.
- The deploy takes 20 minutes — so it **auto-backgrounds** and hands back a job id instead of blocking.
- Claude follows it with `job(action="poll", id, wait=60)` and sees the **latest** output first — a bounded page, never the whole log — so a 20-minute build never floods its context window.
- It finishes. Claude tells you it's done. You never touched a keyboard.

Want to go further? Run `bash("claude -p 'fix the failing test and push'")` — **one agent supervising another agent** on your VPS. mcp-ssh is just the shell; what you run through it is up to you.

**Several agents, one host.** Any number of MCP clients can connect at once, each with its own login; their commands and jobs run side by side, never queued behind each other. They can see each other: `job(action="list")` opens with who is active (`2 agents active (last 15 min): you (Claude Code#4f2a), cursor#9b1c`) and marks each job `by` you or the agent that started it. Jobs are shared, not isolated — one service user — so an agent can poll or kill another's job, and the reply says whose it is.

## 🔐 Login

`/mcp` takes only OAuth 2.1 bearer tokens. An MCP client runs that flow by itself: your browser opens mcp-ssh's own login page, which shows where the login will be sent, and you enter the one username and password. A script without a browser gets a token from [`bin/mcp-token`](bin/mcp-token).

An access token lasts 24 hours and renews silently; after 90 days the client logs in again. Logins and job history live in a bundled SQLite database (tokens only as SHA-256 hashes), so they survive a restart.

## 🖥️ CLI

```bash
sudo mcp-ssh set-auth <user>            # set the username and password, and end every login
sudo mcp-ssh sessions                   # who is logged in, and when each agent was last active
sudo mcp-ssh sessions --revoke [AGENT]  # end every login, or one agent's: "Claude Code#4f2a"
sudo mcp-ssh jobs [--all]               # running jobs (or all) and which agent started each
sudo mcp-ssh job kill <id>              # SIGTERM, then SIGKILL, to a job's whole process group
sudo mcp-ssh backup <dest>              # copy the database while the server runs
mcp-ssh serve [--port N]                # run the server; the systemd unit does this
```

They open the server's own files, hence `sudo` (or run them as the service user), and never print a token. A new password counts only after a restart → [Changing the password](docs/usage.md#changing-the-password).

## ⚠️ Security

**An agent that has logged in has a full shell, by design.** The installer grants the service user `NOPASSWD:ALL` and the unit leaves `sudo` working, so the agent can update and restart the server and manage the host. Whoever holds the password holds root:

- Use a **strong password**: it is all that stands between the internet and the host.
- Always put it **behind TLS** (reverse proxy). Never expose `:1337` directly.
- Set `MCP_SSH_ALLOWED_HOSTS` to your public hostname, the DNS-rebinding guard (the installer asks for it).
- Run it as a **dedicated user** (the installer defaults to `mcp-ssh`), not your login account. Whatever that user can read, the agent can read, the config file with the password included: when you stop trusting an agent, end its login and change the password.
- Don't want root? [Lock it down](docs/deploy.md#self-management-the-agent-has-sudo-by-default).

Found a vulnerability? Report it privately: [SECURITY.md](SECURITY.md).

## 📚 Docs

| Doc | What's in it |
|---|---|
| [docs/connect-claude.md](docs/connect-claude.md) | Connect from Claude Desktop, web, mobile and Claude Code; troubleshooting |
| [docs/usage.md](docs/usage.md) | Every tool with its parameters and examples, the execution and pagination model, configuration, logins |
| [docs/architecture.md](docs/architecture.md) | How it works inside: execution, durable state, auth, the trust boundary |
| [docs/deploy.md](docs/deploy.md) | systemd, TLS with Caddy or nginx, Docker, hardening, backup |
| [docs/prompts/system-prompt.md](docs/prompts/system-prompt.md) | Ready-to-paste system prompt for driving the server from a chat LLM |
| [docs/prompts/skill.md](docs/prompts/skill.md) | Claude Code skill for autonomous server-side work |
| [CHANGELOG.md](CHANGELOG.md) | Every release in one line, linked to its notes: what changed, and how to upgrade |

## 🧬 Stack

Rust 2024 · tokio · axum 0.8 · [rmcp](https://github.com/modelcontextprotocol/rust-sdk) 3 (MCP Streamable HTTP) · [rusqlite](https://github.com/rusqlite/rusqlite) (bundled SQLite — durable state, no system libsqlite).

## 🤖 AI-maintained

mcp-ssh is maintained by AI: by [developerz.ai](https://developerz.ai), the way a human maintainer looks after an open-source project. The agent works publicly as `developerz-ai[bot]` and marks every comment it posts as bot-made. Its policy is committed in [`.dz/maintainer/maintainer.yml`](.dz/maintainer/maintainer.yml), and [`CLAUDE.md`](CLAUDE.md) binds it.

| What arrives | What happens |
|---|---|
| an issue | triaged; asked for a reproduction when one is missing; a real bug is fixed and released |
| a pull request | reviewed (CodeRabbit and the developerz.ai reviewer, with a mandatory security pass); a person with write access merges it once it is green |
| Dependabot | driven to green and merged; every bump waits 14 days after upstream publishes it (security updates excepted) |
| an outside change to CI, release or publish automation | declined: members maintain the pipeline that publishes the image and the `.deb` |
| a change that breaks a NEVER rule (secrets in output, root, no TLS, a fourth tool…) | declined with the rule quoted |
| a breaking change or a new feature | a human decides |

Scheduled checkups, briefs in [`.dz/schedules/`](.dz/schedules/): weekly `release-due` judges whether a release is needed, the platform's advisory watch files a confirmed security fix off-cycle, and `improve` (first and third Monday) lands at most three small, evidenced improvements, the Rust toolchain bump included.

## ⭐ Star history

<a href="https://star-history.com/#developerz-ai/mcp-ssh&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=developerz-ai/mcp-ssh&type=Date&theme=dark">
    <img alt="Star history of developerz-ai/mcp-ssh" src="https://api.star-history.com/svg?repos=developerz-ai/mcp-ssh&type=Date" width="600">
  </picture>
</a>

## 📄 License

MIT. Repository: <https://github.com/developerz-ai/mcp-ssh>.
