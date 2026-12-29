#!/usr/bin/env python3
"""Check demo recordings for personal paths, user/host names and key shapes.

Reads a raw CLI cast capture (decoded and stripped of terminal codes, including
titles and link targets before their OSC codes are removed), saved GUI page
texts, and metadata JSON files. Prints where (file label and line) and which
kind of finding, never the matched value. Exit codes: 0 no finding, 1 at least
one finding, 2 an unreadable/empty input, invalid JSON/events, or nothing to
read (2 wins over 1; findings are still printed).

The checker cannot read pictures (PNG frames or GIF): a person must look at
every GUI frame.
"""

from __future__ import annotations

import argparse
import base64
import binascii
import bisect
import getpass
import json
import os
import re
import socket
from pathlib import Path

OSC_SEQUENCE = re.compile(r"\x1b\]([^\x07\x1b]*)(?:\x07|\x1b\\)")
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


class PatternSpec:
    def __init__(
        self, kind: str, pattern: str, boundary: str = "word", flags: int = 0
    ) -> None:
        self.kind = kind
        self.regex = re.compile(pattern, flags)
        self.boundary = boundary


# Each kind is reported without the matched text.
KEY_SHAPES: list[PatternSpec] = [
    PatternSpec("key-shape:sk-prefix", r"sk-[A-Za-z0-9_:-]{12,}"),
    PatternSpec("key-shape:sk-live-test", r"sk_(?:live|test)_[A-Za-z0-9_-]{12,}"),
    PatternSpec("key-shape:gsk", r"gsk_[A-Za-z0-9_-]{12,}"),
    PatternSpec("key-shape:xai", r"xai-[A-Za-z0-9_-]{12,}"),
    PatternSpec("key-shape:nvapi", r"nvapi-[A-Za-z0-9_-]{12,}"),
    PatternSpec("key-shape:r8", r"r8_[A-Za-z0-9]{12,}"),
    PatternSpec(
        "key-shape:github-token",
        r"(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,})",
    ),
    PatternSpec("key-shape:aws-access-key", r"(?:AKIA|ASIA)[0-9A-Z]{16}"),
    PatternSpec("key-shape:google-api-key", r"AIza[0-9A-Za-z_-]{20,}"),
    PatternSpec("key-shape:slack-token", r"xox[baprs]-[A-Za-z0-9-]{10,}"),
    PatternSpec("key-shape:npm-token", r"npm_[A-Za-z0-9]{20,}"),
    PatternSpec("key-shape:gitlab-token", r"glpat-[A-Za-z0-9_-]{16,}"),
    PatternSpec("key-shape:huggingface-token", r"hf_[A-Za-z0-9]{20,}"),
    PatternSpec("key-shape:stripe-key", r"(?:rk|pk)_(?:live|test)_[A-Za-z0-9]{16,}"),
    PatternSpec(
        "key-shape:jwt",
        r"eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}",
    ),
    PatternSpec("key-shape:bearer-token", r"Bearer\s+[A-Za-z0-9._~+/=-]{12,}"),
    PatternSpec(
        "key-shape:authorization-header",
        r"Authorization\s*[:=]\s*(?:Bearer|Basic|Token)\s+\S{8,}",
    ),
    PatternSpec(
        "key-shape:x-api-key-header",
        r"x-api-key\s*[:=]\s*[\"']?[A-Za-z0-9._~+/=-]{8,}",
        flags=re.IGNORECASE,
    ),
    PatternSpec(
        "key-shape:private-key-block",
        r"-----BEGIN [A-Z ]*PRIVATE KEY-----",
        boundary="none",
    ),
    PatternSpec(
        "key-shape:url-userinfo",
        r"[a-z][a-z0-9+.-]{0,20}://[^/\s:@]+:[^/\s@]+@",
        flags=re.IGNORECASE,
    ),
    PatternSpec(
        "key-shape:credential-assignment",
        r"(?:[A-Z][A-Z0-9_]{0,60}(?:KEY|TOKEN|SECRET|PASSWORD|PASSWD)"
        r"|(?i:api[_-]?key|access[_-]?key|private[_-]?key|secret[_-]?key"
        r"|password|passwd|token|secret))"
        r"[\"']?\s*[:=]\s*[\"']?[A-Za-z0-9._~+/=-]{8,}",
        boundary="none",
    ),
]

HOME_PATTERNS: list[tuple[str, str]] = [
    ("home-directory", r"/Users/[A-Za-z0-9._-]+"),
    ("home-directory", r"/home/[A-Za-z0-9._-]+"),
    ("home-directory", r"/(?:private/)?root/"),
    ("home-directory", r"[A-Za-z]:\\Users\\[A-Za-z0-9._ -]+"),
]


class Finding:
    def __init__(self, order: int, label: str, line: int, kind: str) -> None:
        self.order = order
        self.label = label
        self.line = line
        self.kind = kind


class View:
    def __init__(
        self,
        kind: str,
        text: str,
        starts: list[int] | None = None,
        ends: list[int] | None = None,
        lines: list[int] | None = None,
    ) -> None:
        self.kind = kind
        self.text = text
        self.starts = starts
        self.ends = ends
        self.lines = lines


class TextSource:
    """One text to scan with line mapping for the original and wrapped views."""

    MAX_WRAP_CHARS = 4096

    def __init__(self, order: int, label: str, text: str, joins: bool = True) -> None:
        self.order = order
        self.label = label
        normalized = text.replace("\r\n", "\n").replace("\r", "\n")
        self.text = normalized
        self.lines = normalized.split("\n")
        self.line_starts = [0]
        for line in self.lines:
            self.line_starts.append(self.line_starts[-1] + len(line) + 1)
        self.views: list[View] = [View("original", normalized)]
        if not joins:
            return
        nonempty = [
            (number, line.strip())
            for number, line in enumerate(self.lines, start=1)
            if line.strip()
        ]
        if not nonempty:
            return
        for separator in ("", " "):
            parts: list[str] = []
            starts: list[int] = []
            ends: list[int] = []
            lines: list[int] = []
            offset = 0
            for number, line_text in nonempty:
                if parts:
                    parts.append(separator)
                    offset += len(separator)
                starts.append(offset)
                parts.append(line_text)
                offset += len(line_text)
                ends.append(offset)
                lines.append(number)
            self.views.append(View("joined", "".join(parts), starts, ends, lines))

    def segment_index(self, view: View, position: int) -> int:
        starts = view.starts or []
        return bisect.bisect_right(starts, position) - 1

    def line_at(self, view: View, position: int) -> int:
        if view.kind == "original":
            return bisect.bisect_right(self.line_starts, position)
        index = self.segment_index(view, position)
        lines = view.lines or []
        if index < 0 or index >= len(lines):
            return lines[0] if lines else 1
        return lines[index]

    def boundary_context(self, view: View, start: int, end: int) -> tuple[str | None, str | None]:
        if view.kind == "original":
            before = view.text[start - 1] if start > 0 else None
            after = view.text[end] if end < len(view.text) else None
            return before, after
        starts = view.starts or []
        ends = view.ends or []
        start_index = self.segment_index(view, start)
        if start_index < 0 or start_index >= len(starts):
            before = None
        elif start == starts[start_index]:
            before = None
        else:
            before = view.text[start - 1]
        last = max(start, end - 1)
        end_index = self.segment_index(view, last)
        if end_index < 0 or end_index >= len(ends):
            after = None
        elif end >= ends[end_index]:
            after = None
        else:
            after = view.text[end]
        return before, after

    def window_limit(self, view: View, start: int) -> int:
        ends = view.ends or []
        if not ends:
            return len(view.text)
        index = self.segment_index(view, start)
        if index < 0:
            index = 0
        origin = (view.starts or [0])[index]
        candidate = bisect.bisect_left(ends, origin + self.MAX_WRAP_CHARS)
        if candidate >= len(ends):
            candidate = len(ends) - 1
        minimum = min(index + 2, len(ends) - 1)
        if candidate < minimum:
            candidate = minimum
        return ends[candidate]


def strip_terminal_codes(text: str) -> str:
    cleaned = ANSI_TEXT.sub("", text)
    cleaned = CONTROL_TEXT.sub("", cleaned)
    return cleaned.replace("\r\n", "\n").replace("\r", "\n")


def extract_osc_payloads(text: str) -> list[str]:
    payloads: list[str] = []
    for match in OSC_SEQUENCE.finditer(text):
        payload = match.group(1).replace("\r", " ").replace("\n", " ")
        if payload.strip():
            payloads.append(payload)
    return payloads


def boundary_ok(mode: str, value: str, before: str | None, after: str | None) -> bool:
    if mode == "none" or not value:
        return True

    def inside(char: str) -> bool:
        return (char.isascii() and char.isalnum()) or (mode == "word" and char == "_")

    return not (
        (before is not None and inside(value[0]) and inside(before))
        or (after is not None and inside(value[-1]) and inside(after))
    )


UPPER_CREDENTIAL_NAME = re.compile(
    r"[A-Z][A-Z0-9_]{0,60}(?:KEY|TOKEN|SECRET|PASSWORD|PASSWD)"
)


def credential_wrap_prefix_ok(
    source: TextSource, view: View, matched: str, start: int, end: int
) -> bool:
    if view.kind != "joined":
        return True
    if UPPER_CREDENTIAL_NAME.match(matched):
        return True
    delimiters = [index for index in (matched.find(":"), matched.find("=")) if index >= 0]
    if not delimiters:
        return True
    delimiter = min(delimiters)
    value = matched[delimiter + 1 :]
    skipped = len(value) - len(value.lstrip(" \"'"))
    value_start = start + delimiter + 1 + skipped
    start_index = source.segment_index(view, start)
    end_index = source.segment_index(view, max(start, end - 1))
    if start_index < 0 or end_index < 0 or start_index == end_index:
        return True
    ends = view.ends or []
    if start_index >= len(ends):
        return True
    return ends[start_index] - value_start >= 8


def scan_source(source: TextSource, patterns: list[PatternSpec]) -> list[Finding]:
    findings: list[Finding] = []
    for view in source.views:
        for spec in patterns:
            for match in spec.regex.finditer(view.text):
                start = match.start()
                end = match.end()
                if view.kind == "joined":
                    limit = source.window_limit(view, start)
                    if end > limit:
                        end = limit
                if end <= start:
                    continue
                value = (
                    view.text[start:end] if end != match.end() else match.group(0)
                )
                if spec.kind == "key-shape:credential-assignment" and not credential_wrap_prefix_ok(
                    source, view, value, start, end
                ):
                    continue
                before, after = source.boundary_context(view, start, end)
                if not boundary_ok(spec.boundary, value, before, after):
                    continue
                line = source.line_at(view, start)
                findings.append(Finding(source.order, source.label, line, spec.kind))
    deduped: dict[tuple[str, str, int], Finding] = {}
    for finding in findings:
        deduped.setdefault((source.label, finding.kind, finding.line), finding)
    return list(deduped.values())


def environment_patterns() -> list[PatternSpec]:
    patterns: list[PatternSpec] = []
    home = os.path.expanduser("~")
    if home and home not in ("/", "~"):
        patterns.append(
            PatternSpec("home-directory", re.escape(home), boundary="none", flags=re.IGNORECASE)
        )
    for kind, pattern in HOME_PATTERNS:
        patterns.append(PatternSpec(kind, pattern, boundary="none", flags=re.IGNORECASE))
    try:
        user = getpass.getuser()
    except Exception:
        user = None
    if user and len(user) >= 2:
        patterns.append(
            PatternSpec("user-name", re.escape(user), boundary="alnum", flags=re.IGNORECASE)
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
                PatternSpec("host-name", re.escape(name), boundary="alnum", flags=re.IGNORECASE)
            )
    return patterns


def compiled_patterns() -> list[PatternSpec]:
    return environment_patterns() + KEY_SHAPES


def safe_basename(path: Path) -> str:
    return path.name or "input"


def read_strict_text(path: Path) -> str | None:
    try:
        data = path.read_bytes()
    except OSError:
        return None
    try:
        return data.decode("utf-8")
    except UnicodeDecodeError:
        return None


def json_string_tokens(
    value: object, skip_key: str | None = None, include_pairs: bool = True
) -> list[str]:
    tokens: list[str] = []
    if isinstance(value, dict):
        for key, item in value.items():
            if skip_key is not None and key == skip_key:
                continue
            if isinstance(key, str) and key:
                tokens.append(key)
            tokens.extend(json_string_tokens(item, None, include_pairs))
            if include_pairs and isinstance(key, str) and isinstance(item, str) and item:
                tokens.append(f"{key}: {item}")
    elif isinstance(value, list):
        for item in value:
            tokens.extend(json_string_tokens(item, None, include_pairs))
    elif isinstance(value, str):
        if value:
            tokens.append(value)
    return tokens


def token_lines(tokens: list[str]) -> str:
    return "\n".join(
        token.replace("\r", " ").replace("\n", " ").replace("\t", " ")
        for token in tokens
    )


def collect_inputs(
    args: argparse.Namespace,
) -> tuple[list[TextSource], list[tuple[str, str]]]:
    sources: list[TextSource] = []
    errors: list[tuple[str, str]] = []
    order = 0

    def add(label: str, text: str, joins: bool = True) -> None:
        nonlocal order
        sources.append(TextSource(order, label, text, joins=joins))
        order += 1

    def capture_error(label: str) -> None:
        errors.append(("capture", label))

    for raw in args.capture or []:
        path = Path(raw)
        label = safe_basename(path)
        if not path.is_file():
            capture_error(label)
            continue
        text = read_strict_text(path)
        if text is None or not text.strip():
            capture_error(label)
            continue
        if text.lstrip("\ufeff \t\r\n").startswith("{"):
            try:
                document = json.loads(text.lstrip("\ufeff"))
            except ValueError:
                capture_error(label)
                continue
            if not isinstance(document, dict) or not isinstance(
                document.get("events"), list
            ):
                capture_error(label)
                continue
            events = document["events"]
            if not events:
                capture_error(label)
                continue
            payload = bytearray()
            bad_event = False
            for event in events:
                if (
                    not isinstance(event, list)
                    or len(event) != 2
                    or not isinstance(event[0], (int, float))
                    or isinstance(event[0], bool)
                    or not isinstance(event[1], str)
                ):
                    bad_event = True
                    break
                try:
                    payload.extend(base64.b64decode(event[1], validate=True))
                except (ValueError, TypeError, binascii.Error):
                    bad_event = True
                    break
            if bad_event:
                capture_error(label)
                continue
            decoded = bytes(payload).decode("utf-8", errors="replace")
            osc_payloads = extract_osc_payloads(decoded)
            cleaned = strip_terminal_codes(decoded)
            if not cleaned.strip():
                capture_error(label)
                continue
            add(f"capture:{label}", cleaned)
            if osc_payloads:
                add(f"capture:{label}#osc", "\n".join(osc_payloads), joins=False)
            field_tokens = json_string_tokens(document, skip_key="events")
            if field_tokens:
                add(f"capture:{label}#fields", token_lines(field_tokens), joins=False)
        else:
            osc_payloads = extract_osc_payloads(text)
            cleaned = strip_terminal_codes(text)
            if not cleaned.strip():
                capture_error(label)
                continue
            add(f"capture:{label}", cleaned)
            if osc_payloads:
                add(f"capture:{label}#osc", "\n".join(osc_payloads), joins=False)

    for raw in args.gui_texts or []:
        path = Path(raw)
        if path.is_dir():
            label = safe_basename(path)
            txt_files = sorted(
                child for child in path.rglob("*.txt") if child.is_file()
            )
            png_files = sorted(
                child for child in path.rglob("*.png") if child.is_file()
            )
            if not txt_files:
                errors.append(("gui-texts", label))
            for png in png_files:
                if not png.with_suffix(".txt").is_file():
                    errors.append(("gui-texts", png.relative_to(path).as_posix()))
            for child in txt_files:
                relative = child.relative_to(path).as_posix()
                text = read_strict_text(child)
                if text is None or not text.strip():
                    errors.append(("gui-texts", relative))
                    continue
                add(f"gui:{relative}", text)
        elif path.is_file():
            label = safe_basename(path)
            if path.suffix != ".txt":
                errors.append(("gui-texts", label))
                continue
            text = read_strict_text(path)
            if text is None or not text.strip():
                errors.append(("gui-texts", label))
                continue
            add(f"gui:{label}", text)
        else:
            errors.append(("gui-texts", safe_basename(path)))

    for raw in args.metadata or []:
        path = Path(raw)
        label = safe_basename(path)
        if not path.is_file():
            errors.append(("metadata", label))
            continue
        text = read_strict_text(path)
        if text is None or not text.strip():
            errors.append(("metadata", label))
            continue
        try:
            document = json.loads(text)
        except ValueError:
            errors.append(("metadata", label))
            continue
        add(f"metadata:{label}", text)
        tokens = json_string_tokens(document)
        if tokens:
            add(f"metadata:{label}#decoded", token_lines(tokens), joins=False)
    return sources, errors


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--capture", action="append", default=[])
    parser.add_argument("--gui-texts", action="append", default=[])
    parser.add_argument("--metadata", action="append", default=[])
    return parser.parse_args()


def has_inputs(args: argparse.Namespace) -> bool:
    return bool(args.capture or args.gui_texts or args.metadata)


def run() -> int:
    args = parse_args()
    if not has_inputs(args):
        print("NOTHING TO READ: no readable content in the given inputs")
        for line in NOTES:
            print(line)
        return 2
    sources, errors = collect_inputs(args)
    patterns = compiled_patterns()
    findings: list[Finding] = []
    for source in sources:
        findings.extend(scan_source(source, patterns))
    findings.sort(key=lambda item: (item.order, item.line, item.kind))
    for kind, label in errors:
        print(f"ERROR: {kind} {label}")
    for finding in findings:
        print(f"FINDING {finding.kind} at {finding.label}:{finding.line}")
    for line in NOTES:
        print(line)
    if errors:
        print(f"RESULT: {len(findings)} finding(s), {len(errors)} input error(s)")
        return 2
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
        print(f"ERROR: {type(error).__name__}")
        for line in NOTES:
            print(line)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
