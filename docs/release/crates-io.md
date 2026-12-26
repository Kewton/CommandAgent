# Publishing to crates.io

This checklist covers the pre-publish checks and the manual publish steps for
`commandagent`.

## Pre-publish checks

Run both package checks from a clean worktree. Neither command verifies or
publishes; the `--list` form shows the files that would be packaged, including
the assets referenced by production `include_str!` / `include_bytes!` macros.

```sh
cargo package --locked --list
cargo package --locked --features gui --list
```

Confirm that the listing contains:

- `/src/**` and the production assets outside `src/`: `/intents/**`,
  `/gui/public/commandagent-gui-contract.json`, and the pinned Community
  AppSpec fixtures included by `src/planner/profiles/community_mini_app.rs`.
- `/Cargo.toml`, `/Cargo.lock`, `/LICENSE`, `/README.md`, and `/build.rs`.

## PTY nightly check

`ci.yml` does not run the ignored pseudo-terminal cases in `tests/tui_pty.rs`.
The scheduled `pty-nightly` run covers only the default branch, so check the
commit to be released directly: dispatch `pty-nightly` by hand on a ref that
points at that commit (`workflow_dispatch` is enabled on the workflow) and
require the dispatched run for the same commit to succeed before publishing.

```sh
gh workflow run pty-nightly.yml --ref <branch-or-tag-at-the-release-commit>
gh run list --workflow pty-nightly.yml --commit <release-commit-sha>
```

The job's PTY step runs `scripts/ci-pty.sh`, which selects the cases by name; a
missing TTY, a wrong case count, a timeout or any failed case makes the run fail. Do
not publish while the dispatched run on that commit is failing, cancelled, or
not yet completed successfully.

The release workflow itself also runs `scripts/ci-pty.sh` in its `pty` job, and
`build` needs that job. A failing PTY case at tag time therefore blocks the
build artifacts, the GitHub release and the Homebrew formula. The manual
dispatch above remains the pre-tag check of the commit before the tag exists.

## Package verification

After the listing checks, verify that the packaged crate builds both with
default features and with the GUI feature:

```sh
cargo package --locked
cargo package --locked --features gui
```

Do not run either command in a test job; they compile the package in an
isolated directory and are slower than the listing checks.

## Publish steps

1. Set the release version in `Cargo.toml` and update `Cargo.lock` with
   `cargo update --workspace` only when the task authorizes the lock file
   change.
2. Run the pre-publish listing checks and package verification above.
3. Authenticate with a crates.io token held outside the repository, for
   example `CARGO_REGISTRY_TOKEN` in the shell environment.
4. Publish the crate with `cargo publish --locked`. Publishing is a maintainer
   action and requires explicit authorization; CI does not publish.
5. After publishing, verify the crate page and that `cargo install commandagent`
   resolves the intended version.

## Notes

- `Cargo.lock` is packaged with the crate and must stay in sync with
  `Cargo.toml`.
- Keep the `include` list aligned with production `include_str!` /
  `include_bytes!` usage whenever an asset outside `src/` is added.
- A crates.io token or credential must never be committed or written to
  release artifacts.
