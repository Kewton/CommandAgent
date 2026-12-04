#!/usr/bin/env bash
set -euo pipefail

export RUSTFLAGS="-D warnings"

echo "Ignored Rust tests: 68 on Linux, 66 on macOS; the 10 PTY cases run nightly via scripts/ci-pty.sh (documented in docs/dev/ci-ignored-tests.md)"
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
# `--all-targets` runs every test target, including corpus_regression,
# generality_guardrails, and conformance (none of them is #[ignore]d), so they
# are not invoked a second time here. The run log is checked below so that a
# target which stops being built or run fails the run instead of passing as a
# silent coverage gap.
rust_log="$(mktemp)"
providerless_report=""
cleanup() {
  rm -f "$rust_log"
  if [ -n "$providerless_report" ]; then
    rm -f "$providerless_report"
  fi
}
trap cleanup EXIT
cargo test --all-targets 2>&1 | tee "$rust_log"
python3 - "$rust_log" <<'PY'
import pathlib
import re
import sys

required = ("corpus_regression", "generality_guardrails", "conformance")
lines = [
    re.sub(r"\x1b\[[0-9;]*m", "", line)
    for line in pathlib.Path(sys.argv[1])
    .read_text(encoding="utf-8", errors="replace")
    .splitlines()
]
# Every test block cargo starts — `Running <source> (<exe>)` for any source path,
# and `Doc-tests <crate>` — closes the previous block, whatever the source's
# directory is. Limiting the boundaries to `unittests`, `tests/`, and `benches/`
# let a block whose next target lives elsewhere (e.g. `checks/smoke.rs`) stay
# open and borrow that target's result.
block_start_re = re.compile(r"^\s*(?:Running |Doc-tests )")
#
# Some lib-test blocks interleave child-process output, so a block can hold
# several `test result:` lines; the block's own summary is its last one. The
# `running N tests` line right after the start declares how many tests the block
# ran, so the last result must add up to exactly N (passed + failed + ignored +
# measured + filtered out) with 0 failed.
#
# A required target is matched on its exact source path (`tests/<name>.rs`, with
# the ` (` that follows it) and on the executable name in parentheses, because
# cargo prints both: `Running tests/conformance.rs (.../deps/conformance-<hash>)`.
# A prefix match would also accept another target whose source merely starts with
# the required name (e.g. `tests/conformance.rs-smoke.rs`), and a source match
# alone would accept a block whose binary is a different target. The parenthesized
# path is taken greedily up to the line's last `)`, so a parent directory whose
# name contains parentheses is still read whole.
result_re = re.compile(
    r"test result: (\S+)\. (\d+) passed; (\d+) failed; (\d+) ignored; "
    r"(\d+) measured; (\d+) filtered out"
)
running = [
    index
    for index, line in enumerate(lines)
    if block_start_re.match(line)
]
problems = []
for target in required:
    source_re = re.compile(rf"^\s*Running tests/{re.escape(target)}\.rs \((.+)\)\s*$")
    match = None
    start = None
    for index in running:
        match = source_re.match(lines[index])
        if match:
            start = index
            break
    if start is None:
        problems.append(f"{target}: no Running tests/{target}.rs line in the --all-targets log")
        continue
    executable = pathlib.PurePath(match.group(1)).name
    if re.sub(r"-[0-9a-f]+$", "", executable) != target:
        problems.append(f"{target}: Running line names executable {executable}")
        continue
    end = next((index for index in running if index > start), len(lines))
    block = lines[start + 1 : end]
    declared = next(
        (
            int(match.group(1))
            for line in block
            if (match := re.match(r"running (\d+) tests?$", line.strip()))
        ),
        None,
    )
    if declared is None:
        problems.append(f"{target}: no 'running N tests' line")
        continue
    results = [match for line in block if (match := result_re.match(line.strip()))]
    if not results:
        problems.append(f"{target}: no test result line before the next target")
        continue
    summary = results[-1]
    counts = [int(summary.group(index)) for index in range(2, 7)]
    total = sum(counts)
    if summary.group(1) != "ok" or counts[0] < 1 or counts[1] != 0 or total != declared:
        problems.append(
            f"{target}: declared {declared} tests, summary "
            f"{summary.group(0)} (total {total})"
        )
if problems:
    print(
        "cargo test --all-targets did not run and pass every required target:",
        file=sys.stderr,
    )
    for problem in problems:
        print(f"  {problem}", file=sys.stderr)
    sys.exit(1)
print("all-targets log ran and passed: " + ", ".join(required))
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
cargo deny check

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
  workspace/management/scripts
python3 -m pytest tests/test_codex_orchestrate.py -q
python3 -m unittest discover -s workspace/management/scripts -p 'test_*.py'
ruff check --isolated --select E4,E7,E9,F,I --ignore E402 tests/test_prepare_issue_worktree.py
python3 -m pytest tests/test_prepare_issue_worktree.py -q
python3 tests/eval/test_acceptance_contract.py
python3 tests/eval/test_completion_contract_snapshots.py
python3 tests/eval/test_false_positive_regression.py

shellcheck scripts/*.sh
shellcheck -x examples/operator-root/setup.sh examples/operator-root/tools/*.sh
