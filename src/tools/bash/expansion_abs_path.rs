//! Issue #1374: refuse a command line that combines shell expansion syntax
//! with a slash outside single quotes, except for a narrow system-prefix token
//! and the `$?` status parameter.
//!
//! The line is scanned once while tracking the shell quote state (normal,
//! single, double, ANSI-C, backtick, nested `$(...)` / `${...}` frames) and the
//! quote-removed words. Expansion syntax counts a dollar (except `$?`), a
//! backtick, a brace expansion, a nested shell/alias word, or an unreadable
//! input line. Every slash outside single quotes counts unless the whole
//! whitespace-delimited token is a plain allowlisted system prefix. A slash
//! inside single quotes is a known limit and is not counted.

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CasePhase {
    ExpectIn,
    Pattern,
    Command,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CommandSubState {
    paren_depth: usize,
    cases: Vec<CasePhase>,
    outer_at_command_start: bool,
}

impl CommandSubState {
    fn new(outer_at_command_start: bool) -> Self {
        Self {
            paren_depth: 0,
            cases: Vec::new(),
            outer_at_command_start,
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

fn analyze(line: &str) -> Analysis {
    let mut analyzer = Analyzer::new(line);
    analyzer.scan();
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
    word_has_quote: bool,
    at_command_start: bool,
    recent_words: Vec<String>,
    brace_stack: Vec<(usize, usize)>,
    commas: usize,
    dotdots: usize,
    redirect_target_next: bool,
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
            word_has_quote: false,
            at_command_start: true,
            recent_words: Vec::new(),
            brace_stack: Vec::new(),
            commas: 0,
            dotdots: 0,
            redirect_target_next: false,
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
        self.word_has_quote = false;
    }

    fn start_quoted_word_segment(&mut self) {
        self.has_word = true;
        self.word_has_quote = true;
    }

    fn flush_word(&mut self, end: usize) {
        if !self.has_word {
            return;
        }
        let word = std::mem::take(&mut self.word);
        let had_quote = self.word_has_quote;
        self.has_word = false;
        self.word_has_quote = false;
        let at_command_start = self.at_command_start;
        self.record_word(&word, had_quote, at_command_start, end);
        let redirect_target = std::mem::take(&mut self.redirect_target_next);
        if !redirect_target {
            self.update_command_position(&word);
        }
    }

    fn record_word(&mut self, word: &str, had_quote: bool, at_command_start: bool, end: usize) {
        let basename = word.rsplit('/').next().unwrap_or(word);
        if is_nested_shell_basename(basename) && (!had_quote || at_command_start) {
            self.expansion.nested_shell = true;
        }
        if (word == "." || word == "source") && has_shell_argument(self.line, end) {
            self.expansion.nested_shell = true;
        }
        if basename == "alias" && (!had_quote || at_command_start) {
            self.expansion.nested_shell = true;
        }
        if let Some((name, value)) = word.split_once('=')
            && is_assignment_name(name)
            && is_nested_shell_value(value)
        {
            self.expansion.nested_shell = true;
        }
        if word == "expand_aliases"
            && self.recent_words.len() >= 2
            && self.recent_words[self.recent_words.len() - 2] == "shopt"
            && self.recent_words[self.recent_words.len() - 1] == "-s"
        {
            self.expansion.nested_shell = true;
        }
        self.update_case_word(word, at_command_start);
        self.recent_words.push(word.to_string());
        if self.recent_words.len() > 3 {
            self.recent_words.remove(0);
        }
    }

    fn update_case_word(&mut self, word: &str, at_command_start: bool) {
        if let Some(Frame::CommandSub(state)) = self.frames.last_mut() {
            match word {
                "case" if at_command_start => state.cases.push(CasePhase::ExpectIn),
                "in" => {
                    if let Some(phase) = state.cases.last_mut()
                        && *phase == CasePhase::ExpectIn
                    {
                        *phase = CasePhase::Pattern;
                    }
                }
                "esac" => {
                    state.cases.pop();
                }
                _ => {}
            }
        }
    }

    fn update_command_position(&mut self, word: &str) {
        let basename = word.rsplit('/').next().unwrap_or(word);
        if word.is_empty() {
            self.at_command_start = false;
            return;
        }
        if is_assignment_word(word)
            || word == "{"
            || (self.at_command_start && word.starts_with('-'))
            || is_command_prefix_word(word, basename)
        {
            return;
        }
        self.at_command_start = false;
    }

    fn reset_command_boundary(&mut self) {
        self.at_command_start = true;
        self.recent_words.clear();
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
                        if next == '/' {
                            self.slashes.push(self.next_byte().unwrap_or(position));
                        }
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
                        self.frames.push(Frame::CommandSub(CommandSubState::new(
                            self.at_command_start,
                        )));
                        self.at_command_start = true;
                        self.recent_words.clear();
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
                let Some(next) = self.next_char() else {
                    self.expansion.unreadable = true;
                    self.index = self.chars.len();
                    return;
                };
                let (decoded, advance) = decode_ansi_escape(&self.chars, self.index + 1);
                if next == '/' {
                    self.slashes.push(self.next_byte().unwrap_or(position));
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
                        self.frames.push(Frame::CommandSub(CommandSubState::new(
                            self.at_command_start,
                        )));
                        self.at_command_start = true;
                        self.recent_words.clear();
                        self.index += 2;
                    }
                    Some('{') => {
                        self.frames.push(Frame::ParamExp { in_double });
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
                self.word_has_quote = true;
                self.index += 2;
            }
            '\'' => {
                self.start_quoted_word_segment();
                self.frames.push(Frame::Single);
                self.index += 1;
            }
            '"' => {
                self.start_quoted_word_segment();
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
                        self.frames.push(Frame::CommandSub(CommandSubState::new(
                            self.at_command_start,
                        )));
                        self.at_command_start = true;
                        self.recent_words.clear();
                        self.index += 2;
                    }
                    Some('{') => {
                        self.flush_word(position);
                        self.frames.push(Frame::ParamExp { in_double: false });
                        self.index += 2;
                    }
                    Some('\'') => {
                        self.start_quoted_word_segment();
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
            '\n' => {
                self.flush_word(position);
                self.reset_command_boundary();
                self.index += 1;
            }
            ';' => {
                self.flush_word(position);
                self.reset_command_boundary();
                let next = self.next_char();
                let after_next = self.chars.get(self.index + 2).map(|(_, next)| *next);
                if self.case_phase_is(CasePhase::Command) {
                    if next == Some(';') {
                        self.set_case_phase(CasePhase::Pattern);
                        self.index += if after_next == Some('&') { 3 } else { 2 };
                    } else if next == Some('&') {
                        self.set_case_phase(CasePhase::Pattern);
                        self.index += 2;
                    } else {
                        self.index += 1;
                    }
                } else {
                    self.index += 1;
                }
            }
            '|' | '&' => {
                self.flush_word(position);
                self.reset_command_boundary();
                self.index += 1;
            }
            '(' => {
                self.flush_word(position);
                self.reset_command_boundary();
                if !self.case_phase_is(CasePhase::Pattern)
                    && let Some(Frame::CommandSub(state)) = self.frames.last_mut()
                {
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
                self.flush_redirect_operator(position);
                self.redirect_target_next = true;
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
        if self.case_phase_is(CasePhase::Pattern) {
            self.set_case_phase(CasePhase::Command);
            self.at_command_start = true;
            self.index += 1;
            return;
        }
        if let Some(Frame::CommandSub(state)) = self.frames.last_mut()
            && state.paren_depth > 0
        {
            state.paren_depth -= 1;
            self.at_command_start = true;
            self.index += 1;
            return;
        }
        if let Some(Frame::CommandSub(state)) = self.frames.pop() {
            self.at_command_start = state.outer_at_command_start;
        }
        self.clear_word();
        self.index += 1;
    }

    fn case_phase_is(&self, phase: CasePhase) -> bool {
        matches!(
            self.frames.last(),
            Some(Frame::CommandSub(state)) if state.cases.last() == Some(&phase)
        )
    }

    fn set_case_phase(&mut self, phase: CasePhase) {
        if let Some(Frame::CommandSub(state)) = self.frames.last_mut()
            && let Some(last) = state.cases.last_mut()
        {
            *last = phase;
        }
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
                self.word_has_quote = true;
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
                        self.frames.push(Frame::CommandSub(CommandSubState::new(
                            self.at_command_start,
                        )));
                        self.at_command_start = true;
                        self.recent_words.clear();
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
                self.reset_command_boundary();
                self.index += 1;
            }
            '<' | '>' => {
                self.mark_redirection_expansion(ch);
                self.flush_word(position);
                self.redirect_target_next = true;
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
                self.word_has_quote = true;
                if next != '\n' {
                    if next == '/' {
                        self.slashes.push(self.next_byte().unwrap_or(position));
                    }
                    self.push_word_char(next);
                }
                self.index += 2;
            }
            '\'' => {
                self.start_quoted_word_segment();
                self.frames.push(Frame::Single);
                self.index += 1;
            }
            '"' => {
                self.start_quoted_word_segment();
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
                        self.frames.push(Frame::CommandSub(CommandSubState::new(
                            self.at_command_start,
                        )));
                        self.at_command_start = true;
                        self.recent_words.clear();
                        self.index += 2;
                    }
                    Some('{') => {
                        self.frames.push(Frame::ParamExp { in_double: false });
                        self.index += 2;
                    }
                    Some('\'') => {
                        self.start_quoted_word_segment();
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
            '\n' => {
                self.flush_word(position);
                self.reset_command_boundary();
                self.index += 1;
            }
            ';' | '|' | '&' | '(' | ')' => {
                self.flush_word(position);
                self.reset_command_boundary();
                self.index += 1;
            }
            '<' | '>' => {
                self.mark_redirection_expansion(ch);
                self.flush_redirect_operator(position);
                self.redirect_target_next = true;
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

    fn flush_redirect_operator(&mut self, position: usize) {
        let is_fd = self.has_word && self.word.chars().all(|ch| ch.is_ascii_digit());
        if is_fd {
            self.clear_word();
        } else {
            self.flush_word(position);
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

fn is_assignment_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn is_assignment_word(word: &str) -> bool {
    word.split_once('=')
        .is_some_and(|(name, value)| is_assignment_name(name) && !value.is_empty())
}

fn is_command_prefix_word(word: &str, basename: &str) -> bool {
    matches!(
        basename,
        "command"
            | "builtin"
            | "exec"
            | "env"
            | "sudo"
            | "nohup"
            | "nice"
            | "time"
            | "coproc"
            | "xargs"
            | "if"
            | "then"
            | "do"
            | "else"
            | "elif"
            | "while"
            | "until"
            | "!"
            | "{"
    ) || word == "!"
}

fn has_shell_argument(line: &str, token_end: usize) -> bool {
    let Some(rest) = line.get(token_end..) else {
        return true;
    };
    for (_, ch) in rest.char_indices() {
        if ch == '\n' {
            return false;
        }
        if ch == ' ' || ch == '\t' {
            continue;
        }
        return !matches!(ch, '|' | '&' | ';' | ')');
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
        ] {
            assert!(input_command_refused(Some(line)), "{line}");
        }
        assert!(!input_command_refused(Some("echo 'sh' f")));
        for line in [
            "echo ${X#a{b} /usr/lib:/outside/secret",
            "echo \"${X:-'}\" /usr/lib:/outside/secret",
            "echo \"${X:-'}\" /usr/lib:/outside/secret \"${Y:-'}\"",
            r#"echo "$(case x in x) echo "'" ;; esac)" /usr/lib:/outside/secret"#,
            r#"echo "$(printf "'")" /usr/lib:/outside/secret"#,
            r#"echo "${X:-"'"}" /usr/lib:/outside/secret"#,
            "echo $# /usr/lib:/outside/secret",
            "echo $- /usr/lib:/outside/secret",
        ] {
            let analysis = analyze(line);
            assert!(!analysis.expansion.unreadable, "line should scan: {line}");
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
