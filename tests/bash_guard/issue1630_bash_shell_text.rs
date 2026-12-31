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
    (ALLOW, "bash -c 'git add src && git commit -m \"Update main\"'"),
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
    (ALLOW, "node -e 'console.log(require(\"./package.json\").name)'"),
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
    (ALLOW, "bash -c 'while read -r line; do echo \"$line\"; done < a.txt'"),
    (ALLOW, "sh -c 'for d in src sub; do (cd \"$d\" && ls); done'"),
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
