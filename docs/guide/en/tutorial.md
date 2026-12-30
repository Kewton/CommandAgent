# Tutorial: your first run, in the terminal and in the GUI

[日本語版](../ja/tutorial.md) | [CLI getting started](../../user/getting-started-cli.md)
| [CLI reference](cli-reference.md) | [GUI getting started](../../user/getting-started-gui.md)

This walkthrough takes about 20 minutes and uses only real screens: the
recordings below were captured from this repository's build (`commandagent
0.1.28`, commit `a5a7ccf5`) running the local Ollama model
`qwen3.6:27b-coding-nvfp4`. Your model will answer differently, so your plan,
phases, and verdict will differ; the flow and the screens stay the same.

## Before you start

### What you need

- A built or installed `commandagent` (`cargo install --path .` or
  [`scripts/install.sh`](../../../scripts/install.sh)).
- A running Ollama with at least one pulled model. The terminal recording
  uses the product default `qwen3.6:27b-coding-nvfp4`; the doctor excerpt
  below was taken with `qwen3.8:27b-mlx`. Replace either with an exact ID from
  your `ollama list`.
- An empty, throwaway Git repository to work in. CommandAgent edits files in
  the directory you start it from, so never start it in a checkout you care
  about until you have read the [security model](../../../SECURITY.md).

```bash
mkdir -p ~/commandagent-tutorial && cd ~/commandagent-tutorial
git init -q && git commit -q --allow-empty -m "empty workspace"
```

### What this tutorial does not do

It does not explain configuration files, presets, or packs in depth, and it
does not cover remote providers. Those are in the
[CLI getting started](../../user/getting-started-cli.md) and the
[configuration guide](configuration.md).

## Step 1 — Check your setup with `--doctor`

`--doctor` tells you, before any model is called, whether the binary, the
provider, and the workspace are ready. Run it from the throwaway workspace:

```bash
commandagent --provider ollama --model "<your-model>" --doctor
```

This is real output from the recording machine (paths shortened):

```text
CommandAgent doctor: warnings
✓ Model                  qwen3.8:27b-mlx (source=CLI; detail=flag)
✓ Provider               ollama (source=CLI; detail=flag)
✓ Planner model          qwen3.8:27b-mlx (source=default; detail=default)
✓ Planner provider       ollama (source=default; detail=default)
✓ Profile                generic (source=default; detail=default)
✓ Config file            .../cli-workspace/.commandagent/config.toml: not found (optional)
✓ Pack selection         no pack selected
✓ Ollama                 http://localhost:11434/api/tags reachable; 24 model tag(s)
✓ Ollama executor model  qwen3.8:27b-mlx is present in /api/tags
✓ Ollama planner model   qwen3.8:27b-mlx is present in /api/tags
✓ Playwright probe       playwright 1.61.1 available (managed_interaction_probe)
! TTY                    stdin=false, stdout=false, stderr=false
  Remediation: run from an interactive terminal when validating TUI behavior
✓ Workspace              .../cli-workspace is writable (temporary file created and removed)
✓ Workspace .env         .../cli-workspace/.env is not present
```

Read the two model lines first: the planner model defaults to the executor
model unless you pass `--planner-model`. A `!` line is a warning with a
remediation; an `✗` line must be fixed before you continue. The `TTY` warning
above only appears because the doctor was run from a script, not a terminal.

## Step 2 — Your first request in the REPL

### Start the REPL

```bash
commandagent --provider ollama --model "<your-model>"
```

The banner shows exactly which model, provider, profile, and workspace are in
effect, where the event log for this session is written, and the one-line
status footer that stays pinned to the bottom of the terminal:

```text
  ╭──────────────────────────────────────╮
  │   COMMANDAGENT · local-first agent   │
  ╰──────────────────────────────────────╯

commandagent 0.1.28 build=a5a7ccf5
model=qwen3.6:27b-coding-nvfp4 (flag) provider=ollama (flag) planner=qwen3.6:27b-coding-nvfp4 (default) planner_provider=ollama (default)
mode=Act cwd=/Volumes/SSD_NX/demo/cli-r3/cli-workspace
context_budget=65536 (default) timeout=600s (default:local_provider) profile=generic (default) prompt_layout=legacy (default) narration=normal (default) footer=on (default) stream=on (default:repl) yes=false
run_log=/Volumes/SSD_NX/demo/cli-r3/cli-workspace/.commandagent/runs/01a2c57d-a962-72e3-82ea-585c05e588cb/events.jsonl
start: plain-text request → review Gate 1 → /confirm <hash> | help: /help
[act] provider:ollama model:qwen3.6:27b-coding-nvfp4 ctx:65536 tokens:n/a
commandagent>
```

`/status` prints the same facts at any time, and `/help` lists every slash
command. The full recording of this step is the CLI GIF in the
[README](../../../README.md#demo).

### Type the request and read the Gate 1 card

Type the goal as a plain sentence. Do not start with a slash command; the
boundary shell turns a plain request into a **Gate 1 card** and waits:

```text
commandagent> Create a CLI --pattern filter command
```

![Gate 1 card in the terminal](../../assets/tutorial/cli-gate1.png)

The CLI card is rendered in English by default. Run under a Japanese locale
(`LANG=ja_JP.UTF-8`), start with `--lang ja`, or set a top-level `lang = "ja"` in
`config.toml` to render the same card in Japanese; `--lang en` and top-level
`lang = "en"` override a Japanese locale. The recording above shows the English
card. The picture shows the short card (summary); the table below describes the
full card, which `/detail` shows while a Gate 1 card awaits confirmation (strict
or non-TTY output shows the full card directly). The management GUI labels remain
Japanese. The card
sections are always the same:

| Section (Japanese / English) | Meaning |
| --- | --- |
| 実行する内容 / What will run | The request, the resolved intent/profile/family, and the contract it is bound to. |
| 必須チェック / Required checks | The checks (`C1`–`C4` for `python-cli`) that must pass for a full verdict; full also requires recorded C1–C4 evidence and the simpler behaviour probe not failed. |
| 類似実行の結果 / Similar run results | How many comparable recorded runs passed all checks, and the evidence path. |
| ファイルへのアクセス / File access | The only directory the run may change, and the scope granted for this confirmed run (such as `read,write,bash:verify`). |
| モデルとプリセット / Models and presets | Planner/executor models, preset, and any pinned verification pack. |
| 確認 / Confirmation | The card hash. Any change to the card changes this hash. |

Nothing has been executed yet. If the card does not describe what you meant,
do not confirm it; type a corrected request and a new card appears.

The card states its granted scope in one line. Confirming the card — by its
`[y]` key (`y` at the prompt) or with `/confirm <hash>` — grants that scope for
this run only: with no flags, `read,write,bash:verify` (reading and writing
inside the workspace, and verification commands). Other commands are still
refused. A narrower `--allow` is never widened, `--yes` allows everything, and
headless runs without `--yes` or `--allow` keep the refusal. Only the
permission scope matches the GUI: the GUI requires the OS sandbox, while the
REPL's default `--sandbox auto` continues with lexical checks only when no
sandbox backend is available. Verification commands run code in this
workspace.

`--allow` also covers CommandAgent's own workspace changes, not only model
tools: without `write`, scaffolding, manifest and config repair, entrypoint
chmod, dependency setup, hook restore, compile rollback and recovery source
synchronization are refused. Run records under `.commandagent/` and `.anvil/`
stay writable; files left by verification commands and probes are outside the
boundary. A refused required write leaves the run non-full and names the
effective `--allow` scope. A workspace whose required files already exist can
still finish `full`. Headless runs without `--allow` or `--yes` keep the legacy
permissive host-write behaviour as a known limit.

### Confirm and watch the run

The card ends with `Confirm: [y] run / [n] cancel / [/detail] details`; the
recording was answered with `y`. `/confirm <hash>` is still accepted: the full
card from `/detail` shows the confirmation ID and `In the CLI, use /confirm
sha256:<hash>`, and after confirmation the REPL prints `Persisted confirmation:
sha256:<full hash>`. Strict mode and non-TTY input require an explicit hash, not
`y`. In the recording:

```text
commandagent> y
Persisted confirmation: sha256:7088270d012848d9e4fc81874fdc65060271768e3b9d8bdeb1564e555a858ca6
```

The REPL answers `Persisted confirmation` and `Dispatching python-cli × create
× filter.`, then the phased `ultra-plan` run starts. The footer shows the
current phase, the step inside it, the running tool, and the total/provider
time; `Esc` interrupts and leaves a recovery plan behind. In the recording the
planner produced three phases — `cli-scaffold`, `cli-implementation`, and
`cli-validation` — and each one ended with its own `✓ verify` lines. The
recording is 110 seconds long; a smaller model or a shorter goal can finish
sooner.

### Read the result

When the run ends, the REPL prints the **D-3c acceptance sheet** and returns
to the prompt. Its `Terminal projection` block is the part to read, and it
deliberately keeps three facts apart:

1. **Status** — did the command finish (`completed`) or stop (`failed`,
   `interrupted`)?
2. **Acceptance** — `Runtime acceptance` and `Final acceptance` report whether
   the plan's own checks passed (`full_success` in the recording).
3. **Assurance** — how much independent verification actually ran. The recording
   has `Assurance: full`. In an earlier attempt of the same recording the result
   was `partial` with `required_check_not_run:C3`: the generated README had no
   output example, so check C3 did not run. A required check that did not run
   keeps the result below `full`. `static (cli_probe_not_run)` means the CLI
   behaviour probe did not run.

A run with a local model does not always end `full`. The gate is derived from
all three facts. The recording ends with `Gate 3 — Acceptance` at `full_success`,
`Assurance: full`, and release gate `pass`. On a `Gate 4` result, the sheet lists
`Typed next actions` (`retry`, `recovery_circle`, `elevated_model`, `pack_change`,
`human_directive`, and `close`) with each marked available or unavailable; it
never upgrades the verdict on its own. When a tool was refused outside the
granted scope, the recommended next action is `approval_required` instead of
`elevated_model`.

Type `/exit` to leave. The next section shows where all of this is persisted.

## Step 3 — The same flow from the GUI

The management GUI does not talk to a model itself. It shows you the same
Gate 1 card, then delegates the identical CLI run into a separate
**execution root** and projects its event log back into the browser.

### Start gui_server

Build the static export once and start the server with three disjoint
directories: the repository (read-only evidence), an execution root (the only
place the delegated CLI may write), and an extension root (private packs).
Full details are in [GUI setup](../../user/gui-setup.md).

```bash
cd gui && GUI_BASE_PATH=/ npm run build && cd ..
cargo run --features gui --bin gui_server -- \
  --port 4173 --base-path / --static-dir gui/out \
  --repository-root . \
  --execution-root /path/to/trial-workspace \
  --extension-root /path/to/commandagent-extensions \
  --trial-token-auth off \
  --commandagent-bin target/release/commandagent
```

Add `--check` to the same command to run the preflight without binding a
port; it prints `ok`/`ng` per item, including whether the three roots are
disjoint and whether the extension root is private (`0700`).

### Overview and first use

Open `http://127.0.0.1:4173/`. **概要** first explains the product as **Goal ->
pre-execution confirmation -> plan/implement -> verify/repair -> verified
result or honest failure**. It defines Gate, profile, pack, and assurance,
summarizes the four extension layers, and links detailed maps/bands and
repository runs to their owning pages instead of duplicating those dashboards.

The persistent **FIRST USE / はじめに** section repeats four GUI-relevant
runtime checks — execution root, extension root, CLI binary, and Trial access —
and offers a sample goal. The later **現在の状態** section shows the real Trial
readiness, active session, and redacted extension-root state. Loading or failed
status reads never appear as green success:

![Overview with the first-run card](../../assets/tutorial/gui-01-overview.png)

### Sample goal and Gate 1

**サンプル目標を Trial に入力** opens the Trial page with the same task as
Step 2 in Japanese (`--pattern で行を絞り込む CLI コマンドを作ってください`),
the `python-cli` profile, and an admitted verification pack
(`cli-assist@1.0.0`) pre-selected. It deliberately leaves both model fields
empty; type the exact model ID into **実行モデル** and **計画モデル**.

![Trial form with the sample goal](../../assets/tutorial/gui-03-trial-form-filled.png)

**契約と見積りを確認** asks the server for the Gate 1 card. It is the same
card as in the terminal, plus a right-hand column with the measured mean
duration of comparable runs, the writable directory, and the card hash. The
run button stays disabled until you tick the confirmation checkbox:

![Gate 1 card in the GUI](../../assets/tutorial/gui-04-gate1.png)

### Gate 2: watch the delegated run

After **確認して CLI を実行** the browser moves to
`/try/status/?session=<id>`. Two things are shown separately on purpose: the
**execution state** (`running`, the
phase list rebuilt from `events.jsonl`) and the **monitoring health**
(`接続中` / `不安定` / `切断`). If your browser loses the server, the CLI keeps
running; directly reload the status route or use **監視を再接続** with the
session ID from the URL. After reconnect, elapsed time continues from the session start and the
measured mean matches the value shown before launch.

![Gate 2 view with phase progress](../../assets/tutorial/gui-05-gate2-start.png)

### Result and history

At terminal state the browser moves to
`/try/history/detail/?session=<id>`. **結果詳細** shows the Gate 3 result, the
reason, and the next action (`結果`, `判定理由`, `次の一手`), the probe result,
and the session's files (`events.jsonl`, the confirmation record, and
`summary.md`); it lets you open `summary.md`, the event tail, and the
confirmation record, and offers an optional follow-up request that goes through
its own confirmation:

![Gate 3 result](../../assets/tutorial/gui-07-result.png)

Every GUI-launched session is listed separately under `/try/history/`
(**実行履歴**). Compact rows show summary identity and link an active session to
status or a terminal session to result detail; diagnosis and artifacts remain
owned by **結果詳細**:

![Result detail with summary.md open](../../assets/tutorial/gui-09-history.png)

## Step 4 — Where the evidence lives

Both paths write their run records to the workspace they ran in, never to the
repository. The confirmed Gate 1 record is the exception: the REPL keeps it in
its state directory (`~/.local/state/commandagent/boundary-confirmations/` by
default, or `<state-dir>/boundary-confirmations/` with `--state-dir`), outside
the workspace; the GUI keeps it under the run folder in
`state/boundary-confirmations/`.

| Path | Content |
| --- | --- |
| `.commandagent/runs/<run-id>/events.jsonl` | Every event of the run, one JSON object per line. The GUI's phase list and the REPL footer are projections of this file. |
| `.commandagent/runs/<run-id>/summary.md` | Status, verdict, assurance, `Stop reason`, `Next action`, and recovery commands. Read this first after a Gate 4. |
| `~/.local/state/commandagent/boundary-confirmations/<hash>.json` (or `<state-dir>/boundary-confirmations/<hash>.json` with `--state-dir`); GUI: `.commandagent/runs/<run-id>/state/boundary-confirmations/<hash>.json` | The confirmed Gate 1 identity: request, profile, models, pack pin, and the required checks. |
| `.commandagent/plans/`, `.commandagent/repairs/` | Recovery plans and repair prompts that `/resume` and the suggested commands use. |

New runs use `.commandagent/`. Existing `.anvil/runs/<run-id>/` records remain
readable for compatibility and are not rewritten.

`commandagent --summary-json` emits the same terminal facts for scripts; see
[headless summaries](../../user/headless.md).

## If something goes wrong

| You see | What it means | What to do |
| --- | --- | --- |
| `Model ID does not exist` at startup | The ID is not in `ollama list` / the provider catalog. | Use the exact ID; see [troubleshooting](troubleshooting.md#model-id-does-not-exist). |
| `Gate 1 confirmation is required before execution. Start with a plain-text request, review the Gate 1 card, then enter /confirm <hash>.` | You typed `/ultra-plan-run` or `/plan-run` instead of starting with a request. | Type the request as a plain sentence, review the card, then enter `/confirm <hash>`. |
| Gate 4 with `Assurance: static` | The run stopped before its own verification could run. | Open `summary.md`, read `Stop reason`, then use the printed recovery command or a corrected request. |
| Python CLI run fails on its README usage example | The README example or output is missing, unreadable, or does not match the program. | Fix the README example in a new run; same-run README edits fail with `cli_case_binding_changed`. |
| GUI: `Recovery required` lease | A previous delegated run has no terminal event. | Follow the read-only [lease recovery](../../user/gui-trial.md#workspace-lease-inspection-and-recovery); do not delete `.commandagent/` or a legacy `.anvil/` record. |
| GUI: `403 trial_origin_not_allowed` | You reached the server through a different origin than it allows. | Set `GUI_TRIAL_ALLOWED_ORIGINS` to the exact browser origin and restart. |

## Next steps

- Compare two pack versions on the same goal:
  [pack A/B](../../user/getting-started-cli.md#6-compare-one-pack-variable-at-a-time).
- Put your provider and model into a preset so that the command line shrinks
  to `commandagent --preset local_cli`: [configuration](configuration.md#presets).
- Create a private verification pack from the GUI wizard:
  [GUI extensions](../../user/gui-extensions.md#pack-creation-wizard).
- Read the Japanese four-gate walkthrough for the `ingest` profile:
  [first loop](../../user/first-loop.md).
