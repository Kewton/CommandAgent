# Issue #1621 report (code phase)

Base: `f17a6a5e`; commits: `4c2781fd` (command-position fix), `309cbc02` (clippy `useless_format` in the new test), plus the code-fix-2 commit containing this report (branch `feature/issue-1621-bash-dot-after-absolute-cd-refused`).

## What changed

- `src/tools/bash/expansion_abs_path.rs`: `.`/`source` now marks `nested_shell` only in **command position** (still gated by `has_shell_argument`). Added per-simple-command command-position tracking (assignments, reserved introducers, prefixes, options, redirects as one unit including fd/`{fd}` and `<<-`/`<<`/`<<<`/`<>`/`>>`/`>|`/`>&`, `find -exec`, line continuations), shell-running wrapper detection (any preceding word with a listed basename, plus `find` + `-exec`), and command-position contexts for `( )`, `{ }`, `$( )`, backticks, `<( )`. Code fix 2: any COMMAND_INTRODUCERS word restores command position wherever it appears (fixes `if { :; } then . ./x; fi`, the `while`/`case`/`for ... then`/`do` forms, and `coproc N { . ./x; }`); `<<-` is one redirect operator; `&>`/`&>>` restore command position (undecidable between bash redirect and dash `&` + `>`). Unknown/fail-closed wrappers keep today's refusal. Quoted strings of other listed wrappers are not scanned.
- `tests/issue1621_bash_dot_command_position.rs` (new): Issue table rows, newly allowed `.`/`source` arguments, command-position refuse rows (P1/P2/go-code rows plus the 8 code2 rows), unchanged rows (including `ssh h ls .`, `watch ls . a`, `timeout 60 python -m sphinx . _build`, `su -c ". ./x"`, `watch ". ./x"`, `script -c ". ./x" f`, `. /tmp/venv/bin/activate`, `source /tmp/x`), rows refused even without the new rule (commented in the test: `refused_even_without_the_new_rule`, `A+=1`, `A=(1 2)`, `sh -c`, `bash -c` — they are not evidence for command-position parsing), existing refuse rows.
- `tests/bash_guard/issue1374_bash_expansion_abs_path.rs`: added `dot_and_source_are_shell_commands_only_in_command_position` (new cases only; no existing expectation changed).
- No production file outside `src/tools/bash/expansion_abs_path.rs`; no schema/event change; no guardrail baseline change.

## Verification (named/filtered tests, `-j 4`)

- `cargo test --locked --offline --test issue1621_bash_dot_command_position -j 4` @ code2 state: `test result: ok. 6 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s`
- `cargo test --locked --offline --test bash_guard -j 4` @ code2 state: `test result: ok. 323 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 3.06s` (includes issue1374 new test)
- `cargo test --locked --offline --lib tools::bash -j 4` @ code2 state: `test result: ok. 265 passed; 0 failed; 0 ignored; 0 measured; 7027 filtered out; finished in 12.04s`
- `cargo fmt --all -- --check` @ working tree: exit 0.
- Clippy follow-up: fixed `useless_format` at `tests/issue1621_bash_dot_command_position.rs:75` (`"grep src/f source file".to_string()`) in `309cbc02`.

First failures before the fix: new-test self-check initially failed on two probe rows — `grep /abs/x source file` used an absolute outside path that the read proof rejects independently (changed to `grep src/f source file`) and `>|f . ./x` exposed an index bug in `handle_redirect` (`|` after `>` was not consumed); fixed, then all tests passed. Code2 probe: the 8 new refuse rows all pass as refused after the three code2 fixes; no existing expectation changed.

## PR material / known limits

- Wrappers not in the explicit list (`rsh`, `screen`, `entr`, `npx -c`) followed by `.` now pass (documented limit).
- Prefixes `timeout`/`env`/`nice`/`nohup`/`sudo` keep ordinary commands refused as today (e.g. `timeout 60 python -m sphinx -b html <WS>/a . _build`).
- Quoted strings of `su -c`, `watch`, `script -c` are unchanged (pass today, remain pass); only `eval`, `trap`, `sh -c`, `bash -c` strings are scanned as before.
- Forms refused even without this rule (`$(. ./x)`, backtick, `<(...)`, `A+=1`, `A=(1 2)`, `eval`, `trap`, `sh -c`, `bash -c`, alias) are not evidence for command-position parsing.

## Hash pins

No hash pin names a changed file: `tests/fixtures/management.sha256` has no `src/tools/**`/test entry; `tests/corpus/apps/bash-expansion-abs-path/source-manifest.json` only mentions the source files as `owner` and hashes `fixtures/cases.jsonl` (unchanged); no `provenance.json` or `*.sha256` names these files. All pins remain matching.

## Scope

Changed/created: `src/tools/bash/expansion_abs_path.rs`, `tests/issue1621_bash_dot_command_position.rs`, `tests/bash_guard/issue1374_bash_expansion_abs_path.rs`, `.commandmate/plan-1621.md`, `.commandmate/report-1621.md`. No push/PR/merge.
