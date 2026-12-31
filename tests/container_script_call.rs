//! Issue #1660: `[cd DIR &&] bash|sh FILE [ARGS]` under the container scope.
//!
//! The table holds what the scope and the Bash checks say about each form,
//! beside the direct call `./FILE` of the same form. Nothing in it is run.

use std::path::{Path, PathBuf};
use std::process::Command;

use commandagent::tools::workspace_scope::{self, ScopeGuard};
use tempfile::TempDir;

fn scratch_tempdir() -> TempDir {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/scratch/container-script-call");
    std::fs::create_dir_all(&base).unwrap();
    tempfile::Builder::new()
        .prefix("call-")
        .tempdir_in(&base)
        .unwrap()
}

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    home: PathBuf,
    outside: PathBuf,
    _scope: ScopeGuard,
}

impl Fixture {
    /// The text of a row with its places filled in.
    fn fill(&self, form: &str) -> String {
        form.replace("{ws}", &self.root.to_string_lossy())
            .replace("{home}", &self.home.to_string_lossy())
            .replace("{out}", &self.outside.to_string_lossy())
    }
}

fn fixture() -> Fixture {
    let temp = scratch_tempdir();
    let base = temp.path().canonicalize().unwrap();
    let root = base.join("workspace");
    let home = base.join("home");
    let outside = base.join("outside");
    let state = home.join(".local/state/commandagent");
    for folder in [
        root.join("ssl"),
        root.join("tools"),
        root.join("folder.sh"),
        root.join(".commandagent"),
        home.join(".ssh"),
        state.clone(),
        outside.clone(),
    ] {
        std::fs::create_dir_all(folder).unwrap();
    }
    for script in [
        "gen.sh",
        "ssl/gen.sh",
        "tools/check.sh",
        ".commandagent/x.sh",
    ] {
        std::fs::write(root.join(script), "echo ran\n").unwrap();
    }
    // No script of this fixture has the execute bit.
    std::fs::write(outside.join("out.sh"), "echo outside\n").unwrap();
    std::fs::write(root.join("a.txt"), "notes\n").unwrap();
    std::fs::write(root.join(".env"), "KEY=fake\n").unwrap();
    for (target, link) in [
        (root.join("gen.sh"), "link-in.sh"),
        (outside.join("out.sh"), "link-out.sh"),
        (root.join(".commandagent/x.sh"), "link-record.sh"),
        (root.join("ssl"), "dirlink"),
        (outside.clone(), "dirlink-out"),
    ] {
        std::os::unix::fs::symlink(target, root.join(link)).unwrap();
    }
    let made = Command::new("mkfifo")
        .args([root.join("fifo.sh"), root.join("ssl/fifo.sh")])
        .status()
        .unwrap();
    assert!(made.success());
    let scope =
        workspace_scope::install_for_test(true, &root, &home, &state, None, &base.join("spill"));
    Fixture {
        _temp: temp,
        root,
        home,
        outside,
        _scope: scope,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Relaxed,
    NotRelaxed,
    Refused,
}
use Outcome::{NotRelaxed, Refused, Relaxed};

/// Relaxed, refused by the scope or by the ordinary checks, or run with the
/// ordinary confinement.
fn outcome(root: &Path, command: &str) -> Outcome {
    let answer = workspace_scope::bash_answer_for_test(command, root, &[], true);
    match answer.as_str() {
        "relaxed" => Relaxed,
        "not relaxed" => {
            let refused = commandagent::tools::bash::blocked_reason(command, false).is_some()
                || commandagent::tools::bash::path_confinement_rejection(command, root).is_some();
            if refused { Refused } else { NotRelaxed }
        }
        _ => Refused,
    }
}

/// `{sh}` stands for `bash` and for `sh`; the second text is the same form of
/// the direct call, or empty where there is none.
type Row = (&'static str, &'static str, Outcome, Outcome);

/// The relaxed form. Only the answers of these rows may change.
const RELAXED_FORM: &[Row] = &[
    ("{sh} gen.sh", "./gen.sh", NotRelaxed, Relaxed),
    ("{sh} ssl/gen.sh", "./ssl/gen.sh", Refused, Relaxed),
    ("{sh} {ws}/ssl/gen.sh", "{ws}/ssl/gen.sh", Refused, Relaxed),
    ("{sh} tools/check.sh", "./tools/check.sh", Refused, Relaxed),
    ("{sh} ./gen.sh", "./gen.sh", Refused, Relaxed),
    ("{sh} link-in.sh", "./link-in.sh", NotRelaxed, Relaxed),
    (
        "{sh} gen.sh a b=c --flag",
        "./gen.sh a b=c --flag",
        NotRelaxed,
        Relaxed,
    ),
    (
        "{sh} ssl/gen.sh -c x",
        "./ssl/gen.sh -c x",
        Refused,
        Relaxed,
    ),
    ("{sh} gen.sh\n", "./gen.sh\n", NotRelaxed, Relaxed),
    (
        "cd ssl && {sh} gen.sh",
        "cd ssl && ./gen.sh",
        NotRelaxed,
        Relaxed,
    ),
    (
        "cd {ws} && {sh} ssl/gen.sh",
        "cd {ws} && ./ssl/gen.sh",
        Refused,
        Relaxed,
    ),
    (
        "cd {ws}/ssl && {sh} gen.sh",
        "cd {ws}/ssl && ./gen.sh",
        Refused,
        Relaxed,
    ),
    (
        "{sh} gen.sh > out.txt",
        "./gen.sh > out.txt",
        NotRelaxed,
        Relaxed,
    ),
    (
        "{sh} gen.sh >> out.txt",
        "./gen.sh >> out.txt",
        NotRelaxed,
        Relaxed,
    ),
    (
        "{sh} gen.sh 2> err.txt",
        "./gen.sh 2> err.txt",
        NotRelaxed,
        Relaxed,
    ),
    (
        "{sh} gen.sh > out.txt 2>&1",
        "./gen.sh > out.txt 2>&1",
        NotRelaxed,
        Relaxed,
    ),
    (
        "{sh} gen.sh > {out}/log",
        "./gen.sh > {out}/log",
        Refused,
        Relaxed,
    ),
    (
        "{sh} gen.sh | tail -n 5",
        "./gen.sh | tail -n 5",
        NotRelaxed,
        Relaxed,
    ),
    (
        "{sh} gen.sh | tee out.txt",
        "./gen.sh | tee out.txt",
        NotRelaxed,
        Relaxed,
    ),
    (
        "{sh} ssl/gen.sh 2>&1 | grep x | head",
        "./ssl/gen.sh 2>&1 | grep x | head",
        Refused,
        Relaxed,
    ),
];

/// Forms that stay as they are.
const NOT_RELAXED: &[Row] = &[
    // Options, no operand, and input.
    ("{sh} -c 'echo x'", "", NotRelaxed, Relaxed),
    ("{sh} -c 'cat ssl/gen.sh'", "", NotRelaxed, Relaxed),
    ("{sh} -s", "", NotRelaxed, Relaxed),
    ("{sh} -e gen.sh", "", NotRelaxed, Relaxed),
    ("{sh} +O extglob gen.sh", "", NotRelaxed, Relaxed),
    ("{sh} +o noglob gen.sh", "", NotRelaxed, Relaxed),
    ("{sh} +o noglob /tmp/out.sh", "", NotRelaxed, Relaxed),
    ("{sh} --rcfile x gen.sh", "", NotRelaxed, Relaxed),
    ("{sh} -- gen.sh", "", NotRelaxed, Relaxed),
    ("{sh}", "", NotRelaxed, Relaxed),
    ("{sh} < gen.sh", "", NotRelaxed, Relaxed),
    (
        "{sh} gen.sh < a.txt",
        "./gen.sh < a.txt",
        NotRelaxed,
        NotRelaxed,
    ),
    ("echo x | {sh}", "", NotRelaxed, Relaxed),
    (
        "echo x | {sh} gen.sh",
        "echo x | ./gen.sh",
        NotRelaxed,
        NotRelaxed,
    ),
    // Words that are not literal.
    ("{sh} \"$f\"", "", Refused, Relaxed),
    ("{sh} $f", "", Refused, Relaxed),
    ("{sh} *.sh", "", Refused, Relaxed),
    ("{sh} gen.s?", "", NotRelaxed, Relaxed),
    ("{sh} $(echo gen.sh)", "", Refused, Relaxed),
    ("{sh} `echo gen.sh`", "", Refused, Relaxed),
    ("{sh} ~/x.sh", "", Refused, Relaxed),
    (
        "{sh} gen.sh \"a b\"",
        "./gen.sh \"a b\"",
        NotRelaxed,
        NotRelaxed,
    ),
    ("{sh} gen.sh $HOME", "./gen.sh $HOME", Refused, Refused),
    ("{sh} gen.sh *", "./gen.sh *", Refused, Refused),
    // `..` and links as folders.
    ("{sh} ../x.sh", "", Refused, Relaxed),
    ("{sh} ssl/../gen.sh", "", Refused, Relaxed),
    ("cd .. && {sh} gen.sh", "", Refused, Relaxed),
    ("cd ssl/.. && {sh} gen.sh", "", Refused, Relaxed),
    ("cd dirlink && {sh} gen.sh", "", NotRelaxed, Relaxed),
    ("cd dirlink-out && {sh} out.sh", "", Refused, Relaxed),
    // Folders and the way to them.
    ("cd /tmp && {sh} gen.sh", "", Refused, Relaxed),
    ("cd $D && {sh} gen.sh", "", Refused, Relaxed),
    ("cd -P ssl && {sh} gen.sh", "", NotRelaxed, Relaxed),
    ("cd nowhere && {sh} gen.sh", "", NotRelaxed, Relaxed),
    (
        "cd ssl; {sh} gen.sh",
        "cd ssl; ./gen.sh",
        NotRelaxed,
        Relaxed,
    ),
    (
        "cd ssl\n{sh} gen.sh",
        "cd ssl\n./gen.sh",
        NotRelaxed,
        Relaxed,
    ),
    (
        "cd ssl || {sh} gen.sh",
        "cd ssl || ./gen.sh",
        NotRelaxed,
        Relaxed,
    ),
    ("cd ssl && cd . && {sh} gen.sh", "", NotRelaxed, Relaxed),
    ("cd && {sh} gen.sh", "", Refused, Relaxed),
    ("cd - && {sh} gen.sh", "", Refused, Relaxed),
    // Commands after the script, and before it.
    (
        "{sh} gen.sh && echo x",
        "./gen.sh && echo x",
        NotRelaxed,
        Relaxed,
    ),
    (
        "{sh} gen.sh; echo x",
        "./gen.sh; echo x",
        NotRelaxed,
        Relaxed,
    ),
    ("{sh} gen.sh;", "./gen.sh;", NotRelaxed, Relaxed),
    (
        "{sh} gen.sh || echo x",
        "./gen.sh || echo x",
        NotRelaxed,
        Relaxed,
    ),
    ("{sh} gen.sh &", "./gen.sh &", NotRelaxed, NotRelaxed),
    ("{sh} gen.sh | sh", "", NotRelaxed, Relaxed),
    (
        "{sh} gen.sh | python3 x",
        "./gen.sh | python3 x",
        NotRelaxed,
        NotRelaxed,
    ),
    (
        "echo x && {sh} gen.sh",
        "echo x && ./gen.sh",
        NotRelaxed,
        Relaxed,
    ),
    (
        "tar -xf a.tar && {sh} gen.sh",
        "tar -xf a.tar && ./gen.sh",
        NotRelaxed,
        Relaxed,
    ),
    ("echo x > gen.sh && {sh} gen.sh", "", NotRelaxed, Relaxed),
    ("({sh} gen.sh)", "(./gen.sh)", NotRelaxed, NotRelaxed),
    // Nothing to run.
    ("{sh} missing.sh", "./missing.sh", NotRelaxed, Relaxed),
    ("{sh} folder.sh", "./folder.sh", NotRelaxed, Relaxed),
    ("{sh} fifo.sh", "./fifo.sh", NotRelaxed, Relaxed),
    ("{sh} ./fifo.sh", "./fifo.sh", Refused, Relaxed),
    ("{sh} ssl/fifo.sh", "./ssl/fifo.sh", Refused, Relaxed),
    (
        "cd ssl && {sh} fifo.sh",
        "cd ssl && ./fifo.sh",
        NotRelaxed,
        Relaxed,
    ),
    (
        "cd {ws} && {sh} ssl/fifo.sh",
        "cd {ws} && ./ssl/fifo.sh",
        Refused,
        Relaxed,
    ),
    // A shell name as an argument, and a command in a substitution.
    ("{sh} gen.sh sh", "./gen.sh sh", NotRelaxed, Refused),
    (
        "{sh} gen.sh | grep $(cat a.txt)",
        "./gen.sh | grep $(cat a.txt)",
        Refused,
        Refused,
    ),
    // Another spelling of the word.
    ("\"{sh}\" gen.sh", "", NotRelaxed, Relaxed),
    ("\\{sh} gen.sh", "", NotRelaxed, Relaxed),
    ("./{sh} gen.sh", "", Refused, Relaxed),
    ("/bin/{sh} gen.sh", "", NotRelaxed, Relaxed),
    ("env {sh} gen.sh", "", NotRelaxed, Relaxed),
    ("A=b {sh} gen.sh", "", NotRelaxed, Relaxed),
    ("timeout 60 {sh} gen.sh", "", NotRelaxed, Relaxed),
    ("nohup {sh} gen.sh", "", NotRelaxed, Relaxed),
    ("dash gen.sh", "", NotRelaxed, Relaxed),
    ("source gen.sh", "", NotRelaxed, Relaxed),
    (". gen.sh", "", NotRelaxed, Relaxed),
];

/// Protected places, and links that lead out of the workspace.
const REFUSED: &[Row] = &[
    ("{sh} link-out.sh", "./link-out.sh", Refused, Relaxed),
    ("{sh} ./link-out.sh", "./link-out.sh", Refused, Relaxed),
    (
        "{sh} dirlink-out/out.sh",
        "./dirlink-out/out.sh",
        Refused,
        Relaxed,
    ),
    (
        "{sh} .commandagent/x.sh",
        "./.commandagent/x.sh",
        Refused,
        Refused,
    ),
    (
        "{sh} link-record.sh",
        "./link-record.sh",
        NotRelaxed,
        Refused,
    ),
    (
        "cd .commandagent && {sh} x.sh",
        "cd .commandagent && ./x.sh",
        NotRelaxed,
        Refused,
    ),
    ("{sh} .env", "./.env", Refused, Refused),
    ("{sh} gen.sh .env", "./gen.sh .env", Refused, Refused),
    (
        "{sh} gen.sh --key=.env",
        "./gen.sh --key=.env",
        Refused,
        Refused,
    ),
    (
        "{sh} gen.sh {home}/.ssh/id_rsa",
        "./gen.sh {home}/.ssh/id_rsa",
        Refused,
        Refused,
    ),
    (
        "{sh} gen.sh > .commandagent/log",
        "./gen.sh > .commandagent/log",
        Refused,
        Refused,
    ),
];

/// Compare a whole table, so one run shows every row that differs.
#[test]
fn every_form_has_its_answer_beside_the_direct_call() {
    let fixture = fixture();
    let mut wrong = Vec::new();
    for (form, direct, expected, expected_direct) in
        RELAXED_FORM.iter().chain(NOT_RELAXED).chain(REFUSED)
    {
        let mut check = |form: &str, expected: Outcome| {
            let command = fixture.fill(form);
            let actual = outcome(&fixture.root, &command);
            if actual != expected {
                wrong.push(format!("{command:?}: {actual:?}, expected {expected:?}"));
            }
        };
        for shell in ["bash", "sh"] {
            check(&form.replace("{sh}", shell), *expected);
        }
        if !direct.is_empty() {
            check(direct, *expected_direct);
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
