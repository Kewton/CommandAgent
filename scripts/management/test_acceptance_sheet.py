#!/usr/bin/env python3
import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from acceptance_sheet import generate


class AcceptanceSheetTests(unittest.TestCase):
    def make(self, text, extra=None):
        d = Path(tempfile.mkdtemp())
        (d / "workflow-events.jsonl").write_text(text)
        if extra:
            (d / "evidence").mkdir()
            (d / "evidence" / "check.json").write_text(extra)
        return d

    def test_full_shape(self):
        s = generate(
            self.make(
                '{"event":"run_stop","status":"full"}\n',
                '{"check_id":"pipeline_probe"}',
            )
        )
        self.assertIn("定義された検証を全て実行し成立", s)
        self.assertIn("パイプラインを実行", s)

    def test_failed_missing_is_recorded(self):
        s = generate(
            self.make(
                '{"event":"workflow_adjudicated","verdict":"circle_failed","reason":"node_failed:fix"}\n'
            )
        )
        self.assertIn("未完了", s)
        self.assertIn("記録なし", s)

    def test_circle_duration_is_derived_from_new_workflow_epochs(self):
        d = self.make(
            '{"event":"workflow_started","entry":"create","epoch":100}\n'
            '{"event":"workflow_adjudicated","verdict":"circle_full","epoch":118}\n'
        )
        (d / "workflow-circle.json").write_text('{"verdict":"circle_full"}')
        s = generate(d)
        self.assertIn("円環全体の所要: 18秒", s)

    def test_unknown_check_passthrough(self):
        s = generate(
            self.make(
                '{"event":"run_stop","status":"full"}\n', '{"check_id":"new_check"}'
            )
        )
        self.assertIn("`new_check`", s)

    def test_non_object_json_artifacts_do_not_break_check_discovery(self):
        d = self.make(
            '{"event":"run_stop","status":"full"}\n',
            '{"check_id":"pipeline_probe"}',
        )
        (d / "generated-array.json").write_text('["framework", "artifact"]')

        s = generate(d)

        self.assertIn("パイプラインを実行", s)

    def test_evidence_values_are_transcribed(self):
        d = self.make(
            '{"event":"run_start","action":"goal text","profile":"data","model":"m","provider":"ollama","planner_model":"p"}\n{"event":"intent_resolved","value":"create"}\n{"event":"run_stop","status":"full"}\n',
            '{"capability_id":"pipeline_probe","command":"python3 pipeline/main.py","exit_code":1,"outcome":"CommandFailed"}',
        )
        (d / "evidence" / "claims-binding.json").write_text(
            '{"capability_id":"data_claims_binding","claims":[{"raw":"7","matched_result_value":7,"ok":true}]}'
        )
        s = generate(d)
        self.assertIn("goal text", s)
        self.assertIn("exit=1", s)
        self.assertIn("claims=1, matched=1", s)
        self.assertIn("7 × 7 × pass", s)

    def test_envelope_summary_is_additive_to_legacy_detail(self):
        d = self.make(
            '{"event":"run_stop","status":"full"}\n',
            json.dumps(
                {
                    "capability_id": "pipeline_probe",
                    "command": "python3 pipeline/main.py",
                    "exit_code": 0,
                    "outcome": "exited",
                    "evidence_envelope": {
                        "envelope_version": 1,
                        "family": "E",
                        "kind": "pipeline_probe",
                        "epoch": 123,
                        "claims": [],
                        "nearest_miss": [],
                        "source_refs": ["pipeline/main.py"],
                    },
                }
            ),
        )

        s = generate(d)

        self.assertIn("probe `pipeline_probe`", s)
        self.assertIn("envelope `E/pipeline_probe`", s)
        self.assertIn("source_refs=pipeline/main.py", s)


if __name__ == "__main__":
    unittest.main()
