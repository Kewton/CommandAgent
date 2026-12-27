#!/usr/bin/env bash
set -euo pipefail

export RUSTFLAGS="-D warnings"

echo "Ignored Rust tests: 78 on Linux, 75 on macOS; the 14 PTY cases run nightly via scripts/ci-pty.sh (documented in docs/dev/ci-ignored-tests.md)"
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
# `cargo nextest run --all-targets` runs every test target, including
# corpus_regression, generality_guardrails, and conformance (none of them is
# #[ignore]d), so they are not invoked a second time here. nextest does not run
# doctests, so `cargo test --doc` runs next and fails the job if a documented
# example breaks. After both runs, the JUnit report that the `ci` profile writes
# is read back together with Cargo's resolved targets: a required target that
# stops being built or run, points at another source, or has a single failed
# test fails the job instead of passing as a silent coverage gap. The tool is
# pinned in `.github/workflows/ci.yml`; a contributor without it can still run
# plain `cargo test --all-targets`, which this script does not require.
RUST_TEST_JUNIT="$PWD/target/nextest/ci/junit.xml"
rust_log=""
cargo_metadata=""
providerless_report=""
cleanup() {
  if [ -n "$rust_log" ]; then
    rm -f "$rust_log"
  fi
  if [ -n "$cargo_metadata" ]; then
    rm -f "$cargo_metadata"
  fi
  if [ -n "$providerless_report" ]; then
    rm -f "$providerless_report"
  fi
  return 0
}
# Set before the first `mktemp`, so a `mktemp` failure cannot leave an earlier
# temporary file behind without a cleanup handler.
trap cleanup EXIT
rust_log="$(mktemp)"
cargo_metadata="$(mktemp)"
rm -f "$RUST_TEST_JUNIT"
cargo nextest run --all-targets --profile ci --no-fail-fast 2>&1 | tee "$rust_log"
cargo test --doc
# The target's source cannot be inferred from a left-over tests/<name>.rs, so
# read Cargo's own resolution. `--no-deps` resolves the manifest without
# building anything.
cargo metadata --no-deps --format-version 1 > "$cargo_metadata"
python3 - "$RUST_TEST_JUNIT" "$rust_log" "$cargo_metadata" <<'PY'
import json
import os
import pathlib
import re
import sys
import tomllib
import xml.etree.ElementTree as ET

junit_path, log_path, metadata_path = sys.argv[1], sys.argv[2], sys.argv[3]
required = ("corpus_regression", "generality_guardrails", "conformance")


def resolve_test_source(metadata, package, target):
    """The source Cargo compiles for `package`'s test target `target`.

    A left-over `tests/<name>.rs` proves nothing: a `[[test]]` entry can point
    the same name at another file, and the JUnit suite would still be
    `<package>::<name>`. Comparing Cargo's `src_path` checks the file the run
    actually compiled, which is what the develop version did by matching the
    log's source path and executable name.

    Returns the source as Cargo reports it, as a path relative to the manifest
    directory and normalized lexically. Neither side is resolved: if
    `tests/<name>.rs` were a symlink to another file, resolving would hide the
    mismatch and the target would pass from the wrong source.
    """
    packages = [entry for entry in metadata.get("packages", []) if entry.get("name") == package]
    if len(packages) != 1:
        return None, f"cargo metadata lists {len(packages)} packages named {package}"
    package_entry = packages[0]
    targets = [
        entry
        for entry in package_entry.get("targets", [])
        if "test" in entry.get("kind", []) and entry.get("name") == target
    ]
    if len(targets) != 1:
        return None, f"cargo metadata lists {len(targets)} test targets named {target}"
    manifest_dir = os.path.dirname(package_entry["manifest_path"])
    source = os.path.relpath(targets[0]["src_path"], manifest_dir)
    return os.path.normpath(source), None


manifest = pathlib.Path("Cargo.toml")
try:
    package = tomllib.loads(manifest.read_text(encoding="utf-8"))["package"]["name"]
except (OSError, KeyError, tomllib.TOMLDecodeError) as error:
    print(f"cannot read the package name from {manifest}: {error}", file=sys.stderr)
    sys.exit(1)

try:
    metadata = json.loads(pathlib.Path(metadata_path).read_text(encoding="utf-8"))
except (OSError, json.JSONDecodeError) as error:
    print(f"cannot read cargo metadata: {error}", file=sys.stderr)
    sys.exit(1)

try:
    root = ET.parse(junit_path).getroot()
except (OSError, ET.ParseError) as error:
    print(
        f"cargo nextest wrote no readable JUnit report at {junit_path}: {error}\n"
        "The --all-targets nextest run did not reach a verdict.",
        file=sys.stderr,
    )
    sys.exit(1)

# nextest names an integration target's suite with its full ID,
# `<package>::<binary>`, so match that whole string. Matching only the part
# after the last `::` would let `other_package::conformance` stand in for
# `commandagent::conformance`, which is what the develop check's source-path
# and executable match prevented.
suites = {}
for suite in root.iter("testsuite"):
    suites.setdefault(suite.get("name", ""), []).append(suite)

problems = []
for target in required:
    source, error = resolve_test_source(metadata, package, target)
    if error is not None:
        problems.append(f"{target}: {error}")
        continue
    expected = os.path.normpath(os.path.join("tests", f"{target}.rs"))
    if source != expected:
        problems.append(f"{target}: Cargo resolves this target to {source}, not {expected}")
        continue
    full_id = f"{package}::{target}"
    matches = suites.get(full_id, [])
    if not matches:
        problems.append(f"{target}: no JUnit testsuite named {full_id}")
        continue
    # A test binary runs once, so its target has exactly one testsuite. More than
    # one means the report cannot be attributed and is not trusted.
    if len(matches) != 1:
        problems.append(f"{target}: {len(matches)} JUnit testsuites named {full_id}")
        continue
    suite = matches[0]
    cases = suite.findall("testcase")
    ran = [
        case
        for case in cases
        if case.find("skipped") is None and case.find("failure") is None and case.find("error") is None
    ]
    failed = [
        case
        for case in cases
        if case.find("failure") is not None or case.find("error") is not None
    ]
    declared = int(suite.get("tests") or 0)
    if declared != len(cases):
        problems.append(
            f"{target}: testsuite declares {declared} tests, report holds {len(cases)}"
        )
        continue
    if not ran:
        problems.append(f"{target}: no case ran")
    if failed:
        names = ", ".join(case.get("name", "?") for case in failed[:5])
        problems.append(f"{target}: {len(failed)} failed ({names})")
if problems:
    print(
        "cargo nextest run --all-targets did not run and pass every required target:",
        file=sys.stderr,
    )
    for problem in problems:
        print(f"  {problem}", file=sys.stderr)
    sys.exit(1)

# A nextest run exits non-zero on failure and the `set -e` above would have
# stopped, but the log line is printed so the executed and skipped counts are
# visible next to the doctest summary instead of only inside the JUnit file.
for line in pathlib.Path(log_path).read_text(encoding="utf-8", errors="replace").splitlines():
    if re.match(r"^\s*Summary \[", re.sub(r"\x1b\[[0-9;]*m", "", line)):
        print(re.sub(r"\x1b\[[0-9;]*m", "", line).strip())
print("all-targets junit ran and passed: " + ", ".join(required))
PY

# The providerless black-box cases run the built binary through tests/cli_cases/harness.py,
# so the binary is built first. The three pytest modules (not the runner alone) also check
# that the 149-case manifest is registered without gaps or overlap. The junit report keeps
# the executed count in the log, and a skipped test fails the run instead of counting as a pass.
echo "Providerless black-box cases (pytest: CLI/config, doctor, docs/install/REPL)"
cargo build --bin commandagent
python3 -c '
import sys

sys.path.insert(0, "tests")
from cli_cases import harness

print("providerless network guard: " + harness.detect_guard().name)
' || echo "providerless network guard: unavailable (the pytest run below fails closed)"
providerless_report="$(mktemp)"
python3 -m pytest -q -ra --junitxml="$providerless_report" \
  tests/test_providerless_cli.py \
  tests/test_providerless_doctor.py \
  tests/test_providerless_docs_install.py
python3 -c '
import sys
import xml.etree.ElementTree as ET

cases = list(ET.parse(sys.argv[1]).getroot().iter("testcase"))
failed = [c for c in cases if c.find("failure") is not None or c.find("error") is not None]
skipped = [
    c
    for c in cases
    if any(s.get("type") != "pytest.xfail" for s in c.findall("skipped"))
]
print("providerless pytest: %d executed, %d failed, %d skipped" % (len(cases), len(failed), len(skipped)))
sys.exit(1 if not cases or failed or skipped else 0)
' "$providerless_report"

echo "Rust dependency advisories, licenses, and bans (cargo-deny)"
cargo deny check bans licenses sources

echo "GUI production dependency audit (npm)"
npm audit --omit=dev --audit-level=high --prefix gui

python3 scripts/validate_codex_skills.py --tracked-only
ruff check --isolated --select E4,E7,E9,F,I --ignore E402 \
  scripts/codex_orchestrate.py \
  scripts/validate_codex_skills.py \
  scripts/ci/linux_strict_capability_probe.py \
  tests/test_codex_orchestrate.py \
  tests/cli_cases/harness.py \
  tests/test_providerless_cli.py \
  tests/test_providerless_doctor.py \
  tests/test_providerless_docs_install.py \
  examples/operator-root/rehearse/fake_model.py \
  workspace/management/scripts \
  scripts/management
python3 -m pytest tests/test_codex_orchestrate.py -q
python3 -m unittest discover -s workspace/management/scripts -p 'test_*.py'
python3 -m unittest discover -s scripts/management -p 'test_*.py'
ruff check --isolated --select E4,E7,E9,F,I --ignore E402 \
  scripts/agy-parallel.py \
  tests/test_agy_parallel.py
python3 -m pytest tests/test_agy_parallel.py -q
ruff check --isolated --select E4,E7,E9,F,I --ignore E402 tests/test_worker_sandbox.py
python3 -m pytest tests/test_worker_sandbox.py -q
ruff check --isolated --select E4,E7,E9,F,I --ignore E402 \
  tests/test_verify_rust_tests.py
python3 -m pytest tests/test_verify_rust_tests.py -q
ruff check --isolated --select E4,E7,E9,F,I --ignore E402 tests/test_prepare_issue_worktree.py
python3 -m pytest tests/test_prepare_issue_worktree.py -q
ruff check --isolated --select E4,E7,E9,F,I --ignore E402 \
  scripts/check_dispatch_contract.py \
  tests/test_check_dispatch_contract.py
python3 -m pytest tests/test_check_dispatch_contract.py -q
python3 tests/eval/test_acceptance_contract.py
python3 tests/eval/test_completion_contract_snapshots.py
python3 tests/eval/test_false_positive_regression.py

shellcheck scripts/*.sh scripts/release/*.sh
shellcheck -x examples/operator-root/setup.sh examples/operator-root/tools/*.sh
