"""Black-box cases for scripts/agy-parallel.py.

Every case runs the script as a child against a throwaway Git repository with a
fake ``agy`` first on PATH and a throwaway HOME, so the real ``agy`` is never
started and no user configuration is read. The fake picks its behaviour from the
first word of the brief.
"""

from __future__ import annotations

import json
import os
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path

import pytest

SCRIPT = Path(__file__).resolve().parents[1] / "scripts" / "agy-parallel.py"

FAKE_AGY = """#!{python}
import json, os, subprocess, sys, time
from pathlib import Path

brief = sys.argv[2]
word = brief.split()[0]
log = Path(os.environ["HOME"]) / "calls"
log.mkdir(exist_ok=True)
record = {{"args": sys.argv[1:], "cwd": os.getcwd(), "env": dict(os.environ), "start": time.time()}}
record["files"] = sorted(os.listdir("."))
if word == "hang":
    child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"])
    (log / "grandchild").write_text(str(child.pid))
    time.sleep(60)
if word == "slow":
    time.sleep(1.0)
if word == "write":
    Path("stray.txt").write_text("x")
record["end"] = time.time()
(log / f"{{os.getpid()}}.json").write_text(json.dumps(record))
if word == "fail":
    sys.exit(3)
if word == "garbage":
    print("not json")
else:
    text = "no closing line" if word == "silent" else "answer\\nDONE: ok"
    print(json.dumps({{"response": text, "conversation_id": "c1"}}))
"""


@pytest.fixture
def world(tmp_path: Path):
    bin_dir, home, repo, tmp = (
        tmp_path / name for name in ("bin", "home", "repo", "tmp")
    )
    for directory in (bin_dir, home, repo, tmp):
        directory.mkdir()
    fake = bin_dir / "agy"
    fake.write_text(FAKE_AGY.format(python=sys.executable))
    fake.chmod(0o755)
    git = shutil.which("git")
    env = {
        "PATH": os.pathsep.join(
            [str(bin_dir), str(Path(git).parent), "/usr/bin", "/bin"]
        ),
        "HOME": str(home),
        "TMPDIR": str(tmp),
        "GIT_CONFIG_NOSYSTEM": "1",
        "OPENAI_API_KEY": "must-not-reach-agy",
    }
    for args in (
        ["init", "-q"],
        ["add", "tracked.txt"],
        [
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "commit",
            "-qm",
            "init",
        ],
    ):
        (repo / "tracked.txt").write_text("tracked\n")
        subprocess.run([git, "-C", str(repo), *args], check=True, env=env)
    (repo / ".env").write_text("SECRET=1\n")

    class World:
        root = tmp_path
        calls = home / "calls"
        environment = env
        work = tmp

        def command(self, *words: str, extra: tuple[str, ...] = ()) -> list[str]:
            paths = []
            for index, word in enumerate(words):
                path = tmp_path / f"brief{index}.md"
                path.write_text(f"{word} please\n")
                paths.append(str(path))
            return [
                sys.executable,
                str(SCRIPT),
                *paths,
                "--repo",
                str(repo),
                "--out",
                str(tmp_path / "out"),
                *extra,
            ]

        def run(
            self,
            *words: str,
            extra: tuple[str, ...] = (),
            env_extra: dict | None = None,
        ):
            return subprocess.run(
                self.command(*words, extra=extra),
                env={**env, **(env_extra or {})},
                capture_output=True,
                text=True,
                timeout=60,
                check=False,
            )

        def summary(self) -> list[dict]:
            return json.loads((tmp_path / "out" / "summary.json").read_text())

        def records(self) -> list[dict]:
            return [json.loads(path.read_text()) for path in self.calls.glob("*.json")]

    return World()


def alive(pid: int) -> bool:
    state = subprocess.run(
        ["ps", "-o", "stat=", "-p", str(pid)],
        capture_output=True,
        text=True,
        check=False,
    )
    return bool(state.stdout.strip()) and not state.stdout.strip().startswith("Z")


def test_answers_run_in_separate_clean_clones_with_a_reduced_environment(world):
    done = world.run("ok", "ok")
    assert done.returncode == 0, done.stderr
    assert [item["status"] for item in world.summary()] == ["ok", "ok"]
    records = world.records()
    assert len({record["cwd"] for record in records}) == 2
    for record in records:
        assert record["files"] == [".git", "tracked.txt"]
        assert "OPENAI_API_KEY" not in record["env"]
        assert record["env"]["CM_RUN_ORIGIN"] == "schedule"
        assert record["args"][2:] == ["--output-format", "json", "--mode", "plan"]
        assert not Path(record["cwd"]).exists()
    assert list(world.work.iterdir()) == []


@pytest.mark.parametrize("jobs, overlaps", [("2", True), ("1", False)])
def test_jobs_bounds_the_parallel_runs(world, jobs, overlaps):
    assert world.run("slow", "slow", extra=("--jobs", jobs)).returncode == 0
    first, second = sorted(world.records(), key=lambda record: record["start"])
    assert (second["start"] < first["end"]) is overlaps


@pytest.mark.parametrize(
    "word, status",
    [
        ("fail", "failed"),
        ("garbage", "bad_output"),
        ("silent", "no_done_line"),
        ("write", "modified_files"),
    ],
)
def test_an_unusable_answer_fails_the_run(world, word, status):
    done = world.run("ok", word)
    assert done.returncode == 1
    assert [item["status"] for item in world.summary()] == ["ok", status]
    if word == "write":
        assert (Path(world.summary()[1]["kept_clone"]) / "stray.txt").exists()


def test_timeout_ends_the_whole_process_group(world):
    done = world.run("hang", extra=("--timeout", "2"))
    assert done.returncode == 1
    assert world.summary()[0]["status"] == "timeout"
    assert not alive(int((world.calls / "grandchild").read_text()))


def test_interrupt_ends_the_runs_and_starts_no_more(world):
    process = subprocess.Popen(
        world.command("hang", "ok", extra=("--jobs", "1")),
        env=world.environment,
        stdout=subprocess.DEVNULL,
    )
    marker = world.calls / "grandchild"
    deadline = time.monotonic() + 30
    while not (marker.exists() and marker.read_text()) and time.monotonic() < deadline:
        time.sleep(0.05)
    process.send_signal(signal.SIGTERM)
    assert process.wait(timeout=30) == 130
    assert [item["status"] for item in world.summary()] == [
        "interrupted",
        "interrupted",
    ]
    assert not alive(int(marker.read_text()))
    assert world.records() == []


@pytest.mark.parametrize(
    "extra, env_extra, code",
    [
        (("--jobs", "5"), None, 2),
        (("--jobs", "0"), None, 2),
        (("--rev", "no-such-revision"), None, 2),
        ((), {"CM_RUN_ORIGIN": "schedule"}, 33),
    ],
)
def test_a_refusal_starts_nothing(world, extra, env_extra, code):
    done = world.run("ok", extra=extra, env_extra=env_extra)
    assert done.returncode == code
    assert not world.calls.exists()
