---
description: Mint an OAuth bearer for headless MCP clients against a running server. Use for mcp-token, bearer, headless, claude cli, auth, pkce
applies: [rust]
---

# Mint a bearer

1. Credentials: `MCP_SSH_USER` and `MCP_SSH_PASS` in `.env` (`bin/setup` seeds it, with state under `.local/`).
2. Start the server in the background with `bin/dev` (127.0.0.1:1337), then check `curl -fsS http://127.0.0.1:1337/healthz`.
3. `bin/mcp-token` prints the token. For another server, set `MCP_SSH_URL` and that server's `MCP_SSH_USER` and `MCP_SSH_PASS` in the environment.
4. Hand it to a client: `claude mcp add --transport http mcp-ssh http://localhost:1337/mcp --header "Authorization: Bearer $(bin/mcp-token)"`.

| Error | Cause |
|---|---|
| `client registration failed`, `no consent form from /authorize` | the server is not up, or `MCP_SSH_URL` is wrong |
| `login refused (HTTP 401)` | wrong `MCP_SSH_USER` or `MCP_SSH_PASS` |

The token lasts 24h and survives a restart. Mint a new one after it expires, or after `mcp-ssh sessions --revoke` or `set-auth`. Never put it in a log, a commit or a reply.
