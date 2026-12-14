"""Unit cases for scripts/measure_test_memory.py (Issue #1353).

Every case works on synthetic ``ps -axo pid,ppid,rss,comm`` text. No real
process is measured and the heavy-lock wrapper is never started, so the suite is
safe to run next to other work. The pure functions under test are the process
tree walk, the RSS sum, the peak selection, the top-N rendering and the ratio to
the unchanged 12,288 MB cap.
"""

from __future__ import annotations

import importlib.util
import json
import sys
import unittest
from pathlib import Path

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


class WrapperGuardTest(unittest.TestCase):
    def test_a_missing_wrapper_stops_before_measuring(self) -> None:
        original = measure.DEFAULT_WRAPPER
        measure.DEFAULT_WRAPPER = Path("/nonexistent/with-heavy-lock")
        try:
            self.assertEqual(measure.main(["--lib"]), measure.EXIT_USAGE)
        finally:
            measure.DEFAULT_WRAPPER = original


if __name__ == "__main__":
    unittest.main()
