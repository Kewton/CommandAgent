# Troubleshooting

[日本語](../ja/troubleshooting.md) | [Guide index](../README.md)

Start by confirming the active workspace, selected preset, provider roles, and
model IDs. In the TUI, `/status` shows effective configuration and readiness;
`/runs` shows recent run and recovery information. Runtime evidence is normally
written under `<workspace>/.commandagent/runs/<run-id>/`; existing `.anvil/` run
inputs remain readable during migration.

## REPL starts in Collecting after a previous run

After a confirmed run ends and CommandAgent exits, the next REPL process starts in
the normal Collecting state and leads to a new Gate 1. A confirmation is restored
only when the current event stream has a matching `route_confirmed` card and a
later Gate-1 execution `tui_command_stop`, and the record's workspace is the
current workspace. You do not need to move or clean `boundary-confirmations` under
the state directory (`--state-dir`, default `~/.local/state/commandagent`).

If a confirmation record is damaged, startup prints one warning line with the
count and first path, leaves the record untouched, and continues in Collecting.
To confirm that same card again, move the damaged record file out of
`boundary-confirmations` yourself; CommandAgent never deletes or moves it.

## A new request in the same REPL session after a run ends

After a full, limited, failed, or interrupted run ends, typing a new plain-text
request in the same REPL session shows a new Gate 1 card. That card needs its
own confirmation; nothing from the previous card carries over, including the
earlier confirmed-run tool scope. Until the new Gate 1 starts, `/directive`,
`/pack`, `/packs`, and the recovery actions for the finished run keep working.
Cancelling the new card with `n` returns to the finished run's actions (or to
Collecting when there was no finished run). The finished run's evidence,
verdict, sheet, and event stream stay unchanged; a second request with the same
card hash writes a run-suffixed sheet name instead of overwriting the first.

When the current event stream already contains a `route_confirmed` event, the
next request starts a fresh run event stream under the default
`.commandagent/runs/<new id>/events.jsonl` location (even when
`COMMANDAGENT_EVAL_EVENTS` is set). The rotated Gate 1 card prints a one-line
notice with the new path before confirmation. After `UnmeasuredComplete`, a
second request now also rotates this way (it previously reached Gate 1 on the
old stream). A request typed right after a run that starts with `y` or `n` is an
ordinary request, not a confirmation.

Known limits: `/pack` flows still share the finished run's stream, so their
summary overwrites it, and a `/pack` run that fails before its own stop can read
the previous stop; a route refusal leaves a run directory with only classifier
events, and cancelling a rotated card with `n` leaves a directory with only
`bash_sandbox_status` and `route_proposed`; `/runs` lists such directories
without a result. Later rotated runs (and protected first runs after rotation)
list in `Changed files` only the paths recorded by the runner's tool/step
events; edits made by Bash or other unrecorded processes are not captured, and
when no paths were recorded the list says `not recorded` (a truncated list says
`at least N`) rather than using workspace-wide git status; plan, evidence and
run directories are not listed. Single-request REPLs, headless runs and GUI
delegation keep the git-status list. Reopening a finished run with
`COMMANDAGENT_EVAL_EVENTS` still appends its return `run_start` and rewrites
the summary to running at startup (existing behavior kept as a limit); ending
that session closes the open segment. `/directive` or `/pack` after cancelling
a second card keeps the protected stream's recorded list and never adds the
cancelled run directory.

## `request_already_satisfied`: the folder already held what was asked for

With the `generic` profile, a run is judged by the files it created or changed.
Files that were in the folder before the run, and that it did not change, do not
count, so a run that builds nothing is not reported as passed only because a
matching page is already there. When the files counted for the run (with those of
a run it recovers) do not satisfy the checks, but the folder as a whole does, the
run says so with `warning: request_already_satisfied` and still ends as a
failure. Ask for a change to the existing file, or check it yourself.

A run of the recovery plan a failed run names, started with `--run-ultra-plan`
(also for a run that failed in the REPL), counts what the run that saved the plan had
created or changed and is still as it left it, measured from the start of the
first run. An edited plan carries nothing over. Neither does a run in a folder
with more than 20,000 files or 256 MiB, or a recovery that was interrupted
before it saved a new plan.

An application split over several files is judged as one. When the run changes a
source file that was already there, the source files joined to it by name count
with it: a file names another by its file name (`app.js`), by a quoted path
(`"./TodoForm"`), or on an `import`, `from`, `use`, `mod`, `include`, `using` or
`require` line (there a bare name means a file of the same kind), in either direction and over any number of steps. A file the run
creates, a document, and a test join nothing, and a file over 1 MiB is not read
for names. An `index.*`, `__init__.py` or `mod.rs` file also goes by the name of
its folder. Kotlin (`.kt`) and Swift (`.swift`) files of one folder are joined
to each other without an import.

To compare, the run takes a content digest of the folder when it starts. It does
not read credential files such as `.env` or `*.pem`, does not follow links, and
leaves out generated directories such as `node_modules` and `target` and log
files (`*.log`, `*.jsonl`). In a folder
with more than 20,000 files or 256 MiB, or when no digest could be taken, only
the files written by the file tools count, and files written by a shell command
are not counted. In a Git repository, ignored files count only when a file tool
wrote them.

## A Bash command is refused as `unreadable shell text`

CommandAgent reads a Bash command before it runs it, and refuses one that it
cannot read to the end. A command over one of these sizes is refused too, as
`unreadable shell text` or as `the command is too long or nests too deeply to be
checked`:

- more than 384 KiB of command outside heredoc bodies;
- more than 128 KiB of heredoc bodies that a program or shell receives, a body
  inside another counted again (a body that `cat` only writes to a file is not
  counted);
- more than 128 heredocs read one inside another.

A word with more than 256 brace groups to expand is refused too. Write long
content to a file with the `Write` tool, or with a quoted `cat` heredoc, and run
the file. Close every heredoc with its delimiter line.

Under the container scope, a command with more than 128 `cd` that can also
delete, move, or change the rights of a file is refused, since the folders are
not followed that far. Split it into shorter commands.

## `GEMINI_API_KEY is not set`

This is the exact startup error when either selected provider role is Gemini
and `GEMINI_API_KEY` is absent or empty in both the process environment and the
active workspace's `.env`.

1. Obtain a key from [Google AI Studio](https://aistudio.google.com/app/apikey).
2. Set `GEMINI_API_KEY` in the shell that launches CommandAgent, or place
   `GEMINI_API_KEY=<secret>` in `<workspace>/.env`.
3. If using `.env`, confirm that `--cwd` points at the directory containing it.
4. Do not use `GOOGLE_API_KEY`; CommandAgent reads only `GEMINI_API_KEY`.
5. Restart CommandAgent. Do not print the key while checking it.

See [provider credential configuration](providers.md#configure-credentials).
The analogous OpenAI error is `OPENAI_API_KEY is not set`. Set it in the
launching process environment; OpenAI credentials are not read from workspace
`.env`.

## `preflight: port N is busy`

The message contains the actual numeric port and, when `lsof` can identify it,
the owning PID and command. For example:

```text
preflight: port 3011 is busy: pid 1234 (node)
```

### Why the preflight runs

The check runs only for the effective `nextjs` profile on generate-and-run
actions: CLI or TUI `plan-run` and `ultra-plan-run`. It uses a port recognized
in the goal, or `3011` when the goal names no port. CommandAgent first attempts
to bind `127.0.0.1:<port>`; a failed bind is treated as busy. `lsof` lookup is
informational, so the owner can be `unknown owner`.

### Choices and non-interactive behavior

In an interactive terminal, the prompt is:

```text
Choose [k]ill / [a]bort:
```

- `k` or `kill` sends SIGTERM to the detected PID on Unix and continues. If no
  PID was detected, the kill choice fails safely.
- Any other answer aborts with `preflight aborted: port N is busy`.
- With `--yes`, CommandAgent fails with `--yes never auto-kills processes`.
- Without a TTY (for example from the GUI), it fails with
  `preflight: port N is busy: <owner>; stop the process using port N or use a
  different port, then retry`.

Prefer stopping or reconfiguring the known service yourself, or change the
requested port in the goal. Never kill an unknown PID without identifying it.

When a command run by CommandAgent stops, it stops the process group of the
command it started. A descendant that leaves that group is not chased; this is
a known limit.

## `preflight: interaction probe unavailable`

For the same Next.js generate-and-run actions, CommandAgent checks whether
Playwright is available. If not, it prints the reason followed by this exact
remediation:

```text
run /setup-interaction-probe (or commandagent --setup-interaction-probe) to enable interaction release checks
```

The run continues with degraded interaction gates rather than pretending that
behavioral verification passed. The final status can therefore be partial. Run
the setup command from the workspace, allow its Playwright installation to
finish, then retry. The managed files remain under
`.anvil/tools/interaction-probe`. An explicit module search directory can be
set with `COMMANDAGENT_PLAYWRIGHT_DIR` or legacy `ANVIL_PLAYWRIGHT_DIR`.

## Next.js required browser checks stay partial

A Next.js create requires the checks on its Gate 1 card by default, including
`browser_route`, `interaction_state`, and `T1_testimony`. A required check that
did not run cannot produce `full`: the run reports `partial` and names
`required_check_not_run:browser_route` or
`required_check_not_run:interaction_state` (and
`required_check_not_run:T1_testimony` when the T1 check did not run). Follow
the card and the `/setup-interaction-probe` line when Playwright is missing.

Only an exact final closed static shape request drops `interaction_state` from
the card and verdict. The card shows the English/Japanese drop reason and its
`full` meaning says interaction is not required. The opened screen is checked
with the shared interactive-element selector; any interactive element found
keeps the run `partial` naming `required_check_not_run:interaction_state`.
Links alone do not count, and an element that only has a click handler with no
semantic role or listed attribute cannot be detected. Screen-only evidence is
stored in the separate `browser-screen.json` file and is never read as
interaction evidence. A static shape whose screen evidence is missing is
`partial` naming `required_check_not_run:browser_route`.

Recovery uses the recorded original intent (`create` or `fix`) when available;
if the record is missing or invalid it uses `create` and records
`recovery_original_intent_unavailable:missing` or
`recovery_original_intent_unavailable:invalid_record` in the release-gate
reasons. Overlay profiles keep their base profile's required checks.

A configured contract whose capabilities or evidence name an old interaction
requirement adds `interaction_state` on card and verdict; an unreadable contract
keeps it on the card. The verdict may require more than the card, never less for
the same contract; when it adds a check the card did not list, the result sheet
shows `check added by the contract's requirements` (Japanese:
`契約の求めで増えた確かめ`). Direct `/plan-run` has no card and shows no such
line.

`/plan-run` runs the production build once more at the end of final verification
when the required table has `build`; step builds never count. The extra build
can add up to about 2 minutes (`DEFAULT_VERIFY_TIMEOUT` 120 s). A failed,
interrupted, or timed-out final build fails the run; a dependency-missing,
blocked, or policy-rejected final build stays `partial` naming
`required_check_not_run:build`.

Known limits:

- If the model, while running commands or a build, places a fake Playwright in the workspace's node_modules, CommandAgent cannot tell it apart. This is rare in normal use. A Playwright installed outside the workspace is still searched after the workspace. (#1625)
- A Next.js run whose contract file requires `browser_interaction` (an ultra run started from a request or with headless `--ultra-plan-run`, and a recovery plan) ends incomplete even when the browser check passes, and the final repair runs up to its limit (#1626). Ordinary runs that pass no contract file are not affected. Before, a run could pass by reading a check record left in the workspace folder; that record is no longer used for the verdict. With a step plan (headless `--plan-run`) and such a contract, the run stops at the step contract check before the final verdict (as before).

## Footer rendering problems

If the fixed footer overlaps output, leaves cursor artifacts, or behaves badly
inside a terminal multiplexer, disable it for that invocation:

```bash
commandagent --footer off
```

Scrollback breadcrumbs remain. `--no-footer`, top-level/preset
`footer = "off"`, and non-empty `COMMANDAGENT_NO_FOOTER` or
`ANVIL_NO_FOOTER` are alternative controls. `NO_COLOR` removes color but does
not disable the footer. After an abnormal exit, resetting or reopening the
terminal can clear a scroll region left by the terminal emulator.

## Model ID does not exist

CommandAgent normally passes model IDs to the selected provider without a
cross-provider catalog. The one guarded alias is the built-in OpenAI model ID
`gpt-5.6`, which is rejected before dispatch for every OpenAI role — executor,
planner, and classifier. Use an exact `gpt-5.6-luna`, `gpt-5.6-terra`, or
`gpt-5.6-sol` ID, or an available snapshot-qualified Luna/Sol ID. This check
applies only to the built-in OpenAI provider, not to the generic
`openai-compatible` transport, which forwards the model ID unchanged. In the
REPL, `/model <id>` and a `/provider openai` switch repeat the executor check.
Other nonexistent, unavailable, or unauthorized models fail at provider-call
time.

### What the failure looks like

- Gemini surfaces `Gemini streamGenerateContent API failed: <status>` or
  `Gemini interactions API failed: <status>`.
- OpenAI surfaces an `OpenAI request failed: HTTP <status>` error; Luna uses the
  Chat Completions endpoint and existing models retain Responses.
- Ollama surfaces `Ollama /api/chat failed: <status>` after configured retries.
- A TUI command prints an error/failure block and returns to the REPL; a direct
  CLI action exits nonzero with `error: ...`.

Cloud-provider `provider_error` events include the HTTP status and a bounded
response-body snippet in the run's `events.jsonl`; the terminal error itself is
intentionally shorter. Exact status codes and provider wording can vary.

### Recovery

1. Confirm `/status` shows the intended provider for both executor and planner.
2. Copy an available model ID from that provider's current model list; IDs are
   provider-specific and can include versions or tags.
3. For Ollama, run `ollama list` or query `<ollama-host>/api/tags`, then
   `ollama pull <model-id>` if needed.
4. Correct `--model` and, separately, `--planner-model` or their preset fields.
5. If the ID exists but access is denied, check the account/project, key
   permissions, billing, region, and model availability at the provider.

Do not weaken verification or increase retries to hide a deterministic invalid
model error.

## Ollama is not running

A stopped or unreachable Ollama server normally appears as a request/connect
error after the initial attempt and configured retries, often with operating-
system text such as connection refused. Diagnose the configured host directly:

```bash
curl http://localhost:11434/api/tags
ollama serve
```

If Ollama is already managed as an application or service, start or restart it
through that manager instead of launching a second server. Then verify:

- `--ollama-host` is reachable from the environment running CommandAgent;
- the value is a base URL without `/api`;
- container-to-host networking uses an address visible from the container;
- firewalls or proxies allow the connection; and
- `/api/tags` lists the exact executor and planner model IDs.

See [Ollama host and models](providers.md#ollama-host-and-models). Raising
`--chat-timeout-secs` does not fix a server that is not listening.
