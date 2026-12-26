#!/usr/bin/env python3
"""Tests for the acceptance scrub changed-file selection script."""

from __future__ import annotations

import hashlib
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPT = REPO_ROOT / "scripts" / "scrub_changed_files.sh"
ZERO_SHA = "0" * 40
MISSING_SHA = "deadbeef" * 5


def git_env() -> dict[str, str]:
    env = os.environ.copy()
    env.update(
        {
            "GIT_AUTHOR_NAME": "Test",
            "GIT_AUTHOR_EMAIL": "test@example.com",
            "GIT_COMMITTER_NAME": "Test",
            "GIT_COMMITTER_EMAIL": "test@example.com",
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_CONFIG_NOSYSTEM": "1",
        }
    )
    return env


def git(root: Path, *args: str) -> str:
    result = subprocess.run(
        ["git", "-C", str(root), *args],
        capture_output=True,
        text=True,
        check=True,
        env=git_env(),
    )
    return result.stdout.strip()


def init_repo(root: Path) -> None:
    git(root, "init", "-q", "-b", "main")


def commit(root: Path, files: dict[str, str], message: str) -> str:
    for name, content in files.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")
    git(root, "add", "-A")
    git(root, "commit", "-q", "-m", message)
    return git(root, "rev-parse", "HEAD")


def remove_file(root: Path, name: str, message: str) -> str:
    (root / name).unlink()
    git(root, "add", "-A")
    git(root, "commit", "-q", "-m", message)
    return git(root, "rev-parse", "HEAD")


def run_script(
    root: Path,
    *,
    event: str,
    base: str,
    head: str,
    default_branch: str = "main",
    allow: Path | None = None,
    script: Path = SCRIPT,
) -> subprocess.CompletedProcess[str]:
    env = os.environ.copy()
    env.update(
        {
            "EVENT_NAME": event,
            "BASE_SHA": base,
            "HEAD_SHA": head,
            "DEFAULT_BRANCH": default_branch,
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_CONFIG_NOSYSTEM": "1",
        }
    )
    command = ["bash", str(script)]
    if allow is not None:
        command.extend(["--allow-fingerprints", str(allow)])
    return subprocess.run(
        command,
        cwd=root,
        env=env,
        capture_output=True,
        text=True,
    )


class ScrubChangedFilesTests(unittest.TestCase):
    def test_push_range_includes_file_changed_two_commits_back(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            init_repo(root)
            base = commit(root, {"base.txt": "base\n"}, "base")
            commit(root, {"old.txt": "old\n"}, "old")
            commit(root, {"middle.txt": "middle\n"}, "middle")
            head = commit(root, {"new.txt": "new\n"}, "new")
            result = run_script(root, event="push", base=base, head=head)
            self.assertEqual(result.returncode, 0, result.stderr)
            lines = result.stdout.splitlines()
            self.assertIn("checked old.txt", lines)
            self.assertIn("checked middle.txt", lines)
            self.assertIn("checked new.txt", lines)
            self.assertIn("checked files: 3", lines)

    def test_deleted_file_is_skipped_but_counted(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            init_repo(root)
            base = commit(
                root,
                {"keep.txt": "keep\n", "gone.txt": "gone\n"},
                "base",
            )
            (root / "keep.txt").write_text("changed\n", encoding="utf-8")
            git(root, "add", "-A")
            git(root, "commit", "-q", "-m", "change keep")
            head = remove_file(root, "gone.txt", "remove gone")
            result = run_script(root, event="push", base=base, head=head)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("checked keep.txt", result.stdout.splitlines())
            self.assertNotIn("gone.txt", result.stdout)
            self.assertIn("deleted files skipped: 1", result.stdout)
            self.assertIn("checked files: 1", result.stdout)

    def test_failure_to_compute_the_list_fails(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            init_repo(root)
            head = commit(root, {"base.txt": "base\n"}, "base")
            cases = [
                ("push", "f" * 40, head),
                ("pull_request", MISSING_SHA, head),
                ("unknown_event", head, head),
            ]
            for event, base, target in cases:
                with self.subTest(event=event):
                    result = run_script(
                        root, event=event, base=base, head=target
                    )
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(
                        "could not list the files", result.stderr
                    )
                    self.assertNotIn("no changed files", result.stdout)

    def test_unsupported_event_fails(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            init_repo(root)
            head = commit(root, {"base.txt": "base\n"}, "base")
            for event in ("pull_request_target", "workflow_dispatch"):
                with self.subTest(event=event):
                    result = run_script(
                        root, event=event, base=head, head=head
                    )
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("unsupported event", result.stderr)
                    self.assertNotIn("no changed files", result.stdout)

    def test_no_changed_files_is_distinct_from_list_failure(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            init_repo(root)
            head = commit(root, {"base.txt": "base\n"}, "base")
            result = run_script(root, event="push", base=head, head=head)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("no changed files", result.stdout)
            self.assertIn("checked files: 0", result.stdout)
            self.assertNotIn("could not list the files", result.stderr)

    def test_pull_request_merge_commit_uses_first_parent_when_base_moved(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            init_repo(root)
            commit(root, {"base.txt": "base\n"}, "base")
            git(root, "checkout", "-q", "-b", "feature")
            commit(root, {"feature-old.txt": "old\n"}, "feature old")
            commit(root, {"feature-new.txt": "new\n"}, "feature new")
            git(root, "checkout", "-q", "main")
            commit(root, {"main-only.txt": "main\n"}, "main only")
            git(root, "merge", "--no-ff", "-m", "merge feature", "feature")
            merge_head = git(root, "rev-parse", "HEAD")
            result = run_script(
                root, event="pull_request", base="", head=merge_head
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            lines = result.stdout.splitlines()
            self.assertIn("checked feature-old.txt", lines)
            self.assertIn("checked feature-new.txt", lines)
            self.assertNotIn("checked main-only.txt", lines)
            self.assertIn("checked files: 2", lines)

    def test_pull_request_one_parent_head_fails(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            init_repo(root)
            head = commit(root, {"base.txt": "base\n"}, "base")
            result = run_script(
                root, event="pull_request", base="", head=head
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("could not list the files", result.stderr)
            self.assertIn("HEAD is not a merge commit", result.stderr)
            self.assertNotIn("no changed files", result.stdout)

    def test_new_branch_push_falls_back_to_default_branch_merge_base(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            init_repo(root)
            commit(root, {"base.txt": "base\n"}, "base")
            git(root, "checkout", "-q", "-b", "feature")
            commit(root, {"first.txt": "one\n"}, "first")
            head = commit(root, {"second.txt": "two\n"}, "second")
            result = run_script(
                root, event="push", base=ZERO_SHA, head=head
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            lines = result.stdout.splitlines()
            self.assertIn("checked first.txt", lines)
            self.assertIn("checked second.txt", lines)

    def test_new_branch_with_merge_base_at_head_is_no_changes(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            init_repo(root)
            head = commit(root, {"base.txt": "base\n"}, "base")
            git(root, "checkout", "-q", "-b", "feature")
            result = run_script(
                root, event="push", base=ZERO_SHA, head=head
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("no changed files", result.stdout)

    def test_missing_nonzero_before_with_merge_base_at_head_fails(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            init_repo(root)
            head = commit(root, {"base.txt": "base\n"}, "base")
            result = run_script(
                root, event="push", base=MISSING_SHA, head=head
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("could not list the files", result.stderr)
            self.assertNotIn("no changed files", result.stdout)

    def test_missing_nonzero_before_falls_back_to_merge_base(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            init_repo(root)
            commit(root, {"base.txt": "base\n"}, "base")
            git(root, "checkout", "-q", "-b", "feature")
            head = commit(root, {"feature.txt": "feature\n"}, "feature")
            result = run_script(
                root, event="push", base=MISSING_SHA, head=head
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("checked feature.txt", result.stdout.splitlines())

    def test_checked_path_with_newline_and_marker_stays_on_one_line(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            init_repo(root)
            base = commit(root, {"base.txt": "base\n"}, "base")
            weird = "weird\n::error::path.txt"
            head = commit(root, {weird: "x\n"}, "weird name")
            result = run_script(root, event="push", base=base, head=head)
            self.assertEqual(result.returncode, 0, result.stderr)
            lines = result.stdout.splitlines()
            self.assertFalse(
                any(line.lstrip().startswith("::") for line in lines)
            )
            self.assertNotIn("##[", result.stdout)
            self.assertIn(
                "checked weird\\x0a\\x3a\\x3aerror\\x3a\\x3apath.txt", lines
            )

    def test_path_escaping_covers_special_names_for_all_output_lines(self) -> None:
        token = "sk-" + "abcdefghijklmnop"
        names = [
            " leading-space.txt",
            "with space.txt",
            "new\nline.txt",
            "::error::name.txt",
            "##[group]name.txt",
            "日本語.txt",
            "ctrl\x01name.txt",
        ]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            init_repo(root)
            base = commit(root, {"base.txt": "base\n"}, "base")
            head = commit(
                root,
                {name: token + "\n" for name in names},
                "special names",
            )
            result = run_script(root, event="push", base=base, head=head)
            self.assertEqual(result.returncode, 1, result.stderr)
            combined = result.stdout + result.stderr
            for line in combined.splitlines():
                self.assertFalse(line.lstrip().startswith("::"), line)
                self.assertNotIn("##[", line)
            self.assertIn("checked \\x20leading-space.txt", result.stdout)
            self.assertIn("checked with\\x20space.txt", result.stdout)
            self.assertIn("checked new\\x0aline.txt", result.stdout)
            self.assertIn(
                "checked \\x3a\\x3aerror\\x3a\\x3aname.txt", result.stdout
            )
            self.assertIn(
                "checked \\x23\\x23\\x5bgroup\\x5dname.txt", result.stdout
            )
            self.assertIn(
                "checked \\xe6\\x97\\xa5\\xe6\\x9c\\xac\\xe8\\xaa\\x9e.txt",
                result.stdout,
            )
            self.assertIn("checked ctrl\\x01name.txt", result.stdout)
            self.assertIn(f"findings: {len(names)}", result.stdout)
            self.assertIn(
                "finding \\x3a\\x3aerror\\x3a\\x3aname.txt\t1\tsecret_value",
                result.stdout.splitlines(),
            )
            self.assertNotIn(token, combined)

    def test_missing_changed_path_error_escapes_path(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            init_repo(root)
            base = commit(root, {"base.txt": "base\n"}, "base")
            weird = "missing\n::error ##[.txt"
            head = commit(root, {weird: "x\n"}, "weird missing")
            (root / weird).unlink()
            result = run_script(root, event="push", base=base, head=head)
            self.assertNotEqual(result.returncode, 0)
            for line in result.stderr.splitlines():
                self.assertFalse(line.lstrip().startswith("::"), line)
                self.assertNotIn("##[", line)
            self.assertIn(
                "missing changed path: "
                "missing\\x0a\\x3a\\x3aerror\\x20\\x23\\x23\\x5b.txt",
                result.stderr,
            )

    def test_findings_fail_the_step(self) -> None:
        token = "sk-" + "abcdefghijklmnop"
        digest = hashlib.sha256(token.encode("utf-8")).hexdigest()
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            init_repo(root)
            base = commit(root, {"base.txt": "base\n"}, "base")
            head = commit(root, {"secret.txt": token + "\n"}, "secret")
            result = run_script(root, event="push", base=base, head=head)
            self.assertEqual(result.returncode, 1, result.stderr)
            self.assertIn(
                "finding secret.txt\t1\tsecret_value",
                result.stdout.splitlines(),
            )
            self.assertIn("findings: 1", result.stdout)
            self.assertNotIn(token, result.stdout)
            self.assertNotIn(token, result.stderr)
            self.assertNotIn("…", result.stdout)
            allow = root / "allow.sha256"
            allow.write_text(
                f"secret_value {digest} test value\n", encoding="utf-8"
            )
            allowed = run_script(
                root, event="push", base=base, head=head, allow=allow
            )
            self.assertEqual(allowed.returncode, 0, allowed.stderr)
            self.assertIn("findings: 0", allowed.stdout)
            self.assertNotIn("secret_value", allowed.stdout)

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            init_repo(root)
            base = commit(root, {"base.txt": "base\n"}, "base")
            weird = "w\n::error::x.txt"
            head = commit(root, {weird: token + "\n"}, "weird secret")
            result = run_script(root, event="push", base=base, head=head)
            self.assertEqual(result.returncode, 1, result.stderr)
            lines = result.stdout.splitlines()
            self.assertFalse(
                any(line.lstrip().startswith("::") for line in lines)
            )
            self.assertNotIn("##[", result.stdout)
            self.assertIn("findings: 1", result.stdout)
            self.assertIn(
                "finding w\\x0a\\x3a\\x3aerror\\x3a\\x3ax.txt", result.stdout
            )
            self.assertIn("secret_value", result.stdout)
            self.assertNotIn(token, result.stdout)

    def test_missing_changed_path_fails(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            init_repo(root)
            base = commit(root, {"a.txt": "one\n"}, "base")
            head = commit(root, {"a.txt": "changed\n"}, "change")
            (root / "a.txt").unlink()
            result = run_script(root, event="push", base=base, head=head)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("missing changed path", result.stderr)

    def test_pull_request_rename_case_reads_the_renamed_file(self) -> None:
        token = "sk-" + "abcdefghijklmnop"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            init_repo(root)
            commit(root, {"a.txt": "one\n"}, "base")
            git(root, "checkout", "-q", "-b", "feature")
            commit(root, {"a.txt": token + "\n"}, "pr change")
            git(root, "checkout", "-q", "main")
            git(root, "mv", "a.txt", "b.txt")
            git(root, "commit", "-q", "-m", "rename")
            git(root, "merge", "--no-ff", "-m", "merge feature", "feature")
            merge_head = git(root, "rev-parse", "HEAD")
            result = run_script(
                root, event="pull_request", base="", head=merge_head
            )
            self.assertEqual(result.returncode, 1, result.stderr)
            lines = result.stdout.splitlines()
            self.assertIn("checked b.txt", lines)
            self.assertFalse(any("checked a.txt" in line for line in lines))
            self.assertIn("findings: 1", result.stdout)
            self.assertIn(
                "finding b.txt\t1\tsecret_value", lines
            )

    def test_dangling_symlink_fails(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            init_repo(root)
            base = commit(root, {"base.txt": "base\n"}, "base")
            (root / "link").symlink_to("missing-target")
            git(root, "add", "-A")
            git(root, "commit", "-q", "-m", "link")
            head = git(root, "rev-parse", "HEAD")
            result = run_script(root, event="push", base=base, head=head)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("dangling symlink", result.stderr)

    def test_paths_starting_with_dash_or_tilde_are_checked(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            init_repo(root)
            base = commit(root, {"base.txt": "base\n"}, "base")
            head = commit(
                root,
                {"-leading.txt": "ok\n", "~tilde.txt": "ok\n"},
                "names",
            )
            result = run_script(root, event="push", base=base, head=head)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("checked files: 2", result.stdout)
            self.assertIn("checked -leading.txt", result.stdout)
            self.assertIn("checked \\x7etilde.txt", result.stdout)

    def test_allow_list_missing_unreadable_or_malformed_fails(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            init_repo(root)
            head = commit(root, {"base.txt": "base\n"}, "base")
            missing = run_script(
                root,
                event="push",
                base=head,
                head=head,
                allow=root / "missing.sha256",
            )
            self.assertNotEqual(missing.returncode, 0)
            self.assertIn("cannot read allow fingerprint list", missing.stderr)
            malformed_file = root / "malformed.sha256"
            malformed_file.write_text("broken list\n", encoding="utf-8")
            malformed = run_script(
                root,
                event="push",
                base=head,
                head=head,
                allow=malformed_file,
            )
            self.assertNotEqual(malformed.returncode, 0)
            unreadable = run_script(
                root, event="push", base=head, head=head, allow=root
            )
            self.assertNotEqual(unreadable.returncode, 0)
            empty_allow = root / "allow.sha256"
            empty_allow.write_text("", encoding="utf-8")
            valid = run_script(
                root, event="push", base=head, head=head, allow=empty_allow
            )
            self.assertEqual(valid.returncode, 0, valid.stderr)
            self.assertIn("no changed files", valid.stdout)

    def test_only_zero_and_three_bench_exit_codes_are_counted(self) -> None:
        for code in (0, 1, 2, 3, 4):
            with self.subTest(code=code):
                with tempfile.TemporaryDirectory() as directory:
                    root = Path(directory)
                    init_repo(root)
                    base = commit(root, {"base.txt": "base\n"}, "base")
                    head = commit(root, {"changed.txt": "changed\n"}, "change")
                    script_copy = root / "scripts" / "scrub_changed_files.sh"
                    script_copy.parent.mkdir(parents=True, exist_ok=True)
                    script_copy.write_text(
                        SCRIPT.read_text(encoding="utf-8"), encoding="utf-8"
                    )
                    fake_bench = root / "scripts" / "management" / "bench.py"
                    fake_bench.parent.mkdir(parents=True, exist_ok=True)
                    fake_bench.write_text(
                        "import sys\n"
                        "if sys.argv[1:2] == ['escape-path']:\n"
                        "    print(sys.argv[-1])\n"
                        "    sys.exit(0)\n"
                        "if '--check-allow-list' in sys.argv:\n"
                        "    sys.exit(0)\n"
                        f"code = {code}\n"
                        "if code == 3:\n"
                        "    print('finding changed.txt\\t1\\tsecret_value')\n"
                        "sys.exit(code)\n",
                        encoding="utf-8",
                    )
                    result = run_script(
                        root,
                        event="push",
                        base=base,
                        head=head,
                        script=script_copy,
                    )
                    if code in (0, 3):
                        self.assertEqual(
                            result.returncode,
                            1 if code == 3 else 0,
                            result.stderr,
                        )
                        expected = 1 if code == 3 else 0
                        self.assertIn(
                            f"findings: {expected}", result.stdout
                        )
                    else:
                        self.assertNotEqual(result.returncode, 0)
                        self.assertIn(
                            f"scrub failed for changed.txt with exit code {code}",
                            result.stderr,
                        )

    def test_delete_only_change_exits_zero(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            init_repo(root)
            base = commit(
                root,
                {"gone1.txt": "one\n", "gone2.txt": "two\n"},
                "base",
            )
            (root / "gone1.txt").unlink()
            (root / "gone2.txt").unlink()
            git(root, "add", "-A")
            git(root, "commit", "-q", "-m", "delete files")
            head = git(root, "rev-parse", "HEAD")
            result = run_script(root, event="push", base=base, head=head)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("deleted files skipped: 2", result.stdout)
            self.assertIn("checked files: 0", result.stdout)
            self.assertIn("findings: 0", result.stdout)
            self.assertNotIn("no changed files", result.stdout)

    def test_no_changed_files_exits_zero(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            init_repo(root)
            head = commit(root, {"base.txt": "base\n"}, "base")
            result = run_script(root, event="push", base=head, head=head)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("no changed files", result.stdout)
            self.assertIn("findings: 0", result.stdout)

    def test_pull_request_finding_fails_the_step(self) -> None:
        token = "sk-" + "abcdefghijklmnop"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            init_repo(root)
            commit(root, {"base.txt": "base\n"}, "base")
            git(root, "checkout", "-q", "-b", "feature")
            commit(root, {"secret.txt": token + "\n"}, "secret")
            git(root, "checkout", "-q", "main")
            git(root, "merge", "--no-ff", "-m", "merge feature", "feature")
            merge_head = git(root, "rev-parse", "HEAD")
            result = run_script(
                root, event="pull_request", base="", head=merge_head
            )
            self.assertEqual(result.returncode, 1, result.stderr)
            self.assertIn(
                "finding secret.txt\t1\tsecret_value",
                result.stdout.splitlines(),
            )
            self.assertIn("findings: 1", result.stdout)
            self.assertNotIn(token, result.stdout)
            self.assertNotIn(token, result.stderr)


if __name__ == "__main__":
    unittest.main()
