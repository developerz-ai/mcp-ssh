# Security policy

## Report a vulnerability

Report it privately, on GitHub: **[open a private report](https://github.com/developerz-ai/mcp-ssh/security/advisories/new)** (the **Security** tab → **Report a vulnerability**). Please do not open a public issue or pull request for it.

Say which version (`mcp-ssh --version`), how it is deployed (`.deb`, Docker, from source; which proxy), and the smallest steps that show the problem. Leave out your own password, tokens and hostnames. The report stays private until a fixed release is out, and the published advisory credits you unless you ask otherwise.

## Supported versions

The [latest release](https://github.com/developerz-ai/mcp-ssh/releases/latest). A fix ships in a new release; older ones get no backports.

## Trust boundary

The login is the boundary. **An agent that has logged in has a shell, by design:** it can do whatever the service user can, `sudo` included where the host grants it.

- Whatever the service user can read, an agent can read, the server's own config file and database included. Give that user no more than the agent may have ([lock it down](docs/deploy.md#self-management-the-agent-has-sudo-by-default)).
- Agents on one host see each other's jobs and can stop them. They are not isolated from each other.
- TLS and rate limiting are the reverse proxy's job. Never expose the server without one.

So a command an agent ran after logging in is not a vulnerability. These are:

- reaching `/mcp`, or getting a token, without the operator's login;
- a token that works after it expired or was revoked;
- a login sent to a client or address the operator did not approve;
- the password or a token in a response, an error or a log;
- a published `.deb` or image that was not built from its tag.
