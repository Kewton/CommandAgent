"""Black-box cases for scripts/check_dispatch_contract.py (Issue #1295).

Every case writes its inputs under ``tmp_path`` and runs the checker as a
child process. The checker is read-only, performs no network access and calls
no other tool, so the suite uses the real script rather than importing it.

The boundary is the parsed ``goal`` string, not the file: a YAML ``|-`` block
holds exactly the body, while ``|`` (clip) keeps one trailing newline and
``|+`` (keep) keeps every trailing newline. The runner slices the goal before
serialization, so an 8,000-character body written as ``goal: |`` parses back as
8,001 and the contract parser refuses it.
"""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "check_dispatch_contract.py"

# The closing section is part of every fixture so the length cases measure the
# length check alone. The fixtures end without a trailing newline so `|-`
# round-trips the length exactly.
RULES = "\n## Rules\nKeep every gate, prohibition and acceptance condition."


def goal_with_rules(length: int, unit: str = "A") -> str:
    """A goal of exactly ``length`` Unicode scalars ending in the rules block."""
    return unit * (length - len(RULES)) + RULES


def indent_body(goal: str) -> str:
    return "\n".join("  " + line if line else "" for line in goal.split("\n"))


def literal(goal: str, style: str = "|-") -> str:
    return f"goal: {style}\n{indent_body(goal)}\n"


def write_contract(path: Path, goal: str, style: str = "|-") -> Path:
    path.write_text(literal(goal, style), encoding="utf-8")
    return path


def run(
    *args: str | Path, timeout: float | None = None
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(SCRIPT), *map(str, args)],
        check=False,
        capture_output=True,
        text=True,
        timeout=timeout,
    )


FOLDED_RULES = ["", "## Rules", "", "Keep every gate, prohibition and acceptance condition."]


def folded_contract(
    path: Path, filler: str, style: str = ">-", extra_newlines: int = 0
) -> Path:
    lines = [filler, *FOLDED_RULES]
    body = "\n".join("  " + line if line else "" for line in lines)
    path.write_text(
        f"goal: {style}\n{body}\n" + "\n" * extra_newlines, encoding="utf-8"
    )
    return path


def test_valid_contract_passes(tmp_path: Path) -> None:
    contract = write_contract(tmp_path / "issue.yaml", goal_with_rules(100))

    result = run(contract)

    assert result.returncode == 0, result.stderr


def test_unknown_sibling_fields_are_tolerated(tmp_path: Path) -> None:
    contract = tmp_path / "issue.yaml"
    contract.write_text(
        literal(goal_with_rules(100))
        + "task: abc\nscope:\n  allow:\n    - scripts/\n",
        encoding="utf-8",
    )

    result = run(contract)

    assert result.returncode == 0, result.stderr


def test_checker_does_not_modify_the_contract(tmp_path: Path) -> None:
    contract = write_contract(tmp_path / "issue.yaml", goal_with_rules(100))
    before = contract.read_bytes()

    result = run(contract)

    assert result.returncode == 0, result.stderr
    assert contract.read_bytes() == before


@pytest.mark.parametrize("length, expected", [(7999, 0), (8000, 0), (8001, 1)])
def test_boundary_7999_8000_8001_strip_chomping(
    tmp_path: Path, length: int, expected: int
) -> None:
    goal = goal_with_rules(length)
    contract = write_contract(tmp_path / f"{length}.yaml", goal)

    result = run(contract)

    assert result.returncode == expected, result.stderr
    if expected:
        assert "8001 > 8000" in result.stderr


def test_literal_block_clip_newline_turns_8000_into_8001_and_fails(
    tmp_path: Path,
) -> None:
    contract = write_contract(
        tmp_path / "clip.yaml", goal_with_rules(8000), style="|"
    )

    result = run(contract)

    assert result.returncode == 1
    assert "8001 > 8000" in result.stderr


def test_keep_chomping_extra_newlines_fail(tmp_path: Path) -> None:
    goal = goal_with_rules(7998)
    contract = tmp_path / "keep.yaml"
    contract.write_text(f"goal: |+\n{indent_body(goal)}\n\n\n", encoding="utf-8")

    result = run(contract)

    assert result.returncode == 1
    assert "8001 > 8000" in result.stderr


@pytest.mark.parametrize("length, expected", [(7999, 0), (8000, 0), (8001, 1)])
def test_japanese_boundary_7999_8000_8001(
    tmp_path: Path, length: int, expected: int
) -> None:
    goal = goal_with_rules(length, unit="あ")
    contract = write_contract(tmp_path / f"ja-{length}.yaml", goal)

    result = run(contract)

    assert result.returncode == expected, result.stderr
    if expected:
        assert "8001 > 8000" in result.stderr
        assert "utf-16 code units 8001" in result.stderr
        assert f"utf-8 bytes {len(goal.encode('utf-8'))}" in result.stderr


def test_non_bmp_emoji_utf16_overflow_fails(tmp_path: Path) -> None:
    emoji = "\U0001F6A8"
    goal = goal_with_rules(8000 - len(emoji)) + emoji
    assert len(goal) == 8000
    contract = write_contract(tmp_path / "emoji.yaml", goal)

    result = run(contract)

    assert result.returncode == 1
    assert "8001 > 8000" in result.stderr
    assert "unicode scalars 8000" in result.stderr
    assert "utf-16 code units 8001" in result.stderr


def test_strip_masking_does_not_hide_oversize(tmp_path: Path) -> None:
    goal = goal_with_rules(8000) + "  "
    assert len(goal.strip()) == 8000
    contract = write_contract(tmp_path / "strip.yaml", goal)

    result = run(contract)

    assert result.returncode == 1
    assert "8002 > 8000" in result.stderr


def test_missing_rules_section_fails(tmp_path: Path) -> None:
    contract = write_contract(tmp_path / "no-rules.yaml", "A" * 100)

    result = run(contract)

    assert result.returncode == 1
    assert "missing" in result.stderr
    assert "## Rules" in result.stderr


def test_rules_with_closing_hashes_passes(tmp_path: Path) -> None:
    goal = "Objective.\n\n## Rules ##\nKeep the gates.\n"
    contract = write_contract(tmp_path / "closing-hashes.yaml", goal)

    result = run(contract)

    assert result.returncode == 0, result.stderr


def test_rules_with_only_a_subheading_fails(tmp_path: Path) -> None:
    goal = "Objective.\n\n## Rules\n\n### Nothing here\n"
    contract = write_contract(tmp_path / "subheading.yaml", goal)

    result = run(contract)

    assert result.returncode == 1
    assert "has no content" in result.stderr


@pytest.mark.parametrize(
    "section",
    [
        "\n## Rules\n\n",
        "\n## Rules\n\n<!-- keep the gates -->\n",
    ],
)
def test_empty_rules_section_fails(tmp_path: Path, section: str) -> None:
    contract = write_contract(tmp_path / "empty-rules.yaml", "Objective." + section)

    result = run(contract)

    assert result.returncode == 1
    assert "has no content" in result.stderr


@pytest.mark.parametrize("fence", ["```", "~~~"])
def test_fenced_code_rules_heading_does_not_satisfy_check(
    tmp_path: Path, fence: str
) -> None:
    goal = f"Objective.\n\n{fence}markdown\n## Rules\nKeep the gates.\n{fence}\n"
    contract = write_contract(tmp_path / "fenced.yaml", goal)

    result = run(contract)

    assert result.returncode == 1
    assert "missing" in result.stderr


@pytest.mark.parametrize("heading", ["## Ruleset", "### Rules", "## Rules and notes"])
def test_partial_heading_does_not_satisfy_check(
    tmp_path: Path, heading: str
) -> None:
    goal = f"Objective.\n\n{heading}\nKeep the gates.\n"
    contract = write_contract(tmp_path / "partial.yaml", goal)

    result = run(contract)

    assert result.returncode == 1
    assert "missing" in result.stderr


def test_intermediate_rules_section_does_not_satisfy_the_closing_check(
    tmp_path: Path,
) -> None:
    goal = (
        "## Rules\nFeature domain rules.\n\n"
        "## Acceptance Criteria\n- Implement X"
    )
    contract = write_contract(tmp_path / "intermediate-rules.yaml", goal)

    result = run(contract)

    assert result.returncode == 1, result.stderr
    assert "missing" in result.stderr
    assert "Acceptance Criteria" in result.stderr


def test_empty_closing_rules_section_after_a_filled_one_fails(
    tmp_path: Path,
) -> None:
    goal = (
        "## Rules\nFeature domain rules.\n\n"
        "## Acceptance Criteria\n- Implement X\n\n## Rules\n"
    )
    contract = write_contract(tmp_path / "empty-closing-rules.yaml", goal)

    result = run(contract)

    assert result.returncode == 1, result.stderr
    assert "has no content" in result.stderr


def test_rules_heading_inside_a_multiline_html_comment_is_not_visible(
    tmp_path: Path,
) -> None:
    goal = "Objective.\n<!--\n## Rules\nKeep every gate.\n-->"
    contract = write_contract(tmp_path / "commented-rules.yaml", goal)

    result = run(contract)

    assert result.returncode == 1, result.stderr
    assert "missing" in result.stderr


def test_rules_heading_after_a_same_line_comment_is_not_visible(
    tmp_path: Path,
) -> None:
    goal = "Objective.\n<!-- comment --> ## Rules\nKeep every gate."
    contract = write_contract(tmp_path / "same-line-comment.yaml", goal)

    result = run(contract)

    assert result.returncode == 1, result.stderr
    assert "missing" in result.stderr


def test_higher_level_heading_after_rules_fails(tmp_path: Path) -> None:
    goal = "Objective.\n## Rules\nKeep every gate.\n\n# Acceptance Criteria\n- X"
    contract = write_contract(tmp_path / "higher-level-after.yaml", goal)

    result = run(contract)

    assert result.returncode == 1, result.stderr
    assert "missing" in result.stderr
    assert "Acceptance Criteria" in result.stderr


def test_later_heading_of_another_level_does_not_replace_the_required_one(
    tmp_path: Path,
) -> None:
    goal = "Objective.\n### Rules\nKeep.\n\n## Next\n- X"
    contract = write_contract(tmp_path / "other-level-next.yaml", goal)

    result = run(contract, "--required-heading", "### Rules")

    assert result.returncode == 1, result.stderr
    assert "missing" in result.stderr
    assert "## Next" in result.stderr


def test_inline_code_comment_marker_does_not_hide_rules(tmp_path: Path) -> None:
    goal = "Objective uses `<!--` in text.\n## Rules\nKeep every gate."
    contract = write_contract(tmp_path / "inline-comment.yaml", goal)

    result = run(contract)

    assert result.returncode == 0, result.stderr


def test_unclosed_comment_outside_code_still_hides_rules(tmp_path: Path) -> None:
    goal = "Objective.\n<!--\n## Rules\nKeep every gate.\n"
    contract = write_contract(tmp_path / "unclosed-comment.yaml", goal)

    result = run(contract)

    assert result.returncode == 1, result.stderr
    assert "missing" in result.stderr


def test_rules_fence_content_with_a_heading_line_passes(tmp_path: Path) -> None:
    goal = "Objective.\n## Rules\n```markdown\n## Not a heading\n```"
    contract = write_contract(tmp_path / "fence-heading-content.yaml", goal)

    result = run(contract)

    assert result.returncode == 0, result.stderr


def test_expected_block_rejects_a_trailing_space_difference(tmp_path: Path) -> None:
    block = "## Rules\nKeep every gate. \n"
    block_path = tmp_path / "block.md"
    block_path.write_text(block, encoding="utf-8")
    contract = write_contract(
        tmp_path / "trailing-space.yaml",
        "Objective.\n\n## Rules\nKeep every gate.",
    )

    result = run(contract, "--expected-block", block_path)

    assert result.returncode == 1
    assert "does not appear verbatim" in result.stderr


def test_empty_fence_is_not_rules_content(tmp_path: Path) -> None:
    goal = "Objective.\n## Rules\n```\n```"
    contract = write_contract(tmp_path / "empty-fence.yaml", goal)

    result = run(contract)

    assert result.returncode == 1, result.stderr
    assert "has no content" in result.stderr


def test_rules_content_inside_a_fence_counts(tmp_path: Path) -> None:
    goal = "Objective.\n## Rules\n```\nKeep every gate.\n```"
    contract = write_contract(tmp_path / "fenced-content.yaml", goal)

    result = run(contract)

    assert result.returncode == 0, result.stderr


def test_truncated_expected_block_fails(tmp_path: Path) -> None:
    block = "## Prohibitions\n" + "\n".join(f"- rule {index}" for index in range(20))
    block_path = tmp_path / "block.md"
    block_path.write_text(block, encoding="utf-8")
    contract = write_contract(
        tmp_path / "truncated.yaml", block[:-1] + "\n" + goal_with_rules(500)
    )

    result = run(contract, "--expected-block", block_path)

    assert result.returncode == 1
    assert str(block_path) in result.stderr
    assert "does not appear verbatim" in result.stderr


def test_constraint_over_1200_missing_from_contract_fails(tmp_path: Path) -> None:
    block = "## Constraints\n" + "x" * (1201 - len("## Constraints\n"))
    assert len(block) == 1201
    block_path = tmp_path / "constraints.md"
    block_path.write_text(block, encoding="utf-8")
    contract = write_contract(tmp_path / "missing-block.yaml", goal_with_rules(100))

    result = run(contract, "--expected-block", block_path)

    assert result.returncode == 1
    assert "does not appear verbatim" in result.stderr


def test_constraint_over_1200_truncated_fails(tmp_path: Path) -> None:
    block = "## Constraints\n" + "x" * (1201 - len("## Constraints\n"))
    block_path = tmp_path / "constraints.md"
    block_path.write_text(block, encoding="utf-8")
    contract = write_contract(
        tmp_path / "truncated-block.yaml", block[:-1] + "\n" + goal_with_rules(100)
    )

    result = run(contract, "--expected-block", block_path)

    assert result.returncode == 1
    assert "does not appear verbatim" in result.stderr


def test_constraint_over_1200_present_in_full_passes(tmp_path: Path) -> None:
    block = "## Constraints\n" + "x" * (1201 - len("## Constraints\n"))
    block_path = tmp_path / "constraints.md"
    block_path.write_text(block, encoding="utf-8")
    contract = write_contract(
        tmp_path / "full-block.yaml", block + "\n" + goal_with_rules(100)
    )

    result = run(contract, "--expected-block", block_path)

    assert result.returncode == 0, result.stderr


def test_crlf_contract_and_expected_block_pass(tmp_path: Path) -> None:
    block = "## Prohibitions\r\n- no remote push"
    block_path = tmp_path / "block.md"
    block_path.write_bytes(block.encode("utf-8"))
    goal = "## Prohibitions\n- no remote push\n\n" + goal_with_rules(300)
    contract = tmp_path / "crlf.yaml"
    contract.write_bytes(literal(goal).replace("\n", "\r\n").encode("utf-8"))

    result = run(contract, "--expected-block", block_path)

    assert result.returncode == 0, result.stderr


def test_expected_block_with_a_trailing_newline_matches_a_goal_without_one(
    tmp_path: Path,
) -> None:
    block = "## Rules\nKeep every gate.\n"
    block_path = tmp_path / "block.md"
    block_path.write_text(block, encoding="utf-8")
    contract = write_contract(
        tmp_path / "trailing-newline.yaml",
        "Objective.\n\n## Rules\nKeep every gate.",
    )

    result = run(contract, "--expected-block", block_path)

    assert result.returncode == 0, result.stderr


def test_expected_block_with_reordered_lines_fails(tmp_path: Path) -> None:
    block = "## Rules\nFirst line.\nSecond line.\n"
    block_path = tmp_path / "block.md"
    block_path.write_text(block, encoding="utf-8")
    contract = write_contract(
        tmp_path / "reordered.yaml",
        "Objective.\n\n## Rules\nSecond line.\nFirst line.",
    )

    result = run(contract, "--expected-block", block_path)

    assert result.returncode == 1
    assert "does not appear verbatim" in result.stderr


def test_expected_block_with_a_missing_middle_line_fails(tmp_path: Path) -> None:
    block = "## Rules\nFirst line.\nSecond line.\nThird line.\n"
    block_path = tmp_path / "block.md"
    block_path.write_text(block, encoding="utf-8")
    contract = write_contract(
        tmp_path / "missing-middle.yaml",
        "Objective.\n\n## Rules\nFirst line.\nThird line.",
    )

    result = run(contract, "--expected-block", block_path)

    assert result.returncode == 1
    assert "does not appear verbatim" in result.stderr


def test_stop_pattern_check_is_opt_in(tmp_path: Path) -> None:
    goal = goal_with_rules(200) + "\nRun git push when done.\n"
    contract = write_contract(tmp_path / "stop.yaml", goal)

    assert run(contract).returncode == 0
    result = run(contract, "--check-stop-pattern")
    assert result.returncode == 1
    assert "stop-pattern trigger phrase" in result.stderr
    assert "git push" in result.stderr


def test_duplicate_goal_key_fails_closed(tmp_path: Path) -> None:
    contract = tmp_path / "duplicate.yaml"
    contract.write_text(
        "goal: |-\n  short\n"
        "goal: |-\n  ## Rules\n  Keep the gates.\n",
        encoding="utf-8",
    )

    result = run(contract)

    assert result.returncode == 2
    assert "duplicate key" in result.stderr


def test_multi_document_yaml_fails_closed(tmp_path: Path) -> None:
    contract = tmp_path / "multi.yaml"
    contract.write_text(
        literal(goal_with_rules(100)) + "---\n" + literal(goal_with_rules(100)),
        encoding="utf-8",
    )

    result = run(contract)

    assert result.returncode == 2
    assert "one YAML document" in result.stderr


@pytest.mark.parametrize(
    "text",
    [
        "goal: null\n",
        "goal: 42\n",
        "goal:\n",
        "goal: ''\n",
        "goal: '   '\n",
        "goal: |\n   \n",
        "goal: [a, b]\n",
        "other: 1\n",
    ],
)
def test_non_string_or_empty_goal_fails_closed(tmp_path: Path, text: str) -> None:
    contract = tmp_path / "bad-goal.yaml"
    contract.write_text(text, encoding="utf-8")

    result = run(contract)

    assert result.returncode == 2, result.stderr


def test_missing_file_fails_closed(tmp_path: Path) -> None:
    result = run(tmp_path / "absent.yaml")

    assert result.returncode == 2
    assert "cannot read" in result.stderr


def test_directory_fails_closed(tmp_path: Path) -> None:
    result = run(tmp_path)

    assert result.returncode == 2
    assert "cannot read" in result.stderr


def test_broken_symlink_fails_closed(tmp_path: Path) -> None:
    link = tmp_path / "broken.yaml"
    link.symlink_to(tmp_path / "gone.yaml")

    result = run(link)

    assert result.returncode == 2
    assert "cannot read" in result.stderr


def test_invalid_utf8_fails_closed(tmp_path: Path) -> None:
    contract = tmp_path / "invalid.yaml"
    contract.write_bytes(b"goal: |-\n  \xff\n")

    result = run(contract)

    assert result.returncode == 2
    assert "not valid UTF-8" in result.stderr


def test_unknown_flag_fails_closed(tmp_path: Path) -> None:
    contract = write_contract(tmp_path / "issue.yaml", goal_with_rules(100))

    result = run(contract, "--no-such-flag")

    assert result.returncode == 2


def test_non_positive_limits_fail_closed(tmp_path: Path) -> None:
    contract = write_contract(tmp_path / "issue.yaml", goal_with_rules(100))

    assert run(contract, "--max-chars", "0").returncode == 2
    assert run("--preflight", contract, "--max-constraint-chars", "0").returncode == 2


def test_constraint_file_requires_preflight(tmp_path: Path) -> None:
    contract = write_contract(tmp_path / "issue.yaml", goal_with_rules(100))
    block = tmp_path / "block.md"
    block.write_text("constraint", encoding="utf-8")

    result = run(contract, "--constraint-file", block)

    assert result.returncode == 2
    assert "only valid with --preflight" in result.stderr


def test_expected_block_requires_contract_mode(tmp_path: Path) -> None:
    source = tmp_path / "goal.md"
    source.write_text(goal_with_rules(100), encoding="utf-8")
    block = tmp_path / "block.md"
    block.write_text("constraint", encoding="utf-8")

    result = run("--preflight", source, "--expected-block", block)

    assert result.returncode == 2
    assert "only valid without --preflight" in result.stderr


def test_preflight_accepts_goal_at_serialized_bound(tmp_path: Path) -> None:
    # 7,999 characters plus a trailing newline stay 8,000 under `goal: |`.
    source = tmp_path / "goal.md"
    source.write_text(goal_with_rules(7999) + "\n", encoding="utf-8")

    result = run("--preflight", source)

    assert result.returncode == 0, result.stderr


def test_preflight_refuses_oversized_input_before_dispatch(tmp_path: Path) -> None:
    # 8,000 characters with no trailing newline become 8,001 through `goal: |`.
    source = tmp_path / "goal.md"
    source.write_text(goal_with_rules(8000), encoding="utf-8")

    result = run("--preflight", source)

    assert result.returncode == 1
    assert "projected goal parses to 8001 > 8000" in result.stderr


def test_preflight_checks_the_raw_length_before_serialization(
    tmp_path: Path,
) -> None:
    # `goal: |` would clip the two trailing newlines to one and hide the
    # overrun, but the runner slices the goal before serialization.
    text = "## Rules\n" + "x" * 7990 + "\n\n"
    assert len(text) == 8001
    source = tmp_path / "goal.md"
    source.write_text(text, encoding="utf-8")

    result = run("--preflight", source)

    assert result.returncode == 1, result.stderr
    assert "before YAML serialization" in result.stderr
    assert "8001 > 8000" in result.stderr


def test_preflight_raw_length_message_is_not_a_parse_result(
    tmp_path: Path,
) -> None:
    text = "## Rules\n" + "x" * 7990 + "\n\n"
    source = tmp_path / "goal.md"
    source.write_text(text, encoding="utf-8")

    result = run("--preflight", source)

    assert result.returncode == 1, result.stderr
    assert "before YAML serialization is 8001 > 8000" in result.stderr
    assert "before YAML serialization parses to" not in result.stderr


def test_preflight_does_not_double_count_a_block_with_a_trailing_newline(
    tmp_path: Path,
) -> None:
    block = "## Rules\n" + "x" * 100 + "\n"
    block_path = tmp_path / "block.md"
    block_path.write_text(block, encoding="utf-8")
    source_text = block.rstrip("\n") + "y" * (7997 - len(block.rstrip("\n")))
    assert len(source_text) == 7997
    source = tmp_path / "goal.md"
    source.write_text(source_text, encoding="utf-8")

    result = run("--preflight", source, "--constraint-file", block_path)

    assert result.returncode == 0, result.stderr


def test_preflight_refuses_missing_rules_section(tmp_path: Path) -> None:
    source = tmp_path / "goal.md"
    source.write_text("Objective only, no closing rules.", encoding="utf-8")

    result = run("--preflight", source)

    assert result.returncode == 1
    assert "missing" in result.stderr


def test_preflight_flags_constraint_over_1200_chars(tmp_path: Path) -> None:
    source = tmp_path / "goal.md"
    source.write_text(goal_with_rules(100), encoding="utf-8")
    block = tmp_path / "block.md"
    block.write_text("x" * 1201, encoding="utf-8")

    result = run("--preflight", source, "--constraint-file", block)

    assert result.returncode == 1
    assert "1201 > 1200 characters" in result.stderr
    assert "drops a block above this bound" in result.stderr


def test_preflight_flags_multibyte_utf16_constraint_over_1200(
    tmp_path: Path,
) -> None:
    source = tmp_path / "goal.md"
    source.write_text(goal_with_rules(100), encoding="utf-8")
    block = tmp_path / "block.md"
    block.write_text("\U0001F6A8" * 601, encoding="utf-8")

    result = run("--preflight", source, "--constraint-file", block)

    assert result.returncode == 1
    assert "1202 > 1200 characters" in result.stderr
    assert "unicode scalars 601" in result.stderr
    assert "utf-16 code units 1202" in result.stderr


def test_preflight_accepts_constraint_at_1200_utf16_units(tmp_path: Path) -> None:
    source = tmp_path / "goal.md"
    source.write_text(goal_with_rules(100), encoding="utf-8")
    block = tmp_path / "block.md"
    block.write_text("\U0001F6A8" * 600, encoding="utf-8")

    result = run("--preflight", source, "--constraint-file", block)

    assert result.returncode == 0, result.stderr


@pytest.mark.parametrize("filler, expected", [(7936, 0), (7937, 1)])
def test_folded_scalar_strip_chomping_boundary(
    tmp_path: Path, filler: int, expected: int
) -> None:
    contract = folded_contract(tmp_path / f"folded-{filler}.yaml", "A" * filler)

    result = run(contract)

    assert result.returncode == expected, result.stderr
    if expected:
        assert "8001 > 8000" in result.stderr


def test_folded_scalar_clip_newline_fails(tmp_path: Path) -> None:
    contract = folded_contract(tmp_path / "folded-clip.yaml", "A" * 7936, style=">")

    result = run(contract)

    assert result.returncode == 1
    assert "8001 > 8000" in result.stderr


def test_folded_scalar_keep_extra_newlines_fail(tmp_path: Path) -> None:
    contract = folded_contract(
        tmp_path / "folded-keep.yaml", "A" * 7936, style=">+", extra_newlines=2
    )

    result = run(contract)

    assert result.returncode == 1
    assert "> 8000" in result.stderr


@pytest.mark.parametrize("extra, expected", [(0, 0), (1, 1)])
def test_nfd_combining_marks_are_counted_without_normalization(
    tmp_path: Path, extra: int, expected: int
) -> None:
    goal = "e\u0301" * 3968 + "x" * extra + RULES
    contract = write_contract(tmp_path / f"nfd-{extra}.yaml", goal)

    result = run(contract)

    assert result.returncode == expected, result.stderr
    if expected:
        assert "8001 > 8000" in result.stderr


@pytest.mark.skipif(not hasattr(os, "mkfifo"), reason="requires POSIX FIFOs")
def test_fifo_input_fails_closed(tmp_path: Path) -> None:
    fifo = tmp_path / "fifo.yaml"
    os.mkfifo(fifo)

    result = run(fifo, timeout=10)

    assert result.returncode == 2
    assert "not a regular file" in result.stderr


@pytest.mark.skipif(not hasattr(os, "mkfifo"), reason="requires POSIX FIFOs")
def test_fifo_expected_block_fails_closed(tmp_path: Path) -> None:
    contract = write_contract(tmp_path / "issue.yaml", goal_with_rules(100))
    fifo = tmp_path / "fifo.md"
    os.mkfifo(fifo)

    result = run(contract, "--expected-block", fifo, timeout=10)

    assert result.returncode == 2
    assert "not a regular file" in result.stderr


def test_oversized_input_fails_before_reading(tmp_path: Path) -> None:
    path = tmp_path / "huge.yaml"
    with path.open("wb") as handle:
        handle.seek(2 * 1024 * 1024)
        handle.write(b"x")

    result = run(path)

    assert result.returncode == 2
    assert "byte limit" in result.stderr
