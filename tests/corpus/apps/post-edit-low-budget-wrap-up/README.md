# post-edit-low-budget-wrap-up

Synthetic corpus for Issue #1265 (step 3 of #1242). It is not a bench
measurement and contains no task text, expected answers, or generated code from
any bench or smoke run.

## Origin

Every row in `fixtures/events.jsonl` is a scripted run written for this case: a
fake `ChatClient` returns fixed tool calls (`Write`/`Edit` of `notes.txt`,
`Bash` with `true`, `false`, `exit 127`, or a Git command) in a temporary
workspace. No model, key, or provider is used.
`tests/artifact_flow/low_budget_wrap_up.rs` runs each row through the public
minimal loop. The one row that needs `COMMANDAGENT_BUDGET_CLOSING=once` runs in
a child process of that test binary, so the harness never changes its own
environment.

## Behaviour

When `iteration_limit > 3` and the run is a plain direct `generic` minimal-loop
run without a completion contract or admitted profile tools, the loop appends
one English wrap-up notice to the first dispatched request with at most three
model calls left (counting that request) whose workspace already has live
edits. The notice states the exact remaining count and is guidance only.

- `threshold-fires-once-with-edits`: the notice appears once, on request five
  of seven, states `remaining_calls = 3`, and the run still concludes on its
  own. It never appears again on later requests.
- `bash-only-edit-in-git`: a `Bash` command changes a tracked file in a Git
  workspace; the start-snapshot comparison sees the live edit even though no
  `Write`/`Edit` ran. The notice fires at the threshold. The run then ends
  non-zero because a direct run still requires a successful `Write`/`Edit`
  before a normal final, unchanged by this notice.
- `late-first-edit-at-remaining-two` / `late-first-edit-at-remaining-one`: the
  first live edit arrives after the three-call threshold. The notice fires on
  the next request and states the accurate count (`2`, then `1`).
- `zero-edit-silence`, `preexisting-dirty-silence`, `failed-writes-silence`,
  `cache-only-silence`: no live edit means no notice. Untouched pre-existing
  dirty files, rejected `.env` and outside-workspace writes, tool-free turns,
  and cache-only additions (`__pycache__`, `.pytest_cache`) never trigger it.
- `reverted-write-in-git-silence`: a `Write` is reverted with
  `git checkout -- <path>` before the threshold; the Git snapshot equals the
  start snapshot, so no notice appears even though a `Write` had succeeded.
- `limit-three-silence`: an iteration limit of three or less never receives the
  notice.
- `budget-closing-once-silence`: with `COMMANDAGENT_BUDGET_CLOSING=once` the
  opt-in Issue #957 notice appears and the Issue #1265 notice stays completely
  silent. The child process carries no `post_edit_low_budget_wrap_up` event.
- `step-1-deferral`: the fifth post-edit `Bash` failure queues the Issue #1242
  step-1 nudge for request eight, which is the threshold request. Step 1 owns
  that request, so the Issue #1265 notice skips it without being marked
  delivered and fires on request nine with `remaining_calls = 2`.
- `earlier-step1-nudge`: a step-1 nudge on request seven (still four calls
  left) is consumed there; it does not suppress the notice on request eight.
- `honest-missing-environment-after-failed-bash`: after the notice, the model
  reports that the host lacks the checker (`exit 127`) while a failed `Bash`
  remains unresolved. The final is accepted: the notice never defers an honest
  answer.
- `exhaustion-keeps-workspace-progress-nonzero`: the notice is given, then the
  iteration budget runs out. The run still exits non-zero with
  `budget_exhausted:workspace_progress_recorded`.
- `dangerous-cap-after-notice`: the Issue #1238 cumulative dangerous-command
  cap still stops the run after three refusals.
- `required-path-gate-after-notice`: a missing required artifact still blocks a
  normal final after the notice.
- `compaction-on-notice-turn`: the notice is composed into the request feedback
  before compaction, so compaction on the same turn cannot strip it.
- `output-limit-on-notice-turn`: the Issue #958 sentence and the Issue #1265
  notice share one request. Both events are recorded exactly once; the shared
  dispatch state decides whether the request reached the client.
- `cancel-before-notice-request`: a cancel after the request was built but
  before it reached the client records neither the notice nor its event.
- `interrupt-after-notice-dispatch`: a cancel after the client received the
  request records the notice and exactly one event.
- `contract-silence` / `non-generic-silence`: a completion contract and a
  non-`generic` profile are out of scope; neither gets the notice.

## Issue #1328: opt-in early notice

The opt-in early notice (`COMMANDAGENT_EARLY_LOW_BUDGET_NOTICE=once`) is
covered by the leaf tests in
`src/minimal_loop/loop_run/low_budget_wrap_up.rs` and the classification tests
in `src/minimal_loop/loop_run/workspace_progress.rs`, not by new rows here.
Its event is new, not a change to the existing
`post_edit_low_budget_wrap_up` shape, and the rows here do not set the new
switch. The rows in this corpus therefore keep the default (switch off)
behavior byte-identical to Issue #1265. The switch-on split
between a tracked-file change, only untracked additions, and an unchanged
workspace is exercised directly in the `workspace_progress` tests.

## Limits of meaning

The notice is guidance only. It does not end the run, does not change a stop
reason or an exit code, and does not relax the completion contract, the
structured verify gate, the pinned process, a required artifact, or the Issue
#1238 dangerous-command cap. A run exits zero only when the model concludes on
its own and the active gates pass. A run edited only through `Bash` outside Git,
or with edits reverted before the threshold, is a documented boundary of
`WorkspaceProgress::has_live_edits`: outside Git the run's own successful
`Write`/`Edit` is the fallback evidence.
