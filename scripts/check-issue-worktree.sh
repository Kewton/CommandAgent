#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat >&2 <<'USAGE'
usage: check-issue-worktree.sh <worktree> [--commandmate <launcher> --worktree-id <id>]

<launcher> is resolved the same way as in prepare-issue-worktree.sh. If the
whole value names an executable file it is one argument, so a path with spaces
works as is; a bare file name without a slash is run as ./<name> from the
current directory, so it does not need to be on PATH. Otherwise it is split on
whitespace into a command and its arguments, e.g.
"node <checkout>/bin/commandmate.js". A value that names a file
but is not executable is split like any other command line; a directory is
split too. When a value is both an executable file and a command line, the file
reading wins.

Checks an Issue worktree before dispatch and prints one line per missing item:
  cargo-config  .cargo/config.toml has an absolute [build] target-dir whose last
                element is the worktree directory name and which is outside the
                worktree, and ~/.cargo/config.toml does not exist
  worker-skill  .claude/skills/cmate-worker-development/SKILL.md exists, and with
                --commandmate also "<launcher> skill status <skill> --worktree
                <id>" exits 0
  worker-deny   .claude/settings.local.json and .commandcode/settings.local.json
                exist, are valid JSON, and carry the required permissions.deny
                rules for ~/.gemini and agy
  clean         git -C <worktree> status --porcelain is empty

It also reports on stderr the optional [build] rustc-wrapper: whether one is
configured and whether its command is found. A missing or unavailable wrapper
is never a failure because the compilation cache (sccache) is opt-in.

Exits 0 when all four pass and 1 when any is missing. It only reads: it never
creates, installs, or repairs anything. The clean check runs
`git -C <worktree> status --porcelain`, which may refresh and rewrite the Git
index file.
USAGE
  exit 2
}

worktree=""
launcher=""
worktree_id=""
want_launcher=0
want_id=0

while [ "$#" -gt 0 ]; do
  case "$1" in
    --commandmate)
      [ "$#" -ge 2 ] || usage
      launcher=$2
      want_launcher=1
      shift 2
      ;;
    --worktree-id)
      [ "$#" -ge 2 ] || usage
      worktree_id=$2
      want_id=1
      shift 2
      ;;
    -*)
      echo "unknown option: $1" >&2
      usage
      ;;
    *)
      if [ -n "$worktree" ]; then
        echo "unexpected argument: $1" >&2
        usage
      fi
      worktree=$1
      shift
      ;;
  esac
done

[ -n "$worktree" ] || usage
if [ "$want_launcher" -ne "$want_id" ]; then
  echo "--commandmate and --worktree-id must be given together" >&2
  usage
fi

if [ ! -d "$worktree" ]; then
  echo "worktree directory not found: $worktree" >&2
  exit 2
fi

worktree=$(CDPATH='' cd -- "$worktree" && pwd)

check_cargo_config() {
  python3 - "$worktree" <<'PY'
import os
import sys
import tomllib

worktree = os.path.abspath(sys.argv[1])
config = os.path.join(worktree, ".cargo", "config.toml")
home_config = os.path.join(os.path.expanduser("~"), ".cargo", "config.toml")


def fail(message):
    print(message, file=sys.stderr)
    raise SystemExit(1)


def inside(candidate, root):
    return candidate == root or candidate.startswith(root + os.sep)


if not os.path.isfile(config):
    fail("missing " + config)
if os.path.exists(home_config):
    fail("unexpected user-level cargo config: " + home_config)

try:
    with open(config, "rb") as handle:
        document = tomllib.load(handle)
except (OSError, ValueError) as error:
    fail("cannot read " + config + ": " + str(error))

build = document.get("build")
if not isinstance(build, dict):
    fail("missing [build] section in " + config)
target_dir = build.get("target-dir")
if not isinstance(target_dir, str) or not target_dir:
    fail("missing [build] target-dir in " + config)
if not os.path.isabs(target_dir):
    fail("target-dir is not absolute: " + target_dir)

target_abs = os.path.normpath(os.path.abspath(target_dir))
if os.path.basename(target_abs) != os.path.basename(worktree):
    fail(
        "target-dir does not end with the worktree name "
        + os.path.basename(worktree)
        + ": "
        + target_abs
    )

worktree_real = os.path.realpath(worktree)
candidates = [target_abs]
if os.path.exists(target_abs):
    candidates.append(os.path.realpath(target_abs))
for candidate in candidates:
    if inside(candidate, worktree) or inside(candidate, worktree_real):
        fail("target-dir points inside the worktree: " + candidate)
PY
}

report_wrapper() {
  if ! command -v python3 >/dev/null 2>&1; then
    echo "rustc-wrapper: unknown (python3 unavailable)" >&2
    return 0
  fi
  python3 - "$worktree" <<'PY' || true
import os
import shutil
import sys
import tomllib


def report(message):
    print("rustc-wrapper: " + message, file=sys.stderr)


def wrapper_is_available(wrapper, worktree):
    if os.sep in wrapper or (os.altsep and os.altsep in wrapper):
        if os.path.isabs(wrapper):
            candidate = wrapper
        else:
            # Cargo resolves config-relative paths from the worktree root
            # (the parent of the .cargo directory), not from the process
            # working directory or the .cargo directory itself.
            candidate = os.path.join(worktree, wrapper)
        return os.path.isfile(candidate) and os.access(candidate, os.X_OK)
    return shutil.which(wrapper) is not None


try:
    worktree = os.path.abspath(sys.argv[1])
    config = os.path.join(worktree, ".cargo", "config.toml")
    with open(config, "rb") as handle:
        document = tomllib.load(handle)
    build = document.get("build")
    wrapper = build.get("rustc-wrapper") if isinstance(build, dict) else None
    if not isinstance(wrapper, str) or not wrapper:
        report("not configured")
    else:
        state = "found" if wrapper_is_available(wrapper, worktree) else "not found"
        report(wrapper + " (" + state + ")")
except Exception:
    # Reporting only: any failure here must not hide the three checks below.
    report("unknown (could not read .cargo/config.toml)")
raise SystemExit(0)
PY
  return 0
}

check_worker_skill() {
  local skill="$worktree/.claude/skills/cmate-worker-development/SKILL.md"
  if [ ! -f "$skill" ]; then
    echo "missing $skill" >&2
    return 1
  fi
  if [ -n "$launcher" ]; then
    local -a command
    # An executable file named by the whole value (which may contain spaces) is
    # one argument; anything else keeps the "command and arguments" form split
    # on whitespace, e.g. `node <checkout>/bin/commandmate.js`. See the usage.
    if [ -f "$launcher" ] && [ -x "$launcher" ]; then
      # A bare file name (no slash) is not found on PATH from the current
      # directory, so use an explicit ./-relative path.
      case "$launcher" in
        */*) command=("$launcher") ;;
        *) command=("./$launcher") ;;
      esac
    else
      read -r -a command <<< "$launcher"
    fi
    if ! "${command[@]}" skill status cmate-worker-development \
      --worktree "$worktree_id" >/dev/null 2>&1; then
      echo "launcher skill status failed: $launcher" >&2
      return 1
    fi
  fi
  return 0
}

check_worker_deny() {
  local status=0
  python3 -I - "$worktree" <<'PY' || status=$?
import json
import sys
from pathlib import Path

REQUIRED = [
    "Read(~/.gemini)",
    "Read(~/.gemini/**)",
    "Glob(~/.gemini)",
    "Glob(~/.gemini/**)",
    "Grep(~/.gemini)",
    "Grep(~/.gemini/**)",
    "Edit(~/.gemini)",
    "Edit(~/.gemini/**)",
    "Write(~/.gemini)",
    "Write(~/.gemini/**)",
    "Bash(agy)",
    "Bash(agy:*)",
]

worktree = Path(sys.argv[1])
problems = []
for relative in (".claude/settings.local.json", ".commandcode/settings.local.json"):
    path = worktree / relative
    if path.parent.is_symlink():
        problems.append("symlinked settings directory: " + str(path.parent))
        continue
    if path.is_symlink():
        problems.append("symlinked settings file: " + str(path))
        continue
    if not path.is_file():
        problems.append("missing " + str(path))
        continue
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, ValueError) as error:
        problems.append("invalid JSON in " + str(path) + ": " + str(error))
        continue
    permissions = data.get("permissions") if isinstance(data, dict) else None
    if not isinstance(permissions, dict):
        problems.append("missing permissions object in " + str(path))
        continue
    deny = permissions.get("deny")
    if not isinstance(deny, list) or not all(isinstance(rule, str) for rule in deny):
        problems.append("permissions.deny is not a list of strings in " + str(path))
        continue
    missing = [rule for rule in REQUIRED if rule not in deny]
    if missing:
        problems.append(
            "missing worker deny rules in " + str(path) + ": " + ", ".join(missing)
        )
if problems:
    for problem in problems:
        print(problem, file=sys.stderr)
    raise SystemExit(1)
PY
  if [ "$status" -ne 0 ]; then
    return 1
  fi
  return 0
}

check_clean() {
  local status
  if ! status=$(git -C "$worktree" status --porcelain 2>/dev/null); then
    echo "git status failed in $worktree" >&2
    return 1
  fi
  if [ -n "$status" ]; then
    echo "uncommitted changes in $worktree:" >&2
    printf '%s\n' "$status" >&2
    return 1
  fi
  return 0
}

report_wrapper || true

missing=0
if ! check_cargo_config; then
  printf '%s\n' cargo-config
  missing=1
fi
if ! check_worker_skill; then
  printf '%s\n' worker-skill
  missing=1
fi
if ! check_worker_deny; then
  printf '%s\n' worker-deny
  missing=1
fi
if ! check_clean; then
  printf '%s\n' clean
  missing=1
fi

exit "$missing"
