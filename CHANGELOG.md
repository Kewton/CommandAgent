# Changelog

All notable changes to CommandAgent will be documented in this file.

The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.30] - 2027-01-02

### Changed

- **Options written after the goal are now refused** with exit code 2 instead of being taken silently as goal text, for example `commandagent "<goal>" --offline` or `commandagent --doctor foo --offline`. This includes safety options. Write the options before the goal; text after `--`, quoted text and unknown words that start with a dash stay goal text. (#1633)
- **`generic` runs are judged by the files they created or changed.** A page that was in the folder before the run no longer lets a run that built nothing end as `full_success` with exit code 0. When only such older files would satisfy the request, the run prints `warning: request_already_satisfied` and ends as failed. A change to one part of an application is judged together with the files it is joined to by name; a file the run creates is not joined to older files. The check of the content itself is unchanged: for languages other than JavaScript, TypeScript and the C family it accepts a changed file on a few words, so read the result yourself (#1689). Running the recovery plan that a failed run names with `--run-ultra-plan` also counts what that run left, as long as the plan and the files are unchanged. The comparison adds about 1 second to a run in a folder of 1,000 files and about 13 seconds at 19,900 files; above 20,000 files or 256 MiB only the files written by the file tools count. (#1635)
- **Bash: some commands that ran before are now refused.** (1) When the first word is known only at run time (a variable, a default value or a command substitution), the text behind it is now read too, and a static path in it that leaves the workspace is refused. When the command itself writes the name in one of the forms that the CLI reference lists, it is judged as if the name stood there. A value that comes from the environment or is made while the command runs cannot be read. Inside `bash -c` or `eval`, a `-c` value that contains `../` can be refused even for an ordinary program such as Python, when the name of the variable does not say which program it is and its value is not written as plain text. (#1667) (2) A command over a size limit is refused with the reason that it is too long or nested too deeply: 384 KiB outside heredoc bodies, 128 KiB of heredoc bodies given to a program, 128 nested heredocs, or 256 brace groups in one word. With `--workspace-scope container`, so is a command with more than 128 `cd` that can also delete, move or change the rights of files. (#1674) (3) More spellings of a command that lists environment variables are refused, with the same limits as before. (#1662) The limits of the check are in `SECURITY.md` and the CLI reference.
- `--workspace-scope container`: `rm -rf` of a target that can be read completely and is neither the workspace root nor a protected place now runs, as `rm -fr` already did. Only a plain `rm` call outside quotes, loops and the text of another program is meant; other forms stay refused. (#1676)
- CommandInfer: with a key, a chosen model and a chosen context budget, the start no longer asks the server for its models, and `--doctor` reports the probe as skipped. With a server that needs no key, the context budget is then not compared with the limit of the server. (#1677)

### Fixed

- Bash: a very long or deeply nested command no longer stops CommandAgent; it is refused and the run goes on. (#1674)
- Bash: a word such as `local` as a part of a path, `echo` of a simple variable after `do` or `then`, and brackets in the heredoc of a single `python3` command are no longer refused. (#1675)
- python-cli, data and ingest: Next.js page files in the folder no longer block a correct result, and no longer count as its implementation. (#1634)
- CommandInfer: a saved plan that needs no model, or whose file has an error, no longer waits for the server. (#1638)
- REPL: after `/provider` changed only the executor, `/plan-steps` shows, records and sends the same planner model, and shows its source as `default:planner`. (#1639)

### Security

- Linux: when provider keys are in the environment, the command line and the GUI server now take them out at the start and run themselves again without them, as on macOS. The keys are then held only in memory. In that case the start stops with a reason, and runs nothing, when `/proc` is missing, when the started file cannot be confirmed as this program (for example when started through the dynamic loader), or when its path contains a backslash or a newline. A start without keys does not change.
- The limits of these checks are in `SECURITY.md`.

## [0.1.29] - 2027-01-01

### Added

- Bash: the time limit of the model's Bash command (180 seconds by default) can be set with `--bash-timeout-secs`, `COMMANDAGENT_BASH_TIMEOUT_SECS` or the preset key `bash_timeout_secs`, in this order. A command never runs past the time left for the step, and the timeout message says which limit applied. The description of the Bash tool now names the limit, also in a default run. (#1661)
- `COMMANDAGENT_COMPATIBLE_RETRY_REASONING_EFFORT` gives the one request after a reply that was cut off at the output limit a lower reasoning effort (executor, OpenAI-compatible transport). Without it nothing changes. (#1658)

### Changed

- **Bash: some commands that ran before are now refused.** The path check now reads command text that `sh -c`, `eval`, `trap`, `xargs`, `find -exec` and similar tools hand to a shell. It refuses a static path in it that leaves the workspace, for example `bash -c 'cd .. && ls'`. It also refuses a text that it cannot read (such as an unclosed quote or `$'...'`), a text nested more than 4 levels deep, and a relative path after a `cd` to a folder it cannot determine. The refusal says which path or reason it was. Use paths inside the workspace, or run the command directly instead of through a quoted text. This check is one layer and not a full sandbox; its limits, including commands whose first word is known only at run time (#1667), are listed in `SECURITY.md` and the CLI reference. (#1630)
- `--workspace-scope container`: a script of the workspace can be called as `[cd DIR &&] bash|sh FILE [ARGS]`; it runs like `./FILE`. `bash gen.sh` without a `/`, which ran under the ordinary confinement, now runs relaxed. The content of the script is not checked. A refused shell form says why and how to go on. Three such refusals in a row (a command with a shell name; `source`, `.`, `eval` or `alias` refused as shell text; a script that the scope refuses) stop the run even when their wording differs, so some runs stop earlier than before; no series of refusals stops later. (#1660)
- A command that is refused only because it lists environment variables no longer counts toward the limit of three dangerous commands. Such refusals stop a run after three in a row or eight in all, so runs that ended at the third listing can now go on. The commands stay refused. (#1662)
- Reading files after a write no longer ends a run as completed; only a reply without a tool call does. A model that only repeats reads after a `Write` or `Edit` gets one hint, and then the run ends at an existing limit, is not reported as completed, and exits with a non-zero code. Some small runs need one more turn. (#1659)

### Fixed

- A reply that was cut off at the output limit is no longer accepted as the final answer. The model is asked again; the run stops after two such replies with no work in between, or five in a session. A retry that carries waiting feedback is recorded as `repair`. A server that reports neither a finish reason nor token counts gives nothing to recognize such a reply by. (#1658)
- `--workspace-scope container`: a `Read` of a path that does not exist no longer ends the run. The model gets the same guidance and the same limit for repeated misses as in the ordinary scope. (#1656)
- `--workspace-scope container`: `Read` opens the saved output of its own session, in bounded parts, and a refused record path goes back to the model, counted with the run's path refusals, instead of ending the run at once. (#1657)

### Security

This release strengthens several checks. Updating is recommended for everyone.

- Bash: a command that names a credential file such as `.env` is now refused in the same way when the name is inside text handed to a shell (`sh -c`, `eval` and similar tools). Some commands that ran before are therefore refused, for example `bash -c 'test -f .env'`; a tool that joins its words, such as `eval`, `watch` or `parallel`, can also refuse a mere mention of the name.
- A part of a registered credential value, 16 characters or longer, is now replaced with `<redacted>` in tool output and reports, not only the whole value. Ordinary settings such as a URL are still matched as a whole, except for the parts of a URL that can hold a secret.
- Linux: other processes of the same user can no longer read the environment and memory of a running CommandAgent, unless they are privileged. A debugger of the same user can therefore no longer attach to it, and it writes no core dump.
- A relative `KEV_BLOB_DIR` is now taken from the folder where CommandAgent was started and made absolute, so it is protected like an absolute one.
- The limits of these checks are in `SECURITY.md`.

## [0.1.28] - 2026-12-30

### Added

- **`--workspace-scope container`, for use only in a disposable container.** With it, Bash, Read, Write and Edit can use paths outside the workspace; relative paths still start at `--cwd`. Bash is relaxed only for commands that can be read completely; any other command keeps the ordinary checks. Refusals for destructive commands and credential files stay, only the command line can turn it on, and the run record says that it was used. Child commands also get the proxy, `PIP_*` and `UV_*` variables, and passwords and tokens in them are hidden in the output and the records. Without the option nothing changes. In such a password, write a space as `%20`; one that contains both a raw space and `://` may be shown in part. The other limits are in the CLI reference. It has not been run with a real model. (#1624)

### Changed

- REPL: confirming a Gate 1 card now lets that run read and write inside the workspace and run verification commands (`read,write,bash:verify`), the same scope as the GUI. Before, the first write was refused without `--yes`, so the README Quickstart failed. The card shows the scope, and a narrower `--allow` is never widened. When a tool is refused outside the granted scope, the next action is now `approval_required` instead of `elevated_model`; update scripts that read this value. (#1601)
- REPL and GUI: a request whose profile and intent are clear but whose task family is not now reaches Gate 1 as unmeasured instead of being refused. In the REPL, a refusal shows its reason, the words that were read and working next steps, and is recorded as a new event, `route_refused`. (#1622)
- With `--yes`, a first start in a terminal goes straight to the REPL and does not ask the setup question. (#1600)
- CommandInfer: with no model chosen, the served model is now picked before anything is displayed. If the server is not ready, a saved plan that needs no model, and an error in a plan file's content, can therefore wait for it first (120 seconds by default). Other providers do not change. (#1631)
- Release: a tag now runs the terminal (PTY) tests first, and no archive or GitHub Release is built if they fail. Publishing to crates.io is manual and is not covered. (#1600)
- README demos were recorded again with 0.1.28 and the current confirmation; the README states the build, model, verdict, and attempts for each. (#1611)

### Fixed

- REPL: a new request is accepted after a finished run in the same session. It gets its own card, confirmation and run directory. With `COMMANDAGENT_EVAL_EVENTS` set, only the first run writes to that file. (#1607)
- REPL: the next start no longer fails with "persisted boundary session has no terminal evidence" after a confirmed run. (#1602)
- REPL: a very short request, or a card or confirmation that cannot be recorded, no longer ends the session. (#1617)
- CommandInfer: a model chosen by preset, flag or `/model` is now also used for planning and routing, where the first served model was used before. This was not checked against a real CommandInfer server. (#1631)
- Bash: `.` as an argument after `cd <absolute path inside the workspace>` is no longer refused, for example `cd <workspace> && ruff check . --fix`. (#1621)
- python-cli: a working program is no longer judged failed because a model repair created the entry file without the executable bit. A symlinked entry file without that bit now fails, because CommandAgent no longer changes the mode of the link target. (#1599)
- python-cli: C1–C4 now run for the accepted layouts (`cli/main.py` unchanged, plus `src/<package>/main.py`, `src/<package>/__main__.py`, module and `[project.scripts]` console entry points) and `full` requires recorded evidence that all C1–C4 ran and passed together with the simpler behaviour probe not failed. Any check that did not run prevents full and names `required_check_not_run:<card id>`; README reading is shell-free with structural comment/output rules, unreadable examples are shown, frozen bindings are run-scoped (same run for auto-recovery), and evidence is read from both `evidence/` and `.commandagent/evidence/`. Request output examples are checked too, and CLI kinds the simpler probe cannot pass stay non-full as a documented limit tracked in #1618. (#1616)
- For python-cli and cli, `run_stop` and `summary.md` carry the verified completion contract, and `--runs` shows `full` instead of `partial` for a run that verified its completion contract and ended `full`; other profiles and a run that was not `full` do not change. (#1616)
- `--allow` without `write` now also stops CommandAgent's own workspace writes: scaffold, manifest/config repair, entrypoint chmod, dependency setup, hook restore, compile rollback and recovery source synchronization are refused, emit `host_write_suppressed` once per path and trigger, and leave required files missing or invalid so the run ends non-full instead of looping. `.commandagent/`, `.anvil/` and run records stay writable; files left by verification commands and probes remain outside the boundary; headless runs with neither `--allow` nor `--yes` keep the legacy permissive host-write behaviour (known limit). (#1609)
- Next.js create: the Gate 1 card and final verdict now read one profile-level required-checks decision. Browser route and interaction checks are required by default for wordless app requests, only an exact final closed static shape drops `interaction_state`, and a required check that did not run can no longer earn `full`. Static screen-only evidence is written to the separate `browser-screen.json` file, recovery uses the recorded original intent, and overlays keep the base profile checks. The browser checks need Playwright (`/setup-interaction-probe`); without it the run ends `partial`. `--plan-run` and `--run-plan` can run one more production build at the end. (#1610)
- REPL: a run that ends `full` now shows `✓ final acceptance full_success`; before, the line had a cross although the run had passed. (#1651)
- CLI/GUI: panic, argument and final error text on the terminal is redacted like the records, a fixed sentence is printed when redaction is not available, and other terminal output is unchanged; limits are in `docs/dev/panic-boundaries.md`. (#1613)

## [0.1.27] - 2026-12-26

### Changed

- **`release_ready` and `next_action: "none"` now appear only when assurance is `full`.** Before, `--ultra-plan-run` could report them with `reduced` or `static` assurance, or after a declared verification had failed. A successful `partial` run now reports `partial`; successful `reduced`, `static` and other runs report `not_checked`; all of them set `next_action: "run_acceptance_or_review_changes"`. A failed or interrupted process lowers `release_ready` to `failed`, and `none` or `run_acceptance_or_review_changes` to `fix_command_failure`. Other values are kept. A force-stopped run with no final event reports `next_action: null`. JSON keys and event names are unchanged. Automation that waits for `next_action == "none"` should gate on `assurance == "full"`. (#1588)
- python-cli: programs built with this profile are asked to include a usable `--help`. (#1587)

### Fixed

- python-cli: a working program that needs one input file and has no usable `--help` is no longer judged failed. It ends `partial`, as not checked, when two sample runs exit 0 with different, non-empty output. Such a run can now exit 0 where it exited 1 before, so gate on `assurance`, not only on the exit code. An unchecked result never becomes `full`. (#1587)
- CI: the step that looks for key-shaped values in changed files had checked no file and still passed. It now reads every changed file, and fails when the file list cannot be computed or a finding is not on the reviewed list of test values. (#1580)
- Tests: time limits in the stage wall-clock tests and waits in the GUI smokes are now much less likely to fail by chance on a busy machine. The session-index smoke records what is needed to find the cause of a remaining rare timeout. (#1536, #1589, #1537, part)

### Known issues

- python-cli: when a repair creates the entry file, it can lack the executable bit, and a working program is then judged failed. This was already so in 0.1.26.

## [0.1.26] - 2026-12-25

### Added

- `--verify-cmd` (repeatable) and the preset key `verify_commands`: verify an existing repository with commands you declare. They run before the first provider call as a baseline and again on the final tree. Zero executed tests is not a pass. In this release a passing declaration never gives `full`, because changes that weaken existing tests are not detected yet: assurance stays `reduced` (or `static`). Exit code 0 means every declared command exited 0, not that the change is accepted. Gate on `assurance`, not on `next_action`. (#1515, part)
- CommandInfer: when a preset declares it, CommandAgent reads the served model and `max_model_len` once at startup and picks a context budget that fits. `--init-config` can write that preset. (#1516)
- CommandInfer and other on-demand `openai-compatible` servers: a bounded, cancellable wait while the model is loading. It is on for a declared CommandInfer (120 seconds) and off otherwise; set `cold_start_timeout_secs` in the preset. `--chat-retries 0` turns it off. (#1508)
- GUI server: `--runs-root` and `--bench-root` choose where run records and bench data are read. When they are absent the pages show an empty state. (#1200)

### Changed

- **The Gate 1 card in the CLI is now English by default.** It is Japanese when the first non-empty value of `LC_ALL`, `LC_MESSAGES`, `LANG` starts with `ja`, or with `--lang ja` or `lang = "ja"`. Environments with `LANG=C` or `C.UTF-8`, common in CI, containers and SSH, change from Japanese to English. (#1518)
- CommandInfer: an `openai-compatible` preset whose `base_url` uses `${COMMANDINFER_BASE_URL}` counts as declared. A `context_budget` larger than the served `max_model_len` is now an error at startup, and a loopback server gets a 600-second chat timeout unless you set one. (#1516)
- README, guides and `--help` introduce four standard terms (Approval, Stack Template, Verification Status, Admin Policy) and say who the product fits. Flag names, JSON keys and exit codes are unchanged. (#1509, #1517)
- GUI server: `score-time.svg` answers 404 instead of 500 when the map file is missing, and `/api/runs` answers an empty list instead of 500 when the records are absent. (#1200)
- Repository: the maintenance scripts and the data that tests read no longer depend on the internal archives. The archives themselves are unchanged. (#1200, phases 1 and 2)

### Fixed

- python-cli: the behaviour probe supplies values for required options and arguments shown in the program's own `--help`, so a correct program no longer fails. When no valid value can be derived the result is `partial`, not a pass. (#1563)
- Rust 1.101 clippy findings, and a config test that could fail by chance. (#1569, #1532)

## [0.1.25] - 2026-12-24

### Added

- GUI: Trials can run on an OpenAI-compatible endpoint such as vLLM or CommandInfer. The operator pins it when the GUI server starts with `--openai-compatible-base-url`, and optionally `--openai-compatible-api-key-env` and `--openai-compatible-context-budget`. The browser cannot choose or change the endpoint, Gate 1 shows it and binds it into the confirmation, and the key value is not accepted over HTTP or shown. Without the base URL flag nothing changes. (#1137)

### Changed

- GUI: session polling runs only while the page that shows the session is visible, and the monitor reuses its last ETag when it reconnects. (#1507)
- python-cli: one function decides the program location, from the request and the existing project only, and the contract, scaffold, pending list, repair targets and README check all use it. A name in the request that conflicts with an existing program asks for a correction. (#1541)
- GUI dependencies: Next.js 16.5.3 and `semver` 7.8.6, which clear the known advisories. (#1506)

### Fixed

- GUI: Gate 1 accepts an ordinary request without a registered family term, as unmeasured, for the six registered profile and intent pairs. Rejections now say how to fix the request. (#1501)
- GUI: a follow-up request after a successful Trial runs instead of stopping with "UltraPlan must have 2-8 phases". The history shows each run of a session separately. (#1502)
- GUI: the Trial screens no longer show misleading results for the behaviour probe, changed files, timing and Recovery. A value that was not recorded is shown as unrecorded instead of 0. (#1505)
- python-cli: the behaviour probe passes a required `--pattern` option when the request names it, so a correct program no longer fails the built-in sample. (#1503)
- Next.js: a setup step that owns config files such as `postcss.config.js` together with `package.json` keeps them, so plan admission no longer fails three times. (#1504)
- Planner: a later phase that would overwrite a check script registered by an earlier phase is sent back for correction within the existing three attempts, instead of ending the run. (#1540)
- python-cli: a working program is no longer judged an unfinished scaffold only because a usage example in its documentation contains "hello world". Other markers such as `TODO` still count wherever they appear. (#1542)
- python-cli: plan shaping keeps the output that a setup step owns. (#1539)
- GUI: before a follow-up request runs, the person chooses whether only named files or any file in the work folder may change. When it ends, the host compares the changed files with that choice, reruns the pinned checks and shows the verdict; without a verdict the session is shown as pending, never as a success. Sending a follow-up proposal again replaces the pending one, and confirming the older hash is refused with 412; before, the second proposal was refused with 409. (#1538)
- python-cli: the README check during a step accepts `python3 -m <module>`, `PYTHONPATH=src` in front of it, and a console script from `pyproject.toml`, when they start the resolved program. Before, a follow-up that only asked for a README example failed although the README was right. The repair text now names the accepted forms. (#1559)
- Follow-ups: a follow-up that did not change what it was asked to change is no longer reported as passed. The edit step waits for a real change and then runs until the model says it is done, instead of ending after its first edit, and the host verdict needs a change: at least one named file, or any file when any file is allowed. With any file allowed, a change to another file still counts, so the result lists the changed files. A follow-up that only asks to check something therefore ends as "nothing changed", not as passed. Both phases tell the model not to create check files that were not asked for, and a planning retry after an empty reply keeps the request, its permission and its targets. (#1561)
- Next.js: a verify command that performs setup, such as `npm install`, is sent back to the planner within the existing three attempts instead of ending the run later. (#1550)
- Next.js: when several route files match a request, the API contract check uses the one Next.js would serve, so an app with `todos/reset/route.ts` next to `todos/[id]/route.ts` is no longer reported as failed. (#1549)
- A final acceptance repair no longer ends after a read-only or compile-only command before anything has changed, and the model and the saved repair text keep the last line of a Python traceback. The repair, turn and time limits are the same. (#1551)
- A server that a host-run command started in the background is stopped when that command ends, so a leftover `next dev` no longer holds its port and blocks the next run. Without a terminal, the busy-port message now says what to do. (#1552)

### Known limitations

- python-cli: a request that names two modules (for example `wc.py` and `utils.py`) asks for a correction. While two programs exist, the final repair continues until the model says it is done. (#1541)
- python-cli: some correct programs can still be judged unfinished, for example a source that starts with a byte-order mark. (#1542)
- A wrong check written on a setup step stays required and can fail the plan. (#1539)
- The terminal `/directive` has no file selection and always allows any file, as does "any file" in the GUI. If such a documentation request also rewrites the program, the follow-up still passes when the pinned checks pass; the result lists the changed files. A change made after the follow-up accepted its work but before its process ended is not seen. After a server restart or a run that died, the work folder stays locked until the Recovery procedure is followed. (#1538)
- A follow-up whose edit is finished and correct can still be reported as failed, when the model keeps checking its work until the progress limit, or when a check command it wrote is malformed. The reason names the cause. (#1561)
- With automatic Recovery turned on (off by default), a follow-up that allows any file can still pass without the requested file changed, when a check failed and Recovery changed another file. (#1561)
- python-cli: a working program can still be judged unfinished when its text contains a word such as "TODO" or "placeholder", even in documentation. Only "hello world" in documentation is exempt. (#1542)
- python-cli: the behavior probe supplies a value only for a required `--pattern` option. A working program with another required option can fail the probe. (#1503)
- A process that leaves its command's process group, for example with `setsid`, is not stopped. (#1552)
- Next.js: a catch-all route such as `[...slug]` that would match several URL segments is still not treated as a match. (#1549)

## [0.1.24] - 2026-12-23

### Added

- Config: presets accept `ollama_host`. The Ollama host is taken from `--ollama-host`, then the preset's `ollama_host`, then `http://localhost:11434`. `--init` and `--init-config` write `ollama_host` when Ollama was detected at a non-default host, so the next start uses it. Values with credentials, a query or fragment, a scheme other than http(s), or over 2,048 bytes are refused without echoing the value. (#1457)

### Changed

- Bash: a very long line between short lines is no longer dropped whole. The head/tail excerpt and the 4,000-byte history cut keep part of it on each side, and the marker names the cut line with the bytes kept and omitted; `sed -n` line numbers still match the saved file. Output where every line fits the budget is unchanged. (#1483)
- Kev: with Kev on, a Bash result is scrubbed once before Kev, the blob and the fail-open cut all use it, and the fail-open cut uses the workspace's redaction marker. A single long output line without newlines now reaches the model with its head and tail. (#1482)
- REPL: `/detail` on a pending Gate 1 card adds a note when `/model` or `/provider` changed since the card was shown: which roles changed, that approval will be refused, the current settings and how to recover. Without a switch the card is unchanged. (#1455)

### Fixed

- Directives: `/confirm-directive` now refuses to continue when the model or provider changed since the pins were recorded, as Gate 1 approval already did, and Gate 4 `/pack` carries the current pins into the new card. (#1454)
- Directives: after a restart, a `/directive` round that was recorded but never confirmed no longer enters the next round's history or makes the next preparation fail. The history is built only from rounds with a run record; damaged session files from older versions are read without being rewritten, and inconsistent run records fail closed. (#1479)
- `--doctor` / `/doctor`: the opt-in Kev / `request_pattern` reachability check honours `--offline` and does not connect to a non-loopback endpoint. (#1456)
- REPL: `/provider anthropic --save` works when a preset is active. (#1463)
- Tests: `--init-config`'s `0600` mode and symlink refusal are covered by tests (#1458), and the #1473 spill-read test no longer depends on the temporary directory's name (#1484).

## [0.1.23] - 2026-12-22

### Added

- Bash: when output is truncated, the full scrubbed output is saved in a per-session directory outside the worktree (directory `0700`, files `0600`, symlinks not followed; at most 4 MiB per file, 64 MiB and 256 files per session), whether Kev is on or off. The result tells the agent which lines or bytes were omitted and how to read them (`sed -n 'A,Bp' <path>`, `grep -n`), and that guidance survives the 4,000-byte history cut. Results that the history layer cuts between 4,000 and 24,000 bytes are saved the same way, up to 192 files per session. The directory is removed when the session ends; set `COMMANDAGENT_KEEP_SPILL=1` to keep it. A command that names this session's saved directory may only read it (`cat`, `head`, `tail`, `sed -n`, `grep`, `wc` and pipes of these); anything else that names it, even `echo <path>`, is refused. Kev blobs move into the same directory. (#1416, #1473)
- Providers: transient errors (a failure during the stream, a dropped connection, a timeout, 429, 500, 502, 503, 504) are retried at the loop level up to two times, after 1 and then 2 seconds, within the step and run time limits. Streams that fail after the first chunk are retried too, discarding the partial reply; in a REPL that streams to the screen a line says so. Permanent errors are not retried, and `--chat-retries 0` turns the loop-level retry off. New events `provider_transient_retry` and `provider_transient_retry_exhausted`. (#1418)
- Minimal loop: a guard for a Bash command that keeps failing with nothing changed in between (no edit, no workspace change, no successful command). The second identical failure runs with a notice; from the third the command is not run and the agent gets a typed refusal. When the failure comes from a missing program or module, the texts say that running it again will not help instead of asking for a code change. The same error repeated three times across different commands gives an advisory only. The guard is off when Kev is on (Kev has its own) and with `COMMANDAGENT_REPEAT_FAILURE_GUARD=off`. New events `repeat_failure_guard` and `repeat_error_advisory`. (#1419)

### Changed

- Bash: truncated output keeps its first 8,000 and last 16,000 bytes per stream instead of only the first 24,000, with a marker line naming the omitted lines and bytes. Output without line breaks is cut on UTF-8 character boundaries. Kev's fail-open truncation uses the same rule. (#1415)
- Kev: with Kev on, a Bash stream over 128,000 bytes keeps up to 42,000 bytes from its start and up to 86,000 from its end, instead of only the first 128,000, with one marker line between them. Kev's guidance line numbers match the stored blob. (#1475)
- Kev: a Bash command that Kev refuses before it runs (`HardBlock`) now counts as a recoverable failure, so a plan step with a refused command is not recorded as completed and later reads alone do not confirm completion. (#1474)

### Fixed

- Bash: a command whose output exceeded 64 KiB on stdout or stderr stopped and failed with a timeout. Both streams are now read while the command runs, and each keeps at most 8 MiB (the first and last 4 MiB) with a line saying how many bytes were dropped. Timeout and cancel behave as before and return the output read so far. Other callers of the same process runner (git state, the Kev diff hash, the changed-file list, the `python_cli` probe) report a failure instead of using a partial capture. (#1472)

## [0.1.22] - 2026-12-20

### Added

- Providers: Anthropic is a built-in provider (`--provider anthropic`, `--planner-provider anthropic`, preset `provider = "anthropic"`) using native tool calling through the Messages API. The key comes from `ANTHROPIC_API_KEY` in the process environment or `~/.commandagent/credentials.env` (a workspace `.env` is not read) and is registered for secret scrubbing. There is no default model, so `--model` is required; `--think`, `--api responses` and a run budget are refused before anything is sent. HTTP redirects are not followed, and error text and eval events redact the key before truncating. `--doctor` checks the key and reachability (skipped with a warning under `--offline`), `--init` detects the key, and the REPL accepts `/provider anthropic`. Streaming is not included. As with OpenAI and Gemini, `--offline` does not block sending to the provider. (#1367)
- Distribution: release builds add `aarch64-unknown-linux-musl`, so `install.sh` and the Homebrew formula cover Linux on ARM64, and the guide documents WSL2. (#1369)

### Changed

- Gate 1: the CLI confirmation card follows the language setting (`--lang en|ja` or the top-level `lang` key in `config.toml`), including the draft card for fix and investigate work. (#1146)
- CLI help: `commandagent --help` starts with a Quick Start section (`--provider`, `--model`, `--preset`, `--no-preset`) followed by the actions, with `--init`, `--doctor` and `--prompt` first; `commandagent -h` shows only these seven basic options and points to `--help` for the rest. Flag names, defaults, conflicts, exit codes, completions and the man page descriptions are unchanged; only the order of the man page options changes. (#1368)

## [0.1.21] - 2026-12-20

### Added

- REPL: plain-text requests that fit no registered profile type go through a generic route when the request carries no profile or family evidence and the classifier answers that no candidate applies, or when there is no deterministic candidate. Gate 1 confirmation is still required, and the result is shown as an unmeasured completion (generic), distinct from full acceptance. An explicit non-generic profile never falls back to generic, and classifier errors, invalid answers and unregistered candidates still stop as before. (#1363)
- Gate 1: in a TTY, `y`, `yes` or a bare `/confirm` approves the card on screen without typing its hash. An empty Enter only repeats the guidance and `n` cancels. The shorthand is refused for typed-ahead or multi-line input, in strict confirmation mode and when stdout is not a TTY; `/confirm <hash>` works as before. (#1364)
- Gate 1: in a non-strict interactive TTY the card is a compact view of at most 15 lines (request, work kind or profile, writable workspace, planner and executor models, required-checks summary, pinned pack with any stale warning), and `/detail` prints the full card, including the complete hash, while confirmation is pending. `COMMANDAGENT_STRICT_CONFIRM=1` and non-TTY output keep the full card, the transcript keeps the full card, and secrets are redacted through the same final sink. (#1365)

### Changed

- REPL: `/model <id>` and `/provider <name>` also switch the planner and classifier roles that inherit from the executor (explicitly set roles are kept), and take effect only after the new client is created. `/model` without arguments shows the current values and loopback candidates. `--save` rewrites one key in the owning `config.toml` (or creates one under home) with a lock and an atomic swap; it writes nothing and prints a snippet when a related file contains `${`, and on platforms other than macOS and Linux with glibc (the `x86_64-unknown-linux-musl` build prints the snippet). Gate 1 approval now refuses a card whose recorded planner or executor provider and model no longer match the configuration. The internal "D-3c" label is removed from the Gate 1 guidance. `toml_edit` becomes a direct dependency (already in `Cargo.lock`). (#1366)

## [0.1.20] - 2026-12-20

### Added

- Onboarding: `commandagent --init`, and a bare start on a TTY with no configuration, run an interactive first-run setup. It probes local providers (Ollama, LM Studio and others) in parallel with a 1.5-second limit, reads a remote API key with hidden input into `~/.commandagent/credentials.env` (`0600`, created only when absent, an existing store is never touched) or prints the `export` steps, never rewrites an existing `config.toml` (it prints a snippet instead), creates files without overwriting and prints manual steps where that is not possible, sends nothing to non-loopback hosts under `--offline`, and only describes CommandKev. (#1359)
- Diagnostics: `commandagent --doctor` and `--doctor --json` report `environment.os_sandbox`, whether the OS sandbox backend (macOS Seatbelt / Linux Landlock) is available, as `pass`, `warn` or `fail` according to the `--sandbox` mode, without creating files or changing the sandbox; an opt-in `provider.kev_reachability` check runs only when CommandKev is enabled, after the same run-budget refusals as the provider checks, with a 5-second cap and without echoing the URL. `schema_version` stays `"1"`. (#1362)

### Changed

- Configuration: `commandagent --init-config` adapts the template to the environment. When it detects a loopback Ollama or LM Studio (only the `--ollama-host` / `--lm-studio-host` endpoints; CommandInfer and vLLM environment hosts are not probed) it writes an active `default_preset = "default"` and `[preset.default]` with the provider and model; otherwise it writes a fully commented template that points to `commandagent --init`. The hard-coded default model tag is gone, an existing file is refused before probing and never overwritten (`0600`, symlinks refused), and `--offline` skips non-loopback hosts. (#1360)
- Provider guidance: when the implicit built-in default model is missing from Ollama (HTTP 404), the error lists the models installed on the loopback server (one `/api/tags` read, 1.5-second limit, IDs sanitized and cut at 120 characters) and suggests `commandagent --init`; an explicitly chosen model or preset keeps the `ollama pull` guidance without probing, and nothing is probed under a run budget, in review (single-shot) runs, or for non-loopback hosts under `--offline`. Models are never pulled or switched automatically. (#1361)

## [0.1.19] - 2026-12-18

### Added

- User-wide credentials store: an opt-in `~/.commandagent/credentials.env` (real directory `0700`, regular file `0600`, owner-only, no symlinks) now supplies `OPENAI_API_KEY`, `GEMINI_API_KEY`, `LM_STUDIO_API_TOKEN`, and `openai-compatible` `api_key_env` values across workspaces with process-environment precedence; every non-empty stored value is registered for startup secret scrubbing before workspace `.env` values claim catalog slots, the OS read sandbox (macOS Seatbelt and Linux Landlock) and tool path guard deny the store path, refused or overflowing stores fail closed (CLI refuses startup, GUI withholds projection, `--doctor` fails), `commandagent --doctor` reports the store state, the interactive REPL warns when Gemini still uses the deprecated workspace `.env` fallback, and `scripts/setup.sh` writes keys to the user-wide store instead of repository `.env`. (#1358)
- Configuration: a top-level `default_preset` key in the workspace or `$HOME` `.commandagent/config.toml` (workspace wins) selects a `[preset.<name>]` when `--preset` is omitted, and the new `--no-preset` flag turns it off for one run; an explicit `--preset` still wins, unknown or empty names fail (and `--doctor` reports `config.preset` as `Fail`), names containing `$` are rejected without echoing the value, conflicting `--provider`/`--pack` overrides suggest `--no-preset`, GUI-delegated runs pass `--no-preset`, and every `--doctor --json` detail string is scrubbed. (#1355)
- Distribution: `scripts/release/homebrew-formula.sh` renders a Homebrew `commandagent.rb` formula from the release archives and checksums and the release workflow uploads it as the `homebrew-formula` artifact (a failed formula step now fails the release job; publishing to a tap stays manual), the crate's `include` list now packages the embedded production assets so `cargo package --locked` (with and without `--features gui`) builds, `docs/release/crates-io.md` lists the manual publish steps, and `scripts/install.sh` names the rc file and line to add for the user's login shell when the install prefix is not on `PATH` (it never edits rc files). (#1356)

### Changed

- Context compaction keeps the newest successful `get_stage_context` reply and the newest successful `submit_*` commit reply, so the model does not fetch the stage context again; refusals and host rejections are not protected, and compaction budgets and caps are unchanged. (#1403)
- Docs: the `README.md` / `README.ja.md` Quickstart starts from the prebuilt installer (`install.sh`, checksum-verified, no Rust toolchain), explains passing installer options, documents `default_preset` / `--no-preset`, and the REPL command table lists only the commands that run directly (`/help`, `/status`, `/runs`, `/exit`/`/quit`), with runs going through Gate 1 and `/confirm`. (#1357)

### Fixed

- Security: fixed report labels cannot be registered as secrets and a registered value spanning a label and its value is masked in `summary.md`, the Gate 3/Gate 4 transcript, and its display; the remaining limits are documented in `SECURITY.md`. (#1079)
- Bash path confinement: search-path assignments now have their values checked wherever the assignment word stands, refusing entries that leave the workspace or cannot be proven to stay in it, and auxiliary checks refuse most ways a listed name or `env` can set a search path; workspace-relative entries remain allowed and ordinary commands keep their previous decisions. (#1425)
- Security: registered secrets are now masked once at the final output by a shared sink, using the run's `events_path` or workspace scope catalog, for the Gate 3/4 acceptance sheets, directive records, sessions and proposals, the Gate 1/3/4 displays, TUI completion output, and the terminal summary card and failure block; formatting runs after masking, a fail-closed final check emits fixed text if any registered value (including whitespace-folded variants) remains, the 500-character cap stays limited to card and failure-block values, and the headless JSON summary keeps its heuristics without a scope. (#1414)

## [0.1.18] - 2026-12-17

### Changed

- Docs and contributor tooling: `SECURITY.md` records the remaining documented limits carried over from #697 (downgrade event availability on file-descriptor exhaustion, macOS after-startup backend failure, Linux mid-run read-allow expansion, conservative `CDPATH` handling, provider keep-alive loss, narrower lexical cargo-credential matching, cargo credentials outside the credential files, Linux cargo-home entries created during a command, and recomputed cache refusal notes), and the PTY test commands use `COMMANDAGENT_PTY_TESTS`. (#1037)
- Tests and docs: the #696 decision not to add a macOS `file-write*`/`file-write-unlink` deny for workspace credentials is recorded in `SECURITY.md`, and a Bash guard regression test pins that `mv .env x`, `cp .env x`, and `ln -s .env x` are refused before execution while copying `.env.example` stays allowed. (#696)
- Tests: the #1047 sandbox-state detector now enforces by default (`ENFORCE`
  true), so an unguarded lib test that reads the process-wide sandbox state
  panics after recording the violation; guarded tests hand the parent's
  generation to the provider worker for the guard's lifetime, the remaining
  unguarded child test takes the guard, and negative controls cover the default
  panic, the expired adoption and the unwinding-drop path.
  (#1047, stage 2 PR d)
- Tests: the remaining lib tests across the planner, workflow, TUI,
  headless_summary and model_probe modules now take the `SandboxTestState`
  guard (through their shared fixtures or a line-neutral guard and temp dir),
  and the ignored tests that reach the sandbox state carry the guard too, so
  the #1047 detector records no unguarded read outside its own negative-control
  tests; test bodies and assertions are unchanged and the stage 2 `ENFORCE`
  flag stays off. (#1047, stage 2 PR c)
- Tests: the isolation ratchet's R3 detector now catches an exec mode held in
  a test-code `const`/`static` and a `stage(path, None, <exec mode>)` chmod
  paired with an in-process write to the same path, and the one existing test
  of that shape stages its fixture in the separate process; limits are
  unchanged. (#1387)

### Fixed

- Bash path confinement: CommandAgent now refuses Bash lines that combine shell expansion syntax with a slash outside single quotes (except for narrow allowlisted system-prefix tokens), and rejects variable-assignment values that can carry shell syntax or a system-prefix-separated outside path, compound and array-subscript assignments, unsafe loop words or `getopts`, and unmatched `NAME[` words; output annotation no longer uses word-based expansion rules and marks only outside absolute-path candidates (including punctuated system-prefix candidates with another slash). Rewrite commands by invoking tools directly with absolute paths and workspace-relative paths instead of rebuilding `PATH` or assignment values or embedding commands in shell strings. As a best-effort addition, system-prefix candidates are split at separators and a later outside absolute path is refused. (#1374)
- Workflow: origin reproducer prevalidation now reconciles the installed
  OS sandbox with the origin workspace before running candidates. A
  mismatched origin records the sandbox as not applied and does not bind a
  refusal or sandbox-denied write failure; `required` refuses the candidate
  with `bash_sandbox_unavailable`, and an origin equal to the run workspace
  keeps the existing records unchanged. The workflow prevalidation
  isolation rule is documented in `SECURITY.md`. (#1030)
- Tests: the #1404 provider-call timeout and cancellation tests time the
  controlled deadline/cancel-signal-to-return span instead of the setup and
  worker-thread waits around it, keeping the existing 1 s and 3 s bounds, so
  they no longer fail under parallel load; product behavior is unchanged. (#1404)
- Structured stages (G4): the state-directory check and pin are one descriptor walk from `/` through `openat`/`fstatat`/`readlinkat`, comparing opened directory identities with the workspace root and writable caches; `structured-stages` and the workspace/profile directory are checked before any provider call, and the resumed step-clock boundary copy reads through the same checked descriptor. Intermediate ancestors use `O_PATH` (Linux) / `O_SEARCH` (macOS) so execute-only ancestors work, and only the final directory is `O_RDONLY`. The pinned directory carries the lock, ledger reads/writes/rename/sync, and the committed-arguments archive (`mkdirat`/`fstatat`/`fchmod`/`openat`/`renameat`/`fsync`), so a path or link swap stays on the checked directory and a held ledger never falls back to a new machine; `Fresh`, `Resume`, and `FreshSession` all refuse a workspace- or cache-linked placement for explicit and default `XDG_STATE_HOME`/`HOME` paths. External links outside the workspace remain allowed; bind mounts and hard links to the temporary ledger are documented known limits, Windows is unsupported, and the recovery procedure is in `docs/dev/structured-stages.md`. (#989)
- Tests: the LM Studio review-stream fake makes accepted sockets blocking and no longer counts a bare connection with no request bytes as a POST, so `a_stream_enabled_run_still_sends_one_non_streaming_review_post` no longer flakes under heavy parallel load; product behavior is unchanged. (#1392)

## [0.1.17] - 2026-12-16

### Changed

- Contributor tooling: `scripts/measure_test_memory.py` measures the build
  stage (`--no-run`) and the test stage with separate process-tree samplers
  under one heavy-lock wrapper session, and reports each stage's peak, the
  processes at the peak, the wall time and the ratio to the unchanged
  12,288 MB cap, plus the overall worst case; a stage that yields no valid
  sample fails with exit 2 instead of being silently omitted, and a sample
  that crosses the stage boundary is discarded and retaken. `--nextest`
  measures the full nextest run on demand, and the unit tests cover the
  sampler's pure functions with synthetic `ps` output. (#1353)
- Tests: the `minimal_loop` lib tests now take the `SandboxTestState` guard
  through their shared fixtures (or one line-neutral guard and temp dir per test
  in `loop_run.rs` and `completion.rs`), so the #1047 detector records no
  unguarded read of the process-wide sandbox state from `minimal_loop`; test
  bodies and assertions are unchanged and the stage 2 `ENFORCE` flag stays off.
  (#1047, stage 2 PR b)
- Tests: the five runner test modules outside the aggregate budget
  (`issue420_step_completion_tests.rs`, `issue424_compile_rollback_tests.rs`,
  `issue442_preset_routing_tests.rs`, `recovery_acceptance_contract_tests.rs`,
  `recovery_host_verification_tests.rs`) now have a second list that holds each
  file at its current line count with no slack, and any `.rs` under
  `src/planner/runner/tests/` that is in neither list fails the guardrail; the
  aggregate baseline and the existing 22-file list are unchanged. (#1060)
- Tests: the R4-I/O cleanup notice's caller now has a `#[cfg(test)]` per-call seam over the G4 save, and three caller tests hold that a refused bind with an unsaved cleanup is told exactly once while a held bind and a run with no wallet are not; the B7 limit in `docs/dev/structured-run-budget.md` is closed. (#1068)
- Tests: the planner `auto_recovery`, `recovery_repair_obligation` and `verify`
  lib tests now take the `SandboxTestState` guard, so the #1047 detector no
  longer records unguarded reads of the process-wide sandbox state from these
  modules; test bodies and assertions are unchanged and the stage 2 `ENFORCE`
  flag stays off. (#1047, stage 2 PR a)
- Tests: the H6 weaknesses from #976 are observed at their boundaries now. The REPL's one
  `begin_command` call is read from code alone, with comments and string literals removed, and
  still held inside the loop after the empty-line block and before the dispatch; auto recovery's
  decision not to run a refused command again goes through `drive` and records
  `recovery_plan_auto_run_stopped` / `not_recoverable`, no start, no send and no completion, with
  a no-refusal control that does start one; the final-repair marker's request line, headers and
  body are held, marked and plain, with and without a wallet, to a recorded plain golden byte for
  byte. For C4 the existing "G5 answers before the plan" test is kept unchanged and a second one
  holds G5 before the stages a profile declares; a third binds a run the admission built, sealed
  every declared target through its own ledger, and shows G5 answering before the sealed set at
  the final gate. The session funnel is also observed at `StageScope::All`: an unsealed run is
  refused, a sealed run passes, and the same sealed run with a wallet refusal answers G5's
  `CommandRefusal` first; the `Touched` case is kept. The stage module's test-only seal helper is
  the only change under `src/planner/structured_stages/`; product behavior is unchanged. (#1061)
- Contributor tooling: the remaining test fixture copies of data, settings and
  golden files (the 12 files named in #1380) also go through the shared
  separate-process `copy_via_stage` helper now, so the isolation guardrail's R3
  `fs::copy` rows for those files are gone; fixture contents, modes and
  assertions are unchanged. (#1380)
- Tests: the low-budget wrap-up corpus README names every scenario, the contract-silence test pins the stop, the error flag and a threshold run, the compaction-on-notice-turn test records that compaction ran on that turn, and the budget-closing mode is restored through a drop guard even on panic. (#1300)
- Tests and docs: session-runner compaction coverage for the fresh retry after
  three empty replies, the stage-session reset that clears the token anchor, a
  popped reply, the one-turn feedback subtracted after it leaves the request,
  and the native-to-XML fallback; the stage-two test also asserts the projection
  reaches the low watermark, the corpus README says `removed_groups` counts
  groups, and the long line in the English configuration guide is wrapped.
  (#1301)

### Fixed

- Bash path confinement: a command line that ends inside an unclosed `${` no
  longer panics the path tokenizer; the trailing `${` is read as a dynamic,
  non-simple expansion exactly as `${}` is, so an unclosed expansion never
  admits a path a closed one refuses, and every input that did not panic keeps
  its decision. (#1390)
- Bash path confinement: the embedded absolute-path scan advances past the character that ended a candidate by its UTF-8 length instead of one byte, so a no-break space (U+00A0), em space (U+2003), or ideographic space (U+3000) after an absolute path no longer panics; every path decision is unchanged. (#1386)

## [0.1.16] - 2026-12-14

### Changed

- Contributor tooling: unit tests under `src/` stage their fixture writes and
  copies through the same separate-process helper the integration tests use
  (`tests/support/exec_fixture.rs`, declared under `cfg(test)` in `src/lib.rs`),
  so no descriptor open for writing on a fixture lives in the test process and
  an exec of it can no longer fail with `ETXTBSY`; the isolation guardrail's
  R3 exec-mode and `fs::copy` limits for the 19 files only went down (all to 0,
  the rows removed). Every test case, expectation, and exec mode is kept; the
  copies of data, settings, and golden files are staged the same way. (#1045,
  PR 2b-ii)
- Contributor tooling: the planner unit tests named in PR 2b-iii (recovery,
  profile, acceptance, supply and runner) now write executables and copy
  fixtures through the shared helper that stages in a separate process, so no
  descriptor open for writing on the file can reach a forked child and an exec
  of the same file can no longer fail with `ETXTBSY`; every fixture and
  assertion is kept, and the isolation guardrail's per-file limits for these
  files only went down (to 0, rows removed). (#1045, PR 2b-iii)
- Recovery: the treatment/observation workspace copy (`copy_source_tree`) and
  the promotion/restore copy into the live workspace (`sync_source_tree`) copy
  an executable file in a `/bin/cp` process of its own, now started through the
  shared bounded child-process runner (a fixed 120-second bound, the child
  environment allowlist and session apply, and the TUI status shows the command
  while it runs), so no descriptor open for writing on the copy lives in the
  commandagent process, where a child forked in that window could carry it to
  an exec of the copy and fail with `ETXTBSY`. A host without `/bin/cp`
  (`NotFound`) falls back to `fs::copy`; a non-zero status, a timeout, or any
  other start error still fails. `capture` is unchanged: its boundary snapshot
  is never exec'd in place. Content, mode, error context, and the existing
  assertions are kept; tests hold the copy to leaving no writing descriptor in
  this process and to the `NotFound`-only fallback. (#1045, PR 2a)
- Contributor tooling: the tests that wrote an executable or copied a fixture
  with `std::fs::copy` stage it through the shared
  `tests/support/exec_fixture.rs` helpers (`stage`, `copy`) instead, so no
  descriptor open for writing on a fixture lives in this process where a fork
  could carry it to an exec and fail with `ETXTBSY`; `stage` also tolerates a
  child that stops reading stdin, passes `--` to `chmod`, and its failure message
  is asserted. The Recovery executable copy refuses an existing directory
  destination and falls back to `fs::copy` only when `/bin/cp` is missing (tests
  fix the `PermissionDenied` and timeout paths). The isolation guard's R3 limits
  for the changed files are lowered; `tests/issue459_recovery.rs` and
  `tests/support/issue459_replay.rs` keep theirs because a hash-bound corpus
  input covers them. (#1045, PR 2b-i)
- Contributor tooling: the remaining tests that wrote an executable with
  `std::fs::write` plus `set_permissions`, or copied a fixture tree with
  `std::fs::copy`, stage it through the shared separate-process helpers, so no
  descriptor open for writing on a fixture lives in this process where a fork
  could carry it to an exec and fail with `ETXTBSY`; every fixture, mode, and
  assertion is kept, and the isolation guard's R3 limits for the seven changed
  files are gone (all to 0, the rows removed). (#1045, PR 2c)
- Contributor tooling: the last tests that wrote an executable with
  `std::fs::write` plus `set_permissions`, or copied an executable fixture with
  `std::fs::copy`, stage it through the shared separate-process helpers, so no
  descriptor open for writing on a fixture lives in this process where a fork
  could carry it to an exec and fail with `ETXTBSY`; every fixture, mode, and
  assertion is kept, and the isolation guard's R3 limits for the eight changed
  files only went down (nine rows to 0, removed; the data copy in
  `issue458_safety_tests.rs` keeps its `fs::copy` row). (#1045, PR 2d)

### Fixed

- A verify-step `Bash` refusal no longer calls `2>&1`, `2>/dev/null`, a pure
  input redirect or a here-string a file-writing redirect; a file-writing
  redirect or heredoc keeps the Write-tool guidance, every accept/refuse
  decision is unchanged from 0.1.15, and the duplicated python-fixture clause
  is gone. (#1346)
- Bash path confinement no longer reads the `//host` authority of an allowlisted non-file URL scheme (`http:`, `https:`, `ftp:`, `ws:`, `wss:`, ASCII case-insensitive) as an absolute filesystem path, while `file:` URLs, empty hosts, a scheme preceded by an identifier character, and every other path on the same line keep rejecting. (#1310)

## [0.1.15] - 2026-12-12

### Changed

- Contributor tooling: the `gui_server` integration tests stage every
  executable fixture (and the extension-root modes) through one helper that
  writes in a separate process, the `copy_a_program_elsewhere` shape from
  Issue #1025, so no descriptor open for writing reaches a fork and an exec of
  the fixture can no longer fail with `ETXTBSY`; the `#338` retry
  (`run_fixture_command` and its `ETXTBSY`-only bounded retry) is gone, and the
  isolation guardrail's `gui_server` exec-mode limit only went down (24 to 0).
  Every test case and assertion is kept, and a new test holds the helper to
  reporting a failed stage. The product copies in `recovery_snapshot.rs` were
  checked, not changed. (#1045, PR 1)
- Contributor tooling: the OpenAI run-budget test fake stops when a test calls
  `finish()` instead of idling for 2.5 seconds after the last request, so the
  24-row replay-refusal test no longer pays a fixed wait per row. Every case
  and assertion is kept. (#1258)
- Contributor tooling: the protection coverage audit shares each source file's
  immutable text and reuses its per-file transforms (comment and string
  elision, test-item removal, statement splitting, module declarations) by file
  content, so the three weakened-variant tests no longer copy and re-lex the
  whole tree for every variant; every variant, assertion, and violation text is
  unchanged, and a new test compares the memoized audit with an unmemoized one
  on the real tree and cross-file mutations. (#1281)
- Contributor tooling: the corpus regression and the profile-tool start-refusal
  and commit-reach tests run as deterministic shards, so no single test holds
  the nextest run. Every corpus directory, refusal-by-entry cell, and session
  entry still runs exactly once, and new completeness tests fail if a shard
  misses or duplicates one. The pinned shell is hashed once per process. No
  assertion, case, time bound, retry, or growth baseline changed. (#1282)
- Contributor tooling: a new integration test drives the real Next.js final
  acceptance path end to end (dependency reconciliation with
  `npm install --ignore-scripts`, then the completion contract's
  `npm run build`/`next build`) and fails, rather than skips, when `npm`, the
  registry, or the build is unavailable. With that coverage in place, the four
  slow runner tests use a passing `npm run build` shim that exits 2 on any
  other argument, so they keep every assertion and case without spawning npm
  or Next. (#1258)
- Contributor tooling: the process-global secret-scope registry records the
  thread that installed each scope, and the test-only reset removes only the
  caller's registrations. A sibling library test's reset no longer unmasks the
  `terminal_report` summary it does not own, so the existing-body masking test
  is deterministic under parallel load. No timeout, retry, case, assertion, or
  guardrail baseline changed. (#1197)
- Contributor tooling: `docs/dev/perf-notes.md` records the build- and
  test-stage memory measurements for the `test-all-targets` verify gate under
  the 12,288 MB process-tree cap, including the worst-case peaks, the processes
  at the peak, and ranked headroom proposals. The cap, gates, tests, and
  assertions are unchanged. (#1294)

## [0.1.14] - 2026-12-11

### Changed

- Contributor tooling: the planner runner phase and acceptance library tests
  take the sandbox test guard before they touch the shared sandbox state, so 45
  more tests no longer read it outside a guard. Enforcement stays off. (#1047,
  stage 2 PR 2)

### Fixed

- `Grep`, `Glob`, and a `Read` directory listing no longer enter, report, or
  name a symlink just because the link's own name is ordinary. A directory or
  file link whose resolved target is hidden (`.git`, `.commandagent`,
  `.anvil`, an untracked build directory) or outside the workspace is skipped,
  and a link that cannot be resolved (a broken link) is skipped too. An
  ordinary link to ordinary workspace source keeps its behavior: `Grep`
  follows directory and file links, `Glob` lists a file link by name and does
  not follow directory links, and the listing names a directory link with its
  trailing `/`. (#1332)
- A recovery plan whose goal, original goal, or phase prompt contains a Markdown
  code fence no longer fails its own parse check and is no longer saved with
  `recovery_needs_review: true`. A YAML code fence is now unwrapped only when it
  is an outer wrapper, so fences inside quoted scalars or YAML block scalars stay
  in the body while a ```` ```yaml ```` wrapper still parses as before. (#1327)
- A verify-step `Bash` refusal now names the real cause instead of blaming
  correct escaping. When the base verify tokenizer cannot read a command but a
  backslash-aware read shows balanced quotes, the refusal no longer says
  "unbalanced shell quotes"; the command is still refused, and every
  accept/refuse decision is unchanged from 0.1.13. A leading
  `cd <workspace root> &&` is dropped before the refusal reason is chosen (the
  remainder is still refused for its own reason, and a real absolute or
  escaping `cd` stays refused), and the inline-body refusal names writing the
  check to a file under `evidence/` with Write and running that file. (#1329)

## [0.1.13] - 2026-12-10

### Added

- An opt-in early low-budget wrap-up notice for a generic direct run whose
  workspace has no tracked-file change at eight remaining calls. It is enabled
  by `COMMANDAGENT_EARLY_LOW_BUDGET_NOTICE=once`, is off by default, and records
  `pre_edit_low_budget_wrap_up` when sent; the existing always-on three-call
  notice keeps its behavior when the switch is off. (#1328)

### Changed

- Contributor tooling: the planner runner library tests take the sandbox test
  guard before they touch the shared sandbox state, so 69 tests no longer read
  it outside a guard. Enforcement stays off. (#1047, stage 2 PR 1)

### Fixed

- A `Bash` network or package-install command refused under `--offline` is now
  a recoverable refusal instead of ending the run. The model receives fixed
  feedback, and the refusal is recorded as a `tool_validation_error` with the
  additive `offline_command_blocked` kind and a per-run count. The command is
  still refused and never executed, and the refusal text is unchanged; the
  identical-repeat and `dangerous_command` run caps do not apply, while the
  iteration, wall-clock, and stagnation limits still bound the run. Harnesses
  that grep `stop_reason` for `network/setup command blocked in offline mode`
  will no longer see it. (#1326)
- A workspace path under `target`, `node_modules`, `coverage`, or `.next` is
  no longer hidden when Git tracks it at the run's start commit, so a source
  directory named `target` is readable, writable, and visible to `Grep` and
  `Glob`, and a new file written below a tracked directory is allowed;
  untracked build output stays hidden, and the index (`git add` during the
  run) is never consulted. Outside Git, `target` is hidden only next to
  `Cargo.toml`, `pom.xml`, or `build.sbt`, and `node_modules`, `coverage`, and
  `.next` only next to `package.json`. Such a component stays hidden when it is
  a symlink. `.git`, `.commandagent`, `.anvil`, `__pycache__`, and `.cache`
  stay hidden whatever Git tracks, and a `.git` refusal still ends the run. The
  other hidden-component refusals are now recoverable and tell the model the
  path is treated as generated output; the credential, engine-private, and
  extension-directory refusals keep their current recoverability, and three
  consecutive identical refusals still end the run. (#1325)

## [0.1.12] - 2026-12-09

### Added

- An opt-in CommandKev fast signal lane for the minimal loop. It is enabled
  only by the hidden `--enable-kev` flag or `KEV_ENABLED=true`; when disabled
  there are no network calls and behavior is unchanged. When enabled, large
  `Read` and `Bash` outputs go through a post-tool context gate that keeps the
  scored and protected error chunks verbatim and replaces the omitted runs with
  a reversible pointer, a pre-tool guard softly nudges and then blocks
  consecutive repeated `Bash` failures without workspace edits, and the
  stateful guard v2 appends one-line soft nudges to the current tool output.
  Every sidecar failure falls back to the previous behavior. (#1315, #1317)
- A pre-dispatch contract checker, `scripts/check_dispatch_contract.py`, detects
  a dispatch contract goal that loses its closing `## Rules` section or exceeds
  the 8,000 character bound before it is sent. (#1295)

### Changed

- Dependency advisories (`cargo deny check advisories`) no longer run in the
  pull-request gate, so a newly published advisory does not turn unrelated pull
  requests red. A new `advisories.yml` workflow runs the check daily (once it
  reaches the default branch), on every push to `develop`, and on demand, and
  the release workflow now runs the full `cargo deny check` before it builds.
  Bans, licenses, and sources stay in the pull-request gate. (#1314)
- Contributor tooling: the sandbox test guard records the sandbox state reads
  that happen outside a guard in library tests and keeps its owner path
  consistent when a scope is dropped. No guard is deployed yet and enforcement
  stays off. (#1047, stage 2 PR 0)
- Maintainer documentation: a review requires an acceptance-item-to-test table
  (#1274), and a Linux `/proc` test waits for its dummy process to finish its
  exec (#1280).

### Fixed

- A `Read` of an out-of-workspace path whose directories repeat the workspace
  base name is no longer rewritten into a false path salvage that aborted the
  run: a root with fewer than two components never salvages, and `Read` and
  `Edit` accept a salvage candidate only when it resolves to an existing,
  confined path. (#1305)
- The `Bash` path confinement no longer refuses a read word longer than 255
  bytes with `ENAMETOOLONG`, a quoted parenthesis after `cd <root>`, or a
  read-only `sed`/`grep` pipeline into `head`, `tail`, or `wc`. Symlink,
  `PATH_MAX`, `EACCES`, write, and outside-path cases stay refused, and an
  unquoted function definition that contains `cd` is now rejected as
  undecidable whatever characters end its name. (#1309, phase 1; URLs and
  quoted interpreter heredocs continue in #1310 and #1311)
- `serde_json` is updated to 1.0.157, which fixes RUSTSEC-2026-0649,
  RUSTSEC-2026-0650, and RUSTSEC-2026-0659. (#1313)

## [0.1.11] - 2026-12-06

### Added

- A plain direct `generic` minimal loop run now receives one default-on,
  guidance-only wrap-up notice when at most three model calls remain and the
  workspace already has live edits. It states the exact remaining count, sends
  the model to a minimal fix or one concise verification before concluding,
  allows an honest unfinished or unverified report, forbids claiming an
  unverified check passed, and reminds that the active gates still apply. It
  never defers a final, never forces a stop, never turns budget exhaustion into
  a success, and never relaxes a gate. It stays completely silent when
  `COMMANDAGENT_BUDGET_CLOSING=once` is active, never shares a request with the
  Issue #1242 step-1 nudge, and does not appear without live edits (reverted
  `Write`/`Edit` edits in Git, untouched pre-existing dirty files, caches, and
  rejected or outside-workspace writes do not count). Each dispatched notice
  records one additive `post_edit_low_budget_wrap_up` event with fixed
  identifiers and numbers only. (#1265)
- The minimal loop now triggers context compaction from the provider's own
  reported input tokens (`prompt_tokens` / `prompt_eval_count`) instead of only
  from the visible character count. When a provider reports a count at or above
  `context_budget`, compaction clears stale reasoning first and removes older
  call-and-output runs only when the projected count is still over budget, down
  to a low watermark (the larger of 75% of the budget and the midpoint above the
  fixed tool-and-system overhead). The previous character rule stays as a second
  trigger, so under-reporting or silent providers are never compacted later than
  before, and a fixed overhead that reaches the budget keeps the previous
  behavior. Under the token condition the loop never removes the latest
  call-and-output run, and it removes protected evidence (recent `Read`, error
  `Edit`, and failing `Bash` outputs) only when doing so can bring the projection
  under budget; otherwise it keeps the evidence and reports the overage. A reply
  with an absent or zero count drops the anchor so the next turn falls back to the
  estimate. Each such pass records one additive `compaction_applied` event with
  `trigger_basis` and host-measured numbers; `compaction_over_budget` keeps its
  meaning and keys. (#1275)
- When the run-wide G4 `StageLedger` deadline refuses a stage call, the run now
  writes one dedicated `stage_deadline_exceeded` event with the host-measured
  `elapsed_ms`, `elapsed_seconds`, `deadline_seconds`, and
  `clock_scope = "run_stage_ledger"`, so an operator can tell this clock apart
  from the step wall clock and the chat/stream timeouts. The refusal
  (`stage_run_ended: deadline_exceeded`) and `profile_tool_effect_rejected` are
  unchanged, no stage or target ID is added, and no stderr line is written.
  `stage.deadline_seconds` is documented as one run-wide clock, with narrowing
  once under `[profile_tools.stages.limits]`. (#1276)

### Fixed

- GUI Trial stop resets `SIGINT` to `SIG_DFL` in the delegated CLI before
  `exec`, so a server that inherited `SIGINT = SIG_IGN` from a non-interactive
  parent still receives the graceful interrupt instead of waiting for the
  `SIGKILL` escalation. The `gui_stop_*` fixtures now spawn their waiter before
  writing the pid file, so a zero-delay stop no longer races the `INT` trap.
  (#1257)
- A rebuilt model-facing refusal now also masks a secret-like argument key
  that appears as a segment, or as a word inside a segment, of a JSON Pointer
  path (for example an unregistered `sk-` or `AIza` style key), not only a
  whole whitespace-delimited token. Without a send scope, the stored refusal
  body is reused only while scrubbing leaves every violation path unchanged, so
  a refusal whose paths contain a home directory is now rebuilt. Event names,
  fields and stored diagnostics are unchanged. (#1271)

### Changed

- A run that edited the workspace and then hit the iteration limit now reports
  the distinct stop reason `budget_exhausted:workspace_progress_recorded` and
  still exits non-zero. Progress is a successful `Write`/`Edit` (also outside
  Git) or a non-excluded Git workspace diff against the start snapshot;
  pre-existing dirty files the run leaves alone, runtime directories, and
  caches never count, and a run with no edits keeps
  `model_stagnation:no_progress_recorded`. No event name or field is added,
  removed, or renamed. (#1264)
- The `gui-dashboard` CI job runs the GUI tests
  (`--test gui_server --bin gui_server`) through `cargo nextest` with
  `--no-fail-fast`, matching the rest of the suite; retries stay `0`. (#1257)
- Contributor tooling: library tests that wrote process environment variables
  now run in dedicated child processes, with the values passed to the child only
  and the parent environment checked to stay unchanged. The shared in-process
  environment lock and its direct `set_var`/`remove_var` calls in those tests
  are gone, and the environment-write guardrail limits only went down
  (`src/bounded_process.rs` 7 to 0, `src/tools/profile_tools/effects.rs` 57 to
  55, `src/tools/profile_tools/isolation.rs` 2 to 0). Product code is
  unchanged. (#1046)
- Maintainer documentation: `docs/dev` now defines the sections (properties,
  hostile inputs and unusual conditions, compatibility) that a security,
  confinement or harness-safety Issue needs before dispatch (#1273), and a
  record of what the worker permission deny settings do and do not stop is
  kept for the team (#1279). Product behavior is unchanged.

## [0.1.10] - 2026-12-06

### Changed

- The `openai-compatible` provider retries a transient proxy status (HTTP
  520-524) returned at the response-header stage instead of ending the run on the
  first attempt. It waits 1 s before the retry, and the retry count stays
  `--chat-retries`. Other statuses and the `lm-studio` provider are unchanged.
  (#1251)
- A `Read` of a not-yet-existing file given as an absolute path inside the
  workspace is a recoverable missing path instead of ending the run on the first
  occurrence. Symlinked, outside and protected paths are not admitted. (#1250)
- Contributor tooling: the `test-all-targets` verify gate runs through
  `scripts/verify-rust-tests.sh`. When `COMMANDAGENT_HEAVY_LOCK` names an
  executable, the Rust tests run under one acquisition of it; unset keeps the
  previous behaviour. (#1248)

### Added

- After a successful workspace edit, repeated Bash failures add one short wrap-up
  note to the model feedback, worded differently for a missing environment and a
  code failure, and record the event `post_edit_bash_wrap_up`. Stop reasons, exit
  codes and gates are unchanged. (#1242)

### Fixed

- Maintainer tooling: `scripts/agy-parallel.py` inspects its working copy without
  trusting anything in it and reports a denied or unsuccessful run as such. When
  the experiment may be used is set in harness section 1a. The product binary is
  unchanged. (#1259)

### Documentation

- Operating documents: who may run the experimental Antigravity questions and
  reviews, and under which conditions. (#1256)

### Security

- Every model-facing refusal text that is rebuilt after the common scrub is
  scrubbed again in its final form, before truncation. (#1224)


## [0.1.9] - 2026-12-05

### Changed

- A config file that supplies `extension_root`, `narration`, `footer`, `stream`,
  `prompt_layout` or `plan_preset` with an invalid value now stops the start
  before any provider call and names the file, line and key. Before, the whole
  file was ignored and a lower layer or the default was used. `--extensions`,
  `--pack`, the TUI pack selection and `--doctor` report the same error. When
  `--extension-root` overrides a broken `extension_root`, the run still starts
  and the same values stay redacted. (#1219)
- Contributor tooling: `scripts/ci.sh` and the verify gate run the Rust tests
  with `cargo nextest run --all-targets` and `cargo test --doc`, so
  `cargo-nextest` is now required for them. Retries stay at 0 and each test has
  a 240 second bound. `cargo test --all-targets` still passes without it. (#1206)

### Added

- Maintainer tooling: experimental `scripts/agy-parallel.py` asks several
  read-only questions with parallel `agy -p` runs, each in a throwaway clone of
  one commit. Who may run it and when is set in harness section 1a. The product
  binary is unchanged. Known defects are tracked in #1259; do not run it until
  they are fixed.

### Documentation

- Record the measurement of the opt-in `sccache` cache. (#1227)

### Security

- A refused dangerous Bash command no longer ends the run at once; it is returned
  to the model as a recoverable error and is still never executed. One planner
  run, including repairs, regenerations and automatic Recovery Plans, allows at
  most 3 such refusals, and successful tool calls do not reset the count. A run
  stopped by this cap is not retried by automatic recovery (recovery stop reason
  `dangerous_command_limit`). Refusals from the Bash pre-check of Verify and
  Report steps count too. Blocked patterns, sensitive-path rejection and
  redaction are unchanged. (#1238)

## [0.1.8] - 2026-12-04

### Added

- The step wall-clock cap is now applied per structured stage, at stage
  boundaries and at every success exit, so one long stage cannot use up the
  whole run. A resumed run restarts the stage clock from the saved ledger.
  The cap can be set with the hidden `--step-wall-clock-cap-secs`, the
  `COMMANDAGENT_STEP_WALL_CLOCK_CAP_MS` environment variable or the preset key
  `step_wall_clock_cap_secs` (default 900 s). Runs without structured stages
  keep one cap for the whole step and behave as before. Cutting a provider,
  verification or tool wait in the middle of a stage is left to #1226
  (#1195).
- Hidden flag `--recoverable-tool-error-repeat-limit N` (default 3) sets after
  how many identical recoverable tool errors the run stops; `1` keeps the old
  stop-on-first behavior (#1236).

### Changed

- Path errors the model can fix no longer end the run on their first
  occurrence. `Read`, `Edit`, `Glob` and the `Bash` `cwd` argument on a path
  that does not exist, or on a path outside the workspace, now return a tool
  error with a hint and the loop continues. Paths outside the workspace are
  still blocked before anything is read or written. The run stops with
  `loop_stop(reason="recoverable_tool_error_repeated")` on the third identical
  error, or after 5 refusals of paths outside the workspace in a run session.
  Symlink writes, NUL bytes in a path and dangerous commands stay hard errors.
  Events are only added; `--doctor --json` output is unchanged at defaults
  (#1236).
- A `union_no_match` schema refusal now tells the model which variants and
  required keys the schema allows. The hint uses schema words only, is
  bounded and truncated, and goes through the same fail-closed scrub as
  `wrong_type`. The event reason, the session wire form and other refusals
  are unchanged (#1234).
- Development and tests:
  - 86 integration test files grouped into five domain test binaries, with
    no test lost (#1204).
  - The flaky launch-watch test in `profile_tool_commit` fixed (#1186).
  - Hanging test fakes bounded so they cannot outlive a killed test run
    (#1232).
  - A single-command Issue worktree bootstrap script (#1208).
  No change to the shipped binary's behavior from these.

### Fixed

- `artifact_follow_through` no longer treats physics units, math expressions,
  fenced or quoted paths, or paths only mentioned in prose as required
  artifacts. A path is required when an explicit `Required final artifacts`
  block lists it, when it comes with a create or output instruction, or when
  it is listed under a heading that is such an instruction. Generic noun
  headings such as `Relevant files:` do not start a required list (#1237).

## [0.1.7] - 2026-12-03

### Added

- Streamed turns can take an idle (inter-chunk) deadline and a separate
  total deadline: hidden flags `--stream-idle-timeout-secs` and
  `--stream-total-timeout-secs`, preset keys `stream_idle_timeout_secs` and
  `stream_total_timeout_secs` (positive seconds only). When set, the SSE read
  timer follows the effective total so a slow but live stream is not cut by
  the chat cap, and a fired deadline is recorded in the existing
  `timeout_source` field (`stream_idle` / `stream_total`). Non-streamed turns
  keep the chat cap, the no-resend rule after the first chunk is unchanged,
  and `--doctor` reports the effective values and their source. Unset, the
  behavior and events are unchanged (#1192).

### Changed

- A `wrong_type` schema refusal now tells the model the expected and the
  actual type. The model-facing refusal body is built in a fail-closed order:
  the whole body is normalized and scrubbed with the send scope before it is
  truncated, so a host word that collides with a registered secret value is
  masked with it. Other refusals, the event reason, wire and session are
  unchanged (#1222).
- Development and CI: dev/test Cargo profiles tuned and `RUSTFLAGS` unified
  (#1203); duplicate `scripts/ci.sh` runs removed from CI/acceptance and
  non-Rust verify checks gated by changed paths (#1207); an opt-in `sccache`
  procedure for Issue worktrees, with its measurement deferred to #1227
  (#1205); Fast Track lane and rolling merge rules for parallel development
  (#1209). No change to the shipped binary's behavior.

## [0.1.6] - 2026-12-02

### Added

- The System One `request_pattern` classifier can be pointed at another
  endpoint and model with its own timeout: new top-level keys
  `request_pattern_endpoint` (an `http`/`https` URL without userinfo, control
  characters or whitespace), `request_pattern_model` (printable ASCII without
  spaces, at most 64 characters) and `request_pattern_timeout_secs` (1–60).
  Defaults are unchanged (`https://api.typesafe.ai/v1/systemone`,
  `jev-latest`, 3 s). `JEV_API_KEY` is sent only to the default endpoint,
  which stays fail-closed without a key; a custom endpoint never receives an
  `Authorization` header. An invalid value fails at startup in every mode,
  including `--request-pattern off`, naming the file, line and key but never
  the value. Environment references in the endpoint or model are refused
  (#1201).
- Preset key `compatible_reasoning_replay` turns on reasoning replay for an
  `openai-compatible` preset without the environment variable. The
  environment variable still wins when both are set, and `--doctor` and the
  TUI show which source decided (#1171).
- Preset key `num_predict` (0 is refused). The preset value also caps the
  classifier (#1173).
- `COMMANDAGENT_STAGE_SESSION_POLICY=fresh_per_stage` (experimental,
  opt-in): when a structured stage is fully sealed and stages remain, the
  conversation is reset before the next provider turn. The next request
  carries the original prompt and a host-built handoff. Only tool answers the
  model has not read yet are carried over; seal receipts are folded into the
  handoff summary. Ledger, budgets, attempt counters and gates continue
  across the reset. Unset, empty or `shared` are unchanged; any other value
  fails before any request without echoing the value (#1169).
- Structured stages keep each sealed tool call's committed arguments beside
  the ledger, content-addressed and written once, so an audit no longer
  depends on the mutable `session.json`. Arguments that contain a registered
  secret are withheld; only their SHA-256 is kept (#1182).

### Changed

- On a `wrong_type` schema refusal, the tool feedback adds one fixed sentence
  asking the model to send each value as its declared JSON type. The
  send-time scrub keeps that sentence whole. Other refusals are unchanged
  (#1183).
- Split-write recovery guidance at the output limit is stronger (#1173).
- Compaction drops stale reasoning replay payloads before it removes
  tool-call history. With replay off, the request body is unchanged (#1184).

### Fixed

- `--model-probe` labels an `openai-compatible` route as openai-compatible
  instead of the built-in provider, and its Classifier calls emit the same
  audit events as a run. Scoring and the JSON output are unchanged (#1175).

## [0.1.5] - 2026-12-01

### Added

- `COMMANDAGENT_COMPLETION_OBLIGATION_REVIEW=once_fresh` (experimental,
  opt-in): the one advisory obligation review before a generic edit run's
  first final answer runs in an isolated fresh session with the same model, so
  it does not see the implementation conversation. The host builds its only
  messages (request, changed files, a bounded scrubbed excerpt, observed
  successful `Bash`); exactly one send with no retries or redirects; only
  `Read` is offered. Unset, empty, `off` and `once` are unchanged (#1123).
- Providers guide: an on-demand vLLM / CommandInfer `openai-compatible`
  preset example with `${ENV}` references and `context_budget` guidance
  (#1136).
- Maintainer harness: `scripts/check-issue-worktree.sh` checks an Issue
  worktree's preparation before dispatch, with two new verify gates
  (#1069).

### Changed

- On a streamed turn, a deadline reached after the first chunk now emits
  `provider_turn_timeout` once (`terminal: true`) and stops with the timeout
  handoff ("after partial output") instead of a generic after-first-chunk
  error. The turn is still not resent. Deadlines before the first chunk, the
  planner path and successful turns are unchanged (#1156).
- The providers guide describes when the `openai-compatible` transport
  streams (explicit `stream = "on"` without a wallet) (#1166).
- Each Issue worktree's `.cargo/config.toml` is ignored by Git (#1077).

### Fixed

- Streamed `reasoning_details` that a provider sends in pieces under one
  `index` are reassembled into one block for reasoning replay when every
  piece has the observed `reasoning.text` shape; other pieces are dropped and
  now counted in `reasoning_replay_dropped_blocks` / `_types`. In v0.1.4 such
  pieces were all dropped and uncounted, so `stream = "on"` with reasoning
  replay passed no reasoning back. Non-streamed replay bytes are unchanged
  (#1179).

## [0.1.4] - 2026-12-01

### Added

- With an explicit `stream = "on"` (`--stream on`, a preset, or the config
  key), the `openai-compatible` provider's `chat_completions` transport streams
  the response as server-sent events, so a slow turn is not cut off by an idle
  proxy (HTTP 524). The stream client follows no redirects, does not retry
  internally and keeps no connection pool; only a failure before the first
  chunk is retried. An absent or `"off"` value, LM Studio, the `responses` API
  and runs under a `usage_tariff` or provider-billed wallet keep the single
  non-streaming response, unchanged (#1142).
- Per-preset `classifier_disable_thinking` (default `false`). When `true`, the
  generic `openai-compatible` Classifier request adds
  `"chat_template_kwargs": {"enable_thinking": false}` and sends no
  `reasoning_effort`, so a thinking model answers within the 64-token
  classifier cap. Other roles and providers are unaffected; with the setting
  off, request bodies and events are unchanged (#1143).
- First-run guidance when neither `--model` nor a preset `model` is set and
  Ollama does not have the built-in default model: startup errors and
  `--doctor` say the built-in default was used and point to `ollama list`,
  `--model` and the preset `model` key. CommandAgent never pulls or picks a
  model. An explicitly chosen model keeps the existing hint (#1118).
- Open-source project files: a vulnerability reporting policy and supported
  versions in `SECURITY.md` (#1112), a code of conduct, issue and pull request
  templates, and Dependabot for `cargo` and `github-actions` (#1115).
- README: a supported platforms table (source build, prebuilt binary, OS
  sandbox backend) (#1116) and a key concepts table, with a pointer to the
  translation table for the Japanese Gate 1 card and GUI labels (#1119).

### Changed

- The GUI package version now follows the crate version (#1116).
- On a streamed turn (the default for interactive Executor and Repair turns on
  Ollama and Gemini, and the planner stream), a failure after the first chunk
  now ends the turn instead of resending it, so output is never sent twice.
  This includes a turn deadline reached mid-stream, which previously emitted
  `provider_turn_timeout` and retried the turn; it now ends with an
  "after partial output" error and no `provider_turn_timeout` event. A failure
  before the first chunk is retried as before (#1142).
- READMEs, troubleshooting guides and the documentation index are in sync and
  name `.commandagent/` as the runtime directory (#1114). Public docs no
  longer contain personal local paths or private repository names (#1113), and
  the repository layout separates product code, user docs and internal
  maintainer records (#1117).

### Fixed

- A size refusal (an oversized read or output) is carried as typed data across
  the pre-send scrub, so a registered secret or marker value equal to the
  refusal phrase or part of its structure can no longer erase the count and
  unit. A resumed refusal is rebuilt with the current scrub (#1098, #1129).

## [0.1.3] - 2026-11-30

### Added

- Opt-in repair session policy for the first step repair and the first final
  acceptance repair: `COMMANDAGENT_REPAIR_SESSION_POLICY` (`default`,
  `compact_first`, `compact_over_messages:<N>`). With the variable unset, empty
  or `default`, behavior is unchanged. `repair_session_mode` records the
  session actually used. Experimental, for A/B measurement (#1121).
- Opt-in phase session policy for UltraPlan phase boundaries:
  `COMMANDAGENT_PHASE_SESSION_POLICY` (`shared`, `fresh_per_phase`). With the
  variable unset, empty or `shared`, all phases share one session as before.
  With `fresh_per_phase`, phase 2 and later start from a fresh session and keep
  the structured handoff. Experimental, for A/B measurement (#1122).

Invalid values of either variable fail before the first model call, with a
fixed message that does not echo the input.

### Changed

- Compatible reasoning replay (`COMMANDAGENT_COMPATIBLE_REASONING_REPLAY=1`)
  now works together with a v1 provider-billed wallet instead of being refused
  before the request. The wallet reserves and counts exactly the posted bytes.
  Replay stays off by default; with replay off or without a wallet the request
  body is unchanged (#1124).

### Fixed

- In the eval-events JSONL, the numbers of `compaction_over_budget`
  (`remaining_chars`, `budget_chars`, `context_budget`) stay readable when a
  registered config value equals one of those key names. The value is still
  masked everywhere else (#1106).
- The six `reasoning_replay_*` field names are protected only on the events
  that write them (`provider_request`, `provider_response`). A credential equal
  to one of these names is no longer returned as a plain dynamic key by the GUI
  evidence projection (#1128).
- The requirement-plan tests no longer depend on the length of `TMPDIR` or
  `CARGO_TARGET_DIR` (#1109).

## [0.1.2] - 2026-11-29

### Added

- Replay compatible reasoning (`reasoning_details`, `reasoning`,
  `reasoning_content`) on the `openai-compatible` Chat Completions client
  during tool loops, opt-in with `COMMANDAGENT_COMPATIBLE_REASONING_REPLAY=1`.
  With the variable unset the request body is unchanged. Replay together with
  a run budget stops with an explicit error for now (#1103; follow-up #1124).
- Record the provider's own finish reason as `provider_finish_reason` in
  `provider_turn_duration` for Chat Completions, Responses and LM Studio; the
  field is left out when the provider returns none (#1104).
- Report the limit and the measured count when a profile tool's arguments are
  refused for size (`too_many_elements`, `arguments_too_deep`,
  `arguments_too_large`). Limits and refusal codes are unchanged (#1087).

### Fixed

- Compaction at the four-message floor removes a removable protected run
  instead of sending over budget, and records `compaction_over_budget`
  (numbers only) when the request stays over budget (#1096).
- Compaction removes a single-call reply together with its unprotected output
  instead of one message at a time (#1097).
- Refuse exactly 512 raw JSON values followed by a trailing comma at the end of
  input, or before a closing `]`, as `malformed_json` instead of
  `too_many_elements`. The same input before a closing `}` inside an object was
  already `malformed_json` and is now pinned by a test (#1099).
- At the element limit, count a number by its JSON lexical form, so a valid
  token outside the `serde_json` range (for example `1e400`) is counted (#1100).
- At the element limit, count only a complete value: an opening bracket alone
  or an undelimited scalar (`nullx`, `0x`) is no longer counted (#1101).

## [0.1.1] - 2026-11-27

### Fixed

- Compaction removes a reply's tool calls together with the outputs that
  answer its call IDs, and serves the context budget first by removing
  protected groups whole, oldest first. A long run no longer ends with
  `OpenAI function_call call_id correlation invalid` after compaction left an
  output without its call; the correlation check itself is unchanged (#1088).

### Security

- Upgrade `url` to 2.5.9 (and `form_urlencoded` to 1.2.3) to clear
  RUSTSEC-2026-0592, a stack overflow in `Url::origin()` on nested `blob:`
  URLs (#1091).

## [0.1.0] - 2026-11-22

First stable release, graduating from the `v0.1.0-rc.*` tags. It includes
every change listed below since this file began.

- Stop repeated output-limit responses without tool calls after two occurrences
  since the last successful Write/Edit, retaining Recovery handoff and per-turn
  execution telemetry (#440).

### Added

- Replay archived Next.js create failures through real Recovery tools, registered
  checks, Browser observation and candidate adoption; recognize provable JSON
  rename destinations without granting dynamic helper paths (#459).
- Retain whole-project TypeScript diagnostics after Next.js type failures, group
  shared import contracts for repair, and check proven local JSON-wrapper request
  mismatches with archived assignment/build/browser regressions (#457).
- Redesign GUI Overview as a product landing page for the verified-result flow,
  honest safety principles, first use, extension boundaries, and live readiness.
- Define the GUI extension boundary as four dependent layers, with consistent
  source/status/hash/assurance metadata, safe registration routes, and
  synchronized English/Japanese guidance.
- Add explicit `--allow` tool-class policy, Git workspace warnings and exit
  diffs, and doctor-visible `--offline` scope.
- Add the repository's MIT License, contribution guide, and changelog.
- Add Next.js domain generation rules, conservative API response-shape checks,
  and frozen HTTP/file oracles for data protection and business constraints (#442).
- Add documented `just` development tasks and a reproducible Dev Container.
- Reorganize CLI, GUI, and extension documentation by reader, with stable GUI
  compatibility anchors, simultaneous EN/JA indexes, and an in-app help map.
- Split the GUI Trial into fixed instruction, live status, compact history, and
  terminal result-detail pages with state-aware reconnect links.
- Show typed StepPlan task progress and terminal outcomes on GUI Trial status
  and result-detail pages, including failed-task evidence and legacy-session
  unsupported handling.
- Show and copy the delegated GUI Trial working directory on live and result
  pages, separately from run records, through a token-authenticated path API.
- Explain the final failed GUI Trial interval with a shared bounded typed
  projection, exact StepPlan evidence and workspace state, plus auth-mode-aware
  read-only recovery-document, keyboard copy, and confirmation-preserving
  continuation-prefill actions.
- Run a resolved Gate 4 Recovery Plan from the GUI only after an exact-byte,
  identity-bound confirmation, with normal monitoring, cancellation, and
  reasoned drift/treatment/pending-request/lease/stale-hash refusals.

### Changed

- Emit exactly one `time_profile` event right after every `stop` in the direct
  CLI and the TUI (success, error and interrupt), also when the total rounds to
  0 ms; unobserved values stay `null` (#1062).

### Fixed

- Read pack candidates in the REPL from the same roots and in the same order as
  the CLI (`--extension-root` direct layout, `packs/<id>/<version>`, then the
  workspace), refuse candidates that fail pin or supply-source checks with a
  reason, and re-validate the confirmed pack before recording or dispatching
  (#1057). Gate 1 refusals for pin mismatches, symlinks out of the root and
  unreadable pin files now say why the pack was refused (#1082).
- Read events files line by line so a cut UTF-8 character or broken JSON line
  no longer hides its valid neighbours: strict readers fail with the line
  number, tolerant readers skip the line. Mask registered values in the
  projected run summary fields (#1059).
- Apply the locale glyph rules to `/plan` output, so ASCII locales such as
  `LC_ALL=C` show ASCII forms of ✓ and ▶ (#1048).

- Retry eligible rejected Recovery treatments from retained control within the
  configured run limit, with fresh diagnostics, safe continuation plans and
  semantic cycle detection. Keep unavailable observations and unsafe adoption
  non-retryable (#458).

- Bind create-origin Recovery inspection to read-only work while retaining API
  diagnostics and bounded related definitions through repair and registered
  verification. Preserve original context across Recovery continuations (#456).

- Classify Node verification from the executed script, retain future test and
  exact hook checks, and identify weak-evidence commands in final acceptance (#439).
- Register exact Recovery JSON outputs from real Next.js routes containing
  harmless templates, regex, division, and one local writer helper. Reject
  hidden identity mutation and retain isolated observation/source gates (#429).

- Require implement steps to replace their expected engine scaffold pages even
  when earlier API routes satisfy the run contract. Preserve verified existing
  artifacts and Bash changes, and record step IDs and source hashes for
  iteration short-circuit decisions (#420).
- Let successful form-style browser interactions pass the release gate when an
  input changes state on a visible surface with no start control.
- Explain GUI Trial automatic-intent ambiguity with actionable `作成` / `修正`
  retry guidance while retaining route candidates as technical detail.
- Let GUI Trial show an honest unmeasured Gate 1 card for unclassified
  Next.js create requests while preserving measured family routing and all
  other ambiguity rejections.
- Scroll and focus the Trial document viewer after a successful recovery-file
  open, and announce the opened document without reporting failed reads as
  successful.
- Make the documented PTY commands execute the ignored integration suite.
- Repair maintained documentation links and GitHub-style heading anchors, and
  bind bilingual table, flag, and slash-command counts to the implementation.
- Keep `profiles/` out of legacy local-pack discovery when an extension root
  contains both draft profiles and `packs/`.
- Let `--packs` skip malformed local candidates with warnings so valid local
  packs remain listed.

## Historical note

This changelog was introduced while the project was at version 0.1.0
(2026-07). For changes made before this file began, consult the Git history and
[`docs/dev/mechanism-ledger.md`](docs/dev/mechanism-ledger.md).
