# Demo assets: real recordings, the scripted walkthrough, and the raw capture

This directory holds three kinds of demo material. Only the first kind is
embedded in the README.

## 1. Real recordings (`demo/`)

The README embeds `docs/assets/demo/cli-demo.gif` and
`docs/assets/demo/gui-demo.gif`. Their captions and metadata are not fixed by
this page: read the metadata file written by the recorder before using any
recording. Every metadata file must be read before use; do not assume an
existing GIF was made with the current build, model, or confirmation flow.

The GIFs in `demo/` today are real recordings made with these scripts: the CLI
GIF is attempt 3 (110 s) and the GUI GIF is attempt 3 (91 s), both recorded on
2026-12-30 with `commandagent 0.1.28` (commit `a5a7ccf5`) and the local Ollama
model `qwen3.6:27b-coding-nvfp4`; both end `full_success` with assurance `full`.
The CLI recording started with the default scope, no `--yes`, and confirmed the
Gate 1 card with `y`; the GUI recording started with the sample goal and one
confirmation. Their metadata files are
`docs/assets/demo/cli-demo.cast.json.metadata.json` and
`docs/assets/demo/gui-demo.metadata.json`.

| Attempt | Build | Result | Seconds |
|---|---|---|---|
| CLI 1 | cbf3ad8e | full; not used, because the product still showed a wrong cross on a success line (#1651) | 113 |
| CLI 2 | a5a7ccf5 | partial: the generated README had no output example, so check C3 did not run | 122 |
| **CLI 3, used** | a5a7ccf5 | full, release gate pass | 110 |
| GUI 1 | a5a7ccf5 | failed: check C1 did not run, because of the examples in the generated README | 151 |
| GUI 2 | a5a7ccf5 | partial: no output example in the generated README, so C3 had nothing to check | 81 |
| **GUI 3, used** | a5a7ccf5 | full, gate pass | 91 |

GUI seconds are measured from `launched` to `terminal reached` in `record.log`
(GUI 1 = 151 s, GUI 2 = 81 s, GUI 3 = 91 s).

- CLI pacing values: capture pauses 2.0 s (startup), 6.0 s (Gate 1 card),
  1.0 s (end); typing delay 0.045 s; idle gap cap 1.5 s, min frame 0.08 s,
  10 fps, tail hold 4.0 s; speed 6.0 from `Dispatching` at 6.18 s; 0.1 s lines
  from `2. Terminal projection` (22.32–30.42 s); 3.0 s holds at
  `Status: completed` (24.32–27.32 s), `Assurance: full` (27.42–30.42 s), and
  `Release gate: pass` (30.42–33.42 s); 110 s run, 43.5 s GIF (about 44 s).
- GUI pacing values: 15 frame holds of 2.5, 1.8, 1.5, 3.0, 3.5, 1.2, 2.0,
  1.4, 1.4, 1.4, 1.4, 2.0, 4.0, 3.0, 2.5 s (the last screen is listed twice
  and stays about 5.0 s, so the GIF is 35.1 s and not the sum 32.6 s); GIF
  timing 8 fps, scale width 1000, with those same frame durations; 91 s run,
  35.1 s GIF (about 35 s).

Every recording has a metadata JSON written from the product's own output and
records (and from the recorder where it is a recording fact). It records the binary
version line, build commit, date, operating system, provider, model, the exact
start options, tool scope, final verdict and assurance, the attempt number, and
every change of pacing; every field carries its source (product or recorder).

### Record the CLI session

Create a neutral workspace, an isolated `HOME` and state directory. `--home` and
`--state-dir` are required and must exist and be empty; the recorder refuses otherwise
before starting the child. Run with the current confirmation flow (the Gate 1 card is
answered with `y`; there is no `--yes` option). `--profile` is passed only when given;
the README Quickstart passes none. Write the cast and its files to a neutral folder
first, check them there, and copy only the checked files.

```bash
mkdir -p /path/to/neutral/cli-workspace /path/to/neutral/home /path/to/neutral/state /path/to/neutral/cli-demo-1 \
  && (cd /path/to/neutral/cli-workspace && git init -q && git commit -q --allow-empty -m init)
python3 scripts/demo/record_cli_demo.py \
  --bin target/release/commandagent \
  --workdir /path/to/neutral/cli-workspace \
  --home /path/to/neutral/home \
  --state-dir /path/to/neutral/state \
  --model "<your-model>" --attempt 1 \
  --ollama-host http://127.0.0.1:<port> \
  --out /path/to/neutral/cli-demo-1/cli-demo.cast.json
```

The recorder waits for the Gate 1 card of the typed request and types `y` once. The
recording ends at the result of the run and the next prompt, not after a period
without output; if `--max-seconds` expires first, the capture is marked incomplete
(`complete: false`) and the exit code is not 0. A card whose request line is not the
typed goal is not confirmed. The child receives no token or key from the environment.
The recorder writes `/path/to/neutral/cli-demo-1/cli-demo.cast.json.metadata.json` (override with `--metadata`).

Render, check and copy in one `&&` chain (one CLI folder per attempt; the
`--snapshot` picture goes to the neutral folder and is copied last):

```bash
python3 -m venv .venv-demo && .venv-demo/bin/pip install pyte pillow \
  && .venv-demo/bin/python scripts/demo/render_cli_demo.py \
  --cast /path/to/neutral/cli-demo-1/cli-demo.cast.json \
  --out /path/to/neutral/cli-demo-1/cli-demo.gif \
  --metadata /path/to/neutral/cli-demo-1/cli-demo.cast.json.metadata.json \
  --snapshot "Gate 1 — Confirmation before execution=/path/to/neutral/cli-demo-1/cli-gate1.png" --snapshot-delay 0.3 \
  --fast-after Dispatching --speed 6 \
  --slow-from "2. Terminal projection" --line-seconds 0.1 \
  --hold-at "Status: completed=3" \
  --hold-at "Assurance: full=3" \
  --hold-at "Release gate: pass=3" \
  --title "commandagent — real terminal recording (<date>, <model>)" \
  && python3 scripts/demo/check_recording.py \
    --capture /path/to/neutral/cli-demo-1/cli-demo.cast.json \
    --metadata /path/to/neutral/cli-demo-1/cli-demo.cast.json.metadata.json \
  && cp /path/to/neutral/cli-demo-1/cli-demo.gif docs/assets/demo/cli-demo.gif \
  && cp /path/to/neutral/cli-demo-1/cli-demo.cast.json docs/assets/demo/cli-demo.cast.json \
  && cp /path/to/neutral/cli-demo-1/cli-demo.cast.json.metadata.json \
    docs/assets/demo/cli-demo.cast.json.metadata.json \
  && cp /path/to/neutral/cli-demo-1/cli-gate1.png docs/assets/tutorial/cli-gate1.png
```

`ffmpeg` must be on `PATH`. The renderer caps idle gaps at 1.5 s and, from the
`Dispatching` line on, plays the run at 6× so a long run fits in a watchable
GIF; `--slow-from` reveals the event that holds its text line by line at
`--line-seconds` per line (then resumes normal speed), and each
`--hold-at TEXT=SECONDS` pauses on the first screen that shows its text;
`--snapshot` writes a still at the first screen that shows its text. A
`--snapshot` text that is never written, or a `--fast-after`, `--slow-from`, or
`--hold-at` text that never appears, is named on stderr and exits non-zero. The
pacing options used are written to `pacing_changes` (a second run replaces the
renderer's own entries); a cast with `complete: false` is refused.

### Record the GUI session

Create an isolated `HOME` and a new execution root. Run this `gui_server`
command once with `--check` first, then start it with the same arguments
without `--check`:

```bash
mkdir -p /path/to/neutral/gui-home /path/to/neutral/gui-exec-1
HOME=/path/to/neutral/gui-home \
target/release/gui_server --check \
  --port 4173 \
  --base-path / \
  --static-dir gui/out \
  --repository-root . \
  --execution-root /path/to/neutral/gui-exec-1 \
  --trial-token-auth off \
  --commandagent-bin target/release/commandagent \
  --ollama-host http://127.0.0.1:<port> \
  --lm-studio-host http://127.0.0.1:9
HOME=/path/to/neutral/gui-home \
target/release/gui_server \
  --port 4173 \
  --base-path / \
  --static-dir gui/out \
  --repository-root . \
  --execution-root /path/to/neutral/gui-exec-1 \
  --trial-token-auth off \
  --commandagent-bin target/release/commandagent \
  --ollama-host http://127.0.0.1:<port> \
  --lm-studio-host http://127.0.0.1:9
```

If you add `--extension-root`, create that folder with mode 700; the server
refuses it otherwise. Then run the GUI recorder with an already installed
Playwright (the script does not install one) against the same port. Use one
folder per attempt; the recorder refuses (exit 2) when `--out` exists and is not
empty:

```bash
node scripts/demo/record_gui_demo.mjs \
  --base=http://127.0.0.1:4173 \
  --model="<your-model>" \
  --attempt=1 \
  --out=/path/to/neutral/gui-demo-1 \
  --ollama-host=http://127.0.0.1:<port> \
  --lm-studio-host=http://127.0.0.1:9 \
  && python3 scripts/demo/check_recording.py \
    --gui-texts /path/to/neutral/gui-demo-1/frames \
    --metadata /path/to/neutral/gui-demo-1/metadata.json \
  && cp /path/to/neutral/gui-demo-1/gui-demo.gif docs/assets/demo/gui-demo.gif \
  && cp /path/to/neutral/gui-demo-1/metadata.json \
    docs/assets/demo/gui-demo.metadata.json
```

Every frame is saved as `<out>/frames/fNNNN.png` with its visible page text in
`<out>/frames/fNNNN.txt`, including the values of visible input, textarea and
selected option controls (never a password field). When the run did not end
within `--timeout-ms`, no GIF is written and the script exits non-zero. The
recorder writes `<out>/metadata.json` (override with `--metadata`); it holds the
product's confirmed identity and the recorder's own options as separate fields,
and states `not shown by the product` where the product does not show a value
(for example the delegated run arguments and the granted tool list). The script
also writes the full-page screenshots used by the
[tutorial](../guide/en/tutorial.md) to `<out>/shots/`.

### Check a recording before use

The commands above run `check_recording.py` on the neutral folder before
copying, joined with `&&`. It reads the raw CLI capture (decoded and with
terminal codes removed, including values split by a line wrap and decoded JSON
fields), the saved GUI page texts and every metadata file.

The checker uses only the Python standard library. It reports home directories,
the user name, the host name, and the shapes of keys and tokens, printing where
and which kind only, never the value. It exits 0 only with no finding; it exits
non-zero when there is a finding, and exits 2 when an input is empty, unreadable
or invalid (with `ERROR: <kind> <label>`); findings are still printed and exit 2
wins over 1.

The checker cannot read pictures (PNG frames or GIF). It does not see text that
is put together by cursor movements, so a person looks at the GIF too; it does
not replace looking at every GUI frame: a person must look at every GUI frame
before use.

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
