# CI ignored-test inventory

The shared CI suite runs every non-ignored Rust target. The ignored tests remain
opt-in for explicit environmental reasons; none is silently filtered by the
workflow. The fourteen pseudo-terminal cases run nightly (see below).

## How the count was taken

The count comes from the enumeration of the built targets, not from a grep of
`#[ignore]` in the source:

```bash
cargo test --all-targets -- --list --ignored
```

Measured on macOS aarch64 with default features at base d6473c2f: **71** ignored
tests through `cargo test --all-targets -- --list --ignored`. The
`tui_pty_first_run_without_yes_shows_setup_question` case from #1603 and the
`tui_pty_readme_quickstart_without_yes_writes_file` and
`tui_pty_restarts_after_a_confirmed_run_in_same_and_another_folder` cases add
3, and `tui_pty_same_session_request_after_finished_runs` from #1607 adds 1, so
this tree has **75**. The `#[ignore]` attributes in `src/` and `tests/`
number 80 (counted with `grep -rE '^[[:space:]]*#\[ignore' src tests`; no
`cfg_attr` ignore forms), and five of them are compiled out on macOS because
they sit under `#[cfg(target_os = "linux")]`:

- `tests/issue502_os_sandbox_read.rs`: two Landlock "applied result" cases
- `tests/issue502_os_sandbox_write.rs`: `linux_applied_cargo_build_succeeds`
- `tests/issue502_os_sandbox_network.rs`: `linux_dependency_setup_child_stdin_is_null_child`
- `src/bounded_process.rs`: `sandboxed_cargo_runs_with_toolchain_outside_home`

On Linux the two `#[cfg(target_os = "macos")]` cases
(`applied_cargo_build_succeeds`, `macos_dependency_setup_child_stdin_is_null_child`)
drop out and the five above are added, so Linux has **78** (derived as 75 - 2 +
5 from the `cfg` attributes; not measured on a Linux host here). Re-run the
command above on a Linux host to confirm it.

Other factors, checked:

- Cargo features: the only feature (`gui`) gates `tests/gui_server.rs` and
  `src/bin/gui_server.rs`, none of which contains an ignored test, so enabling it
  does not change the count.
- Helpers and doc comments: lines that merely mention `#[ignore]` in a comment
  are not attributes and are not counted.
- `tests/tui_pty.rs` returns early (a pass) unless `COMMANDAGENT_PTY_TESTS=1`; its
  `cfg!(windows)` guard is a run-time check, so all 14 are listed on every target.
- `--all-targets` does not include doctests; no ignored doctest was counted.

## Inventory (macOS aarch64: 75)

| Category | Count | Reason / opt-in path |
| --- | ---: | --- |
| pseudo-terminal tests | 14 | Require a real PTY (`script(1)`); run nightly by `.github/workflows/pty-nightly.yml` through `scripts/ci-pty.sh`, or locally with `COMMANDAGENT_PTY_TESTS=1 bash scripts/ci-pty.sh`. |
| subprocess child entry points | 35 | Names ending in `_child`; invoked by their parent harnesses with controlled environment variables. Running them directly would bypass the parent assertions. Adds `sigint_finalizer_records_a_held_wallet_as_unavailable_child` (`src/lib.rs`) and `default_preset_env_reference_child`, `multiline_string_fake_default_preset_child`, `triple_quoted_default_preset_child` (`tests/issue1355_default_preset.rs`). |
| provider HTTP smoke tests | 10 | `tests/live_provider.rs`; require live provider endpoints and credentials. |
| parent harnesses and moved cases | 6 | Browser-probe harnesses (2), behavioral reprobe cases (2), probe-unavailable partial case (1), promoted profile run (1); each is covered by another test or run by its owning harness. |
| installed-toolchain checks | 5 | Need installed Node/TypeScript/Next.js or Chromium (issue457, issue465 x2, issue492, issue459). |
| manual terminal check | 1 | `the_notice_on_a_real_terminal_with_the_footer_and_the_spinner` (`src/tools/profile_tools/effects.rs`); needs a real terminal and someone to read the notice with the footer and spinner. |
| benchmarks | 2 | `sensitive_data` `bench_*`; run with `--release --ignored --nocapture`. |
| heavy sandbox result | 1 | `applied_cargo_build_succeeds` (macOS Seatbelt); run explicitly to record the applied result. |
| Linux-only sandbox toolchain check | 1 (Linux only) | `sandboxed_cargo_runs_with_toolchain_outside_home` (`src/bounded_process.rs`); needs `RUSTUP_HOME`/`CARGO_HOME` outside `$HOME` and an OS sandbox backend, and is compiled out on macOS, so it is not in the macOS total. |
| container-only | 1 | `dangerous_sentinel_same_uid_other_group_survives`; runs only inside the isolated container (`COMMANDAGENT_ISSUE673_CONTAINER=1`). |

## Nightly PTY run

`scripts/ci-pty.sh` runs only the fourteen `tui_pty_*` cases, selected by name with
`--ignored --exact`; it never uses a blanket `--include-ignored`, so the live
provider smoke tests and container-only helpers are not started. It logs the
platform, whether `script(1)` gave the child a terminal, the expected and listed
case counts, each case name, and the final `14 of 14` line. It exits non-zero, and
so never counts as a pass, when:

- no pseudo-terminal is available (exit 3, `UNVERIFIED`);
- the ignored cases listed by `tests/tui_pty.rs` differ from the fourteen expected
  names, or a case did not print `ok`, or libtest did not report 14 passed, 0
  failed, 0 ignored (exit 4);
- the suite exceeds `PTY_SUITE_TIMEOUT_SECS` (default 1500, exit 5; the workflow
  also has a 45-minute job limit);
- a case fails (exit 1).

If a case is added to or removed from `tests/tui_pty.rs`, update the name list and
count in the script, otherwise the run fails by design.
