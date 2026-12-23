# Unreleased

- **The development gate tells a refusal from a red change.** `bin/check` now exits
  75, running no grading command, when a prerequisite is unmet: cargo, rustc, `cargo
  fmt` or `cargo clippy` cannot run (a rustup proxy on PATH is not proof its selected
  toolchain or component works), or `PUBLIC_TREE_PRIVATE_WORDS_REQUIRED=1` while that
  input is unset, blank or delimiter-only. It exits 79 when the private-word coverage
  is optional and absent but `cargo fmt --check`, `cargo clippy --locked --all-targets
  -- -D warnings` and `cargo test --locked` all pass: a partial grade, deferred to CI.
  Any executed fmt, clippy or test failure is 1, including a child that itself exits 75
  or 79. The git hooks are gone: run the gate before a pull request, not on every
  commit.
- **The transitive `url` dependency is bumped to 2.5.9.** This clears
  RUSTSEC-2026-0592, a stack overflow in `Url::origin()` on nested `blob:` URLs.
  No audit gate or advisory handling was changed.
- **Saved job-log paging no longer hides failures as empty output.** Polling a
  finished job whose live log was trimmed or reaped now reports an unexpected
  saved-tail paging error instead of returning an empty page, so a failed retrieval
  is distinguishable from genuinely empty output.
- **The locked `serde_json` dependency is bumped to 1.0.157.** This clears
  RUSTSEC-2026-0649 (RawValue deserialized from Map skips JSON validation) and
  RUSTSEC-2026-0650 (nested RawValue stack overflow). No audit gate or advisory
  handling was changed.
