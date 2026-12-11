//! Issue #1329: the base `shell_words_with_spans` keeps its v0.1.12 behavior
//! (it decides accept/refuse). The diagnostic tokenizer reads backslash
//! escapes only to choose the refusal reason for a command that is already
//! refused.

use super::super::*;
use super::words as diagnostic_words;

fn words(command: &str) -> Vec<(String, usize)> {
    shell_words_with_spans(command)
        .unwrap_or_else(|| panic!("expected shell words for {command:?}"))
        .into_iter()
        .map(|word| (word.value, word.start))
        .collect()
}

fn expected(case: &[(&str, usize)]) -> Vec<(String, usize)> {
    case.iter()
        .map(|(value, start)| ((*value).to_string(), *start))
        .collect()
}

#[test]
fn issue1329_escaped_quote_is_refused_without_the_unbalanced_reason() {
    let command = r#"grep -q "a\"b' c" file.txt"#;
    // The decision stays on the base tokenizer: it cannot read the command.
    assert!(shell_words_with_spans(command).is_none());
    // The reason-only read sees balanced quoting, so the refusal must not blame
    // an unbalanced quote. The command is still refused.
    assert!(diagnostic_words(command).is_some());
    let diagnosis = diagnose_verify_command(command);
    assert_eq!(
        diagnosis.violation,
        Some(VerifyCommandViolationKind::ShellControlSyntax)
    );
    let reason = diagnosis.reason.as_deref().unwrap_or_default();
    assert!(!reason.contains("unbalanced shell quotes"), "{diagnosis:?}");
}

#[test]
fn issue1329_truly_unbalanced_quote_keeps_the_remedy() {
    let command = r#"node -p "require('./package.json').scripts.dev"#;
    assert!(shell_words_with_spans(command).is_none());
    assert!(diagnostic_words(command).is_none());
    let diagnosis = diagnose_verify_command(command);
    let reason = diagnosis.reason.as_deref().unwrap_or_default();
    assert!(reason.contains("unbalanced shell quotes"), "{diagnosis:?}");
    assert!(
        reason.contains(r#"grep -q "next dev" package.json"#),
        "{diagnosis:?}"
    );
}

#[test]
fn issue1329_escaped_backslash_before_closing_quote_keeps_semicolon_unquoted() {
    let command = r#"echo "a\\" ; echo b"#;
    let base = shell_words_with_spans(command).expect("base tokenizer reads this command");
    assert!(
        base.iter().any(|token| token.value == ";"),
        "base tokenizer must keep `;` as its own unquoted token: {base:?}"
    );
    let diagnostic = diagnostic_words(command).expect("diagnostic read");
    assert!(
        diagnostic.iter().any(|token| token.value == ";"),
        "diagnostic tokenizer must keep `;` as its own unquoted token: {diagnostic:?}"
    );
    let err = normalize_verify_command(command)
        .expect_err("the whole chain is not one deterministic verifier command");
    assert!(
        !err.to_string().contains("unbalanced shell quotes"),
        "{err}"
    );
    let root = tempfile::tempdir().unwrap();
    assert!(
        normalize_runtime_bash_command_for_boundary(command, root.path()).is_ok(),
        "the runtime still splits the chain into bounded segments"
    );
}

#[test]
fn issue1329_single_quotes_keep_backslashes_literal() {
    assert_eq!(
        words(r"echo 'a\' b"),
        expected(&[("echo", 0), ("a\\", 5), ("b", 10)])
    );
}

#[test]
fn issue1329_commands_without_backslashes_keep_v0112_words_and_spans() {
    for (command, case) in [
        ("npm test", &[("npm", 0), ("test", 4)][..]),
        (
            "npm run build && npm test",
            &[
                ("npm", 0),
                ("run", 4),
                ("build", 8),
                ("&&", 14),
                ("npm", 17),
                ("test", 21),
            ][..],
        ),
        (
            r#"grep -q "next dev -p 3011" package.json"#,
            &[
                ("grep", 0),
                ("-q", 5),
                ("next dev -p 3011", 8),
                ("package.json", 27),
            ][..],
        ),
        (
            "grep -q '-p 3011' package.json",
            &[("grep", 0), ("-q", 5), ("-p 3011", 8), ("package.json", 18)][..],
        ),
        (
            "cd app && npm run build",
            &[
                ("cd", 0),
                ("app", 3),
                ("&&", 7),
                ("npm", 10),
                ("run", 14),
                ("build", 18),
            ][..],
        ),
        (
            "python -m compileall -q src",
            &[
                ("python", 0),
                ("-m", 7),
                ("compileall", 10),
                ("-q", 21),
                ("src", 24),
            ][..],
        ),
        (
            r#"echo "EXIT_CODE=$?""#,
            &[("echo", 0), ("EXIT_CODE=$?", 5)][..],
        ),
        (
            r#"printf 'a b' "c d""#,
            &[("printf", 0), ("a b", 7), ("c d", 13)][..],
        ),
        (r#"echo "" x"#, &[("echo", 0), ("", 5), ("x", 8)][..]),
        (r#"echo a"b"'c'"#, &[("echo", 0), ("abc", 5)][..]),
        ("  spaced   words  ", &[("spaced", 2), ("words", 11)][..]),
        (
            r#"node -p "require('./package.json').scripts.dev""#,
            &[
                ("node", 0),
                ("-p", 5),
                ("require('./package.json').scripts.dev", 8),
            ][..],
        ),
        (
            "test -f 'src/app/page.tsx'",
            &[("test", 0), ("-f", 5), ("src/app/page.tsx", 8)][..],
        ),
        ("sh smoke-check.sh", &[("sh", 0), ("smoke-check.sh", 3)][..]),
    ] {
        assert_eq!(words(command), expected(case), "{command}");
    }
}

#[test]
fn issue1329_diagnostic_tokenizer_reads_double_quote_escapes() {
    let command = r#"echo "a\"b" "c\\d""#;
    let diagnostic = diagnostic_words(command).expect("balanced quoting");
    let values = diagnostic
        .iter()
        .map(|word| word.value.as_str())
        .collect::<Vec<_>>();
    assert_eq!(values, ["echo", "a\"b", "c\\d"]);
}
