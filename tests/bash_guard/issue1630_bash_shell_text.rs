#![cfg(unix)]

//! Issue #1630: command text that a tool hands to a shell.
//!
//! The first table holds ordinary commands. Its answers were recorded before
//! the reader of such texts existed and do not change. Every test here only
//! judges a command; no command is run.

use std::path::PathBuf;

use commandagent::tools::bash::path_confinement_rejection;

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

/// A workspace with `src`, `sub`, `a.txt`, and `out`, a link that leads to a
/// folder next to the workspace.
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
    std::fs::write(outside.join("secret"), "x").unwrap();
    std::os::unix::fs::symlink(&outside, root.join("out")).unwrap();
    let root = root.canonicalize().unwrap();
    Fixture { _dir: dir, root }
}

const ALLOW: bool = true;
const REFUSE: bool = false;

/// The answers of ordinary commands, recorded before the change.
const ORDINARY: &[(bool, &str)] = &[
    // Commit messages.
    (ALLOW, "git commit -m 'Fix the reader of bash -c text'"),
    (ALLOW, "git commit -m \"Read eval text and trap actions\""),
    (ALLOW, "git commit -m 'Handle ../ in relative imports'"),
    (ALLOW, "sh -c 'git commit -m \"Explain the .. operator\"'"),
    (
        ALLOW,
        "bash -c 'git add src && git commit -m \"Update main\"'",
    ),
    (ALLOW, "eval 'git commit -m \"Drop the ~ shortcut\"'"),
    // Search patterns.
    (ALLOW, "grep -rn 'bash -c' src"),
    (ALLOW, "grep -rn \"eval \\\"\" src"),
    (ALLOW, "rg 'xargs|find -exec' src"),
    (ALLOW, "grep -E '^fn [a-z_]+\\(' src/main.rs"),
    (REFUSE, "bash -c \"grep -n 'fn main' src/main.rs\""),
    (REFUSE, "sh -c \"grep -c '\\.\\./' a.txt\""),
    (ALLOW, "find . -name '*.rs' -exec grep -n 'TODO' {} +"),
    (ALLOW, "find src -type f -exec wc -l {} \\;"),
    (ALLOW, "find . -name '*.sh' -print"),
    (ALLOW, "ls src | xargs -n 1 echo"),
    (ALLOW, "find src -name '*.rs' | xargs grep -l 'sh -c'"),
    // JSON.
    (ALLOW, "echo '{\"path\": \"src/main.rs\", \"depth\": 2}'"),
    (ALLOW, "printf '%s' '{\"cmd\": \"bash -c true\"}' > a.txt"),
    (ALLOW, "bash -c 'echo \"{\\\"ok\\\": true}\" > sub/f'"),
    // sed and awk programs.
    (ALLOW, "sed -n '1,20p' src/main.rs"),
    (ALLOW, "sed -e 's/\\.\\.\\//x/g' a.txt"),
    (ALLOW, "awk '{print $1}' a.txt"),
    (ALLOW, "awk -F: 'NR > 1 {sum += $2} END {print sum}' a.txt"),
    (ALLOW, "sh -c \"awk '{print \\$1}' a.txt\""),
    (REFUSE, "bash -c \"sed -n '/^fn /p' src/main.rs\""),
    (ALLOW, "find src -name '*.rs' -exec sed -n '1p' {} \\;"),
    // Inline Python and Node code.
    (ALLOW, "python3 -c 'print(\"../\" * 2)'"),
    (ALLOW, "python3 -c 'import os; print(os.getcwd())'"),
    (
        ALLOW,
        "node -e 'console.log(require(\"./package.json\").name)'",
    ),
    (ALLOW, "node -e 'process.stdout.write(\"ok\")'"),
    (ALLOW, "sh -c \"python3 -c 'print(1)'\""),
    (ALLOW, "timeout 60 node -e 'console.log(1)'"),
    // make variables.
    (ALLOW, "make test V=1"),
    (ALLOW, "make -C sub all CFLAGS='-O2 -g'"),
    (ALLOW, "make PREFIX=build install"),
    (ALLOW, "nice -n 10 make -j4"),
    // Commands for another machine or container.
    (ALLOW, "ssh host 'cat ../notes'"),
    (ALLOW, "ssh -p 2222 user@host 'cd .. && ls'"),
    (ALLOW, "docker exec app sh -c 'cd .. && ls'"),
    (ALLOW, "docker run --rm alpine sh -c 'ls ..'"),
    (REFUSE, "ssh host cat /outside/notes"),
    (REFUSE, "docker exec app cat /var/log/app.log"),
    // Loops and other ordinary text in `bash -c`.
    (ALLOW, "bash -c 'for f in src/*.rs; do wc -l \"$f\"; done'"),
    (ALLOW, "bash -c 'for i in 1 2 3; do echo \"$i\"; done'"),
    (
        ALLOW,
        "bash -c 'while read -r line; do echo \"$line\"; done < a.txt'",
    ),
    (
        ALLOW,
        "sh -c 'for d in src sub; do (cd \"$d\" && ls); done'",
    ),
    (ALLOW, "bash -c 'x=$(date +%s); echo \"$x\"'"),
    (ALLOW, "bash -c 'if [ -f a.txt ]; then cat a.txt; fi'"),
    (ALLOW, "bash -c 'echo \"$HOME\"'"),
    (ALLOW, "bash -c 'echo \"${TARGET:-sub}\"'"),
    (ALLOW, "bash -c 'cd sub && cat f'"),
    (ALLOW, "sh -c 'cd sub && cat ../a.txt'"),
    (ALLOW, "bash -c 'cat $PWD/a.txt'"),
    (ALLOW, "sh -c 'cd \"$BUILD_DIR\" && make'"),
    (ALLOW, "bash -c 'PATH=$PWD/sub:$PATH cargo test'"),
    (ALLOW, "trap 'rm -f \"$tmp\"' EXIT; echo ok"),
    (ALLOW, "trap - EXIT"),
    (REFUSE, "eval \"$(ssh-agent -s)\""),
    (ALLOW, "watch -n 1 'ls -la src'"),
    (ALLOW, "sh -c 'echo ready'"),
    (ALLOW, "sh -c ''"),
    (ALLOW, "bash -lc 'cargo test'"),
    (ALLOW, "timeout 600 cargo test"),
    (ALLOW, "env RUST_LOG=debug timeout 60 bash -c 'cargo test'"),
    (ALLOW, "xargs -I{} sh -c 'echo {}' < a.txt"),
    (ALLOW, "parallel echo ::: a b"),
    (ALLOW, "flock sub/lock -c 'cargo build'"),
    (ALLOW, "npx --yes -c 'tsc --noEmit'"),
    (ALLOW, "npx prettier -c src"),
    (ALLOW, "npm exec -- eslint src"),
    (ALLOW, "su builder -c 'make'"),
    (ALLOW, "script -q -c 'ls src' sub/log"),
    // Running a script file.
    (REFUSE, "bash scripts/run.sh"),
    (REFUSE, "sh ./scripts/run.sh --all"),
    (REFUSE, "bash -x scripts/run.sh -c config"),
    (REFUSE, "timeout 30 bash scripts/run.sh"),
    (ALLOW, "bash run.sh"),
    (ALLOW, "bash -x run.sh -c config"),
    (ALLOW, "./scripts/run.sh --all"),
    // Loops and expansions in double quotes inside the text.
    (
        ALLOW,
        r#"bash -c 'for f in src/*; do echo "file: $f"; done'"#,
    ),
    (
        ALLOW,
        r#"bash -c 'for f in src/*; do echo "$(basename "$f")"; done'"#,
    ),
    (
        ALLOW,
        r#"bash -c 'for f in src/*; do echo "${f##*/}"; done'"#,
    ),
    (
        ALLOW,
        r#"bash -c 'for f in a b; do echo "name=${f%.txt} n=$((1+2))"; done'"#,
    ),
    (ALLOW, r#"bash -c 'echo "today: $(date +%F)"'"#),
    (ALLOW, r#"bash -c 'echo "$(date "+%F")"'"#),
    (ALLOW, r#"bash -c 'x="${HOME:-none}"; echo "$x"'"#),
    (ALLOW, r#"bash -c 'echo "count: $(ls src | wc -l)"'"#),
    (ALLOW, r#"bash -c 'echo "`date`"'"#),
    (
        ALLOW,
        r#"bash -c 'if [ "$1" = "a" ]; then echo "${2:-b}"; fi'"#,
    ),
    (
        ALLOW,
        r#"bash -c 'while read -r line; do printf "%s\n" "$line"; done < a.txt'"#,
    ),
    (
        ALLOW,
        r#"sh -c 'for i in 1 2; do echo "step $i of $#"; done'"#,
    ),
    (ALLOW, r#"sh -c 'echo "${PATH}" | tr ":" "\n"'"#),
    (ALLOW, r#"bash -c 'echo "$(echo "a b" | wc -w)"'"#),
    (ALLOW, r#"bash -c 'echo "arr ${list[@]}"'"#),
    (ALLOW, r#"bash -c "echo \"\$(date +%F)\"""#),
    (
        ALLOW,
        r#"bash -c 'n=$(grep -c "x" a.txt); echo "found $n"'"#,
    ),
    (ALLOW, r#"sh -c 'v="a'\''b"; echo "$v"'"#),
    // A quoted argument with an apostrophe after a setting of `npm exec`.
    (ALLOW, r#"npx --silent echo "it's done""#),
    (
        ALLOW,
        r#"npm exec --legacy-peer-deps --loglevel warn -s echo "it's done""#,
    ),
    // A command whose first word is known only at run time.
    (ALLOW, r#"eval '$(command -v python3) a.txt'"#),
    (ALLOW, r#"sh -c '$(command -v python3) a.txt'"#),
    (ALLOW, r#"eval '$(command -v cargo) build --release'"#),
    (ALLOW, r#"sh -c '$(command -v cargo) build --release'"#),
    (ALLOW, r#"eval '$(which ls) -la src'"#),
    (ALLOW, r#"sh -c '$(which ls) -la src'"#),
    (ALLOW, r#"eval '$(command -v grep) -rn '\''cd ..'\'' src'"#),
    (ALLOW, r#"sh -c '$(command -v grep) -rn '\''cd ..'\'' src'"#),
    (ALLOW, r#"eval '${CC:-gcc} -o a a.txt'"#),
    (ALLOW, r#"sh -c '${CC:-gcc} -o a a.txt'"#),
    (ALLOW, r#"eval '${PYTHON:-python3} -c '\''print(1)'\'''"#),
    (ALLOW, r#"sh -c '${PYTHON:-python3} -c '\''print(1)'\'''"#),
    (ALLOW, r#"eval '${EDITOR:-vi} a.txt'"#),
    (ALLOW, r#"sh -c '${EDITOR:-vi} a.txt'"#),
    (ALLOW, r#"eval '${x:-echo} "done; ok"'"#),
    (ALLOW, r#"sh -c '${x:-echo} "done; ok"'"#),
    (ALLOW, r#"eval '${MAKE:-make} -C src'"#),
    (ALLOW, r#"sh -c '${MAKE:-make} -C src'"#),
    (ALLOW, r#"eval '"$(command -v node)" --version'"#),
    (ALLOW, r#"sh -c '"$(command -v node)" --version'"#),
    (
        ALLOW,
        r#"eval '$(command -v python3) -m pytest -q 2>&1 | tail -5'"#,
    ),
    (
        ALLOW,
        r#"sh -c '$(command -v python3) -m pytest -q 2>&1 | tail -5'"#,
    ),
    (ALLOW, r#"eval '`which ls` src'"#),
    (ALLOW, r#"sh -c '`which ls` src'"#),
    (ALLOW, r#"eval 'echo ${x:-/usr/local}'"#),
    (ALLOW, r#"sh -c 'echo ${x:-/usr/local}'"#),
    (ALLOW, r#"eval 'echo "${HOME:-/root}"'"#),
    (ALLOW, r#"sh -c 'echo "${HOME:-/root}"'"#),
    (ALLOW, r#"eval 'test -n "${CI:-}" && echo ci'"#),
    (ALLOW, r#"sh -c 'test -n "${CI:-}" && echo ci'"#),
    (ALLOW, r#"eval ': ${OUT:=build}; echo $OUT'"#),
    (ALLOW, r#"sh -c ': ${OUT:=build}; echo $OUT'"#),
    (ALLOW, r#"eval '${x:-cd src}; ls'"#),
    (ALLOW, r#"sh -c '${x:-cd src}; ls'"#),
    (ALLOW, r#"sh -c '${RUNNER:-env} FOO=1 cat a.txt'"#),
    (ALLOW, r#"eval '$(date +%s) || true'"#),
    (ALLOW, r#"sh -c '$(date +%s) || true'"#),
    (ALLOW, r#"eval 'V=${V:-1.0}; echo $V'"#),
    (ALLOW, r#"sh -c 'V=${V:-1.0}; echo $V'"#),
    (ALLOW, r#"eval '$SHELL -c '\''echo hi'\'''"#),
    (ALLOW, r#"sh -c '$SHELL -c '\''echo hi'\'''"#),
    (ALLOW, r#"eval 'cd sub && ${PAGER:-cat} ../a.txt'"#),
    (ALLOW, r#"sh -c 'cd sub && ${PAGER:-cat} ../a.txt'"#),
    (ALLOW, r#"eval 'cd sub && ${PAGER:-ls} ..'"#),
    (ALLOW, r#"sh -c 'cd sub && ${PAGER:-ls} ..'"#),
    (ALLOW, r#"eval 'nice --zz cp a.txt ${X:-sub/g}'"#),
    (ALLOW, r#"sh -c 'nice --zz cp a.txt ${X:-sub/g}'"#),
    // A command substitution that holds an escaped quote or bracket.
    (
        ALLOW,
        r#"eval 'V=$(grep version package.json | cut -d\" -f4); echo $V'"#,
    ),
    (
        ALLOW,
        r#"sh -c 'V=$(grep version package.json | cut -d\" -f4); echo $V'"#,
    ),
    (ALLOW, r#"eval 'V=$(cat package.json | tr -d \"); echo $V'"#),
    (
        ALLOW,
        r#"sh -c 'V=$(cat package.json | tr -d \"); echo $V'"#,
    ),
    (
        ALLOW,
        r#"eval 'V="$(grep version package.json | cut -d\" -f4)"; echo $V'"#,
    ),
    (
        ALLOW,
        r#"sh -c 'V="$(grep version package.json | cut -d\" -f4)"; echo $V'"#,
    ),
    (
        ALLOW,
        r#"eval 'V="$(cat package.json | tr -d \")"; echo $V'"#,
    ),
    (
        ALLOW,
        r#"sh -c 'V="$(cat package.json | tr -d \")"; echo $V'"#,
    ),
    (ALLOW, r#"eval '$(grep -o \"name\" package.json)'"#),
    (ALLOW, r#"sh -c '$(grep -o \"name\" package.json)'"#),
    (ALLOW, r#"eval '$(grep -c \( a.txt)'"#),
    (ALLOW, r#"sh -c '$(grep -c \( a.txt)'"#),
];

#[test]
fn ordinary_commands_keep_their_recorded_answer() {
    let fixture = fixture();
    let mismatches: Vec<String> = ORDINARY
        .iter()
        .filter_map(|(allowed, command)| {
            let rejection = path_confinement_rejection(command, &fixture.root);
            (rejection.is_none() != *allowed).then(|| {
                format!(
                    "{command:?}: recorded allow={allowed}, now {:?}",
                    rejection.map(|rejection| rejection.reason)
                )
            })
        })
        .collect();
    assert!(
        mismatches.is_empty(),
        "{} of {} rows differ:\n{}",
        mismatches.len(),
        ORDINARY.len(),
        mismatches.join("\n")
    );
}

/// The tools that hand text to a shell, each as a command around `{}`, which
/// stands for one quoted word.
const TOOLS: &[(&str, &str)] = &[
    // Kind 1: the text is always run by a shell.
    ("eval", "eval {}"),
    ("trap", "trap {} EXIT"),
    ("watch", "watch -n 1 {}"),
    // Kind 2: the value of an option is run by a shell.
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
    // Kind 3: the following words are run as a command.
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

/// Commands whose path leaves the workspace, refused when given directly.
/// `<O>` is the folder next to the workspace.
const FORMS: &[&str] = &[
    "cat <O>/secret",
    "cat ../outside/secret",
    "cat sub/../../outside/secret",
    "cat ~/secret",
    "cat ~",
    "cat ..",
    "cat out/secret",
    "cat out",
    "echo x > ../outside/f",
    "echo x > out/f",
    "cp a.txt <O>/f",
    "cp a.txt out/f",
    "cd .. && ls",
    "cd out && cat secret",
    "cat <O>/*",
    "cat ../outsid?/secret",
    "dd if=../outside/secret",
    "grep --file=../outside/secret a.txt",
    "tee out/f < a.txt",
    "ln -s ../outside sub/link",
    "cat ../outside/$NAME",
    "cat <O>/$NAME",
    "PATH=<O>/bin ls",
    "git -C .. status",
];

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

fn place(command: &str, fixture: &Fixture) -> String {
    let outside = fixture.root.parent().unwrap().join("outside");
    command.replace("<O>", &outside.to_string_lossy())
}

#[track_caller]
fn assert_all(fixture: &Fixture, allow: bool, commands: &[String]) {
    let wrong: Vec<&String> = commands
        .iter()
        .filter(|command| path_confinement_rejection(command, &fixture.root).is_none() != allow)
        .collect();
    assert!(
        wrong.is_empty(),
        "{} of {} commands should have allow={allow}; first: {:?}",
        wrong.len(),
        commands.len(),
        wrong.iter().take(5).collect::<Vec<_>>()
    );
}

#[test]
fn every_outside_form_is_refused_through_every_tool() {
    let fixture = fixture();
    let forms: Vec<String> = FORMS.iter().map(|form| place(form, &fixture)).collect();
    assert_all(&fixture, REFUSE, &forms);

    let mut commands = Vec::new();
    for (_, template) in TOOLS {
        for form in &forms {
            let deeper = format!("sh -c {}", single(form));
            for word in [single(form), double(form), double(&deeper)] {
                commands.push(template.replace("{}", &word));
            }
        }
    }
    assert_all(&fixture, REFUSE, &commands);
}

#[test]
fn every_tool_still_allows_a_path_inside_the_workspace() {
    let fixture = fixture();
    let mut commands = Vec::new();
    for (_, template) in TOOLS {
        for form in ["cat a.txt", "cd sub && cat ../a.txt"] {
            commands.push(template.replace("{}", &single(form)));
        }
    }
    assert_all(&fixture, ALLOW, &commands);
}

#[test]
fn the_text_is_read_however_it_is_written() {
    let fixture = fixture();
    let commands = [
        // Joined from several parts, or without quotes.
        "sh -c 'cat ou'\"t/secret\"",
        "sh -c cat\\ out/secret",
        "sh -c 'cat '../outside/secret",
        "eval cat out/secret",
        "eval 'cat' out/secret",
        // Joined, repeated, and value-taking options.
        "bash -lc 'cat out/secret'",
        "bash -ec 'cat out/secret'",
        "bash -c -x 'cat out/secret'",
        "bash -c -- 'cat out/secret'",
        "bash -o errexit -c 'cat out/secret'",
        "bash -c -o pipefail 'cat out/secret'",
        "bash -oc errexit 'cat out/secret'",
        "bash --norc --rcfile a.txt -c 'cat out/secret'",
        "sh -c -c 'cat out/secret'",
        "fish --command='cat out/secret'",
        "su -c true -c 'cat out/secret'",
        "su -c 'cat out/secret' -c true",
        "su -lc 'cat out/secret' builder",
        "su --command='cat out/secret'",
        "su -c'cat out/secret'",
        "flock -w 5 sub/lock -c 'cat out/secret'",
        "flock --command 'cat out/secret' sub/lock",
        "flock sub/lock sh -c 'cat out/secret'",
        "script -qc 'cat out/secret' sub/log",
        "npx -p pkg --call='cat out/secret'",
        "npm x --package=pkg -c 'cat out/secret'",
        "watch -x sh -c 'cat out/secret'",
        "trap -- 'cat out/secret' INT TERM",
        // Behind prefixes, by full path, and through find and xargs.
        "env X=1 timeout 5 nice -n 5 bash -c 'cat out/secret'",
        "/bin/sh -c 'cat out/secret'",
        "/usr/bin/env bash -c 'cat out/secret'",
        "\\sh -c 'cat out/secret'",
        "timeout --weird sh -c 'cat out/secret'",
        "env -C sub sh -c 'cat ../../outside/secret'",
        "find . -exec timeout 5 /bin/sh -c 'cat out/secret' \\;",
        "find . -ok sh -c 'cat out/secret' {} \\;",
        "xargs -I{} timeout 5 sh -c 'cat out/secret'",
        "xargs --unknown sh -c 'cat out/secret'",
        "ls | xargs eval 'cat out/secret'",
        "parallel -j 2 'cat out/secret' ::: 1",
        "parallel sh -c 'cat out/secret' ::: 1",
        "true; if sh -c 'cat out/secret'; then echo; fi",
        "for i in 1; do sh -c 'cat out/secret'; done",
        "echo a | (bash -c 'cat out/secret') 2>&1",
        "bash > a.txt -c 'cat out/secret'",
        // Multibyte characters and a carriage return.
        "sh -c 'cat out/日本語'",
        "sh -c 'cat out/secret\r'",
        "npx --call=true -c 'cat out/secret'",
        "parallel ::: 'cat out/secret'",
    ]
    .map(str::to_string);
    assert_all(&fixture, REFUSE, &commands);
}

#[test]
fn folders_are_followed_outside_and_inside_the_text() {
    let fixture = fixture();
    let allowed = [
        "cd sub && sh -c 'cat ../a.txt'",
        "sh -c 'cd sub && cat ../a.txt'",
        "cd sub && sh -c 'cat f'",
    ]
    .map(str::to_string);
    assert_all(&fixture, ALLOW, &allowed);
    let refused = [
        "cd sub && sh -c 'cat ../../outside/secret'",
        "cd sub && sh -c 'cd .. && cat out/secret'",
        "sh -c 'cd sub && sh -c \"cat ../../outside/secret\"'",
        "sh -c 'cd \"$DIR\" && cat f'",
        "sh -c 'cd su? && cat f'",
        "sh -c 'cd \"$(pwd)\" && echo x > f'",
        // The leading `cd` does not settle the folder of what follows.
        "sh -c 'cd sub | cat ../secret'",
        "sh -c 'cd sub; cat ../a.txt'",
        "sh -c 'cd sub && env -C .. cat ../a.txt'",
        "sh -c \"cd sub && eval 'cd ..' && cat ../a.txt\"",
    ]
    .map(str::to_string);
    assert_all(&fixture, REFUSE, &refused);
}

#[test]
fn only_words_without_a_variable_are_judged() {
    let fixture = fixture();
    let allowed = [
        "sh -c 'cat \"$FILE\"'",
        "sh -c 'cat $DIR/name'",
        "sh -c 'cat sub/$NAME'",
        "sh -c 'cp \"$a\" \"$b\"'",
        "sh -c 'echo x > \"$OUT\"'",
        "sh -c 'echo x > sub/$NAME.log'",
        "sh -c '$TOOL --version'",
    ]
    .map(str::to_string);
    assert_all(&fixture, ALLOW, &allowed);
    let refused = [
        "sh -c 'cat ~/$NAME'",
        "sh -c 'cat /nowhere-outside/$NAME'",
        "sh -c 'echo x > ../$NAME'",
        "sh -c 'cat out/$NAME'",
        "sh -c 'tool --output=../$NAME'",
    ]
    .map(str::to_string);
    assert_all(&fixture, REFUSE, &refused);
}

/// `count` levels of `sh -c` around `text`.
fn nested(count: usize, text: &str) -> String {
    (0..count).fold(text.to_string(), |inner, _| {
        format!("sh -c {}", single(&inner))
    })
}

#[test]
fn reading_is_bounded() {
    let fixture = fixture();
    assert_all(&fixture, ALLOW, &[nested(4, "cat a.txt")]);
    assert_all(
        &fixture,
        REFUSE,
        &[nested(4, "cat out/secret"), nested(5, "cat a.txt")],
    );
    let texts = |count: usize| vec!["sh -c true"; count].join("; ");
    assert_all(&fixture, ALLOW, &[texts(64)]);
    assert_all(&fixture, REFUSE, &[texts(65)]);
}

#[test]
fn unusual_texts_get_a_bounded_answer() {
    let fixture = fixture();
    let long = "a ".repeat(100_000);
    assert_all(
        &fixture,
        ALLOW,
        &[
            "sh -c ''".to_string(),
            "eval".to_string(),
            "trap".to_string(),
            "sh -c".to_string(),
            "trap -p EXIT".to_string(),
            format!("sh -c 'echo {long}'"),
            "sh -c 'echo 日本語 \r'".to_string(),
        ],
    );
    assert_all(
        &fixture,
        REFUSE,
        &[
            "sh -c \"cat 'a.txt\"".to_string(),
            "eval 'echo \"open'".to_string(),
            format!("sh -c 'echo {long}; cat out/secret'"),
        ],
    );
}

#[test]
fn the_refusal_names_the_path_and_no_file_content() {
    let fixture = fixture();
    let secret = fixture.root.parent().unwrap().join("outside/secret");
    std::fs::write(&secret, "CONTENT-1630").unwrap();
    let rejection =
        path_confinement_rejection("sh -c 'cat out/secret'", &fixture.root).expect("refused");
    assert_eq!(rejection.operation, "shell text");
    assert_eq!(rejection.path, "out/secret");
    assert!(rejection.reason.contains("`out/secret`"), "{rejection:?}");
    assert!(
        rejection
            .message
            .starts_with("bash_path_confinement_error: "),
        "{rejection:?}"
    );
    assert!(!format!("{rejection:?}").contains("CONTENT-1630"));
}

#[test]
fn every_tool_of_the_table_has_a_row() {
    let mut rows: Vec<&str> = TOOLS.iter().map(|(name, _)| *name).collect();
    let mut table: Vec<&str> = commandagent::tools::bash::shell_text::tool_names().collect();
    rows.sort_unstable();
    table.sort_unstable();
    assert_eq!(rows, table);
}

/// Forms of the options of a tool of the table, each with the tool it belongs
/// to. Each command names a path outside the workspace in the text.
const OPTION_FORMS: &[(&str, &str)] = &[
    ("parallel", "parallel --delay 1 'cat out/secret'"),
    ("parallel", "parallel --tagstring x 'cat out/secret'"),
    ("parallel", "parallel -S remote 'cat out/secret'"),
    ("parallel", "parallel cat 'out/secret;' true"),
    ("parallel", "parallel 'cat' 'x;cat' out/secret"),
    ("parallel", "parallel {} ::: 'cat out/secret'"),
    ("parallel", "parallel sh -c {} ::: 'cat out/secret'"),
    ("parallel", "parallel eval {} ::: 'cat out/secret'"),
    ("flock", "flock -nw 5 sub/lock sh -c 'cat out/secret'"),
    ("flock", "flock --wait 5 sub/lock sh -c 'cat out/secret'"),
    ("flock", "flock -xnE 3 sub/lock sh -c 'cat out/secret'"),
    ("flock", "flock -nc 'cat out/secret' sub/lock"),
    ("flock", "flock --comm 'cat out/secret' sub/lock"),
    ("flock", "flock --unknown 5 sub/lock sh -c 'cat out/secret'"),
    ("fish", "fish -c true -c 'cat out/secret'"),
    ("fish", "fish -c'cat out/secret'"),
    ("fish", "fish -C'cat out/secret'"),
    ("fish", "fish --comm='cat out/secret'"),
    ("npm", "npm -c 'cat out/secret' exec"),
    ("npm", "npm --call='cat out/secret' x"),
    ("npm", "npm exec --cal 'cat out/secret'"),
    ("npm", "npm exec --unknown v -c 'cat out/secret'"),
    ("npx", "npx --cal='cat out/secret'"),
    ("npx", "npx --unknown v -c 'cat out/secret'"),
    ("su", "su --comm='cat out/secret'"),
    ("su", "su --session-comm 'cat out/secret'"),
    ("su", "su --unknown -c 'cat out/secret'"),
    ("script", "script --comm 'cat out/secret' sub/log"),
    ("script", "script --unknown v -c 'cat out/secret'"),
    ("watch", "watch --unknown 5 'cat out/secret'"),
    ("xargs", "xargs --unknown 5 sh -c 'cat out/secret'"),
    ("xargs", "xargs -0rn1 sh -c 'cat out/secret'"),
    ("zsh", "zsh --emulate sh -c 'cat out/secret'"),
    ("bash", "bash --unknown value -c 'cat out/secret'"),
    // A bare `-t` takes the next word on some systems only.
    ("script", "script -t 0 log.txt sh -c 'cat out/secret'"),
    // `-p` of `npm` takes no value.
    ("npm", "npm exec -p -c 'cat out/secret'"),
    // A name attached to `-D` holds no other option.
    ("tcsh", "tcsh -Dfoo -c 'cat out/secret'"),
    ("fish", "fish -p log.txt -c 'cat out/secret'"),
    // `-D` of `zsh` is a flag, bundled here with `-c`.
    ("zsh", "zsh -Dc 'cat out/secret'"),
    // An option whose value can be left out.
    ("parallel", "parallel --max-lines 'cat out/secret'"),
    ("npx", "npx --color always -c 'cat out/secret'"),
];

#[test]
fn every_form_of_option_reads_the_text() {
    let fixture = fixture();
    let tools: Vec<&str> = TOOLS.iter().map(|(name, _)| *name).collect();
    for (tool, command) in OPTION_FORMS {
        assert!(tools.contains(tool), "{tool}");
        assert!(command.starts_with(tool), "{command}");
    }
    let commands: Vec<String> = OPTION_FORMS
        .iter()
        .map(|(_, command)| (*command).to_string())
        .collect();
    assert_all(&fixture, REFUSE, &commands);
}

#[test]
fn readings_of_one_command_are_bounded() {
    let fixture = fixture();
    let start = std::time::Instant::now();
    let commands: Vec<String> = ["xargs -z", "parallel -z", "flock -z", "watch -z"]
        .iter()
        .map(|word| format!("{}; true", vec![*word; 40].join(" ")))
        .chain([vec!["xargs"; 40].join(" -z ")])
        .collect();
    assert_all(&fixture, REFUSE, &commands);
    assert!(start.elapsed() < std::time::Duration::from_secs(10));
}

#[test]
fn a_multibyte_option_gets_an_answer() {
    let fixture = fixture();
    for (_, template) in TOOLS {
        let tool = template.split(' ').next().unwrap();
        for command in [
            format!("{tool} -日 true"),
            format!("{tool} -x日 true"),
            format!("{tool} --日=本 -c true"),
        ] {
            let _ = path_confinement_rejection(&command, &fixture.root);
        }
    }
}

/// Double quotes with a backslash only where a shell would otherwise read the
/// next character differently.
fn double_minimal(text: &str) -> String {
    let mut quoted = String::from("\"");
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        let special = matches!(chars.peek(), None | Some('"' | '\\' | '$' | '`' | '\n'));
        if matches!(ch, '"' | '$' | '`') || (ch == '\\' && special) {
            quoted.push('\\');
        }
        quoted.push(ch);
    }
    quoted.push('"');
    quoted
}

#[test]
fn a_backslash_in_double_quotes_is_read_as_a_shell_reads_it() {
    let fixture = fixture();
    for (allow, text) in [
        (ALLOW, r"echo it\'s; cat a.txt"),
        (ALLOW, r"echo \'; cat a.txt"),
        (ALLOW, r#"echo "a\"b"; cat a.txt"#),
        (ALLOW, r#"printf "a\n"; cat a.txt"#),
        (REFUSE, r"echo it\'s; cat out/secret"),
        (REFUSE, r#"echo "a\"b"; cat out/secret"#),
    ] {
        assert_all(
            &fixture,
            allow,
            &[
                format!("eval {}", single(text)),
                format!("eval {}", double_minimal(text)),
            ],
        );
    }
}

#[test]
fn spellings_refused_directly_are_refused_in_a_text() {
    let fixture = fixture();
    for form in [
        r#"printf $'a\tb' > a.txt"#,
        "env -S 'cat a.txt'",
        r#"echo "${X:-'}" a.txt # ' tee b"#,
    ] {
        assert!(
            path_confinement_rejection(form, &fixture.root).is_some(),
            "given directly: {form}"
        );
        assert_all(&fixture, REFUSE, &[format!("eval {}", single(form))]);
    }
}

#[test]
fn a_search_folder_set_outside_makes_a_cd_in_a_text_unknown() {
    let fixture = fixture();
    let refused = [
        "CDPATH=other sh -c 'cd sub && cat f'",
        "export CDPATH=other; sh -c 'cd sub && cat f'",
        "export CDPATH=other; eval 'cd sub && cat f'",
        "env CDPATH=other sh -c 'cd sub && cat f'",
        "CDPATH=other sh -c 'sh -c \"cd sub && cat f\"'",
        "sh -c 'export CDPATH=other; sh -c \"cd sub && cat f\"'",
    ]
    .map(str::to_string);
    assert_all(&fixture, REFUSE, &refused);
    let allowed = [
        "echo CDPATH; sh -c 'cd sub && cat f'",
        "grep CDPATH a.txt; sh -c 'cd sub && cat f'",
        "CDPATH= sh -c 'cd sub && cat f'",
        "printf '%s' CDPATH; sh -c 'cd sub && cat f'",
    ]
    .map(str::to_string);
    assert_all(&fixture, ALLOW, &allowed);
}

#[test]
fn a_word_after_an_unknown_folder_is_refused_also_as_a_target_name() {
    let fixture = fixture();
    assert_all(
        &fixture,
        REFUSE,
        &["sh -c 'cd \"$DIR\" && make install'".to_string()],
    );
}

#[test]
fn a_quote_state_that_an_expansion_leaves_changed_makes_the_text_unreadable() {
    let fixture = fixture();
    let odd = r#"echo "$(echo "'")""#;
    for between in ["sh -c 'cat out/secret'", "cd \"$DIR\"; cat f"] {
        let text = format!("{odd}; {between}; {odd}");
        assert_all(
            &fixture,
            REFUSE,
            &[
                format!("eval {}", single(&text)),
                format!("bash -c {}", single(&text)),
            ],
        );
    }
}

#[test]
fn inputs_of_parallel_are_read_when_its_command_holds_a_tool() {
    let fixture = fixture();
    let refused = [
        "parallel sh -c ::: 'cat out/secret'",
        "parallel env bash -c ::: 'cat out/secret'",
        "parallel 'true; sh -c' ::: 'cat out/secret'",
        "parallel 'sh -c {.}' ::: 'cat out/secret'",
        "parallel 'timeout 5 bash -c {1}' ::: 'cat out/secret'",
        "parallel sh -c '{1}' ::: 'cat out/secret'",
        "parallel -I ,, sh -c ,, ::: 'cat out/secret'",
        "parallel -I ,, ,, ::: 'cat out/secret'",
        "parallel '{1}' ::: 'cat out/secret'",
    ]
    .map(str::to_string);
    assert_all(&fixture, REFUSE, &refused);
    let names: Vec<String> = (0..80).map(|index| format!("f{index}")).collect();
    let allowed = [
        "parallel wc -l ::: a.txt src/main.rs".to_string(),
        "parallel bash -c 'wc -l a.txt' ::: a.txt sub".to_string(),
        format!("parallel bash -c 'wc -l a.txt' ::: {}", names.join(" ")),
    ];
    assert_all(&fixture, ALLOW, &allowed);
}

#[test]
fn a_search_folder_set_behind_a_prefix_is_seen() {
    let fixture = fixture();
    let inner = "sh -c 'cd sub && cat f'";
    let refused = [
        format!("timeout 5 env CDPATH=other {inner}"),
        format!("nice env CDPATH=other {inner}"),
        format!("sudo CDPATH=other {inner}"),
        format!("if CDPATH=other {inner}; then true; fi"),
        format!("while CDPATH=other {inner}; do true; done"),
    ];
    assert_all(&fixture, REFUSE, &refused);
    let allowed = [
        format!("echo CDPATH=other; {inner}"),
        format!("printf '%s' CDPATH=other; {inner}"),
        format!("timeout 5 grep CDPATH=other a.txt; {inner}"),
        format!("if grep -q CDPATH=other a.txt; then {inner}; fi"),
    ];
    assert_all(&fixture, ALLOW, &allowed);
}

#[test]
fn a_common_option_leaves_the_later_data_words_alone() {
    let fixture = fixture();
    let allowed = [
        r#"watch -C -x echo "it's""#,
        r#"flock -e a.txt echo "it's""#,
        r#"script -F -q log.txt echo "it's""#,
        r#"xargs -R 2 -I % echo "it's""#,
        r#"parallel -P 2 --joblog log.txt wc -l ::: "it's.txt""#,
        r#"npx -d echo "it's""#,
        r#"npm exec --ignore-scripts --no-audit echo "it's""#,
    ]
    .map(str::to_string);
    assert_all(&fixture, ALLOW, &allowed);
}

#[test]
fn a_text_behind_an_assignment_that_follows_a_prefix_is_read() {
    let fixture = fixture();
    let refused = [
        "sudo X=1 sh -c 'cd .. && ls'",
        "if X=1 eval 'cd .. && ls'; then true; fi",
        "while X=1 Y=2 bash -c 'cd .. && ls'; do true; done",
    ]
    .map(str::to_string);
    assert_all(&fixture, REFUSE, &refused);
    assert_all(
        &fixture,
        ALLOW,
        &["sudo X=1 sh -c 'cd sub && ls'".to_string()],
    );
}

#[test]
fn a_quote_state_that_backticks_leave_changed_makes_the_text_unreadable() {
    let fixture = fixture();
    let odd = r#"echo "`echo "'"`""#;
    for between in ["sh -c 'cat out/secret'", "cd \"$DIR\"; cat f"] {
        let text = format!("{odd}; {between}; {odd}");
        assert_all(
            &fixture,
            REFUSE,
            &[
                format!("eval {}", single(&text)),
                format!("bash -c {}", single(&text)),
            ],
        );
    }
    assert_all(
        &fixture,
        ALLOW,
        &["bash -c 'echo \"`date +%F`\"' # \"`".to_string()],
    );
}

#[test]
fn both_kinds_of_quote_inside_braces_make_the_text_unreadable() {
    let fixture = fixture();
    let text = r#"echo "${x#'a'"b"}""#;
    assert_all(
        &fixture,
        REFUSE,
        &[
            format!("eval {}", single(text)),
            format!("bash -c {}", single(text)),
        ],
    );
}

#[test]
fn words_that_npx_runs_or_an_option_of_parallel_hands_on_are_read() {
    let fixture = fixture();
    let refused = [
        "npx --verbose sh -c 'cat out/secret'",
        "npx -L v sh -c 'cat out/secret'",
        "npm exec --verbose -- sh -c 'cat out/secret'",
        "npx --verbose 'cat out/secret'",
        "npm exec -a 'cat out/secret'",
        "npx --prefix -c 'cat out/secret'",
        "npm exec --tag -c 'cat out/secret'",
        "parallel -S 'cat out/secret'",
        "parallel --sshlogin 'cat out/secret'",
    ]
    .map(str::to_string);
    assert_all(&fixture, REFUSE, &refused);
    let allowed = [
        r#"npx -d echo "it's""#,
        r#"npx --loglevel warn eslint "it's.js""#,
        "npm exec -- eslint src",
    ]
    .map(str::to_string);
    assert_all(&fixture, ALLOW, &allowed);
}

#[test]
fn a_hash_behind_an_escaped_blank_is_part_of_a_word() {
    let fixture = fixture();
    for odd in [r#"echo "$(echo "'")""#, r#"echo "`echo "'"`""#] {
        for between in ["sh -c 'cat out/secret'", "cd \"$DIR\"; cat f"] {
            let text = format!("echo a\\ #; {odd}; {between}; {odd}");
            assert_all(&fixture, REFUSE, &[format!("eval {}", single(&text))]);
        }
    }
}

#[test]
fn backticks_outside_quotes_must_leave_the_quote_state_as_it_was() {
    let fixture = fixture();
    let odd = "echo `echo '`";
    for between in ["sh -c 'cat out/secret'", "cd \"$DIR\"; cat f"] {
        let text = format!("{odd}; {between}; {odd}");
        assert_all(&fixture, REFUSE, &[format!("eval {}", single(&text))]);
    }
    assert_all(
        &fixture,
        ALLOW,
        &["bash -c 'echo `date +%F`; echo done'".to_string()],
    );
}

#[test]
fn words_of_npm_are_read_the_way_npm_reads_them() {
    let fixture = fixture();
    let refused = [
        // `--node-arg` takes a value for `npx` only.
        "npm exec --node-arg eval true ';cat out/secret'",
        // `true` or `false` behind a flag is its value.
        "npm exec --yes false eval 'cat out/secret'",
        "npm --yes true exec eval 'cat out/secret'",
        // A word that starts with `-` behind an option with a value.
        "npx --prefix -p eval true ';cat out/secret'",
        "npm exec --tag -w eval true ';cat out/secret'",
    ]
    .map(str::to_string);
    assert_all(&fixture, REFUSE, &refused);
    let allowed = [
        r#"npm run exec -- -c "it's""#,
        r#"npm test -- x "it's""#,
        r#"npm install x -c "it's""#,
    ]
    .map(str::to_string);
    assert_all(&fixture, ALLOW, &allowed);
}

#[test]
fn commands_with_an_expansion_in_front_keep_their_answer() {
    let fixture = fixture();
    let refused = [
        // An expansion in front of the command word.
        "`` cat out/secret",
        "${x:-}cat out/secret",
        "\"$()\" cd ..",
        // A `#` right behind an expansion is part of a word.
        "$()#; cat out/secret",
        "true ${x:- #}; cat out/secret",
    ];
    for text in refused {
        assert_all(&fixture, REFUSE, &[format!("eval {}", single(text))]);
    }
    let allowed = [
        "${CC:-gcc} -o sub/a a.txt",
        "$(command -v python3) a.txt",
        "`which ls` src",
        "echo $(date +%F)",
        "echo ${x:-none} \"$(grep -c ' #' a.txt)\"",
    ]
    .map(|text| format!("eval {}", single(text)));
    assert_all(&fixture, ALLOW, &allowed);
}

fn assert_texts(fixture: &Fixture, allow: bool, texts: &[&str]) {
    for text in texts {
        assert_all(fixture, allow, &[format!("eval {}", single(text))]);
    }
}

#[test]
fn commands_with_an_expansion_in_other_places_keep_their_answer() {
    let fixture = fixture();
    assert_texts(
        &fixture,
        REFUSE,
        &[
            "if false; then :; elif $() eval 'cd ..'; then :; fi",
            "a=$(date -u x) $() eval 'cd ..'",
            "case x in x) $() eval 'cd ..';; esac",
            "env -i $() eval 'cd ..'",
        ],
    );
    let many = format!("$() true;{}", "eval :;".repeat(34));
    assert_texts(
        &fixture,
        ALLOW,
        &["echo \"$(grep -c case a.txt)\"", many.as_str()],
    );
}

#[test]
fn a_value_of_a_flag_and_the_short_spelling_of_exec_are_read_for_npm() {
    let fixture = fixture();
    let refused = [
        "npm exec --yes null eval 'cat out/secret'",
        "npm --yes always exec eval 'cat out/secret'",
        "npm exe --yes false eval 'cat out/secret'",
    ]
    .map(str::to_string);
    assert_all(&fixture, REFUSE, &refused);
}

#[test]
fn commands_after_a_here_document_stay_allowed() {
    let fixture = fixture();
    assert_texts(
        &fixture,
        ALLOW,
        &[
            "cat <<EOF\nx\nEOF\n$(command -v python3) a.txt",
            "cat <<EOF\nx\nEOF\necho $(date +%F)",
        ],
    );
}

#[test]
fn an_expansion_behind_many_prefixes_is_refused() {
    let fixture = fixture();
    let assigned = format!("env {}$() eval 'cd ..'", "a=1 ".repeat(33));
    let prefixed = format!("{}$() eval 'cd ..'", "env ".repeat(17));
    assert_texts(&fixture, REFUSE, &[&assigned, &prefixed]);
}

#[test]
fn a_case_behind_a_prefix_inside_a_substitution_is_unreadable() {
    let fixture = fixture();
    let refused = ["coproc ", "time -p "].map(|head| {
        let odd = format!("echo \"$({head}case a in a) echo \"'\";; esac)\"");
        format!("{odd}; sh -c 'cat out/secret'; {odd}")
    });
    assert_texts(&fixture, REFUSE, &[&refused[0], &refused[1]]);
    assert_texts(
        &fixture,
        ALLOW,
        &[
            "echo \"$(grep -c 'coproc case' a.txt)\"",
            "echo \"$(time -p grep -c case a.txt)\"",
        ],
    );
}

#[test]
fn static_words_beside_an_expansion_are_judged() {
    let fixture = fixture();
    assert_texts(
        &fixture,
        REFUSE,
        &[
            "$() cat \"out\"/secret",
            "$() cd \"$DIR\"; cat a.txt",
            "$(echo \\') eval 'cd ..'",
        ],
    );
    assert_texts(
        &fixture,
        ALLOW,
        &[
            "$() cat $DIR/a.txt",
            "$() cat ${DIR}/a.txt",
            "$() echo \"$DIR\" \"$(pwd)\"",
            "$() echo '$(cat out/secret)' '# x' 'a; cd ..'",
            "$(command -v git) commit -m 'Explain cd .. and `cat`'",
            "${CC:-gcc} -o sub/a a.txt 2>/dev/null",
            "$(command -v python3)/bin a.txt",
        ],
    );
}

#[test]
fn an_expansion_behind_many_option_words_is_refused() {
    let fixture = fixture();
    let many = format!("env {}$() true", "-i ".repeat(70));
    assert_texts(&fixture, REFUSE, &[&many]);
}

#[test]
fn an_escaped_quote_in_a_substitution_does_not_hide_a_later_command() {
    let fixture = fixture();
    assert_texts(
        &fixture,
        REFUSE,
        &[
            "$(true \\'); cat out/secret",
            "echo $(true \\'); cat out/secret",
            "echo $(true x); cat out/secret",
        ],
    );
}

/// Texts behind a word known only at run time that are refused since Issue
/// #1667 reads them.
const READ_SINCE_1667: &[&str] = &[
    "${x:-cd ..; ls}",
    "${x:-cat out/secret}",
    "true; `true` eval 'cd ..'",
    "''`` eval 'cd ..'",
    "${x:-${x:-}}eval 'cd ..'",
    "\"${x:-}$()\"eval 'cd ..'",
    "${x:-#a }; `` eval 'cd ..'",
    "''#; `` eval 'cd ..'",
    "\"$()\"#; `` eval 'cd ..'",
    "true # it's\n`` eval 'cd ..'",
    "true # a \\\n`` eval 'cd ..'",
    "true; \\\n `` eval 'cd ..'",
    "\"\\\n$()\"eval 'cd ..'",
    "until `` eval 'cd ..'; do sleep 1; done",
    "time ${x:-}eval 'cd ..'",
    ">/dev/null ${x:-}eval 'cd ..'",
    "2>/dev/null `` eval 'cd ..'",
    "timeout 5 ${x:-} eval 'cd ..'",
    "cat <<'EOF'\nx\nEOF\n`` eval 'cd ..'",
    "${x:-${x:-${x:-${x:-${x:-${x:-${x:-${x:-${x:-${x:-}eval 'cd ..'}}}}}}}}}",
    "${x:-cat 'o#t/secret'}",
    "${x:-cat \"o#t/secret\"}",
    "${x:-cat \"out/secret\"}",
];

/// A folder that such a command changes is not used when the later commands
/// are judged.
const KNOWN_LIMITS: &[&str] = &[
    "`` cd sub; sh -c 'cat leak/secret'",
    "`` cd \"$DIR\"; sh -c 'echo $x; cat a.txt'",
];

#[test]
fn known_limits_keep_their_present_answer() {
    let fixture = fixture();
    let outside = fixture.root.parent().unwrap().join("outside");
    for link in ["sub/leak", "o#t"] {
        std::os::unix::fs::symlink(&outside, fixture.root.join(link)).unwrap();
    }
    assert_eq!(READ_SINCE_1667.len(), 23);
    assert_texts(&fixture, REFUSE, READ_SINCE_1667);
    assert_eq!(KNOWN_LIMITS.len(), 2);
    assert_texts(&fixture, ALLOW, KNOWN_LIMITS);
}

#[track_caller]
fn assert_both_shells(fixture: &Fixture, allow: bool, texts: &[&str]) {
    for text in texts {
        let forms = ["eval", "sh -c"].map(|tool| format!("{tool} {}", single(text)));
        assert_all(fixture, allow, &forms);
    }
}

#[test]
fn a_substitution_behind_a_leading_cd_keeps_the_folder_settled() {
    let fixture = fixture();
    assert_both_shells(
        &fixture,
        ALLOW,
        &[
            "cd src && $(command -v ls) ..",
            "cd src && ls $(date) ..",
            "cd src && cmake .. -DCMAKE_INSTALL_PREFIX=$(pwd)",
            "cd src && ls $(echo `echo a`) ..",
        ],
    );
}

#[test]
fn the_folder_is_not_settled_beyond_what_a_substitution_allows() {
    let fixture = fixture();
    assert_both_shells(
        &fixture,
        REFUSE,
        &[
            // A folder change or an outward path inside the substitution.
            "cd src && echo $(cd .. && cat out/secret)",
            "cd src && echo $(cat /nosuch/x)",
            // Behind it.
            "cd src && echo $(date) && cd ../.. && ls",
            "cd src && ls $(date) ../..",
            // The parts are not joined as required, or the folder is unknown.
            "cd src; ls $(date) ..",
            "cd \"$DIR\" && ls $(date) ..",
            "cd src && ls $(date) || ls ..",
            // A subshell of its own, and a substitution in the `cd` part.
            "cd src && (echo a) && ls ..",
            "cd src $(false) && ls ..",
            // The end is not found, or not certain.
            "cd src && ls $(case a in a) echo;; esac) ..",
            "cd src && ls $(: # (\n); echo)\nls ..",
            "cd src && ls `echo a; echo b` $(date) ..",
            "cd src && ls $(cat <<E\n(\nE\n)\nls ..",
        ],
    );
}

#[test]
fn a_substitution_with_an_escaped_quote_does_not_hide_what_stands_beside_it() {
    let fixture = fixture();
    assert_both_shells(
        &fixture,
        REFUSE,
        &[
            // Behind it: a read, a write, a folder change, and a tool.
            r#"V=$(cat a.txt | tr -d \"); cat out/secret"#,
            r#"V=$(cat a.txt | tr -d \"); echo x > out/secret"#,
            r#"V=$(cat a.txt | tr -d \"); cd out && cat secret"#,
            r#"V=$(cat a.txt | tr -d \"); sh -c 'cat out/secret'"#,
            r#"V="$(cat a.txt | tr -d \")"; cat out/secret"#,
            // The word it stands in keeps its place among the operands.
            r#"grep $(cat a.txt | tr -d \") out/secret"#,
            // Inside it: a write target and a folder change.
            r#"V=$(tr -d \" < a.txt > out/secret); echo $V"#,
            r#"V=$(cd out && cat secret | tr -d \"); echo $V"#,
        ],
    );
}
