#![cfg(unix)]

//! Issue #1329: verify-step Bash refusals must name the real cause. These
//! tests drive the public verifier predicates; they never run a shell.

use commandagent::planner::verify::{
    VerifyCommandViolationKind, diagnose_verify_command,
    normalize_runtime_bash_command_for_boundary,
};

#[test]
fn escaped_quote_inside_double_quotes_is_not_unbalanced() {
    let diagnosis = diagnose_verify_command(r#"grep -q "a\"b' c" file.txt"#);
    assert_eq!(diagnosis.violation, None, "{diagnosis:?}");
}

#[test]
fn unterminated_double_quote_is_still_unbalanced() {
    let diagnosis = diagnose_verify_command(r#"grep -q "next dev package.json"#);
    assert_eq!(
        diagnosis.violation,
        Some(VerifyCommandViolationKind::ShellControlSyntax)
    );
    let reason = diagnosis.reason.as_deref().unwrap_or_default();
    assert!(reason.contains("unbalanced shell quotes"), "{diagnosis:?}");
}

#[test]
fn real_absolute_cd_stays_workspace_escape() {
    let diagnosis = diagnose_verify_command("cd /etc && cat passwd");
    assert_eq!(
        diagnosis.violation,
        Some(VerifyCommandViolationKind::WorkspaceEscape)
    );
}

#[test]
fn commands_refused_for_a_real_reason_stay_refused() {
    for (command, violation) in [
        (
            "npm test && npm run build",
            VerifyCommandViolationKind::ShellControlSyntax,
        ),
        (
            "npm run build | grep error",
            VerifyCommandViolationKind::ShellControlSyntax,
        ),
        (
            "test -f src/app/page.tsx > out.log",
            VerifyCommandViolationKind::ShellControlSyntax,
        ),
        (
            "echo $(whoami)",
            VerifyCommandViolationKind::ShellControlSyntax,
        ),
        (
            r#"node -p "require('./package.json').scripts.dev"#,
            VerifyCommandViolationKind::ShellControlSyntax,
        ),
        ("npm install", VerifyCommandViolationKind::SetupOrDevServer),
        (
            "next dev -p 3011",
            VerifyCommandViolationKind::SetupOrDevServer,
        ),
        (
            r#"grep -q "-p 3011" package.json"#,
            VerifyCommandViolationKind::GrepDashPattern,
        ),
        (r"printf \;", VerifyCommandViolationKind::Blocked),
    ] {
        let diagnosis = diagnose_verify_command(command);
        assert_eq!(
            diagnosis.violation,
            Some(violation),
            "{command}: {diagnosis:?}"
        );
    }
}

#[test]
fn escaped_quote_command_is_not_refused_before_execution() {
    let root = tempfile::tempdir().unwrap();
    let command = r#"grep -q "a\"b' c" file.txt"#;
    let plan = normalize_runtime_bash_command_for_boundary(command, root.path())
        .unwrap_or_else(|err| panic!("{command} must be admitted: {err}"));
    assert_eq!(plan.normalized_command, command);
}

#[test]
fn root_cd_pipeline_stays_refused_before_execution() {
    let root = tempfile::tempdir().unwrap();
    let root_path = root.path().canonicalize().unwrap();
    let command = format!(
        "cd {} && grep -rn \"stringify\" sphinx/ --include=*.py | grep -v \"def stringify\" | head -20",
        root_path.display()
    );
    assert!(
        normalize_runtime_bash_command_for_boundary(&command, &root_path).is_err(),
        "the piped pipeline must stay refused"
    );
}
