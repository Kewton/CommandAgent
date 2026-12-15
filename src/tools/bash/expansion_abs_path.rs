//! Issue #1374: refuse a command line that combines shell expansion syntax
//! with a slash outside single quotes, except for a narrow system-prefix token
//! and the `$?` status parameter.
//!
//! The line is scanned once while tracking the shell quote state (normal,
//! single, double, ANSI-C, backtick, nested `$(...)` / `${...}` frames) and the
//! quote-removed words. Expansion syntax counts a dollar (except `$?`), a
//! backtick, a brace expansion, a nested shell/alias word, or an unreadable
//! input line. Every slash outside single quotes counts unless the whole
//! space/tab/newline-delimited token is a plain allowlisted system prefix. A
//! slash inside single quotes is a known limit and is not counted.

use std::path::Path;

/// Guidance included only in the case C rejection message. The existing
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

/// Whether an output line triggers the case C annotation. An unreadable line
/// does not itself supply E, but any expansion already seen still counts.
pub(super) fn output_line_refused(line: &str) -> bool {
    let analysis = analyze(line);
    refused(line, &analysis)
}

fn refused(line: &str, analysis: &Analysis) -> bool {
    if !analysis.expansion.has_e() {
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
    fn has_e(self) -> bool {
        self.dollar || self.backtick || self.brace || self.nested_shell
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CommandSubState {
    paren_depth: usize,
}

impl CommandSubState {
    fn new() -> Self {
        Self { paren_depth: 0 }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Frame {
    Normal,
    CommandSub(CommandSubState),
    ParamExp { in_double: bool },
    Single,
    Double,
    AnsiC,
    Backtick,
}

struct Analysis {
    expansion: Expansion,
    slashes: Vec<usize>,
}

fn analyze(line: &str) -> Analysis {
    let mut analyzer = Analyzer::new(line);
    analyzer.scan();
    if analyzer.expansion.unreadable {
        for (position, ch) in analyzer.line.char_indices() {
            if ch == '/' && !analyzer.slashes.contains(&position) {
                analyzer.slashes.push(position);
            }
        }
    }
    Analysis {
        expansion: analyzer.expansion,
        slashes: analyzer.slashes,
    }
}

struct Analyzer<'a> {
    line: &'a str,
    chars: Vec<(usize, char)>,
    index: usize,
    expansion: Expansion,
    slashes: Vec<usize>,
    frames: Vec<Frame>,
    word: String,
    has_word: bool,
    brace_stack: Vec<(usize, usize)>,
    commas: usize,
    dotdots: usize,
}

impl<'a> Analyzer<'a> {
    fn new(line: &'a str) -> Self {
        Self {
            line,
            chars: line.char_indices().collect(),
            index: 0,
            expansion: Expansion::default(),
            slashes: Vec::new(),
            frames: vec![Frame::Normal],
            word: String::new(),
            has_word: false,
            brace_stack: Vec::new(),
            commas: 0,
            dotdots: 0,
        }
    }

    fn scan(&mut self) {
        while self.index < self.chars.len() {
            let frame = self.frames.last().cloned().unwrap_or(Frame::Normal);
            let (position, ch) = self.chars[self.index];
            match frame {
                Frame::Normal => self.scan_normal(position, ch),
                Frame::Single => self.scan_single(ch),
                Frame::Double => self.scan_double(position, ch),
                Frame::AnsiC => self.scan_ansi_c(position, ch),
                Frame::ParamExp { in_double } => self.scan_param_exp(position, ch, in_double),
                Frame::CommandSub(_) => self.scan_command_sub(position, ch),
                Frame::Backtick => self.scan_backtick(position, ch),
            }
        }
        self.flush_word(self.line.len());
        if self.frames.len() != 1 || !matches!(self.frames.last(), Some(Frame::Normal)) {
            self.expansion.unreadable = true;
        }
    }

    fn next_char(&self) -> Option<char> {
        self.chars.get(self.index + 1).map(|(_, ch)| *ch)
    }

    fn next_byte(&self) -> Option<usize> {
        self.chars.get(self.index + 1).map(|(byte, _)| *byte)
    }

    fn push_word_char(&mut self, ch: char) {
        self.word.push(ch);
        self.has_word = true;
    }

    fn clear_word(&mut self) {
        self.word.clear();
        self.has_word = false;
    }

    fn flush_word(&mut self, end: usize) {
        if !self.has_word {
            return;
        }
        let word = std::mem::take(&mut self.word);
        self.has_word = false;
        self.record_word(&word, end);
    }

    fn record_word(&mut self, word: &str, end: usize) {
        if matches!(self.frames.last(), Some(Frame::CommandSub(_))) && word == "case" {
            self.expansion.unreadable = true;
        }
        let basename = word.rsplit('/').next().unwrap_or(word);
        if is_nested_shell_basename(basename) {
            self.expansion.nested_shell = true;
        }
        if (word == "." || word == "source") && has_shell_argument(self.line, end) {
            self.expansion.nested_shell = true;
        }
        if basename == "alias" {
            self.expansion.nested_shell = true;
        }
        if word == "expand_aliases" || word.starts_with("BASH_ALIASES") {
            self.expansion.nested_shell = true;
        }
        if let Some((name, value)) = word.split_once('=')
            && is_assignment_name(name)
            && is_nested_shell_value(first_blank_word(value))
        {
            self.expansion.nested_shell = true;
        }
    }

    fn scan_single(&mut self, ch: char) {
        if ch == '\'' {
            self.frames.pop();
        } else {
            self.push_word_char(ch);
        }
        self.index += 1;
    }

    fn scan_double(&mut self, position: usize, ch: char) {
        match ch {
            '\\' => {
                let Some(next) = self.next_char() else {
                    self.expansion.unreadable = true;
                    self.index = self.chars.len();
                    return;
                };
                if matches!(next, '$' | '`' | '"' | '\\' | '\n') {
                    if next != '\n' {
                        self.push_word_char(next);
                    }
                    self.index += 2;
                } else {
                    self.push_word_char('\\');
                    self.index += 1;
                }
            }
            '"' => {
                self.frames.pop();
                self.index += 1;
            }
            '$' => {
                if !dollar_excluded(&self.chars, self.index) {
                    self.expansion.dollar = true;
                }
                match self.next_char() {
                    Some('(') => {
                        self.clear_word();
                        self.frames.push(Frame::CommandSub(CommandSubState::new()));
                        self.index += 2;
                    }
                    Some('{') => {
                        self.clear_word();
                        self.frames.push(Frame::ParamExp { in_double: true });
                        self.index += 2;
                    }
                    _ => {
                        self.push_word_char('$');
                        self.index += 1;
                    }
                }
            }
            '`' => {
                self.expansion.backtick = true;
                self.clear_word();
                self.frames.push(Frame::Backtick);
                self.index += 1;
            }
            '/' => {
                self.slashes.push(position);
                self.push_word_char('/');
                self.index += 1;
            }
            _ => {
                self.push_word_char(ch);
                self.index += 1;
            }
        }
    }

    fn scan_ansi_c(&mut self, position: usize, ch: char) {
        match ch {
            '\\' => {
                if self.next_char().is_none() {
                    self.expansion.unreadable = true;
                    self.index = self.chars.len();
                    return;
                }
                let (decoded, advance) = decode_ansi_escape(&self.chars, self.index + 1);
                if decoded == '/' {
                    self.slashes.push(position);
                }
                self.push_word_char(decoded);
                self.index += 1 + advance;
            }
            '\'' => {
                self.frames.pop();
                self.index += 1;
            }
            '/' => {
                self.slashes.push(position);
                self.push_word_char('/');
                self.index += 1;
            }
            _ => {
                self.push_word_char(ch);
                self.index += 1;
            }
        }
    }

    fn scan_param_exp(&mut self, position: usize, ch: char, in_double: bool) {
        match ch {
            '}' => {
                self.frames.pop();
                self.clear_word();
                self.index += 1;
            }
            '\\' => {
                let Some(next) = self.next_char() else {
                    self.expansion.unreadable = true;
                    self.index = self.chars.len();
                    return;
                };
                if next == '/' {
                    self.slashes.push(self.next_byte().unwrap_or(position));
                }
                self.index += 2;
            }
            '$' => {
                if !dollar_excluded(&self.chars, self.index) {
                    self.expansion.dollar = true;
                }
                match self.next_char() {
                    Some('(') => {
                        self.frames.push(Frame::CommandSub(CommandSubState::new()));
                        self.index += 2;
                    }
                    Some('{') => {
                        self.frames.push(Frame::ParamExp { in_double });
                        self.index += 2;
                    }
                    Some('\'') if !in_double => {
                        self.frames.push(Frame::AnsiC);
                        self.index += 2;
                    }
                    Some('"') => {
                        self.frames.push(Frame::Double);
                        self.index += 2;
                    }
                    _ => self.index += 1,
                }
            }
            '\'' if in_double => {
                self.index += 1;
            }
            '\'' => {
                self.frames.push(Frame::Single);
                self.index += 1;
            }
            '"' => {
                self.frames.push(Frame::Double);
                self.index += 1;
            }
            '`' => {
                self.expansion.backtick = true;
                self.frames.push(Frame::Backtick);
                self.index += 1;
            }
            '/' => {
                self.slashes.push(position);
                self.index += 1;
            }
            _ => {
                self.index += 1;
            }
        }
    }

    fn scan_command_sub(&mut self, position: usize, ch: char) {
        match ch {
            '\\' => {
                let Some(next) = self.next_char() else {
                    self.expansion.unreadable = true;
                    self.index = self.chars.len();
                    return;
                };
                if next == '\n' {
                    self.index += 2;
                    return;
                }
                if next == '/' {
                    self.slashes.push(self.next_byte().unwrap_or(position));
                }
                self.push_word_char(next);
                self.index += 2;
            }
            '\'' => {
                self.has_word = true;
                self.frames.push(Frame::Single);
                self.index += 1;
            }
            '"' => {
                self.has_word = true;
                self.frames.push(Frame::Double);
                self.index += 1;
            }
            '`' => {
                self.expansion.backtick = true;
                self.clear_word();
                self.frames.push(Frame::Backtick);
                self.index += 1;
            }
            '$' => {
                if !dollar_excluded(&self.chars, self.index) {
                    self.expansion.dollar = true;
                }
                match self.next_char() {
                    Some('(') => {
                        self.flush_word(position);
                        self.frames.push(Frame::CommandSub(CommandSubState::new()));
                        self.index += 2;
                    }
                    Some('{') => {
                        self.flush_word(position);
                        self.frames.push(Frame::ParamExp { in_double: false });
                        self.index += 2;
                    }
                    Some('\'') => {
                        self.has_word = true;
                        self.frames.push(Frame::AnsiC);
                        self.index += 2;
                    }
                    _ => {
                        self.push_word_char('$');
                        self.index += 1;
                    }
                }
            }
            ' ' | '\t' => {
                self.flush_word(position);
                self.index += 1;
            }
            '\n' | ';' | '|' | '&' => {
                self.flush_word(position);
                self.index += 1;
            }
            '(' => {
                self.flush_word(position);
                if let Some(Frame::CommandSub(state)) = self.frames.last_mut() {
                    state.paren_depth += 1;
                }
                self.index += 1;
            }
            ')' => {
                self.flush_word(position);
                self.close_command_sub_paren();
            }
            '<' | '>' => {
                self.mark_redirection_expansion(ch);
                self.flush_word(position);
                self.index += 1;
            }
            '{' => {
                self.brace_stack.push((self.commas, self.dotdots));
                self.push_word_char('{');
                self.index += 1;
            }
            '}' => {
                if let Some((open_commas, open_dotdots)) = self.brace_stack.pop()
                    && (self.commas > open_commas || self.dotdots > open_dotdots)
                {
                    self.expansion.brace = true;
                }
                self.push_word_char('}');
                self.index += 1;
            }
            ',' => {
                if !self.brace_stack.is_empty() {
                    self.commas += 1;
                }
                self.push_word_char(',');
                self.index += 1;
            }
            '.' => {
                if self.index > 0
                    && self.chars[self.index - 1].1 == '.'
                    && !self.brace_stack.is_empty()
                {
                    self.dotdots += 1;
                }
                self.push_word_char('.');
                self.index += 1;
            }
            '/' => {
                self.slashes.push(position);
                self.push_word_char('/');
                self.index += 1;
            }
            _ => {
                self.push_word_char(ch);
                self.index += 1;
            }
        }
    }

    fn close_command_sub_paren(&mut self) {
        if let Some(Frame::CommandSub(state)) = self.frames.last_mut()
            && state.paren_depth > 0
        {
            state.paren_depth -= 1;
            self.index += 1;
            return;
        }
        if matches!(self.frames.last(), Some(Frame::CommandSub(_))) {
            self.frames.pop();
        }
        self.clear_word();
        self.index += 1;
    }

    fn scan_backtick(&mut self, position: usize, ch: char) {
        match ch {
            '\\' => {
                let Some(next) = self.next_char() else {
                    self.expansion.unreadable = true;
                    self.index = self.chars.len();
                    return;
                };
                if next == '/' {
                    self.slashes.push(self.next_byte().unwrap_or(position));
                }
                if next != '\n' {
                    self.push_word_char(next);
                }
                self.index += 2;
            }
            '`' => {
                self.frames.pop();
                self.clear_word();
                self.index += 1;
            }
            '\'' | '"' => {
                self.expansion.unreadable = true;
                self.push_word_char(ch);
                self.index += 1;
            }
            '$' => {
                if !dollar_excluded(&self.chars, self.index) {
                    self.expansion.dollar = true;
                }
                match self.next_char() {
                    Some('(') => {
                        self.frames.push(Frame::CommandSub(CommandSubState::new()));
                        self.index += 2;
                    }
                    Some('{') => {
                        self.frames.push(Frame::ParamExp { in_double: false });
                        self.index += 2;
                    }
                    _ => self.index += 1,
                }
            }
            '/' => {
                self.slashes.push(position);
                self.push_word_char('/');
                self.index += 1;
            }
            ' ' | '\t' => {
                self.flush_word(position);
                self.index += 1;
            }
            '\n' | ';' | '|' | '&' | '(' | ')' => {
                self.flush_word(position);
                self.index += 1;
            }
            '<' | '>' => {
                self.mark_redirection_expansion(ch);
                self.flush_word(position);
                self.index += 1;
            }
            _ => {
                self.push_word_char(ch);
                self.index += 1;
            }
        }
    }

    fn scan_normal(&mut self, position: usize, ch: char) {
        match ch {
            '\\' => {
                let Some(next) = self.next_char() else {
                    self.expansion.unreadable = true;
                    self.index = self.chars.len();
                    return;
                };
                if next != '\n' {
                    if next == '/' {
                        self.slashes.push(self.next_byte().unwrap_or(position));
                    }
                    self.push_word_char(next);
                }
                self.index += 2;
            }
            '\'' => {
                self.has_word = true;
                self.frames.push(Frame::Single);
                self.index += 1;
            }
            '"' => {
                self.has_word = true;
                self.frames.push(Frame::Double);
                self.index += 1;
            }
            '`' => {
                self.expansion.backtick = true;
                self.flush_word(position);
                self.clear_word();
                self.frames.push(Frame::Backtick);
                self.index += 1;
            }
            '$' => {
                if !dollar_excluded(&self.chars, self.index) {
                    self.expansion.dollar = true;
                }
                self.flush_word(position);
                match self.next_char() {
                    Some('(') => {
                        self.frames.push(Frame::CommandSub(CommandSubState::new()));
                        self.index += 2;
                    }
                    Some('{') => {
                        self.frames.push(Frame::ParamExp { in_double: false });
                        self.index += 2;
                    }
                    Some('\'') => {
                        self.has_word = true;
                        self.frames.push(Frame::AnsiC);
                        self.index += 2;
                    }
                    _ => {
                        self.push_word_char('$');
                        self.index += 1;
                    }
                }
            }
            ' ' | '\t' => {
                self.flush_word(position);
                self.index += 1;
            }
            '\n' | ';' | '|' | '&' | '(' | ')' => {
                self.flush_word(position);
                self.index += 1;
            }
            '<' | '>' => {
                self.mark_redirection_expansion(ch);
                self.flush_word(position);
                self.index += 1;
            }
            '{' => {
                self.brace_stack.push((self.commas, self.dotdots));
                self.push_word_char('{');
                self.index += 1;
            }
            '}' => {
                if let Some((open_commas, open_dotdots)) = self.brace_stack.pop()
                    && (self.commas > open_commas || self.dotdots > open_dotdots)
                {
                    self.expansion.brace = true;
                }
                self.push_word_char('}');
                self.index += 1;
            }
            ',' => {
                if !self.brace_stack.is_empty() {
                    self.commas += 1;
                }
                self.push_word_char(',');
                self.index += 1;
            }
            '.' => {
                if self.index > 0
                    && self.chars[self.index - 1].1 == '.'
                    && !self.brace_stack.is_empty()
                {
                    self.dotdots += 1;
                }
                self.push_word_char('.');
                self.index += 1;
            }
            '/' => {
                self.slashes.push(position);
                self.push_word_char('/');
                self.index += 1;
            }
            _ => {
                self.push_word_char(ch);
                self.index += 1;
            }
        }
    }

    fn mark_redirection_expansion(&mut self, ch: char) {
        if ch == '<' {
            let next = self.next_char();
            let after_next = self.chars.get(self.index + 2).map(|(_, next)| *next);
            if next == Some('(') || (next == Some('<') && after_next == Some('<')) {
                self.expansion.nested_shell = true;
            }
        } else if ch == '>' && self.next_char() == Some('(') {
            self.expansion.nested_shell = true;
        }
    }
}

fn is_bash_break(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\n')
}

fn is_nested_shell_basename(name: &str) -> bool {
    matches!(
        name,
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "mksh" | "ash" | "fish" | "csh" | "tcsh" | "eval"
    )
}

fn is_nested_shell_value(value: &str) -> bool {
    if value == "." || value == "source" || value == "alias" {
        return true;
    }
    let basename = value.rsplit('/').next().unwrap_or(value);
    is_nested_shell_basename(basename)
}

fn first_blank_word(value: &str) -> &str {
    let trimmed = value.trim_start_matches([' ', '\t']);
    trimmed.split([' ', '\t']).next().unwrap_or(trimmed)
}

fn is_assignment_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn has_shell_argument(line: &str, token_end: usize) -> bool {
    let Some(rest) = line.get(token_end..) else {
        return true;
    };
    let mut chars = rest.char_indices().peekable();
    while let Some(&(offset, ch)) = chars.peek() {
        if ch == '\n' {
            return false;
        }
        if ch == ' ' || ch == '\t' {
            chars.next();
            continue;
        }
        if ch == '&' {
            let next = rest[offset + ch.len_utf8()..].chars().next();
            return next == Some('>');
        }
        return !matches!(ch, '|' | ';' | ')');
    }
    false
}

fn decode_ansi_escape(chars: &[(usize, char)], start: usize) -> (char, usize) {
    let Some(&(_, ch)) = chars.get(start) else {
        return ('\\', 1);
    };
    match ch {
        'x' => {
            let mut value = 0u32;
            let mut consumed = 0usize;
            for &(_, next) in chars.iter().skip(start + 1).take(2) {
                let Some(digit) = next.to_digit(16) else {
                    break;
                };
                value = value * 16 + digit;
                consumed += 1;
            }
            if consumed > 0 {
                return (char::from_u32(value).unwrap_or('\u{fffd}'), 1 + consumed);
            }
            ('x', 1)
        }
        '0'..='7' => {
            let mut value = 0u32;
            let mut consumed = 0usize;
            for &(_, next) in chars.iter().skip(start).take(3) {
                let Some(digit) = next.to_digit(8) else {
                    break;
                };
                value = value * 8 + digit;
                consumed += 1;
            }
            (char::from_u32(value).unwrap_or('\u{fffd}'), consumed.max(1))
        }
        'n' => ('\n', 1),
        't' => ('\t', 1),
        'r' => ('\r', 1),
        _ => (ch, 1),
    }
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
        Some(after) if is_bash_break(after) || after == '"' => true,
        Some(';' | '|' | '&' | '(' | ')' | '<' | '>') => true,
        Some(_) => false,
    }
}

fn slash_exempt(line: &str, position: usize) -> bool {
    let Some(prefix) = line.get(..position) else {
        return false;
    };
    let token_start = prefix
        .char_indices()
        .rev()
        .find(|(_, ch)| is_bash_break(*ch))
        .map(|(index, ch)| index + ch.len_utf8())
        .unwrap_or(0);
    let Some(rest) = line.get(position..) else {
        return false;
    };
    let token_end = rest
        .char_indices()
        .find(|(_, ch)| is_bash_break(*ch))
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
    fn fix2_quote_removed_words_alias_whitespace_and_frames() {
        for line in [
            "'sh' -c \"echo /usr/lib;/outside/bin\"",
            "\"bash\" -c \"echo /usr/lib&&/outside/bin\"",
            "\\sh -c \"PATH=/usr/bin:/outside/bin evil\"",
            "/bin/'sh' -c \"echo /usr/lib;/outside/bin\"",
            "'eval' \"echo /usr/lib;/outside/bin\"",
            "'source' /tmp/x /usr/lib:/outside/secret",
            "so''urce /tmp/x /usr/lib:/outside/secret",
            "shopt -s expand_aliases\nalias x=.\nx /tmp/x /usr/lib:/outside/secret",
            "alias x=sh\nx -c \"echo /usr/lib;/outside/bin\"",
            ". \u{3000}; echo /usr/lib:/outside/secret",
            "source \u{00a0}; echo /usr/lib:/outside/secret",
            "A= 'sh' -c \"echo /usr/lib;/outside/bin\"",
            "A=\"\" 'eval' \"echo /usr/lib;/outside/bin\"",
            "A+=1 \"bash\" -c \"echo /usr/lib&&/outside/bin\"",
            "A=$? 'sh' -c \"echo /usr/lib;/outside/bin\"",
            "env -u X 'sh' -c \"echo /usr/lib;/outside/bin\"",
            "nice -n 1 'sh' -c \"echo /usr/lib;/outside/bin\"",
            "exec -a x 'sh' -c \"echo /usr/lib;/outside/bin\"",
            "timeout 10 'sh' -c \"echo /usr/lib;/outside/bin\"",
            "function f { 'sh' -c \"echo /usr/lib;/outside/bin\"; }; f",
            "coproc p { 'sh' -c \"echo /usr/lib;/outside/bin\"; }",
            r#"find src -exec 'sh' -c "echo /usr/lib;/outside/bin" \;"#,
            "shopt -sq expand_aliases\nA= 'alias' x='sh -c'\nx \"echo /usr/lib;/outside/bin\"",
            "shopt -sq expand_aliases\nfunction f { 'alias' x='. '; }; f\nx /tmp/x /usr/lib:/outside/secret",
            "shopt -sq expand_aliases\ndeclare 'BASH_ALIASES[x]=sh -c'\nx \"echo /usr/lib;/outside/bin\"",
            "shopt -s expand_aliases\nX=1 /usr/lib:/outside/secret",
            "declare 'BASH_ALIASES[x]=sh -c'\nX=1 /usr/lib:/outside/secret",
            ". &>/dev/null /tmp/x /usr/lib:/outside/secret",
            "source &>/dev/null /tmp/x /usr/lib:/outside/secret",
            ".&>/dev/null /tmp/x /usr/lib:/outside/secret",
            ". &>>/dev/null /tmp/x /usr/lib:/outside/secret",
            "cat src/f && . &>/dev/null /tmp/x",
        ] {
            assert!(input_command_refused(Some(line)), "{line}");
        }
        assert!(!input_command_refused(Some("echo 'sh' f")));
        assert!(input_command_refused(Some("echo 'sh' f /outside")));
        for line in [
            "echo ${X#a{b} /usr/lib:/outside/secret",
            "echo \"${X:-'}\" /usr/lib:/outside/secret",
            "echo \"${X:-'}\" /usr/lib:/outside/secret \"${Y:-'}\"",
            r#"echo ${X:-$'\''} /usr/lib:/outside/secret"#,
            r#"echo "$(printf "'")" /usr/lib:/outside/secret"#,
            r#"echo "${X:-"'"}" /usr/lib:/outside/secret"#,
            "echo $# /usr/lib:/outside/secret",
            "echo $- /usr/lib:/outside/secret",
        ] {
            let analysis = analyze(line);
            assert!(!analysis.expansion.unreadable, "line should scan: {line}");
            assert!(output_line_refused(line), "line should reject: {line}");
        }
        for line in [
            r#"echo "$(case x in x) echo "'" ;; esac)" /usr/lib:/outside/secret"#,
            r#"echo "$(case x in x) echo ok ;; esac)" /usr/lib:/outside/secret"#,
            r#"echo "$(case x in x) echo esac ;; y) echo "'" ;; esac)" /usr/lib:/outside/secret"#,
            r#"echo "$(case x in 'esac') echo "'" ;; esac)" /usr/lib:/outside/secret"#,
            r#"echo "$(function f { case x in x) echo "'" ;; esac; }; f)" /usr/lib:/outside/secret"#,
        ] {
            let analysis = analyze(line);
            assert!(
                analysis.expansion.unreadable,
                "line should be unreadable: {line}"
            );
            assert!(output_line_refused(line), "line should reject: {line}");
        }
        let unclosed = analyze("echo `unclosed");
        assert!(unclosed.expansion.unreadable);
        let backtick_quotes = r#"echo `echo \\'` /usr/lib:/outside/secret `echo \\'`"#;
        assert!(input_command_refused(Some(backtick_quotes)));
        assert!(output_line_refused(backtick_quotes));
        assert!(output_line_refused(
            "found $HOME /usr/lib:/outside/secret can't"
        ));
    }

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
