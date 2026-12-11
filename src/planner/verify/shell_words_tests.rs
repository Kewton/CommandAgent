//! Issue #1329: `shell_words_with_spans` must read backslash escapes the way
//! a POSIX shell does. A balanced `\"` inside double quotes is one literal
//! quote, `\\` is one literal backslash, single quotes stay literal, and an
//! unquoted backslash escapes the next character.
//!
//! Every command in the compatibility table has no backslash, so its words and
//! spans must stay exactly what v0.1.12 returned.

use super::*;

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
fn issue1329_escaped_quote_inside_double_quotes_is_balanced() {
    let command = r#"grep -q "a\"b' c" file.txt"#;
    assert_eq!(
        words(command),
        expected(&[("grep", 0), ("-q", 5), ("a\"b' c", 8), ("file.txt", 18),])
    );
    let root = tempfile::tempdir().unwrap();
    let plan = normalize_runtime_bash_command_for_boundary(command, root.path())
        .unwrap_or_else(|err| panic!("{command} must be admitted: {err}"));
    assert_eq!(plan.normalized_command, command);
    assert!(plan.normalization_kind.is_empty(), "{plan:?}");
}

#[test]
fn issue1329_escaped_backslash_before_closing_quote_keeps_semicolon_unquoted() {
    // The negative control for `\"`-only handling: the second backslash escapes
    // the first, the `"` closes the string, and `;` is an unquoted chain.
    let command = r#"echo "a\\" ; echo b"#;
    let tokens = shell_words_with_spans(command).expect("balanced quoting");
    assert!(
        tokens.iter().any(|token| token.value == ";"),
        "the `;` must be its own unquoted token: {tokens:?}"
    );
    let err = normalize_verify_command(command)
        .expect_err("the whole chain is not one deterministic verifier command");
    assert!(
        !err.to_string().contains("unbalanced shell quotes"),
        "{err}"
    );
    let root = tempfile::tempdir().unwrap();
    let plan = normalize_runtime_bash_command_for_boundary(command, root.path())
        .expect("a `;` chain is split into bounded segments");
    assert_eq!(plan.normalization_kind, "shell_control_split");
    assert_eq!(plan.segments.len(), 2, "{plan:?}");
    assert_eq!(plan.segments[0].command.as_str(), r#"echo "a\\""#);
    assert_eq!(plan.segments[1].command.as_str(), "echo b");
}

#[test]
fn issue1329_single_quotes_keep_backslashes_literal() {
    assert_eq!(
        words(r"echo 'a\' b"),
        expected(&[("echo", 0), ("a\\", 5), ("b", 10)])
    );
}

#[test]
fn issue1329_unquoted_backslash_escapes_the_next_character() {
    assert_eq!(
        words(r"grep a\ b file.txt"),
        expected(&[("grep", 0), ("a b", 5), ("file.txt", 10)])
    );
}

#[test]
fn issue1329_trailing_unquoted_backslash_keeps_the_escape_refusal() {
    assert_eq!(
        words(r"echo tail\"),
        expected(&[("echo", 0), ("tail\\", 5)])
    );
    let root = tempfile::tempdir().unwrap();
    let err = normalize_runtime_bash_command_for_boundary(r"echo tail\", root.path())
        .expect_err("an unquoted trailing escape is refused");
    assert!(err.to_string().contains("unquoted shell escape"), "{err}");
}

#[test]
fn issue1329_backslash_newline_is_a_line_continuation() {
    assert_eq!(words("echo a\\\nb"), expected(&[("echo", 0), ("ab", 5)]));
    assert_eq!(words("\"a\\\nb\""), expected(&[("ab", 0)]));
}

#[test]
fn issue1329_unterminated_parameter_expansion_stays_fail_closed() {
    // An unquoted `${` closes only on an unquoted `}`. A quoted `}` inside the
    // expansion does not close it, so a backslash-bearing command with this
    // shape stays unreadable, as Issue #585 requires.
    assert!(shell_words_with_spans("echo ${x/\"\\\"}").is_none());
    assert!(shell_words_with_spans("echo \"${x}\" \\\"").is_some());
    // A command without a backslash keeps the v0.1.12 tokenization, including
    // its historical answer for an unterminated expansion.
    assert!(shell_words_with_spans("echo ${x/\"}\"").is_some());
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
fn verify_command_diagnoses_node_print_unbalanced_quote_with_remedy() {
    let command = r#"node -p "require('./package.json').scripts.dev"#;
    let err =
        normalize_verify_command(command).expect_err("an unterminated double quote is refused");
    let reason = err.to_string();
    assert!(reason.contains("unbalanced shell quotes"), "{reason}");
    assert!(
        reason.contains(r#"grep -q "next dev" package.json"#),
        "{reason}"
    );
}
