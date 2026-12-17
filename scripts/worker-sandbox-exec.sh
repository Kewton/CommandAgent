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
  - denies process-exec* and every file* operation (including file-read*,
    file-write*, file-link and file-clone) on every agy binary path (the --agy
    paths and any agy found on PATH), for the lexical path, resolved target,
    parent-normalized path, and each symlink hop;
  - denies every file* operation and process-exec* on ~/.gemini and every
    --gemini path, for the same paths;
  - exports CM_WORKER_SANDBOX=1.

Invalid usage, path-resolution failure, an empty deny set, and platforms other
than macOS fail closed with a non-zero exit status instead of running COMMAND
unconfined.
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

paths_file=$(mktemp)
cleanup_paths_file() {
  rm -f "$paths_file"
}
trap cleanup_paths_file EXIT

resolve_paths() {
  python3 -I -c '
import os, sys

raw = sys.argv[1]
seen = []


def add(value):
    if value and value not in seen:
        seen.append(value)


def normalize_entry(path):
    if not path:
        return path
    trimmed = path.rstrip(os.sep)
    if not trimmed:
        return os.path.realpath(path)
    base = os.path.basename(trimmed)
    if base in ("", ".", ".."):
        return os.path.realpath(trimmed)
    parent = os.path.dirname(trimmed) or "."
    return os.path.join(os.path.realpath(parent), base)


def follow_chain(path):
    current = normalize_entry(path)
    for _ in range(40):
        normalized = normalize_entry(current)
        add(normalized)
        if not os.path.islink(normalized):
            break
        target = os.readlink(normalized)
        if not os.path.isabs(target):
            target = os.path.join(os.path.dirname(normalized), target)
        current = normalize_entry(target)


def expand_ancestor_symlinks(path):
    if not path:
        return
    absolute = path.startswith(os.sep)
    parts = [part for part in path.split(os.sep) if part]
    prefix = os.sep if absolute else ""
    for index, part in enumerate(parts):
        prefix = os.path.join(prefix, part) if prefix else part
        remainder_parts = parts[index + 1:]
        remainder = os.path.join(*remainder_parts) if remainder_parts else ""
        current = normalize_entry(prefix)
        for _ in range(40):
            normalized = normalize_entry(current)
            candidate = normalized
            if remainder:
                candidate = normalize_entry(os.path.join(normalized, remainder))
            add(candidate)
            if not os.path.islink(normalized):
                break
            target = os.readlink(normalized)
            if not os.path.isabs(target):
                target = os.path.join(os.path.dirname(normalized), target)
            current = normalize_entry(target)


logical = normalize_entry(raw)
add(logical)
add(normalize_entry(os.path.realpath(raw)))
expand_ancestor_symlinks(raw)
expand_ancestor_symlinks(logical)
follow_chain(logical)
for candidate in list(seen):
    follow_chain(candidate)
sys.stdout.buffer.write(b"".join(os.fsencode(value) + b"\0" for value in seen))
' "$1"
}

load_paths() {
  local raw=$1
  if ! resolve_paths "$raw" > "$paths_file"; then
    echo "refusing: cannot resolve sandbox path: $raw" >&2
    exit 1
  fi
  if [ ! -s "$paths_file" ]; then
    echo "refusing: no sandbox deny path resolved for: $raw" >&2
    exit 1
  fi
}

add_exec_path() {
  local raw=$1 path name count=0
  load_paths "$raw"
  while IFS= read -r -d '' path; do
    [ -n "$path" ] || continue
    name="EXEC_${exec_index}"
    profile+="(deny process-exec* (literal (param \"$name\")))
(deny file* (literal (param \"$name\")))
"
    params+=(-D "$name=$path")
    exec_index=$((exec_index + 1))
    count=$((count + 1))
  done < "$paths_file"
  if [ "$count" -eq 0 ]; then
    echo "refusing: no agy deny path resolved for: $raw" >&2
    exit 1
  fi
}

add_gemini_path() {
  local raw=$1 path name count=0
  load_paths "$raw"
  while IFS= read -r -d '' path; do
    [ -n "$path" ] || continue
    name="GEMINI_${gemini_index}"
    profile+="(deny file* (literal (param \"$name\")))
(deny file* (subpath (param \"$name\")))
(deny process-exec* (literal (param \"$name\")))
(deny process-exec* (subpath (param \"$name\")))
"
    params+=(-D "$name=$path")
    gemini_index=$((gemini_index + 1))
    count=$((count + 1))
  done < "$paths_file"
  if [ "$count" -eq 0 ]; then
    echo "refusing: no gemini deny path resolved for: $raw" >&2
    exit 1
  fi
}

for value in ${agy_args[@]+"${agy_args[@]}"}; do
  add_exec_path "$value"
done
if [ "${#agy_args[@]}" -gt 0 ] && [ "$exec_index" -eq 0 ]; then
  echo "refusing: no agy deny path installed" >&2
  exit 1
fi

search_path="${PATH:-}:"
while :; do
  directory="${search_path%%:*}"
  search_path="${search_path#*:}"
  [ -n "$directory" ] || directory=.
  candidate="$directory/agy"
  if [ -f "$candidate" ] && [ -x "$candidate" ]; then
    add_exec_path "$candidate"
  fi
  [ -n "$search_path" ] || break
done

for value in ${gemini_args[@]+"${gemini_args[@]}"}; do
  add_gemini_path "$value"
done
add_gemini_path "$HOME/.gemini"
if [ "$gemini_index" -eq 0 ]; then
  echo "refusing: no gemini deny path installed" >&2
  exit 1
fi

cleanup_paths_file
export CM_WORKER_SANDBOX=1
exec /usr/bin/sandbox-exec -p "$profile" ${params[@]+"${params[@]}"} -- "${cmd[@]}"
