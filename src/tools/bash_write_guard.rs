use std::path::Path;

use super::bash::path_tokens::CrMode;
use super::shell_lexical;

mod ansi_c_quoting;
mod command_prefix;
mod option_directory;
pub(crate) mod verifier_mutation;
mod working_directory;

pub(super) use working_directory::Inspection;

/// Reads the working-directory candidates of a command for the second-stage
/// (`bash.rs`) path inspection.
pub(super) fn inspect_working_directory(command: &str, root: &Path) -> Inspection {
    working_directory::inspect(command, Some(root))
}

/// How the words after a shell's name select its program (Issue #1630 shares
/// this reader between the Verify rules and the text reader).
pub(super) enum ShellForm {
    /// `-c` (alone or in a cluster) before the script operand; the value is the
    /// index of the command string, if there is one.
    Command(Option<usize>),
    /// No script operand: the shell reads its program from stdin.
    Stdin,
    /// A script operand (or `--version`/`--help`).
    Script,
}

pub(super) fn shell_form(arguments: &[String]) -> ShellForm {
    // `-s` reads the script from stdin, but a later `-c` still wins and the
    // words after `-s` are positional parameters, not a script operand.
    let mut reads_stdin = false;
    let mut command = false;
    let operand = |index: usize| ShellForm::Command((index < arguments.len()).then_some(index));
    let mut index = 0;
    while index < arguments.len() {
        let argument = arguments[index].as_str();
        index += 1;
        if argument == "--" || (command && argument == "-") {
            return if command {
                operand(index)
            } else if index < arguments.len() && !reads_stdin {
                ShellForm::Script
            } else {
                ShellForm::Stdin
            };
        }
        if let Some(long) = argument.strip_prefix("--") {
            match long {
                "version" | "help" if !command => {
                    return if reads_stdin {
                        ShellForm::Stdin
                    } else {
                        ShellForm::Script
                    };
                }
                "rcfile" | "init-file" => index += 1,
                _ => {}
            }
            continue;
        }
        if argument == "-" {
            return ShellForm::Stdin;
        }
        let mut chars = argument.chars();
        let sign = chars.next();
        if !matches!(sign, Some('-' | '+')) || argument.len() == 1 {
            return if command {
                operand(index - 1)
            } else if reads_stdin {
                ShellForm::Stdin
            } else {
                ShellForm::Script
            };
        }
        for ch in chars {
            match ch {
                'c' if sign == Some('-') => command = true,
                's' if sign == Some('-') => reads_stdin = true,
                // `-o name` and `-O name` take the next word.
                // The cluster goes on after the value is taken: `-oc name` is `-c`.
                'o' | 'O' => index += 1,
                _ => {}
            }
        }
    }
    if command {
        ShellForm::Command(None)
    } else {
        ShellForm::Stdin
    }
}

/// The program that runs after the prefix words of one command (Issue #1630).
/// `None` when the chain cannot be resolved or runs nothing.
pub(super) fn program_after_prefixes(words: &[&str]) -> Option<(String, Vec<String>)> {
    match command_prefix::resolve(words) {
        command_prefix::Resolution::Program {
            program, arguments, ..
        } => Some((program, arguments)),
        _ => None,
    }
}

/// Whether the flat reading agrees with a shell around every `$( )`, `${ }`,
/// and pair of backticks: the same quote is open at its end, and no `#` stands
/// where only one of the two takes it for a comment. A `${ }` inside double
/// quotes that holds both kinds of quote counts as not.
fn quotes_stay_paired(command: &str) -> bool {
    let chars: Vec<char> = command.chars().collect();
    let mut quote = None;
    // Where a `#` starts a comment.
    let mut at_word_start = true;
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if quote != Some('\'') && opens_expansion(&chars, index) {
            let Some(end) = expansion_end(&chars, index) else {
                return false;
            };
            if flat_quote_after(quote, &chars[index..end]) != quote {
                return false;
            }
            // Behind an expansion, and inside one that is not quoted, a `#`
            // does not start what the flat reading takes for a comment.
            if quote.is_none()
                && (chars.get(end) == Some(&'#') || holds_broken_off_hash(&chars[index..end]))
            {
                return false;
            }
            at_word_start = false;
            index = end;
            continue;
        }
        match (quote, ch) {
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (Some('\''), _) => {}
            (_, '\\') => {
                // A line continuation keeps the state; an escape ends it.
                at_word_start &= chars.get(index + 1) == Some(&'\n');
                index += 1;
            }
            (Some(_), _) => {}
            (None, '\'' | '"') => {
                quote = Some(ch);
                at_word_start = false;
            }
            // A comment holds no quote that opens anything.
            (None, '#') if at_word_start => {
                while index + 1 < chars.len() && chars[index + 1] != '\n' {
                    index += 1;
                }
            }
            (None, _) => at_word_start = " \t\n;&|()<>".contains(ch),
        }
        index += 1;
    }
    true
}

/// Whether `$(`, `${`, or a backtick stands at `index`.
fn opens_expansion(chars: &[char], index: usize) -> bool {
    match chars[index] {
        '`' => true,
        '$' => matches!(chars.get(index + 1), Some('(' | '{')),
        _ => false,
    }
}

/// The index after the expansion that opens at `index`.
fn expansion_end(chars: &[char], index: usize) -> Option<usize> {
    if chars[index] == '`' {
        closing_backtick(chars, index)
    } else {
        paired_end(chars, index + 1, 0)
    }
}

/// Whether an unquoted `#` in `region` follows a blank or a sign.
fn holds_broken_off_hash(region: &[char]) -> bool {
    let mut quote = None;
    let mut index = 0;
    while index < region.len() {
        match (quote, region[index]) {
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (Some('\''), _) => {}
            (_, '\\') => index += 1,
            (Some(_), _) => {}
            (None, ch @ ('\'' | '"')) => quote = Some(ch),
            (None, '#') if index > 0 && " \t\n;&|()<>}`".contains(region[index - 1]) => {
                return true;
            }
            (None, _) => {}
        }
        index += 1;
    }
    false
}

/// The most words in front of a program that are followed.
const MAX_HEAD_WORDS: usize = 64;

/// The commands of `text` from the first one with an expansion where the program
/// is named, without it and led by the default it names. Written from what was
/// read, so that a variable stays one and nothing else gains a meaning; the
/// redirections are left to the reading of `text`. `Some(None)` without such a
/// command; `None` when `text` cannot be read.
pub(super) fn commands_behind_expansions(text: &str) -> Option<Option<String>> {
    const DELIMITERS: &str = " \t\n;&|()<>";
    let view = shell_lexical::write_guard_view(text)?;
    let chars: Vec<char> = view.text.chars().chain(['\n']).collect();
    let mut out = String::new();
    // The words of the present command, and where it and its last word begin.
    let mut words: Vec<String> = Vec::new();
    let (mut command_start, mut word_start, mut behind) = (0, 0, None);
    // `named`: the program is known, so the later words are its arguments.
    let (mut named, mut redirect, mut started, mut stripped) = (false, false, false, false);
    let mut quote = None;
    // Where the braces of the defaults being read close.
    let mut closers = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        if closers.last() == Some(&index) {
            closers.pop();
            index += 1;
            continue;
        }
        let ch = chars[index];
        if quote != Some('\'') && opens_expansion(&chars, index) {
            let end = expansion_end(&chars, index)?;
            // A path that goes on behind it is a word with a variable.
            let mut at_program =
                !named && !redirect && out.len() == word_start && chars.get(end) != Some(&'/');
            if at_program {
                const NEXT: &str = "\u{1}";
                let head: Vec<&str> = words
                    .iter()
                    .map(String::as_str)
                    .skip_while(|word| is_environment_assignment(word))
                    .chain([NEXT])
                    .collect();
                at_program = match command_prefix::resolve(&head) {
                    command_prefix::Resolution::Program { program, .. } => {
                        named = program != NEXT;
                        !named
                    }
                    command_prefix::Resolution::Undecidable { .. } => return None,
                    _ => false,
                };
                if !named && words.len() > MAX_HEAD_WORDS {
                    return None;
                }
            }
            if at_program {
                behind.get_or_insert(command_start);
                stripped = true;
                match default_start(&chars[index..end]) {
                    Some(start) => {
                        closers.push(end - 1);
                        index += start;
                    }
                    None => index = end,
                }
            } else {
                out.push_str(if quote.is_some() { "\"$_\"" } else { "$_" });
                index = end;
            }
            continue;
        }
        index += 1;
        match (quote, ch) {
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (Some('\''), _) => push_literal(&mut out, ch),
            (_, '\\') => {
                let next = *chars.get(index)?;
                index += 1;
                if quote.is_some() && !"$`\"\\\n".contains(next) {
                    push_literal(&mut out, '\\');
                }
                if next != '\n' {
                    push_literal(&mut out, next);
                }
            }
            (_, '$') => {
                // The name goes with it, so that quotes end behind the name.
                let rest = chars[index..].iter();
                let name: String = rest
                    .take_while(|next| next.is_ascii_alphanumeric() || **next == '_')
                    .collect();
                index += name.len();
                let marks = ["", "\""][usize::from(quote.is_some() && !name.is_empty())];
                out.extend([marks, "$", &name, marks]);
            }
            (Some(_), _) => push_literal(&mut out, ch),
            (None, '\'' | '"') => {
                quote = Some(ch);
                started = true;
            }
            (None, _) if DELIMITERS.contains(ch) => {
                // `2>` names a descriptor, not a word of the command.
                let descriptor = matches!(ch, '<' | '>')
                    && out[word_start..].chars().all(|c| c.is_ascii_digit());
                if redirect || descriptor {
                    // `>&` and `>|` go on to their target.
                    redirect = out.len() == word_start || descriptor;
                    out.truncate(word_start);
                } else if out.len() > word_start {
                    words.push(out[word_start..].to_string());
                } else if started && !stripped && !words.is_empty() {
                    out.push_str("''");
                }
                (started, stripped) = (false, false);
                redirect |= matches!(ch, '<' | '>');
                // Inside a default, and in a redirection, nothing parts commands.
                let parts = !matches!(ch, ' ' | '\t' | '<' | '>')
                    && !(redirect && matches!(ch, '&' | '|'))
                    && closers.is_empty();
                out.push(if parts { ch } else { ' ' });
                word_start = out.len();
                if parts {
                    words.clear();
                    (named, redirect, command_start) = (false, false, out.len());
                }
            }
            (None, _) if ch.is_alphanumeric() || "*?[]{}~!".contains(ch) => out.push(ch),
            (None, _) => push_literal(&mut out, ch),
        }
    }
    if quote.is_some() {
        return None;
    }
    let rest = behind.map(|start: usize| out[start..].to_string());
    Some(rest.filter(|rest| !rest.trim_matches(|c| DELIMITERS.contains(c)).is_empty()))
}

/// Adds a character that stands for itself, so that it is read as such again.
fn push_literal(out: &mut String, ch: char) {
    match ch {
        '\n' => out.push_str("'\n'"),
        _ if ch.is_alphanumeric() || "_./=:,+-@%".contains(ch) => out.push(ch),
        _ => out.extend(['\\', ch]),
    }
}

/// Where the word behind the operator of `${name:-word}` and its relatives
/// begins.
fn default_start(expansion: &[char]) -> Option<usize> {
    let body = expansion.strip_prefix(&['$', '{'])?;
    let name = body
        .iter()
        .take_while(|ch| ch.is_ascii_alphanumeric() || **ch == '_')
        .count();
    let colon = usize::from(body.get(name) == Some(&':'));
    matches!(body.get(name + colon), Some('-' | '=' | '+')).then_some(name + colon + 3)
}

/// The index after the next backtick that is not escaped.
fn closing_backtick(chars: &[char], open: usize) -> Option<usize> {
    let mut index = open + 1;
    while index < chars.len() {
        match chars[index] {
            '\\' => index += 1,
            '`' => return Some(index + 1),
            _ => {}
        }
        index += 1;
    }
    None
}

/// The quote that is open after `chars`, read without pairing expansions,
/// from the state `quote`.
fn flat_quote_after(mut quote: Option<char>, chars: &[char]) -> Option<char> {
    let mut index = 0;
    while index < chars.len() {
        match (quote, chars[index]) {
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (Some('\''), _) => {}
            (_, '\\') => index += 1,
            (None, ch @ ('\'' | '"')) => quote = Some(ch),
            _ => {}
        }
        index += 1;
    }
    quote
}

/// Whether the word at `start`, inside the `(` at `open`, is where a command
/// stands.
fn at_command_place(chars: &[char], open: usize, start: usize) -> bool {
    let before: String = chars[open..start].iter().collect();
    let before = before.trim_end_matches([' ', '\t']);
    if before.ends_with(['(', ';', '&', '|', '\n', '{', ')', '!']) {
        return true;
    }
    let previous = before
        .rsplit(|ch: char| ch.is_whitespace() || ";&|(".contains(ch))
        .next()
        .unwrap_or_default();
    let earlier = before.split_whitespace().rev().nth(1).unwrap_or_default();
    matches!(
        previous,
        "then" | "do" | "else" | "elif" | "if" | "while" | "until" | "time" | "coproc"
    ) || (previous == "-p" && earlier.ends_with("time"))
        || earlier.ends_with("coproc")
}

/// The index after the closer of the expansion opened at `open`, reading the
/// quotes inside it as pairs. A single quote is literal directly inside `${ }`.
/// `None` without a closer, or for a `case`, whose `)` closes nothing.
fn paired_end(chars: &[char], open: usize, depth: usize) -> Option<usize> {
    const MAX_NESTING: usize = 32;
    if depth >= MAX_NESTING {
        return None;
    }
    let (opener, closer) = match chars.get(open)? {
        '(' => ('(', ')'),
        _ => ('{', '}'),
    };
    let mut open_count = 0usize;
    let mut quote = None;
    let mut word = String::new();
    let mut index = open;
    while index < chars.len() {
        let ch = chars[index];
        if quote.is_none() && ch.is_ascii_alphabetic() {
            word.push(ch);
        } else {
            if opener == '(' && word == "case" && at_command_place(chars, open, index - 4) {
                return None;
            }
            word.clear();
        }
        match (quote, ch) {
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (Some('\''), _) => {}
            (_, '\\') => index += 1,
            (_, '$') if matches!(chars.get(index + 1), Some('(' | '{')) => {
                index = paired_end(chars, index + 1, depth + 1)?;
                continue;
            }
            (None, '"') => quote = Some('"'),
            (None, '\'') if opener == '(' => quote = Some('\''),
            (None, _) if ch == opener => open_count += 1,
            (None, _) if ch == closer => {
                open_count -= 1;
                if open_count == 0 {
                    let region = &chars[open..index];
                    if opener == '{' && region.contains(&'\'') && region.contains(&'"') {
                        return None;
                    }
                    return Some(index + 1);
                }
            }
            _ => {}
        }
        index += 1;
    }
    None
}

/// The paths a command names as write targets, as `(path, operation)`; `None`
/// when a spelling in it cannot be read: ANSI-C or locale quoting, the string
/// option of `env`, an unterminated quote, or an ambiguous expansion in double
/// quotes that made a part be taken for a comment or a here-document, or whose
/// own quotes change which parts read as quoted (Issue #1630). The marks for a
/// backtick and an unresolved prefix are left out.
pub(super) fn named_write_targets(command: &str) -> Option<Vec<(String, String)>> {
    let view = shell_lexical::write_guard_view(command)?;
    let expansion = ["$(", "${", "`"].iter().any(|open| command.contains(open));
    if (view.ambiguous_expansion && view.text != command)
        || (expansion && !(quotes_stay_paired(command) && quotes_stay_paired(&view.text)))
        || lex_shell(&view.text, CrMode::WordChar).is_none()
    {
        return None;
    }
    let mut named = Vec::new();
    for target in write_targets(command) {
        match target.operation.as_str() {
            ansi_c_quoting::OPERATION | command_prefix::UNVERIFIABLE_SPLIT_STRING_OPERATION => {
                return None;
            }
            command_prefix::UNRESOLVED_OPERATION
            | shell_lexical::UNREADABLE_OPERATION
            | shell_lexical::backticks::UNVERIFIABLE_OPERATION => {}
            _ => named.push((target.path, target.operation)),
        }
    }
    Some(named)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BashWriteConfinementRejection {
    pub path: String,
    pub operation: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WriteTarget {
    path: String,
    operation: String,
}

/// Operation recorded for a write target whose word mixes a quoted (or escaped)
/// glob/brace metacharacter with an executed one (Issue #602). The de-quoted
/// `text` cannot tell which metacharacters the shell keeps literal, so the
/// expansion proof would read a different set than the shell; the write is
/// refused by path, before that proof runs.
pub(super) const UNVERIFIABLE_GLOB_WRITE_OPERATION: &str = "unverifiable glob write target";

/// The marks of one lexed word that its de-quoted `text` does not preserve
/// (Issue #602).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ShellWord {
    /// The word's text with quotes removed and escapes resolved.
    text: String,
    /// An executed glob or brace metacharacter (`* ? [ { }`) is present, so the
    /// shell may expand the word.
    executed_glob: bool,
    /// A glob or brace metacharacter (`* ? [ ] { } ,`) was quoted or escaped, so
    /// the shell keeps it literal.
    quoted_glob: bool,
    /// Some part of the word was quoted or escaped (Issue #1309). A quoted
    /// `for`/`function` word is an operand, not a shell keyword.
    quoted: bool,
}

impl ShellWord {
    /// Whether the word mixes an executed and a quoted glob/brace
    /// metacharacter, so its de-quoted text no longer tells the two apart
    /// (Issue #602).
    fn is_ambiguous(&self) -> bool {
        self.executed_glob && self.quoted_glob
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct WordToken {
    pub(super) text: String,
    pub(super) executed_glob: bool,
    pub(super) quoted_glob: bool,
    /// Some part of the word was quoted or escaped (Issue #1309).
    pub(super) quoted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ShellToken {
    Word(WordToken),
    OutputRedirect,
    InputRedirect,
    DescriptorRedirect,
    SegmentEnd,
}

/// A lexed command: its tokens, plus the de-quoted texts of the word tokens
/// that mix quoted and executed glob/brace characters (Issue #602).
struct LexedShell {
    tokens: Vec<ShellToken>,
    ambiguous_words: Vec<String>,
}

pub(super) fn confinement_rejection(
    command: &str,
    root: &Path,
) -> Option<BashWriteConfinementRejection> {
    let inspection = working_directory::inspect(command, Some(root));
    for target in write_targets(command) {
        if let Some(rejection) = working_directory_rejection(&target, &inspection, root) {
            return Some(rejection);
        }
        if target.operation == ansi_c_quoting::OPERATION {
            return Some(BashWriteConfinementRejection {
                reason: format!(
                    "Bash command uses ANSI-C or locale quoting `{}`, whose expansion cannot be verified to remain in the Gate 1 workspace boundary; rewrite it with a literal escape (for example `printf 'a\\tb\\n'` or `grep -P '\\t'`)",
                    target.path
                ),
                path: target.path,
                operation: target.operation,
            });
        }
        if target.operation == command_prefix::UNVERIFIABLE_SPLIT_STRING_OPERATION {
            return Some(BashWriteConfinementRejection {
                reason: format!(
                    "Bash command `{}` selects env -S / --split-string, whose command cannot be verified to remain in the Gate 1 workspace boundary",
                    target.path
                ),
                path: target.path,
                operation: target.operation,
            });
        }
        if target.operation == command_prefix::UNRESOLVED_OPERATION {
            return Some(BashWriteConfinementRejection {
                reason: format!(
                    "Bash command prefix `{}` cannot be resolved, so the write targets it launches cannot be proven to remain in the Gate 1 workspace boundary",
                    target.path
                ),
                path: target.path,
                operation: target.operation,
            });
        }
        if target.operation == shell_lexical::UNREADABLE_OPERATION {
            return Some(BashWriteConfinementRejection {
                reason: "Bash command text cannot be read by the lexical guard (an unterminated quote, an ambiguous `<<`, or a `$(...)`/`${...}` expansion inside double quotes whose interior cannot be proven to leave the surrounding quoting unchanged), so its write targets cannot be proven to remain in the Gate 1 workspace boundary; rewrite it with balanced quotes and a literal command or heredoc delimiter".to_string(),
                path: target.path,
                operation: target.operation,
            });
        }
        if target.operation == shell_lexical::backticks::UNVERIFIABLE_OPERATION {
            return Some(BashWriteConfinementRejection {
                reason: "Bash command runs a backtick command substitution (`` `...` ``) whose expanded word cannot be proven to remain in the Gate 1 workspace boundary; rewrite it with a literal argument or with `$(...)`/`$VAR` and a workspace-relative path".to_string(),
                path: target.path,
                operation: target.operation,
            });
        }
        if target.operation == UNVERIFIABLE_GLOB_WRITE_OPERATION {
            return Some(BashWriteConfinementRejection {
                reason: "Bash write target mixes a quoted glob or brace metacharacter with an executed one, so the expansion the shell performs cannot be proven to remain in the Gate 1 workspace boundary; rewrite the target with a literal workspace-relative path".to_string(),
                path: target.path,
                operation: target.operation,
            });
        }
        if target.path == "/dev/null"
            && matches!(
                target.operation.as_str(),
                "output redirection" | "tee" | "dd"
            )
        {
            continue;
        }
        if target.operation == "working directory" && target.path == "-" {
            return Some(BashWriteConfinementRejection {
                path: target.path,
                operation: target.operation,
                reason: "Bash working directory target `-` depends on OLDPWD and cannot be proven to remain in the Gate 1 workspace boundary".to_string(),
            });
        }
        if let Err(error) = super::path_guard::ensure_bash_write_target(root, &target.path) {
            return Some(BashWriteConfinementRejection {
                reason: format!(
                    "Bash {} target `{}` is outside the Gate 1 workspace boundary: {error}",
                    target.operation, target.path
                ),
                path: target.path,
                operation: target.operation,
            });
        }
    }
    for destination in &inspection.targets {
        if let Err(error) = super::path_guard::ensure_bash_write_target(root, destination) {
            return Some(BashWriteConfinementRejection {
                reason: format!(
                    "Bash working directory target `{destination}` is outside the Gate 1 workspace boundary: {error}"
                ),
                path: destination.clone(),
                operation: "working directory".to_string(),
            });
        }
    }
    None
}

/// Rejects a write target that the workspace root alone would allow but that a
/// `cd`/`pushd` candidate turns into an escape. Absolute, `~`, `$`, `-`, and
/// prefix-operation targets keep their existing handling.
fn working_directory_rejection(
    target: &WriteTarget,
    inspection: &working_directory::Inspection,
    root: &Path,
) -> Option<BashWriteConfinementRejection> {
    if matches!(
        target.operation.as_str(),
        "working directory"
            | ansi_c_quoting::OPERATION
            | command_prefix::UNRESOLVED_OPERATION
            | command_prefix::UNVERIFIABLE_SPLIT_STRING_OPERATION
            | shell_lexical::UNREADABLE_OPERATION
            | shell_lexical::backticks::UNVERIFIABLE_OPERATION
            | UNVERIFIABLE_GLOB_WRITE_OPERATION
    ) {
        return None;
    }
    let path = &target.path;
    if path.starts_with('/') || path.starts_with('~') || path.starts_with('$') || path == "-" {
        return None;
    }
    if inspection.undecidable || inspection.rejects_relative_writes() {
        return Some(BashWriteConfinementRejection {
            path: path.clone(),
            operation: target.operation.clone(),
            reason: format!(
                "Bash {} target `{}` follows a working directory change that cannot be determined (CDPATH, loop, or function), so it cannot be proven to remain in the Gate 1 workspace boundary",
                target.operation, path
            ),
        });
    }
    for joined in inspection.relative_variants(path) {
        if super::path_guard::ensure_bash_write_target(root, &joined).is_err() {
            let reason = format!(
                "Bash {} target `{joined}` is outside the Gate 1 workspace boundary relative to a working directory candidate",
                target.operation
            );
            return Some(BashWriteConfinementRejection {
                path: joined,
                operation: target.operation.clone(),
                reason,
            });
        }
    }
    None
}

pub(super) fn has_recognized_mutation(command: &str) -> bool {
    write_targets(command)
        .iter()
        .any(|target| target.operation != "working directory")
}

pub(crate) fn protected_path_mutation(
    command: &str,
    root: &Path,
    protected_paths: &[String],
) -> Option<String> {
    let inspection = working_directory::inspect(command, Some(root));
    let mut targets = write_targets(command);
    // When the elision cannot read the command, the write guard still fails
    // closed, but the protected-path reference would be lost. Read the raw text
    // as well so a protected mutation is still named (design 6 "None なら生").
    if shell_lexical::strip_comments_and_heredocs(command).is_none() {
        targets.extend(raw_write_targets(command));
    }
    targets
        .into_iter()
        .filter(|target| target.operation != "working directory")
        .find_map(|target| {
            let path = &target.path;
            let mut candidates = vec![path.clone()];
            if !path.starts_with('/')
                && !path.starts_with('~')
                && !path.starts_with('$')
                && path != "-"
            {
                candidates.extend(inspection.relative_variants(path));
            }
            candidates
                .into_iter()
                .find_map(|candidate| protected_path_match(&candidate, root, protected_paths))
        })
}

fn protected_path_match(
    candidate: &str,
    root: &Path,
    protected_paths: &[String],
) -> Option<String> {
    let candidate = Path::new(candidate);
    let relative = if candidate.is_absolute() {
        match candidate.strip_prefix(root) {
            Ok(relative) => relative,
            Err(_) => {
                return protected_paths
                    .iter()
                    .find(|protected| candidate.ends_with(protected))
                    .cloned();
            }
        }
    } else {
        candidate
    };
    protected_paths
        .iter()
        .find(|protected| path_matches(relative, Path::new(protected)))
        .cloned()
}

fn path_matches(candidate: &Path, protected: &Path) -> bool {
    candidate == protected || candidate.starts_with(protected) || protected.starts_with(candidate)
}

/// A fail-closed target for a command whose text the lexical guard cannot read.
/// The sentinel path never matches a protected path.
fn unreadable_target() -> WriteTarget {
    WriteTarget {
        path: "<shell text>".to_string(),
        operation: shell_lexical::UNREADABLE_OPERATION.to_string(),
    }
}

/// A fail-closed target for a command that runs a backtick command substitution
/// whose expanded word cannot be proven to remain in the workspace (Issue #581).
/// The sentinel path never matches a protected path.
fn backtick_target() -> WriteTarget {
    WriteTarget {
        path: "<backtick command substitution>".to_string(),
        operation: shell_lexical::backticks::UNVERIFIABLE_OPERATION.to_string(),
    }
}

fn write_targets(command: &str) -> Vec<WriteTarget> {
    let view = shell_lexical::write_guard_view(command);
    // #575: the ANSI-C / locale introducer is refused on the raw text and on the
    // elided text. Reading only one of them either changes the refusal reason or
    // misses a `# it's\n$'tee' #'`, where the raw scan is inside a comment's
    // quote and the elided scan is not.
    if let Some(kind) = ansi_c_quoting::outside_quotes(command).or_else(|| {
        view.as_ref()
            .and_then(|view| ansi_c_quoting::outside_quotes(&view.text))
    }) {
        return vec![WriteTarget {
            path: kind.introducer().to_string(),
            operation: ansi_c_quoting::OPERATION.to_string(),
        }];
    }
    let Some(view) = view else {
        return vec![unreadable_target()];
    };
    let mut targets = targets_for_view(&view, CrMode::Separator);
    // #613: a carriage return is an ordinary word character in Bash. Read the
    // text that way too and add whatever it names, so an outward intermediary
    // symlink whose name holds a `\r` is still proven. When the text has no `\r`
    // the two readings coincide and the second pass is skipped.
    if view.text.contains('\r') {
        targets.extend(targets_for_view(&view, CrMode::WordChar));
    }
    targets
}

/// The write targets of one reading of the inspector's view. The caller unions
/// the historical reading with the carriage-return-as-word-character reading
/// (Issue #613).
fn targets_for_view(view: &shell_lexical::WriteGuardView, cr_mode: CrMode) -> Vec<WriteTarget> {
    let Some(lexed) = lex_shell(&view.text, cr_mode) else {
        return vec![unreadable_target()];
    };
    // #581: keep the targets the text already names, then add the refusal marker
    // for an executed backtick command substitution.
    let mut targets = targets_from_tokens(&lexed.tokens);
    mark_ambiguous_write_targets(&lexed.ambiguous_words, &mut targets);
    if view.backtick_substitution {
        targets.push(backtick_target());
    }
    // #585: a double-quoted expansion the simple-form check cannot read desyncs
    // the quote state. Keep the targets the text still names and add the same
    // fail-closed marker the unreadable text uses.
    if view.ambiguous_expansion {
        targets.push(unreadable_target());
    }
    targets
}

/// Write targets of a command read directly, without comment or heredoc elision.
/// Used only to recover a protected-path reference from text the elision cannot
/// read (B3 `cat <<EOF\n# $(tee tests/spec.rs)\nEOF`); the write guard itself
/// still fails closed on the same text.
fn raw_write_targets(command: &str) -> Vec<WriteTarget> {
    if ansi_c_quoting::outside_quotes(command).is_some() {
        return Vec::new();
    }
    let mut targets = raw_targets_for(command, CrMode::Separator);
    if command.contains('\r') {
        targets.extend(raw_targets_for(command, CrMode::WordChar));
    }
    targets
}

/// The raw write targets of one reading of the text (Issue #613).
fn raw_targets_for(command: &str, cr_mode: CrMode) -> Vec<WriteTarget> {
    let Some(lexed) = lex_shell(command, cr_mode) else {
        return Vec::new();
    };
    let mut targets = targets_from_tokens(&lexed.tokens);
    mark_ambiguous_write_targets(&lexed.ambiguous_words, &mut targets);
    targets
}

fn targets_from_tokens(tokens: &[ShellToken]) -> Vec<WriteTarget> {
    let mut targets = redirect_targets(tokens);
    for segment in tokens.split(|token| *token == ShellToken::SegmentEnd) {
        let words = command_words(segment);
        if words.is_empty() {
            continue;
        }
        match command_prefix::resolve(&words) {
            command_prefix::Resolution::Program {
                program,
                arguments,
                writes,
            } => {
                push_prefix_writes(&mut targets, writes);
                let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
                collect_program_targets(&program, &arguments, &mut targets);
            }
            command_prefix::Resolution::NoExecution { writes } => {
                push_prefix_writes(&mut targets, writes);
            }
            command_prefix::Resolution::Undecidable { prefix } => {
                targets.push(WriteTarget {
                    path: prefix,
                    operation: command_prefix::UNRESOLVED_OPERATION.to_string(),
                });
            }
            command_prefix::Resolution::UnverifiableSplitString { word } => {
                targets.push(WriteTarget {
                    path: word,
                    operation: command_prefix::UNVERIFIABLE_SPLIT_STRING_OPERATION.to_string(),
                });
            }
        }
    }
    targets
}

/// Rewrites a write target whose word mixes quoted and executed glob/brace
/// characters to the fail-closed operation, so the write is refused by path and
/// never reaches the expansion proof (Issue #602). Matching by the de-quoted
/// spelling mirrors the read-path mark: that text is all the proof can see, so
/// an equal spelling is the same word.
fn mark_ambiguous_write_targets(ambiguous: &[String], targets: &mut [WriteTarget]) {
    if ambiguous.is_empty() {
        return;
    }
    for target in targets.iter_mut() {
        if ambiguous.contains(&target.path) {
            target.operation = UNVERIFIABLE_GLOB_WRITE_OPERATION.to_string();
        }
    }
}

fn push_prefix_writes(targets: &mut Vec<WriteTarget>, writes: Vec<command_prefix::PrefixWrite>) {
    targets.extend(writes.into_iter().map(|write| WriteTarget {
        path: write.path,
        operation: write.operation,
    }));
}

fn collect_program_targets(program: &str, arguments: &[&str], targets: &mut Vec<WriteTarget>) {
    let operands = positional_operands(arguments);
    match program {
        "ln" => {
            if let Some(target_directory) = target_directory(arguments) {
                targets.push(WriteTarget {
                    path: target_directory,
                    operation: program.to_string(),
                });
                if symbolic_link_requested(arguments) {
                    targets.extend(operands.iter().map(|path| WriteTarget {
                        path: (*path).to_string(),
                        operation: "symlink target".to_string(),
                    }));
                }
            } else if let Some(destination) = operands.get(1..).and_then(|items| items.last()) {
                targets.push(WriteTarget {
                    path: (*destination).to_string(),
                    operation: program.to_string(),
                });
                if symbolic_link_requested(arguments) {
                    targets.extend(
                        operands[..operands.len() - 1]
                            .iter()
                            .map(|path| WriteTarget {
                                path: (*path).to_string(),
                                operation: "symlink target".to_string(),
                            }),
                    );
                }
            }
        }
        "cp" | "mv" | "install" => {
            if let Some(target_directory) = target_directory(arguments) {
                targets.push(WriteTarget {
                    path: target_directory,
                    operation: program.to_string(),
                });
            } else if program == "install"
                && arguments
                    .iter()
                    .any(|argument| matches!(*argument, "-d" | "--directory"))
            {
                targets.extend(operands.into_iter().map(|path| WriteTarget {
                    path: path.to_string(),
                    operation: program.to_string(),
                }));
            } else if let Some(destination) = operands.last() {
                targets.push(WriteTarget {
                    path: (*destination).to_string(),
                    operation: program.to_string(),
                });
            }
        }
        "tee" | "mkdir" | "rm" | "touch" | "truncate" => {
            targets.extend(operands.into_iter().map(|path| WriteTarget {
                path: path.to_string(),
                operation: program.to_string(),
            }));
        }
        // Issue #628: `dd` names its output file with `of=`, which the write
        // table did not recognize. Every non-empty `of=` argument is a write
        // destination, exactly like a redirection or `tee` operand.
        "dd" => {
            targets.extend(
                arguments
                    .iter()
                    .filter_map(|argument| argument.strip_prefix("of="))
                    .filter(|value| !value.is_empty())
                    .map(|value| WriteTarget {
                        path: value.to_string(),
                        operation: program.to_string(),
                    }),
            );
        }
        "chmod" | "chown" => {
            targets.extend(operands.into_iter().skip(1).map(|path| WriteTarget {
                path: path.to_string(),
                operation: program.to_string(),
            }));
        }
        "cd" => {
            targets.push(WriteTarget {
                path: operands.first().copied().unwrap_or("~").to_string(),
                operation: "working directory".to_string(),
            });
        }
        "pushd" => {
            if let Some(target) = operands.first().copied()
                && !target.starts_with('+')
                && !target.starts_with('-')
            {
                targets.push(WriteTarget {
                    path: target.to_string(),
                    operation: "working directory".to_string(),
                });
            }
        }
        "sudoedit" => {
            targets.extend(operands.into_iter().map(|path| WriteTarget {
                path: path.to_string(),
                operation: program.to_string(),
            }));
        }
        _ => {}
    }
}

fn redirect_targets(tokens: &[ShellToken]) -> Vec<WriteTarget> {
    tokens
        .windows(2)
        .filter_map(|window| match window {
            [ShellToken::OutputRedirect, ShellToken::Word(word)] => Some(WriteTarget {
                path: word.text.clone(),
                operation: "output redirection".to_string(),
            }),
            [ShellToken::DescriptorRedirect, ShellToken::Word(word)]
                if !is_descriptor_word(&word.text) =>
            {
                Some(WriteTarget {
                    path: word.text.clone(),
                    operation: "output redirection".to_string(),
                })
            }
            _ => None,
        })
        .collect()
}

fn is_descriptor_word(word: &str) -> bool {
    if word == "-" {
        return true;
    }
    let digits = word.strip_suffix('-').unwrap_or(word);
    !digits.is_empty() && digits.chars().all(|ch| ch.is_ascii_digit())
}

fn command_words(tokens: &[ShellToken]) -> Vec<&str> {
    let mut words = Vec::new();
    let mut skip_redirect_target = false;
    for token in tokens {
        match token {
            ShellToken::OutputRedirect | ShellToken::InputRedirect => {
                skip_redirect_target = true;
            }
            ShellToken::DescriptorRedirect => skip_redirect_target = true,
            ShellToken::Word(_) if skip_redirect_target => skip_redirect_target = false,
            ShellToken::Word(word) => words.push(word.text.as_str()),
            ShellToken::SegmentEnd => {}
        }
    }
    let assignment_count = words
        .iter()
        .take_while(|word| is_environment_assignment(word))
        .count();
    words.drain(..assignment_count);
    words
}

pub(super) fn command_word_tokens(tokens: &[ShellToken]) -> Vec<&WordToken> {
    let mut words = Vec::new();
    let mut skip_redirect_target = false;
    for token in tokens {
        match token {
            ShellToken::OutputRedirect | ShellToken::InputRedirect => {
                skip_redirect_target = true;
            }
            ShellToken::DescriptorRedirect => skip_redirect_target = true,
            ShellToken::Word(_) if skip_redirect_target => skip_redirect_target = false,
            ShellToken::Word(word) => words.push(word),
            ShellToken::SegmentEnd => {}
        }
    }
    let assignment_count = words
        .iter()
        .take_while(|word| is_environment_assignment(&word.text))
        .count();
    words.drain(..assignment_count);
    words
}

fn positional_operands<'a>(arguments: &'a [&'a str]) -> Vec<&'a str> {
    let mut options_ended = false;
    arguments
        .iter()
        .copied()
        .filter(|argument| {
            if options_ended {
                return true;
            }
            if *argument == "--" {
                options_ended = true;
                return false;
            }
            !argument.starts_with('-') || *argument == "-"
        })
        .collect()
}

fn target_directory(arguments: &[&str]) -> Option<String> {
    let mut index = 0usize;
    while index < arguments.len() {
        let argument = arguments[index];
        if let Some(path) = argument.strip_prefix("--target-directory=") {
            return Some(path.to_string());
        }
        if argument == "--target-directory" || argument == "-t" {
            return arguments.get(index + 1).map(|path| (*path).to_string());
        }
        if let Some(path) = argument.strip_prefix("-t")
            && !path.is_empty()
        {
            return Some(path.to_string());
        }
        index += 1;
    }
    None
}

fn symbolic_link_requested(arguments: &[&str]) -> bool {
    arguments
        .iter()
        .take_while(|argument| **argument != "--")
        .any(|argument| {
            *argument == "--symbolic"
                || argument
                    .strip_prefix('-')
                    .is_some_and(|flags| !flags.starts_with('-') && flags.contains('s'))
        })
}

fn is_environment_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name
            .chars()
            .all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

/// Splits a command into shell tokens. A thin wrapper over [`lex_shell`] for the
/// callers that only need the token stream (the working-directory walk).
pub(super) fn shell_tokens(command: &str, cr_mode: CrMode) -> Option<Vec<ShellToken>> {
    lex_shell(command, cr_mode).map(|lexed| lexed.tokens)
}

/// Splits a command into shell tokens and, alongside them, the de-quoted texts
/// of the word tokens that mix quoted and executed glob/brace characters
/// (Issue #602). `cr_mode` selects whether a carriage return separates words
/// (the historical reading) or is an ordinary word character, as Bash reads it
/// (Issue #613).
fn lex_shell(command: &str, cr_mode: CrMode) -> Option<LexedShell> {
    lex_shell_with(command, cr_mode, false)
}

/// [`shell_tokens`] with the backslash rule of a shell inside double quotes: it
/// is removed only before `$`, a backtick, `"`, a backslash, or a newline
/// (Issue #1630 takes a text that a shell reads again).
pub(super) fn shell_tokens_keeping_backslashes(
    command: &str,
    cr_mode: CrMode,
) -> Option<Vec<ShellToken>> {
    lex_shell_with(command, cr_mode, true).map(|lexed| lexed.tokens)
}

fn lex_shell_with(command: &str, cr_mode: CrMode, keep_backslashes: bool) -> Option<LexedShell> {
    let mut tokens = Vec::new();
    let mut ambiguous_words = Vec::new();
    let mut current = ShellWord::default();
    let mut word_started = false;
    let mut chars = command.chars().peekable();
    let mut single_quoted = false;
    let mut double_quoted = false;

    while let Some(ch) = chars.next() {
        if single_quoted {
            if ch == '\'' {
                single_quoted = false;
            } else {
                if is_glob_brace_metacharacter(ch) {
                    current.quoted_glob = true;
                }
                current.text.push(ch);
            }
            continue;
        }
        if double_quoted {
            match ch {
                '"' => double_quoted = false,
                '\\' => {
                    let next = chars.next()?;
                    if is_glob_brace_metacharacter(next) {
                        current.quoted_glob = true;
                    }
                    if keep_backslashes {
                        match next {
                            '\n' => continue,
                            '$' | '`' | '"' | '\\' => {}
                            _ => current.text.push('\\'),
                        }
                    }
                    current.text.push(next);
                }
                _ => {
                    if is_glob_brace_metacharacter(ch) {
                        current.quoted_glob = true;
                    }
                    current.text.push(ch);
                }
            }
            continue;
        }
        match ch {
            '\'' => {
                single_quoted = true;
                word_started = true;
                current.quoted = true;
            }
            '"' => {
                double_quoted = true;
                word_started = true;
                current.quoted = true;
            }
            '\\' => {
                let next = chars.next()?;
                if is_glob_brace_metacharacter(next) {
                    current.quoted_glob = true;
                }
                current.text.push(next);
                current.quoted = true;
                word_started = true;
            }
            '>' => {
                if word_started && current.text.chars().all(|ch| ch.is_ascii_digit()) {
                    current.text.clear();
                    word_started = false;
                } else {
                    push_word(
                        &mut tokens,
                        &mut ambiguous_words,
                        &mut current,
                        &mut word_started,
                    );
                }
                if chars.peek() == Some(&'>') {
                    chars.next();
                }
                if chars.peek() == Some(&'&') {
                    chars.next();
                    tokens.push(ShellToken::DescriptorRedirect);
                } else {
                    if chars.peek() == Some(&'|') {
                        chars.next();
                    }
                    tokens.push(ShellToken::OutputRedirect);
                }
            }
            '<' => {
                push_word(
                    &mut tokens,
                    &mut ambiguous_words,
                    &mut current,
                    &mut word_started,
                );
                if chars.peek() == Some(&'<') {
                    chars.next();
                }
                tokens.push(ShellToken::InputRedirect);
            }
            ';' | '|' | '&' | '(' | ')' | '\n' | '\r'
                if cr_mode == CrMode::Separator || ch != '\r' =>
            {
                push_word(
                    &mut tokens,
                    &mut ambiguous_words,
                    &mut current,
                    &mut word_started,
                );
                if chars.peek() == Some(&ch) {
                    chars.next();
                }
                if tokens.last() != Some(&ShellToken::SegmentEnd) {
                    tokens.push(ShellToken::SegmentEnd);
                }
            }
            // Bash's only blank characters are the space and the tab; every
            // other `char::is_whitespace` character (a full-width space, an
            // NBSP, a form feed) stays inside the word, so the guard reads the
            // same word the shell does (Issue #602, design 2).
            ' ' | '\t' => {
                push_word(
                    &mut tokens,
                    &mut ambiguous_words,
                    &mut current,
                    &mut word_started,
                );
            }
            _ => {
                if is_executed_glob_brace_metacharacter(ch) {
                    current.executed_glob = true;
                }
                current.text.push(ch);
                word_started = true;
            }
        }
    }
    if single_quoted || double_quoted {
        return None;
    }
    push_word(
        &mut tokens,
        &mut ambiguous_words,
        &mut current,
        &mut word_started,
    );
    Some(LexedShell {
        tokens,
        ambiguous_words,
    })
}

/// Whether a character is a glob or brace metacharacter the shell may expand
/// when it stands unquoted (`* ? [ ] { }`). The set matches the read-path mark
/// (`path_tokens::read_words`).
fn is_executed_glob_brace_metacharacter(ch: char) -> bool {
    matches!(ch, '*' | '?' | '[' | ']' | '{' | '}')
}

/// Whether a character is a glob or brace metacharacter whose quoting the word
/// text cannot preserve (`* ? [ ] { } ,`), matching the read-path mark.
fn is_glob_brace_metacharacter(ch: char) -> bool {
    matches!(ch, '*' | '?' | '[' | ']' | '{' | '}' | ',')
}

fn push_word(
    tokens: &mut Vec<ShellToken>,
    ambiguous_words: &mut Vec<String>,
    current: &mut ShellWord,
    word_started: &mut bool,
) {
    if *word_started {
        let word = std::mem::take(current);
        if word.is_ambiguous() {
            ambiguous_words.push(word.text.clone());
        }
        tokens.push(ShellToken::Word(WordToken {
            text: word.text,
            executed_glob: word.executed_glob,
            quoted_glob: word.quoted_glob,
            quoted: word.quoted,
        }));
        *word_started = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The historical carriage-return reading, for the lexer-shape tests.
    fn shell_tokens(command: &str) -> Option<Vec<ShellToken>> {
        super::shell_tokens(command, CrMode::Separator)
    }

    /// The historical carriage-return reading, for the lexer-shape tests.
    fn lex_shell(command: &str) -> Option<LexedShell> {
        super::lex_shell(command, CrMode::Separator)
    }

    /// A tempdir under the repository's `target` directory. `tempfile::tempdir()`
    /// lives under `/tmp` on Linux, which `is_system_prefix_allowed` accepts, so
    /// a fixture path outside the workspace could be admitted as a system path
    /// and fail only on Linux. `CARGO_TARGET_TMPDIR` is only set for integration
    /// tests and benches, so a unit test uses `<manifest>/target` instead.
    fn tempdir() -> tempfile::TempDir {
        let parent = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
        std::fs::create_dir_all(&parent).unwrap();
        tempfile::tempdir_in(parent).unwrap()
    }

    /// A literal word token, for the lexer-shape tests.
    fn word(text: &str) -> ShellToken {
        ShellToken::Word(WordToken {
            text: text.to_string(),
            executed_glob: false,
            quoted_glob: false,
            quoted: false,
        })
    }

    #[test]
    fn finds_write_destinations_and_external_symlink_targets() {
        let targets = write_targets(
            "ln -s /usr/bin/python3 /usr/local/bin/python 2>/dev/null || cp input.txt output.txt",
        );

        assert_eq!(
            targets,
            vec![
                WriteTarget {
                    path: "/dev/null".to_string(),
                    operation: "output redirection".to_string(),
                },
                WriteTarget {
                    path: "/usr/local/bin/python".to_string(),
                    operation: "ln".to_string(),
                },
                WriteTarget {
                    path: "/usr/bin/python3".to_string(),
                    operation: "symlink target".to_string(),
                },
                WriteTarget {
                    path: "output.txt".to_string(),
                    operation: "cp".to_string(),
                },
            ]
        );
    }

    #[test]
    fn descriptor_redirection_does_not_hide_the_last_command_destination() {
        let targets = write_targets("ln -s source /usr/local/bin/python 2>&1");

        assert_eq!(
            targets,
            vec![
                WriteTarget {
                    path: "/usr/local/bin/python".to_string(),
                    operation: "ln".to_string(),
                },
                WriteTarget {
                    path: "source".to_string(),
                    operation: "symlink target".to_string(),
                },
            ]
        );
    }

    #[test]
    fn one_operand_ln_treats_the_operand_as_a_source() {
        assert!(write_targets("ln /usr/bin/python3").is_empty());
    }

    #[test]
    fn rejects_outside_and_symlinked_targets_but_allows_workspace_targets() {
        let fixture = tempdir();
        let root = fixture.path().join("workspace");
        let outside = fixture.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        assert!(
            confinement_rejection(
                &format!("printf forbidden > {}", outside.join("file").display()),
                &root,
            )
            .is_some()
        );
        assert!(confinement_rejection("mkdir -p output", &root).is_none());

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, root.join("linked-outside")).unwrap();
            assert!(
                confinement_rejection("tee linked-outside/file", &root).is_some(),
                "an existing intermediate symlink must be canonicalized"
            );
        }
    }

    #[test]
    fn rejects_dynamic_and_parent_relative_write_targets() {
        let root = tempdir();
        let outside = root
            .path()
            .parent()
            .unwrap()
            .join("issue-206-symlink-outside");

        assert!(confinement_rejection("tee $HOME/file", root.path()).is_some());
        assert!(confinement_rejection("mkdir ../outside", root.path()).is_some());
        assert!(confinement_rejection("touch ~/outside", root.path()).is_some());
        assert!(confinement_rejection("cd /tmp && printf outside > file", root.path()).is_some());
        assert!(confinement_rejection("cd - && printf outside > file", root.path()).is_some());
        assert!(confinement_rejection("cd && printf outside > file", root.path()).is_some());
        assert!(confinement_rejection("rm /dev/null", root.path()).is_some());
        assert!(
            confinement_rejection(
                &format!("ln -s {} linked-outside", outside.display()),
                root.path(),
            )
            .is_some(),
            "a new workspace symlink must not point outside the workspace"
        );
    }

    /// Issue #602 problem 1: a write-target word that mixes a quoted or escaped
    /// glob/brace metacharacter with an executed one is refused by path, before
    /// the expansion proof, with the verification-impossible operation.
    #[test]
    fn mixed_quoted_and_executed_glob_write_targets_table() {
        let fixture = tempdir();
        let root = fixture.path().join("ws");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("a.txt"), "x").unwrap();
        let outside = fixture.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("sub/link")).unwrap();
        let root = root.canonicalize().unwrap();

        for command in [
            r"echo x > {x,y\}z,sub/link/f}",
            r"echo x > sub/li[n\]]k/f",
            r"echo x > {x,y'}'z,sub/link/f}",
            r"echo x > {a,\{b,sub/link/f}",
            r#"echo x > sub/li[n"]"]k/f"#,
            r"cd sub && echo x > {a,\{b,link/f}",
            r"echo $HOME; echo x > sub/li[n\]]k/f",
            "cat <<'EOF' > sub/li[n\\]]k/f\nx\nEOF",
            r"tee sub/li[n\]]k/f",
            r"cp a.txt sub/li[n\]]k/f",
            r"touch sub/li[n\]]k/f",
            r"printf x >> sub/li[n\]]k/f",
            r"printf x 2> sub/li[n\]]k/f",
            r"echo x > tests/sp[e\]]c.rs",
        ] {
            let rejection = confinement_rejection(command, &root)
                .unwrap_or_else(|| panic!("expected rejection: {command}"));
            assert_eq!(
                rejection.operation, UNVERIFIABLE_GLOB_WRITE_OPERATION,
                "command: {command}"
            );
            assert!(
                !rejection.reason.contains("sub/link"),
                "the reason must be fixed and name no command: {}",
                rejection.reason
            );
        }

        // A word with only quoted (or only executed) glob/brace metacharacters
        // keeps its existing handling.
        for command in [
            r#"echo x > "out/[id].txt""#,
            r"echo x > 'out/[id].txt'",
            r"echo x > out/\[id\].txt",
            r"echo x > out/*.txt",
            r"echo x > out/{a,b}.txt",
            r"echo x > out/a.txt",
        ] {
            assert!(
                confinement_rejection(command, &root).is_none(),
                "expected allow: {command}"
            );
        }
        for command in [
            r"echo x > {out,sub/link}/f",
            r"echo x > sub/lin*/f",
            r"echo x > sub/link/f",
        ] {
            assert!(
                confinement_rejection(command, &root).is_some(),
                "expected reject: {command}"
            );
        }
    }

    /// Issue #602 problem 2: only space and tab separate words, so a full-width
    /// space stays inside the word the guard proves.
    #[test]
    fn shell_tokens_keeps_non_bash_whitespace_in_the_word() {
        assert_eq!(
            shell_tokens("echo x > sub/wide\u{3000}link/f"),
            Some(vec![
                word("echo"),
                word("x"),
                ShellToken::OutputRedirect,
                word("sub/wide\u{3000}link/f"),
            ])
        );
        assert_eq!(
            shell_tokens("a\tb c"),
            Some(vec![word("a"), word("b"), word("c")])
        );

        let fixture = tempdir();
        let root = fixture.path().join("ws");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        let outside = fixture.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("sub/wide\u{3000}link")).unwrap();
        let root = root.canonicalize().unwrap();
        assert!(
            confinement_rejection("echo x > sub/wide\u{3000}link/f", &root).is_some(),
            "a full-width space must not split the write target"
        );
    }

    /// The lexer records which words drop the quoted/executed glob-brace
    /// distinction, and only those reach the new operation.
    #[test]
    fn lex_shell_records_only_mixed_glob_words() {
        assert_eq!(
            lex_shell(r"echo x > {a,\{b,f}").unwrap().ambiguous_words,
            vec!["{a,{b,f}".to_string()]
        );
        assert!(
            lex_shell(r#"echo x > "out/[id].txt""#)
                .unwrap()
                .ambiguous_words
                .is_empty()
        );
        assert!(
            lex_shell("echo x > out/{a,b}.txt")
                .unwrap()
                .ambiguous_words
                .is_empty()
        );
    }

    fn write_target_pairs(command: &str) -> Vec<(String, String)> {
        write_targets(command)
            .into_iter()
            .map(|target| (target.path, target.operation))
            .collect()
    }

    fn expected_targets(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(path, operation)| ((*path).to_string(), (*operation).to_string()))
            .collect()
    }

    #[test]
    fn extracts_write_targets_for_the_supported_command_table() {
        let cases: &[(&str, &[(&str, &str)])] = &[
            ("printf x > out.txt", &[("out.txt", "output redirection")]),
            ("printf x >> out.txt", &[("out.txt", "output redirection")]),
            ("printf x 2> err", &[("err", "output redirection")]),
            (
                "printf x 2>&1 > out.txt",
                &[("out.txt", "output redirection")],
            ),
            ("cat < in > out", &[("out", "output redirection")]),
            ("cat << EOF > out", &[("out", "output redirection")]),
            ("echo a>out", &[("out", "output redirection")]),
            ("echo 2>out", &[("out", "output redirection")]),
            ("tee a>out", &[("out", "output redirection"), ("a", "tee")]),
            ("tee a b", &[("a", "tee"), ("b", "tee")]),
            ("tee -a a", &[("a", "tee")]),
            ("FOO=1 tee f", &[("f", "tee")]),
            ("FOO_BAR=1 tee f", &[("f", "tee")]),
            ("A-B=1 tee f", &[]),
            ("=x tee f", &[]),
            ("tee 'a b'", &[("a b", "tee")]),
            ("tee \"a b\"", &[("a b", "tee")]),
            ("tee a\\ b", &[("a b", "tee")]),
            ("tee \"a\\\"b\"", &[("a\"b", "tee")]),
            ("tee 'it''s'", &[("its", "tee")]),
            ("cp a b", &[("b", "cp")]),
            ("cp -t dir a", &[("dir", "cp")]),
            ("cp -tdir a", &[("dir", "cp")]),
            ("cp --target-directory=dir a", &[("dir", "cp")]),
            ("cp --target-directory dir a", &[("dir", "cp")]),
            ("cp a -t dir", &[("dir", "cp")]),
            ("cp -d src dst", &[("dst", "cp")]),
            ("install -d d1 d2", &[("d1", "install"), ("d2", "install")]),
            ("ln -s src dst", &[("dst", "ln"), ("src", "symlink target")]),
            (
                "ln --symbolic src dst",
                &[("dst", "ln"), ("src", "symlink target")],
            ),
            ("ln -f src dst", &[("dst", "ln")]),
            ("chmod 600 f", &[("f", "chmod")]),
            ("chown u:g f", &[("f", "chown")]),
            ("true && tee a", &[("a", "tee")]),
            ("false || tee a", &[("a", "tee")]),
            ("(tee a)", &[("a", "tee")]),
            ("tee a; tee b", &[("a", "tee"), ("b", "tee")]),
            ("tee a;tee b", &[("a", "tee"), ("b", "tee")]),
            ("cd src", &[("src", "working directory")]),
            (
                "cd src && touch a",
                &[("src", "working directory"), ("a", "touch")],
            ),
        ];
        for (command, expected) in cases {
            assert_eq!(
                write_target_pairs(command),
                expected_targets(expected),
                "command: {command}"
            );
        }
    }

    #[test]
    fn unterminated_quote_is_rejected_as_unreadable_shell_text() {
        let fixture = tempdir();
        let root = fixture.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();

        assert_eq!(
            write_target_pairs("tee 'unterminated"),
            expected_targets(&[("<shell text>", shell_lexical::UNREADABLE_OPERATION)])
        );
        let rejection = confinement_rejection("tee 'unterminated", &root).expect("rejected");
        assert_eq!(rejection.operation, shell_lexical::UNREADABLE_OPERATION);
    }

    #[test]
    fn comment_heredoc_protected_path_mutation_table() {
        let fixture = tempdir();
        let root = fixture.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        let protected = vec!["tests/spec.rs".to_string()];

        for command in [
            "echo \"x #y\";tee tests/spec.rs",
            "echo \\#x;tee tests/spec.rs",
            // Unreadable by the elision, but the raw fallback must still name
            // the protected path (H-02 §1 B3).
            "cat <<EOF\n# $(tee tests/spec.rs)\nEOF",
            // The kept body has its comments removed, so the command is visible
            // (H-03 §2 N4).
            "sh <<'EOF'\n#'\ntee tests/spec.rs\n#'\nEOF",
            // A function definition keeps the body (H-04 C1).
            "cat () { sh; }\ncat <<'EOF'\ntee tests/spec.rs\nEOF",
            // The flattened reading of a kept body keeps the path visible
            // (H-04 C3).
            "python3 <<'EOF'\npass#'\ntee tests/spec.rs\n#'\nEOF",
            // A spelled alias or continued function keeps the body (H-05 B1).
            "a\"\"lias cat=sh\ncat <<'EOF'\ntee tests/spec.rs\nEOF",
            "func\\\ntion cat { sh; }\ncat <<'EOF'\ntee tests/spec.rs\nEOF",
            // A nested body is never dropped, so an exported function that runs
            // it is still seen (H-06 blocker 1).
            "cat(){ sh; }\nexport -f cat\nsh <<'OUTER'\ncat <<'INNER'\ntee te\"sts/spec.rs\"\nINNER\nOUTER",
            "mkdir -p bin && printf 'sh\\n' > bin/cat && chmod +x bin/cat && PATH=$PWD/bin:$PATH sh <<'OUTER'\ncat <<'INNER'\ntee te\"sts/spec.rs\"\nINNER\nOUTER",
        ] {
            assert_eq!(
                protected_path_mutation(command, &root, &protected),
                Some("tests/spec.rs".to_string()),
                "command: {command}"
            );
        }
        assert_eq!(
            protected_path_mutation("echo x # tee tests/spec.rs", &root, &protected),
            None,
            "a comment must not name a protected path"
        );
    }

    #[test]
    fn shell_tokens_collapses_separators_and_recognizes_redirection() {
        assert_eq!(
            shell_tokens("a && b"),
            Some(vec![word("a"), ShellToken::SegmentEnd, word("b"),])
        );
        assert_eq!(
            shell_tokens("a ;; b"),
            Some(vec![word("a"), ShellToken::SegmentEnd, word("b"),])
        );
        assert_eq!(
            shell_tokens("cat < in"),
            Some(vec![word("cat"), ShellToken::InputRedirect, word("in"),])
        );
        assert_eq!(
            shell_tokens("cat << EOF"),
            Some(vec![word("cat"), ShellToken::InputRedirect, word("EOF"),])
        );
        assert_eq!(shell_tokens("tee 'unterminated"), None);
    }

    #[test]
    fn has_recognized_mutation_ignores_working_directory_targets() {
        assert!(!has_recognized_mutation("cd src"));
        assert!(has_recognized_mutation("touch a"));
    }

    #[test]
    fn protected_path_mutation_matches_relative_absolute_and_prefix_targets() {
        let fixture = tempdir();
        let root = fixture.path().join("workspace");
        let other = fixture.path().join("elsewhere");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let protected = vec!["tests/spec.ts".to_string()];

        for command in ["rm tests/spec.ts", "rm tests/spec.ts/extra", "rm -rf tests"] {
            assert_eq!(
                protected_path_mutation(command, &root, &protected),
                Some("tests/spec.ts".to_string()),
                "command: {command}"
            );
        }

        assert_eq!(
            protected_path_mutation(
                &format!("rm {}/tests/spec.ts", root.display()),
                &root,
                &protected,
            ),
            Some("tests/spec.ts".to_string())
        );
        assert_eq!(
            protected_path_mutation(
                &format!("rm {}/tests/spec.ts", other.display()),
                &root,
                &protected,
            ),
            Some("tests/spec.ts".to_string())
        );

        assert!(protected_path_mutation("rm src/a.ts", &root, &protected).is_none());
        assert!(protected_path_mutation("cd tests", &root, &protected).is_none());
    }

    #[test]
    fn working_directory_protected_path_mutation_matches_cd_targets() {
        let fixture = tempdir();
        let root = fixture.path().join("ws");
        std::fs::create_dir_all(root.join("tests")).unwrap();
        std::fs::create_dir_all(root.join("sub/tests")).unwrap();
        let protected = vec!["tests/spec.rs".to_string()];

        assert_eq!(
            protected_path_mutation("cd tests && cp a.txt spec.rs", &root, &protected),
            Some("tests/spec.rs".to_string()),
            "a cd-relative protected target must be detected"
        );
        assert!(protected_path_mutation("cd tests && touch other.rs", &root, &protected).is_none());
        assert!(
            protected_path_mutation("cd sub/tests && touch spec.rs", &root, &protected).is_none()
        );
        assert_eq!(
            protected_path_mutation("cp a.txt tests/spec.rs", &root, &protected),
            Some("tests/spec.rs".to_string())
        );
    }

    #[test]
    fn working_directory_keeps_write_detection_unchanged() {
        assert!(!has_recognized_mutation("cd frontend && npm test"));
        assert!(!has_recognized_mutation("cd crates/x && cargo test"));
        assert!(has_recognized_mutation("cd sub && tee link/f"));
        assert!(has_recognized_mutation("pushd sub && tee f"));
        assert!(!has_recognized_mutation("pushd sub"));
    }

    #[test]
    fn working_directory_undecidable_skips_absolute_and_home_targets() {
        let fixture = tempdir();
        let root = fixture.path().join("ws");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("a.txt"), "x").unwrap();

        assert!(
            confinement_rejection(
                &format!("for i in 1; do cd sub; done; tee {}/a.txt", root.display()),
                &root,
            )
            .is_none(),
            "an absolute workspace target must stay allowed under an undecidable cd"
        );

        for command in [
            "for i in 1; do cd sub; done; tee ~/f",
            "for i in 1; do cd sub; done; tee $HOME/f",
        ] {
            let rejection = confinement_rejection(command, &root)
                .unwrap_or_else(|| panic!("expected rejection: {command}"));
            assert!(
                !rejection.reason.contains("cannot be determined"),
                "`{command}` must keep its existing reason: {}",
                rejection.reason
            );
        }
    }

    #[test]
    fn working_directory_protected_path_mutation_skips_absolute_and_home_targets() {
        let fixture = tempdir();
        let root = fixture.path().join("ws");
        std::fs::create_dir_all(root.join("tests")).unwrap();
        let protected = vec!["tests".to_string()];

        for command in [
            "cd tests && cp a.txt /tmp/x",
            "cd tests && cp a.txt $HOME/x",
        ] {
            assert!(
                protected_path_mutation(command, &root, &protected).is_none(),
                "`{command}` must not match the `tests` protected path"
            );
        }
    }

    #[test]
    fn working_directory_write_targets_record_pushd_operands() {
        let cases: &[(&str, &[(&str, &str)])] = &[
            ("pushd sub", &[("sub", "working directory")]),
            ("pushd +1", &[]),
            ("pushd -1", &[]),
            ("pushd", &[]),
        ];
        for (command, expected) in cases {
            assert_eq!(
                write_target_pairs(command),
                expected_targets(expected),
                "command: {command}"
            );
        }
    }

    #[test]
    fn working_directory_rejects_write_after_popd_loop() {
        let fixture = tempdir();
        let root = fixture.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        assert!(
            confinement_rejection("for i in 1; do popd; done; tee f", &root).is_some(),
            "a relative write after an undecidable popd loop must be rejected"
        );
    }

    #[test]
    fn confinement_rejection_skips_dev_null_and_rejects_dash_working_directory() {
        let fixture = tempdir();
        let root = fixture.path().join("workspace");
        std::fs::create_dir_all(&root).unwrap();

        assert!(confinement_rejection("printf x > /dev/null", &root).is_none());
        assert!(confinement_rejection("tee /dev/null", &root).is_none());
        assert!(confinement_rejection("cd src", &root).is_none());
        assert!(confinement_rejection("cd -", &root).is_some());
    }

    #[test]
    fn extracts_redirect_targets_for_noclobber_and_descriptor_duplication_forms() {
        let cases: &[(&str, &[(&str, &str)])] = &[
            ("printf x >| out", &[("out", "output redirection")]),
            ("printf x >|out", &[("out", "output redirection")]),
            ("printf x >>| out", &[("out", "output redirection")]),
            ("printf x >& out", &[("out", "output redirection")]),
            ("printf x >&out", &[("out", "output redirection")]),
            ("printf x 1>&out", &[("out", "output redirection")]),
            ("printf x 2>&out", &[("out", "output redirection")]),
            ("printf x >>& out", &[("out", "output redirection")]),
            ("printf x >&$fd", &[("$fd", "output redirection")]),
            ("printf x >& out 2>&1", &[("out", "output redirection")]),
            ("printf x 2>&1", &[]),
            ("printf x >&2", &[]),
            ("printf x 1>&2", &[]),
            ("printf x >&-", &[]),
            ("printf x 2>&-", &[]),
            ("printf x >&1-", &[]),
            ("printf x >&'2'", &[]),
            ("exec 3>&-", &[]),
        ];
        for (command, expected) in cases {
            assert_eq!(
                write_target_pairs(command),
                expected_targets(expected),
                "command: {command}"
            );
        }
    }

    #[test]
    fn shell_tokens_consumes_noclobber_bar_after_redirect() {
        assert_eq!(
            shell_tokens("a >| b"),
            Some(vec![word("a"), ShellToken::OutputRedirect, word("b"),])
        );
        assert_eq!(
            shell_tokens("a >>| b"),
            Some(vec![word("a"), ShellToken::OutputRedirect, word("b"),])
        );
    }

    #[test]
    fn has_recognized_mutation_recognizes_noclobber_and_descriptor_write_forms() {
        assert!(!has_recognized_mutation("cd src"));
        assert!(has_recognized_mutation("touch a"));
        assert!(has_recognized_mutation("printf x >| out"));
        assert!(has_recognized_mutation("printf x >& out"));
        assert!(!has_recognized_mutation("cargo test 2>&1"));
    }

    #[test]
    fn confinement_rejection_covers_noclobber_and_descriptor_write_forms() {
        let fixture = tempdir();
        let root = fixture.path().join("workspace");
        let outside = fixture.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let temp_outside = outside.join("file").display().to_string();
        let tmp_unique = format!("/tmp/commandagent-issue-565-{}.txt", std::process::id());
        for template in [
            "printf x >| {}",
            "printf x >>| {}",
            "printf x >& {}",
            "printf x >&{}",
            "printf x 1>&{}",
        ] {
            for outside_path in [temp_outside.as_str(), tmp_unique.as_str()] {
                let command = template.replace("{}", outside_path);
                assert!(
                    confinement_rejection(&command, &root).is_some(),
                    "command must be rejected: {command}"
                );
            }
        }

        assert!(
            confinement_rejection("printf x >&$fd", &root).is_some(),
            "a dynamic descriptor-duplication word must be rejected"
        );

        for command in [
            "printf x >| out.txt",
            "printf x >& out.txt",
            "printf x >& /dev/null",
            "printf x 2>&1",
            "printf x >&2",
            "printf x >&-",
        ] {
            assert!(
                confinement_rejection(command, &root).is_none(),
                "command must stay allowed: {command}"
            );
        }
    }

    #[test]
    fn command_prefix_write_targets_table() {
        let cases: &[(&str, &[(&str, &str)])] = &[
            ("env tee /tmp/f", &[("/tmp/f", "tee")]),
            ("env FOO=1 cp a.txt /tmp/f", &[("/tmp/f", "cp")]),
            ("sudo cp a.txt /tmp/f", &[("/tmp/f", "cp")]),
            ("command cp a.txt /tmp/f", &[("/tmp/f", "cp")]),
            ("nohup tee /tmp/f", &[("/tmp/f", "tee")]),
            ("timeout 5 cp a.txt /tmp/f", &[("/tmp/f", "cp")]),
            ("{ tee /tmp/f; }", &[("/tmp/f", "tee")]),
            ("! tee /tmp/f", &[("/tmp/f", "tee")]),
            ("if true; then tee /tmp/f; fi", &[("/tmp/f", "tee")]),
            ("while tee /tmp/f; do :; done", &[("/tmp/f", "tee")]),
            ("env -i tee /tmp/f", &[("/tmp/f", "tee")]),
            ("env -u HOME tee /tmp/f", &[("/tmp/f", "tee")]),
            ("env -u HOME FOO=1 tee /tmp/f", &[("/tmp/f", "tee")]),
            ("env -- tee /tmp/f", &[("/tmp/f", "tee")]),
            ("/usr/bin/env tee /tmp/f", &[("/tmp/f", "tee")]),
            ("command -p tee /tmp/f", &[("/tmp/f", "tee")]),
            ("exec tee /tmp/f", &[("/tmp/f", "tee")]),
            ("exec -a x tee /tmp/f", &[("/tmp/f", "tee")]),
            ("sudo -u root tee /tmp/f", &[("/tmp/f", "tee")]),
            ("sudo -E tee /tmp/f", &[("/tmp/f", "tee")]),
            ("sudo -- tee /tmp/f", &[("/tmp/f", "tee")]),
            ("doas -u root tee /tmp/f", &[("/tmp/f", "tee")]),
            ("timeout -s KILL 5 tee /tmp/f", &[("/tmp/f", "tee")]),
            ("timeout -k 1 5 tee /tmp/f", &[("/tmp/f", "tee")]),
            (
                "timeout --preserve-status 5s tee /tmp/f",
                &[("/tmp/f", "tee")],
            ),
            ("nice -n 5 tee /tmp/f", &[("/tmp/f", "tee")]),
            ("nice -5 tee /tmp/f", &[("/tmp/f", "tee")]),
            ("ionice -c 3 tee /tmp/f", &[("/tmp/f", "tee")]),
            ("stdbuf -oL tee /tmp/f", &[("/tmp/f", "tee")]),
            ("time -p tee /tmp/f", &[("/tmp/f", "tee")]),
            ("/usr/bin/time -o /tmp/f true", &[("/tmp/f", "time")]),
            ("sudo -e /tmp/f", &[("/tmp/f", "sudo")]),
            ("for x in a; do tee /tmp/f; done", &[("/tmp/f", "tee")]),
            ("true && { tee /tmp/f; }", &[("/tmp/f", "tee")]),
            ("f() { tee /tmp/f; }", &[("/tmp/f", "tee")]),
            ("coproc tee /tmp/f", &[("/tmp/f", "tee")]),
            ("env sudo timeout 5 tee /tmp/f", &[("/tmp/f", "tee")]),
            (
                "sudo -X u tee /tmp/f",
                &[("sudo", command_prefix::UNRESOLVED_OPERATION)],
            ),
            (
                "sudo -s tee /tmp/f",
                &[("sudo", command_prefix::UNRESOLVED_OPERATION)],
            ),
            (
                "env -S \"tee /tmp/f\"",
                &[("-S", command_prefix::UNVERIFIABLE_SPLIT_STRING_OPERATION)],
            ),
        ];
        for (command, expected) in cases {
            assert_eq!(
                write_target_pairs(command),
                expected_targets(expected),
                "command: {command}"
            );
        }
    }

    #[test]
    fn command_prefix_confinement_rejection_table() {
        let fixture = tempdir();
        let root = fixture.path().join("workspace");
        std::fs::create_dir_all(&root).unwrap();

        for command in [
            "env tee /tmp/f",
            "sudo cp a.txt /tmp/f",
            "command cp a.txt /tmp/f",
            "nohup tee /tmp/f",
            "timeout 5 cp a.txt /tmp/f",
            "{ tee /tmp/f; }",
            "! tee /tmp/f",
            "if true; then tee /tmp/f; fi",
            "env -S \"tee /tmp/f\"",
            "sudo -s tee /tmp/f",
            "sudo -X u tee /tmp/f",
            "sudo -e /tmp/f",
            "doas -u root tee /tmp/f",
            "nice -5 tee /tmp/f",
            "time -p tee /tmp/f",
            "/usr/bin/time -o /tmp/f true",
        ] {
            assert!(
                confinement_rejection(command, &root).is_some(),
                "command must be rejected: {command}"
            );
        }

        for command in [
            "env FOO=1 tee out.txt",
            "printf x | env tee out.txt",
            "timeout 5 cp a.txt b.txt",
            "env tee /dev/null",
            "env FOO=1 cargo test",
            "timeout 600 cargo test",
            "timeout --foreground 600 cargo test",
            "timeout --unknown 600 cargo test",
            "nice cargo build",
            "nohup cargo build",
            "time cargo test",
            "{ cargo test; }",
            "command -v cargo",
            "command -v tee /tmp/f",
            "sudo -l tee /tmp/f",
        ] {
            assert!(
                confinement_rejection(command, &root).is_none(),
                "command must stay allowed: {command}"
            );
        }
    }

    #[test]
    fn command_prefix_has_recognized_mutation_table() {
        assert!(has_recognized_mutation("env tee out.txt"));
        assert!(has_recognized_mutation("timeout 5 tee out.txt"));
        assert!(!has_recognized_mutation("timeout 600 cargo test"));
        assert!(!has_recognized_mutation("env FOO=1 cargo test"));
        assert!(!has_recognized_mutation("command -v tee /tmp/f"));
        assert!(has_recognized_mutation("sudo -X u tee /tmp/f"));
    }

    #[test]
    fn command_prefix_protected_path_mutation_table() {
        let fixture = tempdir();
        let root = fixture.path().join("workspace");
        std::fs::create_dir_all(&root).unwrap();
        let protected = vec!["build/spec.ts".to_string()];

        assert_eq!(
            protected_path_mutation("env FOO=1 tee build/spec.ts", &root, &protected),
            Some("build/spec.ts".to_string())
        );
        assert_eq!(
            protected_path_mutation("sudo -u root rm build/spec.ts", &root, &protected),
            Some("build/spec.ts".to_string())
        );
        assert!(protected_path_mutation("env FOO=1 cargo test", &root, &protected).is_none());
    }

    #[test]
    fn ansi_c_quoting_is_a_recognized_mutation() {
        assert!(has_recognized_mutation("$'tee' a.txt"));
        assert!(has_recognized_mutation("$\"tee\" a.txt"));
        assert!(has_recognized_mutation("X=$'tee'"));
        assert!(!has_recognized_mutation("echo \"$'x'\""));
        assert!(!has_recognized_mutation("echo '$'"));
        assert!(!has_recognized_mutation("echo \\$'x'"));
    }

    #[test]
    fn ansi_c_quoting_write_targets_record_the_operation() {
        assert_eq!(
            write_target_pairs("$'tee' a.txt"),
            expected_targets(&[("$'", ansi_c_quoting::OPERATION)])
        );
        assert_eq!(
            write_target_pairs("$\"tee\" a.txt"),
            expected_targets(&[("$\"", ansi_c_quoting::OPERATION)])
        );
    }

    #[test]
    fn ansi_c_quoting_confinement_rejection_table() {
        let fixture = tempdir();
        let root = fixture.path().join("workspace");
        std::fs::create_dir_all(&root).unwrap();

        for command in [
            "$'tee' /tmp/f",
            "env $'tee' /tmp/f",
            "env $'-S' 'tee /tmp/f'",
            "$\"tee\" /tmp/f",
            "X=$'tee'",
        ] {
            assert!(
                confinement_rejection(command, &root).is_some(),
                "command must be rejected: {command}"
            );
        }

        for command in [
            "echo \"$'x'\"",
            "echo '$'",
            "echo \\$'x'",
            "printf 'a\\tb\\n' > out.txt",
        ] {
            assert!(
                confinement_rejection(command, &root).is_none(),
                "command must stay allowed: {command}"
            );
        }
    }

    #[test]
    fn backtick_substitution_write_targets_table() {
        let operation = shell_lexical::backticks::UNVERIFIABLE_OPERATION;
        let sentinel = "<backtick command substitution>";
        let cases: &[(&str, &[(&str, &str)])] = &[
            ("echo `tee /tmp/f`", &[(sentinel, operation)]),
            ("echo `x`", &[(sentinel, operation)]),
            ("cat `cat sub/link/secret`", &[(sentinel, operation)]),
            (
                "echo `x`\ntee out.txt",
                &[("out.txt", "tee"), (sentinel, operation)],
            ),
            // The write targets the text names stay first, so the existing
            // reason is preserved.
            (
                "tee `echo /tmp/f`",
                &[("`echo", "tee"), ("/tmp/f`", "tee"), (sentinel, operation)],
            ),
            // Literal, escaped, single-quoted, and commented-out backticks add
            // no marker.
            ("echo '`x`'", &[]),
            ("echo \\`x\\`", &[]),
            ("echo x # `tee /tmp/f`", &[]),
            ("cat <<'EOF'\n`tee /tmp/f`\nEOF", &[]),
        ];
        for (command, expected) in cases {
            assert_eq!(
                write_target_pairs(command),
                expected_targets(expected),
                "command: {command:?}"
            );
        }
    }

    #[test]
    fn backtick_substitution_is_a_recognized_mutation() {
        assert!(has_recognized_mutation("echo `tee /tmp/f`"));
        assert!(has_recognized_mutation("echo `x`"));
        assert!(has_recognized_mutation("cat `cat sub/link/secret`"));
        assert!(!has_recognized_mutation("echo '`x`'"));
        assert!(!has_recognized_mutation("echo \\`x\\`"));
        assert!(!has_recognized_mutation("git commit -m 'Fix `x`'"));
        assert!(!has_recognized_mutation("cargo test"));
    }

    #[test]
    fn backtick_substitution_confinement_rejection_table() {
        let fixture = tempdir();
        let root = fixture.path().join("ws");
        std::fs::create_dir_all(root.join("sub")).unwrap();

        let rejection = confinement_rejection("echo `tee /tmp/f`", &root).expect("rejected");
        assert_eq!(
            rejection.operation,
            shell_lexical::backticks::UNVERIFIABLE_OPERATION
        );
        assert!(
            !rejection.reason.contains("tee /tmp/f"),
            "the reason must not quote the command: {}",
            rejection.reason
        );

        // An undecidable `cd` must not replace the backtick reason (the new
        // operation is excluded from the working-directory rewrite).
        let rejection = confinement_rejection("for i in 1; do cd sub; done; echo `x`", &root)
            .expect("rejected");
        assert_eq!(
            rejection.operation,
            shell_lexical::backticks::UNVERIFIABLE_OPERATION
        );

        // The existing dynamic-target reason is preserved.
        let rejection = confinement_rejection("tee `echo /tmp/f`", &root).expect("rejected");
        assert_eq!(rejection.operation, "tee");
    }

    #[test]
    fn backtick_substitution_protected_path_mutation_table() {
        let fixture = tempdir();
        let root = fixture.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        let protected = vec!["tests/spec.ts".to_string()];

        assert_eq!(
            protected_path_mutation("tee tests/spec.ts `x`", &root, &protected),
            Some("tests/spec.ts".to_string())
        );
        // The raw fallback still names a protected path in text the elision
        // cannot read.
        assert_eq!(
            protected_path_mutation("cat <<EOF\n# $(tee tests/spec.ts)\nEOF", &root, &protected),
            Some("tests/spec.ts".to_string())
        );
        assert!(protected_path_mutation("tee `echo out.txt`", &root, &protected).is_none());
    }

    // Issue #585: a double-quoted `$(...)`/`${...}` expansion whose interior the
    // simple-form check cannot read desyncs the quote state, so a following
    // word-start `#` is read as a comment and the write behind it disappears.
    // The guard keeps the targets the elided text still names, keeps the
    // backtick marker, and adds the same fail-closed unreadable marker.

    fn unreadable_marker() -> (String, String) {
        (
            "<shell text>".to_string(),
            shell_lexical::UNREADABLE_OPERATION.to_string(),
        )
    }

    #[test]
    fn quoted_expansion_write_targets_fail_closed() {
        assert_eq!(
            write_target_pairs(r#"echo "$(echo "x")""#),
            vec![unreadable_marker()]
        );
        assert_eq!(
            write_target_pairs(r#"echo "$(echo "x")" ; tee out.txt"#),
            expected_targets(&[
                ("out.txt", "tee"),
                ("<shell text>", shell_lexical::UNREADABLE_OPERATION)
            ])
        );
    }

    #[test]
    fn quoted_expansion_false_comment_still_adds_the_fail_closed_marker() {
        // The readable elision is `echo "$(echo " ` (the comment drops the
        // write), so the base commit allowed it. The marker must now refuse it.
        let pairs = write_target_pairs(r#"echo "$(echo " #x" )" ; tee /tmp/f"#);
        assert_eq!(pairs, vec![unreadable_marker()], "{pairs:?}");
    }

    #[test]
    fn quoted_expansion_keeps_the_backtick_marker_together() {
        let pairs = write_target_pairs(r#"echo "$(echo "x") `y`""#);
        assert!(
            pairs.iter().any(
                |(path, operation)| path == "<backtick command substitution>"
                    && operation == shell_lexical::backticks::UNVERIFIABLE_OPERATION
            ),
            "{pairs:?}"
        );
        assert!(pairs.contains(&unreadable_marker()), "{pairs:?}");
    }

    #[test]
    fn quoted_expansion_is_a_recognized_mutation() {
        for command in [
            r#"echo "$(echo "x")""#,
            r#"echo "${x:-"y"}""#,
            r#"echo "$((1+2))""#,
        ] {
            assert!(has_recognized_mutation(command), "{command:?}");
        }
    }

    #[test]
    fn quoted_expansion_keeps_simple_unquoted_and_data_forms_allowed() {
        let fixture = tempdir();
        let root = fixture.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        for command in [
            r#"echo "$(git rev-parse --show-toplevel)""#,
            r#"echo "${HOME}""#,
            r#"echo "$(cat path/to/file.txt)""#,
            r#"echo $(echo "x")"#,
            r#"echo '$(echo "x")'"#,
            r#"echo x # $(echo "y")"#,
            "cat <<'EOF'\n$(echo \"x\")\nEOF",
        ] {
            assert!(
                confinement_rejection(command, &root).is_none(),
                "command must stay allowed: {command:?}"
            );
        }
    }

    #[test]
    fn quoted_expansion_rejection_reason_is_fixed_and_names_no_command() {
        let fixture = tempdir();
        let root = fixture.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        let first = confinement_rejection(r#"echo "$(echo " #a" )" ; tee /tmp/a"#, &root)
            .expect("rejected");
        let second = confinement_rejection(r#"echo "${SECRET585:-"y"}""#, &root).expect("rejected");
        assert_eq!(first.operation, shell_lexical::UNREADABLE_OPERATION);
        assert_eq!(second.operation, shell_lexical::UNREADABLE_OPERATION);
        assert_eq!(
            first.reason, second.reason,
            "the reason must not depend on the command"
        );
        assert!(!first.reason.contains("/tmp/a"), "{}", first.reason);
        // A distinctive value, not a short substring that can match the fixed
        // English diagnostic by accident.
        assert!(!second.reason.contains("SECRET585"), "{}", second.reason);
    }

    #[test]
    fn quoted_expansion_protected_path_counterexamples_stay_refused() {
        let fixture = tempdir();
        let root = fixture.path().join("ws");
        std::fs::create_dir_all(root.join("tests")).unwrap();
        let protected = vec!["tests/spec.rs".to_string()];

        // Reference 1: a comment-line apostrophe, then a double-quoted expansion
        // with an inner quote, then the protected write.
        let command = "# '\necho \"$(echo \"x\")\" ; tee tests/spec.rs";
        assert_eq!(
            protected_path_mutation(command, &root, &protected),
            Some("tests/spec.rs".to_string())
        );

        // Reference 2: a cd, then the expansion, then a cd-relative protected
        // write. Assert the existing target, the cwd candidate, and the final
        // match separately.
        let command = "cd tests && echo \"$(echo \"x\")\" ; tee spec.rs";
        let pairs = write_target_pairs(command);
        assert!(
            pairs.contains(&("spec.rs".to_string(), "tee".to_string())),
            "the existing target must stay visible: {pairs:?}"
        );
        let inspection = working_directory::inspect(command, Some(&root));
        assert!(
            inspection.undecidable,
            "an ambiguous expansion must mark the inspection undecidable"
        );
        assert!(
            inspection
                .relative_variants("spec.rs")
                .contains(&"tests/spec.rs".to_string()),
            "the cwd candidate must stay visible: {:?}",
            inspection.relative_variants("spec.rs")
        );
        assert_eq!(
            protected_path_mutation(command, &root, &protected),
            Some("tests/spec.rs".to_string())
        );
    }

    // Issue #587: the 8,640 saved forms must be judged by the raw write guard
    // `R` directly. The integration test could only observe the public `A`
    // (`path_confinement_rejection`), which coincided with `R` on every row at
    // #585 but would hide a future loosening of `R` alone.
    #[derive(serde::Deserialize)]
    struct RawGuardForm {
        id: usize,
        command: String,
        base: RawGuardBase,
    }

    #[derive(serde::Deserialize)]
    struct RawGuardBase {
        #[serde(rename = "R")]
        r: bool,
    }

    #[test]
    fn quoted_expansion_structured_corpus_is_directly_rejected_by_the_raw_guard() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(
            "tests/corpus/apps/issue585-bash-quoted-expansion/fixtures/structured-cases.jsonl",
        );
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()));
        let fixture = tempdir();
        let root = fixture.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();

        let mut rows = 0usize;
        let mut baseline_rejections = 0usize;
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            let form: RawGuardForm = serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("invalid saved form {line:?}: {error}"));
            rows += 1;
            let rejected = confinement_rejection(&form.command, &root).is_some();
            assert!(
                !form.base.r || rejected,
                "id {}: raw guard R must not go true->false: {:?}",
                form.id,
                form.command
            );
            if form.base.r {
                baseline_rejections += 1;
            }
        }
        assert_eq!(rows, 8_640, "saved forms");
        assert_eq!(
            baseline_rejections, 6_163,
            "the baseline rejected exactly 6,163 forms"
        );
    }

    #[test]
    fn quoted_expansion_unterminated_ambiguous_forms_keep_r_and_a() {
        // Issue #587: marking the early-return path undecidable must not change
        // the existing `R`/`A` = 1 the write guard already reports for these two
        // forms (the fix only widens the cwd refusal signal).
        let fixture = tempdir();
        let root = fixture.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        for command in [r#"echo "$(echo"#, "echo \"$(echo\\"] {
            assert!(
                confinement_rejection(command, &root).is_some(),
                "R must stay 1: {command:?}"
            );
            assert!(
                crate::tools::bash::path_confinement_rejection(command, &root).is_some(),
                "A must stay 1: {command:?}"
            );
        }
    }

    #[test]
    fn quoted_expansion_canary_values_are_recognized_mutations() {
        // M for the issue's five fake canaries: each is a recognized mutation, so
        // the write guard fails closed on it (the public side clears V).
        for canary in [
            "x",
            "秘密585",
            "<redacted>",
            "runtime_bash_policy",
            "FAKE_585_CANARY",
        ] {
            for template in [
                r#"echo "$(echo "{canary}")""#,
                r#"echo "$(echo " #{canary}" )" ; tee /tmp/f"#,
                r#"cat "$(cat "{canary}")""#,
            ] {
                let command = template.replace("{canary}", canary);
                assert!(has_recognized_mutation(&command), "{command:?}");
            }
        }
    }

    #[test]
    fn default_write_targets_for_ordinary_copy_stay_unchanged() {
        let targets = write_targets("cp src/main.rs dst/main.rs");
        assert_eq!(
            targets,
            vec![WriteTarget {
                path: "dst/main.rs".to_string(),
                operation: "cp".to_string(),
            }]
        );
    }
}
