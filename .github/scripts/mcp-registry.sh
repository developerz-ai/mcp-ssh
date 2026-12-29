#!/usr/bin/env bash
# List a released image in the official MCP registry. Needs a GitHub Actions run with
# `id-token: write` (the login), and a ghcr.io login for releases built before the image
# carried the registry's label. Listing a version that is already there succeeds.
#
#   .github/scripts/mcp-registry.sh v2.3.1 path/to/mcp-publisher
set -euo pipefail

TAG=${1:?usage: mcp-registry.sh <vX.Y.Z> <mcp-publisher>}
PUBLISHER=${2:?usage: mcp-registry.sh <vX.Y.Z> <mcp-publisher>}
REPO=ghcr.io/developerz-ai/mcp-ssh
LABEL=io.modelcontextprotocol.server.name

cd "$(dirname "$0")/../.."

# No prerelease: the registry would show it as the latest, and an entry cannot be changed.
[[ $TAG =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "::error::not a release tag: $TAG" >&2; exit 1; }
version=${TAG#v}
name=$(jq -er .name deploy/mcp-server.json)

image=$REPO:$version
images=$(docker buildx imagetools inspect "$image" --format '{{json .Image}}')
# The registry proves the name is ours by the image's label. A release built without it gets
# a copy under its own tag: the same layers, plus the label. The release's tags don't move.
if ! jq -e --arg label "$LABEL" --arg name "$name" \
    'length > 0 and all(.[]; .config.Labels[$label] == $name)' <<<"$images" >/dev/null; then
  image=$REPO:$version-mcp
  printf 'FROM %s:%s\nLABEL %s="%s"\n' "$REPO" "$version" "$LABEL" "$name" |
    docker buildx build --platform linux/amd64,linux/arm64 --push --tag "$image" -
fi

server=$(mktemp)
trap 'rm -f "$server"' EXIT
jq --arg version "$version" --arg image "$image" \
  '.version = $version | .packages[0].identifier = $image' deploy/mcp-server.json >"$server"
"$PUBLISHER" login github-oidc
"$PUBLISHER" publish --skip-existing "$server"
