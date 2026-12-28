---
description: Run the gate, fix what it flags, then review the working diff against CLAUDE.md
---
1. Prove the working diff with the `verify-change` skill and fix the cause of anything red.
2. Review the diff for what the gate cannot see: every CLAUDE.md NEVER entry (a secret in a response, log, error or `Debug`; a fourth tool), the Conventions, bounded output, a tracing span on every dispatch, a test that fails without the change, and docs or an `unreleased.md` line for what a user sees.
3. Report the findings; fix the clear ones.

$ARGUMENTS
