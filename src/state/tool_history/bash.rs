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

use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::sensitive_data::{active_marker, scrub_active};
use crate::tools::output_spill::{SavedSpill, SpillSave, SpillSkipReason, StreamKind};
use crate::tools::spill_history::{SpillDelivery, SpillStream};

mod saved_output;

use saved_output::{
    ByteGuidance, HISTORY_GUIDANCE_MAX_BYTES, LineGuidance, max_byte_guidance_len,
    max_line_guidance_len, render_byte_guidance, render_line_guidance,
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
    let mut unused_save =
        |_stream: StreamKind, _content: &str| SpillSave::Skipped(SpillSkipReason::SpillLimit);
    bash_history_content_inner(content, None, &mut unused_save, None)
}

pub(crate) fn bash_history_content_with_delivery(
    content: &str,
    formatted_start: usize,
    delivery: &SpillDelivery,
    save: &mut dyn FnMut(StreamKind, &str) -> SpillSave,
    bash_dir: Option<&Path>,
) -> String {
    bash_history_content_inner(content, Some((formatted_start, delivery)), save, bash_dir)
}

fn bash_history_content_inner(
    content: &str,
    delivery: Option<(usize, &SpillDelivery)>,
    save: &mut dyn FnMut(StreamKind, &str) -> SpillSave,
    bash_dir: Option<&Path>,
) -> String {
    let scrubbed = scrub_preserving_layout(content);
    if scrubbed.len() <= BASH_HISTORY_MAX_BYTES {
        return scrubbed;
    }
    let notice = scrub_preserving_layout(BASH_TRUNCATION_NOTICE);
    let sections = formatted_sections(&scrubbed);
    let mut plan = delivery.and_then(|(formatted_start, delivery)| {
        prepare_delivery(content, formatted_start, delivery, &scrubbed, bash_dir)
    });
    if let Some(plan) = plan.as_mut() {
        select_pending_streams(
            plan,
            sections.as_ref(),
            &scrubbed,
            &notice,
            BASH_HISTORY_MAX_BYTES,
        );
        save_selected_pending(plan, save);
    }
    let mut budget = BASH_HISTORY_MAX_BYTES;
    loop {
        let cut = match &sections {
            Some(sections) => cut_sections(sections, &scrubbed, &notice, budget, plan.as_ref()),
            None => cut_whole(&scrubbed, &notice, budget, plan.as_ref()),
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
        if let Some(plan) = plan.as_mut() {
            // Re-select at the smaller budget; each stream is selected at most
            // once and the budget only decreases, so this loop ends.
            select_pending_streams(plan, sections.as_ref(), &scrubbed, &notice, budget);
            save_selected_pending(plan, save);
        }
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
    head: &'a str,
    tail: &'a str,
    cut: bool,
}

struct MappedStream {
    head: Range<usize>,
    tail: Range<usize>,
}

struct PreparedStream<'a> {
    info: &'a SpillStream,
    path_redacted: bool,
    mapped: Option<MappedStream>,
    original_head: &'a str,
    original_stream: Option<&'a str>,
    max_len: usize,
}

struct PreparedPending<'a> {
    stream: StreamKind,
    original: &'a str,
    original_bytes: usize,
    original_lines: usize,
    mapped: Option<Range<usize>>,
    max_len: usize,
    selected: bool,
    rejected: bool,
    dropped: bool,
    save: Option<SpillSave>,
}

struct DeliveryPlan<'a> {
    streams: Vec<PreparedStream<'a>>,
    pending: Vec<PreparedPending<'a>>,
    reservation: usize,
}

struct ScrubMap {
    boundaries: Vec<usize>,
    positions: Vec<usize>,
}

impl ScrubMap {
    fn map(&self, position: usize) -> Option<usize> {
        let index = self.boundaries.binary_search(&position).ok()?;
        self.positions.get(index).copied()
    }

    fn map_range(
        &self,
        formatted_start: usize,
        range: &Range<usize>,
        scrubbed: &str,
    ) -> Option<Range<usize>> {
        let start = self.map(formatted_start.checked_add(range.start)?)?;
        let end = self.map(formatted_start.checked_add(range.end)?)?;
        if start > end {
            return None;
        }
        scrubbed.get(start..end)?;
        Some(start..end)
    }

    fn map_stream(
        &self,
        formatted_start: usize,
        info: &SpillStream,
        scrubbed: &str,
    ) -> Option<MappedStream> {
        Some(MappedStream {
            head: self.map_range(formatted_start, &info.head_range, scrubbed)?,
            tail: self.map_range(formatted_start, &info.tail_range, scrubbed)?,
        })
    }
}

fn newline_count(text: &str) -> usize {
    text.bytes().filter(|byte| *byte == b'\n').count()
}

fn build_scrub_map(
    content: &str,
    formatted_start: usize,
    delivery: &SpillDelivery,
    whole_scrubbed: &str,
) -> Option<ScrubMap> {
    let formatted_end = formatted_start.checked_add(delivery.formatted.len())?;
    if content.get(formatted_start..formatted_end)? != delivery.formatted {
        return None;
    }
    let mut boundaries = vec![0usize, content.len(), formatted_start, formatted_end];
    let add_formatted = |range: &Range<usize>, boundaries: &mut Vec<usize>| -> Option<()> {
        if range.start > range.end || range.end > delivery.formatted.len() {
            return None;
        }
        boundaries.push(formatted_start.checked_add(range.start)?);
        boundaries.push(formatted_start.checked_add(range.end)?);
        Some(())
    };
    add_formatted(&delivery.stdout_range, &mut boundaries)?;
    add_formatted(&delivery.stderr_range, &mut boundaries)?;
    for pending in &delivery.pending_streams {
        add_formatted(&pending.stream_range, &mut boundaries)?;
    }
    for dropped in &delivery.dropped_streams {
        add_formatted(&dropped.stream_range, &mut boundaries)?;
    }
    let stdout_start = formatted_start.checked_add(delivery.stdout_range.start)?;
    let stderr_start = formatted_start.checked_add(delivery.stderr_range.start)?;
    let stdout_heading_start = stdout_start.checked_sub(STDOUT_HEADING.len())?;
    let stderr_separator_start = stderr_start.checked_sub(STDERR_SEPARATOR.len())?;
    boundaries.push(stdout_heading_start);
    boundaries.push(stderr_separator_start);
    for info in &delivery.streams {
        for range in [
            &info.stream_range,
            &info.head_range,
            &info.marker_range,
            &info.tail_range,
        ] {
            add_formatted(range, &mut boundaries)?;
        }
    }
    boundaries.sort_unstable();
    boundaries.dedup();
    if boundaries.last().copied()? > content.len() {
        return None;
    }
    let mut positions = Vec::with_capacity(boundaries.len());
    let mut concatenated = String::with_capacity(whole_scrubbed.len());
    for pair in boundaries.windows(2) {
        let piece = content.get(pair[0]..pair[1])?;
        let scrubbed_piece = scrub_preserving_layout(piece);
        if newline_count(piece) != newline_count(&scrubbed_piece) {
            return None;
        }
        positions.push(concatenated.len());
        concatenated.push_str(&scrubbed_piece);
    }
    positions.push(concatenated.len());
    if concatenated != whole_scrubbed {
        return None;
    }
    Some(ScrubMap {
        boundaries,
        positions,
    })
}

fn preview_history_spill_path(bash_dir: Option<&Path>, stream: StreamKind) -> PathBuf {
    let name = format!("{:06}-{}.log", 999_999u64, stream.as_str());
    match bash_dir {
        Some(dir) => dir.join(name),
        None => PathBuf::from(name),
    }
}

fn max_history_guidance_len(
    stream: StreamKind,
    bash_dir: Option<&Path>,
    original_bytes: usize,
    original_lines: usize,
    dropped: bool,
) -> usize {
    if dropped {
        let skipped = SpillSave::Skipped(SpillSkipReason::SpillLimit);
        return max_line_guidance_len(
            stream,
            &skipped,
            false,
            false,
            original_bytes,
            original_lines,
            1,
        )
        .max(max_byte_guidance_len(
            stream,
            &skipped,
            false,
            false,
            original_bytes,
            original_lines,
            1,
        ));
    }
    let path = preview_history_spill_path(bash_dir, stream);
    let path_text = path.to_string_lossy();
    let path_redacted = scrub_preserving_layout(path_text.as_ref()) != path_text.as_ref();
    let saved = SpillSave::Saved(SavedSpill {
        path,
        file_truncated: false,
        original_bytes,
        original_lines,
        saved_head_lines: 0,
        spill_index: 999_999,
        dropped_bytes: 0,
        captured_total_bytes: original_bytes as u64,
        original_head_lines: Some(0),
    });
    let mut max_len = max_line_guidance_len(
        stream,
        &saved,
        path_redacted,
        true,
        original_bytes,
        original_lines,
        0,
    )
    .max(max_byte_guidance_len(
        stream,
        &saved,
        path_redacted,
        true,
        original_bytes,
        original_lines,
        0,
    ));
    for reason in [
        SpillSkipReason::UnsafeDir,
        SpillSkipReason::SpillLimit,
        SpillSkipReason::IoError,
        SpillSkipReason::UnsupportedPlatform,
        SpillSkipReason::CleanupUnsafe,
    ] {
        let skipped = SpillSave::Skipped(reason);
        max_len = max_len
            .max(max_line_guidance_len(
                stream,
                &skipped,
                false,
                true,
                original_bytes,
                original_lines,
                0,
            ))
            .max(max_byte_guidance_len(
                stream,
                &skipped,
                false,
                true,
                original_bytes,
                original_lines,
                0,
            ));
    }
    max_len
}

fn prepare_delivery<'a>(
    content: &str,
    formatted_start: usize,
    delivery: &'a SpillDelivery,
    whole_scrubbed: &str,
    bash_dir: Option<&Path>,
) -> Option<DeliveryPlan<'a>> {
    if delivery.streams.is_empty()
        && delivery.pending_streams.is_empty()
        && delivery.dropped_streams.is_empty()
    {
        return None;
    }
    let map = build_scrub_map(content, formatted_start, delivery, whole_scrubbed);
    let mut streams = Vec::new();
    for info in &delivery.streams {
        let original_head = delivery.formatted.get(info.head_range.clone());
        let original_stream = delivery.formatted.get(info.stream_range.clone());
        let mapped = if original_head.is_some() {
            map.as_ref()
                .and_then(|map| map.map_stream(formatted_start, info, whole_scrubbed))
        } else {
            None
        };
        let path_redacted = match &info.save {
            SpillSave::Saved(saved) => {
                let path = saved.path.to_string_lossy();
                scrub_preserving_layout(path.as_ref()) != path.as_ref()
            }
            SpillSave::Skipped(_) => false,
        };
        let mapping_valid = mapped.is_some();
        let max_len = if info.byte_basis {
            max_byte_guidance_len(
                info.stream,
                &info.save,
                path_redacted,
                mapping_valid,
                info.original_bytes,
                info.original_lines,
                info.dropped_bytes,
            )
        } else {
            max_line_guidance_len(
                info.stream,
                &info.save,
                path_redacted,
                mapping_valid,
                info.original_bytes,
                info.original_lines,
                info.dropped_bytes,
            )
        };
        streams.push(PreparedStream {
            info,
            path_redacted,
            mapped,
            original_head: original_head.unwrap_or(""),
            original_stream,
            max_len,
        });
    }
    let mut kept = Vec::new();
    let mut total = 0usize;
    for stream in streams.into_iter().rev() {
        let cost = stream.max_len + 1;
        if cost > HISTORY_GUIDANCE_MAX_BYTES || total + cost > HISTORY_GUIDANCE_MAX_BYTES {
            break;
        }
        total += cost;
        kept.push(stream);
    }
    kept.reverse();
    let mut pending = Vec::new();
    for pending_stream in &delivery.pending_streams {
        if delivery.reads_saved_output {
            continue;
        }
        let Some(original) = delivery.formatted.get(pending_stream.stream_range.clone()) else {
            continue;
        };
        if original.is_empty() {
            continue;
        }
        let mapped = map.as_ref().and_then(|map| {
            map.map_range(
                formatted_start,
                &pending_stream.stream_range,
                whole_scrubbed,
            )
        });
        let original_bytes = original.len();
        let original_lines = original.lines().count();
        let max_len = max_history_guidance_len(
            pending_stream.stream,
            bash_dir,
            original_bytes,
            original_lines,
            false,
        );
        pending.push(PreparedPending {
            stream: pending_stream.stream,
            original,
            original_bytes,
            original_lines,
            mapped,
            max_len,
            selected: false,
            rejected: false,
            dropped: false,
            save: None,
        });
    }
    for dropped_stream in &delivery.dropped_streams {
        let Some(original) = delivery.formatted.get(dropped_stream.stream_range.clone()) else {
            continue;
        };
        if original.is_empty() {
            continue;
        }
        let mapped = map.as_ref().and_then(|map| {
            map.map_range(
                formatted_start,
                &dropped_stream.stream_range,
                whole_scrubbed,
            )
        });
        let original_bytes = original.len();
        let original_lines = original.lines().count();
        let max_len = max_history_guidance_len(
            dropped_stream.stream,
            bash_dir,
            original_bytes,
            original_lines,
            true,
        );
        pending.push(PreparedPending {
            stream: dropped_stream.stream,
            original,
            original_bytes,
            original_lines,
            mapped,
            max_len,
            selected: false,
            rejected: false,
            dropped: true,
            save: None,
        });
    }
    pending.sort_by_key(|entry| match entry.stream {
        StreamKind::Stdout => 0u8,
        StreamKind::Stderr => 1u8,
    });
    if kept.is_empty() && pending.is_empty() {
        return None;
    }
    Some(DeliveryPlan {
        streams: kept,
        pending,
        reservation: total,
    })
}

fn intersect(left: &Range<usize>, right: &Range<usize>) -> Range<usize> {
    let start = left.start.max(right.start);
    let end = left.end.min(right.end);
    if start < end { start..end } else { 0..0 }
}

fn complete_tail_lines(tail: &str, tail_starts_line: bool) -> usize {
    if tail.is_empty() {
        return 0;
    }
    if tail_starts_line {
        return tail.lines().count();
    }
    let Some(first_newline) = tail.find('\n') else {
        return 0;
    };
    tail[first_newline + 1..].lines().count()
}

fn byte_numbers(
    original: &str,
    head_text: &str,
    head_ends_at_newline: bool,
    tail_text: &str,
    total_bytes: usize,
) -> Option<(usize, usize, usize, usize, usize)> {
    let start_byte = if head_text.is_empty() {
        1
    } else {
        let original_lines: Vec<&str> = original.split('\n').collect();
        let line_index = newline_count(head_text);
        let line_start = original_lines
            .iter()
            .take(line_index)
            .try_fold(0usize, |offset, line| offset.checked_add(line.len() + 1))?;
        if head_ends_at_newline {
            let next_line_start =
                line_start.checked_add(original_lines.get(line_index)?.len() + 1)?;
            next_line_start.saturating_add(1)
        } else {
            let original_line = original_lines.get(line_index)?;
            let visible_last_line = head_text
                .rsplit_once('\n')
                .map_or(head_text, |(_, last)| last);
            if original_line.starts_with(visible_last_line) {
                line_start.checked_add(visible_last_line.len() + 1)?
            } else {
                line_start.saturating_add(1)
            }
        }
    };
    let command_start = start_byte;
    let end_byte = total_bytes.saturating_sub(tail_text.len()).max(start_byte);
    let omitted = end_byte.saturating_sub(start_byte).saturating_add(1).max(1);
    let command_len = omitted.min(3_000);
    Some((
        start_byte,
        end_byte,
        total_bytes,
        command_start,
        command_len,
    ))
}

fn render_prepared(
    prepared: &PreparedStream<'_>,
    scrubbed: &str,
    retained_head: Range<usize>,
    retained_tail: Range<usize>,
) -> String {
    if let Some(mapped) = &prepared.mapped {
        let visible_head = intersect(&mapped.head, &retained_head);
        let visible_tail = intersect(&mapped.tail, &retained_tail);
        if let (Some(head_text), Some(tail_text)) = (
            scrubbed.get(visible_head.clone()),
            scrubbed.get(visible_tail.clone()),
        ) {
            let tail_starts_line = if tail_text.is_empty() {
                false
            } else if visible_tail.start == mapped.tail.start {
                prepared.info.tail_starts_line
            } else {
                visible_tail
                    .start
                    .checked_sub(1)
                    .and_then(|index| scrubbed.as_bytes().get(index))
                    == Some(&b'\n')
            };
            let head_ends_at_newline = !head_text.is_empty()
                && visible_head.end < mapped.head.end
                && scrubbed.as_bytes().get(visible_head.end) == Some(&b'\n');
            if prepared.info.byte_basis {
                let tail_matches_original = prepared
                    .original_stream
                    .is_some_and(|original| original.ends_with(tail_text));
                if tail_matches_original
                    && let Some((start_byte, end_byte, total_bytes, command_start, command_len)) =
                        byte_numbers(
                            prepared.original_head,
                            head_text,
                            head_ends_at_newline,
                            tail_text,
                            prepared.info.original_bytes,
                        )
                {
                    return render_byte_guidance(&ByteGuidance {
                        stream: prepared.info.stream,
                        save: &prepared.info.save,
                        path_redacted: prepared.path_redacted,
                        mapping_valid: true,
                        start_byte,
                        end_byte,
                        total_bytes,
                        command_start,
                        command_len,
                        dropped_bytes: prepared.info.dropped_bytes,
                    });
                }
            } else {
                let first = 1 + newline_count(head_text) + usize::from(head_ends_at_newline);
                let last = prepared
                    .info
                    .original_lines
                    .saturating_sub(complete_tail_lines(tail_text, tail_starts_line));
                let total = prepared.info.original_lines;
                let total_bytes = prepared.info.original_bytes;
                let average = (total_bytes / total.max(1)).max(1);
                let count = (3_000 / average).clamp(1, 200);
                let sed_end = first.saturating_add(count - 1).min(last);
                let sed_end_option = match &prepared.info.save {
                    SpillSave::Saved(saved) if saved.file_truncated => {
                        if first > saved.saved_head_lines {
                            None
                        } else {
                            Some(sed_end.min(saved.saved_head_lines))
                        }
                    }
                    _ => Some(sed_end),
                };
                return render_line_guidance(&LineGuidance {
                    stream: prepared.info.stream,
                    save: &prepared.info.save,
                    path_redacted: prepared.path_redacted,
                    mapping_valid: true,
                    first,
                    last,
                    total,
                    sed_end: sed_end_option,
                    dropped_bytes: prepared.info.dropped_bytes,
                });
            }
        }
    }
    if prepared.info.byte_basis {
        render_byte_guidance(&ByteGuidance {
            stream: prepared.info.stream,
            save: &prepared.info.save,
            path_redacted: prepared.path_redacted,
            mapping_valid: false,
            start_byte: 0,
            end_byte: 0,
            total_bytes: 0,
            command_start: 1,
            command_len: 3_000,
            dropped_bytes: prepared.info.dropped_bytes,
        })
    } else {
        render_line_guidance(&LineGuidance {
            stream: prepared.info.stream,
            save: &prepared.info.save,
            path_redacted: prepared.path_redacted,
            mapping_valid: false,
            first: 0,
            last: 0,
            total: 0,
            sed_end: None,
            dropped_bytes: prepared.info.dropped_bytes,
        })
    }
}

struct Retention {
    head: Range<usize>,
    tail: Range<usize>,
    cut_any: bool,
}

impl Retention {
    fn from_section(start: usize, len: usize, cut: &CutStream<'_>) -> Self {
        if !cut.cut {
            let all = start..start + len;
            return Self {
                head: all.clone(),
                tail: all,
                cut_any: false,
            };
        }
        Self {
            head: start..start + cut.head.len(),
            tail: start + len - cut.tail.len()..start + len,
            cut_any: true,
        }
    }

    fn from_whole(text_len: usize, cut: &CutStream<'_>) -> Self {
        if !cut.cut {
            return Self {
                head: 0..text_len,
                tail: 0..text_len,
                cut_any: false,
            };
        }
        Self {
            head: 0..cut.head.len(),
            tail: text_len - cut.tail.len()..text_len,
            cut_any: true,
        }
    }
}

fn range_contains(outer: &Range<usize>, inner: &Range<usize>) -> bool {
    inner.start >= outer.start && inner.end <= outer.end
}

fn pending_omitted(pending: &PreparedPending<'_>, retention: &Retention, scrubbed: &str) -> bool {
    match &pending.mapped {
        Some(range) => {
            !range_contains(&retention.head, range) && !range_contains(&retention.tail, range)
        }
        None => {
            if !retention.cut_any {
                return false;
            }
            let stream_scrubbed = scrub_preserving_layout(pending.original);
            let contained = |range: &Range<usize>| {
                scrubbed
                    .get(range.clone())
                    .is_some_and(|text| text.contains(&stream_scrubbed))
            };
            !(contained(&retention.head) || contained(&retention.tail))
        }
    }
}

fn sections_cuts<'a>(
    sections: &'a Sections<'_>,
    notice: &str,
    budget: usize,
    reservation: usize,
) -> (String, CutStream<'a>, CutStream<'a>) {
    let metadata_cap = METADATA_MAX_BYTES.saturating_sub(notice.len() + 1);
    let metadata = cut_head(sections.metadata, metadata_cap).to_string();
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
    (metadata, stdout_cut, stderr_cut)
}

fn whole_cut<'a>(text: &'a str, notice: &str, budget: usize, reservation: usize) -> CutStream<'a> {
    let available = budget.saturating_sub(notice.len() + 1 + reservation);
    cut_stream(text, available, "output")
}

fn sections_retention(
    sections: &Sections<'_>,
    notice: &str,
    budget: usize,
    reservation: usize,
) -> (Retention, Retention) {
    let (_metadata, stdout_cut, stderr_cut) = sections_cuts(sections, notice, budget, reservation);
    let stdout_offset = sections.metadata.len() + 1 + STDOUT_HEADING.len();
    let stderr_offset = stdout_offset + sections.stdout.len() + STDERR_SEPARATOR.len();
    (
        Retention::from_section(stdout_offset, sections.stdout.len(), &stdout_cut),
        Retention::from_section(stderr_offset, sections.stderr.len(), &stderr_cut),
    )
}

fn select_pending_streams(
    plan: &mut DeliveryPlan<'_>,
    sections: Option<&Sections<'_>>,
    scrubbed: &str,
    notice: &str,
    budget: usize,
) {
    if plan.pending.is_empty() {
        return;
    }
    loop {
        let mut added = false;
        let reservation = plan.reservation;
        let section_retentions =
            sections.map(|sections| sections_retention(sections, notice, budget, reservation));
        let whole_retention_value = if sections.is_none() {
            let cut = whole_cut(scrubbed, notice, budget, reservation);
            Some(Retention::from_whole(scrubbed.len(), &cut))
        } else {
            None
        };
        let mut new_reservation = reservation;
        for pending in plan.pending.iter_mut().rev() {
            if pending.selected || pending.rejected {
                continue;
            }
            let retention = match (&section_retentions, &whole_retention_value) {
                (Some((stdout, stderr)), _) => match pending.stream {
                    StreamKind::Stdout => stdout,
                    StreamKind::Stderr => stderr,
                },
                (None, Some(whole)) => whole,
                _ => continue,
            };
            if !pending_omitted(pending, retention, scrubbed) {
                continue;
            }
            let cost = pending.max_len + 1;
            if new_reservation.saturating_add(cost) > HISTORY_GUIDANCE_MAX_BYTES {
                pending.rejected = true;
                continue;
            }
            pending.selected = true;
            new_reservation += cost;
            added = true;
        }
        plan.reservation = new_reservation;
        if !added {
            break;
        }
    }
}

fn save_selected_pending(
    plan: &mut DeliveryPlan<'_>,
    save: &mut dyn FnMut(StreamKind, &str) -> SpillSave,
) {
    for pending in &mut plan.pending {
        if !pending.selected || pending.save.is_some() {
            continue;
        }
        pending.save = Some(if pending.dropped {
            SpillSave::Skipped(SpillSkipReason::SpillLimit)
        } else {
            save(pending.stream, pending.original)
        });
    }
}

fn pending_byte_basis_fallback(original: &str) -> bool {
    if !original.contains('\n') {
        return true;
    }
    original
        .split('\n')
        .next()
        .is_some_and(|line| line.len() > 3_000)
}

fn render_pending_fallback(
    pending: &PreparedPending<'_>,
    save: &SpillSave,
    path_redacted: bool,
) -> String {
    let dropped_bytes = u64::from(pending.dropped);
    if pending_byte_basis_fallback(pending.original) {
        render_byte_guidance(&ByteGuidance {
            stream: pending.stream,
            save,
            path_redacted,
            mapping_valid: false,
            start_byte: 0,
            end_byte: 0,
            total_bytes: 0,
            command_start: 1,
            command_len: 3_000,
            dropped_bytes,
        })
    } else {
        render_line_guidance(&LineGuidance {
            stream: pending.stream,
            save,
            path_redacted,
            mapping_valid: false,
            first: 0,
            last: 0,
            total: 0,
            sed_end: None,
            dropped_bytes,
        })
    }
}

fn render_pending(
    pending: &PreparedPending<'_>,
    scrubbed: &str,
    retained_head: Range<usize>,
    retained_tail: Range<usize>,
) -> String {
    let Some(save) = &pending.save else {
        return String::new();
    };
    let path_redacted = match save {
        SpillSave::Saved(saved) => {
            let path = saved.path.to_string_lossy();
            scrub_preserving_layout(path.as_ref()) != path.as_ref()
        }
        SpillSave::Skipped(_) => false,
    };
    let rendered = if let Some(mapped) = &pending.mapped {
        let visible_head = intersect(mapped, &retained_head);
        let visible_tail = intersect(mapped, &retained_tail);
        if let (Some(head_text), Some(tail_text)) = (
            scrubbed.get(visible_head.clone()),
            scrubbed.get(visible_tail.clone()),
        ) {
            let tail_starts_line = if tail_text.is_empty() {
                false
            } else if visible_tail.start == mapped.start {
                true
            } else {
                visible_tail
                    .start
                    .checked_sub(1)
                    .and_then(|index| scrubbed.as_bytes().get(index))
                    == Some(&b'\n')
            };
            let head_ends_at_newline = !head_text.is_empty()
                && visible_head.end < mapped.end
                && scrubbed.as_bytes().get(visible_head.end) == Some(&b'\n');
            let first = 1 + newline_count(head_text) + usize::from(head_ends_at_newline);
            let total = pending.original_lines;
            let last = total.saturating_sub(complete_tail_lines(tail_text, tail_starts_line));
            if first >= 1 && first <= last && last <= total {
                let first_line_len = pending
                    .original
                    .split('\n')
                    .nth(first.saturating_sub(1))
                    .map(str::len);
                let byte_basis = !pending.original.contains('\n')
                    || first_line_len.is_some_and(|len| len > 3_000);
                if byte_basis {
                    let tail_matches = pending.original.ends_with(tail_text);
                    if tail_matches
                        && let Some((start_byte, end_byte, total_bytes, command_start, command_len)) =
                            byte_numbers(
                                pending.original,
                                head_text,
                                head_ends_at_newline,
                                tail_text,
                                pending.original_bytes,
                            )
                    {
                        render_byte_guidance(&ByteGuidance {
                            stream: pending.stream,
                            save,
                            path_redacted,
                            mapping_valid: true,
                            start_byte,
                            end_byte,
                            total_bytes,
                            command_start,
                            command_len,
                            dropped_bytes: u64::from(pending.dropped),
                        })
                    } else {
                        render_pending_fallback(pending, save, path_redacted)
                    }
                } else {
                    let total_bytes = pending.original_bytes;
                    let average = (total_bytes / total.max(1)).max(1);
                    let count = (3_000 / average).clamp(1, 200);
                    let sed_end = first.saturating_add(count - 1).min(last);
                    let sed_end_option = match save {
                        SpillSave::Saved(saved) if saved.file_truncated => {
                            if first > saved.saved_head_lines {
                                None
                            } else {
                                Some(sed_end.min(saved.saved_head_lines))
                            }
                        }
                        _ => Some(sed_end),
                    };
                    render_line_guidance(&LineGuidance {
                        stream: pending.stream,
                        save,
                        path_redacted,
                        mapping_valid: true,
                        first,
                        last,
                        total,
                        sed_end: sed_end_option,
                        dropped_bytes: u64::from(pending.dropped),
                    })
                }
            } else {
                render_pending_fallback(pending, save, path_redacted)
            }
        } else {
            render_pending_fallback(pending, save, path_redacted)
        }
    } else {
        render_pending_fallback(pending, save, path_redacted)
    };
    if rendered.len() > pending.max_len {
        String::new()
    } else {
        rendered
    }
}

/// Metadata (bounded), then each stream as head and tail, then the notice.
/// The streams share the rest equally; a stream that needs less leaves the
/// remainder to the other.
fn cut_sections(
    sections: &Sections<'_>,
    scrubbed: &str,
    notice: &str,
    budget: usize,
    plan: Option<&DeliveryPlan<'_>>,
) -> String {
    let reservation = plan.map_or(0, |plan| plan.reservation);
    let (metadata, stdout_cut, stderr_cut) = sections_cuts(sections, notice, budget, reservation);
    let stdout_offset = sections.metadata.len() + 1 + STDOUT_HEADING.len();
    let stderr_offset = stdout_offset + sections.stdout.len() + STDERR_SEPARATOR.len();
    let mut guidance_lines = Vec::new();
    if let Some(plan) = plan {
        for prepared in &plan.streams {
            let (cut, offset, section_len) = match prepared.info.stream {
                StreamKind::Stdout => (&stdout_cut, stdout_offset, sections.stdout.len()),
                StreamKind::Stderr => (&stderr_cut, stderr_offset, sections.stderr.len()),
            };
            if !cut.cut {
                continue;
            }
            let retained_head = offset..offset + cut.head.len();
            let retained_tail = offset + section_len - cut.tail.len()..offset + section_len;
            guidance_lines.push(render_prepared(
                prepared,
                scrubbed,
                retained_head,
                retained_tail,
            ));
        }
        for pending in &plan.pending {
            if !pending.selected {
                continue;
            }
            let retention = match pending.stream {
                StreamKind::Stdout => {
                    Retention::from_section(stdout_offset, sections.stdout.len(), &stdout_cut)
                }
                StreamKind::Stderr => {
                    Retention::from_section(stderr_offset, sections.stderr.len(), &stderr_cut)
                }
            };
            if !pending_omitted(pending, &retention, scrubbed) {
                continue;
            }
            let line = render_pending(
                pending,
                scrubbed,
                retention.head.clone(),
                retention.tail.clone(),
            );
            if !line.is_empty() {
                guidance_lines.push(line);
            }
        }
    }
    let mut out = String::with_capacity(budget);
    out.push_str(&metadata);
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

/// Head and tail of a text whose shape is not recognised, then the notice.
fn cut_whole(text: &str, notice: &str, budget: usize, plan: Option<&DeliveryPlan<'_>>) -> String {
    let reservation = plan.map_or(0, |plan| plan.reservation);
    let cut = whole_cut(text, notice, budget, reservation);
    let mut guidance_lines = Vec::new();
    if let Some(plan) = plan {
        let retention = Retention::from_whole(text.len(), &cut);
        let retained_head = 0..cut.head.len();
        let retained_tail = text.len() - cut.tail.len()..text.len();
        for prepared in &plan.streams {
            if !cut.cut {
                continue;
            }
            guidance_lines.push(render_prepared(
                prepared,
                text,
                retained_head.clone(),
                retained_tail.clone(),
            ));
        }
        for pending in &plan.pending {
            if !pending.selected {
                continue;
            }
            if !pending_omitted(pending, &retention, text) {
                continue;
            }
            let line = render_pending(
                pending,
                text,
                retention.head.clone(),
                retention.tail.clone(),
            );
            if !line.is_empty() {
                guidance_lines.push(line);
            }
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

/// `text` whole when it fits in `share` bytes; otherwise its first third and
/// last two thirds around an omission line. The tail gets every byte the head
/// leaves, so the final lines are kept first.
fn cut_stream<'a>(text: &'a str, share: usize, label: &str) -> CutStream<'a> {
    if text.len() <= share {
        return CutStream {
            text: text.to_string(),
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
        head,
        tail,
        cut: true,
    }
}

fn omission_line(bytes: usize, label: &str) -> String {
    format!("[commandagent: {bytes} bytes of {label} omitted in history]")
}

fn marker_span_containing(text: &str, marker: &str, position: usize) -> Option<Range<usize>> {
    if marker.is_empty() || position == 0 || position >= text.len() {
        return None;
    }
    for (start, _) in text.match_indices(marker) {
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

fn avoid_head_cut(text: &str, marker: &str, mut end: usize) -> usize {
    loop {
        let before = end;
        if let Some(span) = marker_span_containing(text, marker, end) {
            end = span.start;
        }
        if end > 0
            && text.as_bytes()[end - 1] == b'\r'
            && (end == text.len() || text.as_bytes()[end] == b'\n')
        {
            end -= 1;
        }
        if end == before {
            break;
        }
    }
    end
}

fn avoid_tail_cut(text: &str, marker: &str, mut start: usize) -> usize {
    loop {
        let before = start;
        if let Some(span) = marker_span_containing(text, marker, start) {
            start = span.end;
        }
        if start > 0
            && start < text.len()
            && text.as_bytes()[start - 1] == b'\r'
            && text.as_bytes()[start] == b'\n'
        {
            start += 1;
        }
        if start == before {
            break;
        }
    }
    start.min(text.len())
}

/// The longest prefix of `text` within `budget` bytes that ends on a char
/// boundary, preferring the end of a whole line when one is near the end.
fn cut_head(text: &str, budget: usize) -> &str {
    let mut end = budget.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    if end == text.len() {
        return &text[..end];
    }
    let newline = text[..end].rfind('\n');
    let old_candidate = match newline {
        Some(newline) if newline >= end / 2 => newline,
        _ => end,
    };
    let mut candidate = old_candidate;
    let mut partial_candidate = false;
    if let Some(newline) = newline
        && newline >= end / 2
    {
        let next_start = newline + 1;
        if next_start < end
            && let Some(next_offset) = text[next_start..].find('\n')
            && next_offset > budget
        {
            candidate = end;
            partial_candidate = true;
        }
    }
    let marker = active_marker();
    let mut chosen = avoid_head_cut(text, &marker, candidate);
    if partial_candidate && chosen <= old_candidate + 1 {
        chosen = avoid_head_cut(text, &marker, old_candidate);
    } else if chosen == 0 && candidate > 0 {
        chosen = candidate;
    }
    let mut head = &text[..chosen];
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
    if start == 0 {
        return text;
    }
    let tail = &text[start..];
    let newline = tail.find('\n');
    let old_start = match newline {
        Some(newline) if newline < tail.len() / 2 => start + newline + 1,
        _ => start,
    };
    let mut candidate = old_start;
    let mut partial_candidate = false;
    let mut line_body_end = old_start;
    if let Some(newline) = newline
        && newline < tail.len() / 2
        && old_start > start
    {
        let abs_newline = start + newline;
        let body_end = if abs_newline > 0 && text.as_bytes()[abs_newline - 1] == b'\r' {
            abs_newline - 1
        } else {
            abs_newline
        };
        let line_start = text[..abs_newline]
            .rfind('\n')
            .map(|index| index + 1)
            .unwrap_or(0);
        let line_len = abs_newline - line_start;
        if line_len > budget && start < body_end {
            candidate = start;
            partial_candidate = true;
            line_body_end = body_end;
        }
    }
    let marker = active_marker();
    let mut chosen = avoid_tail_cut(text, &marker, candidate);
    if partial_candidate && chosen >= line_body_end {
        chosen = old_start;
    } else if chosen >= text.len() && candidate < text.len() {
        chosen = candidate;
    }
    &text[chosen..]
}

#[cfg(test)]
mod tests;
