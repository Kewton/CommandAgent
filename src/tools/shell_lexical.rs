//! Comment and heredoc elision for the lexical Bash guards (Issue #576).
//!
//! The lexical analyses in this crate do not understand two pieces of shell
//! syntax: a `#` at the start of a word runs to the end of the line, and a
//! heredoc body runs from the next unquoted newline to its delimiter. A `'` or
//! `"` inside either is read as the start of a quote, so every command after it
//! is skipped, the lexer returns `None`, the write-target set becomes empty,
//! and the command is allowed. The same blind spot makes the credential scan and
//! the second-stage path candidates miss (or falsely flag) the text.
//!
//! [`strip_comments_and_heredocs`] performs the elision once, so the four
//! lexical analyses (the write inspector, the working-directory candidates, the
//! second-stage path candidates, and the credential scan) read the elided text
//! at their entry points instead of each rewriting the quote state machine.
//!
//! A heredoc body is dropped only when the command before it — the same text
//! [`scan`] already produced, with comments and line continuations removed — is a
//! single command with no separator or newline, has exactly one quoted-delimiter
//! heredoc, and its quote-removed argv exactly matches one of the data-reader
//! forms (see [`data_reader_argv`]). Because that command cannot hold a second
//! command, a function definition, or an alias, there is no room for a program
//! that would execute the body. A plain `<<` body of a lone `cat` is dropped as
//! well when [`literal_data`] proves the shell passes it unchanged, i.e. the
//! bytes the quoted spelling passes (Issue #924). Every other body is kept, read both with and
//! without comment elision, so a shell, an interpreter, a quote, or a pipeline
//! that executes it is still inspected. Text that cannot be read statically is
//! reported as `None` rather than guessed at, and the callers fail closed.

pub(crate) mod backticks;
mod limits;
mod literal_data;
mod quoted_expansion;
mod unterminated;

use limits::ReadBudget;
use unterminated::RestIndex;

/// Operation recorded for a command whose text the lexical guard cannot read
/// (an unterminated quote, an ambiguous arithmetic shift, or a heredoc whose
/// delimiter or body cannot be read). The caller fails closed on it.
pub(crate) const UNREADABLE_OPERATION: &str = "unreadable shell text";

/// A heredoc whose delimiter was seen but whose body has not been consumed yet.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Heredoc {
    delimiter: Vec<u8>,
    quoted: bool,
    dash: bool,
}

/// The elided text and the raw bodies of the heredocs it dropped or kept.
struct ScanOutput {
    text: String,
    bodies: Vec<String>,
    /// Whether the text runs a backtick command substitution the shell executes
    /// (Issue #581). Set by an unquoted or double-quoted backtick in this text or
    /// in a kept body, or by a backtick behind an opaque `$(`/`${` expansion.
    backtick_substitution: bool,
    /// Whether a double-quoted `$(...)`/`${...}` expansion has an interior the
    /// simple-form check cannot prove leaves the surrounding quoting unchanged
    /// (Issue #585). Set by an ambiguous expansion in this text or in a kept
    /// body, and never cleared by a later `)`/`}`/newline.
    ambiguous_expansion: bool,
}

/// One argument of a heredoc line: its quote-removed bytes, and whether any
/// quote or backslash produced it (so `c"at"` is not the literal `cat`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Arg {
    bytes: Vec<u8>,
    quoted: bool,
}

/// Returns the command text with comments and data-reader heredoc bodies
/// removed, or `None` when the text cannot be read statically.
///
/// The result is byte-identical to the input when the input has no comment,
/// heredoc, or line continuation, so callers can detect "the shell rewrites this
/// text" by an equality check against the original.
pub(crate) fn strip_comments_and_heredocs(command: &str) -> Option<String> {
    scan(command).and_then(|output| {
        // A double-quoted expansion the simple-form check cannot read makes the
        // whole text unreadable, so the callers fail closed (Issue #585).
        (!output.ambiguous_expansion).then_some(output.text)
    })
}

/// Returns the raw body of every heredoc in the command (dropped or kept,
/// including nested bodies), or `None` when the command cannot be read
/// statically. Used by the credential scan, which inspects each body's own words
/// (H-03 §5 N5, H-04 §4 C4).
pub(crate) fn heredoc_bodies(command: &str) -> Option<Vec<String>> {
    scan(command).and_then(|output| (!output.ambiguous_expansion).then_some(output.bodies))
}

/// Whether the whole command is one plain call of `python3` or `python3 -`
/// that reads exactly one heredoc with a quoted delimiter (Issue #1675). The
/// shell then passes the body on unchanged and runs nothing else: no separator,
/// pipe, redirect, other line, or function definition stands beside the call.
pub(crate) fn is_one_python_heredoc(command: &str) -> bool {
    let bytes = command.as_bytes();
    let Some(newline) = bytes.iter().position(|ch| *ch == b'\n') else {
        return false;
    };
    let line = &bytes[..newline];
    let Some(operator) = line.windows(2).position(|pair| pair == b"<<") else {
        return false;
    };
    let words: Vec<&[u8]> = line[..operator]
        .split(|ch| matches!(ch, b' ' | b'\t'))
        .filter(|word| !word.is_empty())
        .collect();
    if !matches!(words.as_slice(), [b"python3"] | [b"python3", b"-"]) {
        return false;
    }
    // Read as the shell reads it, so a quote left open in the delimiter runs on
    // past the first line and does not count.
    let Parsed::Heredoc(heredoc, end) = parse_heredoc(bytes, operator + 2) else {
        return false;
    };
    if !heredoc.quoted || end > newline || !line[end..].iter().all(|ch| matches!(ch, b' ' | b'\t'))
    {
        return false;
    }
    // The terminator must be there, with nothing but newlines behind it.
    let Some((body_end, after)) = locate_body(bytes, newline + 1, &heredoc) else {
        return false;
    };
    body_end < bytes.len() && bytes[after..].iter().all(|ch| *ch == b'\n')
}

/// Whether the elided text is byte-identical to the input, i.e. the command has
/// no comment, heredoc, or line continuation that the shell rewrites.
pub(crate) fn text_is_unchanged(command: &str) -> bool {
    strip_comments_and_heredocs(command).as_deref() == Some(command)
}

/// The write-target inspector's view of a command: the elided text and whether
/// it runs a backtick command substitution (Issue #581) or has an ambiguous
/// double-quoted expansion (Issue #585). The text is returned even when a signal
/// is set, so the caller keeps the targets and cwd candidates the existing scan
/// obtained and adds its own refusal on top.
pub(crate) struct WriteGuardView {
    pub(crate) text: String,
    pub(crate) backtick_substitution: bool,
    pub(crate) ambiguous_expansion: bool,
}

/// Reads the write-target inspector's view of a command in one scan.
pub(crate) fn write_guard_view(command: &str) -> Option<WriteGuardView> {
    scan(command).map(|output| WriteGuardView {
        text: output.text,
        backtick_substitution: output.backtick_substitution,
        ambiguous_expansion: output.ambiguous_expansion,
    })
}

/// What [`walk`] reads from a command.
struct Walked {
    joined: Vec<u8>,
    /// Where each outermost `$(` or opening backtick that a shell runs stands
    /// in `joined`.
    substitutions: Vec<usize>,
}

/// `command` with the line continuations removed that a shell removes, and
/// nothing else changed: comments and heredoc bodies stay. A backslash and
/// newline inside single quotes or a comment is kept.
///
/// The result only adds to what the guards refuse; it never replaces the text
/// that another check reads.
pub(crate) fn join_line_continuations(command: &str) -> String {
    String::from_utf8(walk(command, true).joined).unwrap_or_else(|_| command.to_string())
}

/// [`join_line_continuations`] without the heredoc bodies, so that a quote
/// inside a body does not change how the commands behind it are read.
pub(crate) fn join_lines_without_bodies(command: &str) -> String {
    String::from_utf8(walk(command, false).joined).unwrap_or_else(|_| command.to_string())
}

/// The text inside each outermost `$( )` and pair of backticks of `command` that
/// a shell runs, those in double quotes included; the first `limit` of them.
pub(crate) fn substitution_interiors(command: &str, limit: usize) -> Vec<String> {
    let walked = walk(command, true);
    let Ok(joined) = String::from_utf8(walked.joined) else {
        return Vec::new();
    };
    let chars: Vec<char> = joined.chars().collect();
    // Byte and character position of the last opener, counted once.
    let (mut byte, mut counted) = (0, 0);
    walked
        .substitutions
        .into_iter()
        .take(limit)
        .filter_map(|position| {
            counted += joined.get(byte..position)?.chars().count();
            byte = position;
            let start = counted;
            let end = super::bash_write_guard::expansion_end(&chars, start)?;
            let opener = if chars[start] == '`' { 1 } else { 2 };
            Some(chars.get(start + opener..end - 1)?.iter().collect())
        })
        .collect()
}

/// Follows the quoting of `command`, a quoting of its own inside each `$( )`
/// and `${ }`. A heredoc body changes no quoting; it is kept in the result when
/// `keep_bodies` is set.
fn walk(command: &str, keep_bodies: bool) -> Walked {
    let bytes = command.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut substitutions = Vec::new();
    // The closer of each open group, the quote around it, and whether a `#`
    // right behind it is part of a word.
    let mut open: Vec<(u8, Option<u8>, bool)> = Vec::new();
    // `\'` stands for a single quote, `$` for the quote of `$'...'`.
    let mut quote: Option<u8> = None;
    let mut backtick = false;
    let mut at_word_start = true;
    // How many of `open` are a `$( )` or `${ }` that a `)` closes, so that no
    // step reads the whole of `open`.
    let mut inside_substitution = 0usize;
    // With `((` a `<<` can be a shift; such a command with `<<` is refused as
    // unreadable, so no body is looked for.
    let shifts = command.contains("((");
    let mut pending: Vec<Heredoc> = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let ch = bytes[index];
        let next = bytes.get(index + 1).copied();
        if quote == Some(b'\'') {
            out.push(ch);
            if ch == b'\'' {
                quote = None;
            }
            index += 1;
            continue;
        }
        if ch == b'\\' {
            if next == Some(b'\n') && quote != Some(b'$') {
                index += 2;
                continue;
            }
            out.push(ch);
            out.extend(next);
            at_word_start = false;
            index += 2;
            continue;
        }
        if quote == Some(b'$') {
            out.push(ch);
            if ch == b'\'' {
                quote = None;
            }
            index += 1;
            continue;
        }
        // The `(` or `{` of an expansion, continuations between them removed.
        if ch == b'$' {
            let mut behind = index + 1;
            while bytes.get(behind..behind + 2) == Some(b"\\\n") {
                behind += 2;
            }
            match bytes.get(behind) {
                Some(&opener @ (b'(' | b'{')) => {
                    if opener == b'(' && !backtick && inside_substitution == 0 {
                        substitutions.push(out.len());
                    }
                    let closer = if opener == b'(' { b')' } else { b'}' };
                    open.push((closer, quote, true));
                    inside_substitution += usize::from(closer == b')');
                    out.extend_from_slice(&[b'$', opener]);
                    quote = None;
                    at_word_start = opener == b'(';
                    index = behind + 1;
                    continue;
                }
                Some(b'\'') if quote.is_none() => {
                    out.extend_from_slice(b"$'");
                    quote = Some(b'$');
                    index = behind + 1;
                    continue;
                }
                _ => {}
            }
        }
        if ch == b'`' {
            if !backtick && inside_substitution == 0 {
                substitutions.push(out.len());
            }
            backtick = !backtick;
        }
        if quote == Some(b'"') {
            out.push(ch);
            if ch == b'"' {
                quote = None;
            }
            index += 1;
            continue;
        }
        let in_braces = matches!(open.last(), Some((b'}', ..)));
        if ch == b'#' && at_word_start && !in_braces {
            while index < bytes.len() && bytes[index] != b'\n' {
                out.push(bytes[index]);
                index += 1;
            }
            continue;
        }
        if ch == b'<' && !shifts && bytes.get(index + 1) == Some(&b'<') {
            if bytes.get(index + 2) == Some(&b'<') {
                out.extend_from_slice(b"<<<");
                at_word_start = true;
                index += 3;
                continue;
            }
            if let Parsed::Heredoc(heredoc, end) = parse_heredoc(bytes, index + 2) {
                out.extend_from_slice(&bytes[index..end]);
                pending.push(heredoc);
                at_word_start = false;
                index = end;
                continue;
            }
        }
        out.push(ch);
        index += 1;
        if ch == b'\n' {
            for heredoc in pending.drain(..) {
                let kept = out.len();
                index = copy_body(bytes, index, &heredoc, &mut out);
                if !keep_bodies {
                    out.truncate(kept);
                }
            }
        }
        at_word_start = matches!(ch, b' ' | b'\t' | b'\n') || is_word_boundary(ch);
        match ch {
            b'\'' | b'"' => quote = Some(ch),
            b'(' => open.push((b')', None, false)),
            b')' | b'}' if open.last().is_some_and(|group| group.0 == ch) => {
                if let Some((_, around, part_of_word)) = open.pop() {
                    quote = around;
                    inside_substitution -= usize::from(part_of_word && ch == b')');
                    at_word_start = !part_of_word;
                }
            }
            _ => {}
        }
    }
    Walked {
        joined: out,
        substitutions,
    }
}

/// Copies one heredoc body and its terminator line, and gives the index behind
/// them. A shell removes the line continuations of an unquoted body only.
fn copy_body(bytes: &[u8], mut index: usize, heredoc: &Heredoc, out: &mut Vec<u8>) -> usize {
    while index < bytes.len() {
        let start = out.len();
        while index < bytes.len() {
            let ch = bytes[index];
            if !heredoc.quoted && ch == b'\\' {
                match bytes.get(index + 1) {
                    Some(b'\n') => {
                        index += 2;
                        continue;
                    }
                    Some(&next) => {
                        out.extend_from_slice(&[ch, next]);
                        index += 2;
                        continue;
                    }
                    None => {}
                }
            }
            out.push(ch);
            index += 1;
            if ch == b'\n' {
                break;
            }
        }
        let line = out[start..].strip_suffix(b"\n").unwrap_or(&out[start..]);
        let line = if heredoc.dash {
            strip_leading_tabs(line)
        } else {
            line
        };
        if line == heredoc.delimiter.as_slice() {
            break;
        }
    }
    index
}

/// `None` also when the command is over the bounds of [`limits`].
fn scan(command: &str) -> Option<ScanOutput> {
    scan_within(command, &mut ReadBudget::new())
}

/// Whether the command is unreadable because it is over the bounds of
/// [`limits`], so that the refusal can say so.
pub(crate) fn is_over_bounds(command: &str) -> bool {
    let mut budget = ReadBudget::new();
    scan_within(command, &mut budget).is_none() && budget.exceeded()
}

/// A kept body that nothing closes, which the scan reads where it is.
struct Rest<'a> {
    index: RestIndex<'a>,
    /// The body with its quoting flattened, which ends the output.
    flat: Vec<u8>,
    /// Where each body in it that nothing closes starts, and is not read on
    /// its own.
    skipped: Vec<usize>,
    /// Where the body starts in the output.
    out_start: usize,
    /// How much of the output before it was not from bodies.
    command_len: usize,
}

/// `budget` says whether this text is a kept heredoc body being read as commands:
/// an inner heredoc body is never dropped then, because the outer command may
/// define a function or rewrite `PATH` and execute it (H-06 blocker 1).
fn scan_within(command: &str, budget: &mut ReadBudget) -> Option<ScanOutput> {
    // An arithmetic shift and a heredoc both start with `<<`. When the command
    // also contains `((`, the two cannot be told apart portably, so fail closed.
    if command.contains("((") && command.contains("<<") {
        return None;
    }
    let bytes = command.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut bodies: Vec<String> = Vec::new();
    let mut backtick_substitution = false;
    let mut ambiguous_expansion = false;
    let mut index = 0usize;
    let mut single = false;
    let mut double = false;
    let mut backtick = false;
    let mut at_word_start = true;
    let mut pending: Vec<Heredoc> = Vec::new();
    // The bytes of `out` that come from kept bodies, which are bounded apart.
    let mut from_bodies = 0usize;
    let mut rest: Option<Rest> = None;
    while index < bytes.len() {
        let ch = bytes[index];
        if single {
            out.push(ch);
            if ch == b'`' && backticks::in_executable_context(backticks::Context::SingleQuoted) {
                // A backtick inside single quotes is literal; the check is asked
                // here so every quoting context decides the same question.
                backtick_substitution = true;
            }
            if ch == b'\'' {
                single = false;
                at_word_start = false;
            }
            index += 1;
            continue;
        }
        if double {
            if ch == b'\\' {
                if index + 1 < bytes.len() && bytes[index + 1] == b'\n' {
                    // A line continuation carries the word-start state across
                    // it (B5).
                    index += 2;
                    continue;
                }
                out.push(ch);
                if index + 1 < bytes.len() {
                    out.push(bytes[index + 1]);
                    index += 2;
                } else {
                    index += 1;
                }
                at_word_start = false;
                continue;
            }
            if ch == b'$' {
                match quoted_expansion::classify(bytes, index) {
                    quoted_expansion::Expansion::Simple { end } => {
                        // Copy the whole simple expansion, removing the line
                        // continuations the shell removes, so the elided text is
                        // byte-identical to the scan that read the bytes one at a
                        // time before Issue #585.
                        let mut cursor = index;
                        while cursor < end {
                            if bytes[cursor] == b'\\' && bytes.get(cursor + 1) == Some(&b'\n') {
                                cursor += 2;
                                continue;
                            }
                            out.push(bytes[cursor]);
                            cursor += 1;
                        }
                        index = end;
                        at_word_start = false;
                        continue;
                    }
                    quoted_expansion::Expansion::Ambiguous => {
                        // Keep the existing scan's text and signals, and never
                        // clear the flag: the callers fail closed.
                        ambiguous_expansion = true;
                    }
                    quoted_expansion::Expansion::Bare => {}
                }
            }
            out.push(ch);
            if ch == b'`' && backticks::in_executable_context(backticks::Context::DoubleQuoted) {
                // A command substitution runs inside double quotes.
                backtick_substitution = true;
            }
            if ch == b'"' {
                double = false;
                at_word_start = false;
            }
            index += 1;
            continue;
        }
        if backtick {
            out.push(ch);
            if ch == b'\\' {
                if index + 1 < bytes.len() {
                    out.push(bytes[index + 1]);
                    index += 2;
                } else {
                    index += 1;
                }
                continue;
            }
            if ch == b'`' {
                backtick = false;
                at_word_start = false;
            }
            index += 1;
            continue;
        }
        match ch {
            b'\'' => {
                out.push(ch);
                single = true;
                at_word_start = false;
                index += 1;
            }
            b'"' => {
                out.push(ch);
                double = true;
                at_word_start = false;
                index += 1;
            }
            b'`' => {
                out.push(ch);
                backtick = true;
                at_word_start = false;
                if backticks::in_executable_context(backticks::Context::Unquoted) {
                    backtick_substitution = true;
                }
                index += 1;
            }
            b'\\' => {
                if index + 1 < bytes.len() && bytes[index + 1] == b'\n' {
                    // A line continuation carries the word-start state across
                    // it, so `echo \<newline># x` still sees a comment (B5).
                    index += 2;
                } else if index + 1 < bytes.len() {
                    out.push(ch);
                    out.push(bytes[index + 1]);
                    index += 2;
                    at_word_start = false;
                } else {
                    out.push(ch);
                    index += 1;
                    at_word_start = false;
                }
            }
            b'#' if at_word_start => {
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
            }
            b'<' if index + 2 < bytes.len()
                && bytes[index + 1] == b'<'
                && bytes[index + 2] == b'<' =>
            {
                // `<<<` is a here-string, not a heredoc: copy it and let the
                // ordinary operand scan follow without queueing a body.
                out.extend_from_slice(&bytes[index..index + 3]);
                at_word_start = true;
                index += 3;
            }
            b'<' if index + 2 < bytes.len()
                && bytes[index + 1] == b'<'
                && bytes[index + 2] != b'<' =>
            {
                match parse_heredoc(bytes, index + 2) {
                    Parsed::Heredoc(heredoc, next) => {
                        out.extend_from_slice(&bytes[index..next]);
                        pending.push(heredoc);
                        index = next;
                        at_word_start = false;
                    }
                    Parsed::NotHeredoc => {
                        out.push(ch);
                        at_word_start = true;
                        index += 1;
                    }
                    Parsed::Unreadable => return None,
                }
            }
            b'\n' => {
                index += 1;
                if pending.is_empty() {
                    out.push(b'\n');
                } else {
                    // `out` is the elided command the scan has produced so far,
                    // with comments and continuations removed: the same text the
                    // guards will read.
                    let resolved = resolve_heredocs(
                        bytes,
                        index,
                        &pending,
                        &out,
                        budget,
                        rest.as_ref(),
                        &mut bodies,
                    )?;
                    let Resolved {
                        next,
                        kept,
                        backtick: kept_backtick,
                        ambiguous: kept_ambiguous,
                        opens_rest,
                        skipped,
                    } = resolved;
                    if let (Some(rest), Some(body)) = (rest.as_mut(), skipped) {
                        rest.skipped.push(body);
                    }
                    out.push(b'\n');
                    out.extend_from_slice(&kept);
                    from_bodies += kept.len();
                    if opens_rest {
                        let flat = flatten_quotes(&bytes[next..]);
                        rest = Some(Rest {
                            index: RestIndex::new(bytes),
                            skipped: Vec::new(),
                            flat,
                            out_start: out.len(),
                            command_len: out.len() - from_bodies,
                        });
                    }
                    if kept_backtick {
                        // A kept body read as commands carries its own marker out.
                        backtick_substitution = true;
                    }
                    if kept_ambiguous {
                        // A kept body read as commands carries its ambiguity out.
                        ambiguous_expansion = true;
                    }
                    index = next;
                    pending.clear();
                }
                at_word_start = true;
            }
            ch if is_word_boundary(ch) => {
                out.push(ch);
                at_word_start = true;
                index += 1;
            }
            b' ' | b'\t' => {
                // Bash's only blank characters are the space and the tab. A
                // carriage return or form feed stays inside the word (B4).
                out.push(ch);
                at_word_start = true;
                index += 1;
            }
            _ => {
                out.push(ch);
                at_word_start = false;
                index += 1;
            }
        }
    }
    let mut command_len = out.len().saturating_sub(from_bodies);
    if let Some(rest) = rest {
        // Read both ways, as any kept body is, and on its own first.
        command_len = rest.command_len;
        let read = std::str::from_utf8(&out[rest.out_start..]).ok()?;
        backtick_substitution |= backticks::opaque_expansion_with_backticks(read);
        if unterminated::repeat_folder_changes(bytes, &rest.skipped, &mut out).is_none() {
            budget.exceed();
            return None;
        }
        out.push(b' ');
        out.extend_from_slice(&rest.flat);
    }
    if !budget.in_body() && !budget.holds_command(command_len) {
        return None;
    }
    let text = String::from_utf8(out).ok()?;
    // A backtick behind an opaque `$(`/`${` is refused even when the scan's own
    // quote state calls it data, so the check runs over the elided text once.
    if !backtick_substitution {
        backtick_substitution = backticks::opaque_expansion_with_backticks(&text);
    }
    Some(ScanOutput {
        text,
        bodies,
        backtick_substitution,
        ambiguous_expansion,
    })
}

fn is_word_boundary(ch: u8) -> bool {
    matches!(ch, b';' | b'&' | b'|' | b'(' | b')' | b'<' | b'>')
}

/// The result of reading a heredoc delimiter word.
enum Parsed {
    /// A delimiter word and the index just past it.
    Heredoc(Heredoc, usize),
    /// No delimiter word follows, so the `<<` is ordinary shell text.
    NotHeredoc,
    /// The delimiter cannot be read the way the shell reads it, so the whole
    /// command is unreadable (B1, N3).
    Unreadable,
}

/// Reads a heredoc delimiter starting at `start` (just past `<<`).
fn parse_heredoc(bytes: &[u8], start: usize) -> Parsed {
    let mut index = start;
    let dash = index < bytes.len() && bytes[index] == b'-';
    if dash {
        index += 1;
    }
    while index < bytes.len() && (bytes[index] == b' ' || bytes[index] == b'\t') {
        index += 1;
    }
    if index >= bytes.len() {
        return Parsed::NotHeredoc;
    }
    let mut delimiter: Vec<u8> = Vec::new();
    let mut quoted = false;
    while index < bytes.len() {
        match bytes[index] {
            b'\'' => {
                quoted = true;
                index += 1;
                while index < bytes.len() && bytes[index] != b'\'' {
                    // A line continuation inside the delimiter changes where the
                    // word ends, so the scan cannot trust it (B1).
                    if bytes[index] == b'\\' && index + 1 < bytes.len() && bytes[index + 1] == b'\n'
                    {
                        return Parsed::Unreadable;
                    }
                    delimiter.push(bytes[index]);
                    index += 1;
                }
                if index < bytes.len() {
                    index += 1;
                }
            }
            b'"' => {
                quoted = true;
                index += 1;
                while index < bytes.len() && bytes[index] != b'"' {
                    if bytes[index] == b'\\' {
                        let Some(&next) = bytes.get(index + 1) else {
                            return Parsed::Unreadable;
                        };
                        // The shell removes a backslash only before `$`, `` ` ``,
                        // `"`, `\`, or a newline. Anything else keeps it, so the
                        // delimiter differs from a quote-stripped read (B1).
                        if matches!(next, b'$' | b'`' | b'"' | b'\\') {
                            delimiter.push(next);
                            index += 2;
                            continue;
                        }
                        return Parsed::Unreadable;
                    }
                    delimiter.push(bytes[index]);
                    index += 1;
                }
                if index < bytes.len() {
                    index += 1;
                }
            }
            b'\\' => {
                let Some(&next) = bytes.get(index + 1) else {
                    return Parsed::Unreadable;
                };
                if next == b'\n' {
                    return Parsed::Unreadable;
                }
                quoted = true;
                delimiter.push(next);
                index += 2;
            }
            b' ' | b'\t' | b'\n' => break,
            ch if is_word_boundary(ch) => break,
            ch => {
                delimiter.push(ch);
                index += 1;
            }
        }
    }
    if delimiter.is_empty() {
        return Parsed::NotHeredoc;
    }
    // A carriage return in the delimiter is a character the shell keeps, so the
    // terminator line would differ; refuse rather than guess (N3).
    if delimiter.contains(&b'\r') {
        return Parsed::Unreadable;
    }
    Parsed::Heredoc(
        Heredoc {
            delimiter,
            quoted,
            dash,
        },
        index,
    )
}

/// What the bodies of one line's heredocs leave for the scan.
struct Resolved {
    /// Where the scan goes on: past the last terminator, or at the start of a
    /// kept body that nothing closes.
    next: usize,
    /// The bytes to keep of the bodies read before that.
    kept: Vec<u8>,
    /// Whether one of those runs a backtick command substitution.
    backtick: bool,
    /// Whether one of those has an ambiguous double-quoted expansion (#585).
    ambiguous: bool,
    /// Whether the scan now starts to read a body that nothing closes.
    opens_rest: bool,
    /// Where a body starts that is part of one already being read.
    skipped: Option<usize>,
}

/// Locates every pending heredoc body in order from `body_start` (the character
/// after the newline). `rest` is set when the scan already reads a body that
/// nothing closes. `bodies` receives the raw body of each heredoc. `None` when
/// a body cannot be read.
fn resolve_heredocs(
    bytes: &[u8],
    body_start: usize,
    pending: &[Heredoc],
    elided_command: &[u8],
    budget: &mut ReadBudget,
    rest: Option<&Rest>,
    bodies: &mut Vec<String>,
) -> Option<Resolved> {
    let nested = budget.in_body() || rest.is_some();
    // A body inside a kept body is never dropped: the outer command may export a
    // function or rewrite PATH and execute it (H-06 blocker 1).
    let drop_bodies = !nested && should_drop_heredoc_bodies(elided_command, pending);
    // An unquoted body is dropped only when the leaf proves it is the bytes the
    // quoted spelling passes (Issue #924).
    let reader = (!nested && !drop_bodies)
        .then(|| single_data_reader_argv(elided_command))
        .flatten();
    let mut position = body_start;
    let mut kept: Vec<u8> = Vec::new();
    let mut nested_backtick = false;
    let mut nested_ambiguous = false;
    let mut opens_rest = false;
    let mut skipped = None;
    for heredoc in pending {
        // A body that nothing closes, inside one that nothing closes, is part
        // of what the scan is reading: it only has to be readable.
        if let Some(rest) = rest
            && !rest.index.closes(heredoc, position)
            && position < bytes.len()
        {
            if !rest.index.readable(heredoc, position) {
                return None;
            }
            skipped = Some(position);
            break;
        }
        let (body_end, after) = locate_body(bytes, position, heredoc)?;
        let body = &bytes[position..body_end];
        let Ok(body_text) = std::str::from_utf8(body) else {
            return None;
        };
        bodies.push(body_text.to_string());
        // A terminated body ends before the end of the input.
        let unterminated = body_end == bytes.len() && position < body_end;
        // An unquoted body is expanded by the outer shell, which runs a command
        // substitution in it. The scan must not re-read it as commands (B3).
        if !heredoc.quoted && body_contains_execution(body) {
            return None;
        }
        // `locate_body` ends an unterminated body at the end of the input, and a
        // terminator line is never empty.
        let literal = reader.as_deref().is_some_and(|argv| {
            literal_data::unquoted_cat_body_is_literal(
                elided_command,
                argv,
                pending,
                body,
                body_end < bytes.len(),
            )
        });
        if !drop_bodies && !literal {
            // A kept body must be readable as commands (B2).
            if !body_is_readable(body) {
                return None;
            }
            // Read the kept body both with comments elided and with quoting
            // flattened, so neither a shell comment nor a quote can hide a path
            // the body runs (N4, H-04 C3).
            // A small body that nothing closes is still read by the scan
            // calling itself; past that the scan reads it where it is.
            if unterminated && (rest.is_some() || !budget.take_repeat(body.len())) {
                if rest.is_some() {
                    skipped = Some(position);
                } else {
                    // Inside a body, the bytes are already charged.
                    if !budget.in_body() {
                        budget.charge(body.len())?;
                    }
                    opens_rest = true;
                }
                break;
            }
            budget.enter_body(body.len())?;
            let cleaned = scan_within(body_text, budget)?;
            budget.leave_body();
            kept.extend_from_slice(cleaned.text.as_bytes());
            nested_backtick |= cleaned.backtick_substitution;
            nested_ambiguous |= cleaned.ambiguous_expansion;
            bodies.extend(cleaned.bodies);
            kept.push(b' ');
            kept.extend_from_slice(&flatten_quotes(body));
        }
        position = after;
        if position >= bytes.len() {
            break;
        }
    }
    Some(Resolved {
        next: position,
        kept,
        backtick: nested_backtick,
        ambiguous: nested_ambiguous,
        opens_rest,
        skipped,
    })
}

/// Returns the start of the terminator line (the body end) and the index just
/// past it. When no terminator line matches, the rest of the input is the body.
/// `None` when an unquoted body line ends with `\` (B1) or when the terminator
/// line carries a carriage return (N3).
fn locate_body(bytes: &[u8], body_start: usize, heredoc: &Heredoc) -> Option<(usize, usize)> {
    let mut cursor = body_start;
    while cursor <= bytes.len() {
        let line_end = bytes[cursor..]
            .iter()
            .position(|ch| *ch == b'\n')
            .map(|offset| cursor + offset)
            .unwrap_or(bytes.len());
        let raw_line = &bytes[cursor..line_end];
        let line = if heredoc.dash {
            strip_leading_tabs(raw_line)
        } else {
            raw_line
        };
        if line == heredoc.delimiter.as_slice() {
            let after = if line_end < bytes.len() {
                line_end + 1
            } else {
                bytes.len()
            };
            return Some((cursor, after));
        }
        // The shell keeps a `\r` in the delimiter line, so a line that matches
        // only after dropping it is not the terminator (N3).
        if let Some(stripped) = line.strip_suffix(b"\r")
            && stripped == heredoc.delimiter.as_slice()
        {
            return None;
        }
        if !heredoc.quoted && line.ends_with(b"\\") {
            return None;
        }
        if line_end >= bytes.len() {
            break;
        }
        cursor = line_end + 1;
    }
    Some((bytes.len(), bytes.len()))
}

fn strip_leading_tabs(line: &[u8]) -> &[u8] {
    let mut start = 0usize;
    while start < line.len() && line[start] == b'\t' {
        start += 1;
    }
    &line[start..]
}

/// Whether the command before the body is a single data-reader command with one
/// quoted-delimiter heredoc, so its body can be dropped (H-04 §4, H-05 §B1).
fn should_drop_heredoc_bodies(elided_command: &[u8], pending: &[Heredoc]) -> bool {
    // Exactly one heredoc, with a quoted delimiter, so the shell expands nothing
    // in the body.
    if pending.len() != 1 || !pending[0].quoted {
        return false;
    }
    single_data_reader_argv(elided_command).is_some()
}

/// The quote-removed argv of the command before a body when it is a single
/// data-reader command, or `None`.
fn single_data_reader_argv(elided_command: &[u8]) -> Option<Vec<Arg>> {
    // A single command: no newline before the body and no separator, group, or
    // substitution. That leaves no room for a second command, a function
    // definition, or an alias that could execute the body.
    if elided_command.contains(&b'\n')
        || elided_command
            .iter()
            .any(|ch| matches!(ch, b';' | b'|' | b'&' | b'(' | b')' | b'{' | b'}' | b'`'))
    {
        return None;
    }
    let argv = line_argv(elided_command)?;
    let name = argv.first()?;
    // A literal, unqualified command name: a quote or backslash in the name, or
    // a slash, disqualifies it.
    if name.quoted || name.bytes.contains(&b'/') {
        return None;
    }
    data_reader_argv(&argv).then_some(argv)
}

/// Whether a quote-removed argv exactly matches one of the data-reader forms.
fn data_reader_argv(argv: &[Arg]) -> bool {
    match argv[0].bytes.as_slice() {
        // `cat` with no arguments (redirects are already removed from argv).
        b"cat" => argv.len() == 1,
        b"git" => git_reads_stdin_as_data(argv),
        b"gh" => gh_reads_stdin_as_data(argv),
        _ => false,
    }
}

/// `git commit`/`git tag` immediately after `git`, with `-F -`, and no `-c`,
/// alias, or `--stdin*` form.
fn git_reads_stdin_as_data(argv: &[Arg]) -> bool {
    let Some(subcommand) = argv.get(1) else {
        return false;
    };
    if subcommand.bytes != b"commit" && subcommand.bytes != b"tag" {
        return false;
    }
    if argv.iter().any(|arg| {
        let word = arg.bytes.as_slice();
        word == b"-c"
            || (word.starts_with(b"-c") && word.len() > 2)
            || word.starts_with(b"--stdin")
            || contains_subslice(word, b"alias")
    }) {
        return false;
    }
    has_adjacent(argv, b"-F", b"-")
}

/// `gh issue|pr comment|create|edit` with `--body-file -`, and no shell alias.
fn gh_reads_stdin_as_data(argv: &[Arg]) -> bool {
    let (Some(group), Some(action)) = (argv.get(1), argv.get(2)) else {
        return false;
    };
    if group.bytes != b"issue" && group.bytes != b"pr" {
        return false;
    }
    if action.bytes != b"comment" && action.bytes != b"create" && action.bytes != b"edit" {
        return false;
    }
    if argv
        .iter()
        .any(|arg| contains_subslice(&arg.bytes, b"alias"))
    {
        return false;
    }
    has_adjacent(argv, b"--body-file", b"-")
}

fn has_adjacent(argv: &[Arg], option: &[u8], value: &[u8]) -> bool {
    argv.windows(2)
        .any(|pair| pair[0].bytes == option && pair[1].bytes == value)
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

/// Reads a heredoc line into its quote-removed argv, dropping redirections and
/// their targets. `None` when the line cannot be tokenised.
fn line_argv(line: &[u8]) -> Option<Vec<Arg>> {
    let mut argv: Vec<Arg> = Vec::new();
    let mut word: Vec<u8> = Vec::new();
    let mut quoted = false;
    let mut started = false;
    let mut expect_target = false;
    let mut index = 0usize;
    while index < line.len() {
        match line[index] {
            b' ' | b'\t' => {
                flush_arg(
                    &mut word,
                    &mut quoted,
                    &mut started,
                    &mut expect_target,
                    &mut argv,
                );
                index += 1;
            }
            b'\'' => {
                quoted = true;
                started = true;
                index += 1;
                while index < line.len() && line[index] != b'\'' {
                    word.push(line[index]);
                    index += 1;
                }
                if index < line.len() {
                    index += 1;
                }
            }
            b'"' => {
                quoted = true;
                started = true;
                index += 1;
                while index < line.len() && line[index] != b'"' {
                    if line[index] == b'\\' && index + 1 < line.len() {
                        index += 1;
                    }
                    word.push(line[index]);
                    index += 1;
                }
                if index < line.len() {
                    index += 1;
                }
            }
            b'\\' => {
                quoted = true;
                started = true;
                index += 1;
                if index < line.len() {
                    word.push(line[index]);
                    index += 1;
                }
            }
            b'<' | b'>' => {
                if started {
                    if expect_target || word.iter().all(|ch| ch.is_ascii_digit()) {
                        word.clear();
                        quoted = false;
                        started = false;
                    } else {
                        argv.push(Arg {
                            bytes: std::mem::take(&mut word),
                            quoted,
                        });
                        quoted = false;
                        started = false;
                    }
                }
                index += 1;
                if index < line.len() && matches!(line[index], b'<' | b'>') {
                    index += 1;
                }
                if index < line.len() && matches!(line[index], b'-' | b'|' | b'&') {
                    index += 1;
                }
                expect_target = true;
            }
            ch => {
                word.push(ch);
                started = true;
                index += 1;
            }
        }
    }
    flush_arg(
        &mut word,
        &mut quoted,
        &mut started,
        &mut expect_target,
        &mut argv,
    );
    Some(argv)
}

fn flush_arg(
    word: &mut Vec<u8>,
    quoted: &mut bool,
    started: &mut bool,
    expect_target: &mut bool,
    argv: &mut Vec<Arg>,
) {
    if !*started {
        return;
    }
    if !*expect_target {
        argv.push(Arg {
            bytes: std::mem::take(word),
            quoted: *quoted,
        });
    }
    word.clear();
    *quoted = false;
    *started = false;
    *expect_target = false;
}

/// Whether an unquoted heredoc body runs a command substitution.
fn body_contains_execution(body: &[u8]) -> bool {
    body.contains(&b'`') || body.windows(2).any(|window| window == b"$(")
}

/// Whether a kept heredoc body can be read as commands (its quotes are
/// balanced).
fn body_is_readable(body: &[u8]) -> bool {
    let mut single = false;
    let mut double = false;
    let mut backtick = false;
    let mut index = 0usize;
    while index < body.len() {
        let ch = body[index];
        if single {
            if ch == b'\'' {
                single = false;
            }
            index += 1;
            continue;
        }
        if double {
            if ch == b'\\' {
                index += 2;
                continue;
            }
            if ch == b'"' {
                double = false;
            }
            index += 1;
            continue;
        }
        if backtick {
            if ch == b'\\' {
                index += 2;
                continue;
            }
            if ch == b'`' {
                backtick = false;
            }
            index += 1;
            continue;
        }
        match ch {
            b'\'' => single = true,
            b'"' => double = true,
            b'`' => backtick = true,
            b'\\' => index += 1,
            _ => {}
        }
        index += 1;
    }
    !(single || double || backtick)
}

/// A reading of a heredoc body with line continuations removed and every quote
/// or escape replaced by a blank, so quoting cannot hide a candidate the body
/// runs (H-04 C3).
fn flatten_quotes(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len());
    let mut index = 0usize;
    while index < body.len() {
        let ch = body[index];
        if ch == b'\\' {
            if index + 1 < body.len() && body[index + 1] == b'\n' {
                index += 2;
                continue;
            }
            out.push(b' ');
            index += 1;
            continue;
        }
        if matches!(ch, b'\'' | b'"' | b'`') {
            out.push(b' ');
            index += 1;
            continue;
        }
        out.push(ch);
        index += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strip(command: &str) -> String {
        strip_comments_and_heredocs(command).expect("command must be readable")
    }

    /// A tempdir outside the prefix the read guard accepts as a system path
    /// (`/usr`, `/bin`, `/opt`, `/etc`, `/tmp`). `tempfile::tempdir()` lives
    /// under `/tmp` on Linux, which would let a fixture path outside the
    /// workspace be admitted as a system path and fail only on Linux (issue
    /// #604). Cargo defines `CARGO_TARGET_TMPDIR` for integration tests only, so
    /// a unit test falls back to the crate's `target/` directory.
    fn fixture_tempdir() -> tempfile::TempDir {
        let parent = std::env::var_os("CARGO_TARGET_TMPDIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target"));
        std::fs::create_dir_all(&parent).unwrap();
        let dir = tempfile::tempdir_in(&parent).expect("create tempdir");
        assert!(
            !["/usr", "/bin", "/opt", "/etc", "/tmp"]
                .iter()
                .any(|prefix| dir.path().starts_with(prefix)),
            "the fixture tempdir must not sit under a system prefix: {}",
            dir.path().display()
        );
        dir
    }

    #[test]
    fn shell_lexical_drops_word_start_comments_and_keeps_operand_hashes() {
        assert_eq!(strip("echo x # it's"), "echo x ");
        assert_eq!(strip("echo x # break\ncargo build"), "echo x \ncargo build");
        assert_eq!(strip("echo x;# c\ntee f"), "echo x;\ntee f");
        assert_eq!(strip("a &&# c\nb"), "a &&\nb");
        assert_eq!(strip("a |# c\nb"), "a |\nb");
        assert_eq!(strip("(# c\n)"), "(\n)");
        assert_eq!(strip("# lead\ntee f"), "\ntee f");
        assert_eq!(strip("echo a#b > out.txt"), "echo a#b > out.txt");
        assert_eq!(
            strip("echo $# ${#x} ${x#y} > out.txt"),
            "echo $# ${#x} ${x#y} > out.txt"
        );
        assert_eq!(strip("echo x # cat .env"), "echo x ");
    }

    #[test]
    fn shell_lexical_keeps_comments_inside_quotes_and_backticks() {
        assert_eq!(strip("echo 'a#b'"), "echo 'a#b'");
        assert_eq!(strip("echo \"a#b\""), "echo \"a#b\"");
        assert_eq!(strip("echo `echo x # it's`"), "echo `echo x # it's`");
        assert!(text_is_unchanged("echo `echo x # it's`"));
    }

    #[test]
    fn shell_lexical_b4_carriage_return_and_form_feed_are_not_word_boundaries() {
        assert_eq!(strip("echo x\r#x"), "echo x\r#x");
        assert_eq!(strip("echo x\u{c}#x"), "echo x\u{c}#x");
    }

    #[test]
    fn shell_lexical_b5_a_line_continuation_keeps_the_word_start_state() {
        assert_eq!(strip("echo a\\\n#x\ntee f"), "echo a#x\ntee f");
        assert_eq!(strip("echo \\\n#x\ntee f"), "echo \ntee f");
        assert_eq!(strip("echo \"a\\\nb\""), "echo \"ab\"");
        assert!(!text_is_unchanged("echo \"a\\\nb\""));
    }

    #[test]
    fn shell_lexical_pins_the_output_of_escaped_quotes() {
        assert_eq!(strip("echo \"a\\b\""), "echo \"a\\b\"");
        assert_eq!(strip("echo \"a\\\\b\""), "echo \"a\\\\b\"");
        assert_eq!(strip("echo 'a\\b'"), "echo 'a\\b'");
        assert_eq!(strip("echo \"a\\"), "echo \"a\\");
        assert!(text_is_unchanged("echo \"a\\b\""));
    }

    #[test]
    fn shell_lexical_drops_only_quoted_delimiter_data_reader_bodies() {
        let cases: &[(&str, &str)] = &[
            ("cat <<'EOF'\nit's\nEOF", "cat <<'EOF'\n"),
            ("cat <<\"EOF\"\nit's\nEOF", "cat <<\"EOF\"\n"),
            ("cat <<\\EOF\nit's\nEOF", "cat <<\\EOF\n"),
            (
                "cat <<'EOF' > notes.md\nit's\nEOF",
                "cat <<'EOF' > notes.md\n",
            ),
            (
                "git commit -F - <<'EOF'\nfix it's\nEOF",
                "git commit -F - <<'EOF'\n",
            ),
        ];
        for (command, expected) in cases {
            assert_eq!(strip(command), *expected, "command: {command}");
        }
        // A plain `<<` body with no `$`, backtick, or backslash and a real
        // terminator is the bytes the quoted spelling passes, so it is dropped
        // the same way (Issue #924).
        for (command, expected) in [
            ("cat <<EOF\nit's\nEOF", "cat <<EOF\n"),
            ("cat << EOF\nit's\nEOF", "cat << EOF\n"),
        ] {
            assert_eq!(strip(command), expected, "command: {command:?}");
        }
        // Any other unquoted delimiter keeps the body, so an unreadable body
        // rejects (H-05 §B1 design 2 / 10).
        for command in [
            "cat <<-EOF\n\tit's\n\tEOF",
            "cat <<EOF\nit's",
            "cat <<EOF\nit's $X\nEOF",
            "cat <<EOF\nit's \\x\nEOF",
            "true && cat <<EOF\nit's\nEOF",
        ] {
            assert_eq!(
                strip_comments_and_heredocs(command),
                None,
                "unquoted delimiter must keep the body: {command:?}"
            );
        }
    }

    #[test]
    fn shell_lexical_n1_requires_a_single_data_reader_command() {
        for command in [
            "cat; sh <<'EOF'\ntee sub/link/f\nEOF",
            "cat | sh <<EOF\ntee sub/link/f\nEOF",
            "cat <<'EOF' | sh\ntee sub/link/f\nEOF",
            "tee >(sh) <<'EOF'\ntee sub/link/f\nEOF",
            "cat <<'EOF' > >(sh)\ntee sub/link/f\nEOF",
            "cat <<'EOF'; sh <<'END'\nx\nEOF\ntee sub/link/f\nEND",
            "cat && python3 <<'EOF'\nopen(\"sub/link/secret\").read()\nEOF",
            "cat; env sh <<'EOF'\ntee sub/link/f\nEOF",
        ] {
            let elided = strip(command);
            assert!(
                elided.contains("sub/link/f") || elided.contains("secret"),
                "body must be kept: {command:?} -> {elided:?}"
            );
        }
    }

    #[test]
    fn shell_lexical_c1_function_and_alias_definitions_keep_the_body() {
        for command in [
            "cat () { sh; }\ncat <<'EOF'\ntee sub/link/f\nEOF",
            "cat\t() { sh; }\ncat <<'EOF'\ntee sub/link/f\nEOF",
            "cat\\\n(){ sh; }\ncat <<'EOF'\ntee sub/link/f\nEOF",
            "function cat { sh; }\ncat <<'EOF'\ntee sub/link/f\nEOF",
            "alias cat=sh\ncat <<'EOF'\ntee sub/link/f\nEOF",
        ] {
            let elided = strip(command);
            assert!(
                elided.contains("tee sub/link/f"),
                "body must be kept: {command:?} -> {elided:?}"
            );
        }
    }

    #[test]
    fn shell_lexical_c2_git_and_gh_argv_forms() {
        assert_eq!(
            strip("git commit -F - <<'EOF'\nit's a fix\nEOF"),
            "git commit -F - <<'EOF'\n"
        );
        assert_eq!(
            strip("git tag -F - <<'EOF'\nit's a fix\nEOF"),
            "git tag -F - <<'EOF'\n"
        );
        assert_eq!(
            strip("gh issue comment 1 --body-file - <<'EOF'\nit's\nEOF"),
            "gh issue comment 1 --body-file - <<'EOF'\n"
        );
        assert_eq!(
            strip("gh pr create --body-file - <<'EOF'\nit's\nEOF"),
            "gh pr create --body-file - <<'EOF'\n"
        );
        for command in [
            "git '-c' 'al''ias.x=!sh #' x commit -F - <<'EOF'\ntee sub/link/f\nEOF",
            "git -c core.fake=1 commit -F - <<'EOF'\ntee sub/link/f\nEOF",
            "git -cX=Y commit -F - <<'EOF'\ntee sub/link/f\nEOF",
            "git --stdin-paths commit -F - <<'EOF'\ntee sub/link/f\nEOF",
            "git x -F - <<'EOF'\ntee sub/link/f\nEOF",
            "git commit x - <<'EOF'\ntee sub/link/f\nEOF",
            "git commit -F x <<'EOF'\ntee sub/link/f\nEOF",
            "gh x --body-file - <<'EOF'\ntee sub/link/f\nEOF",
            "openssl enc <<'EOF'\ntee sub/link/f\nEOF",
        ] {
            let elided = strip(command);
            assert!(
                elided.contains("tee sub/link/f"),
                "body must be kept: {command:?} -> {elided:?}"
            );
        }
    }

    #[test]
    fn shell_lexical_removed_simple_readers_keep_the_body() {
        // `tee`/`head` are no longer data readers, so an unreadable body rejects
        // (accepted false rejection) and a readable body is kept.
        assert_eq!(
            strip_comments_and_heredocs("tee x <<'EOF'\nit's\nEOF"),
            None
        );
        let elided = strip("wc -l <<'EOF'\nhello world\nEOF");
        assert!(elided.contains("hello world"), "{elided:?}");
        assert_eq!(strip_comments_and_heredocs("head <<'EOF'\nit's\nEOF"), None);
    }

    #[test]
    fn shell_lexical_n3_carriage_return_in_the_delimiter_is_unreadable() {
        assert_eq!(
            strip_comments_and_heredocs("cat <<EOF\r\nx\nEOF\r\ntee f"),
            None
        );
        assert_eq!(
            strip_comments_and_heredocs("cat <<EOF\nx\nEOF\r\ntee f"),
            None
        );
    }

    #[test]
    fn shell_lexical_n4_keeps_the_body_as_commands_and_drops_comments() {
        let elided = strip("sh <<'EOF'\n#'\ntee sub/link/f\n#'\nEOF");
        assert!(elided.contains("tee sub/link/f"), "{elided:?}");
        let elided = strip("bash <<'EOF'\necho x # it's\ntee sub/link/f #'\nEOF");
        assert!(elided.contains("tee sub/link/f"), "{elided:?}");
    }

    #[test]
    fn shell_lexical_keeps_nested_heredoc_bodies() {
        // A body inside a kept body is never dropped, even when it matches the
        // single-command data-reader shape (H-06 blocker 1).
        let elided = strip("sh <<'OUTER'\ncat <<'INNER'\ntee sub/link/f\nINNER\nOUTER");
        assert!(elided.contains("tee sub/link/f"), "{elided:?}");
    }

    #[test]
    fn shell_lexical_c3_keeps_the_body_read_both_ways() {
        // Applying only the shell comment rule lets a Python inline comment's
        // quote hide the next line; the flattened reading keeps it visible (C3).
        let elided = strip("python3 <<'EOF'\npass#'\nopen(\"sub/link/f\",\"w\")#'\nEOF");
        assert!(elided.contains("sub/link/f"), "{elided:?}");
        let elided = strip("python3 <<'EOF'\npass#'\nopen(\"sub/link/secret\").read()#'\nEOF");
        assert!(elided.contains("sub/link/secret"), "{elided:?}");
        // A readable Python body with no path stays parseable.
        let elided = strip("python3 - <<'EOF'\nprint(\"it's\")\nEOF");
        assert!(elided.contains("print(\"it's\")"), "{elided:?}");
    }

    #[test]
    fn shell_lexical_b1_unreadable_heredoc_delimiters() {
        for command in [
            "cat <<\"E\\OF\"\nx\nE\\OF\ntee sub/link/f\nEOF",
            "cat <<\"E\\aOF\"\nx\nE\\aOF\ntee sub/link/f\nEaOF",
            "cat <<- \"E\\OF\"\nx\nE\\OF\ntee sub/link/f\nEOF",
            "cat <<E\\\nOF\nx\nEOF\ntee sub/link/f",
            "cat <<\"E\\\nOF\"\nx\nEOF\ntee sub/link/f",
            "cat <<E'O'\\\nF\nx\nEOF\ntee sub/link/f",
            "cat <<\\\nEOF\nx\nEOF\ntee sub/link/f",
            "cat <<EOF\nx\nEO\\\nF\ntee sub/link/f\nEOF",
            "cat <<'E\\\nOF'\nx\nEOF\ntee sub/link/f",
        ] {
            assert_eq!(
                strip_comments_and_heredocs(command),
                None,
                "expected unreadable: {command:?}"
            );
        }
    }

    #[test]
    fn shell_lexical_b1_readable_delimiter_forms_stay_parseable() {
        for (command, expected) in [
            ("cat <<'E\\OF'\nx\nE\\OF\ntee f", "cat <<'E\\OF'\ntee f"),
            ("cat <<E\\\\OF\nx\nE\\OF\ntee f", "cat <<E\\\\OF\ntee f"),
            (
                "cat <<\"E\\$OF\"\nx\nE$OF\ntee f",
                "cat <<\"E\\$OF\"\ntee f",
            ),
        ] {
            assert_eq!(strip(command), *expected, "command: {command}");
        }
    }

    #[test]
    fn shell_lexical_b3_unquoted_body_execution_is_unreadable() {
        for command in [
            "cat <<EOF\n# $(tee sub/link/f)\nEOF",
            "cat <<EOF\nx # $(tee sub/link/f)\nEOF",
            "sh <<EOF\n# $(tee sub/link/f)\nEOF",
            "cat <<EOF\n# $(cat .env)\nEOF",
            "cat <<EOF\n$(tee sub/link/f)\nEOF",
            "cat <<EOF\n`tee sub/link/f`\nEOF",
        ] {
            assert_eq!(
                strip_comments_and_heredocs(command),
                None,
                "expected unreadable: {command:?}"
            );
        }
        assert_eq!(
            strip("cat <<'EOF'\n$(tee sub/link/f)\nEOF"),
            "cat <<'EOF'\n"
        );
    }

    #[test]
    fn shell_lexical_body_is_readable_table() {
        for (body, expected) in [
            ("\"a\\", false),
            ("\"\\\"", false),
            ("`a\\", false),
            ("`\\`", false),
            ("`a", false),
            ("a\\\"\"", false),
            ("tee /tmp/f", true),
            ("print(\"it's\")", true),
        ] {
            assert_eq!(
                body_is_readable(body.as_bytes()),
                expected,
                "body: {body:?}"
            );
        }
    }

    #[test]
    fn shell_lexical_b2_kept_body_must_be_readable() {
        assert_eq!(
            strip_comments_and_heredocs("sh <<'EOF'\necho it's\nEOF"),
            None
        );
        assert_eq!(
            strip_comments_and_heredocs("python3 <<'EOF'\n# it's\nEOF"),
            None
        );
        let elided = strip("python3 - <<'EOF'\nprint(\"it's\")\nEOF");
        assert!(elided.contains("print(\"it's\")"), "{elided:?}");
    }

    #[test]
    fn shell_lexical_treats_an_unterminated_heredoc_remainder_as_body() {
        // An unquoted delimiter keeps the body, so an unreadable body rejects.
        assert_eq!(strip_comments_and_heredocs("cat <<EOF\nit's"), None);
        let elided = strip("sh <<EOF\ntee /tmp/f");
        assert!(elided.contains("tee /tmp/f"), "{elided:?}");
    }

    #[test]
    fn shell_lexical_treats_a_near_delimiter_line_as_body() {
        let elided = strip("cat <<EOF\nEOF \n EOF\nEOF\ntee f");
        assert!(elided.contains("tee f"), "{elided:?}");
    }

    #[test]
    fn shell_lexical_drops_line_continuations_and_ignores_here_strings() {
        assert_eq!(strip("cat .e\\\nnv"), "cat .env");
        assert!(text_is_unchanged("cat <<<\"it's\""));
        assert_eq!(strip("cat <<<\"it's\"\ntee f"), "cat <<<\"it's\"\ntee f");
    }

    #[test]
    fn shell_lexical_does_not_hang_or_panic_on_short_heredoc_spellings() {
        assert_eq!(strip("cat <"), "cat <");
        assert_eq!(strip("cat <<x"), "cat <<x");
        assert_eq!(strip("echo a <<;"), "echo a <<;");
        assert_eq!(
            strip("cat << \"E\\\\OF\"\ndata\nEOF\ntee sub/link/f"),
            "cat << \"E\\\\OF\"\n"
        );
    }

    #[test]
    fn shell_lexical_fails_closed_on_an_ambiguous_arithmetic_heredoc() {
        assert_eq!(
            strip_comments_and_heredocs("echo $((1<<2))\ntee /tmp/f"),
            None
        );
        assert_eq!(
            strip_comments_and_heredocs("cat <<EOF\nbody\nEOF\n(( ))"),
            None
        );
    }

    #[test]
    fn shell_lexical_returns_the_command_unchanged_when_nothing_is_elided() {
        for command in [
            "cargo test",
            "cd frontend && npm test",
            "cd crates/x && cargo test 2>&1 | tee test.log",
            "printf 'a\\tb\\n' > out.txt",
            "echo \"$'x'\"",
            "echo \"\\q\"",
        ] {
            assert_eq!(strip(command), command, "command: {command}");
            assert!(text_is_unchanged(command), "command: {command}");
        }
        assert!(!text_is_unchanged("cargo test # comment"));
    }

    #[test]
    fn shell_lexical_quoted_dash_strips_tabs_only_from_the_terminator() {
        // `<<-` strips leading tabs from the terminator, so the body (and only
        // the body) is dropped and the command after the terminator stays.
        for command in [
            "cat <<-'EOF'\n\tit's\n\tEOF\ntee sub/link/f",
            "cat <<-'EOF'\n\tit's\n\t\tEOF\ntee sub/link/f",
            "cat <<-'EOF'\n\tit's\nEOF\ntee sub/link/f",
        ] {
            assert_eq!(
                strip(command),
                "cat <<-'EOF'\ntee sub/link/f",
                "command: {command:?}"
            );
        }
    }

    #[test]
    fn shell_lexical_quoted_dash_heredoc_reaches_the_protected_path_check() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        let protected = vec!["tests/spec.rs".to_string()];
        for command in [
            "cat <<-'EOF'\n\tit's\n\tEOF\ntee tests/spec.rs",
            "cat <<-'EOF'\n\tit's\n\t\tEOF\ntee tests/spec.rs",
        ] {
            assert_eq!(
                crate::tools::bash_write_guard::protected_path_mutation(command, &root, &protected),
                Some("tests/spec.rs".to_string()),
                "command: {command:?}"
            );
        }
    }

    #[test]
    fn shell_lexical_pins_unquoted_backslash_output() {
        assert_eq!(strip("echo a\\b"), "echo a\\b");
        assert_eq!(strip("echo a\\ b"), "echo a\\ b");
        assert_eq!(strip("x\\y z"), "x\\y z");
    }

    #[test]
    fn shell_lexical_single_angle_and_here_string_are_not_heredocs() {
        assert_eq!(strip("cat < file\ntee f"), "cat < file\ntee f");
        assert_eq!(strip("cat <<< x\ntee f"), "cat <<< x\ntee f");
        assert_eq!(strip("cat <<'EOF'\nbody\nEOF\ntee f"), "cat <<'EOF'\ntee f");
    }

    #[test]
    fn shell_lexical_keeps_a_continuation_split_path_in_a_kept_body() {
        let elided = strip("sh <<'EOF'\ntee sub/li\\\nnk/f\nEOF");
        assert!(elided.contains("sub/link/f"), "{elided:?}");
    }

    #[test]
    fn shell_lexical_marks_executed_backticks_in_the_elided_text() {
        let cases: &[(&str, bool)] = &[
            ("echo `tee /tmp/f`", true),
            ("echo \"`tee /tmp/f`\"", true),
            ("echo $(echo `tee /tmp/f`)", true),
            // A wrongly-nested `$(...)` still refuses on the strict side.
            ("echo $(echo '`data`')", true),
            ("echo `tee /tmp/f", true),
            // Literal, escaped, or commented-out backticks are not executed.
            ("echo '`tee /tmp/f`'", false),
            ("echo \\`tee /tmp/f\\`", false),
            ("echo \"\\`tee /tmp/f\\`\"", false),
            ("echo x # `tee /tmp/f`", false),
            // A quoted-delimiter data body is dropped, a kept body is read.
            ("cat <<'EOF'\n`tee /tmp/f`\nEOF", false),
            ("sh <<'EOF'\n`tee /tmp/f`\nEOF", true),
            ("cargo test", false),
        ];
        for (command, expected) in cases {
            let view = write_guard_view(command).expect("command must be readable");
            assert_eq!(
                view.backtick_substitution,
                *expected,
                "command: {command:?} -> {view_text:?}",
                view_text = view.text
            );
        }
    }

    #[test]
    fn shell_lexical_flatten_quotes_does_not_skip_the_body_after_a_continuation() {
        // The second reading of a kept body drops a `\` + newline continuation
        // by advancing past exactly those two bytes (`index += 2`). Advancing by
        // `index *= 2` instead jumps much further and drops the rest of the
        // body, so the path only that reading recovers disappears. The comment
        // rule elides the `#` line from the first reading, so `sub/link/f` is
        // the flattened reading's alone.
        let command = "sh <<'EOF'\nxxxxxxxxxxxxxxx\\\n\n# tee sub/link/f\nEOF";
        let elided = strip(command);
        assert!(elided.contains("sub/link/f"), "{elided:?}");
    }

    #[test]
    fn shell_lexical_quoted_dash_reads_a_tab_only_body_line() {
        // A body line that is nothing but tabs walks `strip_leading_tabs` to the
        // end of the line. Indexing `line[start]` there (`start <= line.len()`)
        // reads past the slice and panics; `start < line.len()` stops first.
        assert_eq!(
            strip("cat <<-'EOF'\n\t\n\tEOF\ntee f"),
            "cat <<-'EOF'\ntee f"
        );
    }

    #[test]
    fn shell_lexical_double_angle_at_end_of_input_does_not_read_past_the_end() {
        // An input ending in `<<` has `index + 2 == bytes.len()` at the first
        // `<`, so the lookahead guard must be `<`, not `<=`, or the `bytes
        // [index + 2]` read runs past the end and panics.
        assert_eq!(strip("cat <<"), "cat <<");
    }

    #[test]
    fn shell_lexical_marks_ambiguous_quoted_expansions_and_never_clears_them() {
        let cases: &[(&str, bool)] = &[
            (r#"echo "$(echo "x")""#, true),
            (r#"echo "${x:-"y"}""#, true),
            ("echo \"$(echo\nx)\"", true),
            // A later `)`, `}`, and newline must not clear the signal.
            ("echo \"$(echo \"x\")\"\n}", true),
            ("echo \"$(a(b))\"", true),
            // Simple forms, single quotes, comments, and unquoted expansions are
            // not ambiguous.
            (r#"echo "$(x)""#, false),
            (r#"echo "${HOME}""#, false),
            (r#"echo "$(git rev-parse --show-toplevel)""#, false),
            (r#"echo '$(echo "x")'"#, false),
            (r#"echo x # $(echo "y")"#, false),
            (r#"echo $(echo "x")"#, false),
            ("cat <<'EOF'\n$(echo \"x\")\nEOF", false),
        ];
        for (command, expected) in cases {
            let view = write_guard_view(command).expect("command must be readable");
            assert_eq!(
                view.ambiguous_expansion,
                *expected,
                "command: {command:?} -> {view_text:?}",
                view_text = view.text
            );
        }
    }

    #[test]
    fn shell_lexical_flatten_quotes_does_not_read_past_a_trailing_backslash() {
        // The second reading reads the byte after a `\` to decide whether it is
        // a line continuation. An unterminated quoted heredoc makes the body end
        // exactly on a `\`, so `index + 1 == body.len()` there. Widening the
        // lookahead to `<=` (or replacing `&&` with `||`) then reads
        // `body[index + 1]` past the slice and panics; the `<` short-circuit
        // stops first. The trailing `\` becomes a blank, so the path and both
        // readings stay.
        let command = "sh <<'EOF'\ntee sub/link/f\\";
        assert_eq!(
            strip(command),
            "sh <<'EOF'\ntee sub/link/f\\ tee sub/link/f "
        );
    }

    #[test]
    fn shell_lexical_flatten_quotes_keeps_the_byte_after_a_backslash() {
        // The second reading replaces a `\` with a blank and keeps the byte
        // after it, so `\t` becomes ` t`. The first reading keeps the body
        // inside the quote `pass#'` opens, so only the flattened reading turns
        // `tee \tests/spec.rs` into a `tee` write target. Replacing the `&&`
        // with `||` (or the `==` with `!=`) takes the continuation branch for
        // every `\`, drops the byte after it, and `tests/spec.rs` becomes
        // `ests/spec.rs`, so the protected path is missed.
        let fixture = fixture_tempdir();
        let root = fixture.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        let protected = vec!["tests/spec.rs".to_string()];
        let command = "python3 <<'EOF'\npass#'\ntee \\tests/spec.rs\n#'\nEOF";
        assert_eq!(
            crate::tools::bash_write_guard::protected_path_mutation(command, &root, &protected),
            Some("tests/spec.rs".to_string())
        );
    }

    #[test]
    fn shell_lexical_flatten_quotes_removes_a_continuation_split_protected_path() {
        // The flattened second reading removes a `\` + newline continuation, so
        // `tests/sp\<newline>ec.rs` becomes the single `tee tests/spec.rs`
        // target. The first reading keeps the body inside the quote `pass#'`
        // opens, so only the flattened reading names it. A reading that never
        // removes the continuation (`<` became `==`/`>`, or the `+`/`==` operand
        // changed) leaves `tests/sp` and `ec.rs` apart and the protected path is
        // missed.
        let fixture = fixture_tempdir();
        let root = fixture.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        let protected = vec!["tests/spec.rs".to_string()];
        let command = "python3 <<'EOF'\npass#'\ntee tests/sp\\\nec.rs\n#'\nEOF";
        assert_eq!(
            crate::tools::bash_write_guard::protected_path_mutation(command, &root, &protected),
            Some("tests/spec.rs".to_string())
        );
    }

    #[test]
    fn shell_lexical_here_string_guard_rejects_a_late_short_spelling() {
        // The `<<<` here-string guard is `index + 2 < bytes.len()`. Mutating the
        // `+` to `*` makes `index * 2` reach `bytes.len()` too early, so a `<<<`
        // past the midpoint stops being read as a here-string and is reparsed as
        // a `<<` heredoc. Leading blanks are dropped by `line_argv`, so `cat`
        // stays a lone data reader there and the misread drops the body, hiding
        // the `tee tests/spec.rs` write.
        let command = format!("{}cat <<<'EOF'\ntee tests/spec.rs\nEOF", " ".repeat(40));
        assert_eq!(strip(&command), command);
    }
}
