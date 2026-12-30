#!/usr/bin/env python3
"""Tests for the demo recorders, renderer helper and recording checker."""

from __future__ import annotations

import base64
import contextlib
import getpass
import importlib.util
import io
import json
import os
import socket
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
RECORDER = ROOT / "scripts" / "demo" / "record_cli_demo.py"
RENDERER = ROOT / "scripts" / "demo" / "render_cli_demo.py"
CHECKER = ROOT / "scripts" / "demo" / "check_recording.py"

STANDIN_TEMPLATE = r'''#!/usr/bin/env python3
import json
import os
import sys
import time

LOG = @LOG@
ARGV = @ARGV@
ENV = @ENV@
MODE = @MODE@


def log(line):
    with open(LOG, "a", encoding="utf-8") as handle:
        handle.write(line + "\n")


def out(text):
    sys.stdout.write(text)
    sys.stdout.flush()


with open(ARGV, "w", encoding="utf-8") as handle:
    json.dump(sys.argv[1:], handle)
with open(ENV, "w", encoding="utf-8") as handle:
    json.dump(dict(os.environ), handle)

out("commandagent 0.9.9 build=abc1234\n")
out("model=product-model (flag) provider=lm-studio (flag) planner=product-planner (flag) planner_provider=lm-studio (flag)\n")
out("mode=Act cwd=/neutral/work\n")
out("commandagent> ")
if MODE == "exit_early":
    raise SystemExit(0)
goal = sys.stdin.readline().strip()
log("goal:" + goal)

if MODE == "no_card":
    out("no card here\n")
    while True:
        line = sys.stdin.readline()
        if not line:
            break
        log("line:" + line.strip())
    raise SystemExit(0)

if MODE == "mismatch":
    out("\nGate 1 — Confirmation before execution (summary)\n\n")
    out("- Request: a different request\n")
    out("- Writable scope: read — /neutral/work\n")
    out("- Confirm: [y] run / [n] cancel / [/detail] details\n")
    out("commandagent> ")
    while True:
        line = sys.stdin.readline()
        if not line:
            break
        log("line:" + line.strip())
    raise SystemExit(0)

out("\nGate 1 — Confirmation before execution (summary)\n\n")
out("- Request: " + goal + "\n")
out("- Profile: python-cli\n")
out("- Writable scope: read, write, verification commands (bash:verify); other commands are refused — /neutral/work\n")
out("- Executor model: lm-studio / product-model\n")
out("- Planner model: lm-studio / product-planner\n")
out("- Confirm: [y] run / [n] cancel / [/detail] details\n")
out("commandagent> ")
answer = sys.stdin.readline().strip()
log("answer:" + answer)

if MODE == "slow":
    time.sleep(10)
    raise SystemExit(0)

out("\nPersisted confirmation: sha256:abc\n\nDispatching python-cli × create × filter.\n")
if MODE == "silence":
    time.sleep(1.2)
    out("\nGate 4 — Failure and next action\n\n")
    out("- Status: failed\n- Assurance: static (cli_probe_not_run)\n- Final acceptance: failed\n- Release gate: fail\n")
    time.sleep(0.4)
    out("commandagent> ")
elif MODE == "no_verdict":
    out("\nGate 3 — Acceptance\n\n")
    out("- Status: completed\n- Assurance: full (independent)\n- Release gate: pass\n")
    out("commandagent> ")
elif MODE == "prompt_then_output":
    out("\nGate 3 — Acceptance\n\n")
    out("- Status: completed\n- Assurance: full (independent)\n- Final acceptance: full_success\n- Release gate: pass\n")
    out("commandagent> ")
    out("still writing after the prompt\n")
else:
    out("\nGate 3 — Acceptance\n\n")
    out("- Status: completed\n- Assurance: full (independent)\n- Final acceptance: full_success\n- Release gate: pass\n")
    out("commandagent> ")
while True:
    line = sys.stdin.readline()
    if not line:
        break
    log("line:" + line.strip())
    if line.strip() == "/exit":
        break
'''


def make_fake_shapes() -> list[tuple[str, str, bool]]:
    join = "".join
    return [
        ("key-shape:sk-prefix", join(["sk", "-", "syntheticmockvalue", "abcdefgh"]), True),
        ("key-shape:sk-live-test", join(["sk", "_live_", "a" * 16]), False),
        ("key-shape:sk-live-test", join(["sk", "_test_", "b" * 16]), False),
        ("key-shape:gsk", join(["gsk", "_", "c" * 16]), False),
        ("key-shape:xai", join(["xai", "-", "d" * 16]), False),
        ("key-shape:nvapi", join(["nvap", "i-", "e" * 16]), False),
        ("key-shape:r8", join(["r8", "_", "f" * 16]), False),
        ("key-shape:aws-access-key", join(["AKIA", "IOSFODNN7EXAMPLE"]), False),
        ("key-shape:aws-access-key", join(["ASIA", "IOSFODNN7EXAMPLE"]), False),
        ("key-shape:github-token", join(["ghp", "_", "a" * 36]), False),
        ("key-shape:google-api-key", join(["AI", "za", "abcdefghij" * 3]), False),
        ("key-shape:slack-token", join(["xox", "b-", "1234567890abcdef"]), False),
        ("key-shape:bearer-token", join(["Bea", "rer ", "abcdefghijklmnop"]), False),
        (
            "key-shape:x-api-key-header",
            join(["x-api", "-key: ", "g" * 12]),
            False,
        ),
        (
            "key-shape:private-key-block",
            join(["-----", "BEGIN RSA ", "PRIVATE KEY-----"]),
            False,
        ),
        (
            "key-shape:credential-assignment",
            join(["OPENAI_API", "_KEY=", "notarealvalue123456"]),
            False,
        ),
        ("key-shape:credential-assignment", join(["pass", "word: ", "madeupsecret12345"]), False),
        ("key-shape:credential-assignment", join(["tok", "en=", "abcdefgh12345"]), False),
        ("key-shape:credential-assignment", join(["access", "_key=", "madeupvalue12345"]), False),
        ("key-shape:credential-assignment", join(["private", "_key: ", "madeupvalue12345"]), False),
        ("key-shape:credential-assignment", join(["secret", "_key=", "madeupvalue12345"]), False),
        (
            "key-shape:jwt",
            join(
                [
                    "eyJ",
                    "hbGciOiJIUzI1NiJ9",
                    ".",
                    "eyJzdWIiOiIxMjM0NTY3ODkwIn0",
                    ".",
                    "signatureabcdefghij",
                ]
            ),
            False,
        ),
        (
            "key-shape:url-userinfo",
            join(["http", "://", "user", ":", "pass", "@example.invalid"]),
            False,
        ),
    ]


class RecordingTestCase(unittest.TestCase):
    def setUp(self) -> None:
        self._temp = tempfile.TemporaryDirectory()
        self.addCleanup(self._temp.cleanup)
        self.root = Path(self._temp.name)

    def make_standin(self, mode: str, prefix: str) -> dict[str, Path]:
        base = self.root / prefix
        control = base / "control"
        control.mkdir(parents=True, exist_ok=True)
        log = control / "log.txt"
        argv = control / "argv.json"
        env = control / "env.json"
        script = base / "standin.py"
        source = (
            STANDIN_TEMPLATE.replace("@LOG@", repr(str(log)))
            .replace("@ARGV@", repr(str(argv)))
            .replace("@ENV@", repr(str(env)))
            .replace("@MODE@", repr(mode))
        )
        script.write_text(source, encoding="utf-8")
        script.chmod(0o755)
        return {"script": script, "log": log, "argv": argv, "env": env}

    def make_dirs(self, prefix: str) -> dict[str, Path]:
        base = self.root / prefix
        home = base / "home"
        state = base / "state"
        work = base / "work"
        for directory in (home, state, work):
            directory.mkdir(parents=True, exist_ok=True)
        return {
            "home": home,
            "state": state,
            "work": work,
            "cast": base / "cast.json",
            "metadata": base / "cast.json.metadata.json",
        }

    def run_recorder(
        self,
        *,
        mode: str = "happy",
        prefix: str = "run",
        attempt: str | None = "1",
        max_seconds: str = "6",
        extra_args: list[str] | None = None,
        extra_env: dict[str, str] | None = None,
        home: Path | None = None,
        state: Path | None = None,
        dirs: dict[str, Path] | None = None,
        timeout: float = 20,
        type_delay: str = "0",
    ) -> tuple[subprocess.CompletedProcess[str], dict[str, Path], dict[str, Path]]:
        dirs = dirs or self.make_dirs(prefix)
        standin = self.make_standin(mode, prefix)
        command = [
            sys.executable,
            str(RECORDER),
            "--bin",
            str(standin["script"]),
            "--workdir",
            str(dirs["work"]),
            "--home",
            str(home if home is not None else dirs["home"]),
            "--state-dir",
            str(state if state is not None else dirs["state"]),
            "--model",
            "recorder-model",
            "--provider",
            "ollama",
            "--out",
            str(dirs["cast"]),
            "--type-delay",
            type_delay,
            "--startup-pause",
            "0",
            "--read-seconds",
            "0",
            "--end-pause",
            "0",
            "--max-seconds",
            max_seconds,
        ]
        if attempt is not None:
            command.extend(["--attempt", attempt])
        if extra_args:
            command.extend(extra_args)
        env = os.environ.copy()
        if extra_env:
            env.update(extra_env)
        result = subprocess.run(
            command, capture_output=True, text=True, timeout=timeout, env=env
        )
        return result, dirs, standin

    def log_lines(self, standin: dict[str, Path]) -> list[str]:
        if not standin["log"].exists():
            return []
        return standin["log"].read_text(encoding="utf-8").splitlines()

    def y_count(self, standin: dict[str, Path]) -> int:
        return sum(
            1 for line in self.log_lines(standin) if line in ("answer:y", "line:y")
        )

    def read_json(self, path: Path) -> dict:
        return json.loads(path.read_text(encoding="utf-8"))

    def decoded_cast(self, path: Path) -> str:
        document = self.read_json(path)
        payload = b"".join(
            base64.b64decode(item[1]) for item in document["events"]
        )
        return payload.decode("utf-8", errors="replace")

    # --- record_cli_demo.py -------------------------------------------------

    def test_card_appears_and_y_is_typed_once(self) -> None:
        result, dirs, standin = self.run_recorder(attempt="2")
        self.assertEqual(result.returncode, 0, result.stderr)
        lines = self.log_lines(standin)
        self.assertIn("goal:Create a CLI --pattern filter command", lines)
        self.assertEqual(self.y_count(standin), 1)
        cast = self.read_json(dirs["cast"])
        self.assertTrue(cast["complete"])
        self.assertEqual(cast["end_reason"], "result_and_prompt")
        self.assertTrue(cast["events"])
        self.assertNotIn("--yes", cast["command"])
        self.assertNotIn("--profile", cast["command"])
        metadata = self.read_json(dirs["metadata"])
        self.assertEqual(metadata["binary_version_line"], "commandagent 0.9.9 build=abc1234")
        self.assertEqual(metadata["build_commit"], "abc1234")
        self.assertEqual(metadata["provider"], "lm-studio")
        self.assertEqual(metadata["model"], "product-model")
        self.assertEqual(metadata["planner_provider"], "lm-studio")
        self.assertEqual(metadata["planner_model"], "product-planner")
        self.assertEqual(
            metadata["tool_scope"],
            "read, write, verification commands (bash:verify); other commands are refused — /neutral/work",
        )
        self.assertEqual(metadata["gate"], "Gate 3 — Acceptance")
        self.assertEqual(metadata["status"], "completed")
        self.assertEqual(metadata["release_gate"], "pass")
        self.assertEqual(metadata["final_verdict"], "full_success")
        self.assertEqual(metadata["assurance"], "full (independent)")
        self.assertEqual(metadata["attempt"], 2)
        self.assertTrue(metadata["date"])
        self.assertTrue(metadata["operating_system"])
        self.assertIn("--model", metadata["start_options"])
        sources = metadata["field_sources"]
        self.assertEqual(
            sources,
            {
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
        )
        pacing = metadata["pacing_changes"]
        self.assertEqual(
            {(item["kind"], item.get("target")) for item in pacing},
            {
                ("capture_pause", "startup"),
                ("capture_pause", "gate_one_card"),
                ("typing_delay", None),
                ("capture_pause", "end"),
            },
        )

    def test_card_request_mismatch_does_not_type_y(self) -> None:
        result, dirs, standin = self.run_recorder(mode="mismatch", max_seconds="3")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.y_count(standin), 0)
        metadata = self.read_json(dirs["metadata"])
        self.assertFalse(metadata["complete"])
        self.assertEqual(metadata["end_reason"], "card_request_mismatch")
        cast = self.read_json(dirs["cast"])
        self.assertFalse(cast["complete"])

    def test_no_card_is_incomplete_and_types_no_y(self) -> None:
        result, dirs, standin = self.run_recorder(mode="no_card", max_seconds="3.0")
        self.assertNotEqual(result.returncode, 0)
        lines = self.log_lines(standin)
        self.assertIn("goal:Create a CLI --pattern filter command", lines)
        self.assertEqual(self.y_count(standin), 0)
        metadata = self.read_json(dirs["metadata"])
        self.assertFalse(metadata["complete"])
        self.assertEqual(metadata["end_reason"], "max_seconds")

    def test_long_silence_in_a_run_does_not_end_the_recording(self) -> None:
        result, dirs, standin = self.run_recorder(mode="silence", max_seconds="8")
        self.assertEqual(result.returncode, 0, result.stderr)
        cast = self.read_json(dirs["cast"])
        self.assertTrue(cast["complete"])
        text = self.decoded_cast(dirs["cast"])
        self.assertIn("Gate 4 — Failure and next action", text)
        prompt_index = text.rfind("commandagent> ")
        result_index = text.find("Gate 4 — Failure and next action")
        self.assertGreater(prompt_index, result_index)
        timestamps = [item[0] for item in cast["events"]]
        self.assertGreaterEqual(max(timestamps) - min(timestamps), 1.0)
        self.assertEqual(self.y_count(standin), 1)

    def test_time_limit_marks_capture_incomplete_and_fails(self) -> None:
        result, dirs, standin = self.run_recorder(mode="slow", max_seconds="3")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.y_count(standin), 1)
        metadata = self.read_json(dirs["metadata"])
        self.assertFalse(metadata["complete"])
        self.assertEqual(metadata["end_reason"], "max_seconds")
        cast = self.read_json(dirs["cast"])
        self.assertFalse(cast["complete"])
        self.assertTrue(dirs["cast"].is_file())

    def test_missing_final_verdict_is_not_complete(self) -> None:
        result, dirs, _ = self.run_recorder(mode="no_verdict", max_seconds="1.0")
        self.assertNotEqual(result.returncode, 0)
        metadata = self.read_json(dirs["metadata"])
        self.assertFalse(metadata["complete"])
        self.assertEqual(metadata["end_reason"], "max_seconds")

    def test_output_after_prompt_is_not_complete(self) -> None:
        result, dirs, _ = self.run_recorder(mode="prompt_then_output", max_seconds="1.0")
        self.assertNotEqual(result.returncode, 0)
        metadata = self.read_json(dirs["metadata"])
        self.assertFalse(metadata["complete"])
        self.assertEqual(metadata["end_reason"], "max_seconds")

    def test_child_exits_while_typing_is_child_exited_without_traceback(self) -> None:
        result, dirs, _ = self.run_recorder(
            mode="exit_early", max_seconds="2", type_delay="0.02"
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("Traceback", result.stdout + result.stderr)
        self.assertTrue(dirs["cast"].is_file())
        self.assertTrue(dirs["metadata"].is_file())
        metadata = self.read_json(dirs["metadata"])
        self.assertFalse(metadata["complete"])
        self.assertEqual(metadata["end_reason"], "child_exited")

    def test_non_empty_home_is_refused_before_the_child_starts(self) -> None:
        dirs = self.make_dirs("nonempty-home")
        (dirs["home"] / "stale.txt").write_text("keep\n", encoding="utf-8")
        result, dirs, standin = self.run_recorder(
            prefix="nonempty-home", dirs=dirs, max_seconds="2"
        )
        self.assertEqual(result.returncode, 2)
        self.assertIn("--home must be empty", result.stderr)
        self.assertFalse(standin["log"].exists())
        self.assertFalse(dirs["cast"].exists())

    def test_non_empty_state_dir_is_refused_before_the_child_starts(self) -> None:
        dirs = self.make_dirs("nonempty-state")
        (dirs["state"] / "stale.txt").write_text("keep\n", encoding="utf-8")
        result, dirs, standin = self.run_recorder(
            prefix="nonempty-state", dirs=dirs, max_seconds="2"
        )
        self.assertEqual(result.returncode, 2)
        self.assertIn("--state-dir must be empty", result.stderr)
        self.assertFalse(standin["log"].exists())
        self.assertFalse(dirs["cast"].exists())

    def test_yes_option_is_not_accepted(self) -> None:
        result, dirs, standin = self.run_recorder(
            prefix="yes-option", extra_args=["--yes"]
        )
        self.assertEqual(result.returncode, 2)
        self.assertIn("--yes", result.stderr)
        self.assertFalse(standin["log"].exists())

    def test_attempt_missing_is_exit_2(self) -> None:
        result, dirs, standin = self.run_recorder(prefix="no-attempt", attempt=None)
        self.assertEqual(result.returncode, 2)
        self.assertIn("--attempt", result.stderr)
        self.assertFalse(standin["log"].exists())
        self.assertFalse(dirs["cast"].exists())

    def test_profile_is_passed_only_when_given(self) -> None:
        result, dirs, standin = self.run_recorder(prefix="no-profile")
        self.assertEqual(result.returncode, 0, result.stderr)
        argv = self.read_json(standin["argv"])
        self.assertNotIn("--profile", argv)
        result, dirs, standin = self.run_recorder(
            prefix="with-profile", extra_args=["--profile", "python-cli"]
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        argv = self.read_json(standin["argv"])
        index = argv.index("--profile")
        self.assertEqual(argv[index + 1], "python-cli")
        metadata = self.read_json(dirs["metadata"])
        self.assertIn("--profile", metadata["start_options"])

    def test_child_environment_has_no_tokens_or_keys(self) -> None:
        fake_env = {
            "OPENAI_API_KEY": "placeholder-not-a-real-key",
            "OLLAMA_HOST": "http://127.0.0.1:11434",
            "LM_STUDIO_API_TOKEN": "placeholder-not-a-real-token",
            "GITHUB_TOKEN": "placeholder-not-a-real-token",
        }
        result, dirs, standin = self.run_recorder(
            prefix="env-check", extra_env=fake_env
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        child_env = self.read_json(standin["env"])
        for key in (
            "OPENAI_API_KEY",
            "OLLAMA_HOST",
            "LM_STUDIO_API_TOKEN",
            "GITHUB_TOKEN",
            "USER",
            "LOGNAME",
        ):
            self.assertNotIn(key, child_env)
        self.assertEqual(child_env["HOME"], str(dirs["home"]))
        sensitive = [
            key
            for key in child_env
            if any(word in key.upper() for word in ("KEY", "TOKEN", "SECRET", "PASSWORD"))
        ]
        self.assertEqual(sensitive, [])
        self.assertLessEqual(
            set(child_env) - {"__CF_USER_TEXT_ENCODING"},
            {"PATH", "HOME", "TERM", "LANG", "LC_ALL", "COLUMNS", "LINES"},
        )

    # --- render_cli_demo.py ------------------------------------------------

    def load_renderer(self):
        spec = importlib.util.spec_from_file_location("render_cli_demo", RENDERER)
        self.assertIsNotNone(spec)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        return module

    def test_renderer_refuses_incomplete_cast(self) -> None:
        module = self.load_renderer()
        self.assertIsNotNone(module.cast_refusal({"complete": False}))
        self.assertIsNone(module.cast_refusal({"complete": True}))
        cast = self.root / "incomplete.cast.json"
        cast.write_text(
            json.dumps({"cols": 100, "rows": 28, "complete": False, "events": []}),
            encoding="utf-8",
        )
        out = self.root / "out.gif"
        result = subprocess.run(
            [sys.executable, str(RENDERER), "--cast", str(cast), "--out", str(out)],
            capture_output=True,
            text=True,
            timeout=20,
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("incomplete", result.stderr)
        self.assertFalse(out.exists())

    def test_renderer_second_run_replaces_its_pacing_entries(self) -> None:
        module = self.load_renderer()
        metadata = {
            "pacing_changes": [
                {"by": "record_cli_demo.py", "kind": "capture_pause", "seconds": 1.0},
                {"by": "render_cli_demo.py", "kind": "old"},
            ]
        }
        args = SimpleNamespace(
            max_gap=1.5,
            min_frame=0.08,
            fps=10,
            tail_hold=4.0,
            fast_after="Dispatching",
            speed=6.0,
        )
        module.update_pacing_changes(metadata, args, 12.5)
        module.update_pacing_changes(metadata, args, 13.5)
        renderer_entries = [
            item
            for item in metadata["pacing_changes"]
            if item.get("by") == "render_cli_demo.py"
        ]
        self.assertEqual(
            [item["kind"] for item in renderer_entries],
            ["idle_gap_cap", "speed_change"],
        )
        self.assertEqual(renderer_entries[1]["switched_at_seconds"], 13.5)
        self.assertEqual(metadata["pacing_changes"][0]["by"], "record_cli_demo.py")

    def test_renderer_pacing_entries_for_slow_from_and_hold_at(self) -> None:
        module = self.load_renderer()
        metadata = {
            "pacing_changes": [
                {"by": "record_cli_demo.py", "kind": "capture_pause", "seconds": 1.0},
            ]
        }
        args = SimpleNamespace(
            max_gap=1.5,
            min_frame=0.08,
            fps=10,
            tail_hold=4.0,
            fast_after="Dispatching",
            speed=6.0,
            slow_from="2. Terminal projection",
            line_seconds=0.1,
            hold_at=["Status: completed=3", "Assurance: full=2.5"],
        )
        module.update_pacing_changes(
            metadata,
            args,
            12.5,
            slow_range=(20.0, 40.0),
            hold_ranges=[(21.0, 24.0), (30.0, 32.5)],
        )
        entries = [
            item
            for item in metadata["pacing_changes"]
            if item.get("by") == "render_cli_demo.py"
        ]
        self.assertEqual(
            [item["kind"] for item in entries],
            ["idle_gap_cap", "speed_change", "slow_from", "hold_at", "hold_at"],
        )
        slow = entries[2]
        self.assertEqual(slow["text"], "2. Terminal projection")
        self.assertEqual(slow["seconds"], 0.1)
        self.assertEqual(
            (slow["from_seconds"], slow["to_seconds"]), (20.0, 40.0)
        )
        self.assertEqual(
            entries[3],
            {
                "by": "render_cli_demo.py",
                "kind": "hold_at",
                "text": "Status: completed",
                "seconds": 3.0,
                "from_seconds": 21.0,
                "to_seconds": 24.0,
            },
        )
        self.assertEqual(
            entries[4],
            {
                "by": "render_cli_demo.py",
                "kind": "hold_at",
                "text": "Assurance: full",
                "seconds": 2.5,
                "from_seconds": 30.0,
                "to_seconds": 32.5,
            },
        )

    def test_renderer_splits_slow_bytes_after_line_feeds(self) -> None:
        module = self.load_renderer()
        data = (
            b"\x1b[31mGate 3 \xe2\x80\x94 Acceptance\x1b[0m\r\n"
            b"\x1b[1mStatus: completed\x1b[0m\n"
            b"tail"
        )
        parts = module.split_after_line_feed(data)
        self.assertEqual(b"".join(parts), data)
        self.assertEqual(
            parts,
            [
                b"\x1b[31mGate 3 \xe2\x80\x94 Acceptance\x1b[0m\r\n",
                b"\x1b[1mStatus: completed\x1b[0m\n",
                b"tail",
            ],
        )
        for part in parts[:-1]:
            self.assertTrue(part.endswith(b"\n"))
        with_trailing_newline = b"a\x1b[2K\r\nb\n"
        self.assertEqual(
            module.split_after_line_feed(with_trailing_newline),
            [b"a\x1b[2K\r\n", b"b\n"],
        )
        self.assertEqual(
            b"".join(module.split_after_line_feed(with_trailing_newline)),
            with_trailing_newline,
        )

    def test_renderer_names_missing_snapshot_and_fast_after(self) -> None:
        module = self.load_renderer()
        warnings = module.replay_warnings(
            [
                ("shown", "/neutral/a.png", float("inf")),
                ("missing", "/neutral/b.png", None),
                ("late", "/neutral/c.png", 3.0),
            ],
            "Dispatching",
            False,
        )
        self.assertEqual(
            warnings,
            [
                "snapshot not written: missing=/neutral/b.png",
                "snapshot not written: late=/neutral/c.png",
                "fast-after text never appeared: Dispatching",
            ],
        )
        self.assertEqual(
            module.replay_warnings(
                [("shown", "/neutral/a.png", float("inf"))], "Dispatching", True
            ),
            [],
        )
        self.assertEqual(
            module.replay_warnings(
                [],
                None,
                True,
                slow_from="missing-slow",
                slow_from_seen=False,
                missing_holds=["Status: completed", "Release gate: pass"],
            ),
            [
                "slow-from text never appeared: missing-slow",
                "hold-at text never appeared: Status: completed",
                "hold-at text never appeared: Release gate: pass",
            ],
        )

    def test_renderer_returns_1_after_warning(self) -> None:
        module = self.load_renderer()
        cast = self.root / "warn.cast.json"
        payload = base64.b64encode(b"screen text\n").decode("ascii")
        cast.write_text(
            json.dumps(
                {
                    "cols": 80,
                    "rows": 10,
                    "complete": True,
                    "events": [[0.0, payload]],
                }
            ),
            encoding="utf-8",
        )
        out = self.root / "warn.gif"

        class FakeScreen:
            def __init__(self, cols, rows):
                self.display = ["screen text"]

        class FakeStream:
            def __init__(self, screen):
                self.screen = screen

            def feed(self, data):
                pass

        class FakeRenderer:
            def __init__(self, cols, rows, args):
                pass

            def draw(self, screen):
                return object()

        fake_pyte = SimpleNamespace(Screen=FakeScreen, ByteStream=FakeStream)
        argv = [
            str(RENDERER),
            "--cast",
            str(cast),
            "--out",
            str(out),
            "--snapshot",
            "never=/neutral/never.png",
            "--fast-after",
            "never-appears",
            "--slow-from",
            "never-slow",
            "--hold-at",
            "Never hold=2",
        ]
        stderr = io.StringIO()
        with (
            mock.patch.object(sys, "argv", argv),
            mock.patch.object(module, "load_render_dependencies", lambda: None),
            mock.patch.object(module, "pyte", fake_pyte),
            mock.patch.object(module, "Renderer", FakeRenderer),
            contextlib.redirect_stderr(stderr),
            contextlib.redirect_stdout(io.StringIO()),
        ):
            code = module.main()
        self.assertEqual(code, 1)
        self.assertIn(
            "snapshot not written: never=/neutral/never.png", stderr.getvalue()
        )
        self.assertIn(
            "fast-after text never appeared: never-appears", stderr.getvalue()
        )
        self.assertIn(
            "slow-from text never appeared: never-slow", stderr.getvalue()
        )
        self.assertIn(
            "hold-at text never appeared: Never hold", stderr.getvalue()
        )
        self.assertFalse(out.exists())

    # --- check_recording.py ------------------------------------------------

    def run_checker(
        self, *args: str, timeout: float = 30
    ) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, str(CHECKER), *args],
            capture_output=True,
            text=True,
            timeout=timeout,
        )

    def finding_lines(self, result: subprocess.CompletedProcess[str]) -> list[str]:
        return [
            line
            for line in result.stdout.splitlines()
            if line.startswith("FINDING ")
        ]

    def test_checker_clean_capture_exits_zero_with_image_note(self) -> None:
        capture = self.root / "clean.cast.json"
        payload = b"\x1b[32msafe transcript only\x1b[0m\ncommandagent> \n"
        capture.write_text(
            json.dumps(
                {"events": [[0.1, base64.b64encode(payload).decode("ascii")]]}
            ),
            encoding="utf-8",
        )
        result = self.run_checker("--capture", str(capture))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("RESULT: no findings", result.stdout)
        self.assertIn("cannot read pictures", result.stdout)
        self.assertIn("every GUI frame", result.stdout)
        self.assertEqual(self.finding_lines(result), [])

    def test_checker_empty_txt_in_folder_is_error(self) -> None:
        folder = self.root / "mixed"
        folder.mkdir()
        (folder / "f0000.txt").write_text(
            "see /home/exampleperson/x\n", encoding="utf-8"
        )
        (folder / "f0001.txt").write_text("", encoding="utf-8")
        result = self.run_checker("--gui-texts", str(folder))
        self.assertEqual(result.returncode, 2)
        self.assertIn("ERROR: gui-texts f0001.txt", result.stdout)
        self.assertTrue(
            any(
                "home-directory" in line and "gui:f0000.txt:1" in line
                for line in self.finding_lines(result)
            ),
            result.stdout,
        )

    def test_checker_empty_capture_is_input_error(self) -> None:
        capture = self.root / "empty.cast.json"
        capture.write_text(json.dumps({"events": []}), encoding="utf-8")
        result = self.run_checker("--capture", str(capture))
        self.assertEqual(result.returncode, 2)
        self.assertIn("ERROR: capture empty.cast.json", result.stdout)

    def test_checker_unread_inputs_exit_2_and_keep_findings(self) -> None:
        cases = [
            ("empty.cast.json", "capture", b""),
            ("bad_utf8.txt", "capture", b"abc\xffdef"),
            ("bad_json.cast.json", "capture", b'{"events": ['),
            ("no_events.cast.json", "capture", b'{"cols": 1}'),
            ("shape.cast.json", "capture", json.dumps({"events": [[0]]}).encode()),
            (
                "b64.cast.json",
                "capture",
                json.dumps({"events": [[0, "!!!"]]}).encode(),
            ),
            ("bad.json", "metadata", b"{bad"),
            ("empty.json", "metadata", b""),
            ("bad_utf8.json", "metadata", b'{"a": "\xff"}'),
        ]
        for index, (name, kind, content) in enumerate(cases):
            with self.subTest(name=name):
                path = self.root / f"{index}-{name}"
                path.write_bytes(content)
                flag = "--capture" if kind == "capture" else "--metadata"
                result = self.run_checker(flag, str(path))
                self.assertEqual(result.returncode, 2, result.stdout)
                self.assertIn(f"ERROR: {kind} {path.name}", result.stdout)

        empty_dir = self.root / "empty-dir"
        empty_dir.mkdir()
        result = self.run_checker("--gui-texts", str(empty_dir))
        self.assertEqual(result.returncode, 2)
        self.assertIn("ERROR: gui-texts empty-dir", result.stdout)

        png_dir = self.root / "png-dir"
        png_dir.mkdir()
        (png_dir / "f0000.txt").write_text("safe text\n", encoding="utf-8")
        (png_dir / "f0001.png").write_bytes(b"png")
        result = self.run_checker("--gui-texts", str(png_dir))
        self.assertEqual(result.returncode, 2)
        self.assertIn("ERROR: gui-texts f0001.png", result.stdout)

        finding_capture = self.root / "finding.cast.json"
        finding_capture.write_text("see /home/exampleperson/x\n", encoding="utf-8")
        empty_capture = self.root / "empty2.cast.json"
        empty_capture.write_text("", encoding="utf-8")
        result = self.run_checker(
            "--capture", str(finding_capture), "--capture", str(empty_capture)
        )
        self.assertEqual(result.returncode, 2)
        self.assertIn("ERROR: capture empty2.cast.json", result.stdout)
        self.assertTrue(
            any("home-directory" in line for line in self.finding_lines(result))
        )

    def test_checker_scans_decoded_json_casts_and_metadata(self) -> None:
        user = getpass.getuser()
        if len(user) < 2:
            self.skipTest("user name too short")
        metadata = self.root / "decoded.json"
        metadata.write_text(
            '{"a": "\\/Users\\/exampleperson\\/one", '
            '"b": "\\u002fhome\\u002fexampleperson\\u002ftwo", '
            '"owner": "line\\n' + user + '", '
            '"tabbed": "x\\t' + user + '"}',
            encoding="utf-8",
        )
        result = self.run_checker("--metadata", str(metadata))
        self.assertEqual(result.returncode, 1, result.stdout)
        lines = self.finding_lines(result)
        home_decoded = [
            line
            for line in lines
            if "home-directory" in line and "decoded.json#decoded" in line
        ]
        self.assertGreaterEqual(len(home_decoded), 2, lines)
        self.assertTrue(
            any("user-name" in line and "decoded.json#decoded" in line for line in lines),
            lines,
        )
        self.assertNotIn("exampleperson", result.stdout)

        encoded = base64.b64encode(b"safe output\n").decode("ascii")
        cast = self.root / "fields.cast.json"
        cast.write_text(
            '{"cols": 100, "rows": 28, '
            '"workdir": "\\/Users\\/exampleperson\\/w", '
            '"command": ["bin", "\\u002fhome\\u002fexampleperson\\u002fc"], '
            '"events": [[0.0, "' + encoded + '"]]}',
            encoding="utf-8",
        )
        result = self.run_checker("--capture", str(cast))
        self.assertEqual(result.returncode, 1, result.stdout)
        fields = [
            line
            for line in self.finding_lines(result)
            if "home-directory" in line and "fields.cast.json#fields" in line
        ]
        self.assertGreaterEqual(len(fields), 2, result.stdout)
        self.assertNotIn("exampleperson", result.stdout)

    def test_checker_reports_home_directory_across_line_wrap(self) -> None:
        text = self.root / "home.txt"
        value = "".join(["example", "person"])
        text.write_text(
            "first line\nsee /Us" + "ers/" + value[:6] + "\n   " + value[6:] + "\n",
            encoding="utf-8",
        )
        result = self.run_checker("--capture", str(text))
        self.assertEqual(result.returncode, 1)
        lines = self.finding_lines(result)
        self.assertTrue(
            any("home-directory" in line and "home.txt:2" in line for line in lines),
            lines,
        )
        self.assertNotIn(value, "\n".join(lines))

    def test_checker_reports_home_path_over_four_lines(self) -> None:
        text = self.root / "four.txt"
        text.write_text("/U\nse\nrs/\nexampleperson/work\n", encoding="utf-8")
        result = self.run_checker("--capture", str(text))
        self.assertEqual(result.returncode, 1)
        lines = self.finding_lines(result)
        self.assertTrue(
            any("home-directory" in line and "four.txt:1" in line for line in lines),
            lines,
        )
        self.assertNotIn("exampleperson", result.stdout)

    def test_checker_reports_485_char_jwt_wrapped_at_98_columns(self) -> None:
        token = (
            "eyJ" + "a" * 350 + "." + "b" * 60 + "." + "c" * 70
        )
        self.assertEqual(len(token), 485)
        lines = [token[i : i + 98] for i in range(0, len(token), 98)]
        self.assertGreater(len(lines), 3)
        text = self.root / "wrapped-jwt.txt"
        text.write_text("\n".join(lines) + "\n", encoding="utf-8")
        result = self.run_checker("--capture", str(text))
        self.assertEqual(result.returncode, 1, result.stdout)
        findings = self.finding_lines(result)
        self.assertTrue(
            any("key-shape:jwt" in line and "wrapped-jwt.txt:1" in line for line in findings),
            findings,
        )
        self.assertNotIn(token, result.stdout)

    def test_checker_stays_fast_for_20000_lines(self) -> None:
        lines = [
            f"{index:05d} neutral value 1234567890" for index in range(20000)
        ]
        decoded = ("\n".join(lines) + "\n").encode("ascii")
        events = []
        for index in range(0, len(decoded), 1024):
            event = decoded[index : index + 1024]
            events.append(
                [
                    round(index / 1024 * 0.01, 4),
                    base64.b64encode(event).decode("ascii"),
                ]
            )
        self.assertTrue(
            all(len(base64.b64decode(item[1])) <= 1024 for item in events)
        )
        self.assertTrue(
            any(len(base64.b64decode(item[1])) == 1024 for item in events)
        )
        cast = self.root / "big.cast.json"
        cast.write_text(
            json.dumps(
                {
                    "cols": 100,
                    "rows": 28,
                    "command": ["bin"],
                    "workdir": "/neutral/work",
                    "events": events,
                }
            ),
            encoding="utf-8",
        )
        started = time.monotonic()
        result = self.run_checker("--capture", str(cast), timeout=15)
        elapsed = time.monotonic() - started
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertLess(elapsed, 5.0)

    def test_checker_bounds_url_scheme(self) -> None:
        good = self.root / "url-good.txt"
        good.write_text("http" + "://user:pass@example.invalid\n", encoding="utf-8")
        result = self.run_checker("--capture", str(good))
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertTrue(
            any(
                "key-shape:url-userinfo" in line and "url-good.txt:1" in line
                for line in self.finding_lines(result)
            ),
            result.stdout,
        )
        self.assertNotIn("user:pass", result.stdout)
        bad = self.root / "url-bad.txt"
        long_scheme = "a" + "b" * 25
        bad.write_text(
            long_scheme + "://user:pass@example.invalid\n", encoding="utf-8"
        )
        result = self.run_checker("--capture", str(bad))
        self.assertEqual(result.returncode, 0, result.stdout)

    def test_checker_names_next_to_japanese_text(self) -> None:
        cases: list[tuple[str, str]] = []
        user = getpass.getuser()
        if len(user) >= 2:
            cases.append(("user-name", user))
        host = socket.gethostname().strip()
        if len(host) >= 3:
            cases.append(("host-name", host))
        shapes = make_fake_shapes()
        by_kind: dict[str, list[str]] = {}
        for kind, value, _ in shapes:
            by_kind.setdefault(kind, []).append(value)
        cases.append(("key-shape:sk-prefix", by_kind["key-shape:sk-prefix"][0]))
        cases.append(("key-shape:bearer-token", by_kind["key-shape:bearer-token"][0]))
        upper = next(
            value
            for value in by_kind["key-shape:credential-assignment"]
            if value.startswith("OPENAI")
        )
        cases.append(("key-shape:credential-assignment", upper))
        for index, (kind, value) in enumerate(cases):
            for side, rendered in (("before", "あ" + value), ("after", value + "い")):
                with self.subTest(kind=kind, side=side):
                    name = f"kana-{index}-{side}.txt"
                    path = self.root / name
                    path.write_text(rendered + "\n", encoding="utf-8")
                    result = self.run_checker("--capture", str(path))
                    self.assertEqual(result.returncode, 1, result.stdout)
                    self.assertTrue(
                        any(
                            kind in line and f"{name}:1" in line
                            for line in self.finding_lines(result)
                        ),
                        result.stdout,
                    )
                    self.assertNotIn(value, result.stdout)

    def test_checker_uppercase_credential_wrap_is_not_limited_to_8(self) -> None:
        text = self.root / "upper-wrap.txt"
        text.write_text("OPENAI_API_KEY=ab\ncdefghij12345\n", encoding="utf-8")
        result = self.run_checker("--capture", str(text))
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertTrue(
            any(
                "key-shape:credential-assignment" in line
                and "upper-wrap.txt:1" in line
                for line in self.finding_lines(result)
            ),
            result.stdout,
        )

    def test_checker_reports_match_longer_than_window(self) -> None:
        chunks = ["a" * 100 for _ in range(50)]
        text = self.root / "long-value.txt"
        text.write_text(
            "OPENAI_API_KEY=abc\n" + "\n".join(chunks) + "\n",
            encoding="utf-8",
        )
        result = self.run_checker("--capture", str(text))
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertTrue(
            any(
                "key-shape:credential-assignment" in line
                and "long-value.txt:1" in line
                for line in self.finding_lines(result)
            ),
            result.stdout,
        )

    def test_checker_reads_cast_with_bom(self) -> None:
        payload = b"see /home/exampleperson/x\n"
        document = json.dumps(
            {
                "cols": 100,
                "rows": 28,
                "events": [[0.0, base64.b64encode(payload).decode("ascii")]],
            }
        )
        cast = self.root / "bom.cast.json"
        cast.write_text("\ufeff" + document, encoding="utf-8")
        result = self.run_checker("--capture", str(cast))
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertTrue(
            any(
                "home-directory" in line and "bom.cast.json:1" in line
                for line in self.finding_lines(result)
            ),
            result.stdout,
        )
        self.assertNotIn("exampleperson", result.stdout)

    def test_checker_reports_user_name_across_line_wrap(self) -> None:
        user = getpass.getuser()
        if len(user) < 2 or user.lower() in "probe.txt":
            self.skipTest("user name too short or matches the fixture name")
        text = self.root / "probe.txt"
        wrapped = user[:1] + "\n   " + user[1:]
        text.write_text(f"owner: {wrapped}\n", encoding="utf-8")
        result = self.run_checker("--capture", str(text))
        self.assertEqual(result.returncode, 1)
        lines = self.finding_lines(result)
        matched = [line for line in lines if "user-name" in line]
        self.assertTrue(matched, lines)
        self.assertTrue(any("probe.txt:1" in line for line in matched), matched)
        self.assertNotIn(user, "\n".join(matched).replace("user-name", ""))

    def test_checker_reports_host_name_across_line_wrap(self) -> None:
        host = socket.gethostname().strip()
        if len(host) < 3 or host.lower() in "probe.txt":
            self.skipTest("host name too short or matches the fixture name")
        text = self.root / "probe.txt"
        wrapped = host[:2] + "\n  " + host[2:]
        text.write_text(f"node: {wrapped}\n", encoding="utf-8")
        result = self.run_checker("--capture", str(text))
        self.assertEqual(result.returncode, 1)
        lines = self.finding_lines(result)
        matched = [line for line in lines if "host-name" in line]
        self.assertTrue(matched, lines)
        self.assertTrue(any("probe.txt:1" in line for line in matched), matched)
        self.assertNotIn(host, "\n".join(matched).replace("host-name", ""))

    def test_checker_reports_each_key_and_token_shape(self) -> None:
        shapes = make_fake_shapes()
        self.assertGreater(len(shapes), 10)
        for index, (kind, value, wrapped) in enumerate(shapes):
            with self.subTest(index=index, kind=kind):
                text = self.root / f"shape-{index}.txt"
                rendered = value[:8] + "\n   " + value[8:] if wrapped else value
                text.write_text(f"first line\n{rendered}\n", encoding="utf-8")
                result = self.run_checker("--capture", str(text))
                self.assertEqual(result.returncode, 1, result.stdout)
                lines = self.finding_lines(result)
                matched = [line for line in lines if kind in line]
                self.assertTrue(matched, lines)
                self.assertTrue(any(":2" in line for line in matched), matched)
                self.assertNotIn(value, result.stdout)
                self.assertNotIn(value, result.stderr)

    def test_checker_ignores_bare_lowercase_key(self) -> None:
        text = self.root / "bare-key.txt"
        text.write_text(
            "sort(key=operator.itemgetter(1))\nCache key: deadbeefcafe\n",
            encoding="utf-8",
        )
        result = self.run_checker("--capture", str(text))
        self.assertEqual(result.returncode, 0, result.stdout)

    def test_checker_credential_names_case_forms(self) -> None:
        value = "".join(["madeup", "value", "1234567"])
        self.assertEqual(len(value), 18)
        found_forms = [
            "Password: ",
            "Token: ",
            "Secret: ",
            "Passwd: ",
            "TOKEN=",
            "PASSWORD=",
            "SECRET=",
            '"apiKey": "',
            "ApiKey=",
            "Api_Key=",
            "accessToken: ",
            "clientSecret=",
            "X-Auth-Token: ",
            "password: ",
            "api_key=",
            "DB_PASSWORD=",
            "GITHUB_TOKEN=",
            "X-Api-Key: ",
        ]
        for index, form in enumerate(found_forms):
            with self.subTest(form=form):
                closing = '"' if form == '"apiKey": "' else ""
                text = self.root / f"cred-{index}.txt"
                text.write_text(
                    form + value + closing + "\n", encoding="utf-8"
                )
                result = self.run_checker("--capture", str(text))
                self.assertEqual(result.returncode, 1, result.stdout)
                self.assertTrue(
                    any(
                        "key-shape:credential-assignment" in line
                        and f"cred-{index}.txt:1" in line
                        for line in self.finding_lines(result)
                    ),
                    result.stdout,
                )
                self.assertNotIn(value, result.stdout)
                self.assertNotIn(value, result.stderr)
        clean = self.root / "cred-clean.txt"
        clean.write_text(
            "sort(key=operator.itemgetter(1))\nCache key: deadbeefcafe\n",
            encoding="utf-8",
        )
        result = self.run_checker("--capture", str(clean))
        self.assertEqual(result.returncode, 0, result.stdout)

    def test_checker_lowercase_wrap_requires_8_chars_on_start_line(self) -> None:
        text = self.root / "lower-wrap.txt"
        text.write_text("password: ab\ncdefghij\n", encoding="utf-8")
        result = self.run_checker("--capture", str(text))
        self.assertEqual(result.returncode, 0, result.stdout)

    def test_checker_reports_json_lowercase_credential_and_clean_metadata(self) -> None:
        value = "".join(["madeup", "secret", "12345"])
        escaped = self.root / "escaped.json"
        escaped.write_text(
            '{"pass\\u0077ord": "' + value + '"}', encoding="utf-8"
        )
        result = self.run_checker("--metadata", str(escaped))
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertTrue(
            any(
                "key-shape:credential-assignment" in line
                and "escaped.json#decoded" in line
                for line in self.finding_lines(result)
            ),
            result.stdout,
        )
        self.assertNotIn(value, result.stdout)

        clean = self.root / "clean-metadata.json"
        clean.write_text(
            json.dumps(
                {
                    "schema_version": "commandagent.demo.recording/v1",
                    "kind": "gui",
                    "start_options": ["--model", "madeup-model"],
                    "recorder_options": {"base": "http://127.0.0.1:4173"},
                    "delegated_run_arguments": "not shown by the product",
                    "tool_scope": "read, write",
                    "tool_scope_granted_tools": "not shown by the product",
                    "api_key_env": "not shown by the product",
                    "field_sources": {"start_options": "recorder"},
                    "pacing_changes": [
                        {"by": "record_gui_demo.mjs", "kind": "frame_hold", "seconds": 2.5}
                    ],
                }
            ),
            encoding="utf-8",
        )
        result = self.run_checker("--metadata", str(clean))
        self.assertEqual(result.returncode, 0, result.stdout)

    def test_checker_scans_osc_titles_and_link_targets(self) -> None:
        payload = (
            b"\x1b]0;title /Users/exampleperson/x\x07"
            b"hello\x1b]8;;http://user:pass@example.invalid/link\x07link\x1b]8;;\x07\n"
        )
        capture = self.root / "osc.cast.json"
        capture.write_text(
            json.dumps(
                {"events": [[0.0, base64.b64encode(payload).decode("ascii")]]}
            ),
            encoding="utf-8",
        )
        result = self.run_checker("--capture", str(capture))
        self.assertEqual(result.returncode, 1, result.stdout)
        lines = self.finding_lines(result)
        osc_lines = [line for line in lines if "osc.cast.json#osc" in line]
        self.assertTrue(
            any("home-directory" in line and "osc.cast.json#osc:1" in line for line in osc_lines),
            osc_lines,
        )
        self.assertTrue(
            any(
                "key-shape:url-userinfo" in line and "osc.cast.json#osc:2" in line
                for line in osc_lines
            ),
            osc_lines,
        )
        self.assertNotIn("exampleperson", result.stdout)
        self.assertNotIn("user:pass", result.stdout)

    def test_checker_strips_colour_codes_inside_values(self) -> None:
        payload = b"see /ho\x1b[31mme/exampleperson/work\n"
        capture = self.root / "colour.cast.json"
        capture.write_text(
            json.dumps(
                {"events": [[0.0, base64.b64encode(payload).decode("ascii")]]}
            ),
            encoding="utf-8",
        )
        result = self.run_checker("--capture", str(capture))
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertTrue(
            any(
                "home-directory" in line and "colour.cast.json:1" in line
                for line in self.finding_lines(result)
            ),
            result.stdout,
        )
        self.assertNotIn("exampleperson", result.stdout)

    def test_checker_scans_gui_page_texts_and_metadata(self) -> None:
        gui_dir = self.root / "gui-texts"
        gui_dir.mkdir()
        value = "".join(["metadata", "home", "person"])
        (gui_dir / "f0000.txt").write_text(
            f"page text\n/home/{value}\n", encoding="utf-8"
        )
        key_value = next(
            value
            for kind, value, _ in make_fake_shapes()
            if kind == "key-shape:github-token"
        )
        metadata = self.root / "metadata.json"
        metadata.write_text(
            json.dumps({"note": f"value {key_value}"}), encoding="utf-8"
        )
        result = self.run_checker(
            "--gui-texts", str(gui_dir), "--metadata", str(metadata)
        )
        self.assertEqual(result.returncode, 1)
        lines = self.finding_lines(result)
        self.assertTrue(
            any("home-directory" in line and "gui:f0000.txt:2" in line for line in lines),
            lines,
        )
        self.assertTrue(
            any(
                "key-shape:github-token" in line and "metadata:metadata.json:1" in line
                for line in lines
            ),
            lines,
        )
        self.assertNotIn(value, result.stdout)
        self.assertNotIn(key_value, result.stdout)

    def test_checker_nothing_to_read_without_inputs(self) -> None:
        result = self.run_checker()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("NOTHING TO READ", result.stdout)


if __name__ == "__main__":
    unittest.main()
