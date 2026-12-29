---
description: Cut a tagged release - CI builds the .deb and docker image from the tag. Use for release, tag, deploy, cargo deb, ghcr, ship
applies: [rust]
---

# Cut a release

Only when a maintainer asks. The weekly checkup cuts the others (`.dz/schedules/release-due.md`).

Is the version on `origin/main` stamped but never tagged (its `Cargo.toml` names X.Y.Z, and `git ls-remote --tags origin vX.Y.Z` prints nothing)? That release is prepared and merged: go straight to step 4, with the commit that stamped it, `git log -1 --format=%H -G'^version = ' origin/main -- Cargo.toml`.

1. **Prepare**, on a branch from fresh `main`: `bin/release X.Y.Z`. It bumps the version, moves `docs/changelog/unreleased.md` to `docs/changelog/X.Y.Z.md`, and writes the release's line in `CHANGELOG.md`; it never commits, tags or pushes. It refuses when `unreleased.md` has no summary paragraph under its heading: write one, commit it, and run it again. A feature is a minor, a fix a patch, a breaking change a major that a maintainer decides.
2. **Read what it wrote.** The summary's first sentence is the release's line in `CHANGELOG.md`, so it must say alone what the release is; a breaking change needs an **Upgrading** section.
3. **Merge.** `verify-change` skill, then a PR titled `chore(release): X.Y.Z`, squash-merged on green.
4. **Tag the merge commit**: `git fetch origin`, check that `git show <merge sha>:Cargo.toml` has the new version, then `git tag -a vX.Y.Z -m vX.Y.Z <merge sha> && git push origin vX.Y.Z`.
5. **Watch `ci.yml` on the tag to the end.** `version` (tag = Cargo.toml, and the notes' page exists), `fmt`, `check`, `audit`, `shellcheck`, `deb` and `image` gate it. Then `release` attaches the amd64 and arm64 `.deb`s and `SHA256SUMS` to the GitHub release (the installer refuses a release without that file) with the notes as its body, and `image-publish` pushes the multi-arch `ghcr.io/developerz-ai/mcp-ssh`. Both sign build provenance: check it with `gh attestation verify` (commands in `docs/deploy.md`). `mcp-registry` then lists the release in the official MCP registry; it stays red on its own without failing the run, and `gh workflow run mcp-registry.yml -f tag=vX.Y.Z` runs it again.
6. Report the tag and the link to the run.

If it fails: fix it on `main` and release the next patch. Never move, delete or reuse a tag, and never build or upload an artifact by hand.
