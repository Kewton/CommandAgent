//! Issue #1374: refuse a command line that combines shell expansion syntax
//! with a slash outside single quotes, except for a narrow system-prefix token
//! and the `$?` status parameter.
//!
//! The line is scanned once while tracking the quote state (normal, single,
//! double, ANSI-C, and nested `$(...)` / `${...}` frames). Expansion syntax
//! counts a dollar (except `$?`), a backtick, a brace expansion, a nested shell
//! word, or an unreadable line (input commands only). Every slash outside
//! single quotes counts unless the whole whitespace-delimited token is a plain
//! allowlisted system prefix. A slash inside single quotes is a known limit and
//! is not counted.

use std::path::Path;

/// Guidance appended only to the case C rejection message. The existing
/// `bash_path_confinement_error` prefix and `UNVERIFIABLE_REASON` wording stay
/// unchanged.
pub(super) const CASE_C_GUIDANCE: &str = "use a workspace-relative path such as `./scripts/x.sh`, write each brace word separately, or place `/` inside single quotes";

/// Whether the input command is refused by the case C rule. `elided` is the
/// output of `strip_comments_and_heredocs`; `None` fails closed.
pub(super) fn input_command_refused(elided: Option<&str>) -> bool {
    let Some(text) = elided else {
        return true;
    };
    let analysis = analyze(text);
    if analysis.expansion.unreadable {
        return true;
    }
    refused(text, &analysis)
}

/// Whether an output line triggers the case C annotation. An unreadable output
/// line does not trigger case C; the existing candidate scan still runs.
pub(super) fn output_line_refused(line: &str) -> bool {
    let analysis = analyze(line);
    if analysis.expansion.unreadable {
        return false;
    }
    refused(line, &analysis)
}

fn refused(line: &str, analysis: &Analysis) -> bool {
    if !analysis.expansion.any() {
        return false;
    }
    analysis
        .slashes
        .iter()
        .any(|position| !slash_exempt(line, *position))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Expansion {
    dollar: bool,
    backtick: bool,
    brace: bool,
    nested_shell: bool,
    unreadable: bool,
}

impl Expansion {
    fn any(self) -> bool {
        self.dollar || self.backtick || self.brace || self.nested_shell || self.unreadable
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Frame {
    Normal,
    CommandSub(usize),
    ParamExp(usize),
    Single,
    Double,
    AnsiC,
}

struct Analysis {
    expansion: Expansion,
    slashes: Vec<usize>,
}

fn analyze(line: &str) -> Analysis {
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    let mut expansion = Expansion {
        nested_shell: has_nested_shell(&chars),
        ..Expansion::default()
    };
    let mut slashes = Vec::new();
    let mut frames: Vec<Frame> = vec![Frame::Normal];
    let mut brace_stack: Vec<(usize, usize)> = Vec::new();
    let mut commas = 0usize;
    let mut dotdots = 0usize;
    let mut index = 0usize;
    while index < chars.len() {
        let frame = *frames.last().unwrap_or(&Frame::Normal);
        let (position, ch) = chars[index];
        match frame {
            Frame::Single => {
                if ch == '\'' {
                    frames.pop();
                }
                index += 1;
            }
            Frame::AnsiC => match ch {
                '\\' => {
                    let Some(next) = chars.get(index + 1).map(|(_, next)| *next) else {
                        expansion.unreadable = true;
                        break;
                    };
                    if next == '/' {
                        slashes.push(chars[index + 1].0);
                    }
                    index += 2;
                }
                '\'' => {
                    frames.pop();
                    index += 1;
                }
                '/' => {
                    slashes.push(position);
                    index += 1;
                }
                _ => index += 1,
            },
            Frame::Double => match ch {
                '\\' => {
                    let Some(next) = chars.get(index + 1).map(|(_, next)| *next) else {
                        expansion.unreadable = true;
                        break;
                    };
                    if matches!(next, '$' | '`' | '"' | '\\' | '\n') {
                        index += 2;
                    } else {
                        index += 1;
                    }
                }
                '"' => {
                    frames.pop();
                    index += 1;
                }
                '$' => {
                    if !dollar_excluded(&chars, index) {
                        expansion.dollar = true;
                    }
                    if next_char(&chars, index) == Some('(') {
                        frames.push(Frame::CommandSub(0));
                        index += 2;
                    } else if next_char(&chars, index) == Some('{') {
                        frames.push(Frame::ParamExp(1));
                        index += 2;
                    } else {
                        index += 1;
                    }
                }
                '`' => {
                    expansion.backtick = true;
                    index += 1;
                }
                '/' => {
                    slashes.push(position);
                    index += 1;
                }
                _ => index += 1,
            },
            Frame::Normal | Frame::CommandSub(_) | Frame::ParamExp(_) => {
                let in_param = matches!(frame, Frame::ParamExp(_));
                match ch {
                    '\\' => {
                        let Some(next) = chars.get(index + 1).map(|(_, next)| *next) else {
                            expansion.unreadable = true;
                            break;
                        };
                        if next == '/' {
                            slashes.push(chars[index + 1].0);
                        }
                        index += 2;
                    }
                    '\'' => {
                        frames.push(Frame::Single);
                        index += 1;
                    }
                    '"' => {
                        frames.push(Frame::Double);
                        index += 1;
                    }
                    '`' => {
                        expansion.backtick = true;
                        index += 1;
                    }
                    '$' => {
                        if !dollar_excluded(&chars, index) {
                            expansion.dollar = true;
                        }
                        if next_char(&chars, index) == Some('(') {
                            frames.push(Frame::CommandSub(0));
                            index += 2;
                        } else if next_char(&chars, index) == Some('{') {
                            frames.push(Frame::ParamExp(1));
                            index += 2;
                        } else if next_char(&chars, index) == Some('\'') {
                            frames.push(Frame::AnsiC);
                            index += 2;
                        } else {
                            index += 1;
                        }
                    }
                    ',' if !in_param => {
                        if !brace_stack.is_empty() {
                            commas += 1;
                        }
                        index += 1;
                    }
                    '.' if !in_param => {
                        if index > 0 && chars[index - 1].1 == '.' && !brace_stack.is_empty() {
                            dotdots += 1;
                        }
                        index += 1;
                    }
                    '{' => {
                        if in_param {
                            if let Some(Frame::ParamExp(depth)) = frames.last_mut() {
                                *depth += 1;
                            }
                        } else {
                            brace_stack.push((commas, dotdots));
                        }
                        index += 1;
                    }
                    '}' => {
                        if in_param {
                            if matches!(frames.last(), Some(Frame::ParamExp(1))) {
                                frames.pop();
                            } else if let Some(Frame::ParamExp(depth)) = frames.last_mut() {
                                *depth -= 1;
                            }
                        } else if let Some((open_commas, open_dotdots)) = brace_stack.pop()
                            && (commas > open_commas || dotdots > open_dotdots)
                        {
                            expansion.brace = true;
                        }
                        index += 1;
                    }
                    '/' => {
                        slashes.push(position);
                        index += 1;
                    }
                    '(' if matches!(frame, Frame::CommandSub(_)) => {
                        if let Some(Frame::CommandSub(depth)) = frames.last_mut() {
                            *depth += 1;
                        }
                        index += 1;
                    }
                    ')' if matches!(frame, Frame::CommandSub(_)) => {
                        if matches!(frames.last(), Some(Frame::CommandSub(0))) {
                            frames.pop();
                        } else if let Some(Frame::CommandSub(depth)) = frames.last_mut() {
                            *depth -= 1;
                        }
                        index += 1;
                    }
                    _ => index += 1,
                }
            }
        }
    }
    if frames.len() != 1 || frames.last() != Some(&Frame::Normal) {
        expansion.unreadable = true;
    }
    Analysis { expansion, slashes }
}

fn next_char(chars: &[(usize, char)], index: usize) -> Option<char> {
    chars.get(index + 1).map(|(_, ch)| *ch)
}

fn dollar_excluded(chars: &[(usize, char)], index: usize) -> bool {
    if next_char(chars, index) != Some('?') {
        return false;
    }
    match chars.get(index + 2).map(|(_, ch)| *ch) {
        None => true,
        Some(after) if after.is_whitespace() => true,
        Some(';' | '|' | '&' | '(' | ')' | '<' | '>' | '"') => true,
        Some(_) => false,
    }
}

fn has_nested_shell(chars: &[(usize, char)]) -> bool {
    let line: String = chars.iter().map(|(_, ch)| *ch).collect();
    if line.contains("<<<") || line.contains("<(") || line.contains(">(") {
        return true;
    }
    let mut tokens: Vec<(usize, usize)> = Vec::new();
    let mut start: Option<usize> = None;
    for &(byte, ch) in chars {
        if ch.is_whitespace() || matches!(ch, ';' | '|' | '&' | '(' | ')' | '<' | '>') {
            if let Some(start) = start.take() {
                tokens.push((start, byte));
            }
        } else if start.is_none() {
            start = Some(byte);
        }
    }
    if let Some(start) = start {
        tokens.push((start, line.len()));
    }
    tokens.iter().any(|&(start, end)| {
        let Some(token) = line.get(start..end) else {
            return true;
        };
        let basename = token.rsplit('/').next().unwrap_or(token);
        if matches!(
            basename,
            "sh" | "bash"
                | "zsh"
                | "dash"
                | "ksh"
                | "mksh"
                | "ash"
                | "fish"
                | "csh"
                | "tcsh"
                | "eval"
        ) {
            return true;
        }
        (token == "." || token == "source") && has_shell_argument(&line, end)
    })
}

fn has_shell_argument(line: &str, token_end: usize) -> bool {
    let Some(rest) = line.get(token_end..) else {
        return true;
    };
    for (_, ch) in rest.char_indices() {
        if ch == '\n' {
            return false;
        }
        if ch.is_whitespace() {
            continue;
        }
        return !matches!(ch, '|' | '&' | ';' | ')');
    }
    false
}

fn slash_exempt(line: &str, position: usize) -> bool {
    let Some(prefix) = line.get(..position) else {
        return false;
    };
    let token_start = prefix
        .char_indices()
        .rev()
        .find(|(_, ch)| ch.is_whitespace())
        .map(|(index, ch)| index + ch.len_utf8())
        .unwrap_or(0);
    let Some(rest) = line.get(position..) else {
        return false;
    };
    let token_end = rest
        .char_indices()
        .find(|(_, ch)| ch.is_whitespace())
        .map(|(offset, _)| position + offset)
        .unwrap_or(line.len());
    let Some(token) = line.get(token_start..token_end) else {
        return false;
    };
    plain_system_token(token) && super::is_system_prefix_allowed(Path::new(token))
}

fn plain_system_token(token: &str) -> bool {
    if !token.starts_with('/') || token.contains("//") {
        return false;
    }
    token.bytes().all(|byte| {
        byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'+' | b'/' | b'@')
    }) && !token
        .split('/')
        .any(|segment| matches!(segment, "." | ".."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn case_c_input_output_and_unreadable_boundaries() {
        assert!(input_command_refused(None));
        assert!(!output_line_refused("unterminated 'quote /outside"));
        assert!(!input_command_refused(Some("echo $? /outside")));
        for line in [
            "echo $$ /outside",
            "echo $# /outside",
            "echo $! /outside",
            "echo $- /outside",
        ] {
            assert!(input_command_refused(Some(line)), "{line}");
        }
        assert!(input_command_refused(Some("echo $HOME /usr/lib:/outside")));
        assert!(!input_command_refused(Some("echo $HOME /bin/sh")));
        assert!(!input_command_refused(Some("echo $HOME 'a/b'")));
        for line in ["日本語/あ", "é$/{a,b}/x", &"a".repeat(1000)] {
            let _ = input_command_refused(Some(line));
            let _ = output_line_refused(line);
        }
    }
}
