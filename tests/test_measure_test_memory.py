"""Unit cases for scripts/measure_test_memory.py (Issue #1353).

Every case works on synthetic ``ps -axo pid,ppid,rss,comm`` text or a fake
child and sampler. No real process is measured and the heavy-lock wrapper is
never started, so the suite is safe to run next to other work. The pure
functions under test are the process tree walk, the RSS sum, the per-stage
peak selection, the top-N rendering, the stage table and the ratio to the
unchanged 12,288 MB cap; the measurement loop itself is driven with mocked
``Popen``/``sampled_snapshot`` so a missing stage and a boundary-crossing
sample are covered without cargo.
"""

from __future__ import annotations

import contextlib
import importlib.util
import io
import json
import os
import shlex
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "measure_test_memory.py"

_SPEC = importlib.util.spec_from_file_location("measure_test_memory", SCRIPT)
assert _SPEC is not None and _SPEC.loader is not None
measure = importlib.util.module_from_spec(_SPEC)
# Register before execution: dataclasses resolves the module by name while the
# script's `from __future__ import annotations` strings are still in play.
sys.modules[_SPEC.name] = measure
_SPEC.loader.exec_module(measure)

# One root, two levels of descendants, a sibling, an unrelated process, a
# header and a truncated line. RSS values are kB, as `ps` prints them.
PS_SAMPLE = """\
  PID  PPID    RSS COMM
  100     1   1000 /usr/local/bin/root worker
  110   100  10240 /opt/tool/node
  111   110   2048 /opt/tool/next build
  112   100   4096 /opt/tool/rustc
  200     1  99999 /opt/tool/unrelated
  113   100   512
  bad   100   1024 /opt/tool/bad
"""


def sample(*rows: tuple[int, int, int, str]) -> dict[int, measure.Process]:
    return {
        pid: measure.Process(pid=pid, ppid=ppid, rss_kb=rss_kb, comm=comm)
        for pid, ppid, rss_kb, comm in rows
    }


def snapshot(*rows: tuple[int, int, int, str], root: int = 1, top: int = 5):
    return measure.tree_snapshot(sample(*rows), root, top)


def peak(total_kb: int, elapsed_s: float = 1.0, top=()) -> measure.Peak:
    return measure.Peak(
        total_kb=total_kb,
        elapsed_s=elapsed_s,
        count=len(top),
        top=tuple(top),
    )


def stage_result(
    name: str,
    total_kb: int,
    *,
    elapsed_s: float = 1.0,
    wall_s: float = 2.0,
    command=(),
) -> measure.StageResult:
    return measure.StageResult(
        name=name,
        command=tuple(command),
        peak=peak(total_kb, elapsed_s),
        wall_s=wall_s,
    )


def tree(total_kb: int) -> measure.TreeSnapshot:
    return measure.TreeSnapshot(total_kb=total_kb, count=1, top=())


class FakeChild:
    """A Popen stand-in whose poll ends the loop after ``iterations`` calls."""

    def __init__(self, iterations: int, return_code: int = 0, on_poll=None):
        self.pid = 4242
        self.return_code = return_code
        self.iterations = iterations
        self.polls = 0
        self.on_poll = on_poll
        self.terminated = False

    def poll(self):
        self.polls += 1
        done = self.polls >= self.iterations
        if not done and self.on_poll is not None:
            self.on_poll(self.polls)
        return self.return_code if done else None

    def wait(self, timeout=None):
        return self.return_code

    def terminate(self):
        self.terminated = True

    def kill(self):
        self.terminated = True


class ParsePsTest(unittest.TestCase):
    def test_header_and_truncated_line_are_skipped(self) -> None:
        processes = measure.parse_ps(PS_SAMPLE)
        self.assertEqual(sorted(processes), [100, 110, 111, 112, 200])

    def test_comm_keeps_the_rest_of_the_line(self) -> None:
        processes = measure.parse_ps(PS_SAMPLE)
        self.assertEqual(processes[111].comm, "/opt/tool/next build")
        self.assertEqual(processes[110].rss_kb, 10240)

    def test_empty_input_is_empty(self) -> None:
        self.assertEqual(measure.parse_ps(""), {})


class TreeTest(unittest.TestCase):
    def test_descendants_are_found_through_ppid(self) -> None:
        processes = measure.parse_ps(PS_SAMPLE)
        self.assertEqual(measure.tree_pids(processes, 100), {100, 110, 111, 112})
        self.assertEqual(measure.tree_pids(processes, 110), {110, 111})

    def test_unrelated_and_missing_roots_are_not_counted(self) -> None:
        processes = measure.parse_ps(PS_SAMPLE)
        self.assertNotIn(200, measure.tree_pids(processes, 100))
        self.assertEqual(measure.tree_pids(processes, 999), set())

    def test_snapshot_sums_the_tree_and_counts_it(self) -> None:
        result = snapshot((100, 1, 1000, "root"), (110, 100, 10240, "node"), root=100)
        self.assertEqual(result.total_kb, 11240)
        self.assertEqual(result.count, 2)

    def test_top_is_sorted_by_rss_and_honours_top_n(self) -> None:
        processes = measure.parse_ps(PS_SAMPLE)
        result = measure.tree_snapshot(processes, 100, 2)
        self.assertEqual([process.pid for process in result.top], [110, 112])
        self.assertEqual(result.total_kb, 17384)

    def test_top_n_zero_keeps_the_sum(self) -> None:
        processes = measure.parse_ps(PS_SAMPLE)
        result = measure.tree_snapshot(processes, 100, 0)
        self.assertEqual(result.total_kb, 17384)
        self.assertEqual(result.top, ())

    def test_a_cycle_terminates(self) -> None:
        cyclic = sample((5, 0, 10, "a"), (6, 5, 20, "b"), (7, 6, 30, "c"))
        cyclic[5] = measure.Process(pid=5, ppid=7, rss_kb=10, comm="a")
        self.assertEqual(measure.tree_pids(cyclic, 5), {5, 6, 7})


class PeakTrackerTest(unittest.TestCase):
    def test_keeps_the_largest_sum(self) -> None:
        tracker = measure.PeakTracker()
        tracker.observe(measure.TreeSnapshot(100, 1, ()), 1.0)
        tracker.observe(measure.TreeSnapshot(300, 2, ()), 2.0)
        tracker.observe(measure.TreeSnapshot(200, 1, ()), 3.0)
        self.assertIsNotNone(tracker.peak)
        assert tracker.peak is not None
        self.assertEqual((tracker.peak.total_kb, tracker.peak.elapsed_s), (300, 2.0))

    def test_a_tie_keeps_the_earlier_sample(self) -> None:
        tracker = measure.PeakTracker()
        tracker.observe(measure.TreeSnapshot(300, 2, ()), 1.0)
        tracker.observe(measure.TreeSnapshot(300, 3, ()), 2.0)
        assert tracker.peak is not None
        self.assertEqual(tracker.peak.elapsed_s, 1.0)

    def test_the_top_of_the_peak_sample_is_kept(self) -> None:
        processes = measure.parse_ps(PS_SAMPLE)
        tracker = measure.PeakTracker()
        tracker.observe(measure.tree_snapshot(processes, 100, 1), 1.0)
        assert tracker.peak is not None
        self.assertEqual([process.pid for process in tracker.peak.top], [110])


class CapTest(unittest.TestCase):
    def test_cap_percent_is_the_ratio_to_the_cap(self) -> None:
        self.assertEqual(measure.cap_percent(6144 * 1024, 12288), 50.0)
        self.assertEqual(measure.cap_percent(12288 * 1024, 12288), 100.0)

    def test_a_non_positive_cap_is_rejected(self) -> None:
        with self.assertRaises(ValueError):
            measure.cap_percent(1024, 0)

    def test_default_cap_matches_the_wrapper(self) -> None:
        self.assertEqual(measure.read_cap_mb({}), 12288)
        self.assertEqual(measure.read_cap_mb({"HEAVY_LOCK_RSS_LIMIT_MB": " "}), 12288)

    def test_the_wrapper_env_is_read(self) -> None:
        self.assertEqual(
            measure.read_cap_mb({"HEAVY_LOCK_RSS_LIMIT_MB": "8192"}), 8192
        )

    def test_a_bad_cap_is_an_error(self) -> None:
        for raw in ("abc", "0", "-1"):
            with self.assertRaises(measure.MeasureError):
                measure.read_cap_mb({"HEAVY_LOCK_RSS_LIMIT_MB": raw})


class RenderTest(unittest.TestCase):
    def test_top_uses_the_file_name_and_megabytes(self) -> None:
        processes = measure.parse_ps(PS_SAMPLE)
        rendered = measure.format_top([processes[111], processes[112]])
        self.assertEqual(rendered, "next build 2; rustc 4")

    def test_empty_top_renders_a_dash(self) -> None:
        self.assertEqual(measure.format_top([]), "-")

    def test_table_reports_wall_peak_time_count_and_ratio(self) -> None:
        processes = measure.parse_ps(PS_SAMPLE)
        worst = measure.Peak(
            total_kb=6144 * 1024,
            elapsed_s=42.25,
            count=7,
            top=(processes[110],),
        )
        table = measure.format_table(worst, 123.45, 12288)
        self.assertIn("| test | 123.5 | 6144 | 50.0% | 42.2 | 7 | node 10 |", table)

    def test_json_record_carries_the_same_numbers(self) -> None:
        processes = measure.parse_ps(PS_SAMPLE)
        worst = measure.Peak(
            total_kb=6144 * 1024,
            elapsed_s=42.25,
            count=7,
            top=(processes[110],),
        )
        record = json.loads(
            measure.json_record(
                worst,
                wall_s=123.45,
                cap_mb=12288,
                start_load=[1.5, 2.25, 3.0],
                command=["cargo", "test", "--lib"],
                return_code=0,
            )
        )
        self.assertEqual(record["peak_mb"], 6144)
        self.assertEqual(record["cap_percent"], 50.0)
        self.assertEqual(record["peak_t_s"], 42.2)
        self.assertEqual(record["wall_s"], 123.5)
        self.assertEqual(record["process_count"], 7)
        self.assertEqual(record["start_load"], [1.5, 2.25, 3.0])
        self.assertEqual(
            record["top_processes"], [{"comm": "node", "rss_mb": 10}]
        )
        self.assertEqual(record["command"], ["cargo", "test", "--lib"])
        self.assertEqual(record["exit_code"], 0)


class CommandTest(unittest.TestCase):
    def test_lib_runs_the_library_tests(self) -> None:
        self.assertEqual(measure.build_command(True), ["cargo", "test", "--lib"])

    def test_nextest_runs_all_targets(self) -> None:
        self.assertEqual(
            measure.build_command(False),
            ["cargo", "nextest", "run", "--all-targets"],
        )

    def test_the_two_targets_are_mutually_exclusive(self) -> None:
        for argv in (["--lib", "--nextest"], []):
            with self.assertRaises(SystemExit):
                measure.parse_args(argv)

    def test_top_and_interval_must_be_positive(self) -> None:
        for argv in (["--lib", "--top", "0"], ["--lib", "--interval", "0"]):
            with self.assertRaises(SystemExit):
                measure.parse_args(argv)

    def test_interval_must_be_finite(self) -> None:
        for value in ("nan", "inf", "-inf"):
            with self.assertRaises(SystemExit):
                measure.parse_args(["--lib", "--interval", value])


class StageTest(unittest.TestCase):
    def test_each_stage_keeps_its_own_peak(self) -> None:
        tracker = measure.StageTracker(("build", "test"))
        rustc = (measure.Process(1, 0, 1024, "rustc"),)
        node = (measure.Process(2, 1, 4096, "node"),)
        tracker.observe("build", measure.TreeSnapshot(8192 * 1024, 1, rustc), 10.0)
        tracker.observe("test", measure.TreeSnapshot(2048 * 1024, 1, node), 1.0)
        tracker.observe("test", measure.TreeSnapshot(9000 * 1024, 1, node), 2.0)
        build = tracker.peak("build")
        test = tracker.peak("test")
        assert build is not None and test is not None
        self.assertEqual(build.total_kb, 8192 * 1024)
        self.assertEqual(test.total_kb, 9000 * 1024)
        self.assertEqual((build.elapsed_s, test.elapsed_s), (10.0, 2.0))

    def test_an_unknown_stage_is_refused(self) -> None:
        tracker = measure.StageTracker(("build", "test"))
        with self.assertRaises(KeyError):
            tracker.observe("other", measure.TreeSnapshot(1, 1, ()), 1.0)

    def test_worst_case_is_the_larger_stage(self) -> None:
        build = stage_result("build", 8192 * 1024)
        test = stage_result("test", 2048 * 1024)
        self.assertIs(measure.worst_stage([build, test]), build)
        self.assertIs(measure.worst_stage([test, build]), build)

    def test_a_worst_case_tie_keeps_the_earlier_stage(self) -> None:
        build = stage_result("build", 4096 * 1024)
        test = stage_result("test", 4096 * 1024)
        self.assertIs(measure.worst_stage([build, test]), build)

    def test_an_empty_measurement_has_no_worst_case(self) -> None:
        with self.assertRaises(ValueError):
            measure.worst_stage([])


class StageCommandTest(unittest.TestCase):
    def test_the_build_stage_does_not_run_the_tests(self) -> None:
        self.assertEqual(
            measure.build_stage_command(True),
            ["cargo", "test", "--lib", "--no-run"],
        )
        self.assertEqual(
            measure.build_stage_command(False),
            ["cargo", "nextest", "run", "--all-targets", "--no-run"],
        )

    def test_the_script_builds_then_marks_then_execs_the_run(self) -> None:
        marker = Path("/tmp/stage-marker")
        script = measure.stage_script(True, marker)
        self.assertIn("cargo test --lib --no-run", script)
        self.assertIn("cargo test --lib", script)
        self.assertIn(": > /tmp/stage-marker", script)
        self.assertIn("exec cargo test --lib", script)
        self.assertLess(script.index("--no-run"), script.index(": >"))

    def test_the_nextest_script_uses_the_nextest_stages(self) -> None:
        script = measure.stage_script(False, Path("/tmp/stage-marker"))
        self.assertIn("cargo nextest run --all-targets --no-run", script)
        self.assertIn("exec cargo nextest run --all-targets", script)


class StageRenderTest(unittest.TestCase):
    def test_the_stage_table_has_one_row_per_stage(self) -> None:
        stages = [
            stage_result(
                "build",
                6144 * 1024,
                elapsed_s=10.0,
                wall_s=20.0,
                command=["cargo", "test", "--lib", "--no-run"],
            ),
            stage_result(
                "test",
                2048 * 1024,
                elapsed_s=3.0,
                wall_s=40.0,
                command=["cargo", "test", "--lib"],
            ),
        ]
        table = measure.format_stage_table(stages, 12288)
        self.assertIn("| stage | wall s | peak MB | cap % |", table)
        self.assertIn("| build | 20.0 | 6144 | 50.0% | 10.0 | 0 | - |", table)
        self.assertIn("| test | 40.0 | 2048 | 16.7% | 3.0 | 0 | - |", table)

    def test_the_worst_case_line_names_the_larger_stage(self) -> None:
        stages = [
            stage_result("build", 6144 * 1024),
            stage_result("test", 2048 * 1024),
        ]
        line = measure.format_worst_case(stages, 12288)
        self.assertEqual(line, "worst case: build 6144 MB (50.0% of 12288 MB)")

    def test_the_json_record_has_every_stage_and_the_worst_case(self) -> None:
        stages = [
            stage_result(
                "build",
                6144 * 1024,
                wall_s=20.0,
                command=["cargo", "test", "--lib", "--no-run"],
            ),
            stage_result(
                "test",
                2048 * 1024,
                wall_s=40.0,
                command=["cargo", "test", "--lib"],
            ),
        ]
        measurement = measure.Measurement(
            stages=tuple(stages),
            start_load=(1.0, 2.0, 3.0),
            exit_code=0,
        )
        record = json.loads(measure.json_record_stages(measurement, 12288))
        self.assertEqual(
            [entry["name"] for entry in record["stages"]], ["build", "test"]
        )
        self.assertEqual(
            [entry["peak_mb"] for entry in record["stages"]], [6144, 2048]
        )
        self.assertEqual(
            [entry["cap_percent"] for entry in record["stages"]], [50.0, 16.7]
        )
        self.assertEqual(record["worst"]["name"], "build")
        self.assertEqual(record["worst"]["peak_mb"], 6144)
        self.assertEqual(record["start_load"], [1.0, 2.0, 3.0])
        self.assertEqual(record["exit_code"], 0)


class MeasureStagesTest(unittest.TestCase):
    """Drive ``measure_stages`` with a fake child and sampler (no real cargo)."""

    def run_measure(self, sampler, child, captured=None):
        if captured is None:
            captured = {}

        def fake_popen(argv, env=None):
            tokens = shlex.split(argv[3])
            captured["marker"] = Path(tokens[tokens.index(">") + 1])
            captured["env"] = env
            return child

        with (
            mock.patch.object(
                measure.subprocess, "Popen", side_effect=fake_popen
            ),
            mock.patch.object(
                measure, "sampled_snapshot", side_effect=sampler
            ),
            mock.patch.object(measure.time, "sleep", return_value=None),
        ):
            result = measure.measure_stages(
                True, Path("/fake/with-heavy-lock"), 0.0, 3
            )
        return result, captured

    def test_both_stages_are_sampled_separately(self) -> None:
        captured = {}
        samples = iter([tree(1024 * 1024), tree(2048 * 1024)])

        def sampler(pid, top_n):
            return next(samples)

        def on_poll(polls):
            if polls == 1:
                captured["marker"].touch()

        child = FakeChild(iterations=2, on_poll=on_poll)
        result, run_captured = self.run_measure(sampler, child, captured)
        self.assertEqual([stage.name for stage in result.stages], ["build", "test"])
        self.assertEqual(result.stages[0].peak.total_kb, 1024 * 1024)
        self.assertEqual(result.stages[1].peak.total_kb, 2048 * 1024)
        self.assertEqual(result.exit_code, 0)
        self.assertEqual(run_captured["env"]["HEAVY_LOCK_CLASS"], "cargo")

    def test_a_test_stage_with_no_valid_sample_is_an_error(self) -> None:
        def sampler(pid, top_n):
            return tree(1024 * 1024)

        child = FakeChild(iterations=1)
        with self.assertRaises(measure.MeasureError) as caught:
            self.run_measure(sampler, child)
        self.assertIn("test", str(caught.exception))
        self.assertIn("--interval", str(caught.exception))

    def test_a_warm_build_with_no_valid_sample_is_an_error(self) -> None:
        captured = {}

        def sampler(pid, top_n):
            captured["marker"].touch()
            return tree(2048 * 1024)

        child = FakeChild(iterations=1)
        with self.assertRaises(measure.MeasureError) as caught:
            self.run_measure(sampler, child, captured)
        self.assertIn("build", str(caught.exception))

    def test_a_boundary_crossing_sample_never_reaches_the_build_peak(self) -> None:
        captured = {}
        calls = {"count": 0}

        def sampler(pid, top_n):
            calls["count"] += 1
            if calls["count"] == 1:
                return tree(1024 * 1024)
            if calls["count"] == 2:
                captured["marker"].touch()
                return tree(9000 * 1024)
            return tree(3000 * 1024)

        child = FakeChild(iterations=2)
        result, _ = self.run_measure(sampler, child, captured)
        build = next(stage for stage in result.stages if stage.name == "build")
        test = next(stage for stage in result.stages if stage.name == "test")
        self.assertEqual(build.peak.total_kb, 1024 * 1024)
        self.assertEqual(test.peak.total_kb, 3000 * 1024)


class SampledSnapshotTest(unittest.TestCase):
    def test_a_ps_failure_is_a_measure_error(self) -> None:
        completed = subprocess.CompletedProcess(
            args=["ps"], returncode=1, stdout="", stderr="ps broke"
        )
        with mock.patch.object(measure.subprocess, "run", return_value=completed):
            with self.assertRaises(measure.MeasureError) as caught:
                measure.sampled_snapshot(1, 1)
        self.assertIn("ps failed", str(caught.exception))


class ReturnCodeTest(unittest.TestCase):
    def test_a_signal_death_is_128_plus_the_signal(self) -> None:
        self.assertEqual(measure.normalize_return_code(-15), 143)
        self.assertEqual(measure.normalize_return_code(-9), 137)

    def test_an_exit_code_is_unchanged(self) -> None:
        for code in (0, 2, 101, 137):
            self.assertEqual(measure.normalize_return_code(code), code)


class WrapperPathTest(unittest.TestCase):
    def test_the_default_path_is_used_when_unset_or_empty(self) -> None:
        self.assertEqual(measure.wrapper_path({}), measure.DEFAULT_WRAPPER)
        self.assertEqual(
            measure.wrapper_path({"COMMANDAGENT_HEAVY_LOCK": " "}),
            measure.DEFAULT_WRAPPER,
        )

    def test_the_opt_in_variable_names_the_wrapper(self) -> None:
        self.assertEqual(
            measure.wrapper_path({"COMMANDAGENT_HEAVY_LOCK": "/tmp/lock"}),
            Path("/tmp/lock"),
        )


class MainTest(unittest.TestCase):
    def measurement(self, *, exit_code=0, missing=(), test_started=True):
        return measure.Measurement(
            stages=(
                stage_result("build", 1024 * 1024),
                stage_result("test", 2048 * 1024),
            ),
            start_load=(1.0, 2.0, 3.0),
            exit_code=exit_code,
            missing_stages=tuple(missing),
            test_started=test_started,
        )

    def run_main(self, argv, measurement=None, error=None):
        stdout = io.StringIO()
        stderr = io.StringIO()
        with tempfile.TemporaryDirectory() as temp_dir:
            wrapper = Path(temp_dir) / "with-heavy-lock"
            wrapper.write_text("#!/bin/sh\n", encoding="utf-8")
            wrapper.chmod(0o755)
            stack = contextlib.ExitStack()
            with stack:
                stack.enter_context(
                    mock.patch.dict(
                        os.environ, {"COMMANDAGENT_HEAVY_LOCK": str(wrapper)}
                    )
                )
                stack.enter_context(
                    mock.patch.object(measure, "read_cap_mb", return_value=12288)
                )
                stack.enter_context(contextlib.redirect_stdout(stdout))
                stack.enter_context(contextlib.redirect_stderr(stderr))
                if error is not None:
                    stack.enter_context(
                        mock.patch.object(
                            measure, "measure_stages", side_effect=error
                        )
                    )
                else:
                    stack.enter_context(
                        mock.patch.object(
                            measure, "measure_stages", return_value=measurement
                        )
                    )
                return_code = measure.main(argv)
        return return_code, stdout.getvalue(), stderr.getvalue()

    def test_the_command_exit_code_is_propagated(self) -> None:
        for code in (101, 137):
            return_code, _, _ = self.run_main(
                ["--lib"], measurement=self.measurement(exit_code=code)
            )
            self.assertEqual(return_code, code)

    def test_a_measure_error_is_exit_2(self) -> None:
        return_code, _, stderr = self.run_main(
            ["--lib"], error=measure.MeasureError("boom")
        )
        self.assertEqual(return_code, 2)
        self.assertIn("boom", stderr)

    def test_a_missing_stage_is_reported_next_to_the_command_code(self) -> None:
        return_code, _, stderr = self.run_main(
            ["--lib"],
            measurement=self.measurement(
                exit_code=137, missing=("test",), test_started=False
            ),
        )
        self.assertEqual(return_code, 137)
        self.assertIn("stage not measured: test", stderr)

    def test_json_lists_every_stage(self) -> None:
        _, stdout, _ = self.run_main(
            ["--lib", "--json"], measurement=self.measurement()
        )
        record = json.loads(stdout.strip().splitlines()[-1])
        self.assertEqual(
            [entry["name"] for entry in record["stages"]], ["build", "test"]
        )
        self.assertEqual(record["worst"]["name"], "test")
        self.assertEqual(record["missing_stages"], [])


class WrapperGuardTest(unittest.TestCase):
    def test_a_missing_wrapper_stops_before_measuring(self) -> None:
        # Pin the opt-in variable to empty: a value inherited from the
        # environment would override DEFAULT_WRAPPER and launch that wrapper.
        with (
            mock.patch.dict(os.environ, {"COMMANDAGENT_HEAVY_LOCK": ""}),
            mock.patch.object(
                measure, "DEFAULT_WRAPPER", Path("/nonexistent/with-heavy-lock")
            ),
            mock.patch.object(measure, "measure_stages") as measure_stages,
        ):
            self.assertEqual(measure.main(["--lib"]), measure.EXIT_USAGE)
            measure_stages.assert_not_called()


if __name__ == "__main__":
    unittest.main()
