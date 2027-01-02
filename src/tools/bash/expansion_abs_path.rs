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

use std::ops::Range;
use std::path::Path;

/// Guidance included only in the case C rejection message. The existing
/// `bash_path_confinement_error` prefix and `UNVERIFIABLE_REASON` wording stay
/// unchanged.
pub(super) const CASE_C_GUIDANCE: &str = "use a workspace-relative path such as `./scripts/x.sh`, write each brace word separately, or place `/` inside single quotes";

/// Whether the input command is refused by the case C rule. `elided` is the
/// output of `strip_comments_and_heredocs`; `None` fails closed.
#[cfg(test)]
pub(super) fn input_command_refused(elided: Option<&str>) -> bool {
    input_command_judgement(elided, false).refused
}

/// The case C answer for one command.
#[derive(Debug, Default)]
pub(super) struct Judgement {
    pub(super) refused: bool,
    /// The strict reading refuses the command and the reading of Issue #1675
    /// does not.
    pub(super) taken_back: bool,
}

/// [`input_command_refused`] with what the caller still has to prove.
/// `python_body` says that the command is one `python3` heredoc.
pub(super) fn input_command_judgement(elided: Option<&str>, python_body: bool) -> Judgement {
    let refusal = Judgement {
        refused: true,
        taken_back: false,
    };
    let Some(text) = elided else {
        return refusal;
    };
    // The strict reading answers first, so the other one only ever takes a
    // refusal back.
    if !judge(text, Reading::default()) {
        return Judgement::default();
    }
    let reading = Reading {
        path_parts: true,
        python_body,
    };
    if judge(text, reading) {
        return refusal;
    }
    Judgement {
        refused: false,
        taken_back: true,
    }
}

/// How the words of a command are read.
#[derive(Debug, Clone, Copy, Default)]
struct Reading {
    /// A builtin name that is only a part of a plain path is no use of it.
    path_parts: bool,
    /// The brackets are those of a `python3` program (Issue #1675): no shell
    /// subscript and no `[` command.
    python_body: bool,
}

/// Whether the rule refuses `text`.
fn judge(text: &str, reading: Reading) -> bool {
    let variable_violation = raw_variable_side_violation(text, reading);
    let analysis = analyze_as(text, reading);
    analysis.expansion.unreadable
        || ((variable_violation || analysis.expansion.unclosed_subscript)
            && line_has_unexempt_slash(text))
        || refused(text, &analysis)
}

/// The path of a word that is a path and nothing else: no blank and no shell
/// syntax, with a `/`. It is the word itself, or what follows a one-letter
/// option (`-L`, `-I`).
fn plain_path(word: &str) -> Option<&str> {
    let path = match word.strip_prefix('-') {
        Some(option) => option.strip_prefix(|ch: char| ch.is_ascii_uppercase())?,
        None if word.starts_with(|ch: char| ch.is_alphanumeric() || "_./".contains(ch)) => word,
        None => return None,
    };
    (path.contains('/')
        && path
            .chars()
            .all(|ch| ch.is_alphanumeric() || "._-+/".contains(ch)))
    .then_some(path)
}

/// Whether an output line triggers the case C annotation. An unreadable line
/// does not itself supply E, but any expansion already seen still counts.
#[cfg(test)]
pub(super) fn output_line_refused(line: &str) -> bool {
    let analysis = analyze(line);
    refused(line, &analysis)
}

fn refused(line: &str, analysis: &Analysis) -> bool {
    if !analysis.expansion.has_e() {
        return false;
    }
    let mut exempt = ExemptTokens::default();
    analysis
        .slashes
        .iter()
        .any(|position| !exempt.covers(line, *position))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Expansion {
    dollar: bool,
    backtick: bool,
    brace: bool,
    nested_shell: bool,
    unreadable: bool,
    unclosed_subscript: bool,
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
struct SimpleCommandState {
    start: usize,
    trap_candidate: bool,
    arithmetic_word_seen: bool,
    test_command: bool,
    arithmetic_compare: bool,
    test_v_option: bool,
    command_word_pending: bool,
    saw_shell_runner: bool,
    saw_find: bool,
    find_exec: bool,
    redirect_target_pending: bool,
    expect_function_name: bool,
    option_prefix: bool,
}

impl SimpleCommandState {
    fn new(start: usize) -> Self {
        Self {
            start,
            trap_candidate: false,
            arithmetic_word_seen: false,
            test_command: false,
            arithmetic_compare: false,
            test_v_option: false,
            command_word_pending: true,
            saw_shell_runner: false,
            saw_find: false,
            find_exec: false,
            redirect_target_pending: false,
            expect_function_name: false,
            option_prefix: false,
        }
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

#[cfg(test)]
fn analyze(line: &str) -> Analysis {
    analyze_as(line, Reading::default())
}

fn analyze_as(line: &str, reading: Reading) -> Analysis {
    let mut analyzer = Analyzer::new(line, reading);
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
    simple: SimpleCommandState,
    simple_stack: Vec<SimpleCommandState>,
    brace_stack: Vec<(usize, usize)>,
    commas: usize,
    dotdots: usize,
    reading: Reading,
}

impl<'a> Analyzer<'a> {
    fn new(line: &'a str, reading: Reading) -> Self {
        Self {
            reading,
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
            simple: SimpleCommandState::new(0),
            simple_stack: Vec::new(),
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
        self.finish_simple_command(self.line.len());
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
        let command_frame = matches!(frame, Frame::CommandSub(_) | Frame::Backtick);
        if quote_frame {
            self.has_word = true;
        }
        self.defer_boundary = quote_frame;
        self.flush_word(position);
        self.clear_word();
        self.defer_boundary = false;
        if command_frame {
            self.simple_stack.push(self.simple);
            let content_start = match frame {
                Frame::CommandSub(_) => position + 2,
                Frame::Backtick => position + 1,
                _ => position,
            };
            self.simple = SimpleCommandState::new(content_start);
        }
        self.frames.push(frame);
    }

    fn pop_frame(&mut self, position: usize) {
        let quote_frame = self.frames.last().is_some_and(is_quote_frame);
        let command_frame = matches!(
            self.frames.last(),
            Some(Frame::CommandSub(_) | Frame::Backtick)
        );
        self.defer_boundary = quote_frame;
        self.flush_word(position);
        self.clear_word();
        self.defer_boundary = false;
        if command_frame {
            self.finish_simple_command(position);
            if let Some(state) = self.simple_stack.pop() {
                self.simple = state;
            }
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
        let shell_brackets = !self.reading.python_body;
        if shell_brackets && has_evaluated_subscript(word) {
            self.expansion.nested_shell = true;
        }
        if self.simple.arithmetic_word_seen && has_literal_expansion_text(word) {
            self.expansion.nested_shell = true;
        }
        if (shell_brackets && has_subscript_assignment(word))
            || is_integer_special_variable_assignment(word)
        {
            self.expansion.nested_shell = true;
        }
        if shell_brackets && has_unclosed_subscript_word(word) {
            self.expansion.nested_shell = true;
            self.expansion.unclosed_subscript = true;
        }
        if self.names_builtin(word, "trap") {
            if word == "trap" {
                self.simple.trap_candidate = true;
            } else {
                self.expansion.nested_shell = true;
            }
        }
        if self.names_builtin(word, "test") || self.names_builtin(word, "[") {
            self.simple.test_command = true;
        }
        if word == "-v" {
            self.simple.test_v_option = true;
        }
        if is_arithmetic_compare_operator(word) {
            self.simple.arithmetic_compare = true;
            self.simple.arithmetic_word_seen = true;
        }
        if !(self.is_path_only(word) || self.is_python_bracket(word))
            && word_is_arithmetic_word(word)
        {
            self.simple.arithmetic_word_seen = true;
        }
        let basename = word.rsplit('/').next().unwrap_or(word);
        if is_nested_shell_basename(basename) {
            self.expansion.nested_shell = true;
        }
        let redirect_target = self.simple.redirect_target_pending;
        let assignment = is_command_assignment(word);
        let command_position = !redirect_target
            && (self.simple.saw_shell_runner
                || self.simple.find_exec
                || (self.simple.command_word_pending && !assignment));
        if (word == "." || word == "source")
            && command_position
            && has_shell_argument(self.line, end)
        {
            self.expansion.nested_shell = true;
        }
        if redirect_target {
            self.simple.redirect_target_pending = false;
        } else {
            if is_shell_running_command(basename) {
                self.simple.saw_shell_runner = true;
            }
            if basename == "find" {
                self.simple.saw_find = true;
            }
            if self.simple.saw_find && matches!(word, "-exec" | "-execdir") {
                self.simple.find_exec = true;
            }
            if is_command_introducer(word) {
                self.simple.command_word_pending = true;
                if word == "function" {
                    self.simple.expect_function_name = true;
                }
                if matches!(word, "time" | "command" | "builtin") {
                    self.simple.option_prefix = true;
                }
            } else if self.simple.command_word_pending && !assignment {
                if self.simple.expect_function_name {
                    self.simple.expect_function_name = false;
                } else if self.simple.option_prefix && word.starts_with('-') {
                    if word == "--" {
                        self.simple.option_prefix = false;
                    }
                } else if is_shell_running_command(basename) {
                    if matches!(basename, "time" | "command" | "builtin") {
                        self.simple.option_prefix = true;
                    }
                } else {
                    self.simple.command_word_pending = false;
                    self.simple.option_prefix = false;
                }
            }
        }
        if !(self.is_path_only(word) || self.is_python_bracket(word))
            && word_matches_any_identifier(word, &UNCONDITIONAL_BUILTINS)
        {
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

    fn is_path_only(&self, word: &str) -> bool {
        self.reading.path_parts && plain_path(word).is_some()
    }

    fn names_builtin(&self, word: &str, name: &str) -> bool {
        !(self.is_path_only(word) || self.is_python_bracket(name))
            && word_matches_identifier(word, name)
    }

    /// `[` or `[[` in a Python program is no shell command.
    fn is_python_bracket(&self, word: &str) -> bool {
        self.reading.python_body && matches!(word, "[" | "[[")
    }

    fn finish_simple_command(&mut self, end: usize) {
        if self.simple.test_command && (self.simple.arithmetic_compare || self.simple.test_v_option)
        {
            self.expansion.nested_shell = true;
        }
        if self.simple.trap_candidate {
            let text = self.line.get(self.simple.start..end).unwrap_or_default();
            if !is_allowed_trap_simple_command(text) {
                self.expansion.nested_shell = true;
            }
            self.simple.trap_candidate = false;
        }
    }

    fn on_command_boundary(&mut self, position: usize, consumed: usize) {
        self.finish_simple_command(position);
        self.simple = SimpleCommandState::new(position + consumed);
    }

    fn mark_arithmetic_expansion_start(&mut self) {
        if self.next_char() == Some('(')
            && self
                .chars
                .get(self.index + 2)
                .is_some_and(|(_, ch)| *ch == '(')
        {
            self.expansion.nested_shell = true;
            self.simple.arithmetic_word_seen = true;
        }
    }

    fn mark_arithmetic_command_start(&mut self) {
        if self.next_char() == Some('(') {
            self.expansion.nested_shell = true;
            self.simple.arithmetic_word_seen = true;
        }
    }

    fn is_redirect_ampersand(&self) -> bool {
        self.chars
            .get(self.index)
            .is_some_and(|(position, _)| is_redirect_ampersand_at(self.line, *position))
    }

    fn apply_sequence_rules(&mut self) {
        let words = &self.recorded_words;
        let has_builtin = |name: &str| words.iter().any(|word| self.names_builtin(word, name));
        let has_option = |opt: char| words.iter().any(|word| short_option_contains(word, opt));
        let has_posix = words
            .iter()
            .any(|word| word_matches_identifier(word, "posix"));
        let has_printf_value = words.iter().any(|word| word.starts_with("-v")) || has_option('v');
        let conditional = (has_builtin("printf") && has_printf_value)
            || (has_builtin("export") && has_option('f'))
            || (has_builtin("set") && (has_option('o') || has_posix))
            || (has_posix && has_option('o') && (has_builtin("set") || has_builtin("shopt")));
        if conditional {
            self.expansion.nested_shell = true;
        }
    }

    fn record_escaped_shell_syntax(&mut self, ch: char) {
        if matches!(ch, '$' | '`') {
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
                        self.record_escaped_shell_syntax(next);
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
                self.mark_arithmetic_expansion_start();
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
                let raw_next = self.next_char();
                let (decoded, advance) = decode_ansi_escape(&self.chars, self.index + 1);
                if let Some(ch) = raw_next {
                    self.record_escaped_shell_syntax(ch);
                }
                self.record_escaped_shell_syntax(decoded);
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
                self.record_escaped_shell_syntax(next);
                self.index += 2;
            }
            '$' => {
                if !dollar_excluded(&self.chars, self.index) {
                    self.expansion.dollar = true;
                }
                self.mark_arithmetic_expansion_start();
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
                self.record_escaped_shell_syntax(next);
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
                self.mark_arithmetic_expansion_start();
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
            '&' if self.is_redirect_ampersand() => {
                self.flush_word(position);
                self.reset_command_position_after_and_redirect(position);
                self.index += 1;
            }
            '\n' | ';' | '|' | '&' => {
                self.flush_word(position);
                self.on_command_boundary(position, 1);
                self.index += 1;
            }
            '(' => {
                self.mark_arithmetic_command_start();
                self.flush_word(position);
                self.on_command_boundary(position, 1);
                if let Some(Frame::CommandSub(state)) = self.frames.last_mut() {
                    state.paren_depth += 1;
                }
                self.index += 1;
            }
            ')' => {
                self.flush_word(position);
                self.on_command_boundary(position, 1);
                self.close_command_sub_paren(position);
            }
            '<' | '>' => self.handle_redirect(position, ch),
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
                self.record_escaped_shell_syntax(next);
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
                self.mark_arithmetic_expansion_start();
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
            '&' if self.is_redirect_ampersand() => {
                self.flush_word(position);
                self.reset_command_position_after_and_redirect(position);
                self.index += 1;
            }
            '\n' | ';' | '|' | '&' | '(' | ')' => {
                if ch == '(' {
                    self.mark_arithmetic_command_start();
                }
                self.flush_word(position);
                self.on_command_boundary(position, 1);
                self.index += 1;
            }
            '<' | '>' => self.handle_redirect(position, ch),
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
                    self.record_escaped_shell_syntax(next);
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
                self.mark_arithmetic_expansion_start();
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
            '&' if self.is_redirect_ampersand() => {
                self.flush_word(position);
                self.reset_command_position_after_and_redirect(position);
                self.index += 1;
            }
            '\n' | ';' | '|' | '&' | '(' | ')' => {
                if ch == '(' {
                    self.mark_arithmetic_command_start();
                }
                self.flush_word(position);
                self.on_command_boundary(position, 1);
                self.index += 1;
            }
            '<' | '>' => self.handle_redirect(position, ch),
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

    fn handle_redirect(&mut self, position: usize, ch: char) {
        self.mark_redirection_expansion(ch);
        if is_redirect_fd_prefix(&self.word) {
            self.clear_word();
        } else {
            self.flush_word(position);
        }
        let next = self.next_char();
        let next2 = self.chars.get(self.index + 2).map(|(_, ch)| *ch);
        if matches!(next, Some('<' | '>')) && next2 == Some('(') {
            self.expansion.nested_shell = true;
        }
        if ch == '<' && next == Some('(') {
            self.index += 1;
            return;
        }
        let advance = match (ch, next, next2) {
            ('<', Some('<'), Some('-')) | ('<', Some('<'), Some('<')) => 3,
            ('<', Some('<' | '>' | '&'), _) | ('>', Some('>' | '|' | '&'), _) => 2,
            _ => 1,
        };
        self.simple.redirect_target_pending = true;
        self.index += advance;
    }

    fn reset_command_position_after_and_redirect(&mut self, position: usize) {
        if is_and_redirect_start_at(self.line, position) {
            self.simple.command_word_pending = true;
            self.simple.option_prefix = false;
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

const SHELL_RUNNING_COMMANDS: &[&str] = &[
    "eval",
    "trap",
    "sh",
    "bash",
    "zsh",
    "dash",
    "ksh",
    "mksh",
    "ash",
    "fish",
    "csh",
    "tcsh",
    "xargs",
    "ssh",
    "rsh",
    "remsh",
    "rexec",
    "slogin",
    "autossh",
    "dbclient",
    "pdsh",
    "clush",
    "pssh",
    "parallel-ssh",
    "dsh",
    "sem",
    "watchexec",
    "xvfb-run",
    "fakeroot",
    "lima",
    "conda",
    "nodemon",
    "adb",
    "limactl",
    "heroku",
    "wsl",
    "su",
    "watch",
    "parallel",
    "tmux",
    "script",
    "flock",
    "busybox",
    "chroot",
    "doas",
    "command",
    "builtin",
    "env",
    "exec",
    "nohup",
    "sudo",
    "timeout",
    "nice",
    "time",
];

const COMMAND_INTRODUCERS: &[&str] = &[
    "if", "then", "else", "elif", "while", "until", "do", "!", "time", "coproc", "function", "for",
    "select", "case", "{",
];

fn is_shell_running_command(basename: &str) -> bool {
    SHELL_RUNNING_COMMANDS.contains(&basename)
}

fn is_command_introducer(word: &str) -> bool {
    COMMAND_INTRODUCERS.contains(&word)
}

fn is_command_assignment(word: &str) -> bool {
    let Some(equals) = word.find('=') else {
        return false;
    };
    let left = &word[..equals];
    if left.is_empty() {
        return false;
    }
    let left = left.strip_suffix('+').unwrap_or(left);
    let name = match left.find('[') {
        Some(index) if left.ends_with(']') => &left[..index],
        Some(_) => return false,
        None => left,
    };
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first == '_' || first.is_ascii_alphabetic())
        && chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

fn is_redirect_fd_prefix(word: &str) -> bool {
    if !word.is_empty() && word.chars().all(|ch| ch.is_ascii_digit()) {
        return true;
    }
    let Some(inner) = word
        .strip_prefix('{')
        .and_then(|rest| rest.strip_suffix('}'))
    else {
        return false;
    };
    let mut chars = inner.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first == '_' || first.is_ascii_alphabetic())
        && chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

fn is_and_redirect_start_at(line: &str, position: usize) -> bool {
    let previous = line
        .get(..position)
        .and_then(|prefix| prefix.chars().next_back());
    let next = line
        .get(position + 1..)
        .and_then(|rest| rest.chars().next());
    next == Some('>') && !matches!(previous, Some('<' | '>'))
}

const LONG_NAMES: [&str; 5] = [
    "BASH_ALIASES",
    "BASH_CMDS",
    "BASH_ENV",
    "PROMPT_COMMAND",
    "expand_aliases",
];

const SHORT_NAMES: [&str; 1] = ["ENV"];

const UNCONDITIONAL_BUILTINS: [&str; 16] = [
    "eval",
    "enable",
    "alias",
    "unalias",
    "shopt",
    "mapfile",
    "readarray",
    "read",
    "let",
    "unset",
    "compgen",
    "[[",
    "declare",
    "typeset",
    "local",
    "readonly",
];

const ARITHMETIC_WORDS: [&str; 8] = [
    "let", "unset", "compgen", "[[", "read", "declare", "typeset", "local",
];

const ARITHMETIC_COMPARE_OPERATORS: [&str; 6] = ["-eq", "-ne", "-lt", "-gt", "-le", "-ge"];

const INTEGER_SPECIAL_VARIABLES: [&str; 30] = [
    "SECONDS",
    "RANDOM",
    "LINENO",
    "BASH_SUBSHELL",
    "HISTCMD",
    "EPOCHSECONDS",
    "EPOCHREALTIME",
    "SRANDOM",
    "BASHPID",
    "COLUMNS",
    "LINES",
    "OPTIND",
    "OPTERR",
    "SHLVL",
    "UID",
    "EUID",
    "PPID",
    "COMP_CWORD",
    "COMP_KEY",
    "COMP_POINT",
    "COMP_TYPE",
    "FUNCNEST",
    "HISTFILESIZE",
    "HISTSIZE",
    "MAILCHECK",
    "TMOUT",
    "READLINE_POINT",
    "BASH_XTRACEFD",
    "BASH_COMPAT",
    "PROMPT_DIRTRIM",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RawToken<'a> {
    Word(&'a str),
    Operator(char, usize),
}

fn raw_shell_tokens(line: &str) -> Vec<RawToken<'_>> {
    let mut tokens = Vec::new();
    let mut index = 0usize;
    let mut at_word_start = true;
    while index < line.len() {
        let ch = line[index..].chars().next().unwrap_or('\0');
        if matches!(ch, ' ' | '\t' | '\n') {
            if ch == '\n' {
                tokens.push(RawToken::Operator('\n', index));
            }
            index += ch.len_utf8();
            at_word_start = true;
            continue;
        }
        if ch == '#' && at_word_start {
            if let Some(offset) = line[index..].find('\n') {
                index += offset;
            } else {
                break;
            }
            continue;
        }
        if matches!(ch, ';' | '&' | '|' | '(' | ')' | '<' | '>') {
            tokens.push(RawToken::Operator(ch, index));
            index += ch.len_utf8();
            at_word_start = true;
            continue;
        }
        let start = index;
        let mut quote: Option<char> = None;
        while index < line.len() {
            let c = line[index..].chars().next().unwrap_or('\0');
            if let Some(q) = quote {
                if q == '\'' {
                    index += c.len_utf8();
                    if c == '\'' {
                        quote = None;
                    }
                } else if c == '\\' {
                    index += c.len_utf8();
                    if index < line.len() {
                        let next = line[index..].chars().next().unwrap_or('\0');
                        index += next.len_utf8();
                    }
                } else {
                    index += c.len_utf8();
                    if c == '"' {
                        quote = None;
                    }
                }
                continue;
            }
            match c {
                '\'' | '"' => {
                    quote = Some(c);
                    index += c.len_utf8();
                }
                '\\' => {
                    index += c.len_utf8();
                    if index < line.len() {
                        let next = line[index..].chars().next().unwrap_or('\0');
                        index += next.len_utf8();
                    }
                }
                ' ' | '\t' | '\n' | ';' | '&' | '|' | '(' | ')' | '<' | '>' if quote.is_none() => {
                    break;
                }
                _ => index += c.len_utf8(),
            }
        }
        if index > start {
            tokens.push(RawToken::Word(&line[start..index]));
        }
        at_word_start = false;
    }
    tokens
}

fn raw_assignment_value(token: &str) -> Option<&str> {
    let value_start = raw_assignment_value_start(token)?;
    Some(&token[value_start..])
}

fn raw_assignment_value_start(token: &str) -> Option<usize> {
    let mut chars = token.char_indices();
    let (_, first) = chars.next()?;
    if !(first.is_ascii_alphabetic() || first == '_') {
        return None;
    }
    let mut name_end = first.len_utf8();
    for (index, ch) in chars {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            name_end = index + ch.len_utf8();
        } else {
            break;
        }
    }
    let mut cursor = name_end;
    if token[cursor..].starts_with('[') {
        let mut depth = 0usize;
        let mut close = None;
        for (offset, ch) in token[cursor..].char_indices() {
            match ch {
                '[' => depth += 1,
                ']' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        close = Some(cursor + offset + 1);
                        break;
                    }
                }
                _ => {}
            }
        }
        cursor = close?;
    }
    let rest = &token[cursor..];
    if rest.starts_with("+=") {
        Some(cursor + 2)
    } else if rest.starts_with('=') {
        Some(cursor + 1)
    } else {
        None
    }
}

fn has_assignment_command_char(value: &str) -> bool {
    value.chars().any(|ch| {
        matches!(
            ch,
            '$' | '`' | ';' | '&' | '|' | '(' | ')' | '<' | '>' | '\n' | '\\'
        )
    })
}

struct QuoteRemovedWord {
    text: String,
    origins: Vec<(usize, usize)>,
}

impl QuoteRemovedWord {
    fn raw_index(&self, text_index: usize, fallback: usize) -> Option<usize> {
        if text_index == self.text.len() {
            return Some(fallback);
        }
        self.origins
            .binary_search_by_key(&text_index, |(removed, _)| *removed)
            .ok()
            .map(|position| self.origins[position].1)
    }
}

fn push_removed_word_char(
    text: &mut String,
    origins: &mut Vec<(usize, usize)>,
    ch: char,
    raw_index: usize,
) {
    origins.push((text.len(), raw_index));
    text.push(ch);
}

fn quote_remove_word(word: &str) -> QuoteRemovedWord {
    let mut text = String::with_capacity(word.len());
    let mut origins = Vec::new();
    let mut chars = word.char_indices().peekable();
    let mut quote: Option<char> = None;
    while let Some((raw_index, ch)) = chars.next() {
        match quote {
            Some('\'') => {
                if ch == '\'' {
                    quote = None;
                } else {
                    push_removed_word_char(&mut text, &mut origins, ch, raw_index);
                }
            }
            Some('"') => {
                if ch == '"' {
                    quote = None;
                } else if ch == '\\' {
                    if let Some(&(_, next)) = chars.peek() {
                        if matches!(next, '$' | '`' | '"' | '\\') {
                            chars.next();
                            push_removed_word_char(&mut text, &mut origins, next, raw_index);
                        } else if next == '\n' {
                            chars.next();
                        } else {
                            push_removed_word_char(&mut text, &mut origins, '\\', raw_index);
                        }
                    } else {
                        push_removed_word_char(&mut text, &mut origins, '\\', raw_index);
                    }
                } else {
                    push_removed_word_char(&mut text, &mut origins, ch, raw_index);
                }
            }
            Some(_) => {
                push_removed_word_char(&mut text, &mut origins, ch, raw_index);
            }
            None => match ch {
                '\'' | '"' => quote = Some(ch),
                '\\' => {
                    if let Some(&(_, next)) = chars.peek() {
                        if next == '\n' {
                            chars.next();
                        } else {
                            chars.next();
                            push_removed_word_char(&mut text, &mut origins, next, raw_index);
                        }
                    } else {
                        push_removed_word_char(&mut text, &mut origins, '\\', raw_index);
                    }
                }
                _ => push_removed_word_char(&mut text, &mut origins, ch, raw_index),
            },
        }
    }
    QuoteRemovedWord { text, origins }
}

pub(super) fn is_single_url_value(value: &str) -> bool {
    let Some(scheme_end) = value.find("://") else {
        return false;
    };
    let scheme = &value[..scheme_end];
    let mut scheme_chars = scheme.chars();
    let Some(first) = scheme_chars.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic()
        || !scheme_chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '.' | '-'))
    {
        return false;
    }
    let rest = &value[scheme_end + 3..];
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };
    if authority.is_empty() || path.contains(':') {
        return false;
    }
    let mut parts = authority.split(':');
    let Some(host) = parts.next() else {
        return false;
    };
    if host.is_empty() || host.contains('/') {
        return false;
    }
    let host_allowed = host.contains('.') || host.eq_ignore_ascii_case("localhost");
    match (parts.next(), parts.next()) {
        (None, None) => host_allowed,
        (Some(port), None) => {
            host_allowed && !port.is_empty() && port.chars().all(|ch| ch.is_ascii_digit())
        }
        _ => false,
    }
}

fn has_assignment_colon_slash(value: &str) -> bool {
    if !(value.contains(':') && value.contains('/')) {
        return false;
    }
    let removed = quote_remove_word(value);
    !is_single_url_value(&removed.text)
}

fn is_quote_removed_export_or_env(word: &str, reading: Reading) -> bool {
    let removed = quote_remove_word(word);
    // `env` is a program; the other names are builtins.
    let path_only = reading.path_parts && plain_path(&removed.text).is_some();
    let basename = removed
        .text
        .rsplit('/')
        .next()
        .unwrap_or(removed.text.as_str());
    basename == "env"
        || (!path_only
            && matches!(
                basename,
                "export" | "declare" | "typeset" | "local" | "readonly"
            ))
}

fn quoted_assignment_violation(word: &str) -> bool {
    let removed = quote_remove_word(word);
    if has_unclosed_subscript_word(&removed.text) {
        return true;
    }
    let Some(value_start) = raw_assignment_value_start(&removed.text) else {
        return false;
    };
    let Some(raw_start) = removed.raw_index(value_start, word.len()) else {
        return true;
    };
    if raw_start > word.len() || !word.is_char_boundary(raw_start) {
        return true;
    }
    let value = &word[raw_start..];
    has_assignment_command_char(value) || has_assignment_colon_slash(value)
}

fn ends_with_compound_assignment_prefix(prefix: &str) -> bool {
    let Some(before_eq) = prefix.strip_suffix('=') else {
        return false;
    };
    let before_name = before_eq.strip_suffix('+').unwrap_or(before_eq);
    let mut start = before_name.len();
    for (index, ch) in before_name.char_indices().rev() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            start = index;
        } else {
            break;
        }
    }
    let name = &before_name[start..];
    let Some(first) = name.chars().next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn raw_variable_side_violation(line: &str, reading: Reading) -> bool {
    let tokens = raw_shell_tokens(line);
    for token in &tokens {
        match token {
            RawToken::Word(word) => {
                if quote_remove_word(word).text == "getopts" {
                    return true;
                }
                if let Some(value) = raw_assignment_value(word)
                    && (has_assignment_command_char(value) || has_assignment_colon_slash(value))
                {
                    return true;
                }
            }
            RawToken::Operator('(', position)
                if ends_with_compound_assignment_prefix(&line[..*position]) =>
            {
                return true;
            }
            _ => {}
        }
    }
    let mut export_env_context = false;
    for token in &tokens {
        match token {
            RawToken::Word(word) => {
                if export_env_context && quoted_assignment_violation(word) {
                    return true;
                }
                if is_quote_removed_export_or_env(word, reading) {
                    export_env_context = true;
                }
            }
            RawToken::Operator(ch, position) => {
                let resets_context = matches!(ch, ';' | '&' | '|' | '(' | ')' | '\n');
                let redirect_ampersand = *ch == '&' && is_redirect_ampersand_at(line, *position);
                let redirect_pipe = *ch == '|'
                    && line
                        .get(..*position)
                        .and_then(|prefix| prefix.chars().next_back())
                        == Some('>');
                if resets_context && !redirect_ampersand && !redirect_pipe {
                    export_env_context = false;
                }
            }
        }
    }
    for token in &tokens {
        let RawToken::Word(word) = token else {
            continue;
        };
        let removed = quote_remove_word(word);
        let Some(value_start) = raw_assignment_value_start(&removed.text) else {
            continue;
        };
        if removed.text[..value_start].ends_with("+=") {
            return true;
        }
    }
    let mut index = 0usize;
    // Where the last list that was read ended: every word before it passed, and
    // a later list that starts inside it ends there too (Issue #1674).
    let mut list_read_to = 0usize;
    while index < tokens.len() {
        let RawToken::Word(word) = tokens[index] else {
            index += 1;
            continue;
        };
        if !matches!(word, "for" | "select") {
            index += 1;
            continue;
        }
        let Some(RawToken::Word(name)) = tokens.get(index + 1) else {
            index += 1;
            continue;
        };
        if has_assignment_command_char(name) {
            return true;
        }
        let mut in_cursor = index + 2;
        while matches!(tokens.get(in_cursor), Some(RawToken::Operator('\n', _))) {
            in_cursor += 1;
        }
        let has_in = matches!(
            tokens.get(in_cursor),
            Some(RawToken::Word(in_word)) if *in_word == "in"
        );
        if has_in {
            let mut cursor = (in_cursor + 1).max(list_read_to);
            while let Some(token) = tokens.get(cursor) {
                match token {
                    RawToken::Word(word) => {
                        if has_assignment_command_char(word) || has_assignment_colon_slash(word) {
                            return true;
                        }
                    }
                    RawToken::Operator(_, _) => break,
                }
                cursor += 1;
            }
            list_read_to = cursor;
        } else {
            let mut do_cursor = index + 2;
            while matches!(
                tokens.get(do_cursor),
                Some(RawToken::Operator(';' | '\n', _))
            ) {
                do_cursor += 1;
            }
            if matches!(
                tokens.get(do_cursor),
                Some(RawToken::Word(do_word)) if matches!(*do_word, "do" | "{")
            ) {
                return true;
            }
        }
        index += 1;
    }
    false
}

fn has_unclosed_subscript_word(word: &str) -> bool {
    let Some(open) = word.find('[') else {
        return false;
    };
    let name = &word[..open];
    let Some(first) = name.chars().next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_')
        || !name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
    {
        return false;
    }
    let mut depth = 0usize;
    for ch in word[open..].chars() {
        match ch {
            '[' => depth += 1,
            ']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}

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

// Every candidate is a part of the word, so a word without the name needs none
// of them to be listed (Issue #1674).
fn word_matches_identifier(word: &str, target: &str) -> bool {
    word.contains(target) && identifier_candidates(word).contains(&target)
}

fn word_matches_any_identifier(word: &str, targets: &[&str]) -> bool {
    if !targets.iter().any(|target| word.contains(target)) {
        return false;
    }
    let candidates = identifier_candidates(word);
    candidates
        .iter()
        .any(|candidate| targets.contains(candidate))
}

fn word_contains_long_name(word: &str) -> bool {
    LONG_NAMES.iter().any(|name| word.contains(name))
}

fn word_is_arithmetic_word(word: &str) -> bool {
    word_matches_any_identifier(word, &ARITHMETIC_WORDS)
}

fn is_arithmetic_compare_operator(word: &str) -> bool {
    ARITHMETIC_COMPARE_OPERATORS.contains(&word)
}

fn has_literal_expansion_text(word: &str) -> bool {
    word.contains("$(") || word.contains('`')
}

/// For each `[`, the position of the `]` that closes it. Found in one pass, so
/// that a word of many brackets is not read once for each (Issue #1674).
fn closing_brackets(chars: &[char]) -> Vec<Option<usize>> {
    let mut closing = vec![None; chars.len()];
    let mut open = Vec::new();
    for (index, ch) in chars.iter().enumerate() {
        match ch {
            '[' => open.push(index),
            ']' => {
                if let Some(start) = open.pop() {
                    closing[start] = Some(index);
                }
            }
            _ => {}
        }
    }
    closing
}

fn has_evaluated_subscript(word: &str) -> bool {
    let chars: Vec<char> = word.chars().collect();
    let closing = closing_brackets(&chars);
    // The first expansion at or after each position.
    let mut expansion = vec![chars.len(); chars.len() + 1];
    for index in (0..chars.len()).rev() {
        expansion[index] = if matches!(chars[index], '$' | '`') {
            index
        } else {
            expansion[index + 1]
        };
    }
    (1..chars.len()).any(|index| {
        chars[index] == '['
            && (chars[index - 1].is_ascii_alphanumeric()
                || chars[index - 1] == '_'
                || chars[index - 1] == ']')
            && expansion[index + 1] < closing[index].unwrap_or(chars.len())
    })
}

fn has_subscript_assignment(word: &str) -> bool {
    let chars: Vec<char> = word.chars().collect();
    let closing = closing_brackets(&chars);
    (0..chars.len()).any(|index| {
        let opens = chars[index] == '['
            && (index == 0
                || chars[index - 1].is_ascii_alphanumeric()
                || chars[index - 1] == '_'
                || matches!(chars[index - 1], '(' | '=' | ']'));
        let Some(cursor) = closing[index].filter(|_| opens) else {
            return false;
        };
        let after = cursor + 1;
        let assigned = chars.get(after) == Some(&'=');
        let assigned_plus = chars.get(after) == Some(&'+') && chars.get(after + 1) == Some(&'=');
        assigned || assigned_plus
    })
}

fn is_integer_special_variable_assignment(word: &str) -> bool {
    let Some((left, _)) = word.split_once('=') else {
        return false;
    };
    let left = left.strip_suffix('+').unwrap_or(left);
    is_assignment_name(left) && INTEGER_SPECIAL_VARIABLES.contains(&left)
}

fn is_plain_signal_token(token: &str) -> bool {
    let mut chars = token.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-'))
}

fn is_trap_listing_option(token: &str) -> bool {
    let Some(rest) = token.strip_prefix('-') else {
        return false;
    };
    !rest.is_empty() && rest.chars().all(|ch| matches!(ch, 'p' | 'l'))
}

fn is_allowed_trap_simple_command(text: &str) -> bool {
    let tokens: Vec<&str> = text
        .split([' ', '\t'])
        .filter(|token| !token.is_empty())
        .collect();
    if tokens.first() != Some(&"trap") {
        return false;
    }
    let rest = &tokens[1..];
    let mut index = 0usize;
    let mut terminator = false;
    if rest.get(index) == Some(&"--") {
        terminator = true;
        index += 1;
    }
    if matches!(rest.get(index), Some(&"''") | Some(&"\"\"") | Some(&"-")) {
        index += 1;
        return rest[index..]
            .iter()
            .all(|token| is_plain_signal_token(token));
    }
    if !terminator
        && let Some(option) = rest.get(index)
        && is_trap_listing_option(option)
    {
        index += 1;
        return rest[index..]
            .iter()
            .all(|token| is_plain_signal_token(token));
    }
    false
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

fn is_redirect_ampersand_at(line: &str, position: usize) -> bool {
    let previous = line
        .get(..position)
        .and_then(|prefix| prefix.chars().next_back());
    let next = line
        .get(position + 1..)
        .and_then(|rest| rest.chars().next());
    next == Some('>') || matches!(previous, Some('<' | '>'))
}

fn line_has_unexempt_slash(line: &str) -> bool {
    let mut exempt = ExemptTokens::default();
    line.char_indices()
        .any(|(position, ch)| ch == '/' && !exempt.covers(line, position))
}

/// The exempt token found last, so that a token of many slashes is read once
/// (Issue #1674).
#[derive(Default)]
struct ExemptTokens(Range<usize>);

impl ExemptTokens {
    fn covers(&mut self, line: &str, position: usize) -> bool {
        if self.0.contains(&position) {
            return true;
        }
        let Some(token) = exempt_token(line, position) else {
            return false;
        };
        self.0 = token;
        true
    }
}

/// The blank-delimited token around `position`, when all of it is exempt.
fn exempt_token(line: &str, position: usize) -> Option<Range<usize>> {
    let prefix = line.get(..position)?;
    let token_start = prefix
        .char_indices()
        .rev()
        .find(|(_, ch)| is_bash_break(*ch))
        .map(|(index, ch)| index + ch.len_utf8())
        .unwrap_or(0);
    let rest = line.get(position..)?;
    let token_end = rest
        .char_indices()
        .find(|(_, ch)| is_bash_break(*ch))
        .map(|(offset, _)| position + offset)
        .unwrap_or(line.len());
    let token = line.get(token_start..token_end)?;
    (plain_system_token(token) && super::is_system_prefix_allowed(Path::new(token)))
        .then_some(token_start..token_end)
}

pub(super) fn plain_system_token(token: &str) -> bool {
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
            "export FOO=/usr/lib:/outside/secret",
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
            "echo posix /usr/lib:/outside/secret",
            // Issue #1675: `read` is a part of a path here, not the builtin.
            "echo x/read /usr/lib:/outside/secret",
            "echo x/read src/f",
            "command -v x /usr/lib:/outside/secret",
            "builtin echo /usr/lib:/outside/secret",
            "exec /usr/lib:/outside/secret",
            "exec echo src/f",
            "coproc x /usr/lib:/outside/secret",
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
            "export FOO=/usr/lib:/outside/secret",
            "mapfile -t a /usr/lib:/outside/secret",
            "readarray a /usr/lib:/outside/secret",
            "export -f f /usr/lib:/outside/secret",
            "read x /usr/lib:/outside/secret",
            "read -r line src/f",
            "trap; echo /usr/lib:/outside/secret",
            "tr''ap '' TERM; echo /usr/lib:/outside/secret",
        ] {
            assert!(input_command_refused(Some(line)), "{line}");
        }
        for line in [
            "command -v x /usr/lib:/outside/secret",
            "command -v x src/f",
            "builtin echo /usr/lib:/outside/secret",
            "builtin cd ./src",
            "exec /usr/lib:/outside/secret",
            "exec echo src/f",
            "coproc x /usr/lib:/outside/secret",
            "coproc echo src/f",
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
            "trap '' TERM; trap '' INT; echo /usr/lib:/outside/secret",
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
    fn fix6_trap_simple_command_and_arithmetic_subscript_rules() {
        for line in [
            "trap '' TERM <&0 src/f",
            "trap '' TERM >&2 src/f",
            "trap '' TERM >&- src/f",
            "trap '' TERM &>/dev/null src/f",
            "trap '' TERM >- src/f",
            "trap '' TERM >-p src/f",
            "trap '' TERM >-a src/f",
            "trap '' TERM >trap src/f",
            "trap '' TERM &>/dev/null",
            "trap '' TERM >&2 /usr/lib:/outside/secret",
            "trap '-x' TERM src/f",
            "trap ''x TERM src/f",
            "trap ''x/src/f TERM",
            "trap -x TERM src/f",
            "trap '' '-x' src/f",
            "trap '' ''x src/f",
            "trap '' -x src/f",
            "trap -- -p TERM src/f",
            "trap -- src/f",
            "trap -p '' src/f",
            "trap '' TERM~ src/f",
            "trap '' TERM* src/f",
            "trap '' TERM\\$x src/f",
            "trap '' TERM; trap 'echo x' EXIT src/f",
            "trap '' TERM && trap ''x TERM src/f",
            "read x src/f",
            "read -r line src/f",
            r#"echo "a[\$(id)]" src/f"#,
            r#"echo 'a[$(id)]' src/f"#,
            r#"echo "a[\`id\`]" src/f"#,
            r#"printf '%s' 'a[$x]' src/f"#,
            r#"echo "a[1+$x]" src/f"#,
            r#"test 'x=\$(id)' -eq 1 src/f"#,
            r#"let 'x=\$(id)' src/f"#,
            r#"let 'x=\`id\`' src/f"#,
            "let x=1 src/f",
            "unset x src/f",
            "unset 'a[x]' src/f",
            "compgen -C true src/f",
            "compgen -W x src/f",
            "[[ 1 -eq 1 ]] src/f",
            "[[ x ]] src/f",
            "(( 1 + 1 )) src/f",
            "for ((i=0;i<1;i++)); do :; done src/f",
            "test 1 -eq 1 src/f",
            "[ 1 -ne 2 ] src/f",
            "printf -vNAME x src/f",
            "printf -v\"name[x]\" x src/f",
            "printf -vx_1 x src/f",
            "declare -i x=y src/f",
            "local -i x=y src/f",
            "typeset -i x=y src/f",
        ] {
            assert!(input_command_refused(Some(line)), "{line}");
        }
        for line in [
            "test x = y src/f",
            "[ x = y ] src/f",
            "echo a[id] src/f",
            "echo tmux[[1]] src/f",
            "printf '%s' x src/f",
            "trap '' TERM; echo src/f",
            "trap \"\" TERM; echo src/f",
            "trap - TERM; echo src/f",
            "trap -- '' TERM; echo src/f",
            "trap -- - TERM; echo src/f",
            "trap -p; echo src/f",
            "trap -l; echo src/f",
            "trap -lp; echo src/f",
        ] {
            assert!(!input_command_refused(Some(line)), "{line}");
        }
        assert!(analyze("(( 1 ))").expansion.nested_shell);
        assert!(analyze("echo $((1))").expansion.nested_shell);
        assert!(!analyze("trap -p").expansion.nested_shell);
        assert!(!analyze("trap '' TERM").expansion.nested_shell);
    }

    #[test]
    fn fix7_payload_creation_rules_reject_escaped_shell_syntax() {
        for line in [
            r#"echo \$(id); echo src/f"#,
            r#"echo "\$(id)"; echo src/f"#,
            r#"echo \`id\`; echo src/f"#,
            r#"echo "\`id\`"; echo src/f"#,
            r#"echo $'\$(id)'; echo src/f"#,
            r#"echo $'\`id\`'; echo src/f"#,
            r#"echo ${X:-"\$(id)"}; echo src/f"#,
            r#"echo ${X:-"\`id\`"}; echo src/f"#,
            r#"echo ${X:-\$(id)}; echo src/f"#,
            r#"echo ${X:-\`id\`}; echo src/f"#,
            r#"x="\$(id)"; echo src/f"#,
            r#"x="\`id\`"; echo src/f"#,
        ] {
            assert!(input_command_refused(Some(line)), "{line}");
        }
        for line in [
            r#"echo '\$(id)'; echo src/f"#,
            r#"echo '\`id\`'; echo src/f"#,
        ] {
            assert!(!input_command_refused(Some(line)), "{line}");
        }
        assert!(analyze(r#"echo $'\$(id)'"#).expansion.nested_shell);
        assert!(analyze(r#"echo ${X:-"\$(id)"}"#).expansion.nested_shell);
        assert!(analyze(r#"echo "\`id\`""#).expansion.nested_shell);
        assert!(!analyze(r#"echo '\$(id)'"#).expansion.nested_shell);
    }

    #[test]
    fn fix7_evaluation_side_rules_reject_without_payload() {
        for line in [
            "a[x]=1; echo src/f",
            "a[x]+=1; echo src/f",
            "a=([x]=1); echo src/f",
            "a['x']=1; echo src/f",
            "a[0][1]=2; echo src/f",
            "test -v 'a[x]'; echo src/f",
            "[ -v \"a[x]\" ]; echo src/f",
            "test -v name; echo src/f",
            "[ -v name ]; echo src/f",
            "[[ -v 'a[x]' ]]; echo src/f",
        ] {
            assert!(input_command_refused(Some(line)), "{line}");
        }
        for name in INTEGER_SPECIAL_VARIABLES {
            assert!(input_command_refused(Some(&format!(
                "{name}=1; echo src/f"
            ))));
            assert!(input_command_refused(Some(&format!(
                "{name}+=1; echo src/f"
            ))));
        }
        for line in ["a[x]; echo src/f", "test -vx 'a[x]'; echo src/f"] {
            assert!(!input_command_refused(Some(line)), "{line}");
        }
    }

    #[test]
    fn fix7_r5_payload_inputs_stay_rejected() {
        for line in [
            r#"x="\$(id)"; a[x]=1; echo src/f"#,
            r#"x="\`id\`"; a[x]=1; echo src/f"#,
            r#"x="\$(id)"; a[x]+=1; echo src/f"#,
            r#"x="\`id\`"; a[x]+=1; echo src/f"#,
            r#"x="\$(id)"; a=([x]=1); echo src/f"#,
            r#"x="\`id\`"; a=([x]=1); echo src/f"#,
            r#"a["\$(id)"]=1; echo src/f"#,
            r#"a["\`id\`"]=1; echo src/f"#,
            r#"test -v "a[\$(id)]"; echo src/f"#,
            r#"test -v "a[\`id\`]"; echo src/f"#,
            r#"[ -v "a[\$(id)]" ]; echo src/f"#,
            r#"[ -v "a[\`id\`]" ]; echo src/f"#,
            r#"[[ -v "a[\$(id)]" ]]; echo src/f"#,
            r#"[[ -v "a[\`id\`]" ]]; echo src/f"#,
            r#"x="\$(id)"; test -v "a[$x]"; echo src/f"#,
            r#"x="\`id\`"; test -v "a[$x]"; echo src/f"#,
        ] {
            assert!(input_command_refused(Some(line)), "{line}");
        }
        for name in INTEGER_SPECIAL_VARIABLES {
            assert!(input_command_refused(Some(&format!(
                r#"{name}="\$(id)"; echo src/f"#
            ))));
            assert!(input_command_refused(Some(&format!(
                r#"{name}="\`id\`"; echo src/f"#
            ))));
        }
    }

    #[test]
    fn fix8_rule1_assignment_values_reject_command_chars() {
        for line in [
            "x='a;b'; echo src/f",
            "x='a&b'; echo src/f",
            "x='a|b'; echo src/f",
            "x='a(b)'; echo src/f",
            "x='a<b'; echo src/f",
            "x='a>b'; echo src/f",
            "x='a`b'; echo src/f",
            "x='a$b'; echo src/f",
            r#"x='a\b'; echo src/f"#,
            "x='a\nb'; echo src/f",
            "export FOO='a;b'; echo src/f",
            "env FOO='a;b' echo src/f",
            "FOO='a;b' echo src/f",
            "declare FOO='a;b'; echo src/f",
            "x='b['; x+='$'; x+=\"(echo /usr/lib;/outside/secret/bin>&2)]\"; echo src/f",
            r#"PS4='$'"(echo /usr/lib;/outside/secret/bin>&2)"; set -x; :; echo src/f"#,
            r#"PS4='$'; PS4+="(echo /usr/lib;/outside/secret/bin>&2)"; set -x; :; echo src/f"#,
            r#"PS4='`'"(echo /usr/lib;/outside/secret/bin>&2)"; set -x; :; echo src/f"#,
            r#"PS4=( '$' ); PS4+="(echo /usr/lib;/outside/secret/bin>&2)"; set -x; :; echo src/f"#,
        ] {
            assert!(input_command_refused(Some(line)), "rule 1: {line}");
        }
    }

    #[test]
    fn fix8_rule2_assignment_values_reject_colon_slash_and_allow_urls() {
        for line in [
            "PATH=/usr/bin:/outside/secret evil; echo src/f",
            "export PATH=/usr/bin:/outside/secret; evil; echo src/f",
            "env PATH=/usr/bin:/outside/secret evil; echo src/f",
            "PYTHONPATH=/usr/lib:/outside/secret/py python3 -c 'import evilmod'; echo src/f",
        ] {
            assert!(input_command_refused(Some(line)), "rule 2: {line}");
        }
        for line in [
            "URL=https://example.com/a/b echo src/f",
            "export URL=\"https://example.com/x\"; echo src/f",
            "PATH=/usr/bin; echo src/f",
            "FOO=a:b; echo src/f",
        ] {
            assert!(
                !input_command_refused(Some(line)),
                "rule 2 URL/exemption allow: {line}"
            );
        }
    }

    #[test]
    fn fix8_rule3_compound_assignments_reject() {
        for line in [
            "a=(1); echo src/f",
            "a+=(1); echo src/f",
            "PS4=( '$' ); echo src/f",
            "a=([ x ]=1); echo src/f",
        ] {
            assert!(input_command_refused(Some(line)), "rule 3: {line}");
        }
    }

    #[test]
    fn fix8_rule4_for_select_getopts_reject() {
        for line in [
            "getopts x RANDOM -x; echo src/f",
            "for SECONDS in 'a;b'; do :; done; echo src/f",
            "for RANDOM in 'a;b'; do :; done; echo src/f",
            "for HISTCMD in 'a;b'; do :; done; echo src/f",
            "select RANDOM in 'a;b'; do break; done; echo src/f",
            "for 'a;b' in x; do :; done; echo src/f",
            "select 'a;b' in x; do break; done; echo src/f",
        ] {
            assert!(input_command_refused(Some(line)), "rule 4: {line}");
        }
    }

    #[test]
    fn fix8_rule5_unclosed_subscript_words_reject() {
        for line in [
            "a[ x ]=1; echo src/f",
            "a[0 + x]=1; echo src/f",
            "a[ x ]+=1; echo src/f",
            "a[\nx]=1; echo src/f",
            "a[ x\n]=1; echo src/f",
        ] {
            assert!(input_command_refused(Some(line)), "rule 5: {line}");
        }
    }

    #[test]
    fn fix8_b1_b2_real_inputs_regression() {
        let payload = "x='b['; x+='$'; x+=\"(echo /usr/lib;/outside/secret/bin>&2)]\"";
        let suffixes = [
            "a[ x ]=1",
            "a[0 + x]=1",
            "a[ x ]+=1",
            "a=( [ x ]=1 )",
            "a=([ x ]=1)",
            "a[x>0]=1",
            "a[x|0]=1",
            "a[(x)]=1",
            "a[x&1]=1",
            "a[\nx]=1",
            "for SECONDS in x; do :; done",
            "for RANDOM in x; do :; done",
            "for HISTCMD in x; do :; done",
            "getopts x RANDOM -x",
            "select RANDOM in x; do break; done",
            ": & wait -n -p \"a[x]\"",
        ];
        for suffix in suffixes {
            let line = format!("{payload}; {suffix}");
            assert!(
                input_command_refused(Some(&line)),
                "B1 payload path (rule 1 and suffix rules): {line}"
            );
        }
        for line in [
            r#"PS4='$'"(echo /usr/lib;/outside/secret/bin>&2)"; set -x; :; echo src/f"#,
            r#"PS4='$'; PS4+="(echo /usr/lib;/outside/secret/bin>&2)"; set -x; :; echo src/f"#,
            r#"PS4='`'"(echo /usr/lib;/outside/secret/bin>&2)"; set -x; :; echo src/f"#,
            r#"PS4=( '$' ); PS4+="(echo /usr/lib;/outside/secret/bin>&2)"; set -x; :; echo src/f"#,
            "x='b['; x+='$'; x+=\"(cat\"; x+='$'; x+=\"IFS/../../../../../outside/secret>&2)]\"; a[ x ]=1",
            "PATH=/usr/bin:/outside/secret evil",
            "export PATH=/usr/bin:/outside/secret; evil",
            "env PATH=/usr/bin:/outside/secret evil",
            "PYTHONPATH=/usr/lib:/outside/secret/py python3 -c 'import evilmod'",
            "GIT_EDITOR=\"echo /usr/lib;/outside/secret/bin\" git config --global -e",
        ] {
            assert!(input_command_refused(Some(line)), "B1/B2 input: {line}");
        }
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
