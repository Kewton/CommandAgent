#!/usr/bin/env bash
# Run one command inside a macOS Seatbelt profile that confines a worker
# session away from the agy binary and the ~/.gemini directory (Issue #1266).
# Every path travels to the profile as a -D parameter, never in the policy
# text. The wrapper discovers agy on PATH and accepts explicit deny paths as
# arguments; it does not scan the user's home directory.
set -euo pipefail

usage() {
  cat >&2 <<'USAGE'
usage: worker-sandbox-exec.sh [--agy PATH]... [--gemini PATH]... -- COMMAND [ARG...]

Runs COMMAND under a macOS Seatbelt profile that:
  - denies process-exec*, file-read* and file-write* on every agy binary path
    (the --agy paths and any agy found on PATH) and its canonical target;
  - denies file-read*, file-write* and process-exec* on ~/.gemini and every
    --gemini path, both the lexical path and its resolved target;
  - exports CM_WORKER_SANDBOX=1.

Invalid usage and platforms other than macOS fail closed with a non-zero exit
status instead of running COMMAND unconfined.
USAGE
  exit 2
}

agy_args=()
gemini_args=()
cmd=()
while [ "$#" -gt 0 ]; do
  case "$1" in
    --agy)
      if [ "$#" -lt 2 ] || [ -z "$2" ]; then usage; fi
      agy_args+=("$2")
      shift 2
      ;;
    --gemini)
      if [ "$#" -lt 2 ] || [ -z "$2" ]; then usage; fi
      gemini_args+=("$2")
      shift 2
      ;;
    --)
      shift
      cmd=("$@")
      break
      ;;
    -h|--help)
      usage
      ;;
    *)
      echo "unknown option: $1" >&2
      usage
      ;;
  esac
done

if [ "${#cmd[@]}" -eq 0 ]; then
  echo "missing command after --" >&2
  usage
fi

platform=$(uname -s 2>/dev/null || true)
if [ "$platform" != "Darwin" ]; then
  echo "refusing: worker sandbox requires macOS Seatbelt (got ${platform:-unknown})" >&2
  exit 1
fi
if [ ! -x /usr/bin/sandbox-exec ]; then
  echo "refusing: /usr/bin/sandbox-exec is not executable" >&2
  exit 1
fi
if ! command -v python3 >/dev/null 2>&1; then
  echo "refusing: python3 is required to resolve sandbox paths" >&2
  exit 1
fi
if [ -z "${HOME:-}" ]; then
  echo "refusing: HOME is not set" >&2
  exit 1
fi

profile='(version 1)
(allow default)
'
params=()
exec_index=0
gemini_index=0

resolve_paths() {
  python3 -I -c '
import os, sys

raw = sys.argv[1]
logical = os.path.abspath(raw)
resolved = os.path.realpath(raw)
parent = os.path.join(
    os.path.realpath(os.path.dirname(logical)), os.path.basename(logical)
)
seen = []
for value in (logical, resolved, parent):
    if value and value not in seen:
        print(value)
        seen.append(value)
' "$1"
}

add_exec_path() {
  local raw=$1 path name
  while IFS= read -r path; do
    [ -n "$path" ] || continue
    name="EXEC_${exec_index}"
    profile+="(deny process-exec* (literal (param \"$name\")))
(deny file-read* (literal (param \"$name\")))
(deny file-write* (literal (param \"$name\")))
"
    params+=(-D "$name=$path")
    exec_index=$((exec_index + 1))
  done < <(resolve_paths "$raw")
}

add_gemini_path() {
  local raw=$1 path name
  while IFS= read -r path; do
    [ -n "$path" ] || continue
    name="GEMINI_${gemini_index}"
    profile+="(deny file-read* (literal (param \"$name\")))
(deny file-write* (literal (param \"$name\")))
(deny file-read* (subpath (param \"$name\")))
(deny file-write* (subpath (param \"$name\")))
(deny process-exec* (literal (param \"$name\")))
(deny process-exec* (subpath (param \"$name\")))
"
    params+=(-D "$name=$path")
    gemini_index=$((gemini_index + 1))
  done < <(resolve_paths "$raw")
}

for value in ${agy_args[@]+"${agy_args[@]}"}; do
  add_exec_path "$value"
done

path_entries=()
if [ -n "${PATH:-}" ]; then
  IFS=: read -r -a path_entries <<< "$PATH"
fi
for directory in ${path_entries[@]+"${path_entries[@]}"}; do
  [ -n "$directory" ] || directory=.
  candidate="$directory/agy"
  if [ -f "$candidate" ] && [ -x "$candidate" ]; then
    add_exec_path "$candidate"
  fi
done

for value in ${gemini_args[@]+"${gemini_args[@]}"}; do
  add_gemini_path "$value"
done
add_gemini_path "$HOME/.gemini"

export CM_WORKER_SANDBOX=1
exec /usr/bin/sandbox-exec -p "$profile" ${params[@]+"${params[@]}"} -- "${cmd[@]}"
