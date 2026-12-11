#![cfg(unix)]

//! Issue #1329: the refusal *reason* may change, but every accept/refuse
//! decision must stay exactly what base 3d17ee41 produced. These tests drive
//! the public verifier predicates; they never run a shell.

use std::path::Path;

use commandagent::planner::verify::{
    VerifyCommandViolationKind, dependency_install_verify_segment, diagnose_verify_command,
    normalize_planner_verify_command, normalize_runtime_bash_command_for_boundary,
    normalize_verify_command, validate_verify_command,
};

/// The five decision columns the fix must leave at their base values:
/// normalize, validate, planner normalizer, runtime boundary, and the verify
/// step's install-substitution gate.
fn decisions(command: &str, root: &Path) -> [bool; 5] {
    [
        normalize_verify_command(command).is_ok(),
        validate_verify_command(command).is_ok(),
        normalize_planner_verify_command(command).is_ok(),
        normalize_runtime_bash_command_for_boundary(command, root).is_ok(),
        dependency_install_verify_segment(command).is_some(),
    ]
}

#[test]
fn base_decision_parity_table() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let root_text = root.display();
    for (command, expected) in [
        // Previous review B1: grep dash-pattern inputs.
        (r"grep -q \-foo file.txt | cat".to_string(), [false; 5]),
        (r"grep -q \-foo file.txt > out.txt".to_string(), [false; 5]),
        (
            r"grep -q \-foo file.txt ; echo pwned".to_string(),
            [false; 5],
        ),
        (r"grep -q \-foo $(whoami)".to_string(), [false; 5]),
        (r"grep -q \-foo file.txt".to_string(), [false; 5]),
        (r"grep -q \-foo \; id".to_string(), [false; 5]),
        (
            r#"grep -q "-foo\"bar" file.txt | cat"#.to_string(),
            [false; 5],
        ),
        (
            r#"grep -q "-foo\"bar" file.txt > out.txt"#.to_string(),
            [false; 5],
        ),
        (
            r#"grep -q "-foo\"bar" file.txt ; echo pwned"#.to_string(),
            [false; 5],
        ),
        (r#"grep -q "-foo\"bar" $(whoami)"#.to_string(), [false; 5]),
        // Previous review B2: unquoted backslash and the root cd path.
        (
            format!(r"\cd {root_text} && pytest"),
            [false, false, false, false, false],
        ),
        (
            format!(r"cd \{root_text} && pytest"),
            [false, false, false, false, false],
        ),
        (r"npm test | \head -20".to_string(), [false; 5]),
        (r"npm test || \echo ok".to_string(), [false; 5]),
        (r"\npm install".to_string(), [false; 5]),
        // Current review N1: strip/early-return bypass examples.
        (r#"npm test || echo \'a"#.to_string(), [false; 5]),
        (
            r#"grep -q "a\"b" file.txt > out.txt 2>/dev/null"#.to_string(),
            [false; 5],
        ),
        (
            r#"grep -q "\"3000" package.json ; echo pwned"#.to_string(),
            [false; 5],
        ),
        (
            r#"grep -q "data-anvil-state=\"$(whoami)" src/app/page.tsx"#.to_string(),
            [false; 5],
        ),
        // Current review N2: a dropped backslash-newline must not become `cd`.
        (
            format!("c\\\nd {root_text} && pytest"),
            [false, false, false, false, false],
        ),
        // Current review N3: an escaped quote must not look like a plain
        // `npm install` to the verify-step substitution.
        (r"npm install \'a".to_string(), [false; 5]),
        // Acceptance 1: still refused at base; the reason is checked below.
        (r#"grep -q "a\"b' c" file.txt"#.to_string(), [false; 5]),
        // Base runtime admissions that must stay open.
        (
            r#"echo "a\\" ; echo b"#.to_string(),
            [false, false, false, true, false],
        ),
        (
            format!("cd {root_text} && pytest tests/test_x.py"),
            [false, false, false, true, false],
        ),
        ("cd /etc && cat passwd".to_string(), [false; 5]),
        (r#"grep -q "next dev package.json"#.to_string(), [false; 5]),
    ] {
        assert_eq!(decisions(&command, &root), expected, "{command}");
    }
}

#[test]
fn install_substitution_gate_still_recognizes_a_plain_install() {
    assert!(dependency_install_verify_segment("npm install").is_some());
}

#[test]
fn escaped_quote_is_refused_without_the_unbalanced_reason() {
    let command = r#"grep -q "a\"b' c" file.txt"#;
    let diagnosis = diagnose_verify_command(command);
    assert_eq!(
        diagnosis.violation,
        Some(VerifyCommandViolationKind::ShellControlSyntax)
    );
    let reason = diagnosis.reason.as_deref().unwrap_or_default();
    assert!(!reason.contains("unbalanced shell quotes"), "{diagnosis:?}");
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
