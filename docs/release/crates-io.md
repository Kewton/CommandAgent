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
