# post-edit-bash-wrap-up

Synthetic corpus for Issue #1242 (step 1). It is not a bench measurement and
contains no task text, expected answers, or generated code from any bench or
smoke run.

## Origin

Every row in `fixtures/events.jsonl` is a scripted run written for this case:
a fake `ChatClient` returns fixed tool calls (`Write`/`Edit` of `notes.txt`,
`Bash` with `true`, `false`, or `exit 127`) in a temporary workspace. No model,
key, or provider is used. `tests/artifact_flow/post_edit_wrap_up.rs` runs each
row through the public minimal loop.

## Behaviour

After a successful Write/Edit, five failed `Bash` calls with no new edit in
between produce exactly one guidance message in the next request:

- `missing-environment-wrap-up`: the failures are `exit 127` (a command that
  cannot run on the host), so the guidance says to conclude and summarize the
  change plus the verification that was not possible.
- `code-failure-continuation`: the failures are a command that ran and failed
  on output, so the guidance says to fix the root cause with Write/Edit.
- `new-edit-resets-and-nudges-again`: a second edit resets the count, so a
  fresh run of five failures gives the message once more.
- `no-edit-never-nudges`: no edit means no message, whatever the failure count.
- `nudge-never-makes-a-budget-exhausted-run-a-success`: the nudge is given,
  then the iteration budget runs out, and the run still ends with a non-zero
  status. Because the run edited `notes.txt` first, Issue #1264 makes the stop
  reason `budget_exhausted:workspace_progress_recorded`. The guidance never
  converts a hard budget stop into a success.

## Limits of meaning

The message is guidance only. It does not end the run, does not change a stop
reason or an exit code, and does not relax the completion contract, the
structured verify gate, the pinned process, or a required artifact. A run
exits `exit_code = 0` only when the model concludes on its own and the active
gates pass. A successful `Bash` between failures neither resets the count nor
erases the classification; a `Bash` refused before it ran is never counted.
