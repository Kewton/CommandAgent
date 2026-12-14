#!/usr/bin/env python3
"""Measure the test-stage memory peak under the heavy-lock wrapper (Issue #1353).

An on-demand measurement, not a gate. A parent-side sampler polls the whole
process tree of the measured command every 0.5 s and sums resident set size.
It reports each stage's worst-case peak, the processes at the peak, the wall
time and the ratio to the unchanged 12,288 MB process-tree cap, plus the
overall worst case. The script only reads the cap; the wrapper enforces it.

Measured stages, each with its own sampler, so a compile peak is never
reported as a test peak:

* build -- ``cargo test --lib --no-run`` (``--nextest``:
  ``cargo nextest run --all-targets --no-run``).
* test -- the run the build stage prepared, ``cargo test --lib``
  (``--nextest``: ``cargo nextest run --all-targets``).

Both stages run inside one
``/Volumes/SSD_NX/tmp/heavy-lock/with-heavy-lock`` session, so the lock is
taken once and not released between the stages. The wrapper's cargo class
still allows one other cargo slot to run elsewhere, so start the measurement
when the host is otherwise quiet. The wrapper wraps
``sh -c 'build && marker && exec test'`` and the parent sampler switches
trackers when the marker appears; a sample that crosses the boundary is
dropped and taken again, and each stage's wall time carries up to one sampling
interval of boundary error. The wrapper runs in its cargo class
(``HEAVY_LOCK_CLASS=cargo``) so the cargo test runner's nested
``with-cargo-slot`` does not wait for the exclusive lock, and the wrapper's
process-tree limit still applies. A missing wrapper is an error, not a reason
to measure without it. The path can be pointed elsewhere only through
``COMMANDAGENT_HEAVY_LOCK`` (the same opt-in variable
``scripts/verify-rust-tests.sh`` uses); the default path above is never
changed.

A stage with no valid sample is an error (exit 2) when the command itself
succeeded; naming the stage beats silently reporting only the other one. A
short stage can be sampled more often with ``--interval``.

The cap is read from ``HEAVY_LOCK_RSS_LIMIT_MB`` for the report only; the
wrapper applies the same variable. This script never raises or removes the cap
and never writes gate configuration.

Exit codes:

* ``0`` -- the measured command succeeded and both stages were sampled.
* ``2`` -- usage, missing wrapper, sampler error, or a stage that produced no
  valid sample while the command succeeded (nothing was measured for it).
* any other value -- the measured command's exit code, including 137 when the
  wrapper stopped it for exceeding the cap. A command killed by a signal is
  reported as 128 plus the signal number.

Examples::

    python3 scripts/measure_test_memory.py --lib
    python3 scripts/measure_test_memory.py --nextest --json
"""

from __future__ import annotations

import argparse
import json
import math
import os
import shlex
import subprocess
import sys
import tempfile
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
STAGE_BUILD = "build"
STAGE_TEST = "test"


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
    """The worst-case sample of one measurement stage."""

    total_kb: int
    elapsed_s: float
    count: int
    top: tuple[Process, ...]


@dataclass(frozen=True)
class StageResult:
    """One measured stage: its command, peak and wall time."""

    name: str
    command: tuple[str, ...]
    peak: Peak
    wall_s: float


@dataclass(frozen=True)
class Measurement:
    """The measured stages, the start load and the wrapper's exit code.

    ``missing_stages`` names a stage that produced no positive RSS sample;
    ``test_started`` says whether the build stage reached the marker, which
    changes the wording of that report.
    """

    stages: tuple[StageResult, ...]
    start_load: tuple[float, ...]
    exit_code: int
    missing_stages: tuple[str, ...] = ()
    test_started: bool = False


def normalize_return_code(return_code: int) -> int:
    """Report a signal death as 128 plus the signal number."""
    return 128 - return_code if return_code < 0 else return_code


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


class StageTracker:
    """One independent peak per stage, so the two stages never mix."""

    def __init__(self, names: Sequence[str]) -> None:
        self._peaks = {name: PeakTracker() for name in names}

    def observe(self, name: str, snapshot: TreeSnapshot, elapsed_s: float) -> None:
        if name not in self._peaks:
            raise KeyError(f"unknown stage {name!r}")
        self._peaks[name].observe(snapshot, elapsed_s)

    def peak(self, name: str) -> Peak | None:
        return self._peaks[name].peak


def worst_stage(stages: Sequence[StageResult]) -> StageResult:
    """The stage with the largest peak; ties keep the earlier stage."""
    if not stages:
        raise ValueError("at least one stage is required")
    return max(stages, key=lambda stage: stage.peak.total_kb)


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


def wrapper_path(environ: Mapping[str, str]) -> Path:
    """The wrapper path; only ``COMMANDAGENT_HEAVY_LOCK`` may override it."""
    override = environ.get("COMMANDAGENT_HEAVY_LOCK", "").strip()
    return Path(override) if override else DEFAULT_WRAPPER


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


def format_stage_table(stages: Sequence[StageResult], cap_mb: int) -> str:
    """Render one perf-notes-style markdown row per measured stage."""
    header = (
        "| stage | wall s | peak MB | cap % | t s | n | top processes at peak (MB) |\n"
        "| --- | ---: | ---: | ---: | ---: | ---: | --- |"
    )
    rows = [
        f"| {stage.name} | {stage.wall_s:.1f} | "
        f"{round(kb_to_mb(stage.peak.total_kb))} | "
        f"{cap_percent(stage.peak.total_kb, cap_mb):.1f}% | "
        f"{stage.peak.elapsed_s:.1f} | {stage.peak.count} | "
        f"{format_top(stage.peak.top)} |"
        for stage in stages
    ]
    return "\n".join([header, *rows])


def format_worst_case(stages: Sequence[StageResult], cap_mb: int) -> str:
    """Render the overall worst-case peak on one line."""
    worst = worst_stage(stages)
    percent = cap_percent(worst.peak.total_kb, cap_mb)
    peak_mb = round(kb_to_mb(worst.peak.total_kb))
    return (
        f"worst case: {worst.name} {peak_mb} MB "
        f"({percent:.1f}% of {cap_mb} MB)"
    )


def build_command(lib: bool) -> list[str]:
    """The test-stage command: run what the build stage prepared."""
    if lib:
        return ["cargo", "test", "--lib"]
    return ["cargo", "nextest", "run", "--all-targets"]


def build_stage_command(lib: bool) -> list[str]:
    """The build-stage command: compile without running the tests."""
    return [*build_command(lib), "--no-run"]


def stage_script(lib: bool, marker: Path) -> str:
    """The ``sh -c`` script: build, write the stage marker, then exec the run.

    One wrapper session covers both stages; the marker is how the parent
    sampler knows that the build stage ended and the test stage began.
    """
    build = shlex.join(build_stage_command(lib))
    run = shlex.join(build_command(lib))
    return f"{build} && : > {shlex.quote(str(marker))} && exec {run}"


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


def stage_not_measured_message(missing: Sequence[str], test_started: bool) -> str:
    """Name every stage that produced no valid sample, with its reason."""
    reasons: list[str] = []
    for name in missing:
        if name == STAGE_BUILD:
            reason = (
                "no valid sample before the test stage started"
                if test_started
                else "no valid sample before the command exited"
            )
        else:
            reason = (
                "no valid sample while it ran"
                if test_started
                else "the test stage did not start"
            )
        reasons.append(f"{name} ({reason})")
    return (
        "stage not measured: "
        + ", ".join(reasons)
        + "; lower --interval to sample a short stage"
    )


def measure_stages(
    lib: bool,
    wrapper: Path,
    interval_s: float,
    top_n: int,
) -> Measurement:
    """Run the build and test stages under one wrapper session and sample both.

    The wrapper holds one cargo slot for the whole ``sh -c`` script, so the
    lock is not released between the stages (another cargo-class slot can
    still run elsewhere). The parent sampler switches trackers when the stage
    marker appears. If the marker appears while ``ps`` runs, that sample can
    mix the two stages, so it is dropped and taken again; each stage's wall
    time therefore carries up to one sampling interval of boundary error.
    """
    environment = dict(os.environ)
    # The wrapper's cargo class takes a cargo slot; the exclusive class would
    # wait for the nested with-cargo-slot and deadlock the measured command.
    environment["HEAVY_LOCK_CLASS"] = "cargo"
    start_load = tuple(os.getloadavg())
    with tempfile.TemporaryDirectory(prefix="measure-test-memory-") as temp_dir:
        marker = Path(temp_dir) / "test-stage"
        script = stage_script(lib, marker)
        start = time.monotonic()
        try:
            child = subprocess.Popen(
                [str(wrapper), "sh", "-c", script],
                env=environment,
            )
        except OSError as exc:
            raise MeasureError(f"could not start {wrapper}: {exc}") from exc
        tracker = StageTracker((STAGE_BUILD, STAGE_TEST))
        build_wall: float | None = None
        stage: str = STAGE_BUILD
        stage_start = 0.0
        try:
            while True:
                now = time.monotonic() - start
                marker_before = marker.exists()
                if stage == STAGE_BUILD and marker_before:
                    stage = STAGE_TEST
                    build_wall = now
                    stage_start = now
                snapshot = sampled_snapshot(child.pid, top_n)
                if not marker_before and marker.exists():
                    # The build stage ended while ps ran, so this sample can
                    # hold test-stage processes. Drop it and take one clean
                    # sample in the stage the marker now names.
                    now = time.monotonic() - start
                    stage = STAGE_TEST
                    build_wall = now
                    stage_start = now
                    snapshot = sampled_snapshot(child.pid, top_n)
                tracker.observe(stage, snapshot, now - stage_start)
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
        total_wall = time.monotonic() - start
        return_code = normalize_return_code(child.wait())
    test_started = build_wall is not None
    if build_wall is None:
        build_wall = total_wall
    stages: list[StageResult] = []
    missing: list[str] = []
    build_peak = tracker.peak(STAGE_BUILD)
    if build_peak is not None and build_peak.total_kb > 0:
        stages.append(
            StageResult(
                name=STAGE_BUILD,
                command=tuple(build_stage_command(lib)),
                peak=build_peak,
                wall_s=build_wall,
            )
        )
    else:
        missing.append(STAGE_BUILD)
    test_peak = tracker.peak(STAGE_TEST)
    if test_peak is not None and test_peak.total_kb > 0:
        stages.append(
            StageResult(
                name=STAGE_TEST,
                command=tuple(build_command(lib)),
                peak=test_peak,
                wall_s=total_wall - build_wall,
            )
        )
    else:
        missing.append(STAGE_TEST)
    if missing and return_code == EXIT_OK:
        raise MeasureError(stage_not_measured_message(missing, test_started))
    return Measurement(
        stages=tuple(stages),
        start_load=start_load,
        exit_code=return_code,
        missing_stages=tuple(missing),
        test_started=test_started,
    )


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


def json_record_stages(measurement: Measurement, cap_mb: int) -> str:
    """Serialize every stage and the overall worst case as one JSON line."""
    worst = worst_stage(measurement.stages)
    record = {
        "cap_mb": cap_mb,
        "exit_code": measurement.exit_code,
        "missing_stages": list(measurement.missing_stages),
        "stages": [
            {
                "cap_percent": round(
                    cap_percent(stage.peak.total_kb, cap_mb), 1
                ),
                "command": list(stage.command),
                "name": stage.name,
                "peak_mb": round(kb_to_mb(stage.peak.total_kb)),
                "peak_t_s": round(stage.peak.elapsed_s, 1),
                "process_count": stage.peak.count,
                "top_processes": [
                    {
                        "comm": process_name(process),
                        "rss_mb": round(kb_to_mb(process.rss_kb)),
                    }
                    for process in stage.peak.top
                ],
                "wall_s": round(stage.wall_s, 1),
            }
            for stage in measurement.stages
        ],
        "start_load": [round(load, 2) for load in measurement.start_load],
        "worst": {
            "cap_percent": round(cap_percent(worst.peak.total_kb, cap_mb), 1),
            "name": worst.name,
            "peak_mb": round(kb_to_mb(worst.peak.total_kb)),
        },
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
    if not math.isfinite(args.interval) or args.interval <= 0:
        parser.error("--interval must be a finite positive number")
    return args


def main(argv: Sequence[str] | None = None) -> int:
    args = parse_args(sys.argv[1:] if argv is None else argv)
    wrapper = wrapper_path(os.environ)
    if not wrapper.is_file():
        print(
            f"measure_test_memory: {wrapper} is missing; refusing to measure "
            "without the heavy-lock wrapper (the 12,288 MB cap must apply)",
            file=sys.stderr,
        )
        return EXIT_USAGE
    try:
        cap_mb = read_cap_mb(os.environ)
        measurement = measure_stages(
            args.lib,
            wrapper,
            args.interval,
            args.top,
        )
    except MeasureError as exc:
        print(f"measure_test_memory: {exc}", file=sys.stderr)
        return EXIT_USAGE
    if measurement.stages:
        print(
            "Command: "
            f"{wrapper} sh -c '{shlex.join(build_stage_command(args.lib))} "
            f"&& : > <marker> && exec {shlex.join(build_command(args.lib))}'"
        )
        print(f"Cap: {cap_mb} MB (HEAVY_LOCK_RSS_LIMIT_MB)")
        print(f"Start load 1/5/15: {format_load(measurement.start_load)}")
        print()
        print(format_stage_table(measurement.stages, cap_mb))
        print()
        print(format_worst_case(measurement.stages, cap_mb))
        if args.json:
            print(json_record_stages(measurement, cap_mb))
    if measurement.missing_stages:
        print(
            "measure_test_memory: "
            + stage_not_measured_message(
                measurement.missing_stages, measurement.test_started
            ),
            file=sys.stderr,
        )
    if measurement.exit_code != EXIT_OK:
        print(
            "measure_test_memory: the measured command exited "
            f"{measurement.exit_code}",
            file=sys.stderr,
        )
    return measurement.exit_code


if __name__ == "__main__":
    sys.exit(main())
