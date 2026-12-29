#!/usr/bin/env python3
"""Record a real `commandagent` REPL session from a PTY into a timestamped cast.

The recording is a JSON document: {"cols", "rows", "command", "workdir",
"recorded_at", "complete", "end_reason", "events": [[t, base64]]} where `t` is
seconds since start and the payload is the raw bytes the program wrote to the
terminal. Nothing is scripted on the agent side: the model, provider, and
workspace are real, and every byte comes from the binary.

A companion metadata JSON (<out>.metadata.json by default) is written from the
product's own output and records: the binary version line, build commit, date,
operating system, provider, model, exact start options, tool scope, final
verdict and assurance as shown by the product, attempt number, pacing changes,
and the source (product or recorder) of every field.
"""

from __future__ import annotations

import argparse
import base64
import fcntl
import json
import os
import platform
import pty
import re
import select
import struct
import sys
import termios
import time
from datetime import datetime
from pathlib import Path

ANSI = re.compile(
    rb"\x1b\[[0-9;?]*[ -/]*[@-~]"
    rb"|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)"
    rb"|\x1b[()][A-Z0-9]"
    rb"|\x1b[=>]"
)

PROMPT = "commandagent> "
CARD_HEADERS = (
    "Gate 1 — Confirmation before execution",
    "Gate 1 — 実行前の確認",
)
REQUEST_LABELS = ("Request:", "依頼:")
SCOPE_LABELS = ("Writable scope:", "変更可能な範囲:")
GATE_MARKERS = (
    "Gate 3 — Acceptance",
    "Gate 4 — Failure and next action",
    "Unmeasured completion — generic",
    "================ TASK FAILED",
)
FINAL_VERDICT = re.compile(
    r"(?m)^\s*(?:[●•▪]\s*|[-*]\s+)?(?:Final acceptance|Final acceptance status)"
    r"\s*[:：]\s*(\S.*?)\s*$"
)
BULLETS = ("- ", "●", "•", "* ", "▪")


def result_complete(fresh: str) -> bool:
    gate_positions = [fresh.rfind(marker) for marker in GATE_MARKERS if marker in fresh]
    if not gate_positions:
        return False
    gate_position = max(gate_positions)
    verdict = FINAL_VERDICT.search(fresh[gate_position:])
    if verdict is None or not verdict.group(1).strip():
        return False
    prompt_position = fresh.rfind(PROMPT)
    if prompt_position < gate_position:
        return False
    if gate_position + verdict.start() > prompt_position:
        return False
    return fresh[prompt_position + len(PROMPT) :].strip() == ""

_SCHEMA = "commandagent.demo.recording/v1"


def debug_dump(clean: bytearray, out: str) -> None:
    path = f"{out}.debug.txt"
    with open(path, "wb") as handle:
        handle.write(bytes(clean[-20000:]))
    print(f"debug text written to {path}", file=sys.stderr)


def positive_int(value: str) -> int:
    parsed = int(value)
    if parsed < 1:
        raise argparse.ArgumentTypeError("must be at least 1")
    return parsed


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", required=True, help="path to the commandagent binary")
    parser.add_argument("--workdir", required=True, help="trusted workspace to run in")
    parser.add_argument(
        "--home",
        required=True,
        help="isolated HOME directory; must exist and be empty",
    )
    parser.add_argument(
        "--state-dir",
        required=True,
        help="isolated --state-dir directory; must exist and be empty",
    )
    parser.add_argument("--provider", default="ollama")
    parser.add_argument("--model", required=True)
    parser.add_argument(
        "--profile",
        default=None,
        help="passed to the binary only when given (the Quickstart passes none)",
    )
    parser.add_argument("--cols", type=int, default=100)
    parser.add_argument("--rows", type=int, default=28)
    parser.add_argument("--out", required=True, help="cast JSON output path")
    parser.add_argument(
        "--metadata",
        help="metadata JSON output path (default: <out>.metadata.json)",
    )
    parser.add_argument(
        "--attempt",
        type=positive_int,
        required=True,
        help="attempt number this recording represents (1, 2, ...)",
    )
    parser.add_argument(
        "--goal",
        default="Create a CLI --pattern filter command",
        help="goal typed into the REPL; the boundary shell renders Gate 1 for it",
    )
    parser.add_argument("--ollama-host", help="passed to the child as --ollama-host")
    parser.add_argument("--lm-studio-host", help="passed to the child as --lm-studio-host")
    parser.add_argument("--base-url", help="passed to the child as --base-url")
    parser.add_argument(
        "--read-seconds",
        type=float,
        default=6.0,
        help="pause on the Gate 1 card before typing y",
    )
    parser.add_argument(
        "--max-seconds",
        type=float,
        default=1500.0,
        help="bound on the whole capture; on expiry the capture is incomplete",
    )
    parser.add_argument(
        "--startup-pause",
        type=float,
        default=2.0,
        help="pause after the first prompt so the banner settles in the capture",
    )
    parser.add_argument(
        "--end-pause",
        type=float,
        default=1.0,
        help="pause after the result prompt before typing /exit",
    )
    parser.add_argument("--type-delay", type=float, default=0.045)
    args = parser.parse_args()
    return args


def require_empty_dir(path: str, label: str) -> None:
    directory = Path(path)
    if not directory.is_dir():
        print(f"{label} must be an existing empty directory: {path}", file=sys.stderr)
        raise SystemExit(2)
    if any(directory.iterdir()):
        print(f"{label} must be empty: {path}", file=sys.stderr)
        raise SystemExit(2)


def normalize_text(text: str) -> str:
    return text.replace("\r\n", "\n").replace("\r", "\n")


def squash(text: str) -> str:
    return re.sub(r"\s+", "", text)


def has_card_header(text: str) -> bool:
    return any(header in text for header in CARD_HEADERS)


def has_confirm_prompt(text: str) -> bool:
    return (
        "[y] run" in text
        or "[y] 実行" in text
        or "Enter `y`" in text
        or "`y`・`yes`" in text
        or "use /confirm" in text
        or "/confirm sha256:" in text
    )


def extract_labeled_value(text: str, labels: tuple[str, ...]) -> str | None:
    lines = normalize_text(text).split("\n")
    for index, line in enumerate(lines):
        for label in labels:
            position = line.find(label)
            if position == -1:
                continue
            parts = [line[position + len(label) :]]
            cursor = index + 1
            while cursor < len(lines):
                candidate = lines[cursor]
                stripped = candidate.strip()
                if not stripped:
                    break
                if any(stripped.startswith(bullet) for bullet in BULLETS):
                    break
                if any(other in candidate for other in labels):
                    break
                parts.append(candidate)
                cursor += 1
            value = " ".join(parts).strip()
            return value
    return None


def line_value(text: str, label: str) -> str | None:
    pattern = re.compile(
        r"(?m)^\s*(?:[●•▪]\s*|[-*]\s+)?"
        + re.escape(label)
        + r"\s*:\s*(.+?)\s*$"
    )
    matches = pattern.findall(normalize_text(text))
    if not matches:
        return None
    return matches[-1].strip()


def card_request_matches(text: str, goal: str) -> bool:
    lines = normalize_text(text).split("\n")
    header_index = next(
        (i for i, line in enumerate(lines) if any(h in line for h in CARD_HEADERS)),
        None,
    )
    if header_index is None:
        return False
    for index in range(header_index + 1, len(lines)):
        line = lines[index]
        for label in REQUEST_LABELS:
            position = line.find(label)
            if position == -1:
                continue
            parts = [line[position + len(label) :]]
            cursor = index + 1
            while cursor < len(lines):
                candidate = lines[cursor]
                stripped = candidate.strip()
                if not stripped:
                    break
                if any(stripped.startswith(bullet) for bullet in BULLETS):
                    break
                if any(other in candidate for other in REQUEST_LABELS):
                    break
                parts.append(candidate)
                cursor += 1
            return squash(" ".join(parts)) == squash(goal)
    return False


def parse_product_metadata(text: str, state_dir: str) -> dict[str, object]:
    normalized = normalize_text(text)
    sheet_text = read_acceptance_sheet(state_dir)
    fields: dict[str, object] = {}

    version_match = re.search(
        r"(?m)^\s*(commandagent\s+(\S+)\s+build=(\S+))\s*$", normalized
    )
    if version_match is not None:
        fields["binary_version_line"] = version_match.group(1).strip()
        fields["build_commit"] = version_match.group(3)
    else:
        fields["binary_version_line"] = None
        fields["build_commit"] = None

    banner = re.search(
        r"(?m)^\s*model=(.*?)\s+\([^)]*\)\s+provider=(.*?)\s+\([^)]*\)\s+"
        r"planner=(.*?)\s+\([^)]*\)\s+planner_provider=(.*?)\s+\([^)]*\)\s*$",
        normalized,
    )
    if banner is not None:
        fields["model"] = banner.group(1).strip()
        fields["provider"] = banner.group(2).strip()
        fields["planner_model"] = banner.group(3).strip()
        fields["planner_provider"] = banner.group(4).strip()
    else:
        fields["model"] = line_value(normalized, "Executor model")
        fields["provider"] = None
        fields["planner_model"] = line_value(normalized, "Planner model")
        fields["planner_provider"] = None
        for label, key in (("実行モデル", "model"), ("計画モデル", "planner_model")):
            value = line_value(normalized, label)
            if value and fields.get(key) is None:
                fields[key] = value.split("/", 1)[-1].strip()
        executor = line_value(normalized, "Executor model") or line_value(
            normalized, "実行モデル"
        )
        planner = line_value(normalized, "Planner model") or line_value(
            normalized, "計画モデル"
        )
        if executor and "/" in executor:
            fields["provider"] = executor.split("/", 1)[0].strip()
        if planner and "/" in planner:
            fields["planner_provider"] = planner.split("/", 1)[0].strip()

    fields["tool_scope"] = extract_labeled_value(normalized, SCOPE_LABELS)

    def pick(label: str) -> str | None:
        value = line_value(normalized, label)
        if value is None and sheet_text is not None:
            value = line_value(sheet_text, label)
        return value

    fields["assurance"] = pick("Assurance")
    fields["status"] = pick("Status")
    fields["release_gate"] = pick("Release gate")
    final_acceptance = pick("Final acceptance")
    if final_acceptance is None:
        final_acceptance = pick("Final acceptance status")
    gate = None
    for heading in (
        "Gate 3 — Acceptance",
        "Gate 4 — Failure and next action",
        "Unmeasured completion — generic",
    ):
        if heading in normalized:
            gate = heading
    if gate is None and "TASK FAILED" in normalized:
        gate = "TASK FAILED"
    fields["gate"] = gate
    fields["final_verdict"] = final_acceptance if final_acceptance is not None else fields["status"]
    return fields


def read_acceptance_sheet(state_dir: str) -> str | None:
    sheets = Path(state_dir) / "boundary-sheets"
    if not sheets.is_dir():
        return None
    files = sorted(
        (path for path in sheets.glob("*.md") if path.is_file()),
        key=lambda path: path.stat().st_mtime,
    )
    if not files:
        return None
    try:
        return files[-1].read_text(encoding="utf-8", errors="replace")
    except OSError:
        return None


def build_metadata(
    args: argparse.Namespace,
    clean: bytearray,
    command: list[str],
    complete: bool,
    end_reason: str,
) -> dict[str, object]:
    text = bytes(clean).decode("utf-8", errors="replace")
    product = parse_product_metadata(text, args.state_dir)
    metadata: dict[str, object] = {
        "schema_version": _SCHEMA,
        "kind": "cli",
        "complete": complete,
        "end_reason": end_reason,
        "attempt": args.attempt,
        "date": datetime.now().astimezone().isoformat(timespec="seconds"),
        "operating_system": platform.platform(),
        "binary_version_line": product["binary_version_line"],
        "build_commit": product["build_commit"],
        "provider": product["provider"],
        "model": product["model"],
        "planner_provider": product["planner_provider"],
        "planner_model": product["planner_model"],
        "start_options": command,
        "tool_scope": product["tool_scope"],
        "final_verdict": product["final_verdict"],
        "status": product["status"],
        "release_gate": product["release_gate"],
        "gate": product["gate"],
        "assurance": product["assurance"],
        "pacing_changes": [
            {
                "by": "record_cli_demo.py",
                "kind": "capture_pause",
                "target": "startup",
                "seconds": args.startup_pause,
            },
            {
                "by": "record_cli_demo.py",
                "kind": "capture_pause",
                "target": "gate_one_card",
                "seconds": args.read_seconds,
            },
            {
                "by": "record_cli_demo.py",
                "kind": "typing_delay",
                "seconds": args.type_delay,
            },
            {
                "by": "record_cli_demo.py",
                "kind": "capture_pause",
                "target": "end",
                "seconds": args.end_pause,
            },
        ],
        "field_sources": {
            "schema_version": "recorder",
            "kind": "recorder",
            "complete": "recorder",
            "end_reason": "recorder",
            "attempt": "recorder",
            "date": "recorder",
            "operating_system": "recorder",
            "binary_version_line": "product",
            "build_commit": "product",
            "provider": "product",
            "model": "product",
            "planner_provider": "product",
            "planner_model": "product",
            "start_options": "recorder",
            "tool_scope": "product",
            "final_verdict": "product",
            "status": "product",
            "release_gate": "product",
            "gate": "product",
            "assurance": "product",
            "pacing_changes": "recorder",
        },
    }
    return metadata


def write_metadata(path: str, metadata: dict[str, object]) -> None:
    destination = Path(path)
    if destination.parent:
        destination.parent.mkdir(parents=True, exist_ok=True)
    destination.write_text(
        json.dumps(metadata, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )


def main() -> int:
    args = parse_args()
    args.bin = os.path.abspath(args.bin)
    args.workdir = os.path.abspath(args.workdir)
    args.home = os.path.abspath(args.home)
    args.state_dir = os.path.abspath(args.state_dir)
    require_empty_dir(args.home, "--home")
    require_empty_dir(args.state_dir, "--state-dir")

    command = [
        args.bin,
        "--provider",
        args.provider,
        "--model",
        args.model,
    ]
    if args.profile:
        command += ["--profile", args.profile]
    if args.ollama_host:
        command += ["--ollama-host", args.ollama_host]
    if args.lm_studio_host:
        command += ["--lm-studio-host", args.lm_studio_host]
    if args.base_url:
        command += ["--base-url", args.base_url]
    command += ["--state-dir", args.state_dir]

    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "HOME": args.home,
        "TERM": "xterm-256color",
        "LANG": "en_US.UTF-8",
        "LC_ALL": "en_US.UTF-8",
        "COLUMNS": str(args.cols),
        "LINES": str(args.rows),
    }

    pid, fd = pty.fork()
    if pid == 0:
        os.chdir(args.workdir)
        fcntl.ioctl(
            sys.stdout.fileno(),
            termios.TIOCSWINSZ,
            struct.pack("HHHH", args.rows, args.cols, 0, 0),
        )
        os.execvpe(command[0], command, env)

    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", args.rows, args.cols, 0, 0))
    start = time.monotonic()
    deadline = start + args.max_seconds
    events: list[tuple[float, bytes]] = []
    clean = bytearray()
    completed = False
    end_reason = "max_seconds"

    def pump(timeout: float) -> bool | None:
        ready, _, _ = select.select([fd], [], [], timeout)
        if not ready:
            return False
        try:
            data = os.read(fd, 65536)
        except OSError:
            return None
        if not data:
            return None
        now = time.monotonic()
        events.append((now - start, data))
        clean.extend(ANSI.sub(b"", data))
        return True

    def pause(seconds: float) -> None:
        if seconds <= 0:
            return
        limit = min(time.monotonic() + seconds, deadline)
        while time.monotonic() < limit:
            if pump(min(0.1, max(limit - time.monotonic(), 0.0))) is None:
                return

    def type_line(text: str, delay: float) -> bool:
        try:
            for char in text:
                os.write(fd, char.encode("utf-8"))
                if delay > 0:
                    pause(delay)
            settle = min(0.4, delay * 8)
            if settle > 0:
                pause(settle)
            os.write(fd, b"\r")
        except OSError:
            return False
        return True

    def fresh_text(offset: int) -> str:
        return bytes(clean[offset:]).decode("utf-8", errors="replace")

    try:
        prompt_seen = False
        child_closed = False
        while time.monotonic() < deadline:
            pump_result = pump(0.1)
            if PROMPT in fresh_text(0):
                prompt_seen = True
                break
            if pump_result is None:
                child_closed = True
                break
        if not prompt_seen:
            end_reason = "child_exited" if child_closed else "max_seconds"
            if not child_closed:
                debug_dump(clean, args.out)
        else:
            pause(args.startup_pause)
            card_offset = len(clean)
            if not type_line(args.goal, args.type_delay):
                end_reason = "child_exited"
            else:
                card_seen = False
                card_ok = False
                child_closed = False
                while time.monotonic() < deadline:
                    pump_result = pump(0.1)
                    fresh = fresh_text(card_offset)
                    if has_card_header(fresh) and has_confirm_prompt(fresh):
                        card_seen = True
                        card_ok = card_request_matches(fresh, args.goal)
                        break
                    if pump_result is None:
                        child_closed = True
                        break
                if not card_seen:
                    end_reason = "child_exited" if child_closed else "max_seconds"
                    if not child_closed:
                        debug_dump(clean, args.out)
                elif not card_ok:
                    end_reason = "card_request_mismatch"
                    debug_dump(clean, args.out)
                else:
                    pause(args.read_seconds)
                    if time.monotonic() < deadline:
                        confirm_offset = len(clean)
                        if not type_line("y", args.type_delay):
                            end_reason = "child_exited"
                        else:
                            child_closed = False
                            while time.monotonic() < deadline:
                                pump_result = pump(0.1)
                                fresh = fresh_text(confirm_offset)
                                if result_complete(fresh):
                                    settle = min(
                                        0.15,
                                        max(deadline - time.monotonic(), 0.0),
                                    )
                                    settle_result = pump(settle) if settle > 0 else False
                                    fresh = fresh_text(confirm_offset)
                                    if result_complete(fresh):
                                        completed = True
                                        end_reason = "result_and_prompt"
                                        break
                                    if settle_result is None:
                                        child_closed = True
                                        break
                                    continue
                                if pump_result is None:
                                    child_closed = True
                                    break
                            if completed:
                                pause(args.end_pause)
                                type_line("/exit", args.type_delay)
                                pause(0.3)
                            elif child_closed:
                                end_reason = "child_exited"
                    else:
                        end_reason = "max_seconds"
    finally:
        try:
            os.kill(pid, 15)
        except ProcessLookupError:
            pass
        try:
            os.waitpid(pid, 0)
        except ChildProcessError:
            pass
        os.close(fd)

    document = {
        "cols": args.cols,
        "rows": args.rows,
        "command": command,
        "workdir": args.workdir,
        "recorded_at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "complete": completed,
        "end_reason": end_reason,
        "events": [
            [round(t, 4), base64.b64encode(data).decode("ascii")] for t, data in events
        ],
    }
    with open(args.out, "w", encoding="utf-8") as handle:
        json.dump(document, handle)
    metadata_path = args.metadata or f"{args.out}.metadata.json"
    write_metadata(
        metadata_path,
        build_metadata(args, clean, command, completed, end_reason),
    )
    print(
        f"wrote {args.out}: {len(events)} chunks, {events[-1][0] if events else 0:.1f}s, "
        f"complete={completed}, end_reason={end_reason}"
    )
    print(f"wrote {metadata_path}")
    return 0 if completed else 1


if __name__ == "__main__":
    raise SystemExit(main())
