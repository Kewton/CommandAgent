"""Black-box cases for scripts/prepare-issue-worktree.sh (Issue #1208).

Each case builds a throwaway Git worktree, points HOME at another throwaway
directory, and runs the script as a child. The ``--commandmate`` launcher and
the ``--config-installer`` are fake shell scripts that record their arguments,
so neither the real CommandMate nor the machine-wide installer is invoked.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "prepare-issue-worktree.sh"

INSTANCES_REMOVED = ("claude", "codex", "antigravity")


def run_git(worktree: Path, *args: str) -> None:
    subprocess.run(
        ["git", "-C", str(worktree), *args],
        check=True,
        capture_output=True,
        text=True,
    )


def make_worktree(
    base: Path,
    *,
    branch: str = "feature/issue-1208-case",
    name: str = "CommandAgent-issue-1208-case",
) -> Path:
    worktree = base / name
    worktree.mkdir()
    (worktree / ".gitignore").write_text(
        "/.cargo/config.toml\n/.claude/skills/cmate-*/\n", encoding="utf-8"
    )
    subprocess.run(["git", "init", "-q", "-b", branch, str(worktree)], check=True)
    run_git(worktree, "config", "user.email", "worker@example.invalid")
    run_git(worktree, "config", "user.name", "Worker")
    run_git(worktree, "add", "-A")
    run_git(worktree, "commit", "-q", "-m", "fixture")
    return worktree


NEEDED_TOOLS = (
    "bash",
    "sh",
    "git",
    "python3",
    "dirname",
    "basename",
    "mkdir",
    "cat",
    "env",
    "chmod",
)


def isolated_path(bin_dir: Path) -> str:
    """A PATH holding only the tools the suite needs, in a temp directory.

    ``prepare-issue-worktree.sh`` falls back to ``command -v
    install-worktree-config`` when ``--config-installer`` is absent. On a
    maintainer machine that executable lives under
    ``/Volumes/SSD_NX/tmp/heavy-lock``, so the host PATH is never reused: each
    needed tool is symlinked in, and nothing else (no ``heavy-lock`` directory,
    no installer, no ``.commandmate``) is reachable.
    """
    bin_dir.mkdir()
    for name in NEEDED_TOOLS:
        source = shutil.which(name)
        if source is not None:
            (bin_dir / name).symlink_to(source)
    return str(bin_dir)


@pytest.fixture
def env(tmp_path: Path) -> dict[str, str]:
    home = tmp_path / "home"
    home.mkdir()
    # Drop the host's CommandMate endpoint/db variables so a stray call cannot
    # reach the real server or ~/.commandmate state.
    environment = {
        key: value
        for key, value in os.environ.items()
        if not key.startswith(("CM_", "COMMANDMATE_"))
    }
    environment["HOME"] = str(home)
    environment.pop("CARGO_HOME", None)
    environment["PATH"] = isolated_path(tmp_path / "bin")
    return environment


def write_config(worktree: Path, base: Path) -> Path:
    target = base / "cargo-target" / worktree.name
    config = worktree / ".cargo/config.toml"
    config.parent.mkdir()
    config.write_text(f'[build]\ntarget-dir = "{target}"\n', encoding="utf-8")
    return config


def write_skill(worktree: Path) -> Path:
    skill = worktree / ".claude/skills/cmate-worker-development/SKILL.md"
    skill.parent.mkdir(parents=True)
    skill.write_text("# cmate-worker-development\n", encoding="utf-8")
    return skill


def installer(path: Path, log: Path, *, writes_home: bool = False) -> Path:
    """A fake ``install-worktree-config`` that records its worktree argument."""
    home_line = (
        'mkdir -p "$HOME/.cargo" && '
        'printf "%s\\n" "[build]" > "$HOME/.cargo/config.toml"'
        if writes_home
        else ":"
    )
    path.write_text(
        "#!/bin/sh\n"
        f'printf "%s\\n" "$1" >> "{log}"\n'
        f"{home_line}\n"
        'mkdir -p "$1/.cargo"\n'
        f'printf "%s\\n" "[build]" > "$1/.cargo/config.toml"\n'
        f'printf "target-dir = \\"{path.parent}/cargo-target/$(basename "$1")\\"" '
        '>> "$1/.cargo/config.toml"\n',
        encoding="utf-8",
    )
    path.chmod(0o755)
    return path


class FakeCommandmate:
    """A launcher stub with a mutable roster and cliToolId pin.

    Its behaviour mirrors the launcher surface the script reads:
    ``sync``, ``instances <id> list --json``, ``instances <id> remove``,
    ``instances <id> alias``, ``ls --json``, and ``skill status|install``.
    ``skill status`` exits 0 only while the skill is installed, and
    ``skill install`` writes the SKILL.md into the worktree like the real one.
    """

    def __init__(
        self,
        path: Path,
        state: Path,
        log: Path,
        *,
        instances: tuple[str, ...] = INSTANCES_REMOVED + ("command-code",),
        cli_tool: str = "claude",
        alias_fixes: bool = True,
        skill_installed: bool = True,
        sync_fails: bool = False,
        worktree: Path | None = None,
    ) -> None:
        self.path = path
        self.state = state
        self.log = log
        self.state.mkdir()
        self.write_state(
            {
                "instances": list(instances),
                "cliToolId": cli_tool,
                "alias_fixes": alias_fixes,
                "skillInstalled": skill_installed,
                "syncFails": sync_fails,
                "worktreePath": str(worktree) if worktree else "",
            }
        )
        path.write_text(
            "#!/usr/bin/env python3\n"
            "import json\n"
            "import sys\n"
            f"state_path = {str(self.state / 'state.json')!r}\n"
            f"log_path = {str(self.log)!r}\n"
            "state = json.load(open(state_path, encoding='utf-8'))\n"
            "argv = sys.argv[1:]\n"
            "with open(log_path, 'a', encoding='utf-8') as log:\n"
            "    log.write(' '.join(argv) + '\\n')\n"
            "def save():\n"
            "    json.dump(state, open(state_path, 'w', encoding='utf-8'))\n"
            "def ls():\n"
            "    print(json.dumps([{'id': 'other', 'cliToolId': 'claude'},\n"
            "        {'id': state['worktreeId'],\n"
            "         'cliToolId': state['cliToolId']}]))\n"
            "if argv[0] == 'sync':\n"
            "    if state['syncFails']:\n"
            "        sys.exit(1)\n"
            "    state['cliToolId'] = 'claude'\n"
            "    save()\n"
            "elif argv[0] == 'ls':\n"
            "    ls()\n"
            "elif argv[0] == 'instances':\n"
            "    action = argv[2]\n"
            "    if action == 'list':\n"
            "        state['worktreeId'] = argv[1]\n"
            "        save()\n"
            "        print(json.dumps([{'instanceId': name}\n"
            "                          for name in state['instances']]))\n"
            "    elif action == 'remove':\n"
            "        if argv[3] in state['instances']:\n"
            "            state['instances'].remove(argv[3])\n"
            "        save()\n"
            "    elif action == 'alias':\n"
            "        if state['alias_fixes']:\n"
            "            state['cliToolId'] = 'command-code'\n"
            "        save()\n"
            "    else:\n"
            "        sys.exit(2)\n"
            "elif argv[0] == 'skill':\n"
            "    state['worktreeId'] = argv[argv.index('--worktree') + 1]\n"
            "    if argv[1] == 'status':\n"
            "        sys.exit(0 if state['skillInstalled'] else 1)\n"
            "    if argv[1] == 'install':\n"
            "        if '--git' in argv:\n"
            "            sys.stderr.write('--git is forbidden\\n')\n"
            "            sys.exit(3)\n"
            "        root = state.get('worktreePath') or ''\n"
            "        if root:\n"
            "            import pathlib\n"
            "            skill = (pathlib.Path(root) / '.claude' / 'skills'\n"
            "                     / 'cmate-worker-development' / 'SKILL.md')\n"
            "            skill.parent.mkdir(parents=True, exist_ok=True)\n"
            "            skill.write_text('# cmate-worker-development\\n',\n"
            "                             encoding='utf-8')\n"
            "        state['skillInstalled'] = True\n"
            "        save()\n"
            "    else:\n"
            "        sys.exit(2)\n"
            "else:\n"
            "    sys.exit(2)\n",
            encoding="utf-8",
        )
        path.chmod(0o755)

    def write_state(self, state: dict) -> None:
        (self.state / "state.json").write_text(
            json.dumps(state), encoding="utf-8"
        )

    def read_state(self) -> dict:
        return json.loads((self.state / "state.json").read_text(encoding="utf-8"))

    def calls(self) -> list[str]:
        if not self.log.exists():
            return []
        return self.log.read_text(encoding="utf-8").splitlines()


def prepare(
    worktree: Path,
    env: dict[str, str],
    launcher: Path,
    *extra: str,
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [
            "bash",
            str(SCRIPT),
            str(worktree),
            "--worktree-id",
            "wt-1",
            "--commandmate",
            str(launcher),
            *extra,
        ],
        capture_output=True,
        text=True,
        env=env,
    )


def test_dry_run_prints_the_ordered_plan_without_mutating(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path)
    fake = FakeCommandmate(
        tmp_path / "fake-commandmate", tmp_path / "state", tmp_path / "calls"
    )
    fake_log = tmp_path / "installer.log"
    config_installer = installer(tmp_path / "install-worktree-config", fake_log)

    result = prepare(
        worktree,
        env,
        fake.path,
        "--config-installer",
        str(config_installer),
        "--sync",
        "--dry-run",
    )

    assert result.returncode == 0, result.stderr
    lines = result.stdout.splitlines()
    headings = [
        line.split(". ", 1)[1].rstrip(":")
        for line in lines
        if line[:1].isdigit() and ". " in line and line.endswith(":")
    ]
    assert headings == ["cargo-config", "sync", "pin", "worker-skill", "check"]
    # Nothing ran and nothing was written.
    assert fake.calls() == []
    assert not fake_log.exists()
    assert not (worktree / ".cargo/config.toml").exists()
    assert not (tmp_path / "home/.cargo/config.toml").exists()
    assert fake.read_state()["instances"] == list(INSTANCES_REMOVED) + ["command-code"]


def test_refuses_the_primary_develop_worktree(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path, branch="develop")
    fake = FakeCommandmate(
        tmp_path / "fake-commandmate", tmp_path / "state", tmp_path / "calls"
    )

    result = prepare(worktree, env, fake.path)

    assert result.returncode != 0
    assert "refusing the primary base worktree" in result.stderr
    assert fake.calls() == []


def test_refuses_the_commandagent_develop_directory(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(
        tmp_path, branch="some-branch", name="commandagent-develop"
    )
    fake = FakeCommandmate(
        tmp_path / "fake-commandmate", tmp_path / "state", tmp_path / "calls"
    )

    result = prepare(worktree, env, fake.path)

    assert result.returncode != 0
    assert "refusing the primary base worktree" in result.stderr
    assert fake.calls() == []


def test_fresh_worktree_is_prepared_in_order(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path)
    installer_log = tmp_path / "installer.log"
    config_installer = installer(tmp_path / "install-worktree-config", installer_log)
    fake = FakeCommandmate(
        tmp_path / "fake-commandmate",
        tmp_path / "state",
        tmp_path / "calls",
        skill_installed=False,
        worktree=worktree,
    )

    result = prepare(
        worktree, env, fake.path, "--config-installer", str(config_installer)
    )

    assert result.returncode == 0, result.stderr
    assert installer_log.read_text(encoding="utf-8").splitlines() == [str(worktree)]
    assert (worktree / ".cargo/config.toml").is_file()
    state = fake.read_state()
    assert state["cliToolId"] == "command-code"
    assert "claude" not in state["instances"]
    assert "codex" not in state["instances"]
    assert "antigravity" not in state["instances"]
    assert state["skillInstalled"] is True

    calls = fake.calls()
    positions = [
        calls.index("instances wt-1 list --json"),
        calls.index("instances wt-1 remove claude --kill"),
        calls.index("instances wt-1 remove codex"),
        calls.index("instances wt-1 remove antigravity"),
        calls.index("ls --json"),
        calls.index("skill install cmate-worker-development --worktree wt-1 -y"),
    ]
    assert positions == sorted(positions)
    assert calls[-2] == "skill install cmate-worker-development --worktree wt-1 -y"
    assert calls[-1] == "skill status cmate-worker-development --worktree wt-1"


def test_sync_runs_only_when_requested_and_still_pins(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path)
    write_config(worktree, tmp_path)
    write_skill(worktree)
    fake = FakeCommandmate(
        tmp_path / "fake-commandmate", tmp_path / "state", tmp_path / "calls"
    )

    skipped = prepare(worktree, env, fake.path)
    assert skipped.returncode == 0, skipped.stderr
    assert "sync" not in fake.calls()
    before = len(fake.calls())

    fake.write_state(
        {
            "instances": ["claude", "codex", "antigravity", "command-code"],
            "cliToolId": "claude",
            "alias_fixes": True,
            "skillInstalled": True,
            "syncFails": False,
            "worktreePath": str(worktree),
        }
    )
    synced = prepare(worktree, env, fake.path, "--sync")
    assert synced.returncode == 0, synced.stderr
    calls = fake.calls()[before:]
    assert calls[0] == "sync"
    assert calls.index("sync") < calls.index("instances wt-1 remove claude --kill")
    assert fake.read_state()["cliToolId"] == "command-code"


def test_second_run_on_a_prepared_worktree_changes_nothing(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path)
    write_config(worktree, tmp_path)
    write_skill(worktree)
    fake = FakeCommandmate(
        tmp_path / "fake-commandmate",
        tmp_path / "state",
        tmp_path / "calls",
        instances=("command-code",),
        cli_tool="command-code",
    )

    result = prepare(worktree, env, fake.path)

    assert result.returncode == 0, result.stderr
    assert fake.calls() == [
        "instances wt-1 list --json",
        "ls --json",
        "skill status cmate-worker-development --worktree wt-1",
        "skill status cmate-worker-development --worktree wt-1",
    ]


def test_alias_rewrite_switches_a_stuck_pin(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path)
    write_config(worktree, tmp_path)
    write_skill(worktree)
    fake = FakeCommandmate(
        tmp_path / "fake-commandmate",
        tmp_path / "state",
        tmp_path / "calls",
        instances=("command-code",),
        cli_tool="claude",
        alias_fixes=True,
    )

    result = prepare(worktree, env, fake.path)

    assert result.returncode == 0, result.stderr
    assert "instances wt-1 alias command-code Command Code" in fake.calls()
    assert fake.read_state()["cliToolId"] == "command-code"


def test_alias_that_does_not_switch_the_pin_fails(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path)
    write_config(worktree, tmp_path)
    write_skill(worktree)
    fake = FakeCommandmate(
        tmp_path / "fake-commandmate",
        tmp_path / "state",
        tmp_path / "calls",
        instances=("command-code",),
        cli_tool="claude",
        alias_fixes=False,
    )

    result = prepare(worktree, env, fake.path)

    assert result.returncode != 0
    assert "expected command-code" in result.stderr
    assert "skill install" not in " ".join(fake.calls())


def test_existing_home_cargo_config_fails_before_any_call(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path)
    home_config = Path(env["HOME"]) / ".cargo" / "config.toml"
    home_config.parent.mkdir()
    home_config.write_text('[build]\ntarget-dir = "/tmp/elsewhere"\n', encoding="utf-8")
    write_config(worktree, tmp_path)
    fake = FakeCommandmate(
        tmp_path / "fake-commandmate", tmp_path / "state", tmp_path / "calls"
    )

    result = prepare(worktree, env, fake.path)

    assert result.returncode != 0
    assert "unexpected user-level cargo config" in result.stderr
    assert fake.calls() == []


def test_installer_that_writes_the_home_config_is_rejected(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path)
    installer_log = tmp_path / "installer.log"
    config_installer = installer(
        tmp_path / "install-worktree-config", installer_log, writes_home=True
    )
    fake = FakeCommandmate(
        tmp_path / "fake-commandmate", tmp_path / "state", tmp_path / "calls"
    )

    result = prepare(
        worktree, env, fake.path, "--config-installer", str(config_installer)
    )

    assert result.returncode != 0
    assert "user-level cargo config" in result.stderr
    assert fake.calls() == []


def test_missing_cargo_config_without_installer_is_a_usage_error(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path)
    fake = FakeCommandmate(
        tmp_path / "fake-commandmate", tmp_path / "state", tmp_path / "calls"
    )

    result = prepare(worktree, env, fake.path)

    assert result.returncode == 2
    assert "install-worktree-config" in result.stderr
    assert fake.calls() == []


def test_cargo_config_installer_on_path_is_used(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path)
    write_skill(worktree)
    installer_log = tmp_path / "installer.log"
    # A separate directory in front of the isolated PATH, holding only the fake
    # installer; the real one is never reachable.
    bin_dir = tmp_path / "installer-bin"
    bin_dir.mkdir()
    installer(bin_dir / "install-worktree-config", installer_log)
    fake = FakeCommandmate(
        tmp_path / "fake-commandmate", tmp_path / "state", tmp_path / "calls"
    )
    with_path = dict(env)
    with_path["PATH"] = str(bin_dir) + os.pathsep + env["PATH"]

    result = prepare(worktree, with_path, fake.path)

    assert result.returncode == 0, result.stderr
    assert installer_log.read_text(encoding="utf-8").splitlines() == [str(worktree)]
    assert (worktree / ".cargo/config.toml").is_file()


def test_check_failure_propagates_the_non_zero_status(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path)
    write_config(worktree, tmp_path)
    write_skill(worktree)
    (worktree / "uncommitted.txt").write_text("dirty\n", encoding="utf-8")
    fake = FakeCommandmate(
        tmp_path / "fake-commandmate",
        tmp_path / "state",
        tmp_path / "calls",
        instances=("command-code",),
        cli_tool="command-code",
        skill_installed=True,
    )

    result = prepare(worktree, env, fake.path)

    assert result.returncode != 0
    assert "clean" in result.stdout.split()


def test_sync_failure_stops_before_the_pin(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path)
    write_config(worktree, tmp_path)
    fake = FakeCommandmate(
        tmp_path / "fake-commandmate",
        tmp_path / "state",
        tmp_path / "calls",
        sync_fails=True,
    )

    result = prepare(worktree, env, fake.path, "--sync")

    assert result.returncode != 0
    assert "sync failed" in result.stderr
    assert "instances wt-1 list --json" not in fake.calls()
