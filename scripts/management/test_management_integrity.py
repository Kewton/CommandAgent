#!/usr/bin/env python3
"""Guard copied management assets against drift and frozen archive originals."""

from __future__ import annotations

import hashlib
import json
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MANIFEST = ROOT / "tests/fixtures/management.sha256"
ARCHIVE_PREFIXES = ("workspace/management/", "dev-reports/")
REDUCED_FIXTURE_COPY = "tests/fixtures/management/issue-459/fixture-results.json"
REDUCED_FIXTURE_ORIGINAL = "dev-reports/issue-459/fixture-results.json"
DFIX_RUN_LIMIT = "workspace/management/runs/uat-test0717-dfix-002/"


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


class ManagementIntegrityTests(unittest.TestCase):
    def entries(self) -> list[tuple[str, str]]:
        entries: list[tuple[str, str]] = []
        for line in MANIFEST.read_text(encoding="utf-8").splitlines():
            if not line.strip():
                continue
            digest, relative = line.split("  ", 1)
            self.assertRegex(digest, r"^[0-9a-f]{64}$")
            entries.append((digest, relative))
        return entries

    def source_for(self, relative: str) -> Path | None:
        if relative.startswith("scripts/management/"):
            rest = relative.removeprefix("scripts/management/")
            if "/" not in rest:
                if rest in {"classes.toml", "evidence-families.toml"}:
                    return ROOT / "workspace/management" / rest
                return ROOT / "workspace/management/scripts" / rest
            return ROOT / "workspace/management" / rest
        if relative.startswith("tests/fixtures/band-catalog/"):
            return ROOT / "workspace/management/runs" / Path(relative).name
        if relative.startswith("tests/fixtures/score-retrospective/"):
            rest = relative.removeprefix("tests/fixtures/score-retrospective/")
            return ROOT / rest
        if relative.startswith("tests/fixtures/management/"):
            rest = relative.removeprefix("tests/fixtures/management/")
            if rest == "issue-459/fixture-results.json":
                return ROOT / REDUCED_FIXTURE_ORIGINAL
            return ROOT / "workspace/management" / rest
        if relative.startswith("src/planner/profiles/community_mini_app/assets/"):
            name = Path(relative).name
            if name == "app-spec.schema.yaml":
                return ROOT / "workspace/management/bench/community/synthetic-community/schema/app-spec.schema.yaml"
            if name == "computed-chain-app.spec.yaml":
                return ROOT / "workspace/management/bench/community/appspec-schema/positive/computed-chain/app.spec.yaml"
        return None

    def archive_root_for(self, source: Path) -> Path:
        parts = source.relative_to(ROOT).parts
        if parts[:2] == ("workspace", "management"):
            return ROOT / "workspace" / "management"
        if parts[:1] == ("dev-reports",):
            return ROOT / "dev-reports"
        self.fail(f"canonical copy source is outside archive roots: {source}")
        raise AssertionError("unreachable")

    def test_manifest_copies_and_frozen_originals_match(self) -> None:
        entries = self.entries()
        self.assertTrue(entries)
        old_entries = [entry for entry in entries if entry[1].startswith(ARCHIVE_PREFIXES)]
        copy_entries = [entry for entry in entries if not entry[1].startswith(ARCHIVE_PREFIXES)]
        self.assertTrue(old_entries, "manifest lost frozen archive originals")
        self.assertTrue(copy_entries, "manifest lost canonical copies")
        for digest, relative in entries:
            path = ROOT / relative
            if relative.startswith(ARCHIVE_PREFIXES):
                if not path.is_file():
                    continue
                self.assertEqual(sha256(path), digest, f"frozen original changed: {relative}")
                continue
            self.assertTrue(path.is_file(), f"canonical copy missing: {relative}")
            self.assertEqual(sha256(path), digest, f"canonical copy changed: {relative}")
            source = self.source_for(relative)
            self.assertIsNotNone(source, f"canonical copy has no source mapping: {relative}")
            archive_root = self.archive_root_for(source)
            if archive_root.exists() and not source.is_file():
                self.fail(f"canonical copy original is missing: {relative} -> {source}")
            if not source.is_file():
                continue
            if relative == REDUCED_FIXTURE_COPY:
                self.assert_reduced_fixture_matches_original(path, source)
            else:
                self.assertEqual(
                    sha256(source),
                    digest,
                    f"canonical copy differs from frozen original: {relative}",
                )

    def assert_reduced_fixture_matches_original(self, copy_path: Path, source: Path) -> None:
        copy = json.loads(copy_path.read_text(encoding="utf-8"))
        original = json.loads(source.read_text(encoding="utf-8"))
        self.assertEqual(set(copy), {"results"})
        for item in copy["results"]:
            self.assertEqual(set(item), {"case", "source_sha256"})
        def projection(data: dict) -> list[dict]:
            return [
                {"case": item["case"], "source_sha256": item["source_sha256"]}
                for item in data["results"]
            ]

        self.assertEqual(projection(copy), projection(original))

    def test_every_new_copy_file_has_a_manifest_row(self) -> None:
        entries = {relative for _, relative in self.entries()}
        for base in (
            "tests/fixtures/management",
            "src/planner/profiles/community_mini_app/assets",
        ):
            root = ROOT / base
            self.assertTrue(root.is_dir(), f"missing copy directory: {base}")
            for path in sorted(root.rglob("*")):
                if path.is_file():
                    relative = str(path.relative_to(ROOT))
                    self.assertIn(relative, entries, f"copy file missing from manifest: {relative}")

    def test_copied_suites_reference_existing_paths(self) -> None:
        suite_root = ROOT / "scripts/management/bench"
        suite_files = sorted((suite_root / "suites").glob("*.toml"))
        suite_files += sorted((suite_root / "directive-suites").glob("*.toml"))
        self.assertTrue(suite_files)
        dfix_root_exists = (ROOT / DFIX_RUN_LIMIT).exists()
        for suite in suite_files:
            for line in suite.read_text(encoding="utf-8").splitlines():
                stripped = line.strip()
                if not stripped.startswith(
                    (
                        "path = ",
                        "script = ",
                        "base_suite = ",
                        "contract = ",
                        "recording = ",
                        "workspace_fixture = ",
                    )
                ):
                    continue
                value = stripped.split("=", 1)[1].strip().strip('"')
                if value.startswith(("scripts/management/", "tests/fixtures/")):
                    self.assertTrue(
                        (ROOT / value).exists(),
                        f"{suite.name}: missing referenced path {value}",
                    )
                elif (
                    suite.name in {"dfix-synthesis.toml", "investigation-data.toml"}
                    and value.startswith(DFIX_RUN_LIMIT)
                ):
                    if dfix_root_exists:
                        self.assertTrue(
                            (ROOT / value).exists(),
                            f"{suite.name}: missing documented run fixture {value}",
                        )
                else:
                    self.fail(f"{suite.name}: path outside copied data: {value}")


if __name__ == "__main__":
    unittest.main()
