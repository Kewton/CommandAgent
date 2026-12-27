# CLI Profile Contract

Status: **fixed (2026-07-24)**

## 1. Scope

Generate Python CLI tools. Accepted layouts are `cli/main.py` (legacy, unchanged)
and the src layout `src/<package>/main.py` or `src/<package>/__main__.py`,
declared console entry points in `[project.scripts]`, module invocation
(`python3 -m ...` / `python3 -m <package>` for `__main__.py`) and
`PYTHONPATH=src` forms. The package is chosen from an explicit request file name,
an existing src package, or the pyproject identity (default `app`); multiple
packages or a conflicting request name ask for a correction. Deliverables
include `--help` output and usage examples. Runtime is `python3`, as for the data
profile. Plain goals, phase envelopes and explicit-file goals go through the
same location decision.

## 2. Full meaning

The generated CLI starts in representative normal and abnormal cases, obeys
declared exit-code rules (normal `0`, input error non-zero), its `--help`
output matches the implemented interface by machine comparison, and output
claims match observed output. Representative cases are mechanically derived
and bound before execution; shrinking or replacing the bound set is forbidden
(the same freeze rule as F3). The model cannot choose cases after the fact.

For src layouts both the C1–C4 manifest checks and the simpler behaviour probe
run; legacy `cli/main.py` runs C1–C4 only (A1). `full` requires every C1–C4
check to pass and the simpler probe not failed. Output examples in the request
text (inside fenced blocks) are always checked even when no frozen record
exists yet, so rewriting the README to match a wrong program cannot earn full.

## 3. Required evidence

All evidence is anchored in execution observations, not prose or source text.

- C1 `cli_probe`: normal execution exits 0 with observed output; invalid input
  exits non-zero.
- C2 `help_binding`: compare actual `--help` output with actual accepted
  behavior and the declared options/arguments in both directions. Source
  analysis is only auxiliary; the execution observation is the anchor.
- C3 output-claim binding: README/examples and request output examples match
  actual execution (the E2 claims-binding sibling).
- C4 rerun consistency (reuse E3).

Evidence lives at `evidence/` for legacy `cli/main.py` and at
`.commandagent/evidence/` for src layouts; readers accept both locations. The
required checks and their card ids come from one profile table (shared
`required_checks(intent, request)`); the verdict reads the same table. README
reading is shell-free: literal `printf`/`echo`/`cat` pipes and `< workspace-file`
redirections become stdin, quotes are preserved, `#` after whitespace outside
quotes starts a comment to end of line (never an argument), fences include
```` ``` ```` and `~~~`, output blocks after `Output:`/`出力`/`This prints:`/
`Result:` or an unlabelled next fence attach to the preceding command, line
continuations are joined, and unreadable or ambiguous examples are recorded by
line, never silently dropped or reported as passed. Only lines inside a fence
that contain this project's invocation form are counted; other commands in the
same fence (for example `pip install .`) are not counted.

For src layouts a comment right after a command is an output example when its
body matches observed stdout; otherwise it is unverified partial
(`required_check_not_run:C3` with its line), never failed. A comment with both
a blank line before and the next command immediately after is recorded as a
heading (`lines read as headings: line numbers`) and is not a claim; when either
condition is missing it follows the non-matching comment rule. A comment right
after an unreadable command counts as an unreadable line carrying an output
example (partial, not usage-only). Legacy `cli/main.py` keeps its old
comment/output reader unchanged: the two layouts read comments differently.

An unreadable line carrying an output example makes C3 partial
(`required_check_not_run:C3` with line numbers); a usage-only unreadable line
is listed as `unverified examples: N (line numbers)` and does not stop full. An
unreadable request output example is treated the same (partial with its line
shown); prose examples in a request outside fenced blocks cannot be read
(documented limit).

Gate 1 の GUI カードでは ID を変えず、次の説明を併記する。

- C1 — 実行動作: 通常のコマンドは成功し、不正な入力はエラーになる。
- C2 — ヘルプの正確さ: `--help` と実際に受け付けるオプション・引数が
  一致する。
- C3 — 出力の正確さ: README の例や説明が実際のコマンド出力と一致する。
- C4 — 再現性: 同じケースを再実行しても同じ結果になる。

これらは確認者向けの説明であり、C1〜C4 の ID、判定条件、必須証跡を
置き換えたり緩和したりしない。

## 4. Assurance

- `full`: C1–C4 all succeed, recorded in canonical C1–C4 evidence, and the
  simpler behaviour probe (computed-value/CSV checks) is not failed; both run
  on src layouts, while legacy `cli/main.py` runs C1–C4 only.
- `partial`: C1 succeeds and C2/C3 were executed but are `claims_absent` /
  have unverified examples; reason names `required_check_not_run:C3` with line
  numbers.
- `static`: probes were not executed, including C1.
- `failed`: polarity violation (for example invalid input exits 0), C2/C3
  binding violation, C4 rerun mismatch, or the simpler probe failed.

C4 not executed cannot earn `full`; any required check that did not run names
`required_check_not_run:<card id>` and prevents full; assurance is earned only
from the required evidence. A static summary with no probe attempted keeps
`cli_probe_not_run` and lists the required checks that did not run.

Frozen case bindings last only within one run, identified by the current run's
`run_start` identity (ordinal/byte offset, not the event path alone because
`COMMANDAGENT_EVAL_EVENTS` may be reused). A keyless run neither persists nor
compares a binding. Auto-recovery is the same run with the same key and carries
the frozen binding record into the treatment workspace; the carry outcome is
recorded under `.commandagent/recovery-runtime/`. Whether a final check ran is
decided only from events tied to that same run key:

- no final check yet in this run: the first recovery final check may freeze and
  full is allowed;
- a final check started, failed or was interrupted counts as ran; if the frozen
  record is missing or unreadable, or events are unreadable, truncated or only
  belong to another run, the result is not full (reason names
  `required_check_not_run:C1` with the binding failure).

Rewriting, removing or loosening an output example after freezing is not
allowed (adding examples/output claims is allowed). A README error cannot be
fixed within that run, including recovery: the result screen shows the failing
line and to start a new run. Before the first freeze, a change to README
examples that existed before the run cannot be detected (documented limit).
Control flow can be frozen explicitly with the declared binding. Request output
examples are checked with or without a frozen record.

Known limit (#1618): CLI kinds that the simpler behaviour probe cannot pass
(for example CSV aggregates whose required columns are not declared, or
programs whose derived inputs do not apply) stay non-full; the dedicated CSV
probe requires sum, mean, max and min for every numeric column. Fixing that
probe is tracked separately in Issue #1618 and is not worked around by tests.

## 5. Conformance negative requirements (six)

- reject help-listed but unimplemented options;
- reject an invalid input that exits 0;
- reject output examples absent from real output;
- reject assurance from an unexecuted probe;
- reject C4 rerun mismatch;
- reject shrinking or replacing the bound case set;
- reject rewriting, removing or loosening a frozen output example (adding only
  is allowed; within-run run_start identity, never shared across runs).

## 6. Permanent out of scope

UX quality, option-design judgment, complete TTY interaction comparison (the
catalog coverage report marks this 🔴), and performance.

## 7. Generation constraints

Generated CLIs must be deterministic: no dependence on time, randomness, or
network, as required for C4. `--help` must derive from a standard mechanism
such as `argparse`; separating hand-written help text from an `if` chain is a
C2 violation hazard.

This fixed contract governs the E-3 adjudication; fix behavior remains subject
to review.
