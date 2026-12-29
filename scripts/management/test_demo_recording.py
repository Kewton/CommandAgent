#!/usr/bin/env python3
"""Tests for the demo recorders, renderer helper and recording checker."""

from __future__ import annotations

import base64
import getpass
import json
import os
import socket
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
RECORDER = ROOT / "scripts" / "demo" / "record_cli_demo.py"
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


def make_fake_shapes() -> dict[str, str]:
    join = "".join
    return {
        "key-shape:sk-prefix": join(["sk", "-", "syntheticmockvalue", "abcdefgh"]),
        "key-shape:github-token": join(["ghp", "_", "a" * 36]),
        "key-shape:aws-access-key": join(["AKIA", "IOSFODNN7EXAMPLE"]),
        "key-shape:google-api-key": join(["AI", "za", "abcdefghij" * 3]),
        "key-shape:slack-token": join(["xox", "b-", "1234567890abcdef"]),
        "key-shape:bearer-token": join(["Bea", "rer ", "abcdefghijklmnop"]),
        "key-shape:private-key-block": join(
            ["-----", "BEGIN RSA ", "PRIVATE KEY-----"]
        ),
        "key-shape:credential-assignment": join(
            ["OPENAI_API", "_KEY=", "notarealvalue123456"]
        ),
        "key-shape:jwt": join(
            [
                "eyJ",
                "hbGciOiJIUzI1NiJ9",
                ".",
                "eyJzdWIiOiIxMjM0NTY3ODkwIn0",
                ".",
                "signatureabcdefghij",
            ]
        ),
        "key-shape:url-userinfo": join(
            ["http", "://", "user", ":", "pass", "@example.invalid"]
        ),
    }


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
        attempt: str = "1",
        max_seconds: str = "6",
        extra_args: list[str] | None = None,
        extra_env: dict[str, str] | None = None,
        home: Path | None = None,
        state: Path | None = None,
        dirs: dict[str, Path] | None = None,
        timeout: float = 20,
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
            "--attempt",
            attempt,
            "--out",
            str(dirs["cast"]),
            "--type-delay",
            "0",
            "--startup-pause",
            "0",
            "--read-seconds",
            "0",
            "--end-pause",
            "0",
            "--max-seconds",
            max_seconds,
        ]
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
        self.assertEqual(sum(1 for line in lines if line == "answer:y"), 1)
        self.assertNotIn("answer:/confirm sha256:abc", lines)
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
        self.assertEqual(metadata["field_sources"]["model"], "product")
        self.assertEqual(metadata["field_sources"]["attempt"], "recorder")
        self.assertEqual(
            metadata["pacing_changes"][0]["kind"], "capture_pause"
        )
        self.assertIn("--model", metadata["start_options"])

    def test_card_request_mismatch_does_not_type_y(self) -> None:
        result, dirs, standin = self.run_recorder(mode="mismatch", max_seconds="3")
        self.assertNotEqual(result.returncode, 0)
        lines = self.log_lines(standin)
        self.assertFalse(any(line.startswith("answer:") for line in lines), lines)
        metadata = self.read_json(dirs["metadata"])
        self.assertFalse(metadata["complete"])
        self.assertEqual(metadata["end_reason"], "card_request_mismatch")
        cast = self.read_json(dirs["cast"])
        self.assertFalse(cast["complete"])

    def test_no_card_is_incomplete_and_types_no_y(self) -> None:
        result, dirs, standin = self.run_recorder(mode="no_card", max_seconds="1.0")
        self.assertNotEqual(result.returncode, 0)
        lines = self.log_lines(standin)
        self.assertIn("goal:Create a CLI --pattern filter command", lines)
        self.assertFalse(any("y" == line for line in lines), lines)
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
        self.assertEqual(sum(1 for line in self.log_lines(standin) if line == "answer:y"), 1)

    def test_time_limit_marks_capture_incomplete_and_fails(self) -> None:
        result, dirs, standin = self.run_recorder(mode="slow", max_seconds="1.0")
        self.assertNotEqual(result.returncode, 0)
        lines = self.log_lines(standin)
        self.assertEqual(sum(1 for line in lines if line == "answer:y"), 1)
        metadata = self.read_json(dirs["metadata"])
        self.assertFalse(metadata["complete"])
        self.assertEqual(metadata["end_reason"], "max_seconds")
        cast = self.read_json(dirs["cast"])
        self.assertFalse(cast["complete"])
        self.assertTrue(dirs["cast"].is_file())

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

    # --- check_recording.py ------------------------------------------------

    def run_checker(self, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, str(CHECKER), *args],
            capture_output=True,
            text=True,
            timeout=20,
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

    def test_checker_empty_capture_is_not_success(self) -> None:
        capture = self.root / "empty.cast.json"
        capture.write_text(json.dumps({"events": []}), encoding="utf-8")
        result = self.run_checker("--capture", str(capture))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("NOTHING TO READ", result.stdout)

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
        self.assertGreater(len(shapes), 5)
        for index, (kind, value) in enumerate(shapes.items()):
            with self.subTest(kind=kind):
                text = self.root / f"shape-{index}.txt"
                if kind == "key-shape:sk-prefix":
                    rendered = value[:8] + "\n   " + value[8:]
                else:
                    rendered = value
                text.write_text(f"first line\n{rendered}\n", encoding="utf-8")
                result = self.run_checker("--capture", str(text))
                self.assertEqual(result.returncode, 1, result.stdout)
                lines = self.finding_lines(result)
                matched = [line for line in lines if kind in line]
                self.assertTrue(matched, lines)
                self.assertTrue(any(":2" in line for line in matched), matched)
                self.assertNotIn(value, result.stdout)
                self.assertNotIn(value, result.stderr)

    def test_checker_scans_gui_page_texts_and_metadata(self) -> None:
        gui_dir = self.root / "gui-texts"
        gui_dir.mkdir()
        value = "".join(["metadata", "home", "person"])
        (gui_dir / "f0000.txt").write_text(
            f"page text\n/home/{value}\n", encoding="utf-8"
        )
        key_value = make_fake_shapes()["key-shape:github-token"]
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
