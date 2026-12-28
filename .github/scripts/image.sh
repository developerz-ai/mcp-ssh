#!/usr/bin/env bash
# Smoke-test a built Docker image, and that nothing running in it shows a job the
# operator's password, the health check included.
#
#   .github/scripts/image.sh mcp-ssh:smoke
set -euo pipefail

IMAGE="${1:?usage: image.sh <image>}"
NAME="mcp-ssh-image-$$"
export MCP_SSH_USER=smoke MCP_SSH_PASS=smoke-pass

cleanup() { docker rm -fv "$NAME" >/dev/null 2>&1 || true; }
trap cleanup EXIT
fail() {
  echo "image: $*" >&2
  docker logs "$NAME" >&2 || true
  exit 1
}

docker run -d --name "$NAME" -p 127.0.0.1::1337 -e MCP_SSH_USER -e MCP_SSH_PASS \
  -e MCP_SSH_ALLOWED_HOSTS=localhost,127.0.0.1 "$IMAGE" >/dev/null

# A health check lasts milliseconds, too short for smoke.sh to look at. Keep its
# two stages alive instead, started as Docker starts it, from the image's own
# command: its first program (which holds the password), and what that one runs.
health="$(docker inspect -f '{{json .Config.Healthcheck.Test}}' "$NAME")"
[ "$(jq -r '.[0]' <<<"$health")" = CMD ] || fail "HEALTHCHECK is not an exec-form CMD: $health"
mapfile -t health < <(jq -r '.[1:-1][]' <<<"$health")
docker exec -d "$NAME" "${health[0]}" sleep 600
docker exec -d "$NAME" "${health[@]}" 'sleep 600; :'
for _ in $(seq 20); do
  # The second one shows as the shell and its `sleep`.
  held="$(docker top "$NAME" | grep -c 'sleep 600')" || true
  if [ "$held" = 3 ]; then break; fi
  sleep 0.2
done
[ "$held" = 3 ] || fail "could not hold the health check: $(docker top "$NAME")"

"$(dirname "$0")/smoke.sh" "http://$(docker port "$NAME" 1337)" || fail "smoke test"
