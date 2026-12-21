use aho_corasick::{AhoCorasick, MatchKind};

use crate::bounded_process::BoundedProcessSeam;
use crate::sensitive_data::RedactionContext;

pub(crate) fn trim_stream_seam_fragments(
    raw: &mut Vec<u8>,
    seam: Option<&BoundedProcessSeam>,
    scope: Option<&RedactionContext>,
) {
    let Some(seam) = seam else {
        return;
    };
    let Some(scope) = scope else {
        return;
    };
    let values = scope.catalog().values();
    if values.is_empty() {
        return;
    }
    trim_fragments(raw, seam, values);
}

/// Removes registered-secret fragments left at the capture seam.
///
/// A registered value crossing a dropped boundary can leave a proper prefix at
/// the head end and a proper suffix at the tail start; neither is a whole
/// value, so the later scrub cannot replace them. Drop those fragments on the
/// raw bytes before redaction. Whole registered values are kept: the cut starts
/// at the longest fragment and moves toward the seam whenever a whole registered
/// value crosses it, so the kept whole values are scrubbed later and only the
/// uncovered remainder is dropped. The decision is structural and one-shot,
/// separator newlines are rebuilt from the kept sides, and capture's dropped
/// count and total stay unchanged so nothing can derive the matched length.
fn trim_fragments(raw: &mut Vec<u8>, seam: &BoundedProcessSeam, values: &[String]) {
    if values.is_empty() {
        return;
    }
    let head_end = seam.head_content_end;
    let tail_start = seam.tail_content_start;
    let tail_end = seam.tail_content_end;
    let line = seam.line.clone();
    if head_end > tail_start
        || tail_start > tail_end
        || tail_end > raw.len()
        || line.start > line.end
        || line.end > raw.len()
    {
        return;
    }
    let max_len = values.iter().map(|value| value.len()).max().unwrap_or(0);
    if max_len == 0 {
        return;
    }

    let head_fragment = longest_head_fragment(&raw[..head_end], values);
    let tail_fragment = longest_tail_fragment(&raw[tail_start..tail_end], values);
    if head_fragment == 0 && tail_fragment == 0 {
        return;
    }

    let automaton = AhoCorasick::builder()
        .match_kind(MatchKind::Standard)
        .build(values)
        .ok();
    let max_proper = max_len.saturating_sub(1);
    let head_cut = if head_fragment > 0 {
        let fragment_start = head_end - head_fragment;
        let window_start = fragment_start.saturating_sub(max_proper);
        let window = &raw[window_start..head_end];
        let mut ends = vec![0usize; window.len() + 1];
        scan_occurrences(window, values, automaton.as_ref(), |start, end| {
            if end > ends[start] {
                ends[start] = end;
            }
        });
        let mut cut = fragment_start - window_start;
        for (start, end) in ends.iter().enumerate() {
            if start >= cut {
                break;
            }
            if *end > cut {
                cut = *end;
            }
        }
        window_start.saturating_add(cut).min(head_end)
    } else {
        head_end
    };
    let tail_cut = if tail_fragment > 0 {
        let available = tail_end - tail_start;
        let window_len = tail_fragment.saturating_add(max_proper).min(available);
        let window = &raw[tail_start..tail_start + window_len];
        let mut starts = vec![usize::MAX; window.len() + 1];
        scan_occurrences(window, values, automaton.as_ref(), |start, end| {
            if start < starts[end] {
                starts[end] = start;
            }
        });
        let mut cut = tail_fragment;
        for end in (0..starts.len()).rev() {
            if end <= cut {
                break;
            }
            let start = starts[end];
            if start < cut {
                cut = start;
            }
        }
        cut
    } else {
        0
    };
    if head_cut == head_end && tail_cut == 0 {
        return;
    }

    let original_tail = &raw[tail_start..tail_end];
    let tail_needs_newline = !original_tail.is_empty() && !original_tail.ends_with(b"\n");
    let final_start = tail_end + usize::from(tail_needs_newline);
    if final_start > raw.len() {
        return;
    }
    let seam_line = &raw[line];
    let final_line = &raw[final_start..];
    let kept_head = &raw[..head_cut];
    let kept_tail = &raw[tail_start + tail_cut..tail_end];

    let mut out = Vec::with_capacity(raw.len());
    out.extend_from_slice(kept_head);
    if !out.is_empty() && !out.ends_with(b"\n") {
        out.push(b'\n');
    }
    out.extend_from_slice(seam_line);
    out.push(b'\n');
    out.extend_from_slice(kept_tail);
    if !out.is_empty() && !out.ends_with(b"\n") {
        out.push(b'\n');
    }
    out.extend_from_slice(final_line);
    *raw = out;
}

/// Streams overlapping occurrences into a caller-owned array without
/// collecting or sorting matches. A failed automaton build falls back to the
/// same byte-by-byte scan and records into the same array.
fn scan_occurrences(
    window: &[u8],
    values: &[String],
    automaton: Option<&AhoCorasick>,
    mut record: impl FnMut(usize, usize),
) {
    if let Some(automaton) = automaton {
        for found in automaton.find_overlapping_iter(window) {
            record(found.start(), found.end());
        }
        return;
    }
    for value in values {
        let needle = value.as_bytes();
        if needle.is_empty() || needle.len() > window.len() {
            continue;
        }
        for start in 0..=window.len() - needle.len() {
            if &window[start..start + needle.len()] == needle {
                record(start, start + needle.len());
            }
        }
    }
}

fn longest_head_fragment(head: &[u8], values: &[String]) -> usize {
    let mut best = 0usize;
    let mut lps = Vec::new();
    for value in values {
        let pattern = value.as_bytes();
        if pattern.len().saturating_sub(1) <= best {
            continue;
        }
        build_lps(pattern, &mut lps);
        let window_len = pattern.len().saturating_sub(1).min(head.len());
        let window = &head[head.len() - window_len..];
        best = best.max(final_match_state(pattern, &lps, window));
    }
    best
}

fn longest_tail_fragment(tail: &[u8], values: &[String]) -> usize {
    let mut best = 0usize;
    let mut lps = Vec::new();
    let mut reversed_pattern = Vec::new();
    let mut reversed_window = Vec::new();
    for value in values {
        let pattern = value.as_bytes();
        if pattern.len().saturating_sub(1) <= best {
            continue;
        }
        reversed_pattern.clear();
        reversed_pattern.extend(pattern.iter().rev().copied());
        build_lps(&reversed_pattern, &mut lps);
        let window_len = pattern.len().saturating_sub(1).min(tail.len());
        reversed_window.clear();
        reversed_window.extend(tail[..window_len].iter().rev().copied());
        best = best.max(final_match_state(&reversed_pattern, &lps, &reversed_window));
    }
    best
}

fn build_lps(pattern: &[u8], lps: &mut Vec<usize>) {
    lps.clear();
    lps.resize(pattern.len(), 0);
    let mut matched = 0usize;
    let mut index = 1usize;
    while index < pattern.len() {
        if pattern[index] == pattern[matched] {
            matched += 1;
            lps[index] = matched;
            index += 1;
        } else if matched > 0 {
            matched = lps[matched - 1];
        } else {
            lps[index] = 0;
            index += 1;
        }
    }
}

fn final_match_state(pattern: &[u8], lps: &[usize], text: &[u8]) -> usize {
    let mut state = 0usize;
    for &byte in text {
        while state > 0 && pattern[state] != byte {
            state = lps[state - 1];
        }
        if pattern[state] == byte {
            state += 1;
        }
    }
    state
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn fixture(head: &[u8], tail: &[u8], dropped: u64) -> (Vec<u8>, BoundedProcessSeam) {
        let mut raw = Vec::new();
        raw.extend_from_slice(head);
        let head_content_end = raw.len();
        if !raw.is_empty() && !raw.ends_with(b"\n") {
            raw.push(b'\n');
        }
        let line_start = raw.len();
        let seam_line = format!(
            "[commandagent: {dropped} bytes dropped here; only the first 4 and last 4 bytes of the output are kept]"
        );
        raw.extend_from_slice(seam_line.as_bytes());
        let line_end = raw.len();
        raw.push(b'\n');
        let tail_content_start = raw.len();
        raw.extend_from_slice(tail);
        let tail_content_end = raw.len();
        if !raw.is_empty() && !raw.ends_with(b"\n") {
            raw.push(b'\n');
        }
        raw.extend_from_slice(b"[commandagent: final line]");
        let seam = BoundedProcessSeam {
            line: line_start..line_end,
            head_content_end,
            tail_content_start,
            tail_content_end,
            total_bytes: (head.len() + tail.len()) as u64 + dropped,
        };
        (raw, seam)
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        !needle.is_empty()
            && haystack
                .windows(needle.len())
                .any(|window| window == needle)
    }

    fn count_occurrences(haystack: &[u8], needle: &[u8]) -> usize {
        if needle.is_empty() {
            return 0;
        }
        haystack
            .windows(needle.len())
            .filter(|window| *window == needle)
            .count()
    }

    fn scrub_values(values: &[String], text: &str) -> String {
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        for (index, value) in values.iter().enumerate() {
            catalog
                .register_credential(&format!("TEST_SECRET_{index}"), value)
                .expect("test value must register");
        }
        catalog.scrub(text)
    }

    fn assert_no_registered_fragments(scrubbed: &str, values: &[String]) {
        for value in values {
            let chars: Vec<char> = value.chars().collect();
            if chars.len() < 2 {
                continue;
            }
            for start in 0..chars.len() {
                let mut fragment = String::new();
                for (offset, character) in chars[start..].iter().enumerate() {
                    fragment.push(*character);
                    if offset >= 1 && scrubbed.contains(&fragment) {
                        panic!("a registered value fragment remained after scrub");
                    }
                }
            }
        }
    }

    fn trimmed_and_scrubbed(
        head: &[u8],
        tail: &[u8],
        values: &[String],
        dropped: u64,
    ) -> (Vec<u8>, String) {
        let (mut raw, seam) = fixture(head, tail, dropped);
        trim_fragments(&mut raw, &seam, values);
        let text = String::from_utf8_lossy(&raw).into_owned();
        let scrubbed = scrub_values(values, &text);
        (raw, scrubbed)
    }

    #[test]
    fn keeps_a_whole_border_value_at_the_head_edge() {
        let value = "kSECRETVALUEk".to_string();
        let values = vec![value.clone()];

        let head_text = format!("head-{value}");
        let (trimmed, scrubbed) = trimmed_and_scrubbed(head_text.as_bytes(), b"tail", &values, 5);
        assert!(String::from_utf8_lossy(&trimmed).contains(&value));
        assert!(!scrubbed.contains(&value), "whole value must be redacted");
        assert!(scrubbed.contains("<redacted>"));
        assert_no_registered_fragments(&scrubbed, &values);
    }

    #[test]
    fn keeps_a_whole_border_value_at_the_tail_edge() {
        let value = "kSECRETVALUEk".to_string();
        let values = vec![value.clone()];

        let tail_text = format!("{value}-tail");
        let (trimmed, scrubbed) = trimmed_and_scrubbed(b"head", tail_text.as_bytes(), &values, 5);
        assert!(String::from_utf8_lossy(&trimmed).contains(&value));
        assert!(!scrubbed.contains(&value), "whole value must be redacted");
        assert!(scrubbed.contains("<redacted>"));
        assert_no_registered_fragments(&scrubbed, &values);
    }

    #[test]
    fn keeps_whole_overlapping_pair_value_at_the_head_edge() {
        let first = "SECRETVALUEq".to_string();
        let second = "qOTHERVALUE".to_string();
        let values = vec![first.clone(), second.clone()];

        let head_text = format!("head-{first}");
        let (trimmed, scrubbed) = trimmed_and_scrubbed(head_text.as_bytes(), b"tail", &values, 5);
        assert!(String::from_utf8_lossy(&trimmed).contains(&first));
        assert!(!scrubbed.contains(&first));
        assert!(!scrubbed.contains(&second));
        assert!(scrubbed.contains("<redacted>"));
        assert_no_registered_fragments(&scrubbed, &values);
    }

    #[test]
    fn keeps_whole_overlapping_pair_value_at_the_tail_edge() {
        let first = "SECRETVALUEq".to_string();
        let second = "qOTHERVALUE".to_string();
        let values = vec![first.clone(), second.clone()];

        let tail_text = format!("{second}-tail");
        let (trimmed, scrubbed) = trimmed_and_scrubbed(b"head", tail_text.as_bytes(), &values, 5);
        assert!(String::from_utf8_lossy(&trimmed).contains(&second));
        assert!(!scrubbed.contains(&first));
        assert!(!scrubbed.contains(&second));
        assert!(scrubbed.contains("<redacted>"));
        assert_no_registered_fragments(&scrubbed, &values);
    }

    #[test]
    fn keeps_whole_value_before_a_real_fragment_overlap_and_non_overlap_both_sides() {
        let one = "SECRET_ONE_1234Z".to_string();
        let two = "Z_SECRET_TWO_999".to_string();
        let values = vec![one.clone(), two.clone()];

        let head_non_overlap = format!("head-{one}Z_SECRET");
        let (trimmed, scrubbed) =
            trimmed_and_scrubbed(head_non_overlap.as_bytes(), b"tail", &values, 5);
        assert!(String::from_utf8_lossy(&trimmed).contains(&one));
        assert!(!scrubbed.contains(&one));
        assert!(!scrubbed.contains(&two));
        assert!(scrubbed.contains("<redacted>"));
        assert_no_registered_fragments(&scrubbed, &values);

        let tail_non_overlap = format!("SECRET_TWO_999{one}-tail");
        let (trimmed, scrubbed) =
            trimmed_and_scrubbed(b"head", tail_non_overlap.as_bytes(), &values, 5);
        assert!(String::from_utf8_lossy(&trimmed).contains(&one));
        assert!(!scrubbed.contains(&one));
        assert!(!scrubbed.contains(&two));
        assert!(scrubbed.contains("<redacted>"));
        assert_no_registered_fragments(&scrubbed, &values);

        let alpha = "ALPHA_SECRET_1234".to_string();
        let beta = "1234_BETA_SECRET".to_string();
        let values = vec![alpha.clone(), beta.clone()];

        let head_overlap = format!("head-{alpha}_BETA");
        let (trimmed, scrubbed) =
            trimmed_and_scrubbed(head_overlap.as_bytes(), b"tail", &values, 5);
        assert!(String::from_utf8_lossy(&trimmed).contains(&alpha));
        assert!(!scrubbed.contains(&alpha));
        assert!(!scrubbed.contains(&beta));
        assert!(scrubbed.contains("<redacted>"));
        assert_no_registered_fragments(&scrubbed, &values);

        let tail_overlap = format!("{beta}-tail");
        let (trimmed, scrubbed) =
            trimmed_and_scrubbed(b"head", tail_overlap.as_bytes(), &values, 5);
        assert!(String::from_utf8_lossy(&trimmed).contains(&beta));
        assert!(!scrubbed.contains(&alpha));
        assert!(!scrubbed.contains(&beta));
        assert!(scrubbed.contains("<redacted>"));
        assert_no_registered_fragments(&scrubbed, &values);
    }

    #[test]
    fn keeps_values_with_long_overlapping_occurrence_chains_on_both_sides() {
        let values = vec!["AAAAAAAAAA".to_string(), "AAAAAAAA".to_string()];
        let automaton = AhoCorasick::builder()
            .match_kind(MatchKind::Standard)
            .build(&values)
            .ok();
        let window = vec![b'A'; 300];
        let mut matches = 0usize;
        scan_occurrences(&window, &values, automaton.as_ref(), |_, _| {
            matches += 1;
        });
        assert!(matches > 64);

        let head = [b"X".as_slice(), &vec![b'A'; 300]].concat();
        let (_, scrubbed) = trimmed_and_scrubbed(&head, b"Y", &values, 5);
        assert!(scrubbed.starts_with("X<redacted>"));
        assert!(scrubbed.contains("Y"));
        assert_no_registered_fragments(&scrubbed, &values);

        let tail = [&vec![b'A'; 300], b"Y".as_slice()].concat();
        let (_, scrubbed) = trimmed_and_scrubbed(b"X", &tail, &values, 5);
        assert!(scrubbed.contains("<redacted>Y"));
        assert!(scrubbed.contains("X"));
        assert_no_registered_fragments(&scrubbed, &values);
    }

    #[test]
    fn trims_a_newline_and_multibyte_fragment_cut_inside_a_character() {
        let value = "QQé\nZZééQQ".to_string();
        let values = std::slice::from_ref(&value).to_vec();
        let bytes = value.as_bytes();
        let split = 8;
        assert_eq!(bytes[split - 1], 0xC3);
        assert_eq!(bytes[split], 0xA9);
        let head = [bytes, b"#".as_slice(), &bytes[..split]].concat();
        let tail = [&bytes[split..], b"#".as_slice()].concat();
        let (_, scrubbed) = trimmed_and_scrubbed(&head, &tail, &values, 5);
        assert!(!scrubbed.contains(&value));
        assert!(scrubbed.contains("<redacted>"));
        assert_no_registered_fragments(&scrubbed, &values);
    }

    #[test]
    fn many_values_and_long_value_with_fragment_and_overlaps_stay_within_bound() {
        let mut values: Vec<String> = (0..1_021).map(|index| format!("value{index:04}")).collect();
        values.push("A".repeat(11));
        values.push("A".repeat(9));
        values.push("L".repeat(65_536));
        assert_eq!(values.len(), 1_024);
        let head = [b"X".as_slice(), &vec![b'A'; 300]].concat();
        let tail = [&vec![b'A'; 300], b"Y".as_slice()].concat();
        let (original, seam) = fixture(&head, &tail, 42);
        let started = Instant::now();
        let mut last_raw = original.clone();
        for _ in 0..5 {
            let mut raw = original.clone();
            trim_fragments(&mut raw, &seam, &values);
            last_raw = raw;
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "many values with long value and overlaps must stay bounded"
        );
        let text = String::from_utf8_lossy(&last_raw);
        let scrubbed = scrub_values(&values, &text);
        assert!(!scrubbed.contains("AAAAAAAAAA"));
        assert!(!scrubbed.contains("AAAAAAAAAAAAAAAA"));
    }

    #[test]
    fn explicit_section6_values_keep_whole_values_at_edges() {
        let value = "a12345678901234a".to_string();
        let values = vec![value.clone()];
        let head_text = format!("head-{value}");
        let (trimmed, scrubbed) = trimmed_and_scrubbed(head_text.as_bytes(), b"tail", &values, 5);
        assert!(String::from_utf8_lossy(&trimmed).contains(&value));
        assert!(!scrubbed.contains(&value));
        assert_no_registered_fragments(&scrubbed, &values);
        let tail_text = format!("{value}-tail");
        let (trimmed, scrubbed) = trimmed_and_scrubbed(b"head", tail_text.as_bytes(), &values, 5);
        assert!(String::from_utf8_lossy(&trimmed).contains(&value));
        assert!(!scrubbed.contains(&value));
        assert_no_registered_fragments(&scrubbed, &values);

        let one = "SECRET_ONE_1234Z".to_string();
        let two = "Z_SECRET_TWO_999".to_string();
        let values = vec![one.clone(), two.clone()];
        let head_text = format!("head-{one}");
        let (trimmed, scrubbed) = trimmed_and_scrubbed(head_text.as_bytes(), b"tail", &values, 5);
        assert!(String::from_utf8_lossy(&trimmed).contains(&one));
        assert!(!scrubbed.contains(&one));
        assert!(!scrubbed.contains(&two));
        assert_no_registered_fragments(&scrubbed, &values);
        let tail_text = format!("{two}-tail");
        let (trimmed, scrubbed) = trimmed_and_scrubbed(b"head", tail_text.as_bytes(), &values, 5);
        assert!(String::from_utf8_lossy(&trimmed).contains(&two));
        assert!(!scrubbed.contains(&one));
        assert!(!scrubbed.contains(&two));
        assert_no_registered_fragments(&scrubbed, &values);
    }

    #[test]
    fn self_overlapping_value_at_the_head_and_tail_edge_is_kept_whole() {
        let value = "AB_SECRET_AB".to_string();
        let values = vec![value.clone()];
        let head_text = format!("head-{value}_SEC");
        let (trimmed, scrubbed) = trimmed_and_scrubbed(head_text.as_bytes(), b"tail", &values, 5);
        assert!(String::from_utf8_lossy(&trimmed).contains(&value));
        assert!(!scrubbed.contains(&value));
        assert!(scrubbed.contains("<redacted>"));
        assert_no_registered_fragments(&scrubbed, &values);

        let tail_text = format!("{value}_SEC");
        let (trimmed, scrubbed) = trimmed_and_scrubbed(b"head", tail_text.as_bytes(), &values, 5);
        assert!(String::from_utf8_lossy(&trimmed).contains(&value));
        assert!(!scrubbed.contains(&value));
        assert!(scrubbed.contains("<redacted>"));
        assert!(!scrubbed.contains("_SECRET_AB"));
    }

    #[test]
    fn trims_a_single_line_secret_fragment_on_both_sides() {
        let secret = "HEADFRAG_1472_TAILFRAG_1472";
        let split = 12;
        let (mut raw, seam) = fixture(
            secret.as_bytes()[..split].as_ref(),
            secret.as_bytes()[split..].as_ref(),
            17,
        );
        trim_fragments(&mut raw, &seam, &[secret.to_string()]);
        assert!(
            !contains(&raw, &secret.as_bytes()[..split]),
            "the head fragment must be removed"
        );
        assert!(
            !contains(&raw, &secret.as_bytes()[split..]),
            "the tail fragment must be removed"
        );
    }

    #[test]
    fn trims_head_and_tail_fragments_independently() {
        let secret = "ONLYHEADFRAG_AND_TAILPART_42";
        let head_split = 15;
        let tail_split = 12;
        let (mut raw, seam) = fixture(secret.as_bytes()[..head_split].as_ref(), b"no-tail", 9);
        trim_fragments(&mut raw, &seam, &[secret.to_string()]);
        assert!(
            !contains(&raw, &secret.as_bytes()[..head_split]),
            "the head fragment must be removed"
        );
        assert!(contains(&raw, b"no-tail"), "unrelated tail bytes must stay");

        let (mut raw, seam) = fixture(b"no-head", secret.as_bytes()[tail_split..].as_ref(), 9);
        trim_fragments(&mut raw, &seam, &[secret.to_string()]);
        assert!(
            !contains(&raw, &secret.as_bytes()[tail_split..]),
            "the tail fragment must be removed"
        );
        assert!(contains(&raw, b"no-head"), "unrelated head bytes must stay");
    }

    #[test]
    fn trims_a_secret_containing_newlines_with_and_without_added_separator() {
        let secret = "AAA\nMIDDLE\nZZZ";

        let (mut raw, seam) = fixture(b"AAA\nMIDDLE", b"\nZZZ", 5);
        trim_fragments(&mut raw, &seam, &[secret.to_string()]);
        assert!(
            !contains(&raw, b"AAA\nMIDDLE"),
            "the head fragment must be removed before the added newline"
        );
        assert!(
            !contains(&raw, b"\nZZZ"),
            "the tail fragment must be removed after the seam"
        );

        let (mut raw, seam) = fixture(b"AAA\nMIDDLE\n", b"ZZZ", 5);
        trim_fragments(&mut raw, &seam, &[secret.to_string()]);
        assert!(
            !contains(&raw, b"AAA\nMIDDLE\n"),
            "a real trailing newline is part of the head fragment"
        );
        assert!(!contains(&raw, b"ZZZ"), "the tail fragment must be removed");
    }

    #[test]
    fn trims_a_long_single_line_secret_without_adding_newline_inside_it() {
        let secret = format!("LONGHEAD{}{}TAILLONG", "q".repeat(2_000), "R".repeat(2_000));
        let split = 2_004;
        let (mut raw, seam) = fixture(
            secret.as_bytes()[..split].as_ref(),
            secret.as_bytes()[split..].as_ref(),
            11,
        );
        trim_fragments(&mut raw, &seam, std::slice::from_ref(&secret));
        assert!(
            !contains(&raw, &secret.as_bytes()[..split]),
            "the long head fragment must be removed"
        );
        assert!(
            !contains(&raw, &secret.as_bytes()[split..]),
            "the long tail fragment must be removed"
        );
    }

    #[test]
    fn whole_overlapping_values_at_the_edges_stay_for_the_scrub() {
        let values = vec!["aaaaaaaaaa".to_string(), "aaaaaaaa".to_string()];
        let (original, seam) = fixture(b"XYZaaaaaaaaaaaa", b"aaaaaaaaaaaa", 5);
        let mut raw = original.clone();
        trim_fragments(&mut raw, &seam, &values);
        assert!(
            raw == original,
            "whole overlapping values at both edges must stay for the scrub"
        );
    }

    #[test]
    fn fake_seam_lines_do_not_move_the_drop_position() {
        let dropped = 33u64;
        let seam_line = "[commandagent: 33 bytes dropped here; only the first 4 and last 4 bytes of the output are kept]";
        let secret = "FAKEHEAD_1472_FAKETAIL_1472";
        let split = 12;
        let mut head = format!("{seam_line}\nfake\n").into_bytes();
        head.extend_from_slice(&secret.as_bytes()[..split]);
        let mut tail = secret.as_bytes()[split..].to_vec();
        tail.extend_from_slice(format!("\nfake\n{seam_line}").as_bytes());
        let (mut raw, seam) = fixture(&head, &tail, dropped);
        trim_fragments(&mut raw, &seam, &[secret.to_string()]);
        assert!(
            !contains(&raw, &secret.as_bytes()[..split]),
            "the head fragment must be removed"
        );
        assert!(
            !contains(&raw, &secret.as_bytes()[split..]),
            "the tail fragment must be removed"
        );
        assert_eq!(
            count_occurrences(&raw, seam_line.as_bytes()),
            3,
            "the two fake lines and the structural seam line must remain"
        );
    }

    #[test]
    fn no_match_and_empty_catalog_leave_the_bytes_unchanged() {
        let (original, seam) = fixture(b"plain-head", b"plain-tail", 7);
        let mut raw = original.clone();
        trim_fragments(&mut raw, &seam, &["OTHER_SECRET_VALUE".to_string()]);
        assert_eq!(raw, original, "an unmatched catalog must not change bytes");

        let mut raw = original.clone();
        trim_fragments(&mut raw, &seam, &[]);
        assert_eq!(raw, original, "an empty catalog must not change bytes");
    }

    #[test]
    fn whole_values_are_not_dropped_as_fragments() {
        let value = "wholevaluewithoutborder";
        let (original, seam) = fixture(value.as_bytes(), value.as_bytes(), 7);
        let mut raw = original.clone();
        trim_fragments(&mut raw, &seam, &[value.to_string()]);
        assert_eq!(raw, original, "complete values belong to the scrub");
    }

    #[test]
    fn trim_fragments_stays_linear_with_many_and_long_values() {
        let mut values: Vec<String> = (0..1_024)
            .map(|index| format!("{index:04}{}", "q".repeat(1_020)))
            .collect();
        values.push(format!("long{}", "z".repeat(65_536)));
        let (original, seam) = fixture(&vec![b'h'; 4_096], &vec![b't'; 4_096], 12_345);
        let started = Instant::now();
        for _ in 0..10 {
            let mut raw = original.clone();
            trim_fragments(&mut raw, &seam, &values);
            assert!(
                raw == original,
                "unmatched long catalog must not change bytes"
            );
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "trim_fragments must stay linear in the catalog"
        );
    }

    #[test]
    fn rebuilt_seam_line_survives_engine_private_redaction() {
        let secret = "AAA\nMIDDLE\nZZZ".to_string();
        let values = vec![secret];
        let head = ".commandagent/private AAA\nMIDDLE\n";
        let (mut raw, seam) = fixture(head.as_bytes(), b"tail\n", 5);
        trim_fragments(&mut raw, &seam, &values);
        let text = String::from_utf8(raw).expect("trimmed stream is utf8");
        let seam_line = "[commandagent: 5 bytes dropped here; only the first 4 and last 4 bytes of the output are kept]";
        let root = tempfile::tempdir().unwrap();
        let redacted = super::super::redact_engine_private_output(&text, root.path());
        assert!(!redacted.contains(".commandagent"));
        assert_eq!(
            redacted.lines().filter(|line| *line == seam_line).count(),
            1,
            "seam line must remain one intact line after redaction"
        );
    }

    #[test]
    fn rebuilt_seam_line_is_not_annotated_when_a_path_is_before_the_fragment() {
        let secret = "AAA\nMIDDLE\nZZZ".to_string();
        let values = vec![secret];
        let head = "/outside/path AAA\nMIDDLE\n";
        let (mut raw, seam) = fixture(head.as_bytes(), b"tail\n", 5);
        trim_fragments(&mut raw, &seam, &values);
        let text = String::from_utf8(raw).expect("trimmed stream is utf8");
        let seam_line = "[commandagent: 5 bytes dropped here; only the first 4 and last 4 bytes of the output are kept]";
        let root = tempfile::tempdir().unwrap();
        let annotated = super::super::annotate_outside_workspace_output_with_allowed_dirs(
            &text,
            root.path(),
            &[],
        );
        let seam_text = annotated
            .lines()
            .find(|line| line.contains(seam_line))
            .expect("seam line");
        assert_eq!(
            seam_text, seam_line,
            "seam line must not receive the outside-path annotation"
        );
        let path_line = annotated
            .lines()
            .find(|line| line.contains("/outside/path"))
            .expect("path line");
        assert!(
            path_line.contains(super::super::OUTSIDE_WORKSPACE_MARKER),
            "the path line itself must stay annotated"
        );
    }

    #[test]
    fn head_fragment_only_leaves_the_seam_line_at_line_one_without_numbers() {
        let value = "SECRET_PART_REST_1472".to_string();
        let values = vec![value];
        let (mut raw, seam) = fixture(b"SECRET_PART", b"tail\n", 5);
        trim_fragments(&mut raw, &seam, &values);
        let text = String::from_utf8(raw).expect("trimmed stream is utf8");
        let seam_line = "[commandagent: 5 bytes dropped here; only the first 4 and last 4 bytes of the output are kept]";
        assert!(
            text.starts_with(seam_line),
            "an empty head must not leave an extra newline before the seam line"
        );
        assert_eq!(
            super::super::lines_before_first_seam_line(&text, seam_line),
            Some(0)
        );
        let guidance = crate::tools::output_spill::truncated_file_guidance_for_stream(
            std::path::Path::new("x"),
            Some(5),
            None,
            5,
        );
        assert!(!guidance.contains("original lines"));
        assert!(!guidance.contains("sed -n"));
    }

    #[test]
    fn tail_fragment_only_does_not_add_a_blank_line_before_the_final_marker() {
        let value = "TAIL_ONLY_SECRET_1472".to_string();
        let values = vec![value];
        let suffix = "SECRET_1472";
        let (mut raw, seam) = fixture(b"head\n", suffix.as_bytes(), 5);
        trim_fragments(&mut raw, &seam, &values);
        let text = String::from_utf8(raw).expect("trimmed stream is utf8");
        let seam_line = "[commandagent: 5 bytes dropped here; only the first 4 and last 4 bytes of the output are kept]";
        assert!(text.ends_with(&format!("{seam_line}\n[commandagent: final line]")));
        assert!(!text.contains(&format!("{seam_line}\n\n")));
    }

    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            self.0
        }
    }

    fn word(rng: &mut Lcg, alphabet: &[u8], len: usize) -> Vec<u8> {
        (0..len)
            .map(|_| alphabet[(rng.next() as usize) % alphabet.len()])
            .collect()
    }

    fn naive_occurrences(haystack: &[u8], values: &[String]) -> Vec<(usize, usize)> {
        let mut spans = Vec::new();
        for value in values {
            let needle = value.as_bytes();
            if needle.is_empty() || needle.len() > haystack.len() {
                continue;
            }
            for start in 0..=haystack.len() - needle.len() {
                if &haystack[start..start + needle.len()] == needle {
                    spans.push((start, start + needle.len()));
                }
            }
        }
        spans
    }

    fn naive_head_fragment(head: &[u8], values: &[String]) -> usize {
        let max_len = values.iter().map(|value| value.len()).max().unwrap_or(0);
        let upper = max_len.saturating_sub(1).min(head.len());
        for k in (1..=upper).rev() {
            let suffix = &head[head.len() - k..];
            if values
                .iter()
                .any(|value| value.len() > k && &value.as_bytes()[..k] == suffix)
            {
                return k;
            }
        }
        0
    }

    fn naive_tail_fragment(tail: &[u8], values: &[String]) -> usize {
        let max_len = values.iter().map(|value| value.len()).max().unwrap_or(0);
        let upper = max_len.saturating_sub(1).min(tail.len());
        for k in (1..=upper).rev() {
            let prefix = &tail[..k];
            if values
                .iter()
                .any(|value| value.len() > k && &value.as_bytes()[value.len() - k..] == prefix)
            {
                return k;
            }
        }
        0
    }

    fn naive_head_cut(fragment_len: usize, head_len: usize, spans: &[(usize, usize)]) -> usize {
        let mut cut = if fragment_len > 0 {
            head_len - fragment_len
        } else {
            head_len
        };
        loop {
            let mut changed = false;
            for &(start, end) in spans {
                if start < cut && cut < end {
                    cut = end;
                    changed = true;
                }
            }
            if !changed {
                return cut;
            }
        }
    }

    fn naive_tail_cut(fragment_len: usize, spans: &[(usize, usize)]) -> usize {
        let mut cut = fragment_len;
        loop {
            let mut changed = false;
            for &(start, end) in spans {
                if start < cut && cut < end {
                    cut = start;
                    changed = true;
                }
            }
            if !changed {
                return cut;
            }
        }
    }

    fn naive_rebuild(
        head: &[u8],
        tail: &[u8],
        head_cut: usize,
        tail_cut: usize,
        seam_line: &[u8],
        final_line: &[u8],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&head[..head_cut]);
        if !out.is_empty() && !out.ends_with(b"\n") {
            out.push(b'\n');
        }
        out.extend_from_slice(seam_line);
        out.push(b'\n');
        out.extend_from_slice(&tail[tail_cut..]);
        if !out.is_empty() && !out.ends_with(b"\n") {
            out.push(b'\n');
        }
        out.extend_from_slice(final_line);
        out
    }

    #[test]
    fn property_whole_values_and_single_trimmed_interval_hold_for_fixed_small_cases() {
        let mut cases = 0usize;
        for (alphabet_index, alphabet) in [b"jq".as_slice(), b"jqz".as_slice()]
            .into_iter()
            .enumerate()
        {
            let mut rng = Lcg(0x9E37_79B9_7F4A_7C15 ^ alphabet_index as u64);
            for _ in 0..200 {
                let mut values: Vec<String> = Vec::new();
                let count = 2 + (rng.next() % 2) as usize;
                for _ in 0..count {
                    let len = 8 + (rng.next() % 5) as usize;
                    let value =
                        String::from_utf8(word(&mut rng, alphabet, len)).expect("ascii word");
                    if !values.contains(&value) {
                        values.push(value);
                    }
                }
                if values.len() < 2 {
                    continue;
                }
                let head_len = (rng.next() % 12) as usize;
                let mut head = word(&mut rng, alphabet, head_len);
                if rng.next().is_multiple_of(2) {
                    let pick = &values[(rng.next() as usize) % values.len()];
                    let k = 1 + (rng.next() as usize) % (pick.len() - 1);
                    head.extend_from_slice(&pick.as_bytes()[..k]);
                } else {
                    let extra_len = (rng.next() % 6) as usize;
                    head.extend_from_slice(&word(&mut rng, alphabet, extra_len));
                }
                let mut tail = Vec::new();
                if rng.next().is_multiple_of(2) {
                    let pick = &values[(rng.next() as usize) % values.len()];
                    let k = 1 + (rng.next() as usize) % (pick.len() - 1);
                    tail.extend_from_slice(&pick.as_bytes()[pick.len() - k..]);
                } else {
                    let prefix_len = (rng.next() % 6) as usize;
                    tail.extend_from_slice(&word(&mut rng, alphabet, prefix_len));
                }
                let tail_len = (rng.next() % 12) as usize;
                tail.extend_from_slice(&word(&mut rng, alphabet, tail_len));

                let dropped = 5u64;
                let (original_raw, seam) = fixture(&head, &tail, dropped);
                let seam_line = original_raw[seam.line.clone()].to_vec();
                let final_line = b"[commandagent: final line]".to_vec();
                let head_orig = original_raw[..seam.head_content_end].to_vec();
                let tail_orig =
                    original_raw[seam.tail_content_start..seam.tail_content_end].to_vec();
                let head_spans = naive_occurrences(&head_orig, &values);
                let tail_spans = naive_occurrences(&tail_orig, &values);
                let k_head = naive_head_fragment(&head_orig, &values);
                let k_tail = naive_tail_fragment(&tail_orig, &values);
                let c_head = naive_head_cut(k_head, head_orig.len(), &head_spans);
                let c_tail = naive_tail_cut(k_tail, &tail_spans);

                for &(start, end) in &head_spans {
                    assert!(
                        !(start < c_head && c_head < end),
                        "a kept whole value must not cross the head cut"
                    );
                }
                for &(start, end) in &tail_spans {
                    assert!(
                        !(start < c_tail && c_tail < end),
                        "a kept whole value must not cross the tail cut"
                    );
                }
                if k_head > 0 {
                    for index in head_orig.len() - k_head..head_orig.len() {
                        if index < c_head {
                            assert!(
                                head_spans.iter().any(|&(start, end)| {
                                    start <= index && index < end && end <= c_head
                                }),
                                "a kept head fragment byte must lie in a kept whole value"
                            );
                        }
                    }
                    assert!(
                        c_head >= head_orig.len() - k_head,
                        "the head cut must not discard bytes outside the fragment"
                    );
                } else {
                    assert_eq!(c_head, head_orig.len());
                }
                if k_tail > 0 {
                    for index in 0..k_tail {
                        if index >= c_tail {
                            assert!(
                                tail_spans.iter().any(|&(start, end)| {
                                    start >= c_tail && start <= index && index < end
                                }),
                                "a kept tail fragment byte must lie in a kept whole value"
                            );
                        }
                    }
                    assert!(
                        c_tail <= k_tail,
                        "the tail cut must not discard bytes outside the fragment"
                    );
                } else {
                    assert_eq!(c_tail, 0);
                }

                let mut actual = original_raw.clone();
                trim_fragments(&mut actual, &seam, &values);
                let expected = naive_rebuild(
                    &head_orig,
                    &tail_orig,
                    c_head,
                    c_tail,
                    &seam_line,
                    &final_line,
                );
                assert!(
                    actual == expected,
                    "trimmed bytes must match the naive decision"
                );
                let seam_start = actual
                    .windows(seam_line.len())
                    .position(|window| window == seam_line.as_slice())
                    .expect("seam line in output");
                assert!(
                    seam_start == 0 || actual[seam_start - 1] == b'\n',
                    "seam line must start at a line head"
                );
                assert_eq!(actual[seam_start + seam_line.len()], b'\n');
                assert_eq!(
                    actual
                        .windows(seam_line.len())
                        .filter(|window| *window == seam_line.as_slice())
                        .count(),
                    1,
                    "seam line must appear once"
                );
                if c_tail >= tail_orig.len() {
                    assert!(
                        &actual[seam_start + seam_line.len() + 1..] == final_line.as_slice(),
                        "an empty kept tail must not add a blank line before the final marker"
                    );
                }

                let trimmed_text = String::from_utf8_lossy(&actual).into_owned();
                let scrubbed = scrub_values(&values, &trimmed_text);
                for value in &values {
                    assert!(
                        !scrubbed.contains(value.as_str()),
                        "whole registered values must be scrubbed"
                    );
                }
                cases += 1;
            }
        }
        assert!(cases >= 300, "expected hundreds of property cases");
    }

    #[test]
    fn many_same_char_values_and_long_unrelated_value_stay_bounded_and_cut_right() {
        let mut values: Vec<String> = (1..=300).map(|len| "a".repeat(len)).collect();
        values.push("Z".repeat(65_536));
        let head = format!("X{}{}", "a".repeat(3_000), "Z".repeat(10));
        let tail = format!("{}Y", "a".repeat(3_000));
        let (original, seam) = fixture(head.as_bytes(), tail.as_bytes(), 5);
        let started = Instant::now();
        let mut raw = original.clone();
        trim_fragments(&mut raw, &seam, &values);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "many overlapping matches must finish within seconds"
        );
        let expected = format!(
            "X{}\n[commandagent: 5 bytes dropped here; only the first 4 and last 4 bytes of the output are kept]\n{}\n[commandagent: final line]",
            "a".repeat(3_000),
            tail
        );
        assert!(
            raw == expected.as_bytes(),
            "the cut must keep covered same-char values and drop only the trailing fragment"
        );
    }
}
