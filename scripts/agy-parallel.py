#!/usr/bin/env python3
"""Experimental: ask several read-only questions with parallel ``agy -p`` runs.

Rules for who may run this and when: docs/dev/parallel-dev-harness.md, section 1a.

Each brief gets its own local clone of the repository at one revision, so a run
sees committed files only (no ``.env``, no untracked files) and shares no refs
with the source repository. ``agy`` runs in its own process group with a reduced
environment, in plan mode, and its group is ended on timeout, on interrupt and
after it exits. A clone that stayed unchanged is removed; a changed one is kept.
This is not a sandbox: it does not stop ``agy`` from reading or writing paths
outside its clone.

Exit codes: 0 every brief answered; 1 at least one did not; 2 usage (nothing
started); 33 refused for a scheduled run (nothing started); 130 interrupted.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_JOBS = 2
MAX_JOBS = 4
DEFAULT_TIMEOUT_SECONDS = 900
MAX_BRIEF_CHARS = 10_000
GRACE_SECONDS = 5.0
POLL_SECONDS = 0.1
ENV_ALLOWED = (
    "HOME",
    "PATH",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TMPDIR",
    "TERM",
)
SUFFIX = (
    "\n\nRules for this request: do not create, edit or delete any file. "
    "End your answer with one line that starts with `DONE:`."
)


class UsageError(Exception):
    pass


def child_env() -> dict[str, str]:
    env = {name: os.environ[name] for name in ENV_ALLOWED if name in os.environ}
    # CommandMate refuses requests to agy from a run marked this way, so agy cannot ask itself again.
    env["CM_RUN_ORIGIN"] = "schedule"
    return env


def git(cwd: Path, *args: str) -> str:
    done = subprocess.run(
        ["git", "-C", str(cwd), *args], capture_output=True, text=True, check=False
    )
    if done.returncode != 0:
        raise UsageError(f"git {' '.join(args)} failed: {done.stderr.strip()}")
    return done.stdout.strip()


def read_brief(path: Path) -> str:
    try:
        text = path.read_text(encoding="utf-8").strip()
    except (OSError, UnicodeError) as error:
        raise UsageError(f"cannot read the brief {path}: {error}") from error
    if not text or text.startswith("-"):
        raise UsageError(f"the brief {path} is empty or starts with '-'")
    if len(text) + len(SUFFIX) > MAX_BRIEF_CHARS:
        raise UsageError(
            f"the brief {path} is longer than {MAX_BRIEF_CHARS - len(SUFFIX)} characters"
        )
    return text + SUFFIX


def signal_group(pgid: int, number: int) -> bool:
    """Signal a process group; False when it is gone."""
    if pgid <= 1 or pgid == os.getpgrp():
        raise ValueError(f"refusing to signal process group {pgid}")
    try:
        os.killpg(pgid, number)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    return True


def end_group(process: subprocess.Popen) -> bool:
    """End what is left of the child's group; True once it is seen gone."""
    for number in (signal.SIGTERM, signal.SIGKILL):
        if not signal_group(process.pid, number):
            return True
        deadline = time.monotonic() + GRACE_SECONDS
        while time.monotonic() < deadline:
            process.poll()
            if not signal_group(process.pid, 0):
                return True
            time.sleep(POLL_SECONDS)
    return False


def run_agy(
    brief: str, cwd: Path, prefix: Path, timeout: float, stop: threading.Event
) -> dict:
    stdout_path, stderr_path = Path(f"{prefix}.stdout"), Path(f"{prefix}.stderr")
    args = ["agy", "-p", brief, "--output-format", "json", "--mode", "plan"]
    with stdout_path.open("wb") as out, stderr_path.open("wb") as err:
        try:
            process = subprocess.Popen(
                args,
                cwd=cwd,
                env=child_env(),
                stdin=subprocess.DEVNULL,
                stdout=out,
                stderr=err,
                start_new_session=True,
            )
        except OSError as error:
            return {"status": "not_started", "detail": str(error)}
        deadline = time.monotonic() + timeout
        ended = None
        while process.poll() is None:
            if stop.is_set():
                ended = "interrupted"
                break
            if time.monotonic() >= deadline:
                ended = "timeout"
                break
            time.sleep(POLL_SECONDS)
        gone = end_group(process)
    if not gone:
        return {
            "status": "not_stopped",
            "detail": f"process group {process.pid} is still there",
        }
    if ended:
        return {"status": ended}
    if process.returncode != 0:
        return {"status": "failed", "detail": f"agy exited with {process.returncode}"}
    try:
        answer = json.loads(stdout_path.read_text(encoding="utf-8"))
        response = answer["response"]
        if not isinstance(response, str):
            raise TypeError("response is not a string")
    except (OSError, UnicodeError, ValueError, KeyError, TypeError) as error:
        return {"status": "bad_output", "detail": str(error)}
    # A headless run exits 0 even when a tool call was soft-denied, so require the closing line.
    done = any(line.lstrip("*` ").startswith("DONE:") for line in response.splitlines())
    return {
        "status": "ok" if done else "no_done_line",
        "response": response,
        "conversation_id": answer.get("conversation_id"),
    }


def run_job(
    index: int,
    path: Path,
    brief: str,
    options: argparse.Namespace,
    sha: str,
    work: Path,
    stop: threading.Event,
) -> dict:
    name = f"{index:02d}-{path.stem}"
    result: dict = {"name": name, "brief": str(path), "revision": sha}
    clone = work / name
    if stop.is_set():
        result["status"] = "interrupted"
    else:
        try:
            git(
                options.repo,
                "clone",
                "--quiet",
                "--no-checkout",
                str(options.repo),
                str(clone),
            )
            git(clone, "remote", "remove", "origin")
            git(clone, "checkout", "--quiet", "--detach", sha)
            result.update(
                run_agy(brief, clone, options.out / name, options.timeout, stop)
            )
            changed = (
                git(clone, "status", "--porcelain", "--ignored")
                or git(clone, "rev-parse", "HEAD") != sha
            )
            if changed and result["status"] == "ok":
                result["status"] = "modified_files"
            if changed or result["status"] == "not_stopped":
                result["kept_clone"] = str(clone)
            else:
                shutil.rmtree(clone)
        except (UsageError, OSError) as error:
            result.update({"status": "setup_failed", "detail": str(error)})
    (options.out / f"{name}.json").write_text(
        json.dumps(result, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    print(f"{name}: {result['status']}", flush=True)
    return result


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("briefs", nargs="+", type=Path, help="one file per request")
    parser.add_argument(
        "--out", required=True, type=Path, help="new or empty directory for the results"
    )
    parser.add_argument(
        "--jobs", type=int, default=DEFAULT_JOBS, help=f"parallel runs, 1-{MAX_JOBS}"
    )
    parser.add_argument(
        "--rev", default="HEAD", help="committed revision the runs read"
    )
    parser.add_argument(
        "--timeout", type=float, default=DEFAULT_TIMEOUT_SECONDS, help="seconds per run"
    )
    parser.add_argument("--repo", type=Path, default=ROOT, help="source repository")
    return parser.parse_args(argv)


def main(argv: list[str]) -> int:
    options = parse_args(argv)
    if os.environ.get("CM_RUN_ORIGIN") == "schedule":
        print(
            "Refused: agy is not asked from a scheduled run. Nothing was started.",
            file=sys.stderr,
        )
        return 33
    try:
        if not 1 <= options.jobs <= MAX_JOBS:
            raise UsageError(f"--jobs must be 1-{MAX_JOBS}")
        if not 0 < options.timeout <= 86_400:
            raise UsageError("--timeout must be above 0 and at most 86400")
        briefs = [(path, read_brief(path)) for path in options.briefs]
        options.repo = options.repo.resolve()
        sha = git(options.repo, "rev-parse", "--verify", f"{options.rev}^{{commit}}")
        if git(options.repo, "ls-tree", "--name-only", sha, ".env"):
            raise UsageError(f"{sha} tracks .env")
        options.out = options.out.resolve()
        if options.out.exists() and (
            not options.out.is_dir() or any(options.out.iterdir())
        ):
            raise UsageError(f"--out {options.out} is not an empty directory")
        options.out.mkdir(parents=True, exist_ok=True)
    except (UsageError, OSError) as error:
        print(f"Error: {error}. Nothing was started.", file=sys.stderr)
        return 2

    stop = threading.Event()
    for number in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(number, lambda *_: stop.set())
    work = Path(tempfile.mkdtemp(prefix="agy-parallel-"))
    with ThreadPoolExecutor(max_workers=options.jobs) as pool:
        futures = [
            pool.submit(run_job, index, path, brief, options, sha, work, stop)
            for index, (path, brief) in enumerate(briefs, start=1)
        ]
        while not all(future.done() for future in futures):
            time.sleep(POLL_SECONDS)
    results = [future.result() for future in futures]
    if not any(work.iterdir()):
        work.rmdir()
    summary = [
        {key: value for key, value in result.items() if key != "response"}
        for result in results
    ]
    (options.out / "summary.json").write_text(
        json.dumps(summary, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    print(f"results: {options.out}")
    if stop.is_set():
        return 130
    return 0 if all(result["status"] == "ok" for result in results) else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
