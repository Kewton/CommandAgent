#!/usr/bin/env python3
"""Focused tests for the bench v0 UAT measurement harness."""

from __future__ import annotations

import contextlib
import hashlib
import io
import json
import os
import shlex
import subprocess
import tempfile
import textwrap
import unittest
from dataclasses import replace
from pathlib import Path
from unittest import mock

import bench

SUITES_DIR = Path(__file__).resolve().parent / "bench" / "suites"


def digest(value: bytes) -> str:
    return hashlib.sha256(value).hexdigest()


def write_test_suite(
    root: Path,
    *,
    expected_sha256: str | None = None,
    precheck_pattern: str = "ValueError",
    pack_id: str | None = None,
    pack_version: str | None = None,
    pack_hash: str | None = None,
) -> bench.SuiteDefinition:
    source_dir = root / "fixtures" / "source"
    source_dir.mkdir(parents=True)
    payload = b"qualified input\n"
    (source_dir / "input.txt").write_bytes(payload)
    expected = expected_sha256 or digest(payload)
    pack_lines = "\n".join(
        line
        for line in (
            f'pack_id = "{pack_id}"' if pack_id is not None else "",
            f'pack_version = "{pack_version}"' if pack_version is not None else "",
            f'pack_hash = "{pack_hash}"' if pack_hash is not None else "",
        )
        if line
    )
    suite_path = root / "test-suite.toml"
    suite_path.write_text(
        textwrap.dedent(
            f"""
            [suite]
            id = "test-suite"
            profile = "data"
            intent = "fix"
            plan_preset = "default"
            context_budget = 65536
            planner_model = "planner"
            planner_provider = "ollama"
            provider = "ollama"
            {pack_lines}

            [goals]
            pipe = "repair the pipeline"

            [[sources]]
            set = "pipe-a"
            path = "fixtures/source"
            copy = ["input.txt"]
            input_sha256 = {{ "input.txt" = "{expected}" }}
            precheck_cmd = "python3 -c \\\"raise ValueError('broken')\\\""
            precheck_expect = "nonzero_exit"
            precheck_pattern = "{precheck_pattern}"

            [[runs]]
            name = "pipe_qwen_001"
            set = "pipe-a"
            goal = "pipe"
            executor = "executor"
            """
        ).lstrip(),
        encoding="utf-8",
    )
    return bench.load_suite(suite_path)


def write_source_less_suite(
    root: Path,
    *,
    workspace_mode: str | None = "empty",
    with_sources: bool = False,
    with_run_set: bool = False,
    bon_series: str | None = None,
    profile: str = "cli",
) -> Path:
    mode_line = (
        f'workspace_mode = "{workspace_mode}"' if workspace_mode is not None else ""
    )
    sources = (
        """
        [[sources]]
        set = "unexpected"
        """
        if with_sources
        else ""
    )
    run_set = 'set = "unexpected"' if with_run_set else ""
    bon_series_line = (
        f'bon_series = "{bon_series}"' if bon_series is not None else ""
    )
    suite_path = root / "source-less-suite.toml"
    suite_path.write_text(
        textwrap.dedent(
            f"""
            [suite]
            id = "source-less-suite"
            profile = "{profile}"
            intent = "create"
            plan_preset = "default"
            context_budget = 65536
            planner_model = "planner"
            planner_provider = "ollama"
            provider = "ollama"
            {mode_line}
            {bon_series_line}

            [goals]
            cli = "create a cli"

            {sources}
            [[runs]]
            name = "cli_qwen_001"
            {run_set}
            goal = "cli"
            executor = "executor"
            """
        ).lstrip(),
        encoding="utf-8",
    )
    return suite_path


def bon_methodology(
    suite: bench.SuiteDefinition, full_count: int = 4, trial_count: int = 42
) -> dict[str, object]:
    estimate = full_count / trial_count
    lower, upper = bench.wilson_score_interval(full_count, trial_count, 0.95)
    posterior_alpha = full_count + 0.5
    posterior_beta = trial_count - full_count + 0.5
    probabilities = bench.beta_binomial_probabilities(
        len(suite.runs), posterior_alpha, posterior_beta
    )
    band_lower, band_upper = bench.shortest_contiguous_band(probabilities, 0.95)
    return {
        "baseline_rate": {
            "full_count": full_count,
            "trial_count": trial_count,
            "estimate": estimate,
            "sources": ["fixture:4/42"],
            "confidence_interval": {
                "method": "wilson_score",
                "confidence": 0.95,
                "lower": lower,
                "upper": upper,
            },
        },
        "predictive_distribution": {
            "model": "beta_binomial",
            "prior": {"name": "jeffreys", "alpha": 0.5, "beta": 0.5},
            "trials": len(suite.runs),
            "posterior": {
                "alpha": posterior_alpha,
                "beta": posterior_beta,
            },
            "probability_at_least_one_full": 1.0 - probabilities[0],
            "expected_full_count": len(suite.runs)
            * posterior_alpha
            / (posterior_alpha + posterior_beta),
            "full_count_band": {
                "method": "shortest_contiguous",
                "mass": 0.95,
                "lower": band_lower,
                "upper": band_upper,
            },
        },
    }


def bon_predeclaration_document(
    suite: bench.SuiteDefinition,
) -> dict[str, object]:
    return {
        "schema_version": bench.BON_PREDECLARATION_SCHEMA_VERSION,
        "recorded_at": "2026-08-04T00:00:00+09:00",
        "series_id": "test-bon-series",
        "execution_revision": "a" * 40,
        "suite_sha256": bench.sha256_file(suite.path),
        "binary_sha256": "b" * 64,
        **bon_methodology(suite),
    }


class SuiteAndCommandTests(unittest.TestCase):
    def test_bare_suite_name_resolves_under_scripts_management(self) -> None:
        root = bench.repository_root()
        for name in ("cli-create-luna", "dfix-synthesis"):
            with self.subTest(name=name):
                expected = (
                    root / "scripts/management/bench/suites" / f"{name}.toml"
                ).resolve()
                self.assertEqual(bench.resolve_suite_path(root, name), expected)

    def test_parse_bundled_suites(self) -> None:
        dfix = bench.load_suite(SUITES_DIR / "dfix-synthesis.toml")
        investigation = bench.load_suite(SUITES_DIR / "investigation-data.toml")
        cli_create = bench.load_suite(SUITES_DIR / "cli-create.toml")
        cli_pack = bench.load_suite(
            SUITES_DIR / "cli-create-elevated-cli-assist.toml"
        )
        cli_luna = bench.load_suite(SUITES_DIR / "cli-create-luna.toml")
        cli_bon = bench.load_suite(SUITES_DIR / "cli-filter-bon0.toml")
        cli_elevated = bench.load_suite(SUITES_DIR / "cli-create-elevated.toml")
        gemma_negative = bench.load_suite(
            SUITES_DIR / "cli-gemma-negative-bon.toml"
        )
        nextjs_t1 = bench.load_suite(SUITES_DIR / "nextjs-t1.toml")
        breakout_local = bench.load_suite(
            SUITES_DIR / "nextjs-breakout-local-bon.toml"
        )

        self.assertEqual(dfix.suite_id, "dfix-synthesis")
        self.assertEqual(dfix.workspace_mode, "sourced")
        self.assertEqual(dfix.plan_preset, "default")
        self.assertEqual(len(dfix.sources), 4)
        self.assertEqual(len(dfix.runs), 6)
        self.assertEqual(investigation.intent, "investigate")
        self.assertEqual(len(investigation.runs), 6)
        self.assertEqual(cli_create.workspace_mode, "empty")
        self.assertEqual(cli_create.sources, ())
        self.assertTrue(all(run.set_id is None for run in cli_create.runs))
        self.assertEqual(cli_pack.pack_id, "cli-assist")
        self.assertEqual(cli_pack.pack_version, "1.0.0")
        self.assertEqual(len(cli_pack.runs), 6)
        self.assertEqual(cli_luna.api, "responses")
        self.assertEqual(cli_luna.tool_protocol, "native")
        self.assertEqual(cli_bon.bon_series, "f-bon-v-cli-luna")
        self.assertEqual(
            gemma_negative.bon_series, "f-bon-v-cli-gemma-negative"
        )
        self.assertEqual(
            {run.executor for run in gemma_negative.runs}, {"gemma4:31b-cloud"}
        )
        self.assertEqual(len(gemma_negative.runs), 6)
        self.assertEqual(gemma_negative.goals, cli_elevated.goals)
        self.assertEqual(
            [run.goal_id for run in gemma_negative.runs],
            [run.goal_id for run in cli_elevated.runs],
        )
        for field in (
            "profile",
            "intent",
            "plan_preset",
            "workspace_mode",
            "context_budget",
            "planner_model",
            "planner_provider",
            "provider",
            "api",
            "tool_protocol",
        ):
            self.assertEqual(
                getattr(gemma_negative, field), getattr(cli_elevated, field)
            )
        self.assertEqual(
            breakout_local.bon_series, "f-bon-v-nextjs-breakout-local"
        )
        self.assertEqual(set(breakout_local.goals), {"breakout"})
        self.assertEqual(len(breakout_local.runs), 6)
        self.assertEqual(
            {run.executor for run in breakout_local.runs},
            {"qwen3.6:35b-a3b-coding-nvfp4"},
        )
        for field in (
            "profile",
            "intent",
            "plan_preset",
            "workspace_mode",
            "context_budget",
            "planner_model",
            "planner_provider",
            "provider",
            "api",
            "tool_protocol",
        ):
            self.assertEqual(
                getattr(breakout_local, field), getattr(nextjs_t1, field)
            )
        self.assertIn("--api", bench.build_command(cli_luna, cli_luna.runs[0]))
        self.assertIn("responses", bench.build_command(cli_luna, cli_luna.runs[0]))
        self.assertIn(
            "--tool-protocol",
            bench.build_command(cli_luna, cli_luna.runs[0]),
        )

    def test_tool_protocol_is_optional_and_strict(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            suite_path = write_source_less_suite(Path(directory))
            suite = bench.load_suite(suite_path)
            metadata = bench.new_metadata(
                suite, "source-less-campaign", "dry-run", Path(directory), {}, []
            )
            self.assertIsNone(suite.tool_protocol)
            self.assertNotIn("tool_protocol", metadata["suite"])
            self.assertNotIn("--tool-protocol", bench.build_command(suite, suite.runs[0]))

            contents = suite_path.read_text(encoding="utf-8").replace(
                'provider = "ollama"',
                'provider = "ollama"\ntool_protocol = "automatic"',
                1,
            )
            suite_path.write_text(contents, encoding="utf-8")
            with self.assertRaisesRegex(
                bench.BenchError,
                "suite.tool_protocol must be native or text when present",
            ):
                bench.load_suite(suite_path)

    def test_think_is_explicit_only_and_sealed_in_suite_metadata(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            suite_path = write_source_less_suite(Path(directory))
            suite = bench.load_suite(suite_path)
            unchanged = bench.build_command(suite, suite.runs[0])
            metadata = bench.new_metadata(
                suite, "think-campaign", "dry-run", Path(directory), {}, []
            )
            self.assertIsNone(suite.think)
            self.assertNotIn("think", metadata["suite"])
            self.assertFalse(any(token.startswith("--think") for token in unchanged))

            contents = suite_path.read_text(encoding="utf-8").replace(
                'provider = "ollama"',
                'provider = "ollama"\nthink = "medium"',
                1,
            )
            suite_path.write_text(contents, encoding="utf-8")
            configured = bench.load_suite(suite_path)
            configured_metadata = bench.new_metadata(
                configured, "think-campaign", "dry-run", Path(directory), {}, []
            )
            self.assertEqual(configured.think, "medium")
            self.assertEqual(configured_metadata["suite"]["think"], "medium")
            self.assertIn(
                "--think=medium",
                bench.build_command(configured, configured.runs[0]),
            )

            suite_path.write_text(
                contents.replace('think = "medium"', 'think = "maximum"'),
                encoding="utf-8",
            )
            with self.assertRaisesRegex(bench.BenchError, "suite.think must be"):
                bench.load_suite(suite_path)

    def test_openai_api_is_optional_and_strict(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            suite_path = write_source_less_suite(Path(directory))
            suite = bench.load_suite(suite_path)
            metadata = bench.new_metadata(
                suite, "source-less-campaign", "dry-run", Path(directory), {}, []
            )
            self.assertIsNone(suite.api)
            self.assertNotIn("api", metadata["suite"])
            self.assertNotIn("--api", bench.build_command(suite, suite.runs[0]))

            contents = suite_path.read_text(encoding="utf-8").replace(
                'provider = "ollama"',
                'provider = "openai"\napi = "automatic"',
                1,
            )
            suite_path.write_text(contents, encoding="utf-8")
            with self.assertRaisesRegex(
                bench.BenchError,
                "suite.api must be chat_completions or responses when present",
            ):
                bench.load_suite(suite_path)

    def test_bon_predeclaration_requires_binary_sha256(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            suite = bench.load_suite(
                write_source_less_suite(root, bon_series="test-bon-series")
            )
            predeclaration = root / "predeclaration.json"
            document = bon_predeclaration_document(suite)
            del document["binary_sha256"]
            predeclaration.write_text(json.dumps(document), encoding="utf-8")

            with self.assertRaisesRegex(
                bench.BenchError,
                "binary_sha256 must be a non-empty string",
            ):
                bench.load_bon_predeclaration(predeclaration, suite)

    def test_bon_predeclaration_records_valid_series_pin(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            suite = bench.load_suite(
                write_source_less_suite(root, bon_series="test-bon-series")
            )
            predeclaration = root / "predeclaration.json"
            document = bon_predeclaration_document(suite)
            predeclaration.write_text(json.dumps(document), encoding="utf-8")

            pin = bench.load_bon_predeclaration(predeclaration, suite)

            self.assertEqual(pin.series_id, "test-bon-series")
            self.assertEqual(pin.binary_sha256, "b" * 64)
            self.assertEqual(pin.baseline_rate["trial_count"], 42)
            self.assertEqual(
                pin.predictive_distribution["model"], "beta_binomial"
            )

    def test_bon_predeclaration_rejects_point_binomial_declaration(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            suite = bench.load_suite(
                write_source_less_suite(root, bon_series="test-bon-series")
            )
            document = bon_predeclaration_document(suite)
            document["expected_full_probability"] = 0.17
            predeclaration = root / "predeclaration.json"
            predeclaration.write_text(json.dumps(document), encoding="utf-8")

            with self.assertRaisesRegex(
                bench.BenchError, "point-binomial declaration is forbidden"
            ):
                bench.load_bon_predeclaration(predeclaration, suite)

    def test_bon_predeclaration_requires_wilson_confidence_interval(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            suite = bench.load_suite(
                write_source_less_suite(root, bon_series="test-bon-series")
            )
            document = bon_predeclaration_document(suite)
            del document["baseline_rate"]["confidence_interval"]
            predeclaration = root / "predeclaration.json"
            predeclaration.write_text(json.dumps(document), encoding="utf-8")

            with self.assertRaisesRegex(
                bench.BenchError, "confidence_interval must be an object"
            ):
                bench.load_bon_predeclaration(predeclaration, suite)

    def test_bon_predeclaration_recomputes_beta_binomial_band(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            suite = bench.load_suite(
                write_source_less_suite(root, bon_series="test-bon-series")
            )
            document = bon_predeclaration_document(suite)
            document["predictive_distribution"]["full_count_band"]["upper"] = 99
            predeclaration = root / "predeclaration.json"
            predeclaration.write_text(json.dumps(document), encoding="utf-8")

            with self.assertRaisesRegex(
                bench.BenchError, "full_count_band does not match Beta-binomial"
            ):
                bench.load_bon_predeclaration(predeclaration, suite)

    def test_bon_predeclaration_requires_ninety_five_percent_band(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            suite = bench.load_suite(
                write_source_less_suite(root, bon_series="test-bon-series")
            )
            document = bon_predeclaration_document(suite)
            document["predictive_distribution"]["full_count_band"]["mass"] = 0.5
            predeclaration = root / "predeclaration.json"
            predeclaration.write_text(json.dumps(document), encoding="utf-8")

            with self.assertRaisesRegex(
                bench.BenchError, "full_count_band.mass must be 0.95"
            ):
                bench.load_bon_predeclaration(predeclaration, suite)

    def test_bon_suite_requires_predeclaration_before_workspace_allocation(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            workspace = Path(directory) / "workspace"

            exit_code = bench.main(
                [
                    "run",
                    "--suite",
                    str(SUITES_DIR / "cli-filter-bon0.toml"),
                    "--workspace-root",
                    str(workspace),
                ]
            )

            self.assertEqual(exit_code, 2)
            self.assertFalse(workspace.exists())

    def test_empty_workspace_rejects_sources(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            suite_path = write_source_less_suite(
                Path(directory), with_sources=True
            )
            with self.assertRaisesRegex(
                bench.BenchError,
                r"workspace_mode empty may not define \[\[sources\]\] tables",
            ):
                bench.load_suite(suite_path)

    def test_empty_workspace_rejects_run_set(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            suite_path = write_source_less_suite(
                Path(directory), with_run_set=True
            )
            with self.assertRaisesRegex(
                bench.BenchError,
                r"runs\[0\]\.set may not be defined for workspace_mode empty",
            ):
                bench.load_suite(suite_path)

    def test_sourced_workspace_still_requires_sources_with_original_error(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            suite_path = write_source_less_suite(
                Path(directory), workspace_mode=None
            )
            with self.assertRaisesRegex(
                bench.BenchError,
                r"^suite must define at least one \[\[sources\]\] table$",
            ):
                bench.load_suite(suite_path)

    def test_sourced_default_keeps_legacy_metadata_shape(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            suite = write_test_suite(root)
            metadata = bench.new_metadata(
                suite, "test-suite-campaign", "dry-run", root, {}, []
            )

            self.assertEqual(suite.workspace_mode, "sourced")
            self.assertNotIn("workspace_mode", metadata["suite"])
            self.assertNotIn("pack", metadata["suite"])
            self.assertEqual(metadata["runs"][0]["set"], "pipe-a")
            self.assertEqual(
                metadata["runs"][0]["input_sha256_expected"],
                suite.sources[0].input_sha256,
            )

    def test_pack_identity_and_hash_are_recorded_in_suite_metadata(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            pack = root / "packs" / "ingest-default" / "1.0.0"
            pack.mkdir(parents=True)
            (pack / "assist.yaml").write_text(
                "schema_version: commandagent.pack.assist/v0\n",
                encoding="utf-8",
            )
            expected_hash = bench.exact_pack_hash(pack)
            (pack / "pack.sha256").write_text(
                expected_hash + "\n", encoding="utf-8"
            )
            suite = write_test_suite(
                root,
                pack_id="ingest-default",
                pack_version="1.0.0",
                pack_hash=expected_hash,
            )
            metadata = bench.new_metadata(
                suite, "test-suite-campaign", "dry-run", root, {}, []
            )

            self.assertEqual(
                metadata["suite"]["pack"],
                {
                    "id": "ingest-default",
                    "version": "1.0.0",
                    "hash": expected_hash,
                    "assist_present": True,
                    "eval_present": False,
                    "assist_schema_version": "commandagent.pack.assist/v0",
                    "eval_schema_version": None,
                },
            )
            self.assertEqual(
                metadata["runs"][0]["pack"], metadata["suite"]["pack"]
            )
            self.assertEqual(
                bench._pack_product_environment(suite, root),
                {
                    "COMMANDAGENT_PACK_DIRECTORY": str(pack.resolve()),
                    "COMMANDAGENT_PACK_ID": "ingest-default",
                    "COMMANDAGENT_PACK_VERSION": "1.0.0",
                    "COMMANDAGENT_PACK_HASH": expected_hash,
                },
            )

    def test_pack_identity_and_hash_must_be_declared_together(self) -> None:
        with tempfile.TemporaryDirectory() as directory, self.assertRaisesRegex(
            bench.BenchError, "pack_id, suite.pack_version, and suite.pack_hash"
        ):
            write_test_suite(Path(directory), pack_id="ingest-default")

    def test_command_matches_required_argv_without_wrapper(self) -> None:
        suite = bench.load_suite(SUITES_DIR / "dfix-synthesis.toml")
        run = suite.runs[0]
        command = bench.build_command(suite, run)

        self.assertEqual(
            command,
            [
                "commandagent",
                "--yes",
                "--intent",
                "fix",
                "--context-budget",
                "65536",
                "--model",
                "qwen3.6:35b-a3b-coding-nvfp4",
                "--provider",
                "ollama",
                "--planner-model",
                "qwen3.6:27b-coding-nvfp4",
                "--planner-provider",
                "ollama",
                "--ultra-plan-run",
                "--profile",
                "data",
                suite.goals["pipe"],
            ],
        )
        self.assertEqual(shlex.split(bench.format_command(command)), command)
        self.assertFalse(bench.WRAPPER_TOKENS.intersection(command))
        self.assertNotIn("--plan-preset", command)

    def test_ollama_host_override_is_opt_in_and_default_bytes_are_unchanged(self) -> None:
        suite = bench.load_suite(SUITES_DIR / "community-golden-warikan.toml")
        run = suite.runs[0]
        unchanged = bench.build_command(suite, run)
        configured = bench.build_command(
            suite, run, "http://planner.internal:11434"
        )

        self.assertNotIn("--ollama-host", unchanged)
        self.assertEqual(
            configured[configured.index("--ollama-host") :][:2],
            ["--ollama-host", "http://planner.internal:11434"],
        )

    def test_wrapper_token_is_rejected_lexically(self) -> None:
        with self.assertRaisesRegex(bench.BenchError, "start directly"):
            bench.verify_unwrapped_command(["timeout", "commandagent"])
        with self.assertRaisesRegex(bench.BenchError, "wrapper token"):
            bench.verify_unwrapped_command(["commandagent", "nice"])


class PreflightPinTests(unittest.TestCase):
    def _provider_gate_capture(
        self,
        root: Path,
        report: dict[str, object],
    ) -> object:
        built = root / "target/release/commandagent"
        built.parent.mkdir(parents=True)
        built.write_bytes(b"deterministic fixture binary")

        def capture(argv: list[str], _cwd: Path) -> dict[str, object]:
            stdout = ""
            exit_code = 0
            if argv[:2] == ["git", "rev-parse"]:
                stdout = "a" * 40 + "\n"
            elif argv[:2] == ["git", "log"]:
                stdout = "aaaaaaaa fixture\n"
            elif argv[0] == "install":
                destination = Path(argv[-1])
                destination.write_bytes(Path(argv[-2]).read_bytes())
                destination.chmod(0o755)
            elif "--doctor" in argv:
                stdout = json.dumps(report)
                exit_code = 1
            elif argv[-1] == "--version":
                stdout = "commandagent 0.1.0+aaaaaaaa\n"
            return {
                "command_argv": argv,
                "command": bench.format_command(argv),
                "start_epoch": 1,
                "end_epoch": 1,
                "exit_code": exit_code,
                "stdout_tail": stdout,
                "stderr_tail": "",
            }

        return capture

    @staticmethod
    def _doctor_check(check_id: str, status: str, message: str) -> dict[str, object]:
        return {
            "id": check_id,
            "status": status,
            "message": message,
            "details": {},
        }

    def test_ollama_unreachable_stops_warikan_before_run_directory(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            campaign = root / "campaign"
            campaign.mkdir()
            suite = bench.load_suite(SUITES_DIR / "community-golden-warikan.toml")
            report = {
                "checks": [
                    self._doctor_check(
                        "provider.ollama.reachable", "fail", "connection refused"
                    ),
                    self._doctor_check("provider.openai.api_key", "pass", "present"),
                    self._doctor_check(
                        "provider.openai.reachable", "pass", "/v1/models reachable"
                    ),
                ]
            }

            with (
                mock.patch.object(
                    bench,
                    "_run_capture",
                    side_effect=self._provider_gate_capture(root, report),
                ),
                self.assertRaisesRegex(
                    bench.BenchError,
                    "provider=ollama host=http://127.0.0.1:11434 check=models",
                ),
            ):
                bench.perform_preflight(
                    root,
                    min_head=None,
                    skip_suite_tests=True,
                    allowed_output_dir=campaign,
                    binary_dir=campaign / "bin",
                    suite=suite,
                    ollama_host="http://127.0.0.1:11434",
                )

            self.assertFalse((campaign / "workspaces").exists())

    def test_openai_key_missing_stops_warikan_before_run_directory(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            campaign = root / "campaign"
            campaign.mkdir()
            suite = bench.load_suite(SUITES_DIR / "community-golden-warikan.toml")
            report = {
                "checks": [
                    self._doctor_check(
                        "provider.ollama.reachable", "pass", "/api/tags reachable"
                    ),
                    self._doctor_check(
                        "provider.openai.api_key", "fail", "OPENAI_API_KEY is missing"
                    ),
                    self._doctor_check(
                        "provider.openai.reachable", "warn", "not attempted"
                    ),
                ]
            }

            with (
                mock.patch.object(
                    bench,
                    "_run_capture",
                    side_effect=self._provider_gate_capture(root, report),
                ),
                self.assertRaisesRegex(
                    bench.BenchError,
                    "provider=openai host=process_environment check=key_presence",
                ),
            ):
                bench.perform_preflight(
                    root,
                    min_head=None,
                    skip_suite_tests=True,
                    allowed_output_dir=campaign,
                    binary_dir=campaign / "bin",
                    suite=suite,
                    ollama_host="http://127.0.0.1:11434",
                )

            self.assertFalse((campaign / "workspaces").exists())

    def test_lm_studio_model_missing_stops_before_run_directory(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            campaign = root / "campaign"
            campaign.mkdir()
            base = bench.load_suite(SUITES_DIR / "community-golden-warikan.toml")
            suite = replace(
                base,
                provider="lm-studio",
                runs=(replace(base.runs[0], executor="qwen3.5-9b-mlx"),),
            )
            report = {
                "checks": [
                    self._doctor_check(
                        "provider.ollama.reachable", "pass", "/api/tags reachable"
                    ),
                    self._doctor_check(
                        "provider.lm_studio.reachable",
                        "pass",
                        "/v1/models reachable",
                    ),
                    self._doctor_check(
                        "provider.lm_studio.executor_model",
                        "fail",
                        "qwen3.5-9b-mlx is absent from /v1/models",
                    ),
                ]
            }

            with (
                mock.patch.object(
                    bench,
                    "_run_capture",
                    side_effect=self._provider_gate_capture(root, report),
                ),
                self.assertRaisesRegex(
                    bench.BenchError,
                    "provider=lm-studio .* check=executor_model",
                ),
            ):
                bench.perform_preflight(
                    root,
                    min_head=None,
                    skip_suite_tests=True,
                    allowed_output_dir=campaign,
                    binary_dir=campaign / "bin",
                    suite=suite,
                    ollama_host="http://127.0.0.1:11434",
                )

            self.assertFalse((campaign / "workspaces").exists())

    def test_binary_pin_mismatch_fails_before_install_or_product(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            binary = root / "target/release/commandagent"
            binary.parent.mkdir(parents=True)
            binary.write_bytes(b"deterministic fixture binary")
            predeclaration = root / "predeclaration.json"
            predeclaration.write_text("{}", encoding="utf-8")
            pin = bench.BonSeriesPredeclaration(
                path=predeclaration,
                series_id="test-bon-series",
                execution_revision="a" * 40,
                suite_sha256="b" * 64,
                binary_sha256="0" * 64,
                baseline_rate={"full_count": 0, "trial_count": 1},
                predictive_distribution={"model": "beta_binomial"},
            )
            commands: list[tuple[str, ...]] = []

            def capture(argv: list[str], _cwd: Path) -> dict[str, object]:
                commands.append(tuple(argv))
                stdout = ""
                if argv[:2] == ["git", "rev-parse"]:
                    stdout = "a" * 40 + "\n"
                elif argv[:2] == ["git", "log"]:
                    stdout = "aaaaaaaa fixture\n"
                return {
                    "command_argv": argv,
                    "command": bench.format_command(argv),
                    "start_epoch": 1,
                    "end_epoch": 1,
                    "exit_code": 0,
                    "stdout_tail": stdout,
                    "stderr_tail": "",
                }

            with (
                mock.patch.object(bench, "_run_capture", side_effect=capture),
                self.assertRaisesRegex(
                    bench.BenchError,
                    "BoN series binary SHA-256 pin mismatch",
                ),
            ):
                bench.perform_preflight(
                    root,
                    min_head=None,
                    skip_suite_tests=True,
                    bon_predeclaration=pin,
                )

            self.assertIn(("cargo", "build", "--release"), commands)
            self.assertFalse(any(command[0] == "install" for command in commands))
            self.assertFalse(any(command[0] == "commandagent" for command in commands))


class ProcurementTests(unittest.TestCase):
    def test_empty_procurement_creates_and_records_virgin_workspace(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            suite = bench.load_suite(write_source_less_suite(root))
            run_dir = root / "work" / "run"
            result = bench.procure_run(suite, suite.runs[0], root, run_dir)
            record: dict[str, object] = {}
            bench._record_procurement(record, result)

            self.assertTrue(result.ok)
            self.assertTrue(run_dir.is_dir())
            self.assertEqual(list(run_dir.iterdir()), [])
            self.assertEqual(
                record["workspace_integrity"],
                {
                    "workspace_mode": "empty",
                    "created": True,
                    "checked": True,
                    "empty": True,
                    "entry_count": 0,
                    "entries": [],
                },
            )

    def test_empty_procurement_rejects_contamination(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            suite = bench.load_suite(write_source_less_suite(root))
            with mock.patch.object(
                bench, "_empty_workspace_entries", return_value=("foreign.txt",)
            ):
                result = bench.procure_run(
                    suite, suite.runs[0], root, root / "work" / "run"
                )

            self.assertFalse(result.ok)
            self.assertIn("empty workspace integrity check failed", result.reason or "")
            self.assertEqual(result.workspace_integrity["entry_count"], 1)
            self.assertFalse(result.workspace_integrity["empty"])

    def test_community_procurement_supplies_schema_and_core_snapshot(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            schema_source = (
                root / "scripts/management/bench/community/appspec-schema"
            )
            schema_source.mkdir(parents=True)
            schema_source.joinpath("app-spec.schema.yaml").write_text(
                "schema_version: community.app-spec/v0.1\n",
                encoding="utf-8",
            )
            schema_source.joinpath("app-spec.schema.sha256").write_text(
                "a" * 64,
                encoding="utf-8",
            )
            template = (
                root / "scripts/management/bench/community/synthetic-community"
            )
            template.joinpath("core").mkdir(parents=True)
            template.joinpath("core/README.md").write_text(
                "immutable core\n", encoding="utf-8"
            )
            core_digest = bench.sha256_file(template / "core/README.md")
            template.joinpath("core.sha256sums").write_text(
                f"{core_digest}  core/README.md\n", encoding="utf-8"
            )
            suite = bench.load_suite(
                write_source_less_suite(root, profile="community-mini-app")
            )
            run_dir = root / "work" / "run"

            result = bench.procure_run(suite, suite.runs[0], root, run_dir)

            self.assertTrue(result.ok, result.reason)
            self.assertTrue(run_dir.joinpath("schema/app-spec.schema.yaml").is_file())
            self.assertEqual(
                run_dir.joinpath("core/README.md").read_text(encoding="utf-8"),
                "immutable core\n",
            )
            self.assertEqual(
                run_dir.joinpath("core.sha256sums").read_text(encoding="utf-8"),
                f"{core_digest}  core/README.md\n",
            )
            self.assertTrue(
                result.workspace_integrity["community_core_manifest_injected"]
            )
            self.assertEqual(
                result.workspace_integrity["community_core_files"],
                ["core/README.md"],
            )

    def test_sha_mismatch_blocks_run(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            suite = write_test_suite(root, expected_sha256="0" * 64)
            result = bench.procure_run(
                suite, suite.runs[0], root, root / "work" / "run"
            )

            self.assertFalse(result.ok)
            self.assertIn("SHA-256 mismatch", result.reason or "")
            self.assertIsNone(result.precheck)

    def test_precheck_mismatch_blocks_run(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            suite = write_test_suite(root, precheck_pattern="AssertionError")
            result = bench.procure_run(
                suite, suite.runs[0], root, root / "work" / "run"
            )

            self.assertFalse(result.ok)
            self.assertIn("precheck mismatch", result.reason or "")
            self.assertEqual(result.precheck["exit_code"], 1)
            self.assertFalse(result.precheck["pattern_matches"])


class ExecutionPolicyTests(unittest.TestCase):
    def test_source_less_archive_excludes_reproducible_derivatives(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            workspace = root / "workspace"
            artifact = root / "artifact"
            workspace.mkdir()
            artifact.mkdir()
            (workspace / "README.md").write_text("deliverable")
            for name in bench.DERIVED_ARTIFACT_DIRS:
                (workspace / name).mkdir()
                (workspace / name / "generated.txt").write_text("generated")
                (artifact / name).mkdir()
                (artifact / name / "stale.txt").write_text("stale")

            bench.archive_run(None, workspace, artifact)

            self.assertEqual((artifact / "README.md").read_text(), "deliverable")
            for name in bench.DERIVED_ARTIFACT_DIRS:
                self.assertFalse((artifact / name).exists())

    def test_artifact_archive_is_idempotent_with_dependency_symlinks(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source = root / "workspace/node_modules/.bin"
            source.mkdir(parents=True)
            (root / "workspace/node_modules/tool.js").write_text("tool")
            (source / "tool").symlink_to("../tool.js")
            artifact = root / "artifact/node_modules"

            bench._copy_to_artifact(root / "workspace/node_modules", artifact)
            bench._copy_to_artifact(root / "workspace/node_modules", artifact)

            self.assertTrue((artifact / ".bin/tool").is_symlink())
            self.assertEqual((artifact / ".bin/tool").read_text(), "tool")

    def test_resume_recovers_recorded_product_terminal_without_rerun(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            suite = bench.load_suite(write_source_less_suite(root))
            campaign = root / "campaign"
            run_dir = campaign / "workspaces" / "cli_qwen_001"
            run_dir.mkdir(parents=True)
            (run_dir / "uat-console.log").write_text(
                "start_epoch: 100\ncommand: commandagent\nend_epoch: 109\n"
                "product_exit: 0\n--- stdout tail ---\ncomplete\n"
                "--- stderr tail ---\n",
                encoding="utf-8",
            )
            metadata = bench.new_metadata(
                suite, "source-less-campaign", "run", root, {}, []
            )
            metadata["runs"][0]["status"] = "running"

            bench.normalize_interrupted_runs(
                suite, campaign, metadata, campaign / "uat-meta.json"
            )

            record = metadata["runs"][0]
            self.assertEqual(record["status"], "completed")
            self.assertEqual(record["product_exit"], 0)
            self.assertEqual(record["duration_seconds"], 9)
            self.assertTrue(record["resume_recovered_product_terminal"])
            self.assertTrue(
                (campaign / "artifacts/cli_qwen_001/acceptance-sheet.md").is_file()
            )

    def test_resume_skips_completed_run(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            suite = write_test_suite(root)
            campaign = root / "campaign"
            campaign.mkdir()
            metadata = bench.new_metadata(
                suite, "test-suite-campaign", "run", root, {}, []
            )
            metadata["runs"][0]["status"] = "completed"
            bench.write_metadata(campaign / "uat-meta.json", metadata)

            with (
                mock.patch.object(bench, "procure_run") as procure,
                mock.patch.object(bench, "run_product") as product,
            ):
                bench.process_runs(
                    suite,
                    root,
                    campaign,
                    metadata,
                    dry_run=False,
                    resume=True,
                )

            procure.assert_not_called()
            product.assert_not_called()
            self.assertEqual(metadata["runs"][0]["status"], "completed")

    def test_dry_run_procures_but_never_executes_product(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            suite = write_test_suite(root)
            campaign = root / "campaign"
            campaign.mkdir()
            metadata = bench.new_metadata(
                suite, "test-suite-dry-run", "dry-run", root, {}, []
            )
            bench.write_metadata(campaign / "uat-meta.json", metadata)

            with mock.patch.object(bench, "run_product") as product:
                bench.process_runs(
                    suite,
                    root,
                    campaign,
                    metadata,
                    dry_run=True,
                    resume=False,
                )

            product.assert_not_called()
            self.assertEqual(metadata["runs"][0]["status"], "dry-run-ready")
            self.assertTrue(
                (campaign / "artifacts" / "pipe_qwen_001" / "input.txt").is_file()
            )
            self.assertTrue(
                (
                    campaign / "artifacts" / "pipe_qwen_001" / "acceptance-sheet.md"
                ).is_file()
            )


class ScrubTests(unittest.TestCase):
    def test_name_only_is_allowed_and_value_is_masked(self) -> None:
        api_value = "Ab" + "1234567890abcdef"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "issue-analysis.md").write_text(
                f"GEMINI_API_KEY is not set\napi_key: {api_value}\n",
                encoding="utf-8",
            )
            result = bench.scrub_path(root)
            self.assertFalse(result.ok)
            self.assertEqual(result.findings[0]["detail"], f"Ab…({len(api_value)} chars)")
            self.assertNotIn(api_value, str(result.findings))

    def test_real_value_patterns_and_dangerous_paths_fail(self) -> None:
        token = "sk-" + "abcdefghijklmnopq"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / ".env").write_text("x=1", encoding="utf-8")
            (root / "token.txt").write_text(f"{token}\n", encoding="utf-8")
            result = bench.scrub_path(root)
            self.assertFalse(result.ok)
            self.assertTrue(
                any(item["kind"] == "dangerous_file" for item in result.findings)
            )
            self.assertTrue(
                any(item["kind"] == "secret_value" for item in result.findings)
            )

    def test_modern_openai_key_shape_is_detected(self) -> None:
        modern_key = "sk-" + "proj_example-key-material_123456789"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "event.jsonl").write_text(
                f"{modern_key}\n", encoding="utf-8"
            )

            result = bench.scrub_path(root)

            self.assertFalse(result.ok)
            self.assertTrue(
                any(item["kind"] == "secret_value" for item in result.findings)
            )
            self.assertNotIn(modern_key, str(result.findings))

    def test_scrub_allow_is_transferred_and_suppresses_matching_finding(self) -> None:
        token = "sk-" + "abcdefghijklmnopq"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "note.txt").write_text(f"{token}\n", encoding="utf-8")
            result = bench.scrub_path(root, ({"pattern": "sk-", "reason": "fixture"},))
            self.assertTrue(result.ok)
            self.assertEqual(result.allows[0]["reason"], "fixture")

    def test_word_internal_sk_prefix_is_not_reported(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "words.txt").write_text(
                "task-abcdefghijklmnopq\ndisk-abcdefghijklmnopq\n",
                encoding="utf-8",
            )
            result = bench.scrub_path(root)
            self.assertTrue(result.ok)
            self.assertEqual(result.findings, ())

    def test_sk_prefix_reported_in_boundary_contexts(self) -> None:
        token = "sk-" + "abcdefghijklmnop"
        lines = [
            token,
            f" {token}",
            f'"{token}"',
            f"={token}",
            f":{token}",
            f"1{token}",
            f"\\n{token}",
            f"\\t{token}",
            f"\\r{token}",
            f"\\u004a{token}",
        ]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "contexts.txt").write_text(
                "\n".join(lines) + "\n", encoding="utf-8"
            )
            result = bench.scrub_path(root)
            found_lines = sorted(
                item["line"]
                for item in result.findings
                if item["kind"] == "secret_value"
            )
            self.assertEqual(found_lines, list(range(1, len(lines) + 1)))

    def test_every_match_of_every_kind_on_a_line_is_reported(self) -> None:
        first_token = "sk-" + "abcdefghijklmnop"
        second_token = "sk-" + "qrstuvwxyzabcdef"
        first_value = "Ab" + "1234567890abcdef"
        second_value = "Cd" + "1234567890abcdef"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "many.txt").write_text(
                f"api_key: {first_value} token: {second_value} "
                f"{first_token} {second_token}\n",
                encoding="utf-8",
            )
            result = bench.scrub_path(root)
            kinds = [item["kind"] for item in result.findings]
            self.assertEqual(kinds.count("named_value"), 2)
            self.assertEqual(kinds.count("secret_value"), 2)
            self.assertEqual(kinds.count("named_adjacent_value"), 0)

    def test_code_expression_exclusion_only_in_source_files(self) -> None:
        code_value = "Configuration" + "Options"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for suffix in (".rs", ".ts", ".tsx", ".js", ".mjs", ".py"):
                (root / f"sample{suffix}").write_text(
                    f"token: {code_value},\n", encoding="utf-8"
                )
            (root / "notes.md").write_text(
                f"token: {code_value},\n", encoding="utf-8"
            )
            result = bench.scrub_path(root)
            named = [
                item for item in result.findings if item["kind"] == "named_value"
            ]
            self.assertEqual([item["path"] for item in named], ["notes.md"])

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "sample.py").write_text(
                "\n".join(
                    [
                        f"token: {code_value},",
                        f'token: "{code_value}",',
                        f"token: {code_value}2,",
                        f"token: {code_value}",
                        f"token: {code_value} extra",
                        f"token: {code_value}.callback()",
                    ]
                )
                + "\n",
                encoding="utf-8",
            )
            result = bench.scrub_path(root)
            found_lines = sorted(
                item["line"]
                for item in result.findings
                if item["kind"] == "named_value"
            )
            self.assertEqual(found_lines, [2, 3, 4, 5])

    def test_multiline_named_value_reported_once_as_adjacent(self) -> None:
        adjacent_value = "Ab" + "1234567890abcdef"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "multiline.txt").write_text(
                f"token:\n{adjacent_value}\n", encoding="utf-8"
            )
            result = bench.scrub_path(root)
            adjacent = [
                item
                for item in result.findings
                if item["kind"] == "named_adjacent_value"
            ]
            self.assertEqual(len(adjacent), 1)
            self.assertEqual(adjacent[0]["line"], 1)
            self.assertFalse(
                any(item["kind"] == "named_value" for item in result.findings)
            )

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "nextline.txt").write_text(
                f"plain text\napi_key: {adjacent_value}\n", encoding="utf-8"
            )
            result = bench.scrub_path(root)
            self.assertEqual(
                [
                    item["line"]
                    for item in result.findings
                    if item["kind"] == "named_value"
                ],
                [2],
            )
            self.assertFalse(
                any(
                    item["kind"] == "named_adjacent_value"
                    for item in result.findings
                )
            )

    def test_changed_patterns_detect_synthetic_secrets(self) -> None:
        synthetic = [
            ("secret_value", "sk-" + "abcdefghijklmnop"),
            ("secret_value", "AIza" + "A" * 35),
            ("secret_value", "ghp_" + "a" * 36),
            ("secret_value", "xoxb-" + "a" * 12),
            ("secret_value", "AKIA" + "A" * 16),
            ("secret_value", "eyJ" + "a" * 20 + "." + "b" * 10),
            ("secret_value", "BEGIN " + "RSA " + "PRIVATE KEY"),
            ("named_value", "api_key: " + "Ab1234567890abcdef"),
            ("named_adjacent_value", "token:\n" + "Ab1234567890abcdef"),
        ]
        for kind, content in synthetic:
            with self.subTest(kind=kind, prefix=content[:4]):
                with tempfile.TemporaryDirectory() as directory:
                    root = Path(directory)
                    (root / "secret.txt").write_text(
                        content + "\n", encoding="utf-8"
                    )
                    result = bench.scrub_path(root)
                    self.assertFalse(result.ok)
                    self.assertTrue(
                        any(item["kind"] == kind for item in result.findings)
                    )

    def test_allow_fingerprints_match_kind_and_value_and_reject_change(self) -> None:
        allowed = "Ab1234567890abcdef"
        changed = "Ab1234567890abcdeX"
        other = "Cd1234567890abcdef"
        fingerprints = {
            ("named_value", digest(allowed.encode("utf-8"))): "test value"
        }
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "values.txt").write_text(
                f"api_key: {allowed}\n"
                f"token: {changed}\n"
                f"secret: {other}\n"
                f"api_key: {other}\n",
                encoding="utf-8",
            )
            result = bench.scrub_path(root, allow_fingerprints=fingerprints)
            self.assertEqual(
                [
                    item["line"]
                    for item in result.findings
                    if item["kind"] == "named_value"
                ],
                [2, 3, 4],
            )
        wrong_kind = {
            ("secret_value", digest(allowed.encode("utf-8"))): "test value"
        }
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "value.txt").write_text(
                f"api_key: {allowed}\n", encoding="utf-8"
            )
            result = bench.scrub_path(root, allow_fingerprints=wrong_kind)
            self.assertFalse(result.ok)

    def test_listed_fingerprint_is_reported_without_the_option(self) -> None:
        token = "sk-" + "abcdefghijklmnop"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "note.txt").write_text(f"{token}\n", encoding="utf-8")
            allow = root / "allow.sha256"
            allow.write_text(
                f"secret_value {digest(token.encode('utf-8'))} test value\n",
                encoding="utf-8",
            )
            plain = bench.scrub_path(root)
            self.assertFalse(plain.ok)
            self.assertEqual(
                [item["kind"] for item in plain.findings], ["secret_value"]
            )
            explicit = bench.scrub_path(
                root, allow_fingerprints=bench.load_allow_fingerprints(allow)
            )
            self.assertTrue(explicit.ok)
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                code = bench.main(["scrub", "--path", str(root / "note.txt")])
            self.assertEqual(code, 3)
            self.assertIn("secret_value", out.getvalue())

    def test_allow_fingerprint_file_validation_fails_closed(self) -> None:
        token = "sk-" + "abcdefghijklmnop"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            note = root / "note.txt"
            note.write_text(f"{token}\n", encoding="utf-8")
            allow = root / "allow.sha256"
            allow.write_text(
                f"secret_value {digest(token.encode('utf-8'))} test value\n",
                encoding="utf-8",
            )
            with self.assertRaises(bench.BenchError):
                bench.load_allow_fingerprints(root / "missing.sha256")
            with self.assertRaises(bench.BenchError):
                bench.load_allow_fingerprints(root)
            malformed = [
                "secret_value not-a-digest reason\n",
                f"unknown_kind {'a' * 64} reason\n",
                f"secret_value {'a' * 64}\n",
                f"secret_value {'a' * 64} \n",
                f"secret_value {'a' * 64} reason\n\n",
            ]
            for content in malformed:
                with self.subTest(content=content.strip()):
                    allow.write_text(content, encoding="utf-8")
                    with self.assertRaises(bench.BenchError):
                        bench.load_allow_fingerprints(allow)
            err = io.StringIO()
            with contextlib.redirect_stderr(err):
                missing_code = bench.main(
                    [
                        "scrub",
                        "--path",
                        str(note),
                        "--allow-fingerprints",
                        str(root / "missing.sha256"),
                    ]
                )
            self.assertEqual(missing_code, 2)
            malformed_allow = root / "malformed.sha256"
            malformed_allow.write_text("broken list\n", encoding="utf-8")
            err = io.StringIO()
            with contextlib.redirect_stderr(err):
                bad_code = bench.main(
                    [
                        "scrub",
                        "--path",
                        str(note),
                        "--allow-fingerprints",
                        str(malformed_allow),
                    ]
                )
            self.assertEqual(bad_code, 2)
            valid_allow = root / "valid.sha256"
            valid_allow.write_text(
                f"secret_value {digest(token.encode('utf-8'))} test value\n",
                encoding="utf-8",
            )
            self.assertEqual(
                bench.main(
                    [
                        "scrub",
                        "--allow-fingerprints",
                        str(valid_allow),
                        "--check-allow-list",
                    ]
                ),
                0,
            )

    def test_allow_fingerprint_errors_do_not_echo_line_content(self) -> None:
        secret_like = "sk-" + "abcdefghijklmnop"
        with tempfile.TemporaryDirectory() as directory:
            allow = Path(directory) / "allow.sha256"
            allow.write_text(
                f"{secret_like} {'a' * 64} reason\n", encoding="utf-8"
            )
            with self.assertRaises(bench.BenchError) as caught:
                bench.load_allow_fingerprints(allow)
            message = str(caught.exception)
            self.assertIn(":1:", message)
            self.assertNotIn(secret_like, message)

    def test_scrub_ci_output_prints_path_line_and_kind_only(self) -> None:
        token = "sk-" + "abcdefghijklmnop"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "note.txt").write_text(
                f"first line\nkey {token}\n", encoding="utf-8"
            )
            (root / "clean.txt").write_text("nothing here\n", encoding="utf-8")
            previous = Path.cwd()
            os.chdir(root)
            try:
                out = io.StringIO()
                with contextlib.redirect_stdout(out):
                    code = bench.main(["scrub", "--path", "note.txt", "--ci"])
                self.assertEqual(code, 3)
                self.assertEqual(
                    out.getvalue().splitlines(),
                    ["finding note.txt\t2\tsecret_value"],
                )
                self.assertNotIn(token, out.getvalue())
                self.assertNotIn("chars", out.getvalue())
                clean_out = io.StringIO()
                with contextlib.redirect_stdout(clean_out):
                    clean_code = bench.main(
                        ["scrub", "--path", "clean.txt", "--ci"]
                    )
                self.assertEqual(clean_code, 0)
                self.assertEqual(clean_out.getvalue(), "")
            finally:
                os.chdir(previous)

    def test_escape_path_only_keeps_safe_path_characters(self) -> None:
        self.assertEqual(
            bench.escape_path(" lead\n::##[日\x01"),
            "\\x20lead\\x0a\\x3a\\x3a\\x23\\x23\\x5b"
            "\\xe6\\x97\\xa5\\x01",
        )
        self.assertEqual(
            bench.escape_path("safe/path.name-1_x"),
            "safe/path.name-1_x",
        )

    def test_tracked_fingerprint_command_outputs_only_fingerprints(self) -> None:
        token = "sk-" + "abcdefghijklmnop"
        named = "Ab1234567890abcdef"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            subprocess.run(
                ["git", "-C", str(root), "init", "-q"], check=True
            )
            (root / "note.txt").write_text(
                f"{token}\napi_key: {named}\n", encoding="utf-8"
            )
            subprocess.run(
                ["git", "-C", str(root), "add", "note.txt"], check=True
            )
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                code = bench.main(
                    [
                        "scrub-fingerprints",
                        "--root",
                        str(root),
                        "--reason",
                        "code expression",
                    ]
                )
            self.assertEqual(code, 0)
            lines = out.getvalue().splitlines()
            self.assertEqual(
                lines,
                [
                    f"named_value {digest(named.encode('utf-8'))} "
                    "code expression",
                    f"secret_value {digest(token.encode('utf-8'))} "
                    "code expression",
                ],
            )
            self.assertNotIn(token, out.getvalue())
            self.assertNotIn(named, out.getvalue())
            allow = root / "allow.sha256"
            allow.write_text(lines[0] + "\n", encoding="utf-8")
            filtered = io.StringIO()
            with contextlib.redirect_stdout(filtered):
                filtered_code = bench.main(
                    [
                        "scrub-fingerprints",
                        "--root",
                        str(root),
                        "--allow-fingerprints",
                        str(allow),
                    ]
                )
            self.assertEqual(filtered_code, 0)
            self.assertEqual(
                filtered.getvalue().splitlines(),
                [f"secret_value {digest(token.encode('utf-8'))} test value"],
            )
            loaded = bench.load_allow_fingerprints(allow)
            self.assertIn(
                ("named_value", digest(named.encode("utf-8"))), loaded
            )


if __name__ == "__main__":
    unittest.main()
