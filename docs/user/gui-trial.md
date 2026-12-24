# GUI Trial

[GUI index](gui.md) | [Getting started](getting-started-gui.md) |
[History](gui-history.md) | [Operations](gui-operations.md)

The Trial area delegates the existing non-interactive `commandagent` product
binary only after an exact Gate 1 confirmation. The GUI server does not call a
provider or runner in process, and it does not maintain a separate run-state
database. Trial has four fixed pages; `base-path` may be `/` or a configured
proxy prefix such as `/proxy/commandagent/`.

| Page | Fixed route | Responsibility |
| --- | --- | --- |
| 実行指示 | `try/` | Create a request and complete Gate 1. |
| 実行状況 | `try/status/?session=<id>` | Reconnect to and observe one in-flight session. |
| 実行履歴 | `try/history/` | Scan compact session summaries. |
| 結果詳細 | `try/history/detail/?session=<id>` | Read one terminal verdict, diagnosis, acceptance, events, and artifacts. |

Each page has its own title, heading, and active Trial navigation item. The
execution-instruction page does not embed the history list, so the current
task and Gate 1 remain the only primary actions there.

## Trial run: Gate 1 through Gate 3/4

Open **トライアル** and enter a goal, admitted or extension-root draft
profile, execution intent, execution/planning providers, and exact
executor/planner model IDs.
Goal and model fields start empty so a demo request cannot be delegated
accidentally.

**実行目的** offers **自動判定**, **作成**, **修正**, and **調査**. Automatic
detection preserves the historical request-word inference path. The other
choices send the typed `create`, `fix`, or `investigate` value to Gate 1;
request wording cannot replace that explicit choice. Gate 1 displays and
freezes the effective value before delegation to CLI `--intent`.

If automatic detection leaves candidates from more than one intent, the GUI
reports that the execution purpose could not be detected and gives a concrete
retry: select **作成** for a new application or **修正** for changes to an
existing application. The registered route candidates remain available after
**詳細** for troubleshooting. Family ambiguity within one intent and unrelated
authentication, Origin, workspace-lease, or input failures keep their own
guidance. This behavior is identical at `/` and a configured proxy base path.

The browser obtains profiles/providers from `GET api/trial-options` and
admitted plus conformant pinned local packs from `GET api/pack-options`.
External profile rows are labeled **下書き**, show their exact-byte manifest
hash and `保証上限 static`, and fix the pack selector to **選択なし**. An
additive overlay also names its admitted base. **実行プロバイダー** maps to
CLI `--provider`, while **計画プロバイダー** independently maps to
`--planner-provider`; the adjacent model fields map to `--model` and
`--planner-model`, respectively. The **Executor / 実行** and **Planner / 計画**
groups each keep Provider and Model on one desktop row. On mobile, each Model
follows its Provider before the next role begins. Changing either provider
never rewrites its model ID. For Ollama and LM Studio, each model input obtains
candidates using its own selected provider, while exact IDs can still be
entered manually.

**Ollama thinking** is optional and maps to one exact CLI argument:
`--think=<value>`. Accepted values are `true`, `false`, `low`, `medium`, and
`high`. The selector is available only while the execution or planning role
uses Ollama; removing the final Ollama role clears and disables it. The server
also rejects a selected value with HTTP 422 when neither role is Ollama. An
unspecified value adds nothing to the Gate 1 identity or delegated arguments,
so existing confirmation hashes and records remain compatible.

The Gate indicator is **依頼 → 確認 → 実行 → 結果**. The separate Trial
navigation keeps page purpose visible while the indicator describes the
selected session's lifecycle. Only the current workflow state is shown; a
completed form is not left stacked above the next action.

### Pack selection and frozen identity

For a compatible admitted profile/intent, the selector shows exact
`id@version` pack choices and their supply source. A selected pack adds its
version, exact-byte hash, injection point, and source to Gate 1. Changing the
profile or intent clears an incompatible pack as well as the proposal and
confirmation check. Changing the pack invalidates the card hash and requires a
fresh confirmation. A pack handoff from **拡張** selects its matching profile
and intent, including compatible fix/investigate packs. Draft profiles cannot
select packs and never inherit admission from local supply.

The **LM Studio** choice maps to `lm-studio` for the corresponding
`--provider` or `--planner-provider` CLI flag. Enter the exact model identifier
exposed by the server. The delegate uses the CLI's host option and inherits
`LM_STUDIO_API_TOKEN` only when configured in the GUI server environment.

### Gate 1: confirm before execution

1. When token authentication is on, enter the runtime Trial token.
2. Select **契約と見積りを確認**. Browser validation runs before the proposal
   request. No child process is started.
3. Read the server-rendered card: exact identity, required checks, comparable
   successful runs, measured mean/cost where recorded, and canonical write
   boundary. A draft profile also shows its source/path/hash and
   `profile_not_admitted` assurance cap. A selected Ollama thinking value is
   shown on this card and becomes part of its confirmation ID.
4. Select the confirmation checkbox. **確認して CLI を実行** stays disabled
   until this explicit action, and the API independently requires the exact
   card hash. An accepted launch moves to that session's **実行状況** page.

For the six registered profile × intent pairs with real acceptance checks,
a request that contains no recognized family term is still eligible for
Gate 1. Its family is shown as `unknown (unknown)`, and both comparable-run
results and the estimate are labeled **未計測**:

- Next.js × 作成 (`nextjs × create`)
- Next.js × 修正 (`nextjs × fix`)
- 表形式データパイプライン × 作成 (`data × create`)
- 表形式データパイプライン × 調査 (`data × investigate`)
- Python CLI × 作成 (`python-cli × create`)
- スナップショット取り込みパイプライン × 作成 (`ingest × create`)

**未計測** means no comparable measured run exists yet for that
profile × intent × `unknown` band: the card shows `0件中0件 (未計測)` rather
than inventing a rate, mean, or cost. Confirmation still launches the CLI
with the selected profile and intent (for example
`--profile nextjs --intent create`). A recognized family term such as `Quiz`
or `移動平均` keeps its measured family band, and that band can itself be
unmeasured when its recorded sample denominator is zero.

The other pairs are not admitted as `unknown` and stay as before: examples
include `python-cli × fix`, `data × fix`, `generic`, and `community-mini-app`.
`GET api/trial-options` publishes the supported intents
per registered profile in its additive `supported_intents` field. The form
keeps all four intent choices (自動判定, 作成, 修正, 調査) selectable, shows
plain guidance before submission when the selected profile and intent pair is
unsupported, and does not send the proposal. Multiple family terms, for
example a request that names two families, are still rejected rather than
guessed. A rejected proposal now explains in plain words how to change the
request or the selection and never ends with an empty `candidates:` list; the
rejection code `trial_request_invalid` and the `trial_intent_ambiguous`
message are unchanged.

GUI confirmation never lowers, replaces, or satisfies a required check.

### Gate 2: execution and monitoring

The server starts `commandagent` directly without a shell. The **実行状況**
page is read-only, and progress is rebuilt from the session JSONL. Launch
identity fields remain read-only so an in-flight contract cannot be edited.
The Gate 2 screen keeps the confirmed goal, profile, exact executor/planner
provider and model IDs, and exact `id@version` pack (or `選択なし`) visible
above the progress. A selected Ollama thinking value is also shown. The same
frozen identity is restored from the Gate 1 confirmation record after
reconnecting.

Execution state and monitoring health (`connected`, `degraded`, or `lost`) are
separate. Transient monitoring failures use capped backoff while the delegated
CLI may continue. The browser elapsed clock is an observation, and the
measured mean shown beside it is a comparison, not an ETA. `Phase x / N` is
shown only when file-backed phase evidence has a nonzero total.

When the session contains the typed StepPlan lifecycle events introduced by
#375, the status page also shows the current phase, current task ID, and
`task / total` position. Tasks are grouped by `plan_execution_id`, so an
initial run and a confirmed additional request remain separate even when they
reuse the same Step ID. The task view derives outcomes only from matching
`plan_step_started`, `plan_step_completed`, and `plan_step_failed` records; a
later event or phase completion is never treated as proof that a task passed.

The confirmed intent is shown with the other launch identity fields. It is not
editable after Gate 1, and reconnect restores it from the persisted
confirmation rather than re-running request inference.

Use recent events and artifact browsing for bounded, read-only evidence. An
active Gate 2 also shows **実行を停止**. The first activation opens a keyboard-
operable confirmation instead of sending a signal. Confirming sends the exact
session ID and the server-issued process generation to the authenticated,
same-Origin stop API; the control then says **停止処理中** until polling
observes Gate 4. A failed request remains visibly labeled as a failure and can
be retried. Terminal and recovery-required sessions do not expose the control.

The server starts each confirmed initial run and each confirmed additional
request in a fresh process group. One accepted stop sends `SIGINT` only to that
session/generation group and returns HTTP 202. Repeating it while the same
generation is stopping is idempotent. After a bounded grace period, a group
that ignored `SIGINT` receives `SIGKILL`. The operation is always an
interruption/failure outcome, never Gate 3: a cooperative CLI records
`tui_command_stop.status=interrupted`, `ok=false`, and exits 130; forced or
otherwise incomplete CLI evidence receives a separate server-owned
`gui_trial_stop_completed` record with `ok=false`.

The stop API rejects a different session, stale generation, terminal session,
recovery-required lease, or a process identity from before server restart. The
lease returns to Idle only after terminal evidence exists and the complete
target process group is confirmed absent. If that disappearance cannot be
confirmed, the lease remains Recovery required for operator inspection. There
is no phase-edit, gate-override, or force-success control in the GUI.

### Working directory and run records

As soon as a launch reaches **実行状況**, the page shows the absolute
**CLI 作業ディレクトリ** used for both the delegated process `current_dir`
and its explicit `--cwd` argument. The same panel remains on terminal
**結果詳細** and is restored when that result is opened from history. Use
**パスをコピー** to put the exact value on the clipboard; the button supports
normal keyboard activation and announces success or failure to assistive
technology.

Do not confuse this directory with the adjacent **実行記録の保存先**.
By default, generated code and execution targets belong below
`<execution-root>/sessions/<session-id>/`. Before Gate 1, **作業ディレクトリ**
can instead name an existing relative directory below `--execution-root`.
The selected canonical path is shown in Gate 1, changes the confirmation hash,
and remains fixed for confirmed additional requests and history reconnects,
including after a server restart. CLI-owned records such as
`events.jsonl` and `summary.md` belong below the separately displayed run
record directory. If a confirmed directory is removed, replaced, or becomes a
symlink, later execution is rejected. The panel keeps a removed historical
path visible but marks it **削除済み** and states that generated code or
execution targets are no longer present.

Absolute paths are intentionally absent from create/status/index, public
artifact/event, runtime-status, and static projections. Only the GET-only
`api/sessions/{id}/paths` endpoint returns them. When Trial token
authentication is enabled, a valid token is required. When an administrator
starts the server with Trial token authentication disabled, that startup
configuration is trusted and the same endpoint is readable without a bearer
token. Invalid IDs, traversal forms, symlinks, and paths resolving outside the
configured execution root are rejected in either mode.

### Gate 3/4: read the result

At terminal state the browser moves from **実行状況** to the session's
**結果詳細** page. Read result, assurance level, and execution status as
separate fields. If no final verdict exists, the page says so; an assurance
identifier such as `static` is not substituted for the verdict. The result
card repeats the run's confirmed goal, profile, model pins, and pack so the
outcome remains bound to the execution it describes.

The result card also shows a **フェーズ別タイムライン** with each recorded
phase's start time, end time, and duration, plus the recorded wall time and the
terminal command's total processing duration. Wall time is shown first as
**実時間（最初の記録から終了まで）** (English: **Wall time (from the first
recorded point to the end)**). It starts at the first event inside the displayed
segment that carries a recorded timestamp (the plan start or first phase start)
and ends at the terminal stop, so it never reuses a timestamp from an earlier
segment or derives one from the run ID. Older sessions without either timestamp
keep it as **未記録** rather than guessing. The processing total keeps its
existing value and meaning and is labeled as the sum of the processing
breakdown. Boundary timestamps are recorded for new runs without changing the
CLI `run_start` record shape. Older sessions keep unavailable boundary values
as **未記録** rather than inferring times from file metadata or event order;
their total is still shown when the terminal time profile recorded it. The
timeline fits the result card at 1500 px so the duration column stays visible.

Passing probe results in 検証結果 use a success or neutral style, while any
failing probe among the results keeps the failure style. When a
`profile_behavior_probe` has `failed` status, the result cause says the probe
ran, failed, and why, instead of claiming the CLI probe did not run; `partial`
and `static` keep their existing wording. The text
**独立した CLI 動作プローブは実行されていません。** remains for a probe that
really did not run. Changed files come from Git when it is readable, otherwise
from recorded `changed_paths` events; when neither exists the summary says
**未記録**, while a successful Git check with no files keeps `0`. When an event
marks `changed_paths_truncated`, the count is shown as a lower bound such as
**16 件以上**, and the changed-files list ends with **他にも変更ファイルがあります。**
(English: **There are more changed files.**). Collected paths still pass the
existing redaction.

The result detail lists every task represented by a typed lifecycle interval.
`completed`, `short-circuited`, `FAILED`, and `interrupted` each have a symbol
and visible text label. FAILED tasks open automatically and include the bounded
failure summary, verification failures, changed paths, and an `events.jsonl`
evidence action. If a Plan reports more tasks than have typed events, the page
shows the unrecorded count without guessing whether those tasks ran. Sessions
that ended before the #375 contract are marked `unsupported` and show no
invented success count.

For a failed Gate 4 terminal, **失敗した場所、原因、次の操作** is a typed,
bounded explanation of the final execution interval. The five sections are:

1. the one-based execution interval, exact typed Plan/Step execution IDs,
   phase, and task;
2. the primary cause, classified as planning, execution, verification,
   release gate, infrastructure, interrupted, or unknown;
3. bounded command/exit/output, verification, acceptance, probe, missing-path,
   changed-path, and evidence-path observations;
4. completed phase/task progress, repair attempts, and the Issue #374 working
   directory/partial-artifact state; and
5. only the recovery actions recorded by `recovery_prompt_saved`, including
   viable actions, repair prompt, Recovery Plan, suggested command, suggested
   YAML command, and continuation eligibility.

The projection starts after the latest confirmed additional-request boundary.
It therefore never carries a failed initial interval into a successful
continuation. Exact Issue #375 step fields are accepted only as a matching
schema-v1 started/terminal pair; incomplete or older records display an
`unknown` fallback instead of guessed task details. Each free-form string and
list has an independent cap and truncation marker. A truncated command remains
visible as evidence but cannot be copied as a complete recommendation.
An explicitly failed recovery prompt/YAML parse, missing recovery artifact, or
invalid command target makes continuation ineligible rather than optimistic.

**repair prompt を開く** and **Recovery Plan を開く** use the GET-only
`api/sessions/{id}/recovery-document` endpoint. When Trial token authentication
is on, the valid token remains mandatory. When an administrator starts the
loopback server with authentication off, the documents are readable without a
bearer token. In either mode, the endpoint reads only the exact non-truncated
path projected from the current terminal interval, below the available
per-session working directory; traversal, symlinks, unrelated paths, and a
missing workspace are refused. The reader does not create, rewrite, or execute
a recovery artifact. After a successful open, the page scrolls the document
viewer into view, moves keyboard focus to it, and announces the opened file name
with **文書を開きました**. A failed read shows the existing error and does not
announce success or move focus.

The command copy buttons are keyboard-operable and announce that no execution
occurred. **推奨内容を追加の依頼欄へ反映** only prefills and focuses the
existing additional-request textarea. It does not save, confirm, dispatch, or
run recovery. Credential scrubbing, exact-byte directive display, explicit
confirmation, fixed checks, and the existing Gate 1/continuation boundary
still apply.

**Recovery Plan を実行する** is a separate Gate 4 operation. Its first click
does not start the CLI: the server resolves the current Recovery lineage,
freezes the exact plan bytes, and returns a confirmation card containing the
resolved and frozen paths, SHA-256, phase IDs, permission policy, and automatic
Recovery budget. The execute button stays disabled until the dedicated
acknowledgement checkbox is selected, and the confirmation API independently
requires that acknowledgement. After confirmation, the server rechecks the
current plan and identity, then delegates `--run-ultra-plan` with the frozen
path under the original Gate 1 providers, models, profile, intent, pack,
permissions, and budget. The normal execution-status page and process
generation provide monitoring and the existing confirmed stop control.

The server refuses a stale confirmation hash, changed source or frozen bytes,
a rejected or unresolved automatic-Recovery treatment, a pending additional
request, or a competing workspace lease. The returned reason is shown without
starting a process. Creating or confirming a Recovery Run does not rewrite the
additional-request artifact, Gate 1 identity, prior events, or source Recovery
Plan.

A `run_start` after a terminal event begins a new display segment. While that
process runs, the status and history views show the running recovery instead of
the previous terminal's phases or failed Gate 4 result, and the status response
ETag includes the process generation. The manual Recovery run count is read from
the existing Recovery Run confirmation records and shown apart from the
automatic Recovery count.

The failure explanation, phase, state, and timing stay on that display segment.
Runnable Recovery Plan information comes from the interval used by the Recovery
permission checks. When the runnable plan comes from an earlier execution, the
status keeps the current failure cause and shows both
**この Recovery Plan は前回の実行で記録されたものです。** and
**This Recovery Plan was recorded by a previous execution, not the current execution interval.**
A recorded plan path remains visible and **Recovery Plan を開く** stays available
when the proposal would be refused; only the **Recovery Plan を実行する** button
is disabled.

Inspect `summary.md`, the event tail, and acceptance-related text artifacts.
You may **追加の依頼を確認用に準備**; the directive is credential-scrubbed,
exact-byte hashed, displayed, and separately confirmed, and cannot lower fixed
checks. Or end without another run and return to an editable draft. The prior
proposal/session/directive is cleared while tab-scoped launch inputs remain.

Gate 4 is an honest failure or missing-evidence outcome. Preserve its evidence
and follow a displayed recovery path; do not weaken verification to turn it
into Gate 3.

## Follow-up requests and host verdicts

After a terminal result, a Gate 3 follow-up directive asks the person to press a
permission choice before the proposal receipt can be prepared:
**指定したファイルだけ変更を許可** (`only_these_files`) with an explicit target
list, or **作業フォルダー内の任意のファイル変更を許可** (`any_file`, whose
targets are `[]`). Suggested existing paths may be shown preselected, but the
permission itself is never preselected. Text typed into the target field without
pressing **対象に追加** keeps **選択内容で確認用に準備** disabled when
**指定したファイルだけ変更を許可** is selected; with
**作業フォルダー内の任意のファイル変更を許可** the button stays enabled. The chosen
permission and targets are bound into the proposal and sent again on
confirmation. Gate 4 directives require no selection, so their confirmation
body remains `{}`. A stale `412 trial_confirmation_stale` clears the receipt so
the person can prepare the directive again.

When the follow-up child ends, the host verdict compares the confirmed scope
and the workspace snapshot against the pinned checks. It reports changed files,
out-of-target files, excluded locations, check results, the stop reason, and
whether confirmation actually ran (the confirmation source). A failed or
pending child never reports success. The result shows at most one
**もう一度確認** button, with no progress display and no cancel button. Check
again sends an empty JSON object; when confirmation cannot run it records an
explicit failed verdict, and when it passes it reloads the session so the upper
result and title show the same passing verdict. `verdict_pending` is labeled
**判定待ち** (English: **Verdict pending**) in the session list, detail, and
history segments.

The TUI has no selection screen: a TUI directive continuation uses the
`any_file` permission.

Known limitations:

- Changes between the child's acceptance and the end of its process are not
  visible to the contract-free stand-in.
- After a server restart, a workspace stopped in a follow-up needs the existing
  [Workspace lease inspection and recovery](#workspace-lease-inspection-and-recovery)
  procedure. That procedure allows moving the unfinished run out, then copying
  the session artifacts (excluding `.commandagent/` and `.anvil/`) into a new
  folder for a new Trial; frozen checks and the last-success snapshot do not
  carry over.
- A successful later run while a follow-up is unconfirmed does not show
  `completed` until the follow-up is confirmed.
- If the follow-up child dies without an end record, the workspace needs the
  Recovery procedure and the copy-to-a-new-Trial path, like a normal run.

## Reconnect monitoring

New in-flight links use `try/status/?session=<id>` and terminal links use
`try/history/detail/?session=<id>`. The launched session ID, never the token,
is placed in the query string. A legacy `try/?session=<id>` deep link reads the
session and replaces itself with the correct status or detail route.

A same-tab reload restores the base-path-scoped `sessionStorage` token and
**Reconnect monitoring** calls only `GET api/sessions/{id}` plus the dedicated
authenticated `GET api/sessions/{id}/paths` projection. A separately
opened tab can reconnect after entering its own runtime token. The elapsed
clock resumes from the server-owned session start and the measured mean is
restored from the confirmed band, so neither value resets after reload.
Reconnect cannot delegate another process. A workspace 409 response supplies
the same status link.

Task polling uses the same conditional session response and returns only the
bounded typed projection, not raw events. Unchanged polls remain body-free
304 responses. Task disclosures are keyboard-operable, synchronize
`aria-expanded`, and keep state labels independent of color.

Monitoring failures have explicit boundaries:

- 401 with definitive `trial_token_invalid` asks for a new runtime token and
  removes only the rejected tab value.
- 403 asks the operator to verify the allowed Origin.
- an upstream manual redirect requires proxy re-authentication and reload.
- a fetch failure requires checking the proxy/network while assuming the CLI
  may still run.

HTTP 413 and invalid event JSONL stop only after their bounded terminal-error
limit. Other transient status failures continue at capped intervals. The token
is never stored in `localStorage`, included in a URL, or compiled into export
assets.

## Workspace lease inspection and recovery

The Trial page's **ワークスペースのリースを確認** action performs only
authenticated `GET api/trial-workspace`. It reports `Idle`, `Running`, or
`Recovery required` and includes the exact session ID for non-idle states. The
card cannot clear the lease, dispatch a process, or modify artifacts.

If the configured binary cannot be spawned, HTTP 500 names its path and the OS
cause. Because no child exists, the server rolls back that new session and
releases the lease. Fix `--commandagent-bin` and retry.

`Recovery required` means a confirmed child may have existed without a current
terminal event, or a GUI stop could not confirm that its process group
disappeared. Treat it as a possible live process:

1. Record the session ID and stop `gui_server` so no new Trial is admitted.
2. Use operating-system process inspection to verify that no delegated
   `commandagent` remains for the execution root and the session state path. If
   one runs, do not clear or archive the lease; use existing CLI/runtime
   procedures and inspect events again.
3. When no child remains, preserve the complete `.commandagent/runs/<session-id>`
   directory in an operator-chosen archive outside the execution root. Move it
   as one unit; do not delete confirmation files and do not append a synthetic terminal event.
4. Restart with the same execution root, re-enter the token, and inspect the
   lease. It must report `Idle` before another Trial is launched. Repeat for
   any other exact unfinished session instead of bypassing the lease.
5. To continue after the procedure, copy the artifacts of `sessions/<session-id>`
   into an ordinary folder inside the execution root (for example
   `recovered-<session-id>`), then choose that folder as the work folder of a
   new Trial. A Trial with a person-chosen work folder has its artifacts in that
   folder. Leave the original in place. Copy artifacts only: exclude
   `.commandagent/` and the old-name host-managed `.anvil/` folder. Frozen
   checks and the last-success snapshot do not carry over.

The archive remains evidence for the incomplete run. Restoring it under
`.commandagent/runs` intentionally makes startup require recovery again. A
legacy session restored under `.anvil/runs` remains readable and has the same
recovery behavior.
