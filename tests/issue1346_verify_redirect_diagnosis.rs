#![cfg(unix)]

//! Issue #1346: a redirect that does not write a file (`2>&1`, `2>/dev/null`,
//! an input redirect, a here-string) is refused as general shell-control
//! syntax, not as a file-writing redirect. The five public accept/refuse gates
//! must keep exactly the decision they had at base 9eadb072; the old
//! quote-unaware predicate is kept here as the oracle for that comparison.

use std::path::Path;

use commandagent::planner::verify::{
    VerifyCommandViolationKind, contains_unquoted_redirect_syntax,
    dependency_install_verify_segment, diagnose_verify_command, normalize_planner_verify_command,
    normalize_runtime_bash_command_for_boundary, normalize_verify_command, validate_verify_command,
};

const REDIRECT_REASON: &str = "create or write files with shell redirects";

const R1_BACKTICK_PIPE: &str = r#"pytest -q 2>&1 "`echo \\' > out.log`" | grep x"#;
const R1_BACKTICK_ONLY: &str = r#"echo "`echo \\' > out.log`""#;
const R1_BACKTICK_ESCAPED_QUOTE: &str = r#"echo "`echo \"'\" > out.log`""#;
const R2_GROUP: &str = r#"echo "$( (echo a) > out.log )""#;
const R2_PROCESS_SUB: &str = r#"echo "$(cat <(echo a) > out.log)""#;
const R2_CASE: &str = r#"echo "$(case x in x) echo a > out.log;; esac)""#;
const R3_ESCAPED_QUOTES: &str = r#"echo "a\"b" > out.log "c\"d""#;

const F3_ANSI_C: &str = r#"echo $'a\'b' > out.log"#;
const F3_UNQUOTED_BACKTICK: &str = r#"echo `echo \\' > out.log`"#;
const F3_BRACED: &str = r#"echo "${x:-"'"}" > out.log"#;
const F3_CONTINUATION_SUB: &str = "echo \"$\\\n(echo a > out.log)\"";
const F3_CONTINUATION_HEREDOC: &str = "cat <\\\n<EOF > out.log";
const F3_CONTINUATION_CASE: &str = "ca\\\nse";
const F3_COMMENT: &str = "echo a\n# don't )";
const F3_UNBALANCED_DOUBLE: &str = r#"echo "a > b"#;
const F3_UNBALANCED_SINGLE: &str = "echo 'a > b";

const F4_LEADING_CD_PIPE: &str = "cd sub && echo \"$\\\n(echo a > out.log)\" | grep x | head -3";
const F4_LEADING_CD_ONLY: &str = "cd sub && echo \"$\\\n(echo a > out.log)\"";
const F4_LEADING_CD_COMMENT: &str =
    "cd sub && echo a\n# '\necho b > out.log\necho \\' | grep x | head -3";
const F4_COMMENT_FIRST_LINE: &str = "# '\necho a > out.log\necho \\' | grep x | head -3";
const F4_COMMENT_IN_SUB: &str = "echo \"$(echo a # )\necho b > out.log\n)\"";
const F4_PIPE_CONTINUATION: &str = "echo \"$\\\n(echo a > out.log)\" | grep x | head -3";

/// The accept/refuse decision and diagnosis kind measured at base 9eadb072
/// for every corpus entry. Produced by checking out `9eadb072:src/planner/verify.rs`
/// and running the probe against the five public gates and the diagnosis.
const BASE_DECISION_TABLE: &[(&str, [bool; 5], Option<&str>)] = &[
    (
        "python3 -m pytest tests/test_domain_py.py -q 2>&1 | grep -E \"passed|failed|error\" | head -3",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "npm test 2>&1 && npm run build",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "pytest -q 2>/dev/null && npm test",
        [false, false, false, true, false],
        Some("shell_control_syntax"),
    ),
    (
        "echo \"a,b\" > fixture.csv",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "cat <<EOF > fixture.csv",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "cat <<-EOF > fixture.csv",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "cmd &> out.log",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "cmd >| out.log",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "cmd 2> err.log",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "pytest -q 2>&1 > out.log",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "pytest -q 2>/dev/null > out.log",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "echo \"a,b\" > fixture.csv 2>&1",
        [true, true, false, false, false],
        Some("stderr_merge_stripped"),
    ),
    (
        "pytest -q >/dev/null.txt",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "pytest -q 2>/dev/null2",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "pytest -q >/dev/null/sub",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 -c \"print(\\\"a > b\\\")\" | grep a | head -3",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "npm install 2>&1 && npm test",
        [false, false, false, false, true],
        Some("setup_or_dev_server"),
    ),
    (
        "cd sub && pytest -q -k \"a\\\" > \\\"b\"",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "cd sub && pytest -q -k \"a\\\" < \\\"b\"",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "cd ../escape && python3 app.py < input.csv",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "cmd >&1.log",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "cmd >&2026.csv",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "cmd >&-out.log",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "cmd >&2",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "cmd >&2-",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "echo \"$(echo a > out.log)\"",
        [false, false, false, false, false],
        Some("blocked"),
    ),
    (
        "echo \"`echo a > out.log`\"",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "echo \"$(cat <<EOF > fixture.csv)\"",
        [false, false, false, false, false],
        Some("blocked"),
    ),
    (
        "echo \"$(echo a)\"",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    ("\"a\\\" > \\\"b\"", [true, true, true, true, false], None),
    ("'a > b'", [true, true, true, true, false], None),
    ("\\>", [false, false, false, false, false], Some("blocked")),
    (
        "\"a\\\\\" > f",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "a\\\"b > c",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "npm test 2>&1",
        [true, true, true, true, false],
        Some("stderr_merge_stripped"),
    ),
    (
        "npm test 1>&2",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "npm test >&1",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "npm test 2>& 1",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "npm test 2>&-",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "npm test <&-",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "npm test 2>&1 | head -3",
        [true, true, true, true, false],
        Some("output_pipe_stripped"),
    ),
    (
        "npm test 2>&1 | grep x | head -3",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "npm test 2>/dev/null",
        [true, true, true, true, false],
        Some("stderr_suppression_stripped"),
    ),
    (
        "npm test 2>/dev/null | head -3",
        [true, true, true, true, false],
        Some("output_pipe_stripped"),
    ),
    (
        "npm test 2>/dev/null | grep x | head -3",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "npm test < input.csv",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "npm test <<< \"data\"",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "npm test >/dev/null",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "npm test >> /dev/null",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "npm test >|/dev/null",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "npm test &>/dev/null",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "npm test >/dev/null.txt",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "npm test > out.log",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "npm test >> out.log",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "npm test 2>&1 > out.log",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "npm test 2>/dev/null > out.log",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "npm test && npm run build",
        [false, false, true, true, false],
        Some("shell_control_syntax"),
    ),
    (
        "npm test | grep passed",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "npm test <<EOF > fixture.csv",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "pytest -q 2>&1",
        [true, true, true, true, false],
        Some("stderr_merge_stripped"),
    ),
    (
        "pytest -q 1>&2",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "pytest -q >&1",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "pytest -q 2>& 1",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "pytest -q 2>&-",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "pytest -q <&-",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "pytest -q 2>&1 | head -3",
        [true, true, true, true, false],
        Some("output_pipe_stripped"),
    ),
    (
        "pytest -q 2>&1 | grep x | head -3",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "pytest -q 2>/dev/null",
        [true, true, true, true, false],
        Some("stderr_suppression_stripped"),
    ),
    (
        "pytest -q 2>/dev/null | head -3",
        [true, true, true, true, false],
        Some("output_pipe_stripped"),
    ),
    (
        "pytest -q 2>/dev/null | grep x | head -3",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "pytest -q < input.csv",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "pytest -q <<< \"data\"",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "pytest -q >/dev/null",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "pytest -q >> /dev/null",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "pytest -q >|/dev/null",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "pytest -q &>/dev/null",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "pytest -q >/dev/null.txt",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "pytest -q > out.log",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "pytest -q >> out.log",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "pytest -q 2>&1 > out.log",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "pytest -q 2>/dev/null > out.log",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "pytest -q && npm run build",
        [false, false, true, true, false],
        Some("shell_control_syntax"),
    ),
    (
        "pytest -q | grep passed",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "pytest -q <<EOF > fixture.csv",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 app.py 2>&1",
        [true, true, true, true, false],
        Some("stderr_merge_stripped"),
    ),
    (
        "python3 app.py 1>&2",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 app.py >&1",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 app.py 2>& 1",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 app.py 2>&-",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 app.py <&-",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 app.py 2>&1 | head -3",
        [true, true, true, true, false],
        Some("output_pipe_stripped"),
    ),
    (
        "python3 app.py 2>&1 | grep x | head -3",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 app.py 2>/dev/null",
        [true, true, true, true, false],
        Some("stderr_suppression_stripped"),
    ),
    (
        "python3 app.py 2>/dev/null | head -3",
        [true, true, true, true, false],
        Some("output_pipe_stripped"),
    ),
    (
        "python3 app.py 2>/dev/null | grep x | head -3",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 app.py < input.csv",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 app.py <<< \"data\"",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 app.py >/dev/null",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 app.py >> /dev/null",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 app.py >|/dev/null",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 app.py &>/dev/null",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 app.py >/dev/null.txt",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 app.py > out.log",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 app.py >> out.log",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 app.py 2>&1 > out.log",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 app.py 2>/dev/null > out.log",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 app.py && npm run build",
        [false, false, false, true, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 app.py | grep passed",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 app.py <<EOF > fixture.csv",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 -c \"print(1)\" 2>&1",
        [true, true, true, true, false],
        Some("stderr_merge_stripped"),
    ),
    (
        "python3 -c \"print(1)\" 1>&2",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 -c \"print(1)\" >&1",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 -c \"print(1)\" 2>& 1",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 -c \"print(1)\" 2>&-",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 -c \"print(1)\" <&-",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 -c \"print(1)\" 2>&1 | head -3",
        [true, true, true, true, false],
        Some("output_pipe_stripped"),
    ),
    (
        "python3 -c \"print(1)\" 2>&1 | grep x | head -3",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 -c \"print(1)\" 2>/dev/null",
        [true, true, true, true, false],
        Some("stderr_suppression_stripped"),
    ),
    (
        "python3 -c \"print(1)\" 2>/dev/null | head -3",
        [true, true, true, true, false],
        Some("output_pipe_stripped"),
    ),
    (
        "python3 -c \"print(1)\" 2>/dev/null | grep x | head -3",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 -c \"print(1)\" < input.csv",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 -c \"print(1)\" <<< \"data\"",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 -c \"print(1)\" >/dev/null",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 -c \"print(1)\" >> /dev/null",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 -c \"print(1)\" >|/dev/null",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 -c \"print(1)\" &>/dev/null",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 -c \"print(1)\" >/dev/null.txt",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 -c \"print(1)\" > out.log",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 -c \"print(1)\" >> out.log",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 -c \"print(1)\" 2>&1 > out.log",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 -c \"print(1)\" 2>/dev/null > out.log",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 -c \"print(1)\" && npm run build",
        [false, false, false, true, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 -c \"print(1)\" | grep passed",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "python3 -c \"print(1)\" <<EOF > fixture.csv",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "pytest -q 2>&1 \"`echo \\\\' > out.log`\" | grep x",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "echo \"`echo \\\\' > out.log`\"",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "echo \"`echo \\\"'\\\" > out.log`\"",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "echo \"$( (echo a) > out.log )\"",
        [false, false, false, false, false],
        Some("blocked"),
    ),
    (
        "echo \"$(cat <(echo a) > out.log)\"",
        [false, false, false, false, false],
        Some("blocked"),
    ),
    (
        "echo \"$(case x in x) echo a > out.log;; esac)\"",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "echo \"a\\\"b\" > out.log \"c\\\"d\"",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "echo $'a\\'b' > out.log",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "echo `echo \\\\' > out.log`",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "echo \"${x:-\"'\"}\" > out.log",
        [false, false, false, false, false],
        Some("blocked"),
    ),
    (
        "echo \"$\\\n(echo a > out.log)\"",
        [true, true, false, true, false],
        None,
    ),
    (
        "cat <\\\n<EOF > out.log",
        [false, false, false, false, false],
        Some("blocked"),
    ),
    (
        "ca\\\nse",
        [false, false, false, false, false],
        Some("blocked"),
    ),
    (
        "echo a\n# don't )",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "echo \"a > b",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "echo 'a > b",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "cd sub && echo \"$\\\n(echo a > out.log)\" | grep x | head -3",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "cd sub && echo \"$\\\n(echo a > out.log)\"",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "cd sub && echo a\n# '\necho b > out.log\necho \\' | grep x | head -3",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "# '\necho a > out.log\necho \\' | grep x | head -3",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
    (
        "echo \"$(echo a # )\necho b > out.log\n)\"",
        [false, false, false, false, false],
        Some("blocked"),
    ),
    (
        "echo \"$\\\n(echo a > out.log)\" | grep x | head -3",
        [false, false, false, false, false],
        Some("shell_control_syntax"),
    ),
];

/// The command is refused, and not because it was read as a file write. A
/// trailing `2>&1`, `2>/dev/null` or `| head` is repaired before the
/// redirect classification runs, so its own non-write reason is acceptable.
fn assert_not_file_writing(command: &str) {
    let diagnosis = diagnose_verify_command(command);
    assert!(
        diagnosis.violation.is_some(),
        "{command}: expected a refusal, got {diagnosis:?}"
    );
    let reason = diagnosis.reason.as_deref().unwrap_or_default();
    assert!(
        !reason.contains("shell redirects"),
        "{command}: a non-writing redirect was diagnosed as a file write: {reason}"
    );
}

/// The command reaches the shell-control branch and is refused with the general
/// `ShellControlSyntax` message, not the file-write one.
fn assert_general_shell_control(command: &str) {
    assert_not_file_writing(command);
    let diagnosis = diagnose_verify_command(command);
    assert_eq!(
        diagnosis.violation,
        Some(VerifyCommandViolationKind::ShellControlSyntax),
        "{command}: {diagnosis:?}"
    );
    let reason = diagnosis.reason.as_deref().unwrap_or_default();
    assert!(
        reason.contains("verify command may not use shell control syntax"),
        "{command}: {reason}"
    );
}

fn assert_file_writing_redirect(command: &str) {
    let diagnosis = diagnose_verify_command(command);
    assert_eq!(
        diagnosis.violation,
        Some(VerifyCommandViolationKind::ShellControlSyntax),
        "{command}: {diagnosis:?}"
    );
    let reason = diagnosis.reason.as_deref().unwrap_or_default();
    assert!(
        reason.contains(REDIRECT_REASON),
        "{command}: a file-writing redirect lost its reason: {reason}"
    );
}

#[test]
fn reproducer_is_refused_as_general_shell_control() {
    let command = r#"python3 -m pytest tests/test_domain_py.py -q 2>&1 | grep -E "passed|failed|error" | head -3"#;
    assert_general_shell_control(command);
}

#[test]
fn non_writing_redirects_do_not_look_like_file_writes() {
    // A single trailing `| head` is already repaired before classification.
    for command in [
        "pytest -q 2>&1 | head -5",
        "pytest -q 2>/dev/null | head -5",
        "pytest -q 2> /dev/null | head -5",
        "pytest -q >/dev/null | head -5",
        "pytest -q &>/dev/null | head -5",
        "pytest -q >> /dev/null | head -5",
        r#"python3 -c "print(\"a > b\")" | head -3"#,
    ] {
        assert_not_file_writing(command);
    }
    // A multi-stage pipe is not stripped, so the redirect predicate decides the
    // reason.
    for command in [
        "pytest -q 2>&1 | grep x | head -5",
        "pytest -q 1>&2 | grep x | head -5",
        "pytest -q >&2 | grep x | head -5",
        "pytest -q >&1 | grep x | head -5",
        "pytest -q 2>& 1 | grep x | head -5",
        "pytest -q 2>&- | grep x | head -5",
        "pytest -q <&- | grep x | head -5",
        "pytest -q 2>/dev/null | grep x | head -5",
        "pytest -q 2> /dev/null | grep x | head -5",
        "pytest -q >/dev/null | grep x | head -5",
        "pytest -q &>/dev/null | grep x | head -5",
        "pytest -q &>>/dev/null | grep x | head -5",
        "pytest -q >> /dev/null | grep x | head -5",
        "pytest -q >|/dev/null | grep x | head -5",
        "python3 app.py < input.csv",
        r#"python3 app.py <<< "data""#,
        r#"python3 -c "print(\"a > b\")" | grep a | head -3"#,
    ] {
        assert_general_shell_control(command);
    }
}

#[test]
fn file_writing_redirects_and_heredocs_keep_the_write_reason() {
    for command in [
        r#"echo "a,b" > fixture.csv"#,
        r#"echo "a,b" >> fixture.csv"#,
        "cat <<EOF > fixture.csv",
        "cat <<-EOF > fixture.csv",
        "cmd &> out.log",
        "cmd &>> out.log",
        "cmd >| out.log",
        "cmd 2> err.log",
        "pytest -q 2>&1 > out.log",
        "pytest -q 2>/dev/null > out.log",
        "pytest -q 2>&1 > out.log | grep x | head -3",
        r#"echo "a,b" > fixture.csv 2>&1 && npm run build"#,
        "pytest -q >/dev/null.txt",
        "pytest -q 2>/dev/null2",
        "pytest -q >/dev/null/sub",
    ] {
        assert_file_writing_redirect(command);
    }
}

#[test]
fn a_trailing_stderr_merge_is_still_repaired_first() {
    // Base behavior: the redundant trailing `2>&1` is stripped before the
    // redirect classification, so this stays the stderr-merge refusal. The
    // change must not move it into the file-write shape.
    let diagnosis = diagnose_verify_command(r#"echo "a,b" > fixture.csv 2>&1"#);
    assert_eq!(
        diagnosis.violation,
        Some(VerifyCommandViolationKind::StderrMergeStripped),
        "{diagnosis:?}"
    );
    assert!(
        !diagnosis
            .reason
            .as_deref()
            .unwrap_or_default()
            .contains("shell redirects")
    );
}

#[test]
fn redirect_reason_names_the_python_fixture_guidance_once() {
    let reason = diagnose_verify_command(r#"echo "a,b" > fixture.csv"#)
        .reason
        .unwrap_or_default();
    assert!(
        reason
            .contains("For python-cli behavior probes, fixture CSVs already exist when required;"),
        "{reason}"
    );
    assert!(
        !reason.contains("python-cli behavior-probe fixture CSVs already exist"),
        "the duplicated clause is still present: {reason}"
    );
    assert_eq!(
        reason.matches("fixture CSVs already exist").count(),
        1,
        "{reason}"
    );
}

/// The base `find_outside_quotes` redirect predicate, copied verbatim as the
/// Issue #1346 B3 reference: it knows quotes but not `\"` escapes, and treats
/// every unquoted `<` or `>` as a redirect. Never called by product code.
fn old_contains_file_redirect_syntax(text: &str) -> bool {
    fn find_outside_quotes(text: &str, needle: &str) -> Option<usize> {
        let needle_bytes = needle.as_bytes();
        let bytes = text.as_bytes();
        let mut single = false;
        let mut double = false;
        let mut index = 0usize;
        while index < bytes.len() {
            match bytes[index] {
                b'\'' if !double => {
                    single = !single;
                    index += 1;
                }
                b'"' if !single => {
                    double = !double;
                    index += 1;
                }
                _ if !single && !double && bytes[index..].starts_with(needle_bytes) => {
                    return Some(index);
                }
                _ => index += 1,
            }
        }
        None
    }
    find_outside_quotes(text, ">").is_some() || find_outside_quotes(text, "<").is_some()
}

fn decisions(command: &str, root: &Path) -> [bool; 5] {
    [
        normalize_verify_command(command).is_ok(),
        validate_verify_command(command).is_ok(),
        normalize_planner_verify_command(command).is_ok(),
        normalize_runtime_bash_command_for_boundary(command, root).is_ok(),
        dependency_install_verify_segment(command).is_some(),
    ]
}

fn corpus() -> Vec<String> {
    let mut out = vec![
        r#"python3 -m pytest tests/test_domain_py.py -q 2>&1 | grep -E "passed|failed|error" | head -3"#
            .to_string(),
        "npm test 2>&1 && npm run build".to_string(),
        "pytest -q 2>/dev/null && npm test".to_string(),
        r#"echo "a,b" > fixture.csv"#.to_string(),
        "cat <<EOF > fixture.csv".to_string(),
        "cat <<-EOF > fixture.csv".to_string(),
        "cmd &> out.log".to_string(),
        "cmd >| out.log".to_string(),
        "cmd 2> err.log".to_string(),
        "pytest -q 2>&1 > out.log".to_string(),
        "pytest -q 2>/dev/null > out.log".to_string(),
        r#"echo "a,b" > fixture.csv 2>&1"#.to_string(),
        "pytest -q >/dev/null.txt".to_string(),
        "pytest -q 2>/dev/null2".to_string(),
        "pytest -q >/dev/null/sub".to_string(),
        r#"python3 -c "print(\"a > b\")" | grep a | head -3"#.to_string(),
        "npm install 2>&1 && npm test".to_string(),
        // B1: the base admission predicate must still decide these.
        r#"cd sub && pytest -q -k "a\" > \"b""#.to_string(),
        r#"cd sub && pytest -q -k "a\" < \"b""#.to_string(),
        "cd ../escape && python3 app.py < input.csv".to_string(),
        // B2(a): only a whole-token fd number, `-`, or `digits-` is a dup/close.
        "cmd >&1.log".to_string(),
        "cmd >&2026.csv".to_string(),
        "cmd >&-out.log".to_string(),
        "cmd >&2".to_string(),
        "cmd >&2-".to_string(),
        // B2(b): substitutions inside double quotes and backticks stay visible.
        r#"echo "$(echo a > out.log)""#.to_string(),
        "echo \"`echo a > out.log`\"".to_string(),
        r#"echo "$(cat <<EOF > fixture.csv)""#.to_string(),
        r#"echo "$(echo a)""#.to_string(),
        // Quote and escape boundaries.
        r#""a\" > \"b""#.to_string(),
        r#"'a > b'"#.to_string(),
        r#"\>"#.to_string(),
        r#""a\\" > f"#.to_string(),
        r#"a\"b > c"#.to_string(),
    ];
    for base in [
        "npm test",
        "pytest -q",
        "python3 app.py",
        r#"python3 -c "print(1)""#,
    ] {
        for suffix in [
            "2>&1",
            "1>&2",
            ">&1",
            "2>& 1",
            "2>&-",
            "<&-",
            "2>&1 | head -3",
            "2>&1 | grep x | head -3",
            "2>/dev/null",
            "2>/dev/null | head -3",
            "2>/dev/null | grep x | head -3",
            "< input.csv",
            r#"<<< "data""#,
            ">/dev/null",
            ">> /dev/null",
            ">|/dev/null",
            "&>/dev/null",
            ">/dev/null.txt",
            "> out.log",
            ">> out.log",
            "2>&1 > out.log",
            "2>/dev/null > out.log",
            "&& npm run build",
            "| grep passed",
            "<<EOF > fixture.csv",
        ] {
            out.push(format!("{base} {suffix}"));
        }
    }
    out.extend(
        [
            R1_BACKTICK_PIPE,
            R1_BACKTICK_ONLY,
            R1_BACKTICK_ESCAPED_QUOTE,
            R2_GROUP,
            R2_PROCESS_SUB,
            R2_CASE,
            R3_ESCAPED_QUOTES,
            F3_ANSI_C,
            F3_UNQUOTED_BACKTICK,
            F3_BRACED,
            F3_CONTINUATION_SUB,
            F3_CONTINUATION_HEREDOC,
            F3_CONTINUATION_CASE,
            F3_COMMENT,
            F3_UNBALANCED_DOUBLE,
            F3_UNBALANCED_SINGLE,
            F4_LEADING_CD_PIPE,
            F4_LEADING_CD_ONLY,
            F4_LEADING_CD_COMMENT,
            F4_COMMENT_FIRST_LINE,
            F4_COMMENT_IN_SUB,
            F4_PIPE_CONTINUATION,
        ]
        .map(str::to_string),
    );
    out
}

#[test]
fn five_gates_keep_the_base_decision_across_the_corpus() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for (command, expected_decisions, expected_kind) in BASE_DECISION_TABLE {
        assert_eq!(
            decisions(command, &root),
            *expected_decisions,
            "{command}: decisions"
        );
        let kind = diagnose_verify_command(command)
            .violation
            .map(|violation| violation.as_str());
        assert_eq!(kind, *expected_kind, "{command}: diagnosis kind");
    }
}

#[test]
fn the_pinned_table_covers_the_whole_corpus() {
    let corpus = corpus();
    assert_eq!(BASE_DECISION_TABLE.len(), corpus.len());
    for (index, command) in corpus.iter().enumerate() {
        assert_eq!(
            BASE_DECISION_TABLE[index].0, command,
            "table row {index} is out of corpus order"
        );
    }
}

#[test]
fn base_admission_predicate_matches_the_reference_on_the_corpus() {
    for command in corpus() {
        assert_eq!(
            contains_unquoted_redirect_syntax(&command),
            old_contains_file_redirect_syntax(&command),
            "{command}"
        );
    }
}

#[test]
fn base_redirect_branch_keeps_its_refusal_and_kind() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    // The base predicate decides the branch even when the new scanner sees no
    // file write; the reason is the general shell-control message.
    for command in [
        r#"cd sub && pytest -q -k "a\" > \"b""#,
        r#"cd sub && pytest -q -k "a\" < \"b""#,
        "cd ../escape && python3 app.py < input.csv",
        "pytest -q 2>&1 | grep x | head -3",
    ] {
        assert_eq!(decisions(command, &root), [false; 5], "{command}");
        let diagnosis = diagnose_verify_command(command);
        assert_eq!(
            diagnosis.violation,
            Some(VerifyCommandViolationKind::ShellControlSyntax),
            "{command}: {diagnosis:?}"
        );
        let reason = diagnosis.reason.as_deref().unwrap_or_default();
        assert!(!reason.contains(REDIRECT_REASON), "{command}: {reason}");
        assert!(
            reason.contains("verify command may not use shell control syntax"),
            "{command}: {reason}"
        );
    }
    // Inside the same branch, a real file write keeps the Write-tool reason.
    let command = r#"cd sub && pytest -q -k "a\" > \"b" > out.log"#;
    assert_eq!(decisions(command, &root), [false; 5]);
    let diagnosis = diagnose_verify_command(command);
    assert_eq!(
        diagnosis.violation,
        Some(VerifyCommandViolationKind::ShellControlSyntax),
        "{command}: {diagnosis:?}"
    );
    assert!(
        diagnosis
            .reason
            .as_deref()
            .unwrap_or_default()
            .contains(REDIRECT_REASON),
        "{command}: {diagnosis:?}"
    );
}

#[test]
fn ambiguous_quoted_writes_keep_the_write_reason() {
    for command in [
        R1_BACKTICK_PIPE,
        R1_BACKTICK_ONLY,
        R1_BACKTICK_ESCAPED_QUOTE,
        R2_CASE,
        R3_ESCAPED_QUOTES,
    ] {
        let diagnosis = diagnose_verify_command(command);
        assert_eq!(
            diagnosis.violation,
            Some(VerifyCommandViolationKind::ShellControlSyntax),
            "{command}: {diagnosis:?}"
        );
        assert!(
            diagnosis
                .reason
                .as_deref()
                .unwrap_or_default()
                .contains(REDIRECT_REASON),
            "{command}: {diagnosis:?}"
        );
    }
    // The group and process-substitution forms are refused earlier as blocked;
    // the scanner unit test carries their write classification.
    for command in [R2_GROUP, R2_PROCESS_SUB] {
        assert!(
            diagnose_verify_command(command).violation.is_some(),
            "{command}"
        );
    }
}

#[test]
fn raw_ambiguous_forms_keep_the_write_reason() {
    for command in [
        F3_ANSI_C,
        F3_UNQUOTED_BACKTICK,
        F3_COMMENT,
        F3_UNBALANCED_DOUBLE,
        F3_UNBALANCED_SINGLE,
    ] {
        let diagnosis = diagnose_verify_command(command);
        assert_eq!(
            diagnosis.violation,
            Some(VerifyCommandViolationKind::ShellControlSyntax),
            "{command}: {diagnosis:?}"
        );
        assert!(
            diagnosis
                .reason
                .as_deref()
                .unwrap_or_default()
                .contains(REDIRECT_REASON),
            "{command}: {diagnosis:?}"
        );
    }
    // These are refused (or admitted) before the reason branch; the scanner
    // unit test carries their write classification and the base decision stays.
    for command in [F3_BRACED, F3_CONTINUATION_HEREDOC, F3_CONTINUATION_CASE] {
        assert!(
            diagnose_verify_command(command).violation.is_some(),
            "{command}"
        );
    }
    assert_eq!(diagnose_verify_command(F3_CONTINUATION_SUB).violation, None);
}

#[test]
fn leading_cd_and_multiline_comments_keep_the_write_reason() {
    for command in [
        F4_LEADING_CD_PIPE,
        F4_LEADING_CD_ONLY,
        F4_LEADING_CD_COMMENT,
        F4_COMMENT_FIRST_LINE,
        F4_PIPE_CONTINUATION,
    ] {
        let diagnosis = diagnose_verify_command(command);
        assert_eq!(
            diagnosis.violation,
            Some(VerifyCommandViolationKind::ShellControlSyntax),
            "{command}: {diagnosis:?}"
        );
        assert!(
            diagnosis
                .reason
                .as_deref()
                .unwrap_or_default()
                .contains(REDIRECT_REASON),
            "{command}: {diagnosis:?}"
        );
    }
    // The `$()` form is refused earlier as blocked; the scanner unit test
    // carries its write classification.
    assert!(
        diagnose_verify_command(F4_COMMENT_IN_SUB)
            .violation
            .is_some()
    );
}

#[test]
fn pinned_decision_table() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for (command, expected) in [
        (
            r#"python3 -m pytest tests/test_domain_py.py -q 2>&1 | grep -E "passed|failed|error" | head -3"#,
            [false; 5],
        ),
        ("npm test 2>&1 && npm run build", [false; 5]),
        (
            "pytest -q 2>/dev/null && npm test",
            [false, false, false, true, false],
        ),
        (
            r#"python3 -c "print(\"a > b\")" | head -3"#,
            [true, true, true, true, false],
        ),
        (r#"echo "a,b" > fixture.csv"#, [false; 5]),
        (
            r#"echo "a,b" > fixture.csv 2>&1"#,
            [true, true, false, false, false],
        ),
        ("pytest -q >/dev/null.txt", [false; 5]),
        (r#"python3 app.py <<< "data""#, [false; 5]),
        ("python3 app.py < input.csv", [false; 5]),
        ("test -f package.json", [true, true, true, true, false]),
        ("npm install", [false, false, false, true, true]),
        (
            "npm install 2>&1 && npm test",
            [false, false, false, false, true],
        ),
        ("cd /etc && cat passwd", [false; 5]),
    ] {
        assert_eq!(decisions(command, &root), expected, "{command}");
    }
}
