# Contributing to CommandAgent

Thank you for helping improve CommandAgent. Keep each change focused, preserve
existing compatibility contracts, and add tests that demonstrate behavior
changes.

## Community guidelines

By participating in this project you agree to follow the
[Code of Conduct](CODE_OF_CONDUCT.md). Use the
[issue templates](.github/ISSUE_TEMPLATE/) for bug reports and feature
requests, and the [pull request template](.github/PULL_REQUEST_TEMPLATE.md) when
you open a pull request. Report security vulnerabilities as described in
[`SECURITY.md`](SECURITY.md), not in a public issue.

## What to read, and what to ignore

Product code lives under `src/`, `gui/`, `tests/`, `packs/`, `intents/`,
`workflows/`, and `examples/`. User and contributor documents live under
`docs/guide/`, `docs/user/`, and `docs/dev/`. [`docs/README.md`](docs/README.md)
has the full repository layout table.

`dev-reports/` and `workspace/` are internal maintainer records that stay in the
tree as a read-only archive; you do not need to read them to contribute. The
team, CommandMate, and memory sections of `AGENTS.md` and `CLAUDE.md` describe
the maintainers' internal multi-agent workflow and do not apply to external
contributors. Historical evidence under `workspace/management/runs/` and
`docs/migration/` is immutable.

## Development environment

Install these tools before working on the repository:

- Rust 1.88 or later, as declared in `Cargo.toml`
- Python 3.12 for the evaluation golden tests, matching
  `.github/workflows/ci.yml`
- A Unix-like pseudo-terminal environment for the opt-in PTY tests

Optionally install `just` to use the repository's task shortcuts:

```bash
cargo install just --locked
```

Run `just --list` to see the available tasks and `just ci` for the complete
local CI sequence. `just` is optional; without it, use the raw commands in
`.github/workflows/ci.yml`, which remains the authoritative CI definition.

Run the complete Rust test suite from the repository root:

```bash
cargo test --all-targets
```

That plain command stays the default and needs nothing extra. CI, `just ci` and
`scripts/ci.sh` run the same targets through `cargo-nextest`, which gives every
test its own process and schedules them across all cores, so `just ci` and
`scripts/ci.sh` require it. Install it to run them, or to use the same runner
locally:

```bash
cargo install cargo-nextest --locked   # or: cargo binstall cargo-nextest
cargo nextest run --all-targets        # nextest does not run doctests
cargo test --doc                        # so run them separately
```

The nextest settings are in `.config/nextest.toml`: retries are `0` in every
profile (a flaky test fails and is fixed, never re-run until it passes) and a
per-test timeout stops a hung test. `scripts/ci.sh` uses the `ci` profile and
checks the JUnit report it writes, so a required target that stops being built
or run fails the job.

The GUI server tests read the static export under `gui/out` and fail honestly
with HTTP 404 when it is missing, so build it first:

```bash
cd gui && npm ci --include=dev && GUI_BASE_PATH=/ npm run build
```

Then run both GUI test targets. Plain `cargo test` stays the default and needs
nothing extra; CI and the same local checks use nextest with `--no-fail-fast`
so one early failure does not hide the remaining tests:

```bash
cargo test --features gui --test gui_server --bin gui_server
cargo nextest run --features gui --profile ci --no-fail-fast --test gui_server --bin gui_server
```

The terminal PTY suite is opt-in because it needs a real pseudo-terminal. Its
tests remain `#[ignore]` so ordinary `cargo test` runs stay portable; use both
the environment gate and libtest's ignored-test flag:

```bash
COMMANDAGENT_PTY_TESTS=1 cargo test --test tui_pty -- --include-ignored
```

Python 3.12 runs the evaluation golden tests used in CI:

```bash
python3 -m unittest tests/eval/test_acceptance_contract.py
python3 -m unittest tests/eval/test_completion_contract_snapshots.py
python3 -m unittest tests/eval/test_false_positive_regression.py
```

Start with the narrowest relevant test while iterating, then run the broader
checks required by the affected surface.

## Engineering guardrails

Read [`docs/dev/dev-guardrails.md`](docs/dev/dev-guardrails.md) before changing
production code. CI enforces line-count budgets on the runner chokepoints and
their extracted leaf modules. A guarded file that grows beyond its recorded
baseline plus 2% fails CI. Put a new subsystem in a new module and keep wiring
changes in the chokepoints minimal; do not raise a baseline merely to admit
growth.

The compatibility policy is recorded in
[`docs/dev/mechanism-ledger.md`](docs/dev/mechanism-ledger.md). Existing event names,
JSON keys, and schemas are frozen. Preserve those interfaces unless a task
explicitly authorizes a migration. A change that touches a frozen contract,
invariant, or vocabulary must include the corresponding ledger entry and
compatibility review in the same pull request.

Do not rewrite historical evidence under `workspace/management/runs/` or
`docs/migration/`. New runs, plans, repairs, and evidence use the
`.commandagent/` runtime namespace; `.anvil/` remains a readable legacy path
during migration. Do not change these runtime namespaces without an explicitly
authorized state migration.

## CI regression suites

In addition to `cargo test --all-targets`, CI runs these permanent regression
and compatibility checks:

- Corpus regression: `cargo test --test corpus_regression`, backed by
  `tests/corpus_regression.rs` and fixtures under `tests/corpus/apps/`
- Conformance matrix: `cargo test --test conformance`
- Generality guardrails: `cargo test --test generality_guardrails`
- Python evaluation golden tests and Codex harness validation

When an event, recovery flow, or corpus contract changes, add or update the
focused fixture under `tests/corpus/apps/` as part of the same change.

## Documentation translations

Update translated documentation in the same pull request:

- `README.md` and `README.ja.md`
- Corresponding pages under `docs/guide/en/` and `docs/guide/ja/`

Keep paired headings, code examples, links, and command names structurally
aligned. The CI doc-drift guard validates this structure; a translation may
differ naturally in prose, but it must describe the same current behavior.

## Changelog

Add a concise, user-facing entry to the appropriate category under
`## [Unreleased]` in [`CHANGELOG.md`](CHANGELOG.md) in every pull request. Do
not rewrite historical entries. Maintainers move accumulated entries into a
versioned section when preparing a release.

## Pull request checklist

Before requesting review:

- Keep the pull request to one coherent change and explain its user-visible or
  maintainer-visible impact.
- Add focused tests for behavior changes and update corpus fixtures when a
  corpus contract changes.
- Run `cargo test --all-targets` and any relevant opt-in or Python checks.
- Run the Rust checks with warnings denied, matching CI, for example:

  ```bash
  RUSTFLAGS="-D warnings" cargo test --all-targets
  ```

- Update both sides of every affected documentation translation pair.
- Update `CHANGELOG.md` under `Unreleased`.
- Record any authorized contract change in `docs/dev/mechanism-ledger.md`.
