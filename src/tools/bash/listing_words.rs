//! Issue #1662: the listing class, read from the words of a command so that it
//! does not depend on one spelling. It only adds to what the fixed texts
//! refuse; nothing here admits a command, and nothing here runs one.

/// The limit of nesting. A command that goes beyond it is in the class.
const MAX_DEPTH: usize = 16;
/// The limit of the work of reading parentheses a second time, per character of
/// a text and in addition to that. A command that goes beyond it is in the
/// class, and the time stays in proportion to the length.
const REREAD_PER_CHAR: usize = 4;
const REREAD_EXTRA: usize = 4096;
/// Words in front of the program that do not change what runs.
const RESERVED: &[&str] = &[
    "!", "{", "}", "if", "then", "else", "elif", "fi", "while", "until", "do", "done",
];
const SHELLS: &[&str] = &["sh", "bash", "dash", "zsh", "ksh"];
/// Programs that handle a path as a name.
const NOT_READERS: &[&str] = &[
    "echo", "printf", "ls", "stat", "test", "[", "[[", "file", "realpath", "readlink", "dirname",
    "basename",
];

pub(super) fn matches(command: &str) -> bool {
    read(command, 0)
}

/// Whether the command text, or a text inside it, is in the class.
fn read(text: &str, depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return true;
    }
    let mut reader = Reader::new(text, depth);
    reader.script();
    reader.listed()
}

/// Whether one of the commands of a script, or of its bodies, is in the class.
fn judge(script: &Script) -> bool {
    // Asked once for each command, however many bodies it has.
    let shells: Vec<bool> = script.commands.iter().map(reads_stdin_script).collect();
    script
        .commands
        .iter()
        .zip(&shells)
        .any(|(command, &shell)| {
            let depth = command.depth;
            lists(command, depth)
                || (shell && command.strings.iter().any(|text| read(text, depth + 1)))
        })
        || script.bodies.iter().any(|body| {
            if shells.get(body.owner) == Some(&true) {
                return read(&body.text, body.depth + 1);
            }
            // A body can hold substitutions.
            !body.quoted && {
                let mut expanded = Reader::new("", body.depth);
                expanded.expansions(&body.text);
                expanded.listed()
            }
        })
}

/// One simple command: its words without quotes, the files it reads by a
/// redirect, and its here-strings.
#[derive(Default)]
struct Simple {
    words: Vec<String>,
    inputs: Vec<String>,
    strings: Vec<String>,
    /// How many reserved words stand in front.
    reserved: usize,
    /// The nesting at which the command stands.
    depth: usize,
}

struct Heredoc {
    owner: usize,
    delimiter: String,
    quoted: bool,
    tabs: bool,
}

struct Body {
    owner: usize,
    quoted: bool,
    text: String,
    depth: usize,
}

/// The commands of one script: a whole text, or a substitution inside it.
#[derive(Default)]
struct Script {
    commands: Vec<Simple>,
    current: Simple,
    pending: Vec<Heredoc>,
    bodies: Vec<Body>,
    cases: usize,
    in_pattern: bool,
    /// Subshells that are open.
    open: usize,
    /// Set for a substitution, which its closing parenthesis ends.
    closes: bool,
}

#[derive(Default)]
struct Reader {
    chars: Vec<char>,
    at: usize,
    depth: usize,
    /// The script that is read now.
    script: Script,
    /// The substitutions that were read.
    substitutions: Vec<Script>,
    /// Command texts that are read on their own, each with its nesting.
    nested: Vec<(usize, String)>,
    /// An expansion that lists names was read.
    names: bool,
    /// The characters covered by parentheses that are read a second time.
    reread: usize,
    /// A limit was reached; the command is then in the class.
    partial: bool,
    /// Set when a `[[` has no end; later ones are read as ordinary words.
    plain_brackets: bool,
}

impl Reader {
    fn new(text: &str, depth: usize) -> Self {
        Self {
            chars: text.chars().collect(),
            depth,
            ..Self::default()
        }
    }

    fn peek(&self, offset: usize) -> Option<char> {
        self.chars.get(self.at + offset).copied()
    }

    fn script(&mut self) {
        while let Some(ch) = self.peek(0) {
            match ch {
                ' ' | '\t' => self.at += 1,
                '\\' if self.peek(1) == Some('\n') => self.at += 2,
                '#' => self.comment(),
                '\n' => {
                    self.at += 1;
                    // The `in` of a `case` may stand on a later line.
                    if !self.awaits_in() {
                        self.end_command();
                    }
                    self.heredoc_bodies();
                }
                ';' => {
                    self.at += 1;
                    let mut ends_clause = false;
                    while matches!(self.peek(0), Some(';' | '&')) {
                        self.at += 1;
                        ends_clause = true;
                    }
                    self.end_command();
                    self.script.in_pattern |= ends_clause && self.script.cases > 0;
                }
                '<' | '>' => self.redirect(),
                '&' if self.peek(1) == Some('>') => self.redirect(),
                '&' | '|' => {
                    self.at += 1;
                    if matches!(self.peek(0), Some('&' | '|')) {
                        self.at += 1;
                    }
                    self.end_command();
                }
                '(' => self.open_paren(),
                ')' => {
                    self.at += 1;
                    if self.script.in_pattern {
                        self.script.current = Simple::default();
                        self.script.in_pattern = false;
                        continue;
                    }
                    self.end_command();
                    if self.script.open > 0 {
                        self.script.open -= 1;
                    } else if self.script.closes {
                        return;
                    }
                }
                _ => {
                    let (word, quoted) = self.word();
                    let descriptor = !quoted
                        && matches!(self.peek(0), Some('<' | '>'))
                        && !word.is_empty()
                        && word.chars().all(|ch| ch.is_ascii_digit());
                    if !descriptor {
                        let opens = !quoted && word == "[[" && self.starts_command();
                        self.push(word);
                        if opens {
                            self.bracket_words();
                        }
                    }
                }
            }
        }
        self.end_command();
    }

    fn end_command(&mut self) {
        let current = &self.script.current;
        if !current.words.is_empty() || !current.inputs.is_empty() || !current.strings.is_empty() {
            let mut command = std::mem::take(&mut self.script.current);
            command.depth = self.depth;
            self.script.commands.push(command);
        }
    }

    /// Whether the next word is the first word of a command.
    fn starts_command(&self) -> bool {
        let current = &self.script.current;
        let front = current.reserved;
        !self.script.in_pattern
            && (current.words.len() == front
                || (current.words.len() == front + 1 && current.words[front] == "time"))
    }

    /// Whether a `case` has its subject and no `in` yet.
    fn awaits_in(&self) -> bool {
        let current = &self.script.current;
        let front = current.reserved;
        current.words.len() == front + 2 && current.words[front] == "case"
    }

    /// The rest of a `[[ ]]` command, whose operators and parentheses do not
    /// separate commands.
    fn bracket_words(&mut self) {
        if self.plain_brackets {
            return;
        }
        let start = self.at;
        while let Some(ch) = self.peek(0) {
            match ch {
                ' ' | '\t' | '\n' | ';' | '&' | '|' | '<' | '>' | '(' | ')' => self.at += 1,
                '#' => self.comment(),
                _ => {
                    let (word, quoted) = self.word();
                    if !quoted && word == "]]" {
                        return;
                    }
                }
            }
        }
        self.at = start;
        self.plain_brackets = true;
    }

    fn comment(&mut self) {
        while self.peek(0).is_some_and(|ch| ch != '\n') {
            self.at += 1;
        }
    }

    /// Reads the commands from the parenthesis that is here to the one that
    /// closes it.
    fn substitution(&mut self) {
        if self.depth >= MAX_DEPTH {
            self.partial = true;
            self.balanced('(', ')');
            return;
        }
        let inner = Script {
            closes: true,
            ..Script::default()
        };
        let outer = std::mem::replace(&mut self.script, inner);
        self.at += 1;
        self.depth += 1;
        self.script();
        self.depth -= 1;
        let inner = std::mem::replace(&mut self.script, outer);
        self.substitutions.push(inner);
    }

    /// Whether what was read is in the class.
    fn listed(&self) -> bool {
        self.partial
            || self.names
            || std::iter::once(&self.script)
                .chain(&self.substitutions)
                .any(judge)
            || self
                .nested
                .iter()
                .any(|(depth, text)| read(text, depth + 1))
    }

    /// Takes over what an inner reader found outside its own commands.
    fn take_from(&mut self, inner: &mut Reader) {
        self.names |= inner.names;
        self.partial |= inner.partial;
        self.nested.append(&mut inner.nested);
        self.substitutions.append(&mut inner.substitutions);
    }

    fn push(&mut self, word: String) {
        let script = &mut self.script;
        if script.in_pattern {
            if word == "esac" {
                script.cases = script.cases.saturating_sub(1);
                script.in_pattern = false;
            }
            return;
        }
        if word == "esac" && script.current.words.is_empty() {
            script.cases = script.cases.saturating_sub(1);
        }
        let front = script.current.reserved;
        if front == script.current.words.len() && RESERVED.contains(&word.as_str()) {
            script.current.reserved += 1;
        }
        let opens_case = word == "in"
            && script
                .current
                .words
                .get(front)
                .is_some_and(|first| first == "case");
        script.current.words.push(word);
        if opens_case {
            self.end_command();
            self.script.cases += 1;
            self.script.in_pattern = true;
        }
    }

    /// A subshell, an arithmetic command, or a function definition.
    fn open_paren(&mut self) {
        // Otherwise these are subshells.
        if let Some(inner) = self.arithmetic() {
            self.expansions(&inner);
            return;
        }
        self.at += 1;
        if self.script.in_pattern {
            return;
        }
        let mut after = 0;
        while matches!(self.peek(after), Some(' ' | '\t')) {
            after += 1;
        }
        let current = &mut self.script.current;
        if !current.words.is_empty() && self.chars.get(self.at + after) == Some(&')') {
            current.words.pop();
            current.reserved = current.reserved.min(current.words.len());
            self.at += after + 1;
        } else {
            self.script.open += 1;
        }
        self.end_command();
    }

    fn redirect(&mut self) {
        let mut operator = String::new();
        while operator.len() < 3
            && let Some(ch @ ('<' | '>' | '&' | '|')) = self.peek(0)
        {
            operator.push(ch);
            self.at += 1;
        }
        let tabs = operator == "<<" && self.peek(0) == Some('-');
        self.at += usize::from(tabs);
        // A substituted process opens a command of its own.
        if self.peek(0) == Some('(') {
            return;
        }
        while matches!(self.peek(0), Some(' ' | '\t')) {
            self.at += 1;
        }
        let (word, quoted) = self.word();
        match operator.as_str() {
            "<<" => self.script.pending.push(Heredoc {
                owner: self.script.commands.len(),
                delimiter: word,
                quoted,
                tabs,
            }),
            "<<<" => self.script.current.strings.push(word),
            "<" | "<>" => self.script.current.inputs.push(word),
            _ => {}
        }
    }

    fn heredoc_bodies(&mut self) {
        for heredoc in std::mem::take(&mut self.script.pending) {
            let mut text = String::new();
            while self.at < self.chars.len() {
                let rest = &self.chars[self.at..];
                let end = rest.iter().position(|ch| *ch == '\n');
                let line: String = rest[..end.unwrap_or(rest.len())].iter().collect();
                let start = self.at;
                self.at += end.map_or(rest.len(), |end| end + 1);
                let ends = if heredoc.tabs {
                    line.trim_start_matches('\t') == heredoc.delimiter
                } else {
                    line == heredoc.delimiter
                };
                if ends {
                    break;
                }
                // In a substitution the delimiter may stand in front of the
                // closing parenthesis.
                let text_of_line = if heredoc.tabs {
                    line.trim_start_matches('\t')
                } else {
                    &line
                };
                if self.script.closes
                    && !heredoc.delimiter.is_empty()
                    && text_of_line
                        .strip_prefix(&heredoc.delimiter)
                        .is_some_and(|after| after.starts_with(')'))
                {
                    let before = line.len() - text_of_line.len() + heredoc.delimiter.len();
                    self.at = start + line[..before].chars().count();
                    break;
                }
                text.push_str(&line);
                text.push('\n');
            }
            self.script.bodies.push(Body {
                owner: heredoc.owner,
                quoted: heredoc.quoted,
                text,
                depth: self.depth,
            });
        }
    }

    /// The next word without its quotes, and whether any part was quoted.
    fn word(&mut self) -> (String, bool) {
        let mut word = String::new();
        let mut quoted = false;
        while let Some(ch) = self.peek(0) {
            match ch {
                ' ' | '\t' | '\n' | ';' | '&' | '|' | '<' | '>' | ')' => break,
                // An array value.
                '(' if word.ends_with('=') => {
                    let inner = self.balanced('(', ')');
                    self.words_only(&inner);
                }
                // A pattern such as `*( )` in an argument or a label.
                '(' if is_group_prefix(&word) && self.takes_pattern() => {
                    let inner = self.balanced('(', ')');
                    self.expansions(&inner);
                    word.push_str("()");
                }
                '(' => break,
                '\\' => {
                    if let Some(next) = self.peek(1)
                        && next != '\n'
                    {
                        quoted = true;
                        word.push(next);
                    }
                    self.at += 2;
                }
                '\'' => {
                    quoted = true;
                    self.at += 1;
                    while let Some(ch) = self.peek(0) {
                        self.at += 1;
                        if ch == '\'' {
                            break;
                        }
                        word.push(ch);
                    }
                }
                '"' => {
                    quoted = true;
                    self.at += 1;
                    self.double_quoted(&mut word);
                }
                '$' => self.dollar(&mut word, false),
                '`' => self.backtick(&mut word),
                _ => {
                    word.push(ch);
                    self.at += 1;
                }
            }
        }
        (word, quoted)
    }

    /// Whether the word being read is not the first word of a command.
    fn takes_pattern(&self) -> bool {
        let current = &self.script.current;
        self.script.in_pattern || current.words.len() > current.reserved
    }

    fn double_quoted(&mut self, word: &mut String) {
        while let Some(ch) = self.peek(0) {
            match ch {
                '"' => {
                    self.at += 1;
                    return;
                }
                '\\' => {
                    match self.peek(1) {
                        Some('\n') | None => {}
                        Some(next @ ('$' | '`' | '"' | '\\')) => word.push(next),
                        Some(next) => word.extend(['\\', next]),
                    }
                    self.at += 2;
                }
                '$' => self.dollar(word, true),
                '`' => self.backtick(word),
                _ => {
                    word.push(ch);
                    self.at += 1;
                }
            }
        }
    }

    /// A `$` form; an expansion leaves `$` in the word.
    fn dollar(&mut self, word: &mut String, in_quotes: bool) {
        match self.peek(1) {
            Some('(') => {
                self.at += 1;
                if let Some(inner) = self.arithmetic() {
                    self.expansions(&inner);
                } else {
                    self.substitution();
                }
                word.push('$');
            }
            Some('{') => {
                self.at += 1;
                let inner = self.balanced('{', '}');
                self.names |= lists_names(&inner);
                self.expansions(&inner);
                word.push('$');
            }
            Some('\'') if !in_quotes => {
                self.at += 2;
                while let Some(ch) = self.peek(0) {
                    self.at += 1;
                    match ch {
                        '\'' => break,
                        '\\' => {
                            word.extend(self.peek(0));
                            self.at += 1;
                        }
                        _ => word.push(ch),
                    }
                }
            }
            // The quoted part is read next.
            Some('"') if !in_quotes => self.at += 1,
            _ => {
                word.push('$');
                self.at += 1;
            }
        }
    }

    fn backtick(&mut self, word: &mut String) {
        self.at += 1;
        let mut inner = String::new();
        while let Some(ch) = self.peek(0) {
            self.at += 1;
            match ch {
                '`' => break,
                '\\' if matches!(self.peek(0), Some('`' | '\\' | '$')) => {
                    inner.extend(self.peek(0));
                    self.at += 1;
                }
                _ => inner.push(ch),
            }
        }
        self.nested.push((self.depth, inner));
        word.push('$');
    }

    /// The inside of two parentheses that open here and close together, as
    /// those of arithmetic do. The reader moves only when they do.
    fn arithmetic(&mut self) -> Option<String> {
        if self.peek(1) != Some('(') {
            return None;
        }
        if self.reread > self.chars.len() * REREAD_PER_CHAR + REREAD_EXTRA {
            self.partial = true;
            return None;
        }
        let start = self.at;
        let inner = self.balanced('(', ')');
        let mut second = Reader::new(&inner, self.depth);
        second.balanced('(', ')');
        if inner.ends_with(')') && second.at == second.chars.len() {
            return Some(inner);
        }
        self.reread += self.at - start;
        self.at = start;
        None
    }

    /// The text between the pair that opens here.
    fn balanced(&mut self, open: char, close: char) -> String {
        let start = self.at + 1;
        let mut depth = 0usize;
        let mut quote = None;
        while let Some(ch) = self.peek(0) {
            self.at += 1;
            match quote {
                Some('"') if ch == '\\' => self.at += 1,
                Some(end) if ch == end => quote = None,
                Some(_) => {}
                None if ch == '\\' => self.at += 1,
                None if matches!(ch, '\'' | '"') => quote = Some(ch),
                None if ch == open => depth += 1,
                None if ch == close => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return self.chars[start..self.at - 1].iter().collect();
                    }
                }
                None => {}
            }
        }
        self.chars.iter().skip(start).collect()
    }

    /// The expansions of a text that is expanded and is no command.
    fn expansions(&mut self, text: &str) {
        if self.depth >= MAX_DEPTH {
            self.partial = true;
            return;
        }
        let mut inner = Reader::new(text, self.depth + 1);
        let mut sink = String::new();
        while let Some(ch) = inner.peek(0) {
            match ch {
                '\\' => inner.at += 2,
                '$' => inner.dollar(&mut sink, true),
                '`' => inner.backtick(&mut sink),
                _ => inner.at += 1,
            }
        }
        self.take_from(&mut inner);
    }

    /// The expansions inside words that are no commands.
    fn words_only(&mut self, text: &str) {
        if self.depth >= MAX_DEPTH {
            self.partial = true;
            return;
        }
        let mut inner = Reader::new(text, self.depth + 1);
        inner.script();
        self.take_from(&mut inner);
    }
}

/// Whether a parenthesis behind the word opens a pattern group.
fn is_group_prefix(word: &str) -> bool {
    word.ends_with(['?', '*', '+', '@']) || (word.len() > 1 && word.ends_with('!'))
}

/// Whether the inside of `${ }` expands to every name with a prefix.
fn lists_names(inner: &str) -> bool {
    inner
        .strip_prefix('!')
        .and_then(|rest| rest.strip_suffix('@').or_else(|| rest.strip_suffix('*')))
        .is_some_and(|name| !name.is_empty() && name.chars().all(is_name_char))
}

fn is_name_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

fn is_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let name = name.strip_suffix('+').unwrap_or(name);
    let name = name.split_once('[').map_or(name, |(name, _)| name);
    !name.is_empty()
        && !name.starts_with(|ch: char| ch.is_ascii_digit())
        && name.chars().all(is_name_char)
}

fn base_name(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

/// The words after the leading options; `valued` names the options whose
/// value is the next word.
fn after_options<'a>(args: &'a [String], valued: &str) -> &'a [String] {
    let mut at = 0;
    while let Some(option) = args.get(at).and_then(|arg| arg.strip_prefix('-')) {
        let takes_next = option.len() == 1 && valued.contains(option);
        at += 1 + usize::from(takes_next);
    }
    args.get(at..).unwrap_or_default()
}

/// Whether the command, behind reserved words and launchers, is in the class.
fn lists(command: &Simple, depth: usize) -> bool {
    if command
        .inputs
        .iter()
        .any(|path| is_process_environment(path))
    {
        return true;
    }
    let mut words = command.words.as_slice();
    loop {
        let Some((program, args)) = words.split_first() else {
            return false;
        };
        words = match program.as_str() {
            word if is_assignment(word) || RESERVED.contains(&word) => args,
            "function" => args.get(1..).unwrap_or_default(),
            // A lookup of a name runs nothing.
            "command"
                if args
                    .iter()
                    .take_while(|arg| arg.starts_with('-'))
                    .any(|arg| arg.contains(['v', 'V'])) =>
            {
                return false;
            }
            "command" | "builtin" | "nohup" | "setsid" | "time" => after_options(args, ""),
            "exec" => after_options(args, "a"),
            "nice" => after_options(args, "n"),
            "stdbuf" => after_options(args, "ioe"),
            "timeout" => after_options(args, "sk").get(1..).unwrap_or_default(),
            name if is_launcher_env(name) => match env_call(args) {
                EnvCall::Runs(words) => words,
                EnvCall::Text(text) => return read(&text, depth + 1),
                EnvCall::Lists => return true,
                EnvCall::Help => return false,
            },
            _ => return program_lists(program, args, depth),
        };
    }
}

/// Whether the program word is `env`.
fn is_launcher_env(program: &str) -> bool {
    let lower = program.to_ascii_lowercase();
    lower == "env" || (lower.starts_with('/') && lower.ends_with("/bin/env"))
}

enum EnvCall<'a> {
    Runs(&'a [String]),
    /// A program given as one text.
    Text(String),
    /// No program: the call prints the values.
    Lists,
    Help,
}

fn env_call(args: &[String]) -> EnvCall<'_> {
    let mut at = 0;
    while let Some(arg) = args.get(at) {
        if arg == "--" {
            at += 1;
            break;
        }
        if arg == "--help" || arg == "--version" {
            return EnvCall::Help;
        }
        if let Some(long) = arg.strip_prefix("--") {
            if let Some(text) = long.strip_prefix("split-string=") {
                return EnvCall::Text(joined(text, args.get(at + 1..)));
            }
            if long == "split-string" {
                return EnvCall::Text(joined("", args.get(at + 1..)));
            }
            at += usize::from(long == "unset" || long == "chdir");
        } else if let Some(cluster) = arg.strip_prefix('-') {
            if let Some((index, option)) = cluster
                .char_indices()
                .find(|(_, option)| "uCPS".contains(*option))
            {
                let value = &cluster[index + 1..];
                if option == 'S' {
                    return EnvCall::Text(joined(value, args.get(at + 1..)));
                }
                at += usize::from(value.is_empty());
            }
        } else if !arg.contains('=') {
            break;
        }
        at += 1;
    }
    while args.get(at).is_some_and(|arg| arg.contains('=')) {
        at += 1;
    }
    match args.get(at..) {
        Some(words) if !words.is_empty() => EnvCall::Runs(words),
        _ => EnvCall::Lists,
    }
}

fn joined(first: &str, rest: Option<&[String]>) -> String {
    format!("env {first} {}", rest.unwrap_or_default().join(" "))
}

fn program_lists(program: &str, args: &[String], depth: usize) -> bool {
    if reads_process_environment(program, args) {
        return true;
    }
    match program {
        "set" => args.is_empty(),
        "export" | "readonly" => only_options(args, "fn"),
        "declare" | "typeset" => only_options(args, "fF"),
        "compgen" => compgen_lists(args),
        "eval" => read(&args.join(" "), depth + 1),
        name if SHELLS.contains(&base_name(name)) => {
            shell_script(args).is_some_and(|script| read(script, depth + 1))
        }
        _ => false,
    }
}

/// Whether the call is the listing form of the builtin.
fn only_options(args: &[String], others: &str) -> bool {
    args.iter().all(|arg| {
        arg.starts_with(['-', '+']) && !arg.chars().skip(1).any(|ch| others.contains(ch))
    })
}

fn compgen_lists(args: &[String]) -> bool {
    let mut args = args.iter();
    while let Some(cluster) = args.next().and_then(|arg| arg.strip_prefix('-')) {
        for (index, option) in cluster.char_indices() {
            match option {
                'v' | 'e' => return true,
                'A' | 'o' | 'G' | 'W' | 'F' | 'C' | 'X' | 'P' | 'S' => {
                    let attached = &cluster[index + 1..];
                    let value = if attached.is_empty() {
                        args.next().map_or("", String::as_str)
                    } else {
                        attached
                    };
                    if option == 'A' && matches!(value, "variable" | "export") {
                        return true;
                    }
                    break;
                }
                _ => {}
            }
        }
    }
    false
}

/// The script of a `-c` call.
fn shell_script(args: &[String]) -> Option<&str> {
    let mut command = false;
    let mut at = 0;
    while let Some(arg) = args.get(at) {
        if !arg.starts_with(['-', '+']) {
            break;
        }
        at += 1;
        if arg == "--" {
            break;
        }
        if !arg.starts_with("--") {
            command |= arg.starts_with('-') && arg.contains('c');
            at += usize::from(arg.ends_with(['o', 'O']));
        }
    }
    command.then(|| args.get(at)).flatten().map(String::as_str)
}

/// A shell that takes its commands from its input.
fn reads_stdin_script(command: &Simple) -> bool {
    let mut words = command
        .words
        .iter()
        .skip_while(|word| is_assignment(word) || RESERVED.contains(&word.as_str()));
    words
        .next()
        .is_some_and(|program| SHELLS.contains(&base_name(program)))
        && {
            let args: Vec<&String> = words.collect();
            args.iter().any(|arg| *arg == "-s")
                || args
                    .iter()
                    .all(|arg| arg.starts_with('-') && !arg.contains('c'))
        }
}

fn reads_process_environment(program: &str, args: &[String]) -> bool {
    match base_name(program) {
        name if NOT_READERS.contains(&name) => false,
        "grep" | "egrep" | "fgrep" | "rg" => {
            // Only the file operands are paths.
            let mut given = false;
            let mut operands = Vec::new();
            let mut args = args.iter();
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "-e" | "--regexp" => {
                        given = true;
                        args.next();
                    }
                    "-f" | "--file" => {
                        given = true;
                        if args.next().is_some_and(|path| is_process_environment(path)) {
                            return true;
                        }
                    }
                    option if option.starts_with('-') && option.len() > 1 => {}
                    _ => operands.push(arg),
                }
            }
            operands
                .iter()
                .skip(usize::from(!given))
                .any(|path| is_process_environment(path))
        }
        _ => args.iter().any(|arg| is_process_environment(arg)),
    }
}

/// Whether the word, or the value of an assignment-like word, is the
/// environment file of a process.
fn is_process_environment(word: &str) -> bool {
    let value = word.split_once('=').map(|(_, value)| value);
    std::iter::once(word).chain(value).any(|path| {
        let parts: Vec<&str> = path
            .split('/')
            .filter(|part| !part.is_empty() && *part != ".")
            .collect();
        path.starts_with('/')
            && matches!(
                parts.as_slice(),
                ["proc", _, "environ"] | ["proc", _, "task", _, "environ"]
            )
    })
}
