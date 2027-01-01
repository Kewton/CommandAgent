//! Read-path judgement for the second-stage Bash inspection (Issue #582).
//!
//! The write guard (`bash_write_guard`) already refuses every write that leaves
//! the workspace, but the read side only inspected static path words: a command
//! whose text carried `$`, a backtick, or a glob made the old word splitter bail
//! out entirely, so an unrelated static relative path (`sub/link/secret`) next to
//! it was never confined, and a relative/absolute glob read was never expanded.
//!
//! This leaf module consumes [`super::path_tokens::read_segments`] and classifies
//! each word the shell would see:
//!
//! * a static word becomes a candidate the existing write-target proof confines;
//! * a supported glob or brace is passed through so that proof expands it;
//! * a word whose value cannot be determined (a command substitution, an
//!   arithmetic expansion, a parameter operator, a special parameter, or a
//!   backtick) is refused, except for the two explicit display exceptions — a
//!   leading simple variable assignment and a simple `echo` segment showing a
//!   plain `$NAME` / `${NAME}`.
//!
//! The judgement is deliberately conservative: it never reads a variable value
//! or runs a substitution to resolve a word, and it is never used to prove a
//! later variable reference safe.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use super::argument_roles;
use super::path_tokens::{self, CrMode, Opener, Segment, Word};

/// The word of a refusal that is about the shell text as a whole.
pub(crate) const UNREADABLE_WORD: &str = "<shell text>";

/// The reason recorded for a read word whose expanded value cannot be proven to
/// remain in the workspace.
pub(super) const UNVERIFIABLE_REASON: &str =
    "is a read argument whose expanded value cannot be proven to remain in the workspace";

/// A read-path candidate together with how it must be confined.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ReadCandidate {
    /// A literal path spelling. It is confined by its literal form only, so a
    /// quoted bracket or brace is never treated as a glob (Issue #582 design 3).
    Literal(String),
    /// A word the shell may expand: the existing write-target proof expands
    /// every glob/brace result and confines it.
    Expand(String),
}

impl ReadCandidate {
    pub(super) fn path(&self) -> &str {
        match self {
            Self::Literal(path) | Self::Expand(path) => path,
        }
    }

    pub(super) fn expands(&self) -> bool {
        matches!(self, Self::Expand(_))
    }
}

/// The read-path candidates and the first unverifiable word for one command.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct ReadVerdict {
    /// A word whose value cannot be determined statically. The caller refuses.
    pub unverifiable: Option<String>,
    /// Path spellings to confine with the write-target proof and the
    /// working-directory candidate union.
    pub candidates: Vec<ReadCandidate>,
    /// `/`-less static words the caller re-checks against the working-directory
    /// candidates when no directory separator names them (Issue #613 design 2).
    pub relative_words: Vec<String>,
    /// Files a `sed`/`awk` program writes (Issue #930). The caller confines
    /// them as write targets.
    pub program_writes: Vec<String>,
    /// Whether the rejection came from the case C expansion-plus-slash rule
    /// (Issue #1374).
    pub(super) case_c: bool,
    /// A refused search-path entry or form (Issue #1425).
    pub(super) search_path_refusal: Option<String>,
    /// Search-path entries to confine (Issue #1425).
    pub(super) search_path_entries: Vec<String>,
    /// In the reading of a shell text (Issue #1630): the words that hold a
    /// variable or a substitution, which only their fixed part can judge.
    pub(super) dynamic_words: Vec<String>,
    /// In the reading of a shell text: the static words that stand where a
    /// program takes an operand.
    pub(super) operand_words: Vec<String>,
    /// A reading of Issue #1675 takes back a refusal of this command.
    taken_back: bool,
}

/// Reads the read-path judgement for a command the write guard allowed.
pub(super) fn inspect(command: &str) -> ReadVerdict {
    // Read the elided text exactly as the write guard does; a command it allowed
    // has readable text, so the raw fallback is only a belt-and-braces guard.
    let elided = super::super::shell_lexical::strip_comments_and_heredocs(command);
    let text = elided.as_deref().unwrap_or(command);
    // Issue #1675: in one `python3` heredoc, brackets are Python's.
    let python_body = super::super::shell_lexical::is_one_python_heredoc(command);
    let mut verdict = inspect_text(text, CrMode::Separator, false, python_body);
    // Issue #613: Bash keeps a carriage return inside the word. Read the text
    // that way too and union the verdicts, so an outward path whose spelling
    // holds a `\r` is refused when either reading sees it. The two readings
    // coincide when the text has no `\r`.
    if text.contains('\r') {
        let other = inspect_text(text, CrMode::WordChar, false, python_body);
        merge(&mut verdict, other);
    }
    if verdict.unverifiable.is_none() {
        let case_c =
            super::expansion_abs_path::input_command_judgement(elided.as_deref(), python_body);
        if case_c.refused {
            verdict.unverifiable = Some(UNREADABLE_WORD.to_string());
            verdict.case_c = true;
        }
        verdict.taken_back |= case_c.taken_back;
    }
    // Issue #1675: what the command spells is judged before its refusal is
    // given up.
    if verdict.taken_back {
        judge_spelled_paths(&mut verdict, text, CrMode::Separator);
        if text.contains('\r') {
            judge_spelled_paths(&mut verdict, text, CrMode::WordChar);
        }
    }
    verdict
}

/// Judges every path spelled in a command whose refusal a reading of Issue
/// #1675 takes back. A protected place keeps the refusal; the caller confines
/// the rest as it confines a word.
///
/// Two readings are judged: each word as the shell reads it, and the text as it
/// is written, where a quote still ends a string of a program (`r'/x'`).
fn judge_spelled_paths(verdict: &mut ReadVerdict, text: &str, cr_mode: CrMode) {
    let Some(segments) = path_tokens::read_segments(text, cr_mode) else {
        return;
    };
    let snapshot = crate::tools::workspace_scope::snapshot();
    let snapshot = snapshot.as_deref();
    // The same spelling stands in many places of a long program.
    let mut checked = HashSet::new();
    for word in segments.iter().flat_map(|segment| &segment.words) {
        // An unquoted brace spells more paths than it shows, and one with a
        // `.`, `/` or `~` can spell a protected one.
        let brace = word.glob
            && !word.dynamic
            && word.text.contains('{')
            && (word.text.contains(',') || word.text.contains(".."))
            && word.text.contains(['.', '/', '~']);
        if brace || names_protected_place(&word.text, word.glob, snapshot) {
            verdict
                .unverifiable
                .get_or_insert_with(|| word.text.clone());
        }
        // A word with a variable has its own rule.
        if !word.dynamic {
            judge_option_value(verdict, &word.text, word.glob);
        }
        judge_parts(verdict, &word.text, word.glob, snapshot, &mut checked);
    }
    judge_parts(verdict, text, false, snapshot, &mut checked);
    // An escape in a string of a program spells a character that is not
    // written. A character named by `\N{..}` cannot be read here.
    if text.contains("\\N{") {
        verdict
            .unverifiable
            .get_or_insert_with(|| UNREADABLE_WORD.to_string());
    }
    if text.contains('\\') {
        judge_parts(verdict, &unescaped(text), false, snapshot, &mut checked);
    }
    let mut seen = HashSet::new();
    verdict
        .candidates
        .retain(|candidate| seen.insert((candidate.expands(), candidate.path().to_string())));
    let mut seen = HashSet::new();
    verdict
        .relative_words
        .retain(|word| seen.insert(word.clone()));
}

/// The text with its numbered escapes (`\x2f`, `\057`, `\u002f`) and its
/// continued lines read as a program reads them.
fn unescaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        let (skip, digits, radix) = match rest.chars().next() {
            Some('x') => (1, 2, 16),
            Some('u') => (1, 4, 16),
            Some('U') => (1, 8, 16),
            Some('0'..='7') => (0, 3, 8),
            Some('\n') => {
                rest = &rest[1..];
                continue;
            }
            _ => {
                out.push('\\');
                continue;
            }
        };
        let length: usize = rest[skip..]
            .chars()
            .take(digits)
            .take_while(|ch| ch.is_digit(radix))
            .count();
        let decoded = u32::from_str_radix(&rest[skip..skip + length], radix)
            .ok()
            .and_then(char::from_u32);
        match decoded {
            Some(ch) => {
                out.push(ch);
                rest = &rest[skip + length..];
            }
            None => out.push('\\'),
        }
    }
    out.push_str(rest);
    out
}

/// Judges the parts of a text that holds more than one path: strings of a
/// program, names beside brackets and commas, and what is joined to an option.
fn judge_parts(
    verdict: &mut ReadVerdict,
    text: &str,
    glob: bool,
    snapshot: Option<&crate::tools::workspace_scope::RecordSnapshot>,
    checked: &mut HashSet<(bool, String)>,
) {
    let mut refuse_protected = |verdict: &mut ReadVerdict, spelled: &str| {
        if checked.insert((glob, spelled.to_string()))
            && names_protected_place(spelled, glob, snapshot)
        {
            verdict
                .unverifiable
                .get_or_insert_with(|| spelled.to_string());
        }
    };
    // A file name pattern keeps its brackets and braces.
    for whole in text.split(is_word_end) {
        let inner = whole
            .split_once('[')
            .and_then(|(_, rest)| rest.rsplit_once(']'))
            .map(|(inner, _)| inner);
        let listed = inner.into_iter().flat_map(|inner| inner.split(','));
        for spelled in std::iter::once(whole).chain(inner).chain(listed) {
            refuse_protected(verdict, spelled);
            if let Some(option) = spelled.strip_prefix('-') {
                if let Some(value) = option.get(1..) {
                    refuse_protected(verdict, value);
                }
                if let Some(at) = option.find(['/', '.', '~']) {
                    refuse_protected(verdict, &option[at..]);
                }
            }
        }
    }
    for part in text.split(is_text_separator) {
        refuse_protected(verdict, part);
        // Behind one dash: the value of a one-letter option, or a path glued to
        // a longer one.
        if let Some(option) = part.strip_prefix('-') {
            // A path glued to a longer option (`-isystem/x/y`).
            if let Some(at) = option.find('/')
                && at > 0
                && option[..at].bytes().all(|byte| byte.is_ascii_lowercase())
                && option[at + 1..].contains('/')
                && !option.contains(['$', '`'])
            {
                judge_word(verdict, &option[at..]);
            }
            judge_option_value(verdict, part, glob);
        }
        for name in part.split([':', '=', '+', '@', '\\']) {
            refuse_protected(verdict, name);
            if name.contains(['$', '`']) {
                continue;
            }
            if is_parent_or_home_literal(name) || (name.contains('/') && !name.starts_with('/')) {
                judge_word(verdict, name);
            } else if !name.contains('/') {
                let name = Word {
                    text: name.to_string(),
                    ..Word::default()
                };
                collect_relative_targets(&mut verdict.relative_words, &name, true);
            }
        }
    }
    judge_opened_paths(verdict, text);
}

/// Judges the absolute paths that a quote, a bracket, a comma and the like
/// open. A `/` behind a closing bracket continues an expression and opens none.
fn judge_opened_paths(verdict: &mut ReadVerdict, text: &str) {
    for (at, _) in text.match_indices('/') {
        let opened = text[..at]
            .chars()
            .next_back()
            .is_some_and(|ch| "\"'[{,;|&@".contains(ch));
        if !opened {
            continue;
        }
        let path = text[at..]
            .split(|ch| is_word_end(ch) || "[]{},".contains(ch))
            .next()
            .unwrap_or_default();
        if !path.contains('$') {
            judge_word(verdict, path);
        }
    }
}

/// A one-letter option (`-L`, `-I`): what follows is judged as the word alone
/// is judged.
fn judge_option_value(verdict: &mut ReadVerdict, word: &str, glob: bool) {
    let Some(value) = joined_value(word) else {
        return;
    };
    if glob && path_tokens::contains_glob_or_brace(value) {
        verdict
            .candidates
            .push(ReadCandidate::Expand(value.to_string()));
        extend_glob_embedded(&mut verdict.candidates, value);
    } else {
        judge_word(verdict, value);
    }
}

/// Judges `text` as a word of its own.
fn judge_word(verdict: &mut ReadVerdict, text: &str) {
    let word = Word {
        text: text.to_string(),
        ..Word::default()
    };
    push_static(&mut verdict.candidates, &word, true, true);
    collect_relative_targets(&mut verdict.relative_words, &word, true);
}

/// Whether a spelling names CommandAgent's own folder, a `/proc` or `/dev`
/// entry that is never read, or, in the container scope, any protected place.
fn names_protected_place(
    spelled: &str,
    glob: bool,
    snapshot: Option<&crate::tools::workspace_scope::RecordSnapshot>,
) -> bool {
    use crate::tools::workspace_scope::{paths, patterns};

    if spelled.is_empty() {
        return false;
    }
    // A quoted text of dots and stars alone is a regular expression, not a
    // file name pattern.
    let pattern =
        patterns::contains_pattern(spelled) && (glob || spelled.chars().any(char::is_alphanumeric));
    let engine = spelled.split('/').any(|part| {
        [".commandagent", ".anvil"]
            .iter()
            .any(|name| part == *name || (pattern && patterns::component_matches(part, name)))
    });
    if engine {
        return true;
    }
    let path = match (spelled.strip_prefix('~'), snapshot) {
        (Some(rest), Some(snapshot)) if rest.is_empty() || rest.starts_with('/') => {
            snapshot.home.join(rest.trim_start_matches('/'))
        }
        _ if spelled.starts_with('/') => PathBuf::from(spelled),
        (_, Some(snapshot)) => snapshot.workspace_root.join(spelled),
        (_, None) => return false,
    };
    let path = paths::normalize_absolute(&path);
    if pattern {
        let parts = patterns::pattern_components(&path.to_string_lossy());
        return paths::protected_places().iter().any(|place| {
            let names = patterns::path_components(place);
            parts.len() >= names.len()
                && parts
                    .iter()
                    .zip(&names)
                    .all(|(part, name)| patterns::component_matches(part, name))
        });
    }
    let resolved = paths::resolve_nearest_existing(&path);
    paths::check_path_pair(&path, &resolved, true).is_some()
}

/// What follows a one-letter option in the same word.
fn joined_value(word: &str) -> Option<&str> {
    let value = word
        .strip_prefix('-')?
        .strip_prefix(|ch: char| ch.is_ascii_uppercase())?;
    (!value.is_empty()).then_some(value)
}

/// What ends a shell word or a string inside one.
fn is_word_end(ch: char) -> bool {
    ch.is_whitespace() || "\"'`()<>;|&".contains(ch)
}

/// What parts the words of a text that one shell word holds.
fn is_text_separator(ch: char) -> bool {
    ch.is_whitespace() || "\"'`()[]{}<>,;=|&".contains(ch)
}

/// The path words of a text that a tool hands to a shell (Issue #1630). Unlike
/// [`inspect`], a word with a variable is not refused here; it is returned for
/// the caller to judge by its fixed part. `unverifiable` is set only for a text
/// that cannot be read. A `$( )` that the word reader does not end where it
/// ends is read as `$()`: the words inside it are not judged here.
pub(super) fn inspect_shell_text(command: &str) -> ReadVerdict {
    let elided = super::super::shell_lexical::strip_comments_and_heredocs(command);
    let text = super::super::bash_write_guard::empty_substitutions(
        elided.as_deref().unwrap_or(command),
        super::ends_for_the_word_reader,
    );
    let text = text.as_str();
    let mut verdict = inspect_text(text, CrMode::Separator, true, false);
    if text.contains('\r') {
        merge(
            &mut verdict,
            inspect_text(text, CrMode::WordChar, true, false),
        );
    }
    verdict
}

/// The most brace openers in one word that the shell may expand.
const MAX_WORD_BRACES: usize = 256;

/// A word is expanded one brace group inside another, by a function that calls
/// itself, so the groups of one word are bounded before that (Issue #1674).
fn words_are_within_bounds(segments: &[path_tokens::Segment]) -> bool {
    segments
        .iter()
        .flat_map(|segment| &segment.words)
        .all(|word| !word.glob || word.text.matches('{').count() <= MAX_WORD_BRACES)
}

/// The read-path judgement of one carriage-return reading of the elided text.
fn inspect_text(text: &str, cr_mode: CrMode, shell_text: bool, python_body: bool) -> ReadVerdict {
    // A word over the bound is not read on: it is refused as unreadable text is.
    let Some(segments) =
        path_tokens::read_segments(text, cr_mode).filter(|read| words_are_within_bounds(read))
    else {
        return ReadVerdict {
            unverifiable: Some(UNREADABLE_WORD.to_string()),
            candidates: Vec::new(),
            relative_words: Vec::new(),
            program_writes: Vec::new(),
            case_c: false,
            search_path_refusal: None,
            search_path_entries: Vec::new(),
            dynamic_words: Vec::new(),
            operand_words: Vec::new(),
            taken_back: false,
        };
    };
    let search = super::search_path::inspect(&segments, text);
    let glob_shell_option = uses_glob_shell_option(text);
    // Issue #930: a word whose argument role is proven data (a read-only
    // program, a pattern, display text) is not a path. Every other word,
    // including file operands and redirect targets, keeps the proof below.
    let roles = argument_roles::judge(&segments);
    let mut verdict = ReadVerdict {
        program_writes: roles.extra_writes.clone(),
        search_path_refusal: search.refusal,
        search_path_entries: search.entries,
        ..ReadVerdict::default()
    };
    for path in &roles.extra_reads {
        let word = Word {
            text: path.clone(),
            ..Word::default()
        };
        push_static(&mut verdict.candidates, &word, true, true);
        collect_relative_targets(&mut verdict.relative_words, &word, true);
    }
    for (segment_index, segment) in segments.iter().enumerate() {
        let segment = &segment.words;
        let leading = segment
            .iter()
            .take_while(|word| is_assignment(&word.text))
            .count();
        let echo = segment
            .get(leading)
            .is_some_and(|word| word.text == "echo" && !word.dynamic && !word.glob);
        // Issue #1675: the display exception alone also holds behind words
        // that only introduce a command; nothing else follows that `echo`.
        let introduced_echo = introduced_echo_at(&segments, segment_index);
        if shell_text {
            collect_operands(&mut verdict.operand_words, segment, |index| {
                roles.is_data(segment_index, index)
            });
        }
        for (index, word) in segment.iter().enumerate() {
            if roles.is_data(segment_index, index) {
                continue;
            }
            if word.dynamic && shell_text {
                verdict.dynamic_words.push(word.text.clone());
                continue;
            }
            if word.dynamic {
                let mut allowed = word.simple_variable && (index < leading || echo);
                if !allowed && word.simple_variable && introduced_echo.is_some_and(|at| index > at)
                {
                    allowed = true;
                    verdict.taken_back = true;
                }
                if !allowed && verdict.unverifiable.is_none() {
                    verdict.unverifiable = Some(word.text.clone());
                }
                extend_embedded(&mut verdict.candidates, &word.text);
                continue;
            }
            if python_body && is_python_bracket_word(word) {
                // Read by its spelling, and what stands between the brackets
                // and commas is judged too, so neither hides a path.
                push_static(
                    &mut verdict.candidates,
                    word,
                    index >= leading,
                    index >= leading,
                );
                collect_relative_targets(&mut verdict.relative_words, word, index >= leading);
                push_bracket_pieces(&mut verdict, &word.text);
                verdict.taken_back = true;
                continue;
            }
            if word.glob && shell_text {
                // Both the spelled path and what it can match are proven.
                push_static(&mut verdict.candidates, word, index >= leading, false);
                collect_relative_targets(&mut verdict.relative_words, word, index >= leading);
                verdict
                    .candidates
                    .push(ReadCandidate::Expand(word.text.clone()));
                continue;
            }
            if word.glob {
                // A quoted or escaped glob/brace metacharacter in the same word
                // as an executed one cannot be told apart once `text` drops the
                // quoting, so the expansion proof would confine a different set
                // than the shell. Refuse rather than expand (Issue #582 review
                // blocker, design 1).
                if word.quoted_glob && verdict.unverifiable.is_none() {
                    verdict.unverifiable = Some(word.text.clone());
                }
                // A shell glob option this guard does not model (`shopt -s
                // dotglob`, `GLOBIGNORE`, `set -f`) changes which names the same
                // spelling matches, so the word cannot be proven by assuming the
                // default expansion.
                if glob_shell_option && verdict.unverifiable.is_none() {
                    verdict.unverifiable = Some(word.text.clone());
                }
                if !word.quoted_glob
                    && !glob_shell_option
                    && !path_tokens::contains_glob_or_brace(&word.text)
                {
                    push_static(
                        &mut verdict.candidates,
                        word,
                        index >= leading,
                        index >= leading && !echo,
                    );
                    collect_relative_targets(&mut verdict.relative_words, word, index >= leading);
                    continue;
                }
                verdict
                    .candidates
                    .push(ReadCandidate::Expand(word.text.clone()));
                if word.text.chars().any(|ch| matches!(ch, '*' | '?' | '[')) {
                    extend_glob_embedded(&mut verdict.candidates, &word.text);
                }
                continue;
            }
            push_static(
                &mut verdict.candidates,
                word,
                index >= leading,
                index >= leading && !echo,
            );
            collect_relative_targets(&mut verdict.relative_words, word, index >= leading);
        }
    }
    verdict
}

/// A word of a Python program whose brackets the shell reading would refuse
/// whatever the file system holds: a `,`, a `\`, or a POSIX class opener beside
/// a `[` cannot be proven as a file name pattern. No word with a `/` or with
/// another pattern character counts, so every other bracket word is read as
/// before and nothing accepted before is judged again.
fn is_python_bracket_word(word: &Word) -> bool {
    let text = word.text.as_str();
    word.glob
        && !word.dynamic
        && text.contains('[')
        && !text.contains(['/', '*', '?', '{', '}'])
        && (text.contains([',', '\\'])
            || ["[:", "[=", "[."].iter().any(|class| text.contains(class)))
}

/// The parts of a bracket word, each judged as a word of its own: a parent or
/// home spelling, and a name that may be a link leading out.
fn push_bracket_pieces(verdict: &mut ReadVerdict, text: &str) {
    for piece in text.split(['[', ']', ',', ':', '=', '+', '\\']) {
        let piece = Word {
            text: piece.to_string(),
            ..Word::default()
        };
        if is_parent_or_home_literal(&piece.text) {
            push_static(&mut verdict.candidates, &piece, true, true);
        } else {
            collect_relative_targets(&mut verdict.relative_words, &piece, true);
        }
    }
}

/// Words after which the next word is still a command. `function` and `coproc`
/// are not among them: the word behind them can be a name.
const COMMAND_ONLY_INTRODUCERS: [&str; 9] = [
    "do", "then", "else", "elif", "if", "while", "until", "!", "{",
];

/// Where `echo` stands when only introducing words, then assignments, are in
/// front of it in a segment that starts a command.
fn introduced_echo_at(segments: &[Segment], index: usize) -> Option<usize> {
    let segment = &segments[index];
    match segment.opener {
        Opener::Start | Opener::List | Opener::Background => {}
        // `>|` redirects: the words behind it are no command.
        Opener::Pipe => {
            let clobber = index.checked_sub(1).is_some_and(|previous| {
                let previous = &segments[previous];
                previous.words.is_empty() && previous.opener == Opener::Output
            });
            if clobber {
                return None;
            }
        }
        Opener::Input | Opener::Output | Opener::Duplicate | Opener::Group => return None,
    }
    let words = &segment.words;
    let introducers = words
        .iter()
        .take_while(|word| {
            // A quoted spelling is a program name. `{` is marked as a brace.
            !word.quoted && !word.dynamic && COMMAND_ONLY_INTRODUCERS.contains(&word.text.as_str())
        })
        .count();
    if introducers == 0 {
        return None;
    }
    let at = introducers
        + words[introducers..]
            .iter()
            .take_while(|word| is_assignment(&word.text))
            .count();
    words
        .get(at)
        .is_some_and(|word| word.text == "echo" && !word.dynamic && !word.glob)
        .then_some(at)
}

/// Unions another carriage-return reading into `into`. An unverifiable word in
/// either reading is kept, and the candidates and `/`-less words are combined,
/// so the union never admits more than one reading alone.
fn merge(into: &mut ReadVerdict, other: ReadVerdict) {
    if into.unverifiable.is_none() {
        into.unverifiable = other.unverifiable;
    }
    into.program_writes.extend(other.program_writes);
    into.candidates.extend(other.candidates);
    into.relative_words.extend(other.relative_words);
    if into.search_path_refusal.is_none() {
        into.search_path_refusal = other.search_path_refusal;
    }
    into.search_path_entries.extend(other.search_path_entries);
    into.dynamic_words.extend(other.dynamic_words);
    into.operand_words.extend(other.operand_words);
    into.taken_back |= other.taken_back;
}

/// Records the static operands of one segment: the words after its program that
/// are neither options nor data.
fn collect_operands(operands: &mut Vec<String>, words: &[Word], is_data: impl Fn(usize) -> bool) {
    let mut rest = words.iter().enumerate().skip_while(|(_, word)| {
        is_assignment(&word.text)
            || matches!(
                word.text.as_str(),
                "do" | "then" | "else" | "elif" | "if" | "while" | "until" | "!" | "{"
            )
    });
    let Some((_, program)) = rest.next() else {
        return;
    };
    if matches!(
        program.text.as_str(),
        "cd" | "pushd" | "popd" | "for" | "select" | "case" | "echo" | "printf"
    ) {
        return;
    }
    operands.extend(
        rest.filter(|(index, word)| {
            !word.dynamic && !word.text.starts_with('-') && !is_data(*index)
        })
        .map(|(_, word)| word.text.clone()),
    );
}

/// Records the `/`-less static words the caller re-checks against the
/// working-directory candidates (Issue #613 design 2). A leading assignment
/// (`NAME=value`) is a variable, not a path; `.`, `..`, an empty word, and a
/// `~`-prefixed word are excluded. The command name and options are not
/// excluded, matching the existing `cd`-relative word check; a word that is not
/// an actual outward symlink costs only one `lstat` and stays allowed.
fn collect_relative_targets(targets: &mut Vec<String>, word: &Word, is_value_word: bool) {
    if !is_value_word {
        return;
    }
    if is_relative_target(&word.text) {
        targets.push(word.text.clone());
    }
    // The right-hand side of a non-assignment `NAME=value` word names a read
    // path (`dd if=lf`, `grep --file=lf`, `make IN=lf`) even without a `/`.
    if let Some(value) = relative_equals_right_hand_side(&word.text) {
        targets.push(value.to_string());
    }
}

/// Whether a static word can name a `/`-less relative path the caller re-checks.
fn is_relative_target(word: &str) -> bool {
    !word.is_empty() && word != "." && word != ".." && !word.starts_with('~') && !word.contains('/')
}

/// The right-hand side of a `NAME=value` word when it is a non-empty, `/`-less
/// spelling. An empty or `/`-containing right side is left to the existing
/// handling.
fn relative_equals_right_hand_side(word: &str) -> Option<&str> {
    let (_, value) = word.split_once('=')?;
    (!value.is_empty() && !value.contains('/')).then_some(value)
}

/// The first `/`-less static read word that escapes the workspace when joined
/// onto a working-directory candidate (Issue #613 design 2). The literal read
/// proof runs only when the joined path is an existing symlink (or cannot be
/// `lstat`ed for a reason other than a missing name or a non-directory parent),
/// so a word that is not a symlink — an option, a display string, or an
/// `awk -F= '{print $1}'`-style quoted fragment — keeps its existing handling.
///
/// A working directory that cannot be determined is left to the existing
/// relative-candidate logic in `bash.rs`: that path already refuses the words a
/// `cd` could redirect, while this check deliberately walks only the workspace
/// root and the destinations that *can* be determined. Rejecting every
/// `/`-less word of an undecidable walk here would refuse a bare `cd` chain that
/// names no path (Issue #568 `working_directory_caps_candidate_growth`).
pub(super) fn relative_word_rejection(
    words: &[String],
    root: &Path,
    bases: &[String],
) -> Option<String> {
    for word in words {
        for base in bases {
            let joined = join_base(base, word);
            if !joined_is_symlink(root, &joined) {
                continue;
            }
            if super::super::path_guard::ensure_bash_read_target(root, &joined).is_err() {
                return Some(word.clone());
            }
        }
    }
    None
}

/// Whether the joined path is an existing symlink, or failed to `lstat` for a
/// reason other than a missing name or a non-directory ancestor.
fn joined_is_symlink(root: &Path, joined: &str) -> bool {
    let candidate = if Path::new(joined).is_absolute() {
        PathBuf::from(joined)
    } else {
        root.join(joined)
    };
    match std::fs::symlink_metadata(&candidate) {
        Ok(metadata) => metadata.file_type().is_symlink(),
        Err(error) => {
            error.kind() != std::io::ErrorKind::NotFound
                && error.raw_os_error() != Some(libc::ENOTDIR)
        }
    }
}

fn join_base(base: &str, path: &str) -> String {
    if base.is_empty() {
        path.to_string()
    } else {
        format!("{base}/{path}")
    }
}

fn push_static(
    candidates: &mut Vec<ReadCandidate>,
    word: &Word,
    equals_rhs_is_candidate: bool,
    parent_home_is_candidate: bool,
) {
    let mut produced = Vec::new();
    if word.text.starts_with('/') {
        // A quoted operator or bracket is part of the actual filename. Inspect
        // the complete absolute word before any embedded fallback.
        produced.push(ReadCandidate::Literal(word.text.clone()));
    } else if path_tokens::is_literal_path(&word.text) {
        // A literal spelling (which may contain a quoted bracket) is confined by
        // its literal form, never expanded as a glob (Issue #582 design 3).
        produced.push(ReadCandidate::Literal(word.text.clone()));
    } else {
        // A quoted or escaped single word that carries whitespace still names a
        // literal path; the embedded absolute-path scan below is kept beside it so
        // neither replaces the other (Issue #603 design 1).
        if path_tokens::is_literal_path_allowing_whitespace(&word.text) {
            produced.push(ReadCandidate::Literal(word.text.clone()));
        }
        // The right-hand side of a non-assignment `NAME=value` word names a read
        // path (`dd if=...`, `grep --file=...`, `make IN=...`). A leading
        // assignment is excluded by the caller; an absolute right side is left to
        // the embedded scan (Issue #603 design 3).
        if equals_rhs_is_candidate && let Some(value) = equals_right_hand_side(&word.text) {
            produced.push(ReadCandidate::Literal(value.to_string()));
        }
        // Issue #628: a bare `..` or a `~`-prefixed `/`-less word names the
        // parent or home directory, which the existing literal read proof
        // rejects. It carries no `/`, so it was never a literal-path candidate
        // before. The right-hand side of a non-assignment `NAME=value`
        // (`make PREFIX=~`, `cat --file=..`) is the same. A leading assignment
        // and an `echo` display segment are excluded by the caller.
        if parent_home_is_candidate && is_parent_or_home_literal(&word.text) {
            produced.push(ReadCandidate::Literal(word.text.clone()));
        }
        if parent_home_is_candidate && let Some(value) = parent_home_right_hand_side(&word.text) {
            produced.push(ReadCandidate::Literal(value.to_string()));
        }
        produced.extend(
            super::absolute_path_candidates(&word.text)
                .map(|path| ReadCandidate::Expand(path.to_owned())),
        );
    }
    produced.dedup();
    let mut split_candidates = Vec::new();
    for candidate in &produced {
        push_split_system_prefix_suffixes(candidate, &mut split_candidates);
    }
    produced.extend(split_candidates);
    candidates.extend(produced);
}

/// Separators after which a system-prefix candidate may carry another absolute
/// path. This matches the candidate end delimiters without square brackets,
/// plus the shell separators below; other characters stay inside the candidate.
fn is_system_prefix_candidate_separator(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            ':' | ';'
                | '&'
                | '|'
                | ','
                | '='
                | '{'
                | '}'
                | '$'
                | '\\'
                | '"'
                | '\''
                | '`'
                | '<'
                | '>'
                | '('
                | ')'
        )
}

/// Adds each `/`-starting part after a separator of a system-prefix candidate
/// as its own candidate, so the existing workspace/system-prefix judgement
/// checks the tail independently. The original candidate is left unchanged.
fn push_split_system_prefix_suffixes(candidate: &ReadCandidate, extras: &mut Vec<ReadCandidate>) {
    let path = candidate.path();
    if !super::is_system_prefix_allowed(Path::new(path)) {
        return;
    }
    let mut parts = path.split(is_system_prefix_candidate_separator);
    let _ = parts.next();
    for part in parts {
        if !part.starts_with('/') {
            continue;
        }
        extras.push(match candidate {
            ReadCandidate::Literal(_) => ReadCandidate::Literal(part.to_string()),
            ReadCandidate::Expand(_) => ReadCandidate::Expand(part.to_string()),
        });
    }
}

/// Extends candidates from a real glob word with absolute-path spellings
/// embedded in its text and their separator-split suffixes.
fn extend_glob_embedded(candidates: &mut Vec<ReadCandidate>, text: &str) {
    let mut produced: Vec<ReadCandidate> = embedded_absolute_path_candidates(text)
        .into_iter()
        .map(|path| ReadCandidate::Expand(path.to_owned()))
        .collect();
    produced.dedup();
    let mut split_candidates = Vec::new();
    for candidate in &produced {
        push_split_system_prefix_suffixes(candidate, &mut split_candidates);
    }
    produced.extend(split_candidates);
    candidates.extend(produced);
}

fn embedded_absolute_path_candidates(text: &str) -> Vec<&str> {
    let mut candidates = Vec::new();
    let mut index = 0usize;
    while let Some(offset) = text[index..].find('/') {
        let start = index + offset;
        if !is_embedded_absolute_path_start(text, start) {
            index = start.saturating_add(1);
            continue;
        }
        let end = super::normal_candidate_end(text, start);
        if !embedded_candidate_is_url(text, start, end) {
            candidates.push(&text[start..end]);
        }
        let Some(terminator) = text[end..].chars().next() else {
            break;
        };
        index = end + terminator.len_utf8();
        if index >= text.len() {
            break;
        }
    }
    candidates
}

fn is_embedded_absolute_path_start(text: &str, start: usize) -> bool {
    if start == 0 {
        return true;
    }
    let Some(previous) = text
        .get(..start)
        .and_then(|prefix| prefix.chars().next_back())
    else {
        return true;
    };
    previous.is_whitespace()
        || matches!(
            previous,
            '"' | '\'' | '`' | '<' | '>' | '(' | ')' | '=' | ':'
        )
}

fn embedded_candidate_is_url(text: &str, start: usize, end: usize) -> bool {
    if super::is_allowlisted_url_candidate(text, start, end) {
        return true;
    }
    let Some(slice) = text.get(start..end) else {
        return true;
    };
    if !slice.starts_with("//") {
        return false;
    }
    let Some(scheme_start) = allowlisted_url_scheme_start_before(text, start) else {
        return false;
    };
    let Some(value) = text.get(scheme_start..end) else {
        return true;
    };
    super::expansion_abs_path::is_single_url_value(value)
}

fn allowlisted_url_scheme_start_before(text: &str, start: usize) -> Option<usize> {
    let prefix = text.get(..start)?;
    let bytes = prefix.as_bytes();
    if bytes.last() != Some(&b':') {
        return None;
    }
    let scheme_end = bytes.len() - 1;
    let mut scheme_start = scheme_end;
    while scheme_start > 0 {
        let byte = bytes[scheme_start - 1];
        if byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'.' | b'-') {
            scheme_start -= 1;
        } else {
            break;
        }
    }
    if scheme_start == scheme_end || !bytes[scheme_start].is_ascii_alphabetic() {
        return None;
    }
    let scheme = &prefix[scheme_start..scheme_end];
    let allowlisted = super::URL_AUTHORITY_SCHEMES.iter().any(|candidate| {
        candidate
            .strip_suffix(':')
            .is_some_and(|name| scheme.eq_ignore_ascii_case(name))
    });
    if !allowlisted {
        return None;
    }
    if scheme_start > 0 {
        let before = prefix[..scheme_start].chars().next_back()?;
        if before.is_alphanumeric() || matches!(before, '_' | '+' | '-' | '.' | '/') {
            return None;
        }
    }
    Some(scheme_start)
}

/// Whether a static word names the parent directory (`..` exactly) or a
/// `~`-prefixed home spelling without a directory separator (Issue #628). A
/// word with a `/` keeps its existing literal-path handling.
fn is_parent_or_home_literal(word: &str) -> bool {
    word == ".." || (word.starts_with('~') && !word.contains('/'))
}

/// The right-hand side of a `NAME=value` word when it is a parent/home literal
/// (`make PREFIX=~`, `cat --file=..`); see [`is_parent_or_home_literal`]
/// (Issue #628).
fn parent_home_right_hand_side(word: &str) -> Option<&str> {
    let (_, value) = word.split_once('=')?;
    is_parent_or_home_literal(value).then_some(value)
}

/// The right-hand side of a `NAME=value` word when it is a static path spelling.
/// An empty or absolute right side yields `None`: the embedded absolute-path scan
/// already inspects an absolute one (Issue #603 design 3).
fn equals_right_hand_side(word: &str) -> Option<&str> {
    let (_, value) = word.split_once('=')?;
    if value.is_empty() || value.starts_with('/') {
        return None;
    }
    path_tokens::is_literal_path_allowing_whitespace(value).then_some(value)
}

fn extend_embedded(candidates: &mut Vec<ReadCandidate>, text: &str) {
    let mut produced: Vec<ReadCandidate> = super::absolute_path_candidates(text)
        .map(|path| ReadCandidate::Expand(path.to_owned()))
        .collect();
    produced.dedup();
    let mut split_candidates = Vec::new();
    for candidate in &produced {
        push_split_system_prefix_suffixes(candidate, &mut split_candidates);
    }
    produced.extend(split_candidates);
    candidates.extend(produced);
}

/// Whether a word is a leading environment assignment (`NAME=value`).
fn is_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name
            .chars()
            .all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

/// Whether the command text appears to change the shell's glob behaviour. A glob
/// word under such a setting is refused rather than assumed to expand by the
/// default rules.
fn uses_glob_shell_option(text: &str) -> bool {
    text.contains("shopt")
        || text.contains("GLOBIGNORE")
        || text.contains("noglob")
        || text.contains("set -f")
        || text.contains("set +f")
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use serde::Deserialize;

    /// One saved decision row. `R` is the public second-stage predicate, `A` the
    /// recognized-mutation predicate, `W` the write-side confinement, `P` a
    /// protected-path mutation, `S` the credential scan, and `V` the verify
    /// auto-approval allowance. The same file drives the public test in
    /// `tests/issue582_bash_read_candidates.rs`.
    #[derive(Deserialize)]
    struct DecisionCase {
        id: String,
        command: String,
        #[serde(rename = "R")]
        r: bool,
        #[serde(rename = "A")]
        a: bool,
        #[serde(rename = "W")]
        w: bool,
        #[serde(rename = "P")]
        p: bool,
        #[serde(rename = "S")]
        s: bool,
        #[serde(rename = "V")]
        v: bool,
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
    }

    /// A fixture tempdir under the Cargo target directory, never under a
    /// read-allowed system prefix (`/tmp` on Linux would let an escaping symlink
    /// target be admitted as a system path; Issue #604). Cargo sets
    /// `CARGO_TARGET_TMPDIR` only for integration tests, so a unit test derives
    /// the same location from the test binary path.
    fn fixture_tempdir() -> tempfile::TempDir {
        let executable = std::env::current_exe().expect("test executable path");
        let target = executable
            .parent()
            .and_then(Path::parent)
            .expect("target profile directory");
        let base = target.join("tmp");
        std::fs::create_dir_all(&base).expect("fixture base directory");
        tempfile::Builder::new()
            .prefix("read-guard-")
            .tempdir_in(base)
            .expect("fixture tempdir")
    }

    fn fixture() -> Fixture {
        let dir = fixture_tempdir();
        let root = dir.path().join("ws");
        for directory in [
            "sub",
            "src/app/[id]",
            "node_modules/pkg",
            "frontend",
            "dir1",
            "dir2",
            // Issue #613: an inside directory whose name holds a carriage return.
            // Only the WordChar reading reaches it, and a nested outward symlink
            // below it is invisible to every other candidate.
            "cr\rsub",
        ] {
            std::fs::create_dir_all(root.join(directory)).unwrap();
        }
        for file in [
            "a.txt",
            "sub/f",
            "src/main.rs",
            "src/app/[id]/route.ts",
            "node_modules/pkg/package.json",
        ] {
            std::fs::write(root.join(file), "x").unwrap();
        }
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret"), "x").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("sub/link")).unwrap();
        // A quoted or escaped single word, and a full-width space (U+3000) or a
        // no-break space (U+00A0) inside an unquoted word, must still be judged
        // as one path (Issue #603).
        std::os::unix::fs::symlink(&outside, root.join("sub/space link")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("sub/wide\u{3000}link")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("sub/nb\u{a0}link")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("linked-outside")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join(".hidden-out")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("missing-target"), root.join("dangling"))
            .unwrap();
        std::os::unix::fs::symlink(root.join("sub"), root.join("sub/loop")).unwrap();
        std::os::unix::fs::symlink(root.join("sub"), root.join("inlink")).unwrap();
        // Issue #613 problem 1: outward symlinks whose name holds a carriage
        // return. Bash keeps the `\r` inside the word; the historical reading
        // splits on it and misses the symlink.
        std::os::unix::fs::symlink(&outside, root.join("sub/cr\rlink")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("cr\rdir")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret"), root.join("lfcr\r")).unwrap();
        // Issue #613 problem 2: a `/`-less name can itself be an outward symlink.
        std::os::unix::fs::symlink(&outside, root.join("lf")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("space lf")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("wide\u{3000}lf")).unwrap();
        // Issue #613: an outward symlink inside the CR-named directory above, so
        // only the merged WordChar candidate reaches it (`cd cr␍sub && cat esc`).
        std::os::unix::fs::symlink(&outside, root.join("cr\rsub/esc")).unwrap();
        let root = root.canonicalize().unwrap();
        Fixture { _dir: dir, root }
    }

    fn protected() -> Vec<String> {
        vec!["tests/spec.rs".to_string()]
    }

    /// Issue #582 acceptance: R (confinement), A (recognized mutation), W
    /// (write-side rejection), P (protected mutation), S (secret reference), and
    /// V (verify auto-approval) are distinguished. A new read refusal has `W=0`
    /// and `A=0` (it is not a write), preserves a protected-path mutation's
    /// `P=1`, and never turns a `V=false` into `V=true`.
    #[test]
    fn read_candidates_distinguish_r_a_w_p_s_v_on_the_corpus() {
        let fixture = fixture();
        let root = &fixture.root;
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/corpus/apps/issue582-bash-read-candidates/fixtures/decision-cases.jsonl");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()));
        let mut seen = 0usize;
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            let case: DecisionCase = serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("invalid decision case {line:?}: {error}"));
            seen += 1;
            let r = super::super::path_confinement_rejection(&case.command, root).is_some();
            let a = crate::tools::bash_write_guard::has_recognized_mutation(&case.command);
            let w = crate::tools::bash_write_guard::confinement_rejection(&case.command, root)
                .is_some();
            let p = crate::tools::bash_write_guard::protected_path_mutation(
                &case.command,
                root,
                &protected(),
            )
            .is_some();
            let s =
                crate::tools::sensitive_path::command_references_secret(&case.command).is_some();
            let v = crate::tools::allow_policy::bash_verify_command_is_auto_approvable(
                &case.command,
                root,
            );
            assert_eq!(r, case.r, "{}: R mismatch for {:?}", case.id, case.command);
            assert_eq!(a, case.a, "{}: A mismatch for {:?}", case.id, case.command);
            assert_eq!(w, case.w, "{}: W mismatch for {:?}", case.id, case.command);
            assert_eq!(p, case.p, "{}: P mismatch for {:?}", case.id, case.command);
            assert_eq!(s, case.s, "{}: S mismatch for {:?}", case.id, case.command);
            assert_eq!(v, case.v, "{}: V mismatch for {:?}", case.id, case.command);
        }
        assert!(seen >= 20, "the decision table is too small: {seen}");
    }

    /// Issue #613 design 2 "存在しない・ディレクトリでない以外の理由で lstat に
    /// 失敗したら、確かめる": an `lstat` that fails for any reason other than a
    /// missing name or a non-directory ancestor still needs the literal proof. A
    /// component longer than `NAME_MAX` fails with `ENAMETOOLONG`, and narrowing
    /// the check to `NotFound` would drop that path.
    #[test]
    fn joined_is_symlink_treats_other_lstat_failures_as_needing_proof() {
        let fixture = fixture();
        let root = &fixture.root;
        let over_long = "a".repeat(300);
        assert!(
            super::joined_is_symlink(root, &over_long),
            "an over-long name (ENAMETOOLONG) must reach the literal proof"
        );
        assert!(
            !super::joined_is_symlink(root, "no-such-name-f613"),
            "a missing name is not a symlink"
        );
        assert!(
            !super::joined_is_symlink(root, "a.txt"),
            "a regular file is not a symlink"
        );
        assert!(
            super::joined_is_symlink(root, "lf"),
            "an existing symlink needs the proof"
        );
    }

    #[test]
    fn read_candidates_keeps_static_word_metadata() {
        let parsed = super::path_tokens::read_words(
            "echo $HOME && head sub/link/secret",
            super::CrMode::Separator,
        )
        .unwrap();
        // The dynamic word and the static relative word are both present: the
        // static word is not dropped because a sibling word is dynamic.
        let words = parsed.into_iter().flatten().collect::<Vec<_>>();
        assert!(
            words
                .iter()
                .any(|word| word.dynamic && word.text == "$HOME")
        );
        assert!(words.iter().any(|word| word.text == "sub/link/secret"));
    }

    #[test]
    fn read_candidates_refuse_dynamic_but_allow_echo_and_assignment() {
        let fixture = fixture();
        let root = &fixture.root;
        assert!(super::inspect("cat $FILE").unverifiable.is_some());
        assert!(super::inspect("cat $HOME/secret").unverifiable.is_some());
        assert!(super::inspect("echo $HOME").unverifiable.is_none());
        assert!(super::inspect("echo ${HOME}").unverifiable.is_none());
        assert!(super::inspect("echo ${x:-y}").unverifiable.is_some());
        assert!(
            super::inspect("PATH=$PWD/bin:$PATH cargo test")
                .unverifiable
                .is_some()
        );
        // The static outward path beside the dynamic word is still a candidate.
        let verdict = super::inspect("echo $HOME && head sub/li\"nk/secret\"");
        assert!(verdict.unverifiable.is_some());
        assert!(
            verdict
                .candidates
                .iter()
                .any(|candidate| candidate.path() == "sub/link/secret")
        );
        assert!(
            super::super::path_confinement_rejection(
                "echo $HOME && head sub/li\"nk/secret\"",
                root
            )
            .is_some()
        );
    }

    /// The `$?` branch must copy `$?` verbatim into `Word.text`. Copying a
    /// shorter range loses the exit status, which changes the candidate the
    /// embedded absolute-path scan extracts (`/abs/x` or `/abs/x$` instead of
    /// `/abs/x$?`) and can change the decision. This is a read-only check.
    #[test]
    fn read_candidates_keep_exit_status_in_the_word_text() {
        let parsed =
            super::path_tokens::read_words("echo /abs/x$?", super::CrMode::Separator).unwrap();
        let word = &parsed[0][1];
        assert_eq!(word.text, "/abs/x$?");
        assert!(word.dynamic && word.simple_variable);

        for command in ["echo /abs/x$?", r#"echo "/abs/x$?""#] {
            let verdict = super::inspect(command);
            assert!(verdict.unverifiable.is_none(), "{command}");
            let paths: Vec<&str> = verdict
                .candidates
                .iter()
                .map(|candidate| candidate.path())
                .collect();
            assert_eq!(paths, ["/abs/x$?"], "{command}");
        }
    }

    /// Issue #603: a quoted or escaped single word that carries a space, an
    /// unquoted full-width or no-break space, and the right-hand side of a
    /// non-assignment `=` become read candidates. A leading assignment's right
    /// side does not, and a `=` option without a slash is not a path.
    #[test]
    fn read_candidates_extract_space_and_equals_candidates() {
        let paths = |command: &str| {
            super::inspect(command)
                .candidates
                .iter()
                .map(|candidate| candidate.path().to_string())
                .collect::<Vec<_>>()
        };
        assert!(
            paths(r#"cat "sub/space link/secret""#).contains(&"sub/space link/secret".to_string())
        );
        assert!(
            paths("cat sub/wide\u{3000}link/secret")
                .contains(&"sub/wide\u{3000}link/secret".to_string())
        );
        assert!(
            paths("cat sub/nb\u{a0}link/secret").contains(&"sub/nb\u{a0}link/secret".to_string())
        );
        assert!(paths("dd if=sub/link/secret").contains(&"sub/link/secret".to_string()));
        assert!(paths("grep --file=sub/link/secret x").contains(&"sub/link/secret".to_string()));
        assert!(paths("make IN=sub/link/secret").contains(&"sub/link/secret".to_string()));
        // A leading assignment is a variable, not a path; the reference side is
        // judged elsewhere, so its right side is not a read candidate here.
        assert!(paths("OUT=out/x cargo test").is_empty());
        assert!(paths("RUST_LOG=debug cargo test").is_empty());
        // An option right side without a slash is not a path.
        assert!(paths("cargo test --features=gui").is_empty());
    }
}
