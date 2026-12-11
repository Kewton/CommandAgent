//! Issue #1329: a backslash-aware word read used only to choose the refusal
//! reason for a command the base verifier already refused. Accept/refuse and
//! normalization keep using the base `shell_words_with_spans`; a command this
//! module reads as balanced is still refused when the base tokenizer cannot
//! read it.

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DiagnosticWord {
    pub(super) value: String,
}

pub(super) fn words(command: &str) -> Option<Vec<DiagnosticWord>> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_word = false;
    let mut single = false;
    let mut double = false;
    let mut chars = command.char_indices().peekable();
    while let Some((_, ch)) = chars.next() {
        if single {
            if ch == '\'' {
                single = false;
            } else {
                current.push(ch);
            }
            continue;
        }
        if double {
            match ch {
                '"' => double = false,
                '\\' => match chars.peek().map(|(_, next)| *next) {
                    Some('"') | Some('\\') => {
                        if let Some((_, escaped)) = chars.next() {
                            current.push(escaped);
                        }
                    }
                    Some('\n') => {
                        chars.next();
                    }
                    _ => current.push('\\'),
                },
                _ => current.push(ch),
            }
            continue;
        }
        if ch == '\\' {
            match chars.peek().map(|(_, next)| *next) {
                Some('\n') => {
                    chars.next();
                }
                Some(escaped) => {
                    current.push('\\');
                    current.push(escaped);
                    chars.next();
                }
                None => current.push('\\'),
            }
            continue;
        }
        if ch.is_whitespace() {
            if in_word {
                out.push(DiagnosticWord {
                    value: std::mem::take(&mut current),
                });
                in_word = false;
            }
            continue;
        }
        in_word = true;
        match ch {
            '\'' => single = true,
            '"' => double = true,
            _ => current.push(ch),
        }
    }
    if single || double {
        return None;
    }
    if in_word {
        out.push(DiagnosticWord { value: current });
    }
    Some(out)
}

#[cfg(test)]
#[path = "shell_words_tests.rs"]
mod shell_words_tests;
