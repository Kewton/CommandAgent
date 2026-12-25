#!/usr/bin/env bash
set -euo pipefail

usage() {
  echo "usage: scrub_changed_files.sh [--allow-fingerprints <file>]" >&2
}

ALLOW_FINGERPRINTS=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --allow-fingerprints)
      if [ "$#" -lt 2 ]; then
        usage
        exit 2
      fi
      ALLOW_FINGERPRINTS="$2"
      shift 2
      ;;
    *)
      echo "unknown argument" >&2
      usage
      exit 2
      ;;
  esac
done

EVENT_NAME="${EVENT_NAME:-${GITHUB_EVENT_NAME:-}}"
BASE_SHA="${BASE_SHA:-}"
HEAD_SHA="${HEAD_SHA:-${GITHUB_SHA:-}}"
DEFAULT_BRANCH="${DEFAULT_BRANCH:-}"

fail_list() {
  echo "could not list the files: $1" >&2
  exit 1
}

if [ -z "$EVENT_NAME" ]; then
  fail_list "EVENT_NAME is not set"
fi
if [ -z "$HEAD_SHA" ]; then
  fail_list "HEAD_SHA is not set"
fi

SCRIPT_DIR="$(cd -- "$(dirname -- "$0")" && pwd)"
BENCH_PY="$SCRIPT_DIR/management/bench.py"
if [ ! -f "$BENCH_PY" ]; then
  fail_list "scrub helper is missing"
fi

escape_for_log() {
  python3 "$BENCH_PY" escape-path -- "$1"
}

LIST_FILE=""
trap 'if [ -n "$LIST_FILE" ]; then rm -f "$LIST_FILE"; fi' EXIT

if ! git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  fail_list "not inside a git work tree"
fi

if ! git rev-parse --verify --quiet "${HEAD_SHA}^{commit}" >/dev/null; then
  fail_list "head commit ${HEAD_SHA} is not available"
fi
HEAD_COMMIT="$(git rev-parse --verify "${HEAD_SHA}^{commit}")"

is_zero_sha() {
  case "$1" in
    "" | *[!0]*) return 1 ;;
    *) return 0 ;;
  esac
}

resolve_default_branch() {
  local ref candidates
  if [ -n "$DEFAULT_BRANCH" ]; then
    candidates="refs/remotes/origin/$DEFAULT_BRANCH refs/heads/$DEFAULT_BRANCH $DEFAULT_BRANCH"
  else
    candidates="refs/remotes/origin/HEAD"
  fi
  for ref in $candidates; do
    if git rev-parse --verify --quiet "${ref}^{commit}" >/dev/null; then
      printf '%s\n' "$ref"
      return 0
    fi
  done
  return 1
}

merge_base_with_default() {
  local ref
  if ! ref="$(resolve_default_branch)"; then
    fail_list "default branch is not available"
  fi
  if ! git merge-base "$ref" "$HEAD_COMMIT"; then
    fail_list "cannot find merge base with default branch"
  fi
}

RANGE_START=""
RANGE_END="$HEAD_COMMIT"
BEFORE_MISSING=0

case "$EVENT_NAME" in
  pull_request | pull_request_target)
    if ! git rev-parse --verify --quiet "${HEAD_COMMIT}^2" >/dev/null; then
      fail_list "HEAD is not a merge commit"
    fi
    if ! RANGE_START="$(git rev-parse --verify "${HEAD_COMMIT}^1")"; then
      fail_list "cannot resolve the merge commit first parent"
    fi
    ;;
  push)
    if [ -n "$BASE_SHA" ] && ! is_zero_sha "$BASE_SHA"; then
      if git rev-parse --verify --quiet "${BASE_SHA}^{commit}" >/dev/null; then
        RANGE_START="$(git rev-parse --verify "${BASE_SHA}^{commit}")"
      else
        BEFORE_MISSING=1
      fi
    fi
    if [ -z "$RANGE_START" ]; then
      RANGE_START="$(merge_base_with_default)"
      if [ "$BEFORE_MISSING" -eq 1 ] && [ "$RANGE_START" = "$HEAD_COMMIT" ]; then
        fail_list "before commit is missing and the merge base is HEAD"
      fi
    fi
    ;;
  *)
    fail_list "unsupported event: $EVENT_NAME"
    ;;
esac

if [ -n "$ALLOW_FINGERPRINTS" ]; then
  if ! python3 "$BENCH_PY" scrub --allow-fingerprints "$ALLOW_FINGERPRINTS" --check-allow-list; then
    escaped_allow="$(escape_for_log "$ALLOW_FINGERPRINTS")"
    printf 'could not validate allow fingerprint list: %s\n' "$escaped_allow" >&2
    exit 1
  fi
fi

if ! LIST_FILE="$(mktemp)"; then
  LIST_FILE=""
  fail_list "cannot create a temporary file"
fi

if ! git diff --name-status --no-renames -z "$RANGE_START" "$RANGE_END" >"$LIST_FILE"; then
  fail_list "git diff failed for ${RANGE_START}..${RANGE_END}"
fi

total_changes=0
files_checked=0
deleted_count=0
findings_count=0
findings_must_fail=0

while IFS= read -r -d '' status && IFS= read -r -d '' path; do
  total_changes=$((total_changes + 1))
  if [ "$status" = "D" ]; then
    deleted_count=$((deleted_count + 1))
    continue
  fi
  escaped_path="$(escape_for_log "$path")"
  if [ -L "$path" ] && [ ! -e "$path" ]; then
    printf 'dangling symlink: %s\n' "$escaped_path" >&2
    exit 1
  fi
  if [ ! -e "$path" ]; then
    printf 'missing changed path: %s\n' "$escaped_path" >&2
    exit 1
  fi
  files_checked=$((files_checked + 1))
  printf 'checked %s\n' "$escaped_path"
  set +e
  if [ -n "$ALLOW_FINGERPRINTS" ]; then
    output="$(python3 "$BENCH_PY" scrub "--path=./$path" --ci --allow-fingerprints "$ALLOW_FINGERPRINTS")"
  else
    output="$(python3 "$BENCH_PY" scrub "--path=./$path" --ci)"
  fi
  scrub_status=$?
  set -e
  if [ "$scrub_status" -eq 0 ]; then
    :
  elif [ "$scrub_status" -eq 3 ]; then
    if [ -n "$output" ]; then
      printf '%s\n' "$output"
      while IFS= read -r finding_line; do
        findings_count=$((findings_count + 1))
        : "$finding_line"
      done <<<"$output"
    fi
  else
    printf 'scrub failed for %s with exit code %s\n' "$escaped_path" "$scrub_status" >&2
    exit 1
  fi
done <"$LIST_FILE"

if [ "$total_changes" -eq 0 ]; then
  echo "no changed files"
fi
echo "checked files: $files_checked"
echo "deleted files skipped: $deleted_count"
echo "findings: $findings_count"

if [ "$findings_must_fail" -eq 1 ] && [ "$findings_count" -gt 0 ]; then
  exit 1
fi
exit 0
