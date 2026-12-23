# issue1540-registered-verifier-conflict

Synthetic phase plans for Issue #1540. A later phase proposes to rewrite a check
script (`smoke-check.js`) that an earlier phase already registered. The plans are
replayed through the product phase planning flow by
`tests/issue1540_registered_verifier_conflict.rs`.

## Files

- `phase1-plan.json`: creates the app and registers the `smoke-check.js` producer.
- `phase2-mixed-plan.json`: writes an app file and the registered check script in one step.
- `phase2-conflict-plan.json`: rewrites `smoke-check.js` instead of adding a check.
- `phase2-corrected-plan.json`: adds a distinct `memo-check.js` producer and runs both checks.
- `expectations.toml`: corpus expectations read by `tests/corpus_regression.rs`.
