# Performance Notes

## Generation Volume Breakdown

The first duration-calibrated GAME run was generation-dominated: `45m28s`
total, with `4m38s` spent in prefill and `40m04s` in generation. The wall clock
signal is now the useful lever; the older count-only cache verdicts stay
invalidated.

For the current corpus fixture `tests/corpus/apps/test0708_012/fixtures/events-final-acceptance-pending.jsonl`,
the implementation rewrite happened at the `implement-visual-polish-tsx` turn
(`src/app/page.tsx` write). That turn replaced the page implementation, but the
final artifact still retained the instrumentation hooks, so the failure read as a
behavioral miss rather than a literal hook-drop regression. The cheapest
surviving measure is guidance: keep extending the instrumented skeleton and
preserve the instrumentation attributes instead of treating the scaffold as disposable
output.

The summary renderer now surfaces a `Generation profile` block alongside the
existing time profile. It groups provider turns by caller scope
(`planner`/`executor`/`repair`/`acceptance-repair`) and by turn type
(`full-file Write`, `Edit`, `prose-only`, `tool-call`) so the volume shape stays
visible even when the run itself is duration-only.

## 15-Minute Verdict

The measured successful-run median is `66,590` eval tokens. At roughly `28
tok/s`, the implied generation floor is about `40m`, so a `15m` wall-clock
target is physically unreachable on qwen27b at the current artifact scale.

Decision options:

- run the same campaign on a faster model family, such as the a3b class;
- move the workload onto hardware or a quantization setup that raises
  throughput materially;
- split the target into two tiers: qwen27b accepts the `40m` floor, and the
  fast tier keeps the `15m` goal.

The current report does not expose a bottom-up token verification `V1` result.
If that value is missing from the campaign report, reconstruct it in the next
analysis pass and add it to the campaign checklist instead of backfilling it
silently.

Repair follow-through note correction: the test0708_009 zero-edit recurrence is
not yet attributable to qwen27b model variance. The harvested fixture is a
single-file compile failure that reached compact zero-edit without a
`repair_regeneration` or skip-decision event, so the result must be re-judged
after the regeneration rung is confirmed reachable on that path.

## Speed Track 1 Prefix Audit

Audit source: reconstructed prompts from the corpus event fixtures
`tests/corpus/apps/test0708_012/fixtures/events-final-acceptance-pending.jsonl`,
`tests/corpus/apps/test0708_009/fixtures/events-zero-edit-regeneration.jsonl`, and
`tests/corpus/apps/test0708_005/fixtures/events-early-death-profile.jsonl`, using the
current prompt builders. The fixtures record raw planner output previews and step
contract/progress events, but not full prompt bodies (`prompt_body_saved=false`), so
the audit reconstructs the prompt inputs from fixture phase/step/report fields and
the checked-in builders.

| Prompt family | Consecutive prompts audited | Common prefix before fix | First divergence | Cause |
| --- | --- | ---: | --- | --- |
| UltraPlan generation | initial generation -> schema/lint retry | about one stable system message; user prompt diverges immediately | first user-message line (`Create an UltraPlan...` vs retry feedback) | retry attempt counter and failure feedback are front-loaded in the user prompt |
| StepPlan generation | phase `setup-and-styling` -> phase `game-engine-core` | 34 bytes (`Create a step plan for this task:\n`) | the phase goal text | dynamic phase task appears before stable profile expectations and hard constraints |
| Step execution | adjacent StepPlan steps in the same phase | stable executor header plus the shared overall goal; divergence at `Current step id` | step id/instruction block | per-step fields precede stable final artifact/capability/evidence sections and execution rules |
| Repair turns | anchored repair -> compact repair on the same compile failure | 0 to one line depending on rung | first line (`Repair step...` vs `Repair session mode: compact`) | rung/mode and failure feedback are front-loaded before shared repair rules and compile context |
| Final-acceptance repair | repair attempt 1 -> attempt 2 for the same final gate failure | stable final-repair title plus goal/profile context; divergence at `attempt: N/M` | repair budget line | per-attempt counter is in the early failure block before stable obligations, remedies, and bounded rules |

Fix direction: keep every section and its wording, but move stable policy,
profile/goal/plan context, and invariant guidance before variable counters,
fresh feedback, carry-forward state, and retry/rung labels. This is an ordering
change only; verification semantics and prompt meaning remain unchanged.

## Baseline Measurement Protocol

Speed-track comparisons use a before/after pair, not an assertion. Run one GAME
scenario on the qwen27b single-model local configuration before the prefix
stability change, or use the nearest corpus timing run as the baseline when a
fresh pre-change run is unavailable. Then run the same GAME scenario after the
change with the same host, model, profile, context budget, and Ollama residency
settings.

The committed comparison surface is the `Time profile:` line in `summary.md`.
Record:

- provider duration split: `prompt_eval_duration`, `eval_duration`, and
  `load_duration` when the provider reports them;
- prompt-eval counts remain for observability, but they do not prove cache
  reuse on Ollama 0.31.1 because `prompt_eval_count` reports the total prompt
  equivalent even on cache hits;
- total wall clock from the same profile line;
- whether the run used single-model planner/executor and Ollama keep-alive.

Treat movement as observational unless the run identity, hardware, model
residency, and scenario prompt are held constant.

Measurement-discipline correction:

- compare completed runs only;
- keep the compared scope equal across layouts, profiles, and scenario
  prompts;
- use the A/B stableA completed run as the baseline for this track
  (`4/4` phases, `40m12s`, `prompt_eval=893185`);
- treat the post-fix completed run as the first valid comparison point;
- use late-turn `prefill_seconds` and prompt growth together as the cache
  effect signal, since `prompt_eval_count` is count-equivalent noise on Ollama
  0.31.1 rather than a reuse indicator.

## Prompt Layout A/B Protocol

The `prompt_layout` setting is an instrumentation toggle for discriminating
layout-sensitive model behavior. It never changes verification semantics.

- `stable`: the 104B prefix-stable order, with stable policy/profile sections
  first and per-turn state at the tail. Tail blocks restate the current
  objective so the dynamic end of the prompt is self-sufficient.
- `legacy`: the pre-104B section order, preserved for A/B measurement.

For the qwen27b GAME regression test0708_018, run two fresh local GAME attempts
per layout:

1. `prompt_layout = "stable"`
2. `prompt_layout = "legacy"`

Use the same model, host, profile, context budget, keep-alive setting, and
scenario prompt. Record the `Time profile:` line and provider telemetry for each
run, especially whether `prefill_seconds` stays small after the first turn even
as prompt growth continues in the same session.

Pre-committed discrimination rule: if setup-phase `no_tool_missing_artifacts`
stagnation occurs in one layout and not the other, prompt layout is the cause.
If both layouts stagnate, treat it as model behavior and rely on deterministic
scaffold rescue. If neither stagnates, keep the speed decision based on the
prefill and wall-clock telemetry.

Decision outcomes:

- keep stable when it preserves behavior and improves prefill/wall clock;
- keep stable plus the tail-objective fix when only the tail was insufficient;
- revert the default to legacy if stable alone reproducibly causes setup-phase
  no-tool stagnation that legacy avoids.

Verdict for test0708_018:

- stable-layout behavioral regression confirmed;
- measured cache benefit verdict invalidated by calibration: the count-based
  proxy was not a valid cache signal on Ollama 0.31.1;
- default `prompt_layout` now resolves to `legacy`, with `stable` retained
  behind the flag for A/B runs and replay.

## a3b Campaign Gate

The 20-run a3b campaign starts only after a 5-run round reaches at least 3/5
full completions with zero stranding. Until that gate is met, continue 5-run
rounds and harvest one fixture per new failure class before changing runtime
behavior.

The a3b re-measurement round recorded one full completion at 15m30s
target-adjacent runtime, which is speed-feasible evidence but below the
campaign-start quality gate. The bs_002 five-run distribution remained 0/5:
three setup `model_stagnation:no_progress_recorded` failures and two stale
absolute-path confinement failures. Probe correlation was absent or weak for
the harvested events: `absolute_path_rate`/`corrupted_path_count` do not predict
setup no-progress, evidence repair follow-through, or missing-tool-call ladder
coverage; stale absolute paths remain adjacent to absolute-path-rate risk.

Calibration note for the current Ollama 0.31.1 chat path:

- KV cache is effective in generate/chat/tools-chat, but `prompt_eval_count`
  still reports the total prompt equivalent on cache hits. Cache judgments that
  relied on count deltas are therefore `INVALIDATED-METRIC`.
- The current cache signal is duration-based: small `prefill_seconds` while
  prompt size grows.
- The stable-layout behavioral regression verdict remains unchanged because it
  is based on behavior evidence, not token counts.
- Current speed verdict: cache closed; generation-dominated; the 106C/D
  wall-clock effect is approximately zero when compared at equal scope.

## History-Size Audit

The corpus audit shows prompt growth is dominated by tool-result echoes rather
than model prose. The bound-history change now clips tool payloads at the
session boundary and on outbound request assembly, so the prompt no longer
replays full file/command bodies.

| history component | observed growth driver | mitigation |
| --- | --- | --- |
| tool-result echoes | file contents, build output, browser transcripts | bound at source and on request assembly |
| model text | plan/repair narration and step explanations | stable prefix hoisting; tail-only variability |
| fresh feedback | missing-path lists, repair hints, and progress nudges | keep the tail concise and objective-first |

## Repair Session A/B Protocol (Issue #1121)

Step verify repair and final acceptance repair start on the appended session and
switch to a fresh `SessionSnapshot::new()` (`compact`) only after a stall with
zero edits. On local models the first appended turn can burn minutes of
generation before the already-implemented compact path is reached. The
`COMMANDAGENT_REPAIR_SESSION_POLICY` environment variable is an experimental,
opt-in way to enter the existing compact path earlier:

- unset, empty, or `default`: unchanged behavior;
- `compact_first`: the first step repair and the first final acceptance repair
  start in a compact fresh session;
- `compact_over_messages:<N>`: the first repair starts compact only when the
  current session already holds at least `N` messages;
- any other value, invalid UTF-8, an empty threshold, or an overflowing
  threshold fails configuration resolution with a fixed message that never
  echoes the input.

Only the first repair turn is affected. Later retry conditions and limits,
verification, the zero-edit fallback, compile re-anchoring, and the repair
prompt wording are unchanged, and `repair_session_mode` records the session that
was actually used (`compact` or `appended`).

### Measurement protocol

Compare at equal scope: same model, same host, same profile, same context
budget, same Ollama residency/keep-alive setting, and the same scenario prompt.
Run each arm on a clean workspace, with enough repetitions to separate model
variance from the policy effect.

- Arm A (baseline): `COMMANDAGENT_REPAIR_SESSION_POLICY` unset or `default`.
- Arm B: `COMMANDAGENT_REPAIR_SESSION_POLICY=compact_first`, and separately
  `compact_over_messages:<N>` for the low-message threshold that fits the
  scenario.

For every completed run record, from the `Time profile:` line and the eval
events:

- `generation_seconds` and `prefill_seconds`;
- total wall-clock time;
- zero-edit count: repair turns that changed no source path;
- completion rate: runs that reach full success and the acceptance gates.

Use late-turn `prefill_seconds` together with prompt growth as the cache
signal. Do not use Ollama `prompt_eval_count` as a cache signal: on Ollama
0.31.1 it reports the total prompt equivalent even on cache hits.

### Go/No-Go criteria

Go for `compact_first` (or a `compact_over_messages:<N>` preset) only when all
of the following hold at equal scope:

- completion rate and acceptance are not worse than the baseline;
- zero-edit count is not worse than the baseline;
- worst-case total wall-clock time is not worse, and the median
  `generation_seconds` and total wall-clock time improve.

No-Go when completion rate or acceptance regresses, when zero-edit count grows,
or when the wall-clock gain is within run-to-run noise. Until a Go verdict is
recorded with evidence, the default stays `default` and the variable remains
opt-in.

## Phase Session A/B Protocol (Issue #1122)

An UltraPlan run reuses one `SessionSnapshot` across every phase, step, and
repair, while `UltraRunContext` and `StepPromptContext` already carry the
structured cross-phase state. On long runs the earlier phases' raw tool output
and error logs stay in the prompt, which raises prefill and compaction pressure
and can erode late-phase instruction adherence. The
`COMMANDAGENT_PHASE_SESSION_POLICY` environment variable is an experimental,
opt-in way to start each phase from a fresh session:

- unset, empty, or `shared`: unchanged single-session behavior;
- `fresh_per_phase`: phase 2 and later start from `SessionSnapshot::new()`
  while `UltraRunContext` and `StepPromptContext` keep carrying the structured
  handoff (completed phases, created/changed paths, pending artifacts and
  evidence, contracts);
- any other value or invalid UTF-8 fails configuration resolution at the run
  entry points, before the first model call, with a fixed message that never
  echoes the input.

Only the phase boundary is affected. Steps inside one phase and the
intermediate profile repair share that phase's session, the final acceptance
repair keeps the last phase's session, and `ultra_phase_context_attached`
keeps its name, fields, and `shared_execution_session: true`; its
`session_message_count` is `0` at a fresh phase start. Verification, gates, and
the acceptance semantics are unchanged.

### Measurement protocol

Two parts, pre-committed here before any live run.

**Offline two-point measurement** (already recorded for this change, base
`develop` extracted under `target/` and run with the same synthetic client):
base and head (`unset`) sent byte-identical phase one, phase two step plan, and
phase two execution requests in the two-phase, three-step scene, and emitted
identical `ultra_phase_context_attached` events (`session_message_count` `0`
then `6`). The committed tests keep the falsifiable parts:

- with the variable unset, empty, or `shared`, the same scene must show
  `session_message_count` `6` at the phase two attach, phase two's first
  execution request must replay the six-message `user,assistant,tool` sequence,
  and the empty and `shared` spellings must send the same requests as unset;
- the `fresh_per_phase` scenes assert the new behavior in that same scene:
  `session_message_count` is `0` at every fresh phase start and phase two's
  first execution request carries no phase one tool transcript while the
  structured handoff stays in the phase prompt.

**Paired local runs** for the completion-rate and wall-clock verdict: same
model, same host, same profile, same context budget, same Ollama
residency/keep-alive setting, and the same scenario prompt. Run each arm on a
clean workspace, with enough repetitions to separate model variance from the
policy effect.

- Arm A (baseline): `COMMANDAGENT_PHASE_SESSION_POLICY` unset, empty, or
  `shared`.
- Arm B: `COMMANDAGENT_PHASE_SESSION_POLICY=fresh_per_phase`.

For every completed run record, from the `Time profile:` line and the eval
events:

- `generation_seconds` and `prefill_seconds`;
- total wall-clock time;
- re-read turn count: turns whose Read/Grep targets were created or reported in
  an earlier phase and are re-inspected after the reset;
- compaction count: compaction events that fired during the run;
- completion rate: runs that reach full success and the acceptance gates.

Use late-turn `prefill_seconds` together with prompt growth as the cache
signal. Do not use Ollama `prompt_eval_count` as a cache signal: on Ollama
0.31.1 it reports the total prompt equivalent even on cache hits.

### Go/No-Go criteria

Pre-committed rule. Go for `fresh_per_phase` only when all of the following
hold at equal scope:

- completion rate and acceptance are not worse than the baseline;
- total wall-clock time and median `generation_seconds` improve beyond
  run-to-run noise;
- the re-read turn count and the compaction count do not grow enough to erode
  the wall-clock gain;
- `prefill_seconds` does not regress after the first turn of a phase.

No-Go when completion rate or acceptance regresses, when the wall-clock gain is
within run-to-run noise, or when re-reads and compaction consume the gain.
Until a Go verdict is recorded with evidence, the default stays `shared` and
the variable remains opt-in. If re-reads erode the gain, the follow-up is a
lightweight host-side file/export summary in `UltraRunContext`, not LLM
summarization.

## Stage Session A/B Protocol (Issue #1169)

A run that declares G4 structured stages keeps every stage's tool calls,
proposal attempts, failed checks, and resubmissions in one `SessionSnapshot`,
while the host-owned `StageLedger` already keeps the authoritative stage state,
generations, attempt counters, and invalidations. The
`COMMANDAGENT_STAGE_SESSION_POLICY` environment variable is an experimental,
opt-in way to reset the model's conversation at a stage boundary without touching
the ledger:

- unset, empty, or `shared`: unchanged single-session behavior, byte-identical
  outbound requests, events, and `session.json`;
- `fresh_per_stage`: when a stage becomes fully `sealed` while at least one unmet
  stage remains, the next provider turn starts from a fresh session seeded with
  the original prompt and a minimal host-derived stage handoff (sealed stages and
  targets with their adopted output paths, and the ready stages' unmet targets
  with the function to call, tool ID, expected revision, output path, and
  remaining attempts). The boundary batch's stage receipts are folded into that
  summary and its other unread answers are appended as text; no call or tool
  record is replayed, and no earlier transcript, model prose, or secret is carried over;
- any other value or invalid UTF-8 fails configuration resolution at the run
  entry points, before the first provider call, with a fixed message that never
  echoes the input.

The boundary is judged from the host ledger on a copy (`observed_verdict`) after a
tool batch finishes, so a multi-call turn, a `stale`, a `not_ready`, a `resubmit`,
or a repeated look at the same seal cannot fire a spurious or repeated reset; an
invalidation fires once more only when the stage seals again on a new generation.
A batch that leaves a stage answer unread or a recoverable tool error does not
reset: the model reads it first. Seals a session inherits (a later session over
the same ledger) are its base, never a boundary. The reset never touches `StageLedger` attempt counts,
generations, invalidations, `SchemaRefusals`, `StageHold`'s holds, the G5 wallet,
the iteration count, or the step wall clock: all stages of one `--prompt` session
share a single wall-clock budget, and that budget is not restarted at a boundary.
Only `session.messages` is replaced.

### Measurement protocol

Two parts, pre-committed here before any live run.

**Offline two-point measurement** (the committed tests keep the falsifiable
parts): with the variable unset, empty, or `shared`, the two-stage synthetic
scene must send byte-identical requests and emit identical events as before this
change, including the `structured-stage-receipts` off corpus fixtures. With
`fresh_per_stage`, the same scene must show the upstream stage's failed-check log
absent from the downstream stage's first request (which holds the original prompt
and the handoff only), exactly one `structured_stage_session_reset` event naming
the newly sealed stage IDs, the pre-reset message count, and the remaining target
count with no prompt, tool output, or secret, a `not_ready` batch that does not reset, and a same-stage
`resubmit` that does not reset while the ledger keeps its attempt counts.

**Paired local runs** for the Go/No-Go verdict: equal scope across Arms — same
model, same host, same pack/profile, same context budget, same keep-alive, and
the same scenario prompt. Each Arm and repetition must use a **clean workspace
and a clean `--state-dir`**, because `StageLedger` persists under `--state-dir`
and would otherwise leak counts, seals, and generations across Arms. Keep the
provider transport and reasoning settings identical across Arms (`stream = "on"`,
`classifier_disable_thinking = true`, and a fixed
`COMMANDAGENT_COMPATIBLE_REASONING_REPLAY`), since reasoning replay drives
single-session history growth and prefix-cache reuse.

- Arm A (baseline): `COMMANDAGENT_STAGE_SESSION_POLICY` unset, empty, or
  `shared`.
- Arm B: `COMMANDAGENT_STAGE_SESSION_POLICY=fresh_per_stage`.

For every completed run record, from the `Time profile:` line and the eval
events:

- completion / full-stage-seal rate: runs that reach full success through
  `StageFunnel` and the acceptance gates;
- total wall-clock time, and `generation_seconds` and `prefill_seconds`;
- stage resubmission count and failed-check count;
- re-read turn count: turns whose `Read`/`Grep` targets an earlier stage already
  created and are re-inspected after the reset;
- compaction count: compaction events that fired during the run.

On a vLLM / OpenAI-compatible backend with prefix caching (e.g. CommandInfer),
also record server `/metrics` deltas: APC hit rate, total input and output
tokens, and the speculative/MTP acceptance rate when enabled. A reset drops the
warm prefix cache right after each boundary, so the comparison must weigh that
against the resubmission and output-token savings.

### Go/No-Go criteria

Pre-committed rule. Go for `fresh_per_stage` only when all of the following hold
at equal scope:

- completion rate and acceptance are not worse than the baseline, and the
  full-stage-seal rate improves or stays equal;
- stage resubmission count and failed-check count do not grow;
- total wall-clock time and median `generation_seconds` improve beyond
  run-to-run noise;
- the re-read turn count and the compaction count do not grow enough to erode the
  gain, and `prefill_seconds` does not regress past the first turn of a stage;
- on a prefix-caching backend, the APC hit-rate loss and the token growth do not
  consume the wall-clock gain.

No-Go when completion rate or acceptance regresses, when resubmissions or failed
checks grow, when the wall-clock gain is within run-to-run noise, or when the
post-reset prefix-cache misses and re-reads consume the gain. Until a Go verdict
is recorded with evidence, the default stays `shared` and the variable remains
opt-in. A downstream `arguments_sha256` audit needs Issue #1182 in place
first: a boundary reset drops earlier stages' `tool_calls` from the active
session. If re-reads erode the gain, the follow-up is a richer host-side handoff,
not LLM summarization.

## Cargo Dev/Test Profile and Verify Cache Measurement (Issue #1203)

`Cargo.toml` now sets `[profile.dev] debug = "line-tables-only"` and
`[profile.dev.package."*"] debug = false`. The `test` profile inherits `dev`, so
test binaries keep file:line backtraces while third-party crates carry no debug
info. `[profile.release]` is untouched, and no gate command, `RUSTFLAGS`, or
`[lints.*]` setting changed.

### Measurement environment

- Same machine for every run (arm64 macOS, 28 CPUs). The load-controlled main
  table used HEAD `a8f2c282bf14acf7be625b1e0a456c8935c46474` for both arms, with
  only the working-tree `Cargo.toml` differing. The slotless reference was
  measured at HEAD `0e97465c1be3e3431a4123cdec7862b48e762155`.
- Toolchain: `rustc 1.94.0`, `cargo 1.94.0`.
- Dedicated worktree target dir from `.cargo/config.toml`
  (`target-dir = .../cargo-target/<worktree>`, `jobs = 8`,
  `incremental = false`, `rustflags = ["-D", "warnings"]`).
- `with-cargo-slot` is configured as the test-binary runner. The timing command
  is `cargo test --all-targets --no-run` (compile only), which executes no test
  binary; each build was also wrapped by the `with-cargo-slot` slot holder.
- `load15` (`sysctl -n vm.loadavg`, third field) gates every repetition: a run
  starts only after `start < 20`, and a repetition is discarded and retried if
  its clean-end or end `load15` reaches 20 or any build fails. Discarded
  attempts occurred both before the first accepted run and between accepted
  runs: baseline attempt 1 (end 34.93) before its first accepted run, and after
  attempts 1-4 before its first accepted run plus 6-7 and 9-10 between accepted
  runs (all clean-end or end >= 20). The accepted runs are:

| arm | run | start | clean-end | end | clean wall | touch wall |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| before | 1 | 19.51 | 18.72 | 17.46 | 85.74 s | 60.18 s |
| before | 2 | 17.46 | 16.56 | 16.92 | 130.29 s | 66.29 s |
| before | 3 | 16.92 | 16.01 | 16.72 | 64.22 s | 56.98 s |
| after | 1 | 19.52 | 18.82 | 19.52 | 57.29 s | 51.22 s |
| after | 2 | 19.95 | 19.42 | 19.34 | 58.35 s | 51.11 s |
| after | 3 | 19.77 | 18.57 | 15.92 | 55.21 s | 88.30 s |

`load15` is a 15-minute average, so a short CPU burst from another worktree can
still inflate a run that starts and ends below 20 (the before clean runs span
64.22-130.29 s). The wall values are the whole command under the slot wrapper,
so they include slot acquisition; for the two slow baseline clean runs the
outer 85.74 s and 130.29 s correspond to Cargo's own 68 s and 90 s, so the
-33.2% clean wall delta should be read as an upper bound. The RSS and
target-size deltas are the stable effects.

### Before/after (median of 3 accepted runs, under `with-cargo-slot`)

| metric | before | after | delta |
| --- | ---: | ---: | ---: |
| clean `cargo test --all-targets --no-run` wall | 85.74 s | 57.29 s | -33.2% |
| clean build peak RSS (largest process) | 6.15 GiB | 5.59 GiB | -9.0% |
| touch-one-source incremental wall | 60.18 s | 51.22 s | -14.9% |
| incremental peak RSS | 6.16 GiB | 5.54 GiB | -10.0% |
| target dir size, clean build | 6.862 GiB | 5.705 GiB | -16.9% |
| target dir size, after touch | 6.908 GiB | 5.753 GiB | -16.7% |

The main table's incremental wall gain (-14.9%) is larger than the slotless
reference's (-2.4%): the touch rebuild is load-sensitive, and the valid
slotless pair shows no established gain, so the incremental improvement is not
claimed as robust.

The same comparison without the slot wrapper (back-to-back, separate window)
reproduced the size and memory changes: clean 72.91 s -> 63.30 s (-13.2%),
clean peak RSS 6.14 -> 5.56 GiB (-9.3%), incremental 68.64 s -> 66.99 s
(-2.4%, within noise), target dir 6.862 -> 5.706 GiB (-16.8%). `peak RSS` is
`/usr/bin/time -l`'s maximum resident set size (the largest single process in
the build tree). Raw per-run samples are under the gitignored
`target/perf-measure/`.

### Backtrace line numbers preserved

With the new profile, a temporary probe test that panicked reported:

```text
thread '__issue1203_backtrace_probe::__issue1203_probe_panics' panicked at src/lib.rs:2353:9:
issue1203 backtrace probe
stack backtrace:
   2: __issue1203_probe_panics
             at ./src/lib.rs:2353:9
   3: {closure#0}
             at ./src/lib.rs:2352:34
```

`line-tables-only` keeps file:line frames; only full local-variable DWARF is
dropped for the crate, and dependency crates get none. The probe was reverted.

### Verify cache / RUSTFLAGS transition

This worktree's `.cargo/config.toml` already sets
`rustflags = ["-D","warnings"]`, so the verify gates' `RUSTFLAGS='-D warnings'`
is fingerprint-equivalent. All probes used
`CARGO_LOG=cargo::core::compiler::fingerprint=info`.

- After a normal `cargo test --lib --no-run`, re-running the same command with
  the environment changed (`rustflags_probe.sh:25-41`):
  `RUSTFLAGS='-D warnings' cargo test --lib --no-run` took 0.17 s, with 0 dirty
  units and 0 `rustflags` mentions.
- With the all-target and clippy artifacts already warm first (the worker's
  normal `cargo test --all-targets --no-run` and
  `cargo clippy --all-targets -- -D warnings` were run without the env var),
  then only the environment changed (`rustflags_probe2.sh:27-45`):
  `RUSTFLAGS='-D warnings' cargo test --all-targets --no-run` took 0.67 s and
  `RUSTFLAGS='-D warnings' cargo clippy --all-targets -- -D warnings` took
  0.52 s, each with 0 dirty units and 0 `rustflags` mentions.
- A separate trial that warmed only `cargo test --lib --no-run` before
  `RUSTFLAGS='-D warnings' cargo test --all-targets --no-run` took 74.00 s and
  marked 173 units dirty: 1 `FsStatusOutdated(StaleDependency { ... })` and 172
  `FsStatusOutdated(StaleDepFingerprint { ... })`, all from the deliberate
  `touch src/lib.rs` mtime. The 346 matching log lines are the 173
  `fingerprint dirty for ...` notifications plus the 173 `dirty: ...` reason
  lines. There were 0 `rustflags` mentions.

No RUSTFLAGS-mismatch recompile occurs in this worktree, so nothing was changed
for this point: per the issue, RUSTFLAGS unification is left to a separate
issue. The reliance on an untracked local `.cargo/config.toml` remains the risk
that issue should remove.

### Honest-failure equivalence

A temporary `pub fn issue1203_unused_probe() { let issue1203_unused = 1; }` was
added to `src/lib.rs` and then reverted. With `-D warnings` unchanged, each
gate still fails with `error: unused variable: issue1203_unused`:

| command | exit |
| --- | ---: |
| `RUSTFLAGS='-D warnings' cargo clippy --all-targets -- -D warnings` | 101 |
| `RUSTFLAGS='-D warnings' cargo test --all-targets` | 101 |
| `bash scripts/ci.sh` | 101 |

No gate, lint level, warning, test count, or assertion was changed.

## CI/Acceptance Dedup and `scripts/ci.sh` Re-run Removal (Issue #1207)

`acceptance.yml` no longer runs `bash scripts/ci.sh` a second time; it keeps only
the `scrub changed files` step, and the job id and name stay `acceptance` because
`main` branch protection requires that context. `scripts/ci.sh` no longer re-runs
`corpus_regression`, `generality_guardrails`, and `conformance` after
`cargo test --all-targets`; instead it reads that run's log and fails unless all
three targets have a `Running tests/<target>.rs` line whose `test result:` line
is `ok` with at least one pass and no failures. `.commandmate/verify.yaml` is
unchanged: its non-Rust gates are not path-gated (a v1 verify has no path
condition, so gating them would pass with nothing run), and `npm ci` is left for
a separate Issue.

### What was measured and how

- Same machine (arm64 macOS, 28 CPUs), same toolchain (`rustc 1.94.0`, `cargo
  1.94.0`), same commit (`c411dbea`), dedicated worktree target dir from
  `.cargo/config.toml`, and every cargo invocation under `with-cargo-slot`.
- `load1` gates each repetition. `sysctl -n vm.loadavg` prints
  `{ load1 load5 load15 }` on macOS, so the harness read field 2, which is the
  1-minute average, and a run is accepted only when `load1 < 20` at both ends.
  (The earlier revision of this note mislabelled that field `load15`; the
  threshold and the accepted samples are unchanged, only the name was wrong.)
- The local change is confined to the region between `cargo test --all-targets`
  and the next step, so both arms were measured on that region alone (3 accepted
  runs each), not on a full `bash scripts/ci.sh` that would repeat ~12 minutes of
  identical work per run. `before` runs the three duplicate invocations under
  the slot. `after` runs only the checker against a saved log: it does **not**
  include `mktemp` and the `tee` that `scripts/ci.sh` uses to capture the log, so
  the after figure is a lower bound on that step's cost.
- The table below is one 3-run set from a **single** script,
  `target/perf-measure/measure-both-arms-final.py`, which times both arms in the
  same process with the current committed checker. Rows are
  `target/perf-measure/delta-final.log` line 1/3/5 (before) and line 2/4/6
  (after). This supersedes two earlier figures that the note had mixed: the
  `0.285 s` after-value was the `7c518f6f` checker measured through a different
  (`bash` + `mktemp`) wrapper, and the `0.032 s` after rows that once sat beside
  the `delta-both-arms.log` before rows came from a separate
  `measure-after-gated.py` that timed only the after arm. Only `delta-final.log`
  is used here.
- One `after` attempt in an earlier set was discarded because the machine's
  heavy-lock RSS cap (12288 MB) stopped a cargo process tree at 12295 MB; none of
  the runs below was stopped or retried.
- Full `bash scripts/ci.sh` runs for this Issue passed 4 times and failed twice,
  always on the same unrelated test,
  `profile_tool_commit::strict::the_launch_watch_sees_a_tool_that_really_starts`
  (`seen_in_time` was false; the panicked assertion prints
  `tests/profile_tool_commit.rs:3469`). One failure was at `load1` around 30 and
  the other at 5.66, so this is not only load. The test passed 5/5 in isolation
  (`--exact`), passed twice when its whole test binary ran alone (41/41), and
  `RUSTFLAGS='-D warnings' cargo test --all-targets` passed with 200 result
  blocks and 0 failed. This branch changes no `src/` or `tests/` file, so the
  flake is in a parallel-run timing assertion this Issue does not touch; it is
  recorded here rather than hidden.

| arm | run | start load1 | end load1 | wall |
| --- | ---: | ---: | ---: | ---: |
| before (3 duplicate cargo test runs) | 1 | 6.65 | 6.33 | 27.049 s |
| before | 2 | 6.33 | 5.77 | 27.030 s |
| before | 3 | 5.77 | 6.17 | 27.035 s |
| after (current checker on a saved log) | 1 | 6.33 | 6.33 | 0.032 s |
| after | 2 | 5.77 | 5.77 | 0.032 s |
| after | 3 | 6.17 | 6.17 | 0.032 s |

Median: `27.035 s` before, `0.032 s` after, from one script and one accepted
set. This is the **local interval delta** — the removed three cargo test
invocations versus the log check — not a full `scripts/ci.sh` or GitHub
wall-clock comparison. GitHub's saving is stated separately below and is not yet
measured. Raw samples and the extracted checker are under the gitignored
`target/perf-measure/`.

### Test coverage is unchanged

The all-targets section of each `before` run has the same 171 result blocks as the
direct `after` run, compared per target on `(result, passed, failed, ignored,
measured, filtered out)`; only the durations differ. In every `before` run the
three appended re-runs duplicate a result that the all-targets pass already
contained, with the same counts:

| target | all-targets result | appended re-run result |
| --- | --- | --- |
| `corpus_regression` | `ok. 8 passed; 0 failed; 0 ignored` | `ok. 8 passed; 0 failed; 0 ignored` |
| `generality_guardrails` | `ok. 10 passed; 0 failed; 0 ignored` | `ok. 10 passed; 0 failed; 0 ignored` |
| `conformance` | `ok. 18 passed; 0 failed; 1 ignored` | `ok. 18 passed; 0 failed; 1 ignored` |

So the removed lines added no test execution, and the log check keeps the same
guarantee at no cost. No test, assertion, `#[ignore]`, or lint level changed.

### The log check fails closed

Every block cargo starts closes the previous one, whatever the source's
directory: a `Running ` line at any indentation (any source path) or a
`Doc-tests ` line. On the real log this yields the same 171 boundaries as
before. Some lib-test blocks interleave child-process output, so 5 of the 171
blocks carry more than one `test result:` line (for example `unittests
src/lib.rs` has 14). The checker therefore pairs the block's `running N tests`
line with the block's **last** `test result:` line and requires
`passed + failed + ignored + measured + filtered out == N` with `failed == 0`; a
missing `running N tests` line, a missing result, a non-`ok` result, or a count
that does not add up to N fails.

A target is identified by its exact source path and by the executable cargo
prints. The match is `^\s*Running tests/<target>\.rs \((.+)\)\s*$`, a full-line
match with the literal ` (` that follows the source; the parenthesized path is
taken greedily to the line's last `)`, so a parent directory whose name contains
parentheses is read whole. The executable's basename with a trailing `-<hash>`
removed must equal the target name. A prefix match would also accept a different
target whose source starts with the required name, and a source-only match would
accept a block whose binary is another target. The extracted checker was run
against the real log and against mutations:

| input | exit | message |
| --- | ---: | --- |
| real all-targets log | 0 | `all-targets log ran and passed: corpus_regression, generality_guardrails, conformance` |
| `conformance` `Running` line removed | 1 | `conformance: no Running tests/conformance.rs line in the --all-targets log` |
| `conformance` result changed to `FAILED. ... 2 failed` | 1 | `conformance: declared 19 tests, summary ... 2 failed ... (total 21)` |
| only `conformance`'s own result line deleted (its next block is `corpus_regression`) | 1 | `conformance: no test result line before the next target` |
| `conformance` last in the log and its result deleted (no following `Running`) | 1 | `conformance: no test result line before the next target` |
| a decoy `ok. 1 passed` inserted inside `conformance`'s block **and** its own result deleted | 1 | `conformance: declared 19 tests, summary test result: ok. 1 passed; ... (total 1)` |
| `conformance`'s block replaced by `Running tests/conformance.rs-smoke.rs (.../deps/conformance_smoke-deadbeef00)` | 1 | `conformance: no Running tests/conformance.rs line in the --all-targets log` |
| same source `tests/conformance.rs`, executable changed to `.../deps/conformance_smoke-deadbeef00` | 1 | `conformance: Running line names executable conformance_smoke-deadbeef00` |
| `conformance`'s own result deleted, next block is `Running checks/smoke.rs (...)` reporting `19 passed` | 1 | `conformance: no test result line before the next target` |
| `conformance`'s own result deleted, next block is `Doc-tests commandagent` reporting `19 passed` | 1 | `conformance: no test result line before the next target` |
| valid log whose `conformance` executable sits under a directory named `(parent) dir` | 0 | `all-targets log ran and passed: corpus_regression, generality_guardrails, conformance` |

The fourth row was the first miss: the earlier revision read the first
`test result:` anywhere after the `Running` line, so deleting only
`conformance`'s result made it read `corpus_regression`'s result and report
success. The sixth row was the second (`31dd309d`): bounding the search to the
block was not enough when the block already held another successful result, so
`31dd309d` still passed this input (exit 0) and the count pairing above is what
now rejects it. The seventh and eighth rows were the third (`c4590df6`): a
prefix-only source match accepted `tests/conformance.rs-smoke.rs`, and neither a
source check nor a binary check alone caught a same-source line naming another
binary; both exited 0 on `c4590df6` and exit 1 now. The ninth and tenth rows were
the fourth (`ddadea7a`): boundaries limited to `unittests`/`tests/`/`benches/`
left the block open past a `checks/smoke.rs` or a `Doc-tests` block, so a
matching `19 passed` there was borrowed and the deleted result still reported
success (exit 0); both exit 1 now. The eleventh row was also `ddadea7a`: the
executable was captured with `([^()]+)`, so a parent directory containing
parentheses made a valid log fail (exit 1); it passes now.

**Limit.** The check is a consistency check on the log text, not a proof of the
test outcome. A log that forges the required block's source, executable, and a
matching `ok` summary would pass (verified: exit 0), so a *crafted* log is not
distinguishable from a real one. That is acceptable as a coverage guard because
the actual verdict is cargo's exit code: `scripts/ci.sh` runs
`cargo test --all-targets` under `set -o pipefail`, so a real test failure exits
non-zero and aborts the script before this checker runs (verified: a failing
command in the same `cargo ... | tee` pipeline exits 1). The checker's job is
only to catch a target that silently stopped running, and it fails closed for
that.

### Honest-failure equivalence

A temporary
`mod __issue1207_unused_probe { fn probe_gate() { let issue1207_unused = 1; } }`
was added to `src/lib.rs` (formatted, so `cargo fmt --check` still passed) and
then reverted byte-for-byte (sha256 `9256a368...`). With `-D warnings` unchanged,
each gate still fails with `error: unused variable: issue1207_unused`:

| command | exit |
| --- | ---: |
| `RUSTFLAGS='-D warnings' cargo clippy --all-targets -- -D warnings` | 101 |
| `RUSTFLAGS='-D warnings' cargo test --all-targets` | 101 |
| `bash scripts/ci.sh` | 101 |

### GitHub runner minutes

Baseline read with `gh run view --json jobs` and taken as `completedAt` minus
`startedAt`. Comparison run: `c411dbea`, attempt 1 of both workflows, on a
`develop` push (`CI` run `46903618578`, `acceptance` run `46903618311`):

| workflow | job | started | completed | wall |
| --- | --- | --- | --- | ---: |
| CI | CommandAgent Test and Guardrails | 14:31:42 | 14:46:46 | 904 s |
| acceptance | acceptance | 14:31:42 | 14:50:49 | 1147 s |

Inside the acceptance job, `Repository acceptance suite` (the duplicate
`bash scripts/ci.sh`) ran 14:32:21 to 14:50:39, or **1098 s** of the 1147 s job;
`scrub changed files` is the only remaining work.

These values differ from the figures quoted in the Issue body
(`guardrails 20m52s`, `acceptance 15m24s`). That summary was not this run: the
numbers above are the attempt-1 job clocks for `c411dbea`, and they are what this
Issue's before/after comparison uses.

`e418ce21` is the **immediately following** merge on the first-parent line, not
an older commit: the first-parent order is `898bce4a` → `c411dbea` →
`e418ce21`, and `e418ce21^1` is `c411dbea`. Its runs were read only to check that
the pattern holds and are not the baseline: on `e418ce21`, `CI` run
`46904155398` took 926 s and `acceptance` run `46904155629` took 1142 s, with
`Repository acceptance suite` 14:34:58 to 14:53:17 (1099 s). That the acceptance
job is the same size on the next commit supports the ~18-minute baseline.

The after numbers are **not measured yet**. The GitHub CI and acceptance times
for this branch, and the test total from `ci.yml`'s log, are to be recorded once
the branch's PR CI finishes. Dropping the duplicate `bash scripts/ci.sh` removes
the acceptance job's whole Rust build/test time (the 1098 s suite step) and the
re-run removal removes the local interval delta measured above; the remaining
acceptance job will be only `scrub changed files`.

## sccache Compilation Cache for Issue Worktrees (Issue #1205)

`sccache` is an opt-in local compilation cache for the parallel harness. A raw
shared `target-dir` is forbidden because cargo uses equal unit hashes and can
reuse another checkout's binary, but `sccache` keys each cached object/rlib on
the exact compiler inputs (source, flags, rustc version, crate graph), so a
cache shared across isolated worktrees cannot return another checkout's binary.
It only avoids recompilation: every worktree keeps its own `target-dir`, and the
cache lives separately under `/Volumes/SSD_NX/tmp/sccache` with a
`SCCACHE_CACHE_SIZE` cap.

The configuration contract, including the single definition of the opt-in and
wrapper-free-generation conditions, is in `docs/dev/team-operations.md`
section 3, "Machine resources -> optional `sccache` cache". This note does not
restate those conditions. In short: the shared
`/Volumes/SSD_NX/tmp/heavy-lock/cargo-config.toml` template stays
wrapper-free; the user's `install-worktree-config` adds
`rustc-wrapper = "sccache"` to each worktree at creation only when it can
work; `SCCACHE_DIR`/`SCCACHE_CACHE_SIZE` stay in the template's `[env]` table;
`incremental = false` keeps builds cacheable; and `cargo-zigbuild` reads the
same `[build]` wrapper.

`scripts/check-issue-worktree.sh` reports the wrapper on stderr
(`rustc-wrapper: <name> (found|not found)` or `rustc-wrapper: not configured`)
and never fails when it is absent. A relative wrapper path is resolved from the
worktree root, as Cargo resolves config-relative paths.
`tests/test_check_issue_worktree.py` covers the absent, found, missing-binary,
broken-config, broken-python, and worktree-root-relative cases (7 tests before
this Issue, 15 after).

### Measurement status: measured (Issue #1227)

`#1205`'s comparison was deferred because installing `sccache` was a maintainer
action. `sccache 0.20.1` is now installed and this worktree was created with
`rustc-wrapper = "sccache"`, so the warm-cache arm could be measured. The
"Measurement procedure" below was followed; the values and the commands that
produced them are recorded here, and no value is estimated. Three repetitions met
the condition, so a three-repetition median is recorded; the spread between them
is large and is reported as observed, not smoothed.

#### Environment

- Same machine for every run: arm64 macOS, 28 CPUs; `rustc 1.94.0`,
  `cargo 1.94.0`, `sccache 0.20.1`, `cargo-zigbuild 0.23.4`, `zig 0.17.0`.
- Commit pinned for the warm-up and both arms: `5a0010bc` (this Issue's branch
  point). Every worktree was `git worktree add --detach <base>`; every build used
  its own new target dir under a new repetition dir; the worktree config
  (`jobs = 8`, `incremental = false`, `rustflags = ["-D","warnings"]`) comes from
  the shared template.
- Build measured: `cargo test --all-targets --no-run` — 168 crates compiled and
  93 test executables linked. The outer wall (the whole `cargo` invocation, timed
  around it) and cargo's own `Finished ... in Xs` line are reported separately;
  they differ by under a second, so only the outer wall is tabled below.

#### How the wrapper was selected

The wrapper was chosen by the environment variable `RUSTC_WRAPPER`, not by the
worktree's `.cargo/config.toml`: Arm B sets `RUSTC_WRAPPER=sccache` and Arm A
sets `RUSTC_WRAPPER=` (empty). An empty `RUSTC_WRAPPER` was measured to override a
config-level `rustc-wrapper`, so Arm A is wrapper-free even if the worktree config
carries the wrapper. Arm A really sent sccache nothing: the `--show-stats` counter
is identical at the end of Arm B and at the end of Arm A in every valid
repetition.

#### Isolation (as the procedure requires)

- The measurement server was private: `SCCACHE_SERVER_PORT=4310` (not the default
  4226) and a fresh empty `SCCACHE_DIR` per repetition, started with
  `SCCACHE_CACHE_SIZE=20G`; the size is also passed to each build so a lazily
  restarted server keeps the cap. `--show-stats` confirmed `Cache location` was
  that dir and `Max cache size` was `20 GiB` in every snapshot of every valid
  repetition. Port-scoped `--stop-server` was measured to leave a server on
  another port running, so no measurement stopped the shared server.
- **A cap mismatch is a real failure mode.** Passing `SCCACHE_CACHE_SIZE` only to
  the server process is not enough: if cargo lazily restarts the server it comes
  up with sccache's 10 GiB default for that directory. This happened in
  campaign-03 a01 and campaign-04 a01, whose `--show-stats` read `20 GiB` right
  after the start but `10 GiB` before the measured build; both are recorded
  invalid below. Every repetition from campaign-06 on passes the size to the build
  and re-checks the cap after every build.
- The shared server on 4226 was not used for any measurement. Observed while this
  work ran: the server under `/Volumes/SSD_NX/tmp/sccache` was stopped and that
  directory absent, so a bare `sccache --show-stats` reported the default
  `~/Library/Caches/Mozilla.sccache` (10 GiB). This was recorded, not changed:
  restarting it is the maintainer's action, and `[env]`-driven startup brings it
  back at the configured location on the next wrapped build.
- Each repetition's builds ran under `/Volumes/SSD_NX/tmp/heavy-lock/with-heavy-lock`.
  Only measurement worktrees, then cache/target dirs, were removed at the end
  (`git worktree remove` first); the record dirs are kept.

#### Load and invalidation

Each repetition starts only when the 5-minute load (`sysctl -n vm.loadavg`,
field 2) is below 14 and no other heavy cargo/nextest/zigbuild is running. The load
is sampled every 5 s through each build; **a repetition in which a sample exceeds
14 during the run is invalid**, as is one overlapping another heavy cargo, or one
whose build is stopped by the machine's 12288 MB heavy-lock memory cap (exit 137).

| repetition | outcome | reason |
| --- | --- | --- |
| campaign-03 a01 | invalid | sampled load5 14.26 during the warm-up; also a 10 GiB cap, not 20 GiB |
| campaign-03 a02 | invalid | sampled load5 16.15 during the warm-up |
| campaign-04 a01 | invalid | another worktree's cargo ran through the builds (`other_cargo = 1`); also a 10 GiB cap |
| campaign-04 a02 | **valid** | peak load5 12.18 (Arm A; Arm B peaked 12.17, warm-up 9.78); no other cargo; 20 GiB cap |
| campaign-05 a01 | invalid | another worktree's cargo ran through the builds (`other_cargo = 1`) |
| campaign-05 a02 | invalid | build stopped by the memory cap: 12403 MB > 12288 MB, exit 137 |
| campaign-06 a01 | **valid** | peak load5 13.72 (warm-up; Arm B 13.27, Arm A 12.57); no other cargo; 20 GiB cap |
| campaign-06 a02 | invalid | sampled load5 17.32 during the builds |
| campaign-07 a01 | invalid | sampled load5 14.94 during the warm-up |
| campaign-07 a02 | invalid | build stopped by the memory cap: 12657 MB > 12288 MB, exit 137 |
| campaign-08 a01 | **valid** | peak load5 13.44 (warm-up; Arm B 13.18, Arm A 12.70); no other cargo; 20 GiB cap |
| campaign-09 a01 | invalid | sampled load5 14.26 during Arm A |
| campaign-09 a02 | invalid | sampled load5 15.55 during the warm-up |

(Both `campaign-09` attempts reversed the arm order to Arm A then Arm B, and both
were invalidated on load; see the note under the results.) The machine carried
other worktrees' cargo/nextest and a `Virtualization.framework` VM throughout, so
windows stayed narrow. Setup faults
(a stats-parse bug, an unbounded retry, an `own-pid` and a cap-check parse
mismatch) are recorded in the measurement record as "not counted" with their cause
and were corrected before the valid repetitions; no gate was weakened.

#### Result: three valid repetitions

Each valid repetition compiles the full tree with the wrapper against a warm cache
(Arm B), then with `RUSTC_WRAPPER=` against a new empty target dir (Arm A). The
outer wall is the whole `cargo` invocation.

| repetition | warm-up | Arm B: wrapper, warm cache | Arm A: `RUSTC_WRAPPER=` | B − A |
| --- | ---: | ---: | ---: | ---: |
| campaign-04 a02 | 56.0 s | 56.8 s | 55.5 s | +1.3 s |
| campaign-06 a01 | 56.3 s | 55.6 s | 64.4 s | −8.8 s |
| campaign-08 a01 | 57.0 s | 52.1 s | 67.5 s | −15.4 s |
| **median of 3** | 56.3 s | **55.6 s** | **64.4 s** | **−8.8 s** |

Cargo's own `Finished` times agree to within a second (medians 55.3 s vs 64.0 s,
B − A = −8.7 s). The interval `--show-stats` hit rate is the same in all three
repetitions: 174 hits, 13 misses, so **174 / (174 + 13) = 93.05 %** decided
compiles. The `46.52 %` line in `--show-stats` is the cumulative rate *including
the warm-up's* 187 misses and is not the interval rate.

**Read the spread, not just the median.** The three B − A values are −15.4 s,
−8.8 s and +1.3 s: two repetitions have Arm B far ahead and one has it slightly
behind. The order was the same in all three valid repetitions: warm-up, then Arm B,
then Arm A. Observed results in that order: warm-up 56.0–57.0 s in all three; Arm B
52.1–56.8 s; Arm A 55.5–67.5 s. Arm A (the third build) was slower than Arm B in
two of the three repetitions, and Arm B was slower in campaign-04. Both attempts to
run the reversed order (Arm A second, Arm B third) in `campaign-09` (a01 and a02)
were invalidated on load, so the study has **no valid reversed-order repetition**.
The order effect and the wrapper's independent effect are therefore both
**undetermined**, and this note attributes the spread to neither. The median above
is a median of the three observed repetitions, not a claimed cause.

#### What the cache did in the valid interval

The 174 hits split by language as Rust 150, C/C++ 13, and Assembler 11; they are a
mix of Rust crates and their C/assembly objects (for example `...-aes_nohw.o`), so
the count is not a crate count and no dependency-vs-workspace crate split is
claimed from these counters. The 13 misses are `commandagent` (the workspace crate)
once plus 12 registry crates (`reqwest`, `serde`, `serde_core`, `serde_json`,
`serde_spanned`, `serde_urlencoded`, `thiserror`, `toml`, `toml_datetime`,
`toml_edit`, `uuid`, `yaml_serde`). Per repetition (each from that repetition's
server log, after the warm-up boundary):

| repetition | `commandagent` compile | 12 registry misses |
| --- | ---: | ---: |
| campaign-04 a02 | 26.218 s | 0.034–0.919 s |
| campaign-06 a01 | 23.441 s | 0.031–0.904 s |
| campaign-08 a01 | 23.473 s | 0.033–0.919 s |

Across the three valid intervals the `commandagent` compile is 23.441–26.218 s and
the registry misses are 0.031–0.919 s. sccache's interval `Non-cacheable calls`
deltas are `crate-type` +93, `crate-type (bin)` +27, `crate-type (proc-macro)` +7
— the linking and code-generation work the cache does not touch (93 test
executables are linked).

This note does not convert those per-compile times into a "seconds saved" figure:
the directly measured change is the B − A wall difference, and the per-compile
times are reported as observed.

#### `cargo-zigbuild clippy` and the host clippy gate under the wrapper (criterion 2)

Acceptance criterion 2 (the wrapper must not break the cross-check or a gate) was
measured on this real crate in a throwaway worktree with a private server. The
wrapper was set by `RUSTC_WRAPPER`, not by `.cargo/config.toml`. The host gate
command was first run with `--target-dir` placed after `--` (a mistake in my
invocation, not in the wrapper): that exited 101 with `error: Unrecognized option:
'target-dir'`. Re-run with the argument in the right place, it passed:

| command | wrapper | exit | note |
| --- | --- | ---: | --- |
| `cargo-zigbuild clippy --all-targets --target x86_64-unknown-linux-gnu` | none | 0 | 49.6 s |
| same | `RUSTC_WRAPPER=sccache` | 0 | 56.2 s; `--show-stats` counted 198 compilations, no wrapper conflict |
| `RUSTFLAGS='-D warnings' cargo clippy --all-targets --target-dir <new> -- -D warnings` | `RUSTC_WRAPPER=sccache` | 0 | 42.1 s; `--show-stats` counted 188 compilations |
| (first attempt) same, `--target-dir` after `--` | `RUSTC_WRAPPER=sccache` | 101 | `error: Unrecognized option: 'target-dir'` — invocation order, fixed above |
| host gate with an injected unused variable | `RUSTC_WRAPPER=sccache` | 101 | `error: unused variable: issue1227_unused` at `src/lib.rs:2349:41` |

The limit of this check: on the **Linux target** the wrapper only ran the clippy
command to success; there is no Linux-target negative probe and no side-by-side
"same diagnostic without the wrapper" run, so nothing is claimed about the
Linux-target gate's diagnostics beyond "the command exits 0". The fail-closed
result (exit 101 on an injected warning) was measured on the **host** clippy gate
under the wrapper. The injected line was reverted and `git status --porcelain
src/lib.rs` was empty afterwards. No gate, `RUSTFLAGS`, `[lints.*]` level, test
count or assertion was changed, so the opt-in procedure stands as written.

#### Reading the result

The opt-in procedure is **safe under what was actually exercised**: the Linux cross
`cargo-zigbuild clippy` check and the host Clippy gate both ran under the wrapper
and passed, and the host gate failed closed on an injected warning (see the table
above). No other gate was run under the wrapper.

The three-repetition median is **−8.8 s** (Arm B 55.6 s vs Arm A 64.4 s, 93.05 %
interval hit rate), but the per-repetition differences range from −15.4 s to
+1.3 s and all three valid repetitions used one fixed order, so neither the order
effect nor the wrapper's independent effect is established; the median is reported
as observed, not as a cause.

For the workspace crate, the conclusion is limited to **unnormalized** runs:
`SCCACHE_BASEDIRS` was unset (`Base directories (none)`) in every repetition, and
under that setting the cache did not serve the workspace crate `commandagent`
(23.4–26.2 s, a miss in all three). Whether it would under normalization is not
measured here. Two follow-ups, neither done in this Issue:

- setting `SCCACHE_BASEDIRS` to the checkout roots is the procedure's
  normalization step; whether it lets the workspace crate be reused across
  worktrees is **not measured here** and needs its own measurement;
- the 93 test executables are linked every build and the cache does not touch
  them; reducing that count is #1204's / #1206's subject, not sccache's.

### Measurement procedure (run after opt-in)

This is a checklist of requirements, not an end-to-end script; run them
yourself and keep the logs. Notation: `$WT`, `$CACHE`, `$TARGET`, and `$REC`
are one repetition's new worktree, empty cache path, uncreated target dir, and
new record dir; `$WARM` and `$MEASURED` are the two worktree roots, and
`$WARM_TARGET` is a second new target dir for the warm-up.

- **Run in a subshell with a clean environment.** Wrap the whole measurement in
  a subshell and unset inherited selectors first.
  ```bash
  unset SCCACHE_SERVER_UDS SCCACHE_BASEDIRS
  ```
- **Use a measurement-only endpoint.** Pick a free port that is not the default
  `4226` (or a measurement-only socket), and give the same endpoint to the
  server, the wrapper, and `--show-stats`. `SCCACHE_DIR` is the on-disk store
  and does not select the server.
  ```bash
  export SCCACHE_SERVER_PORT=4301
  ```
- **Use fresh paths and verify they are new.** Each repetition and campaign
  gets a new worktree (`git worktree add` fails if the path exists), an empty
  cache path, uncreated target dirs, and a new record dir.
  ```bash
  test ! -e "$CACHE" && test ! -e "$WARM_TARGET" && test ! -e "$TARGET" && test ! -e "$REC"
  ```
  ```bash
  git worktree add --detach "$WT" "$BASE"
  ```
- **Compare on equal terms.** Pin the warm-up and both arms to the same commit.
  Warm-up and the measured run use the same command
  (`cargo test --all-targets --no-run`) and the same settings, each against a
  different new target dir; do not share a target dir between them. Require
  three valid repetitions per arm, and record the median of both the
  slot-inclusive outer wall and the cargo build time.
- **Start and stop only your measurement server.** Create a new record dir and
  an empty cache dir, pass the SSD cache path and size explicitly, and confirm
  that the running server uses them.
  ```bash
  mkdir -p "$REC" "$CACHE"
  SCCACHE_DIR="$CACHE" SCCACHE_CACHE_SIZE=20G \
    SCCACHE_LOG=debug SCCACHE_ERROR_LOG="$REC/server.log" \
    sccache --start-server
  ```
  ```bash
  sccache --show-stats   # Cache location must be $CACHE; Max cache size must be 20G
  ```
  If `Cache location` is not `$CACHE` or `Max cache size` is not the requested
  cap, mark the repetition invalid and do not adopt its time or statistics.
- **Warm up first, then set the boundary.** The warm-up fills the cache on its
  own worktree with its own new target dir; its misses are not part of the
  measured interval. After it succeeds, record the server-log byte offset and
  take the "before" stats.
  ```bash
  RUSTC_WRAPPER=sccache with-cargo-slot cargo test --all-targets --no-run --target-dir "$WARM_TARGET"
  ```
  ```bash
  wc -c < "$REC/server.log" > "$REC/server-log-offset.txt"
  ```
  ```bash
  sccache --show-stats > "$REC/stats-before.txt"
  ```
- **Measure on the new worktree with the wrapper, keeping the timings apart.**
  ```bash
  RUSTC_WRAPPER=sccache with-cargo-slot cargo test --all-targets --no-run --target-dir "$TARGET"
  ```
  ```bash
  date +%s > "$REC/wall-end.txt"
  ```
  Compare it with a `wall-start.txt` taken before the build; that outer wall
  includes `with-cargo-slot` wait, while the cargo `Finished ... in Xs` line in
  the build log is the build time without it.
- **Arm A: no cache, explicit empty wrapper.** Set `RUSTC_WRAPPER=` explicitly
  so a wrapper in the worktree config cannot take effect.
  ```bash
  RUSTC_WRAPPER= with-cargo-slot cargo test --all-targets --no-run --target-dir "$TARGET"
  ```
- **Save per-rep statistics and take the median per arm.**
  ```bash
  sccache --show-stats > "$REC/stats-after.txt"
  ```
  The measured hit/miss is the difference between `stats-after.txt` and
  `stats-before.txt`; for per-crate detail, count the `server.log` records after
  `server-log-offset.txt` (verify the fields against the installed sccache
  version). Record the median of the per-rep walls per arm.
- **Invalidate a failed repetition.** If the server start, worktree creation,
  warm-up, or measured run fails, mark the repetition invalid, keep the logs,
  and do not adopt its time or statistics.
  ```bash
  printf 'rep %s invalid\n' "$REP" >> "$REC/invalid.txt"
  ```
- **Normalization is off by default.** With `SCCACHE_BASEDIRS` unset, record the
  absolute-path miss as observed. To test normalization, list each worktree's
  absolute root joined with `:`.
  ```bash
  export SCCACHE_BASEDIRS="$WARM:$MEASURED"
  ```
- **`CARGO_INCREMENTAL`.** `sccache` does not cache incrementally compiled
  crates, and an explicit `CARGO_INCREMENTAL=1` can make the current wrapper
  fail. Keep `incremental = false` or `CARGO_INCREMENTAL=0` for every measured
  build.

To confirm the wrapper also works for the Linux cross-check, run
`cargo-zigbuild clippy --all-targets --target x86_64-unknown-linux-gnu` once and
check that `sccache --show-stats` counts the new compilations (no wrapper
conflict). This was done for Issue #1227 and is recorded above under
"`cargo-zigbuild clippy` and the host clippy gate under the wrapper".

### Gates unchanged (honest-failure probe)

A temporary probe added `pub fn issue1205_unused_probe() { let
issue1205_unused = 1; }` to `src/lib.rs` and was removed before the commit.
`cargo fmt --all -- --check` still passed with the probe in place, and each gate
failed on the injected variable:

| command | exit | reason |
| --- | ---: | --- |
| `RUSTFLAGS='-D warnings' cargo clippy --all-targets -- -D warnings` | 101 | `error: unused variable: issue1205_unused` at `src/lib.rs:13:9` |
| `RUSTFLAGS='-D warnings' cargo test --all-targets` | 101 | same compile error |
| `bash scripts/ci.sh` | 101 | failed at the clippy step, after `cargo fmt` passed |

`src/lib.rs` was restored byte-for-byte: its SHA-256 is
`b34c91ec92005c2adb0e0d8907177c535f5c946c56353a5657363f3dc23cee42`, identical
before and after the probe, and `git status --porcelain src/lib.rs` is empty.
No gate, `RUSTFLAGS`, `[lints.*]` level, test count, or assertion was changed or
removed. The plain `cargo build` / `cargo test` path without `sccache` stays
zero-config; only this note and the informational wrapper report mention it.

## Integration Test Consolidation into Domain Binaries (Issue #1204)

Every top-level `tests/*.rs` file is its own link invocation. This change groups
86 files that carry no per-file process state into five domain binaries under
`tests/<group>/main.rs` (`mod <file>;`), so the same test cases link in five
executables instead of 86. Every moved file is a `git mv` pure rename: the only
content change is one more `../` on `include_str!`/`include_bytes!` paths whose
target stayed put relative to the repository root (100% similarity on the rest,
87-99% on those include-only files).

### What moved

| group | files |
| --- | ---: |
| `tests/bash_guard` | 25 |
| `tests/cli_surface` | 23 |
| `tests/planner_intents` | 20 |
| `tests/providers` | 8 |
| `tests/artifact_flow` | 10 |
| **consolidated total** | **86** |

Top-level `tests/*.rs` is 84 at this head (169 at the `da2a8a29` base; develop
`d2d536fe` adds `tests/stage_wall_clock.rs`), so the integration test binaries
excluding the feature-gated `gui_server` are 88 at this head versus 168 at the
base (top-level targets plus the five group `main.rs` targets).

The 84 retained top-level files are the CI/docs-referenced targets, every file named in
`tests/test_isolation_guardrails.rs` `LIMITS`, the two golden recorders a corpus
manifest names, `tests/budget_exhaustion_observation.rs` (a `src/` test includes
its source by path), nine files with process-wide state outside the guardrail's
R1-R4 rules (`os_sandbox::install`, `extension_profiles::register`/
`extension_descriptors`, and the `install_scope(Some(...))` run-scope registry;
`tests/issue117_extension_profiles.rs`, `tests/openrouter_reasoning_replay.rs`,
and `tests/issue504_gui_redaction.rs` stay standalone for that reason),
and the files a pure rename could not absorb. The last group is files that read
their own source by repository-relative path (including the `issue673` token
inventory that scans them, and the files it names), self-spawned `#[ignore]`
children that select themselves by bare `--exact` name, and `adjudication_compat`
with its crate-root-only `#![recursion_limit]`. Merging those unchanged would
break a path or name or silently run zero children, so they stay standalone;
isolation is strengthened, not weakened.

### Zero test loss

Measured on the same machine (macOS) on `da2a8a29` (before) and the pre-develop
consolidation tip `a5c7e39c` (after):

| measure | before `da2a8a29` | after `a5c7e39c` |
| --- | ---: | ---: |
| tests listed by `cargo test --all-targets -- --list` | 7,843 | 7,843 |
| ignored tests (`--list --ignored`) | 68 | 68 |
| `gui_server` tests (`--features gui --test gui_server -- --list`) | 87 | 87 |
| unique leaf test names (binary/module prefix stripped) | 7,763 | 7,763 |
| `#[test]` per moved file (86 files) | unchanged | unchanged |
| assert lines across the 86 moved files | 2,292 | 2,292 |

The leaf-name set is byte-identical before and after; every moved file is a
`git mv` rename whose `#[test]` count and assert-line count are unchanged.

At the current head (develop `d2d536fe` merged, the process-wide-state files kept
standalone): 84 top-level `tests/*.rs`, 88 gui-excluded integration
binaries, 7,873 test names, 68 ignored, 2,009 `#[test]`, and 8,860 assert lines —
identical to `d2d536fe`.

### Measured before/after (`with-cargo-slot`)

Measured on the same machine through the machine's `with-cargo-slot` runner
(under the heavy-lock cargo slots), with `jobs = 8`, `incremental = false`, and
`rustflags = ["-D", "warnings"]`. Before is `da2a8a29`; after is `a5c7e39c`, the
pre-develop consolidation tip (89 consolidated files, 84 gui-excluded binaries).
The structural counts earlier in this section are current-head values; only this
timing table is the `da2a8a29` ↔ `a5c7e39c` measurement. Each repetition used a fresh, dedicated target directory
under this worktree's `target/` (one per clean run, so "clean" means no
artifacts at all, dependencies included), created with `git archive` for the
before tree. The load gate (`verify.lock` absent and load15 < 20) ran before
every sub-run. Three repetitions per tree; the table gives medians. The only
non-zero slot wait was before/repetition 2 (181 s), and it is subtracted from
that repetition's reported clean time.

| measure (median of 3) | before `da2a8a29` | after `a5c7e39c` |
| --- | ---: | ---: |
| integration test executables (`--all-targets`, no gui) | 168 | 84 |
| clean `cargo test --all-targets --no-run` | 63 s | 58 s |
| incremental `--no-run` | 1 s | 1 s |
| full `cargo test --all-targets` execution | 826 s | 685 s |
| target directory size | 5,979 MB | 4,469 MB |

Per-repetition wall clocks (clean / incremental / execution, seconds):

| tree | r1 | r2 | r3 |
| --- | --- | --- | --- |
| before | 63 / 1 / 930 | 61 (242 wall) / 1 / 817 | 65 / 2 / 826 |
| after | 60 / 2 / 676 | 56 / 1 / 685 | 58 / 1 / 709 |

Including the feature-gated `gui_server` target, the executable count was
169 → 85 in that measurement. The clean time is dominated by compiling the ~165 dependency crates
plus the library, which is why halving the test binaries moves it by only ~8%;
the execution time and the per-checkout target size drop by ~17% and ~25%.

### Gate probe

A temporary, uncommitted probe added `let issue1204_unused = 1;` as the first
statement of `pub fn run` in `src/lib.rs`. With the probe in place,
`cargo fmt --all -- --check` still passed, and each of
`RUSTFLAGS='-D warnings' cargo clippy --all-targets -- -D warnings`,
`RUSTFLAGS='-D warnings' cargo test --all-targets`, and `bash scripts/ci.sh`
exited 101 with `error: unused variable: issue1204_unused`. `src/lib.rs` was
restored byte-for-byte (SHA-256
`b34c91ec92005c2adb0e0d8907177c535f5c946c56353a5657363f3dc23cee42`, identical
before and after) and `git status --porcelain src/lib.rs` is empty. No probe
change was committed.

## Build and Test Memory Headroom (Issue #1294, measured 2026-12-11/12)

### Scope and method

This study measures the build stage and the test stage of the
`test-all-targets` verify gate separately, on a pinned head, and records the
headroom against the maintainers' 12,288 MB process-tree RSS limit. The limit,
every gate, every test and every assertion are unchanged.

- Pinned heads: baseline `b9b52b50` (one reference repetition), M1 `9f723e49`
  (3 repetitions), M2 `e2e3ccb8` (3 repetitions).
- Method: a disposable clone checked out at the pinned head. One parent-side
  sampler polls the measured command's whole process tree every 0.5 s and sums
  resident set size. The measured command runs under the heavy-lock wrapper
  (process-tree cap 12,288 MB, never raised or bypassed).
- Settings: `build.jobs = 8` (default), incremental off, `-D warnings`, no
  compiler wrapper. Host: 28 cores.
- Cache state: every row in the matrix tables is `cold`, meaning the target
  directory was removed before the step.
- Build step: `cargo nextest run --all-targets --no-run`.
- Test step: `cargo nextest run --all-targets --profile ci --no-fail-fast`
  with the default test threads.
- Repetitions: 3 for M1 and M2 unless a row says otherwise. The additional
  arms are one repetition each and are marked as such.
- Each row's peak is the maximum summed RSS of the sampled tree in MB; `t` is
  the seconds from the start of the step, `n` the process count at the peak,
  and load is the 1/5/15-minute load average at the start of the step. A row
  whose start load5 is 14 or higher is invalid for timing and stays in the
  table marked `invalid`.
- Reference run: baseline `b9b52b50`, one repetition, 1-minute load about 22
  during the run: build 75.2 s / 8,837 MB (rustc 4,388 MB plus linker
  processes); test 189 s / 10,230 MB at t about 75 s, 216 processes, mostly
  `node` / `next build`.

### Results

#### M1 (head `9f723e49`, cold, 3 repetitions)

Command: `cargo nextest run --all-targets --no-run` (build) and
`cargo nextest run --all-targets --profile ci --no-fail-fast` (test), default
test threads, `build.jobs = 8`.

| step | wall s | peak MB | t s | n | top process at peak (MB) | start load 1/5/15 | valid for timing (start load5 < 14) |
| --- | ---: | ---: | ---: | ---: | --- | --- | --- |
| rep1 build | 66.7 | 6218 | 46.4 | 25 | rustc:commandagent 3977 | 14.97 / 9.76 / 9.02 | yes |
| rep1 test | 268.2 | 9985 | 166.2 | 219 | node 310 | 17.21 / 11.72 / 9.83 | yes |
| rep2 build | 71.5 | 7131 | 47.8 | 22 | rustc:commandagent 3988 | 28.36 / 22.97 / 15.37 | invalid (kept) |
| rep2 test | 197.5 | 9964 | 105.4 | 220 | node 345 | 23.29 / 22.70 / 15.88 | invalid (kept) |
| rep3 build | 70.9 | 6725 | 47.3 | 22 | rustc:commandagent 4112 | 18.62 / 23.73 / 17.93 | invalid (kept) |
| rep3 test | 187.3 | 12588 | 74.4 | 274 | node 294 | 14.59 / 21.36 / 17.52 | invalid (kept) |

Worst-case peaks across the repetitions: build 7,131 MB (rep2) and test
12,588 MB (rep3). The test value is the sampler's summed process-tree RSS; it
is the one observation that exceeded the 12,288 MB figure. The sampler's step
summary records that this step kept running to its wall end (187.3 s) after
the peak at t = 74.4 s and exited 0 under `--no-fail-fast`, so the heavy-lock
wrapper did not stop it. M1's nextest `Summary` text was not kept, so "all
tests passed" is not available for M1; the recorded basis is the exit code 0
of that `--no-fail-fast` step. That repetition is invalid for timing and is
kept only as an observed sampler sum.

M1's nextest `Summary` values were not kept from the logs. The step wall times
above include process start-up, and an external load (peak 1-minute load about
30) overlapped M1 rep1.

#### M2 (head `e2e3ccb8`, cold, 3 repetitions)

The command, settings, cache state and repetition count are the same as M1.

| step | wall s | peak MB | t s | n | top process at peak (MB) | start load 1/5/15 | valid for timing (start load5 < 14) |
| --- | ---: | ---: | ---: | ---: | --- | --- | --- |
| rep1 build | 100.7 | 9141 | 66.6 | 26 | rustc:commandagent 4464 | 15.51 / 13.39 / 13.37 | yes |
| rep1 test | 256.4 | 6921 | 43.8 | 24 | rustc:commandagent 3778 | 22.95 / 16.55 / 14.60 | invalid (kept) |
| rep2 build | 94.9 | 8881 | 70.5 | 26 | rustc:commandagent 4400 | 24.04 / 20.19 / 18.85 | invalid (kept) |
| rep2 test | 194.6 | 2246 | 137.1 | 34 | npm 807 | 27.48 / 22.40 / 19.84 | invalid (kept) |
| rep3 build | 77.1 | 6737 | 46.2 | 24 | rustc:commandagent 3302 | 34.28 / 32.12 / 24.68 | invalid (kept) |
| rep3 test | 196.3 | 2988 | 150.5 | 64 | node 197 | 30.69 / 31.54 / 25.12 | invalid (kept) |

Worst-case peaks across the repetitions: build 9,141 MB (rep1) and test
2,988 MB (rep3). M2 rep1 test began with a 58 s recompile of the library crate
(a first-step artifact), so its sampled peak (6,921 MB, rustc) is a compile
peak; the test-execution-only peak of that step was 2,710 MB, the maximum over
the 30-second window after the compile. The M2 nextest `Summary` times were
185.1 / 193.0 / 193.6 s with 8,248 tests each, all passed.

The load5 gate could not be met for M2 reps 2 and 3 because an unrelated
virtual-machine process outside the repository kept the host busy for more than
40 minutes; those repetitions were run anyway, are invalid for timing and are
listed as such. Their memory peaks are still reported as observed worst cases,
but their times are not used as timing verdicts.

#### Additional arms (head `9f723e49`, one repetition each)

| arm | command change | wall s | peak MB | note |
| --- | --- | ---: | ---: | --- |
| T1 alone (pre-built, one run) | one nextest run of the single T1 test (it ran a real `next build`) | 18.8 | 2385 | peak at t=16.0 s, top: node 132 MB |
| T1 x2 concurrently | two concurrent runs of that test | 20.2 | 5672 | peak at t=10.4 s, top: node 143 MB |
| T1 x4 concurrently | four concurrent runs | 26.3 | 10783 | peak at t=15.3 s, top: node 226 MB |
| cold build, jobs 4 | `CARGO_BUILD_JOBS=4` | 85.1 | 6216 | peak at t=66.7 s, top: rustc:commandagent 4498 MB |
| cold build, jobs 2 | `CARGO_BUILD_JOBS=2` | 146.8 | 7088 | peak at t=74.0 s, top: rustc:commandagent 4393 MB |
| test step, threads 8 | `--test-threads 8` (after the jobs-4 build) | 324.7 | 5330 | peak at t=109.9 s, top: npm 857 MB |
| test step, threads 4 | `--test-threads 4` (after the jobs-2 build) | 546.5 | 3697 | peak at t=219.2 s, top: node 373 MB |

`T1` here is
`planner::runner::tests::ultra_plan_flow_tests::moved::ultra_final_acceptance_failure_runs_bounded_repair`
before it was changed to a shim. The build arms are `cold`; each thread arm
ran on the target directory left by the preceding build. Each arm is one
repetition, not three; the build arms and the thread arms were not repeated,
so they are indicative only and their times are reference values, not timing
verdicts. The thread arms ran on `9f723e49` before the shim change and
describe the old peak.

#### Per-test times from the nextest junit inside a full run

Seconds; inflated by whole-suite contention.

| test | M1 rep1 | M2 rep1 / rep2 / rep3 |
| --- | ---: | --- |
| T1 ultra_final_acceptance_failure_runs_bounded_repair | 76.6 | 2.8 / 3.4 / 3.1 |
| T2 final_phase_profile_dependency_repair_runs_in_final_acceptance | 70.2 | 1.8 / 2.1 / 2.0 |
| T3 ultra_final_acceptance_repair_failure_saves_recovery_handoff | 67.9 | 2.0 / 2.4 / 2.3 |
| T4 ultra_plan_final_profile_failure_runs_repair | 67.0 | 1.5 / 1.8 / 1.8 |
| replay each_undocumented_or_still_refused_shape_sends_no_replay | 20.1 | 19.6 / 18.5 / 19.1 |
| real_nextjs_final_acceptance (new) | not present | 25.2 / 26.3 / 27.8 |

Case counts in the junit reports: M1 rep1 8,315; M2 8,316 (one new test). The
sum of the per-test times is 4,044 s for M1 rep1 and 3,808 / 4,018 / 4,038 s
for M2 reps 1/2/3. T1-T4 assertions are 56 before and after (15 / 9 / 27 / 5),
and replay rows are 24 before and after. Single-test runs (alone, median of
three, before -> after): replay 78.3 -> 2.66 s; `protection_coverage_audit`
binary 27.4 -> 13.57 s; `corpus_regression` binary 20.8 -> 3.18 s;
`profile_tool_commit` binary 71.5 -> 7.62 s.

#### CI (job `CommandAgent Test and Guardrails`, Linux, nextest)

The same job before and after the change:

| run | head | Summary | slow (> 30 s) |
| --- | --- | --- | --- |
| 48725570327 (pull_request) | `b9b52b50` | 511.3 s, 8,149 tests | 10: T1, T2, T3, T4, replay, `corpus_regression`, `profile_tool_commit` (`every_entry_refuses...`), 3 `protection_coverage_audit` tests |
| 48806151912 (push to develop) | `7b02ead6` | 502.2 s, 8,174 tests | 3: `streaming read_sse_with_done...` (38.2 s), `memoized_audit_matches_unmemoized...` (34.2 s), `real_nextjs_final_acceptance` (36.6 s) |

The CI total changed by about -9 s (-1.8 %).

### Attribution

- Test stage: the peak is the concurrent `next build` of T1-T4, not one large
  process. Running T1 alone, two at a time and four at a time produced
  2,385 / 5,672 / 10,783 MB, while the top single process stayed at
  132 / 143 / 226 MB (`node`); the aggregate of many `node` / `next` children
  is what reaches the limit. The `structured_budget` test does not appear
  among the top processes at the peak.
- Build stage: the peak is `rustc` (about 4.4 GB, up to 4,464 MB in the M2
  rows) overlapping with linker (`ld`) processes, as the baseline note records
  for its 4,388 MB rustc plus linker peak.

### What changed since (#1258)

The four slow runner tests T1-T4 were replaced by a passing shim, and one real
end-to-end test (`real_nextjs_final_acceptance`) keeps the real install and
build coverage. The test-stage peak moved from 9,964-12,588 MB in M1 to
2,246-2,988 MB in M2. The full-run wall time stayed near 190 s (M2 nextest
`Summary` 185.1 / 193.0 / 193.6 s versus the baseline's 189 s; all three M2
test rows are timing-invalid by the load gate, so these are observed values,
not a timing verdict), and CI moved from 511.3 s to 502.2 s. The T1-T4 junit
times moved from 67-77 s to 1.5-3.4 s.

As an observation, not a measured cause and not a timing verdict: the
full-run wall time appears to follow the total CPU work of all tests rather
than the longest single test. No full-run wall comparison in this study is
timing-valid: the M2 rep1 test step started at load5 16.55 and began with a
58 s recompile, the other M2 test rows are load-invalid too, and M1 rep1
overlapped an external load of about 30. The per-test sum fell by only about
6 % between M1 rep1 and M2 rep1 while the wall stayed near 190 s, but this was
not isolated by a controlled experiment.

### Headroom proposals (ranked)

1. **Keep the four slow runner tests as shims with one real end-to-end test
   (done in #1258).** Measured: test-stage worst 2,988 MB after the change
   versus 12,588 MB before; nextest `Summary` 185.1-193.6 s versus the 189 s
   baseline (observed; the M2 rows are timing-invalid); CI 511.3 -> 502.2 s.
   Non-weakening check: T1-T4 assertions are 56 before and after, replay rows
   are 24 before and after, `real_nextjs_final_acceptance` asserts that the
   install and build pass, and no gate, test or assertion was removed, skipped
   or weakened.
2. **Keep the current settings (cap, build jobs, test threads).** Measured:
   the build-stage worst case of 9,141 MB (M2 rep1) is about 74 % of the
   12,288 MB cap, and the test-stage worst case of 2,988 MB is about 24 %; no
   wall-clock or configuration change is proposed. Non-weakening check: no
   gate, test, assertion, `-D warnings` flag or `retries = 0` policy changes.
3. **Lower `--test-threads`.** Single arms on the old head `9f723e49`:
   8 -> 5,330 MB / 324.7 s; 4 -> 3,697 MB / 546.5 s. The default-arm walls in
   the same tables are 187-198 s at about 10-12.6 GB peak; those default rows
   are reference values only, invalid for timing by the load gate. Against the
   fastest observed default wall (187.3 s, the invalid M1 rep3 row with start
   load5 21.36), the lower-thread arms cost about 1.7-2.9x; against the
   timing-valid M1 rep1 (268.2 s, which overlapped an external load of about
   30) they cost about 1.2-2.0x (324.7 / 268.2 and 546.5 / 268.2). The peak
   falls, but the time grows, so this is not recommended now that the peak is
   far from the cap. Non-weakening check: coverage is unchanged, and no cap,
   gate, test or assertion changes. These are single-repetition, old-head
   measurements.
4. **Lower `CARGO_BUILD_JOBS`.** Single arms on the old head `9f723e49`:
   `jobs = 4` -> 6,216 MB / 85.1 s; `jobs = 2` -> 7,088 MB / 146.8 s. The M1
   default arms are 66.7-71.5 s at 6,218-7,131 MB (reference values; the
   71.5 s and 70.9 s rows are invalid for timing). The build peak stays in the
   default range (6,216-7,088 MB) and the time only grows, so this is not
   recommended. Non-weakening check: no cap, gate, test, assertion,
   `-D warnings` flag or `retries = 0` policy changes. These are
   single-repetition, old-head measurements.
5. **Reduce the build-stage peak by separating the single large lib test
   `rustc` (about 4.4 GB) from the integration-test fan-out, for example by
   running `cargo test --lib --no-run` first as a two-stage build.** Not
   measured. The measured build worst case it would have to improve on is
   9,141 MB; its wall-clock delta is not measured. Non-weakening check: not
   measured, and no cap, gate, test, assertion or `retries = 0` policy would
   be weakened.
6. **Clippy-warmed build, warm no-op, warm touch, `sccache`,
   `CARGO_PROFILE_DEV_CODEGEN_UNITS`, and nextest test-groups.** Not measured;
   these are matrix arms this study did not run. Non-weakening check: not
   measured, and no cap, gate, test or assertion changes.

The 12,288 MB cap is not raised, disabled or bypassed in any proposal, and no
gate, test, assertion, `-D warnings` flag or `retries = 0` policy is weakened
by any of them. Proposals 3 and 4 describe measured behavior only; they do not
propose a change.

### Gaps

- The Issue matrix arms not run this time: clippy-warmed build, warm no-op,
  warm touch, two-stage `cargo test --lib --no-run` (proposal 5), `sccache`
  warm, `CARGO_PROFILE_DEV_CODEGEN_UNITS`, and nextest test-groups.
- The additional arms are single repetitions, so they have no median or
  spread.
- Only M1 rep1 (build and test) and the M2 rep1 build met the start-load gate.
  The other rows are invalid for timing by the start-load gate or the M2 host
  load; their peaks are kept as observed worst cases, and their times are not
  used as timing verdicts.
- M1 nextest `Summary` values were not kept; M1 step walls include process
  start-up.
- The `structured_budget` test's isolated peak was measured separately (head
  `b9b52b50`, one repetition, the ledger tests): wall 9.7 s, peak 88 MB, exit
  0, so it is not the source of the test-stage peak and is absent from the top
  processes at the peak.
