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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrapState {
    None,
    ExpectAction { allow_options: bool },
    AfterAction,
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
    deferred_word: String,
    has_deferred: bool,
    defer_boundary: bool,
    recorded_words: Vec<String>,
    trap_state: TrapState,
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
            deferred_word: String::new(),
            has_deferred: false,
            defer_boundary: false,
            recorded_words: Vec::new(),
            trap_state: TrapState::None,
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
                Frame::Single => self.scan_single(position, ch),
                Frame::Double => self.scan_double(position, ch),
                Frame::AnsiC => self.scan_ansi_c(position, ch),
                Frame::ParamExp { in_double } => self.scan_param_exp(position, ch, in_double),
                Frame::CommandSub(_) => self.scan_command_sub(position, ch),
                Frame::Backtick => self.scan_backtick(position, ch),
            }
        }
        self.flush_word(self.line.len());
        self.apply_sequence_rules();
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

    fn push_frame(&mut self, position: usize, frame: Frame) {
        let quote_frame = is_quote_frame(&frame);
        if quote_frame {
            self.has_word = true;
        }
        self.defer_boundary = quote_frame;
        self.flush_word(position);
        self.clear_word();
        self.defer_boundary = false;
        if !quote_frame {
            self.trap_state = TrapState::None;
        }
        self.frames.push(frame);
    }

    fn pop_frame(&mut self, position: usize) {
        let quote_frame = self.frames.last().is_some_and(is_quote_frame);
        self.defer_boundary = quote_frame;
        self.flush_word(position);
        self.clear_word();
        self.defer_boundary = false;
        if !quote_frame {
            self.trap_state = TrapState::None;
        }
        self.frames.pop();
    }

    fn flush_word(&mut self, end: usize) {
        if self.defer_boundary {
            if self.has_word || self.has_deferred {
                if self.has_word {
                    let part = std::mem::take(&mut self.word);
                    self.deferred_word.push_str(&part);
                    self.has_word = false;
                }
                self.has_deferred = true;
            }
            return;
        }
        if !self.has_word && !self.has_deferred {
            return;
        }
        let mut word = std::mem::take(&mut self.deferred_word);
        self.has_deferred = false;
        if self.has_word {
            word.push_str(&self.word);
            self.word.clear();
            self.has_word = false;
        }
        self.record_word(&word, end);
    }

    fn record_word(&mut self, word: &str, end: usize) {
        if matches!(self.frames.last(), Some(Frame::CommandSub(_))) && word == "case" {
            self.expansion.unreadable = true;
        }
        self.recorded_words.push(word.to_string());
        self.record_trap_word(word);
        let basename = word.rsplit('/').next().unwrap_or(word);
        if is_nested_shell_basename(basename) {
            self.expansion.nested_shell = true;
        }
        if (word == "." || word == "source") && has_shell_argument(self.line, end) {
            self.expansion.nested_shell = true;
        }
        if word_matches_any_identifier(word, &UNCONDITIONAL_BUILTINS) {
            self.expansion.nested_shell = true;
        }
        if word_contains_long_name(word) {
            self.expansion.nested_shell = true;
        }
        if word_matches_any_identifier(word, &SHORT_NAMES) {
            self.expansion.nested_shell = true;
        }
        if let Some((name, value)) = word.split_once('=')
            && is_assignment_name(name)
            && is_nested_shell_value(first_blank_word(value))
        {
            self.expansion.nested_shell = true;
        }
    }

    fn record_trap_word(&mut self, word: &str) {
        match self.trap_state {
            TrapState::None => {
                if word == "trap" {
                    self.trap_state = TrapState::ExpectAction {
                        allow_options: true,
                    };
                } else if word_matches_identifier(word, "trap") {
                    self.expansion.nested_shell = true;
                }
            }
            TrapState::ExpectAction { allow_options } => {
                if allow_options && word == "--" {
                    self.trap_state = TrapState::ExpectAction {
                        allow_options: false,
                    };
                    return;
                }
                if allow_options && is_trap_option(word) {
                    self.trap_state = TrapState::AfterAction;
                    return;
                }
                if word.is_empty() || word == "-" {
                    self.trap_state = TrapState::AfterAction;
                    return;
                }
                self.expansion.nested_shell = true;
                self.trap_state = TrapState::AfterAction;
            }
            TrapState::AfterAction => {
                if word != "trap" && word_matches_identifier(word, "trap") {
                    self.expansion.nested_shell = true;
                }
            }
        }
    }

    fn reset_trap_state(&mut self) {
        self.trap_state = TrapState::None;
    }

    fn apply_sequence_rules(&mut self) {
        let words = &self.recorded_words;
        let has_builtin = |name: &str| words.iter().any(|word| word_matches_identifier(word, name));
        let has_option = |opt: char| words.iter().any(|word| short_option_contains(word, opt));
        let has_posix = words
            .iter()
            .any(|word| word_matches_identifier(word, "posix"));
        let conditional = (has_builtin("printf") && has_option('v'))
            || (has_builtin("export") && has_option('f'))
            || (has_builtin("set") && (has_option('o') || has_posix))
            || (has_posix && has_option('o') && (has_builtin("set") || has_builtin("shopt")));
        if conditional {
            self.expansion.nested_shell = true;
        }
    }

    fn scan_single(&mut self, position: usize, ch: char) {
        if ch == '\'' {
            self.pop_frame(position);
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
                self.pop_frame(position);
                self.index += 1;
            }
            '$' => {
                if !dollar_excluded(&self.chars, self.index) {
                    self.expansion.dollar = true;
                }
                match self.next_char() {
                    Some('(') => {
                        self.push_frame(position, Frame::CommandSub(CommandSubState::new()));
                        self.index += 2;
                    }
                    Some('{') => {
                        self.push_frame(position, Frame::ParamExp { in_double: true });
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
                self.push_frame(position, Frame::Backtick);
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
                self.pop_frame(position);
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
                self.pop_frame(position);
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
                        self.push_frame(position, Frame::CommandSub(CommandSubState::new()));
                        self.index += 2;
                    }
                    Some('{') => {
                        self.push_frame(position, Frame::ParamExp { in_double });
                        self.index += 2;
                    }
                    Some('\'') if !in_double => {
                        self.push_frame(position, Frame::AnsiC);
                        self.index += 2;
                    }
                    Some('"') => {
                        self.push_frame(position, Frame::Double);
                        self.index += 2;
                    }
                    _ => self.index += 1,
                }
            }
            '\'' if in_double => {
                self.index += 1;
            }
            '\'' => {
                self.push_frame(position, Frame::Single);
                self.index += 1;
            }
            '"' => {
                self.push_frame(position, Frame::Double);
                self.index += 1;
            }
            '`' => {
                self.expansion.backtick = true;
                self.push_frame(position, Frame::Backtick);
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
                self.push_frame(position, Frame::Single);
                self.index += 1;
            }
            '"' => {
                self.push_frame(position, Frame::Double);
                self.index += 1;
            }
            '`' => {
                self.expansion.backtick = true;
                self.push_frame(position, Frame::Backtick);
                self.index += 1;
            }
            '$' => {
                if !dollar_excluded(&self.chars, self.index) {
                    self.expansion.dollar = true;
                }
                match self.next_char() {
                    Some('(') => {
                        self.push_frame(position, Frame::CommandSub(CommandSubState::new()));
                        self.index += 2;
                    }
                    Some('{') => {
                        self.push_frame(position, Frame::ParamExp { in_double: false });
                        self.index += 2;
                    }
                    Some('\'') => {
                        self.push_frame(position, Frame::AnsiC);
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
                self.reset_trap_state();
                self.index += 1;
            }
            '(' => {
                self.flush_word(position);
                self.reset_trap_state();
                if let Some(Frame::CommandSub(state)) = self.frames.last_mut() {
                    state.paren_depth += 1;
                }
                self.index += 1;
            }
            ')' => {
                self.flush_word(position);
                self.reset_trap_state();
                self.close_command_sub_paren(position);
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

    fn close_command_sub_paren(&mut self, position: usize) {
        if let Some(Frame::CommandSub(state)) = self.frames.last_mut()
            && state.paren_depth > 0
        {
            state.paren_depth -= 1;
            self.index += 1;
            return;
        }
        if matches!(self.frames.last(), Some(Frame::CommandSub(_))) {
            self.pop_frame(position);
        }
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
                self.pop_frame(position);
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
                        self.push_frame(position, Frame::CommandSub(CommandSubState::new()));
                        self.index += 2;
                    }
                    Some('{') => {
                        self.push_frame(position, Frame::ParamExp { in_double: false });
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
                self.reset_trap_state();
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
                self.push_frame(position, Frame::Single);
                self.index += 1;
            }
            '"' => {
                self.push_frame(position, Frame::Double);
                self.index += 1;
            }
            '`' => {
                self.expansion.backtick = true;
                self.push_frame(position, Frame::Backtick);
                self.index += 1;
            }
            '$' => {
                if !dollar_excluded(&self.chars, self.index) {
                    self.expansion.dollar = true;
                }
                match self.next_char() {
                    Some('(') => {
                        self.push_frame(position, Frame::CommandSub(CommandSubState::new()));
                        self.index += 2;
                    }
                    Some('{') => {
                        self.push_frame(position, Frame::ParamExp { in_double: false });
                        self.index += 2;
                    }
                    Some('\'') => {
                        self.push_frame(position, Frame::AnsiC);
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
                self.reset_trap_state();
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

const LONG_NAMES: [&str; 5] = [
    "BASH_ALIASES",
    "BASH_CMDS",
    "BASH_ENV",
    "PROMPT_COMMAND",
    "expand_aliases",
];

const SHORT_NAMES: [&str; 1] = ["ENV"];

const UNCONDITIONAL_BUILTINS: [&str; 11] = [
    "eval",
    "enable",
    "alias",
    "unalias",
    "shopt",
    "mapfile",
    "readarray",
    "declare",
    "typeset",
    "local",
    "readonly",
];

fn is_quote_frame(frame: &Frame) -> bool {
    matches!(frame, Frame::Single | Frame::Double | Frame::AnsiC)
}

fn add_identifier_candidate<'a>(out: &mut Vec<&'a str>, value: &'a str) {
    if value.is_empty() {
        return;
    }
    out.push(value);
    for part in value.split(['[', ']', ',', ':', ';', '/']) {
        if !part.is_empty() && part != value {
            out.push(part);
        }
    }
}

fn identifier_candidates(word: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for side in word.split('=') {
        add_identifier_candidate(&mut out, side);
        let first = first_blank_word(side);
        if first != side {
            add_identifier_candidate(&mut out, first);
        }
    }
    add_identifier_candidate(&mut out, word);
    out
}

fn word_matches_identifier(word: &str, target: &str) -> bool {
    identifier_candidates(word).contains(&target)
}

fn word_matches_any_identifier(word: &str, targets: &[&str]) -> bool {
    let candidates = identifier_candidates(word);
    candidates
        .iter()
        .any(|candidate| targets.contains(candidate))
}

fn word_contains_long_name(word: &str) -> bool {
    LONG_NAMES.iter().any(|name| word.contains(name))
}

fn short_option_contains(word: &str, option: char) -> bool {
    let mut chars = word.chars();
    let Some(sign) = chars.next() else {
        return false;
    };
    if sign != '-' && sign != '+' {
        return false;
    }
    let rest = &word[sign.len_utf8()..];
    !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_alphabetic()) && rest.contains(option)
}

fn is_trap_option(word: &str) -> bool {
    let Some(rest) = word.strip_prefix('-') else {
        return false;
    };
    !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_alphabetic())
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
    fn fix4_frame_boundary_init_and_typed_word_rules() {
        for line in [
            r#"echo "${X:-"a"$(case x in x) echo } "'" ;; esac)}" /usr/lib:/outside/secret \'"#,
            r#"echo "${X:-"a"$(case x in x) echo } "'" ;; esac)}" /usr/lib:/outside/secret "${Y:-"a"$(case x in x) echo } "'" ;; esac)}""#,
            r#"echo ${X:-'a'$(case x in x) echo } "'" ;; esac)} /usr/lib:/outside/secret"#,
            r#"echo "${X:-'a'$(case x in x) echo } "'" ;; esac)}" /usr/lib:/outside/secret"#,
            r#"echo ${X:-$'a'$(case x in x) echo } "'" ;; esac)} /usr/lib:/outside/secret"#,
            r#"echo "${X:-$'a'$(case x in x) echo } "'" ;; esac)}" /usr/lib:/outside/secret"#,
            r#"echo `echo "${X:-"a"$(case x in x) echo } "'" ;; esac)}"` /usr/lib:/outside/secret"#,
            r#"echo `echo "${X:-'a'$(case x in x) echo } "'" ;; esac)}"` /usr/lib:/outside/secret"#,
            r#"echo `echo "${X:-$'a'$(case x in x) echo } "'" ;; esac)}"` /usr/lib:/outside/secret"#,
            r#"echo `echo "$(case x in x) echo } "'" ;; esac)"` /usr/lib:/outside/secret"#,
            r#"echo `echo "${X:-"a"}"` /usr/lib:/outside/secret"#,
        ] {
            assert!(input_command_refused(Some(line)), "{line}");
            assert!(output_line_refused(line), "{line}");
        }
        for line in [
            "set -o posix\ndeclare -n r=BASH_ALIASES\nprintf -v 'r[x]' 'sh -c'\nx \"echo /usr/lib;/outside/bin\"",
            "set -o posix\ndeclare -n r=BASH_ALIASES\nprintf -v 'r[x]' '. /tmp/x'\nx \"echo /usr/lib;/outside/bin\"",
            "trap \"echo /usr/lib;/outside/bin\" EXIT",
            "export -f f /usr/lib:/outside/secret",
            "mapfile -t a /usr/lib:/outside/secret",
            "enable x /usr/lib:/outside/secret",
            "unalias x /usr/lib:/outside/secret",
            "readonly x=/usr/lib:/outside/secret",
            "local x=/usr/lib:/outside/secret",
            "echo BASH_CMDS /usr/lib:/outside/secret",
            "BASH_ENV=/tmp/x /usr/lib:/outside/secret",
            "ENV=/tmp/x /usr/lib:/outside/secret",
            "PROMPT_COMMAND=echo /usr/lib:/outside/secret",
            "echo r=BASH_ALIASES /usr/lib:/outside/secret",
            "echo PATH=/tmp:BASH_ENV /usr/lib:/outside/secret",
            "printf -v 'r[x]' 'sh -c' /usr/lib:/outside/secret",
            "printf -v x=y /usr/lib:/outside/secret",
            "export -f f /usr/lib:/outside/secret",
            "set -o posix\nx /usr/lib:/outside/secret",
            "set +o posix /usr/lib:/outside/secret",
            "set -o pipefail /usr/lib:/outside/secret",
            "set +o nounset /usr/lib:/outside/secret",
            "set -- posix /usr/lib:/outside/secret",
            "shopt -o posix /usr/lib:/outside/secret",
            "echo x=ENV /usr/lib:/outside/secret",
            "echo PATH=/tmp:ENV /usr/lib:/outside/secret",
            "echo r=BASH_CMDS /usr/lib:/outside/secret",
            "echo r=PROMPT_COMMAND /usr/lib:/outside/secret",
            "trap \". /tmp/x\" EXIT /usr/lib:/outside/secret",
            "eval /usr/lib:/outside/secret",
            "shopt -s extglob /usr/lib:/outside/secret",
            "readarray a /usr/lib:/outside/secret",
            "declare x=/usr/lib:/outside/secret",
            "typeset x=/usr/lib:/outside/secret",
            "alias x=sh /usr/lib:/outside/secret",
        ] {
            assert!(input_command_refused(Some(line)), "{line}");
        }
        for line in [
            "cat src/read_guard.rs",
            "cat src/trap.rs",
            "cat commands/x.md",
            "cat src/readarray.txt",
            "printf '%s' x /usr/lib:/outside/secret",
            "set -e x /usr/lib:/outside/secret",
            "export FOO=bar /usr/lib:/outside/secret",
            "export FOO=/usr/lib:/outside/secret",
            "echo posix /usr/lib:/outside/secret",
            "read x /usr/lib:/outside/secret",
            "read -r line src/f",
            "command -v x /usr/lib:/outside/secret",
            "builtin echo /usr/lib:/outside/secret",
            "exec /usr/lib:/outside/secret",
            "exec echo src/f",
            "coproc x /usr/lib:/outside/secret",
            "echo x/read /usr/lib:/outside/secret",
        ] {
            assert!(!input_command_refused(Some(line)), "{line}");
        }
    }

    #[test]
    fn fix5_non_evaluating_words_and_empty_trap_actions() {
        for line in [
            "trap \"echo /usr/lib;/outside/bin\" EXIT",
            "trap ''cat EXIT; echo /usr/lib:/outside/secret",
            "trap \"\"TERM EXIT /usr/lib:/outside/secret",
            "trap -- \"echo /usr/lib;/outside/bin\" EXIT",
            "tr''ap \"echo /usr/lib;/outside/bin\" EXIT",
            "x=trap; echo /usr/lib:/outside/secret",
            "trap '' TERM; trap \". /tmp/x\" EXIT /usr/lib:/outside/secret",
            "trap '' TERM && trap \". /tmp/x\" EXIT /usr/lib:/outside/secret",
            "trap '' TERM || trap \". /tmp/x\" EXIT /usr/lib:/outside/secret",
            "trap '' TERM | trap \". /tmp/x\" EXIT /usr/lib:/outside/secret",
            "trap '' TERM\ntrap \". /tmp/x\" EXIT /usr/lib:/outside/secret",
            "trap '' TERM; echo /usr/lib:/outside/secret; trap \". /tmp/x\" EXIT",
            "f() { local -a a='([0]=x)'; }; f /usr/lib:/outside/secret",
            "readonly -a a='([0]=x)'; echo /usr/lib:/outside/secret",
            "mapfile -t a /usr/lib:/outside/secret",
            "readarray a /usr/lib:/outside/secret",
            "export -f f /usr/lib:/outside/secret",
        ] {
            assert!(input_command_refused(Some(line)), "{line}");
        }
        for line in [
            "read x /usr/lib:/outside/secret",
            "read -r line src/f",
            "command -v x /usr/lib:/outside/secret",
            "command -v x src/f",
            "builtin echo /usr/lib:/outside/secret",
            "builtin cd ./src",
            "exec /usr/lib:/outside/secret",
            "exec echo src/f",
            "coproc x /usr/lib:/outside/secret",
            "coproc echo src/f",
            "export FOO=/usr/lib:/outside/secret",
            "export FOO=bar /usr/lib:/outside/secret",
            "trap '' TERM; echo /usr/lib:/outside/secret",
            "trap \"\" TERM; echo /usr/lib:/outside/secret",
            "trap - TERM; echo /usr/lib:/outside/secret",
            "trap -- - TERM; echo /usr/lib:/outside/secret",
            "trap -- '' TERM; echo /usr/lib:/outside/secret",
            "trap -p; echo /usr/lib:/outside/secret",
            "trap -l; echo /usr/lib:/outside/secret",
            "trap -p TERM; echo /usr/lib:/outside/secret",
            "trap -lp; echo /usr/lib:/outside/secret",
            "trap; echo /usr/lib:/outside/secret",
            "trap '' TERM; trap '' INT; echo /usr/lib:/outside/secret",
            "tr''ap '' TERM; echo /usr/lib:/outside/secret",
        ] {
            assert!(!input_command_refused(Some(line)), "{line}");
        }
        assert!(!analyze("trap '' TERM").expansion.nested_shell);
        assert!(!analyze("echo \"$(trap '' TERM)\"").expansion.nested_shell);
        assert!(
            analyze("echo \"$(trap 'echo x' TERM)\"")
                .expansion
                .nested_shell
        );
        assert!(!analyze("echo `trap - TERM`").expansion.nested_shell);
        assert!(analyze("echo `trap echo TERM`").expansion.nested_shell);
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
