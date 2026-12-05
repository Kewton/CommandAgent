"""Black-box cases for scripts/verify-rust-tests.sh (Issue #1248).

Every case runs the real script from a throwaway directory with a fake ``cargo``
and, where the case needs it, a fake lock tool. Neither a real cargo nor the
maintainers' lock tool is started, and the repository is never read or written.
The fake cargo records each invocation and the environment it was given; the
fake lock records one line per acquisition. That measures the contract: which
commands run, with which flags, how many acquisitions the wrapper made, and
which exit code comes back.
"""

from __future__ import annotations

import os
import subprocess
from pathlib import Path

import pytest

SCRIPT = Path(__file__).resolve().parents[1] / "scripts" / "verify-rust-tests.sh"

FAKE_CARGO = r'''#!/usr/bin/env bash
# Records one invocation, then exits with the code the test configured for that
# subcommand.
set -u
printf 'cargo %s\n' "$*" >> __CALL_LOG__
printf 'RUSTFLAGS=%s\n' "${RUSTFLAGS-__unset__}" >> __ENV_LOG__
printf 'HEAVY_LOCK_CLASS=%s\n' "${HEAVY_LOCK_CLASS-__unset__}" >> __ENV_LOG__
printf 'HEAVY_LOCK_HELD=%s\n' "${HEAVY_LOCK_HELD-__unset__}" >> __ENV_LOG__
if [ "$1" = "nextest" ]; then
  code_file=__NEXTEST_CODE__
else
  code_file=__DOC_CODE__
fi
code=0
[ -f "$code_file" ] && code=$(cat "$code_file")
exit "$code"
'''

FAKE_LOCK = r'''#!/usr/bin/env bash
# Stands in for the maintainers' lock tool: records one line per acquisition
# with the class it was given, exports the nested marker, then runs the command.
# That is what the real wrapper does for a single outer acquisition.
set -u
printf 'acquire class=%s\n' "${HEAVY_LOCK_CLASS-__unset__}" >> __ACQUIRE_LOG__
export HEAVY_LOCK_HELD=$$
"$@"
'''


@pytest.fixture
def world(tmp_path: Path):
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    home = tmp_path / "home"
    home.mkdir()
    call_log = tmp_path / "cargo.log"
    env_log = tmp_path / "cargo.env.log"
    acquire_log = tmp_path / "acquire.log"
    nextest_code = tmp_path / "nextest.code"
    doc_code = tmp_path / "doc.code"

    cargo = bin_dir / "cargo"
    cargo.write_text(
        FAKE_CARGO.replace("__CALL_LOG__", str(call_log))
        .replace("__ENV_LOG__", str(env_log))
        .replace("__NEXTEST_CODE__", str(nextest_code))
        .replace("__DOC_CODE__", str(doc_code))
    )
    cargo.chmod(0o755)

    lock = tmp_path / "lock-tool"
    lock.write_text(FAKE_LOCK.replace("__ACQUIRE_LOG__", str(acquire_log)))
    lock.chmod(0o755)

    base_env = {
        "PATH": os.pathsep.join([str(bin_dir), "/usr/bin", "/bin"]),
        "HOME": str(home),
    }

    class World:
        root = tmp_path
        bin = bin_dir
        script = SCRIPT
        lock_path = lock
        base = base_env

        def run(self, *args: str, env_extra: dict | None = None):
            return subprocess.run(
                ["bash", str(SCRIPT), *args],
                cwd=tmp_path,
                env={**base_env, **(env_extra or {})},
                capture_output=True,
                text=True,
                timeout=60,
                check=False,
            )

        def cargo_calls(self) -> list[str]:
            if not call_log.exists():
                return []
            return call_log.read_text().splitlines()

        def cargo_env(self) -> list[str]:
            if not env_log.exists():
                return []
            return env_log.read_text().splitlines()

        def acquisitions(self) -> list[str]:
            if not acquire_log.exists():
                return []
            return acquire_log.read_text().splitlines()

        def set_codes(self, nextest: int = 0, doc: int = 0) -> None:
            nextest_code.write_text(f"{nextest}")
            doc_code.write_text(f"{doc}")

        def make_executable(self, name: str) -> Path:
            path = tmp_path / name
            path.write_text("#!/usr/bin/env bash\nexit 0\n")
            path.chmod(0o755)
            return path

        def make_plain(self, name: str) -> Path:
            path = tmp_path / name
            path.write_text("not executable\n")
            path.chmod(0o644)
            return path

    return World()


EXPECTED = ["cargo nextest run --all-targets", "cargo test --doc"]


def test_unset_runs_both_commands_directly(world):
    done = world.run()
    assert done.returncode == 0, done.stderr
    assert world.cargo_calls() == EXPECTED
    env = world.cargo_env()
    assert "RUSTFLAGS=-D warnings" in env
    assert "HEAVY_LOCK_CLASS=__unset__" in env
    assert "HEAVY_LOCK_HELD=__unset__" in env
    assert world.acquisitions() == []


def test_empty_runs_both_commands_directly(world):
    done = world.run(env_extra={"COMMANDAGENT_HEAVY_LOCK": ""})
    assert done.returncode == 0, done.stderr
    assert world.cargo_calls() == EXPECTED
    assert world.acquisitions() == []


def test_a_nextest_failure_stops_before_the_doctests_and_keeps_its_code(world):
    world.set_codes(nextest=7)
    done = world.run()
    assert done.returncode == 7
    assert world.cargo_calls() == ["cargo nextest run --all-targets"]


def test_a_doctest_failure_keeps_its_code(world):
    world.set_codes(doc=9)
    done = world.run()
    assert done.returncode == 9
    assert world.cargo_calls() == EXPECTED


def test_one_acquisition_covers_both_commands(world):
    done = world.run(env_extra={"COMMANDAGENT_HEAVY_LOCK": str(world.lock_path)})
    assert done.returncode == 0, done.stderr
    assert world.cargo_calls() == EXPECTED
    assert world.acquisitions() == ["acquire class=__unset__"]
    env = world.cargo_env()
    assert "RUSTFLAGS=-D warnings" in env
    # The wrapper's nested marker reaches cargo, so the per-test runner passes
    # each test process straight through and never queues for a second slot.
    assert "HEAVY_LOCK_HELD=__unset__" not in env


def test_the_wrapper_exit_code_is_returned(world):
    world.set_codes(nextest=5)
    done = world.run(env_extra={"COMMANDAGENT_HEAVY_LOCK": str(world.lock_path)})
    assert done.returncode == 5
    assert world.cargo_calls() == ["cargo nextest run --all-targets"]
    assert world.acquisitions() == ["acquire class=__unset__"]


def test_the_lock_takes_the_exclusive_class_even_when_the_caller_set_one(world):
    done = world.run(
        env_extra={
            "COMMANDAGENT_HEAVY_LOCK": str(world.lock_path),
            "HEAVY_LOCK_CLASS": "cargo",
        }
    )
    assert done.returncode == 0, done.stderr
    assert world.acquisitions() == ["acquire class=__unset__"]


def test_a_command_name_on_path_resolves(world):
    named = world.bin / "lock-tool"
    named.write_text(world.lock_path.read_text())
    named.chmod(0o755)
    done = world.run(env_extra={"COMMANDAGENT_HEAVY_LOCK": "lock-tool"})
    assert done.returncode == 0, done.stderr
    assert world.cargo_calls() == EXPECTED
    assert world.acquisitions() == ["acquire class=__unset__"]


def test_a_relative_path_resolves_from_the_cwd(world):
    done = world.run(env_extra={"COMMANDAGENT_HEAVY_LOCK": "./lock-tool"})
    assert done.returncode == 0, done.stderr
    assert world.cargo_calls() == EXPECTED
    assert world.acquisitions() == ["acquire class=__unset__"]


@pytest.mark.parametrize(
    "kind",
    [
        "missing-path",
        "a-directory",
        "a-plain-file",
        "a-broken-symlink",
        "a-shell-builtin",
        "a-string-with-arguments",
    ],
)
def test_an_invalid_value_exits_126_and_runs_no_cargo(world, kind):
    if kind == "missing-path":
        value = str(world.root / "not-here")
    elif kind == "a-directory":
        value = str(world.root)
    elif kind == "a-plain-file":
        value = str(world.make_plain("plain"))
    elif kind == "a-broken-symlink":
        link = world.root / "broken"
        os.symlink(world.root / "does-not-exist", link)
        value = str(link)
    elif kind == "a-shell-builtin":
        value = "cd"
    else:
        value = f"{world.lock_path} --class cargo"
    done = world.run(env_extra={"COMMANDAGENT_HEAVY_LOCK": value})
    assert done.returncode == 126, done
    assert world.cargo_calls() == []
    assert world.acquisitions() == []
    assert "refusing to run the suite unprotected" in done.stderr


def test_arguments_are_refused_and_run_no_cargo(world):
    done = world.run("--all-targets")
    assert done.returncode == 2
    assert world.cargo_calls() == []
    assert world.acquisitions() == []
    assert "takes no arguments" in done.stderr
