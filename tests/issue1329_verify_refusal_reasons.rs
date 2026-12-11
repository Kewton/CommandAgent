#![cfg(unix)]

//! Issue #1329: verify-step Bash refusals must name the real cause. These
//! tests drive the public verifier predicates; they never run a shell.

use std::path::Path;

use commandagent::planner::verify::{
    VerifyCommandViolationKind, diagnose_verify_command, normalize_planner_verify_command,
    normalize_runtime_bash_command_for_boundary, normalize_verify_command, validate_verify_command,
};

/// Issue #1329 review r1: every normalizer column must keep refusing a command
/// that the base and the current tree refuse.
fn assert_refused_in_every_normalizer(command: &str, root: &Path) {
    assert!(
        normalize_verify_command(command).is_err(),
        "normalize_verify_command admitted {command:?}"
    );
    assert!(
        validate_verify_command(command).is_err(),
        "validate_verify_command admitted {command:?}"
    );
    assert!(
        normalize_planner_verify_command(command).is_err(),
        "normalize_planner_verify_command admitted {command:?}"
    );
    assert!(
        normalize_runtime_bash_command_for_boundary(command, root).is_err(),
        "normalize_runtime_bash_command_for_boundary admitted {command:?}"
    );
}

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

#[test]
fn grep_dash_pattern_repair_does_not_bypass_a_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for command in [
        r"grep -q \-foo file.txt | cat",
        r"grep -q \-foo file.txt > out.txt",
        r"grep -q \-foo file.txt ; echo pwned",
        r"grep -q \-foo $(whoami)",
        r#"grep -q "-foo\"bar" file.txt | cat"#,
        r#"grep -q "-foo\"bar" file.txt > out.txt"#,
        r#"grep -q "-foo\"bar" file.txt ; echo pwned"#,
        r#"grep -q "-foo\"bar" file.txt $(whoami)"#,
        r"grep -q \-foo file.txt",
        r"grep -q \-foo \; id",
    ] {
        assert_refused_in_every_normalizer(command, root);
    }
}

#[test]
fn unquoted_backslash_stays_refused_through_the_root_cd_path() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let root_text = root.display();
    for command in [
        format!(r"\cd {root_text} && pytest"),
        format!(r"cd \{root_text} && pytest"),
        r"\npm install".to_string(),
        r"npm test | \head -20".to_string(),
        r"npm test || \echo ok".to_string(),
    ] {
        assert_refused_in_every_normalizer(&command, &root);
    }
}

#[test]
fn intended_relaxations_stay_open() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();

    let escaped_quote = r#"grep -q "a\"b' c" file.txt"#;
    assert!(normalize_verify_command(escaped_quote).is_ok());
    assert!(validate_verify_command(escaped_quote).is_ok());
    assert!(normalize_planner_verify_command(escaped_quote).is_ok());
    assert!(normalize_runtime_bash_command_for_boundary(escaped_quote, &root).is_ok());

    let root_cd = format!("cd {} && pytest tests/test_x.py", root.display());
    assert!(normalize_verify_command(&root_cd).is_err());
    assert!(validate_verify_command(&root_cd).is_err());
    assert!(normalize_planner_verify_command(&root_cd).is_err());
    assert!(normalize_runtime_bash_command_for_boundary(&root_cd, &root).is_ok());

    let escaped_backslash = r#"echo "a\\" ; echo b"#;
    assert!(normalize_verify_command(escaped_backslash).is_err());
    assert!(validate_verify_command(escaped_backslash).is_err());
    assert!(normalize_planner_verify_command(escaped_backslash).is_err());
    assert!(normalize_runtime_bash_command_for_boundary(escaped_backslash, &root).is_ok());

    assert_refused_in_every_normalizer("cd /etc && cat passwd", &root);
}
