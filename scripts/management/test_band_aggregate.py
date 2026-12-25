#!/usr/bin/env python3
"""Focused regression tests for the intent-aware capability-band aggregator."""

from __future__ import annotations

import hashlib
import io
import json
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stderr
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

import band_aggregate as band

DIRECTIVE_BASE_SUITE = "scripts/management/bench/suites/cli-create-luna.toml"
DIRECTIVE_ROUND1_SCRIPT = (
    "scripts/management/bench/directives/cli-c3-bon0/round-1.txt"
)
ZERO_SHA256 = "0" * 64


def directive_suite_toml(*, base_sha256: str, round1_script: str) -> str:
    return (
        "[directive_suite]\n"
        'schema_version = "commandagent.eval.directive-suite/v0"\n'
        'id = "cli-c3-bon0"\n'
        'status = "registered_unexecuted"\n'
        'profile = "cli"\n'
        'intent = "create"\n'
        f'base_suite = "{DIRECTIVE_BASE_SUITE}"\n'
        f'base_suite_sha256 = "{base_sha256}"\n'
        'measurement_plan = "BoN-0"\n'
        'target_atom = "cli_output_claims"\n'
        'target_anchor = "cli.readme.observed_stdout"\n'
        "max_rounds = 3\n"
        "\n"
        "[[rounds]]\n"
        "round = 1\n"
        f'script = "{round1_script}"\n'
        f'sha256 = "{ZERO_SHA256}"\n'
        "\n"
        "[[rounds]]\n"
        "round = 2\n"
        'script = "scripts/management/bench/directives/cli-c3-bon0/round-2.txt"\n'
        f'sha256 = "{ZERO_SHA256}"\n'
        "\n"
        "[[rounds]]\n"
        "round = 3\n"
        'script = "scripts/management/bench/directives/cli-c3-bon0/round-3.txt"\n'
        f'sha256 = "{ZERO_SHA256}"\n'
    )


def real_base_suite_sha256() -> str:
    return hashlib.sha256((band.ROOT / DIRECTIVE_BASE_SUITE).read_bytes()).hexdigest()


def bon_settlement_document(*, local_full: int = 1) -> dict[str, object]:
    return {
        "schema_version": "commandagent.bon-validation-settlement/v0",
        "recorded_at": "2026-08-04T23:59:59+09:00",
        "status": "issue_detected",
        "luna_campaigns": 4,
        "validation_results": {
            "luna_probability": {
                "status": "closed_without_follow_up_sampling",
                "full_count": 4,
                "trials": 42,
                "restart_full_counts": [1, 0, 0, 0],
                "dispersion_decision": "underdispersed",
            },
            "gemma_negative_control": {
                "status": "complete",
                "full_count": 0,
                "trials": 6,
            },
            "local_breakout": {
                "status": "complete",
                "full_count": local_full,
                "trials": 6,
                "predictive_full_count_band": [0, 3],
                "duration_seconds_total": 123,
            },
            "quality_audit": {
                "status": "complete",
                "artifacts": 4,
                "score_vectors_all_pass": "4/4",
                "c3_claims_matched": "9/9",
                "tree_diversity": "4/4",
                "statistical_claim": False,
            },
        },
        "selection_accounting": {
            "campaigns": 5,
            "oracle_at_6": "2/5",
            "selector_at_6": "2/5",
            "conditional_full_recovery": "2/2",
            "campaigns_with_zero_selection_gap": "5/5",
            "selection_gap_mean": 0.0,
        },
        "diversity": {
            "luna": {
                "tree_diversity": "30/30",
                "non_empty_trees": "29/30",
            },
            "gemma_negative_control": {
                "tree_diversity": "6/6",
                "non_empty_trees": "6/6",
            },
            "local_breakout": {
                "tree_diversity": "6/6",
                "non_empty_trees": "6/6",
            },
            "quality_audit": {
                "tree_diversity": "4/4",
                "non_empty_trees": "4/4",
            },
        },
        "incidents": [
            {"id": "non_deterministic_build_instrument"},
            {"id": "point_rate_prediction_band"},
        ],
        "adjudicator_corrections": ["3.4/4 -> 2.69/4", "intermediate arithmetic"],
        "bon1_adjudication": {
            "decision": "split_go_no_go",
            "go": ["earned-only run-end selector"],
            "no_go": ["prediction and pruning"],
            "requirements": ["cell-specific denominator and uncertainty"],
        },
    }


class FullMeaningLabelTests(unittest.TestCase):
    def test_every_profile_band_has_one_transparent_full_label(self) -> None:
        self.assertEqual(
            set(band.FULL_MEANING_LABELS),
            {"nextjs", "data", "fix", "investigation", "cli", "ingest"},
        )
        for profile, meaning in band.FULL_MEANING_LABELS.items():
            with self.subTest(profile=profile):
                self.assertIn("testimony", meaning.lower())
                self.assertEqual(
                    band.full_meaning_label(profile),
                    f"- Full meaning label: {meaning}",
                )


class ScoreAxisTests(unittest.TestCase):

    def test_scripted_cli_suite_is_three_rounds_and_exactly_pinned(self) -> None:
        suite = band.load_scripted_directive_suite()
        self.assertEqual(suite["status"], "registered_unexecuted")
        self.assertEqual(suite["measurement_plan"], "BoN-0")
        self.assertEqual(suite["max_rounds"], 3)
        self.assertEqual([item["round"] for item in suite["rounds"]], [1, 2, 3])
        self.assertRegex(suite["manifest_sha256"], r"^[0-9a-f]{64}$")

    def test_scripted_cli_suite_manifest_matches_registered_old_spelling(self) -> None:
        registered = (
            "e11892cf229dd12486339e853ed412fb8443ef7707131d183b83c768beff3b8b"
        )
        copied = band.CLI_SCRIPTED_DIRECTIVE_SUITE.read_bytes()
        old_spelling = copied.replace(
            b"scripts/management/bench/",
            b"workspace/management/bench/",
        )
        self.assertEqual(hashlib.sha256(old_spelling).hexdigest(), registered)
        self.assertEqual(
            band.load_scripted_directive_suite()["manifest_sha256"], registered
        )

    def test_directive_suite_pin_mismatch_aborts(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            path = Path(td) / "directive-suite.toml"
            path.write_text(
                directive_suite_toml(
                    base_sha256=ZERO_SHA256,
                    round1_script=DIRECTIVE_ROUND1_SCRIPT,
                ),
                encoding="utf-8",
            )
            with self.assertRaisesRegex(AssertionError, "directive suite pin mismatch"):
                band.load_scripted_directive_suite(path)

    def test_directive_suite_pin_format_is_validated(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            path = Path(td) / "directive-suite.toml"
            path.write_text(
                directive_suite_toml(
                    base_sha256="not-a-sha256",
                    round1_script=DIRECTIVE_ROUND1_SCRIPT,
                ),
                encoding="utf-8",
            )
            with self.assertRaisesRegex(AssertionError, "invalid SHA-256 pin"):
                band.load_scripted_directive_suite(path)

    def test_directive_suite_rejects_parent_relative_path(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            path = Path(td) / "directive-suite.toml"
            path.write_text(
                directive_suite_toml(
                    base_sha256=real_base_suite_sha256(),
                    round1_script="../escape-round-1.txt",
                ),
                encoding="utf-8",
            )
            with self.assertRaisesRegex(AssertionError, "escapes the repository"):
                band.load_scripted_directive_suite(path)

    def test_directive_suite_pin_check_survives_optimization(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            path = Path(td) / "directive-suite.toml"
            path.write_text(
                directive_suite_toml(
                    base_sha256=ZERO_SHA256,
                    round1_script=DIRECTIVE_ROUND1_SCRIPT,
                ),
                encoding="utf-8",
            )
            scripts_dir = Path(band.__file__).resolve().parent
            code = (
                "import sys\n"
                f"sys.path.insert(0, {str(scripts_dir)!r})\n"
                "from pathlib import Path\n"
                "import band_aggregate\n"
                f"band_aggregate.load_scripted_directive_suite(Path({str(path)!r}))\n"
            )
            completed = subprocess.run(
                [sys.executable, "-O", "-c", code],
                capture_output=True,
                text=True,
            )
        self.assertNotEqual(completed.returncode, 0)
        self.assertIn("directive suite pin mismatch", completed.stderr)

    def test_bon_six_is_a_separate_pending_configuration(self) -> None:
        self.assertEqual(
            band.cli_bon_band_rows(None),
            [
                [
                    "bon:6",
                    "filter",
                    "6",
                    "registered; unexecuted",
                    "pending",
                    "pending",
                    "pending",
                    "N/A",
                    "N/A",
                    "N/A",
                    "N/A",
                    "N/A",
                    "N/A",
                    "pending",
                    "pending",
                    "pending",
                ]
            ],
        )

    def test_bon_status_transitions_only_from_settlement(self) -> None:
        result = {"summary": {"runs": 6}}
        self.assertEqual(
            band.cli_bon_validation_status(result, None),
            "機構実証済み・統計検証未了(n=1)",
        )
        self.assertEqual(
            band.cli_bon_validation_status(
                result,
                {
                    "schema_version": "commandagent.bon-validation-settlement/v0",
                    "status": "validation_complete",
                    "luna_campaigns": 4,
                },
            ),
            "機構実証済み・統計検証完了(n=4)",
        )
        self.assertEqual(
            band.cli_bon_validation_status(
                result,
                {
                    "schema_version": "commandagent.bon-validation-settlement/v0",
                    "status": "issue_detected",
                    "luna_campaigns": 4,
                },
            ),
            "機構実証済み・統計検証で問題検出(n=4)",
        )

    def test_bon_loader_rejects_identity_mismatch(self) -> None:
        fixture = {
            "schema_version": "commandagent.bon-selection/v0",
            "valid_measurement": True,
            "definition": {
                "configuration": "bon:6",
                "independent_workspaces": True,
                "prediction": False,
                "pruning": False,
                "repair_connected": False,
                "single_goal": "filter",
            },
            "summary": {"runs": 6},
            "selection": {"repair_connected": False},
            "identity": {"all_equal": False},
        }
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "bon-selection.json"
            path.write_text(json.dumps(fixture), encoding="utf-8")
            with self.assertRaisesRegex(AssertionError, "invalid BoN measurement"):
                band.load_cli_bon_result(path)

    def test_bon_settlement_requires_all_validation_and_accounting_fields(
        self,
    ) -> None:
        fixture = bon_settlement_document()
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "settlement.json"
            path.write_text(json.dumps(fixture), encoding="utf-8")
            self.assertEqual(band.load_cli_bon_settlement(path), fixture)
            del fixture["selection_accounting"]
            path.write_text(json.dumps(fixture), encoding="utf-8")
            with self.assertRaisesRegex(AssertionError, "fields incomplete"):
                band.load_cli_bon_settlement(path)

    def test_bon_settlement_renders_cli_and_nextjs_configuration_bands(self) -> None:
        settlement = bon_settlement_document(local_full=2)
        cli_lines: list[str] = []
        band.append_cli_bon_band(cli_lines, None, settlement)
        cli_summary = "\n".join(cli_lines)
        self.assertIn("## BoN validation settlement", cli_summary)
        self.assertIn("Oracle@6 `2/5`", cli_summary)
        self.assertIn("nextjs Breakout × qwen35 × bon:6", cli_summary)
        nextjs_lines: list[str] = []
        band.append_nextjs_bon_band(nextjs_lines, settlement)
        nextjs_summary = "\n".join(nextjs_lines)
        self.assertIn("| bon:6 | Breakout", nextjs_summary)
        self.assertIn("| 6 | 2 | 0..3 (Beta-binomial 95%)", nextjs_summary)

    def test_nextjs_bon_append_is_idempotent_and_preserves_legacy_bytes(self) -> None:
        settlement = bon_settlement_document(local_full=2)
        legacy = "# frozen historical band\n\nlegacy bytes\n"
        expected_hash = __import__("hashlib").sha256(legacy.encode()).hexdigest()
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "band.md"
            path.write_text(legacy, encoding="utf-8")
            first = band.build_nextjs_bon_settlement_summary(
                settlement, path, expected_hash
            )
            path.write_text(first, encoding="utf-8")
            second = band.build_nextjs_bon_settlement_summary(
                settlement, path, expected_hash
            )
        self.assertEqual(first, second)
        self.assertTrue(first.startswith(legacy))
        self.assertIn("| bon:6 | Breakout", first)

    def test_nextjs_bon_append_rejects_legacy_byte_drift(self) -> None:
        settlement = bon_settlement_document()
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "band.md"
            path.write_text("changed\n", encoding="utf-8")
            with self.assertRaisesRegex(AssertionError, "bytes drifted"):
                band.build_nextjs_bon_settlement_summary(
                    settlement, path, "0" * 64
                )


def data_record(
    *,
    family: str,
    set_id: str,
    assurance: str = "failed",
    final_acceptance: str = "not_checked",
    goal: str = "test goal",
    evidence_dir: Path | None = None,
) -> band.DataRunRecord:
    return band.DataRunRecord(
        set_id=set_id,
        record_dir=set_id,
        run_name=f"{family}-run",
        planner=band.DATA_PLANNER,
        executor="executor",
        preset="profile",
        goal=goal,
        family=family,
        final_acceptance=final_acceptance,
        assurance=assurance,
        failure_class="test_failure",
        duration_seconds=10,
        source="test",
        intent="create",
        evidence_dir=evidence_dir,
    )


class DataFamilyBandTests(unittest.TestCase):
    def test_goal_family_classification(self) -> None:
        self.assertEqual(
            band.classify_data_family("月次の売上合計・前月比（%）を計算する"),
            "timeseries",
        )
        self.assertEqual(
            band.classify_data_family("月次の売上合計と3ヶ月移動平均を計算する"),
            "timeseries",
        )
        self.assertEqual(
            band.classify_data_family("月次 × 地域 の売上集計と全体合計"),
            "aggregation",
        )
        self.assertEqual(band.classify_data_family("CSVを要約する"), "unknown")

    def test_family_rows_keep_unknown_in_denominator(self) -> None:
        records = [
            data_record(
                family="aggregation",
                set_id="uat-test0715-data-007",
                assurance="full",
                final_acceptance="full_success",
            ),
            data_record(
                family="aggregation",
                set_id="uat-test0715-data-007",
                assurance="static",
            ),
            data_record(family="timeseries", set_id="uat-test0716-data-009"),
            data_record(
                family="unknown",
                set_id="uat-test0716-data-010",
                assurance="partial",
            ),
        ]

        self.assertEqual(
            band.data_family_rows(records),
            [
                ["aggregation", "1", "1", "0", "2", "50%"],
                ["timeseries", "0", "0", "1", "1", "0%"],
                ["unknown", "0", "1", "0", "1", "0%"],
            ],
        )

    def test_family_specific_stable_windows(self) -> None:
        self.assertFalse(
            band.data_record_in_stable_window(
                data_record(family="aggregation", set_id="uat-test0715-data-006")
            )
        )
        self.assertTrue(
            band.data_record_in_stable_window(
                data_record(family="aggregation", set_id="uat-test0715-data-007")
            )
        )
        self.assertFalse(
            band.data_record_in_stable_window(
                data_record(family="timeseries", set_id="uat-test0716-data-008")
            )
        )
        self.assertTrue(
            band.data_record_in_stable_window(
                data_record(family="timeseries", set_id="uat-test0716-data-009")
            )
        )
        self.assertFalse(
            band.data_record_in_stable_window(
                data_record(family="unknown", set_id="uat-test9999-data-999")
            )
        )

    def test_full_row_without_evidence_still_aborts(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            record = data_record(
                family="aggregation",
                set_id="uat-test0715-data-007",
                assurance="full",
                final_acceptance="full_success",
                evidence_dir=Path(directory),
            )
            with self.assertRaisesRegex(AssertionError, "false-full evidence gap"):
                band.assert_full_data_evidence([record])


class IntentAxisTests(unittest.TestCase):
    def test_intent_resolution_precedence_and_legacy_default(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            events = Path(directory) / "events.jsonl"
            events.write_text(
                '{"event":"intent_resolved","value":"fix"}\n',
                encoding="utf-8",
            )
            self.assertEqual(
                band.resolve_intent(
                    metadata={"intent_resolved": {"value": "create"}},
                    row={},
                    events_path=events,
                    legacy_create=False,
                ),
                band.IntentResolution("create", "uat-meta"),
            )
            self.assertEqual(
                band.resolve_intent(
                    metadata=None,
                    row={},
                    events_path=events,
                    legacy_create=False,
                ),
                band.IntentResolution("fix", "events"),
            )
            self.assertEqual(
                band.resolve_intent(
                    metadata=None,
                    row={},
                    events_path=None,
                    legacy_create=True,
                ),
                band.IntentResolution("create", "legacy-default"),
            )
            self.assertEqual(
                band.resolve_intent(
                    metadata=None,
                    row={},
                    events_path=None,
                    legacy_create=False,
                ),
                band.IntentResolution("unknown", "unresolved"),
            )

    def test_conflicting_event_intents_stay_unknown(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            events = Path(directory) / "events.jsonl"
            events.write_text(
                '{"event":"intent_resolved","value":"create"}\n'
                '{"event":"intent_resolved","value":"fix"}\n',
                encoding="utf-8",
            )
            self.assertEqual(band.event_intent(events), (True, "unknown"))

    def test_investigation_event_intent_resolves(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            events = Path(directory) / "events.jsonl"
            events.write_text(
                '{"event":"intent_resolved","value":"investigate"}\n',
                encoding="utf-8",
            )
            self.assertEqual(band.event_intent(events), (True, "investigate"))


class EmptyAggregationTests(unittest.TestCase):
    def test_zero_rows_abort_with_every_set_filter_reason(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            missing_report = root / "uat-test9000-nextjs-001"
            wrong_report = root / "uat-test9000-nextjs-002"
            empty_aggregate = root / "uat-test9000-nextjs-003"
            missing_report.mkdir()
            wrong_report.mkdir()
            empty_aggregate.mkdir()
            (wrong_report / "uat-report.md").write_text(
                "# UAT report\n\nNo smoke table here.\n",
                encoding="utf-8",
            )
            (empty_aggregate / "aggregate.json").write_text(
                '{"results": []}\n',
                encoding="utf-8",
            )
            frozen_output = root / "band_summary.md"
            frozen_output.write_text("frozen\n", encoding="utf-8")
            stderr = io.StringIO()

            with (
                mock.patch.object(band, "RUNS_DIR", root),
                mock.patch.object(band, "OUTPUT", frozen_output),
                mock.patch.object(
                    band,
                    "parse_args",
                    return_value=SimpleNamespace(profile="nextjs"),
                ),
                redirect_stderr(stderr),
            ):
                self.assertEqual(band.main(), 1)

            error = stderr.getvalue()
            self.assertIn("aggregation result has 0 rows", error)
            self.assertIn("profile 'nextjs' adopted 0 sets", error)
            self.assertIn(
                "uat-test9000-nextjs-001: aggregate.json missing; "
                "uat-report.md missing",
                error,
            )
            self.assertIn(
                "uat-test9000-nextjs-002: aggregate.json missing; "
                "uat-report.md lacks required '## Smoke Result' heading",
                error,
            )
            self.assertIn(
                "uat-test9000-nextjs-003: aggregate.json: no usable result rows",
                error,
            )
            self.assertEqual(frozen_output.read_text(encoding="utf-8"), "frozen\n")


class FixBandTests(unittest.TestCase):
    def test_fix_family_classification(self) -> None:
        self.assertEqual(
            band.classify_fix_family("fix_compile_001", ""),
            "compile_error_fix",
        )
        self.assertEqual(
            band.classify_fix_family(
                "run-001",
                'data-anvil-action="restart" の契約フックを修正しbuildも確認する',
            ),
            "contract_hook_fix",
        )
        self.assertEqual(
            band.classify_fix_family("run-001", "不具合を修正してください"),
            "unknown",
        )


    def test_full_fix_row_without_f_evidence_aborts(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            record = band.FixRunRecord(
                set_id="uat-test",
                run_name="fix_compile",
                event_run_id="event-run",
                fix_run_id="fix-run",
                intent="fix",
                intent_source="events",
                goal="build failure",
                family="compile_error_fix",
                executor="executor",
                final_acceptance="full_success",
                verdict="full",
                assurance="full",
                failure_class="",
                duration_seconds=1,
                source="test",
                evidence_dir=Path(directory),
            )
            with self.assertRaisesRegex(AssertionError, "missing fix adjudication"):
                band.assert_full_fix_evidence([record])


class InvestigationBandTests(unittest.TestCase):

    def test_adjudication_without_i2_evidence_aborts(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            evidence_dir = Path(directory)
            (evidence_dir / "investigation-run.json").write_text(
                json.dumps(
                    {
                        "intent": "investigate",
                        "requirement_id": "reproducer_fails",
                        "stage": "diagnosis",
                        "expected": "failure",
                        "epoch": 1,
                        "executed": True,
                        "outcome": "failure",
                    }
                ),
                encoding="utf-8",
            )
            events = [
                {"event": "intent_resolved", "value": "investigate"},
                {
                    "event": "investigation_plan_synthesized",
                    "profile": "data",
                    "phase_count": 3,
                },
                {
                    "event": "investigation_adjudicated",
                    "assurance_level": "full",
                    "assurance_reason": "",
                },
            ]
            with self.assertRaisesRegex(
                AssertionError, "adjudication exists without I2 evidence"
            ):
                band.validate_investigation_evidence(evidence_dir, events, "test/run")


class CliBandTests(unittest.TestCase):

    def test_directive_round_is_a_separate_cli_configuration_axis(self) -> None:
        root = Path("/tmp/d3d-band-fixture")
        records = [
            band.CliRunRecord(
                set_id="round-0",
                run_name="run-0",
                family="filter",
                executor="gemma4:31b-cloud",
                harness_status="completed",
                product_exit=1,
                verdict="failed",
                assurance="failed",
                c1="pass",
                c2="pass",
                c3="fail",
                c4="pass",
                failure_class="claims_binding_violation",
                attribution="model",
                duration_seconds=1,
                evidence_dir=root,
            ),
            band.CliRunRecord(
                set_id=band.CLI_DIRECTIVE_SET,
                run_name="run-1",
                family="filter",
                executor="gemma4:31b-cloud",
                harness_status="completed",
                product_exit=0,
                verdict="full",
                assurance="full",
                c1="pass",
                c2="pass",
                c3="pass",
                c4="pass",
                failure_class="none",
                attribution="model",
                duration_seconds=1,
                evidence_dir=root,
                directive_round=1,
                directive_hash=f"sha256:{'a' * 64}",
            ),
        ]
        self.assertEqual(
            band.cli_rate_rows(records),
            [
                ["filter", "gemma4:31b-cloud", "0", "0", "1", "1", "0%"],
                ["filter", "gemma4:31b-cloud", "1", "1", "0", "1", "100%"],
            ],
        )


class CircleBandTests(unittest.TestCase):

    def test_missing_workflow_circle_aborts(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for set_id in band.CIRCLE_WINDOW_SETS:
                for run_number in range(1, 4):
                    run_dir = root / set_id / f"run{run_number}"
                    run_dir.mkdir(parents=True)
                    (run_dir / "workflow-events.jsonl").write_text(
                        '{"event":"workflow_adjudicated","verdict":"circle_failed",'
                        '"reason":"node_failed:investigate"}\n',
                        encoding="utf-8",
                    )
                    if not (set_id == band.CIRCLE_OFFICIAL_SET and run_number == 1):
                        (run_dir / "workflow-circle.json").write_text(
                            '{"verdict":"circle_failed",'
                            '"reason":"node_failed:investigate"}\n',
                            encoding="utf-8",
                        )
            with (
                mock.patch.object(band, "RUNS_DIR", root),
                self.assertRaisesRegex(AssertionError, "missing workflow-circle.json"),
            ):
                band.discover_circle_records()

    def test_missing_workflow_adjudication_aborts(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for set_id in band.CIRCLE_WINDOW_SETS:
                for run_number in range(1, 4):
                    run_dir = root / set_id / f"run{run_number}"
                    run_dir.mkdir(parents=True)
                    (run_dir / "workflow-circle.json").write_text(
                        '{"verdict":"circle_failed",'
                        '"reason":"node_failed:investigate"}\n',
                        encoding="utf-8",
                    )
                    events = (
                        ""
                        if (set_id == band.CIRCLE_WINDOW_SETS[0] and run_number == 1)
                        else '{"event":"workflow_adjudicated",'
                        '"verdict":"circle_failed",'
                        '"reason":"node_failed:investigate"}\n'
                    )
                    (run_dir / "workflow-events.jsonl").write_text(
                        events, encoding="utf-8"
                    )
            with (
                mock.patch.object(band, "RUNS_DIR", root),
                self.assertRaisesRegex(AssertionError, "workflow_adjudicated"),
            ):
                band.discover_circle_records()

    def test_zero_official_rows_abort_without_replacing_output(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "band_summary_circle.md"
            output.write_text("frozen\n", encoding="utf-8")
            excluded = band.CircleRunRecord(
                set_id="uat-test0722-circle-001",
                run_name="run1",
                arm="local",
                verdict="circle_failed",
                reason="node_failed:investigate",
                circle_path=Path("workflow-circle.json"),
                events_path=Path("workflow-events.jsonl"),
                excluded_reason="invalid",
            )
            stderr = io.StringIO()
            with (
                mock.patch.object(
                    band,
                    "discover_circle_records",
                    return_value=([excluded], [excluded.set_id]),
                ),
                mock.patch.object(band, "CIRCLE_OUTPUT", output),
                mock.patch.object(
                    band, "parse_args", return_value=SimpleNamespace(profile="circle")
                ),
                redirect_stderr(stderr),
            ):
                self.assertEqual(band.main(), 1)

            self.assertIn("aggregation result has 0 rows", stderr.getvalue())
            self.assertEqual(output.read_text(encoding="utf-8"), "frozen\n")


class WorkspaceProgressExhaustionClassTests(unittest.TestCase):
    def test_workspace_progress_exhaustion_has_its_own_stop_class(self) -> None:
        reason = (
            "budget_exhausted:workspace_progress_recorded: "
            "objective: compile the project and fix the dependency"
        )
        self.assertEqual(
            band.classify_stop({}, reason, "failed"),
            "workspace_progress_exhausted",
        )
        # The old reason keeps its existing classification.
        self.assertEqual(
            band.classify_stop({}, "model_stagnation:no_progress_recorded", "failed"),
            "no_progress",
        )


if __name__ == "__main__":
    unittest.main()
