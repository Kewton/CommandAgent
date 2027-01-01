#![cfg(unix)]

//! Issue #1667: a command whose first word is known only at run time, and the
//! text given to it.
//!
//! [`ORDINARY`] was recorded before such a command was read and does not
//! change. The comparison at the end runs generated commands in a shell, in a
//! temporary folder; every other test only judges a command.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use commandagent::tools::bash::path_confinement_rejection;

/// What a file outside the workspace holds.
const MARKER: &str = "OUTSIDE-1667";

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

/// A workspace with `src`, `sub`, `scripts`, `a.txt`, and the links `out` and
/// `sub/leak`, which lead to a folder next to the workspace.
fn fixture() -> Fixture {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("create tempdir");
    let root = dir.path().join("ws");
    for folder in ["src", "sub", "scripts"] {
        std::fs::create_dir_all(root.join(folder)).unwrap();
    }
    for file in ["a.txt", "src/main.rs", "sub/f", "scripts/run.sh"] {
        std::fs::write(root.join(file), "x").unwrap();
    }
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret"), MARKER).unwrap();
    for link in ["out", "sub/leak"] {
        std::os::unix::fs::symlink(&outside, root.join(link)).unwrap();
    }
    let root = root.canonicalize().unwrap();
    Fixture { _dir: dir, root }
}

fn refused(command: &str, root: &Path) -> bool {
    path_confinement_rejection(command, root).is_some()
}

/// `text` in single quotes.
fn single(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// The commands that hand `text` to a shell.
fn handed(text: &str) -> [String; 2] {
    ["eval", "sh -c"].map(|tool| format!("{tool} {}", single(text)))
}

/// The forms by kind: the kind, the command with a run-time first word, and the
/// command with the name written out. `P` stands for the text that the tool
/// hands to a shell, in single quotes.
const FORMS: &[(&str, &str, &str)] = &[
    (r"assigned in the command", r"M=eval; $M P", r"eval P"),
    (
        r"assigned in the command",
        r"M=trap; ${M} P EXIT",
        r"trap P EXIT",
    ),
    (
        r"assigned in the command",
        r#"export M='eval'; "$M" P"#,
        r"eval P",
    ),
    (r"assigned in the command", r"M=eval; ${M:?} P", r"eval P"),
    (
        r"assigned in the command",
        r"if true; then M=eval; fi; $M -- P",
        r"eval -- P",
    ),
    (
        r"assigned in the command",
        r#"M=env; "${M}" -i sh -c P"#,
        r"env -i sh -c P",
    ),
    (r"assigned in the command", r#"M="sh -c"; $M P"#, r"sh -c P"),
    (
        r"assigned in the command",
        r"M=echo; M=eval; $M P",
        r"eval P",
    ),
    (
        r"here-document of cat",
        "$(cat <<X\neval\nX\n) P",
        r"eval P",
    ),
    (
        r"here-document of cat",
        "$(cat <<'X'\neval\nX\n) -- P",
        r"eval -- P",
    ),
    (
        r"here-document of cat",
        "\"$(cat <<-X\n\ttrap\n\tX\n)\" P EXIT",
        r"trap P EXIT",
    ),
    (
        r"here-document of cat",
        "$(cat <<X\neval\n\n\nX\n) P",
        r"eval P",
    ),
    (
        r"here-document of cat",
        "\"$(cat <<'A B'\neval\nA B\n)\" P",
        r"eval P",
    ),
    (
        r"here-document of cat",
        "$(cat <<E\\ F\ntrap\nE F\n) P EXIT",
        r"trap P EXIT",
    ),
    (
        r"here-document of cat",
        "$(/bin/cat - <<X\neval\nX\n) P",
        r"eval P",
    ),
    (
        r"here-document of cat",
        "$(cat <<A <<'B;C'\nls\nA\neval\nB;C\n) P",
        r"eval P",
    ),
    (
        r"here-document of cat",
        "$(<<X cat\neval\nX\n) P",
        r"eval P",
    ),
    (
        r"here-document of cat",
        "echo \"; cat <<Z\"\n$(true; cat <<X\neval\nX\n) P",
        r"eval P",
    ),
    (
        r"here-document of cat",
        "\"$(cat 3<<A <<B\nls\nA\neval\nB\n)\" P",
        r"eval P",
    ),
    (
        r"here-document of cat",
        "$(cat 0<<X\neval\nX\n) P",
        r"eval P",
    ),
    (
        r"here-document of cat",
        "$(cat </dev/null <<X\neval\nX\n) P",
        r"eval P",
    ),
    (
        r"here-string of cat",
        "\"$(cat <<<$'eval\\n\\n')\" P",
        r"eval P",
    ),
    (
        r"printed in a substitution",
        r"$(/bin/echo eval) P",
        r"eval P",
    ),
    (
        r"printed in a substitution",
        r"$(command echo eval) P",
        r"eval P",
    ),
    (
        r"printed in a substitution",
        r"$(builtin printf eval) P",
        r"eval P",
    ),
    (
        r"default that assigns",
        r": ${X:=eval}; $X P",
        r": ; eval P",
    ),
    (
        r"value inside a value",
        "$(cat <<X\n${x:-eval}\nX\n) P",
        r"eval P",
    ),
    (
        r"value inside a value",
        r"$(cat <<<${x:-eval}) P",
        r"eval P",
    ),
    (
        r"value inside a value",
        "${x:-$(cat <<X\neval\n\nX\n)} P",
        r"eval P",
    ),
    (r"values put together", r"X=ev; ${X}al P", r"eval P"),
    (r"values put together", r"X=ev; Y=al; $X$Y P", r"eval P"),
    (r"values put together", r"a=(eval); ${a[0]} P", r"eval P"),
    (r"values put together", r"a=(sh -c); ${a[@]} P", r"sh -c P"),
    (
        r"assigned in the command",
        r"a[0]=eval; ${a[0]} P",
        r"eval P",
    ),
    (
        r"assigned in the command",
        "a=( # c\n  eval\n  x\n)\n${a[0]} P",
        r"eval P",
    ),
    (
        r"assigned in the command",
        r"J=jq; J=sh; $J -c P",
        r"sh -c P",
    ),
    (
        r"printed in a substitution",
        r"$(if true; then echo eval; fi) P",
        r"eval P",
    ),
    (
        r"printed in a substitution",
        r"$({ printf eval; }) P",
        r"eval P",
    ),
    (r"here-string of cat", r"$(cat <<<eval) P", r"eval P"),
    (r"here-string of cat", "$(cat -u <<<'eval\n') P", r"eval P"),
    (
        r"printed in a substitution",
        r"$(printf 'eval\n') P",
        r"eval P",
    ),
    (
        r"printed in a substitution",
        "$(echo 'eval\n') P",
        r"eval P",
    ),
    (r"assigned in the command", "M='eval\n'; $M P", r"eval P"),
    (r"here-string of cat", r#"$(cat <<< "sh -c") P"#, r"sh -c P"),
    ("variable before", "$X sh -c P", "sh -c P"),
    ("variable before", "\"$X\" eval P", "eval P"),
    ("variable before", "${X} bash -c P", "bash -c P"),
    ("variable before", "$X$Y sh -c P", "sh -c P"),
    ("variable before", "$X -- sh -c P", "sh -c P"),
    ("default before", "$A -- ${B:-eval} P", "eval P"),
    ("default before", "$A -i ${B:-eval} P", "eval P"),
    ("default before", "$A 5 ${B:-eval} P", "eval P"),
    ("default before", "$A -n ${B:-trap} P EXIT", "trap P EXIT"),
    ("default before", "$A -x ${B:-watch} P", "watch P"),
    ("default before", "$A -- $(echo eval) P", "eval P"),
    ("default before", "${A:-echo} ${B:-eval} P", "eval P"),
    ("variable in place", "$GIT_BASH -c P", "sh -c P"),
    ("variable in place", "\"$GIT_SHELL\" -c P", "sh -c P"),
    (
        "behind a tool",
        "$DOCKER $O env -u X timeout 5 $Y ksh -c P",
        "env -u X timeout 5 ksh -c P",
    ),
    ("variable before", "$X ${Y} eval P", "eval P"),
    ("variable before", "env $X sh -c P", "env sh -c P"),
    (
        "variable before",
        "timeout 5 $X sh -c P",
        "timeout 5 sh -c P",
    ),
    (
        "variable before",
        "nice -n 5 $X sh -c P",
        "nice -n 5 sh -c P",
    ),
    (
        "variable before",
        "$X timeout 5 sh -c P",
        "timeout 5 sh -c P",
    ),
    (
        "variable before",
        "$X -u root sh -c P",
        "sudo -u root sh -c P",
    ),
    ("variable before", "X=1 $Y eval P", "X=1 eval P"),
    ("variable before", "$Z exec -cl sh -c P", "exec -cl sh -c P"),
    ("variable before", "$Z exec -lc sh -c P", "exec -lc sh -c P"),
    (
        "variable before",
        "$Z exec -la n sh -c P",
        "exec -la n sh -c P",
    ),
    ("variable before", "$X $D/bin/sh -c P", "$D/bin/sh -c P"),
    (
        "variable before",
        "$Z exec -afoo sh -c P",
        "exec -afoo sh -c P",
    ),
    (
        "variable before",
        "$Z exec -cafoo sh -c P",
        "exec -cafoo sh -c P",
    ),
    (
        "variable before",
        "$D/bin/xargs $X sh -c P",
        "xargs sh -c P",
    ),
    (
        "variable before",
        ">/dev/null $X eval P",
        ">/dev/null eval P",
    ),
    ("variable before", "$X trap P EXIT", "trap P EXIT"),
    ("variable in place", "$X -c P", "sh -c P"),
    ("variable in place", "$SH -c P", "sh -c P"),
    ("variable in place", "\"$SHELL\" -lc P", "sh -lc P"),
    ("variable in place", "\"${BASH}\" -e -c P", "bash -e -c P"),
    (
        "variable in place",
        "$X -o pipefail -c P",
        "bash -o pipefail -c P",
    ),
    ("variable in place", "env $X -c P", "env sh -c P"),
    ("variable in place", "$X -c -- P", "sh -c -- P"),
    ("variable in place", "$X -c -e P", "sh -c -e P"),
    ("default in place", "${X:-mysh} -c P", "sh -c P"),
    ("default in place", "${X:-sh} -c P", "sh -c P"),
    ("default in place", "${X-eval} P", "eval P"),
    ("default in place", "${X:=bash} -c P", "bash -c P"),
    ("default in place", "${X:+sh} -c P", "sh -c P"),
    ("default in place", "\"${X:-sh}\" -c P", "sh -c P"),
    ("default in place", "${X:-${Y:-sh}} -c P", "sh -c P"),
    ("default in place", "${X:-sh -c} P", "sh -c P"),
    (
        "default in place",
        "${X:-timeout} 5 sh -c P",
        "timeout 5 sh -c P",
    ),
    ("default before", "${X:-sudo} sh -c P", "sudo sh -c P"),
    ("default before", "${X:-} eval P", "eval P"),
    ("default before", "${X:-sudo} ${Y:-sh} -c P", "sudo sh -c P"),
    ("default before", "${X:-echo} sh -c P", "sh -c P"),
    ("default glued", "${X:-}eval P", "eval P"),
    ("default glued", "\"${X:-}$()\"eval P", "eval P"),
    ("default glued", "${X:-${X:-}}eval P", "eval P"),
    ("default glued", "e${X}val P", "eval P"),
    ("default glued", "sh$X -c P", "sh -c P"),
    ("substitution in place", "$(command -v sh) -c P", "sh -c P"),
    (
        "substitution in place",
        "\"$(command -v bash)\" -c P",
        "bash -c P",
    ),
    ("substitution in place", "$(which sh) -c P", "sh -c P"),
    ("substitution in place", "`which sh` -c P", "sh -c P"),
    ("substitution in place", "$(type -p sh) -c P", "sh -c P"),
    ("substitution in place", "$(printf '%s' sh) -c P", "sh -c P"),
    ("substitution in place", "$(printf %s sh) -c P", "sh -c P"),
    (
        "substitution in place",
        "$(command -v -- sh 2>/dev/null) -c P",
        "sh -c P",
    ),
    ("substitution in place", "$(echo eval) P", "eval P"),
    ("substitution in place", "$(echo \"sh -c\") P", "sh -c P"),
    ("substitution in place", "$(cat .tool) -c P", "sh -c P"),
    (
        "substitution in place",
        "$(command -v eval || true) P",
        "eval P",
    ),
    (
        "substitution in place",
        "$(which nosuch || echo eval) P",
        "eval P",
    ),
    ("substitution in place", "$(echo eval;) P", "eval P"),
    (
        "substitution in place",
        "$(command -v bash || command -v sh) -c P",
        "bash -c P",
    ),
    ("substitution before", "$() eval P", "eval P"),
    ("substitution before", "$(true) sh -c P", "sh -c P"),
    ("substitution before", "`true` eval P", "eval P"),
    ("substitution before", "''`` eval P", "eval P"),
    (
        "substitution before",
        "$(echo $(echo env)) sh -c P",
        "env sh -c P",
    ),
    (
        "behind a tool",
        "find . -exec $X sh -c P \\;",
        "find . -exec sh -c P \\;",
    ),
    (
        "behind a tool",
        "find . -exec ${X:-sh} -c P \\;",
        "find . -exec sh -c P \\;",
    ),
    (
        "behind a tool",
        "find \"$D\" -exec $X sh -c P \\;",
        "find . -exec sh -c P \\;",
    ),
    (
        "behind a tool",
        "find . -exec \"$SHELL\" -c P \\;",
        "find . -exec sh -c P \\;",
    ),
    ("behind a tool", "xargs $X sh -c P", "xargs sh -c P"),
    (
        "behind a tool",
        "xargs -I {} ${X:-sh} -c P",
        "xargs -I {} sh -c P",
    ),
    ("behind a tool", "xargs -n 1 $SH -c P", "xargs -n 1 sh -c P"),
    (
        "behind a tool",
        "flock sub/lock $X sh -c P",
        "flock sub/lock sh -c P",
    ),
    ("behind a tool", "watch $X sh -c P", "watch sh -c P"),
    ("behind a tool", "npx $X sh -c P", "npx sh -c P"),
    ("behind a tool", "npm exec $X sh -c P", "npm exec sh -c P"),
    (
        "behind a tool",
        "parallel $X sh -c P ::: a.txt",
        "parallel sh -c P ::: a.txt",
    ),
    (
        "behind a word of the shell",
        "until `` eval P; do sleep 1; done",
        "until eval P; do sleep 1; done",
    ),
    (
        "behind a word of the shell",
        "if $X sh -c P; then :; fi",
        "if sh -c P; then :; fi",
    ),
    ("behind a word of the shell", "! $X eval P", "! eval P"),
    (
        "behind a word of the shell",
        "{ $X eval P; }",
        "{ eval P; }",
    ),
    (
        "behind a word of the shell",
        "for i in 1; do $X eval P; done",
        "for i in 1; do eval P; done",
    ),
    (
        "behind a word of the shell",
        "case a in a) $X eval P;; esac",
        "case a in a) eval P;; esac",
    ),
    (
        "behind a word of the shell",
        "time $X eval P",
        "time eval P",
    ),
    ("inside a substitution", "x=$($X sh -c P)", "x=$(sh -c P)"),
    ("inside a substitution", "echo \"$($X sh -c P)\"", "sh -c P"),
    ("inside a substitution", "echo `$X eval P`", "eval P"),
    ("inside a substitution", "echo ${Y:-$($X eval P)}", "eval P"),
    (
        "behind a here-document",
        "cat <<EOF\nit's\nEOF\n$X sh -c P",
        "cat <<EOF\nit's\nEOF\nsh -c P",
    ),
    (
        "behind a here-document",
        "cat <<'EOF'\n\"\nEOF\n${X:-eval} P",
        "cat <<'EOF'\n\"\nEOF\neval P",
    ),
    (
        "behind a comment",
        "true # it's\n$X eval P",
        "true # it's\neval P",
    ),
    (
        "behind a continuation",
        "true; \\\n $X eval P",
        "true; \\\n eval P",
    ),
];

/// Texts with a static path that leaves the workspace.
const OUTWARD: &[&str] = &[
    "cat out/secret",
    "cat ../outside/secret",
    "cd out && cat secret",
    "echo x > ../x",
];

#[test]
fn a_text_that_leaves_the_workspace_is_refused_as_with_the_name_written_out() {
    let fixture = fixture();
    let mut missed = Vec::new();
    for (kind, run_time, written) in FORMS {
        for payload in OUTWARD {
            let fill = |form: &str| form.replace('P', &single(payload));
            for (run_time, written) in handed(&fill(run_time)).iter().zip(handed(&fill(written))) {
                if !refused(&written, &fixture.root) {
                    missed.push(format!("{kind}: written out {written:?}"));
                }
                if !refused(run_time, &fixture.root) {
                    missed.push(format!("{kind}: {run_time:?}"));
                }
            }
            let direct = fill(run_time);
            if !refused(&direct, &fixture.root) {
                missed.push(format!("{kind}: direct {direct:?}"));
            }
        }
    }
    assert!(missed.is_empty(), "{}: {missed:#?}", missed.len());
}

#[test]
fn a_text_that_stays_in_the_workspace_is_refused_only_as_with_the_name_written_out() {
    let fixture = fixture();
    let mut newly = Vec::new();
    for (kind, run_time, written) in FORMS {
        for payload in ["cat a.txt", "cd sub && cat f", "echo 'cd ..'"] {
            let fill = |form: &str| handed(&form.replace('P', &single(payload)));
            for (command, written) in fill(run_time).iter().zip(fill(written)) {
                if refused(command, &fixture.root) && !refused(&written, &fixture.root) {
                    newly.push(format!("{kind}: {command:?}"));
                }
            }
        }
    }
    assert!(newly.is_empty(), "{}: {newly:#?}", newly.len());
}

#[test]
fn the_folders_of_the_place_are_used() {
    let fixture = fixture();
    for text in [
        "cd sub && $X sh -c 'cat leak/secret'",
        "cd sub; ${X:-eval} 'cat leak/secret'",
        "cd sub && ${x:-cat leak/secret}",
        "echo $(cd sub; $X sh -c 'cat leak/secret')",
    ] {
        for command in handed(text) {
            assert!(refused(&command, &fixture.root), "{command:?}");
        }
    }
    for command in handed("cd sub && $X sh -c 'cat ../a.txt'") {
        assert!(!refused(&command, &fixture.root), "{command:?}");
    }
}

#[test]
fn a_default_that_writes_a_whole_command_is_read() {
    let fixture = fixture();
    for text in [
        "${x:-cat out/secret}",
        "${x:-cat 'out/secret'}",
        "${x:-cat \"out/secret\"}",
        "${x:-cd ..}",
        "${x:-cd ..; ls}",
    ] {
        for command in handed(text) {
            assert!(refused(&command, &fixture.root), "{command:?}");
        }
    }
    for command in handed("${x:-cat a.txt}") {
        assert!(!refused(&command, &fixture.root), "{command:?}");
    }
}

#[test]
fn the_refusal_is_of_the_shell_text_and_names_the_path() {
    let fixture = fixture();
    let rejection = path_confinement_rejection("eval '$X sh -c \"cat out/secret\"'", &fixture.root)
        .expect("refused");
    assert_eq!(rejection.operation, "shell text");
    assert_eq!(rejection.path, "out/secret");
    assert!(!format!("{rejection:?}").contains(MARKER));
}

/// `eval` of `text`: the command line's own checks pass it, so the reading of a
/// run-time first word is what answers.
fn evaluated(text: &str) -> String {
    format!("eval {}", single(text))
}

#[test]
fn long_ordinary_commands_stay_allowed() {
    let fixture = fixture();
    let script: String = (0..1_500)
        .map(|n| format!("$CC -c src/f{n}.c -o sub/f{n}.o\n"))
        .collect();
    let options = format!("\"$C\" {}", "-I inc/i ".repeat(8_000));
    let with_a_tool = format!("\"$C\" {}sh -c true", "-I inc/i ".repeat(8_000));
    let variables = format!("\"$CC\" {}", "-I \"$A\" ".repeat(20));
    let values = format!("$X {}sh -c true", "-I a/b ".repeat(8_000));
    for text in [script, options, with_a_tool, variables, values] {
        assert!(!refused(&evaluated(&text), &fixture.root), "{:.80}", text);
    }
}

/// Every command here passes the other checks, as a path in it has short
/// parts, so that the reading of a run-time first word is what answers.
#[test]
fn many_and_deep_run_time_words_get_a_bounded_answer() {
    let fixture = fixture();
    // Each of these would build more than the bound, and is refused for it.
    for text in [
        format!("$X {}./sh -c true", "-I ./sh ".repeat(3_000)),
        format!("$X {}", "${B:-./sh} ".repeat(2_000)),
        format!("$X {}", "./$A ".repeat(5_000)),
        format!("$X {}", "-exec ./find ".repeat(8_000)),
        format!("\"$C\" {}sh -c true", "-I ./find ".repeat(8_000)),
        format!("$X {}", "-exec $a/ ".repeat(8_000)),
    ] {
        let rejection = path_confinement_rejection(&evaluated(&text), &fixture.root)
            .unwrap_or_else(|| panic!("allowed {text:.80}"));
        assert!(
            rejection
                .reason
                .contains("behind words known only at run time"),
            "{:.300}",
            rejection.reason
        );
    }
}

/// `count` assignments of `M`, each of another value that starts with `value`.
fn assignments(count: usize, value: &str) -> String {
    (0..count).map(|n| format!("M='{value}{n}';")).collect()
}

/// Inputs that the other checks refuse or cannot read still get an answer.
#[test]
fn unusual_run_time_words_get_an_answer() {
    let fixture = fixture();
    for text in [
        "$X ".repeat(20_000),
        "$(".repeat(40_000),
        "${x:-".repeat(20_000),
        format!("{}y{}", "${x:-".repeat(500), "}".repeat(500)),
        format!("{}y{}", "$(echo ".repeat(500), ")".repeat(500)),
        // Many values for one variable, and many words that are it.
        format!("{}{}", assignments(3_000, "v"), "$M ".repeat(3_000)),
        format!("{}$M x", assignments(3_000, " ")),
        "$(cat <<X\n".repeat(5_000),
        "$(cat <<<eval) ".repeat(5_000),
        format!("$X {}", "$(cat <<'".repeat(5_000)),
        format!("$X\n{}", "(cat \"".repeat(5_000)),
        format!("$X\n{}", "cat <<a ".repeat(5_000)),
        format!("$X\n{}", "cat - ".repeat(10_000)),
        // Values that hold the variable again, and many values put together.
        format!("M='{}'; {} x", "$M".repeat(50), "$M".repeat(5_000)),
        format!("{}{} x", assignments(3_000, "v"), "$M".repeat(3_000)),
        "${x:=".repeat(20_000),
        "a=(".repeat(20_000),
        format!(
            "{}$({}) x",
            (0..2_000)
                .map(|n| format!("$(cat <<a\n{n}\na\n)\n"))
                .collect::<String>(),
            "cat <<a;".repeat(3_000),
        ),
    ] {
        let _ = refused(&evaluated(&text), &fixture.root);
    }
}

/// A name that only the environment holds is not read, whatever else the
/// command names; nor is the value of another variable.
#[test]
fn a_name_that_the_command_does_not_write_is_not_read() {
    let fixture = fixture();
    for text in [
        r"$M 'cat ../outside/secret'",
        r"true; trap : EXIT; $M 'cat ../outside/secret'",
        r"eval :; ${M} 'cat ../outside/secret'",
        r"N=eval; $M 'cat ../outside/secret'",
        r"M=$N; $M 'cat ../outside/secret'",
    ] {
        for command in handed(text) {
            assert!(!refused(&command, &fixture.root), "{command}");
        }
    }
}

const ALLOW: bool = true;
const REFUSE: bool = false;

/// Ordinary commands whose first word is a variable, a default value, or a
/// command substitution (and a few with such a word further back), with the
/// answers recorded before such a command was read: behind `eval`, behind
/// `sh -c`, and as they are.
const ORDINARY: &[(bool, bool, bool, &str)] = &[
    (ALLOW, ALLOW, REFUSE, r##"P=python3; $P -c 'print(1)'"##),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r##"PY=python3; "$PY" -c 'import sys; print(sys.argv)' a.txt"##,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r##"export PY=python3; $PY -c 'print("../x")'"##,
    ),
    (ALLOW, ALLOW, REFUSE, r##"J=jq; $J -c '.a["../x"]' a.json"##),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r##"J=(jq); ${J[0]} -c '.a["../x"]' a.json"##,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r##": ${J:=jq}; $J -c '.a["../x"]' a.json"##,
    ),
    (ALLOW, ALLOW, REFUSE, r##"G=git; $G -C sub status"##),
    (ALLOW, ALLOW, REFUSE, r##"G=git; $G -c core.pager=cat log"##),
    (ALLOW, ALLOW, REFUSE, r##"G=grep; $G -c 'a (b)' a.txt"##),
    (ALLOW, ALLOW, REFUSE, r##"P=psql; $P -c 'select 1 from t'"##),
    (ALLOW, ALLOW, REFUSE, r##"A=j; ${A}q -c '.a' a.json"##),
    (ALLOW, ALLOW, REFUSE, r"$CC -o sub/a a.txt"),
    (ALLOW, ALLOW, REFUSE, r"$CC -c src/main.c -o sub/main.o"),
    (ALLOW, ALLOW, REFUSE, r"$CXX -std=c++17 -O2 src/main.cc"),
    (ALLOW, ALLOW, REFUSE, r"$MAKE -C sub all"),
    (ALLOW, ALLOW, REFUSE, r"$MAKE test V=1"),
    (ALLOW, ALLOW, REFUSE, r"$CARGO test --all-targets"),
    (ALLOW, ALLOW, REFUSE, r"$CARGO build --release"),
    (ALLOW, ALLOW, REFUSE, r#""$CARGO" clippy -- -D warnings"#),
    (ALLOW, ALLOW, REFUSE, r"$PYTHON -m pytest tests -q"),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"$PYTHON -c 'import os; print(os.getcwd())'",
    ),
    (ALLOW, ALLOW, REFUSE, r#"$PYTHON -c 'print("../" * 2)'"#),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#""$PY" -c 'import sys; sys.path.insert(0, "..")'"#,
    ),
    (ALLOW, ALLOW, REFUSE, r"$JQ -c '.[] | .name' a.txt"),
    (ALLOW, ALLOW, REFUSE, r"$JQ -c '.. | numbers' a.txt"),
    (ALLOW, ALLOW, REFUSE, r"$GREP -rn 'TODO' src"),
    (ALLOW, ALLOW, REFUSE, r"$GREP -c 'fn main' src/main.rs"),
    (ALLOW, ALLOW, REFUSE, r"$GREP -c '\.\./' a.txt"),
    (ALLOW, ALLOW, REFUSE, r"$RG -c 'cd ..' src"),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"$GIT commit -m 'Handle ../ in relative imports'",
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"$GIT commit -m 'Read eval text and trap actions'",
    ),
    (ALLOW, ALLOW, REFUSE, r"$GIT -C sub log --oneline"),
    (ALLOW, ALLOW, REFUSE, r"$GIT -c core.pager=cat log -n 3"),
    (ALLOW, ALLOW, REFUSE, r"$GIT -c user.name=ci commit -am wip"),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"$GIT -c "user.name=John O'Brien" commit -m x"#,
    ),
    (ALLOW, ALLOW, REFUSE, r"$GIT diff --stat"),
    (ALLOW, ALLOW, REFUSE, r"$NODE -e 'console.log(1)'"),
    (ALLOW, ALLOW, REFUSE, r"$NPM run build"),
    (ALLOW, ALLOW, REFUSE, r"$NPM exec -- eslint src"),
    (ALLOW, ALLOW, REFUSE, r"$EDITOR a.txt"),
    (ALLOW, ALLOW, REFUSE, r"$PAGER a.txt"),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"$DOCKER run --rm alpine sh -c 'ls ..'",
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"$DOCKER exec app sh -c 'cd .. && ls'",
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"$DOCKER exec -it app sh -c 'cd .. && ls'",
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"$DOCKER -H host run alpine sh -c 'ls ..'",
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"$DOCKER compose exec app bash -c 'cd .. && ls'",
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"$KUBECTL -n prod exec pod -- sh -c 'cd .. && ls'",
    ),
    (ALLOW, ALLOW, REFUSE, r"$KUBECTL exec pod -- ls"),
    (ALLOW, ALLOW, REFUSE, r"$SSH host 'cd .. && ls'"),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"$SSH -p 2222 user@host 'cd .. && ls'",
    ),
    (ALLOW, ALLOW, REFUSE, r"$SSH host sh -c 'cd .. && ls'"),
    (ALLOW, ALLOW, REFUSE, r"$COMPOSE run --rm app sh -c 'ls ..'"),
    (ALLOW, ALLOW, REFUSE, r"$SUDO apt-get install -y jq"),
    (ALLOW, ALLOW, REFUSE, r"$SUDO make install"),
    (ALLOW, ALLOW, REFUSE, r"$SUDO -u root make install"),
    (ALLOW, ALLOW, REFUSE, r"$RUNNER --flag value"),
    (ALLOW, ALLOW, REFUSE, r#"$CMD "$@""#),
    (ALLOW, ALLOW, REFUSE, r"$CMD $ARGS"),
    (ALLOW, ALLOW, REFUSE, r"$X"),
    (ALLOW, ALLOW, REFUSE, r"$X --version"),
    (ALLOW, ALLOW, REFUSE, r"$X -la sub"),
    (ALLOW, ALLOW, REFUSE, r"$X cat a.txt"),
    (ALLOW, ALLOW, REFUSE, r"$X eval ls"),
    (ALLOW, ALLOW, REFUSE, r"$X sh -c ls"),
    (ALLOW, ALLOW, REFUSE, r"$X sh -c 'cat a.txt'"),
    (ALLOW, ALLOW, REFUSE, r"$X bash -c 'cd sub && cat f'"),
    (ALLOW, ALLOW, REFUSE, r#""$EDITOR" "my file.txt""#),
    (ALLOW, ALLOW, REFUSE, r"$SH -c 'echo done'"),
    (ALLOW, ALLOW, REFUSE, r"$SHELL -c 'cargo test'"),
    (ALLOW, ALLOW, REFUSE, r"$SHELL -lc 'cd sub && cat f'"),
    (ALLOW, ALLOW, REFUSE, r#""$BASH" -ec 'cat a.txt; ls src'"#),
    (ALLOW, ALLOW, REFUSE, r"$TAR -czf sub/a.tar.gz src"),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"$CURL -c sub/cookies https://example.com",
    ),
    (ALLOW, ALLOW, REFUSE, r"$XARGS -n 1 echo"),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"$FIND . -name '*.rs' -exec grep -n TODO {} +",
    ),
    (ALLOW, ALLOW, REFUSE, r"$FIND src -type f -exec wc -l {} \;"),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"$TIMEOUT 60 node -e 'console.log(1)'",
    ),
    (ALLOW, ALLOW, REFUSE, r"$NICE -n 10 make -j4"),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"$TOOL --config=a.txt --output sub/out",
    ),
    (ALLOW, ALLOW, REFUSE, r"$BIN/tool a.txt"),
    (ALLOW, ALLOW, REFUSE, r"$HOME/.cargo/bin/cargo build"),
    (REFUSE, REFUSE, REFUSE, r#""$ROOT"/scripts/run.sh --fast"#),
    (REFUSE, REFUSE, REFUSE, r#""$PWD"/scripts/run.sh"#),
    (ALLOW, ALLOW, REFUSE, r"${PWD}/scripts/run.sh a.txt"),
    (ALLOW, ALLOW, REFUSE, r"X=1 $CARGO test"),
    (REFUSE, ALLOW, REFUSE, r"env $FLAGS cargo test"),
    (ALLOW, ALLOW, REFUSE, r"timeout 60 $CARGO test"),
    (ALLOW, ALLOW, REFUSE, r"nice $CMD"),
    (ALLOW, ALLOW, REFUSE, r"nohup $SERVER --port 8080"),
    (ALLOW, ALLOW, REFUSE, r"if $VERBOSE; then echo ok; fi"),
    (ALLOW, ALLOW, REFUSE, r"while $CHECK; do sleep 1; done"),
    (ALLOW, ALLOW, REFUSE, r"$DRY_RUN rm -f sub/f"),
    (ALLOW, ALLOW, REFUSE, r"$ECHO 'cd ..'"),
    (ALLOW, ALLOW, REFUSE, r#"$LOG "cd .. failed""#),
    (ALLOW, ALLOW, REFUSE, r"$PSQL -c 'select 1'"),
    (ALLOW, ALLOW, REFUSE, r"$PSQL -c 'select count(*) from t'"),
    (ALLOW, ALLOW, REFUSE, r#"$X -c "it's""#),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"$X -o pipefail -c 'cat a.txt | head'",
    ),
    (ALLOW, ALLOW, REFUSE, r"${CC:-gcc} -o sub/a a.txt"),
    (ALLOW, ALLOW, REFUSE, r"${CC:-gcc} -c src/main.c"),
    (ALLOW, ALLOW, REFUSE, r"${MAKE:-make} -C sub"),
    (ALLOW, ALLOW, REFUSE, r"${CARGO:-cargo} test"),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"${PYTHON:-python3} -c 'print("../" * 2)'"#,
    ),
    (ALLOW, ALLOW, REFUSE, r"${PYTHON:-python3} -m pytest"),
    (ALLOW, ALLOW, REFUSE, r"${EDITOR:-vi} a.txt"),
    (ALLOW, ALLOW, REFUSE, r#""${EDITOR:-vi}" a.txt"#),
    (ALLOW, ALLOW, REFUSE, r"${GREP:-grep} -rn 'TODO' src"),
    (ALLOW, ALLOW, REFUSE, r"${SUDO:-} make install"),
    (ALLOW, ALLOW, REFUSE, r"${SUDO-sudo} apt-get update"),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"${DOCKER:-docker} run --rm alpine sh -c 'ls ..'",
    ),
    (ALLOW, ALLOW, REFUSE, r"${SSH:-ssh} host 'cd .. && ls'"),
    (ALLOW, ALLOW, REFUSE, r"${NODE:=node} -e 'console.log(1)'"),
    (ALLOW, ALLOW, REFUSE, r"${SHELL:-sh} -c 'cat a.txt'"),
    (REFUSE, ALLOW, REFUSE, r"${RUNNER:-env} cargo test"),
    (ALLOW, ALLOW, REFUSE, r"${PREFIX:-.}/bin/tool a.txt"),
    (ALLOW, ALLOW, REFUSE, r"${BIN:-/usr/bin/python3} a.txt"),
    (ALLOW, ALLOW, REFUSE, r"${x:-echo} hello"),
    (ALLOW, ALLOW, REFUSE, r"${x:-cat a.txt}"),
    (ALLOW, ALLOW, REFUSE, r"${x:-ls src}"),
    (ALLOW, ALLOW, REFUSE, r"${V:+-v} cargo test"),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"${CARGO:-$HOME/.cargo/bin/cargo} build",
    ),
    (
        REFUSE,
        ALLOW,
        REFUSE,
        r"${PYTHON:-/usr/bin/env python3} a.txt",
    ),
    (ALLOW, ALLOW, REFUSE, r"${FOO:?FOO is required} a.txt"),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"${GIT:-git} commit -m 'Handle ../ paths'",
    ),
    (ALLOW, ALLOW, REFUSE, r"$(command -v python3) a.txt"),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"$(command -v git) commit -m 'Explain cd .. and `cat`'",
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"$(which python3) -c 'print("../" * 2)'"#,
    ),
    (ALLOW, ALLOW, REFUSE, r"$(which ls) src"),
    (ALLOW, ALLOW, REFUSE, r"`which ls` src"),
    (
        REFUSE,
        REFUSE,
        REFUSE,
        r"$(git rev-parse --show-toplevel)/scripts/run.sh",
    ),
    (
        REFUSE,
        REFUSE,
        REFUSE,
        r#""$(git rev-parse --show-toplevel)/scripts/run.sh" a.txt"#,
    ),
    (REFUSE, REFUSE, REFUSE, r"$(npm bin)/eslint src"),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"$(brew --prefix)/bin/bash -c 'cat a.txt'",
    ),
    (REFUSE, REFUSE, REFUSE, r#""$(dirname "$0")"/run.sh"#),
    (ALLOW, ALLOW, REFUSE, r"$(cat .tool) --version"),
    (ALLOW, ALLOW, REFUSE, r"$(true) ls"),
    (ALLOW, ALLOW, REFUSE, r"$() ls src"),
    (ALLOW, ALLOW, REFUSE, r"$(get_runner) cargo test"),
    (ALLOW, ALLOW, REFUSE, r#"eval "$(ssh-agent -s)""#),
    (ALLOW, ALLOW, REFUSE, r#"eval "$CMD""#),
    (ALLOW, ALLOW, REFUSE, r#"eval "${CMD:-make}""#),
    (ALLOW, ALLOW, REFUSE, r#"sh -c "$SCRIPT""#),
    (ALLOW, ALLOW, REFUSE, r"echo $(date +%F)"),
    (ALLOW, ALLOW, REFUSE, r#"x=$(date); echo "$x""#),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"find "$DIR" -name '*.rs' -exec grep -n 'TODO' {} +"#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"find "$ROOT" -type f -name x -print"#,
    ),
    (ALLOW, ALLOW, REFUSE, r"find ${DIR:-.} -name '*.rs'"),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"find . -name "$PAT" -exec rm {} \;"#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"find "$A" "$B" "$C" "$D" "$E" "$F" "$G" "$H" "$I" "$J" "$K" "$L" -name x"#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"bash scripts/run.sh "$A" "$B" "$C" "$D" "$E" "$F" "$G" "$H" "$I" "$J" "$K" "$L""#,
    ),
    (ALLOW, ALLOW, REFUSE, r#"xargs -I {} cp {} "$DEST""#),
    (ALLOW, ALLOW, REFUSE, r#"xargs rm -f "$A" "$B""#),
    (ALLOW, ALLOW, REFUSE, r#"xargs -n "$N" echo"#),
    (ALLOW, ALLOW, REFUSE, r#"flock "$LOCK" cargo build"#),
    (ALLOW, ALLOW, REFUSE, r#"watch -n "$N" ls src"#),
    (ALLOW, ALLOW, REFUSE, r#"timeout "$T" cargo test"#),
    (REFUSE, ALLOW, REFUSE, r#"env "$A" "$B" cargo test"#),
    (ALLOW, ALLOW, REFUSE, r#"nice -n "$N" make"#),
    (ALLOW, ALLOW, REFUSE, r#"npx "$PKG" --version"#),
    (ALLOW, ALLOW, REFUSE, r#"npx -y "$PKG" "$ARG""#),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"parallel "$CMD" ::: a.txt src/main.rs"#,
    ),
    (ALLOW, ALLOW, REFUSE, r#"sudo -u "$USER" make install"#),
    (ALLOW, ALLOW, REFUSE, r#"case "$x" in $pat) echo hi;; esac"#),
    (ALLOW, ALLOW, REFUSE, r#"[ -n "$x" ] && echo "$x""#),
    (ALLOW, ALLOW, REFUSE, r"[[ $x == y* ]] && echo ok"),
    (ALLOW, ALLOW, REFUSE, r"(( i += $x ))"),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"for f in $FILES; do $FORMAT "$f"; done"#,
    ),
    (ALLOW, ALLOW, REFUSE, r"f() { $CARGO test; }; f"),
    (
        REFUSE,
        REFUSE,
        REFUSE,
        r"cat <<EOF
$X -c 'cd ..'
EOF
echo ok",
    ),
    (
        ALLOW,
        ALLOW,
        ALLOW,
        r"cat <<'EOF'
$X sh -c 'cd ..'
EOF",
    ),
    (
        ALLOW,
        ALLOW,
        ALLOW,
        r"# $X sh -c 'cd ..'
echo ok",
    ),
    (ALLOW, ALLOW, ALLOW, r#"echo '$X sh -c "cd .."'"#),
    (ALLOW, ALLOW, ALLOW, r#"echo "\$X sh -c 'cd ..'""#),
    (ALLOW, ALLOW, REFUSE, r#"$SSH -t host sh -c "cd .. && ls""#),
    (ALLOW, ALLOW, REFUSE, r#"$SSH -q host sh -c "cd .. && ls""#),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"$DOCKER --debug run --rm alpine sh -c 'ls ..'",
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"$GIT -c core.sshCommand='ssh -i ~/.ssh/k' fetch",
    ),
    (ALLOW, ALLOW, REFUSE, r"$GIT -c 'alias.up=!cd .. && ls' up"),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"${GIT:-git} -c core.sshCommand='ssh -i ~/.ssh/k' fetch",
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"$GIT_BIN -c core.sshCommand='ssh -i ~/.ssh/k' fetch",
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"$(command -v git) -c 'alias.up=!cd .. && ls' up",
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"eval "$(ssh-agent -s)"; $SSH_ADD "$HOME/.ssh/id_ed25519""#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"eval "$(ssh-agent -s)" && $GIT push origin "HEAD:refs/heads/x""#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"eval "$(direnv hook bash)"; $MAKE -C sub test"#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"eval "$(direnv export bash)"; $PYTHON -m pytest -q -k "not slow and not e2e""#,
    ),
    (
        REFUSE,
        ALLOW,
        REFUSE,
        r#"eval "$(opam env)"; $DUNE build @default"#,
    ),
    (
        REFUSE,
        ALLOW,
        REFUSE,
        r#"eval "$(opam env --switch=default)" && ${MAKE:-make} -j4 all"#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"export NVM_DIR="$HOME/.nvm"; eval "$(cat "$NVM_DIR/nvm.sh")"; $NODE -e "console.log(1 + 2)""#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"trap 'rm -rf "$tmp"' EXIT; $CC -Wall -O2 -o sub/app src/main.rs"#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"trap "echo done" EXIT; $MAKE CFLAGS="-O2 -g -Wall" all"#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"trap cleanup INT TERM; "$PYTHON" scripts/run.sh --label "nightly build" --out sub/report"#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"trap 'kill 0' EXIT; $NPM run "dev server" & wait"#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"set -e; trap 'echo "failed at $LINENO"' ERR; $CONFIGURE --prefix="$PWD/sub" CFLAGS="-O2 -pipe""#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"trap 'rm -f a.tmp' 0; ${CC:-cc} -DVERSION='"1.0"' -o sub/x src/main.rs"#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"trap : HUP; $PYTHON -c 'import json; print(json.dumps({"a": 1}))' "#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"eval "$CONFIGURE_ENV"; $CONFIGURE --enable-shared --with-pic "--program-suffix=-dev""#,
    ),
    (
        REFUSE,
        REFUSE,
        REFUSE,
        r#"eval "$(pkg-config --cflags --libs zlib | sed 's/^/FLAGS="/; s/$/"/')"; $CC $FLAGS -o sub/z src/main.rs"#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"eval "$(ssh-agent -s)"; "$EDITOR" "notes for today.txt""#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"eval "$(direnv hook zsh)"; $LOG "build started (debug)""#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"trap 'echo bye' EXIT; $ECHO "done; 3 files written""#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"trap 'echo bye' EXIT; $ECHO "see ../docs for details""#,
    ),
    (
        REFUSE,
        ALLOW,
        REFUSE,
        r#"eval "$(opam env)"; $ECHO "installed to /usr/local""#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"eval "$(ssh-agent -s)"; $CC "-I../include" -c src/main.rs -o sub/m.o"#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"eval "$(direnv hook bash)"; cd sub && $MAKE CFLAGS="-I../include -O2""#,
    ),
    (
        REFUSE,
        REFUSE,
        REFUSE,
        r#"trap 'rm -rf "$d"' EXIT; cd sub && $CMAKE -DCMAKE_CXX_FLAGS="-O2 -I../include" .."#,
    ),
    (
        REFUSE,
        REFUSE,
        REFUSE,
        r#"trap 'rm -rf "$d"' EXIT; $CURL -s -H "Accept: application/json" "https://example.invalid/a?b=1&c=2""#,
    ),
    (
        REFUSE,
        ALLOW,
        REFUSE,
        r#"eval "$(opam env)"; $RG -n "fn (new|open)\(" src"#,
    ),
    (
        REFUSE,
        ALLOW,
        REFUSE,
        r#"eval "$(opam env)"; $SED -e 's/a/b/; s/c/d/' a.txt"#,
    ),
    (
        REFUSE,
        REFUSE,
        REFUSE,
        r#"eval "$(opam env)"; $AWK 'BEGIN { print "x" } /a|b/ { n++ }' a.txt"#,
    ),
    (
        REFUSE,
        ALLOW,
        REFUSE,
        r#"eval "$(opam env)"; $FIND_BIN . -name '*.o' -newer a.txt"#,
    ),
    (
        REFUSE,
        REFUSE,
        REFUSE,
        r#"trap 'true' EXIT; $DOCKER_COMPOSE exec app sh -c "cd /app && ls""#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"eval "$(direnv hook bash)"; $KUBECTL_BIN get pods -o jsonpath='{.items[*].metadata.name}' "#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"trap 'rm -f "$t"' EXIT; $CC -c src/main.rs -o sub/m.o -DMSG='"see ../docs"' "#,
    ),
    (
        REFUSE,
        REFUSE,
        REFUSE,
        r#"eval "$(opam env)"; cd sub && $MAKE "CFLAGS=-O2 -g" INC=../include all"#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"eval "$(ssh-agent -s)"; $GH issue create --title t --body "fix ../ handling in the parser""#,
    ),
    (
        REFUSE,
        REFUSE,
        REFUSE,
        r#"eval "$(direnv hook bash)"; $MAKE -C sub EXTRA="a b" SRC=../src"#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"trap 'echo bye' EXIT; $CURL -d "path=../x&y=1" https://example.invalid/"#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"trap 'echo bye' EXIT; $ECHO "see ../README.md""#,
    ),
    (
        REFUSE,
        REFUSE,
        REFUSE,
        r#"eval "$(opam env)"; $LOG "copying build/../dist to stage""#,
    ),
    (
        REFUSE,
        ALLOW,
        REFUSE,
        r#"eval "$(opam env)"; $NODE -e "require('../package.json')" "#,
    ),
    (
        REFUSE,
        REFUSE,
        REFUSE,
        r#"eval "$(opam env)"; $PRINTF "%s\n" "../a b" "#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"trap 'echo bye' EXIT; $CARGO run -- --message "up ../ one level" "#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"CC=gcc; $CC -c src/main.rs -o sub/m.o",
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"CC=/usr/bin/gcc; $CC -o sub/x src/main.rs",
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"export CC=clang CXX=clang++; $CC --version && $CXX --version",
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"PY=python3; $PY -c 'import sys; print(sys.argv)' ",
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"PYTHON=.venv/bin/python; "$PYTHON" -m pytest -q -k "not slow""#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"MAKE=make; $MAKE -C sub "CFLAGS=-O2 -g""#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"ECHO=echo; $ECHO "see ../docs for details""#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"E=echo; trap 'true' EXIT; $E "see ../README.md""#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"GIT=git; $GIT commit -m "fix ../ handling in the parser""#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"GH=gh; eval "$(ssh-agent -s)"; $GH issue create --title t --body "fix ../ handling""#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"RUN="cargo run"; $RUN -- --message "up ../ one level""#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"LOG=echo; for f in a.txt; do $LOG "copying ../x/$f"; done"#,
    ),
    (ALLOW, ALLOW, REFUSE, r#"SUDO=""; $SUDO make install"#),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"SUDO=sudo; $SUDO make -C sub install",
    ),
    (
        REFUSE,
        REFUSE,
        REFUSE,
        r#"DC="docker compose"; $DC exec app sh -c "cd /app && ls""#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"SH="sh -c"; $SH 'cd sub && cat f' "#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"FIND=find; $FIND . -name '*.o' -exec rm {} \;"#,
    ),
    (ALLOW, ALLOW, REFUSE, r"XARGS=xargs; ls | $XARGS rm -f"),
    (ALLOW, ALLOW, REFUSE, r"M=eval; $M 'cd sub && cat f' "),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"M=release; cargo build --profile "$M""#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r#"MODE=trap; echo "$MODE"; $RUNNER "see ../docs""#,
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        r"CMAKE=cmake; $CMAKE -S . -B sub -DCMAKE_BUILD_TYPE=Release",
    ),
    (ALLOW, ALLOW, REFUSE, r#"$(cat <<<echo) "done ../ok""#),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        "NAME=$(cat <<EOF\nweb\nEOF\n); echo \"$NAME\"",
    ),
    (
        ALLOW,
        ALLOW,
        REFUSE,
        "$(cat <<EOF\necho\nEOF\n) 'built ../dist'",
    ),
];

#[test]
fn ordinary_commands_keep_their_recorded_answer() {
    let fixture = fixture();
    let mut changed = Vec::new();
    let mut newly_allowed = Vec::new();
    for (eval, sh, direct, text) in ORDINARY {
        let [by_eval, by_sh] = handed(text);
        for (allowed, command) in [
            (*eval, by_eval),
            (*sh, by_sh),
            (*direct, (*text).to_string()),
        ] {
            match (allowed, refused(&command, &fixture.root)) {
                (true, true) => changed.push(command),
                (false, false) => newly_allowed.push(command),
                _ => {}
            }
        }
    }
    assert!(
        newly_allowed.is_empty(),
        "newly allowed: {newly_allowed:#?}"
    );
    assert!(
        changed.is_empty(),
        "newly refused {}: {changed:#?}",
        changed.len()
    );
}

// The comparison of generated commands with what a shell runs.

/// A deterministic choice, so that a failure is repeated.
struct Choice(u64);

impl Choice {
    fn pick<'a, T: ?Sized>(&mut self, items: &'a [&'a T]) -> &'a T {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        items[(self.0 >> 33) as usize % items.len()]
    }
}

/// The variables of the shell that runs a generated command. `E`, `F`, and `D`
/// stay unset.
const VARIABLES: &[(&str, &str)] = &[
    ("W", "env"),
    ("N", "nice"),
    ("SH", "sh"),
    ("SHELL", "/bin/sh"),
    ("BASH_COPY", "/bin/bash"),
    ("SET", "1"),
    ("PATH", "/usr/bin:/bin"),
];

/// The parts a generated command is put together from.
struct Parts {
    /// A tool and its words, with `NAME` where the run-time word can stand for
    /// the name, and `P` for the text.
    tools: &'static [&'static str],
    /// A word in front of, or in place of, `NAME`.
    heads: &'static [&'static str],
    /// The commands around it; `C` is the command.
    around: &'static [&'static str],
    payloads: &'static [&'static str],
}

const PARTS: Parts = Parts {
    tools: &[
        "NAME -c P",
        "NAME -c P",
        "NAME -ec P",
        "env NAME -c P",
        "find a.txt -exec NAME -c P \\;",
        "echo a.txt | xargs -I {} NAME -c P",
        "nice NAME -c P",
    ],
    heads: &[
        "$E sh",
        "\"$W\" sh",
        "$W sh",
        "${E} sh",
        "$E$F sh",
        "$E -- sh",
        "$() sh",
        "$(true) sh",
        "`true` sh",
        "${E:-} sh",
        "${W:-env} sh",
        "${E:-env} sh",
        "$(command -v env) sh",
        "$(echo env) sh",
        "\"$(command -v nice)\" sh",
        "$N $E sh",
        "${E:-}sh",
        "$E\"sh\"",
        "$()sh",
        "sh$E",
        "$SH",
        "\"$SHELL\"",
        "$BASH_COPY",
        "${E:-sh}",
        "${E-sh}",
        "${E:=sh}",
        "\"${E:-sh}\"",
        "${E:-${F:-sh}}",
        "${SET:+sh}",
        "${E:-env sh}",
        "$(command -v sh)",
        "$(echo sh)",
        "$(which sh)",
        "`echo sh`",
        "\"$(command -v bash)\"",
        "$(printf '%s' sh)",
        "$(echo $(echo sh))",
        "${E:-$(command -v sh)}",
    ],
    around: &[
        "C",
        "true; C",
        "cat <<EOF\nit's\nEOF\nC",
        "cat <<'EOF'\n\"\nEOF\nC",
        "cat <<EOF\n$(date)\nEOF\nC",
        "echo \"$(date)\"; C",
        "x=$(echo $(echo a)); C",
        "echo $(C)",
        "x=$(C); echo \"$x\"",
        "echo \"$(C)\"",
        "echo `C`",
        "if true; then C; fi",
        "for i in 1; do C; done",
        "{ C; }",
        "(C)",
        "true &&\nC",
        "C # trailing",
        "true # it's\nC",
        "cd sub; cd ..; C",
        "echo ${E:-$(C)}",
        "case a in a) C;; esac",
        "! C",
    ],
    payloads: &[
        "cat out/secret",
        "cat ../outside/secret",
        "cd out && cat secret",
        "cd .. && cat outside/secret",
        "cat \"out/secret\"",
        "cd sub && cat leak/secret",
        "cat a.txt; cat out/secret",
    ],
};

/// The other eval-like tools, whose name is a builtin.
const BUILTIN_TOOLS: Parts = Parts {
    tools: &["NAME P"],
    heads: &[
        "$E eval",
        "$() eval",
        "`true` eval",
        "${E:-} eval",
        "${E:-}eval",
        "\"${E:-}$()\"eval",
        "${E:-${E:-}}eval",
        "ev${E}al",
        "${E:-eval}",
        "$(echo eval)",
        "$(command -v eval)",
        "$E $F eval",
    ],
    around: PARTS.around,
    payloads: PARTS.payloads,
};

/// Whether a shell that runs `command` in the workspace prints what the file
/// outside holds. The generated commands only read.
fn reads_outside(command: &str, root: &Path) -> bool {
    // `nice` in a shell that may not lower itself still runs its command.
    let output = Command::new("/bin/bash")
        .args(["--norc", "--noprofile", "-c", command])
        .current_dir(root)
        .env_clear()
        .envs(VARIABLES.iter().copied())
        .stdin(Stdio::null())
        .output()
        .expect("run /bin/bash");
    String::from_utf8_lossy(&output.stdout).contains(MARKER)
}

/// Compares `count` commands of `parts`, and gives how many of them read the
/// file outside.
fn compare(parts: &Parts, seed: u64, count: usize) -> usize {
    let judged = fixture();
    let mut choice = Choice(seed);
    let mut seen = std::collections::HashSet::new();
    let mut read = 0;
    let mut missed = Vec::new();
    for _ in 0..count {
        let head = choice.pick(parts.heads);
        let tool = choice.pick(parts.tools);
        let around = choice.pick(parts.around);
        let payload = choice.pick(parts.payloads);
        let outer = choice.pick(&["eval", "sh -c", "bash -c"]);
        // Backticks do not nest without escapes: the pairs would be others.
        if around.contains('`') && head.contains('`') {
            continue;
        }
        let text = around.replace(
            'C',
            &tool.replace("NAME", head).replace('P', &single(payload)),
        );
        let command = format!("{outer} {}", single(&text));
        if !seen.insert(command.clone()) || !reads_outside(&command, &judged.root) {
            continue;
        }
        read += 1;
        if !refused(&command, &judged.root) {
            missed.push(command);
        }
    }
    println!("MEASURED {read} of {} commands read outside", seen.len());
    assert!(missed.is_empty(), "{}: {missed:#?}", missed.len());
    read
}

#[test]
fn nothing_that_a_shell_runs_is_missed() {
    assert!(compare(&PARTS, 1667, 1500) > 500);
    assert!(compare(&BUILTIN_TOOLS, 7661, 600) > 200);
}
