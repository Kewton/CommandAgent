# structured-stage-state-location

Synthetic corpus for Issue #989 (G4): the placement of `--state-dir` and the default state
directory, before any provider or tool process starts. A state directory whose resolution walks
through a directory entry inside the workspace is refused at the G4 pre-check and again at the
ledger open, even when its final canonical destination is outside the workspace.

This is not a model-capability or bench measurement. It holds no real HOME, real key, secret,
provider response, or recorded run. `fixtures/cases.json` names synthetic placement shapes and
their expected outcome; `tests/structured_stage_state_location.rs` builds each layout in a
disposable temporary area and runs the public session entry in an isolated child process. No
environment variable of the parent test process is changed, and the child gets only its fixture
paths and a synthetic HOME.

## Files

- `fixtures/cases.json`: the placement cases (`workspace-link-one-step`,
  `workspace-link-two-step-dot`, `workspace-link-relative`, `outside-link`, the default
  `XDG_STATE_HOME`/`HOME` variants, and the `structured-stages`/identity links below the state
  directory) and the unit controls that pin dangling links, cycles, resolution limits, missing
  tails, workspace case aliases, outside links, and the secret mark.
- `expectations.toml`: the corpus expectations read by `tests/corpus_regression.rs`.
- `source-manifest.json`: the synthetic origin, base commit, and fixture digest.
