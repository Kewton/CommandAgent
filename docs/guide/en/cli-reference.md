# CLI Reference

[日本語](../ja/cli-reference.md) | [Guide index](../README.md)

`commandagent [OPTIONS] [GOAL]...` starts the interactive TUI when no action is
selected. A trailing goal can contain multiple words without quoting because it
is collected as the final argument list. The installed binary remains the
authority: use `commandagent --help` when its version differs from this checkout.

## Invocation

Use one of the action-selector flags for a direct command, or omit all of them
for the TUI. The action selectors are `--workflow`, `--prompt`, `--plan-steps`,
`--plan-run`, `--run-plan`, `--ultra-plan`, `--ultra-plan-run`,
`--run-ultra-plan`, `--validate-plan`, `--setup-interaction-probe`, `--runs`,
`--ux-demo`, `--model-probe`, `--doctor`, `--operator-check`, and `--extensions`. The offline pack
actions `--packs`, `--pack-verify`, and `--pack-pin`, generated-artifact actions
`--completions` and `--generate-man`, config actions `--init` and `--init-config`, and
delegated manifest actions `--validate-manifest` and `--init-profile` are
displayed in the same `Actions (use one)` help group. In the help output the
`Quick Start` group appears first, followed by the `Actions (use one)` group.
CommandAgent rejects combinations whose action contracts are mutually exclusive, either in Clap
before parsing finishes or in the resolved configuration after parsing; see
[Conflicts and combinations](#conflicts-and-combinations).

Clap also generates `-h`/`--help` and `-V`/`--version`. They are not part of the
74 application flags below. The hidden `--completion-contract-json <PATH>` is an
internal integration surface and is intentionally not a public user flag. The
hidden `--step-wall-clock-cap-secs <SECONDS>` sets the per-stage wall-clock cap
described in [Configuration](configuration.md#environment-variables); the preset
`step_wall_clock_cap_secs` and `COMMANDAGENT_STEP_WALL_CLOCK_CAP_MS` set the same
value. The hidden `--bash-timeout-secs <SECONDS>` sets the time limit of one Bash
command of the model (default 180; also `COMMANDAGENT_BASH_TIMEOUT_SECS` and the
preset `bash_timeout_secs`, in that order after the flag). Unlike the step cap, a
zero, negative, or non-numeric value is an error in each of the three; see
[Configuration](configuration.md#environment-variables). The hidden `--stream-idle-timeout-secs <SECS>` and `--stream-total-timeout-secs
<SECS>` bound a streamed turn only (see [Streamed turn deadlines](#streamed-turn-deadlines));
they are real flags, also settable from a preset, but are kept out of the counted
public set.

## Option order and `--`

Write every option before the goal. The goal takes all remaining words, so a
known option (including `-h` and `-V`) written after the first goal word would
become goal text. CommandAgent refuses it instead of applying it: exit `2`, before
a run starts, with no provider call, run directory, or run summary. The same
applies to a stray word after another action, such as
`--doctor foo --offline`.

```bash
# Refused: --offline comes after the goal.
commandagent --plan-run "add a CLI" --offline

# Correct.
commandagent --offline --plan-run "add a CLI"
```

Everything after `--` is goal text, even when it looks like an option:

```bash
commandagent --plan-run -- add a --yes flag to the tool
```

Option-like text inside one quoted goal, and words that are not options of this
program (such as `--pattern` or `-p 4003`), are accepted as goal text. A goal
that *starts* with `-` needs `--`.

## Flag reference

`commandagent --help` prints every public flag under these headings in the order below. `commandagent -h` prints only the basic flags in `Quick Start` and `Actions (use one)` and ends with a note to run `commandagent --help` for all options.

### Quick Start

| Flag | Argument | Default when omitted | Description | Related |
| --- | --- | --- | --- | --- |
| `--provider` | `<PROVIDER>`: `ollama`, `lm-studio`, `openai`, `gemini`, `anthropic`, or `openai-compatible` | `ollama` | Select the executor provider. | [Providers](providers.md) |
| `--model` | `<MODEL>` | `qwen3.6:27b-coding-nvfp4` | Set the executor model ID. | [Providers](providers.md) |
| `--preset` | `<PRESET>` | none | Select a named `[preset.<name>]` assembled from configuration files. | [Presets](configuration.md#presets) |
| `--no-preset` | none | off | Ignore `default_preset` and the preset it names for this invocation. Conflicts with `--preset`. | [Presets](configuration.md#presets) |

### Actions (use one)

| Flag | Argument | Default when omitted | Description | Related |
| --- | --- | --- | --- | --- |
| `--init` | none | off | Run the interactive first-run setup wizard to detect a local provider or configure an API key, writing configuration without overwriting existing files. | [Config template](#config-template) |
| `--doctor` | none | off | Diagnose configuration files, provider readiness, interaction probes, and the local environment. Depending on the configured provider, reachability checks connect to that host (for example OpenAI /v1/models or Responses, Ollama, or LM Studio); a check is skipped when its API key is absent. | [Slash `/doctor`](slash-commands.md#command-reference) |
| `--prompt` | `<PROMPT>` | none | Execute one minimal-loop Run with this prompt instead of entering the TUI. | [Examples](#examples) |
| `--extensions` | none | off | Inspect profiles, overlays, packs, usability reasons, and the latest journal record under the extension root. | [Conflicts](#conflicts-and-combinations) |
| `--packs` | none | off | List compatible admitted Pinned Rule Packs and conformant packs found under `--extension-root`, including each source. Requires `--profile` and `--intent`. | [Conflicts](#conflicts-and-combinations) |
| `--pack-verify` | `<DIR>` | none | Run strict conformance for one pack directory and print the same JSON report as `pack_conformance`. | [Conflicts](#conflicts-and-combinations) |
| `--pack-pin` | `<DIR>` | none | Create `pack.sha256` after green conformance, keep an identical pin unchanged, and reject a stale pin. | [Conflicts](#conflicts-and-combinations) |
| `--workflow` | `<PATH>` | none | Run a declarative workflow-circle definition. Mutually exclusive with `--intent`. | [Examples](#examples) |
| `--plan-steps` | none | off | Generate and save a step plan for the trailing goal. | [Action exclusivity](#conflicts-and-combinations) |
| `--plan-run` | none | off | Generate and run a step plan for the trailing goal. | [Action exclusivity](#conflicts-and-combinations) |
| `--run-plan` | `<RUN_PLAN>` path | none | Run an existing step-plan YAML file. | [Action exclusivity](#conflicts-and-combinations) |
| `--ultra-plan` | none | off | Generate and save an UltraPlan for the trailing goal. | [Action exclusivity](#conflicts-and-combinations) |
| `--ultra-plan-run` | none | off | Generate and run an UltraPlan for the trailing goal. | [Action exclusivity](#conflicts-and-combinations) |
| `--run-ultra-plan` | `<RUN_ULTRA_PLAN>` path | none | Run an existing UltraPlan YAML file. | [Action exclusivity](#conflicts-and-combinations) |
| `--validate-plan` | `<PATH>` | none | Validate a step-plan or UltraPlan YAML file without executing it; errors include line and column numbers. | [Plan YAML editing](plan-yaml.md) |
| `--setup-interaction-probe` | none | off | Install or validate the managed Playwright interaction probe. | [Probe unavailable](troubleshooting.md#preflight-interaction-probe-unavailable) |
| `--runs` | optional `<ID>` | off | List recent Runs, or show one Run by ID, without creating provider clients. | [Slash `/runs`](slash-commands.md#command-reference) |
| `--ux-demo` | none | off | Run the offline presentation UX demo. | [Action exclusivity](#conflicts-and-combinations) |
| `--model-probe` | none | off | Run the bounded model behavior probe battery. | [Model probe](model-probe.md) |
| `--operator-check` | none | off | Check, without a provider call and leaving nothing behind, whether a non-interactive --prompt Run's admission accepts the Admin Policy declarations (Admin Policy Directory = operator root, Pinned Custom Tools = profile tools, structured stages, Spend Cap = run budget) for this configuration, and show their pins. The isolation probe makes and removes a temporary area under the system temporary directory, holds a loopback socket, and starts a sandboxed child. Exit 0 when every check passes, 1 when one fails. | [Check an operator root](profile-tools.md#check-an-operator-root-without-a-run) |
| `--completions` | `<SHELL>`: `bash`, `elvish`, `fish`, `powershell`, `zsh` | none | Generate a completion script from the current Clap definition and write it to stdout. | [Shell completions and man page](#shell-completions-and-man-page) |
| `--generate-man` | none | off | Generate the `commandagent(1)` man page from the current Clap definition and write it to stdout. | [Shell completions and man page](#shell-completions-and-man-page) |
| `--init-config` | none | off | Create `.commandagent/config.toml` from a starter template without overwriting an existing file. | [Config template](#config-template) |
| `--validate-manifest` | `<PATH>` | none | Validate an external profile manifest without running it. | [Manifest v2](../../dev/profile-manifest.md) |
| `--init-profile` | `<ID>` | none | Initialize a draft profile manifest under `--extension-root`. | [Manifest v2](../../dev/profile-manifest.md) |

### Models and Providers

| Flag | Argument | Default when omitted | Description | Related |
| --- | --- | --- | --- | --- |
| `--context-budget` | `<CONTEXT_BUDGET>` integer | `65536` | Set the approximate conversation compaction budget. | [Resolved defaults](#important-resolved-defaults) |
| `--api` | `<chat-completions\|responses>` | `chat-completions` | Explicitly select the OpenAI-compatible API surface; model names never select it implicitly. | [Presets](configuration.md#presets) |
| `--tool-protocol` | `<native\|text>` | provider capability default | Explicitly select native function tools or the established text/XML tool protocol. | [Presets](configuration.md#presets) |
| `--planner-model` | `<PLANNER_MODEL>` | executor model when providers match | Set the planner model ID. Required when planner and executor providers differ. | [Provider roles](providers.md#provider-matrix) |
| `--planner-provider` | `<PLANNER_PROVIDER>`: `ollama`, `lm-studio`, `openai`, `gemini`, `anthropic`, or `openai-compatible` | executor provider | Select the planner provider. | [Provider roles](providers.md#provider-matrix) |
| `--ollama-host` | `<OLLAMA_HOST>` URL | `http://localhost:11434` | Set the Ollama server base URL used by CommandAgent; overrides a preset ollama_host [default: http://localhost:11434] | [Ollama host](providers.md#ollama-host-and-models) |
| `--think` | `[=<true\|false\|low\|medium\|high>]` | omitted | Enable Ollama thinking for every Ollama provider role. A bare flag means `true`; explicit values require `=`, for example `--think=high`. | [Ollama thinking](providers.md#ollama-thinking) |
| `--lm-studio-host` | `<LM_STUDIO_HOST>` URL | `http://localhost:1234` | Set the LM Studio base URL; an optional trailing `/v1` is normalized. | [LM Studio server](providers.md#lm-studio-server-and-models) |
| `--num-predict` | `<NUM_PREDICT>` integer | `8192` | Set the maximum provider output-token request. | [Resolved defaults](#important-resolved-defaults) |
| `--max-iterations` | `<MAX_ITERATIONS>` integer | `12` | Set the minimal-loop iteration budget. | [Resolved defaults](#important-resolved-defaults) |
| `--chat-timeout-secs` | `<CHAT_TIMEOUT_SECS>` integer | `600` if either role uses Ollama or LM Studio; otherwise `180` | Set connect and whole-request timeouts for provider calls. | [Resolved defaults](#important-resolved-defaults) |
| `--chat-retries` | `<CHAT_RETRIES>` integer | `1` | Set retries after the initial provider attempt. | [Cold-start wait](providers.md#cold-start-wait-for-on-demand-backends) |
| `--base-url` | `<URL>` | none | Set the base URL for the generic OpenAI-compatible provider; an optional trailing `/v1` is normalized. | [OpenAI-compatible servers](providers.md#generic-openai-compatible-servers) |
| `--api-key-env` | `<NAME>` | none | Read an optional OpenAI-compatible bearer token from this process-environment variable. | [OpenAI-compatible servers](providers.md#generic-openai-compatible-servers) |

### Planning and Verification

| Flag | Argument | Default when omitted | Description | Related |
| --- | --- | --- | --- | --- |
| `--pack` | `<ID@VERSION>` | preset `pack`, then none | Activate an exact-version Pinned Rule Pack. A conflicting preset pack is rejected before the Run. | [Pack selection](configuration.md#pack-selection) |
| `--pack-hash` | `<SHA256>` | verified `pack.sha256` | Require the selected pack's exact-byte hash. Requires `--pack`. | [Pack selection](configuration.md#pack-selection) |
| `--extension-root` | `<DIR>` | top-level `extension_root`, then none | Load local Pinned Rule Packs and `profiles/<id>/manifest.toml` draft profiles (Stack Presets). External profiles are forced to draft and pinned by exact-byte hash. | [Pack selection](configuration.md#pack-selection) |
| `--prompt-layout` | `<stable\|legacy>` | `legacy` | Choose prompt section order for A/B measurement. | [Precedence](configuration.md#resolution-precedence) |
| `--plan-preset` | `<profile\|none>` | normally `none`; `profile` is selected for explicit `data` fix/investigate cases | Override planner-tier UltraPlan preset selection. `data/fix` can synthesize F1–F3 steps; `nextjs/fix` remains none-equivalent. | [Precedence](configuration.md#resolution-precedence) |
| `--intent` | `<create\|fix\|investigate>` | inferred from the goal | Force intent instead of goal-based resolution. | [Examples](#examples) |
| `--request-pattern` | `<off\|jev>` | off | Classify a direct `--prompt` request with TypeSafe jev (key from JEV_API_KEY) to add request guidance. Default off. | [Configuration](configuration.md#top-level-keys) |
| `--origin` | `<PATH>` | none | Supply the existing failed origin run workspace for `--workflow`. | [Examples](#examples) |
| `--profile` | `<PROFILE>` | inferred, then `generic` | Select a Stack Preset: a compiled profile or an external draft ID. An external ID requires the extension root that declares `profiles/<id>/manifest.toml`. | [Profile inference](slash-commands.md#profile-inference) |
| `--style` | `<STYLE>` | `default` | Pass the plan presentation/generation style. | [Inline flags](slash-commands.md#inline-flags) |
| `--recovery-plan-auto-runs` | `<0..20>` integer | `0` | Automatically execute at most this many validated Recovery Plans after a failed UltraPlan execution, including direct actions, matching REPL commands, and resume (0 disables; total plan executions are at most 1 + this value). | [Plan YAML](plan-yaml.md) |
| `--verify-cmd` | `<COMMAND>` (repeatable) | none | Declare verification command(s) to run (repeatable); passing shows only that the given command(s) passed on the final tree and does not vouch for how strong the command is. | [Presets](configuration.md#presets) |

`--verify-cmd` (repeatable) and the preset `verify_commands` key declare
commands normalized at startup. Passing shows only that those commands passed
on the final tree; arbitrary commands are trusted as approved. Each command has
a 120 s limit and runs through the existing verifier environment and sandbox;
with `--sandbox auto` and no OS backend available they run unconfined. Explicit
non-generic profiles, fix/investigate, plan/resume actions, and REPL `/profile`
are refused while a declaration is active. Direct actions have no Gate 1
approval screen, so their baseline runs at startup; the REPL baseline runs
only after Gate 1 approval. Known test-runner counts that cannot be read are
recorded as cannot be checked and never become full.

In this release a passing declaration never yields `full`, because the check
that detects weakened or deleted existing tests is not available yet. Assurance
stays `reduced`, or `static` when an UltraPlan run builds an interactive app
that is only checked statically. Exit code 0 means every declared command
exited 0, not that the change is accepted. `release_ready` is shown only when
`assurance` is `full`: after `--ultra-plan-run`, a successful `reduced` or
`static` run reports `Release quality completion: not_checked` and
`next_action: "run_acceptance_or_review_changes"` instead of `release_ready`
and `none`. A failed declared command exits `1`, reports `failed` when it had
`release_ready` (a value already lowered by a successful earlier command, such
as `not_checked`, is kept), and keeps `next_action: "fix_command_failure"`. See
[Headless runs](../../user/headless.md).

### Workspace and State

| Flag | Argument | Default when omitted | Description | Related |
| --- | --- | --- | --- | --- |
| `--yes` | none | off | Allow every tool and skip resume confirmation; recognized Bash writes remain workspace-confined. It never auto-kills a busy-port owner. Skips the first-run setup question; a first bare start in a terminal without it still asks. Use only in a trusted workspace. | [Busy ports](troubleshooting.md#preflight-port-n-is-busy) |
| `--allow` | `<read\|write\|bash:verify>` | legacy read access and per-mutation approval | Allow only the selected tool classes; repeat or comma-separate read, write, and bash:verify. Selected mutations are auto-approved, while omitted classes are blocked. | [Security model](../../../SECURITY.md) |
| `--resume` | `<RESUME>` | none | Load the named saved minimal-loop session for a direct `--prompt` run. | [Session options](#conflicts-and-combinations) |
| `--offline` | none | off | Refuse runtime dependency setup and Bash commands containing npm/pnpm/yarn/cargo install, curl, or wget (lexical check, always). When --sandbox applies an OS backend, the OS also refuses outbound network connections from sandboxed commands: macOS allows only loopback (TCP and UDP) and unix sockets; Linux needs Landlock ABI4 (kernel 6.7) or later and then allows TCP only to the dev-server port(s) without restricting UDP, while below ABI4 the network is not confined and only the lexical check applies. Without a backend only the lexical check applies. Provider/API requests are unaffected. | [OS write, read, and network sandbox](#os-write-read-and-network-sandbox) |
| `--sandbox` | `<auto\|required\|off>` | `auto` | Select the OS write sandbox for Bash and verifier commands. `auto` applies it when the backend is available and otherwise continues with lexical checks only; `required` fails those commands when the backend is unavailable; `off` keeps the previous behavior. | [OS write, read, and network sandbox](#os-write-read-and-network-sandbox) |
| `--workspace-scope` | `<container>` | workspace checks | Relax the workspace path checks of Bash, Read, Write, and Edit for a disposable container: relative paths still start at --cwd (.. and absolute paths outside are allowed). Credential files (including /run/secrets and /var/run/secrets), /proc/.../environ and other /proc environment paths, records and state, destructive commands, --allow, --offline, and profile-tool isolation stay in force; verification commands keep write confinement when the OS sandbox is applied. Refused with --sandbox required, COMMANDAGENT_RUN_BUDGET, or a state dir equal to or above the workspace. Proxy and package-index variables (http_proxy, https_proxy, no_proxy, their upper-case forms, PIP_*, UV_*) are passed to child commands; with --offline the proxy variables are not. On Linux a program started from Bash such as Python can rewrite record and state files outside the workspace (see the CLI reference). Use only in a disposable container. | [Container workspace scope](#container-workspace-scope) |
| `--trace` | none | off | Opt in to scrubbed provider request and response traces under the active run directory. | [Troubleshooting](troubleshooting.md) |
| `--state-dir` | `<STATE_DIR>` path | `$XDG_STATE_HOME/commandagent`, otherwise `~/.local/state/commandagent` | Override saved session and REPL history storage; the default loader retains the legacy `anvilminimal` fallback. | [Paths](configuration.md#configuration-search-paths) |
| `--cwd` | `<CWD>` path | current directory | Set and canonicalize the active workspace before config discovery and execution. | [Paths](configuration.md#configuration-search-paths) |
| `--fresh-session` | none | off | Ignore `--resume` and create a session for a direct `--prompt` run. | [Session options](#conflicts-and-combinations) |

### Display

| Flag | Argument | Default when omitted | Description | Related |
| --- | --- | --- | --- | --- |
| `--lang` | `<en\|ja>` | `LC_ALL`/`LC_MESSAGES`/`LANG`, else `en` | Select the language for CLI Pre-flight Approval (Gate 1) confirmation cards (en or ja). Precedence: this flag > top-level lang > LC_ALL/LC_MESSAGES/LANG > default en (ja for ja* locales). | [Top-level keys](configuration.md#top-level-keys) |
| `--events` | none | off | Show the selected run's events in chronological order. Requires `--runs <ID>`. | [Troubleshooting](troubleshooting.md) |
| `--filter` | `<phase\|tool\|provider>` | none | Filter a selected run's events by phase, tool, or provider. | [Troubleshooting](troubleshooting.md) |
| `--json` | none | off | Render --doctor, --extensions, --runs, or --operator-check output as stable machine-readable JSON. | [Slash `/doctor`](slash-commands.md#command-reference) |
| `--quiet` | none | off (`narration = "normal"`) | Suppress presentation narration. | [Top-level keys](configuration.md#top-level-keys) |
| `--summary-json` | none | off | Append one machine-readable terminal run summary as the final stdout line. Omitting it preserves existing stdout bytes. | [Headless execution](../../user/headless.md) |
| `--stream` | `<on\|off>` | on for the TUI, off for direct actions | Carry provider output as a stream and, where an interactive stdin and stdout TTY makes visible chunks possible, render executor and repair chunks (planner machine output stays hidden). An explicit `on` also streams the `openai-compatible` transport where nothing is rendered. | [Top-level keys](configuration.md#top-level-keys) |
| `--footer` | `<on\|off>` | `on` | Control the fixed TUI footer; off keeps scrollback breadcrumbs. | [Footer problems](troubleshooting.md#footer-rendering-problems) |
| `--no-footer` | none | off | Disable the fixed TUI footer. Equivalent in effect to `--footer off`. | [Footer problems](troubleshooting.md#footer-rendering-problems) |

## Text handed to a shell

The path check of the Bash tool reads command text that these tools hand to a
shell, and checks the static paths in it:

| Kind | Tools |
| --- | --- |
| The text is always run by a shell | `eval`, the action of `trap`, `watch` |
| Only the value of an option is | `-c` of the shells, of `su`, `flock` and `script`, and of `npx` and `npm exec` |
| The following words are run as a command | `find -exec`, `xargs`, `parallel`, `npx`, `npm exec`, and prefixes such as `timeout` and `nice`; the two rules above apply to that command |

- A path that leaves the workspace is refused. Relative paths are judged from
  every folder a `cd` before the tool or inside the text can lead to; after a
  `cd` to an unknown folder they are refused. There every operand is refused,
  also one that is not a path, such as a target name of `make`, as when the
  command is given directly.
- At most 4 levels, 64 texts, and 1024 readings of a tool are read for one
  command. A command beyond that, or with a text that cannot be read, is refused.
- After an option that the check does not know, the later words are read as text
  too.
- Where a variable, a default value or a command substitution stands before or
  in place of the first word of a command, the check also reads, within that one
  command, what a shell could still run:
  - the words behind that word;
  - the command with a name written out in its place, when the command itself
    writes the name: a default value (`${X:-eval}`, `${X:=eval}`), a literal
    assignment or array, `echo`, `printf`, `which`, `command -v` or `type -p` in
    a substitution, or a here-document or here-string given to `cat` there. Such
    values and the characters around them are also put together into one name;
  - the value of a `-c` right behind that word, as shell text. It is not read
    when a name in the word points to Python, `jq`, a search tool or an SQL
    client, when the word stands for `git` (a variable named `GIT` or `GIT_BIN`,
    or a default or printed value of `git`), when every value that the command
    writes for the word names one of these programs, or when the variable is named `SSH`,
    `DOCKER`, `PODMAN` or `KUBECTL`. Behind those four names, no word is looked
    for behind the value of an option either.
- So a `-c` value that another program takes can be refused when, read as a
  shell reads it, it names a path that leaves the workspace. A command that
  passes the bounds of this reading (1 MiB of candidates in all, or 4,096
  command words) is refused.
- The refusal names the path.

Remaining limits, by kind:

- text given as a configuration value (version control settings, `make`
  variables, options of transfer tools);
- text for another machine or container (`ssh`, `docker exec`);
- programs in another language (`python3 -c`, `node -e`, `awk`);
- a shell that reads standard input or a here-document;
- words with a variable or a command substitution, unless their fixed part
  already leaves the workspace. Such words include a path that a command inside
  a substitution reads;
- matching changed by shell options;
- of a command whose first word is known only at run time:
  - a value from outside the command, such as an environment variable: the
    command does not say it;
  - a value that the command makes only as it runs: from a loop, `read`, `+=`,
    positional parameters, or another variable or a substitution in an
    assignment;
  - a name made by changing a value or building it another way (`${X#…}`,
    `${X%…}`, `${X/…}`, a `${X:0}` slice, `${!V}` indirection, `printf -v`, a
    `printf` format or other escapes, another printing command, `cat` with a
    file besides), or a later element of an array; where
    variables with several values are joined, not every combination is tried;
  - what only the run-time value holds: a tool, an option or further words (a
    variable that holds `sh -c`), and a text that the program takes in another
    way than right behind it with `-c` (as `eval` or `trap` take it);
  - a `-c` value that the rules above leave out;
  - a folder that such a command changes, which is not used when the later
    commands are judged;
- tools that are not in the table: they get the other checks only;
- a tool that starts the text in another folder by itself (a login shell of
  `su`, `find -execdir`) is judged from the folder of the command;
- a folder or a variable that the text of `eval` changes is not used when the
  commands after it are judged.

A script file that a shell runs is not such a text. The lexical check is one
layer and not a full sandbox. Under `--workspace-scope container`, a command
that hands quoted text to a shell is not relaxed, so these checks refuse it when
its text leaves the workspace, within the limits above.

## OS write, read, and network sandbox

The `--sandbox auto|required|off` flag (default `auto`) controls an OS-level
write sandbox, a home-credential read sandbox, and (for `--offline`) a network
sandbox for the model Bash tool, verification/acceptance commands, and the
runtime dependency setup (the Python `sh -c` and the `npm install`). The lexical
checks still run first; the sandbox adds confinement for the writes, reads, and
(with `--offline`) network the lexical guard cannot see.

- **What the OS closes (when the backend is available):** writes performed inside
  a command or script — `sh -c 'cp ...'`, `eval`, `xargs`, `find -exec`, an
  interpreter's `open(..., 'w')`, `dd of=`, `sed -i`, and an install-time script
  such as `setup.py` or an npm lifecycle script — and hardlinks to an inode
  outside the workspace. Only the workspace, the run's temp directory, the known
  dependency caches, and device files such as `/dev/null` are writable.
- **Read confinement:** reading the home secret locations (`.ssh`, `.aws`,
  `.gnupg`, `.netrc`, `.git-credentials`, `.npmrc`, `.pypirc`,
  `.docker/config.json`, `.kube`, `.config/gh`, `.config/gcloud`) is denied, and
  on macOS a workspace credential named by the #501 rule is denied too; the three
  strict dotenv templates stay readable. This closes the reads the lexical guard
  cannot see: a credential through a non-secret symlink, a file named by an
  environment variable such as `BASH_ENV`, and a name an interpreter assembles at
  run time when that assembled name is itself a denied name. On Linux only the
  home secret locations are denied, so a non-secret symlink to a workspace
  credential is not closed by the read layer. Denying the home npm config means
  an `npm` that reads a private-registry `~/.npmrc` fails inside Bash. On Linux
  the deny list becomes a read-allow list rebuilt at each command's start, so a
  location created after a command starts is not readable inside that command;
  `ls /`, `ls $HOME`, and `echo $HOME/*` fail by design. When a writable location
  (for example the workspace) is the home or an ancestor of a home secret the
  read layer cannot deny those secrets, and the status says the read isolation is
  not effective instead of claiming it is applied; an empty `HOME` is reported
  the same way.
- **Network (`--offline` only):** when the backend is applied, an `--offline`
  run has its outbound connections refused by the OS, so an arbitrary program the
  lexical guard cannot name (`python -c "urllib..."`, `node -e "fetch(...)"`)
  cannot reach the network. macOS denies every network operation except loopback
  (TCP and UDP) and unix sockets. Linux (Landlock ABI4, kernel 6.7) denies every TCP
  connect except the run's dev-server port(s): Landlock matches the port only, so
  the same port on an external host still connects and UDP is not restricted. When
  the dev-server port can be taken neither from the goal nor from the profile,
  Linux refuses every TCP connect, localhost included. Whether Landlock's TCP
  rule also covers a Multipath TCP (MPTCP, `IPPROTO_MPTCP`) socket's connect
  depends on the kernel; on a kernel where it does not, an MPTCP connect goes
  through, a limit of the same kind as UDP (CI records the observed result as the
  `issue672/mptcp` probe verdict). Below ABI4 the network is not confined — the
  `bash_sandbox_status` reason says so. A run that is not `--offline` is
  unchanged.
- **What stays lexical-only:** every command run when the backend is unavailable.
  `--yes`, `--allow bash:verify`, and `--offline` do not close an indirect write
  or a home-secret read by themselves; only the sandbox, when applied, does.
  `--allow bash:verify` admits a command by its classification only, so the
  contents of any script it invokes are limited by the sandbox alone. With `auto`
  and an unavailable backend the dependency setup runs outside the sandbox as
  before and the status records it as not applied; with `required` it fails
  honestly.
- **Modes:** `auto` uses the backend when available and otherwise warns once and
  records `bash_sandbox_status` with `applied=false` and a reason, continuing
  with lexical checks only; `required` fails Bash and verifier commands with
  `bash_sandbox_unavailable`; `off` keeps the previous behavior. The read
  isolation is reported through the same event's `reason` (it names the applied
  read isolation, or is empty for a fully confined sandbox). On macOS the
  backend is Seatbelt and is unavailable under a nested sandbox (`rc=71`); on
  Linux it is Landlock and is unavailable below ABI1 (kernel 5.13), when
  disabled, or when a seccomp filter denies it.
- **TUI:** a status with `applied=false` (and a mode other than `off`) also prints one fixed line in the TUI scrollback, with or without an events file; it names the mode and backend and never echoes the `reason`. An applied sandbox prints nothing.
- Dependency caches (cargo, npm, pip, Playwright browsers) stay writable so
  builds and tests work; they remain a contamination path outside the workspace.

macOS `mktemp` ignores `TMPDIR`; use `mktemp -p "$TMPDIR"` or a template under
`$TMPDIR`. The applied write-probe record is under
`tests/corpus/apps/issue502-indirect-write/fixtures/macos-probe-results.md`; the
applied read-probe record is under
`tests/corpus/apps/issue502-indirect-read/fixtures/macos-probe-results.md`.

## Container workspace scope

`--workspace-scope container` is an opt-in switch for a disposable container. It
relaxes the workspace path checks of Bash, Read, Write, and Edit: relative paths
still start at `--cwd`, `..` is normalized, and absolute paths outside the
workspace are allowed. Credential files (home secret locations, the three
`.env` rules, `/run/secrets`, and `/var/run/secrets`), `/proc/.../environ` and
the other `/proc` environment/memory/fd/cwd/root/maps/auxv paths, CommandAgent records and state
(`.commandagent`, `.anvil`, the state directory, event/summary/trace/browser
evidence outside the workspace, the spill root, and the completion contract),
destructive commands, `--allow`, `--offline`, and profile-tool isolation stay
in force. Read resolves symlinks and checks the resolved path; Write and Edit refuse a symlink as the last component; all three refuse non-regular files (Read lists folders and hides `.git/`, `node_modules/`, and `target/`).

Read also opens the saved output of its own session: a regular file with one
hard link that lies, after symlinks are resolved, inside that session's `bash`
or `kev` folder; the folders are not listed. One call returns whole lines, at
most 400 of them, and the whole result, with the path and the note, is at most
24,000 bytes. When a line of the asked range is left out, the result names the
next `start_line`; for a line that does not fit in one result it points to `sed`
and `cut`. Write and Edit refuse saved output. A refused record path or
`/proc` Read, including these, goes back to the model and counts toward the
run's limit of five path refusals; the sixth ends the run, and repeating the
same refusal ends it earlier.

The run records extra `run_start` fields (`workspace_scope`,
`workspace_scope_container_detected`), a screen/summary line, and outside
changed paths in `changed_paths`. Refused combinations: `--sandbox required`,
`COMMANDAGENT_RUN_BUDGET`, and a state directory that is the workspace itself,
one of its parent directories, or `/`. `--sandbox off` is allowed (lexical checks only).
With `--sandbox auto`, only a relaxed Bash command drops the workspace write
confinement; every other Bash command, verification, and dependency setup keep
it. macOS Seatbelt keeps the read denies, keeps write denial for
records/state, home secrets, and workspace credential files, and re-allows the exact run temp directory last;
Linux Landlock handles read rights and, from ABI 2, a single `AccessFs::Refer`
rule on `/` (no other write rights). On ABI 1 cross-folder rename and hard link
fail and moving a file from an unreadable location to a readable one is denied.
With this option the `reason` field of `bash_sandbox_status` also says that a
relaxed command leaves the write confinement and names the limits of the kernel.

Under `--workspace-scope container`, Bash is relaxed only for commands that can be read completely. Such a command consists of: simple commands joined by `&&`, `||`, `;`, `|`, or a newline, where a pipe leads only into programs that treat it as text or as an archive; literal words, with or without quotes; a literal `cd`; output redirection to a literal file; and `*`, `?`, `[..]` as operands of a few commands that only read. A quoted word that holds a space or a character such as `|`, `;`, `&`, `$`, or `(` is read only where it is printed, searched for, or compared as text. Relaxed: `make install`, `cp app /usr/local/bin/app`, `cd /tmp && mkdir b`. Not relaxed: `cp "$f" /tmp/`, `bash -c 'make install'`. `su`, `ssh`, `watch`, `parallel`, and similar programs are not read at all. A command that is not read completely keeps the ordinary checks and the OS confinement of Bash, and this option adds checks for it: reads of `/run/secrets` and `/var/run/secrets` are denied; `xargs` that deletes, moves, starts a shell, or starts a program named by a variable is refused; deleting, moving, or changing the rights of the workspace root itself is refused; and a word that names a protected place can be refused. The result can carry a one-line note. Text given to `python3 -c`, `node -e`, or `perl -e` and a `git commit -m` message are compared with the protected places too. In quoted text with a space that is only shown (`echo`, `printf`, a `git commit -m` message), a name without `/`, such as `.env`, is not compared.

| Form | Read? |
|---|---|
| `'ab'`, `"ab"` | yes |
| `'a b'`, `"a b"` for `echo`, `printf`, `git commit -m`, `python3 -c`, `node -e`, `perl -e`, as the search text of `grep`, or as the program of `sed`, `awk`, `jq` | yes; elsewhere no |
| `sed` text: one `s/a/b/` with addresses and the flags `g`, `p`, `i`, `I` or digits, or a list of `p`, `d`, `q`, `=` with addresses (`1,20p;30p`) | yes; other text no |
| `awk` text with `system`, `getline`, `ARGV`, `@`, a single `\|`, or a `print >` to a name that does not start with written text (`print > $1`) | no |
| text for `python3 -c`, `node -e`, `perl -e` with a path that holds `*`, `?`, `[` or `{a,b}` | no |
| a name of a protected place as a word of its own (`echo .env`) | refused |
| a line that ends with `\` and goes on in the next line | yes |
| `$?`, `"$?"` for `echo` or `printf` | yes; elsewhere no |
| another `$`, a backtick, `$'..'`, `$((..))` | no |
| `$(..)` without quotes whose inside can be read, shown with `echo` or `printf` | yes; elsewhere no |
| `*`, `?`, `[..]` for `ls cat head tail wc file stat du grep` | yes; elsewhere no |
| `> f`, `>> f`, `2> f`, `2>> f`, `2>/dev/null`, `2>&1`, `>&2` | yes |
| `&> f`, `< f`, heredoc, `( )`, `{ }`, `&`, loops, functions, `A=b cmd` | no |
| `\| program` when the program reads text or an archive (`grep`, `sort`, `tee`, `tar`, ..) | yes |
| another program after a pipe | no |
| an option of `cp mv install tar unzip sed awk jq grep find make ninja git ls du sort wc xz gpg`: a common one in its full spelling (`-r`, `-xzf`, `-j4`, `--exclude=x`) | yes; every other option or shortened spelling no |
| an option of another program as `--name=value` or `-F:`; as `-I/path` | yes; no |
| `-j4`, `-la`: letters or a value joined to a short option; when a part of it names a protected place (`-fenviron` in `/proc/1`) | yes; no |
| `-C` with a folder that holds `..` or goes through a link, or together with a value joined to a short option (`-C sub -fx`) | no |
| `env A=b cmd`; `env` with an option | yes; no |
| an option of another program that runs a program, or takes file names or options from elsewhere (`rg --pre`, `rsync -e`, `curl --config`) | no |
| `python3`, `node`, `perl`, `ruby`, `php` with a script or a program text; without one, or with `-` | yes; no |
| `python3 -m` with `pip venv pytest unittest build json.tool http.server ensurepip compileall py_compile` | yes; another module no |
| `sudo`, `doas`, `gosu`, `su-exec`, `strace`, `ltrace`, with or without an option | no |
| `bash FILE [ARGS]` or `sh FILE [ARGS]` for a script of the workspace, also after one `cd DIR &&` (see below) | yes |
| the same with an option before FILE (`bash -e x.sh`, `bash -c ..`), with `;`, `&&` or `\|\|` around it, or as `./bash`, `/bin/bash`, `env bash`, `A=b bash`, `timeout 60 bash` | no |
| a shell anywhere else, `chdir`, `eval`, `source`, `export`, `time`, `ln`, `xargs` | no |
| `command -v name`; `command name` | yes; no |
| `su`, `ssh`, `watch`, `parallel` and similar; quoted text for `docker exec` or `flock -c` | no |
| `find` by name, also with `-o` between names or with `-not -path` | yes |
| `find` with `-exec`, `-delete`, `-fprint`, `-fls` | no |

A shell script of the workspace can be called in one form: `[cd DIR &&] bash|sh FILE [ARGS]`, with `cd`, `bash` and `sh` written plainly and one `cd` at most.

- FILE is an existing regular file in the workspace, outside the protected places. DIR is a folder in the workspace with no link on the way to it. Neither holds `..`.
- DIR, FILE and the arguments are literal words. Quoted words that hold a space or a shell character, and a shell name as an argument (`bash gen.sh sh`), are not relaxed either. After them only output to a file, `2>&1`, and a pipe into the reading programs may follow.
- A link that leads out of the workspace, or a file below `.commandagent`, is refused. A folder, a FIFO, or a missing file is not relaxed.
- The command gets the OS sandbox and the environment of the direct call `./FILE`, without `BASH_ENV` and `ENV`. FILE needs no execute bit, and its first line does not choose the program.
- `bash gen.sh` without a `/`, which ran under the ordinary confinement before, is now relaxed.
- The content of FILE is not checked.

Known limit: FILE and DIR are looked at before the command starts, and a later replacement is not seen, as for `./FILE`. It can come from a process that an earlier call left, from another process of the container, or, in the same call, from a program of the pipe that writes files or an output redirect that names FILE, because they start together with the shell.

Every word written in a relaxed command, every redirect target, and every `cd` folder is compared with the protected places: credential files, `/run/secrets`, `/var/run/secrets`, `/proc` process entries, and CommandAgent records and state. A path that a program builds is not seen. A parent folder of a protected place outside the workspace may be listed by name, be the destination of a new file, or be entered with `cd`; reading it recursively, unpacking into it (except `/tmp`), deleting it, moving it, or changing its rights is refused. A name inside a protected place can appear in the output of a search by name such as `find / -name pmars`. A pattern that can match a protected place, such as `ls /tmp/*` or `ls /*`, is refused.

A deletion or move with `xargs`, a shell that `xargs` starts, and a program that `xargs` takes from a variable are refused under this option, also after `find`, also when the rest of the command cannot be read, and also inside quoted shell text, because the targets cannot be decided from the text.

The text check reduces accidents; the boundary is the disposable container together with the OS sandbox. Only the places listed above are protected: deleting a system folder such as `/usr` or `/etc` is not refused.

The text check does not see:

- a file that a program opens itself, or a path that a program builds or selects with a pattern (`python3 -c "open('/opt/' + 'data')"`);
- the text of a program that is in a file (`awk -f x.awk`), also when an earlier command wrote it (`echo '..' > run.sh && ./run.sh`);
- a program other than the common search and archive tools that walks the current folder;
- what a copy takes along: `cp -r . /opt/app` also copies `.env` and the records.

For a relaxed command on Linux, the OS sandbox does not protect:

- records and state: a program started from Bash can rewrite record and state files;
- records and `.env` inside the workspace;
- the credentials in the home folder against writing or deleting;
- the names inside a protected folder: a program can list them, but it cannot read the contents.

With `--sandbox off` or an unavailable backend only the text check applies.

When a command that was not relaxed is refused by the path check or fails under the OS confinement, one short line may appear in the result: it says that the command, or its segments, was handled without the relaxation. It names no cause; simple commands with literal words are more likely to be relaxed.

Documented limits of `--workspace-scope container`:

- The destructive-command checks stay in force under this option. For `rm -rf`,
  the forms `rm -rf /...` and `rm -rf ./...` stay refused unless the command is
  relaxed and the text is a plain `rm` call: `rm` is the first word of a
  command, and the text is not inside quotes or the text of another program. A
  command with a backslash, parentheses, backticks, a comment, or a heredoc
  outside quotes stays refused too. The other texts of these checks are refused
  as before.
- The summary line does not appear when the run ends with an internal error
  (panic). In that case, `run_start` in `events.jsonl` shows it.
- When you use this option, treat every environment variable of the
  CommandAgent process, including provider keys, as readable by commands
  started from Bash. The text checks refuse visible `/proc/<pid>/environ`
  paths, but they cannot stop a program that opens such a path itself or a
  pathless command such as `ps eww` or `ps auxe`. Use keys that you can revoke,
  and only in a disposable container.
- On Linux a file created in the same command directly under a directory the read-allow
  expansion had to recurse into (for example `$HOME`) is unreadable in that
  command and readable in the next; files under `/tmp` and directly in the
  workspace/caches are readable in the same command.
- Hard links with an innocent name to a credential or record inode, and replacing
  a verification command (`/usr/local/bin/...`) or a shared library to fake a
  verification, cannot be fully prevented in a writable container.
- `/dev/stdin`, `/dev/stdout`, and `/dev/stderr` are allowed in Bash
  only, as redirect target or operand; Read, Write, and Edit
  refuse `/dev/std*` and `/dev/fd`.
- Proxy and package-index variables: child commands (Bash, verification,
  dependency setup, and browser checks) get `http_proxy`, `https_proxy`,
  `no_proxy`, the same names in upper case, and every name that starts with
  `PIP_` or `UV_`, with the values of the CommandAgent process. `ALL_PROXY`,
  provider keys, the variable named by `--api-key-env`, and all other names are
  not passed. Profile tools and artifact-contract adapters get none of them.
  With `--offline`, the six proxy names and every `PIP_` or `UV_` name that
  contains `PROXY` are not passed.
- Passwords and tokens in these variables are hidden in the output and in the
  records: as written in the URL, with `%xx` decoded, and as the base64 form of
  `user:password`. These are not hidden: a password or token shorter than 8
  characters (the run starts with a warning); a user name beside an ordinary
  password; a token in the path or the query of a URL; a token in a
  `*_USERNAME` variable; and what a command itself writes into a file.
- When the run warns that a variable is not passed, write the special characters
  of the user name and the password in the URL as `%xx`, and use a password of
  at least 8 characters that is not an ordinary word.
- Put `localhost,127.0.0.1` into `no_proxy`: checks of a local server see the
  proxy variables too. `apt` reads only the lower-case names.

## Interactive REPL controls

Within one TUI session, `/model <id>` and `/provider <name>` change the
executor selection, while `/profile <name>` changes the explicit profile.
These settings apply to new Gate 1 cards and are shown by `/status`; an already
rendered card keeps its frozen identity. Use grouped `/help` or
`/help <command>` for runtime usage and examples. `/status` shows current
execution before the remaining session configuration, `/last` repeats the most
recent result, and `/clear` clears the terminal screen.

`/confirm` always accepts the full hash printed on the latest pending Gate 1
card; at an interactive prompt the summary card's `[y]` key (`y`) confirms the
same pending card, while `n` or `/cancel` discards it. By default `/confirm`
also accepts a matching canonical `sha256:` prefix with at least eight
hexadecimal digits, such as `/confirm sha256:77cd5e23`. Set
`COMMANDAGENT_STRICT_CONFIRM=1` before starting CommandAgent to require the
full hash. Prefixes are expanded to the frozen full hash before confirmation is
persisted. Confirming a Gate 1 card grants the same tool scope as the GUI
(`read,write,bash:verify`, intersected with a narrower `--allow`) for that
confirmed run only. Automatic recovery attempts counted on the card run within
that same confirmation and the same scope; another run and `/directive`
continuation follow their own confirmation. Other commands are still refused; `--yes`
allows everything, and headless runs without `--yes` or `--allow` keep the
refusal. Only the permission scope matches the GUI: the GUI requires the OS
sandbox, while the REPL's default `--sandbox auto` continues with lexical
checks only when no sandbox backend is available. Verification commands run
code in this workspace. When a tool is refused outside the granted scope, the
next action is `approval_required` instead of `elevated_model`.

After any finished run in the same REPL session, a new plain-text request shows a
new Gate 1 card that requires its own confirmation; nothing from the previous
card, including its confirmed-run tool scope, carries over. Cancelling the new
card with `n` returns to the finished run's actions (or Collecting when there
was no finished run). When the current stream has any `route_confirmed`, the
next request rotates to a default `.commandagent/runs/<new id>/events.jsonl`
stream (including after `UnmeasuredComplete`, even when
`COMMANDAGENT_EVAL_EVENTS` is set) and the card shows a one-line notice of the
new path before confirmation. A bare `y` or `n` typed after a run is an ordinary
request. `/pack` runs still share the finished run's stream as a known limit.
Rotated/protected runs list only runner-recorded changed paths in their summary
(`not recorded` when absent), omit run/evidence directories, and reopening a
finished run with `COMMANDAGENT_EVAL_EVENTS` keeps its existing startup
`run_start`/summary rewrite while closing the open segment when the session ends.

`/provider` switches only among the five built-in providers `ollama`,
`lm-studio`, `openai`, `gemini`, and `anthropic`. The generic `openai-compatible` provider,
including its base URL and key variable, is configured before startup with
`--provider`, `--base-url`, and `--api-key-env`, or a preset; change it there
and restart CommandAgent instead of using `/provider`. When the executor
provider is OpenAI, `/model <id>` and a `/provider openai` switch reject the
ambiguous `gpt-5.6` alias with the same check the CLI applies at startup.

REPL history is isolated beneath `--state-dir` at
`workspace-history/<sha256-of-canonical-workspace>.txt`. Only the active
workspace file is loaded, and history hints require two entered characters and
fit on one terminal line. The former shared `<state-dir>/history.txt` is not
loaded, migrated, modified, or deleted, so existing history is preserved
without exposing it in another workspace.

## Defaults and precedence

Only values declared with a Clap default are fixed before configuration
resolution. Values such as model, provider, context budget, timeout, profile,
footer, and stream receive their effective defaults in `Config::from_cli`.
See [Configuration](configuration.md) for the exact per-field layers.

### Important resolved defaults

| Setting | Effective default |
| --- | --- |
| `num_predict` | `8192` |
| `max_iterations` | `12` |
| `chat_timeout_secs` | `600` seconds when either provider role is Ollama or LM Studio; `180` seconds when both are remote |
| `chat_retries` | `1` retry after the first attempt |
| `context_budget` | `65536` |
| `ollama_host` | `http://localhost:11434` |

### Streamed turn deadlines

A streamed turn (the `--stream on` SSE path, and any scope the transport streams)
may be bounded by an idle (inter-chunk) deadline and a separate total cap. Both
are unset by default, so a streamed turn and a non-streamed turn behave exactly
as before when neither is set.

- `--stream-idle-timeout-secs <SECS>` (preset `stream_idle_timeout_secs`): abort
  the turn when no SSE chunk arrives for this many seconds. A stream that keeps
  producing tokens never reaches it.
- `--stream-total-timeout-secs <SECS>` (preset `stream_total_timeout_secs`): the
  total wall-clock cap of a streamed turn. When unset, the total stays
  `chat_timeout_secs`, even when the idle deadline is set.

The precedence is the same as `chat_timeout_secs` (CLI > preset). Following
#1142 and #1156, a deadline after the first chunk is a terminal cut
(`… after partial output`) that is never resent. Which deadline fired is recorded
in the existing `timeout_source` field as `stream_idle` or `stream_total`. These
deadlines bound streamed turns only; a non-streamed turn keeps the single
`chat_timeout_secs` cap. `--doctor` reports the effective idle deadline and total
cap with their sources.

### Cold-start wait

`cold_start_timeout_secs` is a preset-only setting (there is no CLI flag): a
positive integer ceiling in seconds for bounded cold-start waiting on
`openai-compatible` / CommandInfer endpoints. It is off by default and
auto-enabled at 120 seconds for declared CommandInfer; `--chat-retries 0`
disables both provider retries and cold-start waiting. See
[Providers](providers.md#cold-start-wait-for-on-demand-backends).

### Missing built-in default model

If neither `--model` nor a preset `model` supplies a model, the built-in default
is used. When that model is absent from the Ollama host, a provider error or
`--doctor` reports it and points to `ollama list`, `commandagent --provider
ollama --model "<id>"`, and a preset `model` in `.commandagent/config.toml`
instead of asking you to pull the tag you never chose. See
[Configuration](configuration.md#missing-built-in-default-model).

### Conflicts and combinations

- `--footer` and `--no-footer` are a Clap-level conflict and cannot be used
  together.
- `--preset` and `--no-preset` are a Clap-level conflict. Without `--preset`,
  a top-level `default_preset` in a searched config file selects the preset;
  `--no-preset` disables it for this invocation. A conflicting explicit
  `--pack` against the preset pack and a role conflict reached by CLI
  overrides hint at `--no-preset`.
- `--allow` accepts `read`, `write`, and `bash:verify` as repeated or
  comma-separated values. Once supplied, omitted tool classes are blocked;
  `--yes` is the backward-compatible all-tools alias. A confirmed REPL Gate 1
  card grants `read,write,bash:verify` for that run only and intersects with
  (never widens) an explicit `--allow`.
- Host-owned workspace changes follow the same `--allow` scope. Without
  `write`, CommandAgent refuses its own scaffold, manifest/config repair,
  entrypoint chmod, dependency setup and manifest writes, hook restore,
  compile rollback and recovery source synchronization, and emits one
  `host_write_suppressed` event per path and trigger. Required files stay
  missing or invalid, so the run ends honestly non-full; a workspace whose
  required files and dependencies already exist can still finish `full`.
  `.commandagent/`, `.anvil/` and the state directory remain writable; files
  left by verification commands and probes are not covered. Headless runs
  with neither `--allow` nor `--yes` keep the legacy permissive host-write
  behaviour; this is a known limit.
- Clap rejects some combinations while parsing: `--workflow` conflicts with
  `--intent`; `--origin` requires `--workflow`; the `--doctor`/`--extensions`/
  `--runs`/`--operator-check` JSON group and the pack direct-action group accept only one member
  each. For example, `--doctor --runs` is a Clap-level conflict.
- After parsing, the resolved configuration accepts exactly one action selector
  and fails with `only one action selector can be used at a time`. For example,
  `--prompt x --ux-demo` reaches that check because each flag is a valid
  selector on its own. `--workflow` without `--origin` also fails here, with
  `--workflow requires --origin`.
- `--completions` and `--generate-man` are Clap-level conflicts with every other
  action selector and with a trailing goal, so a combined invocation is rejected
  before generation begins.
- Pre-run argument and configuration rejections exit `2` before a run starts and
  produce no run summary; see [headless execution](../../user/headless.md).
  `--doctor` is the exception: it follows its diagnostic path, records the
  failed Configuration check in its report (including JSON), and exits `1`
  instead of `2`. For example, `--ux-demo --doctor --json` exits `1` with the
  JSON report rather than the usual exit `2`.
- `--packs`, `--pack-verify`, and `--pack-pin` are Clap-level direct actions.
  They conflict with one another, run action selectors, `--pack`, and
  `--pack-hash`. Listing allows `--extension-root`, while verify and pin take
  their target directory directly.
- `--extensions` is read-only and accepts `--extension-root`; when omitted,
  it resolves the top-level `extension_root` setting. `--json` applies to
  `--doctor`, `--extensions`, `--runs`, and `--operator-check`; using `--json`
  without one of those targets is rejected.
- `--operator-check` resolves the configuration as a run does and judges it as a
  non-interactive `--prompt` run, with no provider call, leaving nothing behind. It
  exits `0` when every check passes, `1` when one fails or cannot be vouched
  for, and `2` when the configuration itself is refused, as a run would be. It
  conflicts with every other action, a trailing goal, and `--summary-json`.
- `--plan-steps`, `--plan-run`, `--ultra-plan`, and `--ultra-plan-run` require a
  trailing goal.
- `--validate-plan` is an offline, read-only action and conflicts with every
  execution or generated-artifact action. It accepts step-plan, UltraPlan, and
  recovery UltraPlan YAML; see [Plan YAML editing](plan-yaml.md).
- A different `--planner-provider` requires an explicit or preset
  `planner_model`; otherwise startup fails.
- A role that resolves to the generic provider needs its base URL: pass
  `--base-url` or set preset `base_url` when the executor, planner, or
  classifier is `openai-compatible`, including a preset that sets only the
  classifier to the generic provider. With no `openai-compatible` role,
  `--base-url` and `--api-key-env` are rejected by the resolved configuration.
  These are not Clap `requires` relationships.
- `--think` requires at least one resolved provider role to use Ollama. When
  both roles use another provider, startup fails instead of ignoring the flag.
- For direct minimal-loop prompts, `--fresh-session` takes precedence over
  `--resume`. These session switches are not used by slash-command plan resume.
- `--init-profile` requires an existing `--extension-root`. It creates a
  compact draft v2 manifest and refuses to overwrite an existing file.
- `--validate-manifest` checks a v1/v2 profile manifest or v1 overlay without
  registering or running it. Failures report one file, line, column, and
  reason.

## Config template

`--init-config` creates `.commandagent/config.toml` in the active workspace
(the current directory, or `--cwd`). It probes local Ollama and LM Studio
endpoints without sending a prompt (`--ollama-host` and `--lm-studio-host`
choose the hosts; `--offline` skips non-loopback endpoints). When a local model
is found, the file contains an active `default_preset = "default"` and
`[preset.default]` with the detected provider and model, so CommandAgent works
without flags. When no model is found, `default_preset` and
`[preset.default]` (`model = "<your-model>"`) are written commented out with
instructions to uncomment them or run `commandagent --init`. An existing
config is never changed:

```bash
commandagent --init-config
commandagent --init
```

## Shell completions and man page

Both interfaces generate from the current Clap command definition, so newly
added flags are included automatically. The completion registration delegates
each completion request to the installed binary. For `--model` and
`--planner-model`, that binary briefly queries the default Ollama `/api/tags`
and LM Studio `/v1/models` endpoints, merges their model IDs, and produces no
warning when either endpoint is unavailable. Generated artifacts write only to
stdout; redirect the output to a user-owned installation path and regenerate
it after updating CommandAgent.

`scripts/setup.sh` offers to install a completion for the detected Bash, Zsh,
or Fish shell. For manual installation, use the appropriate command below.

For Bash with the standard per-user `bash-completion` directory:

```bash
completion_dir="${BASH_COMPLETION_USER_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/bash-completion}/completions"
mkdir -p "$completion_dir"
commandagent --completions bash > "$completion_dir/commandagent"
```

For Zsh, place the `_commandagent` function in a directory on `fpath`, then
initialize completion:

```zsh
completion_dir="${XDG_DATA_HOME:-$HOME/.local/share}/zsh/site-functions"
mkdir -p "$completion_dir"
commandagent --completions zsh > "$completion_dir/_commandagent"
fpath=("$completion_dir" $fpath)
autoload -Uz compinit && compinit
```

Persist the last two lines in `.zshrc`. For Fish:

```fish
set completion_dir (string join / (set -q XDG_CONFIG_HOME; and echo $XDG_CONFIG_HOME; or echo $HOME/.config) fish completions)
mkdir -p $completion_dir
commandagent --completions fish > $completion_dir/commandagent.fish
```

Fish loads that path automatically. For PowerShell, save the generated script
and dot-source it from the current session or from `$PROFILE`:

```powershell
commandagent --completions powershell > "$HOME/.commandagent-completion.ps1"
. "$HOME/.commandagent-completion.ps1"
```

Elvish generation is also available through `commandagent --completions
elvish`; load or store that output according to your Elvish configuration.

To install the generated man page in the common per-user location:

```bash
man_dir="${XDG_DATA_HOME:-$HOME/.local/share}/man/man1"
mkdir -p "$man_dir"
commandagent --generate-man > "$man_dir/commandagent.1"
man -l "$man_dir/commandagent.1"
```

Add the parent `man` directory to `MANPATH` if you want `man commandagent` to
discover it without an explicit path.

## Examples

```bash
# Start the interactive TUI with defaults.
commandagent

# Run one executor prompt against a cloud provider.
commandagent --provider gemini --model gemini-model-id \
  --prompt "Explain the current workspace"

# Generate and run an UltraPlan with explicit roles and profile.
commandagent --provider ollama --model local-executor \
  --planner-provider openai --planner-model openai-model-id \
  --profile nextjs --ultra-plan-run Build a Next.js app on port 3011

# Disable the fixed footer when the terminal renders it badly.
commandagent --footer off
```
