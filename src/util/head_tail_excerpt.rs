//! Head + tail excerpting for oversized captured output (Issue #1415).
//!
//! When a stream exceeds its byte cap, keep a leading slice and a trailing
//! slice and replace the omitted middle with one marker line that names the
//! original line range. Failures usually sit at the end of test and CI output,
//! so the tail matters as much as the head.

use super::floor_char_boundary;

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
    total_lines: usize,
    head_lines: usize,
    tail_lines: usize,
    omitted_bytes: usize,
    head_len: usize,
    tail_len: usize,
) -> String {
    let first = head_lines + 1;
    let last = total_lines - tail_lines;
    let omitted_lines = last - first + 1;
    format!(
        "[commandagent: {heading}: omitted lines {first}-{last} ({omitted_lines} lines, {omitted_bytes} bytes) of {total_lines}; kept first {head_len} and last {tail_len} bytes]"
    )
}

fn byte_marker(
    heading: &str,
    line: usize,
    total_lines: usize,
    omitted_start: usize,
    omitted_end: usize,
    head_len: usize,
    tail_len: usize,
) -> String {
    format!(
        "[commandagent: {heading}: omitted bytes {}-{} ({} bytes) on line {line} of {total_lines}; kept first {head_len} and last {tail_len} bytes]",
        omitted_start + 1,
        omitted_end,
        omitted_end - omitted_start,
    )
}

/// Splits on line boundaries: the head ends after the last newline within
/// `head_budget`, the tail begins after the first newline in the last
/// `tail_budget` bytes. Returns `None` when either side would be empty.
fn line_split(value: &str, head_budget: usize, tail_budget: usize) -> Option<(usize, usize)> {
    let head_end = value[..floor_char_boundary(value, head_budget)].rfind('\n')? + 1;
    let boundary = ceil_char_boundary(value, value.len() - tail_budget);
    let tail_start = boundary + value[boundary..].find('\n')? + 1;
    (tail_start < value.len() && head_end < tail_start).then_some((head_end, tail_start))
}

fn assemble(value: &str, head_end: usize, tail_start: usize, marker: &str) -> String {
    let mut out = String::with_capacity(head_end + marker.len() + 2 + (value.len() - tail_start));
    out.push_str(&value[..head_end]);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(marker);
    out.push('\n');
    out.push_str(&value[tail_start..]);
    out
}

/// Keeps the first `head_budget` bytes and the last `max - head_budget` bytes,
/// joined by one marker line. Bodies at or below `max` are returned unchanged.
pub fn head_tail_excerpt(value: &str, max: usize, head_budget: usize, heading: &str) -> String {
    if value.len() <= max {
        return value.to_string();
    }
    let head_budget = head_budget.min(max);
    let tail_budget = max - head_budget;
    if let Some((head_end, tail_start)) = line_split(value, head_budget, tail_budget) {
        let head_len = head_end;
        let tail_len = value.len() - tail_start;
        let marker = line_marker(
            heading,
            value.lines().count(),
            value[..head_end]
                .bytes()
                .filter(|byte| *byte == b'\n')
                .count(),
            value[tail_start..].lines().count(),
            tail_start - head_end,
            head_len,
            tail_len,
        );
        return assemble(value, head_end, tail_start, &marker);
    }
    let head_end = floor_char_boundary(value, head_budget);
    let tail_start = ceil_char_boundary(value, value.len().saturating_sub(tail_budget));
    let marker = byte_marker(
        heading,
        line_number_at(value, head_end),
        value.lines().count(),
        head_end,
        tail_start,
        head_end,
        value.len() - tail_start,
    );
    assemble(value, head_end, tail_start, &marker)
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

    fn body_bytes(excerpt: &str) -> usize {
        let marker = excerpt
            .lines()
            .find(|line| line.starts_with("[commandagent:"))
            .expect("marker line");
        let kept = marker
            .split("kept first ")
            .nth(1)
            .expect("kept byte counts")
            .trim_end_matches(']');
        let (first, last) = kept.split_once(" and last ").expect("two byte counts");
        let first: usize = first.parse().expect("head bytes");
        let last: usize = last.trim_end_matches(" bytes").parse().expect("tail bytes");
        first + last
    }

    #[test]
    fn keeps_head_and_tail_with_line_marker() {
        let value = numbered_lines(4_400);
        let excerpt = head_tail_excerpt(&value, 24_000, 8_000, BASH_HEADING);

        assert!(excerpt.starts_with("line 1\n"), "{excerpt}");
        assert!(excerpt.ends_with("line 4400\n"), "{excerpt}");
        assert!(excerpt.contains("line 500\n"));
        assert!(excerpt.contains("line 4000\n"));
        assert!(
            excerpt.contains("[commandagent: bash output truncated: omitted lines "),
            "{excerpt}"
        );
        assert!(excerpt.contains("of 4400;"), "{excerpt}");
        assert!(body_bytes(&excerpt) <= 24_000, "{}", body_bytes(&excerpt));
    }

    #[test]
    fn within_limit_is_returned_unchanged() {
        let exact = "a".repeat(100);
        assert_eq!(head_tail_excerpt(&exact, 100, 40, BASH_HEADING), exact);

        let below = "a".repeat(99);
        assert_eq!(head_tail_excerpt(&below, 100, 40, BASH_HEADING), below);

        let one_over = format!("{}\n", "a".repeat(100));
        let excerpt = head_tail_excerpt(&one_over, 100, 40, BASH_HEADING);
        assert!(excerpt.contains("omitted bytes"), "{excerpt}");
        assert!(excerpt.starts_with("aaaa"), "{excerpt}");
        assert!(excerpt.ends_with('\n'), "{excerpt}");
        assert!(body_bytes(&excerpt) <= 100, "{}", body_bytes(&excerpt));
    }

    #[test]
    fn line_aligned_split_handles_multibyte_lines() {
        let value = "あああ\n".repeat(100);
        let excerpt = head_tail_excerpt(&value, 120, 50, BASH_HEADING);

        assert!(excerpt.starts_with("あああ\n"), "{excerpt}");
        assert!(excerpt.ends_with("あああ\n"), "{excerpt}");
        assert!(excerpt.contains("omitted lines"), "{excerpt}");
        assert!(body_bytes(&excerpt) <= 120, "{}", body_bytes(&excerpt));
    }

    #[test]
    fn byte_split_handles_multibyte_boundaries_on_both_sides() {
        let value = "あ".repeat(2_000);
        let excerpt = head_tail_excerpt(&value, 1_000, 400, BASH_HEADING);

        assert!(excerpt.contains("omitted bytes"), "{excerpt}");
        let body: String = excerpt
            .lines()
            .filter(|line| !line.starts_with("[commandagent:"))
            .collect();
        assert_eq!(body.chars().count(), 333);
        assert!(body.chars().all(|ch| ch == 'あ'), "{body}");
        assert!(body_bytes(&excerpt) <= 1_000, "{}", body_bytes(&excerpt));
    }

    #[test]
    fn huge_single_line_falls_back_to_byte_split() {
        let value = "x".repeat(50_000);
        let excerpt = head_tail_excerpt(&value, 24_000, 8_000, BASH_HEADING);

        assert!(excerpt.contains("omitted bytes 8001-34000"), "{excerpt}");
        assert!(excerpt.contains("on line 1 of 1"), "{excerpt}");
        assert!(excerpt.starts_with(&"x".repeat(100)), "{excerpt}");
        assert!(excerpt.ends_with(&"x".repeat(100)), "{excerpt}");
        assert!(body_bytes(&excerpt) <= 24_000, "{}", body_bytes(&excerpt));
    }

    #[test]
    fn head_and_tail_never_duplicate_bytes() {
        let mut value = String::from("HEAD\n");
        value.push_str(&"m\n".repeat(20_000));
        value.push_str("TAIL\n");
        let excerpt = head_tail_excerpt(&value, 24_000, 8_000, BASH_HEADING);

        assert_eq!(excerpt.matches("HEAD\n").count(), 1, "{excerpt}");
        assert_eq!(excerpt.matches("TAIL\n").count(), 1, "{excerpt}");
        assert!(body_bytes(&excerpt) <= 24_000, "{}", body_bytes(&excerpt));
    }
}
