#!/usr/bin/env bash
# Prove a built .deb on a real systemd, in a disposable container: a fresh
# install, an upgrade from the latest published release started from inside the
# service, rollbacks. The checks are in systemd-inside.sh.
#
#   .github/scripts/systemd.sh target/debian/mcp-ssh_*.deb
#
# Needs docker (cgroup v2) and the network. Leaves nothing behind.
set -euo pipefail

DEB="${1:?usage: systemd.sh <path to .deb>}"
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
NAME="mcp-ssh-systemd-$$"

cleanup() {
  docker rm -f "$NAME" >/dev/null 2>&1 || true
  docker rmi "$NAME" >/dev/null 2>&1 || true
}
trap cleanup EXIT

# The remount is what systemd needs to manage its own cgroup tree without
# --privileged, which would hand it the host's devices and sysctls too.
docker build -q -t "$NAME" - <<'EOF'
FROM debian:bookworm
RUN apt-get update -qq \
    && apt-get install -y -qq --no-install-recommends \
        ca-certificates curl dbus iproute2 jq openssl python3 sudo systemd >/dev/null
STOPSIGNAL SIGRTMIN+3
CMD ["sh", "-c", "mount -o remount,rw /sys/fs/cgroup && exec /lib/systemd/systemd"]
EOF
# SYS_PTRACE: root on a host may look into any process's /proc, as install.sh does.
docker run -d --name "$NAME" --cgroupns=private --cap-add SYS_ADMIN --cap-add SYS_PTRACE \
  --security-opt apparmor=unconfined --security-opt seccomp=unconfined \
  --tmpfs /run --tmpfs /run/lock "$NAME" >/dev/null

# Only what the checks run: a mounted checkout would bring a developer's .env.
docker exec "$NAME" mkdir -p /src/deploy /src/docs /src/.github/scripts
docker cp -q "$DEB" "$NAME:/src/new.deb"
docker cp -q "$ROOT/bin" "$NAME:/src/"
docker cp -q "$ROOT/deploy/install.sh" "$NAME:/src/deploy/"
docker cp -q "$ROOT/docs/deploy.md" "$NAME:/src/docs/"
docker cp -q "$ROOT/.github/scripts/smoke.sh" "$NAME:/src/.github/scripts/"
docker cp -q "$ROOT/.github/scripts/systemd-inside.sh" "$NAME:/src/.github/scripts/"

docker exec "$NAME" /src/.github/scripts/systemd-inside.sh
