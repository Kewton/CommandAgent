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

/// True when at least one unquoted redirect writes a file: `>`, `>>`, `>|`,
/// `&>`, `&>>` with a target other than an FD duplication/close or the exact
/// `/dev/null` discard, or a heredoc (`<<` / `<<-`). Input redirects
/// (`< path`, `0< path`, `<&<digits>`, `<&-`) and here-strings (`<<<`) write
/// nothing and do not count.
pub(super) fn contains_file_writing_redirect(command: &str) -> bool {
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
                    if output_redirect_writes_file(bytes, index + 1) {
                        return true;
                    }
                    index += 1;
                }
                b'&' if bytes.get(index + 1) == Some(&b'>') => {
                    if output_redirect_writes_file(bytes, index + 2) {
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
                _ => index += 1,
            },
        }
    }
    false
}

/// `index` points just after the `>` that opened the output redirect. The
/// `[>]` and `[>|]` forms are consumed first, then the target decides.
fn output_redirect_writes_file(bytes: &[u8], index: usize) -> bool {
    let mut after = index;
    if matches!(bytes.get(after), Some(&b'>') | Some(&b'|')) {
        after += 1;
    }
    if bytes.get(after) == Some(&b'&') {
        let mut target = after + 1;
        while bytes.get(target).is_some_and(u8::is_ascii_whitespace) {
            target += 1;
        }
        // `2>&1`, `2>& 1`, `>&2`, `2>&-`: duplication or close, no file.
        if bytes
            .get(target)
            .is_some_and(|byte| byte.is_ascii_digit() || *byte == b'-')
        {
            return false;
        }
        // `>& out.log` is the `&> out.log` spelling: a file target.
        return !is_dev_null_target(bytes, target);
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
            assert!(!contains_file_writing_redirect(command), "{command}");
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
            assert!(contains_file_writing_redirect(command), "{command}");
        }
    }

    #[test]
    fn quotes_and_escapes_hide_redirect_characters() {
        assert!(!contains_file_writing_redirect(
            r#"python3 -c "print(\"a > b\")""#
        ));
        assert!(!contains_file_writing_redirect(
            r#"python3 -c 'print("a > b")'"#
        ));
        assert!(!contains_file_writing_redirect(r"printf \>"));
        assert!(contains_file_writing_redirect(r#"echo "a" > out.log"#));
    }
}
