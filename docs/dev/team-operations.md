# Team operating notes

Rules, pitfalls and standing user decisions for the PM, the development leader,
the reviewer, the judge and workers. They add to
[`parallel-dev-harness.md`](parallel-dev-harness.md); where this file records a
later user decision, this file wins until the harness document is updated.

These notes were moved from the PM's Claude Code auto memory on 2026-11-18.
From then on, work state, next steps, questions for the user and new user
decisions go to CommandMate `mem` (see "Memory and handoff" in `AGENTS.md`).
Lessons and procedures that every session must follow belong here.

## 1. Standing user decisions that update the harness

- **Antigravity may be asked, experimentally, with parallel `agy -p`**
  (2026-12-05, 「このリポジトリで許可したい。また、同時に複数依頼指定も良い。」
  「実験的にagy -p を直接複数起動する方法としたいです。」). It replaces the
  2026-11-16 ban and the later notes that requests to Antigravity go through the
  user. Only `scripts/agy-parallel.py`, under harness section 1a. The same day
  the user decided that one approval may cover a batch, that the PM also runs it
  while the user is away, and that every Issue gets Antigravity's concrete
  approach before it starts. Antigravity is still never a worker. Run it in the
  background as section 1a shows, with the log outside the result directory, so
  the caller's own command timeout does not cut it.
- **Who answers open prompts** (2026-11-21, 「毎回私が選択する訳にはいかないので
  ルールを見直して下さい」). The user no longer answers every prompt. The leader
  answers a worker's prompt inside the Issue's scope and any refusal or
  cancel; the PM answers any team session's prompt with a refusal or cancel,
  or with an in-brief yes that has no outward effect; the user keeps real
  provider sends and spending, push, PR creation and merge, deletes outside
  the worktree or a scratch root, `.env` and keys, CommandMate start and stop,
  Issue edits, and gate changes. First use: the PM answered "No" to another
  repository's #6 worker probe that would have posted to api.openai.com.
  See `CLAUDE.md` (exit-10 rule) and harness section 4.
- **Team reorganized to the CommandMate team-setup layout** (2026-11-21,
  「ガイドの標準構成（claude-2 を PM にするなど）に合わせ」「推奨で良い」). The PM is
  `claude-2`, the development leader `claude-3`, the reviewer `codex`, the
  judge `claude-4`, and workers are Command Code (`worker` role is the
  repository default for Command Code). The helpers (`codex-3` / Codex_Sub,
  `claude-4` / Claude 4) are retired: investigation goes to the reviewer
  `codex`. The PR-creation and merge delegations now belong to `claude-2`.
  Entries below that name the old instances are marked as replaced.
- **Workers are Claude Code sessions for now** (2026-10-17, 「しばらくはclaudeを
  使用して下さい」; replaced on 2026-11-21: workers are Command Code again, see
  the first entry). Dispatch them with auto-yes and the harness stop pattern.
  Going back to Command Code is the user's call. If a worker's quality is low
  (repeated verification failures, scope or gate violations, a false report, a
  stall), the user allowed Codex `gpt-6.2-sol` with reasoning high as the
  worker (2026-10-16; the model was replaced on 2026-11-18, 「Codexのモデルを
  gpt6.2-sol highに変えてください」, and was Codex `gpt-6.1-Sol` medium before).
  Antigravity is never used as a worker (harness section 1a).
- **Fallback worker: Claude Code in the same worktree** (2026-12-02). When
  Command Code cannot carry an Issue, switch that Issue worktree to a Claude
  Code worker and finish there, keeping the same worktree, branch, task
  contract and uncommitted work. This is an exception to the Command Code
  default, not a new lane; the objective triggers and the switch steps are in
  section 2a and harness section 3d. Codex `gpt-6.2-sol` high (2026-11-18)
  stays the heavier authorized fallback. Antigravity is never used as a worker.
- **Fast Track keeps a per-merge CI floor** (2026-12-02). The Fast Track lane
  may skip the reviewer's pre-dispatch investigation and batch the integrated
  verification, but every merge still needs its own green GitHub CI on the
  verified head. A Fast Track merge also needs its head based on the current
  `develop` (the batched verify assumes prior merges are in its base); a
  Standard Track merge keeps harness step 6 as written. Security,
  schema/event, guardrail, and harness-path Issues stay on the Standard Track.
  The lane is defined in harness section 3b.
- **Claude Code sessions run Opus 5.5 with effort medium** (2026-11-18,
  「なるべく opus5.5 medium として」). This covers every Claude Code
  session in the team: the PM (`claude-2`), the development leader
  (`claude-3`) and the judge (`claude-4`).
- **Codex runs `gpt-6.2-sol` with reasoning high** (2026-11-18, 「Codexのモデルを
  gpt6.2-sol highに変えてください」). This replaces Codex `gpt-6.1-Sol` medium
  everywhere it was named, including the worker fallback above.
- **The PM closes Issues after their merge** (2026-10-30, 「あなたでもクローズ
  できると思います」). Close only after a merge under harness section 3, step 6,
  or when the user asks, with a comment naming the PR and merge commit, and
  record it in the ledger. Other Issue edits still need the user.
- **The PM starts and stops dev-team instances** (2026-11-11, 「開発体制の各
  セッションの停止と起動を許可します」). Record each in the ledger. Starting or
  stopping the CommandMate server stays with the user.
- **Reviewers** (2026-10-30, 「Issueのレビューはcodex-3で、Musubi の factory は
  codexにレビュー依頼して」; since 2026-11-21 the reviewer is `codex` and the
  `claude-2` fallback below is withdrawn because `claude-2` is the PM: when
  `codex` stops midway, the PM tells the user). Issue and PR reviews go to `codex-3`. If `codex-3`
  stops midway (a hang, or the OpenAI filter "This content can't be shown"),
  move that task to `claude-2` without asking, then tell the user and record
  it (2026-10-04).
- **Red team with `claude-2`** (2026-10-31, 「Claude_Sub（fable 5.1）への依頼を
  上手く活用してください」; replaced on 2026-11-21: `claude-2` is the PM, so this
  practice is retired until the user assigns another session). For a security-sensitive guard, have `claude-2`
  enumerate bypasses by family into cases the worker turns into tests before
  the next `codex-3` recheck, instead of looping fix → review.
- **Codex weekly limit** (2026-11-02, 「リセット可能なので、気にしなくて良いです。
  5%を切ったら教えてください。」). Do not narrow Codex briefs to save quota; tell
  the user when a Codex pane shows less than 5% left.
- **Review budget** (2026-09-29). An independent pre-merge review is only for
  secret- or security-related Issues, at most one full review per Issue, scoped
  and time-boxed. After rework, check only the fixed points. Fixes that touch
  only tests skip the reviewer check; the PM reads the diff to confirm no
  assertion was removed.
- **Reporting** (2026-10-09, 「私の判断が必要になったら教えてください。」). Do not
  answer relayed prompt notices one by one. Speak to the user only for a
  decision, a prompt stuck for minutes, a failure that needs direction, or an
  anomaly; handle routine notifications silently and record them in the
  ledger. Poll about every 5 minutes with one combined condition per stage.

## 2. Leader and PM procedures

- When a fix's scope includes something the PM decides (how to treat a review
  blocker or a flaky gate), the leader sends it to the worker only after the
  PM's approval, not together with the report (#974, 2026-11-03).
- The leader raises a stopped or stalled worker to the PM within 15 minutes.
  Wait with `commandmate wait <worktree>` (returns when the worker goes idle),
  not with a loop on `git rev-parse HEAD`; a stop without a commit never moves
  HEAD (#972, 2026-11-02).
- Merge rolls per Issue (harness section 3c). A verified, CI-green PR merges and
  frees its worktree and slot without waiting for unrelated siblings in the same
  Wave; only an explicit `depends on #N` edge holds a dependent. The PM keeps
  approving PR creation and merging per Issue under harness steps 5 and 6, and
  the leader reports each merge as it lands. Do not run `commandmate sync` while
  a worker is running (the pin reset, Kewton/CommandMate#2917); defer it until
  the active workers finish.
- A Claude Code session cannot run `/compact` on itself. At Issue boundaries
  the PM sends `/compact` to `claude-3` (and `claude-4`) and checks the pane
  for "Compacted". Watchers also match "maximum context length" and
  "Type continue". Make every brief self-contained.
- When the PM session's auto-mode classifier denies an action (merge, starting
  a session with auto-yes, permission edits), do not rephrase and retry. Offer
  the user `! <command>`; the user runs the PM in accept-edits mode.
- Start the leader on Opus 5.5 with effort medium (section 1) on the send
  that starts the session, and confirm both in the pane header.
- Pitfalls from the 2026-11-18 and 2026-11-19 runs (leader and PM operating
  errors), each with the step that prevents it:
  - A brief's verify rule named a gate id that does not exist, and
    `commandmate verify` exited 99 without reaching a verdict. Copy gate ids
    from `.commandmate/verify.yaml`, never from memory. Exit 99 is not a pass:
    count it as no verdict and rerun with valid ids.
  - A wait loop passed wrong arguments to `capture`, matched nothing, and the
    run sat idle for about 2.5 hours. Wait on both an anchored regular
    expression (for example `^DONE:` / `^STOP:`) and a `STALL` condition, so a
    loop that never matches still reports.
  - A PM brief claimed that mode `0o700` does not hit R3 of the
    isolation ratchet. It does: R3 matches `0o[0-7]?[157][0-7][0-7]`
    (`docs/dev/dev-guardrails.md`). When a test changes permissions, save the
    original mode and restore it, and check a mode against the R3 pattern
    instead of asserting it in a brief.
  - A monitor started with `&` never delivered its notification. Start
    monitors with the harness's background execution (for example the Bash
    tool's `run_in_background`), not with a shell `&`.
- Pitfalls from the 2026-11-26 run in the other repository (leader and worker
  operating errors), each with the step that prevents it:
  - A worker read measurement records, team-setup reports, briefs and
    reviews it had been told not to read, in every dispatch of one Issue. Fix
    requests had gone as nudges while the task contract still held the old
    goal, so the worker looked for the request on its own. Write every fix
    into the Issue fixture and re-plan instead of nudging. Dispatch builds
    the contract goal from the GitHub Issue (read again with `gh issue
    view`): the objective is the body's first line, followed by the
    acceptance criteria, the target files and the body's own ban section.
    From the fixture, only the acceptance criteria and the target files
    arrive; other added sections (cause, fix, bans) are dropped. Write the
    fix and the working conditions (the bans) as acceptance criteria in the
    fixture. Read the generated contract and prompt and confirm that they
    are there before dispatching. Word the bans without the literal strings
    of the stop pattern (for example, write "no deletion with `rm`" rather
    than the command itself): the goal is shown on the worker's screen, the
    stop pattern matches it, and auto-yes disarms itself. Put the read bans
    in bold in every worker instruction: measurement records, team-setup
    files, the base checkout's `.commandmate/`, other sessions' conversation
    records, and evaluation material. Limit searches to the worker's own
    worktree. Start a new worker session after a deviation. When a worker
    reads a banned path, stop the work and report to the PM.
  - A leader's watcher answered permission prompts without reading the
    screen (four times), and twice typed `1` into the input box. Read the
    pane with `capture --pane`, act only on `prompt_detected`, and match only
    the command part of the prompt. When the command cannot be read, do not
    answer: raise it instead.
  - A dispatch reached the worktree's default `claude` instance instead of
    `command-code`. Before every dispatch or fix, confirm that the target
    instance is `command-code` and that its auto-yes is on.
- Pitfalls from the 2026-12-06 dispatch run (Issue #1295), each with the step
  that prevents it:
  - The dispatch runner v0.42.0 truncates a contract `goal` at 8,000
    characters from the end, so the closing `## Rules` and its prohibitions
    can be lost, and a goal of exactly 8,000 characters becomes 8,001 when
    written as `goal: |` with the one trailing newline it keeps. A fix
    dispatch of #1275 was rejected twice that way before anything was sent.
    Keep the composed goal at 7,999 characters or less, and before dispatch
    run `python3 scripts/check_dispatch_contract.py
    .commandmate/tasks/issue-<n>.yaml`. Exit 1 names the failed check and
    exit 2 means the contract could not be read or parsed; fix the Issue or
    re-plan and never drop a rule, prohibition or acceptance criterion to
    fit. A scratch round trip with the pinned PyYAML 6.0.3 confirmed the YAML
    side: `|-` bodies of 8,000 and 8,001 parse to 8,000 and 8,001, an
    8,000-character `|` body parses to 8,001, `|+` with 7,998 body characters
    and three trailing newlines parses to 8,001, and an emoji on top of 7,999
    scalars gives 8,001 UTF-16 units. The CommandMate parser and
    `dispatch.mjs` are not present in an Issue worktree, so their own
    acceptance was not re-measured.
  - A constraint addendum longer than 1,200 characters was left out of two
    transcribed goals without failing the dispatch on the same day. Keep each
    appendix at 1,200 characters or less in both Unicode scalars and UTF-16
    code units, or move the constraint into the Issue body as an acceptance
    criterion. Before dispatch, run
    `python3 scripts/check_dispatch_contract.py --preflight <goal-source>
    --constraint-file <appendix>`; it refuses an oversized appendix and a
    goal projected past 8,000 before or after YAML serialization. Add
    `--expected-block <file>` to the contract check to prove the transcribed
    rules or appendix arrived verbatim (only trailing newlines are ignored),
    and `--check-stop-pattern` to refuse a literal stop-pattern phrase in the
    goal. Do not dispatch a contract the checker rejects.

## 2a. Early escalation from Command Code

Command Code (DeepSeek V4.1 Flash) is the default worker. A complex or very
large Issue can make it loop, so the leader escalates early on an objective
trigger instead of waiting for a whole session to burn. The triggers below are
observable from the pane, the verify output and the diff; a hunch is not a
trigger.

Escalate to Claude Code in the same worktree (harness section 3d) when any of
these holds:

- Command Code itself is unavailable: credits or plan limits, a usage
  restriction, an error that repeats after `continue` (for example a 500), the
  CLI does not start, or no instance can be registered on the worktree.
- Two consecutive verification rounds fail on the same defect, with the worker
  reporting a fix each time and the same gate failing again.
- 30 minutes pass with no forward progress toward a passing test or gate: no new
  failing-to-passing test, no gate count moving, and the diff not shrinking
  toward the acceptance criteria. Measure it from the last change the worker
  made, not from dispatch.
- The Issue's target file is larger than 3,000 lines and the change needs a
  coordinated edit across modules or a state machine, which the worker keeps
  re-reading without producing a coherent diff.
- The worker reports a false result (claims green while a gate is red, or edits
  outside its scope) or stalls (pane unchanged past `--stall-minutes`).

Escalate to the heavier Codex `gpt-6.2-sol` high worker (section 1) instead,
through the user, when the switched Claude Code worker also hits a trigger
above, or when the Issue is complex enough that the user prefers it at the
start.

The switch keeps the same worktree, branch, task contract and uncommitted work
(harness section 3d). The PM owns the ledger, so the leader reports the Issue,
the time and the trigger to the PM, and the PM writes it. Escalation changes the
worker, not the gates: the same verify gates and the same merge conditions
apply, and authority in harness section 2 is unchanged.

## 2b. Sections a security, confinement or harness-safety Issue must carry

An Issue in this class must carry three sections in its body before dispatch.
The PM asks for them when it concretizes the Issue (harness section 3, step 2)
and the development leader checks for them before dispatch (harness section 3,
step 4). Ordinary Issues are not checked for these sections and keep their
current body.

An Issue is in this class when it:

- protects secrets or changes a security boundary;
- changes confinement: a sandbox, isolation, a filesystem or network scope,
  process containment, or a permission or privilege limit;
- changes how the harness itself enforces safety: dispatch and worker launch,
  auto-yes, the stop pattern, the monitor or watch scripts, verification or
  gate enforcement, or a guardrail baseline or tripwire. Documentation that
  only describes those mechanisms is not in the class by itself.

An Issue also belongs here when its change could let one of those protections
be bypassed, even if it does not edit the protection itself.

The sections have one job each:

- `## Properties` — the invariants that must still hold after the change, one
  per line, each phrased so a test or a review can check it. Say what must be
  impossible as well as what must happen.
- `## Hostile inputs and unusual conditions` — the inputs and conditions the
  change must survive, each with its expected safe result: hostile or
  malformed input, empty and very large values, multibyte and marker-like
  strings, a killed or reparented parent process, an interrupted or partial
  write, a symlink or path swap, a replayed or concurrent request, a denied
  tool call, and an error path. Name only the families the change can meet,
  and leave out none that it can.
- `## Compatibility` — the existing behaviour, event names and payload fields,
  and record fields that must not break, each with how the change keeps it.
  Fields are only added, event names and schemas stay compatible, and an
  existing record field keeps its meaning.

These sections add to the pre-dispatch investigation (harness section 3, step
2) and the security review (step 4a). They do not replace or relax any gate,
acceptance condition or review requirement.

Example, for a confinement change that keeps a child process inside its
workspace:

```markdown
## Properties
- A child spawned by the run cannot create, read or write a path outside its
  workspace, including through .., an absolute path, or a symlink.
- A refusal names the attempted path and does not return the target's contents.

## Hostile inputs and unusual conditions
- Path ..%2f..%2fetc/passwd: refused, nothing outside the workspace is read.
- A symlink inside the workspace that points outside: refused, its target is
  untouched.
- The parent is killed mid-write: the partial file is not adopted as a result.
- An empty path and a 4096-byte path: each refused with a bounded error.

## Compatibility
- The `workspace_violation` event keeps its name and its `path` and `reason`
  fields; only a new `attempt_kind` field is added.
- Existing run records keep `workspace_path` with its current meaning.
```

## 2c. Acceptance-item-to-test table before review

Every worker brief requires the acceptance-item-to-test table below before the
worker asks for review, and the development leader's review step requires the
same table before it asks for a review or reports an Issue ready for PR
creation.

**Worker brief.** The worker reports one row per acceptance item, including a
requirement added during the work. An item with no such test is still listed,
with the reason. The columns are the item, the test that pins it, how the test
was seen to fail without the change (or how an existing check or field is
shown unchanged), and the reason when there is no test:

| Acceptance item | Test that pins it | How it was seen to fail without the change / how it is shown unchanged | No test: why |
| --- | --- | --- | --- |
| The parser rejects a trailing comma | `tests/parser.rs::rejects_trailing_comma` | Reverted the parser change: the test fails (`assertion failed: is_err()`), exit 101 | — |
| The error names the offending field | `tests/parser.rs::error_names_field` | Reverted the message change: the test fails on the expected text, exit 101 | — |
| The public error type keeps its name | — | — | No runtime assertion; checked in the diff and recorded here |
| Existing `workspace_violation` fields `path` and `reason` (security, confinement or harness-safety Issue) | `tests/workspace.rs::violation_event_fields` | The same test passes on the base and the head; the field names and types are unchanged | — |

For a security, confinement or harness-safety Issue (section 2b), the table
adds a row for each existing safety check and record field the change touches,
with how it is shown unchanged; the last example row shows the form. A fix
turn keeps the existing rule: it updates only the rows its fix touches and
runs only the targeted tests for those rows, not the full suite. This includes
the security, confinement or harness-safety rows. The leader's verify gates
are unchanged. This table adds to the existing acceptance criteria and test
requirements; it replaces none of them.

**Leader's review step.** The development leader checks the table before it
asks for a review or reports an Issue ready for PR creation. It does not
request review while a row is empty without a reason: an empty `Test that pins
it` cell is allowed only when the last column gives the reason. It passes the
table to the reviewer as the worker's claim, not as evidence; the reviewer
checks the diff and the tests, not the table's wording. The table has the same
columns and this form:

| Acceptance item | Test that pins it | How it was seen to fail without the change / how it is shown unchanged | No test: why |
| --- | --- | --- | --- |
| The parser rejects a trailing comma | `tests/parser.rs::rejects_trailing_comma` | Reverted the parser change: the test fails (`assertion failed: is_err()`), exit 101 | — |
| The error names the offending field | `tests/parser.rs::error_names_field` | Reverted the message change: the test fails on the expected text, exit 101 | — |
| The public error type keeps its name | — | — | No runtime assertion; checked in the diff and recorded here |
| Existing `workspace_violation` fields `path` and `reason` (security, confinement or harness-safety Issue) | `tests/workspace.rs::violation_event_fields` | The same test passes on the base and the head; the field names and types are unchanged | — |

For a security, confinement or harness-safety Issue (section 2b), the extra
rows and the fix-turn rule above apply to this check unchanged. This check
adds to the existing review requirements; it weakens none.

## 2d. Worker confinement from `agy` and `~/.gemini`

Workers must never run `agy` (including `--help` or `--version`), never read,
list, traverse, archive, or write `~/.gemini`, and never run
`scripts/agy-parallel.py`, including after the Claude Code fallback (harness
section 3d). PM and development-leader runs of `scripts/agy-parallel.py` in the
base worktree stay under harness section 1a and are unaffected.

Options and what each one can and cannot stop:

- Contract prose and prompts state the rule only; they stop no execution,
  absolute path call, binary read or copy, symlink, or `~/.gemini` access.
- The auto-yes stop pattern and `scripts/cmate-pm-watch.sh` `FORBID` (now
  including `agy` and `\.gemini`) stop the monitor from auto-answering such a
  prompt and disable auto-yes on matching terminal text. They cannot block a
  command that already ran, absolute path calls, shell obfuscation, interpreter
  subprocesses, binary reads or copies, symlinks, archive reads, or
  `~/.gemini` access.
- CLI permission deny rules in `.claude/settings.local.json` and
  `.commandcode/settings.local.json` (installed by
  `scripts/prepare-issue-worktree.sh` only in Issue worktrees, merged without
  clobbering existing entries, idempotent, invalid JSON fails without
  overwriting) stop matching built-in tool calls for `~/.gemini` (`Read`,
  `Glob`, `Grep`, `Edit`, `Write`, directory and recursive forms) and `agy`
  (`Bash(agy)` / `Bash(agy:*)`), including after the Claude Code fallback.
  They cannot stop shell absolute path calls, shell or interpreter indirection,
  binary read or copy, archiving, or symlink traversal; whether the installed
  Command Code honors them is checked later (#1279, not a prerequisite).
- The macOS Seatbelt wrapper (`scripts/worker-sandbox-exec.sh`, primary
  barrier) passes every path as a `-D` parameter with `--` before the command,
  and denies `process-exec*` and every `file*` operation (including `file-clone`
  and `file-link`) on discovered or `--agy`-specified binary paths (bare name,
  absolute path, symlink, copy, read, `mv`, hard link, clone) and every `file*`
  operation plus `process-exec*` on the lexical, resolved, parent-normalized
  and symlink-hop `~/.gemini` paths (list, read, traverse, archive, symlink,
  write, hard link, clone). It exports `CM_WORKER_SANDBOX=1` and fails closed on
  invalid usage, path-resolution failure, an empty deny set, or non-macOS. It
  cannot stop a binary copy, hard link or clone at an unlisted path, a
  `~/.gemini` at an unlisted path, or moving a writable ancestor directory of a
  denied path.
- `scripts/agy-parallel.py` exits 33 when `CM_WORKER_SANDBOX=1` or
  `CM_ROLE=worker` is set and starts nothing; it does not stop direct `agy`
  calls.

Operational checks:

- `scripts/prepare-issue-worktree.sh` installs the worker deny settings after
  the worker skill and before the final check; `--dry-run` still changes
  nothing, and the primary base worktree is refused before anything is written.
- `scripts/check-issue-worktree.sh` reports `worker-deny` when either settings
  file is missing, is invalid JSON, or lacks a required rule. Fix it by
  rerunning `scripts/prepare-issue-worktree.sh` for that worktree.
- macOS nested Seatbelt: `sandbox-exec` inside `sandbox-exec` exits 71, so
  inside a wrapped worker session the macOS applied cases of
  `tests/issue502_os_sandbox_*.rs` are no-ops. The real check is
  `commandmate verify` outside the worker sandbox and CI; no gate or test is
  weakened, and a worker's own test run is self-verification only.
- Residual gaps: contract prohibition injection into every dispatch contract
  (external orchestration skill) and worker launch wiring (external CommandMate)
  are separate Issues in other repositories. Until they exist, launch workers
  through `scripts/worker-sandbox-exec.sh` and export `CM_ROLE=worker`. The
  layer 3 markers can be stripped from a child with `env -u`; layer 1 remains
  the barrier. A tampered local settings file removes only layer 2 while the
  wrapper still holds when the worker was started through it. The full option
  and bypass analysis, including path-based limits such as moving a writable
  ancestor directory, is in harness section 1b.

## 3. Machine resources

- Put bulky output (cargo target dirs, audit worktrees, mutation output, raw
  logs, E2E runs) under `/Volumes/SSD_NX/tmp/<topic>-<YYYYMMDD>-NN/`, not in
  the repository; small reports and ledgers may stay in `workspace/tmp/<MMDD>/`.
  A 2026-09-27 audit left 179 GB in `workspace/temp/`.
- Heavy work runs one at a time machine-wide, enforced by
  `/Volumes/SSD_NX/tmp/heavy-lock/with-heavy-lock` (exclusive class for
  live-LLM and evaluation) and `with-cargo-slot` (two cargo slots), not by brief
  wording. The process tree is stopped above 12 GB (exit 137). The README in
  that directory is the reference.
  - The PM installs each worktree's `.cargo/config.toml` with
    `/Volumes/SSD_NX/tmp/heavy-lock/install-worktree-config <worktree>` before
    dispatch; each worktree gets its own target dir under
    `/Volumes/SSD_NX/tmp/cargo-target/`, deleted at cleanup.
  - Before dispatch, run `scripts/prepare-issue-worktree.sh <worktree>
    --worktree-id <id> --commandmate "<launcher>" --config-installer
    <install-worktree-config>` to do the steps below in order (the worktree ID
    and path check, cargo config, optional `--sync`, the Command Code pin, the
    worker skill, the worker deny settings (`worker-deny`), then the check). It
    refuses the primary base worktree and a
    worktree ID registered to another path, so a swapped ID or path changes
    nothing. It is idempotent without `--sync`; a run with `--sync` always runs
    sync. `--sync` needs the user's yes for that run (an approved dispatch
    counts, harness section 2 and `CLAUDE.md`) because `commandmate sync`
    affects every registered repository and resets every worktree's pin, so do
    not run it while workers are active. `--dry-run` prints the plan without
    changing anything. When it stops, fix the named item with
    `scripts/check-issue-worktree.sh <worktree>` as described next and rerun.
  - Running `scripts/check-issue-worktree.sh <worktree>` alone only reads. The
    `clean` check runs `git -C <worktree> status --porcelain`, which may refresh
    and rewrite the Git index file; the script never creates, installs, or
    repairs files of its own. Add `--commandmate <launcher> --worktree-id <id>`
    to also ask the launcher for the worker skill. `<launcher>` follows the same
    rule as `prepare-issue-worktree.sh`: an executable file named by the whole
    value (spaces allowed, and a bare name is run as `./<name>`) is one
    argument, and anything else splits on whitespace as a command plus
    arguments (`node <checkout>/bin/commandmate.js`). The prepare script also
    re-checks the ID-to-path binding after `--sync`. It applies
    to every Issue worktree, including one created by hand without
    `--prepare-worktrees`. It prints one
    line per missing item and exits non-zero:
    - `cargo-config`: run `install-worktree-config <worktree>` to write
      `<worktree>/.cargo/config.toml`, then confirm it exists and
      `~/.cargo/config.toml` does not (see the home-config steps below).
    - `worker-skill`: install with
      `commandmate skill install cmate-worker-development --worktree <id> -y`
      (without `--git`).
    - `worker-deny`: rerun `scripts/prepare-issue-worktree.sh` for that Issue
      worktree so it merges the required `permissions.deny` entries into the
      gitignored local settings files; symlinks and invalid JSON fail instead
      of being overwritten.
    - `clean`: `git -C <worktree> status --porcelain` must print nothing; commit
      or set aside the changes it lists, then rerun the check.
  - Pitfall (2026-11-18/19): the worktree path reached the setup script
    without being split from the other arguments, and the script wrote
    `~/.cargo/config.toml` instead of the worktree's file. After creating a
    worktree and installing its config, confirm that `~/.cargo/config.toml`
    does not exist and that `<worktree>/.cargo/config.toml` does.
  - **Cargo config and `~/.cargo/config.toml`.** The heavy-lock cargo config is
    written to the worktree's `.cargo/config.toml`, never to
    `~/.cargo/config.toml`; a home-level config can shadow the worktree check.
    `prepare-issue-worktree.sh` refuses to run while `~/.cargo/config.toml`
    exists, and `check-issue-worktree.sh` reports `cargo-config` for it. When
    `~/.cargo/config.toml` exists, fix it in this order:
    1. Move `~/.cargo/config.toml` out of the way (or delete it if its settings
       are not needed), so the file no longer exists.
    2. Run `install-worktree-config <worktree>` to write
       `<worktree>/.cargo/config.toml`.
    3. Confirm `<worktree>/.cargo/config.toml` exists and
       `~/.cargo/config.toml` does not, then rerun
       `scripts/check-issue-worktree.sh <worktree>`.
  - Never share one target dir across checkouts (same unit hashes let cargo
    reuse another checkout's binary). Never set `CARGO_TARGET_DIR` or another
    runner in briefs. At most 3 concurrent workers.
  - `cargo mutants` always with an explicit `--timeout` (about 2x baseline) and
    `--jobs 1`; a memory-stopped mutant counts as a timeout, not as caught.
    Harness section 3a covers isolation.
  - Rust tests run through `cargo nextest run --all-targets` (plus
    `cargo test --doc`, which nextest does not run) in CI and in the
    `test-all-targets` verify gate. The settings are in `.config/nextest.toml`:
    every profile has `retries = 0`, and a per-test `slow-timeout` bound stops a
    hung test; the `tests/stage_wall_clock.rs` cases are serialized by a
    one-thread test group in that file, because they measure a real wall-clock
    cap and no longer share a process-level mutex. Plain
    `cargo test --all-targets` still passes for a checkout without the tool.
    `scripts/ci.sh` checks the three required targets against `cargo metadata`
    as well as the JUnit report, so a target whose `[[test]]` entry points at
    another source fails even when `tests/<name>.rs` still exists. The paths are
    compared as Cargo reports them, without following symlinks, so a target
    whose reported source differs from `tests/<name>.rs` fails even when both
    paths lead to the same file.
    - **The runner and the slots** (user decision 2026-12-05). nextest starts
      each test as its own process through the cargo runner `with-cargo-slot`,
      and it sets `NEXTEST_RUN_ID` on every process it starts: the test
      processes, the listing pass, and setup scripts. The runner passes any
      process carrying that variable straight through without a slot, because a
      slot wait inside a run would count against the per-test time bound. The
      outer lock therefore decides where the slot and the 12 GB stop apply:
      - **Wrapped** (`with-heavy-lock cargo nextest run …`): the outer command
        takes one slot for the whole run and exports `HEAVY_LOCK_HELD` for its
        process tree. Every test process is nested: the runner passes it
        straight through, so `with-heavy-lock` is not entered a second time, and
        the outer tree keeps the slot and the memory limit. The result is the
        same as before the passthrough, because a nested call would skip the
        lock on `HEAVY_LOCK_HELD`.
      - **Unwrapped** on a machine without the tool, or with the variable
        unset: the test processes take no slot, so they never queue and cannot
        lose the per-test bound to a slot wait. Such a run has neither a slot
        nor the 12 GB stop.
      - A full suite runs one at a time as `with-heavy-lock cargo nextest run
        …`, with no `HEAVY_LOCK_CLASS` set, so it takes the default exclusive
        class like other full runs.
    - **The verify gate's outer nextest run** (Issue #1248, v0.1.10). The
      `test-all-targets` gate runs `scripts/verify-rust-tests.sh`, which holds
      the gate's two commands (`cargo nextest run --all-targets`, then
      `cargo test --doc`, both with `-D warnings`). The gate id, its 3600s
      timeout and those commands are unchanged; only the caller changed.
      - Opt-in through `COMMANDAGENT_HEAVY_LOCK`. **Unset or empty**: the two
        commands run directly and the gate behaves exactly as before, so a
        checkout without the local tool needs no setup. The commands are run
        with `set -e`: a nextest failure stops before the doctests and keeps its
        exit code.
      - **Non-empty**: the value must name an existing executable file — a path,
        or a command name on `PATH`. It is never evaluated or word-split. A
        missing path, a directory, a non-executable file, a broken symlink, a
        shell builtin, or a string carrying arguments exits 126 and runs no
        `cargo`, so a broken setting can neither skip the suite nor run it
        unprotected. When the value resolves, `HEAVY_LOCK_CLASS` is unset (the
        default exclusive class) and both commands run under **one** acquisition
        of the tool, so the slot and the 12 GB stop cover the whole outer run
        while the per-test processes still pass through the runner.
      - The tool's path is never stored in the repository. The user sets
        `COMMANDAGENT_HEAVY_LOCK` in the CommandMate **server environment**, not
        in a gate or a brief. Do not wrap the `commandmate verify` call from the
        outside and do not add a `mutex:` to the gate: the server runs the gate
        in another process tree, and an outer lock plus a gate lock can
        deadlock.
  - Optional `sccache` compilation cache (opt-in, user decision 2026-12-02).
    `sccache` is not installed and not required: a plain `cargo build` or
    `cargo test` in a checkout without it stays zero-config and unchanged. The
    user, not the worker, installs it and edits the machine config; a worker
    only documents and reports it. A `rustc-wrapper` that names a missing
    command fails every cargo run, so the wrapper is never baked into the
    shared `/Volumes/SSD_NX/tmp/heavy-lock/cargo-config.toml` template; it is
    generated into each worktree at creation, only while it can work.
    - **Opt-in conditions (defined here only; `docs/dev/perf-notes.md` points
      to this bullet and does not restate them).** A worktree gets
      `rustc-wrapper = "sccache"` when `command -v sccache` succeeds at
      creation **and** `SCCACHE_WRAPPER` is not `off`. It is generated
      wrapper-free when `command -v sccache` fails **or** `SCCACHE_WRAPPER=off`.
      The generator removes any existing `rustc-wrapper` line first, so a
      re-run can neither leave nor re-add a stale wrapper.
    - Install `sccache` (`cargo install sccache` or a package manager) and
      confirm `command -v sccache` succeeds.
    - The user adds per-worktree generation to their own
      `/Volumes/SSD_NX/tmp/heavy-lock/install-worktree-config`; that file is
      outside the repository and the worker does not edit it. After the
      existing `target-dir` insertion, insert the key inside the same
      `[build]` table — never a second `[build]` header, which is a TOML
      duplicate-table error:

      ```bash
      # Removing first makes a re-run idempotent and lets the opt-out leave
      # no stale key behind.
      sed -i '' '/^rustc-wrapper = /d' "$W/.cargo/config.toml"
      if [ "${SCCACHE_WRAPPER:-on}" != "off" ] && command -v sccache >/dev/null 2>&1; then
        sed -i '' '/^target-dir = /a\
      rustc-wrapper = "sccache"' "$W/.cargo/config.toml"
      fi
      ```
    - Bound the shared cache on the SSD so it never fills the internal disk.
      These values are harmless when `sccache` is absent, so they may stay in
      the shared template's `[env]` table:

      ```toml
      [env]
      SCCACHE_DIR = "/Volumes/SSD_NX/tmp/sccache"
      SCCACHE_CACHE_SIZE = "20G"
      ```

      Cargo applies `[env]` only to processes it starts. A server started by
      hand from a shell that lacks these variables (or one that was already
      running) keeps its own cache location and size, so do not rely on
      `[env]` alone for a manual start (see the start procedure below).
    - `CARGO_INCREMENTAL` interaction: `sccache` does not cache incrementally
      compiled crates, and an explicit `CARGO_INCREMENTAL=1` can make the
      current `sccache` wrapper fail. Keep the shared config's
      `incremental = false` (or export `CARGO_INCREMENTAL=0`) for every
      cacheable build.
    - `cargo-zigbuild` compatibility: `rustc-wrapper` lives in the same
      `[build]` table, so
      `cargo-zigbuild clippy --all-targets --target x86_64-unknown-linux-gnu`
      runs through the wrapper too. Run it once and confirm
      `sccache --show-stats` counts the new compilations without a wrapper
      conflict.
    - Start the server with the cache settings in its own environment. When
      starting it by hand, pass both variables and stop any server that is
      already running first, because a running server keeps its original cache
      location and size:

      ```bash
      sccache --stop-server 2>/dev/null || true
      SCCACHE_DIR=/Volumes/SSD_NX/tmp/sccache \
        SCCACHE_CACHE_SIZE=20G sccache --start-server
      sccache --show-stats   # check Cache location and Max cache size
      ```

      Alternatively, do not pre-start the server and let the first cargo
      invocation launch it through `rustc-wrapper`, where the `[env]` table
      applies. A `SCCACHE_DIR` already exported in the parent shell overrides
      the `[env]` value, so unset it or make it match. `sccache --show-stats`
      must show `Cache location` under `/Volumes/SSD_NX/tmp/sccache` and
      `Max cache size` at 20 GiB; otherwise the wrong server is running.
    - Disable the wrapper on an existing worktree by regenerating its config
      with the opt-out, which removes the key for this generation:
      `SCCACHE_WRAPPER=off install-worktree-config <worktree>`. Then confirm
      `scripts/check-issue-worktree.sh <worktree>` reports
      `rustc-wrapper: not configured`. The opt-out is **per invocation**: a
      later regeneration without `SCCACHE_WRAPPER=off` adds the wrapper again,
      so pass it on every regeneration that should stay wrapper-free (or
      export it for the whole session). Do not add a second `[build]` header
      to remove it.
    - `scripts/check-issue-worktree.sh <worktree>` reports the configured
      wrapper on stderr: `<name> (found|not found)`. A bare command name is
      resolved through `PATH`; a value that contains a path separator is
      resolved relative to the worktree root (the parent of the `.cargo`
      directory), as Cargo resolves config-relative paths. The report is
      informational and never changes the check's exit code.
- When testing a mutant in a copy of the tree, run cargo from inside the copy,
  never with `--manifest-path` from the worktree (#976, 2026-11-06).
- Docker: remove each check image after its run and prune the build cache
  (`docker builder prune`); start Linux toolchain checks from the deps-first
  `ci199.sh` of L-133. Check `docker system df` and `df -h /` before long
  campaigns. In 2026-10 leftover images and cache filled the internal disk and
  made containerd read-only.
- Shell discipline for delegated sessions: one command per Bash call (no `;`,
  `&&`, `||`, `|`), and write files only with the editor tools, never with `>`
  or `>>`.

## 4. Engineering and product principles

- **Product direction** (2026-11-02): CommandAgent is a host for building
  services with 「安いモデルで、用途を絞り、検査済みの成果物を、費用を記録しながら
  作る」. Prefer work on per-run cost visibility and caps, easy external packs,
  host-side verification and completion judgement, and a small entry surface.
- **No overfitting** (2026-10-29, 「generalでの利用とし、過学習にならないように
  してください」): no fixes keyed to benchmark wording, file names or hidden
  tests; judge on held-out tasks; one fixed entry for every task; never weaken
  gates. Domain specifics stay in packs.
- **Working first, refine later** (2026-11-07, 「まずは動くものを作ることを優先し、
  使いながら洗練させていきましょう」): size verification to the stakes, keep the
  hard limits the user set, record non-critical findings instead of blocking.
- **Issue reviews**: verify every claim against the code with `file:line`
  evidence, analyze the root cause, sweep for the same class, update the Issue
  body itself (a dated review section; fix wrong lines in place) in Japanese,
  and file separately scoped bugs as new cross-linked Issues.
- **Demo assets are real recordings** (2026-08-20): never hand-drawn. Regenerate
  with `scripts/demo/` in a throwaway workspace with an isolated `--state-dir`;
  keep `tests/doc_drift.rs` in sync.

## 5. Generic-bench measurement conventions (2026-10, inactive)

Kept for reference if that work resumes; the current focus is the external
pack use.

- Prices per 1M tokens given by the user (2026-10-30): gemma4:31b-cloud on
  Ollama Pro 0.14 / cached 0.05 / output 0.40 USD; gpt-6-luna 0.10 / 0.01 /
  0.50 (reasoning billed as output); glm-5.3-flash:cloud 0.15 / 0.03 / 0.50.
- Every bench summary has a per-arm cost column. Tokens come from the
  `time_profile` event only. Recompute the OpenAI reference arm from `usage`
  at current prices, not from the recorded `cost_usd`. The cost goal compares
  face-value credits to 1.5x the reference arm, without dividing by 3.
- TypeSafe Jev may classify request text (never code or file contents); the
  key is `JEV_API_KEY` in `.env` and is never printed (2026-10-30).
<!-- commandmate-promote:begin op=b0f8f6d1-f26e-41ac-935e-1386ae4cc8d0 sha256=8e720e45b53b00e228fb44647aafddf254ee0ce8339e169ee34761498064876a -->
<!-- commandmate-promote:op=b0f8f6d1-f26e-41ac-935e-1386ae4cc8d0; item=1160ce08-f19f-4997-8196-113bf0c05aea -->
**CommandMate: 決定の記録**（仕様を変える決定・反映待ち）
- 項目: 1160ce08-f19f-4997-8196-113bf0c05aea v1・ブランチ: develop・差分の作成: 2026-12-02T15:27:22.213Z（承認は人が画面で行う）
- 書いたもの: Agent claude-2（2026-12-02T15:25:48.416Z）

決定（Agent の記録）:
```
codex が使用量の上限に当たったら、Rust のレビューは Claude（claude-5、judge ではない）が行う。Antigravity への依頼はユーザー経由
```
<!-- commandmate-promote:end op=b0f8f6d1-f26e-41ac-935e-1386ae4cc8d0 -->
<!-- commandmate-promote:begin op=08cdde2a-9338-487d-a7df-56c0c531afdc sha256=86e760bb83869b5f18d893edefa2325227c93c19edbea186f5a2921ba80448f1 -->
<!-- commandmate-promote:op=08cdde2a-9338-487d-a7df-56c0c531afdc; item=5f043ce9-8edf-45c8-97c3-95a8c06ca189 -->
**CommandMate: 決定の記録**（仕様を変える決定・反映待ち）
- 項目: 5f043ce9-8edf-45c8-97c3-95a8c06ca189 v1・ブランチ: develop・差分の作成: 2026-12-02T15:27:27.399Z（承認は人が画面で行う）
- 書いたもの: Agent claude-2（2026-12-02T00:29:47.509Z）

決定（Agent の記録）:
```
worker の Command Code が使えなくなったとき（上限・利用制限・繰り返すエラー）は、同じ worktree で worker を Claude Code に切り替えて続ける。契約・scope・verify・stop pattern は同じ
```

人が画面で確かめた引用（2026-12-02T15:27:27.296Z）:
```
Command Codeが利用出来なくなった場合はClaude Codeを使用するようにして下さい
```
<!-- commandmate-promote:end op=08cdde2a-9338-487d-a7df-56c0c531afdc -->
<!-- commandmate-promote:begin op=dd81fc2c-eb96-4f47-91c9-fdc14a937574 sha256=1b636e833bf1917930c19c9eb94a7e22af8f826523f65bcbc64ce7a6b625e81f -->
<!-- commandmate-promote:op=dd81fc2c-eb96-4f47-91c9-fdc14a937574; item=dd64796d-e66c-4435-9d6e-7e018d5115e8 -->
**CommandMate: 決定の記録**（仕様を変える決定・反映待ち）
- 項目: dd64796d-e66c-4435-9d6e-7e018d5115e8 v1・ブランチ: develop・差分の作成: 2026-12-02T15:27:37.146Z（承認は人が画面で行う）
- 書いたもの: Agent claude-2（2026-11-30T12:58:53.359Z）

決定（Agent の記録）:
```
スループットの標準：文書の Issue のレビューは judge、Rust は codex（milestone 判定では文書も codex が見る）。危ない Rust の Issue は着手前に Antigravity（ユーザーが送る）で落とし穴を洗い出す
```

人が画面で確かめた引用（2026-12-02T15:27:37.058Z）:
```
1〜5 おすすめで
```
<!-- commandmate-promote:end op=dd81fc2c-eb96-4f47-91c9-fdc14a937574 -->
<!-- commandmate-promote:begin op=bbd3c83c-a96c-4ecb-bae8-9ffb08eaffe8 sha256=b0a0cdef2e8b47523258cf3ffaea055c2adfe8268799ae47c6f245eb53fe1945 -->
<!-- commandmate-promote:op=bbd3c83c-a96c-4ecb-bae8-9ffb08eaffe8; item=3ecbde1c-b48e-4a3e-9d3b-bb7d4be4ba03 -->
**CommandMate: 決定の記録**（仕様を変える決定・反映待ち）
- 項目: 3ecbde1c-b48e-4a3e-9d3b-bb7d4be4ba03 v1・ブランチ: develop・差分の作成: 2026-12-02T15:27:49.301Z（承認は人が画面で行う）
- 書いたもの: Agent claude-2（2026-11-28T04:03:49.060Z）

決定（Agent の記録）:
```
When codex stops on the OpenAI filter during a review: resend the same brief once; if it stops again, route the same brief to judge claude-4
```

人が画面で確かめた引用（2026-12-02T15:27:49.215Z）:
```
codex に 1 回だけ送り直し、だめなら judge（推奨）
```
<!-- commandmate-promote:end op=bbd3c83c-a96c-4ecb-bae8-9ffb08eaffe8 -->
<!-- commandmate-promote:begin op=46f5b2fa-f73c-402e-8dcd-8dac56937bf5 sha256=71f725aa9a2f4bc958bcb04f3f44e1dc79047c1d7361a9c6d7648804f8a1029c -->
<!-- commandmate-promote:op=46f5b2fa-f73c-402e-8dcd-8dac56937bf5; item=8a2a5552-5ad9-4e6b-9af3-470ef9c2db26 -->
**CommandMate: 決定の記録**（仕様を変える決定・反映待ち）
- 項目: 8a2a5552-5ad9-4e6b-9af3-470ef9c2db26 v1・ブランチ: develop・差分の作成: 2026-12-17T15:50:24.136Z（承認は人が画面で行う）
- 書いたもの: Agent claude-2（2026-12-04T06:45:41.719Z）

決定（Agent の記録）:
```
autoYes は全セッション（worker 含む）24h・同じ停止パターンで入れる。読むだけの操作は自動応答で止めない（許可の一覧、または auto-yes と contract の denyPatterns）
```

人が画面で確かめた引用（2026-12-17T15:50:24.060Z）:
```
auto yesの設定を許可します
```
<!-- commandmate-promote:end op=46f5b2fa-f73c-402e-8dcd-8dac56937bf5 -->
<!-- commandmate-promote:begin op=2c4b5daa-7fed-403d-a3ec-82bd28179032 sha256=2417a1d65174742292b08d17ebb95419ea6e6c2e1980489d6f1de5ce202867be -->
<!-- commandmate-promote:op=2c4b5daa-7fed-403d-a3ec-82bd28179032; item=aa9d005c-8a68-4e94-ad91-2920c372749c -->
**CommandMate: 決定の記録**（仕様を変える決定・反映待ち）
- 項目: aa9d005c-8a68-4e94-ad91-2920c372749c v1・ブランチ: develop・差分の作成: 2026-12-17T15:50:42.104Z（承認は人が画面で行う）
- 書いたもの: Agent claude-2（2026-12-04T06:45:42.871Z）

決定（Agent の記録）:
```
Issue に着手する前に PM が本文（対象ファイル・完了条件など）を確かめ、足りなければユーザーへ伝える。本文の補いはユーザーが Antigravity に頼む
```

人が画面で確かめた引用（2026-12-17T15:50:42.022Z）:
```
着手する前にIssueの記載内容を確認し、記載内容が不足していれば教えてください。Antigravityに依頼します。
```
<!-- commandmate-promote:end op=2c4b5daa-7fed-403d-a3ec-82bd28179032 -->
<!-- commandmate-promote:begin op=898a59a8-0afa-40b1-acf5-db82d1abb39e sha256=54955b5431f0ee1855c2a85ee0d3781146e113af4c5153669efa645093da1a0d -->
<!-- commandmate-promote:op=898a59a8-0afa-40b1-acf5-db82d1abb39e; item=514896b4-862b-4961-8042-7f78bd38ba41 -->
**CommandMate: 決定の記録**（仕様を変える決定・反映待ち）
- 項目: 514896b4-862b-4961-8042-7f78bd38ba41 v2・ブランチ: develop・差分の作成: 2026-12-17T15:51:34.652Z（承認は人が画面で行う）
- 書いたもの: Agent claude（2026-12-05T03:49:10.630Z）

決定（Agent の記録）:
```
Antigravity を実験的に許可: scripts/agy-parallel.py で agy -p を並列に起動する（条件は docs/dev/parallel-dev-harness.md 1a）。改定は PR #1253（merge はユーザー、merge まで develop は禁止のまま）。PM へ運用化を依頼済み（2026-12-05）。ユーザーの発言「このリポジトリで許可したい。また、同時に複数依頼指定も良い。」「実験的にagy -p を直接複数起動する方法としたいです。」
```
<!-- commandmate-promote:end op=898a59a8-0afa-40b1-acf5-db82d1abb39e -->
<!-- commandmate-promote:begin op=ae2931b6-bc69-4285-97dd-4bd5ec7f91b5 sha256=7f4b0c0e31ab870cb0e40664ddd5c6e30a51fb85ed38369bd00ca5db0f688555 -->
<!-- commandmate-promote:op=ae2931b6-bc69-4285-97dd-4bd5ec7f91b5; item=0b173767-44da-4741-80ad-eb6fc12af2aa -->
**CommandMate: 決定の記録**（仕様を変える決定・反映待ち）
- 項目: 0b173767-44da-4741-80ad-eb6fc12af2aa v1・ブランチ: develop・差分の作成: 2026-12-17T15:52:50.806Z（承認は人が画面で行う）
- 書いたもの: Agent claude-2（2026-12-17T06:20:50.251Z）

決定（Agent の記録）:
```
開発ワーカーの同時の並列度は最大 5 本（12-15 の 6 本を置き換え）
```

人が画面で確かめた引用（2026-12-17T15:52:50.724Z）:
```
開発ワーカーの並列度を最大5まで増やしてよいです。
```
<!-- commandmate-promote:end op=ae2931b6-bc69-4285-97dd-4bd5ec7f91b5 -->
<!-- commandmate-promote:begin op=bc23c1a0-6f67-4ff9-ada4-1904e7259281 sha256=85064c88237da6a2ce18f7fbe313110de25732c9c2e9b4e31675b5a2e86d3dd7 -->
<!-- commandmate-promote:op=bc23c1a0-6f67-4ff9-ada4-1904e7259281; item=dcc633ee-dd41-4699-a036-9e8a22472c7c -->
**CommandMate: 決定の記録**（仕様を変える決定・反映待ち）
- 項目: dcc633ee-dd41-4699-a036-9e8a22472c7c v2・ブランチ: develop・差分の作成: 2026-12-17T15:58:32.801Z（承認は人が画面で行う）
- 書いたもの: Agent claude-2（2026-12-05T03:27:49.479Z）

決定（Agent の記録）:
```
対象ファイルの追加は、(a) assert を弱めない試験と manifest・digest の追記、(b) Issue 本文に呼び出し元として書かれ対象一覧に漏れた file に限り、PM が承認して後で報告する。仕様・セキュリティ・runtime・運用文書・gate・baseline は含まない（2026-12-05、ledger に記録）
```

人が画面で確かめた引用（2026-12-17T15:58:32.594Z）:
```
実行して良い
```
<!-- commandmate-promote:end op=bc23c1a0-6f67-4ff9-ada4-1904e7259281 -->
<!-- commandmate-promote:begin op=aff2ff16-04c0-4d3b-a58c-1cc3f12b6471 sha256=60806767bda9f124405b64127a98b9a0d2cf7e4d175122f36ac9941d6c098e3e -->
<!-- commandmate-promote:op=aff2ff16-04c0-4d3b-a58c-1cc3f12b6471; item=4abcf7a9-798a-4ab0-8dac-01c034461806 -->
**CommandMate: 決定の記録**（仕様を変える決定・反映待ち）
- 項目: 4abcf7a9-798a-4ab0-8dac-01c034461806 v2・ブランチ: develop・差分の作成: 2026-12-17T15:58:48.934Z（承認は人が画面で行う）
- 書いたもの: Agent claude-2（2026-12-05T05:21:43.623Z）

決定（Agent の記録）:
```
agy-parallel は不在中も PM が実行してよい。了承はまとめて 1 回でよい。独立レビューは Codex を使わず必要なら judge（PR #1253 b1942349 に反映、merge はユーザー）
```

人が画面で確かめた引用（2026-12-17T15:58:48.345Z）:
```
PMが agy -p を使用して実施するようにしてほしい
```
<!-- commandmate-promote:end op=aff2ff16-04c0-4d3b-a58c-1cc3f12b6471 -->
<!-- commandmate-promote:begin op=8be74281-d469-4318-adbc-a7e2200d2c97 sha256=b88e8f64b3ce9be745d8b7ac4c4e9104c93bb7e1c419d3245aa089f9ee262b6e -->
<!-- commandmate-promote:op=8be74281-d469-4318-adbc-a7e2200d2c97; item=61d902c7-f225-4cae-a9ff-ac0cec390257 -->
**CommandMate: 決定の記録**（仕様を変える決定・反映待ち）
- 項目: 61d902c7-f225-4cae-a9ff-ac0cec390257 v2・ブランチ: develop・差分の作成: 2026-12-17T15:59:03.519Z（承認は人が画面で行う）
- 書いたもの: Agent claude-2（2026-12-11T01:22:29.601Z）

決定（Agent の記録）:
```
PM が定期的（約20分ごと）に worker worktree の commit を直接確認し、管理が拾っていなければ督促する（管理 watcher の取りこぼし対策）
```

人が画面で確かめた引用（2026-12-17T15:59:03.445Z）:
```
私が定期的に worker の commit を直接確かめる -> これで
```
<!-- commandmate-promote:end op=8be74281-d469-4318-adbc-a7e2200d2c97 -->
<!-- commandmate-promote:begin op=8e0038be-a832-4cbb-bf32-3b1b49af9dd7 sha256=98a33fe4d0bb3fd3d0384017a9022f220aa705e6954c805d2a53194b0aec719f -->
<!-- commandmate-promote:op=8e0038be-a832-4cbb-bf32-3b1b49af9dd7; item=3f219f49-9ad3-4af1-af80-7a6859dd2ee3 -->
**CommandMate: 決定の記録**（仕様を変える決定・反映待ち）
- 項目: 3f219f49-9ad3-4af1-af80-7a6859dd2ee3 v2・ブランチ: develop・差分の作成: 2026-12-17T15:59:19.287Z（承認は人が画面で行う）
- 書いたもの: Agent claude-2（2026-12-14T03:19:40.595Z）

決定（Agent の記録）:
```
Antigravity（scripts/agy-parallel.py 経由の読み取り review）の回数上限を撤廃。v0.1.17・v0.1.18 の割り振りは今のまま
```

人が画面で確かめた引用（2026-12-17T15:59:19.209Z）:
```
Antigravity の枠の制限を無くします
```
<!-- commandmate-promote:end op=8e0038be-a832-4cbb-bf32-3b1b49af9dd7 -->
