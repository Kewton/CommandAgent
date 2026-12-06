#!/usr/bin/env python3
"""Read-only pre-dispatch checker for CommandMate task contracts (Issue #1295).

The installed ``cmate-orchestrate`` dispatch runner (v0.42.0) truncates a task
contract's ``goal`` at 8,000 characters from the end. The truncation can remove
the closing ``## Rules`` section, and the literal block it writes (``goal: |``)
keeps one trailing newline, so a goal sliced to exactly 8,000 characters can
parse back as 8,001. A constraint appendix longer than 1,200 characters is
dropped from the transcription without failing the dispatch.

This script checks a generated contract (default mode) and the inputs before a
dispatch (``--preflight``). It never writes a file, never invokes another CLI
and never uses the network.

Exit codes:

* ``0`` -- every check passed.
* ``1`` -- a contract or preflight violation; the diagnostic names it.
* ``2`` -- usage, I/O, encoding or YAML parse error (nothing could be checked).

Examples::

    python3 scripts/check_dispatch_contract.py .commandmate/tasks/issue-1295.yaml
    python3 scripts/check_dispatch_contract.py contract.yaml \
        --expected-block rules.md --expected-block constraints.md
    python3 scripts/check_dispatch_contract.py --preflight issue-goal.md \
        --constraint-file constraints.md
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path
from typing import Any

import yaml

EXIT_OK = 0
EXIT_VIOLATION = 1
EXIT_INPUT_ERROR = 2

DEFAULT_MAX_CHARS = 8000
DEFAULT_MAX_CONSTRAINT_CHARS = 1200
DEFAULT_REQUIRED_HEADING = "## Rules"
# The harness stop pattern (docs/dev/parallel-dev-harness.md, section 4). A
# literal match in ``goal`` disarms auto-yes when the worker's screen shows it.
DEFAULT_STOP_PATTERN = (
    r"git push|gh pr (create|merge)|cargo publish|git reset --hard|"
    r"git clean -[a-z]*f|rm -rf|commandmate (start|stop|init|auto-yes)|"
    r"source \./\.env"
)

_HEADING = re.compile(r"^ {0,3}(#{1,6})(?:[ \t]+(.*?))?[ \t]*$")
_OPEN_FENCE = re.compile(r"^ {0,3}(`{3,}|~{3,})(.*)$")
_CLOSE_FENCE = re.compile(r"^ {0,3}(`{3,}|~{3,})[ \t]*$")
_TRAILING_HASHES = re.compile(r"(?:^|[ \t]+)#+$")


class InputError(Exception):
    """The input cannot be checked (usage, I/O, encoding or YAML parse)."""


class _StrictSafeLoader(yaml.SafeLoader):
    """A ``SafeLoader`` that rejects duplicate mapping keys."""

    def construct_mapping(self, node: Any, deep: bool = False) -> dict:
        if isinstance(node, yaml.MappingNode):
            seen: set[Any] = set()
            for key_node, _ in node.value:
                key = self.construct_object(key_node, deep=deep)
                try:
                    duplicate = key in seen
                except TypeError as error:
                    raise yaml.constructor.ConstructorError(
                        "while constructing a mapping",
                        node.start_mark,
                        "found an unhashable key",
                        key_node.start_mark,
                    ) from error
                if duplicate:
                    raise yaml.constructor.ConstructorError(
                        "while constructing a mapping",
                        node.start_mark,
                        f"found duplicate key {key!r}",
                        key_node.start_mark,
                    )
                seen.add(key)
            self.flatten_mapping(node)
        return super().construct_mapping(node, deep=deep)


def _read_text(path: Path) -> str:
    try:
        data = path.read_bytes()
    except OSError as error:
        raise InputError(f"cannot read {path}: {error}") from error
    try:
        return data.decode("utf-8")
    except UnicodeDecodeError as error:
        raise InputError(f"{path} is not valid UTF-8: {error}") from error


def _normalize_newlines(text: str) -> str:
    return text.replace("\r\n", "\n").replace("\r", "\n")


def _utf16_length(text: str) -> int:
    # JavaScript strings count a non-BMP character as two UTF-16 code units.
    return len(text.encode("utf-16-le")) // 2


def _check_length(text: str, limit: int, label: str) -> list[str]:
    scalars = len(text)
    utf16 = _utf16_length(text)
    if scalars <= limit and utf16 <= limit:
        return []
    utf8 = len(text.encode("utf-8"))
    return [
        f"{label} parses to {max(scalars, utf16)} > {limit} characters "
        f"(unicode scalars {scalars}, utf-16 code units {utf16}, utf-8 bytes {utf8})"
    ]


def _parse_heading(line: str) -> tuple[int, str] | None:
    match = _HEADING.match(line)
    if match is None:
        return None
    text = _TRAILING_HASHES.sub("", (match.group(2) or "").strip()).strip()
    return len(match.group(1)), text


def _target_heading(spec: str) -> tuple[int, str]:
    heading = _parse_heading(spec)
    if heading is None or not heading[1]:
        raise InputError(f"--required-heading is not an ATX heading: {spec!r}")
    return heading


def _code_flags(lines: list[str]) -> list[bool]:
    """Mark every line that belongs to a fenced code block, delimiters included."""
    flags: list[bool] = []
    fence: str | None = None
    for line in lines:
        if fence is None:
            match = _OPEN_FENCE.match(line)
            if match is not None and not (
                match.group(1)[0] == "`" and "`" in match.group(2)
            ):
                fence = match.group(1)
                flags.append(True)
            else:
                flags.append(False)
        else:
            match = _CLOSE_FENCE.match(line)
            if (
                match is not None
                and match.group(1)[0] == fence[0]
                and len(match.group(1)) >= len(fence)
            ):
                fence = None
            flags.append(True)
    return flags


def _section_contents(text: str, level: int, title: str) -> list[list[str]]:
    lines = _normalize_newlines(text).split("\n")
    code = _code_flags(lines)
    sections: list[list[str]] = []
    for index, line in enumerate(lines):
        if code[index]:
            continue
        if _parse_heading(line) != (level, title):
            continue
        end = index + 1
        while end < len(lines):
            if not code[end]:
                heading = _parse_heading(lines[end])
                if heading is not None and heading[0] <= level:
                    break
            end += 1
        sections.append(lines[index + 1 : end])
    return sections


def _has_content(lines: list[str]) -> bool:
    code = _code_flags(lines)
    in_comment = False
    for line, is_code in zip(lines, code):
        if is_code:
            if line.strip():
                return True
            continue
        if _parse_heading(line) is not None:
            # A subheading on its own is structure, not section content.
            continue
        remainder = line
        visible: list[str] = []
        while remainder:
            if in_comment:
                end = remainder.find("-->")
                if end == -1:
                    remainder = ""
                else:
                    in_comment = False
                    remainder = remainder[end + 3 :]
            else:
                start = remainder.find("<!--")
                if start == -1:
                    visible.append(remainder)
                    remainder = ""
                else:
                    visible.append(remainder[:start])
                    in_comment = True
                    remainder = remainder[start + 4 :]
        if "".join(visible).strip():
            return True
    return False


def _check_required_heading(text: str, spec: str) -> list[str]:
    level, title = _target_heading(spec)
    label = f"{'#' * level} {title}"
    sections = _section_contents(text, level, title)
    if not sections:
        return [
            f"required closing section {label!r} is missing "
            "outside fenced code blocks"
        ]
    if not any(_has_content(section) for section in sections):
        return [f"required closing section {label!r} has no content"]
    return []


def _check_stop_pattern(text: str, pattern: str) -> list[str]:
    try:
        compiled = re.compile(pattern)
    except re.error as error:
        raise InputError(
            f"--stop-pattern is not a valid regular expression: {error}"
        ) from error
    match = compiled.search(text)
    if match is None:
        return []
    return [f"goal leaks a stop-pattern trigger phrase: {match.group(0)!r}"]


def _check_expected_blocks(goal: str, raw_paths: list[str]) -> list[str]:
    normalized_goal = _normalize_newlines(goal)
    violations: list[str] = []
    for raw_path in raw_paths:
        path = Path(raw_path)
        block = _normalize_newlines(_read_text(path))
        if not block.strip():
            raise InputError(f"expected block {path} is empty")
        if block not in normalized_goal:
            violations.append(
                f"expected block {path} does not appear verbatim in goal "
                f"(unicode scalars {len(block)}, "
                f"utf-16 code units {_utf16_length(block)})"
            )
    return violations


def _load_contract(text: str) -> str:
    try:
        documents = list(yaml.load_all(text, Loader=_StrictSafeLoader))
    except yaml.YAMLError as error:
        raise InputError(f"cannot parse the contract as YAML: {error}") from error
    if len(documents) != 1:
        raise InputError(
            f"contract must be one YAML document, found {len(documents)}"
        )
    document = documents[0]
    if not isinstance(document, dict):
        raise InputError("contract must be a YAML mapping")
    if "goal" not in document:
        raise InputError("contract has no 'goal' key")
    goal = document["goal"]
    if not isinstance(goal, str):
        raise InputError(
            f"contract 'goal' must be a string, found {type(goal).__name__}"
        )
    if not goal.strip():
        raise InputError("contract 'goal' is empty")
    return goal


def _serialized_goal(text: str) -> str:
    """Model ``goal: |`` clip chomping: exactly one trailing newline survives."""
    if text == "":
        return ""
    return text.rstrip("\n") + "\n"


def _run_contract(args: argparse.Namespace) -> list[str]:
    if args.constraint_file:
        raise InputError("--constraint-file is only valid with --preflight")
    goal = _load_contract(_read_text(Path(args.input)))
    violations = _check_length(goal, args.max_chars, "goal")
    violations.extend(_check_required_heading(goal, args.required_heading))
    violations.extend(_check_expected_blocks(goal, args.expected_block))
    if args.check_stop_pattern:
        violations.extend(_check_stop_pattern(goal, args.stop_pattern))
    return violations


def _run_preflight(args: argparse.Namespace) -> list[str]:
    if args.expected_block:
        raise InputError("--expected-block is only valid without --preflight")
    source = _normalize_newlines(_read_text(Path(args.input)))
    violations = _check_required_heading(source, args.required_heading)
    projected = source
    for raw_path in args.constraint_file:
        path = Path(raw_path)
        block = _normalize_newlines(_read_text(path))
        if not block.strip():
            raise InputError(f"constraint file {path} is empty")
        scalars = len(block)
        utf16 = _utf16_length(block)
        if scalars > args.max_constraint_chars or utf16 > args.max_constraint_chars:
            utf8 = len(block.encode("utf-8"))
            violations.append(
                f"constraint file {path} is {max(scalars, utf16)} > "
                f"{args.max_constraint_chars} characters "
                f"(unicode scalars {scalars}, utf-16 code units {utf16}, "
                f"utf-8 bytes {utf8}); the dispatch runner drops a block "
                "above this bound"
            )
        if block not in projected:
            separator = "" if projected.endswith("\n") else "\n"
            projected = projected + separator + block
    violations.extend(
        _check_length(_serialized_goal(projected), args.max_chars, "projected goal")
    )
    if args.check_stop_pattern:
        violations.extend(_check_stop_pattern(projected, args.stop_pattern))
    return violations


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="check_dispatch_contract.py",
        description=(
            "Read-only pre-dispatch checker for CommandMate task contracts. "
            "Default mode checks a generated contract YAML; --preflight checks "
            "the goal source and constraint appendices before dispatch."
        ),
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=(
            "Exit codes: 0 all checks passed; 1 contract or preflight "
            "violation; 2 usage, I/O, encoding or YAML parse error.\n"
            "The checker never writes a file and never calls another tool."
        ),
    )
    parser.add_argument(
        "input",
        metavar="INPUT",
        help="task contract YAML (default) or goal source (--preflight)",
    )
    parser.add_argument(
        "--preflight",
        action="store_true",
        help="check a goal source and constraint files before dispatch",
    )
    parser.add_argument(
        "--max-chars",
        type=int,
        default=DEFAULT_MAX_CHARS,
        metavar="N",
        help=f"maximum parsed goal length (default {DEFAULT_MAX_CHARS})",
    )
    parser.add_argument(
        "--max-constraint-chars",
        type=int,
        default=DEFAULT_MAX_CONSTRAINT_CHARS,
        metavar="N",
        help=(
            "maximum constraint-appendix length before the runner drops it "
            f"(default {DEFAULT_MAX_CONSTRAINT_CHARS})"
        ),
    )
    parser.add_argument(
        "--required-heading",
        default=DEFAULT_REQUIRED_HEADING,
        metavar="HEADING",
        help=(
            "closing section that must exist outside fenced code with content "
            f"(default {DEFAULT_REQUIRED_HEADING!r})"
        ),
    )
    parser.add_argument(
        "--expected-block",
        action="append",
        default=[],
        metavar="FILE",
        help=(
            "file whose text must appear verbatim in goal after line-ending "
            "normalization (repeatable; contract mode only)"
        ),
    )
    parser.add_argument(
        "--constraint-file",
        action="append",
        default=[],
        metavar="FILE",
        help="constraint appendix to measure (repeatable; --preflight only)",
    )
    parser.add_argument(
        "--check-stop-pattern",
        action="store_true",
        help="fail when goal leaks a literal stop-pattern phrase",
    )
    parser.add_argument(
        "--stop-pattern",
        default=DEFAULT_STOP_PATTERN,
        metavar="REGEX",
        help="regular expression used by --check-stop-pattern",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = _build_parser()
    args = parser.parse_args(argv)
    try:
        if args.max_chars <= 0:
            raise InputError("--max-chars must be greater than zero")
        if args.max_constraint_chars <= 0:
            raise InputError("--max-constraint-chars must be greater than zero")
        if args.preflight:
            violations = _run_preflight(args)
        else:
            violations = _run_contract(args)
    except InputError as error:
        print(f"error: {error}", file=sys.stderr)
        return EXIT_INPUT_ERROR
    if violations:
        for violation in violations:
            print(f"error: {violation}", file=sys.stderr)
        return EXIT_VIOLATION
    print("dispatch contract check passed")
    return EXIT_OK


if __name__ == "__main__":
    sys.exit(main())
