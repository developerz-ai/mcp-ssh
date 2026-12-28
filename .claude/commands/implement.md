---
description: Execute the agreed plan with the smallest diff that works, tests included
---
Execute the agreed plan with the smallest diff that works. Each change gets the test that proves it: `#[cfg(test)]` for logic, `tests/e2e/` for behaviour over HTTP against the real binary; for a bug, see it fail first. A plan under `docs/plans/` also gets its `status.yml` updated as slices finish. End with the `verify-change` skill.

$ARGUMENTS
