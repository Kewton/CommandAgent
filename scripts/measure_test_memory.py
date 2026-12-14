#!/usr/bin/env python3
"""Measure the test-stage memory peak under the heavy-lock wrapper (Issue #1353).

An on-demand measurement, not a gate. One parent-side sampler polls the whole
process tree of the measured command every 0.5 s, sums resident set size, and
reports the worst-case peak, the processes at the peak, the wall time and the
ratio to the unchanged 12,288 MB process-tree cap. The script only reads the
cap; the wrapper enforces it.

Measured commands:

* ``--lib`` -- ``cargo test --lib``.
* ``--nextest`` -- ``cargo nextest run --all-targets``.

Both run under ``/Volumes/SSD_NX/tmp/heavy-lock/with-heavy-lock``. The wrapper
runs in its cargo class (``HEAVY_LOCK_CLASS=cargo``) so the cargo test runner's
nested ``with-cargo-slot`` does not wait for the exclusive lock, and the
wrapper's process-tree limit still applies. A missing wrapper is an error, not
a reason to measure without it.

The cap is read from ``HEAVY_LOCK_RSS_LIMIT_MB`` for the report only; the
wrapper applies the same variable. This script never raises or removes the cap
and never writes gate configuration.

Exit codes:

* ``0`` -- the measured command succeeded.
* ``2`` -- usage, missing wrapper, or sampler error (nothing was measured).
* any other value -- the measured command's exit code, including 137 when the
  wrapper stopped it for exceeding the cap.

Examples::

    python3 scripts/measure_test_memory.py --lib
    python3 scripts/measure_test_memory.py --nextest --json
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import time
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path

DEFAULT_WRAPPER = Path("/Volumes/SSD_NX/tmp/heavy-lock/with-heavy-lock")
DEFAULT_CAP_MB = 12288
DEFAULT_INTERVAL_SECONDS = 0.5
DEFAULT_TOP = 5
PS_COMMAND = ("ps", "-axo", "pid,ppid,rss,comm")
KB_PER_MB = 1024
EXIT_OK = 0
EXIT_USAGE = 2


class MeasureError(RuntimeError):
    """The measurement could not run; no numbers are reported."""


@dataclass(frozen=True)
class Process:
    """One row of ``ps -axo pid,ppid,rss,comm``."""

    pid: int
    ppid: int
    rss_kb: int
    comm: str


@dataclass(frozen=True)
class TreeSnapshot:
    """The measured process tree at one sample."""

    total_kb: int
    count: int
    top: tuple[Process, ...]


@dataclass(frozen=True)
class Peak:
    """The worst-case sample of one measurement."""

    total_kb: int
    elapsed_s: float
    count: int
    top: tuple[Process, ...]


def parse_ps(text: str) -> dict[int, Process]:
    """Parse ``ps -axo pid,ppid,rss,comm`` output into processes by pid.

    The header and any unparseable line are skipped. ``comm`` keeps the rest of
    the line, so an executable path with spaces stays in one field.
    """
    processes: dict[int, Process] = {}
    for line in text.splitlines():
        fields = line.split(None, 3)
        if len(fields) < 4:
            continue
        try:
            pid = int(fields[0])
            ppid = int(fields[1])
            rss_kb = int(fields[2])
        except ValueError:
            continue
        comm = fields[3].strip()
        if not comm:
            continue
        processes[pid] = Process(pid=pid, ppid=ppid, rss_kb=rss_kb, comm=comm)
    return processes


def tree_pids(processes: Mapping[int, Process], root_pid: int) -> set[int]:
    """Return the pids of ``root_pid`` and all of its descendants.

    The tree is walked through ``ppid``. A pid that appears outside the root's
    subtree is not counted, and a malformed cycle terminates.
    """
    if root_pid not in processes:
        return set()
    parents: dict[int, int] = {
        pid: process.ppid for pid, process in processes.items()
    }
    members: set[int] = set()
    for pid in processes:
        cursor = pid
        seen: set[int] = set()
        while cursor not in seen:
            if cursor == root_pid:
                members.add(pid)
                break
            seen.add(cursor)
            parent = parents.get(cursor)
            if parent is None or parent == cursor:
                break
            cursor = parent
    return members


def tree_snapshot(
    processes: Mapping[int, Process], root_pid: int, top_n: int
) -> TreeSnapshot:
    """Sum the RSS of the root's tree and keep the ``top_n`` largest members."""
    members = tree_pids(processes, root_pid)
    total_kb = sum(processes[pid].rss_kb for pid in members)
    ordered = sorted(
        (processes[pid] for pid in members),
        key=lambda process: (-process.rss_kb, process.pid),
    )
    return TreeSnapshot(
        total_kb=total_kb,
        count=len(members),
        top=tuple(ordered[:top_n]),
    )


class PeakTracker:
    """Keep the sample with the largest summed RSS; ties keep the earliest."""

    def __init__(self) -> None:
        self.peak: Peak | None = None

    def observe(self, snapshot: TreeSnapshot, elapsed_s: float) -> None:
        if self.peak is not None and snapshot.total_kb <= self.peak.total_kb:
            return
        self.peak = Peak(
            total_kb=snapshot.total_kb,
            elapsed_s=elapsed_s,
            count=snapshot.count,
            top=snapshot.top,
        )


def kb_to_mb(kb: int) -> float:
    return kb / KB_PER_MB


def cap_percent(total_kb: int, cap_mb: int) -> float:
    """Return the peak as a percentage of the process-tree cap."""
    if cap_mb <= 0:
        raise ValueError(f"cap must be positive, got {cap_mb}")
    return kb_to_mb(total_kb) / cap_mb * 100.0


def read_cap_mb(environ: Mapping[str, str]) -> int:
    """Read the wrapper's cap, defaulting to its own 12,288 MB default."""
    raw = environ.get("HEAVY_LOCK_RSS_LIMIT_MB", "").strip()
    if not raw:
        return DEFAULT_CAP_MB
    try:
        cap_mb = int(raw)
    except ValueError as exc:
        raise MeasureError(
            f"HEAVY_LOCK_RSS_LIMIT_MB must be an integer, got {raw!r}"
        ) from exc
    if cap_mb <= 0:
        raise MeasureError(f"HEAVY_LOCK_RSS_LIMIT_MB must be positive, got {cap_mb}")
    return cap_mb


def process_name(process: Process) -> str:
    return Path(process.comm).name or process.comm


def format_top(processes: Sequence[Process]) -> str:
    """Render the top processes as ``name RSS`` pairs separated by ``; ``."""
    if not processes:
        return "-"
    return "; ".join(
        f"{process_name(process)} {round(kb_to_mb(process.rss_kb))}"
        for process in processes
    )


def format_load(loads: Sequence[float]) -> str:
    return " / ".join(f"{load:.2f}" for load in loads)


def format_table(peak: Peak, wall_s: float, cap_mb: int) -> str:
    """Render one perf-notes-style markdown row and its header."""
    percent = cap_percent(peak.total_kb, cap_mb)
    header = (
        "| step | wall s | peak MB | cap % | t s | n | top processes at peak (MB) |\n"
        "| --- | ---: | ---: | ---: | ---: | ---: | --- |"
    )
    row = (
        f"| test | {wall_s:.1f} | {round(kb_to_mb(peak.total_kb))} | "
        f"{percent:.1f}% | {peak.elapsed_s:.1f} | {peak.count} | "
        f"{format_top(peak.top)} |"
    )
    return f"{header}\n{row}"


def build_command(lib: bool) -> list[str]:
    if lib:
        return ["cargo", "test", "--lib"]
    return ["cargo", "nextest", "run", "--all-targets"]


def sampled_snapshot(root_pid: int, top_n: int) -> TreeSnapshot:
    try:
        completed = subprocess.run(
            list(PS_COMMAND),
            check=False,
            capture_output=True,
            text=True,
        )
    except OSError as exc:
        raise MeasureError(f"could not run ps: {exc}") from exc
    if completed.returncode != 0:
        detail = completed.stderr.strip() or f"exit {completed.returncode}"
        raise MeasureError(f"ps failed: {detail}")
    return tree_snapshot(parse_ps(completed.stdout), root_pid, top_n)


def measure(
    command: Sequence[str],
    wrapper: Path,
    cap_mb: int,
    interval_s: float,
    top_n: int,
) -> tuple[Peak, float, int, list[float]]:
    """Run ``command`` under ``wrapper`` and sample its tree until it exits."""
    environment = dict(os.environ)
    # The wrapper's cargo class takes a cargo slot; the exclusive class would
    # wait for the nested with-cargo-slot and deadlock the measured command.
    environment["HEAVY_LOCK_CLASS"] = "cargo"
    start_load = list(os.getloadavg())
    start = time.monotonic()
    try:
        child = subprocess.Popen(
            [str(wrapper), *command],
            env=environment,
        )
    except OSError as exc:
        raise MeasureError(f"could not start {wrapper}: {exc}") from exc
    tracker = PeakTracker()
    try:
        while True:
            tracker.observe(sampled_snapshot(child.pid, top_n), time.monotonic() - start)
            if child.poll() is not None:
                break
            time.sleep(interval_s)
    except BaseException:
        child.terminate()
        try:
            child.wait(timeout=10)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait()
        raise
    wall_s = time.monotonic() - start
    return_code = child.wait()
    if tracker.peak is None:
        raise MeasureError("no sample was taken")
    return tracker.peak, wall_s, return_code, start_load


def json_record(
    peak: Peak,
    wall_s: float,
    cap_mb: int,
    start_load: Sequence[float],
    command: Sequence[str],
    return_code: int,
) -> str:
    record = {
        "command": list(command),
        "cap_mb": cap_mb,
        "cap_percent": round(cap_percent(peak.total_kb, cap_mb), 1),
        "exit_code": return_code,
        "peak_mb": round(kb_to_mb(peak.total_kb)),
        "peak_t_s": round(peak.elapsed_s, 1),
        "process_count": peak.count,
        "start_load": [round(load, 2) for load in start_load],
        "step": "test",
        "top_processes": [
            {
                "comm": process_name(process),
                "rss_mb": round(kb_to_mb(process.rss_kb)),
            }
            for process in peak.top
        ],
        "wall_s": round(wall_s, 1),
    }
    return json.dumps(record, sort_keys=True)


def parse_args(argv: Sequence[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description=(
            "Measure the test-stage memory peak under the heavy-lock wrapper. "
            "The 12,288 MB process-tree cap is reported, never changed."
        )
    )
    target = parser.add_mutually_exclusive_group(required=True)
    target.add_argument(
        "--lib",
        action="store_true",
        help="measure `cargo test --lib`",
    )
    target.add_argument(
        "--nextest",
        action="store_true",
        help="measure `cargo nextest run --all-targets`",
    )
    parser.add_argument(
        "--top",
        type=int,
        default=DEFAULT_TOP,
        metavar="N",
        help=f"processes to list at the peak (default {DEFAULT_TOP})",
    )
    parser.add_argument(
        "--interval",
        type=float,
        default=DEFAULT_INTERVAL_SECONDS,
        metavar="SECONDS",
        help=f"sampling interval (default {DEFAULT_INTERVAL_SECONDS})",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="print one machine-readable JSON line after the table",
    )
    args = parser.parse_args(argv)
    if args.top < 1:
        parser.error("--top must be at least 1")
    if args.interval <= 0:
        parser.error("--interval must be positive")
    return args


def main(argv: Sequence[str] | None = None) -> int:
    args = parse_args(sys.argv[1:] if argv is None else argv)
    wrapper = DEFAULT_WRAPPER
    if not wrapper.is_file():
        print(
            f"measure_test_memory: {wrapper} is missing; refusing to measure "
            "without the heavy-lock wrapper (the 12,288 MB cap must apply)",
            file=sys.stderr,
        )
        return EXIT_USAGE
    try:
        cap_mb = read_cap_mb(os.environ)
        command = build_command(args.lib)
        peak, wall_s, return_code, start_load = measure(
            command,
            wrapper,
            cap_mb,
            args.interval,
            args.top,
        )
    except MeasureError as exc:
        print(f"measure_test_memory: {exc}", file=sys.stderr)
        return EXIT_USAGE
    print(f"Command: {wrapper} {' '.join(command)}")
    print(f"Cap: {cap_mb} MB (HEAVY_LOCK_RSS_LIMIT_MB)")
    print(f"Start load 1/5/15: {format_load(start_load)}")
    print()
    print(format_table(peak, wall_s, cap_mb))
    if args.json:
        print(json_record(peak, wall_s, cap_mb, start_load, command, return_code))
    if return_code != EXIT_OK:
        print(
            f"measure_test_memory: the measured command exited {return_code}",
            file=sys.stderr,
        )
    return return_code


if __name__ == "__main__":
    sys.exit(main())
