# issue1539-shaping-owner-loss

Recorded inputs for Issue #1539. `recorded/admission-attempt-2.json` and
`recorded/admission-attempt-3.json` reproduce the two planner rejections from a
python-cli `cli-implementation` run whose cli-scaffold phase had already
created and verified `pyproject.toml`. Local paths are removed;
`model_proposal` is the model's StepPlan and `host_augmented_proposal` is the
host's plan after profile guidance assignment.

Attempt 2 assigned host guidance to `setup-pyproject`, then python-cli shaping
removed that non-implement step and reported
`profile instruction provenance lost host guidance owner setup-pyproject before sanitization`.
Attempt 3 proposed an implement-only plan, but the frozen admission baseline
still carried the removed setup owner and reported
`formation dropped original required output owner pyproject.toml`.

`tests/issue1539_shaping_owner_loss.rs` replays the recorded `model_proposal`
values through the public planner entry point with a deterministic ChatClient.
The temporary workspace only supplies the project file context.

## Files

- `recorded/admission-attempt-2.json`: recorded planner attempt 2 rejection.
- `recorded/admission-attempt-3.json`: recorded planner attempt 3 rejection.
- `expectations.toml`: corpus expectations read by `tests/corpus_regression.rs`.
- `source-manifest.json`: the recorded-event origin and fixture digest.
