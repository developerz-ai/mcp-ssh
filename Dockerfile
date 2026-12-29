# syntax=docker/dockerfile:1
# Both bases are pinned by digest; the tag says what it is. Dependabot moves the
# runtime one. The builder's is moved by hand: its Rust version must match
# rust-toolchain.toml (bump both together).
FROM lukemathwalker/cargo-chef:0.1.78-rust-1.100.0-slim-bookworm@sha256:c784743d0bc1411f21b2f942974f8845c0d94955ed4e6c702a561eb4dfc6fdf4 AS chef
WORKDIR /build

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
COPY --from=planner /build/recipe.json recipe.json
# Cook deps first: this layer is cached until Cargo.toml/Cargo.lock change,
# so editing source no longer rebuilds every dependency.
RUN cargo chef cook --release --locked --recipe-path recipe.json
COPY . .
RUN cargo build --release --locked

# Real userland required: the tool shells out to sh/bash/ls/find/grep.
FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates coreutils findutils grep tini \
    && rm -rf /var/lib/apt/lists/* \
    && chmod 711 /usr/bin/tini  # see ENTRYPOINT
COPY --from=builder /build/target/release/mcp-ssh /usr/bin/mcp-ssh
# Never run as root: dedicated service user owning its state dir (config
# default). A real home + bash login shell so `interactive=true` has a ~/.bashrc.
RUN useradd --system --create-home --shell /bin/bash mcp-ssh \
    && install -d -m 700 /var/lib/mcp-ssh /var/lib/mcp-ssh/logs /var/lib/mcp-ssh/logs/jobs \
    && chown -R mcp-ssh:mcp-ssh /var/lib/mcp-ssh \
    && groupadd --system healthcheck \
    && install -m 2755 -g healthcheck /usr/bin/env /usr/local/bin/healthcheck-env  # see HEALTHCHECK
USER mcp-ssh
# The MCP registry reads this to see that the listed image is ours (deploy/mcp-server.json).
LABEL io.modelcontextprotocol.server.name="io.github.developerz-ai/mcp-ssh"
# Loopback inside a container is unreachable from `-p`; bind all interfaces.
# A non-loopback bind makes MCP_SSH_ALLOWED_HOSTS mandatory (startup fails
# without it): pass it with `-e` or `--env-file`.
ENV MCP_SSH_BIND=0.0.0.0:1337
# OAuth tokens, registered clients and job history live here; mount a volume so
# they survive `docker rm`.
VOLUME /var/lib/mcp-ssh
EXPOSE 1337
# No curl in the image: speak just enough HTTP over bash's /dev/tcp. /healthz is
# unauthenticated and skips the Host allowlist. Follows MCP_SSH_PORT if set.
# Docker starts this with the password in its environment, and a job that watches
# /proc would catch it at every check. `env -u` alone only shortens that. The
# kernel closes the environ of a process whose exec changed its group, so this
# `env` is setgid to a group that owns nothing (not under `no-new-privileges`,
# which ignores the bit).
HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 \
    CMD ["/usr/local/bin/healthcheck-env", "-u", "MCP_SSH_PASS", "bash", "-c", "exec 3<>/dev/tcp/127.0.0.1/${MCP_SSH_PORT:-1337} && printf 'GET /healthz HTTP/1.0\\r\\n\\r\\n' >&3 && grep -q '^HTTP/1\\.[01] 200' <&3"]
# tini as PID 1 reaps orphaned job processes. Without it they stay zombies
# (mcp-ssh doesn't reap what it didn't spawn), a zombie still answers a
# process-group probe, and `job kill` reports a dead group as still running.
# tini holds the password too, and jobs run as its user. The server closes its own
# /proc/<pid>/environ; for tini the kernel does, because its user can't read the
# binary (mode 711). Only on an exec without capabilities, though, and Docker's own
# has them: hence the `env` in front, whose exec of tini has none.
ENTRYPOINT ["/usr/bin/env", "/usr/bin/tini", "--", "/usr/bin/mcp-ssh"]
CMD ["serve"]
