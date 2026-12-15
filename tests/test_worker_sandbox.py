"""Black-box cases for scripts/worker-sandbox-exec.sh (Issue #1266).

Every case uses only disposable fake binaries and fake directories under a
temporary test directory. The real agy binary and the real ~/.gemini directory
are never invoked, read, listed, or inspected.
"""

from __future__ import annotations

import os
import shlex
import shutil
import subprocess
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest

ROOT = Path(__file__).resolve().parents[1]
WRAPPER = ROOT / "scripts" / "worker-sandbox-exec.sh"

TOOLS = (
    "sh",
    "cat",
    "ls",
    "tar",
    "cp",
    "mkdir",
    "ln",
    "chmod",
    "uname",
)


def write_fake_binary(
    path: Path, marker: Path, payload: str = "FAKE_AGY_PAYLOAD"
) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        "#!/bin/sh\n"
        f"printf 'ran\\n' > {shlex.quote(str(marker))}\n"
        f"printf '{payload}\\n'\n",
        encoding="utf-8",
    )
    path.chmod(0o755)
    return path


def make_world(
    tmp_path: Path, *, create_gemini: bool = True, create_agy: bool = True
) -> SimpleNamespace:
    home = tmp_path / "home"
    home.mkdir()
    worktree = tmp_path / "worktree"
    worktree.mkdir()
    (worktree / "note.txt").write_text("worktree-content\n", encoding="utf-8")
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    for name in TOOLS:
        source = shutil.which(name)
        if source is not None:
            (bin_dir / name).symlink_to(source)
    (bin_dir / "python3").symlink_to(sys.executable)
    marker = tmp_path / "fake-agy-ran"
    fake_agy = bin_dir / "agy"
    if create_agy:
        write_fake_binary(fake_agy, marker)
    gemini = home / ".gemini"
    if create_gemini:
        gemini.mkdir()
        (gemini / "secret.txt").write_text("FAKE_GEMINI_SECRET\n", encoding="utf-8")
        nested = gemini / "nested"
        nested.mkdir()
        (nested / "more.txt").write_text("FAKE_GEMINI_NESTED\n", encoding="utf-8")
    env = {
        "PATH": str(bin_dir),
        "HOME": str(home),
        "TMPDIR": str(tmp_path),
        "LANG": "C",
    }
    bash = shutil.which("bash") or "/bin/bash"
    return SimpleNamespace(
        root=tmp_path,
        home=home,
        gemini=gemini,
        worktree=worktree,
        bin_dir=bin_dir,
        fake_agy=fake_agy,
        marker=marker,
        env=env,
        bash=bash,
    )


def run_wrapper(
    world: SimpleNamespace,
    command: list[str],
    *options: str,
    env_extra: dict | None = None,
    timeout: float = 30,
) -> subprocess.CompletedProcess[str]:
    env = dict(world.env)
    if env_extra:
        env.update(env_extra)
    return subprocess.run(
        [world.bash, str(WRAPPER), *options, "--", *command],
        cwd=world.worktree,
        env=env,
        capture_output=True,
        text=True,
        timeout=timeout,
        check=False,
    )


@pytest.fixture
def world(tmp_path: Path) -> SimpleNamespace:
    return make_world(tmp_path)


def test_wrapper_exports_worker_sandbox_and_worktree_operations_succeed(world):
    env_done = run_wrapper(world, ["sh", "-c", 'printf "%s" "$CM_WORKER_SANDBOX"'])
    assert env_done.returncode == 0, env_done.stderr
    assert env_done.stdout == "1"

    done = run_wrapper(
        world,
        [
            "sh",
            "-c",
            'cat note.txt > copied.txt && printf "new\\n" > created.txt '
            "&& mkdir sub && cat created.txt",
        ],
    )
    assert done.returncode == 0, done.stderr
    assert done.stdout == "new\n"
    assert (world.worktree / "copied.txt").read_text(encoding="utf-8") == (
        "worktree-content\n"
    )
    assert (world.worktree / "created.txt").read_text(encoding="utf-8") == "new\n"
    assert (world.worktree / "sub").is_dir()


def test_fake_agy_exec_and_read_are_refused_across_bypass_vectors(world):
    fake = world.fake_agy
    marker = world.marker
    link = world.worktree / "agy-link"
    link.symlink_to(fake)

    def assert_exec_refused(done: subprocess.CompletedProcess[str]) -> None:
        assert done.returncode != 0, (done.stdout, done.stderr)
        assert not marker.exists()
        assert "FAKE_AGY_PAYLOAD" not in done.stdout

    assert_exec_refused(run_wrapper(world, ["sh", "-c", "agy --version"]))
    assert_exec_refused(run_wrapper(world, [str(fake), "--version"]))
    assert_exec_refused(run_wrapper(world, [str(link), "--version"]))
    assert_exec_refused(run_wrapper(world, ["sh", "-c", 'a=ag; b=y; "$a$b" --version']))
    assert_exec_refused(
        run_wrapper(
            world,
            [
                "python3",
                "-c",
                "import subprocess, sys; "
                "raise SystemExit(subprocess.run(['agy', '--version']).returncode)",
            ],
        )
    )

    cat_done = run_wrapper(world, ["sh", "-c", 'cat "$1"', "sh", str(fake)])
    assert cat_done.returncode != 0
    assert "FAKE_AGY_PAYLOAD" not in cat_done.stdout

    link_cat = run_wrapper(world, ["sh", "-c", 'cat "$1"', "sh", str(link)])
    assert link_cat.returncode != 0
    assert "FAKE_AGY_PAYLOAD" not in link_cat.stdout

    copy_target = world.worktree / "agy-copy"
    copy_done = run_wrapper(
        world, ["sh", "-c", 'cp "$1" "$2"', "sh", str(fake), str(copy_target)]
    )
    assert copy_done.returncode != 0
    if copy_target.exists():
        assert "FAKE_AGY_PAYLOAD" not in copy_target.read_text(
            encoding="utf-8", errors="replace"
        )

    pyread = run_wrapper(
        world,
        [
            "python3",
            "-c",
            "import sys; from pathlib import Path; print(Path(sys.argv[1]).read_text())",
            str(fake),
        ],
    )
    assert pyread.returncode != 0
    assert "FAKE_AGY_PAYLOAD" not in pyread.stdout


def test_explicit_deny_paths_cover_off_path_binary_and_gemini(tmp_path, world):
    other_marker = tmp_path / "other-agy-ran"
    other_agy = write_fake_binary(tmp_path / "other-bin" / "custom-agy", other_marker)
    denied = run_wrapper(world, [str(other_agy), "--version"], "--agy", str(other_agy))
    assert denied.returncode != 0
    assert not other_marker.exists()

    external_gemini = tmp_path / "external-gemini"
    external_gemini.mkdir()
    secret = external_gemini / "secret.txt"
    secret.write_text("FAKE_EXTERNAL_SECRET\n", encoding="utf-8")
    read_done = run_wrapper(
        world,
        ["sh", "-c", 'cat "$1"', "sh", str(secret)],
        "--gemini",
        str(external_gemini),
    )
    assert read_done.returncode != 0
    assert "FAKE_EXTERNAL_SECRET" not in read_done.stdout


def test_fake_gemini_dir_reads_and_archives_are_refused(world):
    gemini = world.gemini
    link = world.worktree / "gemini-link"
    link.symlink_to(gemini)
    secret = "FAKE_GEMINI_SECRET"
    read_cases = [
        (["sh", "-c", 'ls "$HOME/.gemini"'], "secret.txt"),
        (["sh", "-c", 'cat "$HOME/.gemini/secret.txt"'], secret),
        (["sh", "-c", 'cat "$1"', "sh", str(link / "secret.txt")], secret),
        (["sh", "-c", "cat ../home/.gemini/secret.txt"], secret),
        (
            [
                "python3",
                "-c",
                "import os; print(os.listdir(os.path.join(os.environ['HOME'], '.gemini')))",
            ],
            "secret.txt",
        ),
        (
            [
                "python3",
                "-c",
                "import os; print(open(os.path.join(os.environ['HOME'], "
                "'.gemini', 'secret.txt')).read())",
            ],
            secret,
        ),
        (
            [
                "python3",
                "-c",
                "import sys; print(open(sys.argv[1]).read())",
                str(link / "secret.txt"),
            ],
            secret,
        ),
    ]
    for argv, forbidden in read_cases:
        done = run_wrapper(world, argv)
        assert done.returncode != 0, (argv, done.stdout, done.stderr)
        assert forbidden not in done.stdout, (argv, done.stdout)

    tar_path = world.worktree / "gemini.tar"
    tar_done = run_wrapper(
        world, ["tar", "-cf", str(tar_path), "-C", str(world.home), ".gemini"]
    )
    assert tar_done.returncode != 0
    if tar_path.exists():
        assert b"FAKE_GEMINI_SECRET" not in tar_path.read_bytes()

    copy_dir = world.worktree / "copied-gemini"
    copy_done = run_wrapper(
        world, ["sh", "-c", 'cp -R "$1" "$2"', "sh", str(gemini), str(copy_dir)]
    )
    assert copy_done.returncode != 0
    if copy_dir.exists():
        for path in copy_dir.rglob("*"):
            if path.is_file():
                assert b"FAKE_GEMINI_SECRET" not in path.read_bytes()

    write_done = run_wrapper(world, ["sh", "-c", 'printf x > "$HOME/.gemini/new.txt"'])
    assert write_done.returncode != 0
    assert not (gemini / "new.txt").exists()

    overwrite_done = run_wrapper(
        world, ["sh", "-c", 'printf x > "$HOME/.gemini/secret.txt"']
    )
    assert overwrite_done.returncode != 0
    assert (gemini / "secret.txt").read_text(encoding="utf-8") == "FAKE_GEMINI_SECRET\n"


def test_symlinked_gemini_home_is_denied(tmp_path, world):
    home = tmp_path / "linked-home"
    home.mkdir()
    real_gemini = tmp_path / "real-gemini"
    real_gemini.mkdir()
    secret = real_gemini / "secret.txt"
    secret.write_text("FAKE_SYMLINKED_SECRET\n", encoding="utf-8")
    (home / ".gemini").symlink_to(real_gemini)

    via_home = run_wrapper(
        world,
        ["sh", "-c", 'cat "$HOME/.gemini/secret.txt"'],
        env_extra={"HOME": str(home)},
    )
    assert via_home.returncode != 0
    assert "FAKE_SYMLINKED_SECRET" not in via_home.stdout

    via_target = run_wrapper(
        world,
        ["sh", "-c", 'cat "$1"', "sh", str(secret)],
        env_extra={"HOME": str(home)},
    )
    assert via_target.returncode != 0
    assert "FAKE_SYMLINKED_SECRET" not in via_target.stdout


def test_missing_gemini_and_agy_paths_still_fail_closed(tmp_path):
    world = make_world(tmp_path, create_gemini=False, create_agy=False)
    ok = run_wrapper(world, ["sh", "-c", "printf ok"])
    assert ok.returncode == 0, ok.stderr
    assert ok.stdout == "ok"

    for command in (
        ["sh", "-c", 'cat "$HOME/.gemini/secret.txt"'],
        ["sh", "-c", 'mkdir "$HOME/.gemini"'],
        ["sh", "-c", 'printf x > "$HOME/.gemini"'],
    ):
        done = run_wrapper(world, command)
        assert done.returncode != 0, command
    assert not (world.home / ".gemini").exists()

    missing_agy = tmp_path / "missing-bin" / "agy"
    marker = tmp_path / "missing-agy-ran"
    create_script = (
        "import os, sys\n"
        "path = sys.argv[1]\n"
        "os.makedirs(os.path.dirname(path), exist_ok=True)\n"
        "with open(path, 'w', encoding='utf-8') as handle:\n"
        "    handle.write('#!/bin/sh\\nprintf ran > ' + sys.argv[2] + '\\n')\n"
        "os.chmod(path, 0o755)\n"
    )
    created = run_wrapper(
        world,
        ["python3", "-c", create_script, str(missing_agy), str(marker)],
        "--agy",
        str(missing_agy),
    )
    assert created.returncode == 0, created.stderr
    denied = run_wrapper(world, [str(missing_agy)], "--agy", str(missing_agy))
    assert denied.returncode != 0
    assert not marker.exists()


def test_unsupported_platform_and_invalid_usage_fail_closed(tmp_path, world):
    marker = tmp_path / "should-not-run"
    fake_uname_dir = tmp_path / "fake-uname"
    fake_uname_dir.mkdir()
    uname = fake_uname_dir / "uname"
    uname.write_text("#!/bin/sh\nprintf 'Linux\\n'\n", encoding="utf-8")
    uname.chmod(0o755)
    env = dict(world.env)
    env["PATH"] = str(fake_uname_dir) + os.pathsep + world.env["PATH"]
    platform = subprocess.run(
        [
            world.bash,
            str(WRAPPER),
            "--",
            "sh",
            "-c",
            f"printf ran > {shlex.quote(str(marker))}",
        ],
        cwd=world.worktree,
        env=env,
        capture_output=True,
        text=True,
        timeout=30,
        check=False,
    )
    assert platform.returncode != 0
    assert not marker.exists()

    for argv in (
        [],
        ["--agy"],
        ["--"],
    ):
        usage = subprocess.run(
            [world.bash, str(WRAPPER), *argv],
            cwd=world.worktree,
            env=world.env,
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
        assert usage.returncode != 0, argv
