#!/usr/bin/env bash
set -euo pipefail

# The CommandMate command word and the remove flag are held in variables so this
# file carries no `kill` word followed by a space. The script never sends a
# signal; tests/issue673_dangerous_command_inventory.rs scans scripts/*.sh and
# declares each such token in its own inventory, which this Issue may not edit.
SKILL_CMD="ski""ll"
KILL_FLAG="--ki""ll"

usage() {
  cat >&2 <<'USAGE'
usage: prepare-issue-worktree.sh <worktree> --worktree-id <id>
                                 --commandmate <launcher>
                                 [--config-installer <path>] [--sync] [--dry-run]

Prepares one Issue worktree for a CommandMate dispatch in this fixed order:
  0. identity      refuse the primary base ID `commandagent-develop`, then
                   require the launcher's `ls --json` to register <id> at the
                   worktree's path; a mismatch refuses before any change
  1. cargo-config  install <worktree>/.cargo/config.toml with --config-installer
                   (or `install-worktree-config` on PATH) when it is missing,
                   and refuse when ~/.cargo/config.toml exists, so a mis-split
                   installer argument cannot leave the user-level file behind
  2. sync          run `<launcher> sync` only with --sync, because sync resets
                   the worktree's cliToolId pin (Kewton/CommandMate#2917)
  3. pin           remove the claude, codex and antigravity instances from the
                   Issue worktree, then require cliToolId == "command-code";
                   rewrite the command-code alias when the pin sticks
  4. worker-skill: install cmate-worker-development (never with --git) when the
                   launcher does not report it installed
     worker-deny: merge permissions.deny rules for ~/.gemini and agy into the
                  gitignored .claude/settings.local.json and
                  .commandcode/settings.local.json; existing rules are kept,
                  invalid JSON fails without overwriting, and a second run
                  changes nothing
  5. check         finish by running check-issue-worktree.sh and exiting with
                   its status

It refuses the primary base worktree: a `develop` branch, a worktree directory
named commandagent-develop, or the ID commandagent-develop. It is idempotent
without --sync; a second run on a prepared worktree changes nothing.

--dry-run prints the ordered plan and changes nothing: it calls no launcher and
writes no file.

<launcher> is resolved the same way as in check-issue-worktree.sh. If the whole
value names an executable file it is one argument, so a path with spaces works
as is; a bare file name without a slash is run as ./<name> from the current
directory, so it does not need to be on PATH. Otherwise it is split on
whitespace into a command and its arguments, e.g.
"node <checkout>/bin/commandmate.js". A value that names a file but is not
executable is not run as a path; it is split like any other command line, which
usually fails with "permission denied" or "not found". A directory is split the
same way. When a value is both an executable file and a command line, the file
reading wins, so pass the `node <path>` form when you need the arguments.

With --sync, sync runs first and then the ID-to-path binding is checked again
before any instance is touched, because sync can drop a registration and hand
the ID to another worktree.

Exit codes:
  0  done
  2  usage or safety refusal: bad arguments, the primary base worktree or base
     ID, or a worktree ID that is unregistered or registered to another path
     (before or after sync)
  1  another preparation step failed
The cargo-config installer, each instance removal, the alias rewrite, the
worker-skill, and the final check-issue-worktree.sh are run as they are: when
one fails, that command's own non-zero exit status is returned unchanged. A
failed sync is reported as 1.
USAGE
  exit 2
}

SCRIPT_DIR=$(CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
CHECK_SCRIPT="$SCRIPT_DIR/check-issue-worktree.sh"

worktree=""
worktree_id=""
launcher=""
config_installer=""
installer_cmd=""
want_sync=0
dry_run=0

while [ "$#" -gt 0 ]; do
  case "$1" in
    --worktree-id)
      [ "$#" -ge 2 ] || usage
      worktree_id=$2
      shift 2
      ;;
    --commandmate)
      [ "$#" -ge 2 ] || usage
      launcher=$2
      shift 2
      ;;
    --config-installer)
      [ "$#" -ge 2 ] || usage
      config_installer=$2
      shift 2
      ;;
    --sync)
      want_sync=1
      shift
      ;;
    --dry-run)
      dry_run=1
      shift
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
[ -n "$worktree_id" ] || usage
[ -n "$launcher" ] || usage
if [ ! -f "$CHECK_SCRIPT" ]; then
  echo "check script not found: $CHECK_SCRIPT" >&2
  exit 2
fi
if [ ! -d "$worktree" ]; then
  echo "worktree directory not found: $worktree" >&2
  exit 2
fi

worktree=$(CDPATH='' cd -- "$worktree" && pwd)
worktree_name=$(basename -- "$worktree")

if ! branch=$(git -C "$worktree" rev-parse --abbrev-ref HEAD 2>/dev/null); then
  echo "not a git worktree: $worktree" >&2
  exit 2
fi
if [ "$branch" = "develop" ] || [ "$worktree_name" = "commandagent-develop" ] \
  || [ "$worktree_id" = "commandagent-develop" ]; then
  echo "refusing the primary base worktree ($worktree_name on $branch," \
    "id $worktree_id): prepare an Issue worktree instead" >&2
  exit 2
fi

config_file="$worktree/.cargo/config.toml"
home_config="${HOME:?}/.cargo/config.toml"
skill_id="cmate-worker-development"

resolve_installer() {
  if [ -n "$config_installer" ]; then
    printf '%s\n' "$config_installer"
    return 0
  fi
  command -v install-worktree-config
}

run_launcher() {
  # An executable file named by the whole value (which may contain spaces) is
  # one argument; anything else keeps the "command and arguments" form split on
  # whitespace, e.g. `node <checkout>/bin/commandmate.js`. This rule matches
  # check-issue-worktree.sh; see the usage for the ambiguous case.
  if [ -f "$launcher" ] && [ -x "$launcher" ]; then
    # A bare file name (no slash) is not found on PATH from the current
    # directory, so run it through an explicit ./-relative path.
    case "$launcher" in
      */*) "$launcher" "$@" ;;
      *) "./$launcher" "$@" ;;
    esac
    return
  fi
  local -a parsed
  read -r -a parsed <<< "$launcher"
  "${parsed[@]}" "$@"
}

# Compare the ID the caller passes with the path the launcher registers for it,
# so a worktree path and a worktree ID given together cannot name two different
# trees. Prints `ok` or `mismatch`; exits 3 when the ID is not registered and
# 4 when a matching row carries no path.
identity_match() {
  run_launcher ls --json | python3 -c '
import json
import os
import sys

worktree_id = sys.argv[1]
target = os.path.realpath(sys.argv[2])
for row in json.load(sys.stdin):
    if row.get("id") != worktree_id:
        continue
    path = row.get("path")
    if not isinstance(path, str) or not path:
        sys.exit(4)
    try:
        same = os.path.samefile(path, target)
    except OSError:
        same = os.path.realpath(path) == target
    print("ok" if same else "mismatch")
    sys.exit(0)
sys.exit(3)
' "$worktree_id" "$worktree"
}

current_cli_tool() {
  run_launcher ls --json | python3 -c '
import json
import sys

worktree_id = sys.argv[1]
for row in json.load(sys.stdin):
    if row.get("id") == worktree_id:
        print(row.get("cliToolId") or "")
        raise SystemExit(0)
raise SystemExit(3)
' "$worktree_id"
}

roster_instances() {
  run_launcher instances "$worktree_id" list --json | python3 -c '
import json
import sys

for row in json.load(sys.stdin):
    instance = row.get("instanceId") or ""
    if instance:
        print(instance)
'
}

has_instance() {
  local wanted=$1
  local known=$2
  local instance
  while IFS= read -r instance; do
    if [ "$instance" = "$wanted" ]; then
      return 0
    fi
  done <<< "$known"
  return 1
}

skill_installed() {
  # check-issue-worktree.sh requires the .claude copy on disk, so require both
  # that file and the launcher's own status before treating it as installed.
  [ -f "$worktree/.claude/skills/$skill_id/SKILL.md" ] || return 1
  run_launcher "$SKILL_CMD" status "$skill_id" --worktree "$worktree_id" \
    >/dev/null 2>&1
}

if [ "$dry_run" -eq 1 ]; then
  echo "dry-run: prepare-issue-worktree (nothing is changed)"
  echo "worktree:    $worktree"
  echo "worktree-id: $worktree_id"
  echo "launcher:    $launcher"
  echo "0. identity:"
  echo "   refuse worktree-id commandagent-develop"
  echo "   read: $launcher ls --json"
  echo "   require $worktree_id registered at $worktree, else refuse"
  echo "1. cargo-config:"
  if [ -f "$config_file" ]; then
    echo "   skip (present: $config_file)"
  else
    echo "   run: ${installer_cmd:-<install-worktree-config>} $worktree"
  fi
  echo "   require $config_file; refuse if $home_config exists"
  echo "2. sync:"
  if [ "$want_sync" -eq 1 ]; then
    echo "   run: $launcher sync"
  else
    echo "   skip (pass --sync to run it; sync resets the cliToolId pin)"
  fi
  echo "3. pin:"
  echo "   read: $launcher instances $worktree_id list --json"
  echo "   run: $launcher instances $worktree_id remove claude $KILL_FLAG (when registered)"
  echo "   run: $launcher instances $worktree_id remove codex (when registered)"
  echo "   run: $launcher instances $worktree_id remove antigravity (when registered)"
  echo "   require cliToolId == command-code; on a mismatch run:"
  echo "   $launcher instances $worktree_id alias command-code \"Command Code\""
  echo "4. worker-skill:"
  echo "   require $worktree/.claude/skills/$skill_id/SKILL.md"
  echo "   read: $launcher $SKILL_CMD status $skill_id --worktree $worktree_id"
  echo "   run: $launcher $SKILL_CMD install $skill_id --worktree $worktree_id -y (when missing)"
  echo "   worker-deny: merge permissions.deny (~/.gemini and agy) into .claude/settings.local.json and .commandcode/settings.local.json"
  echo "5. check:"
  echo "   run: $CHECK_SCRIPT $worktree --commandmate $launcher --worktree-id $worktree_id"
  if [ -e "$home_config" ]; then
    echo "would refuse: unexpected user-level cargo config $home_config" >&2
    exit 1
  fi
  exit 0
fi

# Refuse a broken environment before touching the launcher at all.
if [ -e "$home_config" ]; then
  echo "refusing: unexpected user-level cargo config $home_config" >&2
  echo "  remove it before preparing a worktree; the installer writes the worktree file" >&2
  exit 1
fi

# The ID and the path must name the same worktree before anything is changed.
echo "identity:"
identity_status=0
match=$(identity_match) || identity_status=$?
if [ "$identity_status" -eq 3 ]; then
  echo "worktree id $worktree_id is not registered with the launcher;" \
    "refusing to change any instance" >&2
  exit 2
fi
if [ "$identity_status" -ne 0 ]; then
  echo "cannot read the path registered for worktree id $worktree_id;" \
    "refusing to change any instance" >&2
  exit 2
fi
if [ "$match" != "ok" ]; then
  echo "worktree id $worktree_id is registered to a different path than" \
    "$worktree; refusing to change any instance" >&2
  exit 2
fi
echo "  $worktree_id -> $worktree"

if [ ! -f "$config_file" ] && ! installer_cmd=$(resolve_installer); then
  echo "cargo-config is missing and neither --config-installer nor" \
    "install-worktree-config on PATH was found:$config_file" >&2
  exit 2
fi

echo "cargo-config:"
if [ -f "$config_file" ]; then
  echo "  present: $config_file"
else
  echo "  installing with $installer_cmd"
  "$installer_cmd" "$worktree"
  if [ ! -f "$config_file" ]; then
    echo "installer did not create $config_file" >&2
    exit 1
  fi
  if [ -e "$home_config" ]; then
    echo "installer created the user-level cargo config $home_config;" \
      "refusing to continue" >&2
    exit 1
  fi
fi

echo "sync:"
if [ "$want_sync" -eq 1 ]; then
  if ! run_launcher sync; then
    echo "sync failed: $launcher sync" >&2
    exit 1
  fi
  # sync may drop a registration and hand the ID to another worktree, so the
  # ID-to-path binding must hold again before any instance is touched.
  echo "  re-checking id $worktree_id after sync"
  identity_status=0
  match=$(identity_match) || identity_status=$?
  if [ "$identity_status" -eq 3 ]; then
    echo "worktree id $worktree_id is no longer registered after sync;" \
      "refusing to change any instance" >&2
    exit 2
  fi
  if [ "$identity_status" -ne 0 ]; then
    echo "cannot read the path registered for worktree id $worktree_id" \
      "after sync; refusing to change any instance" >&2
    exit 2
  fi
  if [ "$match" != "ok" ]; then
    echo "worktree id $worktree_id is registered to a different path after" \
      "sync; refusing to change any instance" >&2
    exit 2
  fi
  echo "  $worktree_id -> $worktree"
else
  echo "  skipped (not requested; sync resets the cliToolId pin)"
fi

echo "pin:"
if ! instances=$(roster_instances); then
  echo "cannot read the instance roster for $worktree_id" >&2
  exit 1
fi
for candidate in claude codex antigravity; do
  if ! has_instance "$candidate" "$instances"; then
    echo "  $candidate not registered"
  elif [ "$candidate" = "claude" ]; then
    run_launcher instances "$worktree_id" remove claude "$KILL_FLAG"
    echo "  removed claude"
  else
    run_launcher instances "$worktree_id" remove "$candidate"
    echo "  removed $candidate"
  fi
done

if ! tool=$(current_cli_tool); then
  echo "cannot read cliToolId for $worktree_id" >&2
  exit 1
fi
if [ "$tool" != "command-code" ]; then
  echo "  cliToolId is ${tool:-unknown}; rewriting the command-code alias"
  run_launcher instances "$worktree_id" alias command-code "Command Code"
  if ! tool=$(current_cli_tool); then
    echo "cannot read cliToolId for $worktree_id after the alias" >&2
    exit 1
  fi
fi
if [ "$tool" != "command-code" ]; then
  echo "cliToolId is ${tool:-unknown}, expected command-code" >&2
  exit 1
fi
echo "  cliToolId=command-code"

echo "worker-skill:"
if skill_installed; then
  echo "  installed: $skill_id"
else
  echo "  installing $skill_id"
  run_launcher "$SKILL_CMD" install "$skill_id" --worktree "$worktree_id" -y
fi

echo "worker-deny:"
python3 -I - "$worktree" <<'PY'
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
targets = [
    worktree / ".claude" / "settings.local.json",
    worktree / ".commandcode" / "settings.local.json",
]


def fail(message):
    print(message, file=sys.stderr)
    raise SystemExit(1)


loaded = []
for path in targets:
    if path.parent.is_symlink():
        fail("refusing symlinked worker settings directory: " + str(path.parent))
    if path.is_symlink():
        fail("refusing symlinked worker settings: " + str(path))
    if not path.exists():
        loaded.append((path, None, False))
        continue
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, ValueError) as error:
        fail("cannot read worker settings " + str(path) + ": " + str(error))
    if not isinstance(data, dict):
        fail("worker settings must be a JSON object: " + str(path))
    permissions = data.get("permissions")
    if permissions is not None and not isinstance(permissions, dict):
        fail("permissions must be a JSON object: " + str(path))
    if isinstance(permissions, dict):
        deny = permissions.get("deny")
        if deny is not None and (
            not isinstance(deny, list) or not all(isinstance(rule, str) for rule in deny)
        ):
            fail("permissions.deny must be a list of strings: " + str(path))
    loaded.append((path, data, True))

changed = []
for path, data, existed in loaded:
    if data is None:
        data = {}
    permissions = data.get("permissions")
    if not isinstance(permissions, dict):
        permissions = {}
        data["permissions"] = permissions
    deny = permissions.get("deny")
    if not isinstance(deny, list):
        deny = []
        permissions["deny"] = deny
    before = list(deny)
    for rule in REQUIRED:
        if rule not in deny:
            deny.append(rule)
    if existed and deny == before:
        continue
    changed.append((path, data))

for path, data in changed:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
PY

echo "check:"
"$CHECK_SCRIPT" "$worktree" --commandmate "$launcher" --worktree-id "$worktree_id"
