# issue1504-preset-conversion-owner-loss

Recorded inputs for Issue #1504. `recorded/admission-attempt-2.json` and
`recorded/admission-attempt-3.json` are the recorded
`recovery_verifier_plan_admission` events for planner attempts 2 and 3 of a
Next.js ToDo trial in the `contract-wiring` phase. Local paths are removed;
`model_proposal` is the model's StepPlan and `host_augmented_proposal` is the
host's post-conversion plan.

Both recorded model proposals own `package.json`, `postcss.config.js` and
`tailwind.config.ts` on `setup-toolchain`. The host's `package_manifest`
conversion produced a step owning only `package.json`, so admission reported
`formation dropped original required output owner postcss.config.js` and
exhausted the three-attempt planner budget.

`src/planner/recovery_step_plan_binding/issue1504_tests.rs` replays the
recorded `model_proposal` values through the product Runner with a deterministic
ChatClient. No live model regeneration, application build, or installed Next.js
is involved; the temporary workspace only supplies the scaffold path context.

## Files

- `recorded/admission-attempt-2.json`: recorded planner attempt 2 admission event.
- `recorded/admission-attempt-3.json`: recorded planner attempt 3 admission event.
- `expectations.toml`: the corpus expectations read by `tests/corpus_regression.rs`.
- `source-manifest.json`: the recorded-event origin and fixture digest.
