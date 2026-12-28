# Slash Commands

[日本語](../ja/slash-commands.md) | [Guide index](../README.md)

Enter slash commands at the interactive `commandagent>` prompt. `/help` is
rendered from the same command registry used for dispatch, so it is the runtime
source of truth for the installed binary.

## Command reference

The general command registry contains 23 primary entries. `/quit` is a separately
accepted command name and an alias of `/exit`, giving 24 accepted names in total.
Two more names, `/directive` and `/confirm-directive`, are handled outside this
registry; see the Gate 3/4 dedicated commands section below.

| Command name | Usage shown by `/help` | Behavior |
| --- | --- | --- |
| `/help` | `/help [command]` | Show grouped commands, or detailed usage and an example for one command. |
| `/confirm` | `/confirm <hash>` | Persist the reviewed Gate 1 card and immediately execute its request. A matching `sha256:` prefix needs at least eight hexadecimal digits unless strict confirmation is enabled. |
| `/status` | `/status` | Show current execution first, followed by effective session configuration and readiness. |
| `/model` | `/model <id>` | Set the executor model used by new Gate 1 cards in this REPL session. An OpenAI model ID is validated with the same policy as startup. |
| `/provider` | `/provider <name>` | Set the executor provider used by new Gate 1 cards in this REPL session. Accepts only `ollama`, `lm-studio`, `openai`, `gemini`, and `anthropic`; the generic `openai-compatible` provider is not selectable here. |
| `/profile` | `/profile <name>` | Set the explicit profile used by new Gate 1 cards in this REPL session. |
| `/clear` | `/clear` | Clear the terminal screen without discarding the most recent result. |
| `/last` | `/last` | Render the most recent REPL result again. |
| `/doctor` | `/doctor` | Diagnose configuration files, provider readiness, interaction probes, and the local environment. Depending on the configured provider, reachability checks connect to that host (for example OpenAI /v1/models or Responses, Ollama, or LM Studio); a check is skipped when its API key is absent. |
| `/packs` | `/packs` | List compatible admitted and local packs with the same columns and ordering as `commandagent --packs` for the active profile and intent. |
| `/pack` | `/pack <id@version>` | At Gate 4, select a compatible admitted exact-byte pack and return to a new Gate 1 card. |
| `/runs` | `/runs` | List recent workspace runs and recovery availability. |
| `/resume` | `/resume [run-id\|yaml-path]` | Prepare a recovery UltraPlan and resume it. Not run directly in the REPL: shows `Resume unavailable` with the reason when there is no resumable recovery (or the id/file is not found), otherwise the Gate 1 guidance. |
| `/plan` | `/plan` | Show the active plan and current activity. |
| `/plan-steps` | `/plan-steps <goal>` | Generate and save a step plan; prints its path. |
| `/plan-run` | `/plan-run <goal>` | Generate and run a step plan. Not run directly in the REPL; use `--plan-run`. |
| `/run-plan` | `/run-plan <path>` | Run an existing step-plan YAML file. Not run directly in the REPL; use `--run-plan`. |
| `/ultra-plan` | `/ultra-plan <goal>` | Generate and save an UltraPlan; prints its path. |
| `/ultra-plan-run` | `/ultra-plan-run <goal>` | Generate and run an UltraPlan. Not run directly in the REPL; use `--ultra-plan-run`. |
| `/run-ultra-plan` | `/run-ultra-plan <path>` | Run an existing UltraPlan YAML file. Not run directly in the REPL; use `--run-ultra-plan`. |
| `/setup-interaction-probe` | `/setup-interaction-probe` | Install or validate the managed Playwright interaction readiness probe. |
| `/model-probe` | `/model-probe` | Run the bounded model behavior probe battery. See [Model Behavior Probe](model-probe.md). |
| `/exit` | `/exit or /quit` | Leave the TUI. |
| `/quit` | `/exit or /quit` | Alias of `/exit`; leave the TUI. |

Unknown slash commands are treated as input errors: the REPL suggests the
nearest command when useful and does not start a task or create a run summary.

Plain text creates a Gate 1 card but is not executed yet. Review the card, then
enter `/confirm <hash>` with its printed hash or an admitted prefix to start the run.
Typing `/plan-run`, `/run-plan`, `/ultra-plan-run`, `/run-ultra-plan`, or `/resume` directly
in the REPL does not run it: `/resume` shows `Resume unavailable` with the reason when there
is no resumable recovery (or the id/file is not found) and otherwise shows the Gate 1
guidance, and the other four show the Gate 1 guidance. To run a new request, ask in plain
text and confirm the Gate 1 card with `/confirm <hash>`; a plain-text request starts a new
run and does not continue a plan or recovery, so run plan files with `--run-plan` or
`--run-ultra-plan`. The run started by `/confirm` runs as `/ultra-plan-run`, and runs the
Next.js busy-port and interaction-probe preflight when the effective profile is `nextjs`.
Each execution command has one matching headless flag: `/plan-run` -> `--plan-run`,
`/run-plan` -> `--run-plan`, `/ultra-plan-run` -> `--ultra-plan-run`, `/run-ultra-plan` ->
`--run-ultra-plan`; the preflight runs only for `--plan-run` and `--ultra-plan-run`, not
`--run-plan` or `--run-ultra-plan`. The GUI starts a first run as `--ultra-plan-run` and
continuation or recovery as `--run-ultra-plan`; it does not open a user-chosen YAML, and
the preflight runs only for the first run (`--ultra-plan-run`), not continuation or recovery
(`--run-ultra-plan`). Planning command failures are reported without leaving the REPL.

When the route classifier reply is empty and was cut off by the output limit, the
REPL asks once more with a larger limit (up to 20 s). Re-asking stays available
while each re-ask returns a usable non-empty answer; once a re-ask returns an
empty answer (including one still cut off by the length limit), later requests
stop re-asking for the rest of that REPL session instead of repeating useless
waits. A timeout during a re-ask is tolerated once: only the second timeout in
the session stops later re-asks. An empty first reply that was not cut off by
the output limit is not re-asked.

`/plan` follows the terminal glyph rules of the other TUI displays. The locale
comes from `LC_ALL`, then `LANG`. In a UTF-8 locale the plan card and current
activity show `✓`, `▶`, `○`, `→`, and `·`. In an ASCII locale such as
`LC_ALL=C` those presentation glyphs are replaced with `ok`, `>`, `o`, `->`,
and `|`, so a plain ASCII terminal never receives them. This is the same rule
the banner, footer, and activity lines use.

The full hash is always accepted. By default, a canonical `sha256:` prefix of
8 through 63 lowercase hexadecimal digits is accepted only when it matches the
latest pending Gate 1 card. `COMMANDAGENT_STRICT_CONFIRM=1` restores full-hash
matching. The full frozen hash, never the prefix, is persisted and emitted.

`/provider` switches only among the five built-in providers (`ollama`,
`lm-studio`, `openai`, `gemini`, and `anthropic`). The generic `openai-compatible` provider
—including its base URL and key variable—is configured before startup with the
`--provider`, `--base-url`, and `--api-key-env` flags or a preset. To change it,
adjust the configuration and restart CommandAgent rather than using `/provider`.

## Gate 3/4 dedicated commands

`/directive` and `/confirm-directive` are handled outside the general command
registry. `/help`, `/help <command>`, and the command table above therefore do
not list them. They are available only after a confirmed terminal run reaches
Gate 3 or Gate 4; at any other time the REPL refuses them.

- `/directive <instruction>` proposes a bounded human directive for the current
  Gate 3 or Gate 4 terminal run. The REPL prints the proposal with its directive
  hash and instructs you to confirm it.
- `/confirm-directive <hash>` confirms a pending directive by its exact,
  complete hash and prepares the continuation.

The exact displayed directive hash is required. The Gate 1 `sha256:` prefix
matching described above does not apply to directives, and a directive is not
dispatched before this confirmation.

## Inline flags

Slash input recognizes these overrides before it joins the remaining words into
the goal:

| Inline flag | Values | Effect |
| --- | --- | --- |
| `--profile <PROFILE>` | a profile name | Overrides the configured profile for this command and disables automatic profile inference. |
| `--style <STYLE>` | a style name | Overrides the configured style for this command. |
| `--prompt-layout <stable\|legacy>` | `stable` or `legacy` | Overrides prompt section order for this command. |

They are useful on commands that execute or generate plans. They are parsed for all slash
input, but discovery commands such as `/help` and `/status` return before applying them.

```text
/plan-run --profile nextjs --style compact "Build an app on port 3011"
/ultra-plan-run --prompt-layout stable Improve the current project
```

Typing these examples directly in the REPL shows only the Gate 1 guidance; to run, ask in plain text and confirm the Gate 1 card with `/confirm <hash>` (headless: `--plan-run` and `--ultra-plan-run`).

## Gate 1 pack selection

Append `--pack <id@version>` to a plain request to freeze a compatible admitted
pack in Gate 1. The card shows its selector, exact-byte `sha256:` hash,
injection point, supply source, and byte verification status. Confirmation
installs that exact selection for the run and records `pack_injected` in the
event stream.

```text
Create a Python CLI filter --pack cli-assist@1.1.0
```

Use `/packs` to list choices. After a non-full run, an available `pack_change`
action is performed with `/pack <id@version>`; this produces a new Gate 1 card
and requires a new `/confirm <hash>` before dispatch.

A REPL started with `--pack <id@version>` keeps that pack in place until it
exits. In that REPL, a Gate 1 `--pack` or a Gate 4 `/pack` that names the same
pack, with the same exact-byte hash, dispatches under it without installing it
again. One that names a different pack, or the same `id@version` with other
bytes, is refused with the reason before any provider is asked, and so is a
confirmation of such a card. A `/directive` for a run of such a pack is refused
the same way before it is proposed, so no proposal is made and the run stays at
its Gate 3 or Gate 4. To use that pack, restart the REPL without `--pack`.

The REPL reads the pack of a Gate 1 or Gate 4 card from the same roots and in
the same order as the CLI `--pack`: `--extension-root` first (both `<id>/<version>`
directly under it and `packs/<id>/<version>`), then `packs/<id>/<version>` in
the workspace. A pack that `--pack` holds from an extension root therefore shows
and dispatches from that root on those cards, and its supply source stays
`local` (never `admitted`). `/packs` resolves each selector through the same
roots, so its list names the bytes a card can actually choose; a selector that
several roots hold appears once, with the source the selection would report.

When the roots cannot read the selected pack, or its profile or intent does not
match the route, the REPL refuses with the reason (which never quotes the pack's
contents), does not fall back to a same-named pack in another root, and keeps
reading input. A REPL started with `--pack` fixes that pack on a Gate 1 request
that names no selector; if the route cannot use it, the request is refused with
the reason rather than ending the REPL.

## Goal text and quoting

The parser splits on spaces and tabs except inside double quotes, removes the
double-quote delimiters, and joins the remaining words with a single space.
Single quotes and shell escape syntax have no special meaning. This is a small
command parser, not a shell.

For action commands, put inline flags before or among goal words. A flag token
without a following value is left in the goal rather than treated as an
override. Quote a phrase when preserving its internal grouping makes the input
clearer.

## Multi-line input

At an idle `commandagent>` prompt, end a line with `\` or leave a double quote
open, then press Enter. The editor displays the `... ` continuation prompt and
waits for another line. It submits the command when all double quotes are
closed and the current line does not end in `\`.

```text
commandagent> /ultra-plan-run Build a dashboard \
... with accessible navigation
commandagent> /plan-run "Create a CLI that
... validates configuration"
```

Typing these examples directly in the REPL shows only the Gate 1 guidance; to run, ask in plain text and confirm the Gate 1 card with `/confirm <hash>` (headless: `--plan-run` and `--ultra-plan-run`).

Before the existing word parser runs, the editor removes each trailing
continuation `\` and joins the lines with single spaces. The continuation
backslash and line breaks are therefore not part of the submitted command.
This is editor input continuation, not shell escaping.

## `$(cat <path>)` expansion

After parsing inline flags, CommandAgent repeatedly replaces literal
`$(cat <path>)` forms in the goal with the UTF-8 contents of the referenced
file. The path is resolved by the workspace path guard: relative paths are
rooted at the active workspace, and paths that escape it are rejected. This is
an internal expansion; no shell is started and no other command substitution is
supported.

```text
/plan-steps --profile nextjs "$(cat prompts/site-goal.txt)"
```

Multiple forms are expanded from left to right. If an opening `$(cat ` has no
closing `)`, it remains ordinary goal text. Missing, disallowed, or non-UTF-8
files cause the slash command to fail.

## Profile inference

When neither the CLI nor a selected preset made the profile explicit, each
slash command can infer a profile from its expanded goal and workspace:

1. A Next.js goal token selects `nextjs`.
2. Otherwise, a Python CLI goal token selects `python-cli`.
3. Otherwise, a `package.json` dependency or devDependency named `next` selects
   `nextjs`.
4. Otherwise, the presence of `pyproject.toml` selects `python-cli`.
5. Otherwise, the configured fallback (normally `generic`) remains.

Goal evidence takes precedence over workspace evidence. An inline
`--profile`, CLI `--profile`, or preset `profile` disables inference, including
when the explicit value is `generic`. The `data` profile is not inferred by
this routine and must be selected explicitly.

## Gate 1 required checks

The Gate 1 card and the run verdict read the same profile-level required-checks
decision. For a Next.js create, the card lists `build`, `browser_route`,
`interaction_state`, and `T1_testimony` by default; wordless requests such as a
quiz, calculator, counter, or dashboard still require the browser route and
interaction checks. Model-written plan text does not lower these checks.

Only a request whose whole text exactly matches one of the final closed static
shapes drops `interaction_state`: English
`[Create|Build|Make] [a|an|the] [Next.js|nextjs] static (page|site|website)`
and Japanese
`[Next.js で|Next.jsで] 静的な(ページ|サイト)を(作って|作成して)(ください)`,
with at most one terminal `.`/`!` or `。`/`!`. Any trailing clause, extra word,
negation, `about [...] page` request, or inferred capability keeps
`interaction_state`. That list is final and does not grow.

When a static shape drops interaction, the card shows the English/Japanese
reason and its `full` meaning says interaction is not required. The screen is
still opened in a real browser: a plain screen passes with `browser_route`
only, while any interactive element on the opened screen keeps the run
`partial` naming `required_check_not_run:interaction_state`. Missing Playwright
or screen evidence is also `partial` naming `required_check_not_run:browser_route`
and the `/setup-interaction-probe` remediation.

The card and verdict use the same contract requirement table: a configured
contract (flag or environment, flag first) whose capabilities or evidence name
an old interaction requirement adds `interaction_state`, and an unreadable
contract keeps it on the card. The verdict uses the bound contract and may
require more than the card, never less for the same contract. When it adds a
check the card did not list, the result sheet shows `check added by the
contract's requirements` (`契約の求めで増えた確かめ` in Japanese); direct
`/plan-run` has no card and shows no such line.

`/plan-run` runs the production build once more at the end of final
verification when the profile's required table contains `build`; step builds do
not count. The extra build can add up to about 2 minutes (`DEFAULT_VERIFY_TIMEOUT`
120 s). A failed, interrupted, or timed-out build fails the run; a
dependency-missing, blocked, or policy-rejected build leaves the run `partial`
naming `required_check_not_run:build`. On `/plan-run`, a build that ran and
failed with a missing dependency (for example `Module not found`) is reported as
not-run (`required_check_not_run:build`) and stays `partial`, never `full`.

Known limits:

- If the model, while running commands or a build, places a fake Playwright in the workspace's node_modules, CommandAgent cannot tell it apart. This is rare in normal use. A Playwright installed outside the workspace is still searched after the workspace. (#1625)
- A Next.js run whose contract file requires `browser_interaction` (an ultra run started from a request or with headless `--ultra-plan-run`, and a recovery plan) ends incomplete even when the browser check passes, and the final repair runs up to its limit (#1626). Ordinary runs that pass no contract file are not affected. Before, a run could pass by reading a check record left in the workspace folder; that record is no longer used for the verdict. With a step plan (headless `--plan-run`) and such a contract, the run stops at the step contract check before the final verdict (as before).

## TUI notes

- `/model`, `/provider`, and `/profile` persist only for the current REPL
  process and affect new Gate 1 cards. Existing cards keep their frozen pins.
- History is loaded only from the active workspace's hashed leaf beneath the
  state directory. The legacy shared `history.txt` is preserved but ignored.
- Enter queues input typed while a command is running: at most 10 lines, each at
  most 4096 bytes. Backspace edits pending input.
- Ctrl-C interrupts. Esc clears non-empty pending input; otherwise it
  interrupts. Repeating an interrupt force-finalizes.
- `/resume` shows `Resume unavailable` with the reason when there is no resumable
  recovery (or the id/file is not found); otherwise it shows the Gate 1 guidance.
- `/exit` and `/quit` are recognized only as the complete trimmed input.
