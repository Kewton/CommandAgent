//! Head + tail excerpting for oversized captured output (Issue #1415).
//!
//! When a stream exceeds its byte cap, keep a leading slice and a trailing
//! slice and replace the omitted middle with one marker line that names the
//! original line range. Failures usually sit at the end of test and CI output,
//! so the tail matters as much as the head.

use std::ops::Range;

use super::floor_char_boundary;
use crate::sensitive_data::active_marker;

/// Structured result of [`head_tail_excerpt_parts`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadTailExcerpt {
    pub text: String,
    /// Byte range of the marker line inside `text` (`None` when not truncated).
    pub marker: Option<Range<usize>>,
    /// Original bytes kept at the head and tail.
    pub head_len: usize,
    pub tail_len: usize,
    /// 1-based omitted line range when the split kept whole lines or reported
    /// a byte gap between lines.
    pub omitted_lines: Option<(usize, usize)>,
    pub omitted_bytes: usize,
    /// Whether the marker came from the byte-basis split.
    pub byte_basis: bool,
}

/// Rounds `index` up to the next UTF-8 character boundary.
fn ceil_char_boundary(value: &str, index: usize) -> usize {
    let mut end = index.min(value.len());
    while end < value.len() && !value.is_char_boundary(end) {
        end += 1;
    }
    end
}

/// 1-based line number of the byte at `index`, counted the same way as
/// `sed -n`.
fn line_number_at(value: &str, index: usize) -> usize {
    value.as_bytes()[..index]
        .iter()
        .filter(|byte| **byte == b'\n')
        .count()
        + 1
}

fn line_marker(
    heading: &str,
    value: &str,
    head_end: usize,
    tail_start: usize,
    head_len: usize,
    tail_len: usize,
    partial: &[(usize, usize, usize, usize)],
) -> String {
    let total_lines = value.lines().count();
    let first = line_number_at(value, head_end);
    let last = line_number_at(value, tail_start.saturating_sub(1));
    let omitted_lines = last.saturating_sub(first) + 1;
    let omitted_bytes = tail_start - head_end;
    let mut marker = format!(
        "[commandagent: {heading}: omitted lines {first}-{last} ({omitted_lines} lines, {omitted_bytes} bytes) of {total_lines}"
    );
    for &(line, first_bytes, last_bytes, line_bytes) in partial {
        let omitted = line_bytes
            .saturating_sub(first_bytes)
            .saturating_sub(last_bytes);
        marker.push_str(&format!(
            "; line {line}: kept first {first_bytes} and last {last_bytes} bytes, omitted {omitted} bytes"
        ));
    }
    marker.push_str(&format!(
        "; kept first {head_len} and last {tail_len} bytes]"
    ));
    marker
}

fn byte_marker(heading: &str, value: &str, head_end: usize, tail_start: usize) -> String {
    let start_line = line_number_at(value, head_end);
    let end_line = line_number_at(value, tail_start - 1);
    let total_lines = value.lines().count();
    let head_len = head_end;
    let tail_len = value.len() - tail_start;
    let lines = if start_line == end_line {
        format!("on line {start_line} of {total_lines}")
    } else {
        format!("on lines {start_line}-{end_line} of {total_lines}")
    };
    format!(
        "[commandagent: {heading}: omitted bytes {}-{} ({} bytes) {lines}; kept first {head_len} and last {tail_len} bytes]",
        head_end + 1,
        tail_start,
        tail_start - head_end,
    )
}

/// The byte range of a redaction marker that `position` falls strictly inside.
fn marker_span_containing(value: &str, marker: &str, position: usize) -> Option<Range<usize>> {
    if marker.is_empty() || position == 0 || position >= value.len() {
        return None;
    }
    for (start, _) in value.match_indices(marker) {
        if start >= position {
            break;
        }
        let end = start + marker.len();
        if position < end {
            return Some(start..end);
        }
    }
    None
}

fn avoid_head_marker_crlf(value: &str, marker: &str, mut end: usize) -> usize {
    loop {
        let before = end;
        if let Some(span) = marker_span_containing(value, marker, end) {
            end = span.start;
        }
        if end > 0
            && value.as_bytes()[end - 1] == b'\r'
            && (end == value.len() || value.as_bytes()[end] == b'\n')
        {
            end -= 1;
        }
        if end == before {
            break;
        }
    }
    end
}

fn avoid_tail_marker_crlf(value: &str, marker: &str, mut start: usize) -> usize {
    loop {
        let before = start;
        if let Some(span) = marker_span_containing(value, marker, start) {
            start = span.end;
        }
        if start > 0
            && start < value.len()
            && value.as_bytes()[start - 1] == b'\r'
            && value.as_bytes()[start] == b'\n'
        {
            start += 1;
        }
        if start == before {
            break;
        }
    }
    start.min(value.len())
}

struct LineSplit {
    head_end: usize,
    tail_start: usize,
    partial: Vec<(usize, usize, usize, usize)>,
}

/// Splits on line boundaries, keeping part of an oversized boundary line at
/// the head and tail. Returns `None` when the line-aligned split is not
/// available and the byte-basis split applies instead.
fn line_split_with_partial(
    value: &str,
    head_budget: usize,
    tail_budget: usize,
    marker: &str,
) -> Option<LineSplit> {
    let head_limit = floor_char_boundary(value, head_budget);
    let head_base = value[..head_limit].rfind('\n')? + 1;
    let boundary = ceil_char_boundary(value, value.len().saturating_sub(tail_budget));
    let tail_base = if boundary > 0 && value.as_bytes()[boundary - 1] == b'\n' {
        boundary
    } else {
        boundary + value[boundary..].find('\n')? + 1
    };
    if !(tail_base < value.len() && head_base < tail_base) {
        return None;
    }
    let head_line_end = value[head_base..]
        .find('\n')
        .map(|offset| head_base + offset)
        .unwrap_or(value.len());
    let head_line_len = head_line_end - head_base;
    let mut head_end = head_base;
    let mut head_partial = false;
    if head_limit > head_base && head_line_len > head_budget {
        let adjusted = avoid_head_marker_crlf(value, marker, head_limit);
        if adjusted > head_base {
            head_end = adjusted;
            head_partial = true;
        }
    }
    let line_end = tail_base - 1;
    let line_start = value[..line_end]
        .rfind('\n')
        .map(|index| index + 1)
        .unwrap_or(0);
    let line_body_end = if line_end > line_start && value.as_bytes()[line_end - 1] == b'\r' {
        line_end - 1
    } else {
        line_end
    };
    let tail_line_len = line_end - line_start;
    let mut tail_start = tail_base;
    let mut tail_partial = false;
    if tail_line_len > tail_budget && boundary < line_body_end {
        let adjusted = avoid_tail_marker_crlf(value, marker, boundary);
        if adjusted < line_body_end {
            tail_start = adjusted;
            tail_partial = true;
        }
    }
    let mut partial = Vec::new();
    let head_line_number = if head_partial {
        line_number_at(value, head_end)
    } else {
        0
    };
    let tail_line_number = if tail_partial {
        line_number_at(value, tail_start)
    } else {
        0
    };
    if head_partial && tail_partial && head_line_number == tail_line_number {
        let first_bytes = head_end - head_base;
        let last_bytes = line_end - tail_start;
        partial.push((head_line_number, first_bytes, last_bytes, head_line_len));
    } else {
        if head_partial {
            let first_bytes = head_end - head_base;
            partial.push((head_line_number, first_bytes, 0, head_line_len));
        }
        if tail_partial {
            let tail_line_start = value[..tail_start]
                .rfind('\n')
                .map(|index| index + 1)
                .unwrap_or(0);
            let tail_line_end = value[tail_start..]
                .find('\n')
                .map(|offset| tail_start + offset)
                .unwrap_or(value.len());
            let last_bytes = tail_line_end - tail_start;
            let line_bytes = tail_line_end - tail_line_start;
            partial.push((tail_line_number, 0, last_bytes, line_bytes));
        }
    }
    Some(LineSplit {
        head_end,
        tail_start,
        partial,
    })
}

fn assemble_with_marker(
    value: &str,
    head_end: usize,
    tail_start: usize,
    marker: &str,
) -> (String, Range<usize>) {
    let mut out = String::with_capacity(head_end + marker.len() + 2 + (value.len() - tail_start));
    out.push_str(&value[..head_end]);
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    let marker_start = out.len();
    out.push_str(marker);
    let marker_end = out.len();
    out.push('\n');
    out.push_str(&value[tail_start..]);
    (out, marker_start..marker_end)
}

impl HeadTailExcerpt {
    /// Like [`head_tail_excerpt_parts`], using `marker` to avoid cutting
    /// inside a redaction marker.
    pub fn parts_with_marker(
        value: &str,
        max: usize,
        head_budget: usize,
        heading: &str,
        marker: &str,
    ) -> HeadTailExcerpt {
        if value.len() <= max {
            return HeadTailExcerpt {
                text: value.to_string(),
                marker: None,
                head_len: value.len(),
                tail_len: 0,
                omitted_lines: None,
                omitted_bytes: 0,
                byte_basis: false,
            };
        }
        let head_budget = head_budget.min(max);
        let tail_budget = max - head_budget;
        if let Some(split) = line_split_with_partial(value, head_budget, tail_budget, marker) {
            let head_end = split.head_end;
            let tail_start = split.tail_start;
            let head_len = head_end;
            let tail_len = value.len() - tail_start;
            let omitted_bytes = tail_start - head_end;
            let first = line_number_at(value, head_end);
            let last = line_number_at(value, tail_start.saturating_sub(1));
            let marker_text = line_marker(
                heading,
                value,
                head_end,
                tail_start,
                head_len,
                tail_len,
                &split.partial,
            );
            let (text, marker_range) =
                assemble_with_marker(value, head_end, tail_start, &marker_text);
            return HeadTailExcerpt {
                text,
                marker: Some(marker_range),
                head_len,
                tail_len,
                omitted_lines: Some((first, last)),
                omitted_bytes,
                byte_basis: false,
            };
        }
        let original_head_end = floor_char_boundary(value, head_budget);
        let original_tail_start =
            ceil_char_boundary(value, value.len().saturating_sub(tail_budget));
        let head_end = {
            let adjusted = avoid_head_marker_crlf(value, "", original_head_end);
            if adjusted == 0 && original_head_end > 0 {
                original_head_end
            } else {
                adjusted
            }
        };
        let tail_start = {
            let adjusted = avoid_tail_marker_crlf(value, "", original_tail_start);
            if adjusted >= value.len() && original_tail_start < value.len() {
                original_tail_start
            } else {
                adjusted
            }
        };
        let start_line = line_number_at(value, head_end);
        let end_line = line_number_at(value, tail_start - 1);
        let marker_text = byte_marker(heading, value, head_end, tail_start);
        let (text, marker_range) = assemble_with_marker(value, head_end, tail_start, &marker_text);
        HeadTailExcerpt {
            text,
            marker: Some(marker_range),
            head_len: head_end,
            tail_len: value.len() - tail_start,
            omitted_lines: Some((start_line, end_line)),
            omitted_bytes: tail_start - head_end,
            byte_basis: true,
        }
    }

    /// Like [`head_tail_excerpt`], using `marker` to avoid cutting inside a
    /// redaction marker.
    pub fn text_with_marker(
        value: &str,
        max: usize,
        head_budget: usize,
        heading: &str,
        marker: &str,
    ) -> String {
        HeadTailExcerpt::parts_with_marker(value, max, head_budget, heading, marker).text
    }
}

/// Keeps the first `head_budget` bytes and the last `max - head_budget` bytes,
/// joined by one marker line, and returns the marker position and split
/// measurements with the text. Bodies at or below `max` are returned unchanged
/// with no marker.
pub fn head_tail_excerpt_parts(
    value: &str,
    max: usize,
    head_budget: usize,
    heading: &str,
) -> HeadTailExcerpt {
    HeadTailExcerpt::parts_with_marker(value, max, head_budget, heading, &active_marker())
}

/// Keeps the first `head_budget` bytes and the last `max - head_budget` bytes,
/// joined by one marker line. Bodies at or below `max` are returned unchanged.
pub fn head_tail_excerpt(value: &str, max: usize, head_budget: usize, heading: &str) -> String {
    HeadTailExcerpt::text_with_marker(value, max, head_budget, heading, &active_marker())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASH_HEADING: &str = "bash output truncated";

    fn numbered_lines(count: usize) -> String {
        (1..=count)
            .map(|number| format!("line {number}\n"))
            .collect()
    }

    /// Splits an excerpt into its head text, marker line, and tail text.
    fn split_excerpt(excerpt: &str) -> (&str, &str, &str) {
        let start = excerpt.find("[commandagent:").expect("marker line");
        let end = start + excerpt[start..].find('\n').expect("marker newline");
        (&excerpt[..start], &excerpt[start..end], &excerpt[end + 1..])
    }

    fn newlines_before(value: &str, end: usize) -> usize {
        value[..end].bytes().filter(|byte| *byte == b'\n').count()
    }

    /// Checks the line marker against the excerpt's own head and tail text.
    fn assert_line_marker_matches_text(value: &str, max: usize, head: usize) -> String {
        let excerpt = head_tail_excerpt(value, max, head, BASH_HEADING);
        let (head_text, marker, tail_text) = split_excerpt(&excerpt);
        let total_lines = value.lines().count();
        let head_lines = head_text.lines().count();
        let tail_lines = tail_text.lines().count();
        let first = head_lines + 1;
        let last = total_lines - tail_lines;
        let omitted_lines = last - first + 1;
        let omitted_bytes = value.len() - head_text.len() - tail_text.len();
        let expected = format!(
            "[commandagent: {BASH_HEADING}: omitted lines {first}-{last} ({omitted_lines} lines, {omitted_bytes} bytes) of {total_lines}; kept first {} and last {} bytes]",
            head_text.len(),
            tail_text.len()
        );
        assert_eq!(marker, expected, "excerpt:\n{excerpt}");
        assert!(
            head_text.len() + tail_text.len() <= max,
            "kept {} bytes over max {max}",
            head_text.len() + tail_text.len()
        );
        excerpt
    }

    /// Builds the exact expected output for a byte-basis split.
    fn byte_split_expected(
        value: &str,
        head_end: usize,
        tail_start: usize,
        start_line: usize,
        end_line: usize,
    ) -> String {
        let total_lines = value.lines().count();
        let line_range = if start_line == end_line {
            format!("on line {start_line} of {total_lines}")
        } else {
            format!("on lines {start_line}-{end_line} of {total_lines}")
        };
        let marker = format!(
            "[commandagent: {BASH_HEADING}: omitted bytes {}-{} ({} bytes) {line_range}; kept first {head_end} and last {} bytes]",
            head_end + 1,
            tail_start,
            tail_start - head_end,
            value.len() - tail_start
        );
        let mut expected = value[..head_end].to_string();
        if !expected.ends_with('\n') {
            expected.push('\n');
        }
        expected.push_str(&marker);
        expected.push('\n');
        expected.push_str(&value[tail_start..]);
        expected
    }

    #[test]
    fn keeps_head_and_tail_with_line_marker() {
        let value = numbered_lines(4_400);
        let excerpt = assert_line_marker_matches_text(&value, 24_000, 8_000);

        assert!(excerpt.starts_with("line 1\n"), "{excerpt}");
        assert!(excerpt.ends_with("line 4400\n"), "{excerpt}");
        assert!(excerpt.contains("line 500\n"));
        assert!(excerpt.contains("line 4000\n"));
    }

    #[test]
    fn within_limit_is_returned_unchanged() {
        let exact = "a".repeat(100);
        assert_eq!(head_tail_excerpt(&exact, 100, 40, BASH_HEADING), exact);

        let below = "a".repeat(99);
        assert_eq!(head_tail_excerpt(&below, 100, 40, BASH_HEADING), below);

        let one_over = format!("{}\n", "a".repeat(100));
        let excerpt = head_tail_excerpt(&one_over, 100, 40, BASH_HEADING);
        assert_eq!(
            excerpt,
            byte_split_expected(&one_over, 40, 41, 1, 1),
            "{excerpt}"
        );
    }

    #[test]
    fn line_aligned_split_handles_multibyte_lines() {
        let value = "あああ\n".repeat(100);
        assert!(!value.is_char_boundary(52), "the head budget splits a char");
        assert!(
            !value.is_char_boundary(value.len() - (117 - 52)),
            "the tail boundary splits a char"
        );
        let excerpt = assert_line_marker_matches_text(&value, 117, 52);

        assert!(excerpt.starts_with("あああ\n"), "{excerpt}");
        assert!(excerpt.ends_with("あああ\n"), "{excerpt}");
        let (head_text, _, tail_text) = split_excerpt(&excerpt);
        assert_eq!(head_text.len(), 50);
        assert_eq!(tail_text.len(), 60);
    }

    #[test]
    fn byte_split_handles_multibyte_boundaries_on_both_sides() {
        for (ch, repeat, max, head, head_end, tail_start) in [
            ('あ', 2_000usize, 1_001usize, 400usize, 399usize, 5_400usize),
            ('😀', 2_000, 1_001, 398, 396, 7_400),
        ] {
            let value = ch.to_string().repeat(repeat);
            let tail_budget = max - head;
            assert!(
                !value.is_char_boundary(head),
                "{ch}: the head budget splits a char"
            );
            assert!(
                !value.is_char_boundary(value.len() - tail_budget),
                "{ch}: the tail boundary splits a char"
            );
            let excerpt = head_tail_excerpt(&value, max, head, BASH_HEADING);
            assert_eq!(
                excerpt,
                byte_split_expected(&value, head_end, tail_start, 1, 1),
                "{ch}"
            );
            assert!(head_end + (value.len() - tail_start) <= max, "{ch}");
        }
    }

    #[test]
    fn huge_single_line_falls_back_to_byte_split() {
        let value = "x".repeat(50_000);
        let excerpt = head_tail_excerpt(&value, 24_000, 8_000, BASH_HEADING);

        assert_eq!(
            excerpt,
            byte_split_expected(&value, 8_000, 34_000, 1, 1),
            "{excerpt}"
        );
        assert!(excerpt.starts_with(&"x".repeat(100)), "{excerpt}");
        assert!(excerpt.ends_with(&"x".repeat(100)), "{excerpt}");
    }

    /// The head budget sits inside one long first line, so the line-aligned
    /// split fails there while the tail still lands in short lines.
    #[test]
    fn byte_marker_reports_every_omitted_line_below_a_long_head_line() {
        let mut value = format!("{}\n", "x".repeat(10_000));
        for number in 1..=500 {
            value.push_str(&format!("short line {number:04} {}\n", "s".repeat(23)));
        }
        assert!(value.len() > 24_000);
        let head_end = 8_000;
        let tail_start = value.len() - 16_000;
        let start_line = newlines_before(&value, head_end) + 1;
        let end_line = newlines_before(&value, tail_start - 1) + 1;
        assert_eq!(start_line, 1);
        assert!(start_line < end_line, "{start_line} vs {end_line}");

        let excerpt = head_tail_excerpt(&value, 24_000, 8_000, BASH_HEADING);
        assert_eq!(
            excerpt,
            byte_split_expected(&value, head_end, tail_start, start_line, end_line),
            "{excerpt}"
        );
    }

    /// The tail budget sits inside one long last line, so only the tail side
    /// fails the line-aligned split.
    #[test]
    fn byte_marker_reports_every_omitted_line_above_a_long_tail_line() {
        let mut value = String::new();
        for number in 1..=500 {
            value.push_str(&format!("short line {number:04} {}\n", "s".repeat(23)));
        }
        value.push_str(&"y".repeat(20_000));
        assert!(value.len() > 24_000);
        let head_end = 8_000;
        let tail_start = value.len() - 16_000;
        let start_line = newlines_before(&value, head_end) + 1;
        let end_line = newlines_before(&value, tail_start - 1) + 1;
        assert_eq!(end_line, 501);
        assert!(start_line < end_line, "{start_line} vs {end_line}");

        let excerpt = head_tail_excerpt(&value, 24_000, 8_000, BASH_HEADING);
        assert_eq!(
            excerpt,
            byte_split_expected(&value, head_end, tail_start, start_line, end_line),
            "{excerpt}"
        );
    }

    #[test]
    fn tail_start_reuses_a_boundary_that_follows_a_newline() {
        let value: String = (0..100).map(|number| format!("{number:04}\n")).collect();
        let excerpt = head_tail_excerpt(&value, 220, 20, BASH_HEADING);
        let (head_text, _, tail_text) = split_excerpt(&excerpt);

        assert_eq!(head_text.len(), 20);
        assert_eq!(tail_text.len(), 200);
        assert!(head_text.ends_with("0003\n"), "{head_text}");
        assert!(tail_text.starts_with("0060\n"), "{tail_text}");
    }

    #[test]
    fn empty_head_does_not_emit_a_leading_blank_line() {
        let value = "z".repeat(200);
        let excerpt = head_tail_excerpt(&value, 50, 0, BASH_HEADING);

        assert!(excerpt.starts_with("[commandagent:"), "{excerpt}");
        assert!(excerpt.ends_with(&"z".repeat(50)), "{excerpt}");
    }

    #[test]
    fn head_and_tail_never_duplicate_bytes() {
        let mut value = String::from("HEAD\n");
        value.push_str(&"m\n".repeat(20_000));
        value.push_str("TAIL\n");
        let excerpt = head_tail_excerpt(&value, 24_000, 8_000, BASH_HEADING);
        let (head_text, _, tail_text) = split_excerpt(&excerpt);

        assert_eq!(excerpt.matches("HEAD\n").count(), 1, "{excerpt}");
        assert_eq!(excerpt.matches("TAIL\n").count(), 1, "{excerpt}");
        assert!(head_text.len() + tail_text.len() <= 24_000);
    }

    #[test]
    fn parts_report_exact_structured_values_for_line_split() {
        let value = numbered_lines(4_400);
        let parts = head_tail_excerpt_parts(&value, 24_000, 8_000, BASH_HEADING);
        assert_eq!(
            parts.text,
            head_tail_excerpt(&value, 24_000, 8_000, BASH_HEADING)
        );
        let marker = parts.marker.clone().expect("marker range");
        let head_text = &parts.text[..marker.start];
        let marker_text = &parts.text[marker.clone()];
        let tail_text = &parts.text[marker.end + 1..];
        assert_eq!(parts.head_len, head_text.len());
        assert_eq!(parts.tail_len, tail_text.len());
        assert!(parts.head_len + parts.tail_len <= 24_000);
        let total_lines = value.lines().count();
        let head_lines = head_text.lines().count();
        let tail_lines = tail_text.lines().count();
        assert_eq!(
            parts.omitted_lines,
            Some((head_lines + 1, total_lines - tail_lines))
        );
        assert_eq!(
            parts.omitted_bytes,
            value.len() - parts.head_len - parts.tail_len
        );
        assert!(!parts.byte_basis);
        assert!(marker_text.starts_with(&format!("[commandagent: {BASH_HEADING}: omitted lines ")));
        assert_eq!(head_text, &value[..head_text.len()]);
        assert_eq!(tail_text, &value[value.len() - tail_text.len()..]);
    }

    #[test]
    fn parts_report_exact_structured_values_for_byte_split() {
        let value = "x".repeat(50_000);
        let parts = head_tail_excerpt_parts(&value, 24_000, 8_000, BASH_HEADING);
        assert_eq!(
            parts.text,
            head_tail_excerpt(&value, 24_000, 8_000, BASH_HEADING)
        );
        let marker = parts.marker.clone().expect("marker range");
        let before_marker = &parts.text[..marker.start];
        let marker_text = &parts.text[marker.clone()];
        let tail_text = &parts.text[marker.end + 1..];
        assert_eq!(parts.head_len, 8_000);
        assert_eq!(parts.tail_len, 16_000);
        assert_eq!(
            parts.omitted_bytes,
            value.len() - parts.head_len - parts.tail_len
        );
        assert_eq!(parts.omitted_lines, Some((1, 1)));
        assert!(parts.byte_basis);
        assert_eq!(
            before_marker
                .strip_suffix('\n')
                .unwrap_or(before_marker)
                .len(),
            parts.head_len
        );
        assert_eq!(tail_text.len(), parts.tail_len);
        assert_eq!(
            marker_text,
            format!(
                "[commandagent: {BASH_HEADING}: omitted bytes 8001-34000 (26000 bytes) on line 1 of 1; kept first 8000 and last 16000 bytes]"
            )
        );
        assert_eq!(
            parts.text,
            format!("{before_marker}{marker_text}\n{tail_text}")
        );
    }

    #[test]
    fn parts_have_no_marker_when_body_fits() {
        let value = "short";
        let parts = head_tail_excerpt_parts(value, 100, 40, BASH_HEADING);
        assert_eq!(parts.text, value);
        assert!(parts.marker.is_none());
        assert_eq!(parts.omitted_lines, None);
        assert_eq!(parts.omitted_bytes, 0);
        assert!(!parts.byte_basis);
        assert_eq!(parts.head_len, value.len());
        assert_eq!(parts.tail_len, 0);
    }
}
