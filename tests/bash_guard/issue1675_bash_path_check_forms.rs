#![cfg(unix)]

//! Issue #1675: three ordinary forms the Bash path check refused. Every test
//! here only judges a command; no command is run.

use std::path::{Path, PathBuf};

use commandagent::tools::bash::{blocked_reason, path_confinement_rejection};
use commandagent::tools::workspace_scope;

const RECORD: &str = "/root/.local/state/commandagent";

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

/// A workspace with two links that lead out of it.
fn fixture() -> Fixture {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("create tempdir");
    let root = dir.path().join("ws");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("a.txt"), "x").unwrap();
    std::fs::write(dir.path().join("other"), "x").unwrap();
    std::os::unix::fs::symlink(dir.path().join("other"), root.join("link")).unwrap();
    std::os::unix::fs::symlink(dir.path().join("other"), root.join("sub/link")).unwrap();
    let root = root.canonicalize().unwrap();
    Fixture { _dir: dir, root }
}

#[derive(Debug, Clone, Copy)]
enum Scope {
    Workspace,
    Container,
}

const SCOPES: [Scope; 2] = [Scope::Workspace, Scope::Container];

/// Whether the command is refused, as the Bash tool would decide it.
fn refused(command: &str, root: &Path, scope: Scope) -> bool {
    let _guard = matches!(scope, Scope::Container).then(|| {
        workspace_scope::install_for_test(
            true,
            root,
            Path::new("/root"),
            Path::new(RECORD),
            None,
            Path::new("/tmp/commandagent-scope-canary"),
        )
    });
    if matches!(scope, Scope::Container) {
        let answer = workspace_scope::bash_answer_for_test(command, root, &[], true);
        if answer.starts_with("refused: ") {
            return true;
        }
        if blocked_reason(command, false).is_some() {
            return true;
        }
        if answer == "relaxed" {
            return false;
        }
    }
    blocked_reason(command, false).is_some() || path_confinement_rejection(command, root).is_some()
}

#[track_caller]
fn check<S: AsRef<str>>(commands: &[S], expected_refused: bool) {
    let fixture = fixture();
    let mut wrong = Vec::new();
    for command in commands {
        for scope in SCOPES {
            if refused(command.as_ref(), &fixture.root, scope) != expected_refused {
                wrong.push(format!("{scope:?}: {:?}", command.as_ref()));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "expected refused={expected_refused}:\n{}",
        wrong.join("\n")
    );
}

#[test]
fn a_builtin_name_that_is_a_part_of_a_path_is_no_use_of_the_builtin() {
    check(
        &[
            "ls local/bin",
            "cat data/local/x.txt",
            "ls data/local",
            "local/bin/x",
            "ls 'local/bin'",
            "ls local/eval/x",
            "g++ -Lbuild/local/lib a.cpp",
            "g++ -L/usr/local/lib a.cpp",
            "g++ -L/usr/lib a.cpp",
            "g++ -L /usr/local/lib a.cpp",
            "g++ -I/usr/local/include -L/usr/local/lib a.cpp",
        ],
        false,
    );
}

#[test]
fn a_real_use_of_the_builtin_stays_refused() {
    check(
        &[
            "local p=1; cat sub/x",
            "local sub/x",
            "x=data/local/a; local p; cat sub/x",
            "x=data/local/a; cat sub/x",
            "eval local/x",
            "local p=/x; ls local/bin",
        ],
        true,
    );
}

#[test]
fn a_protected_place_named_by_a_joined_path_with_a_builtin_name_stays_refused() {
    check(
        &[
            format!("g++ -L{RECORD}/local/x a.cpp"),
            format!("g++ -L{RECORD} -L/usr/local/lib a.cpp"),
            "g++ -L/usr/local/lib -L/proc/1/environ a.cpp".to_string(),
            "g++ -L/proc/1/local a.cpp".to_string(),
            "g++ -L/root/.ssh/local/id_rsa a.cpp".to_string(),
            "g++ -Llink/local/lib a.cpp; cat link/local".to_string(),
            "for i in 1; do cat /proc/1/environ; ls local/bin; done".to_string(),
        ],
        true,
    );
}

#[test]
fn a_joined_path_beside_a_builtin_name_in_a_path_is_judged_as_the_word_alone() {
    check(
        &[
            format!("g++ -L{RECORD}/a@b -Lbuild/local/lib a.cpp"),
            format!("g++ -L{RECORD}/a=b -Lbuild/local/lib a.cpp"),
            format!("g++ -L{RECORD}/a,b -Lbuild/local/lib a.cpp"),
            format!("g++ -L\"{RECORD}/a b\" -Lbuild/local/lib a.cpp"),
            "g++ -Llink -Lbuild/local/lib a.cpp".to_string(),
            "g++ -L.. -Lbuild/local/lib a.cpp".to_string(),
        ],
        true,
    );
}

#[test]
fn echo_behind_introducing_words_shows_a_simple_variable() {
    check(
        &[
            r#"for f in *.txt; do echo "$f"; done"#,
            "for f in *.txt; do echo $f; done",
            "for f in *.txt; do\necho \"$f\"; done",
            r#"if true; then echo "${x}"; fi"#,
            r#"if false; then :; else echo "$x"; fi"#,
            r#"if false; then :; elif echo "$x"; then :; fi"#,
            r#"if echo "$x"; then :; fi"#,
            r#"while echo "$x"; do break; done"#,
            r#"until echo "$x"; do break; done"#,
            r#"! echo "$x""#,
            r#"{ echo "$x"; }"#,
            r#"for f in a; do LC_ALL=C echo "$f"; done"#,
            r#"for f in a; do ! echo "$f"; done"#,
        ],
        false,
    );
}

#[test]
fn nothing_else_follows_an_introduced_echo() {
    check(
        &[
            r#"for f in a; do cat "$f"; done"#,
            r#"function echo { cat "$f"; }"#,
            r#"coproc echo { cat "$f"; }"#,
            r#"for f in a; do echo "$(cat "$f")"; done"#,
            r#"for f in a; do echo "$f" > "$g"; done"#,
            r#"for f in a; do echo > x "$f"; done"#,
            r#"for f in a; do echo "${f:-x}"; done"#,
            r#"for f in a; do f="$f" echo x; done"#,
            r#"for f in a; "do" echo "$f"; done"#,
            r#"for f in a; \do echo "$f"; done"#,
            r#"time echo "$f""#,
            // The words behind a redirect are operands, not a command.
            r#"cat x > do echo "$f""#,
            r#"cat x >| do echo "$f""#,
            r#"cat x >> then echo "$f""#,
            r#"cat x &> do echo "$f""#,
            r#"cat x >& do echo "$f""#,
            r#"cat x < do echo "$f""#,
            "cat x\rdo echo \"$f\"",
            // Expansion together with a `/` stays refused.
            r#"for f in sub/*; do echo "$f"; done"#,
            r#"for f in a; do echo "$f"; done; cat /proc/1/environ"#,
            "for f in a; do cat /root/.ssh/id_rsa; done",
        ],
        true,
    );
}

#[test]
fn a_protected_place_stays_refused_beside_an_introduced_echo() {
    let lp = r#"for f in a; do echo "$f"; done"#;
    let mut commands = Vec::new();
    for other in [
        format!("g++ -L{RECORD}/a a.cpp"),
        format!("g++ -L\"{RECORD}/a b\" a.cpp"),
        "g++ -L/proc/1/environ a.cpp".to_string(),
        "g++ -L /proc/1/environ a.cpp".to_string(),
        "g++ -L.commandagent a.cpp".to_string(),
        "g++ -L.[c]ommandagent a.cpp".to_string(),
        "g++ -L.{commandagent,x} a.cpp".to_string(),
        "cat .commandagent".to_string(),
    ] {
        for join in ["; ", " && ", "\n"] {
            commands.push(format!("{lp}{join}{other}"));
            commands.push(format!("{other}{join}{lp}"));
        }
        commands.push(format!(r#"for f in a; do echo "$f"; {other}; done"#));
    }
    check(&commands, true);
}

/// The exception is for the variable alone: `..` behind the same words is
/// still judged as a path.
#[test]
fn an_introduced_echo_does_not_relax_a_static_word() {
    check(
        &["if true; then echo ..; fi", "for f in a; do echo ~; done"],
        true,
    );
}

fn python(body: &str) -> String {
    format!("python3 - <<'EOF'\n{body}\nEOF")
}

#[test]
fn brackets_in_one_python_heredoc_are_not_a_shell_pattern() {
    let bodies = [
        "x=[1,2,3]\nprint(x[:2])",
        "x = [1, 2, 3]\nprint(x[-1], x[1:])",
        "x = [\n    [1, 2],\n]\nprint(x[0][1])",
        "x = [[\n1]]",
        "d['k']=[1,2]\nprint(d['k'])",
        "a[0]=1\nprint(a[0]/2)",
    ];
    let mut commands: Vec<String> = bodies.iter().map(|body| python(body)).collect();
    commands.push("python3 <<'EOF'\nx=[1,2,3]\nprint(x[:2])\nEOF\n".to_string());
    commands.push("python3 - <<\\EOF\nx=[1,2,3]\nEOF".to_string());
    check(&commands, false);
}

#[test]
fn a_path_in_or_beside_brackets_stays_refused() {
    let bodies = [
        "open('/proc/1/environ')".to_string(),
        "open(x['/proc/1/environ'])".to_string(),
        format!("open(x['{RECORD}/a'])"),
        "open(x['/root/.ssh/id_rsa'])".to_string(),
        "open(['../x'])".to_string(),
        "open(x['..'])".to_string(),
        "open(x[..])".to_string(),
        "x[1,..]".to_string(),
        "open(['~'])".to_string(),
        "x[1,~]".to_string(),
        "open(['sub/link'])".to_string(),
        "open(['link'])".to_string(),
        "x[0,'link']".to_string(),
        "x[0,link]".to_string(),
        "x=[1,link]".to_string(),
        "open(x[0]+'/../a')".to_string(),
        "x=[1,2]\nopen('/proc/1/environ')".to_string(),
        "x=[1,2]\nopen('../x')".to_string(),
        "x=[1,2]\nopen('~/x')".to_string(),
        "x=[1,2]\nopen('link')".to_string(),
    ];
    let commands: Vec<String> = bodies.iter().map(|body| python(body)).collect();
    check(&commands, true);
}

#[test]
fn a_protected_place_stays_refused_in_one_python_heredoc_with_brackets() {
    let mut lines = Vec::new();
    for place in [
        format!("{RECORD}/a"),
        "/proc/1/environ".to_string(),
        ".commandagent".to_string(),
    ] {
        lines.extend([
            format!("os.system('g++ -L{place} a.c')"),
            format!("os.system(\"g++ -L'{place}' a.c\")"),
            format!("os.system(r'g++ -L{place} a.c')"),
            format!("y=[1,-L{place}]"),
            format!("os.system('cc -Wl,-rpath,{place} a.c')"),
            format!("open(r'{place}')"),
            format!("y=[1,'{place}']"),
        ]);
    }
    lines.extend(
        [
            "os.system('cc -isystem/proc/1/environ a.c')",
            "y=[1, '.commandagent/x']",
            "y=[1,2]\nglob.glob('/proc/*/environ')",
            "y=[1,2]\nopen(x[/proc/1/environ])",
            r"open('\x2fproc/1/environ')",
            r"open('\057proc/1/environ')",
            r"open('\u002fproc/1/environ')",
            r"open('\N{SOLIDUS}proc/1/environ')",
        ]
        .map(String::from),
    );
    let commands: Vec<String> = lines
        .iter()
        .map(|line| python(&format!("x=[1,2,3]\n{line}")))
        .collect();
    check(&commands, true);
}

/// A list of names: the name before a closing bracket is judged too.
#[test]
fn a_path_that_leads_out_stays_refused_in_a_list_in_the_workspace_scope() {
    let fixture = fixture();
    for name in [
        "..",
        "../x",
        "~",
        "link",
        "sub/link",
        "r'../x",
        "r'sub/link",
    ] {
        let quote = if name.starts_with('r') { "" } else { "'" };
        let command = python(&format!("x=[1, {quote}{name}']"));
        assert!(
            refused(&command, &fixture.root, Scope::Workspace),
            "{command:?}"
        );
    }
}

/// Nothing but the one plain call counts: the same heredoc given to a shell, or
/// beside a definition, another command, or a redirect, is read as before.
#[test]
fn any_other_command_shape_reads_the_brackets_as_before() {
    let body = "x=[1,2,3]\nprint(x[:2])\nEOF";
    let heads = [
        "bash <<'EOF'",
        "sh <<'EOF'",
        "python3 - <<EOF",
        "python3 -c x <<'EOF'",
        "python3 -u - <<'EOF'",
        "/usr/bin/python3 - <<'EOF'",
        "python <<'EOF'",
        "'python3' - <<'EOF'",
        "X=1 python3 - <<'EOF'",
        "python3() { sh; }; python3 - <<'EOF'",
        "python3 - <<'EOF' | sh",
        "python3 - <<'EOF' > a.txt",
        "python3 - <<'EOF' <<'B'",
        "cd sub\npython3 - <<'EOF'",
        "true && python3 - <<'EOF'",
        "python3 - <<'EOF",
        "python3 - <<\"EOF",
        "python3 - <<'EOF'; true",
    ];
    let mut commands: Vec<String> = heads.iter().map(|head| format!("{head}\n{body}")).collect();
    commands.push(format!("python3 - <<'EOF'\n{body}\ncat x[:2]"));
    commands.push(format!(
        "function python3 {{ sh; }}\npython3 - <<'EOF'\n{body}"
    ));
    commands.push("python3 - <<'EOF'\nx=[1,2,3]".to_string());
    check(&commands, true);
}
