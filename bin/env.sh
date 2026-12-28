# shellcheck shell=bash
# Load .env, if there is one, into the environment. Source it from the repo root.
#
# A variable of the server's (.env.example) that is already set, even to nothing, wins over .env:
# `MCP_SSH_PASS=… bin/mcp-token` means what it says.

if [ -f .env ]; then
  given=()
  for name in "${!MCP_SSH_@}" "${!SENTRY_@}" "${!RUST_LOG@}"; do
    given+=("$name=${!name}")
  done
  set -a
  # shellcheck disable=SC1091
  . ./.env
  set +a
  # `[@]+`: bash before 4.4 (macOS) calls an empty array unbound under `set -u`.
  for pair in "${given[@]+"${given[@]}"}"; do
    export "${pair?}"
  done
  unset given name pair
fi
