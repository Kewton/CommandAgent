//! History-layer guidance rendering for structured Bash spill deliveries
//! (Issue #1416).

use crate::tools::output_spill::{SpillSave, StreamKind, quote_spill_path};

use super::BASH_HISTORY_MAX_BYTES;

pub(super) const HISTORY_GUIDANCE_MAX_BYTES: usize = 1_536;

const RESULT_KEPT_PHRASE: &str = "a result keeps at most";

pub(super) struct LineGuidance<'a> {
    pub stream: StreamKind,
    pub save: &'a SpillSave,
    pub path_redacted: bool,
    pub mapping_valid: bool,
    pub first: usize,
    pub last: usize,
    pub total: usize,
    pub sed_end: Option<usize>,
    pub dropped_bytes: u64,
}

pub(super) struct ByteGuidance<'a> {
    pub stream: StreamKind,
    pub save: &'a SpillSave,
    pub path_redacted: bool,
    pub mapping_valid: bool,
    pub start_byte: usize,
    pub end_byte: usize,
    pub total_bytes: usize,
    pub command_start: usize,
    pub command_len: usize,
    pub dropped_bytes: u64,
}

fn quoted_path(path: &str) -> String {
    quote_spill_path(path)
}

fn line_saved(input: &LineGuidance<'_>, saved: &crate::tools::output_spill::SavedSpill) -> String {
    let stream = input.stream.as_str();
    let path_redacted = input.path_redacted;
    let head_lines = saved.saved_head_lines;
    let dropped = input.dropped_bytes > 0 || saved.dropped_bytes > 0;
    if dropped {
        if path_redacted {
            return format!(
                "[commandagent: truncated {stream} saved, but its path is redacted here; part of it is omitted above; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
            );
        }
        let quoted = quoted_path(&saved.path.to_string_lossy());
        let (read, note) = match saved.original_head_lines {
            Some(lines) if lines > 0 => (
                format!(
                    "sed -n '1,{}p' {quoted} or grep -n PATTERN {quoted}",
                    200.min(lines)
                ),
                format!("; original lines 1-{lines} keep their numbers"),
            ),
            _ => (format!("grep -n PATTERN {quoted}"), String::new()),
        };
        return format!(
            "[commandagent: truncated {stream} saved to {quoted}; part of it is omitted above; read it with {read}{note}; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
        );
    }
    let mapping_valid = input.mapping_valid;
    let first = input.first;
    let last = input.last;
    let total = input.total;
    let sed_end = input.sed_end;
    let label = if saved.file_truncated {
        "truncated"
    } else {
        "full"
    };
    if path_redacted {
        if mapping_valid {
            format!(
                "[commandagent: {label} {stream} saved, but its path is redacted here; lines {first}-{last} of {total} are omitted above; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
            )
        } else {
            format!(
                "[commandagent: {label} {stream} saved, but its path is redacted here; part of it is omitted above; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
            )
        }
    } else {
        let quoted = quoted_path(&saved.path.to_string_lossy());
        if mapping_valid {
            let read = match sed_end {
                Some(end) => {
                    format!("sed -n '{first},{end}p' {quoted} or grep -n PATTERN {quoted}")
                }
                None => format!("grep -n PATTERN {quoted}"),
            };
            let note = if saved.file_truncated && head_lines > 0 {
                format!("; original lines 1-{head_lines} keep their numbers")
            } else {
                String::new()
            };
            format!(
                "[commandagent: {label} {stream} saved to {quoted}; lines {first}-{last} of {total} are omitted above; read them with {read}{note}; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
            )
        } else {
            let read = if saved.file_truncated {
                format!(
                    "sed -n '1,{}p' {quoted} or grep -n PATTERN {quoted}",
                    200.min(head_lines.max(1))
                )
            } else {
                format!("sed -n '1,200p' {quoted} or grep -n PATTERN {quoted}")
            };
            let note = if saved.file_truncated && head_lines > 0 {
                format!("; original lines 1-{head_lines} keep their numbers")
            } else {
                String::new()
            };
            format!(
                "[commandagent: {label} {stream} saved to {quoted}; part of it is omitted above; read it with {read}{note}; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
            )
        }
    }
}

pub(super) fn render_line_guidance(input: &LineGuidance<'_>) -> String {
    match input.save {
        SpillSave::Skipped(reason) => {
            let stream = input.stream.as_str();
            let reason = reason.as_str();
            if input.dropped_bytes > 0 {
                format!(
                    "[commandagent: truncated {stream} output not saved: {reason}; part of it is omitted above; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
                )
            } else if input.mapping_valid {
                format!(
                    "[commandagent: full {stream} output not saved: {reason}; lines {}-{} of {} are omitted above; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]",
                    input.first, input.last, input.total
                )
            } else {
                format!(
                    "[commandagent: full {stream} output not saved: {reason}; part of it is omitted above; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
                )
            }
        }
        SpillSave::Saved(saved) => line_saved(input, saved),
    }
}

fn byte_saved(input: &ByteGuidance<'_>, saved: &crate::tools::output_spill::SavedSpill) -> String {
    let stream_name = input.stream.as_str();
    let path_redacted = input.path_redacted;
    let head_lines = saved.saved_head_lines;
    let dropped = input.dropped_bytes > 0 || saved.dropped_bytes > 0;
    if dropped {
        if path_redacted {
            return format!(
                "[commandagent: truncated {stream_name} saved, but its path is redacted here; part of it is omitted above; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
            );
        }
        let quoted = quoted_path(&saved.path.to_string_lossy());
        let note = match saved.original_head_lines {
            Some(lines) if lines > 0 => format!("; original lines 1-{lines} keep their numbers"),
            _ => String::new(),
        };
        return format!(
            "[commandagent: truncated {stream_name} saved to {quoted}; part of it is omitted above; read it with tail -c +1 {quoted} | head -c 3000 or grep -n -o PATTERN {quoted}{note}; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
        );
    }
    let mapping_valid = input.mapping_valid;
    let start_byte = input.start_byte;
    let end_byte = input.end_byte;
    let total_bytes = input.total_bytes;
    let command_start = input.command_start;
    let command_len = input.command_len;
    let label = if saved.file_truncated {
        "truncated"
    } else {
        "full"
    };
    if path_redacted {
        if mapping_valid {
            format!(
                "[commandagent: {label} {stream_name} saved, but its path is redacted here; bytes {start_byte}-{end_byte} of {total_bytes} are omitted above; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
            )
        } else {
            format!(
                "[commandagent: {label} {stream_name} saved, but its path is redacted here; part of it is omitted above; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
            )
        }
    } else {
        let quoted = quoted_path(&saved.path.to_string_lossy());
        if mapping_valid {
            let note = if saved.file_truncated && head_lines > 0 {
                format!("; original lines 1-{head_lines} keep their numbers")
            } else {
                String::new()
            };
            format!(
                "[commandagent: {label} {stream_name} saved to {quoted}; bytes {start_byte}-{end_byte} of {total_bytes} are omitted above; read them with tail -c +{command_start} {quoted} | head -c {command_len} or grep -n -o PATTERN {quoted}{note}; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
            )
        } else {
            let note = if saved.file_truncated && head_lines > 0 {
                format!("; original lines 1-{head_lines} keep their numbers")
            } else {
                String::new()
            };
            format!(
                "[commandagent: {label} {stream_name} saved to {quoted}; part of it is omitted above; read it with tail -c +1 {quoted} | head -c 3000 or grep -n -o PATTERN {quoted}{note}; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
            )
        }
    }
}

pub(super) fn render_byte_guidance(input: &ByteGuidance<'_>) -> String {
    match input.save {
        SpillSave::Skipped(reason) => {
            let stream = input.stream.as_str();
            let reason = reason.as_str();
            if input.dropped_bytes > 0 {
                format!(
                    "[commandagent: truncated {stream} output not saved: {reason}; part of it is omitted above; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
                )
            } else if input.mapping_valid {
                format!(
                    "[commandagent: full {stream} output not saved: {reason}; bytes {}-{} of {} are omitted above; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]",
                    input.start_byte, input.end_byte, input.total_bytes
                )
            } else {
                format!(
                    "[commandagent: full {stream} output not saved: {reason}; part of it is omitted above; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
                )
            }
        }
        SpillSave::Saved(saved) => byte_saved(input, saved),
    }
}

fn wide_value(original_bytes: usize, original_lines: usize) -> usize {
    let digits = original_bytes
        .max(original_lines)
        .max(1)
        .to_string()
        .len()
        .max(4);
    10usize
        .saturating_pow(digits as u32)
        .saturating_sub(1)
        .max(1)
}

pub(super) fn max_line_guidance_len(
    stream: StreamKind,
    save: &SpillSave,
    path_redacted: bool,
    mapping_valid: bool,
    original_bytes: usize,
    original_lines: usize,
    dropped_bytes: u64,
) -> usize {
    let wide = wide_value(original_bytes, original_lines);
    let input = LineGuidance {
        stream,
        save,
        path_redacted,
        mapping_valid,
        first: wide,
        last: wide,
        total: wide,
        sed_end: Some(wide),
        dropped_bytes,
    };
    render_line_guidance(&input).len()
}

pub(super) fn max_byte_guidance_len(
    stream: StreamKind,
    save: &SpillSave,
    path_redacted: bool,
    mapping_valid: bool,
    original_bytes: usize,
    original_lines: usize,
    dropped_bytes: u64,
) -> usize {
    let wide = wide_value(original_bytes, original_lines);
    let input = ByteGuidance {
        stream,
        save,
        path_redacted,
        mapping_valid,
        start_byte: wide,
        end_byte: wide,
        total_bytes: wide,
        command_start: wide,
        command_len: wide,
        dropped_bytes,
    };
    render_byte_guidance(&input).len()
}
