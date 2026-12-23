# issue1539-shaping-owner-loss

Recorded inputs for Issue #1539. `recorded/admission-attempt-2.json` and
`recorded/admission-attempt-3.json` carry the `model_proposal` of planner
attempts 2 and 3 from a real-model run on `edb68571` in the python-cli
`cli-implementation` phase (personal paths removed). The cli-scaffold phase had
already created and verified `pyproject.toml` and the workspace snapshot was
`pyproject.toml` plus `src`.

Attempt 2 has six steps: `inspect-workspace`, `setup-pyproject`,
`implement-pattern-cli` and three Verify steps. The host assigned guidance to
`setup-pyproject`, then python-cli shaping removed that owner and reported
`profile instruction provenance lost host guidance owner setup-pyproject before sanitization`.
Attempt 3 has seven steps: `setup-pyproject` owns `pyproject.toml`, two
Implement steps own `src/greet/main.py` and `README.md`, plus the same three
Verify steps. The frozen admission baseline still carried the removed setup
owner and reported
`formation dropped original required output owner pyproject.toml`.

`tests/issue1539_shaping_owner_loss.rs` replays the recorded `model_proposal`
values through `generate_step_plan_with_ui` with a deterministic ChatClient and
the scaffold workspace. The setup instruction is long enough in attempt 3 that
merging it into an Implement step would exceed the instruction limit, so that
Setup step must stay in its original position as an Implement step.

## Files

- `recorded/admission-attempt-2.json`: real planner attempt 2 model proposal and recorded rejection.
- `recorded/admission-attempt-3.json`: real planner attempt 3 model proposal and recorded rejection.
- `expectations.toml`: corpus expectations read by `tests/corpus_regression.rs`.
- `source-manifest.json`: the recorded-event origin and fixture digest.
