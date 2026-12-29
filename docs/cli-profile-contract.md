# CLI Profile Contract

Status: **fixed (2026-07-24)**

## 1. Scope

Generate Python CLI tools. Accepted layouts are `cli/main.py` (legacy, unchanged)
and the src layout `src/<package>/main.py` or `src/<package>/__main__.py`,
declared console entry points in `[project.scripts]`, module invocation
(`python3 -m ...` / `python3 -m <package>` for `__main__.py`) and
`PYTHONPATH=src` forms. The attached module option `python3 -m<module> x` is read
and executed like `python3 -m <module> x`; for `src/<pkg>/__main__.py` both
`python3 -m <pkg>` and `python3 -m<pkg>` are accepted. The package is chosen
from an explicit request file name,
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
`.commandagent/evidence/` for src layouts; readers accept both locations. A run
of an overlay on python-cli also removes an old `evidence/cli-assurance.json`
at the start of its check, as python-cli does. The
required checks and their card ids come from one profile table (shared
`required_checks(intent, request)`); the verdict reads the same table. README
reading is shell-free and decides each line once in one place: read invocation
(parsing succeeds), unreadable invocation, name-path-as-argument (P3), or other.
Literal `printf`/`echo`/`cat` pipes and `< workspace-file` redirections become
stdin, quotes are preserved, `#` after whitespace outside quotes starts a
comment to end of line (never an argument), fences include backtick fences
and `~~~`, line continuations are joined, and the indentation of the opening
fence line is stripped (numbered-list fences included) while output indentation
is kept. Shell separators inside quotes are split too. Touching the entry path,
module, package name or console-script name anywhere makes a line an invocation;
a package/console-script NAME path (for example `.venv/bin/app`) at a non-command
position is the P3 name-path argument. Unreadable forms are recorded with their
real reason, never guessed into new readable forms, and never silently dropped
or reported as passed.

In a fence containing `$ ` commands, output runs from a read command to the next
`$ ` line, blank lines included; a line without `$ ` belongs to the preceding
command and its characters never change its kind. In a fence without `$ `, a
line that touches an invocation is a separate example (or an unreadable line
carrying an output example when it cannot be read), including two command lines
in a bash fence; every other line (path-like text, `|`, lines after a blank
line) is output of the previous command. In a `$ ` fence, a line owned by
another command (for example `$ pip install .`) is not verified partial when it
has 2+ words and touches the entry path or module, or starts with the package/
console-script name; a line that merely contains the name elsewhere (for
example `Building wheels for collected packages: app`, or `src/app/main.py`
under `$ ls src/app`) is an `unverified line: file:line` (P3) and does not stop
full. Other lines are dropped only in that one place (under another command, in
a standalone fence without any invocation, or outside fences).

The next fence after a usage-only command is never dropped by word lists. If its
info string is a shell name (only bash, sh, shell, zsh, console) it is a command
sequence; when it calls nothing of this project, matching content becomes an
example and non-matching content is partial with the README fence location
(P-1 documented limit). Any other next fence is output (match = example, no
match = partial). A fence after `Output:` is always output whatever its info
string or content. A line owned by another command, an unlabeled no-`$` command
mismatch, and a separate unlabeled next-fence mismatch are not verified partial
with `file:line`; a same-fence `$ ` wrong output, a labeled next-fence mismatch,
and a once-matched example that stops matching are failed. A one-word line is
not an invocation only when its fence has an info string that is not one of the
five shell names (`text`, `json`, ...); in shell fences or no-info fences it is
an invocation. `app wrote 3` in the same no-`$` fence is a documented P-2 limit:
it is recorded as `read as a command: file:line` in the event and
`cli-assurance.json`; it is also an unverified README line in the display list
below (shown on the result screen and GUI), and if run as a command exits
non-zero it is not verified. Legacy `cli/main.py` keeps its old reader unchanged.

A label line (`Output example:` and similar) attaches output only when a pending
or previous example exists. With no prior example the label is prose and the fence
is parsed normally: a compared command example with wrong output is failed, a
matching one is full, and a command-less fence stays unverified (its lines are
listed below).

For src layouts a comment right after a command is an output example when its
body matches observed stdout; otherwise it is unverified partial
(`required_check_not_run:C3` with its line), never failed. A comment with both
a blank line before and the next command immediately after is recorded as a
heading (`lines read as headings: line numbers`) and is not a claim; when either
condition is missing it follows the non-matching comment rule. A comment right
after an unreadable command counts as an unreadable line carrying an output
example (partial, not usage-only). Legacy `cli/main.py` keeps its old
comment/output reader unchanged: the two layouts read comments differently.

An unreadable or otherwise not-verified line carrying an output example makes C3
partial (`required_check_not_run:C3` with line numbers); a usage-only unreadable
line is listed as `unverified examples: N (line numbers)` and does not stop
full. An unreadable request output example is treated the same (partial with its
line shown); prose examples in a request outside fenced blocks cannot be read
(documented limit). A line that merely has this project's name path as another
command's argument (for example `$ time .venv/bin/app x`, `$ git clone
https://github.com/me/app`, `$ ls src/app`, `mkdir -p src/app`, `cd src/app`,
or a tree drawing `├── src/app`) does not stop full, but it is recorded in the
event and `cli-assurance.json` as `unverified line: README.md:<line>`
(Japanese: 確かめていない行) and appears in the display list below. The P-1 shell-fence limit
stays partial with a reason naming the README fence and how to reach full (write
the output under the usage example, or put unrelated fences before it). Documented
limits that stay partial: a `toml` fenced block containing `name = "app"`, and
the `git clone` / `cd app` / `pip install .` sequence. Unreadable examples show
their real reason (`file:line`, raw line, reason) so the screen can name the line
to change.

Documented invocation and output limits (never guessed into new readable forms):

- `cd src/app && python3 main.py x` is unreadable: the reader does not change
  directories and rejects shell control operators; use a workspace-root form.
- `python3 src/app x` (a package directory instead of a program file) is
  unreadable (`other file`); name the entry file (`python3 src/app/main.py x`).
- A `$ ` line inside output whose first token has no command word, such as
  `$ 5.00`, is a documented limit: it is shown as an unverified line (together
  with the following lines) and the example is not verified (partial), never
  silently full. Other shapes whose first token contains a letter, such as
  `$ 5M`, `$ 5.00USD` or `$ USD 5.00`, are read as a separate command: that line
  and the lines after it are dropped from comparison and the verdict is unchanged
  (the run can end full); those lines appear in `unverified_readme_lines` below.
- Output claims are matched by membership (any stdout line equal to the claim),
  not by order or multiplicity: expected lines in reversed order still match an
  observed list, and the same expected line twice matches when stdout contains it
  once (documented limit, B8).

The src-layout README reader does not read forms outside fences and does not
list them as unverified lines: a fenced block inside a quote block, an indented
code block, `<pre>`, tables, and inline code in a sentence. An example written
only in one of those forms is ignored: a wrong example there does not prevent
`full` and is not shown on the screen. Stricter than that sentence: an indented
example that starts with `$ ` and has no blank line before it is read. A README
whose only example uses a wrong option ends `failed`.

For src layouts a README example stdin file read by `< file` or `cat file ...`
must be a regular file. The reader checks the file type before opening, so a
FIFO, directory, device, or other non-regular file is rejected without blocking,
and the total input of one example (`< file` or all `cat` files together) is
limited to 1,048,576 bytes (1 MiB). A non-regular file or input over the total
limit makes that example unreadable with its real reason: the example is partial
(`required_check_not_run:C3`), and the file content is not written into the
evidence. The limit is 1 MiB in total because README examples are small
human-written samples; it bounds evidence while allowing ordinary sample inputs
and several small `cat` files.

For src layouts, when every expected line missing from standard output is,
character for character, a line of standard error from the same execution, the
example is not verified instead of failed: C3 is partial
(`required_check_not_run:C3`) with the example line and the reason
`standard error` (`README.md:N (standard error)`), and it never earns `full`. If
any expected line missing from standard output is on neither standard output nor
standard error, the example is failed. Legacy `cli/main.py` keeps its reader
unchanged.

Every non-blank fenced-body line in README/USAGE that is not owned by a verified
example (one whose output was compared and matched in this check) is carried in
the optional `unverified_readme_lines` field (`README.md:<line>`, sorted by line
number and deduplicated) in `cli-assurance.json` and the in-process report. The
list is display-only: it never changes the assurance, C1–C4 status, reasons or
release gates, `full` keeps an empty assurance reason, and current partial/failed
decisions stay. Old records without the field still read (serde default, omitted
when empty). When non-empty it is shown neutrally on the summary, the terminal
summary card, the GUI and the Gate 3/4 card from the same field: EN
`README lines not verified: N (first 3: ...)`, JA
`README のうち、確かめていない行：N 行（先頭 3 件：…）` with at most the first 3
entries; the GUI probe reason is emitted only for pass/partial runs (failed runs
keep the list in the record field only). Legacy `cli/main.py` layouts produce no
list.

A README output example error cannot be fixed within the same run (including
recovery): same-run README edits fail with `cli_case_binding_changed`, so fix
the example in a new run. A `/directive` continuation binds the README examples
again. Examples written in the request text still come from the ORIGINAL request
in a continuation and do not change.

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

Frozen case bindings last only within one run, identified by a hash of the
canonical events-file path plus the last run boundary event in that file:
`run_start` (process start), `route_confirmed` (human-confirmed Gate 1 dispatch,
including a `/pack` re-confirmation) or `human_directive_continuation_started`
(human-confirmed `/directive` continuation). The local absolute path is never
written into the key. A second appended boundary is a new run and does not pick
up the previous run's records; a record with the old
`run_start:<ordinal>:<offset>` key is read as not this run. A run without a run
key is never full (reason names `cli_case_binding:run_key_missing`) and neither
persists nor compares a binding. Auto-recovery is the same run with the same key
and carries the frozen binding record into the treatment workspace; the carry
outcome is recorded under `.commandagent/recovery-runtime/`. Auto-recovery and
model events (`recovery_plan_auto_run_start`, `resume_start`) are not run
boundaries. Whether a final check ran is decided only from the dedicated
`final_check_started` event tied to that same run key (started, failed, or
interrupted counts as ran):

- no final check yet in this run: the first recovery final check may freeze and
  full is allowed;
- a final check started, failed or was interrupted counts as ran; if the frozen
  record is missing or unreadable, the result is not full (reason names
  `required_check_not_run:C1` with the binding failure);
- building the run key skips unreadable event lines, but if any unreadable line
  (including a half-written last line) appears after this run's boundary,
  the "not run yet" answer is unknown: no new freeze is built from scratch and
  full is never earned. If a frozen record already exists with the matching
  key it is still compared, so a correct unchanged program is not failed. This
  unknown rule also applies outside recovery when an events path is known.

Only the record with the SAME run key is frozen; recovery shares that key and
inherits the record, while a record from another run is not compared and a new
record is written (as today). Freeze requires retention only: every frozen
output and comment line must remain, in order; lines added later are appended to
the freeze and from then on cannot be removed. Exact matches are paired first
when several examples share one command. Arguments, stdin and output comparison
of readable examples are not loosened, and becoming unreadable or changing the
stdin file content stays changed. The freeze also stores strictness (label
present, same-fence `$ ` failure, once-matched side): removing `Output:` must not
lower Failed to Partial within the run. A wrong output line added in run 2 cannot
be removed in that run and ends Failed (documented limit). A record with zero
frozen examples counts as all present, and a check that stops before reading
writes a zero-example record. The first readable example added to a zero-example
record becomes the normal case and fills entry, launch form and console script.
Unreadable frozen examples stay present while their text is identical and once
readable are executed and compared with their args/stdin/launch form added to
the freeze. A once-matched unlabelled example that later fails stays failed (the
matched-once mark lives on the frozen case and is carried to recovery). A README
error cannot be fixed within that run, including recovery: the result screen
shows the failing line and to start a new run. Before the first freeze, a change
to README examples that existed before the run cannot be detected (documented
limit). Control flow can be frozen explicitly with the declared binding. Request
output examples are checked with or without a frozen record.

Documented limit: evidence and run identity are read from the event records and
workspace. When a program in the workspace rewrites the event records of the
run, a false `full` cannot be prevented.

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
  is allowed; within-run boundary identity, never shared across runs).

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
