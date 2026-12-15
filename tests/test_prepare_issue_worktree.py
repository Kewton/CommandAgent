"""Black-box cases for scripts/prepare-issue-worktree.sh (Issue #1208).

Each case builds a throwaway Git worktree, points HOME at another throwaway
directory, and runs the script as a child. The ``--commandmate`` launcher and
the ``--config-installer`` are fake scripts that record their arguments, so
neither the real CommandMate nor the machine-wide installer is invoked. Git runs
under the same temporary HOME with global and system config disabled and
signing switched off, so the fixture never reads or writes the user's Git
configuration.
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
CHECK_SCRIPT = ROOT / "scripts" / "check-issue-worktree.sh"

INSTANCES_REMOVED = ("claude", "codex", "antigravity")
DEFAULT_INSTANCES = [*INSTANCES_REMOVED, "command-code"]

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
    bin_dir.mkdir(exist_ok=True)
    for name in NEEDED_TOOLS:
        target = bin_dir / name
        if target.exists():
            continue
        source = shutil.which(name)
        if source is not None:
            target.symlink_to(source)
    return str(bin_dir)


def git_env(home: Path, bin_dir: Path) -> dict[str, str]:
    """A Git environment with no reach to the user's global or system config."""
    environment = {
        key: value
        for key, value in os.environ.items()
        if not key.startswith(("GIT_", "CM_", "COMMANDMATE_"))
    }
    environment["HOME"] = str(home)
    environment["GIT_CONFIG_GLOBAL"] = os.devnull
    environment["GIT_CONFIG_SYSTEM"] = os.devnull
    environment["GIT_CONFIG_NOSYSTEM"] = "1"
    environment["GIT_TERMINAL_PROMPT"] = "0"
    environment["PATH"] = isolated_path(bin_dir)
    return environment


def run_git(worktree: Path, environment: dict[str, str], *args: str) -> None:
    subprocess.run(
        ["git", "-C", str(worktree), *args],
        check=True,
        capture_output=True,
        text=True,
        env=environment,
    )


def make_worktree(
    base: Path,
    *,
    home: Path,
    bin_dir: Path,
    branch: str = "feature/issue-1208-case",
    name: str = "CommandAgent-issue-1208-case",
    worker_deny: bool = True,
) -> Path:
    worktree = base / name
    worktree.mkdir()
    (worktree / ".gitignore").write_text(
        "/.cargo/config.toml\n"
        "/.claude/skills/cmate-*/\n"
        "/.claude/settings.local.json\n"
        "/.commandcode/\n",
        encoding="utf-8",
    )
    if worker_deny:
        write_default_worker_deny(worktree)
    environment = git_env(home, bin_dir)
    subprocess.run(
        ["git", "init", "-q", "-b", branch, str(worktree)],
        check=True,
        capture_output=True,
        text=True,
        env=environment,
    )
    run_git(worktree, environment, "config", "user.email", "worker@example.invalid")
    run_git(worktree, environment, "config", "user.name", "Worker")
    # Do not depend on the caller's signing configuration.
    run_git(worktree, environment, "config", "commit.gpgsign", "false")
    run_git(worktree, environment, "add", "-A")
    run_git(worktree, environment, "commit", "-q", "-m", "fixture")
    return worktree


@pytest.fixture
def env(tmp_path: Path) -> dict[str, str]:
    home = tmp_path / "home"
    home.mkdir()
    # Drop the host's CommandMate endpoint/db variables so a stray call cannot
    # reach the real server or ~/.commandmate state, and its Git variables and
    # config so a script or fixture started here sees an isolated Git too.
    environment = {
        key: value
        for key, value in os.environ.items()
        if not key.startswith(("CM_", "COMMANDMATE_", "GIT_"))
    }
    environment["HOME"] = str(home)
    environment.pop("CARGO_HOME", None)
    environment["GIT_CONFIG_GLOBAL"] = os.devnull
    environment["GIT_CONFIG_SYSTEM"] = os.devnull
    environment["GIT_CONFIG_NOSYSTEM"] = "1"
    environment["GIT_TERMINAL_PROMPT"] = "0"
    environment["PATH"] = isolated_path(tmp_path / "bin")
    return environment


@pytest.fixture
def worktree(tmp_path: Path, env: dict[str, str]) -> Path:
    return make_worktree(tmp_path, home=Path(env["HOME"]), bin_dir=tmp_path / "bin")


def another_worktree(tmp_path: Path, env: dict[str, str], name: str) -> Path:
    return make_worktree(
        tmp_path,
        home=Path(env["HOME"]),
        bin_dir=tmp_path / "bin",
        name=name,
    )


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
    """A launcher stub whose registry maps worktree IDs to real paths.

    ``ls --json`` answers from the registry, so the script's identity check sees
    the path each ID is registered at and can reject a swapped ID or a worktree
    whose path is not the one the ID names. Every other action also looks the ID
    up: an unregistered ID is refused rather than accepted on the spot, so a
    test can assert that no ``instances ... remove`` call was ever sent.

    Modelled surface: ``sync``, ``ls --json``, ``instances <id> list|remove|
    alias``, and ``skill status|install``.
    """

    def __init__(
        self,
        path: Path,
        state_dir: Path,
        log: Path,
        *,
        worktrees: dict[str, Path],
        instances: dict[str, list[str]] | None = None,
        cli_tool: str = "claude",
        alias_fixes: bool = True,
        skill_installed: bool = True,
        sync_fails: bool = False,
        sync_reassigns: dict[str, str | None] | None = None,
    ) -> None:
        self.path = path
        self.state_dir = state_dir
        self.log = log
        self.state_dir.mkdir()
        if instances is None:
            instances = {worktree_id: list(DEFAULT_INSTANCES) for worktree_id in worktrees}
        self.write_state(
            {
                "worktrees": {
                    worktree_id: {"path": str(directory), "cliToolId": cli_tool}
                    for worktree_id, directory in worktrees.items()
                },
                "instances": {key: list(value) for key, value in instances.items()},
                "aliasFixes": alias_fixes,
                "skillInstalled": skill_installed,
                "syncFails": sync_fails,
                # ID -> new path (a string) to re-point on sync, or None to drop
                # the registration. Models CommandMate handing a dropped ID to
                # another worktree, or removing it outright.
                "syncReassigns": sync_reassigns or {},
            }
        )
        path.write_text(
            "#!/usr/bin/env python3\n"
            "import json\n"
            "import sys\n"
            f"state_path = {str(self.state_dir / 'state.json')!r}\n"
            f"log_path = {str(self.log)!r}\n"
            "state = json.load(open(state_path, encoding='utf-8'))\n"
            "argv = sys.argv[1:]\n"
            "with open(log_path, 'a', encoding='utf-8') as log:\n"
            "    log.write(' '.join(argv) + '\\n')\n"
            "def save():\n"
            "    json.dump(state, open(state_path, 'w', encoding='utf-8'))\n"
            "def rows():\n"
            "    return [{'id': key, 'path': value['path'],\n"
            "             'cliToolId': value['cliToolId']}\n"
            "            for key, value in state['worktrees'].items()]\n"
            "def known(worktree_id):\n"
            "    return worktree_id in state['worktrees']\n"
            "if argv[0] == 'sync':\n"
            "    if state['syncFails']:\n"
            "        sys.exit(1)\n"
            "    for worktree_id, value in state['worktrees'].items():\n"
            "        value['cliToolId'] = 'claude'\n"
            "    for worktree_id, new_path in state['syncReassigns'].items():\n"
            "        if new_path is None:\n"
            "            state['worktrees'].pop(worktree_id, None)\n"
            "            state['instances'].pop(worktree_id, None)\n"
            "        else:\n"
            "            state['worktrees'][worktree_id]['path'] = new_path\n"
            "    save()\n"
            "elif argv[0] == 'ls':\n"
            "    print(json.dumps(rows()))\n"
            "elif argv[0] == 'instances':\n"
            "    worktree_id = argv[1]\n"
            "    if not known(worktree_id):\n"
            "        sys.stderr.write('unknown worktree ' + worktree_id + '\\n')\n"
            "        sys.exit(3)\n"
            "    action = argv[2]\n"
            "    if action == 'list':\n"
            "        names = state['instances'].get(worktree_id, [])\n"
            "        print(json.dumps([{'instanceId': name} for name in names]))\n"
            "    elif action == 'remove':\n"
            "        names = state['instances'].get(worktree_id, [])\n"
            "        if argv[3] in names:\n"
            "            names.remove(argv[3])\n"
            "        save()\n"
            "    elif action == 'alias':\n"
            "        if state['aliasFixes']:\n"
            "            state['worktrees'][worktree_id]['cliToolId'] = 'command-code'\n"
            "        save()\n"
            "    else:\n"
            "        sys.exit(2)\n"
            "elif argv[0] == 'skill':\n"
            "    worktree_id = argv[argv.index('--worktree') + 1]\n"
            "    if not known(worktree_id):\n"
            "        sys.stderr.write('unknown worktree ' + worktree_id + '\\n')\n"
            "        sys.exit(3)\n"
            "    if argv[1] == 'status':\n"
            "        sys.exit(0 if state['skillInstalled'] else 1)\n"
            "    if argv[1] == 'install':\n"
            "        if '--git' in argv:\n"
            "            sys.stderr.write('--git is forbidden\\n')\n"
            "            sys.exit(3)\n"
            "        import pathlib\n"
            "        root = pathlib.Path(state['worktrees'][worktree_id]['path'])\n"
            "        skill = (root / '.claude' / 'skills'\n"
            "                 / 'cmate-worker-development' / 'SKILL.md')\n"
            "        skill.parent.mkdir(parents=True, exist_ok=True)\n"
            "        skill.write_text('# cmate-worker-development\\n',\n"
            "                         encoding='utf-8')\n"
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
        (self.state_dir / "state.json").write_text(
            json.dumps(state), encoding="utf-8"
        )

    def read_state(self) -> dict:
        return json.loads((self.state_dir / "state.json").read_text(encoding="utf-8"))

    def set_worktree(
        self,
        worktree_id: str,
        directory: Path,
        *,
        instances: list[str],
        cli_tool: str,
    ) -> None:
        state = self.read_state()
        state["worktrees"][worktree_id] = {
            "path": str(directory),
            "cliToolId": cli_tool,
        }
        state["instances"][worktree_id] = list(instances)
        self.write_state(state)

    def calls(self) -> list[str]:
        if not self.log.exists():
            return []
        return self.log.read_text(encoding="utf-8").splitlines()

    def instance_mutations(self) -> list[str]:
        return [call for call in self.calls() if call.startswith("instances wt-1")]


def prepare(
    worktree: Path,
    env: dict[str, str],
    launcher: str | Path,
    *extra: str,
    worktree_id: str = "wt-1",
    cwd: Path | None = None,
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [
            "bash",
            str(SCRIPT),
            str(worktree),
            "--worktree-id",
            worktree_id,
            "--commandmate",
            str(launcher),
            *extra,
        ],
        capture_output=True,
        text=True,
        env=env,
        cwd=cwd,
    )


def check(
    worktree: Path,
    env: dict[str, str],
    launcher: str | None,
    *,
    worktree_id: str = "wt-1",
    cwd: Path | None = None,
) -> subprocess.CompletedProcess[str]:
    """Run check-issue-worktree.sh directly, with an optional launcher."""
    argv = ["bash", str(CHECK_SCRIPT), str(worktree)]
    if launcher is not None:
        argv += ["--commandmate", launcher, "--worktree-id", worktree_id]
    return subprocess.run(
        argv, capture_output=True, text=True, env=env, cwd=cwd
    )


def spaced_launcher_dir(tmp_path: Path) -> Path:
    """A directory whose name contains spaces, for a launcher path with spaces."""
    directory = tmp_path / "bin with spaces"
    directory.mkdir()
    return directory


def fake_for(tmp_path: Path, worktree: Path, **overrides: object) -> FakeCommandmate:
    """A fake launcher registering ``wt-1`` at ``worktree``."""
    return FakeCommandmate(
        tmp_path / "fake-commandmate",
        tmp_path / "state",
        tmp_path / "calls",
        worktrees={"wt-1": worktree},
        **overrides,
    )


def assert_no_instance_work(fake: FakeCommandmate) -> None:
    """No removal, alias or skill install reached the launcher."""
    joined = " ".join(fake.calls())
    assert " remove " not in joined
    assert " alias " not in joined
    assert " install " not in joined


def test_dry_run_prints_the_ordered_plan_without_mutating(
    tmp_path: Path, env: dict[str, str], worktree: Path
) -> None:
    fake = fake_for(tmp_path, worktree)
    installer_log = tmp_path / "installer.log"
    config_installer = installer(tmp_path / "install-worktree-config", installer_log)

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
    headings = [
        line.split(". ", 1)[1].rstrip(":")
        for line in result.stdout.splitlines()
        if line[:1].isdigit() and ". " in line and line.endswith(":")
    ]
    assert headings == [
        "identity",
        "cargo-config",
        "sync",
        "pin",
        "worker-skill",
        "check",
    ]
    # Nothing ran and nothing was written.
    assert fake.calls() == []
    assert not installer_log.exists()
    assert not (worktree / ".cargo/config.toml").exists()
    assert not (tmp_path / "home/.cargo/config.toml").exists()
    assert fake.read_state()["instances"]["wt-1"] == DEFAULT_INSTANCES


def test_refuses_the_primary_develop_worktree(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(
        tmp_path, home=Path(env["HOME"]), bin_dir=tmp_path / "bin", branch="develop"
    )
    fake = fake_for(tmp_path, worktree)

    result = prepare(worktree, env, fake.path)

    assert result.returncode != 0
    assert "refusing the primary base worktree" in result.stderr
    assert fake.calls() == []


def test_refuses_the_commandagent_develop_directory(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(
        tmp_path,
        home=Path(env["HOME"]),
        bin_dir=tmp_path / "bin",
        branch="some-branch",
        name="commandagent-develop",
    )
    fake = fake_for(tmp_path, worktree)

    result = prepare(worktree, env, fake.path)

    assert result.returncode != 0
    assert "refusing the primary base worktree" in result.stderr
    assert fake.calls() == []


def test_refuses_the_base_worktree_id(
    tmp_path: Path, env: dict[str, str], worktree: Path
) -> None:
    fake = FakeCommandmate(
        tmp_path / "fake-commandmate",
        tmp_path / "state",
        tmp_path / "calls",
        worktrees={"commandagent-develop": worktree},
    )

    result = prepare(worktree, env, fake.path, worktree_id="commandagent-develop")

    assert result.returncode != 0
    assert "refusing the primary base worktree" in result.stderr
    # The base ID is refused before the launcher is even asked.
    assert fake.calls() == []


def test_refuses_an_id_registered_to_another_path(
    tmp_path: Path, env: dict[str, str], worktree: Path
) -> None:
    write_config(worktree, tmp_path)
    write_skill(worktree)
    other = another_worktree(tmp_path, env, "CommandAgent-issue-1208-other")
    # wt-1 is registered at a different worktree than the one passed here.
    fake = FakeCommandmate(
        tmp_path / "fake-commandmate",
        tmp_path / "state",
        tmp_path / "calls",
        worktrees={"wt-1": other},
    )

    result = prepare(worktree, env, fake.path)

    assert result.returncode != 0
    assert "different path" in result.stderr
    assert_no_instance_work(fake)


def test_refuses_an_unregistered_id(
    tmp_path: Path, env: dict[str, str], worktree: Path
) -> None:
    write_config(worktree, tmp_path)
    write_skill(worktree)
    fake = FakeCommandmate(
        tmp_path / "fake-commandmate",
        tmp_path / "state",
        tmp_path / "calls",
        worktrees={"other": worktree},
    )

    result = prepare(worktree, env, fake.path)

    assert result.returncode != 0
    assert "not registered" in result.stderr
    assert_no_instance_work(fake)


def test_fresh_worktree_is_prepared_in_order(
    tmp_path: Path, env: dict[str, str], worktree: Path
) -> None:
    installer_log = tmp_path / "installer.log"
    config_installer = installer(tmp_path / "install-worktree-config", installer_log)
    fake = fake_for(tmp_path, worktree, skill_installed=False)

    result = prepare(
        worktree, env, fake.path, "--config-installer", str(config_installer)
    )

    assert result.returncode == 0, result.stderr
    assert installer_log.read_text(encoding="utf-8").splitlines() == [str(worktree)]
    assert (worktree / ".cargo/config.toml").is_file()
    state = fake.read_state()
    assert state["worktrees"]["wt-1"]["cliToolId"] == "command-code"
    assert state["instances"]["wt-1"] == ["command-code"]
    assert state["skillInstalled"] is True

    calls = fake.calls()
    ordered = [
        "instances wt-1 list --json",
        "instances wt-1 remove claude --kill",
        "instances wt-1 remove codex",
        "instances wt-1 remove antigravity",
        "instances wt-1 alias command-code Command Code",
        "skill install cmate-worker-development --worktree wt-1 -y",
    ]
    positions = [calls.index(call) for call in ordered]
    assert positions == sorted(positions)
    # The identity check ran first, and sync never ran.
    assert calls.index("ls --json") < calls.index("instances wt-1 list --json")
    assert "sync" not in calls
    assert not any("--git" in call for call in calls)


def test_sync_runs_only_when_requested_and_still_pins(
    tmp_path: Path, env: dict[str, str], worktree: Path
) -> None:
    write_config(worktree, tmp_path)
    write_skill(worktree)
    fake = fake_for(tmp_path, worktree)

    skipped = prepare(worktree, env, fake.path)
    assert skipped.returncode == 0, skipped.stderr
    assert "sync" not in fake.calls()
    before = len(fake.calls())

    fake.set_worktree(
        "wt-1",
        worktree,
        instances=list(DEFAULT_INSTANCES),
        cli_tool="claude",
    )
    synced = prepare(worktree, env, fake.path, "--sync")
    assert synced.returncode == 0, synced.stderr
    calls = fake.calls()[before:]
    # The identity check's own `ls --json` comes first; sync then runs before
    # any instance is removed.
    assert calls[0] == "ls --json"
    assert calls.index("sync") < calls.index("instances wt-1 remove claude --kill")
    assert fake.read_state()["worktrees"]["wt-1"]["cliToolId"] == "command-code"


def test_second_run_on_a_prepared_worktree_changes_nothing(
    tmp_path: Path, env: dict[str, str], worktree: Path
) -> None:
    write_config(worktree, tmp_path)
    write_skill(worktree)
    fake = fake_for(
        tmp_path,
        worktree,
        instances={"wt-1": ["command-code"]},
        cli_tool="command-code",
    )

    result = prepare(worktree, env, fake.path)

    assert result.returncode == 0, result.stderr
    joined = " ".join(fake.calls())
    assert " remove " not in joined
    assert " alias " not in joined
    assert " install " not in joined
    assert "sync" not in fake.calls()


def test_alias_rewrite_switches_a_stuck_pin(
    tmp_path: Path, env: dict[str, str], worktree: Path
) -> None:
    write_config(worktree, tmp_path)
    write_skill(worktree)
    fake = fake_for(
        tmp_path,
        worktree,
        instances={"wt-1": ["command-code"]},
        cli_tool="claude",
        alias_fixes=True,
    )

    result = prepare(worktree, env, fake.path)

    assert result.returncode == 0, result.stderr
    assert "instances wt-1 alias command-code Command Code" in fake.calls()
    assert fake.read_state()["worktrees"]["wt-1"]["cliToolId"] == "command-code"


def test_alias_that_does_not_switch_the_pin_fails(
    tmp_path: Path, env: dict[str, str], worktree: Path
) -> None:
    write_config(worktree, tmp_path)
    write_skill(worktree)
    fake = fake_for(
        tmp_path,
        worktree,
        instances={"wt-1": ["command-code"]},
        cli_tool="claude",
        alias_fixes=False,
    )

    result = prepare(worktree, env, fake.path)

    assert result.returncode != 0
    assert "expected command-code" in result.stderr
    assert " install " not in " ".join(fake.calls())


def test_existing_home_cargo_config_fails_before_any_call(
    tmp_path: Path, env: dict[str, str], worktree: Path
) -> None:
    home_config = Path(env["HOME"]) / ".cargo" / "config.toml"
    home_config.parent.mkdir()
    home_config.write_text('[build]\ntarget-dir = "/tmp/elsewhere"\n', encoding="utf-8")
    write_config(worktree, tmp_path)
    fake = fake_for(tmp_path, worktree)

    result = prepare(worktree, env, fake.path)

    assert result.returncode != 0
    assert "unexpected user-level cargo config" in result.stderr
    assert fake.calls() == []


def test_installer_that_writes_the_home_config_is_rejected(
    tmp_path: Path, env: dict[str, str], worktree: Path
) -> None:
    installer_log = tmp_path / "installer.log"
    config_installer = installer(
        tmp_path / "install-worktree-config", installer_log, writes_home=True
    )
    fake = fake_for(tmp_path, worktree)

    result = prepare(
        worktree, env, fake.path, "--config-installer", str(config_installer)
    )

    assert result.returncode != 0
    assert "user-level cargo config" in result.stderr
    assert_no_instance_work(fake)


def test_missing_cargo_config_without_installer_is_a_usage_error(
    tmp_path: Path, env: dict[str, str], worktree: Path
) -> None:
    fake = fake_for(tmp_path, worktree)

    result = prepare(worktree, env, fake.path)

    assert result.returncode == 2
    assert "install-worktree-config" in result.stderr
    # Only the identity read happened; no change was sent.
    assert fake.calls() == ["ls --json"]


def test_cargo_config_installer_on_path_is_used(
    tmp_path: Path, env: dict[str, str], worktree: Path
) -> None:
    write_skill(worktree)
    installer_log = tmp_path / "installer.log"
    # A separate directory in front of the isolated PATH, holding only the fake
    # installer; the real one is never reachable.
    bin_dir = tmp_path / "installer-bin"
    bin_dir.mkdir()
    installer(bin_dir / "install-worktree-config", installer_log)
    fake = fake_for(tmp_path, worktree)
    with_path = dict(env)
    with_path["PATH"] = str(bin_dir) + os.pathsep + env["PATH"]

    result = prepare(worktree, with_path, fake.path)

    assert result.returncode == 0, result.stderr
    assert installer_log.read_text(encoding="utf-8").splitlines() == [str(worktree)]
    assert (worktree / ".cargo/config.toml").is_file()


def _spaced_launcher(tmp_path: Path, worktree: Path) -> FakeCommandmate:
    """A fake launcher at an executable path whose directory contains spaces."""
    return FakeCommandmate(
        spaced_launcher_dir(tmp_path) / "fake commandmate",
        tmp_path / "state",
        tmp_path / "calls",
        worktrees={"wt-1": worktree},
    )


def _command_with_args(tmp_path: Path, fake: FakeCommandmate) -> str:
    """A `command <args>` line that splits to reach the fake python launcher.

    The contract's example is `node <checkout>/bin/commandmate.js`; `sh
    <wrapper>` is the same "command and arguments" shape. A small shell wrapper
    execs the fake so the split form exercises the script's split path.
    """
    wrapper = tmp_path / "launcher-wrapper.sh"
    wrapper.write_text(
        '#!/bin/sh\nexec "' + str(fake.path) + '" "$@"\n', encoding="utf-8"
    )
    wrapper.chmod(0o755)
    return f"sh {wrapper}"


def test_prepare_spaced_launcher_path_runs_roster_through_check(
    tmp_path: Path, env: dict[str, str], worktree: Path
) -> None:
    write_config(worktree, tmp_path)
    write_skill(worktree)
    fake = _spaced_launcher(tmp_path, worktree)

    result = prepare(worktree, env, str(fake.path))

    assert result.returncode == 0, result.stderr
    calls = fake.calls()
    # The spaced path was used whole for the roster read, the removals, and the
    # final check's own `skill status`.
    assert "instances wt-1 list --json" in calls
    assert "instances wt-1 remove claude --kill" in calls
    assert "instances wt-1 remove codex" in calls
    assert "instances wt-1 remove antigravity" in calls
    assert "skill status cmate-worker-development --worktree wt-1" in calls
    # The run pinned to command-code and the final check passed.
    assert "cliToolId=command-code" in result.stdout
    assert "worker-skill" not in result.stdout.split()
    assert "cargo-config" not in result.stdout.split()


def test_prepare_command_with_args_launcher_still_splits(
    tmp_path: Path, env: dict[str, str], worktree: Path
) -> None:
    write_config(worktree, tmp_path)
    write_skill(worktree)
    fake = fake_for(tmp_path, worktree)

    result = prepare(worktree, env, _command_with_args(tmp_path, fake))

    assert result.returncode == 0, result.stderr
    assert "instances wt-1 list --json" in fake.calls()
    assert "skill status cmate-worker-development --worktree wt-1" in fake.calls()


def test_check_spaced_launcher_path_is_one_argument(
    tmp_path: Path, env: dict[str, str], worktree: Path
) -> None:
    write_config(worktree, tmp_path)
    write_skill(worktree)
    fake = _spaced_launcher(tmp_path, worktree)

    result = check(worktree, env, str(fake.path))

    assert result.returncode == 0, result.stderr
    assert "skill status cmate-worker-development --worktree wt-1" in fake.calls()


def test_check_command_with_args_launcher_still_splits(
    tmp_path: Path, env: dict[str, str], worktree: Path
) -> None:
    write_config(worktree, tmp_path)
    write_skill(worktree)
    fake = fake_for(tmp_path, worktree)

    result = check(worktree, env, _command_with_args(tmp_path, fake))

    assert result.returncode == 0, result.stderr
    assert "skill status cmate-worker-development --worktree wt-1" in fake.calls()


def test_sync_that_reassigns_the_id_stops_before_removal(
    tmp_path: Path, env: dict[str, str], worktree: Path
) -> None:
    write_config(worktree, tmp_path)
    write_skill(worktree)
    other = another_worktree(tmp_path, env, "CommandAgent-issue-1208-other")
    # The post-sync check must see wt-1 now at a different path.
    fake = fake_for(tmp_path, worktree, sync_reassigns={"wt-1": str(other)})

    result = prepare(worktree, env, fake.path, "--sync")

    assert result.returncode != 0
    assert "different path after" in result.stderr
    assert_no_instance_work(fake)


def test_sync_that_drops_the_id_stops_before_removal(
    tmp_path: Path, env: dict[str, str], worktree: Path
) -> None:
    write_config(worktree, tmp_path)
    write_skill(worktree)
    # sync drops wt-1 from the registry; CommandMate may hand it to another tree.
    fake = fake_for(tmp_path, worktree, sync_reassigns={"wt-1": None})

    result = prepare(worktree, env, fake.path, "--sync")

    assert result.returncode != 0
    assert "no longer registered after sync" in result.stderr
    assert_no_instance_work(fake)


def _bare_launcher(tmp_path: Path) -> tuple[FakeCommandmate, Path]:
    """A fake launcher whose file name contains spaces (no slash in the name)."""
    directory = spaced_launcher_dir(tmp_path)
    fake = FakeCommandmate(
        directory / "fake commandmate",
        tmp_path / "state",
        tmp_path / "calls",
        worktrees={},
    )
    return fake, directory


def test_prepare_bare_spaced_launcher_name_runs_from_its_directory(
    tmp_path: Path, env: dict[str, str], worktree: Path
) -> None:
    write_config(worktree, tmp_path)
    write_skill(worktree)
    fake, directory = _bare_launcher(tmp_path)
    fake.set_worktree("wt-1", worktree, instances=list(DEFAULT_INSTANCES), cli_tool="claude")

    # Run from the launcher's own directory and pass only its file name, which
    # contains spaces and is not on PATH.
    result = prepare(worktree, env, fake.path.name, cwd=directory)

    assert result.returncode == 0, result.stderr
    assert "instances wt-1 remove claude --kill" in fake.calls()
    assert "skill status cmate-worker-development --worktree wt-1" in fake.calls()


def test_check_bare_spaced_launcher_name_runs_from_its_directory(
    tmp_path: Path, env: dict[str, str], worktree: Path
) -> None:
    write_config(worktree, tmp_path)
    write_skill(worktree)
    fake, directory = _bare_launcher(tmp_path)
    fake.set_worktree("wt-1", worktree, instances=list(DEFAULT_INSTANCES), cli_tool="claude")

    result = check(worktree, env, fake.path.name, cwd=directory)

    assert result.returncode == 0, result.stderr
    assert "skill status cmate-worker-development --worktree wt-1" in fake.calls()


def test_check_failure_propagates_the_non_zero_status(
    tmp_path: Path, env: dict[str, str], worktree: Path
) -> None:
    write_config(worktree, tmp_path)
    write_skill(worktree)
    (worktree / "uncommitted.txt").write_text("dirty\n", encoding="utf-8")
    fake = fake_for(
        tmp_path,
        worktree,
        instances={"wt-1": ["command-code"]},
        cli_tool="command-code",
    )

    result = prepare(worktree, env, fake.path)

    assert result.returncode != 0
    assert "clean" in result.stdout.split()


def test_sync_failure_stops_before_the_pin(
    tmp_path: Path, env: dict[str, str], worktree: Path
) -> None:
    write_config(worktree, tmp_path)
    fake = fake_for(tmp_path, worktree, sync_fails=True)

    result = prepare(worktree, env, fake.path, "--sync")

    assert result.returncode != 0
    assert "sync failed" in result.stderr
    assert "instances wt-1 list --json" not in fake.calls()


def test_empty_commandmate_value_is_a_usage_error(
    tmp_path: Path, env: dict[str, str], worktree: Path
) -> None:
    fake = fake_for(tmp_path, worktree)

    result = prepare(worktree, env, "")

    assert result.returncode == 2
    assert "usage: prepare-issue-worktree.sh" in result.stderr
    assert fake.calls() == []


def test_check_empty_commandmate_value_with_worktree_id_is_accepted(
    tmp_path: Path, env: dict[str, str], worktree: Path
) -> None:
    write_config(worktree, tmp_path)
    write_skill(worktree)

    result = check(worktree, env, "")

    assert result.returncode == 0, result.stderr
    assert result.stdout == ""


def test_cargo_config_missing_target_dir_fails_the_final_check(
    tmp_path: Path, env: dict[str, str], worktree: Path
) -> None:
    config = write_config(worktree, tmp_path)
    config.write_text("[build]\n", encoding="utf-8")
    write_skill(worktree)
    fake = fake_for(
        tmp_path,
        worktree,
        instances={"wt-1": ["command-code"]},
        cli_tool="command-code",
    )

    result = prepare(worktree, env, fake.path)

    assert result.returncode != 0
    assert "cargo-config" in result.stdout.split()
    assert "missing [build] target-dir" in result.stderr


REQUIRED_WORKER_DENY = [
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


def test_prepare_installs_and_merges_worker_deny_settings(
    tmp_path: Path, env: dict[str, str], worktree: Path
) -> None:
    write_config(worktree, tmp_path)
    write_skill(worktree)
    claude_settings = worktree / ".claude/settings.local.json"
    claude_settings.write_text(
        json.dumps(
            {
                "permissions": {
                    "allow": ["Bash(echo:*)"],
                    "deny": ["Bash(printf:*)"],
                },
                "custom": {"keep": True},
            }
        ),
        encoding="utf-8",
    )
    commandcode_settings = worktree / ".commandcode/settings.local.json"
    commandcode_settings.write_text(
        json.dumps(
            {
                "permissions": {"deny": ["Read(./keep.txt)"]},
                "editor": {"tab": 2},
            }
        ),
        encoding="utf-8",
    )
    fake = fake_for(
        tmp_path,
        worktree,
        instances={"wt-1": ["command-code"]},
        cli_tool="command-code",
    )

    result = prepare(worktree, env, fake.path)

    assert result.returncode == 0, result.stderr

    claude = json.loads(claude_settings.read_text(encoding="utf-8"))
    assert claude["custom"] == {"keep": True}
    assert claude["permissions"]["allow"] == ["Bash(echo:*)"]
    assert "Bash(printf:*)" in claude["permissions"]["deny"]
    assert all(rule in claude["permissions"]["deny"] for rule in REQUIRED_WORKER_DENY)
    assert any("agy" in rule for rule in claude["permissions"]["deny"])
    assert any("~/.gemini" in rule for rule in claude["permissions"]["deny"])

    commandcode = json.loads(commandcode_settings.read_text(encoding="utf-8"))
    assert commandcode["editor"] == {"tab": 2}
    assert "Read(./keep.txt)" in commandcode["permissions"]["deny"]
    assert all(
        rule in commandcode["permissions"]["deny"] for rule in REQUIRED_WORKER_DENY
    )
    assert any("agy" in rule for rule in commandcode["permissions"]["deny"])
    assert any("~/.gemini" in rule for rule in commandcode["permissions"]["deny"])

    before_claude = claude_settings.read_bytes()
    before_commandcode = commandcode_settings.read_bytes()
    again = prepare(worktree, env, fake.path)
    assert again.returncode == 0, again.stderr
    assert claude_settings.read_bytes() == before_claude
    assert commandcode_settings.read_bytes() == before_commandcode
    status = subprocess.run(
        ["git", "-C", str(worktree), "status", "--porcelain"],
        capture_output=True,
        text=True,
        env=env,
        check=True,
    )
    assert status.stdout == ""


def test_prepare_rejects_invalid_worker_settings_json(
    tmp_path: Path, env: dict[str, str], worktree: Path
) -> None:
    write_config(worktree, tmp_path)
    write_skill(worktree)
    claude_settings = worktree / ".claude/settings.local.json"
    claude_settings.write_text("{ not valid json\n", encoding="utf-8")
    commandcode_settings = worktree / ".commandcode/settings.local.json"
    before_commandcode = commandcode_settings.read_bytes()
    fake = fake_for(
        tmp_path,
        worktree,
        instances={"wt-1": ["command-code"]},
        cli_tool="command-code",
    )

    result = prepare(worktree, env, fake.path)

    assert result.returncode != 0
    assert "cannot read worker settings" in result.stderr
    assert claude_settings.read_text(encoding="utf-8") == "{ not valid json\n"
    assert commandcode_settings.read_bytes() == before_commandcode


def test_prepare_refuses_base_worktree_without_touching_worker_settings(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(
        tmp_path, home=Path(env["HOME"]), bin_dir=tmp_path / "bin", branch="develop"
    )
    claude_settings = worktree / ".claude/settings.local.json"
    commandcode_settings = worktree / ".commandcode/settings.local.json"
    sentinel = '{"permissions": {"deny": ["keep"]}}\n'
    claude_settings.write_text(sentinel, encoding="utf-8")
    commandcode_settings.write_text(sentinel, encoding="utf-8")
    fake = fake_for(tmp_path, worktree)

    result = prepare(worktree, env, fake.path)

    assert result.returncode != 0
    assert "refusing the primary base worktree" in result.stderr
    assert claude_settings.read_text(encoding="utf-8") == sentinel
    assert commandcode_settings.read_text(encoding="utf-8") == sentinel


def write_default_worker_deny(worktree: Path) -> None:
    for relative in (".claude/settings.local.json", ".commandcode/settings.local.json"):
        path = worktree / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(
            json.dumps({"permissions": {"deny": list(REQUIRED_WORKER_DENY)}}) + "\n",
            encoding="utf-8",
        )


def test_prepare_creates_missing_worker_deny_settings(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(
        tmp_path,
        home=Path(env["HOME"]),
        bin_dir=tmp_path / "bin",
        name="CommandAgent-issue-1208-no-settings",
        worker_deny=False,
    )
    write_config(worktree, tmp_path)
    write_skill(worktree)
    fake = fake_for(
        tmp_path,
        worktree,
        instances={"wt-1": ["command-code"]},
        cli_tool="command-code",
    )

    result = prepare(worktree, env, fake.path)

    assert result.returncode == 0, result.stderr
    for relative in (".claude/settings.local.json", ".commandcode/settings.local.json"):
        data = json.loads((worktree / relative).read_text(encoding="utf-8"))
        assert data["permissions"]["deny"] == REQUIRED_WORKER_DENY


def test_prepare_rejects_symlinked_worker_settings(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(
        tmp_path,
        home=Path(env["HOME"]),
        bin_dir=tmp_path / "bin",
        name="CommandAgent-issue-1208-symlink-settings",
        worker_deny=False,
    )
    write_config(worktree, tmp_path)
    write_skill(worktree)
    target_dir = tmp_path / "symlink-target"
    target_dir.mkdir()
    target_file = target_dir / "settings.local.json"
    target_file.write_text("{}\n", encoding="utf-8")
    (worktree / ".claude/settings.local.json").symlink_to(target_file)
    (worktree / ".commandcode").symlink_to(target_dir)
    fake = fake_for(
        tmp_path,
        worktree,
        instances={"wt-1": ["command-code"]},
        cli_tool="command-code",
    )

    result = prepare(worktree, env, fake.path)

    assert result.returncode != 0
    assert "refusing symlinked worker settings" in result.stderr
    assert target_file.read_text(encoding="utf-8") == "{}\n"


def test_prepare_rejects_symlinked_worker_settings_directory(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(
        tmp_path,
        home=Path(env["HOME"]),
        bin_dir=tmp_path / "bin",
        name="CommandAgent-issue-1208-symlink-directory",
        worker_deny=False,
    )
    write_config(worktree, tmp_path)
    write_skill(worktree)
    target_dir = tmp_path / "symlink-directory-target"
    target_dir.mkdir()
    (worktree / ".commandcode").symlink_to(target_dir)
    fake = fake_for(
        tmp_path,
        worktree,
        instances={"wt-1": ["command-code"]},
        cli_tool="command-code",
    )

    result = prepare(worktree, env, fake.path)

    assert result.returncode != 0
    assert "refusing symlinked worker settings directory" in result.stderr
    assert not (target_dir / "settings.local.json").exists()
    assert not (worktree / ".claude/settings.local.json").exists()
