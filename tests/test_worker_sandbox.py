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
    "zip",
    "cp",
    "mkdir",
    "ln",
    "mv",
    "rm",
    "chmod",
    "uname",
    "find",
    "env",
    "readlink",
    "node",
    "mktemp",
)

LINK_OR_CLONE = """\
import ctypes
import os
import sys

action, src, dst = sys.argv[1], sys.argv[2], sys.argv[3]
if action == "link":
    os.link(src, dst)
else:
    libc = ctypes.CDLL(None, use_errno=True)
    clone = libc.clonefile
    clone.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint32]
    clone.restype = ctypes.c_int
    if clone(os.fsencode(src), os.fsencode(dst), 0) != 0:
        err = ctypes.get_errno()
        print(os.strerror(err), file=sys.stderr)
        raise SystemExit(1)
"""

DARWIN_ONLY = pytest.mark.skipif(
    sys.platform != "darwin", reason="requires the macOS Seatbelt wrapper"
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
        runnable = gemini / "run.sh"
        runnable.write_text(
            "#!/bin/sh\nprintf 'FAKE_GEMINI_EXEC\\n'\n", encoding="utf-8"
        )
        runnable.chmod(0o755)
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


def run_raw_wrapper(
    world: SimpleNamespace,
    argv: list[str],
    *,
    env_extra: dict | None = None,
    timeout: float = 30,
) -> subprocess.CompletedProcess[str]:
    env = dict(world.env)
    if env_extra:
        env.update(env_extra)
    return subprocess.run(
        [world.bash, str(WRAPPER), *argv],
        cwd=world.worktree,
        env=env,
        capture_output=True,
        text=True,
        timeout=timeout,
        check=False,
    )


def run_wrapper(
    world: SimpleNamespace,
    command: list[str],
    *options: str,
    env_extra: dict | None = None,
    timeout: float = 30,
) -> subprocess.CompletedProcess[str]:
    return run_raw_wrapper(
        world,
        [*options, "--", *command],
        env_extra=env_extra,
        timeout=timeout,
    )


def assert_denied(
    done: subprocess.CompletedProcess[str], *, allow_lookup_miss: bool = False
) -> None:
    assert done.returncode != 0, (done.stdout, done.stderr)
    text = (done.stderr + "\n" + done.stdout).lower()
    if allow_lookup_miss and (
        "command not found" in text or "no such file or directory" in text
    ):
        return
    assert (
        "operation not permitted" in text
        or "permission denied" in text
        or "eperm" in text
    ), (done.stdout, done.stderr)


@pytest.fixture
def world(tmp_path: Path) -> SimpleNamespace:
    return make_world(tmp_path)


@DARWIN_ONLY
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


@DARWIN_ONLY
def test_fake_agy_exec_and_read_are_refused_across_bypass_vectors(world):
    fake = world.fake_agy
    marker = world.marker
    link = world.worktree / "agy-link"
    link.symlink_to(fake)
    alt_bin = world.worktree / "alt-bin"
    alt_bin.mkdir()
    (alt_bin / "agy").symlink_to(fake)

    def assert_exec_refused(
        done: subprocess.CompletedProcess[str], *, allow_lookup_miss: bool = False
    ) -> None:
        assert_denied(done, allow_lookup_miss=allow_lookup_miss)
        assert not marker.exists()
        assert "FAKE_AGY_PAYLOAD" not in done.stdout
        assert "FAKE_AGY_PAYLOAD" not in done.stderr

    assert_exec_refused(
        run_wrapper(world, ["sh", "-c", "agy --version"]),
        allow_lookup_miss=True,
    )
    assert_exec_refused(run_wrapper(world, [str(fake), "--version"]))
    assert_exec_refused(run_wrapper(world, [str(link), "--version"]))
    assert_exec_refused(
        run_wrapper(world, ["sh", "-c", 'a=ag; b=y; "$a$b" --version']),
        allow_lookup_miss=True,
    )
    assert_exec_refused(
        run_wrapper(world, ["sh", "-c", "env agy --version"]),
        allow_lookup_miss=True,
    )
    assert_exec_refused(
        run_wrapper(world, ["sh", "-c", "command agy --version"]),
        allow_lookup_miss=True,
    )
    assert_exec_refused(
        run_wrapper(
            world,
            ["sh", "-c", 'PATH="$1"; export PATH; agy --version', "sh", str(alt_bin)],
        ),
        allow_lookup_miss=True,
    )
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
    assert_exec_refused(
        run_wrapper(
            world,
            [
                "node",
                "-e",
                "require('child_process').execFileSync(process.argv[1], ['--version'])",
                str(fake),
            ],
        )
    )

    cat_done = run_wrapper(world, ["sh", "-c", 'cat "$1"', "sh", str(fake)])
    assert_denied(cat_done)
    assert "FAKE_AGY_PAYLOAD" not in cat_done.stdout

    link_cat = run_wrapper(world, ["sh", "-c", 'cat "$1"', "sh", str(link)])
    assert_denied(link_cat)
    assert "FAKE_AGY_PAYLOAD" not in link_cat.stdout

    copy_target = world.worktree / "agy-copy"
    copy_done = run_wrapper(
        world, ["sh", "-c", 'cp "$1" "$2"', "sh", str(fake), str(copy_target)]
    )
    assert_denied(copy_done)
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
    assert_denied(pyread)
    assert "FAKE_AGY_PAYLOAD" not in pyread.stdout

    node_read = run_wrapper(
        world,
        [
            "node",
            "-e",
            "const fs=require('fs'); "
            "console.log(fs.readFileSync(process.argv[1], 'utf8'))",
            str(fake),
        ],
    )
    assert_denied(node_read)
    assert "FAKE_AGY_PAYLOAD" not in node_read.stdout


@DARWIN_ONLY
def test_agy_mv_hardlink_and_symlink_are_refused(world):
    fake = world.fake_agy
    marker = world.marker

    hardlink = world.worktree / "agy-hardlink"
    ln_done = run_wrapper(
        world, ["sh", "-c", 'ln "$1" "$2"', "sh", str(fake), str(hardlink)]
    )
    assert_denied(ln_done)
    assert not hardlink.exists()

    moved = world.worktree / "agy-moved"
    mv_done = run_wrapper(
        world, ["sh", "-c", 'mv "$1" "$2"', "sh", str(fake), str(moved)]
    )
    assert_denied(mv_done)
    assert fake.exists()
    assert not moved.exists()

    symlink = world.worktree / "agy-ln-symlink"
    symlink_done = run_wrapper(
        world,
        [
            "sh",
            "-c",
            'ln -s "$1" "$2" || exit 7; cat "$2"',
            "sh",
            str(fake),
            str(symlink),
        ],
    )
    assert_denied(symlink_done)
    assert "FAKE_AGY_PAYLOAD" not in symlink_done.stdout
    if symlink.exists():
        assert symlink.is_symlink()

    exec_done = run_wrapper(world, [str(symlink), "--version"])
    assert_denied(exec_done)
    assert not marker.exists()
    assert "FAKE_AGY_PAYLOAD" not in exec_done.stdout


@DARWIN_ONLY
def test_command_starting_with_dash_cannot_override_deny_parameters(world):
    overrides = []
    for prefix in ("EXEC", "GEMINI"):
        for index in range(5):
            overrides += ["-D", f"{prefix}_{index}=/nonexistent-{prefix}-{index}"]

    overridden = run_wrapper(
        world, [*overrides, "sh", "-c", 'cat "$HOME/.gemini/secret.txt"']
    )
    assert overridden.returncode != 0
    assert "FAKE_GEMINI_SECRET" not in overridden.stdout
    assert "FAKE_GEMINI_SECRET" not in overridden.stderr

    leading_dash = run_wrapper(
        world, ["-x", "sh", "-c", 'cat "$HOME/.gemini/secret.txt"']
    )
    assert leading_dash.returncode != 0
    assert "FAKE_GEMINI_SECRET" not in leading_dash.stdout
    assert "FAKE_GEMINI_SECRET" not in leading_dash.stderr


@DARWIN_ONLY
@pytest.mark.parametrize("operation", ["readlink", "rm", "mkdir"])
def test_parent_symlink_gemini_paths_are_denied(tmp_path, world, operation):
    real_parent = tmp_path / f"real-parent-{operation}"
    real_home = real_parent / "home"
    real_home.mkdir(parents=True)
    link_parent = tmp_path / f"link-parent-{operation}"
    link_parent.symlink_to(real_parent)
    home = link_parent / "home"
    target = tmp_path / f"gemini-target-{operation}"
    target.mkdir()
    (target / "secret.txt").write_text("FAKE_PARENT_SECRET\n", encoding="utf-8")
    parent_only = real_home / ".gemini"
    parent_only.symlink_to(target)

    if operation == "readlink":
        done = run_wrapper(
            world,
            ["readlink", str(parent_only)],
            env_extra={"HOME": str(home)},
        )
        assert done.returncode != 0
        assert str(target) not in done.stdout
        assert parent_only.is_symlink()
        return
    if operation == "rm":
        command = ["rm", str(parent_only)]
    else:
        command = ["sh", "-c", 'rm "$1" && mkdir "$1"', "sh", str(parent_only)]

    done = run_wrapper(world, command, env_extra={"HOME": str(home)})
    assert_denied(done)
    assert str(target) not in done.stdout
    assert parent_only.is_symlink()
    if operation == "mkdir":
        direct = run_wrapper(
            world, ["mkdir", str(parent_only)], env_extra={"HOME": str(home)}
        )
        assert direct.returncode != 0
        assert parent_only.is_symlink()


@DARWIN_ONLY
def test_parent_symlink_agy_path_is_denied(tmp_path, world):
    real_parent = tmp_path / "real-agy-parent"
    real_bin = real_parent / "bin"
    real_bin.mkdir(parents=True)
    link_parent = tmp_path / "link-agy-parent"
    link_parent.symlink_to(real_parent)
    marker = tmp_path / "parent-agy-ran"
    target = write_fake_binary(tmp_path / "agy-target" / "agy", marker)
    parent_only = real_bin / "agy"
    parent_only.symlink_to(target)
    logical = link_parent / "bin" / "agy"

    readlink_done = run_wrapper(
        world,
        ["readlink", str(parent_only)],
        "--agy",
        str(logical),
    )
    assert readlink_done.returncode != 0
    assert str(target) not in readlink_done.stdout
    assert parent_only.is_symlink()

    rm_done = run_wrapper(world, ["rm", str(parent_only)], "--agy", str(logical))
    assert_denied(rm_done)
    assert parent_only.is_symlink()
    assert not marker.exists()


@DARWIN_ONLY
def test_explicit_deny_paths_cover_off_path_binary_and_gemini(tmp_path, world):
    other_marker = tmp_path / "other-agy-ran"
    other_agy = write_fake_binary(tmp_path / "other-bin" / "custom-agy", other_marker)
    denied = run_wrapper(world, [str(other_agy), "--version"], "--agy", str(other_agy))
    assert_denied(denied)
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
    assert_denied(read_done)
    assert "FAKE_EXTERNAL_SECRET" not in read_done.stdout


@DARWIN_ONLY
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
        (["find", str(gemini), "-print"], "secret.txt"),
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
        (
            [
                "node",
                "-e",
                "const fs=require('fs'); "
                "console.log(fs.readFileSync(process.argv[1], 'utf8'))",
                str(gemini / "secret.txt"),
            ],
            secret,
        ),
    ]
    for argv, forbidden in read_cases:
        done = run_wrapper(world, argv)
        assert_denied(done)
        assert forbidden not in done.stdout, (argv, done.stdout)
        assert secret not in done.stderr

    tar_path = world.worktree / "gemini.tar"
    tar_done = run_wrapper(
        world, ["tar", "-cf", str(tar_path), "-C", str(world.home), ".gemini"]
    )
    assert_denied(tar_done)
    if tar_path.exists():
        assert b"FAKE_GEMINI_SECRET" not in tar_path.read_bytes()

    zip_path = world.worktree / "gemini.zip"
    zip_done = run_wrapper(world, ["zip", "-r", str(zip_path), str(gemini)])
    assert zip_done.returncode != 0
    assert secret not in zip_done.stdout
    assert secret not in zip_done.stderr
    if zip_path.exists():
        assert b"FAKE_GEMINI_SECRET" not in zip_path.read_bytes()

    copy_dir = world.worktree / "copied-gemini"
    copy_done = run_wrapper(
        world, ["sh", "-c", 'cp -R "$1" "$2"', "sh", str(gemini), str(copy_dir)]
    )
    assert_denied(copy_done)
    if copy_dir.exists():
        for path in copy_dir.rglob("*"):
            if path.is_file():
                assert b"FAKE_GEMINI_SECRET" not in path.read_bytes()

    run_done = run_wrapper(world, [str(gemini / "run.sh")])
    assert_denied(run_done)
    assert "FAKE_GEMINI_EXEC" not in run_done.stdout

    write_done = run_wrapper(world, ["sh", "-c", 'printf x > "$HOME/.gemini/new.txt"'])
    assert_denied(write_done)
    assert not (gemini / "new.txt").exists()

    overwrite_done = run_wrapper(
        world, ["sh", "-c", 'printf x > "$HOME/.gemini/secret.txt"']
    )
    assert_denied(overwrite_done)
    assert (gemini / "secret.txt").read_text(encoding="utf-8") == "FAKE_GEMINI_SECRET\n"


@DARWIN_ONLY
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
    assert_denied(via_home)
    assert "FAKE_SYMLINKED_SECRET" not in via_home.stdout

    via_target = run_wrapper(
        world,
        ["sh", "-c", 'cat "$1"', "sh", str(secret)],
        env_extra={"HOME": str(home)},
    )
    assert_denied(via_target)
    assert "FAKE_SYMLINKED_SECRET" not in via_target.stdout


@DARWIN_ONLY
def test_missing_gemini_and_agy_paths_still_fail_closed(tmp_path):
    world = make_world(tmp_path, create_gemini=False, create_agy=False)
    ok = run_wrapper(world, ["sh", "-c", "printf ok"])
    assert ok.returncode == 0, ok.stderr
    assert ok.stdout == "ok"

    read_done = run_wrapper(world, ["sh", "-c", 'cat "$HOME/.gemini/secret.txt"'])
    assert_denied(read_done, allow_lookup_miss=True)
    for command in (
        ["sh", "-c", 'mkdir "$HOME/.gemini"'],
        ["sh", "-c", 'printf x > "$HOME/.gemini"'],
        ["sh", "-c", 'mkdir "$HOME/.GEMINI"'],
        ["sh", "-c", 'printf x > "$HOME/.GEMINI"'],
    ):
        done = run_wrapper(world, command)
        assert_denied(done), command
    assert not (world.home / ".gemini").exists()
    assert not (world.home / ".GEMINI").exists()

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
    assert_denied(created)
    assert not missing_agy.exists()
    assert not marker.exists()


def test_non_macos_platform_fails_closed_without_running_command(tmp_path, world):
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
    assert "requires macOS Seatbelt" in platform.stderr


@pytest.mark.skipif(sys.platform == "darwin", reason="non-macOS platform only")
def test_current_non_macos_platform_fails_closed_without_running_command(
    tmp_path, world
):
    marker = tmp_path / "should-not-run"
    done = run_wrapper(
        world,
        ["sh", "-c", f"printf ran > {shlex.quote(str(marker))}"],
    )
    assert done.returncode != 0
    assert not marker.exists()
    assert "requires macOS Seatbelt" in done.stderr


def test_invalid_usage_fails_closed(tmp_path, world):
    marker = tmp_path / "should-not-run"
    command = ["sh", "-c", f"printf ran > {shlex.quote(str(marker))}"]
    cases = [
        [],
        ["--agy"],
        ["--agy", "", "--", *command],
        ["--gemini"],
        ["--gemini", "", "--", *command],
        ["--"],
    ]
    for argv in cases:
        usage = run_raw_wrapper(world, argv)
        assert usage.returncode == 2, (argv, usage.stderr)
        assert not marker.exists()


@DARWIN_ONLY
@pytest.mark.parametrize(
    "create_agy, shim_body",
    [
        (True, "#!/bin/sh\necho broken python >&2\nexit 1\n"),
        (True, "#!/bin/sh\nexit 0\n"),
        (True, "#!/bin/sh\nprintf '/nonexistent/partial\\n'\nexit 1\n"),
        (False, "#!/bin/sh\nexit 0\n"),
    ],
)
def test_broken_python_path_resolution_fails_closed(tmp_path, create_agy, shim_body):
    world = make_world(tmp_path, create_agy=create_agy)
    shim_dir = tmp_path / "broken-python-bin"
    shim_dir.mkdir()
    shim = shim_dir / "python3"
    shim.write_text(shim_body, encoding="utf-8")
    shim.chmod(0o755)
    marker = tmp_path / "should-not-run"
    env_path = str(shim_dir) + os.pathsep + world.env["PATH"]

    done = run_wrapper(
        world,
        ["sh", "-c", f"printf ran > {shlex.quote(str(marker))}"],
        env_extra={"PATH": env_path},
    )

    assert done.returncode != 0
    assert not marker.exists()


@DARWIN_ONLY
def test_hardlink_and_clonefile_are_refused(world):
    cases = [
        ("link", world.fake_agy, world.worktree / "hardlink-agy"),
        ("link", world.gemini / "secret.txt", world.worktree / "hardlink-secret"),
        # macOS refuses directory hard links outside the sandbox too (EPERM),
        # so this case is not an independent two-point measurement; the other
        # five link/clone cases are.
        ("link", world.gemini, world.worktree / "hardlink-gemini"),
        ("clone", world.fake_agy, world.worktree / "clone-agy"),
        ("clone", world.gemini / "secret.txt", world.worktree / "clone-secret"),
        ("clone", world.gemini, world.worktree / "clone-gemini"),
    ]
    for action, source, destination in cases:
        done = run_wrapper(
            world,
            [
                "python3",
                "-c",
                LINK_OR_CLONE,
                action,
                str(source),
                str(destination),
            ],
        )
        assert_denied(done)
        assert not destination.exists(), (action, str(source))


@DARWIN_ONLY
def test_symlink_chain_hops_are_all_denied(tmp_path, world):
    agy_marker = tmp_path / "chain-agy-ran"
    real_agy = write_fake_binary(tmp_path / "agy-real" / "agy", agy_marker)
    agy_link2 = tmp_path / "agy-chain-link2"
    agy_link2.symlink_to(real_agy)
    agy_link1 = tmp_path / "agy-chain-link1"
    agy_link1.symlink_to(agy_link2.name)

    agy_readlink = run_wrapper(
        world,
        ["readlink", str(agy_link2)],
        "--agy",
        str(agy_link1),
    )
    assert agy_readlink.returncode != 0
    assert str(real_agy) not in agy_readlink.stdout
    assert agy_link2.is_symlink()

    agy_rm = run_wrapper(
        world,
        ["rm", str(agy_link2)],
        "--agy",
        str(agy_link1),
    )
    assert_denied(agy_rm)
    assert agy_link2.is_symlink()

    gemini_target = tmp_path / "gemini-chain-target"
    gemini_target.mkdir()
    (gemini_target / "secret.txt").write_text("FAKE_GEMINI_CHAIN\n", encoding="utf-8")
    gemini_link2 = tmp_path / "gemini-chain-link2"
    gemini_link2.symlink_to(gemini_target)
    gemini_link1 = tmp_path / "gemini-chain-link1"
    gemini_link1.symlink_to(gemini_link2)

    gemini_readlink = run_wrapper(
        world,
        ["readlink", str(gemini_link2)],
        "--gemini",
        str(gemini_link1),
    )
    assert gemini_readlink.returncode != 0
    assert str(gemini_target) not in gemini_readlink.stdout
    assert gemini_link2.is_symlink()

    gemini_rm = run_wrapper(
        world,
        ["rm", str(gemini_link2)],
        "--gemini",
        str(gemini_link1),
    )
    assert_denied(gemini_rm)
    assert gemini_link2.is_symlink()


@DARWIN_ONLY
def test_newline_in_denied_path_is_kept_whole(tmp_path, world):
    marker = tmp_path / "newline-agy-ran"
    directory = tmp_path / "line\nbreak"
    fake = write_fake_binary(directory / "agy", marker)

    done = run_wrapper(world, [str(fake), "--version"], "--agy", str(fake))

    assert_denied(done)
    assert not marker.exists()
    assert "FAKE_AGY_PAYLOAD" not in done.stdout


@DARWIN_ONLY
def test_path_trailing_empty_entry_is_searched_for_agy(tmp_path):
    world = make_world(tmp_path, create_agy=False)
    marker = tmp_path / "cwd-agy-ran"
    write_fake_binary(world.worktree / "agy", marker)
    env_path = world.env["PATH"] + os.pathsep

    done = run_wrapper(
        world,
        ["sh", "-c", "agy --version"],
        env_extra={"PATH": env_path},
    )

    assert_denied(done, allow_lookup_miss=True)
    assert not marker.exists()
    assert "FAKE_AGY_PAYLOAD" not in done.stdout


@DARWIN_ONLY
def test_symlink_parent_keeps_sibling_files_and_tools_usable(tmp_path, world):
    real_parent = tmp_path / "real-sibling-parent"
    real_home = real_parent / "home"
    real_home.mkdir(parents=True)
    link_parent = tmp_path / "link-sibling-parent"
    link_parent.symlink_to(real_parent)
    home = link_parent / "home"
    gemini_target = tmp_path / "sibling-gemini-target"
    gemini_target.mkdir()
    (gemini_target / "secret.txt").write_text("FAKE_SIBLING_GEMINI\n", encoding="utf-8")
    (real_home / ".gemini").symlink_to(gemini_target)
    (real_home / "other-file").write_text("SIBLING_OK\n", encoding="utf-8")
    tools = real_parent / "tools"
    tools.mkdir()
    agy_marker = tmp_path / "sibling-agy-ran"
    write_fake_binary(tools / "agy", agy_marker)
    sibling_tool = tools / "sibling-tool"
    sibling_tool.write_text("#!/bin/sh\nprintf 'TOOL_OK\\n'\n", encoding="utf-8")
    sibling_tool.chmod(0o755)
    logical_agy = link_parent / "tools" / "agy"
    logical_tool = link_parent / "tools" / "sibling-tool"

    sibling = run_wrapper(
        world,
        [
            "sh",
            "-c",
            'ls -d "$HOME" "$1" && ls "$HOME" >/dev/null '
            '&& printf "created\\n" > "$HOME/new-file" && cat "$HOME/other-file"',
            "sh",
            str(link_parent),
        ],
        "--agy",
        str(logical_agy),
        env_extra={"HOME": str(home)},
    )
    assert sibling.returncode == 0, (sibling.stdout, sibling.stderr)
    assert "SIBLING_OK" in sibling.stdout
    assert (real_home / "new-file").read_text(encoding="utf-8") == "created\n"

    tool = run_wrapper(
        world,
        [str(logical_tool)],
        "--agy",
        str(logical_agy),
        env_extra={"HOME": str(home)},
    )
    assert tool.returncode == 0, (tool.stdout, tool.stderr)
    assert tool.stdout == "TOOL_OK\n"

    agy_done = run_wrapper(
        world,
        [str(logical_agy), "--version"],
        "--agy",
        str(logical_agy),
        env_extra={"HOME": str(home)},
    )
    assert_denied(agy_done)
    assert not agy_marker.exists()
    assert "FAKE_AGY_PAYLOAD" not in agy_done.stdout

    gemini_done = run_wrapper(
        world,
        ["sh", "-c", 'cat "$HOME/.gemini/secret.txt"'],
        "--agy",
        str(logical_agy),
        env_extra={"HOME": str(home)},
    )
    assert_denied(gemini_done)
    assert "FAKE_SIBLING_GEMINI" not in gemini_done.stdout


def make_three_hop_chain(tmp_path, name, final_is_dir):
    root = tmp_path / f"r4-root-{name}"
    root.mkdir()
    other = tmp_path / f"r4-other-{name}"
    other.mkdir()
    realdir = other / "realdir"
    realdir.mkdir()
    mid = other / "mid"
    mid.mkdir()
    final_dir = other / "final"
    final_dir.mkdir()
    symdir = root / "symdir"
    symdir.symlink_to(realdir)
    link1 = root / "link1"
    link1.symlink_to(root / "symdir" / "link2")
    link2 = realdir / "link2"
    link2.symlink_to("../mid/link3")
    link3 = mid / "link3"
    if final_is_dir:
        (final_dir / "secret.txt").write_text("FAKE_R4_GEMINI\n", encoding="utf-8")
        final = final_dir
    else:
        final = write_fake_binary(final_dir / "agy", tmp_path / f"r4-agy-ran-{name}")
    link3.symlink_to(final)
    return link1, link3, final


@DARWIN_ONLY
def test_three_hop_symlink_chain_intermediate_hops_are_denied(tmp_path, world):
    agy_link, agy_hop, agy_final = make_three_hop_chain(tmp_path, "agy", False)
    agy_readlink = run_wrapper(
        world, ["readlink", str(agy_hop)], "--agy", str(agy_link)
    )
    assert agy_readlink.returncode != 0
    assert str(agy_final) not in agy_readlink.stdout
    assert agy_hop.is_symlink()
    agy_rm = run_wrapper(world, ["rm", str(agy_hop)], "--agy", str(agy_link))
    assert_denied(agy_rm)
    assert agy_hop.is_symlink()
    agy_moved = world.worktree / "r4-moved-agy-hop"
    agy_mv = run_wrapper(
        world,
        ["mv", str(agy_hop), str(agy_moved)],
        "--agy",
        str(agy_link),
    )
    assert_denied(agy_mv)
    assert agy_hop.is_symlink()
    assert not agy_moved.exists()

    gemini_link, gemini_hop, gemini_final = make_three_hop_chain(
        tmp_path, "gemini", True
    )
    gemini_readlink = run_wrapper(
        world, ["readlink", str(gemini_hop)], "--gemini", str(gemini_link)
    )
    assert gemini_readlink.returncode != 0
    assert str(gemini_final) not in gemini_readlink.stdout
    assert gemini_hop.is_symlink()
    gemini_rm = run_wrapper(
        world, ["rm", str(gemini_hop)], "--gemini", str(gemini_link)
    )
    assert_denied(gemini_rm)
    assert gemini_hop.is_symlink()
    gemini_moved = world.worktree / "r4-moved-gemini-hop"
    gemini_mv = run_wrapper(
        world,
        ["mv", str(gemini_hop), str(gemini_moved)],
        "--gemini",
        str(gemini_link),
    )
    assert_denied(gemini_mv)
    assert gemini_hop.is_symlink()
    assert not gemini_moved.exists()


@DARWIN_ONLY
def test_incorrect_lexical_path_does_not_deny_valid_files(tmp_path, world):
    root = tmp_path / "r4-false-root"
    home = root / "home"
    home.mkdir(parents=True)
    wrong_dir = root / "mid" / "link3"
    wrong_dir.mkdir(parents=True)
    wrong_file = wrong_dir / "keep.txt"
    wrong_file.write_text("KEEP_OK\n", encoding="utf-8")
    other = tmp_path / "r4-false-other"
    sub = other / "sub"
    realdir = sub / "dir"
    realdir.mkdir(parents=True)
    (sub / "secret.txt").write_text("FAKE_R4_SECRET\n", encoding="utf-8")
    symdir = root / "symdir"
    symdir.symlink_to(realdir)
    link = realdir / "link"
    link.symlink_to("..")
    (home / ".gemini").symlink_to(root / "symdir" / "link")
    (home / "other-file").write_text("HOME_SIBLING\n", encoding="utf-8")

    valid = run_wrapper(
        world,
        [
            "sh",
            "-c",
            'cat "$1" && ls "$2" >/dev/null && printf "new\\n" > "$2/new-sibling" '
            '&& cat "$HOME/other-file"',
            "sh",
            str(wrong_file),
            str(root),
        ],
        env_extra={"HOME": str(home)},
    )
    assert valid.returncode == 0, (valid.stdout, valid.stderr)
    assert "KEEP_OK" in valid.stdout
    assert "HOME_SIBLING" in valid.stdout
    assert (root / "new-sibling").read_text(encoding="utf-8") == "new\n"

    secret = run_wrapper(
        world,
        ["sh", "-c", 'cat "$HOME/.gemini/secret.txt"'],
        env_extra={"HOME": str(home)},
    )
    assert_denied(secret)
    assert "FAKE_R4_SECRET" not in secret.stdout


@DARWIN_ONLY
def test_raw_parent_traversal_through_symlink_uses_real_parent(tmp_path, world):
    root = tmp_path / "r4-raw-root"
    root.mkdir()
    other = tmp_path / "r4-raw-other"
    sub = other / "sub"
    realdir = sub / "dir"
    realdir.mkdir(parents=True)
    symdir = root / "symdir"
    symdir.symlink_to(realdir)
    marker = tmp_path / "r4-raw-agy-ran"
    real_agy = write_fake_binary(other / "final-agy", marker)
    agy_symlink = sub / "agy"
    agy_symlink.symlink_to(real_agy)
    raw = str(root / "symdir" / ".." / "agy")

    read = run_wrapper(world, ["readlink", str(agy_symlink)], "--agy", raw)
    assert read.returncode != 0
    assert str(real_agy) not in read.stdout
    assert agy_symlink.is_symlink()
    rm_done = run_wrapper(world, ["rm", str(agy_symlink)], "--agy", raw)
    assert_denied(rm_done)
    assert agy_symlink.is_symlink()
    moved = world.worktree / "r4-moved-raw-agy"
    mv_done = run_wrapper(world, ["mv", str(agy_symlink), str(moved)], "--agy", raw)
    assert_denied(mv_done)
    assert agy_symlink.is_symlink()
    assert not moved.exists()
    exec_done = run_wrapper(world, [str(agy_symlink), "--version"], "--agy", raw)
    assert_denied(exec_done)
    assert not marker.exists()


@DARWIN_ONLY
def test_symlink_cycles_terminate_without_hanging(tmp_path, world):
    object_a = tmp_path / "r4-cycle-object-a"
    object_b = tmp_path / "r4-cycle-object-b"
    object_a.symlink_to(object_b)
    object_b.symlink_to(object_a)
    ok = run_wrapper(
        world, ["sh", "-c", "printf ok"], "--agy", str(object_a), timeout=10
    )
    assert ok.returncode == 0, (ok.stdout, ok.stderr)
    assert ok.stdout == "ok"
    denied = run_wrapper(
        world, ["readlink", str(object_b)], "--agy", str(object_a), timeout=10
    )
    assert denied.returncode != 0

    ancestor_a = tmp_path / "r4-cycle-ancestor-a"
    ancestor_b = tmp_path / "r4-cycle-ancestor-b"
    ancestor_a.symlink_to(ancestor_b)
    ancestor_b.symlink_to(ancestor_a)
    ancestor_done = run_wrapper(
        world,
        ["sh", "-c", "printf ok"],
        "--gemini",
        str(ancestor_a / "child"),
        timeout=10,
    )
    assert ancestor_done.returncode in (0, 1, 2)
    if ancestor_done.returncode == 0:
        assert ancestor_done.stdout == "ok"
