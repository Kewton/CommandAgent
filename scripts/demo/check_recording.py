#!/usr/bin/env python3
"""Check demo recordings for personal paths, user/host names and key shapes.

Reads a raw CLI cast capture (decoded and stripped of terminal codes), saved
GUI page texts, and metadata JSON files. Prints where (file label and line) and
which kind of finding, never the matched value. Exit codes: 0 no finding,
1 at least one finding, 2 nothing readable or an unreadable input.

The checker cannot read pictures (PNG frames or GIF): a person must look at
every GUI frame.
"""

from __future__ import annotations

import argparse
import base64
import bisect
import getpass
import json
import os
import re
import socket
import sys
from pathlib import Path

ANSI_TEXT = re.compile(
    r"\x1b\[[0-9;?]*[ -/]*[@-~]"
    r"|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)"
    r"|\x1b[()][A-Z0-9]"
    r"|\x1b[=>]"
    r"|\x1b[@-_]"
)
CONTROL_TEXT = re.compile(r"[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]")

NOTES = (
    "NOTES",
    "- This checker cannot read pictures (PNG frames or GIF)."
    " A person must look at every GUI frame.",
)

# (kind, regular expression). Each kind is reported without the matched text.
KEY_SHAPES: list[tuple[str, str]] = [
    ("key-shape:sk-prefix", r"\bsk-(?:proj-|ant-|svcacct-)?[A-Za-z0-9_-]{16,}\b"),
    ("key-shape:github-token", r"\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,})\b"),
    ("key-shape:aws-access-key", r"\bAKIA[0-9A-Z]{16}\b"),
    ("key-shape:google-api-key", r"\bAIza[0-9A-Za-z_-]{20,}\b"),
    ("key-shape:slack-token", r"\bxox[baprs]-[A-Za-z0-9-]{10,}\b"),
    ("key-shape:npm-token", r"\bnpm_[A-Za-z0-9]{20,}\b"),
    ("key-shape:gitlab-token", r"\bglpat-[A-Za-z0-9_-]{16,}\b"),
    ("key-shape:huggingface-token", r"\bhf_[A-Za-z0-9]{20,}\b"),
    ("key-shape:stripe-key", r"\b(?:rk|pk)_(?:live|test)_[A-Za-z0-9]{16,}\b"),
    (
        "key-shape:jwt",
        r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b",
    ),
    (
        "key-shape:bearer-token",
        r"\bBearer\s+[A-Za-z0-9._~+/=-]{12,}",
    ),
    (
        "key-shape:authorization-header",
        r"\bAuthorization\s*[:=]\s*(?:Bearer|Basic|Token)\s+\S{8,}",
    ),
    ("key-shape:private-key-block", r"-----BEGIN [A-Z ]*PRIVATE KEY-----"),
    (
        "key-shape:url-userinfo",
        r"\b[a-z][a-z0-9+.-]*://[^/\s:@]+:[^/\s@]+@",
    ),
    (
        "key-shape:credential-assignment",
        r"\b[A-Z][A-Z0-9_]*(?:KEY|TOKEN|SECRET|PASSWORD|PASSWD)\s*"
        r"[=:]\s*[\"']?[A-Za-z0-9._~+/=-]{8,}",
    ),
]

HOME_PATTERNS: list[tuple[str, str]] = [
    ("home-directory", r"/Users/[A-Za-z0-9._-]+"),
    ("home-directory", r"/home/[A-Za-z0-9._-]+"),
    ("home-directory", r"/(?:private/)?root/"),
    ("home-directory", r"[A-Za-z]:\\Users\\[A-Za-z0-9._ -]+"),
]


class CheckError(Exception):
    pass


class Finding:
    def __init__(self, order: int, label: str, line: int, kind: str) -> None:
        self.order = order
        self.label = label
        self.line = line
        self.kind = kind


class TextSource:
    """One text to scan, with line mapping for original and wrapped views."""

    def __init__(self, order: int, label: str, text: str) -> None:
        self.order = order
        self.label = label
        normalized = text.replace("\r\n", "\n").replace("\r", "\n")
        self.text = normalized
        self.lines = normalized.split("\n")
        self.line_starts = [0]
        for line in self.lines:
            self.line_starts.append(self.line_starts[-1] + len(line) + 1)
        self.views: list[tuple[str, list[int] | None, list[int] | None]] = [
            (normalized, None, None)
        ]
        nonempty = [
            (number, line.strip())
            for number, line in enumerate(self.lines, start=1)
            if line.strip()
        ]
        for separator in ("", " "):
            for index in range(len(nonempty)):
                parts = [" "]
                starts = []
                numbers = []
                offset = 1
                for position, (line_number, line_text) in enumerate(
                    nonempty[index : index + 3]
                ):
                    if position > 0:
                        parts.append(separator)
                        offset += len(separator)
                    starts.append(offset)
                    numbers.append(line_number)
                    parts.append(line_text)
                    offset += len(line_text)
                self.views.append(("".join(parts), starts, numbers))

    def line_at(self, view_index: int, position: int) -> int:
        view = self.views[view_index]
        starts = view[1]
        if starts is None:
            return bisect.bisect_right(self.line_starts, position)
        numbers = view[2]
        index = bisect.bisect_right(starts, position) - 1
        if index < 0 or numbers is None:
            return numbers[0] if numbers else 1
        return numbers[index]


def strip_terminal_codes(text: str) -> str:
    cleaned = ANSI_TEXT.sub("", text)
    cleaned = CONTROL_TEXT.sub("", cleaned)
    return cleaned.replace("\r\n", "\n").replace("\r", "\n")


def decode_capture(path: Path) -> str:
    raw_text = path.read_text(encoding="utf-8", errors="replace")
    try:
        document = json.loads(raw_text)
    except ValueError:
        return strip_terminal_codes(raw_text)
    if not isinstance(document, dict) or not isinstance(document.get("events"), list):
        return strip_terminal_codes(raw_text)
    payload = bytearray()
    for event in document["events"]:
        if not isinstance(event, list) or len(event) < 2:
            continue
        encoded = event[1]
        if not isinstance(encoded, str):
            continue
        try:
            payload.extend(base64.b64decode(encoded, validate=False))
        except (ValueError, TypeError):
            continue
    return strip_terminal_codes(payload.decode("utf-8", errors="replace"))


def environment_patterns() -> list[tuple[str, str]]:
    patterns: list[tuple[str, str]] = []
    home = os.path.expanduser("~")
    if home and home not in ("/", "~"):
        patterns.append(("home-directory", re.escape(home)))
    patterns.extend(HOME_PATTERNS)
    user = None
    try:
        user = getpass.getuser()
    except Exception:
        user = None
    if user and len(user) >= 2:
        patterns.append(
            (
                "user-name",
                r"(?<![A-Za-z0-9])" + re.escape(user) + r"(?![A-Za-z0-9])",
            )
        )
    hostnames: list[str] = []
    try:
        hostname = socket.gethostname().strip()
    except OSError:
        hostname = ""
    if hostname:
        hostnames.append(hostname)
        short = hostname.split(".", 1)[0]
        if short and short != hostname and len(short) >= 3:
            hostnames.append(short)
    for name in hostnames:
        if len(name) >= 3:
            patterns.append(
                (
                    "host-name",
                    r"(?<![A-Za-z0-9])" + re.escape(name) + r"(?![A-Za-z0-9])",
                )
            )
    return patterns


def scan_source(
    source: TextSource, patterns: list[tuple[str, re.Pattern[str]]]
) -> list[Finding]:
    findings: list[Finding] = []
    for view_index, (view_text, _, _) in enumerate(source.views):
        for kind, compiled in patterns:
            for match in compiled.finditer(view_text):
                line = source.line_at(view_index, match.start())
                findings.append(Finding(source.order, source.label, line, kind))
    deduped: dict[tuple[str, str, int], Finding] = {}
    for finding in findings:
        deduped.setdefault((source.label, finding.kind, finding.line), finding)
    return list(deduped.values())


def compiled_patterns() -> list[tuple[str, re.Pattern[str]]]:
    compiled: list[tuple[str, re.Pattern[str]]] = []
    for kind, pattern in environment_patterns():
        compiled.append((kind, re.compile(pattern, re.IGNORECASE)))
    for kind, pattern in KEY_SHAPES:
        compiled.append((kind, re.compile(pattern)))
    return compiled


def safe_basename(path: Path) -> str:
    return path.name or "input"


def collect_sources(args: argparse.Namespace) -> tuple[list[TextSource], int]:
    sources: list[TextSource] = []
    order = 0
    readable_chars = 0

    def add(label: str, text: str) -> None:
        nonlocal order, readable_chars
        source = TextSource(order, label, text)
        order += 1
        sources.append(source)
        readable_chars += len(text.strip())

    for raw in args.capture or []:
        path = Path(raw)
        if not path.is_file():
            raise CheckError(f"cannot read capture input {safe_basename(path)}")
        text = decode_capture(path)
        add(f"capture:{safe_basename(path)}", text)

    for raw in args.gui_texts or []:
        path = Path(raw)
        if path.is_dir():
            for child in sorted(path.rglob("*.txt")):
                if not child.is_file():
                    continue
                relative = child.relative_to(path).as_posix()
                add(f"gui:{relative}", child.read_text(encoding="utf-8", errors="replace"))
        elif path.is_file():
            add(f"gui:{safe_basename(path)}", path.read_text(encoding="utf-8", errors="replace"))
        else:
            raise CheckError(f"cannot read gui text input {safe_basename(path)}")

    for raw in args.metadata or []:
        path = Path(raw)
        if not path.is_file():
            raise CheckError(f"cannot read metadata input {safe_basename(path)}")
        add(
            f"metadata:{safe_basename(path)}",
            path.read_text(encoding="utf-8", errors="replace"),
        )
    return sources, readable_chars


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--capture", action="append", default=[])
    parser.add_argument("--gui-texts", action="append", default=[])
    parser.add_argument("--metadata", action="append", default=[])
    return parser.parse_args()


def run() -> int:
    args = parse_args()
    try:
        sources, readable_chars = collect_sources(args)
    except CheckError as error:
        print(f"ERROR: {error}", file=sys.stderr)
        for line in NOTES:
            print(line)
        return 2
    if readable_chars == 0:
        print("NOTHING TO READ: no readable content in the given inputs")
        for line in NOTES:
            print(line)
        return 2
    patterns = compiled_patterns()
    findings: list[Finding] = []
    for source in sources:
        findings.extend(scan_source(source, patterns))
    findings.sort(key=lambda item: (item.order, item.line, item.kind))
    for finding in findings:
        print(f"FINDING {finding.kind} at {finding.label}:{finding.line}")
    for line in NOTES:
        print(line)
    if findings:
        print(f"RESULT: {len(findings)} finding(s)")
        return 1
    print("RESULT: no findings")
    return 0


def main() -> int:
    try:
        return run()
    except SystemExit:
        raise
    except Exception as error:  # Keep values out of error messages and tracebacks.
        print(f"ERROR: {type(error).__name__}", file=sys.stderr)
        for line in NOTES:
            print(line)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
