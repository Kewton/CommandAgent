# Repository Validation

These procedures are for CommandAgent maintainers. End-user installation and
usage stay in the root [English](../../README.md) and
[Japanese](../../README.ja.md) READMEs.

## Build and test

Run the narrowest relevant check first, then broaden in proportion to risk:

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo run -- --help
```

## GUI version

`gui/package.json` is not published on its own, so it is not versioned
independently: its `version` tracks the crate version in the repository-root
`Cargo.toml`, and `gui/package-lock.json` repeats the same value in its two
`version` fields (`""` and the root package). Bump both when `Cargo.toml`
changes its version, and keep the three values equal. The GUI is built and
served from the same commit as the crate, so a second version scheme would only
misreport which crate it belongs to.

## UAT provenance

Before a UAT run, verify the binary provenance:

```bash
commandagent --version
command -v commandagent
```

`commandagent --version` should show the intended commit, dirty marker, and
build timestamp. `command -v commandagent` should resolve to the expected
`target/` binary or installation path for the run.

The offline presentation walkthrough is available for manual TTY review:

```bash
COMMANDAGENT_PTY_TESTS=1 cargo test tui_pty_smoke -- --ignored
commandagent --ux-demo
commandagent --help
```

`commandagent --ux-demo` exercises the banner, plan card, phase header, activity
narration, live footer interrupt hint, and terminal summary card without
contacting a provider. If a terminal shows cursor-region artifacts, rerun with
`--footer off`; scrollback breadcrumbs remain enabled.

## Live provider tests

`OPENAI_API_KEY` is read only from the process environment. `GEMINI_API_KEY`
checks the process environment first and then `.env` in the active workspace.
Values are redacted from logs.

Live provider tests are gated:

```bash
COMMANDAGENT_LIVE_PROVIDER_TESTS=1 cargo test live_ -- --ignored
```

Override smoke model IDs with `COMMANDAGENT_OPENAI_SMOKE_MODEL` and
`COMMANDAGENT_GEMINI_SMOKE_MODEL` when needed.

The F-0 Luna chokepoint smoke is run separately with the exact model ID:

```bash
COMMANDAGENT_LIVE_PROVIDER_TESTS=1 \
COMMANDAGENT_OPENAI_SMOKE_MODEL=gpt-5.6-luna \
cargo test live_openai_luna_chokepoint_smoke -- --ignored --nocapture
```

## Clean release build

```bash
./scripts/build-release.sh
target/release/commandagent --version
```

The release script builds with Cargo's optimized release profile in an isolated
temporary target directory, verifies the staged executable's package version
and Git commit provenance, and publishes it at `target/release/commandagent`.
On success, that executable is the only entry left under `target/release`. On a
build or provenance failure, the previously published executable is preserved.
Temporary release artifacts are removed on both paths; ordinary `cargo build`
and `cargo test` commands continue to use Cargo's normal cache.

## Release packaging

`scripts/setup.sh` installs the binary from source with
`cargo install --path . --locked`, or falls back to `cargo build --release`; it
does not prepare or inspect crates.io metadata, and it publishes nothing.
Publishing is a separate maintainer step: run `cargo publish --dry-run` in a
clean checkout and review its output before running `cargo publish`. Before
publishing, confirm the package name and the included files. A published
crates.io version cannot be deleted, and the same version number cannot be
published again, although `cargo yank --undo` can reverse a yank. A future
`Kewton/homebrew-tap` formula is proposed after releases stabilize; do not
create an external tap repository from this repository.

## Local symlink

A maintainer may point a local launcher at the clean release binary:

```bash
ln -sfn "$(pwd)/target/release/commandagent" "$HOME/.local/bin/commandagent"
commandagent --help
```

An existing `commandagentdev` symlink to `target/release/commandagent` continues
to use the newly published executable and can be checked with
`commandagentdev --version`. These symlinks are local conveniences and are not
part of the copy artifact.

## Copy validation

Validate that the tracked repository works without local ignored state:

```bash
tmp=$(mktemp -d)
git archive --format=tar HEAD | tar -x -C "$tmp"
cd "$tmp"
cargo test
cargo run -- --help
```

## Codex harness

Repository-local Codex skills live under `.agents/skills/` and are invoked as
`$skill-name`. See [docs/codex-harness.md](../codex-harness.md) for the migrated
command map, orchestration entry point, safety boundaries, and validation
commands.
