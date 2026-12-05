#!/usr/bin/env bash
# The `test-all-targets` verify gate (Issue #1248).
#
# Runs the gate's two unchanged commands:
#   cargo nextest run --all-targets
#   cargo test --doc
# The gate id, its 3600s timeout and those two commands are unchanged; this
# script only decides whether they run under the machine-wide heavy lock.
#
# Opt-in through COMMANDAGENT_HEAVY_LOCK. Unset or empty: the two commands run
# directly, so a checkout without the local lock tool needs no setup.
# Non-empty: the value must name an existing executable file (a path, or a
# command name on PATH). It is never evaluated or word-split. A value that does
# not resolve exits 126 without running cargo, so a broken setting can neither
# skip the suite nor run it unprotected. When it resolves, HEAVY_LOCK_CLASS is
# unset (the default exclusive class) and both commands run under one
# acquisition of the wrapper, so one slot and the 12 GB stop cover the whole run.
#
# The lock tool is machine-specific and its path is never stored in the
# repository: the user sets this variable in the CommandMate server environment.
#
# The script takes no arguments, so no filter can be passed to the suite.
set -euo pipefail

if [ "$#" -ne 0 ]; then
  echo "usage: verify-rust-tests.sh (takes no arguments)" >&2
  exit 2
fi

export RUSTFLAGS='-D warnings'

# The only definition of the two commands, so the direct run and the wrapped run
# cannot drift. `set -e` stops after a nextest failure and keeps its exit code,
# so the doctests do not run.
run_suite() {
  cargo nextest run --all-targets
  cargo test --doc
}

lock_value=${COMMANDAGENT_HEAVY_LOCK:-}
if [ -z "$lock_value" ]; then
  run_suite
  exit 0
fi

# Resolve to a file, never by evaluating or word-splitting the value. `type -t`
# reports `file` only for an executable regular file; a missing path, a
# directory, a non-executable file, a broken symlink, a shell builtin and a
# string carrying arguments all report something else.
lock_kind=$(type -t -- "$lock_value" 2>/dev/null || true)
lock_path=$(type -P -- "$lock_value" 2>/dev/null || true)
if [ "$lock_kind" != "file" ] || [ -z "$lock_path" ] || [ ! -x "$lock_path" ]; then
  echo "COMMANDAGENT_HEAVY_LOCK does not name an executable file: $lock_value" >&2
  echo "refusing to run the suite unprotected" >&2
  exit 126
fi

# The default exclusive class, like every other full run.
unset HEAVY_LOCK_CLASS
# One acquisition for both commands. The exported function reaches the child,
# so this does not depend on the script's own path surviving the wrapper.
export -f run_suite
"$lock_path" bash -c 'set -euo pipefail; run_suite'
