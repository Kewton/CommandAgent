# workspace-progress-exhaustion

Synthetic corpus for Issue #1264 (step 2 of #1242). It is not a bench
measurement and contains no task text, expected answers, or generated code from
any bench or smoke run.

## Origin

Every row in `fixtures/events.jsonl` is a scripted run written for this case: a
fake `ChatClient` returns fixed tool calls (`Write`/`Edit`, `Bash`) in a
temporary workspace, optionally a fresh `git init` repository with a committed
file. No model, key, or provider is used. `tests/artifact_flow/workspace_progress.rs`
runs each row through the public minimal loop.

## Behaviour

When a run exhausts the iteration limit and the `NoProgressRecorded` branch would
otherwise fire, the stop reason depends on whether the run made workspace
progress:

- `budget_exhausted:workspace_progress_recorded` — a successful `Write`/`Edit`
  (also outside Git), or a non-excluded Git diff against the start snapshot. This
  covers `write-then-exhaust`, `bash-only-edit-in-git`,
  `bash-modifies-preexisting-dirty`, `preexisting-dirty-deleted`,
  `write-then-exhaust-outside-git`, and `node-modules-flood-with-tracked-change`
  (3,000 untracked entries larger than the OS pipe capacity plus a tracked
  change).
- `model_stagnation:no_progress_recorded` — unchanged. Pre-existing dirty or
  untracked files that the run leaves alone, runtime directories and caches
  created by the run (including a failing command), a `Bash`-only edit outside
  Git, a rejected `Write`, a Bash refused before execution, and zero edits never
  count as progress (`preexisting-dirty-untouched`, `runtime-dirs-and-cache-only`,
  `failing-bash-cache-only`, `zero-edits`, `bash-only-edit-outside-git`,
  `rejected-write-only`, `rejected-bash-only`).
- `loop_progress_exhausted` — a recorded blocker keeps its higher precedence even
  when the run edited the workspace (`environment-blocker-keeps-precedence`).

Every exhaustion still exits non-zero. The new reason only refines the stop
reason; it never turns a budget stop into a success. The `loop_stop` field names
are the same as for the old reason.

## Limits of meaning

`dist`, `build`, and `out` are not excluded, so a run that creates them counts as
progress. Directory-name exclusions apply only to parent components and
directory entries, so a regular file named `target` or `.cache` counts. Outside
Git there is no file-system scan: only a successful `Write`/`Edit` counts, so a
`Bash`-only edit outside Git keeps `model_stagnation:no_progress_recorded`. A
symlink is never followed: an intermediate symlink stops the walk, so content
outside the workspace never affects the fingerprint.
