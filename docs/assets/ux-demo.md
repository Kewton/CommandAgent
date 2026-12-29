# Demo assets: real recordings, the scripted walkthrough, and the raw capture

This directory holds three kinds of demo material. Only the first kind is
embedded in the README.

## 1. Real recordings (`demo/`)

The README embeds `docs/assets/demo/cli-demo.gif` and
`docs/assets/demo/gui-demo.gif`. Their captions and metadata are not fixed by
this page: read the metadata file written by the recorder before using any
recording. Do not assume an existing GIF was made with the current build, model,
or confirmation flow.

Every recording has a metadata JSON written from the product's own output and
records (and from the recorder where it is a recording fact). It records the
binary version line, build commit, date, operating system, provider, model, the
exact start options, tool scope, final verdict and assurance, the attempt
number, and every change of pacing; every field carries its source (product or
recorder). Read each metadata file before use.

### Record the CLI session

Create a neutral workspace, an isolated `HOME` directory and an isolated state
directory. `--home` and `--state-dir` are required and must already exist and
be empty; the recorder refuses otherwise before starting the child. Run against
a local model with the current confirmation flow (the Gate 1 card is answered
with `y`; there is no `--yes` option). `--profile` is passed only when given;
the README Quickstart passes none.

```bash
mkdir -p /path/to/neutral/cli-workspace /path/to/neutral/home /path/to/neutral/state \
  && (cd /path/to/neutral/cli-workspace && git init -q && git commit -q --allow-empty -m init)
python3 scripts/demo/record_cli_demo.py \
  --bin target/release/commandagent \
  --workdir /path/to/neutral/cli-workspace \
  --home /path/to/neutral/home \
  --state-dir /path/to/neutral/state \
  --model "<your-model>" --attempt 1 \
  --ollama-host http://127.0.0.1:<port> \
  --out docs/assets/demo/cli-demo.cast.json
```

The recorder waits for the Gate 1 card of the typed request and types `y`
once. The recording ends at the result of the run and the next prompt, not
after a period without output; if `--max-seconds` expires first, the capture is
marked incomplete (`complete: false`) and the exit code is not 0. A card whose
request line is not the typed goal is not confirmed. The child receives no
token or key from the environment. The recorder writes
`docs/assets/demo/cli-demo.cast.json.metadata.json` (override with
`--metadata`).

Render the GIF and add the renderer's pacing options to the same metadata file:

```bash
python3 -m venv .venv-demo && .venv-demo/bin/pip install pyte pillow
.venv-demo/bin/python scripts/demo/render_cli_demo.py \
  --cast docs/assets/demo/cli-demo.cast.json \
  --out docs/assets/demo/cli-demo.gif \
  --metadata docs/assets/demo/cli-demo.cast.json.metadata.json \
  --snapshot "Gate 1 — Confirmation:=docs/assets/tutorial/cli-gate1.png" --snapshot-delay 0.3 \
  --fast-after Dispatching --speed 6 \
  --title "commandagent — real terminal recording (<date>, <model>)"
```

`ffmpeg` must be on `PATH`. The renderer caps idle gaps at 1.5 s and, from the
`Dispatching` line on, plays the run at 6× so a long run fits in a watchable
GIF; `--snapshot` writes a still at the first screen that shows its text. The
pacing options used are appended to the metadata `pacing_changes` list.

### Record the GUI session

Start `gui_server` as described in [GUI setup](../user/gui-setup.md#serve-at-)
with a throwaway execution root and the address flags set to your own model
server, then run the GUI recorder with an already installed Playwright (the
script does not install one):

```bash
node scripts/demo/record_gui_demo.mjs \
  --base=http://127.0.0.1:4173 \
  --model="<your-model>" \
  --attempt=1 \
  --out=/path/to/neutral/gui-demo
cp /path/to/neutral/gui-demo/gui-demo.gif docs/assets/demo/gui-demo.gif
```

Every frame is saved as `<out>/frames/fNNNN.png` with its visible page text in
`<out>/frames/fNNNN.txt`. When the run did not end within `--timeout-ms`, no GIF
is written and the script exits non-zero. The recorder writes
`<out>/metadata.json` (override with `--metadata`); it holds the product's
confirmed identity and the recorder's own options as separate fields, and states
`not shown by the product` where the product does not show a value (for example
the delegated run arguments and the granted tool list). The script also writes
the full-page screenshots used by the [tutorial](../guide/en/tutorial.md) to
`<out>/shots/`.

### Check a recording before use

Check the raw CLI capture (decoded and with terminal codes removed, including
values split by a line wrap), the saved GUI page texts and every metadata file:

```bash
python3 scripts/demo/check_recording.py \
  --capture docs/assets/demo/cli-demo.cast.json \
  --metadata docs/assets/demo/cli-demo.cast.json.metadata.json
python3 scripts/demo/check_recording.py \
  --gui-texts /path/to/neutral/gui-demo/frames \
  --metadata /path/to/neutral/gui-demo/metadata.json
```

The checker uses only the Python standard library. It reports home directories,
the user name, the host name, and the shapes of keys and tokens, printing where
and which kind only, never the value. It exits 0 only with no finding; it exits
non-zero when there is a finding or when there is nothing to read.

The checker cannot read pictures (PNG frames or GIF). It does not replace
looking at every GUI frame: a person must look at every GUI frame before use.

## 2. Scripted walkthrough (`--ux-demo`, `ux-demo.svg`, `ux-demo.tape`)

`commandagent --ux-demo` is a completely offline, scripted walkthrough that
never contacts a provider. [`ux-demo.svg`](ux-demo.svg) is a hand-authored
excerpt of that script and [`ux-demo.tape`](ux-demo.tape) records the complete
walkthrough as a GIF with [VHS](https://github.com/charmbracelet/vhs):

```bash
cargo install --path .
vhs docs/assets/ux-demo.tape
```

For quick terminal-only iteration without the recorded pacing:

```bash
COMMANDAGENT_UX_DEMO_FAST=1 commandagent --ux-demo
```

These are documentation assets for the scripted demo only; the README no
longer presents them as a recording.

## 3. Historical provider-backed raw capture (`repl-ultra-plan-run.rec`)

[`repl-ultra-plan-run.rec`](repl-ultra-plan-run.rec) is a timestamped
`script(1)` recording captured from an earlier locally built `commandagent`
binary running an actual REPL `/ultra-plan-run` against Ollama. It shows the
accepted long CJK instruction, Goal/profile/port/Run ID, phase and step
progress, a long provider wait in the live fixed footer, interrupt/recovery
feedback, and `/status`. The capture uses a 24x120 PTY with spinner, Markdown,
color, and footer enabled; the run ends through the documented recovery path
after a user interrupt. It is kept as provider-backed evidence for the TUI
contract tests. Replay it on BSD/macOS with:

```bash
script -p docs/assets/repl-ultra-plan-run.rec
```
