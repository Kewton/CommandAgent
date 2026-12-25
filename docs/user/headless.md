# Headless execution

[CLI getting started](getting-started-cli.md) | [CLI reference](../guide/en/cli-reference.md)

Use `--summary-json` with a normal execution command when another process needs
the terminal result. CommandAgent keeps its existing human output and writes one
compact JSON object as the final stdout line after run evidence has been closed.
On `SIGINT`, CommandAgent closes any available direct-command evidence first and
emits the same final JSON line with `status: "interrupted"` and
`exit_code: 130`. An interruption before an event file exists has no summary to
project. Omitting the flag preserves the existing stdout bytes.

A summary is assembled only when there is real evidence to project: the run's
persisted event stream, or a pack selected for the invocation. An action that
starts no run writes none unless it resolved a pack. `--ux-demo` never writes
one, and `--runs` writes one only when it selected a pack; in that case `run_id`
and `events_path` are `null`, because no run was persisted. The action's own
output and exit code `0` are unchanged by the flag.

```bash
commandagent --yes --no-footer --summary-json \
  --profile nextjs --ultra-plan-run "Create the app" \
  | tee commandagent.log
jq -R 'fromjson? // empty' commandagent.log | tail -n 1
```

## Exit codes

| Code | Meaning |
| ---: | --- |
| `0` | The command process completed. Read `verdict`, `assurance`, and `gate`; process success alone does not upgrade acceptance. |
| `1` | Execution or validation failed. The summary is still the final stdout line when a run was started; read `stop_class`, `stop_reason`, and the evidence paths. |
| `2` | CLI arguments, configuration, or pack selection were rejected before a run started, so no run summary is available. |
| `130` | The command was interrupted, including by `SIGINT`. When run evidence exists, the final stdout line reports `status: "interrupted"` and `exit_code: 130`. |

## JSON schema

The schema identifier is `commandagent.headless-summary/v1`. Existing scalar
keys are always present; unavailable measurements are JSON `null`. The
additive `provider_usage_by_role` object is empty when the event stream has no
provider turns. The additive `pack` object is omitted when no pack was selected.
The additive `run_budget` and `structured_stages` objects are omitted when the
run declared neither; the summary reads them only from the run's own events and
never from a ledger, so a run recorded before they existed has neither. Only the
current run counts: the events from the last `run_start` on, so a run that
reuses an events path never shows an earlier run's objects. They are recorded
for direct-command runs only; a REPL session shows neither the fields nor the
`summary.md` section.

| Field | Source and meaning |
| --- | --- |
| `schema_version` | Stable schema identifier. |
| `run_id` | Parent directory name of the persisted `events.jsonl`. |
| `verdict` | Existing final-acceptance verdict; if none was recorded, the same terminal assurance fallback used by the GUI status projection. |
| `assurance` | Terminal event `assurance_level`; one of the values already earned by the product, such as `full`, `partial`, `static`, or `failed`. |
| `score` | Latest persisted score value, including a score-checkpoint vector; `null` when the run has no score evidence. |
| `acceptance_sheet_path` | Existing run-local terminal/acceptance sheet (`summary.md`), when present. |
| `artifacts_dir` | Persisted `run_start.workspace_root`, which is the root containing the generated or repaired artifacts. |
| `events_path` | Exact event-stream path used by the run. |
| `duration_secs` | Existing terminal `time_profile_total_ms`, converted from milliseconds to seconds; not a new wall-clock estimate. |
| `provider_cost_usd` | Persisted provider/run cost when one exists; CommandAgent does not invent prices from tokens. |
| `provider_billed_cost_usd_total` | Sum of the amounts the provider reported as billed, one per provider call (the `provider_turn_duration` event), as a decimal string; `null` when no call reported an amount. Each amount finer than 18 decimal places is rounded up; if the sum overflows, the total is `null` and `provider_billed_cost_complete` is `false` even when every call reported, and `summary.md` has no billed line. It is never computed from a price table, and a Responses run reports none. |
| `provider_billed_cost_complete` | `true` when every provider call reported an amount, `false` when some or all did not (or the sum overflowed), `null` when the run made no provider call. |
| `provider_billed_cost_calls` | Number of provider calls that reported an amount; `0` when none did. |
| `provider_usage_by_role` | Provider wall time and provider-reported prompt, generation, thinking-token, and prefill-ratio measurements grouped as `planner`, `executor`, `repair`, and `acceptance-repair`. Missing provider-reported measurements are `null`; the ratio is a fraction from `0.0` to `1.0`. |
| `stop_class` | Failed terminal event `failure_kind`; `null` for a successful terminal. |
| `directive_round` | Latest persisted directive round, or `0` for an ordinary non-directive run. |
| `status` | Terminal process status: `completed`, `failed`, or `interrupted`; `null` when no terminal status can be projected. This does not replace `verdict` or `assurance`. |
| `gate` | Existing terminal release-gate status; `null` when no gate was recorded. |
| `stop_reason` | Existing terminal stop, primary, or failure reason; `null` when unavailable. |
| `next_action` | Existing terminal recovery/next-action value; `run_acceptance_or_review_changes` when final acceptance was not checked, or after a successful run whose assurance is not `full`; `null` when unavailable, including when the only non-final fallback value is `none`. |
| `changed_files` | Sorted, deduplicated Git working-tree paths observed at summary projection time; empty when the workspace cannot provide them. |
| `verify_commands` | Verification command strings projected from run evidence, including the normalized `--verify-cmd`/preset `verify_commands` declaration. Each executed plan verify step records an execution observation with its declared and effective command; a command that was only declared and never executed stays not-recorded and is never reported as passed. |
| `verify_command_results` | Per-command results for the current run's declared verification, only when a declaration exists: `command`, `exit_code`, `status` (`passed`, `failed`, `timed_out`, `not_run`, `not_recorded`), and `source` (`declared`). Omitted otherwise. |
| `profile_inference_suppressed` | The profile that would have been inferred without a declared verification command, when the declaration suppressed direct inference; omitted when no profile inference was suppressed. |
| `exit_code` | Projected process exit code (`0`, `1`, or `130`) for a known terminal status; `null` when unavailable. |
| `pack` | Selected pack `id`, exact `version`, verified exact-byte `hash`, and winning `source` (`extension_root` or `repository`). Omitted when no pack is active. |
| `run_budget` | The run budget (wallet) as the run recorded it at its end, in the `run_budget_summary` event. Omitted when no run budget was selected. `record` is `observed` or `unavailable`; `accounting_basis` is `provider_billed` (v1) or `usage_tariff` (v2); `stop` is `null` or the wallet's own refusal in this command (`kind` `limit` with the declaration's `limit` name, or `refused`, and the `refusal` words), kept in both records because the handle holds it outside the ledger. An observed record adds `budget_id`, `policy_sha256`, `workspace_sha256`, the decimal strings `limit_usd`, `spent_usd`, and `held_usd`, `sends` (counts of `settled`, `reserved`, `started`, `unknown`), `unknown` (each unknown send's `physical` number and `cause` in the ledger's words), and `latch` (`null` or its `cause` and `physical`). A v2 record adds `declared_tariff_charge_usd_total`: your declared tariff applied to the verified usage, summed; it is not a provider bill, and under v2 it equals `spent_usd`. An `unavailable` record has no amount at all, never `0`. It is given when the ledger lock was not free before the end-of-run deadline (1 s in all, shared with the stages; for example a send held it on `SIGINT`), the lock was poisoned, the ledger file was no longer what the run wrote, a sum overflowed, or the recorded event could not be read back (an `observed` record whose body does not decode is reported as `unavailable`). |
| `structured_stages` | The declared stages as the run recorded them at its end, in the `structured_stages_summary` event. Omitted when no stages were declared. `record` is `observed` or `unavailable`. `unavailable` carries nothing else; it is given when the run never opened the stage record (it ended before its first stage call and any stage gate), no session bound the stages, a lock was not free before the shared deadline or was poisoned, or the recorded event could not be read back. An observed record has `complete` and `ledger_intact` from the one stage verdict, `contract_sha256`, `run_nonce`, and `stages`: per target its `stage`, `target`, `phase`, `sealed`, `attempts` (`used` and `limit`), `artifact` (`path` and the adopted `committed_sha256`, or `null`), and `failed_checks` when an attempt's checks failed in this run (`attempt`, `code`, the required `checks` with their `status`, `missing` required IDs, and the count of `unrequested` results). `assurance` is not raised by any of this. |

## Declared verification

`--verify-cmd` (repeatable) or the preset `verify_commands` key declares
verification commands for an existing repository. The declaration is fixed at
startup and is never read from a generated contract, a plan step, or a
contract file re-read during the run. Passing shows only that the given
command(s) passed on the final tree; it does not vouch for how strong the
command is. Arbitrary commands are trusted as approved; commands that run
nothing are refused. Known test runners (`cargo test`, `go test`, `pytest`,
`python -m unittest`, and `node --test`) read their own test counts: zero tests
does not count as passing, and all-skipped or all-ignored runs fail as zero
executed tests for runners whose output reports pass/fail or ignored counts
(`go test` reads only package results and cannot tell an all-skipped package
apart). An unreadable count is recorded as `cannot be checked` (status
`not_recorded` with its note) and never counts as passed or full; output cut at
the 24,000-byte cap is recorded as `cannot be checked`, not as zero. Each command
has a 120 s time limit and runs through the existing verifier environment and
sandbox; with `--sandbox auto` and no OS backend available, commands run
unconfined. A declaration suppresses direct profile inference (the summary and
events report `profile_inference_suppressed`), and is refused with non-generic
profiles, fix/investigate, plan/resume actions, and REPL `/profile`. The
summary names the `user-declared command` and lists its per-command results.
A direct action has no Gate 1 approval screen (for example `--prompt` and
`--ultra-plan-run`), so its baseline runs at startup before the first provider
call. The REPL never runs a declared command at startup; its baseline runs only
after Gate 1 approval and before the first provider call. Declared runs compare
the final tree mark at run end; a changed tree is rerun once, and a
still-changed tree, an unreadable baseline, a missing result for any configured
command, or a failing command never becomes `full`.

In this release no declared run becomes `full`, because the check that detects
weakened or deleted existing tests is not available yet. A passing declaration
leaves `assurance` at `reduced` (or `static`, when an UltraPlan run builds an
interactive app that is only checked statically) and the exit code at `0`.

`release_ready` is shown only when `assurance` is `full`. Intermediate events
carry the plan's own acceptance value, not the final value; the final projection
applies one lowering rule that never raises a value:

- Successful run with `full` assurance: unchanged.
- Successful run with `partial` assurance: `release_ready` becomes `partial`;
  `next_action: "none"` becomes `run_acceptance_or_review_changes`.
- Successful run with `reduced`, `static`, or other assurance: `release_ready`
  becomes `not_checked`; `next_action: "none"` becomes
  `run_acceptance_or_review_changes`.
- Failed or interrupted process (any assurance): a current `release_ready`
  becomes `failed`; a value already lowered by a successful earlier command
  (for example `not_checked`) is kept. `next_action: "none"` or
  `"run_acceptance_or_review_changes"` becomes `fix_command_failure`. A more
  specific existing `next_action` is kept.

A `release_quality_completion` value other than `release_ready`, and a more
specific `next_action`, stay as recorded. A fallback `next_action` of `none`
from an intermediate event is treated as no value (`null` for a missing value).

- `summary.md` shows `Declared verification: declared_verify_not_trusted` (or
  `declared_verify_static_assurance`), which means the existing-test check has
  not run.
- The "Passing condition" line on the Gate 1 card, and "Full meaning" on the
  acceptance sheet, describe what `full` will mean once the check is available.

A failing, timed-out, not-run, or zero-test command exits `1`.

Builder Plane and similar callers should gate on both `verdict` and `assurance`,
then use `artifacts_dir`, `acceptance_sheet_path`, and `events_path` as the
machine-readable handoff. On failure they should retain those paths and route
`stop_class` into the existing resume/fix policy rather than treating a nonzero
exit code as permission to weaken acceptance.

## Process status and acceptance

`status` and `exit_code` describe the process, not acceptance. A run whose
final acceptance was never checked, such as a contract-free `--prompt` run,
still reports `status: "completed"` and exit `0`. It does not report success:

- `next_action` is `run_acceptance_or_review_changes` instead of `none`. Run an
  acceptance check, or review the changed files and the test results yourself,
  before you adopt the change.
- `verdict` and `assurance` keep the earned level (for example `reduced` or
  `static`).
- `summary.md` reports `Release quality completion: not_checked` instead of
  `release_ready`, and its header shows the result as
  `acceptance unverified (process completed)` (Japanese:
  `受入未検証（処理は終了）`) instead of `completed`.

A run with `full` assurance, `full_success` final acceptance and no applicable
release gate still reports `release_ready` and `next_action: "none"`. A
successful `reduced` or `static` run reports `not_checked` and
`run_acceptance_or_review_changes`, and its `summary.md` header shows the
acceptance-unverified result (Japanese: `受入未検証（処理は終了）`). A failed
process that had `release_ready` reports `failed`; a value already lowered by a
successful earlier command (for example `not_checked`) is kept. Its
`next_action` becomes `fix_command_failure` unless a more specific next action
is present. The `task_status` wording in `summary.md` (for example
`completed (reduced assurance)`) is unchanged.

For a direct, contract-free `--prompt` run, CommandAgent also bounds a model's
post-write confirmation loop. Consecutive successful reads of files written in
the current run can close the command with exit `0` after the model has already
made the requested changes. This result remains unverified (`static` assurance);
reads without a prior write and reads after an unresolved command failure remain
failures.
