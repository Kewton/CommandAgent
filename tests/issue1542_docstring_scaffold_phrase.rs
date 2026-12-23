use std::path::Path;
use std::time::{Duration, Instant};

use commandagent::minimal_loop::evidence::{
    artifact_obligation_evidence, verify_runtime_acceptance,
};

const FIXTURES: &str = "tests/corpus/apps/issue1542-docstring-scaffold-phrase/fixtures";

const STILL_SCAFFOLD_CASES: &[(&str, &str)] = &[
    (
        "A1 module docstring plus print(__doc__)",
        r##"""hello world"""
print(__doc__)
"##,
    ),
    (
        "A2 function docstring plus print(greet.__doc__)",
        r##"def greet():
    """hello world"""


print(greet.__doc__)
"##,
    ),
    (
        "A3 ArgumentParser(description=...).print_help()",
        r##"from argparse import ArgumentParser

ArgumentParser(description="hello world").print_help()
"##,
    ),
    (
        "A4 ArgumentParser(description=...) with only parse_args()",
        r##"from argparse import ArgumentParser

parser = ArgumentParser(description="hello world")
parser.parse_args()
"##,
    ),
    (
        "A5 ArgumentParser(usage=...).print_usage()",
        r##"from argparse import ArgumentParser

ArgumentParser(usage="hello world").print_usage()
"##,
    ),
    (
        "A6 user show(help=...) prints its argument",
        r##"def show(**kwargs):
    print(kwargs["help"])


show(help="hello world")
"##,
    ),
    (
        "A7 def default description printed",
        r##"def show(description="hello world"):
    print(description)
"##,
    ),
    (
        "A8 dict(description=...)[...]",
        r##"print(dict(description="hello world")["description"])
"##,
    ),
    (
        "A9 literal format(usage=...)",
        r##"print("{usage}".format(usage="hello world"))
"##,
    ),
    (
        "B1 def main with TODO comment and pass",
        r##"def main():
    # TODO: implement
    pass
"##,
    ),
    (
        "B2 TODO comment plus raise NotImplementedError",
        r##"# TODO: implement
raise NotImplementedError
"##,
    ),
    (
        "B3 docstring TODO with pass body",
        r##"def main():
    """TODO: implement filtering."""
    pass
"##,
    ),
    (
        "B4 only docstring TODO",
        r##"""TODO: implement filtering."""
"##,
    ),
    ("B5 only TODO comment", "# TODO: implement\n"),
    (
        "B6 docstring marker plus fixed print",
        r##"""Prints hello world."""

print("greetings")
"##,
    ),
    (
        "B7 input read followed by pass with TODO marker",
        r##"# TODO: implement
import sys

data = sys.stdin.read()
pass
"##,
    ),
    (
        "B8 input read followed by raise NotImplementedError",
        r##"# TODO: implement
import sys

data = sys.stdin.read()
raise NotImplementedError(data)
"##,
    ),
    (
        "C1 docstring plus def main() without colon",
        r##"""hello world"""

def main()
    pass
"##,
    ),
    (
        "C2 docstring plus missing indentation",
        r##"""hello world"""

def main():
print("x")
"##,
    ),
    (
        "C3 docstring plus invalid characters",
        r##"""hello world"""

x = 1 $ ? 2
"##,
    ),
    (
        "C4 comment marker plus non-Python prose",
        r##"# hello world
This program filters lines.
"##,
    ),
    (
        "multiline argparse help only",
        r##"from argparse import ArgumentParser

parser = ArgumentParser(
    description=(
        "Usage: python cli.py <<< "
        "'hello world'"
    ),
)
parser.parse_args()
"##,
    ),
];

#[derive(Debug)]
struct Judgment {
    role: String,
    satisfies_implementation: bool,
    passed: bool,
    weak_evidence: Vec<String>,
}

fn fixture_path(name: &str) -> std::path::PathBuf {
    Path::new(FIXTURES).join(name)
}

fn judge_file(fixture: &str, target: &str) -> Judgment {
    let source = std::fs::read_to_string(fixture_path(fixture)).unwrap();
    judge_source(&source, target)
}

fn judge_source(source: &str, target: &str) -> Judgment {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(target), source).unwrap();
    let obligations = artifact_obligation_evidence(dir.path(), &[target.to_string()], &[]);
    let report = verify_runtime_acceptance(
        dir.path(),
        &[target.to_string()],
        &[],
        &[],
        &["implementation_artifact".to_string()],
        &[],
        &[],
    );
    Judgment {
        role: obligations[0].role.clone(),
        satisfies_implementation: obligations[0].satisfies_implementation,
        passed: report.passed,
        weak_evidence: report.weak_evidence,
    }
}

fn assert_implementation(fixture: &str) {
    let judged = judge_file(fixture, "cli.py");
    assert_eq!(judged.role, "implementation", "{fixture}: {judged:?}");
    assert!(judged.satisfies_implementation, "{fixture}: {judged:?}");
    assert!(judged.passed, "{fixture}: {judged:?}");
}

#[test]
fn python_working_program_with_hello_world_docstring_is_implementation() {
    assert_implementation("working_with_docstring_usage.py");
}

#[test]
fn python_working_program_with_hello_world_help_example_is_implementation() {
    assert_implementation("working_with_help_example.py");
}

#[test]
fn python_working_program_with_hello_world_comment_is_implementation() {
    assert_implementation("working_with_comment_usage.py");
}

#[test]
fn python_working_program_with_multiline_help_marker_is_implementation() {
    assert_implementation("working_with_multiline_help_example.py");
}

#[test]
fn python_fixed_print_program_stays_scaffold_with_and_without_documentation() {
    for fixture in ["fixed_print.py", "fixed_print_with_documentation.py"] {
        let judged = judge_file(fixture, "cli.py");
        assert_eq!(judged.role, "scaffold", "{fixture}: {judged:?}");
        assert!(!judged.satisfies_implementation, "{fixture}: {judged:?}");
        assert!(!judged.passed, "{fixture}: {judged:?}");
        assert!(
            judged
                .weak_evidence
                .contains(&"non_implementation_obligation_only:scaffold".to_string()),
            "{fixture}: {judged:?}"
        );
    }
}

#[test]
fn python_scaffold_cases_without_real_processing_stay_scaffold() {
    let mut false_passes = 0;
    for (name, source) in STILL_SCAFFOLD_CASES {
        let judged = judge_source(source, "cli.py");
        if judged.passed {
            false_passes += 1;
        }
        assert_eq!(judged.role, "scaffold", "{name}: {judged:?}");
        assert!(!judged.satisfies_implementation, "{name}: {judged:?}");
        assert!(!judged.passed, "{name}: {judged:?}");
        assert!(
            judged
                .weak_evidence
                .contains(&"non_implementation_obligation_only:scaffold".to_string()),
            "{name}: {judged:?}"
        );
    }
    assert_eq!(false_passes, 0);
}

#[test]
fn python_unanalyzable_file_keeps_the_stricter_scaffold_result() {
    let judged = judge_file("unanalyzable_unterminated_documentation.py", "cli.py");
    assert_eq!(judged.role, "scaffold", "{judged:?}");
    assert!(!judged.satisfies_implementation, "{judged:?}");
    assert!(!judged.passed, "{judged:?}");
}

#[test]
fn other_language_results_do_not_change() {
    let judged = judge_file("other_language_comment.js", "cli.js");
    assert_eq!(judged.role, "scaffold", "{judged:?}");
    assert!(!judged.satisfies_implementation, "{judged:?}");
    assert!(!judged.passed, "{judged:?}");
    assert!(
        judged
            .weak_evidence
            .contains(&"non_implementation_obligation_only:scaffold".to_string()),
        "{judged:?}"
    );
}

#[test]
fn hostile_python_sources_do_not_hang_and_keep_the_old_judgment() {
    let deep = format!(
        "\"\"\"hello world\"\"\"\nx = {}1{}\n",
        "(".repeat(5_000),
        ")".repeat(5_000)
    );
    let huge = format!(
        "\"\"\"{} hello world\"\"\"\nprint(\"x\")\n",
        "a".repeat(300 * 1024)
    );
    let nul = "\"\"\"hello world\"\"\"\nprint(\"x\")\0\n".to_string();
    for (name, source) in [
        ("deep nesting", deep),
        ("huge string", huge),
        ("NUL bytes", nul),
    ] {
        let started = Instant::now();
        let judged = judge_source(&source, "cli.py");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{name} took too long"
        );
        assert_eq!(judged.role, "scaffold", "{name}: {judged:?}");
        assert!(!judged.passed, "{name}: {judged:?}");
    }
}
