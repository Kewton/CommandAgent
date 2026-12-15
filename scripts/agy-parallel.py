#!/usr/bin/env python3
"""Experimental: ask several read-only questions with parallel ``agy -p`` runs.

Rules for who may run this and when: docs/dev/parallel-dev-harness.md, section 1a.

Each brief gets its own throwaway copy of this repository at one commit. The
copy is built with ``git archive`` and unpacked with ``tarfile`` (``filter=
"data"``), so it holds tracked files only and no ``.git`` directory: it shares
no refs, hooks or configuration with the source. Every copy is unpacked from
the archive and recorded before the first agent starts, and the archive is
removed before that start. The copy, including its root directory's mode, is
recorded entry by entry before launch and again right after the run (path, type,
mode, size and SHA-256, or a symlink target) through directory descriptors,
without following links. Nothing inside the copy is executed and no ``git``
reads it. A copy that differs from the record or the earlier snapshot is
``modified_files`` and is kept; an unchanged one is removed. This is not a
sandbox: it does not stop ``agy`` from reading or writing paths outside its
copy.

A soft denial is its own status: headless ``agy`` exits 0 when it could not ask
for a tool permission, so a non-empty ``denied_actions`` array or the
documented denial notice on stderr is ``denied``, never ``ok``. ``ok`` also
requires the agent's own ``SUCCESS`` status and a ``DONE:`` closing line.

Exit codes: 0 every brief answered; 1 at least one did not; 2 usage (nothing
started); 33 refused for a scheduled run (nothing started); 130 interrupted.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import shutil
import signal
import stat
import subprocess
import sys
import tarfile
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
MAX_WALK_DEPTH = 64
SUCCESS_STATUS = "SUCCESS"
# Headless mode soft-denies a tool it cannot ask about, then continues and
# exits 0. The notice it prints on stderr is shown in the approved runs
# (workspace/tmp/1205/agy-1238/out/*.stderr) and described in
# https://antigravity.google/docs/cli/headless/#permissions-in-headless-mode
DENIAL_NOTICE = "auto-denied"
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
    "\n\nRules for this request: do not run any shell or terminal command, and "
    "do not create, edit or delete any file. Answer by reading files only. "
    "End your answer with one line that starts with `DONE:`."
)
# The signal handler and the start of a child are serialized, so a child that
# starts after the handler has set the event cannot slip in. Reentrant, because
# a second signal may interrupt the handler itself.
START_LOCK = threading.RLock()


class UsageError(Exception):
    pass


def child_env() -> dict[str, str]:
    env = {name: os.environ[name] for name in ENV_ALLOWED if name in os.environ}
    # CommandMate refuses requests to agy from a run marked this way, so agy cannot ask itself again.
    env["CM_RUN_ORIGIN"] = "schedule"
    return env


def git_env(home: Path) -> dict[str, str]:
    """A minimal environment for git.

    A fresh environment drops every inherited ``GIT_*`` variable (``GIT_DIR``,
    ``GIT_WORK_TREE``, ``GIT_INDEX_FILE`` and the rest redirect the repository
    git reads; https://git-scm.com/docs/git#_environment_variables), and an
    empty ``HOME`` drops the user's own settings.
    """
    return {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "HOME": str(home),
        "GIT_CONFIG_NOSYSTEM": "1",
    }


def git(cwd: Path, home: Path, *args: str) -> bytes:
    done = subprocess.run(
        ["git", "-C", str(cwd), *args],
        capture_output=True,
        env=git_env(home),
        check=False,
    )
    if done.returncode != 0:
        detail = done.stderr.decode("utf-8", "replace").strip()
        raise UsageError(f"git {' '.join(args)} failed: {detail}")
    return done.stdout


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


def tracked_has_dotenv(repo: Path, home: Path, sha: str) -> bool:
    """True when the tree tracks a file named ``.env`` anywhere.

    ``-z`` prints the path verbatim and NUL-terminates it, so a path that would
    otherwise be quoted (a control character, a non-ASCII byte) is still read
    as one raw name (https://git-scm.com/docs/git-ls-tree#_output_format).
    """
    raw = git(repo, home, "ls-tree", "-r", "-z", "--name-only", sha)
    for path in raw.split(b"\0"):
        if path and path.rsplit(b"/", 1)[-1] == b".env":
            return True
    return False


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


def open_directory(root: int, parts: list[str]) -> int:
    """Open a directory below ``root`` one component at a time, never a link."""
    parent = root
    current = None
    try:
        for part in parts:
            child = os.open(
                part,
                os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW,
                dir_fd=parent,
            )
            if current is not None:
                os.close(current)
            current = child
            parent = current
    except BaseException:
        if current is not None:
            os.close(current)
        raise
    assert current is not None
    return current


def walk(directory: int, prefix: str, entries: dict[str, tuple]) -> None:
    """Record a tree iteratively, reopening directories from the root.

    Holding one descriptor per directory level would both recurse past the
    interpreter limit and starve sibling threads when the descriptor limit is
    low. Reopening from the root keeps at most two descriptors open here, and a
    path deeper than the cap fails closed as an ordinary scan error.
    """
    pending = [prefix]
    while pending:
        current_prefix = pending.pop()
        if current_prefix:
            parts = current_prefix.split("/")
            if len(parts) > MAX_WALK_DEPTH:
                raise OSError(f"directory depth exceeds {MAX_WALK_DEPTH}")
            directory_fd = open_directory(directory, parts)
        else:
            directory_fd = directory
        try:
            with os.scandir(directory_fd) as listing:
                names = sorted(entry.name for entry in listing)
            children = []
            for name in names:
                path = f"{current_prefix}/{name}" if current_prefix else name
                info = os.stat(name, dir_fd=directory_fd, follow_symlinks=False)
                mode = stat.S_IMODE(info.st_mode)
                if stat.S_ISLNK(info.st_mode):
                    entries[path] = (
                        "link",
                        mode,
                        os.readlink(name, dir_fd=directory_fd),
                    )
                elif stat.S_ISDIR(info.st_mode):
                    child = os.open(
                        name,
                        os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW,
                        dir_fd=directory_fd,
                    )
                    try:
                        child_info = os.fstat(child)
                        if not stat.S_ISDIR(child_info.st_mode):
                            entries[path] = (
                                "other",
                                mode,
                                stat.S_IFMT(child_info.st_mode),
                            )
                            continue
                        entries[path] = (
                            "dir",
                            stat.S_IMODE(child_info.st_mode),
                            None,
                        )
                    finally:
                        os.close(child)
                    children.append(path)
                elif stat.S_ISREG(info.st_mode):
                    if info.st_nlink != 1:
                        # A file with another link may be an inode outside the
                        # copy; record the link count and never open or read its
                        # content.
                        entries[path] = ("linked", mode, info.st_nlink)
                        continue
                    handle = os.open(
                        name,
                        os.O_RDONLY | os.O_NOFOLLOW,
                        dir_fd=directory_fd,
                    )
                    try:
                        file_info = os.fstat(handle)
                        if not stat.S_ISREG(file_info.st_mode):
                            entries[path] = (
                                "other",
                                mode,
                                stat.S_IFMT(file_info.st_mode),
                            )
                            continue
                        if file_info.st_nlink != 1:
                            entries[path] = ("linked", mode, file_info.st_nlink)
                            continue
                        digest = hashlib.sha256()
                        while True:
                            chunk = os.read(handle, 1 << 20)
                            if not chunk:
                                break
                            digest.update(chunk)
                        entries[path] = (
                            "file",
                            stat.S_IMODE(file_info.st_mode),
                            (file_info.st_size, digest.hexdigest()),
                        )
                    finally:
                        os.close(handle)
                else:
                    entries[path] = ("other", mode, stat.S_IFMT(info.st_mode))
            pending.extend(reversed(children))
        finally:
            if current_prefix:
                os.close(directory_fd)


def snapshot_at(root: int, name: str) -> dict[str, tuple]:
    child = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=root)
    try:
        info = os.fstat(child)
        if not stat.S_ISDIR(info.st_mode):
            raise OSError(f"{name} is no longer a directory")
        entries: dict[str, tuple] = {".": ("dir", stat.S_IMODE(info.st_mode), None)}
        walk(child, "", entries)
        return entries
    finally:
        os.close(child)


def same_directory(path: Path, descriptor: int) -> bool:
    """True when ``path`` still names the directory open as ``descriptor``.

    The agent can replace the work directory with a symlink. Scanning and
    deleting are anchored on the descriptor, and this check keeps the cleanup
    from touching whatever the path now points at.
    """
    try:
        info = os.stat(path, follow_symlinks=False)
        current = os.fstat(descriptor)
    except OSError:
        return False
    return (info.st_dev, info.st_ino) == (current.st_dev, current.st_ino)


def interpret(stdout: bytes, stderr: str, returncode: int) -> dict:
    """Turn one finished run into a status.

    Every field used here appears in the approved outputs or in the documented
    JSON envelope (https://antigravity.google/docs/cli/headless/#json); only the
    documented ``SUCCESS`` value of ``status`` counts as success. The fields the
    develop record already carried (``conversation_id``) are kept whatever the
    status becomes.
    """
    notice = DENIAL_NOTICE in stderr
    parsed = None
    detail = "the output is not JSON"
    if stdout:
        try:
            parsed = json.loads(stdout.decode("utf-8"))
        except (UnicodeError, ValueError) as error:
            detail = str(error)
    if parsed is not None and not isinstance(parsed, dict):
        detail = "the answer is not an object"
    answer = parsed if isinstance(parsed, dict) else None
    carried = (
        {"conversation_id": answer["conversation_id"]}
        if answer is not None and "conversation_id" in answer
        else {}
    )
    if returncode != 0:
        if notice:
            return {"status": "denied", **carried}
        return {
            "status": "failed",
            "detail": f"agy exited with {returncode}",
            **carried,
        }
    if answer is None:
        if notice:
            return {"status": "denied", **carried}
        return {"status": "bad_output", "detail": detail}
    status = answer.get("status")
    if not isinstance(status, str):
        return {
            "status": "bad_output",
            "detail": "status is missing or not a string",
            **carried,
        }
    denied = answer.get("denied_actions", [])
    if not isinstance(denied, list) or not all(
        isinstance(item, dict) for item in denied
    ):
        return {
            "status": "bad_output",
            "detail": "denied_actions is not a list of objects",
            **carried,
        }
    extra = {**carried, **({"denied_actions": denied} if denied else {})}
    if denied or notice:
        return {"status": "denied", **extra}
    if status != SUCCESS_STATUS:
        return {"status": "failed", "detail": f"agy status {status}", **extra}
    response = answer.get("response")
    if not isinstance(response, str):
        return {"status": "bad_output", "detail": "response is not a string", **extra}
    lines = [line for line in response.splitlines() if line.strip()]
    if not lines or not lines[-1].lstrip("*` ").startswith("DONE:"):
        return {"status": "no_done_line", "response": response, **extra}
    return {"status": "ok", "response": response, **extra}


def run_agy(
    brief: str, cwd: Path, prefix: Path, timeout: float, stop: threading.Event
) -> dict:
    stdout_path, stderr_path = Path(f"{prefix}.stdout"), Path(f"{prefix}.stderr")
    # `--print-timeout` is documented
    # (https://antigravity.google/docs/cli/headless/#handle-exit-codes-and-errors)
    # and keeps the bound when this process is killed before it can clean up.
    seconds = max(1, int(math.ceil(timeout)))
    args = [
        "agy",
        "-p",
        brief,
        "--output-format",
        "json",
        "--mode",
        "plan",
        "--print-timeout",
        f"{seconds}s",
    ]
    try:
        out = stdout_path.open("wb")
    except OSError as error:
        return {"status": "not_started", "detail": str(error)}
    try:
        err = stderr_path.open("wb")
    except OSError as error:
        out.close()
        return {"status": "not_started", "detail": str(error)}
    with out, err:
        with START_LOCK:
            if stop.is_set():
                return {"status": "interrupted"}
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
    try:
        stdout = stdout_path.read_bytes()
        stderr = stderr_path.read_text(encoding="utf-8", errors="replace")
    except OSError as error:
        return {"status": "bad_output", "detail": str(error)}
    return interpret(stdout, stderr, process.returncode)


def prepare_copy(clone: Path, tar_path: Path) -> None:
    clone.mkdir()
    with tarfile.open(tar_path, "r:") as archive:
        archive.extractall(clone, filter="data")


def remove_clone(clone: Path, work: Path, work_fd: int) -> bool:
    if not same_directory(work, work_fd):
        return False
    shutil.rmtree(clone)
    return True


def discard_unchanged_clone(
    clone: Path, work: Path, work_fd: int, before: dict[str, tuple]
) -> bool:
    try:
        current = snapshot_at(work_fd, clone.name)
    except OSError:
        return False
    if current != before:
        return False
    try:
        return remove_clone(clone, work, work_fd)
    except OSError:
        return False


def run_job(
    index: int,
    path: Path,
    brief: str,
    options: argparse.Namespace,
    sha: str,
    work: Path,
    work_fd: int,
    tar_path: Path,
    stop: threading.Event,
    prepared: dict | None = None,
) -> dict:
    name = f"{index:02d}-{path.stem}"
    result: dict = {"name": name, "brief": str(path), "revision": sha}
    clone = work / name
    before = None
    if stop.is_set():
        result["status"] = "interrupted"
        if prepared is not None and "snapshot" in prepared:
            before = prepared["snapshot"]
            if not discard_unchanged_clone(clone, work, work_fd, before):
                result["kept_clone"] = str(clone)
    elif prepared is not None:
        if "error" in prepared:
            result.update({"status": "setup_failed", "detail": prepared["error"]})
        else:
            before = prepared["snapshot"]
    else:
        try:
            prepare_copy(clone, tar_path)
            before = snapshot_at(work_fd, name)
        except (OSError, tarfile.TarError) as error:
            result.update({"status": "setup_failed", "detail": str(error)})
    if "status" not in result and before is not None:
        if stop.is_set():
            result["status"] = "interrupted"
            if not discard_unchanged_clone(clone, work, work_fd, before):
                result["kept_clone"] = str(clone)
        else:
            try:
                current = snapshot_at(work_fd, name)
            except OSError as error:
                result.update({"status": "scan_failed", "detail": str(error)})
                result["kept_clone"] = str(clone)
            else:
                if current != before:
                    result["status"] = "modified_files"
                    result["kept_clone"] = str(clone)
                elif stop.is_set():
                    result["status"] = "interrupted"
                    if not discard_unchanged_clone(clone, work, work_fd, before):
                        result["kept_clone"] = str(clone)
                else:
                    result.update(
                        run_agy(brief, clone, options.out / name, options.timeout, stop)
                    )
                    if result["status"] == "not_stopped":
                        result["kept_clone"] = str(clone)
                    else:
                        try:
                            after = snapshot_at(work_fd, name)
                        except OSError as error:
                            result.update(
                                {"status": "scan_failed", "detail": str(error)}
                            )
                            result["kept_clone"] = str(clone)
                        else:
                            if after != before:
                                result["status"] = "modified_files"
                                result["kept_clone"] = str(clone)
                            else:
                                try:
                                    removed = remove_clone(clone, work, work_fd)
                                except OSError as error:
                                    result.update(
                                        {
                                            "status": "scan_failed",
                                            "detail": str(error),
                                        }
                                    )
                                    result["kept_clone"] = str(clone)
                                else:
                                    if not removed:
                                        result.update(
                                            {
                                                "status": "scan_failed",
                                                "detail": (
                                                    "the work directory was replaced"
                                                ),
                                            }
                                        )
                                        result["kept_clone"] = str(clone)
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
    parser.add_argument(
        "--repo", type=Path, default=ROOT, help="source repository (must be this one)"
    )
    return parser.parse_args(argv)


def main(argv: list[str]) -> int:
    if (
        os.environ.get("CM_WORKER_SANDBOX") == "1"
        or os.environ.get("CM_ROLE") == "worker"
    ):
        print(
            "Refused: agy is not asked from a worker session. Nothing was started.",
            file=sys.stderr,
        )
        return 33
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
        if options.repo != ROOT:
            raise UsageError(f"--repo must be this repository ({ROOT})")
        options.out = options.out.resolve()
        if options.out.exists() and (
            not options.out.is_dir() or any(options.out.iterdir())
        ):
            raise UsageError(f"--out {options.out} is not an empty directory")
    except (UsageError, OSError) as error:
        print(f"Error: {error}. Nothing was started.", file=sys.stderr)
        return 2

    work = Path(tempfile.mkdtemp(prefix="agy-parallel-"))
    git_home = work / "git-home"
    git_home.mkdir()
    try:
        top = git(options.repo, git_home, "rev-parse", "--show-toplevel")
        if Path(top.decode("utf-8", "surrogateescape").strip()).resolve() != ROOT:
            raise UsageError("the source is not this repository")
        sha = (
            git(
                options.repo,
                git_home,
                "rev-parse",
                "--verify",
                f"{options.rev}^{{commit}}",
            )
            .decode("ascii")
            .strip()
        )
        if tracked_has_dotenv(options.repo, git_home, sha):
            raise UsageError(f"{sha} tracks a .env file")
        options.out.mkdir(parents=True, exist_ok=True)
        tar_path = work / "source.tar"
        git(
            options.repo,
            git_home,
            "archive",
            "--format=tar",
            "-o",
            str(tar_path),
            sha,
        )
    except (UsageError, OSError) as error:
        (work / "source.tar").unlink(missing_ok=True)
        if git_home.exists():
            git_home.rmdir()
        try:
            work.rmdir()
        except OSError:
            pass
        print(f"Error: {error}. Nothing was started.", file=sys.stderr)
        return 2
    git_home.rmdir()

    stop = threading.Event()

    def request_stop(*_: object) -> None:
        with START_LOCK:
            stop.set()

    for number in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(number, request_stop)
    work_fd = os.open(work, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        prepared: dict[int, dict] = {}
        for index, (path, _brief) in enumerate(briefs, start=1):
            if stop.is_set():
                break
            name = f"{index:02d}-{path.stem}"
            try:
                prepare_copy(work / name, tar_path)
                prepared[index] = {"snapshot": snapshot_at(work_fd, name)}
            except (OSError, tarfile.TarError) as error:
                prepared[index] = {"error": str(error)}
        try:
            tar_path.unlink(missing_ok=True)
        except OSError:
            pass
        with ThreadPoolExecutor(max_workers=options.jobs) as pool:
            futures = [
                pool.submit(
                    run_job,
                    index,
                    path,
                    brief,
                    options,
                    sha,
                    work,
                    work_fd,
                    tar_path,
                    stop,
                    prepared.get(index),
                )
                for index, (path, brief) in enumerate(briefs, start=1)
            ]
            while not all(future.done() for future in futures):
                time.sleep(POLL_SECONDS)
        results = [future.result() for future in futures]
    finally:
        if same_directory(work, work_fd):
            try:
                tar_path.unlink(missing_ok=True)
            except OSError:
                pass
            if not any(work.iterdir()):
                work.rmdir()
        os.close(work_fd)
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
