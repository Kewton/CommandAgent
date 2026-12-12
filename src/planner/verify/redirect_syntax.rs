//! Issue #1346: which unquoted redirects create or write a file. This module
//! only chooses the refusal reason for a command the base verifier already
//! refused; accept/refuse keeps the base quote-unaware redirect predicate in
//! `verify.rs`. Quote and `\"` escape handling matches `shell_control.rs`.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Quote {
    Unquoted,
    Single,
    Double,
}

/// Entry point used by the verifier diagnosis. The raw command (before
/// newlines are collapsed) is checked for constructs the precise scanner does
/// not model; any of them fails safe to "writes". Otherwise the normalized
/// command is scanned as before.
pub(super) fn contains_file_writing_redirect(raw: &str, normalized: &str) -> bool {
    if raw_needs_write_fallback(raw) {
        return true;
    }
    scan_file_writing_redirect(normalized)
}

/// Constructs we do not parse precisely: ANSI-C quotes, backticks,
/// `${...}`, line continuations, comments after a newline, and an unbalanced
/// quote that also contains a redirect character. A bare unbalanced quote
/// without a redirect keeps the existing unbalanced-quote refusal message.
fn raw_needs_write_fallback(command: &str) -> bool {
    command.contains("$'")
        || command.contains('`')
        || command.contains("${")
        || has_line_continuation(command)
        || has_multiline_comment(command)
        || (!quotes_balanced(command) && (command.contains('>') || command.contains('<')))
}

fn has_line_continuation(command: &str) -> bool {
    let bytes = command.as_bytes();
    bytes.windows(2).any(|window| window == b"\\\n")
        || bytes.windows(3).any(|window| window == b"\\\r\n")
}

fn has_multiline_comment(command: &str) -> bool {
    // Any `#` on any line of a multi-line command may start a comment; we do
    // not parse comments, so the whole command fails safe to "writes". A `#`
    // on a single line (e.g. `grep '#'`) does not.
    command.contains('\n') && command.contains('#')
}

fn quotes_balanced(command: &str) -> bool {
    let bytes = command.as_bytes();
    let mut quote = Quote::Unquoted;
    let mut index = 0usize;
    while index < bytes.len() {
        match quote {
            Quote::Unquoted => match bytes[index] {
                b'\\' => index += escaped_width(bytes, index),
                b'\'' => {
                    quote = Quote::Single;
                    index += 1;
                }
                b'"' => {
                    quote = Quote::Double;
                    index += 1;
                }
                _ => index += 1,
            },
            Quote::Single => {
                if bytes[index] == b'\'' {
                    quote = Quote::Unquoted;
                }
                index += 1;
            }
            Quote::Double => match bytes[index] {
                b'"' => {
                    quote = Quote::Unquoted;
                    index += 1;
                }
                b'\\' if double_quote_escape(bytes.get(index + 1).copied()) => {
                    index += escaped_width(bytes, index);
                }
                _ => index += 1,
            },
        }
    }
    quote == Quote::Unquoted
}

/// True when at least one unquoted redirect writes a file: `>`, `>>`, `>|`,
/// `&>`, `&>>` with a target other than an FD duplication/close or the exact
/// `/dev/null` discard, or a heredoc (`<<` / `<<-`). Input redirects
/// (`< path`, `0< path`, `<&<digits>`, `<&-`) and here-strings (`<<<`) write
/// nothing and do not count. Redirects inside a double-quoted `$(...)` or
/// backtick substitution count; an unsupported or unterminated substitution
/// fails safe to "writes".
fn scan_file_writing_redirect(command: &str) -> bool {
    let bytes = command.as_bytes();
    let mut quote = Quote::Unquoted;
    let mut index = 0usize;
    while index < bytes.len() {
        match quote {
            Quote::Unquoted => match bytes[index] {
                b'\\' => index += escaped_width(bytes, index),
                b'\'' => {
                    quote = Quote::Single;
                    index += 1;
                }
                b'"' => {
                    quote = Quote::Double;
                    index += 1;
                }
                b'<' => {
                    if bytes.get(index + 1) == Some(&b'<') {
                        if bytes.get(index + 2) == Some(&b'<') {
                            // Here-string: `<<< word` writes nothing.
                            index += 3;
                        } else {
                            // Heredoc body or file: `<<` / `<<-`.
                            return true;
                        }
                    } else {
                        // Any input redirect or FD input close.
                        index += 1;
                    }
                }
                b'>' => {
                    if output_redirect_writes_file(bytes, index + 1, true) {
                        return true;
                    }
                    index += 1;
                }
                b'&' if bytes.get(index + 1) == Some(&b'>') => {
                    if output_redirect_writes_file(bytes, index + 2, false) {
                        return true;
                    }
                    index += 2;
                }
                _ => index += 1,
            },
            Quote::Single => {
                if bytes[index] == b'\'' {
                    quote = Quote::Unquoted;
                }
                index += 1;
            }
            Quote::Double => match bytes[index] {
                b'"' => {
                    quote = Quote::Unquoted;
                    index += 1;
                }
                b'\\' if double_quote_escape(bytes.get(index + 1).copied()) => {
                    index += escaped_width(bytes, index);
                }
                b'$' if bytes.get(index + 1) == Some(&b'(') => {
                    // Command substitution inside double quotes still runs its
                    // redirects. Unsupported nesting fails safe to "writes".
                    let Some(end) = command_substitution_end(bytes, index + 2) else {
                        return true;
                    };
                    if scan_file_writing_redirect(&command[index + 2..end]) {
                        return true;
                    }
                    index = end + 1;
                }
                b'`' => {
                    let Some(end) = backtick_end(bytes, index + 1) else {
                        return true;
                    };
                    if scan_file_writing_redirect(&command[index + 1..end]) {
                        return true;
                    }
                    index = end + 1;
                }
                _ => index += 1,
            },
        }
    }
    false
}

/// `index` points just after the `>` that opened the output redirect. The
/// `[>]` and `[>|]` forms are consumed first, then the target decides. Only the
/// single `>` form (and not `>>`, `>|`, or `&>`) can carry an FD duplication.
fn output_redirect_writes_file(bytes: &[u8], index: usize, mut allow_fd: bool) -> bool {
    let mut after = index;
    if matches!(bytes.get(after), Some(&b'>') | Some(&b'|')) {
        after += 1;
        allow_fd = false;
    }
    if allow_fd && bytes.get(after) == Some(&b'&') {
        let mut target = after + 1;
        while bytes.get(target).is_some_and(u8::is_ascii_whitespace) {
            target += 1;
        }
        // Only a whole-token number, `-`, or `digits-` is FD duplication or a
        // close (`2>&1`, `2>& 1`, `2>&-`, `2>&2-`). `>&1.log`, `>&2026.csv`
        // and `>&-out.log` write a file.
        return !is_fd_duplication_or_close(bytes, target);
    }
    let mut target = after;
    while bytes.get(target).is_some_and(u8::is_ascii_whitespace) {
        target += 1;
    }
    !is_dev_null_target(bytes, target)
}

/// The exact `/dev/null` token, ended by the string, whitespace, or a shell
/// control character. `/dev/null.txt`, `/dev/null2` and `/dev/null/sub` are
/// ordinary file writes.
fn is_dev_null_target(bytes: &[u8], index: usize) -> bool {
    const DEV_NULL: &[u8] = b"/dev/null";
    if !bytes[index..].starts_with(DEV_NULL) {
        return false;
    }
    match bytes.get(index + DEV_NULL.len()) {
        None => true,
        Some(byte) => {
            byte.is_ascii_whitespace()
                || matches!(byte, b'|' | b';' | b'&' | b')' | b'(' | b'<' | b'>')
        }
    }
}

/// A whole-token FD duplication/close target: a non-empty digit run, `-`, or
/// a digit run followed by `-`. Everything else is a file target (fail-safe).
fn is_fd_duplication_or_close(bytes: &[u8], index: usize) -> bool {
    let mut end = index;
    while let Some(byte) = bytes.get(end) {
        if is_redirect_token_end(*byte) {
            break;
        }
        end += 1;
    }
    let target = &bytes[index..end];
    if target == b"-" {
        return true;
    }
    let digits = target.strip_suffix(b"-").unwrap_or(target);
    !digits.is_empty() && digits.iter().all(u8::is_ascii_digit)
}

fn is_redirect_token_end(byte: u8) -> bool {
    byte.is_ascii_whitespace() || matches!(byte, b';' | b'|' | b'&' | b')' | b'(' | b'<' | b'>')
}

/// The `)` closing a `$(` whose body starts at `start`. Nested parentheses,
/// process substitution, a backtick, or a `case` pattern's `)` are not parsed
/// precisely; they make the caller fail safe to "writes".
fn command_substitution_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut quote = Quote::Unquoted;
    let mut index = start;
    while index < bytes.len() {
        match quote {
            Quote::Unquoted => match bytes[index] {
                b'\\' => index += escaped_width(bytes, index),
                b'\'' => {
                    quote = Quote::Single;
                    index += 1;
                }
                b'"' => {
                    quote = Quote::Double;
                    index += 1;
                }
                b'(' | b'`' => return None,
                b'$' if bytes.get(index + 1) == Some(&b'(') => return None,
                b')' => {
                    if contains_case_keyword(&bytes[start..index]) {
                        return None;
                    }
                    return Some(index);
                }
                _ => index += 1,
            },
            Quote::Single => {
                if bytes[index] == b'\'' {
                    quote = Quote::Unquoted;
                }
                index += 1;
            }
            Quote::Double => match bytes[index] {
                b'"' => {
                    quote = Quote::Unquoted;
                    index += 1;
                }
                b'\\' if double_quote_escape(bytes.get(index + 1).copied()) => {
                    index += escaped_width(bytes, index);
                }
                b'$' if bytes.get(index + 1) == Some(&b'(') => return None,
                b'`' => return None,
                _ => index += 1,
            },
        }
    }
    None
}

/// A `case` word in the body means a `)` may close a pattern, not the
/// substitution; the caller fails safe to "writes".
fn contains_case_keyword(body: &[u8]) -> bool {
    body.split(|byte| !(byte.is_ascii_alphanumeric() || *byte == b'_'))
        .any(|word| word == b"case")
}

/// The backtick closing a substitution whose body starts at `start`. Any
/// backslash in the body is unsupported (escaping inside backticks has its own
/// rules), so the caller fails safe to "writes".
fn backtick_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut index = start;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => return None,
            b'`' => return Some(index),
            _ => index += 1,
        }
    }
    None
}

fn escaped_width(bytes: &[u8], index: usize) -> usize {
    if index + 1 < bytes.len() { 2 } else { 1 }
}

fn double_quote_escape(next: Option<u8>) -> bool {
    next.is_some_and(|byte| matches!(byte, b'$' | b'`' | b'"' | b'\\' | b'\n'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_writing_redirects_are_not_file_writes() {
        for command in [
            "pytest -q 2>&1",
            "pytest -q 1>&2",
            "pytest -q >&2",
            "pytest -q >&1",
            "pytest -q 2>& 1",
            "pytest -q 2>&-",
            "pytest -q <&-",
            "pytest -q 2>/dev/null",
            "pytest -q 2> /dev/null",
            "pytest -q >/dev/null",
            "pytest -q &>/dev/null",
            "pytest -q &>> /dev/null",
            "pytest -q >> /dev/null",
            "pytest -q >|/dev/null",
            "pytest -q >/dev/null | head -5",
            "python3 app.py < input.csv",
            r#"python3 app.py <<< "data""#,
            r#"python3 -c "print(\"a > b\")" | head -3"#,
            r#"python3 -c 'print("a > b")' | head -3"#,
        ] {
            assert!(!scan_file_writing_redirect(command), "{command}");
        }
    }

    #[test]
    fn file_writing_redirects_and_heredocs_are_detected() {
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
            r#"echo "a,b" > fixture.csv 2>&1"#,
            "pytest -q >/dev/null.txt",
            "pytest -q 2>/dev/null2",
            "pytest -q >/dev/null/sub",
            "pytest -q > /dev/nullx",
        ] {
            assert!(scan_file_writing_redirect(command), "{command}");
        }
    }

    #[test]
    fn quotes_and_escapes_hide_redirect_characters() {
        assert!(!scan_file_writing_redirect(
            r#"python3 -c "print(\"a > b\")""#
        ));
        assert!(!scan_file_writing_redirect(
            r#"python3 -c 'print("a > b")'"#
        ));
        assert!(!scan_file_writing_redirect(r"printf \>"));
        assert!(scan_file_writing_redirect(r#"echo "a" > out.log"#));
    }

    #[test]
    fn fd_duplication_needs_the_whole_target_token() {
        // Only a whole-token number, `-`, or `digits-` is a dup/close.
        for command in [
            "cmd >&1", "cmd >& 1", "cmd >&2", "cmd >&2-", "cmd >&-", "cmd >&10",
        ] {
            assert!(!scan_file_writing_redirect(command), "{command}");
        }
        for command in [
            "cmd >&1.log",
            "cmd >&2026.csv",
            "cmd >&-out.log",
            "cmd >&1.log 2>/dev/null",
            "cmd >>&1",
            "cmd &>&1",
        ] {
            assert!(scan_file_writing_redirect(command), "{command}");
        }
    }

    #[test]
    fn quoted_command_substitutions_are_scanned_for_writes() {
        for command in [
            r#"echo "$(echo a > out.log)""#,
            "echo \"`echo a > out.log`\"",
            r#"echo "$(cat <<EOF > fixture.csv)""#,
            r#"echo "$(echo $(date) > out.log)""#,
            r#"echo "$(echo a > out.log""#,
            "echo \"`echo a > out.log\"",
        ] {
            assert!(scan_file_writing_redirect(command), "{command}");
        }
        for command in [
            r#"echo "$(echo a)""#,
            r#"echo "a > b""#,
            "echo \"`echo a`\"",
        ] {
            assert!(!scan_file_writing_redirect(command), "{command}");
        }
    }

    #[test]
    fn backticks_with_backslashes_fail_safe_to_writes() {
        for command in [
            r#"pytest -q 2>&1 "`echo \\' > out.log`" | grep x"#,
            r#"echo "`echo \\' > out.log`""#,
            r#"echo "`echo \"'\" > out.log`""#,
        ] {
            assert!(scan_file_writing_redirect(command), "{command}");
        }
    }

    #[test]
    fn ambiguous_substitution_parentheses_fail_safe_to_writes() {
        for command in [
            r#"echo "$( (echo a) > out.log )""#,
            r#"echo "$(cat <(echo a) > out.log)""#,
            r#"echo "$(case x in x) echo a > out.log;; esac)""#,
        ] {
            assert!(scan_file_writing_redirect(command), "{command}");
        }
        // The simple substitution still writes nothing.
        assert!(!scan_file_writing_redirect(r#"echo "$(echo a)""#));
        assert!(!scan_file_writing_redirect(r#"echo "a > b""#));
    }

    #[test]
    fn raw_ambiguous_forms_fail_safe_to_writes() {
        for command in [
            r#"echo $'a\'b' > out.log"#,
            r#"echo `echo \\' > out.log`"#,
            r#"echo "${x:-"'"}" > out.log"#,
            "echo \"$\\\n(echo a > out.log)\"",
            "cat <\\\n<EOF > out.log",
            "ca\\\nse",
            "echo a\n# don't )",
            "# '\necho a > out.log\necho \\' | grep x | head -3",
            "echo \"$(echo a # )\necho b > out.log\n)\"",
            r#"echo "a > b"#,
            "echo 'a > b",
        ] {
            assert!(
                contains_file_writing_redirect(command, command),
                "{command}"
            );
        }
        // A `#` on a single line is not a comment shape.
        for command in ["grep '#' file | head -3", "echo '# no newline'"] {
            assert!(
                !contains_file_writing_redirect(command, command),
                "{command}"
            );
        }
        // Bare unbalanced quotes without a redirect keep the #1329 message.
        assert!(!contains_file_writing_redirect(
            r#"grep -q "next dev package.json"#,
            r#"grep -q "next dev package.json"#,
        ));
        // The simple non-writing forms stay false through the entry.
        for command in [
            "pytest -q 2>&1",
            "pytest -q 2>/dev/null",
            "pytest -q >/dev/null",
            "pytest -q 2>&1 | grep x | head -3",
            "python3 app.py < input.csv",
            r#"python3 -c "print(\"a > b\")""#,
        ] {
            assert!(
                !contains_file_writing_redirect(command, command),
                "{command}"
            );
        }
    }
}
