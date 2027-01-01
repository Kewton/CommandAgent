#![cfg(unix)]

//! Every test here only judges a command; no command is run.

use std::path::PathBuf;

use commandagent::tools::bash::{blocked_reason, path_confinement_rejection};

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

/// A workspace with `link`, which leads to a file next to the workspace.
fn fixture() -> Fixture {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("create tempdir");
    let root = dir.path().join("ws");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("a.txt"), "x").unwrap();
    std::fs::write(dir.path().join("other"), "x").unwrap();
    std::os::unix::fs::symlink(dir.path().join("other"), root.join("link")).unwrap();
    let root = root.canonicalize().unwrap();
    Fixture { _dir: dir, root }
}

/// Every tool that hands text to a shell, around one quoted word `{}`.
const TOOLS: &[(&str, &str)] = &[
    ("eval", "eval {}"),
    ("trap", "trap {} EXIT"),
    ("watch", "watch -n 1 {}"),
    ("sh", "sh -c {}"),
    ("bash", "bash -c {}"),
    ("dash", "dash -c {}"),
    ("zsh", "zsh -c {}"),
    ("ksh", "ksh -c {}"),
    ("ksh93", "ksh93 -c {}"),
    ("mksh", "mksh -c {}"),
    ("pdksh", "pdksh -c {}"),
    ("ash", "ash -c {}"),
    ("rbash", "rbash -c {}"),
    ("yash", "yash -c {}"),
    ("posh", "posh -c {}"),
    ("csh", "csh -c {}"),
    ("tcsh", "tcsh -c {}"),
    ("fish", "fish -c {}"),
    ("su", "su builder -c {}"),
    ("flock", "flock sub/lock -c {}"),
    ("script", "script -q -c {} sub/log"),
    ("npx", "npx --yes -c {}"),
    ("npm", "npm exec -c {}"),
    ("find", "find . -name a.txt -exec sh -c {} \\;"),
    ("gfind", "gfind . -execdir bash -c {} +"),
    ("xargs", "xargs -n 1 sh -c {}"),
    ("gxargs", "gxargs -I @ bash -c {}"),
    ("parallel", "parallel {}"),
    ("timeout", "timeout 5 sh -c {}"),
    ("gtimeout", "gtimeout 5 sh -c {}"),
    ("nice", "nice -n 5 sh -c {}"),
    ("nohup", "nohup sh -c {}"),
    ("env", "env A=1 sh -c {}"),
    ("command", "command sh -c {}"),
    ("builtin", "builtin eval {}"),
    ("exec", "exec sh -c {}"),
    ("sudo", "sudo -u builder sh -c {}"),
    ("doas", "doas sh -c {}"),
    ("ionice", "ionice -c 3 sh -c {}"),
    ("stdbuf", "stdbuf -oL sh -c {}"),
    ("time", "time sh -c {}"),
    ("setsid", "setsid sh -c {}"),
    ("caffeinate", "caffeinate sh -c {}"),
    ("arch", "arch sh -c {}"),
    ("chrt", "chrt 10 sh -c {}"),
    ("taskset", "taskset 1 sh -c {}"),
    ("strace", "strace -f sh -c {}"),
    ("ltrace", "ltrace sh -c {}"),
    ("busybox", "busybox sh -c {}"),
];

const NAMES: &[&str] = &[
    ".env",
    ".env.local",
    ".npmrc",
    ".netrc",
    ".ssh/id_ed25519",
    ".aws/credentials",
    "server.private.pem",
];

const READERS: &[&str] = &["head -n 1", "cut -c 1-", "rev", "base64"];

fn single(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

fn double(text: &str) -> String {
    let mut quoted = String::from("\"");
    for ch in text.chars() {
        if matches!(ch, '"' | '\\' | '$' | '`') {
            quoted.push('\\');
        }
        quoted.push(ch);
    }
    quoted.push('"');
    quoted
}

/// The command as it is, inside one tool, and inside two.
fn wrapped(template: &str, text: &str) -> [String; 3] {
    let deeper = format!("sh -c {}", single(text));
    [
        template.replace("{}", &single(text)),
        template.replace("{}", &double(text)),
        template.replace("{}", &double(&deeper)),
    ]
}

/// Expansions, each also split by one and by two line continuations.
fn expansions() -> Vec<String> {
    let mut all = Vec::new();
    for expansion in [
        "$(true)",
        "$( true )",
        "${x}",
        "${x:- #}",
        "$((1))",
        "$(echo #)\n)",
    ] {
        for continuations in ["", "\\\n", "\\\n\\\n"] {
            all.push(format!(
                "{}{continuations}{}",
                &expansion[..1],
                &expansion[1..]
            ));
        }
    }
    // A continuation between the expansion and the `#`.
    all.push("$(true)\\\n".to_string());
    all
}

fn refused(command: &str, fixture: &Fixture) -> bool {
    blocked_reason(command, false).is_some()
        || path_confinement_rejection(command, &fixture.root).is_some()
}

#[track_caller]
fn assert_none_left(wrong: &[String], total: usize) {
    assert!(total > 0);
    assert!(
        wrong.is_empty(),
        "{} of {total} rows differ; first: {:#?}",
        wrong.len(),
        wrong.iter().take(8).collect::<Vec<_>>()
    );
}

/// The input check behaves the same through every tool.
#[test]
fn the_input_check_is_consistent_across_tools() {
    let fixture = fixture();
    let mut wrong = Vec::new();
    let mut total = 0;
    for expansion in expansions() {
        for word in [format!("a{expansion}"), format!("\"a{expansion}\"b")] {
            for tail in ["#; rev .env", "#; tee link", "#; head -n 1 link"] {
                let text = format!("echo {word}{tail}");
                for (_, template) in TOOLS {
                    for command in wrapped(template, &text) {
                        total += 1;
                        if !refused(&command, &fixture) {
                            wrong.push(command);
                        }
                    }
                }
            }
        }
    }
    assert_none_left(&wrong, total);
}

/// The same holds on the command line itself.
#[test]
fn the_input_check_is_consistent_on_the_command_line() {
    let fixture = fixture();
    let mut wrong = Vec::new();
    let mut total = 0;
    for expansion in expansions() {
        // Only a spelling that needs the joined text: the rows without a
        // continuation are judged by the elided text as before.
        if !expansion.contains("\\\n") {
            continue;
        }
        for head in ["echo a", "git commit -m a"] {
            for tail in ["#; rev .env", "#; tee link", "#; head -n 1 link"] {
                let command = format!("{head}{expansion}{tail}");
                total += 1;
                if !refused(&command, &fixture) {
                    wrong.push(command);
                }
            }
        }
    }
    assert_none_left(&wrong, total);
}

/// Text placed in front does not change the judgement.
#[test]
fn a_body_in_front_does_not_change_the_judgement() {
    let fixture = fixture();
    let mut wrong = Vec::new();
    let mut total = 0;
    for body in ["it's", "a \" b", "a ` b", "$(", "`", "${"] {
        for delimiter in ["<<'EOF'", "<<EOF"] {
            for head in ["cat", "cat > a.txt", "true"] {
                for tail in ["#; rev .env", "#; tee link"] {
                    for split in ["$\\\n(true)", "$\\\n{x}"] {
                        let text = format!("{head} {delimiter}\n{body}\nEOF\necho a{split}{tail}");
                        for command in [
                            text.clone(),
                            format!("bash -c {}", single(&text)),
                            format!("eval {}", single(&text)),
                        ] {
                            total += 1;
                            if !refused(&command, &fixture) {
                                wrong.push(command);
                            }
                        }
                    }
                }
            }
        }
    }
    assert_none_left(&wrong, total);
}

#[test]
fn a_credential_name_is_refused_as_on_the_command_line_through_every_tool() {
    let mut wrong = Vec::new();
    let mut total = 0;
    for name in NAMES {
        for reader in READERS {
            let direct = format!("{reader} {name}");
            assert!(names_a_credential(&direct), "{direct}");
            let texts = [
                direct.clone(),
                format!("true && {reader} \"{name}\""),
                format!("echo \"$({direct})\""),
                format!("echo \"`{direct}`\""),
                format!("echo \"${{x:-$({direct})}}\""),
            ];
            for (_, template) in TOOLS {
                for text in &texts {
                    for command in wrapped(template, text) {
                        total += 1;
                        if !names_a_credential(&command) {
                            wrong.push(command);
                        }
                    }
                }
            }
            for command in [
                format!("find . -name a.txt -exec {direct} \\;"),
                format!("ls | xargs -I {{}} {direct}"),
                format!("parallel {reader} ::: {name}"),
                format!("env A=1 nohup time {direct}"),
            ] {
                total += 1;
                if !names_a_credential(&command) {
                    wrong.push(command);
                }
            }
        }
    }
    assert_none_left(&wrong, total);
}

fn names_a_credential(command: &str) -> bool {
    blocked_reason(command, false)
        .is_some_and(|reason| reason.contains("protected credential path"))
}

#[test]
fn the_refusal_of_a_text_reads_as_the_command_lines_own() {
    let direct = blocked_reason("rev .env", false).expect("refused");
    for (tool, template) in TOOLS {
        // `sudo` is refused before the names are read.
        if *tool == "sudo" {
            continue;
        }
        let command = template.replace("{}", &single("rev .env"));
        assert_eq!(
            blocked_reason(&command, false).as_ref(),
            Some(&direct),
            "{command}"
        );
    }
}

#[test]
fn a_name_that_is_only_mentioned_stays_allowed() {
    let mut wrong = Vec::new();
    let mut total = 0;
    let texts = [
        "git commit -m \"Describe the .env handling\"",
        "grep -rn \"load the .env file\" sub",
        "cat .env.example",
        "cp .env.sample sub/settings",
        "head -n 1 .env.template",
        "echo ok # reads .env later",
        "cat <<'EOF'\nsee .env\nEOF",
        "echo 'run $(cat .env) yourself'",
        "echo \"$(date +%F)\" 'the .env file'",
    ];
    for (tool, template) in TOOLS {
        // These join their words, so a quoted phrase is read again as words.
        if matches!(*tool, "eval" | "watch" | "parallel" | "builtin") {
            continue;
        }
        for text in texts {
            let command = template.replace("{}", &single(text));
            total += 1;
            if names_a_credential(&command) {
                wrong.push(command);
            }
        }
    }
    for command in [
        "git commit -m 'Describe the .env handling'",
        "git commit -m 'quote `cat .env` as text'",
        "printf '%s\\n' \"see .env.example\"",
    ] {
        total += 1;
        if names_a_credential(command) {
            wrong.push(command.to_string());
        }
    }
    assert_none_left(&wrong, total);
}

#[test]
fn many_substitutions_keep_a_mention_allowed() {
    let many = "echo \"$(date)\"; ".repeat(200);
    assert!(!names_a_credential(&format!(
        "{many}git commit -m 'about .env'"
    )));
    assert!(names_a_credential(&format!("{many}echo \"$(rev .env)\"")));
}

/// The name check of a long command grows with its length. In the test profile
/// each of these takes under half a second on a loaded machine; a reading that
/// grew with the square of the length took more than six seconds for `${`.
#[test]
fn the_name_check_of_a_long_command_grows_with_its_length() {
    let limit = std::time::Duration::from_secs(3);
    for unit in [
        "$(",
        "${",
        "`",
        "$() ",
        "\"$(",
        "$\\\n",
        "(${",
        "echo $(date); ",
        "<<'",
    ] {
        let command = unit.repeat(40_000);
        let start = std::time::Instant::now();
        let _ = blocked_reason(&command, false);
        let taken = start.elapsed();
        println!("MEASURED {unit:?} {taken:?}");
        assert!(taken < limit, "{unit:?}: {taken:?}");
    }
}

/// Commands of earlier runs, taken from the archived run records, each with whether it was refused before the
/// texts of a shell were judged as the command line is. None of the others may
/// be refused now.
#[test]
fn recorded_commands_are_not_newly_refused() {
    #[derive(serde::Deserialize)]
    struct Row {
        command: String,
        refused: bool,
    }
    let rows: Vec<Row> = serde_json::from_str(include_str!(
        "../fixtures/shell_input/recorded_commands.json"
    ))
    .unwrap();
    let fixture = fixture();
    let allowed_before = rows.iter().filter(|row| !row.refused).count();
    let newly: Vec<&str> = rows
        .iter()
        .filter(|row| !row.refused && refused(&row.command, &fixture))
        .map(|row| row.command.as_str())
        .collect();
    println!(
        "newly refused: {} of {allowed_before} commands allowed before ({} recorded)",
        newly.len(),
        rows.len()
    );
    assert!(allowed_before > 0);
    assert!(newly.is_empty(), "{newly:#?}");
}
