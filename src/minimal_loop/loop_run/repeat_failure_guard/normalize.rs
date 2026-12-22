//! Issue #1419: the command scanner and normalizer for the repeat-failure guard.
//!
//! The key is a structured value, never a joined string. Commands the scanner
//! cannot prove it read (heredocs, command substitution, groups, reserved
//! words, unclosed quotes, unsupported redirections) fall back to the trimmed
//! command text, which only matches the same text.

use std::fmt;
use std::path::Path;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct CommandKey(KeyKind);

#[derive(Clone, PartialEq, Eq)]
enum KeyKind {
    Parsed(Vec<Segment>),
    Raw(String),
}

impl fmt::Debug for CommandKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            KeyKind::Parsed(segments) => write!(
                f,
                "CommandKey {{ segments: {}, words: {} }}",
                segments.len(),
                segments.iter().map(|s| s.words.len()).sum::<usize>()
            ),
            KeyKind::Raw(raw) => write!(f, "CommandKey {{ raw_chars: {} }}", raw.chars().count()),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Segment {
    words: Vec<Word>,
    redirects: Vec<NormalizedRedirect>,
    connector: Connector,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Connector {
    And,
    Or,
    Seq,
    Pipe,
    Background,
    End,
}

#[derive(Clone, Eq)]
struct Word {
    value: String,
    raw: String,
    env_key: Option<String>,
}

impl PartialEq for Word {
    fn eq(&self, other: &Self) -> bool {
        if self.env_key != other.env_key {
            return false;
        }
        if has_special(&self.value) || has_special(&other.value) {
            self.raw == other.raw
        } else {
            self.value == other.value
        }
    }
}

fn has_special(value: &str) -> bool {
    value.chars().any(|ch| {
        matches!(
            ch,
            '$' | '`' | '*' | '?' | '[' | ']' | '{' | '}' | '~' | '\\'
        )
    })
}

#[derive(Clone, PartialEq, Eq)]
enum NormalizedRedirect {
    File {
        fd: Option<String>,
        op: &'static str,
        target: Word,
    },
    Merge {
        fd: Option<String>,
        target: String,
    },
}

impl NormalizedRedirect {
    fn is_file_output(&self) -> bool {
        matches!(
            self,
            Self::File { op, target, .. }
                if *op != "<" && target.value != "/dev/null"
        )
    }

    fn is_removable(&self) -> bool {
        match self {
            Self::Merge { fd, target } => matches!(
                (fd.as_deref(), target.as_str()),
                (Some("2"), "1") | (Some("1"), "2") | (None, "2")
            ),
            Self::File { fd, op, target } => {
                target.value == "/dev/null"
                    && matches!(
                        (fd.as_deref(), *op),
                        (None, ">") | (Some("1"), ">") | (Some("2"), ">") | (None, ">>")
                    )
            }
        }
    }
}

struct ParsedWord {
    value: String,
    raw: String,
    env_key: Option<String>,
}

enum RawRedirect {
    File {
        fd: Option<String>,
        op: &'static str,
        target: ParsedWord,
    },
    Merge {
        fd: Option<String>,
        target: String,
    },
}

impl RawRedirect {
    fn into_normalized(self) -> NormalizedRedirect {
        match self {
            Self::File { fd, op, target } => NormalizedRedirect::File {
                fd,
                op,
                target: Word {
                    value: target.value,
                    raw: target.raw,
                    env_key: None,
                },
            },
            Self::Merge { fd, target } => NormalizedRedirect::Merge { fd, target },
        }
    }
}

const RESERVED_WORDS: &[&str] = &[
    "case", "if", "then", "else", "elif", "fi", "for", "while", "until", "do", "done", "esac",
    "select", "function", "in", "time", "coproc",
];

pub(super) fn command_key(command: &str, root: &Path) -> CommandKey {
    let text = crate::tools::bash::strip_workspace_root_cd_prefix(command, root)
        .map(|normalization| normalization.normalized_command);
    let text = text.as_deref().unwrap_or(command);
    match parse_command(text) {
        Some(segments) => CommandKey(KeyKind::Parsed(segments)),
        None => CommandKey(KeyKind::Raw(text.trim().to_string())),
    }
}

fn parse_command(input: &str) -> Option<Vec<Segment>> {
    let chars: Vec<char> = input.chars().collect();
    let mut index = 0usize;
    let mut words: Vec<ParsedWord> = Vec::new();
    let mut redirects: Vec<RawRedirect> = Vec::new();
    let mut segments: Vec<Segment> = Vec::new();
    loop {
        skip_blanks(&chars, &mut index);
        if index >= chars.len() {
            if !words.is_empty() || !redirects.is_empty() {
                segments.push(build_segment(words, redirects, Connector::End)?);
            }
            break;
        }
        let ch = chars[index];
        match ch {
            '\n' | ';' => {
                index += 1;
                if !words.is_empty() || !redirects.is_empty() {
                    segments.push(build_segment(words, redirects, Connector::Seq)?);
                    words = Vec::new();
                    redirects = Vec::new();
                }
            }
            '&' if chars.get(index + 1) == Some(&'>') => {
                redirects.push(parse_redirect(&chars, &mut index, None)?);
            }
            '&' if chars.get(index + 1) == Some(&'&') => {
                index += 2;
                if words.is_empty() && redirects.is_empty() {
                    return None;
                }
                segments.push(build_segment(words, redirects, Connector::And)?);
                words = Vec::new();
                redirects = Vec::new();
            }
            '&' => {
                index += 1;
                if words.is_empty() && redirects.is_empty() {
                    return None;
                }
                segments.push(build_segment(words, redirects, Connector::Background)?);
                words = Vec::new();
                redirects = Vec::new();
            }
            '|' if chars.get(index + 1) == Some(&'|') => {
                index += 2;
                if words.is_empty() && redirects.is_empty() {
                    return None;
                }
                segments.push(build_segment(words, redirects, Connector::Or)?);
                words = Vec::new();
                redirects = Vec::new();
            }
            '|' => {
                if chars.get(index + 1) == Some(&'&') {
                    return None;
                }
                index += 1;
                if words.is_empty() && redirects.is_empty() {
                    return None;
                }
                segments.push(build_segment(words, redirects, Connector::Pipe)?);
                words = Vec::new();
                redirects = Vec::new();
            }
            '>' | '<' => {
                redirects.push(parse_redirect(&chars, &mut index, None)?);
            }
            digit if digit.is_ascii_digit() => {
                let mut lookahead = index;
                while lookahead < chars.len() && chars[lookahead].is_ascii_digit() {
                    lookahead += 1;
                }
                match chars.get(lookahead) {
                    Some('>') => {
                        let fd = chars[index..lookahead].iter().collect::<String>();
                        index = lookahead;
                        redirects.push(parse_redirect(&chars, &mut index, Some(fd))?);
                    }
                    Some('<') => return None,
                    _ => {
                        words.push(parse_word(&chars, &mut index)?);
                    }
                }
            }
            _ => {
                words.push(parse_word(&chars, &mut index)?);
            }
        }
    }
    if segments.is_empty() {
        return None;
    }
    if segments.last().is_some_and(|segment| {
        matches!(
            segment.connector,
            Connector::And | Connector::Or | Connector::Pipe | Connector::Background
        )
    }) {
        return None;
    }
    Some(segments)
}

fn skip_blanks(chars: &[char], index: &mut usize) {
    while *index < chars.len() {
        match chars[*index] {
            ' ' | '\t' => *index += 1,
            '\\' if chars.get(*index + 1) == Some(&'\n') => *index += 2,
            '\\' if chars.get(*index + 1) == Some(&'\r')
                && chars.get(*index + 2) == Some(&'\n') =>
            {
                *index += 3;
            }
            _ => break,
        }
    }
}

fn skip_spaces_and_continuations(chars: &[char], index: &mut usize) {
    while *index < chars.len() {
        match chars[*index] {
            ' ' | '\t' => *index += 1,
            '\\' if chars.get(*index + 1) == Some(&'\n') => *index += 2,
            '\\' if chars.get(*index + 1) == Some(&'\r')
                && chars.get(*index + 2) == Some(&'\n') =>
            {
                *index += 3;
            }
            _ => break,
        }
    }
}

fn parse_word(chars: &[char], index: &mut usize) -> Option<ParsedWord> {
    let mut value = String::new();
    let mut raw = String::new();
    let mut single = false;
    let mut double = false;
    let mut started = false;
    let mut before_eq = true;
    let mut name_plain = true;
    let mut name_candidate: Option<String> = None;
    while *index < chars.len() {
        let ch = chars[*index];
        if single {
            started = true;
            if ch == '\'' {
                single = false;
                raw.push(ch);
                *index += 1;
            } else {
                raw.push(ch);
                value.push(ch);
                *index += 1;
            }
            continue;
        }
        if double {
            started = true;
            match ch {
                '"' => {
                    double = false;
                    raw.push(ch);
                    *index += 1;
                }
                '\\' => {
                    if let Some(next) = chars.get(*index + 1) {
                        if *next == '\n' {
                            *index += 2;
                            continue;
                        }
                        if *next == '\r' && chars.get(*index + 2) == Some(&'\n') {
                            *index += 3;
                            continue;
                        }
                        if matches!(*next, '"' | '\\' | '$' | '`') {
                            raw.push('\\');
                            raw.push(*next);
                            value.push(*next);
                            *index += 2;
                            continue;
                        }
                    }
                    raw.push('\\');
                    value.push('\\');
                    *index += 1;
                }
                '$' => {
                    if chars.get(*index + 1) == Some(&'(') {
                        return None;
                    }
                    raw.push('$');
                    value.push('$');
                    *index += 1;
                }
                '`' => return None,
                _ => {
                    raw.push(ch);
                    value.push(ch);
                    *index += 1;
                }
            }
            continue;
        }
        if matches!(ch, ' ' | '\t' | '\n' | ';' | '&' | '|' | '>' | '<') {
            break;
        }
        if ch == '\\' {
            started = true;
            if before_eq {
                name_plain = false;
            }
            match chars.get(*index + 1) {
                Some('\n') => {
                    *index += 2;
                }
                Some('\r') if chars.get(*index + 2) == Some(&'\n') => {
                    *index += 3;
                }
                Some(next) => {
                    raw.push('\\');
                    raw.push(*next);
                    value.push(*next);
                    *index += 2;
                }
                None => return None,
            }
            continue;
        }
        if ch == '\'' {
            started = true;
            single = true;
            if before_eq {
                name_plain = false;
            }
            raw.push(ch);
            *index += 1;
            continue;
        }
        if ch == '"' {
            started = true;
            double = true;
            if before_eq {
                name_plain = false;
            }
            raw.push(ch);
            *index += 1;
            continue;
        }
        if ch == '`' || ch == '(' || ch == ')' {
            return None;
        }
        if matches!(ch, '{' | '}') && value.is_empty() && raw.is_empty() {
            return None;
        }
        if ch == '$' {
            if chars.get(*index + 1) == Some(&'(') {
                return None;
            }
            started = true;
            raw.push(ch);
            value.push(ch);
            *index += 1;
            continue;
        }
        if ch == '=' && before_eq {
            before_eq = false;
            name_candidate = Some(value.clone());
            started = true;
            raw.push(ch);
            value.push(ch);
            *index += 1;
            continue;
        }
        started = true;
        raw.push(ch);
        value.push(ch);
        *index += 1;
    }
    if single || double || !started {
        return None;
    }
    let env_key = if name_plain {
        name_candidate.filter(|name| is_identifier(name))
    } else {
        None
    };
    Some(ParsedWord {
        value,
        raw,
        env_key,
    })
}

fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn parse_redirect(chars: &[char], index: &mut usize, fd: Option<String>) -> Option<RawRedirect> {
    let ch = *chars.get(*index)?;
    if ch == '&' {
        if fd.is_some() {
            return None;
        }
        *index += 1;
        let op = if chars.get(*index) == Some(&'>') {
            *index += 1;
            if chars.get(*index) == Some(&'>') {
                *index += 1;
                "&>>"
            } else {
                "&>"
            }
        } else {
            return None;
        };
        if matches!(chars.get(*index), Some('>') | Some('|') | Some('&')) {
            return None;
        }
        let target = parse_redirect_target(chars, index)?;
        return Some(RawRedirect::File { fd, op, target });
    }
    if ch == '<' {
        if fd.is_some() {
            return None;
        }
        *index += 1;
        if matches!(chars.get(*index), Some('<') | Some('>') | Some('&')) {
            return None;
        }
        let target = parse_redirect_target(chars, index)?;
        return Some(RawRedirect::File {
            fd,
            op: "<",
            target,
        });
    }
    if ch != '>' {
        return None;
    }
    *index += 1;
    if chars.get(*index) == Some(&'&') {
        *index += 1;
        let start = *index;
        while *index < chars.len() && chars[*index].is_ascii_digit() {
            *index += 1;
        }
        if *index == start {
            return None;
        }
        if let Some(next) = chars.get(*index)
            && !matches!(next, ' ' | '\t' | '\n' | ';' | '&' | '|' | '>' | '<')
        {
            return None;
        }
        let target = chars[start..*index].iter().collect::<String>();
        return Some(RawRedirect::Merge { fd, target });
    }
    let op = match chars.get(*index) {
        Some('>') => {
            *index += 1;
            ">>"
        }
        Some('|') => {
            *index += 1;
            ">|"
        }
        _ => ">",
    };
    if matches!(chars.get(*index), Some('&') | Some('<')) {
        return None;
    }
    let target = parse_redirect_target(chars, index)?;
    Some(RawRedirect::File { fd, op, target })
}

fn parse_redirect_target(chars: &[char], index: &mut usize) -> Option<ParsedWord> {
    let before = *index;
    skip_spaces_and_continuations(chars, index);
    if *index >= chars.len() {
        return None;
    }
    let word = parse_word(chars, index)?;
    if *index == before {
        return None;
    }
    Some(word)
}

fn build_segment(
    mut words: Vec<ParsedWord>,
    raw_redirects: Vec<RawRedirect>,
    connector: Connector,
) -> Option<Segment> {
    let command_word = words.iter().find(|word| word.env_key.is_none());
    if let Some(command) = command_word
        && command.raw == command.value
        && RESERVED_WORDS.contains(&command.value.as_str())
    {
        return None;
    }
    let env_count = words
        .iter()
        .take_while(|word| word.env_key.is_some())
        .count();
    if env_count > 1 {
        let unique = {
            let mut keys: Vec<&str> = words[..env_count]
                .iter()
                .map(|word| word.env_key.as_deref().unwrap_or_default())
                .collect();
            keys.sort_unstable();
            keys.windows(2).all(|pair| pair[0] != pair[1])
        };
        if unique {
            words[..env_count].sort_by(|a, b| a.env_key.cmp(&b.env_key));
        }
    }
    let words = words
        .into_iter()
        .map(|word| Word {
            value: word.value,
            raw: word.raw,
            env_key: word.env_key,
        })
        .collect::<Vec<_>>();
    let mut redirects = raw_redirects
        .into_iter()
        .map(RawRedirect::into_normalized)
        .collect::<Vec<_>>();
    let has_file_output = redirects.iter().any(NormalizedRedirect::is_file_output);
    if connector != Connector::Pipe && !has_file_output {
        redirects.retain(|redirect| !redirect.is_removable());
    }
    Some(Segment {
        words,
        redirects,
        connector,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(command: &str) -> CommandKey {
        command_key(
            command,
            Path::new("/nonexistent-workspace-root-for-normalize"),
        )
    }

    fn same(a: &str, b: &str) {
        assert_eq!(key(a), key(b), "{a:?} == {b:?}");
    }

    fn different(a: &str, b: &str) {
        assert_ne!(key(a), key(b), "{a:?} != {b:?}");
    }

    #[test]
    fn newline_is_a_separator_not_whitespace() {
        different("pytest\necho done", "pytest echo done");
        same("pytest\necho done", "pytest; echo done");
    }

    #[test]
    fn quoted_globs_and_dollar_keep_spelling() {
        different("grep *.py f", "grep '*.py' f");
        different("grep hello world f", "grep 'hello world' f");
        different("pytest -k foo or bar", "pytest -k 'foo or bar'");
    }

    #[test]
    fn plain_quotes_compare_by_value() {
        same("grep 'a b' f", "grep \"a b\" f");
        same("grep 'a b' f", "grep a\\ b f");
        same("cmd   a\tb", "cmd a b");
    }

    #[test]
    fn line_continuations_outside_and_inside_double_quotes_are_removed() {
        same("cmd foo\\\nbar", "cmd foobar");
        same("cmd \"foo\\\nbar\"", "cmd \"foobar\"");
        different("cmd 'foo\\\nbar'", "cmd 'foobar'");
        different("cmd 'foo\\\nbar'", "cmd foobar");
    }

    #[test]
    fn redirect_targets_and_order_matter() {
        different("cmd > a.log", "cmd > b.log");
        different("cmd 2>&1 > out.log", "cmd > out.log 2>&1");
        different(
            "cmd > out.log && grep err out.log",
            "cmd > out.log 2>&1 && grep err out.log",
        );
        different("cmd < in.txt", "cmd");
        different("cmd >> out.log", "cmd > out.log");
        different("cmd >| out.log", "cmd > out.log");
        different("cmd &> out.log", "cmd > out.log");
        different("cmd &>> out.log", "cmd >> out.log");
        different("cmd 2> out.log", "cmd > out.log");
    }

    #[test]
    fn merge_and_null_discard_follow_the_two_conditions() {
        same("cmd 2>&1", "cmd");
        same("cmd 1>/dev/null", "cmd");
        same("cmd 2>/dev/null", "cmd");
        same("cmd >>/dev/null", "cmd");
        different("cmd &>/dev/null", "cmd >/dev/null 2>&1");
        different("cmd | grep x", "cmd 2>&1 | grep x");
        different("cmd 2>/dev/null | grep x", "cmd | grep x");
        same(
            "cmd > out.log 2>&1 && grep err out.log",
            "cmd > out.log 2>&1 && grep err out.log",
        );
        different("cmd 2>&1 > out.log", "cmd > out.log 2>&1");
    }

    #[test]
    fn removable_redirects_are_limited_to_the_listed_forms() {
        different("cmd 1>&3", "cmd");
        different("cmd 3>&1", "cmd");
        different("cmd 2>&3", "cmd");
        different("cmd 3>/dev/null", "cmd");
        different("cmd 2>>/dev/null", "cmd");
        same("cmd 2>&1", "cmd");
        same("cmd 1>&2", "cmd");
        same("cmd >&2", "cmd");
        same("cmd >/dev/null", "cmd");
        same("cmd 1>/dev/null", "cmd");
        same("cmd 2>/dev/null", "cmd");
        same("cmd >>/dev/null", "cmd");
    }

    #[test]
    fn env_prefix_is_sorted_by_key_only_when_unique() {
        same("FOO=1 BAR=2 cmd", "BAR=2 FOO=1 cmd");
        different("FOO=1 BAR=2 cmd", "FOO=1 BAR=3 cmd");
        different("FOO=1 FOO=2 cmd", "FOO=2 FOO=1 cmd");
        different("FOO=1 cmd", "'FOO=1' cmd");
    }

    #[test]
    fn connectors_are_distinct() {
        different("a && b", "a || b");
        different("a && b", "a; b");
        different("a | b", "a; b");
        different("a & b", "a; b");
        different("git log | grep foo", "git log | grep bar");
    }

    #[test]
    fn unparseable_commands_match_only_identical_text() {
        let raw = "echo $(date)";
        same(raw, "  echo $(date)  ");
        different(raw, "echo date");
        different("echo $(date)", "echo $(pwd)");
        different("cat <<EOF\nhi\nEOF", "cat");
        different("(echo a)", "echo a");
        different("{ echo a; }", "echo a");
        different("case x in x) echo a;; esac", "echo a");
        same("echo 'unterminated", "echo 'unterminated");
        different("echo 'unterminated", "echo \"unterminated");
    }

    #[test]
    fn workspace_root_cd_prefix_is_removed_but_subdirectory_cd_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let with_root = format!("cd {} && pytest -q", root.display());
        assert_eq!(
            command_key(&with_root, &root),
            command_key("pytest -q", &root)
        );
        assert_ne!(
            command_key("cd sub && pytest -q", &root),
            command_key("pytest -q", &root)
        );
    }

    #[test]
    fn debug_shows_counts_only() {
        let debug = format!("{:?}", key("pytest secret-token-value"));
        assert!(debug.contains("segments"), "{debug}");
        assert!(!debug.contains("pytest"), "{debug}");
        assert!(!debug.contains("secret"), "{debug}");
        let debug = format!("{:?}", key("echo $(secret-token)"));
        assert!(debug.contains("raw_chars"), "{debug}");
        assert!(!debug.contains("secret"), "{debug}");
    }
}
