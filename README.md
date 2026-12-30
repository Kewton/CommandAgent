<!-- Translation pair: README.md and README.ja.md must always be updated together. -->

[English](README.md) | [日本語](README.ja.md)

# CommandAgent

[![CI](https://github.com/Kewton/CommandAgent/actions/workflows/ci.yml/badge.svg)](https://github.com/Kewton/CommandAgent/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](https://opensource.org/license/mit)

**A verifiable, sandboxed, budget-capped coding agent runtime for local or
private inference and automated pipelines.**

CommandAgent works inside a trusted local workspace, uses Ollama, LM Studio, a
generic OpenAI-compatible server (including OpenRouter routing), CommandInfer,
Gemini, OpenAI, or Anthropic as its model provider, and turns a goal into code
through a minimal loop or structured plans. Start with a single prompt, generate
a reusable YAML plan, or let an UltraPlan break a larger goal into phases and
repair failures along the way. Each guarantee applies only where the product
implements it:

- **Verifiable** — a Run reports what was actually verified as its Verification
  Status (`assurance`), separately from the verdict. A Run can end `reduced` or
  `static`, or fail, and a process exit `0` alone never upgrades the verdict or
  Verification Status; missing or failed evidence is reported as failure or
  unverified, never as verified success.
- **Sandboxed** — where an OS sandbox backend is available and applied: Seatbelt
  (`sandbox-exec`) on macOS and Landlock (kernel 5.13 or newer) on Linux. The
  backend is probed at run start and reports `unavailable` below Landlock ABI1,
  when a nested sandbox hides Seatbelt, or on Windows; `commandagent --doctor`
  shows it. See [SECURITY.md](SECURITY.md) for the per-backend limits.
- **Budget-capped** — when the operator declares a Spend Cap (`run budget`),
  based on provider-billed amounts (v1) or a declared tariff (v2). No cap is
  applied by default, and the Run only selects the operator's declaration. See
  the [run budget guide](docs/guide/en/profile-tools.md).

## When to use CommandAgent

- **Best fit: automated pipelines and CI/headless runs.** A direct command with
  `--summary-json` leaves a machine-readable `verdict`, `assurance`, stop reason,
  and evidence paths with defined exit codes; see
  [headless execution](docs/user/headless.md).
- **Best fit: local or private GPU inference.** Run Ollama, LM Studio, or
  CommandInfer (declared with `provider = "commandinfer"` in a preset) on your
  own hardware; see the [provider guide](docs/guide/en/providers.md).
- **Best fit: audited and governed workflows.** Pre-flight Approval (Gate 1),
  Admin Policy boundaries (Admin Policy Directory, Spend Cap, Pinned Custom
  Tools), and evidence-backed Verification Status give an operator-side record
  of what was approved and what was actually verified; see [SECURITY.md](SECURITY.md)
  and the [terminology crosswalk](docs/README.md#terminology-crosswalk).
- **Not trying to replace: free-form interactive chat coding.** If you want an
  open-ended conversational coding assistant, an interactive coding CLI fits
  better than a runtime built around pre-execution approval and evidence.
- **Not available on every platform.** There is no native Windows build, and the
  OS sandbox backend reports `unavailable` where a supported backend cannot be
  applied; see [Supported platforms](#supported-platforms).

## Value in 60 seconds

1. **Locked pre-execution approval.** Start the REPL locally, type a plain-text
   request, read the Gate 1 card, and confirm the exact printed hash:

   ```bash
   commandagent --provider ollama --model "<your-model>"
   ```

   ```text
   commandagent> Create a CLI --pattern filter command
   commandagent> /confirm sha256:<card-hash>
   ```

   The Run does not start before `/confirm` (or `y` on the interactive card);
   the card fixes the request, write boundary, models, required checks, and the
   granted scope (`read,write,bash:verify` for that run only). The
   [CLI getting started guide](docs/user/getting-started-cli.md) walks through
   the same loop.
2. **OS sandbox and readiness.** `commandagent --doctor` shows the sandbox
   backend and provider reachability before a mutating Run; it is Seatbelt on
   macOS, Landlock (kernel 5.13 or newer) on Linux, and `unavailable` where a
   backend cannot be applied. See [SECURITY.md](SECURITY.md).
3. **Operator-side caps.** Declare a Spend Cap (`run budget`, v1 provider-billed
   or v2 declared tariff) under the operator root; the Run only selects the
   declaration. See the [run budget guide](docs/guide/en/profile-tools.md).
4. **Verification verdict and machine-readable output.** A headless execution
   can exit `0` while the result still reports what was actually verified and
   whether acceptance was checked:

   ```bash
   commandagent --yes --no-footer --summary-json \
     --profile nextjs --ultra-plan-run "Create the app"
   ```

   Read the final JSON line and the exit codes as documented in
   [headless execution](docs/user/headless.md): `verdict` and `assurance` are
   reported separately, and process success never upgrades acceptance. A Run
   whose final acceptance was never checked is reported as unverified rather
   than successful.

## Key concepts

CommandAgent is organized around four standard concepts. A **Run** is one
`commandagent` execution; its result reports what was actually verified.

| Concept | One-line meaning |
| --- | --- |
| **Approval** | In the REPL and the GUI, Pre-flight Approval (the Gate 1 confirmation card) fixes the request, write boundary, models, and required checks; the Run does not start until you confirm it. Direct commands such as `--prompt` run without this card. |
| **Stack Template** | A Stack Preset (`profile`) supplies task guidance and the minimum checks for the task family (`generic`, `nextjs`, `python-cli`, or `data`), and an optional Pinned Rule Pack (`pack`) adds verification knowledge pinned by exact version and hash. |
| **Verification Status** | The evidence-backed level (`assurance`) a Run actually earned, such as `static`, `partial`, or `full`; it is reported separately from the final verdict. |
| **Admin Policy** | Optional operator-owned boundaries for a Run: the Admin Policy Directory (`operator root`), Spend Cap (`run budget`), and Pinned Custom Tools (`profile tools`). |

CLI Pre-flight Approval (Gate 1) confirmation cards default to English and
render in Japanese under a `ja*` locale (`LANG=ja_JP.UTF-8`), with `--lang ja`,
or with top-level `lang = "ja"`; `--lang en` and top-level `lang = "en"`
override a `ja*` locale. The management GUI delegates the same Run through
`/try/` and currently renders its labels in Japanese (including `トライアル`
for a delegated Run). The card layout is always the same, so the
[section-translation table](docs/guide/en/tutorial.md#type-the-request-and-read-the-gate-1-card)
maps every Japanese label to its meaning.

## Demo

Both recordings below are real screens captured from this repository's build
running against a local Ollama model. Nothing is staged or edited: the REPL
output, the Gate 1 card, the phase progress, and the final verdict are what
the binary produced. Only the pacing is changed. A run with a local model does
not always end `full`.

**CLI — a request in the REPL, the Gate 1 card, `y`, and the run**

<p align="center">
  <img src="docs/assets/demo/cli-demo.gif" alt="Real terminal recording of the CommandAgent REPL: a request, the Gate 1 confirmation card answered with y, and the phased run" width="900">
</p>

Recorded on 2026-12-30 with `commandagent 0.1.28` (commit `a5a7ccf5`) and the
local Ollama model `qwen3.6:27b-coding-nvfp4`. It was started with the default
scope, no `--yes`, and the Gate 1 card was confirmed with `y`. Final verdict
`full_success`; assurance `full`. Attempts: 1 (`cbf3ad8e`, full, 113 s) was
not used because the product still showed a wrong cross on a success line
(#1651); 2 (`a5a7ccf5`, partial, 122 s) had no output example in the generated
README, so check C3 did not run; attempt 3 (`a5a7ccf5`, full, release gate pass,
110 s) is used. Pacing from the metadata: capture pauses at startup 2.0 s,
Gate 1 card 6.0 s, end 1.0 s, typing delay 0.045 s; idle gaps capped at 1.5 s,
min frame 0.08 s, 10 fps, tail 4.0 s; 6.0× from `Dispatching` at 6.18 s; 0.1 s
lines from `2. Terminal projection` (22.32–30.42 s); 3.0 s holds at
`Status: completed` (24.32–27.32 s), `Assurance: full` (27.42–30.42 s), and
`Release gate: pass` (30.42–33.42 s). The 110 s run is 43.5 s in the GIF.

**GUI — one delegated Run from the management GUI**

<p align="center">
  <img src="docs/assets/demo/gui-demo.gif" alt="Real screen recording of the CommandAgent management GUI: sample goal, Gate 1 card, running phases, and the full_success result" width="900">
</p>

Recorded on 2026-12-30 with `commandagent 0.1.28` (commit `a5a7ccf5`) and the
local Ollama model `qwen3.6:27b-coding-nvfp4`. It was started with the sample
goal, both model fields filled, and one confirmation. Final verdict
`full_success`; assurance `full`. Attempts: 1 (`a5a7ccf5`, failed, about
160 s) failed because check C1 did not run because of the examples in the
generated README; 2 (`a5a7ccf5`, partial, 81 s) had no output example in the
generated README, so C3 had nothing to check; attempt 3 (`a5a7ccf5`, full, gate
pass, 91 s) is used. Pacing from the metadata: 15 frame holds of 2.5, 1.8, 1.5, 3.0,
3.5, 1.2, 2.0, 1.4, 1.4, 1.4, 1.4, 2.0, 4.0, 3.0, 2.5 s; GIF timing 8 fps,
width 1000, with those same frame durations. The 91 s run is 35.1 s in the
GIF.

The GUI **Overview** is the product landing page: **Goal -> pre-execution
confirmation -> plan/implement -> verify/repair -> verified result or honest
failure**. It explains local-first operation, Pre-flight Approval (Gate 1),
bounded writes, evidence,
and the [four extension layers](docs/guide/en/extensions.md) before showing live
readiness and active-session data. Start at `/try/`, watch an active session at
`/try/status/`, find sessions at `/try/history/`, and read terminal evidence at
`/try/history/detail/`. Capability maps/bands and repository-run lists remain
on their owning **Measurements** and **Repository run records** pages.

The [recording notes](docs/assets/ux-demo.md) explain how both GIFs were
captured and how to regenerate them with `scripts/demo/`. The
[tutorial](docs/guide/en/tutorial.md) walks through the same screens step by
step. `commandagent --ux-demo` still exists as a completely offline, scripted
walkthrough; it contacts no provider and is not a provider-backed run.

## Features

- **Minimal loop** — inspect, edit, run tools, and verify in a direct iterative
  coding loop.
- **Step plans** — create or execute YAML step plans with `--plan-steps`,
  `--plan-run`, and `--run-plan`.
- **UltraPlan runs** — split larger goals into phases with `--ultra-plan`,
  `--ultra-plan-run`, and `--run-ultra-plan`.
- **Task profiles** — use `generic`, `nextjs`, `python-cli`, or `data` guidance
  and verification contracts.
- **Multiple providers** — run locally with Ollama or LM Studio, connect to
  Gemini, OpenAI, or Anthropic, or use a generic `openai-compatible` server
  (including OpenRouter routing).
- **Verification and repair** — check claimed results, collect evidence, and
  feed failures into bounded repair loops.
- **Interactive TUI** — get a fixed status footer, activity spinner, streaming
  output, queued input, Esc/Ctrl-C interruption, terminal-title phase progress,
  and a completion bell for long-running commands.

## Quickstart

This is the shortest local-only path. It sends nothing to a remote model
provider, and the default install path does not need a Rust toolchain.

1. [Install Ollama](https://ollama.com/download) and make sure it is running.
2. Pull a model that fits your machine:

   ```bash
   ollama pull "<your-model>"
   ```

3. Install the prebuilt CommandAgent binary with one command:

   ```bash
   curl -fsSL https://raw.githubusercontent.com/Kewton/CommandAgent/main/scripts/install.sh | sh
   ```

   The installer verifies the SHA-256 checksum and installs `commandagent` to
   `~/.local/bin`; add that directory to `PATH` as the installer prints if it
   is not already there. To inspect the script first, download it and run
   `sh install.sh`. Pass options to the piped script after `sh -s --`, for
   example `... | sh -s -- --version <release> --prefix <dir>`; a downloaded
   copy takes them directly as `sh install.sh --version <release> --prefix <dir>`.
   Use `--version` to choose a release and `--prefix` to change the install
   directory.

4. Move to a trusted project and start the REPL:

   ```bash
   cd /path/to/your/project
   commandagent --provider ollama --model "<your-model>"
   ```

5. At `commandagent>`, type a request as plain text:

   ```text
   commandagent> Create a CLI --pattern filter command
   ```

   CommandAgent shows a Gate 1 card but does not execute yet. Review the request,
   write boundary, granted scope, models, and required checks. Then confirm the
   card with its `[y]` key (`y` at the prompt) or copy the card's exact hash
   into the command it shows:

   ```text
   commandagent> /confirm sha256:<card-hash>
   ```

   Replace `<card-hash>` with the value on your card. `/confirm` (or `y`)
   persists that exact confirmation and starts the run. Confirming grants the
   same tool scope as the GUI for this run only: reading and writing inside the
   workspace, and verification commands (`read,write,bash:verify`). Other
   commands are still refused, a narrower `--allow` is never widened, and
   `--yes` still allows everything. Headless runs without `--yes` or `--allow`
   keep the refusal. Only the permission scope matches the GUI: the GUI
   requires the OS sandbox, while the REPL's default `--sandbox auto` continues
   with lexical checks only when no sandbox backend is available. Verification
   commands run code in this workspace.

`<your-model>` is a placeholder, not a literal model ID. Replace it with a
model that actually exists in your local `ollama list` output.

Follow the CLI learning path in order; every layer is linked from the previous
one:

1. [Getting started](docs/user/getting-started-cli.md) — provider, config,
   the doctor and its provider reachability checks, and the first Gate 1
   confirmation
2. [Detailed tutorial](docs/guide/en/tutorial.md) — a 20-minute walkthrough
   with real screens through Gate 1–4 and one GUI Run
3. [CLI reference](docs/guide/en/cli-reference.md) — every public flag,
   default, and conflict

Other entry points:

- [GUI getting started](docs/user/getting-started-gui.md) — setup readiness,
  sample Run, Pre-flight Approval (Gate 1), separate status/history/result
  pages, and the copyable working directory (isolated per session by default,
  or an existing relative directory selected below `--execution-root`)
- [Extensions](docs/guide/en/extensions.md) — four layers, pack/profile supply,
  bounded draft-profile registration, assurance boundaries, and the path from
  a private extension to review;
  [detailed lifecycle](docs/user/gui-extensions.md)

## Install

### Prerequisites

| Requirement | Needed for |
| --- | --- |
| Rust 1.88 or newer | Building CommandAgent from source |
| Ollama (optional) | Local model execution |
| LM Studio (optional) | Local OpenAI-compatible model execution |
| Generic OpenAI-compatible server (optional) | Local or gateway OpenAI-compatible execution, including OpenRouter routing |
| `GEMINI_API_KEY`, `OPENAI_API_KEY`, or `ANTHROPIC_API_KEY` (optional) | Gemini, OpenAI, or Anthropic execution |
| Node.js and npm (optional) | Installing and running the interaction probe |
| Python 3 (optional) | Evaluation tooling and Python-oriented checks |

### Supported platforms

The prebuilt binaries come from GitHub Releases; any other target needs a source
build. `scripts/install.sh` and `.github/workflows/release.yml` own this matrix,
and the sandbox status matches [SECURITY.md](SECURITY.md).

| Platform | Source build | Prebuilt binary | OS sandbox backend |
| --- | --- | --- | --- |
| macOS (Apple Silicon) | Supported | `aarch64-apple-darwin` | Seatbelt (`sandbox-exec`) |
| macOS (Intel) | Supported | `x86_64-apple-darwin` | Seatbelt (`sandbox-exec`) |
| Linux (`x86_64`) | Supported | `x86_64-unknown-linux-gnu`, `x86_64-unknown-linux-musl` | Landlock (kernel 5.13 or newer) |
| Linux (`aarch64`) | Supported | `aarch64-unknown-linux-musl` | Landlock (kernel 5.13 or newer) |
| Windows | Not supported | Not published | Unavailable; use [WSL2](#windows-wsl2) |

`scripts/install.sh` downloads the prebuilt binary for macOS (Apple Silicon or
Intel) and Linux (`x86_64` or `aarch64`), and stops with `unsupported operating
system or architecture` otherwise. CI builds and publishes only the targets
above. The sandbox backend is probed at run start and reports `unavailable`
below Landlock ABI1 (kernel 5.13), when a nested sandbox hides Seatbelt, or on
Windows; see [SECURITY.md](SECURITY.md) for the per-backend limits.

### Prebuilt release binary

Install a verified macOS (Apple Silicon or Intel) or Linux (`x86_64` or `aarch64`)
binary without a Rust toolchain:

```bash
curl -fsSL https://raw.githubusercontent.com/Kewton/CommandAgent/main/scripts/install.sh | sh
# safer: download scripts/install.sh, inspect it, then run `sh install.sh`
```

The installer verifies SHA-256 and installs to `~/.local/bin`; use `--version`
or `--prefix` to customize it. Pass options to the piped script after
`sh -s --`, for example `... | sh -s -- --version <release> --prefix <dir>`;
a downloaded copy takes them directly as
`sh install.sh --version <release> --prefix <dir>`. Without `--version` it
installs the latest stable release, or the newest pre-release while no stable
release exists. Piping a remote script has supply-chain risks.
Unlike this binary download, `scripts/setup.sh` builds from source and prepares
the development environment.

### From source

```bash
git clone https://github.com/Kewton/CommandAgent.git
cd CommandAgent
cargo install --path .
commandagent --help
```

For guided prerequisite checks, installation, and optional provider/probe
setup, run `./scripts/setup.sh`. Use `--yes` for non-interactive safe defaults
or `--check-only` to inspect prerequisites without changing anything.

Operators can build and preflight the [management GUI](docs/user/gui-setup.md) with
`./scripts/setup.sh --gui`. Add `--write-config --extension-root <dir>` to
create a private extension skeleton and an example
[business preset](docs/guide/en/configuration.md#presets) without overwriting an
existing config.

For OpenAI, Gemini, Anthropic, LM Studio server authentication, and
`openai-compatible`, CommandAgent resolves credentials from the process environment first, then from
the opt-in user-wide store `~/.commandagent/credentials.env` (directory `700`,
file `600`, regular file owned by you, no symlinks). Gemini temporarily also
falls back to `.env` at the active workspace root; that fallback is deprecated.
Restart CommandAgent, including the REPL and GUI server, after editing the store.
Interactive `./scripts/setup.sh` writes keys to the user-wide store, never to a
repository `.env`. CommandAgent redacts credential values from logs and
projected output.

### Windows (WSL2)

Native Windows binaries are not published. On Windows, run the Linux binary
inside [WSL2](https://learn.microsoft.com/windows/wsl/install) with an Ubuntu
distribution:

```bash
wsl --install -d Ubuntu
```

Inside the distribution, install the prebuilt binary with `scripts/install.sh`
and confirm the sandbox backend with `commandagent --doctor`. On Linux the OS
sandbox backend is Landlock, and it is `unavailable` below kernel 5.13;
`uname -r` reports the WSL kernel version. If `--doctor` reports the backend as
unavailable, use a WSL2 kernel with Landlock (kernel 5.13 or newer); see
[SECURITY.md](SECURITY.md) for the per-backend limits.

Keep workspaces in the Linux distribution's filesystem, such as `~/projects`,
rather than under `/mnt/c`. `/mnt/c` is the Windows drive mount, so file
operations there cross the Windows boundary and are slower than on the Linux
filesystem.

Running Ollama inside the same WSL2 distribution uses the default
`http://localhost:11434` host, which matches the `--ollama-host` default. To use
an Ollama server running on the Windows host instead, bind it to an address
reachable from WSL2 in PowerShell (for example
`$env:OLLAMA_HOST="0.0.0.0:11434"; ollama serve`) and point CommandAgent at it
with `--ollama-host http://<windows-host>:11434`. Binding `0.0.0.0` exposes
Ollama to the local network, so restrict access or add a firewall rule when the
network is shared. On the default NAT network, the Windows host address is the
nameserver in `/etc/resolv.conf`; the address can change when WSL restarts.

## Usage

Start the interactive REPL with a local model:

```bash
commandagent --provider ollama --model "<your-model>"
```

Use a model visible to an LM Studio server:

```bash
lms server start
commandagent --provider lm-studio --model "<lm-studio-model-id>" \
  --lm-studio-host http://localhost:1234
```

Run the minimal loop once without entering the REPL:

```bash
commandagent --provider ollama --model "<your-model>" \
  --prompt "Add a focused test for the parser edge case."
```

Generate and run a step plan:

```bash
commandagent --provider ollama --model "<your-model>" \
  --plan-run --profile python-cli "Build a small JSON formatting CLI."
```

Generate and run a phased UltraPlan:

```bash
commandagent --provider ollama --model "<your-model>" \
  --ultra-plan-run --profile nextjs "Build a small task board."
```

Use a remote provider after setting its API key:

```bash
export GEMINI_API_KEY="<your-api-key>"
commandagent --provider gemini --model "<gemini-model>" \
  --prompt "Review the current diff."

export OPENAI_API_KEY="<your-api-key>"
commandagent --provider openai --model "<openai-model>" \
  --prompt "Review the current diff."

export ANTHROPIC_API_KEY="<your-api-key>"
commandagent --provider anthropic --model "<claude-model>" \
  --prompt "Review the current diff."
```

Inside the REPL, a Run always goes through Pre-flight Approval (Gate 1): type
the request as plain text, review the Gate 1 card, and confirm it with its
`[y]` key (`y` at the prompt) or enter `/confirm <hash>` with the printed hash.
Confirming grants `read,write,bash:verify` for that run only, as described in
the Quickstart; a narrower `--allow` is never widened. These commands work
directly in the REPL to inspect state or control the TUI session:

| Command | Purpose |
| --- | --- |
| `/help` | Show every available slash command |
| `/status` | Show effective configuration and readiness |
| `/runs` | List recent runs and recovery availability |
| `/exit` or `/quit` | Leave the TUI |

Execution slash commands such as `/plan-run`, `/ultra-plan-run`, `/run-plan`,
`/run-ultra-plan`, and `/resume` do not run directly in the REPL; they always
return the Gate 1 guidance instead. To run those actions directly, use the CLI
flags `--plan-run`, `--ultra-plan-run`, `--run-plan`, and `--run-ultra-plan`
with `commandagent`.

See the [user guide](docs/guide/README.md) for the full CLI and REPL reference.
Browse the [documentation index](docs/README.md) for contributor contracts,
validation procedures, and historical records.
The executable remains the source of truth: use `commandagent --help` and
`/help` to inspect the installed version.

## Configuration

Named presets can be stored in either of these canonical files:

- `.commandagent/config.toml` in the active workspace
- `~/.commandagent/config.toml` in the user's home directory

The matching `.anvil/config.toml` files remain supported as legacy fallbacks.
CommandAgent reads these files but does **not** create them or populate presets
automatically. New runs, plans, repairs, and evidence use the matching
`.commandagent/` subdirectories, and default session state uses the platform
`commandagent` state directory. Existing `.anvil/` runtime inputs and
`anvilminimal` session state remain readable during migration.

A preset is selected with `commandagent --preset <name>` and may use one
`extends` parent plus `${ENV_NAME}` references. When `--preset` is omitted, the
first top-level `default_preset = "<name>"` found across the configuration
search paths selects the preset, and `--no-preset` disables it for that
invocation. See the [configuration guide](docs/guide/en/configuration.md) for
the supported fields and precedence rules.

## Development and security

Repository maintainers can find UAT, release-build, symlink, live-provider, and
copy-validation procedures in
[docs/dev/repository-validation.md](docs/dev/repository-validation.md). Codex
harness details live in [docs/codex-harness.md](docs/codex-harness.md).

CommandAgent is intended for trusted workspaces and trusted goals. Read
[SECURITY.md](SECURITY.md) before using `--yes` or running unfamiliar project
code.

## License

CommandAgent is licensed under the [MIT License](LICENSE).
