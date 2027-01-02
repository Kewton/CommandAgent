//! Commands whose first word is known only at run time (Issue #1667).
//!
//! The reading of [`super`] looks a tool up by name, so a variable, a default
//! value, or a command substitution before or in place of a name hides the
//! text given to it. This module reads, for one such command at a time, the
//! words that a shell could still run: the words behind the run-time word, the
//! name that a default value, a printing substitution, a here-document of
//! `cat`, or a literal assignment to its variable writes, and the value
//! of a `-c` that stands right behind a word whose program is not known.
//!
//! It runs only after that reading found nothing, so it can only add refusals.
//! A command without `$` or a backtick is not looked at here.

use std::cell::Cell;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use super::{
    BashPathConfinementRejection, Folders, Judge, Judged, MAX_LEVELS, MAX_READINGS, MAX_TEXTS,
    Reader, bash_write_guard, is_assignment, path_tokens, reader_of, reads_as_shell_text, refusal,
    shell_lexical, texts_in, unread,
};

/// The deepest substitution or default inside another that is followed.
const MAX_NESTING: usize = 32;
/// The most names that one word of several values is spelled with.
const MAX_ROUNDS: usize = 4;
/// The most characters of candidate commands built for one command line.
const MAX_BUILT: usize = 1 << 20;
/// The most openers without an end that are looked behind, so that the reading
/// of a text stays linear.
const MAX_UNPAIRED: usize = 64;
/// The most tool words and run-time words of one command that are looked at as
/// a command word.
const MAX_PLACES: usize = 4096;
/// The most words passed over to find those places in one command.
const MAX_PLACE_STEPS: usize = 1 << 22;

/// One word of a command, as positions in the text it was read from.
#[derive(Debug, Clone, Copy)]
struct Word {
    start: usize,
    end: usize,
    /// A `$` or a backtick that a shell expands stands in the word.
    run_time: bool,
}

/// One command of a text: its words without the redirections.
#[derive(Debug, Default)]
struct Command {
    words: Vec<Word>,
}

/// What the run-time words of one command add.
enum Reading {
    /// A command with a name written for the run-time word: judged as the
    /// command with that name written out, its texts included.
    Command(String),
    /// Words behind a run-time word: only the texts that a tool among them
    /// hands to a shell.
    Tools(String),
    /// The value of a `-c` that the unknown program may hand to a shell.
    Option(String),
}

/// What a command writes, away from a run-time word itself, for the name that
/// the word gives.
#[derive(Default)]
struct Named {
    /// The literal values that the command assigns, by variable.
    assigned: HashMap<String, BTreeSet<String>>,
    /// The here-documents that `cat` reads in a substitution, by delimiter.
    bodies: HashMap<String, BTreeSet<String>>,
    /// The command line as it was given.
    source: String,
    /// The work of putting those values into words, which is bounded.
    spent: Cell<usize>,
}

impl Named {
    /// Records the literal values that the words of one command assign: the
    /// assignments in front of it, and those of `export` and its kind.
    fn assign(&mut self, chars: &[char], command: &Command) {
        let mut declares = false;
        for word in &command.words {
            let text = plain(&chars[word.start..word.end].iter().collect::<String>());
            if is_assignment(&text) {
                if let Some((name, value)) = text.split_once('=')
                    && !word.run_time
                    && !name.ends_with('+')
                    && !value.is_empty()
                {
                    self.assigned
                        .entry(name.to_string())
                        .or_default()
                        .insert(value.to_string());
                }
                continue;
            }
            match text.as_str() {
                "if" | "then" | "elif" | "else" | "while" | "until" | "do" | "!" | "{" | "time" => {
                }
                "export" | "declare" | "typeset" | "local" | "readonly" | "env" => declares = true,
                option if declares && option.starts_with('-') => {}
                _ => return,
            }
        }
    }

    /// Records the literal values that `text` gives a variable in another way
    /// than an assignment word: `${name:=value}`, and an array.
    fn assigned_in(&mut self, text: &str) {
        let is_name = |ch: char| ch.is_ascii_alphanumeric() || ch == '_';
        // The text up to `end`, when nothing in it expands.
        let literal = |rest: &str, end: char| {
            let stop = rest.find([end, '$', '`', '{', '(', '\n'])?;
            rest[stop..]
                .starts_with(end)
                .then(|| rest[..stop].to_string())
        };
        let mut found = Vec::new();
        for (at, _) in text.match_indices("${") {
            let rest = &text[at + 2..];
            let name = &rest[..rest.find(|ch| !is_name(ch)).unwrap_or(rest.len())];
            let behind = &rest[name.len()..];
            let behind = behind.strip_prefix(':').unwrap_or(behind);
            if let Some(value) = behind
                .strip_prefix('=')
                .and_then(|value| literal(value, '}'))
            {
                found.push((name.to_string(), plain(&value)));
            }
        }
        for (at, _) in text.match_indices("=(") {
            let start = text[..at]
                .rfind(|ch| !is_name(ch))
                .map_or(0, |before| before + 1);
            let Some(content) = array_content(&text[at + 2..]) else {
                continue;
            };
            let elements: Vec<String> = content.split_whitespace().map(plain).collect();
            if let Some(first) = elements.first() {
                found.push((text[start..at].to_string(), first.clone()));
                found.push((format!("{}[@]", &text[start..at]), elements.join(" ")));
            }
        }
        // The first element, assigned by its index.
        for (at, assignment) in text.match_indices("[0]=") {
            let start = text[..at]
                .rfind(|ch| !is_name(ch))
                .map_or(0, |before| before + 1);
            let rest = &text[at + assignment.len()..];
            let (value, length) = first_word(rest);
            if !rest[..length].contains('`') && !value.contains('$') {
                found.push((text[start..at].to_string(), value.clone()));
                found.push((format!("{}[@]", &text[start..at]), value));
            }
        }
        for (name, value) in found {
            if !value.is_empty() {
                self.assigned.entry(name).or_default().insert(value);
            }
        }
    }

    /// Whether every value that the command writes for the run-time word `word`
    /// names a program that reads no shell text behind `-c`. One value that may
    /// be a shell, or that the command does not say, makes it false.
    fn writes_no_shell(&self, word: &str) -> bool {
        if !word.contains(['$', '`']) {
            return false;
        }
        let chars: Vec<char> = word.chars().collect();
        let mut names = self.of(word);
        names.extend(self.composed(&chars));
        let mut some = false;
        for name in names.iter().map(|name| plain(name)) {
            if name.trim().is_empty() {
                continue;
            }
            if !reads_no_shell(&name) {
                return false;
            }
            some = true;
        }
        // A word that is one variable has that variable's values as they are.
        let inner = word.trim_matches('"');
        let whole = inner.matches('$').count() == 1
            && inner.starts_with('$')
            && (inner.ends_with('}')
                || inner[1..]
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '_'));
        some && word.match_indices('$').all(|(at, _)| {
            let rest = &word[at + 1..];
            let rest = rest.strip_prefix('{').unwrap_or(rest);
            let end = rest
                .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                .unwrap_or(rest.len());
            let name = &rest[..end];
            // A substitution; its text is among the names.
            name.is_empty() && rest.starts_with('(')
                || self.assigned.get(name).is_some_and(|values| {
                    (whole || values.len() == 1) && !self.set_otherwise(name, whole)
                })
        })
    }

    /// Whether the command line can give `name` another value than the literal
    /// ones: by `read`, `for` and their like, by a value that expands, or from
    /// outside, when it is used before it is assigned. With `whole`, a literal
    /// value that names another program counts too.
    fn set_otherwise(&self, name: &str, whole: bool) -> bool {
        let is_name = |ch: char| ch.is_ascii_alphanumeric() || ch == '_';
        let mut assigned = false;
        for (at, _) in self.source.match_indices(name) {
            let before = &self.source[..at];
            let after = &self.source[at + name.len()..];
            if before.ends_with(is_name) || after.starts_with(is_name) {
                continue;
            }
            let expanded = before.ends_with('$') || before.ends_with("${");
            let after = after.strip_prefix("[0]").unwrap_or(after);
            // `${name:=value}` assigns as `name=value` does.
            let after = match after.strip_prefix(':') {
                Some(behind) if expanded && behind.starts_with('=') => behind,
                _ => after,
            };
            if after.starts_with("+=") {
                return true;
            }
            if let Some(value) = after.strip_prefix('=') {
                let value = value.strip_prefix('(').unwrap_or(value);
                let value = value.trim_start_matches([' ', '\t', '\n']);
                let (value, _) = first_word(value);
                let value = value.trim_end_matches('}');
                if value.contains(['$', '`'])
                    || whole && !value.is_empty() && !reads_no_shell(value)
                {
                    return true;
                }
                assigned = true;
                continue;
            }
            if expanded {
                if !assigned {
                    return true;
                }
                continue;
            }
            // A word by itself, as `read`, `for` and `printf -v` take a name.
            let quotes = ['"', '\''];
            let (before, after) = (
                before.trim_end_matches(quotes),
                after.trim_start_matches(quotes),
            );
            if before.ends_with([' ', '\t'])
                && (after.is_empty()
                    || after.starts_with([' ', '\t', '\n', ';', '&', '|', ')', '<', '>']))
            {
                return true;
            }
        }
        false
    }

    /// The value that the command writes away from `expansion`, for one round of
    /// the words that hold several, with the values that it holds in turn.
    fn elsewhere(&self, expansion: &[char], round: usize, depth: usize) -> Option<String> {
        if depth >= MAX_NESTING || self.spent.get() > MAX_BUILT {
            return None;
        }
        let word: String = expansion.iter().collect();
        let values = self.of(&word);
        let written: usize = values.iter().map(|value| value.len() + 1).sum();
        self.spent.set(self.spent.get() + word.len() + written);
        let value: Vec<char> = values.get(round).or(values.last())?.chars().collect();
        Some(spelled(&value, depth + 1, Some((self, round))))
    }

    /// The names that `word` spells with every value that the command writes put
    /// where its expansion stands.
    fn composed(&self, word: &[char]) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for round in 0..MAX_ROUNDS {
            let name = spelled(word, 0, Some((self, round)));
            if names.contains(&name) {
                break;
            }
            names.push(name);
        }
        names
    }

    /// Records the here-documents that `cat` is given in `text`, in one pass
    /// over its lines.
    fn here_documents(&mut self, text: &str) {
        if !text.contains("<<") {
            return;
        }
        // The delimiters still to be closed, each with whether tabs in front
        // of a line are dropped, and the body so far.
        let mut open: VecDeque<(String, bool, Vec<&str>)> = VecDeque::new();
        for line in text.lines() {
            if let Some((delimiter, tabs, body)) = open.front_mut() {
                let read = if *tabs {
                    line.trim_start_matches('\t')
                } else {
                    line
                };
                // The end of the substitution can stand right behind it.
                let closes = read
                    .strip_prefix(delimiter.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with([')', '`']));
                if closes {
                    let body = body.join("\n");
                    let delimiter = std::mem::take(delimiter);
                    self.bodies.entry(delimiter).or_default().insert(body);
                    open.pop_front();
                } else {
                    body.push(read);
                }
                continue;
            }
            if !line.contains("<<") {
                continue;
            }
            for given in cats_of(line, false).into_iter().flatten() {
                if let Given::Document(delimiter, tabs, _) = given {
                    open.push_back((delimiter, tabs, Vec::new()));
                }
            }
        }
    }

    /// The names that the command writes for `word` away from it: the values
    /// assigned to the variable that the word is, or what the `cat` that the
    /// word is a substitution of is given, as the shell makes words of them.
    fn of(&self, word: &str) -> Vec<String> {
        let inside = word
            .strip_prefix('"')
            .and_then(|word| word.strip_suffix('"'));
        let quoted = inside.is_some();
        let word = inside.unwrap_or(word);
        let chars: Vec<char> = word.chars().collect();
        let whole = || bash_write_guard::expansion_end(&chars, 0) == Some(chars.len());
        let inner = if word.starts_with("$(") && whole() {
            Some(&word[2..word.len() - 1])
        } else if word.starts_with('`') && whole() {
            Some(&word[1..word.len() - 1])
        } else {
            None
        };
        let values = match inner {
            None => self.values(word).unwrap_or_default(),
            // The last redirection of its input is the one that a `cat` reads.
            // Each value counts once, however often the word asks for it.
            Some(inner) => {
                let mut texts = BTreeSet::new();
                let mut delimiters = BTreeSet::new();
                for given in cats_of(inner, true) {
                    match given.into_iter().rev().find(Given::is_input) {
                        Some(Given::Text(text, _)) => texts.insert(text),
                        Some(Given::Document(delimiter, ..)) => delimiters.insert(delimiter),
                        None => false,
                    };
                }
                let bodies = delimiters
                    .iter()
                    .filter_map(|delimiter| self.bodies.get(delimiter))
                    .flatten();
                texts.iter().chain(bodies).cloned().collect()
            }
        };
        values.iter().map(|value| as_words(value, quoted)).collect()
    }

    /// The values assigned to the variable that `word` is: `$name`, `${name}`,
    /// or one of the forms that give its value when it is set.
    fn values(&self, word: &str) -> Option<Vec<String>> {
        let rest = word.strip_prefix('$')?;
        let (rest, braced) = match rest.strip_prefix('{') {
            Some(inside) => (inside.strip_suffix('}')?, true),
            None => (rest, false),
        };
        let end = rest
            .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
            .unwrap_or(rest.len());
        let (name, operator) = rest.split_at(end);
        if braced && matches!(operator, "[@]" | "[*]") {
            let values = self.assigned.get(&format!("{name}[@]"))?;
            return Some(values.iter().cloned().collect());
        }
        let gives_the_value = operator.is_empty()
            || braced && operator == "[0]"
            || braced
                && operator
                    .strip_prefix(':')
                    .unwrap_or(operator)
                    .starts_with(['-', '=', '?']);
        if !gives_the_value {
            return None;
        }
        Some(self.assigned.get(name)?.iter().cloned().collect())
    }
}

/// The words of a shell behind which a command starts.
const BEFORE_A_COMMAND: &[&str] = &[
    "if", "then", "elif", "else", "while", "until", "do", "{", "!", "time",
];

/// Whether a program of this name reads no shell text behind `-c`.
fn reads_no_shell(value: &str) -> bool {
    let program = value.split_whitespace().next().unwrap_or_default();
    let name = program
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    name.starts_with("PY")
        || name.ends_with("SQL")
        || matches!(
            name.as_str(),
            "JQ" | "GREP" | "EGREP" | "FGREP" | "RG" | "GIT"
        )
}

/// What stands between the parentheses of an array, without its comments;
/// nothing when an element expands.
fn array_content(text: &str) -> Option<String> {
    let mut content = String::new();
    for line in text.split('\n') {
        let comment = line
            .match_indices('#')
            .map(|(at, _)| at)
            .find(|at| line[..*at].is_empty() || line[..*at].ends_with([' ', '\t']));
        let line = &line[..comment.unwrap_or(line.len())];
        match line.find([')', '$', '`', '{', '(']) {
            Some(end) => {
                content.push_str(&line[..end]);
                return line[end..].starts_with(')').then_some(content);
            }
            None => {
                content.push_str(line);
                content.push(' ');
            }
        }
    }
    None
}

/// A here-document or a here-string of a `cat` command, and whether it is its
/// input: without a number in front of it, or with 0.
enum Given {
    /// Its delimiter, and whether tabs in front of a line are dropped.
    Document(String, bool, bool),
    Text(String, bool),
}

impl Given {
    fn is_input(&self) -> bool {
        match self {
            Given::Document(.., input) | Given::Text(_, input) => *input,
        }
    }
}

/// What each `cat` of `text` is given by here-documents and here-strings, in
/// one reading from each place where a command can start. `nested` says that
/// `text` stands inside a substitution; on a line of a command, `;` and its like
/// count only behind the start of one, so that a quoted string opens nothing.
fn cats_of(text: &str, nested: bool) -> Vec<Vec<Given>> {
    let from = match text.find("$(").into_iter().chain(text.find('`')).min() {
        _ if nested => 0,
        Some(substitution) => substitution,
        None => text.len(),
    };
    let starts = text
        .match_indices(['(', '`', ';', '|', '&', '\n'])
        .map(|(at, _)| at + 1)
        .filter(|start| *start > from);
    let mut cats = Vec::new();
    let mut read = 0;
    for start in std::iter::once(0).chain(starts) {
        if start < read {
            continue;
        }
        let (given, length) = given_to_cat(&text[start..]);
        read = start + length;
        if !given.is_empty() {
            cats.push(given);
        }
    }
    cats
}

/// What the command that `command` starts with is given by here-documents and
/// here-strings, when it is `cat` with no file, and how far that was read.
fn given_to_cat(command: &str) -> (Vec<Given>, usize) {
    let mut given = Vec::new();
    let mut cat = false;
    let mut rest = command;
    loop {
        // A newline ends the command only once it has its program.
        rest = rest.trim_start_matches(|ch: char| ch == ' ' || ch == '\t' || !cat && ch == '\n');
        // A redirection can have the number of its descriptor in front.
        let target = rest.trim_start_matches(|ch: char| ch.is_ascii_digit());
        let input = matches!(&rest[..rest.len() - target.len()], "" | "0");
        if let Some(behind) = target.strip_prefix("<<<") {
            let behind = behind.trim_start_matches([' ', '\t']);
            let (text, length) = first_word(behind);
            given.push(Given::Text(text, input));
            rest = &behind[length..];
        } else if let Some(behind) = target.strip_prefix("<<") {
            let (tabs, behind) = match behind.strip_prefix('-') {
                Some(behind) => (true, behind),
                None => (false, behind),
            };
            let behind = behind.trim_start_matches([' ', '\t']);
            // `<<''` has an empty delimiter; no word at all is none.
            let (delimiter, length) = first_word(behind);
            if length == 0 {
                break;
            }
            given.push(Given::Document(delimiter, tabs, input));
            rest = &behind[length..];
        } else if let Some(behind) = target
            .strip_prefix(['<', '>'])
            .or_else(|| rest.strip_prefix("&>"))
        {
            let behind = behind.trim_start_matches(['<', '>', '&', '|', ' ', '\t']);
            rest = &behind[first_word(behind).1..];
        } else {
            let (word, length) = first_word(rest);
            if !cat {
                cat = word.rsplit('/').next() == Some("cat");
                let prefix = word == "command"
                    || BEFORE_A_COMMAND.contains(&word.as_str())
                    || word.starts_with('-')
                    || is_assignment(&word);
                if length == 0 || !(cat || prefix) {
                    break;
                }
            } else if !word.starts_with('-') {
                break;
            }
            rest = &rest[length..];
        }
    }
    if !cat {
        given.clear();
    }
    (given, command.len() - rest.len())
}

/// The first word of `text` after quote removal, as the shell reads the
/// delimiter of a here-document, and the length it takes. Blanks and operators
/// inside quotes belong to it.
fn first_word(text: &str) -> (String, usize) {
    let mut word = String::new();
    let mut quote = None;
    let mut chars = text.char_indices().peekable();
    while let Some((at, ch)) = chars.next() {
        match (quote, ch) {
            (Some(open), _) if ch == open => quote = None,
            (Some('"'), '\\') => match chars.peek() {
                Some(&(_, next)) if matches!(next, '$' | '`' | '"' | '\\') => {
                    word.push(next);
                    chars.next();
                }
                _ => word.push(ch),
            },
            (Some(_), _) => word.push(ch),
            (None, '\'' | '"') => quote = Some(ch),
            (None, '$') if matches!(chars.peek(), Some((_, '\''))) => {
                chars.next();
                while let Some((_, ch)) = chars.next() {
                    match ch {
                        '\'' => break,
                        '\\' => match chars.next() {
                            Some((_, 'n')) => word.push('\n'),
                            Some((_, 't')) => word.push('\t'),
                            Some((_, next @ ('\\' | '\'' | '"'))) => word.push(next),
                            next => {
                                word.push(ch);
                                word.extend(next.map(|(_, next)| next));
                            }
                        },
                        _ => word.push(ch),
                    }
                }
            }
            (None, '$') if matches!(chars.peek(), Some((_, '"'))) => {}
            (None, '\\') => word.extend(chars.next().map(|(_, next)| next)),
            (None, ' ' | '\t' | '\n' | ';' | '|' | '&' | '<' | '>' | '(' | ')' | '`') => {
                return (word, at);
            }
            (None, _) => word.push(ch),
        }
    }
    (word, text.len())
}

/// What the shell makes of `value` where it stands for words: a substitution
/// drops the newlines at its end, and outside quotes the rest is parted at
/// blanks and newlines.
fn as_words(value: &str, quoted: bool) -> String {
    let value = value.trim_end_matches('\n');
    if quoted {
        return value.to_string();
    }
    value
        .split([' ', '\t', '\n'])
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Finds the commands of a text, those inside its substitutions included.
struct Scanner<'a> {
    chars: &'a [char],
    commands: Vec<Command>,
    named: &'a mut Named,
    /// The openers without an end seen so far.
    unpaired: usize,
}

impl Scanner<'_> {
    /// The index after the expansion that opens at `index`, which holds `$(`,
    /// `${`, or a backtick.
    fn end_of_expansion(&mut self, index: usize, limit: usize) -> Option<usize> {
        let opens = self.chars[index] == '`'
            || (self.chars[index] == '$' && matches!(self.chars.get(index + 1), Some('(' | '{')));
        if !opens || self.unpaired >= MAX_UNPAIRED {
            return None;
        }
        match bash_write_guard::expansion_end(&self.chars[..limit], index) {
            Some(end) => Some(end),
            None => {
                self.unpaired += 1;
                None
            }
        }
    }

    /// Reads the commands inside one expansion.
    fn inside(&mut self, start: usize, end: usize, depth: usize) {
        if depth >= MAX_NESTING {
            return;
        }
        match (self.chars[start], self.chars.get(start + 1)) {
            ('`', _) => self.scan(start + 1, end - 1, depth + 1),
            // Arithmetic: only the substitutions in it run commands.
            ('$', Some('(')) if self.chars.get(start + 2) != Some(&'(') => {
                self.scan(start + 2, end - 1, depth + 1)
            }
            _ => {
                let mut index = start + 2;
                while index < end - 1 {
                    if self.chars[index] == '\\' {
                        index += 2;
                    } else if let Some(inner) = self.end_of_expansion(index, end - 1) {
                        self.inside(index, inner, depth + 1);
                        index = inner;
                    } else {
                        index += 1;
                    }
                }
            }
        }
    }

    /// Splits `from..to` into commands at the separators a shell knows, with
    /// every expansion kept inside its word.
    fn scan(&mut self, from: usize, to: usize, depth: usize) {
        let mut command = Command::default();
        let mut word: Option<Word> = None;
        let mut quote = None;
        // The next word is the target of a redirection.
        let mut redirect = false;
        let mut index = from;
        while index < to {
            let ch = self.chars[index];
            if quote == Some('\'') {
                if ch == '\'' {
                    quote = None;
                }
                index += 1;
                continue;
            }
            let open = |word: &mut Option<Word>| {
                word.get_or_insert(Word {
                    start: index,
                    end: index,
                    run_time: false,
                });
            };
            if let Some(end) = self.end_of_expansion(index, to) {
                open(&mut word);
                if let Some(word) = &mut word {
                    word.run_time = true;
                }
                self.inside(index, end, depth);
                index = end;
                continue;
            }
            match (quote, ch) {
                (Some('"'), '"') => quote = None,
                (_, '\\') => {
                    if self.chars.get(index + 1) != Some(&'\n') {
                        open(&mut word);
                    }
                    index += 2;
                    continue;
                }
                (_, '$') => {
                    open(&mut word);
                    let named = self.chars.get(index + 1).is_some_and(|next| {
                        next.is_ascii_alphanumeric() || "_@*#?-$!".contains(*next)
                    });
                    if let Some(word) = &mut word {
                        word.run_time |= named;
                    }
                }
                (Some(_), _) => {}
                (None, '\'' | '"') => {
                    open(&mut word);
                    quote = Some(ch);
                }
                (None, ' ' | '\t' | '<' | '>' | ';' | '|' | '&' | '(' | ')' | '\n' | '\r') => {
                    let redirection = matches!(ch, '<' | '>');
                    if let Some(mut done) = word.take() {
                        done.end = index;
                        let descriptor = redirection
                            && self.chars[done.start..done.end]
                                .iter()
                                .all(char::is_ascii_digit);
                        if !redirect && !descriptor {
                            command.words.push(done);
                        }
                        redirect = false;
                    }
                    if redirection {
                        redirect = true;
                    } else if !(matches!(ch, ' ' | '\t') || redirect && matches!(ch, '&' | '|')) {
                        self.push(std::mem::take(&mut command));
                        redirect = false;
                    }
                }
                (None, '#') if word.is_none() => {
                    while index + 1 < to && self.chars[index + 1] != '\n' {
                        index += 1;
                    }
                }
                (None, _) => open(&mut word),
            }
            index += 1;
        }
        if let Some(mut done) = word.take() {
            done.end = to;
            if !redirect {
                command.words.push(done);
            }
        }
        self.push(command);
    }

    fn push(&mut self, command: Command) {
        self.named.assign(self.chars, &command);
        if command.words.iter().any(|word| word.run_time) {
            self.commands.push(command);
        }
    }
}

/// The word as a shell would take it after quote removal, by the reader of the
/// command line; the spelling itself when that reader parts it.
fn plain(spelled: &str) -> String {
    let tokens =
        bash_write_guard::shell_tokens_keeping_backslashes(spelled, path_tokens::CrMode::WordChar);
    match tokens.as_deref() {
        Some([bash_write_guard::ShellToken::Word(word)]) => word.text.clone(),
        _ => spelled.to_string(),
    }
}

/// The value that an expansion writes in the command itself: a default, or the
/// words that a printing substitution names.
fn written_value(
    expansion: &[char],
    depth: usize,
    named: Option<(&Named, usize)>,
) -> Option<String> {
    if depth >= MAX_NESTING {
        return None;
    }
    if expansion.starts_with(&['$', '{']) {
        let body = &expansion[2..expansion.len() - 1];
        let mut at = usize::from(body.first() == Some(&'!'));
        if body
            .get(at)
            .is_some_and(|ch| "@*#?-$".contains(*ch) && body.len() > at + 1)
        {
            at += 1;
        } else {
            while body
                .get(at)
                .is_some_and(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
            {
                at += 1;
            }
        }
        if body.get(at) == Some(&'[') {
            at += body[at..].iter().position(|ch| *ch == ']')? + 1;
        }
        at += usize::from(body.get(at) == Some(&':'));
        if !matches!(body.get(at), Some('-' | '=' | '+')) {
            return None;
        }
        return Some(spelled(&body[at + 1..], depth + 1, named));
    }
    let open = if expansion.first() == Some(&'`') {
        1
    } else {
        2
    };
    if expansion.starts_with(&['$', '(', '(']) {
        return None;
    }
    let inner: String = expansion[open..expansion.len() - 1].iter().collect();
    let rest: Vec<char> = printed_words(&inner)?.chars().collect();
    Some(spelled(&rest, depth + 1, named))
}

/// The words that a substitution prints when one of its commands names them:
/// `echo`, `printf`, `which`, `command -v`, and `type -p`. Of several such
/// commands, the first that prints the name of a tool counts, else the first.
fn printed_words(substitution: &str) -> Option<String> {
    let tokens = bash_write_guard::shell_tokens_keeping_backslashes(
        substitution,
        path_tokens::CrMode::WordChar,
    )?;
    let mut first = None;
    for segment in tokens.split(|token| *token == bash_write_guard::ShellToken::SegmentEnd) {
        let mut words: Vec<&str> = bash_write_guard::command_word_tokens(segment)
            .into_iter()
            .map(|word| word.text.as_str())
            .collect();
        as_the_program(&mut words);
        let Some(printed) = printed_by(&words) else {
            continue;
        };
        let mut joined = printed.join(" ");
        // `printf`, and `echo -e`, write a newline or a tab for its escape.
        if reads_escapes(&words) {
            joined = joined.replace("\\n", "\n").replace("\\t", "\t");
        }
        if joined
            .split_whitespace()
            .any(|word| reader_of(word).is_some())
        {
            return Some(joined);
        }
        first.get_or_insert(joined);
    }
    first
}

/// The words of a printing command with its program by name: a word of the
/// shell, `command`, `builtin`, and the folder in front of it do not change what
/// it prints.
fn as_the_program(words: &mut Vec<&str>) {
    while words
        .first()
        .is_some_and(|word| BEFORE_A_COMMAND.contains(word))
    {
        words.remove(0);
    }
    while matches!(words.first(), Some(&("command" | "builtin")))
        && !matches!(words.get(1), Some(&("-v" | "-V")))
    {
        words.remove(0);
        while matches!(words.first(), Some(&("-p" | "--"))) {
            words.remove(0);
        }
    }
    if let Some(program) = words.first_mut() {
        let name = program.rsplit(['/', '\\']).next().unwrap_or_default();
        if matches!(name, "echo" | "printf" | "which") {
            *program = name;
        }
    }
}

/// Whether the printing command turns escapes into characters.
fn reads_escapes(words: &[&str]) -> bool {
    match words.split_first() {
        Some((&"printf", _)) => true,
        Some((&"echo", rest)) => rest
            .iter()
            .take_while(|word| word.starts_with('-'))
            .any(|option| option.contains('e')),
        _ => false,
    }
}

/// The words that one printing command prints.
fn printed_by<'a>(words: &'a [&'a str]) -> Option<&'a [&'a str]> {
    let (program, mut rest) = words.split_first()?;
    let mut names_a_path = matches!(*program, "echo" | "printf" | "which");
    if !names_a_path && !matches!(*program, "command" | "type") {
        return None;
    }
    while let Some((option, behind)) = rest.split_first()
        && option.starts_with('-')
    {
        names_a_path |= match *program {
            "command" => matches!(*option, "-v" | "-V"),
            "type" => matches!(*option, "-p" | "-P"),
            _ => false,
        };
        rest = behind;
    }
    // The format of `printf` is not what it prints.
    if *program == "printf" && rest.first().is_some_and(|word| word.contains('%')) {
        rest = &rest[1..];
    }
    (names_a_path && !rest.is_empty()).then_some(rest)
}

/// A word with each expansion replaced by the value it writes, and removed when
/// it writes none. An expansion that a `/` follows stays: it is the folder of a
/// path.
fn spelled(word: &[char], depth: usize, named: Option<(&Named, usize)>) -> String {
    let mut out = String::new();
    let mut quote = None;
    let mut index = 0;
    let mut unpaired = 0;
    while index < word.len() {
        let ch = word[index];
        let expansion = match (quote, ch, word.get(index + 1)) {
            (Some('\''), _, _) => None,
            (_, '`', _) | (_, '$', Some('(' | '{')) if unpaired < MAX_UNPAIRED => {
                let end = bash_write_guard::expansion_end(word, index);
                unpaired += usize::from(end.is_none());
                end.map(|end| (end, written_value(&word[index..end], depth, named)))
            }
            (_, '$', Some(next)) if next.is_ascii_alphabetic() || *next == '_' => {
                let name = word[index + 1..]
                    .iter()
                    .take_while(|ch| ch.is_ascii_alphanumeric() || **ch == '_')
                    .count();
                Some((index + 1 + name, None))
            }
            (_, '$', Some(next)) if next.is_ascii_digit() || "@*#?-$!".contains(*next) => {
                Some((index + 2, None))
            }
            _ => None,
        };
        if let Some((end, value)) = expansion {
            let folder = word[end..].iter().find(|ch| !matches!(ch, '"' | '\'')) == Some(&'/');
            // A value that the command writes elsewhere comes first; not for
            // the folder of a path, which the reading by name looks up.
            let value = match named {
                Some((named, round)) if !folder => {
                    named.elsewhere(&word[index..end], round, depth).or(value)
                }
                _ => value,
            };
            // What a substitution prints outside quotes is split again, and
            // the quotes of its own words are gone by then.
            let prints = ch == '`' || word.get(index + 1) == Some(&'(');
            let value = match value {
                Some(value) if prints => Some(match quote {
                    None => as_words(&value.replace(['"', '\''], ""), false),
                    Some(_) => as_words(&value, true),
                }),
                value => value,
            };
            match value {
                Some(value) => out.push_str(&value),
                None if folder => out.extend(&word[index..end]),
                None => {}
            }
            index = end;
            continue;
        }
        match (quote, ch) {
            (Some(open), _) if ch == open => {
                quote = None;
                // A pair of quotes that held only an expansion is dropped.
                if out.ends_with(open) {
                    out.pop();
                    index += 1;
                    continue;
                }
            }
            (Some('\''), _) => {}
            (_, '\\') => {
                out.push(ch);
                index += 1;
                if let Some(next) = word.get(index) {
                    out.push(*next);
                    index += 1;
                }
                continue;
            }
            (None, '\'' | '"') => quote = Some(ch),
            _ => {}
        }
        out.push(ch);
        index += 1;
    }
    out
}

/// Whether the name of the run-time word says that its program is not a
/// shell: Python, `jq`, and database clients read another language behind
/// `-c`, `-c` of the search tools counts, and `-c` of `git` is a setting. Only
/// a whole name says the last, as `GIT_BASH` names a shell; `written` is the
/// name that a default value or a printing substitution writes.
fn names_no_shell(word: &str, written: Option<&str>) -> bool {
    is_named(word, &["GIT", "GIT_BIN"])
        || written.is_some_and(|name| plain(name).rsplit('/').next() == Some("git"))
        || word
            .split(|ch: char| !ch.is_ascii_alphanumeric())
            .map(str::to_ascii_uppercase)
            .any(|part| {
                part.starts_with("PY")
                    || part.ends_with("SQL")
                    || matches!(part.as_str(), "JQ" | "GREP" | "EGREP" | "FGREP" | "RG")
            })
}

/// Whether the run-time word is the variable of one of these names alone.
fn is_named(word: &str, names: &[&str]) -> bool {
    let name = word.trim_matches(['"', '$', '{', '}']);
    names
        .iter()
        .any(|program| name.eq_ignore_ascii_case(program))
}

/// Whether the run-time word is named after a program that runs its words on
/// another machine or in a container, so a word behind its options is not taken
/// for the value of one of them.
fn names_elsewhere(word: &str) -> bool {
    is_named(word, &["SSH", "DOCKER", "PODMAN", "KUBECTL"])
}

/// Which of the words behind a run-time word a shell could run: the first one,
/// also behind options, numbers, assignments, and further run-time words, and,
/// where `options_take_values`, behind the value of an option.
fn positions(words: &[(String, bool)], options_take_values: bool) -> Vec<usize> {
    let mut found = Vec::new();
    let mut value_may_follow = false;
    for (index, (word, run_time)) in words.iter().enumerate() {
        if word.len() > 1 && word.starts_with('-') {
            value_may_follow = options_take_values && !word.contains('=');
            continue;
        }
        let number = word.starts_with(|ch: char| ch.is_ascii_digit());
        if !number && !is_assignment(word) {
            found.push(index);
            if !run_time && !value_may_follow {
                break;
            }
        }
        value_may_follow = false;
    }
    found
}

/// The text of a `-c` that stands among the options right behind the run-time
/// word, as a shell would take it.
fn command_option_values(words: &[(String, bool)]) -> Vec<String> {
    let arguments: Vec<String> = words.iter().map(|(word, _)| word.clone()).collect();
    let mut values = Vec::new();
    if let bash_write_guard::ShellForm::Command(Some(index)) =
        bash_write_guard::shell_form(&arguments)
    {
        values.extend(arguments.get(index).cloned());
    }
    // `su`, `flock`, and `npx` also spell it out, or attach the text.
    if let Some(first) = arguments.first() {
        if first == "--command" {
            values.extend(arguments.get(1).cloned());
        } else if let Some(value) = first.strip_prefix("--command=") {
            values.push(value.to_string());
        } else if let Some(value) = first.strip_prefix("-c") {
            values.push(value.to_string());
        }
    }
    values.retain(|value| reads_as_shell_text(value));
    values
}

/// Whether these words are a builtin with an option it does not take, such as
/// `exec -it`, which runs nothing: it is the subcommand of another program.
fn is_a_subcommand(words: &[(String, bool)]) -> bool {
    let Some((first, _)) = words.first() else {
        return false;
    };
    let letters = match first.as_str() {
        "exec" => "cla",
        "command" => "pvV",
        _ => return false,
    };
    words.get(1).is_some_and(|(next, _)| {
        next != "--"
            && next.strip_prefix('-').is_some_and(|options| {
                // Behind `-a` of `exec`, the rest of the word is its value.
                let options = match first.as_str() {
                    "exec" => options.split('a').next().unwrap_or_default(),
                    _ => options,
                };
                !options.chars().all(|letter| letters.contains(letter))
            })
    })
}

/// Whether an option of `find` that runs the words behind it.
fn runs_words_behind(word: &str) -> bool {
    matches!(word, "-exec" | "-execdir" | "-ok" | "-okdir")
}

/// Whether a word names a tool that hands words or a text to a shell by itself,
/// not only as a prefix of another command.
fn names_a_tool(word: &str) -> bool {
    reader_of(word).is_some_and(|reader| reader != Reader::Prefix)
}

/// The places of the words that a tool at `at` runs as a command: the ones a
/// shell could run behind it, behind the file of `flock` and `script`, behind
/// `exec` of `npm`, and behind an `-exec`. A tool that only hands a text to a
/// shell runs no word of its command line.
fn run_places(words: &[(String, bool)], at: usize, options_take_values: bool) -> Vec<usize> {
    let Some(reader) = reader_of(&words[at].0) else {
        return Vec::new();
    };
    if matches!(
        reader,
        Reader::Eval | Reader::Trap | Reader::Shell | Reader::CShell | Reader::Fish | Reader::Su
    ) {
        return Vec::new();
    }
    let behind = |from: usize| {
        positions(&words[from..], options_take_values)
            .into_iter()
            .map(move |index| from + index)
    };
    let mut places: Vec<usize> = behind(at + 1).collect();
    let later = match reader {
        Reader::Flock | Reader::Script => places.iter().find(|index| !words[**index].1).copied(),
        Reader::Npm => words[at + 1..]
            .iter()
            .position(|(word, _)| super::is_npm_exec(word))
            .map(|index| at + 1 + index),
        _ => None,
    };
    if let Some(later) = later {
        places.extend(behind(later + 1));
    }
    if reader == Reader::Find {
        places.extend((at + 1..words.len()).filter(|index| runs_words_behind(&words[index - 1].0)));
    }
    places
}

/// The tool words and run-time words behind the run-time word at `head` that
/// stand where a shell could run them as a command, through the tools found on
/// the way; `None` past a bound. Another word there hands no text on.
/// `options_take_values` is about the words right behind `head`: a tool further
/// on takes its own options.
fn places(
    words: &[(String, bool)],
    head: usize,
    options_take_values: bool,
) -> Option<BTreeSet<usize>> {
    let mut seen = HashSet::new();
    let mut pending = Vec::new();
    let mut steps = 0;
    // A word is queued once.
    let queue = |places: Vec<usize>, seen: &mut HashSet<usize>, pending: &mut Vec<usize>| {
        pending.extend(places.into_iter().filter(|place| seen.insert(*place)));
    };
    for start in head + 1..words.len() {
        // The word behind `head`, and behind an `-exec` that no earlier walk
        // has passed.
        if start == head + 1 || (runs_words_behind(&words[start - 1].0) && !seen.contains(&start)) {
            steps += words.len() - start;
            if steps > MAX_PLACE_STEPS {
                return None;
            }
            let found = positions(&words[start..], options_take_values)
                .into_iter()
                .map(|index| start + index)
                .collect();
            queue(found, &mut seen, &mut pending);
        }
    }
    let mut found = BTreeSet::new();
    while let Some(at) = pending.pop() {
        let (word, run_time) = &words[at];
        // A path below a folder that a variable names can still be a tool.
        let tool = reader_of(word).is_some();
        if !tool && !run_time {
            continue;
        }
        found.insert(at);
        if found.len() > MAX_PLACES {
            return None;
        }
        // `exec -it` is the subcommand of another program, and runs no word.
        if tool && !is_a_subcommand(&words[at..]) {
            steps += words.len() - at;
            if steps > MAX_PLACE_STEPS {
                return None;
            }
            queue(run_places(words, at, true), &mut seen, &mut pending);
        }
    }
    Some(found)
}

/// What the run-time words of one command add. Each candidate holds the words
/// as they are written, so no candidate is read for further run-time words
/// here, and the work grows with what is built.
fn readings(
    chars: &[char],
    command: &Command,
    named_by: &Named,
    out: &mut Vec<Reading>,
    built: &mut usize,
) {
    if *built > MAX_BUILT {
        return;
    }
    let raw = |word: &Word| chars[word.start..word.end].iter().collect::<String>();
    let spellings: Vec<String> = command.words.iter().map(raw).collect();
    // Every word as the resolver of prefixes and the tool table see it.
    let words: Vec<(String, bool)> = command
        .words
        .iter()
        .zip(&spellings)
        .map(|(word, spelling)| {
            let text = if word.run_time {
                spelling.clone()
            } else {
                plain(spelling)
            };
            (text, word.run_time)
        })
        .collect();
    let assignments = |from: usize| {
        words[from..]
            .iter()
            .take_while(|(word, _)| is_assignment(word))
            .count()
    };
    let start = assignments(0);
    let rest: Vec<&str> = words[start..]
        .iter()
        .map(|(word, _)| word.as_str())
        .collect();
    // The word in the program's place, behind the prefixes.
    let program = bash_write_guard::program_after_prefixes(&rest).map(|(_, arguments)| {
        let at = words.len().saturating_sub(arguments.len() + 1);
        at + assignments(at)
    });
    // What a word writes; a path below a folder that a variable names is left
    // to the reading by name, which looks up its last part.
    let name_of = |index: usize| {
        let word = command.words[index];
        let name = spelled(&chars[word.start..word.end], 0, None);
        (name != spellings[index]).then_some(name)
    };
    let candidates: Vec<usize> = match program {
        Some(at) if words.get(at).is_some_and(|word| word.1) && name_of(at).is_some() => vec![at],
        Some(at) if at < words.len() => run_places(&words, at, true),
        // A chain of prefixes that cannot be resolved can run any later word.
        _ => (start..words.len()).collect(),
    };
    let Some(head) = candidates
        .into_iter()
        .filter(|index| words[*index].1 && name_of(*index).is_some())
        .min()
    else {
        return;
    };
    let options_take_values = !names_elsewhere(&spellings[head]);
    let Some(places) = places(&words, head, options_take_values) else {
        *built = MAX_BUILT + 1;
        return;
    };
    let in_program_place =
        program == Some(head) || (head > 0 && runs_words_behind(&words[head - 1].0));
    // The run-time words that stand where a command can: the first, and those
    // behind it whose own spelling holds no blank.
    let heads: Vec<usize> = std::iter::once(head)
        .chain(places.iter().copied().filter(|index| {
            let word = command.words[*index];
            *index != head
                && word.run_time
                && !spelled(&chars[word.start..word.end], MAX_NESTING, None)
                    .contains([' ', '\t', '\n'])
        }))
        .collect();
    let joined = |parts: &[&[String]]| {
        parts
            .iter()
            .flat_map(|part| part.iter())
            .filter(|word| !word.is_empty())
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(" ")
    };

    // The names that the command writes for each of these words: the values of
    // its variable or the text given to `cat`, and what the word itself writes.
    let mut names = Vec::new();
    let mut count = 0;
    for index in &heads {
        let mut of_word = named_by.of(&spellings[*index]);
        if let Some(name) = name_of(*index)
            && (of_word.is_empty() || !plain(&name).trim().is_empty())
            && !of_word.contains(&name)
        {
            of_word.push(name);
        }
        // Several values and other characters can make up one name.
        let word = command.words[*index];
        for name in named_by.composed(&chars[word.start..word.end]) {
            if name != spellings[*index]
                && !plain(&name).trim().is_empty()
                && !of_word.contains(&name)
            {
                of_word.push(name);
            }
        }
        if named_by.spent.get() > MAX_BUILT {
            *built = MAX_BUILT + 1;
            return;
        }
        count += of_word.len();
        // Many words with many values each pass the bound before they are
        // put together.
        if count > MAX_PLACES {
            *built = MAX_BUILT + 1;
            return;
        }
        names.push(of_word);
    }
    // The command with a name written for each of these words, and without a
    // word that writes none.
    let rounds = names.iter().map(Vec::len).max().unwrap_or_default();
    // The first of these commands, for the later words below.
    let mut first_written = Vec::new();
    for round in 0..rounds {
        let mut written = spellings.clone();
        let mut named = false;
        for (index, names) in heads.iter().zip(&names) {
            if let Some(name) = names.get(round).or(names.last()) {
                let writes = !plain(name).trim().is_empty();
                named |= writes;
                written[*index] = if writes { name.clone() } else { String::new() };
            }
        }
        let text = joined(&[&written]);
        if round == 0 {
            first_written = written;
        }
        let length = text.len();
        let reading = if !named {
            // Nothing is written: the work of putting it together still counts.
            None
        } else if in_program_place {
            Some(Reading::Command(text))
        } else {
            Some(Reading::Tools(text))
        };
        *built += length + 1;
        out.extend(reading);
        if *built > MAX_BUILT {
            return;
        }
    }
    let mut add = |reading: Reading, length: usize| {
        *built += length + 1;
        out.push(reading);
        *built <= MAX_BUILT
    };

    // The words behind a run-time word. A suffix is built only where a tool
    // can take a text from it, so ordinary words build nothing.
    let prefix = &spellings[..head];
    // A later run-time word can also be the command itself, whatever the words
    // in front of it are: the name that it writes, and what follows.
    for (index, names) in heads.iter().copied().zip(&names).skip(1) {
        for name in names {
            if plain(name)
                .split_whitespace()
                .any(|word| reader_of(word).is_some())
            {
                let from_here = [name.clone()];
                let text = joined(&[prefix, &from_here, &first_written[index + 1..]]);
                let length = text.len();
                if !add(Reading::Tools(text), length) {
                    return;
                }
            }
        }
    }
    let prefix_holds_a_tool = words[..head].iter().any(|(word, _)| names_a_tool(word));
    let last_tool = words.iter().rposition(|(word, _)| names_a_tool(word));
    let tail = &words[head + 1..];
    // The word right behind is the command when the run-time word is empty: it
    // is judged with its words.
    if let Some((first, false)) = tail.first()
        && in_program_place
        && !first.starts_with('-')
        && !first.starts_with(|ch: char| ch.is_ascii_digit())
        && !is_assignment(first)
        && !reads_as_shell_text(first)
        && !is_a_subcommand(tail)
    {
        let text = joined(&[prefix, &spellings[head + 1..]]);
        let length = text.len();
        if !add(Reading::Command(text), length) {
            return;
        }
    }
    if prefix_holds_a_tool && !tail.is_empty() && !is_a_subcommand(tail) {
        let text = joined(&[prefix, &spellings[head + 1..]]);
        let length = text.len();
        if !add(Reading::Tools(text), length) {
            return;
        }
    }
    let mut behind_exec = head + 1;
    let mut exec = false;
    for at in places.iter().copied() {
        exec |= words[behind_exec - 1..at]
            .iter()
            .any(|(word, _)| runs_words_behind(word));
        behind_exec = at + 1;
        let (first, _) = &words[at];
        let useful = prefix_holds_a_tool || last_tool.is_some_and(|last| at <= last);
        if reader_of(first).is_none() || !useful || is_a_subcommand(&words[at..]) {
            continue;
        }
        let text = joined(&[prefix, &spellings[at..]]);
        let length = text.len();
        if !add(Reading::Tools(text), length) {
            return;
        }
        if exec {
            let text = format!("find -exec {}", joined(&[&spellings[at..]]));
            let length = text.len();
            if !add(Reading::Tools(text), length) {
                return;
            }
        }
    }

    // The value of a `-c` right behind a word whose program may not be known. A
    // value that a default writes does not say what the variable holds.
    for index in heads {
        if names_no_shell(&spellings[index], name_of(index).as_deref())
            || names_elsewhere(&spellings[index])
            || named_by.writes_no_shell(&spellings[index])
        {
            continue;
        }
        for value in command_option_values(&words[index + 1..]) {
            let length = value.len();
            if !add(Reading::Option(value), length) {
                return;
            }
        }
    }
}

/// Whether the reader of the command line can part the text into words.
fn is_readable(text: &str) -> bool {
    bash_write_guard::shell_tokens_keeping_backslashes(text, path_tokens::CrMode::WordChar)
        .is_some()
}

/// What the commands of `text` with a run-time word add.
fn readings_of(text: &str, named: &mut Named, built: &mut usize) -> Vec<Reading> {
    let mut out = Vec::new();
    if !text.contains(['$', '`']) {
        return out;
    }
    // The text as the checks read it, and without the here-document bodies, so
    // that a quote in a body does not hide a command behind it.
    let mut views = vec![shell_lexical::join_lines_without_bodies(text)];
    if let Some(view) = shell_lexical::write_guard_view(text)
        && view.text != views[0]
    {
        views.push(view.text);
    }
    named.here_documents(text);
    named.assigned_in(text);
    // Every view is scanned before any is read, so that an assignment counts
    // wherever the command writes it.
    let scanned: Vec<(Vec<char>, Vec<Command>)> = views
        .into_iter()
        .map(|view| {
            let chars: Vec<char> = view.chars().collect();
            let mut scanner = Scanner {
                chars: &chars,
                commands: Vec::new(),
                named,
                unpaired: 0,
            };
            scanner.scan(0, chars.len(), 0);
            let commands = scanner.commands;
            (chars, commands)
        })
        .collect();
    for (chars, commands) in &scanned {
        for command in commands {
            readings(chars, command, named, &mut out, built);
        }
    }
    out
}

/// One text that is still to be read.
struct Item {
    text: String,
    level: usize,
    /// The folders of the place where it stands.
    folders: Folders,
}

/// A text, its level, and the folders it was read with.
type Seen = (String, usize, Option<String>, Vec<String>, bool);

/// The texts read so far and the ones still to read.
#[derive(Default)]
struct Queue {
    pending: VecDeque<Item>,
    seen: HashSet<Seen>,
}

impl Queue {
    fn push(&mut self, text: String, level: usize, folders: &Folders) {
        let key = (
            text.clone(),
            level,
            folders.certain.clone(),
            folders.bases.clone(),
            folders.unknown,
        );
        if self.seen.insert(key) {
            self.pending.push_back(Item {
                text,
                level,
                folders: folders.clone(),
            });
        }
    }
}

/// The refusal of the first path that a command with a run-time first word
/// hands to a shell and that leaves the workspace. `outer` holds the folders of
/// the command line, and `judged` what the reading by name has already judged.
pub(super) fn rejection(
    command: &str,
    judge: &Judge<'_>,
    outer: Folders,
    judged: &Judged,
) -> Option<BashPathConfinementRejection> {
    // Without an expansion there is no word that is known only at run time.
    if !command.contains(['$', '`']) {
        return None;
    }
    let root = judge.root;
    let mut queue = Queue::default();
    queue.push(command.to_string(), 0, &outer);
    let mut readings = 0;
    let mut built = 0;
    // What the texts read so far write for run-time words.
    let mut named = Named {
        source: command.to_string(),
        ..Named::default()
    };
    let past_the_bounds = || {
        Some(unread(
            root,
            format!(
                "shell text behind words known only at run time passes the limit of {MAX_LEVELS} levels, {MAX_TEXTS} texts, or {MAX_READINGS} tool readings for one command, so it cannot be proven to remain in the workspace"
            ),
        ))
    };
    let mut texts = 0;
    while let Some(item) = queue.pending.pop_front() {
        if item.level > MAX_LEVELS || texts > MAX_TEXTS {
            return past_the_bounds();
        }
        // The texts that the reading by name finds in this one, each judged
        // from here; then those behind a run-time word.
        let Some(found) = texts_in(&item.text, readings) else {
            continue;
        };
        readings = found.readings;
        if found.overflow {
            return past_the_bounds();
        }
        let mut inner: Vec<(String, Folders)> = found
            .found
            .into_iter()
            .map(|text| (text, item.folders.clone()))
            .collect();
        let candidates = readings_of(&item.text, &mut named, &mut built);
        if built > MAX_BUILT {
            return past_the_bounds();
        }
        let mut read = HashSet::new();
        for reading in candidates {
            let (candidate, whole) = match reading {
                Reading::Command(candidate) => (candidate, true),
                Reading::Tools(candidate) => (candidate, false),
                // One line with an open quote runs nothing in a shell, and the
                // program here may well be no shell.
                Reading::Option(value) => {
                    if value.contains('\n') || is_readable(&value) {
                        inner.push((value, item.folders.clone()));
                    }
                    continue;
                }
            };
            if !read.insert((candidate.clone(), whole)) {
                continue;
            }
            let folders = if whole {
                match judge.text(&candidate, &item.folders) {
                    Ok(folders) => folders,
                    Err(finding) => return Some(refusal(finding, root)),
                }
            } else {
                item.folders.clone()
            };
            // A built command that cannot be read is judged no further; the
            // text it was built from is.
            let Some(found) = texts_in(&candidate, readings) else {
                continue;
            };
            readings = found.readings;
            if found.overflow {
                return past_the_bounds();
            }
            inner.extend(found.found.into_iter().map(|text| (text, folders.clone())));
        }
        for (text, from) in inner {
            // A text that the reading by name has judged from the same folders
            // has the same answer.
            let key = (text, from);
            let folders = match judged.get(&key) {
                Some(folders) => folders.clone(),
                None => match judge.text(&key.0, &key.1) {
                    Ok(folders) => folders,
                    Err(finding) => return Some(refusal(finding, root)),
                },
            };
            let (text, _) = key;
            let before = queue.seen.len();
            queue.push(text, item.level + 1, &folders);
            texts += queue.seen.len() - before;
        }
    }
    None
}
