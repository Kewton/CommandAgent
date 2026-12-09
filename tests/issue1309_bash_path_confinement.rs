#![cfg(unix)]

//! Issue #1309 Phase 1 (RC-1, RC-2, RC-4): the Bash path-confinement guard
//! must allow workspace-confined reads that it used to refuse, while keeping
//! every write, outward symlink, outside path, and unverifiable read refused.
//!
//! These tests drive the public predicates directly. They never run a shell,
//! never set an environment variable, and never copy a file or change a mode.

use std::path::{Path, PathBuf};

use commandagent::tools::bash::path_confinement_rejection;
use commandagent::tools::path_guard::ensure_bash_read_target;

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

/// A fixture under `CARGO_TARGET_TMPDIR`, never under a read-allowed system
/// prefix such as `/tmp`, so an outward symlink target cannot be admitted as a
/// system path on Linux.
fn fixture_tempdir() -> tempfile::TempDir {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("issue1309");
    std::fs::create_dir_all(&base).unwrap();
    tempfile::tempdir_in(base).unwrap()
}

fn fixture() -> Fixture {
    let dir = fixture_tempdir();
    let root = dir.path().join("ws");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("file.py"), "def foo():\n    pass\n").unwrap();
    std::fs::write(root.join("sub/file.py"), "x").unwrap();
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret"), "x").unwrap();
    std::os::unix::fs::symlink(&outside, root.join("linked-outside")).unwrap();
    std::os::unix::fs::symlink(&outside, root.join("sub/link")).unwrap();
    let root = root.canonicalize().unwrap();
    Fixture { _dir: dir, root }
}

/// Issue #1309 review blocker: two calls of a function that runs `cd sub` leave
/// the shell in `sub/sub`, where the outward symlink sits. No other `link`
/// exists, so only the function-definition mark can refuse the command.
fn punctuation_fixture() -> Fixture {
    let dir = fixture_tempdir();
    let root = dir.path().join("ws");
    std::fs::create_dir_all(root.join("sub/sub")).unwrap();
    std::fs::write(root.join("sub/sub/file.py"), "x").unwrap();
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret"), "x").unwrap();
    std::fs::write(outside.join("pwn"), "x").unwrap();
    std::os::unix::fs::symlink(&outside, root.join("sub/sub/link")).unwrap();
    let root = root.canonicalize().unwrap();
    Fixture { _dir: dir, root }
}

/// Issue #1309 RC-1: a >255-byte `/`-less read word names no directory entry,
/// so the read proof exempts only its `ENAMETOOLONG` leaf.
#[test]
fn rc1_allows_long_slashless_read_word_at_root() {
    let fixture = fixture();
    let root = &fixture.root;
    let long = "a".repeat(300);

    assert!(
        ensure_bash_read_target(root, &long).is_ok(),
        "an over-long leaf names no entry and its parent is proven"
    );
    for command in [
        format!("python -c \"{long}\""),
        format!("python -c '{long}'"),
    ] {
        assert!(
            path_confinement_rejection(&command, root).is_none(),
            "{command}"
        );
    }

    // The write side keeps no exemption for the same word.
    assert!(
        path_confinement_rejection(&format!("printf x > {long}"), root).is_some(),
        "a write target must not inherit the read-side exemption"
    );
}

/// Issue #1309 RC-1: the same exemption applies to the base-joined form after a
/// `cd sub`, where the joined path contains `/` but its final component is the
/// over-long word. The write proof is not run for these read words.
#[test]
fn rc1_allows_long_slashless_read_word_after_cd_sub() {
    let fixture = fixture();
    let root = &fixture.root;
    let long = "a".repeat(300);
    let script = format!("import os; print({})", "a".repeat(280));

    for word in [long, script] {
        let command = format!("cd sub && python -c \"{word}\"");
        assert!(
            path_confinement_rejection(&command, root).is_none(),
            "{command}"
        );
    }

    // A write target after the same `cd` stays strict.
    let command = format!("cd sub && printf x > {}", "a".repeat(300));
    assert!(
        path_confinement_rejection(&command, root).is_some(),
        "{command}"
    );
}

/// Issue #1309 RC-2: `cd <root>` stays at the root base, and a parenthesis pair
/// inside quotes is not a shell function definition.
#[test]
fn rc2_allows_root_cd_with_quoted_parens() {
    let fixture = fixture();
    let root = &fixture.root;
    let root_text = root.to_string_lossy();

    for command in [
        format!("cd {root_text} && python -c \"import os; print(os.getcwd())\""),
        format!("cd {root_text} && sed -i \"s/a/b()/\" file.py"),
        format!("cd {root_text} && sed -i \"s/a/b( )/\" file.py"),
        format!("cd {root_text}/. && python -c \"print(1)\""),
        // The loop keyword is only harmless when the root `cd` is normalized
        // away; otherwise it makes the working directory undecidable.
        format!("cd {root_text} && for i in 1; do true; done; python -c \"print(1)\""),
    ] {
        assert!(
            path_confinement_rejection(&command, root).is_none(),
            "{command}"
        );
    }

    // A quoted keyword operand after a real `cd` is data, not a shell keyword.
    for command in [
        "cd sub && grep \"function\" file.py".to_string(),
        "cd sub && grep \"for\" file.py".to_string(),
        // With a non-root `cd`, an unquoted `()` pair is still a function
        // definition; the scan must ignore this one because it is quoted.
        "cd sub && python -c \"print()\"".to_string(),
    ] {
        assert!(
            path_confinement_rejection(&command, root).is_none(),
            "{command}"
        );
    }
}

/// Issue #1309 RC-4: `head`, `tail`, and `wc` are read-only pipeline partners,
/// and the read-only `grep` flags keep the pattern a data word.
#[test]
fn rc4_allows_sed_piped_to_head_tail_wc() {
    let fixture = fixture();
    let root = &fixture.root;
    let root_text = root.to_string_lossy();

    for command in [
        format!("cd {root_text} && sed -n '/def foo/,/^ def /p' file.py | head -50"),
        format!("cd {root_text} && sed -n '/def foo/,/^ def /p' file.py | tail -n 5"),
        format!("cd {root_text} && sed -n '/def foo/,/^ def /p' file.py | wc -l"),
        "sed -n '/def foo/,/^ def /p' file.py | head -50".to_string(),
        "grep -rn --include=\"*.py\" \"/s\\|/cm\" . | head -30".to_string(),
        "grep -r '/x' . | wc -l".to_string(),
        "grep -A 2 '/x' file.py | tail -3".to_string(),
    ] {
        assert!(
            path_confinement_rejection(&command, root).is_none(),
            "{command}"
        );
    }
}

/// Issue #1309 RC-2 safety: normalizing `cd <root>` must not drop an earlier
/// candidate base, so an outward symlink under `sub` is still reached.
#[test]
fn security_monotonic_bases_after_cd_root() {
    let fixture = fixture();
    let root = &fixture.root;
    let root_text = root.to_string_lossy();

    for command in [
        format!("cd sub && cd {root_text} && cat link/secret"),
        "cd sub && cd . && cat link/secret".to_string(),
    ] {
        assert!(
            path_confinement_rejection(&command, root).is_some(),
            "{command}"
        );
    }

    // An inside file after the same sequence stays allowed.
    let allowed = format!("cd sub && cd {root_text} && cat file.py");
    assert!(
        path_confinement_rejection(&allowed, root).is_none(),
        "{allowed}"
    );
}

/// Issue #1309 review blocker: a function definition whose name ends in a
/// non-identifier character is still a definition. Two calls can move the cwd
/// to `sub/sub`, where the outward symlink sits, so the command is refused.
#[test]
fn security_punctuated_function_definitions_stay_undecidable() {
    let fixture = punctuation_fixture();
    let root = &fixture.root;

    for command in [
        ":() { cd sub; }; :; :; tee link/pwn",
        "f-() { cd sub; }; f-; f-; cat link/secret",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "{command}"
        );
    }
}

/// Issue #1309 RC-4 safety: the sed/awk write files and the refused `grep`
/// flags keep their path reading, and `sort`/`uniq` are not admitted as
/// data-filter partners.
#[test]
fn security_argument_roles_rejects_writes_and_dangerous_flags() {
    let fixture = fixture();
    let root = &fixture.root;
    let outside = "/root/.ssh/leak";

    for command in [
        format!("sed -n '/a/w {outside}' file.py"),
        "sed -n '1w sub/link/leak' file.py".to_string(),
        format!("sed -n '1p' file.py | sort -o {outside}"),
        format!("sed -n '1p' file.py | uniq {outside}"),
        "grep -R \"/root/.ssh\" .".to_string(),
        "grep --dereference-recursive \"/root/.ssh/x\" .".to_string(),
        "grep --exclude-from=/root/.ssh/x foo .".to_string(),
        "grep -A /root/.ssh/x pat a.txt".to_string(),
    ] {
        assert!(
            path_confinement_rejection(&command, root).is_some(),
            "{command}"
        );
    }
}

/// Issue #1309 safety: outside writes, home-relative reads, a dynamic read, and
/// an unquoted heredoc stay refused. `find /` names the filesystem root, which
/// the read proof admits as a system prefix on the base as well, so the
/// outside-spelling case uses `/root`.
#[test]
fn security_outside_paths_and_unquoted_heredoc_stay_blocked() {
    let fixture = fixture();
    let root = &fixture.root;

    for command in [
        "cat > /tmp/out.txt".to_string(),
        "cat > /root/.ssh/out.txt".to_string(),
        "ls ~/.cache/pip".to_string(),
        "cat $FILE".to_string(),
        "find /root -name foo".to_string(),
        "python - <<EOF\n$(cat /etc/passwd)\nEOF".to_string(),
    ] {
        assert!(
            path_confinement_rejection(&command, root).is_some(),
            "{command}"
        );
    }

    // The issue's `find / -name foo` spelling is not newly admitted by this
    // change: it stays exactly as the base reads it (the root candidate is
    // allowed), and no write or outward-symlink word was added to it.
    assert!(
        path_confinement_rejection("find / -name foo", root).is_none(),
        "the filesystem-root read is unchanged from base"
    );
}
