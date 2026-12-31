//! Reader for container Bash commands: words, operators, `$( )` parts, the
//! readable grammar, and the folders a command can run in.
//!
//! The lexer keeps going over forms that are not readable and marks them, so
//! the checks that do not need a readable command use the same words.

use std::path::{Path, PathBuf};

use super::paths;

const MAX_DEPTH: usize = 12;
const MAX_FOLDERS: usize = 16;
const SHELLS: &[&str] = &[
    "sh", "bash", "dash", "zsh", "ksh", "ash", "fish", "csh", "tcsh", "mksh", "rbash", "pwsh",
];
/// Programs that start a shell or run text.
const TEXT_RUNNERS: &[&str] = &[
    "su", "at", "batch", "parallel", "ssh", "chroot", "nsenter", "unshare", "script", "watch",
    "crontab",
];
/// Programs that may read a pipe: they treat it as text or as an archive.
const PIPE_READERS: &[&str] = &[
    "cat", "head", "tail", "wc", "grep", "egrep", "fgrep", "sort", "uniq", "cut", "tr", "tee",
    "sed", "awk", "jq", "column", "nl", "rev", "tac", "fold", "paste", "comm", "diff", "cmp",
    "less", "more", "gzip", "gunzip", "zcat", "xz", "base64", "md5sum", "od", "xxd", "true", "tar",
    "gpg",
];
/// Programs that take the word `xargs` as text.
const NAME_READERS: &[&str] = &[
    "which", "type", "man", "echo", "printf", "grep", "egrep", "fgrep",
];
const PATTERN_PROGRAMS: &[&str] = &[
    "ls", "cat", "head", "tail", "wc", "file", "stat", "du", "grep",
];
/// Words that end the reading when they stand where a command starts.
const UNREADABLE_COMMANDS: &[&str] = &[
    "!", "[[", "{", "}", "if", "then", "else", "elif", "fi", "for", "while", "until", "do", "done",
    "case", "esac", "function", "command", "chdir", "builtin", "coproc", "select", "pushd", "popd",
    "declare", "typeset", "readonly", "local", "let", "getopts", "mapfile", "hash", "enable",
    "eval", "source", ".", "exec", "trap", "alias", "set", "shopt", "export", "unset", "read",
];
const UNREADABLE_PROGRAMS: &[&str] = &["time", "ln", "xargs", "readarray"];

/// One shell word. `chars` keeps, for every character of the decoded text,
/// whether it was quoted.
#[derive(Debug, Clone, Default)]
pub(super) struct Word {
    pub(super) chars: Vec<(char, bool)>,
    pub(super) subs: Vec<Script>,
    pub(super) has_quotes: bool,
    /// The text holds the output of an expansion that is not in `chars`.
    pub(super) dynamic: bool,
    pub(super) unreadable: bool,
}

impl Word {
    pub(super) fn text(&self) -> String {
        self.chars.iter().map(|(ch, _)| ch).collect()
    }

    pub(super) fn is_option(&self) -> bool {
        self.chars.len() > 1 && self.chars[0].0 == '-'
    }

    pub(super) fn is_pattern(&self) -> bool {
        !matches!(self.chars.as_slice(), [('[', _)])
            && self
                .chars
                .iter()
                .any(|(ch, quoted)| !quoted && matches!(ch, '*' | '?' | '['))
    }

    /// Whether every unquoted `[` opens a set of plain characters and rising
    /// ranges. The other sets differ between the shells.
    fn has_plain_sets(&self) -> bool {
        let mut rest = self.chars.as_slice();
        while let Some(open) = rest.iter().position(|found| *found == ('[', false)) {
            rest = &rest[open + 1..];
            let Some(close) = rest.iter().position(|found| *found == (']', false)) else {
                return false;
            };
            let set = rest[..close].strip_prefix(&[('!', false)]);
            if !is_plain_set(set.unwrap_or(&rest[..close])) {
                return false;
            }
            rest = &rest[close + 1..];
        }
        true
    }

    /// The word with its quoted pattern characters escaped.
    pub(super) fn pattern_text(&self) -> String {
        let mut out = String::new();
        for (ch, quoted) in &self.chars {
            if *quoted && matches!(ch, '*' | '?' | '[' | ']' | '\\') {
                out.push('\\');
            }
            out.push(*ch);
        }
        out
    }

    /// `~` alone or before an unquoted `/`.
    pub(super) fn has_home_prefix(&self) -> bool {
        self.chars.first() == Some(&('~', false))
            && matches!(self.chars.get(1), None | Some(('/', false)))
    }

    /// Whether a shell given this word as text could run more than one word.
    pub(super) fn is_quoted_text(&self) -> bool {
        self.has_quotes
            && self
                .chars
                .iter()
                .any(|(ch, _)| ch.is_whitespace() || "<>|;&()'\"$`{}".contains(*ch))
    }

    fn is_assignment(&self) -> bool {
        let Some(equals) = self.chars.iter().position(|(ch, _)| *ch == '=') else {
            return false;
        };
        let name = &self.chars[..equals];
        let name = match name.last() {
            Some(('+', false)) => &name[..name.len() - 1],
            _ => name,
        };
        !name.is_empty()
            && !name[0].0.is_ascii_digit()
            && name
                .iter()
                .all(|(ch, quoted)| !quoted && (ch.is_ascii_alphanumeric() || *ch == '_'))
    }

    fn has_readable_tilde(&self) -> bool {
        self.chars.first() != Some(&('~', false))
            || self.has_home_prefix()
            || self.chars.get(1).is_some_and(|(_, quoted)| *quoted)
    }

    /// An option that carries a path-like value without `=`, or a path before it.
    fn is_unreadable_option(&self) -> bool {
        if !self.is_option() {
            return false;
        }
        let text = self.text();
        match text.split_once('=') {
            Some((name, _)) => name.contains('/') || text.contains('@'),
            // `-F:` or `-d:`
            None => match text.strip_suffix(':') {
                Some(rest) if !rest.starts_with("--") => rest,
                _ => text.as_str(),
            }
            .contains(['/', '~', '.', ':', '@']),
        }
    }
}

fn is_plain_set(mut set: &[(char, bool)]) -> bool {
    let plain = |ch: &char| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.');
    let kind = |ch: &char| (ch.is_ascii_digit(), ch.is_ascii_lowercase());
    let mut found = false;
    while let Some(((first, false), rest)) = set.split_first() {
        if !plain(first) {
            return false;
        }
        found = true;
        set = match rest {
            [('-', _), (last, false), rest @ ..]
                if plain(last) && kind(first) == kind(last) && first < last =>
            {
                rest
            }
            [('-', _), ..] => return false,
            _ => rest,
        };
    }
    found && set.is_empty()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Operator {
    And,
    Or,
    Next,
    Pipe,
}

#[derive(Debug, Clone, Default)]
pub(super) struct Simple {
    pub(super) words: Vec<Word>,
    /// The targets of its redirects.
    pub(super) redirects: Vec<Word>,
}

#[derive(Debug, Clone)]
pub(super) enum Item {
    Command(Simple),
    Group(Script),
    Operator(Operator),
}

#[derive(Debug, Clone, Default)]
pub(super) struct Script {
    pub(super) items: Vec<Item>,
    /// Heredoc and here-string bodies.
    pub(super) bodies: Vec<String>,
    /// Only tokens of the readable grammar were used.
    tokens_readable: bool,
}

/// The text cannot be split into words at all.
#[derive(Debug)]
pub(super) struct Unlexable;

pub(super) fn lex(text: &str) -> Result<Script, Unlexable> {
    lex_at_depth(text, 0)
}

fn lex_at_depth(text: &str, depth: usize) -> Result<Script, Unlexable> {
    let mut lexer = Lexer {
        chars: text.chars().collect(),
        pos: 0,
        depth,
    };
    lexer.script(false)
}

struct Lexer {
    chars: Vec<char>,
    pos: usize,
    depth: usize,
}

#[derive(Default)]
struct Builder {
    script: Script,
    current: Simple,
    /// Delimiters of the heredocs whose bodies follow.
    heredocs: Vec<String>,
}

impl Builder {
    fn flush(&mut self) {
        if !self.current.words.is_empty() || !self.current.redirects.is_empty() {
            let command = std::mem::take(&mut self.current);
            self.script.items.push(Item::Command(command));
        }
    }

    fn operator(&mut self, operator: Operator) {
        self.flush();
        self.script.items.push(Item::Operator(operator));
    }

    fn unreadable(&mut self) {
        self.script.tokens_readable = false;
    }
}

impl Lexer {
    fn peek(&self, offset: usize) -> Option<char> {
        self.chars.get(self.pos + offset).copied()
    }

    fn script(&mut self, closed_by_paren: bool) -> Result<Script, Unlexable> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(Unlexable);
        }
        let mut out = Builder::default();
        out.script.tokens_readable = true;
        loop {
            let Some(ch) = self.peek(0) else {
                if closed_by_paren {
                    return Err(Unlexable);
                }
                break;
            };
            match ch {
                ' ' | '\t' => self.pos += 1,
                // A continued line: both characters go, and no word starts.
                '\\' if self.peek(1) == Some('\n') => self.pos += 2,
                '\n' => {
                    self.pos += 1;
                    // A newline after an operator continues the list.
                    out.flush();
                    if !matches!(
                        out.script.items.last(),
                        Some(Item::Operator(
                            Operator::And | Operator::Or | Operator::Pipe
                        ))
                    ) {
                        out.operator(Operator::Next);
                    }
                    self.heredoc_bodies(&mut out);
                }
                '#' => {
                    out.unreadable();
                    while self.peek(0).is_some_and(|ch| ch != '\n') {
                        self.pos += 1;
                    }
                }
                '&' if self.peek(1) == Some('&') => {
                    self.pos += 2;
                    out.operator(Operator::And);
                }
                '&' if self.peek(1) == Some('>') => {
                    self.pos += 1;
                    out.unreadable();
                }
                '&' => {
                    self.pos += 1;
                    out.unreadable();
                    out.operator(Operator::Next);
                }
                '|' if self.peek(1) == Some('|') => {
                    self.pos += 2;
                    out.operator(Operator::Or);
                }
                '|' => {
                    self.pos += 1;
                    if self.peek(0) == Some('&') {
                        self.pos += 1;
                        out.unreadable();
                    }
                    out.operator(Operator::Pipe);
                }
                ';' => {
                    self.pos += 1;
                    out.flush();
                    let after_command = matches!(out.script.items.last(), Some(Item::Command(_)));
                    if !after_command || matches!(self.peek(0), Some(';' | '&')) {
                        out.unreadable();
                    }
                    out.operator(Operator::Next);
                }
                '(' => {
                    self.pos += 1;
                    out.unreadable();
                    out.flush();
                    let group = self.script(true)?;
                    self.depth -= 1;
                    out.script.items.push(Item::Group(group));
                }
                ')' if closed_by_paren => {
                    self.pos += 1;
                    break;
                }
                ')' => {
                    self.pos += 1;
                    out.unreadable();
                    out.operator(Operator::Next);
                }
                '<' => self.input_redirect(&mut out)?,
                '>' => self.output_redirect(&mut out, None)?,
                _ => {
                    if let Some(fd) = self.descriptor() {
                        match self.peek(0) {
                            Some('>') => self.output_redirect(&mut out, Some(&fd))?,
                            _ => self.input_redirect(&mut out)?,
                        }
                    } else {
                        let word = self.word()?;
                        out.current.words.push(word);
                    }
                }
            }
        }
        out.flush();
        Ok(out.script)
    }

    /// Digits directly before `<` or `>`.
    fn descriptor(&mut self) -> Option<String> {
        let digits: String = self.chars[self.pos..]
            .iter()
            .take_while(|ch| ch.is_ascii_digit())
            .collect();
        if digits.is_empty() || !matches!(self.peek(digits.len()), Some('<' | '>')) {
            return None;
        }
        self.pos += digits.len();
        Some(digits)
    }

    fn target(&mut self) -> Result<Word, Unlexable> {
        loop {
            self.pos += match (self.peek(0), self.peek(1)) {
                (Some(' ' | '\t'), _) => 1,
                (Some('\\'), Some('\n')) => 2,
                _ => break,
            };
        }
        let word = self.word()?;
        if word.chars.is_empty() && !word.has_quotes && !word.dynamic {
            return Err(Unlexable);
        }
        Ok(word)
    }

    fn input_redirect(&mut self, out: &mut Builder) -> Result<(), Unlexable> {
        out.unreadable();
        self.pos += 1;
        match self.peek(0) {
            // A substituted process is not read at all.
            Some('(') => Err(Unlexable),
            Some('<') if self.peek(1) == Some('<') => {
                self.pos += 2;
                let body = self.target()?;
                out.script.bodies.push(body.text());
                out.current
                    .words
                    .extend((!body.subs.is_empty()).then_some(body));
                Ok(())
            }
            Some('<') => {
                self.pos += 1;
                if self.peek(0) == Some('-') {
                    self.pos += 1;
                }
                let delimiter = self.target()?.text();
                out.heredocs.push(delimiter);
                Ok(())
            }
            next => {
                if matches!(next, Some('&' | '>')) {
                    self.pos += 1;
                }
                let target = self.target()?;
                out.current.redirects.push(target);
                Ok(())
            }
        }
    }

    fn output_redirect(&mut self, out: &mut Builder, fd: Option<&str>) -> Result<(), Unlexable> {
        self.pos += 1;
        if !matches!(fd, None | Some("1" | "2")) {
            out.unreadable();
        }
        match self.peek(0) {
            Some('(') => return Err(Unlexable),
            Some('&') => {
                self.pos += 1;
                let target = self.target()?;
                let duplicate = matches!(
                    (fd, target.text().as_str()),
                    (None | Some("1"), "2") | (Some("2"), "1")
                );
                if !duplicate || target.has_quotes || target.unreadable {
                    out.unreadable();
                    out.current.redirects.push(target);
                }
                return Ok(());
            }
            Some('>') => self.pos += 1,
            Some('|') => {
                self.pos += 1;
                out.unreadable();
            }
            _ => {}
        }
        let target = self.target()?;
        out.current.redirects.push(target);
        Ok(())
    }

    fn heredoc_bodies(&mut self, out: &mut Builder) {
        for delimiter in std::mem::take(&mut out.heredocs) {
            let mut body = String::new();
            while self.pos < self.chars.len() {
                let rest = &self.chars[self.pos..];
                let end = rest.iter().position(|ch| *ch == '\n');
                let line: String = rest[..end.unwrap_or(rest.len())].iter().collect();
                self.pos += end.map_or(rest.len(), |end| end + 1);
                if line.trim_start_matches('\t') == delimiter {
                    break;
                }
                body.push_str(&line);
                body.push('\n');
            }
            out.script.bodies.push(body);
        }
    }

    fn word(&mut self) -> Result<Word, Unlexable> {
        let mut word = Word::default();
        while let Some(ch) = self.peek(0) {
            match ch {
                ' ' | '\t' | '\n' | '&' | '|' | ';' | '(' | ')' | '<' | '>' => break,
                '\'' => {
                    self.pos += 1;
                    self.single_quoted(&mut word)?;
                }
                '"' => {
                    self.pos += 1;
                    self.double_quoted(&mut word)?;
                }
                '\\' => {
                    if self.peek(1) == Some('\n') {
                        self.pos += 2;
                        continue;
                    }
                    word.unreadable = true;
                    word.chars.push((self.peek(1).unwrap_or('\\'), true));
                    self.pos = (self.pos + 2).min(self.chars.len());
                }
                '$' => self.dollar(&mut word, false)?,
                '`' => self.backtick(&mut word)?,
                _ => {
                    word.unreadable |= matches!(ch, '{' | '}');
                    word.chars.push((ch, false));
                    self.pos += 1;
                }
            }
        }
        Ok(word)
    }

    fn single_quoted(&mut self, word: &mut Word) -> Result<(), Unlexable> {
        word.has_quotes = true;
        loop {
            let ch = self.peek(0).ok_or(Unlexable)?;
            self.pos += 1;
            if ch == '\'' {
                return Ok(());
            }
            word.chars.push((ch, true));
        }
    }

    fn double_quoted(&mut self, word: &mut Word) -> Result<(), Unlexable> {
        word.has_quotes = true;
        loop {
            match self.peek(0).ok_or(Unlexable)? {
                '"' => {
                    self.pos += 1;
                    return Ok(());
                }
                '\\' => {
                    let next = self.peek(1).ok_or(Unlexable)?;
                    match next {
                        '\n' => {}
                        '$' | '`' | '"' | '\\' => word.chars.push((next, true)),
                        _ => word.chars.extend([('\\', true), (next, true)]),
                    }
                    self.pos += 2;
                }
                '$' => self.dollar(word, true)?,
                '`' => self.backtick(word)?,
                ch => {
                    word.chars.push((ch, true));
                    self.pos += 1;
                }
            }
        }
    }

    fn dollar(&mut self, word: &mut Word, in_quotes: bool) -> Result<(), Unlexable> {
        let next = self.peek(1);
        if next == Some('?') {
            self.pos += 2;
            word.dynamic = true;
            return Ok(());
        }
        if next == Some('(') {
            self.pos += 2;
            word.unreadable |= in_quotes || self.peek(0) == Some('(');
            word.dynamic = true;
            let script = self.script(true)?;
            self.depth -= 1;
            word.subs.push(script);
            return Ok(());
        }
        word.unreadable = true;
        self.pos += 1;
        match next {
            Some('{') => {
                word.dynamic = true;
                while self.peek(0).ok_or(Unlexable)? != '}' {
                    self.pos += 1;
                }
                self.pos += 1;
                Ok(())
            }
            // Its escapes can end the quotes elsewhere than the reader would.
            Some('\'') if !in_quotes => Err(Unlexable),
            // The quoted part is read next, as ordinary quoted text.
            Some('"') if !in_quotes => Ok(()),
            Some(ch) if ch.is_ascii_alphabetic() || ch == '_' => {
                word.dynamic = true;
                while self
                    .peek(0)
                    .is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_')
                {
                    self.pos += 1;
                }
                Ok(())
            }
            Some(ch) if ch.is_ascii_digit() || "@*#!-$".contains(ch) => {
                word.dynamic = true;
                self.pos += 1;
                Ok(())
            }
            _ => {
                word.chars.push(('$', true));
                Ok(())
            }
        }
    }

    fn backtick(&mut self, word: &mut Word) -> Result<(), Unlexable> {
        word.unreadable = true;
        word.dynamic = true;
        self.pos += 1;
        let mut inner = String::new();
        loop {
            let ch = self.peek(0).ok_or(Unlexable)?;
            self.pos += 1;
            match ch {
                '`' => break,
                '\\' if matches!(self.peek(0), Some('`' | '\\' | '$')) => {
                    inner.extend(self.peek(0));
                    self.pos += 1;
                }
                _ => inner.push(ch),
            }
        }
        word.subs.push(lex_at_depth(&inner, self.depth)?);
        Ok(())
    }
}

pub(super) fn base_name(text: &str) -> &str {
    text.rsplit('/').next().unwrap_or(text)
}

pub(super) fn is_shell_name(text: &str) -> bool {
    SHELLS.contains(&base_name(text))
}

pub(super) fn is_shell(word: &Word) -> bool {
    is_shell_name(&word.text())
}

/// The program of a simple command after its wrappers.
pub(super) struct Invocation<'a> {
    pub(super) program: &'a Word,
    pub(super) name: String,
    pub(super) args: &'a [Word],
    /// Operands and assignments of the wrappers.
    pub(super) wrapper_words: Vec<&'a Word>,
    wrappers_readable: bool,
}

/// Options without a value, options with a value, and operands of a wrapper.
fn wrapper(name: &str) -> Option<(&'static [&'static str], &'static [&'static str], usize)> {
    Some(match name {
        // Its options are skipped, but they make the command not readable.
        "env" => (&[], &["-u", "-C", "--chdir"], 0),
        "nice" => (&[], &["-n"], 0),
        "timeout" => (&[], &["-s", "-k"], 1),
        "flock" => (&["-n"], &["-w"], 1),
        "nohup" | "setsid" | "stdbuf" | "ionice" | "busybox" | "sudo" => (&[], &[], 0),
        _ => return None,
    })
}

/// The first word after shell keywords and assignments.
pub(super) fn first_program(words: &[Word]) -> Option<usize> {
    const KEYWORDS: &[&str] = &[
        "!", "{", "if", "then", "else", "elif", "while", "until", "do", "time", "command",
        "builtin", "exec",
    ];
    words
        .iter()
        .position(|word| !word.is_assignment() && !KEYWORDS.contains(&word.text().as_str()))
}

/// Skip shell keywords, assignments and wrappers in front of the program.
pub(super) fn invocation(words: &[Word]) -> Option<Invocation<'_>> {
    let start = first_program(words)?;
    let mut out = Invocation {
        program: &words[start],
        name: base_name(&words[start].text()).to_string(),
        args: &words[start + 1..],
        wrapper_words: Vec::new(),
        wrappers_readable: true,
    };
    while let Some((flags, valued, operands)) = wrapper(&out.name) {
        let mut index = 0usize;
        let mut operands_left = operands;
        if out.program.text().contains('/') {
            out.wrapper_words.push(out.program);
        }
        out.wrappers_readable &= out.name != "sudo";
        while let Some(word) = out.args.get(index) {
            let text = word.text();
            if word.is_option() || text == "-" {
                let (name, joined) = match text.split_once('=') {
                    Some((name, _)) if name.starts_with("--") => (name, true),
                    _ => (text.as_str(), false),
                };
                let takes_value = valued.contains(&name);
                if out.name == "env" || !takes_value && !flags.contains(&name) {
                    out.wrappers_readable = false;
                }
                let value = if joined {
                    Some(word)
                } else {
                    out.args.get(index + 1)
                };
                if takes_value && let Some(value) = value {
                    out.wrapper_words.push(value);
                }
                index += if takes_value && !joined { 2 } else { 1 };
            } else if out.name == "env" && word.chars.iter().any(|(ch, _)| *ch == '=') {
                out.wrapper_words.push(word);
                index += 1;
            } else if operands_left > 0 {
                operands_left -= 1;
                out.wrapper_words.push(word);
                index += 1;
            } else {
                break;
            }
        }
        let Some(program) = out.args.get(index) else {
            break;
        };
        out.program = program;
        out.name = base_name(&program.text()).to_string();
        out.args = &out.args[index + 1..];
    }
    Some(out)
}

/// Whether one of the words hands quoted text to a shell or another program.
pub(super) fn has_receiver(words: &[Word]) -> bool {
    let names = |name: &str| words.iter().any(|word| base_name(&word.text()) == name);
    ["flock", "eval", "trap"]
        .iter()
        .chain(TEXT_RUNNERS)
        .any(|name| names(name))
        || names("env") && words.iter().any(|word| split_string(word).is_some())
        || names("docker") && names("exec")
}

/// The text that is joined to `-S` or `--split-string` of `env`.
pub(super) fn split_string(word: &Word) -> Option<String> {
    let text = word.text();
    let joined = match text.strip_prefix("--split-string") {
        Some(rest) => rest.trim_start_matches('='),
        None if text.starts_with('-') && !text.starts_with("--") => text.split_once('S')?.1,
        None => return None,
    };
    Some(joined.to_string())
}

/// Whether every token and program form of the command is in the readable
/// grammar.
pub(super) fn is_readable(script: &Script) -> bool {
    if !tokens_are_readable(script) {
        return false;
    }
    let mut needs_command = true;
    let mut after_command = false;
    let mut after_pipe = false;
    let mut commands = 0usize;
    for item in &script.items {
        match item {
            Item::Group(_) => return false,
            Item::Operator(Operator::Next) => {
                if needs_command && commands > 0 {
                    return false;
                }
                after_command = false;
            }
            Item::Operator(operator) => {
                if !after_command {
                    return false;
                }
                after_pipe = *operator == Operator::Pipe;
                needs_command = true;
                after_command = false;
            }
            Item::Command(simple) => {
                if after_command
                    || !simple_is_readable(simple)
                    || std::mem::take(&mut after_pipe) && !reads_pipe(simple)
                {
                    return false;
                }
                needs_command = false;
                after_command = true;
                commands += 1;
            }
        }
    }
    !needs_command
}

/// Whether a stage of a pipe reads it as text or as an archive.
pub(super) fn reads_as_stage(simple: &Simple) -> bool {
    simple_is_readable(simple) && reads_pipe(simple)
}

/// Whether only tokens of the readable grammar were used, and no heredoc.
pub(super) fn tokens_are_readable(script: &Script) -> bool {
    script.tokens_readable && script.bodies.is_empty()
}

/// A readable word whose text is what the program gets.
pub(super) fn is_literal(word: &Word) -> bool {
    word_is_readable(word)
        && word.subs.is_empty()
        && !word.dynamic
        && !word.is_pattern()
        && !word.is_quoted_text()
}

fn reads_pipe(simple: &Simple) -> bool {
    invocation(&simple.words).is_some_and(|command| {
        let program = command.program.text();
        program == "sha256sum" || PIPE_READERS.contains(&program.as_str())
    })
}

pub(super) fn simple_is_readable(simple: &Simple) -> bool {
    let words = &simple.words;
    if simple
        .redirects
        .iter()
        .any(|target| !word_is_readable(target) || target.is_pattern())
        || !words.iter().all(word_is_readable)
    {
        return false;
    }
    let Some(first) = words.first() else {
        return true;
    };
    if first.text() == "command" {
        return shows_programs(words);
    }
    if first.is_assignment() || words.iter().any(is_shell) {
        return false;
    }
    let Some(command) = invocation(words) else {
        return false;
    };
    let program = command.program.text();
    if !command.wrappers_readable
        || [first.text(), program.clone()].iter().any(|text| {
            UNREADABLE_COMMANDS.contains(&text.as_str())
                || UNREADABLE_PROGRAMS.contains(&base_name(text))
        })
    {
        return false;
    }
    if command.program.is_pattern() || command.wrapper_words.iter().any(|word| word.is_pattern()) {
        return false;
    }
    let name = command.name.as_str();
    if TEXT_RUNNERS.contains(&name)
        || !NAME_READERS.contains(&name)
            && words.iter().any(|word| base_name(&word.text()) == "xargs")
    {
        return false;
    }
    let patterns_allowed = PATTERN_PROGRAMS.contains(&name);
    for word in command.args {
        if word.is_unreadable_option()
            || word.is_pattern()
                && (!patterns_allowed || word.is_option() || !word.has_plain_sets())
        {
            return false;
        }
    }
    program_form_is_readable(&command)
}

/// `command -v NAME ..` or `command -V NAME ..`.
fn shows_programs(words: &[Word]) -> bool {
    let is_name = |word: &Word| !word.is_option() && !word.is_pattern() && !word.dynamic;
    match words {
        [_, option, names @ ..] => {
            matches!(option.text().as_str(), "-v" | "-V")
                && !names.is_empty()
                && names.iter().all(is_name)
        }
        _ => false,
    }
}

fn word_is_readable(word: &Word) -> bool {
    !word.unreadable && word.has_readable_tilde() && word.subs.iter().all(is_readable)
}

/// Whether a short option, alone or in a bundle, has one of the letters.
pub(super) fn has_short_option(args: &[Word], letters: &str) -> bool {
    args.iter().any(|word| {
        let text = word.text();
        word.is_option() && !text.starts_with("--") && text.contains(|ch| letters.contains(ch))
    })
}

fn program_form_is_readable(command: &Invocation<'_>) -> bool {
    let args = command.args;
    let has_word = |text: &str| args.iter().any(|word| word.text() == text);
    match command.name.as_str() {
        "cd" => match args {
            [] => true,
            [target] => !target.is_option() && target.text() != "-" && !target.is_pattern(),
            _ => false,
        },
        "printf" => !args
            .first()
            .is_some_and(|word| word.text().starts_with("-v")),
        "mount" | "umount" => args.is_empty(),
        "sed" | "gsed" | "awk" | "gawk" | "mawk" | "nawk" | "jq" => {
            // A program that is joined to its option, or from standard input.
            let texts: Vec<String> = args.iter().map(Word::text).collect();
            let is_input =
                |text: &String| matches!(text.rsplit('=').next(), Some("-" | "/dev/stdin"));
            let from_file =
                |text: &String| ["-f", "-E"].contains(&text.as_str()) || text.starts_with("--e");
            let joined = |word: &Word| {
                word.chars.len() > 2 && has_short_option(std::slice::from_ref(word), "efE")
            };
            !(args.iter().any(joined) || texts.iter().any(from_file) && texts.iter().any(is_input))
        }
        "cp" | "mv" | "unzip" | "install" | "find" => !has_word("--"),
        "ruby" => !has_short_option(args, "e"),
        "php" => !has_short_option(args, "r"),
        "node" | "nodejs" => !has_short_option(args, "p"),
        "perl" => !has_short_option(args, "E"),
        "du" => {
            let depth = |word: &&Word| {
                word.text().starts_with("--m") || has_short_option(std::slice::from_ref(*word), "d")
            };
            args.iter().filter(depth).count() <= 1
        }
        _ => true,
    }
}

/// A folder as the shell spells it, and the folder it resolves to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Folder {
    pub(super) spelled: PathBuf,
    pub(super) resolved: PathBuf,
}

impl Folder {
    pub(super) fn new(path: &Path) -> Self {
        let spelled = paths::normalize_absolute(path);
        let resolved = paths::resolve_nearest_existing(&spelled);
        Self { spelled, resolved }
    }

    pub(super) fn enter(&self, target: &str) -> Self {
        Self::new(&self.spelled.join(target))
    }
}

/// The text of a word with its home prefix replaced.
pub(super) fn expand_home(word: &Word, home: &Path) -> String {
    let text = word.text();
    if word.has_home_prefix() && !home.as_os_str().is_empty() {
        return format!("{}{}", home.display(), &text[1..]);
    }
    text
}

fn union(mut left: Vec<Folder>, right: &[Folder]) -> Vec<Folder> {
    for folder in right {
        if !left.contains(folder) {
            left.push(folder.clone());
        }
    }
    left
}

/// Visits every simple command with the folders it can run in.
pub(super) struct Walk<'a, F> {
    pub(super) home: &'a Path,
    pub(super) visit: F,
    /// More folders were possible than the reader follows.
    pub(super) overflow: bool,
}

impl<F, E> Walk<'_, F>
where
    F: FnMut(&Simple, &[Folder]) -> Result<(), E>,
{
    pub(super) fn run(&mut self, script: &Script, start: &[Folder]) -> Result<(), E> {
        // Where the next command starts, and where the list so far succeeded or
        // failed; `lead` is the operator in front of the current pipeline.
        let mut current = start.to_vec();
        let mut success = current.clone();
        let mut failure: Vec<Folder> = Vec::new();
        let mut lead = Operator::Next;
        for (index, item) in script.items.iter().enumerate() {
            let entered = match item {
                Item::Operator(operator) => {
                    match operator {
                        Operator::And => current = success.clone(),
                        Operator::Or => current = failure.clone(),
                        Operator::Next => current = union(success.clone(), &failure),
                        Operator::Pipe => continue,
                    }
                    lead = *operator;
                    self.cap(&mut current);
                    continue;
                }
                Item::Group(group) => {
                    self.run(group, &current)?;
                    None
                }
                Item::Command(simple) => {
                    (self.visit)(simple, &current)?;
                    let piped = [index.checked_sub(1), Some(index + 1)]
                        .into_iter()
                        .flatten()
                        .filter_map(|near| script.items.get(near))
                        .any(|near| matches!(near, Item::Operator(Operator::Pipe)));
                    if piped {
                        None
                    } else {
                        self.entered(simple, &current)
                    }
                }
            };
            let entered = entered.unwrap_or_else(|| current.clone());
            (success, failure) = match lead {
                Operator::And => (entered, union(failure, &current)),
                Operator::Or => (union(success, &entered), current.clone()),
                Operator::Next | Operator::Pipe => (entered, current.clone()),
            };
        }
        Ok(())
    }

    fn cap(&mut self, folders: &mut Vec<Folder>) {
        if folders.len() > MAX_FOLDERS {
            self.overflow = true;
            folders.truncate(MAX_FOLDERS);
        }
    }

    fn entered(&self, simple: &Simple, current: &[Folder]) -> Option<Vec<Folder>> {
        let words = &simple.words;
        let start = first_program(words)?;
        if words[start].text() != "cd" {
            return None;
        }
        let Some(target) = words[start + 1..].iter().find(|word| !word.is_option()) else {
            return Some(vec![Folder::new(self.home)]);
        };
        if target.dynamic || target.text() == "-" {
            // The folder is not known; no word is compared with a guess.
            return Some(Vec::new());
        }
        let text = expand_home(target, self.home);
        let mut entered = Vec::new();
        for folder in current {
            let next = folder.enter(&text);
            if !entered.contains(&next) {
                entered.push(next);
            }
        }
        Some(entered)
    }
}
