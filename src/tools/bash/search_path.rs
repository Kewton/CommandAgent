//! Search-path assignment checks for the Bash read guard (Issue #1425).
//!
//! The read guard confines words that name paths, but a leading assignment word
//! was judged as a variable rather than a path. After quote removal and brace
//! expansion, every word is inspected here, wherever it stands on the line:
//!
//! 1. an assignment word (`NAME=` / `NAME+=`) to a listed search-path variable
//!    has its value checked (`check_value`);
//! 2. on a line with a binding built-in, a whole listed name is refused;
//! 3. on a line with an indirect built-in, any listed name or `env` is refused;
//! 4. an `env` option that selects a path or parses a string is checked
//!    wherever the `env` word stands.
//!
//! Display segments (a bare `echo`, `printf`, `grep`, `egrep`, `fgrep`, `rg`)
//! and the code string of `sh -c` are skipped.

use std::path::{Component, Path};

use super::path_tokens::{Opener, Segment, Word};

const DATA: &[&str] = &["echo", "printf", "grep", "egrep", "fgrep", "rg"];
/// Built-ins that bind a whole name given as an argument.
const BINDERS: &[&str] = &["read", "mapfile", "readarray", "getopts", "coproc", "wait"];
/// Built-ins whose arguments hold names inside longer text or bind indirectly.
const INDIRECT: &[&str] = &["eval", "trap", "alias", "compgen", "complete", "bind"];
const DECL: &[&str] = &["declare", "typeset", "local", "readonly"];
const SHELLS: &[&str] = &["sh", "bash", "dash", "zsh", "ksh"];

/// How a search-path variable separates its entries, and which names are
/// checked.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Colon,
    ColonSemicolon,
    Semicolon,
    ColonSpace,
    Single,
}

fn kind_of(name: &str) -> Option<Kind> {
    if name.starts_with("LUA_PATH_") || name.starts_with("LUA_CPATH_") {
        return Some(Kind::Semicolon);
    }
    Some(match name {
        "PATH"
        | "PYTHONPATH"
        | "NODE_PATH"
        | "PERL5LIB"
        | "PERLLIB"
        | "RUBYLIB"
        | "GEM_PATH"
        | "CLASSPATH"
        | "DYLD_LIBRARY_PATH"
        | "DYLD_FRAMEWORK_PATH"
        | "DYLD_FALLBACK_LIBRARY_PATH"
        | "DYLD_FALLBACK_FRAMEWORK_PATH"
        | "DYLD_VERSIONED_LIBRARY_PATH"
        | "DYLD_VERSIONED_FRAMEWORK_PATH"
        | "DYLD_INSERT_LIBRARIES"
        | "FPATH"
        | "BASH_LOADABLES_PATH"
        | "PYTHONHOME" => Kind::Colon,
        "LD_LIBRARY_PATH" => Kind::ColonSemicolon,
        "LUA_PATH" | "LUA_CPATH" => Kind::Semicolon,
        "LD_PRELOAD" | "LD_AUDIT" => Kind::ColonSpace,
        "PYTHONUSERBASE" | "GEM_HOME" | "BASH_ENV" | "ENV" | "GIT_EXEC_PATH" | "ZDOTDIR" => {
            Kind::Single
        }
        _ => return None,
    })
}

fn is_separator(kind: Kind, ch: char) -> bool {
    match kind {
        Kind::Colon => ch == ':',
        Kind::ColonSemicolon => ch == ':' || ch == ';',
        Kind::Semicolon => ch == ';',
        Kind::ColonSpace => ch == ':' || ch == ' ' || ch == '\t',
        Kind::Single => false,
    }
}

/// The refused form (if any) and the search-path entries to confine.
#[derive(Default, Debug)]
pub(super) struct SearchPathVerdict {
    pub refusal: Option<String>,
    pub entries: Vec<String>,
}

impl SearchPathVerdict {
    fn refuse(&mut self, what: impl Into<String>) {
        if self.refusal.is_none() {
            self.refusal = Some(what.into());
        }
    }
}

fn is_ident(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

/// The quoted `$NAME` / `${NAME}` spellings the shell keeps literal.
fn literal_dollar_names(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut names = Vec::new();
    let mut quote: Option<char> = None;
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        match quote {
            Some('\'') => {
                if ch == '\'' {
                    quote = None;
                } else if ch == '$' {
                    names.push(read_name(&chars, index + 1));
                }
            }
            Some(_) => {
                if ch == '"' {
                    quote = None;
                } else if ch == '\\' {
                    if chars.get(index + 1) == Some(&'$') {
                        names.push(read_name(&chars, index + 2));
                    }
                    index += 1;
                }
            }
            None => {
                if ch == '\'' || ch == '"' {
                    quote = Some(ch);
                } else if ch == '\\' {
                    if chars.get(index + 1) == Some(&'$') {
                        names.push(read_name(&chars, index + 2));
                    }
                    index += 1;
                }
            }
        }
        index += 1;
    }
    names
}

fn read_name(chars: &[char], mut index: usize) -> String {
    if chars.get(index) == Some(&'{') {
        index += 1;
    }
    let name: String = chars[index.min(chars.len())..]
        .iter()
        .take_while(|ch| is_ident(**ch))
        .collect();
    if name.is_empty() {
        // The name is not readable; be conservative.
        "*".to_string()
    } else {
        name
    }
}

fn split_name(text: &str) -> Option<(&str, &str)> {
    let end = text.find(|ch: char| !is_ident(ch)).unwrap_or(text.len());
    let name = &text[..end];
    if name.is_empty() || name.starts_with(|ch: char| ch.is_ascii_digit()) {
        return None;
    }
    Some((name, &text[end..]))
}

/// One listed name found in a word.
struct Mention<'a> {
    start: usize,
    after: &'a str,
    assigning_expansion: bool,
}

fn mentions(text: &str) -> Vec<Mention<'_>> {
    let mut found = Vec::new();
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut index = 0;
    while index < chars.len() {
        let (start, ch) = chars[index];
        let boundary = index == 0 || !is_ident(chars[index - 1].1);
        if !(boundary && (ch.is_ascii_alphabetic() || ch == '_')) {
            index += 1;
            continue;
        }
        let mut end_index = index;
        while end_index < chars.len() && is_ident(chars[end_index].1) {
            end_index += 1;
        }
        let end = chars
            .get(end_index)
            .map_or(text.len(), |(offset, _)| *offset);
        index = end_index;
        let name = &text[start..end];
        if kind_of(name).is_none() {
            continue;
        }
        let before = &text[..start];
        let after = &text[end..];
        if before.ends_with('$') {
            continue;
        }
        if before.ends_with("${") || before.ends_with("${!") || before.ends_with("${#") {
            // A parameter expansion whose operator assigns before the closing
            // brace assigns the variable.
            let operator = after.split('}').next().unwrap_or(after);
            if operator.contains('=') {
                found.push(Mention {
                    start,
                    after,
                    assigning_expansion: true,
                });
            }
            continue;
        }
        found.push(Mention {
            start,
            after,
            assigning_expansion: false,
        });
    }
    found
}

/// Check one assignment value against the entry rules for its variable `kind`.
fn check_value(
    name: &str,
    kind: Kind,
    word: &Word,
    value: &str,
    literal_names: &[String],
    verdict: &mut SearchPathVerdict,
) {
    if word.glob {
        verdict.refuse(word.text.clone());
        return;
    }
    let entries: Vec<&str> = if kind == Kind::Single {
        vec![value]
    } else {
        value.split(|ch| is_separator(kind, ch)).collect()
    };
    for entry in entries {
        if entry.is_empty() {
            continue;
        }
        // A parent-directory component is refused regardless of how the path
        // is spelled or whether canonicalization can resolve it.
        if Path::new(entry)
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        {
            verdict.refuse(entry);
            continue;
        }
        if entry.starts_with('~') || entry.contains(":~") {
            verdict.refuse(entry);
            continue;
        }
        if entry.contains('$') || entry.contains('`') {
            let occurrences = word.text.matches(&format!("${name}")).count()
                + word.text.matches(&format!("${{{name}}}")).count();
            let literal = literal_names
                .iter()
                .any(|known| known == name || known == "*");
            // `$PWD` makes the word dynamic, so a single quoted self-reference
            // would pass for a live reference.
            let pwd = word.text.contains("$PWD") || word.text.contains("${PWD}");
            let self_ref = word.dynamic
                && (!literal || (occurrences == 1 && !pwd))
                && (entry == format!("${name}") || entry == format!("${{{name}}}"));
            if !self_ref {
                verdict.refuse(entry);
            }
            continue;
        }
        let spelled = if name.starts_with("LUA_") {
            entry.replace('?', "_")
        } else {
            entry.to_string()
        };
        if spelled.contains(['*', '?', '[', '{']) || spelled.contains(char::is_whitespace) {
            verdict.refuse(entry);
            continue;
        }
        verdict.entries.push(spelled);
    }
}

fn is_assignment(text: &str) -> bool {
    split_name(text).is_some_and(|(_, rest)| rest.starts_with('=') || rest.starts_with("+="))
}

/// Expands a brace word the way the shell would. A one-element range still
/// changes the word and is used when it differs from the original spelling.
fn expand(word: &Word) -> Vec<Word> {
    if !word.glob || is_assignment(&word.text) || !word.text.contains('{') {
        return vec![word.clone()];
    }
    match crate::tools::path_guard::expand_braces(&word.text) {
        Ok(texts) if texts.len() > 1 || texts.first().is_some_and(|text| *text != word.text) => {
            texts
                .into_iter()
                .map(|text| {
                    let mut expanded = word.clone();
                    expanded.glob = text.contains(['*', '?', '[', '{']);
                    expanded.text = text;
                    expanded
                })
                .collect()
        }
        _ => vec![word.clone()],
    }
}

/// `>|`: an empty output segment followed by a pipe is one redirect.
fn is_clobber(segments: &[Segment], index: usize) -> bool {
    index > 0
        && segments[index].opener == Opener::Pipe
        && segments[index - 1].opener == Opener::Output
        && segments[index - 1].words.is_empty()
}

/// A segment that starts a command: not a redirect target, and not the inside
/// or the tail of a `( … )` group.
fn starts_command(segments: &[Segment], index: usize) -> bool {
    matches!(
        segments[index].opener,
        Opener::Start | Opener::List | Opener::Background | Opener::Pipe
    ) && !is_clobber(segments, index)
}

/// The one word after `sh -c` / `bash -xc` when the shell is the first word of
/// a command segment: the code string, which stays the admitted limit.
fn is_shell_code(segments: &[Segment], index: usize, words: &[Word], word_index: usize) -> bool {
    let option = |word: &Word| {
        word.text.len() > 1
            && word.text.starts_with('-')
            && word.text.ends_with('c')
            && word.text[1..].chars().all(|ch| ch.is_ascii_alphabetic())
            && !word.quoted
            && !word.dynamic
    };
    word_index == 2
        && starts_command(segments, index)
        && !words[0].quoted
        && !words[0].dynamic
        && SHELLS.contains(&words[0].text.rsplit('/').next().unwrap_or(""))
        && option(&words[1])
}

/// A segment whose first word is a bare display or search program.
fn is_data(segments: &[Segment], index: usize, words: &[Word]) -> bool {
    starts_command(segments, index)
        && words
            .first()
            .is_some_and(|word| !word.quoted && !word.dynamic && DATA.contains(&word.text.as_str()))
        && (words[0].text != "printf"
            || !words.get(1).is_some_and(|word| word.text.starts_with("-v")))
}

fn is_env_word(text: &str) -> bool {
    text.rsplit('/')
        .next()
        .unwrap_or("")
        .eq_ignore_ascii_case("env")
}

/// Line-level facts shared by the word rules.
struct LineFlags {
    keyword: bool,
    alias: bool,
    decl: bool,
    binder: bool,
    indirect: bool,
    pwd_ok: bool,
    literal: Vec<String>,
}

impl LineFlags {
    fn of(lines: &[Vec<Word>], literal: Vec<String>) -> Self {
        let all = || lines.iter().flatten();
        let keyword = all().any(|word| matches!(word.text.as_str(), "set" | "shopt"))
            && all().any(|word| is_keyword_option(&word.text));
        let alias = all().any(|word| word.text == "alias");
        let decl = all().any(|word| DECL.contains(&word.text.as_str()));
        let binder = keyword
            || all().any(|word| BINDERS.contains(&word.text.as_str()))
            || (all().any(|word| word.text == "printf")
                && all().any(|word| word.text.starts_with("-v")));
        let indirect = all().any(|word| INDIRECT.contains(&word.text.as_str()))
            || (all().any(|word| DECL.contains(&word.text.as_str()))
                && all().any(|word| word.text.len() > 1 && word.text.starts_with(['-', '+'])));
        // `$PWD` counts as `.` unless the line may rewrite `PWD`: an
        // assignment, a whole word naming it, an option carrying it, or any
        // bare mention on a line with an indirect built-in.
        let pwd_ok = !literal.iter().any(|name| name == "PWD" || name == "*")
            && all().all(|word| {
                !(writes_pwd(word)
                    || (word.text.starts_with('-') && bare_pwd(&word.text))
                    || (indirect && bare_pwd(&word.text)))
            });
        LineFlags {
            keyword,
            alias,
            decl,
            binder,
            indirect,
            pwd_ok,
            literal,
        }
    }
}

fn is_keyword_option(text: &str) -> bool {
    text == "keyword" || (text.starts_with('-') && !text.starts_with("--") && text.contains('k'))
}

fn writes_pwd(word: &Word) -> bool {
    split_name(&word.text).is_some_and(|(name, rest)| {
        name == "PWD"
            && (rest.is_empty()
                || rest.starts_with('=')
                || rest.starts_with("+=")
                || rest.starts_with('['))
    })
}

fn bare_pwd(text: &str) -> bool {
    text.match_indices("PWD").any(|(at, _)| {
        let ident_before = text[..at].chars().next_back().is_some_and(is_ident);
        let ident_after = text[at + 3..].chars().next().is_some_and(is_ident);
        !(ident_before
            || ident_after
            || text[..at].ends_with('$')
            || (text[..at].ends_with("${") && text[at + 3..].starts_with('}')))
    })
}

fn expand_lines(segments: &[Segment]) -> Vec<Vec<Word>> {
    segments
        .iter()
        .map(|segment| segment.words.iter().flat_map(expand).collect())
        .collect()
}

/// Checks a whole command line. `text` is the quote-elided line the segments
/// came from.
pub(super) fn inspect(segments: &[Segment], text: &str) -> SearchPathVerdict {
    let literal = literal_dollar_names(text);
    let lines = expand_lines(segments);
    let flags = LineFlags::of(&lines, literal);
    let mut verdict = SearchPathVerdict::default();
    for (segment_index, words) in lines.iter().enumerate() {
        let data = is_data(segments, segment_index, words) && !flags.keyword && !flags.alias;
        for (word_index, word) in words.iter().enumerate() {
            // The code string of `sh -c` stays the admitted limit.
            if is_shell_code(segments, segment_index, words, word_index)
                && !word.dynamic
                && !flags.keyword
                && !flags.alias
            {
                continue;
            }
            let found = mentions(&word.text);
            if word.dynamic && found.iter().any(|m| m.assigning_expansion) {
                verdict.refuse(word.text.clone());
            }
            if data {
                continue;
            }
            if assignment_word(
                segments,
                &lines,
                segment_index,
                word_index,
                word,
                &flags,
                &mut verdict,
            ) {
                continue;
            }
            inspect_non_assignment_word(words, word_index, word, &found, &flags, &mut verdict);
        }
    }
    check_env_rule(segments, &lines, &flags, &mut verdict);
    verdict
}

/// Rule 1: an assignment word `NAME=value` / `NAME+=value` to a listed name,
/// wherever it stands, has its value checked. A subscript assignment word is
/// refused when the glob or a declarer keeps it from being a plain assignment.
fn assignment_word(
    segments: &[Segment],
    lines: &[Vec<Word>],
    segment_index: usize,
    word_index: usize,
    word: &Word,
    flags: &LineFlags,
    verdict: &mut SearchPathVerdict,
) -> bool {
    let Some((name, rest)) = split_name(&word.text) else {
        return false;
    };
    let Some(kind) = kind_of(name) else {
        return false;
    };
    let Some((append, value)) = split_value(rest) else {
        if rest.starts_with('[') && (word.glob || flags.decl) {
            verdict.refuse(word.text.clone());
        }
        return false;
    };
    let Some(words) = lines.get(segment_index) else {
        return false;
    };
    let Some(segment) = segments.get(segment_index) else {
        return false;
    };
    let glued_paren = value.is_empty()
        && word_index + 1 == words.len()
        && segment.glued_close
        && segments
            .get(segment_index + 1)
            .is_some_and(|next| next.opener == Opener::Group);
    let bad_append = append
        && (kind == Kind::Single
            || !value
                .chars()
                .next()
                .is_some_and(|ch| is_separator(kind, ch)));
    if glued_paren
        || bad_append
        || value.contains(['(', ')', '&', '|', '<', '>'])
        || (value.contains(';') && !is_separator(kind, ';'))
    {
        verdict.refuse(word.text.clone());
    } else {
        // `$PWD` is the shell's own directory, which `cd` checks confine.
        let value = if flags.pwd_ok && kind != Kind::Single {
            pwd_as_dot(value)
        } else {
            value.to_string()
        };
        check_value(name, kind, word, &value, &flags.literal, verdict);
    }
    // Rule 3 still applies: an indirect built-in makes every assignment form
    // refuse, whatever the value check decided.
    if flags.indirect {
        verdict.refuse(word.text.clone());
    }
    true
}

fn split_value(rest: &str) -> Option<(bool, &str)> {
    if let Some(value) = rest.strip_prefix("+=") {
        Some((true, value))
    } else {
        rest.strip_prefix('=').map(|value| (false, value))
    }
}

fn pwd_as_dot(value: &str) -> String {
    value
        .split(':')
        .map(|entry| {
            if entry == "$PWD" || entry == "${PWD}" {
                "."
            } else {
                entry
            }
        })
        .collect::<Vec<_>>()
        .join(":")
}

/// The shape checks for a word whose name is not an assignment to a listed
/// search-path variable.
fn inspect_non_assignment_word(
    words: &[Word],
    word_index: usize,
    word: &Word,
    found: &[Mention<'_>],
    flags: &LineFlags,
    verdict: &mut SearchPathVerdict,
) {
    // An element subscript value is arithmetic.
    if is_element_subscript(word, found) {
        verdict.refuse(word.text.clone());
    }
    // A brace left unexpanded that bash may still expand (a zero or huge step).
    if word.glob && word.text.contains('{') && word.text.contains("..") && word.text.contains('=') {
        verdict.refuse(word.text.clone());
    }
    if word.glob && word.text.contains('{') && !found.is_empty() {
        verdict.refuse(word.text.clone());
    }
    // An option word can carry an attached listed name.
    let attached = attached_name_option(&word.text);
    let whole = found.iter().any(|mention| {
        mention.start == 0 && (mention.after.is_empty() || mention.after.starts_with('['))
    }) || attached;
    // Rule 2 (`for`/`select` names) and rule 3.
    let loop_name = whole
        && word_index > 0
        && words
            .get(word_index - 1)
            .is_some_and(|previous| matches!(previous.text.as_str(), "for" | "select"));
    if loop_name || (flags.binder && whole) || (flags.indirect && (!found.is_empty() || attached)) {
        verdict.refuse(word.text.clone());
    }
}

fn is_element_subscript(word: &Word, found: &[Mention<'_>]) -> bool {
    word.text.starts_with('[')
        && word.text.contains("]=")
        && found
            .iter()
            .any(|mention| word.text[..mention.start].contains('['))
}

fn attached_name_option(text: &str) -> bool {
    text.starts_with('-')
        && (2..text.len().min(6)).any(|at| {
            text.is_char_boundary(at)
                && split_name(&text[at..]).is_some_and(|(name, _)| kind_of(name).is_some())
        })
}

/// Rule 4: an `env` word anywhere has its later options checked. Redirects do
/// not end it, and the first word of a redirect segment (its target) is not a
/// value.
fn check_env_rule(
    segments: &[Segment],
    lines: &[Vec<Word>],
    flags: &LineFlags,
    verdict: &mut SearchPathVerdict,
) {
    for (segment_index, words) in lines.iter().enumerate() {
        if is_data(segments, segment_index, words) && !flags.alias {
            continue;
        }
        for (word_index, word) in words.iter().enumerate() {
            // A word that can name `env` through an alias.
            if is_alias_to_env(word, flags) {
                verdict.refuse(word.text.clone());
            }
            if !is_env_word(&word.text) {
                continue;
            }
            let rest = env_command_tail(segments, lines, segment_index, word_index);
            for (option_index, option) in rest.iter().enumerate() {
                check_env_option(&rest, option_index, option, flags, verdict);
            }
        }
    }
}

fn is_alias_to_env(word: &Word, flags: &LineFlags) -> bool {
    flags.indirect
        && !word.text.starts_with("ENV=")
        && !is_env_word(&word.text)
        && word.text.contains([' ', '='])
        && word
            .text
            .to_ascii_lowercase()
            .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
            .any(|token| token == "env")
}

/// The words that can follow an `env` word, across redirects and `( … )`.
fn env_command_tail<'a>(
    segments: &[Segment],
    lines: &'a [Vec<Word>],
    segment_index: usize,
    word_index: usize,
) -> Vec<&'a Word> {
    let mut rest: Vec<&Word> = lines[segment_index][word_index + 1..].iter().collect();
    for (index, segment) in segments.iter().enumerate().skip(segment_index + 1) {
        if !is_clobber(segments, index)
            && !matches!(
                segment.opener,
                Opener::Input | Opener::Output | Opener::Duplicate | Opener::Group
            )
        {
            break;
        }
        // A redirect segment starts with its target: skip it.
        let skip = usize::from(segment.opener != Opener::Group || is_clobber(segments, index));
        rest.extend(lines[index].iter().skip(skip));
    }
    rest
}

fn check_env_option(
    rest: &[&Word],
    option_index: usize,
    option: &Word,
    flags: &LineFlags,
    verdict: &mut SearchPathVerdict,
) {
    let text = option.text.as_str();
    if text == "--path" {
        if let Some(next) = rest.get(option_index + 1) {
            check_value(
                "PATH",
                Kind::Colon,
                next,
                &next.text,
                &flags.literal,
                verdict,
            );
        }
    } else if let Some(value) = text.strip_prefix("--path=") {
        check_value("PATH", Kind::Colon, option, value, &flags.literal, verdict);
    } else if text.starts_with("--split") {
        verdict.refuse(text);
    } else if text.starts_with('-') && !text.starts_with("--") {
        check_env_short_option(rest, option_index, option, flags, verdict);
    }
}

/// `-P` selects a path list and `-S` parses an argument string. Leading
/// letters other than the recognized no-argument options (`i`, `0`, `v`) make
/// the option something else.
fn check_env_short_option(
    rest: &[&Word],
    option_index: usize,
    option: &Word,
    flags: &LineFlags,
    verdict: &mut SearchPathVerdict,
) {
    let text = option.text.as_str();
    let cut = text.find(['u', 'C', 'P', 'S']);
    let lead_ok = |stop: char| {
        text[1..]
            .chars()
            .take_while(|ch| *ch != stop)
            .all(|ch| "i0v".contains(ch))
    };
    match cut.map(|at| (text.as_bytes()[at], &text[at + 1..])) {
        Some((b'S', _)) if lead_ok('S') => verdict.refuse(text),
        Some((b'P', value)) if lead_ok('P') => {
            if !value.is_empty() {
                check_value("PATH", Kind::Colon, option, value, &flags.literal, verdict);
            } else if let Some(next) = rest.get(option_index + 1) {
                check_value(
                    "PATH",
                    Kind::Colon,
                    next,
                    &next.text,
                    &flags.literal,
                    verdict,
                );
            }
        }
        _ => {}
    }
}
