"""Black-box cases for scripts/check-issue-worktree.sh (Issue #1069).

Each case builds a throwaway Git repository, points HOME at another throwaway
directory (so the user-level ``.cargo/config.toml`` rule is exercised without
the host's), and runs the script as a child. The ``--commandmate`` launcher is a
fake shell script; the real CommandMate is never invoked.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "check-issue-worktree.sh"
REQUIRED_WORKER_DENY = [
    "Read(~/.gemini)",
    "Read(~/.gemini/**)",
    "Glob(~/.gemini)",
    "Glob(~/.gemini/**)",
    "Grep(~/.gemini)",
    "Grep(~/.gemini/**)",
    "Edit(~/.gemini)",
    "Edit(~/.gemini/**)",
    "Write(~/.gemini)",
    "Write(~/.gemini/**)",
    "Bash(agy)",
    "Bash(agy:*)",
]


def run_git(worktree: Path, *args: str) -> None:
    subprocess.run(
        ["git", "-C", str(worktree), *args],
        check=True,
        capture_output=True,
        text=True,
    )


def write_worker_deny(worktree: Path, relative: str, rules: list[str] | str) -> None:
    path = worktree / relative
    path.parent.mkdir(parents=True, exist_ok=True)
    if isinstance(rules, str):
        path.write_text(rules, encoding="utf-8")
    else:
        path.write_text(
            json.dumps({"permissions": {"deny": rules}}) + "\n", encoding="utf-8"
        )


def make_worktree(
    base: Path,
    *,
    cargo_config: bool = True,
    worker_skill: bool = True,
    worker_deny: bool = True,
    wrapper: str | None = None,
    root_executable: str | None = None,
    cargo_file: str | None = None,
    name: str = "CommandAgent-issue-1069-case",
) -> Path:
    worktree = base / name
    worktree.mkdir()
    (worktree / ".gitignore").write_text(
        "/.cargo/config.toml\n/.claude/settings.local.json\n/.commandcode/\n",
        encoding="utf-8",
    )
    if worker_skill:
        skill = worktree / ".claude/skills/cmate-worker-development/SKILL.md"
        skill.parent.mkdir(parents=True)
        skill.write_text("# cmate-worker-development\n", encoding="utf-8")
    if worker_deny:
        write_worker_deny(worktree, ".claude/settings.local.json", REQUIRED_WORKER_DENY)
        write_worker_deny(
            worktree, ".commandcode/settings.local.json", REQUIRED_WORKER_DENY
        )
    if cargo_config:
        target = base / "cargo-target" / name
        config = worktree / ".cargo/config.toml"
        config.parent.mkdir()
        lines = ["[build]", f'target-dir = "{target}"']
        if wrapper is not None:
            lines.append(f'rustc-wrapper = "{wrapper}"')
        config.write_text("\n".join(lines) + "\n", encoding="utf-8")
        if root_executable is not None:
            executable = worktree / root_executable
            executable.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            executable.chmod(0o755)
        if cargo_file is not None:
            non_executable = config.parent / cargo_file
            non_executable.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            non_executable.chmod(0o644)
    subprocess.run(["git", "init", "-q", str(worktree)], check=True)
    run_git(worktree, "config", "user.email", "worker@example.invalid")
    run_git(worktree, "config", "user.name", "Worker")
    run_git(worktree, "add", "-A")
    run_git(worktree, "commit", "-q", "-m", "fixture")
    return worktree


@pytest.fixture
def env(tmp_path: Path) -> dict[str, str]:
    home = tmp_path / "home"
    home.mkdir()
    environment = dict(os.environ)
    environment["HOME"] = str(home)
    environment.pop("CARGO_HOME", None)
    return environment


def fake_launcher(path: Path, log: Path, exit_code: int) -> Path:
    path.write_text(
        "#!/bin/sh\n"
        f'printf "%s\\n" "$*" >> "{log}"\n'
        f"exit {exit_code}\n",
        encoding="utf-8",
    )
    path.chmod(0o755)
    return path


def run_script(
    worktree: Path, env: dict[str, str], *extra: str
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["bash", str(SCRIPT), str(worktree), *extra],
        capture_output=True,
        text=True,
        env=env,
    )


def assert_only(result: subprocess.CompletedProcess[str], missing: str) -> None:
    assert result.returncode != 0, result.stderr
    assert result.stdout.split() == [missing]


def test_all_present_exits_zero(tmp_path: Path, env: dict[str, str]) -> None:
    worktree = make_worktree(tmp_path)

    result = run_script(worktree, env)

    assert result.returncode == 0, result.stderr
    assert result.stdout == ""


def test_missing_cargo_config_is_named(tmp_path: Path, env: dict[str, str]) -> None:
    worktree = make_worktree(tmp_path, cargo_config=False)

    assert_only(run_script(worktree, env), "cargo-config")


def test_missing_worker_skill_is_named(tmp_path: Path, env: dict[str, str]) -> None:
    worktree = make_worktree(tmp_path, worker_skill=False)

    assert_only(run_script(worktree, env), "worker-skill")


def test_dirty_worktree_is_named(tmp_path: Path, env: dict[str, str]) -> None:
    worktree = make_worktree(tmp_path)
    (worktree / "uncommitted.txt").write_text("dirty\n", encoding="utf-8")

    assert_only(run_script(worktree, env), "clean")


def test_user_level_cargo_config_is_named(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path)
    home_config = Path(env["HOME"]) / ".cargo" / "config.toml"
    home_config.parent.mkdir()
    home_config.write_text('[build]\ntarget-dir = "/tmp/elsewhere"\n', encoding="utf-8")

    assert_only(run_script(worktree, env), "cargo-config")


def test_fake_launcher_receives_skill_status(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path)
    log = tmp_path / "launcher.log"
    launcher = fake_launcher(tmp_path / "fake-commandmate", log, 0)

    result = run_script(
        worktree,
        env,
        "--commandmate",
        str(launcher),
        "--worktree-id",
        "worktree-id-1",
    )

    assert result.returncode == 0, result.stderr
    assert log.read_text(encoding="utf-8").splitlines() == [
        "skill status cmate-worker-development --worktree worktree-id-1"
    ]


def test_launcher_failure_names_worker_skill(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path)
    log = tmp_path / "launcher.log"
    launcher = fake_launcher(tmp_path / "fake-commandmate", log, 1)

    result = run_script(
        worktree,
        env,
        "--commandmate",
        str(launcher),
        "--worktree-id",
        "worktree-id-1",
    )

    assert_only(result, "worker-skill")


def test_absent_wrapper_is_reported_without_failing(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path)

    result = run_script(worktree, env)

    assert result.returncode == 0, result.stderr
    assert result.stdout == ""
    assert "rustc-wrapper: not configured" in result.stderr


def test_configured_wrapper_that_is_found_is_reported(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path, wrapper="sh")

    result = run_script(worktree, env)

    assert result.returncode == 0, result.stderr
    assert result.stdout == ""
    assert "rustc-wrapper: sh (found)" in result.stderr


def test_configured_wrapper_that_is_missing_is_reported_without_failing(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path, wrapper="issue1205-missing-wrapper")

    result = run_script(worktree, env)

    assert result.returncode == 0, result.stderr
    assert result.stdout == ""
    assert "rustc-wrapper: issue1205-missing-wrapper (not found)" in result.stderr


def test_relative_wrapper_is_resolved_from_the_worktree_root(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(
        tmp_path, wrapper="./fake-wrapper", root_executable="fake-wrapper"
    )

    result = run_script(worktree, env)

    assert result.returncode == 0, result.stderr
    assert result.stdout == ""
    assert "rustc-wrapper: ./fake-wrapper (found)" in result.stderr


def test_relative_wrapper_at_the_root_wins_over_a_cargo_dir_file(
    tmp_path: Path, env: dict[str, str]
) -> None:
    # The same name exists in the worktree root (executable) and in .cargo/
    # (not executable). The config-relative base is the root, so the wrapper is
    # found; a .cargo/-relative base would report it as not found.
    worktree = make_worktree(
        tmp_path,
        wrapper="./shared-wrapper",
        root_executable="shared-wrapper",
        cargo_file="shared-wrapper",
    )

    result = run_script(worktree, env)

    assert result.returncode == 0, result.stderr
    assert result.stdout == ""
    assert "rustc-wrapper: ./shared-wrapper (found)" in result.stderr


def test_relative_wrapper_path_that_is_missing_is_not_found(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path, wrapper="./absent-wrapper")

    result = run_script(worktree, env)

    assert result.returncode == 0, result.stderr
    assert result.stdout == ""
    assert "rustc-wrapper: ./absent-wrapper (not found)" in result.stderr


def test_invalid_utf8_config_keeps_the_existing_checks(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path)
    (worktree / ".cargo/config.toml").write_bytes(b'[build]\ntarget-dir = "\xff"\n')

    result = run_script(worktree, env)

    assert result.returncode != 0
    assert result.stdout.split() == ["cargo-config"]
    assert "rustc-wrapper: unknown" in result.stderr


def test_broken_python_does_not_hide_the_existing_checks(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path)
    shim = tmp_path / "shim"
    shim.mkdir()
    fake_python = shim / "python3"
    fake_python.write_text("#!/bin/sh\nexit 127\n", encoding="utf-8")
    fake_python.chmod(0o755)
    broken = dict(env)
    broken["PATH"] = str(shim) + os.pathsep + env.get("PATH", "")

    result = run_script(worktree, broken)

    assert result.returncode != 0
    assert result.stdout.split() == ["cargo-config", "worker-deny"]


def test_empty_commandmate_with_worktree_id_is_treated_as_no_launcher(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path)

    result = run_script(
        worktree, env, "--commandmate", "", "--worktree-id", "worktree-id-1"
    )

    assert result.returncode == 0, result.stderr
    assert result.stdout == ""


def test_empty_commandmate_without_worktree_id_is_usage(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path)

    result = run_script(worktree, env, "--commandmate", "")

    assert result.returncode == 2
    assert "--commandmate and --worktree-id must be given together" in result.stderr


def set_cargo_config(worktree: Path, content: str) -> None:
    (worktree / ".cargo/config.toml").write_text(content, encoding="utf-8")


def test_cargo_config_content_rule_accepts_a_valid_config(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path)
    target = tmp_path / "cargo-target" / worktree.name
    set_cargo_config(worktree, f'[build]\ntarget-dir = "{target}"\n')

    result = run_script(worktree, env)

    assert result.returncode == 0, result.stderr
    assert result.stdout == ""


@pytest.mark.parametrize(
    ("content", "message"),
    [
        ('[package]\nname = "x"\n', "missing [build] section"),
        ("[build]\n", "missing [build] target-dir"),
        ('[build]\ntarget-dir = "cargo-target/x"\n', "target-dir is not absolute"),
        ('[build\ntarget-dir = "/tmp/x"\n', "cannot read"),
    ],
)
def test_cargo_config_content_rule_names_missing_or_invalid_fields(
    tmp_path: Path,
    env: dict[str, str],
    content: str,
    message: str,
) -> None:
    worktree = make_worktree(tmp_path)
    set_cargo_config(worktree, content)

    result = run_script(worktree, env)

    assert_only(result, "cargo-config")
    assert message in result.stderr


def test_cargo_config_target_dir_with_another_worktree_name_is_named(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path)
    target = tmp_path / "cargo-target" / "another-worktree-name"
    set_cargo_config(worktree, f'[build]\ntarget-dir = "{target}"\n')

    result = run_script(worktree, env)

    assert_only(result, "cargo-config")
    assert "target-dir does not end with the worktree name" in result.stderr


def test_cargo_config_target_dir_inside_the_worktree_is_named(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path)
    target = worktree / "cargo-target" / worktree.name
    set_cargo_config(worktree, f'[build]\ntarget-dir = "{target}"\n')

    result = run_script(worktree, env)

    assert_only(result, "cargo-config")
    assert "target-dir points inside the worktree" in result.stderr


def test_home_cargo_config_blocks_an_otherwise_valid_config(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path)
    home_config = Path(env["HOME"]) / ".cargo" / "config.toml"
    home_config.parent.mkdir()
    home_config.write_text('[build]\ntarget-dir = "/tmp/elsewhere"\n', encoding="utf-8")

    result = run_script(worktree, env)

    assert_only(result, "cargo-config")
    assert "unexpected user-level cargo config" in result.stderr


def test_check_reports_missing_or_incomplete_worker_deny_settings(
    tmp_path: Path, env: dict[str, str]
) -> None:
    cases = [
        (
            "missing-claude",
            False,
            True,
            None,
        ),
        (
            "missing-commandcode",
            True,
            False,
            None,
        ),
        (
            "incomplete",
            True,
            True,
            "incomplete",
        ),
        (
            "invalid-json",
            True,
            True,
            "invalid",
        ),
    ]
    for name, claude, commandcode, variant in cases:
        worktree = make_worktree(tmp_path, worker_deny=False, name=name)
        if claude:
            rules = list(REQUIRED_WORKER_DENY)
            if variant == "incomplete":
                rules = rules[:-1]
            write_worker_deny(
                worktree,
                ".claude/settings.local.json",
                "{not json\n" if variant == "invalid" else rules,
            )
        if commandcode:
            write_worker_deny(
                worktree,
                ".commandcode/settings.local.json",
                list(REQUIRED_WORKER_DENY),
            )

        result = run_script(worktree, env)

        assert_only(result, "worker-deny")


def test_check_reports_worker_deny_when_python_is_missing(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path)
    bin_dir = tmp_path / "no-python-bin"
    bin_dir.mkdir()
    for name in ("bash", "git"):
        source = shutil.which(name)
        if source is not None:
            (bin_dir / name).symlink_to(source)
    no_python = dict(env)
    no_python["PATH"] = str(bin_dir)

    result = run_script(worktree, no_python)

    assert result.returncode != 0
    assert "cargo-config" in result.stdout.split()
    assert "worker-deny" in result.stdout.split()


def test_check_reports_worker_deny_on_unexpected_python_error(
    tmp_path: Path, env: dict[str, str]
) -> None:
    worktree = make_worktree(tmp_path)
    shim = tmp_path / "exception-shim"
    shim.mkdir()
    fake_python = shim / "python3"
    fake_python.write_text(
        "#!/bin/sh\necho unexpected failure >&2\nexit 1\n", encoding="utf-8"
    )
    fake_python.chmod(0o755)
    broken = dict(env)
    broken["PATH"] = str(shim) + os.pathsep + env.get("PATH", "")

    result = run_script(worktree, broken)

    assert result.returncode != 0
    assert "worker-deny" in result.stdout.split()


@pytest.mark.parametrize(
    "case", ["claude-file", "commandcode-file", "claude-dir", "commandcode-dir"]
)
def test_check_rejects_symlinked_worker_settings(
    tmp_path: Path, env: dict[str, str], case: str
) -> None:
    target = tmp_path / f"{case}-target"
    target.mkdir()
    target_settings = target / "settings.local.json"
    target_settings.write_text(
        json.dumps({"permissions": {"deny": list(REQUIRED_WORKER_DENY)}}) + "\n",
        encoding="utf-8",
    )
    if case.startswith("claude-"):
        worktree = make_worktree(
            tmp_path,
            worker_deny=False,
            worker_skill=case != "claude-dir",
            name=case,
        )
        write_worker_deny(
            worktree, ".commandcode/settings.local.json", list(REQUIRED_WORKER_DENY)
        )
        if case == "claude-file":
            link = worktree / ".claude/settings.local.json"
            link.parent.mkdir(parents=True, exist_ok=True)
            link.symlink_to(target_settings)
        else:
            skill = target / "skills/cmate-worker-development/SKILL.md"
            skill.parent.mkdir(parents=True)
            skill.write_text("# cmate-worker-development\n", encoding="utf-8")
            (worktree / ".claude").symlink_to(target)
            run_git(worktree, "add", "-A")
            run_git(worktree, "commit", "-q", "-m", "symlink fixture")
    else:
        worktree = make_worktree(tmp_path, worker_deny=False, name=case)
        write_worker_deny(
            worktree, ".claude/settings.local.json", list(REQUIRED_WORKER_DENY)
        )
        if case == "commandcode-file":
            link = worktree / ".commandcode/settings.local.json"
            link.parent.mkdir(parents=True, exist_ok=True)
            link.symlink_to(target_settings)
        else:
            (worktree / ".commandcode").symlink_to(target)
            run_git(worktree, "add", "-A")
            run_git(worktree, "commit", "-q", "-m", "symlink fixture")

    result = run_script(worktree, env)

    assert_only(result, "worker-deny")
