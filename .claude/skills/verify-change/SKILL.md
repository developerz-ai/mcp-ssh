---
description: Prove a change in developerz-ai/mcp-ssh before opening a pull request — the repo's own install, run and check commands. Use before every pull request.
applies: [rust]
---

# Verify a change

| Step | Command | What it does |
|------|---------|--------------|
| install | `bin/setup` | seeds `.env` from `.env.example` when absent (never overwrites it), then `cargo build --locked`. Run it again after a dependency change |
| run | `bin/dev` | loads `.env`, state in `.local/`, rebuilds on change when `cargo-watch` is installed. Stays in the foreground: start it in the background |
| prove | `bin/check` | `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --locked` (unit and e2e) |
| e2e | `bin/e2e` | only the end-to-end suite: boots the real binary per test and drives it over HTTP |
| stop | `bin/stop` | stops only the server `bin/dev` started. On developerz.ai runs the platform calls it: do not stop the stack yourself |

1. Write the test that fails first, then the fix. A green run that never went red proves nothing.
2. Run the narrow test while you work (`cargo test --locked <module>::`), then `bin/check` once, its output saved to a file you can search.
3. When behaviour changed, exercise it on the running server (`mcp-token` skill for a bearer) and read the body: a 200 is not an answer.
4. Red is not a pull request. Fix the cause; never silence the gate. CI also runs `cargo audit`, shellcheck, and the image and `.deb` builds, so a local pass does not prove those.

## Exit codes of `bin/check`

The coding box reads them to tell a red change from a gate that could not run.

| Exit | Means | Do |
|------|-------|----|
| 0 | every check passed, private-word coverage included | open the pull request |
| 79 | every check passed, but `PUBLIC_TREE_PRIVATE_WORDS` was not supplied; CI checks those words. The normal result on a developer's machine | open the pull request |
| 75 | refused before grading: cargo, rustc, rustfmt or clippy cannot run, or `PUBLIC_TREE_PRIVATE_WORDS_REQUIRED=1` with no words | fix the environment, not the change |
| 1, or any other | fmt, clippy or a test failed | fix the change |

## If you change `bin/check`

`tests/dev_scripts.rs` pins this contract:

- Preconditions come first and exit 75, with no grading command run. Probe a tool by running it: a rustup proxy on `PATH` does not prove that the selected toolchain or component works.
- Exactly the three grading commands above; audit and shellcheck stay in CI.
- Every failure of a grading command becomes 1, even a child's own 75 or 79. A deferral never hides a red.
- Words are split and trimmed as `tests/public_tree.rs` does it, so a blank or delimiter-only value counts as none. Never print the value or a match.
