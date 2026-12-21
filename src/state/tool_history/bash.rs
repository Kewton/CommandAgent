//! History policy for `Bash` results (Issue #916).
//!
//! A Bash result is the model's only view of a command's diagnostics: the
//! last exception of a traceback, stderr printed after a long stdout, or the
//! indentation of a file printed with `cat`. The result keeps its line breaks
//! and its whitespace up to [`BASH_HISTORY_MAX_BYTES`], truncation notice
//! included.
//!
//! The policy only decides which text the model sees. It never adds a line,
//! never changes the outcome, status or stream labels the formatter wrote, and
//! is not consulted by any status, verification or evidence decision; those
//! read the raw tool result before it reaches the history.

use crate::sensitive_data::{active_marker, scrub_active};

mod saved_output;

use saved_output::{
    GuidanceEntry, HistoryView, ParsedMarker, Stream, parse_markers, render_guidance_line,
    select_entries,
};

/// Upper bound, in UTF-8 bytes, of a stored `Bash` result including the
/// truncation notice.
pub(crate) const BASH_HISTORY_MAX_BYTES: usize = 4_000;

/// Upper bound, in UTF-8 bytes, of the formatter's metadata lines plus the
/// truncation notice when a structured result is cut.
const METADATA_MAX_BYTES: usize = 768;

pub(crate) const BASH_TRUNCATION_NOTICE: &str =
    "[commandagent: bash result truncated in history at 4000 bytes]";

/// The metadata lines `tools::bash::format_outcome` writes, in order, before
/// the `stdout:` heading.
const METADATA_PREFIXES: [&str; 4] = ["outcome: ", "status: ", "elapsed_ms: ", "summary: "];
const STDOUT_HEADING: &str = "stdout:\n";
const STDERR_SEPARATOR: &str = "\nstderr:\n";
/// The home-directory prefixes whose user name is redacted.
const HOME_PREFIXES: [&str; 2] = ["/Users/", "/home/"];

/// Bounded, line-preserving history content for a `Bash` result.
///
/// The complete value is scrubbed first and only then cut, so a secret that
/// straddles a cut is already replaced. The cut text is scrubbed once more as
/// a whole and the budget re-checked. Applying this to its own output returns
/// the same text.
pub(crate) fn bash_history_content(content: &str) -> String {
    let scrubbed = scrub_preserving_layout(content);
    if scrubbed.len() <= BASH_HISTORY_MAX_BYTES {
        return scrubbed;
    }
    let notice = scrub_preserving_layout(BASH_TRUNCATION_NOTICE);
    let sections = formatted_sections(&scrubbed);
    let markers = parse_markers(content);
    let (entries, reservation) = if markers.is_empty() {
        (Vec::new(), 0)
    } else {
        select_entries(markers, &scrub_preserving_layout)
    };
    let orig_sections = formatted_sections(content);
    let (stdout_len_changed, stderr_len_changed) = match (&orig_sections, &sections) {
        (Some(orig), Some(scrubbed_sections)) => (
            orig.stdout.len() != scrubbed_sections.stdout.len(),
            orig.stderr.len() != scrubbed_sections.stderr.len(),
        ),
        _ => (true, true),
    };
    let mut budget = BASH_HISTORY_MAX_BYTES;
    loop {
        let cut = match &sections {
            Some(sections) => cut_sections(
                sections,
                &notice,
                budget,
                reservation,
                &entries,
                stdout_len_changed,
                stderr_len_changed,
            ),
            None => cut_whole(
                &scrubbed,
                content.len(),
                &notice,
                budget,
                reservation,
                &entries,
            ),
        };
        let candidate = scrub_preserving_layout(&cut);
        if candidate.len() <= BASH_HISTORY_MAX_BYTES {
            return candidate;
        }
        // A replacement in the second scrub changed the length; shrink and
        // cut again. The budget strictly decreases, so this ends.
        let excess = candidate.len() - BASH_HISTORY_MAX_BYTES;
        if budget <= notice.len() + excess {
            return notice;
        }
        budget -= excess;
    }
}

/// The same scrub as `eval_events::scrub_sensitive_text` (active secrets, then
/// secret-like tokens, then home paths) except that whitespace is kept as is,
/// so indentation and blank lines survive. A secret-like token is replaced
/// whole by the run's marker.
fn scrub_preserving_layout(value: &str) -> String {
    let scrubbed = scrub_active(value);
    let marker = active_marker();
    let mut out = String::with_capacity(scrubbed.len());
    let mut token_start: Option<usize> = None;
    for (index, ch) in scrubbed.char_indices() {
        if ch.is_whitespace() {
            if let Some(start) = token_start.take() {
                push_token(&mut out, &scrubbed[start..index], &marker);
            }
            out.push(ch);
        } else if token_start.is_none() {
            token_start = Some(index);
        }
    }
    if let Some(start) = token_start {
        push_token(&mut out, &scrubbed[start..], &marker);
    }
    redact_home_paths(&out)
}

fn push_token(out: &mut String, token: &str, marker: &str) {
    if token.starts_with("sk-")
        || token.starts_with("AIza")
        || token.to_ascii_lowercase().contains("api_key")
    {
        out.push_str(marker);
    } else {
        out.push_str(token);
    }
}

/// The user name in `/Users/<name>/` and `/home/<name>/`, as event snippets
/// redact it.
fn redact_home_paths(value: &str) -> String {
    let mut out = value.to_string();
    for prefix in HOME_PREFIXES {
        let mut search_from = 0usize;
        while let Some(relative_start) = out[search_from..].find(prefix) {
            let name_start = search_from + relative_start + prefix.len();
            let Some(rest_end) = out[name_start..].find('/') else {
                break;
            };
            let name_end = name_start + rest_end;
            if &out[name_start..name_end] != "<user>" {
                out.replace_range(name_start..name_end, "<user>");
            }
            search_from = name_start + "<user>".len();
        }
    }
    out
}

/// The parts of a result written by `tools::bash::format_outcome`.
#[derive(Debug, PartialEq, Eq)]
struct Sections<'a> {
    metadata: &'a str,
    stdout: &'a str,
    stderr: &'a str,
}

/// Splits a result only when it has exactly the formatter's shape: the four
/// metadata lines in order, the `stdout:` heading, and one `stderr:` heading.
/// Anything else (a split run's combined result, an error feedback, a
/// flattened legacy snippet, or a stream that itself prints a `stderr:`
/// heading) is not guessed at and returns `None`.
fn formatted_sections(text: &str) -> Option<Sections<'_>> {
    let mut end = 0usize;
    for prefix in METADATA_PREFIXES {
        let rest = &text[end..];
        if !rest.starts_with(prefix) {
            return None;
        }
        end += rest.find('\n')? + 1;
    }
    let metadata = &text[..end - 1];
    let body = text[end..].strip_prefix(STDOUT_HEADING)?;
    let separator = body.find(STDERR_SEPARATOR)?;
    // A second heading, overlapping or not, makes the boundary ambiguous.
    if body[separator + 1..].contains(STDERR_SEPARATOR) {
        return None;
    }
    Some(Sections {
        metadata,
        stdout: &body[..separator],
        stderr: &body[separator + STDERR_SEPARATOR.len()..],
    })
}

struct CutStream<'a> {
    text: String,
    source: &'a str,
    head: &'a str,
    tail: &'a str,
    cut: bool,
}

/// Metadata (bounded), then each stream as head and tail, then the notice.
/// The streams share the rest equally; a stream that needs less leaves the
/// remainder to the other.
fn cut_sections(
    sections: &Sections<'_>,
    notice: &str,
    budget: usize,
    reservation: usize,
    entries: &[GuidanceEntry],
    stdout_len_changed: bool,
    stderr_len_changed: bool,
) -> String {
    let metadata_cap = METADATA_MAX_BYTES.saturating_sub(notice.len() + 1);
    let metadata = cut_head(sections.metadata, metadata_cap);
    let fixed = metadata.len()
        + 1
        + STDOUT_HEADING.len()
        + STDERR_SEPARATOR.len()
        + 1
        + notice.len()
        + reservation;
    let available = budget.saturating_sub(fixed);
    let half = available / 2;
    let (stdout_share, stderr_share) = if sections.stdout.len() <= half {
        let stdout = sections.stdout.len();
        (stdout, available - stdout)
    } else if sections.stderr.len() <= available - half {
        let stderr = sections.stderr.len();
        (available - stderr, stderr)
    } else {
        (half, available - half)
    };
    let stdout_cut = cut_stream(sections.stdout, stdout_share, "stdout");
    let stderr_cut = cut_stream(sections.stderr, stderr_share, "stderr");
    let mut guidance_lines = Vec::new();
    for entry in entries {
        let (cut, length_changed) = match entry.marker.stream {
            Stream::Stdout => (&stdout_cut, stdout_len_changed),
            Stream::Stderr => (&stderr_cut, stderr_len_changed),
        };
        if !cut.cut {
            continue;
        }
        let view = formatted_view(cut, length_changed);
        guidance_lines.push(render_guidance_line(
            &entry.marker,
            &view,
            entry.path_redacted,
        ));
    }
    let mut out = String::with_capacity(budget);
    out.push_str(metadata);
    out.push('\n');
    out.push_str(STDOUT_HEADING);
    out.push_str(&stdout_cut.text);
    out.push_str(STDERR_SEPARATOR);
    out.push_str(&stderr_cut.text);
    out.push('\n');
    for line in &guidance_lines {
        out.push_str(line);
        out.push('\n');
    }
    out.push_str(notice);
    out
}

fn formatted_view<'a>(cut: &CutStream<'a>, length_changed: bool) -> HistoryView<'a> {
    if !cut.cut {
        return HistoryView {
            head: "",
            tail: "",
            head_ends_at_newline: false,
            tail_starts_line: false,
            length_changed,
        };
    }
    HistoryView {
        head: cut.head,
        tail: cut.tail,
        head_ends_at_newline: !cut.head.is_empty()
            && cut.source.as_bytes().get(cut.head.len()) == Some(&b'\n'),
        tail_starts_line: tail_starts_line_in(cut.source, cut.tail),
        length_changed,
    }
}

fn tail_starts_line_in(source: &str, tail: &str) -> bool {
    if tail.is_empty() {
        return false;
    }
    let start = source.len().saturating_sub(tail.len());
    start == 0 || source.as_bytes()[start - 1] == b'\n'
}

/// Head and tail of a text whose shape is not recognised, then the notice.
fn cut_whole(
    text: &str,
    content_len: usize,
    notice: &str,
    budget: usize,
    reservation: usize,
    entries: &[GuidanceEntry],
) -> String {
    let available = budget.saturating_sub(notice.len() + 1 + reservation);
    let cut = cut_stream(text, available, "output");
    let mut guidance_lines = Vec::new();
    if cut.cut {
        let mut search_from = 0usize;
        for entry in entries {
            let (view, next_from) = whole_view(
                &entry.marker,
                text,
                content_len,
                cut.head,
                cut.tail,
                search_from,
            );
            search_from = next_from;
            guidance_lines.push(render_guidance_line(
                &entry.marker,
                &view,
                entry.path_redacted,
            ));
        }
    }
    let mut out = String::with_capacity(budget);
    out.push_str(&cut.text);
    out.push('\n');
    for line in &guidance_lines {
        out.push_str(line);
        out.push('\n');
    }
    out.push_str(notice);
    out
}

fn whole_view<'a>(
    marker: &ParsedMarker,
    text: &'a str,
    content_len: usize,
    head: &'a str,
    tail: &'a str,
    search_from: usize,
) -> (HistoryView<'a>, usize) {
    let fallback = HistoryView {
        head: "",
        tail: "",
        head_ends_at_newline: false,
        tail_starts_line: false,
        length_changed: true,
    };
    let Some(pos) = find_base_marker_line(text, &marker.base_marker, search_from) else {
        return (fallback, search_from);
    };
    let next_from = pos + marker.base_marker.len();
    let Some(line_end_rel) = text[pos..].find('\n') else {
        return (fallback, next_from);
    };
    let line_end = pos + line_end_rel;
    let Some((heading_end, _stream)) =
        saved_output::heading_position(text, pos, marker.numbers.head_len)
    else {
        return (fallback, next_from);
    };
    let tail_start = line_end + 1;
    let Some(tail_end) = tail_start.checked_add(marker.numbers.tail_len) else {
        return (fallback, next_from);
    };
    if tail_end > text.len() {
        return (fallback, next_from);
    }
    let stream_head_end = heading_end
        .saturating_add(marker.numbers.head_len)
        .min(tail_end);
    let visible_head = if head.len() > heading_end {
        let end = head.len().min(stream_head_end);
        if end > heading_end {
            &text[heading_end..end]
        } else {
            ""
        }
    } else {
        ""
    };
    let retained_tail_start = text.len().saturating_sub(tail.len());
    let (visible_tail, tail_start_pos) = if retained_tail_start < tail_end {
        let start = retained_tail_start.max(tail_start);
        (&text[start..tail_end], Some(start))
    } else {
        ("", None)
    };
    let tail_starts_line = match tail_start_pos {
        None => false,
        Some(start) if start == tail_start => {
            tool_tail_starts_line(marker, &text[tail_start..tail_end])
        }
        Some(start) => start > 0 && text.as_bytes()[start - 1] == b'\n',
    };
    let head_ends_at_newline = !visible_head.is_empty()
        && text.as_bytes().get(heading_end + visible_head.len()) == Some(&b'\n');
    let length_changed = content_len != text.len();
    (
        HistoryView {
            head: visible_head,
            tail: visible_tail,
            head_ends_at_newline,
            tail_starts_line,
            length_changed,
        },
        next_from,
    )
}

fn find_base_marker_line(text: &str, base: &str, from: usize) -> Option<usize> {
    let mut search_from = from;
    while search_from < text.len() {
        let relative = text[search_from..].find(base)?;
        let pos = search_from + relative;
        if pos == 0 || text.as_bytes()[pos - 1] == b'\n' {
            return Some(pos);
        }
        search_from = pos + 1;
    }
    None
}

fn tool_tail_starts_line(marker: &ParsedMarker, tail_text: &str) -> bool {
    if !marker.numbers.byte_basis {
        true
    } else {
        let tail_lines = tail_text.lines().count();
        tail_lines
            == marker
                .numbers
                .total_lines
                .saturating_sub(marker.numbers.byte_end_line)
    }
}

/// `text` whole when it fits in `share` bytes; otherwise its first third and
/// last two thirds around an omission line. The tail gets every byte the head
/// leaves, so the final lines are kept first.
fn cut_stream<'a>(text: &'a str, share: usize, label: &str) -> CutStream<'a> {
    if text.len() <= share {
        return CutStream {
            text: text.to_string(),
            source: text,
            head: "",
            tail: "",
            cut: false,
        };
    }
    let reserved = omission_line(text.len(), label).len() + 2;
    if share <= reserved {
        let tail = cut_tail(text, share);
        return CutStream {
            text: tail.to_string(),
            source: text,
            head: "",
            tail,
            cut: true,
        };
    }
    let inner = share - reserved;
    let head = cut_head(text, inner / 3);
    let tail = cut_tail(&text[head.len()..], inner - head.len());
    let omitted = text.len() - head.len() - tail.len();
    CutStream {
        text: format!("{head}\n{}\n{tail}", omission_line(omitted, label)),
        source: text,
        head,
        tail,
        cut: true,
    }
}

fn omission_line(bytes: usize, label: &str) -> String {
    format!("[commandagent: {bytes} bytes of {label} omitted in history]")
}

/// The longest prefix of `text` within `budget` bytes that ends on a char
/// boundary, preferring the end of a whole line when one is near the end.
fn cut_head(text: &str, budget: usize) -> &str {
    let mut end = budget.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let head = &text[..end];
    if end == text.len() {
        return head;
    }
    let mut head = match head.rfind('\n') {
        Some(newline) if newline >= end / 2 => &head[..newline],
        _ => head,
    };
    // A cut inside `/Users/<name>` would let the second scrub look for the
    // name's closing `/` past the cut, across the omission line and stream
    // headings, and replace all of it. Cut before such a path instead.
    while let Some(start) = open_home_path(head) {
        head = &head[..start];
    }
    head
}

/// The start of a home-path prefix in `text` whose name has no closing `/`
/// inside `text`. Only the last occurrence of each prefix can be open.
fn open_home_path(text: &str) -> Option<usize> {
    HOME_PREFIXES
        .iter()
        .filter_map(|prefix| {
            let start = text.rfind(prefix)?;
            (!text[start + prefix.len()..].contains('/')).then_some(start)
        })
        .min()
}

/// The longest suffix of `text` within `budget` bytes that starts on a char
/// boundary, preferring the start of a whole line when one is near the start.
fn cut_tail(text: &str, budget: usize) -> &str {
    let mut start = text.len() - budget.min(text.len());
    while !text.is_char_boundary(start) {
        start += 1;
    }
    let tail = &text[start..];
    if start == 0 {
        return tail;
    }
    match tail.find('\n') {
        Some(newline) if newline < tail.len() / 2 => &tail[newline + 1..],
        _ => tail,
    }
}

#[cfg(test)]
mod tests;
