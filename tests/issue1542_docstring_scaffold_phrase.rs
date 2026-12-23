use std::path::{Path, PathBuf};

use commandagent::minimal_loop::evidence::{
    artifact_obligation_evidence, verify_runtime_acceptance,
};

const FIXTURES: &str = "tests/corpus/apps/issue1542-docstring-scaffold-phrase/fixtures";

#[derive(Debug)]
struct Judgment {
    role: String,
    satisfies_implementation: bool,
    passed: bool,
    weak_evidence: Vec<String>,
}

fn fixture_path(name: &str) -> PathBuf {
    Path::new(FIXTURES).join(name)
}

fn judge(fixture: &str, target: &str) -> Judgment {
    let dir = tempfile::tempdir().unwrap();
    let content = std::fs::read_to_string(fixture_path(fixture)).unwrap();
    std::fs::write(dir.path().join(target), content).unwrap();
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

#[test]
fn python_working_program_with_hello_world_docstring_is_implementation() {
    let judged = judge("working_with_docstring_usage.py", "cli.py");
    assert_eq!(judged.role, "implementation", "{judged:?}");
    assert!(judged.satisfies_implementation, "{judged:?}");
    assert!(judged.passed, "{judged:?}");
}

#[test]
fn python_working_program_with_hello_world_help_example_is_implementation() {
    let judged = judge("working_with_help_example.py", "cli.py");
    assert_eq!(judged.role, "implementation", "{judged:?}");
    assert!(judged.satisfies_implementation, "{judged:?}");
    assert!(judged.passed, "{judged:?}");
}

#[test]
fn python_fixed_print_program_stays_scaffold_with_and_without_documentation() {
    for fixture in ["fixed_print.py", "fixed_print_with_documentation.py"] {
        let judged = judge(fixture, "cli.py");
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
fn python_unanalyzable_file_keeps_the_stricter_scaffold_result() {
    let judged = judge("unanalyzable_unterminated_documentation.py", "cli.py");
    assert_eq!(judged.role, "scaffold", "{judged:?}");
    assert!(!judged.satisfies_implementation, "{judged:?}");
    assert!(!judged.passed, "{judged:?}");
}

#[test]
fn other_language_results_do_not_change() {
    let judged = judge("other_language_comment.js", "cli.js");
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
