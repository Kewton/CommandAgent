//! Tool-layer spill marker parsing and history-layer guidance rendering for
//! `Bash` results (Issue #1416).

use super::BASH_HISTORY_MAX_BYTES;

pub(super) const HISTORY_GUIDANCE_MAX_BYTES: usize = 1_536;

const MARKER_PREFIX: &str = "[commandagent: bash output truncated: ";
const RESULT_KEPT_PHRASE: &str = "a result keeps at most";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Stream {
    Stdout,
    Stderr,
}

impl Stream {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum GuidanceKind {
    SavedLines {
        path: String,
        sed_end: usize,
    },
    SavedBytes {
        path: String,
        start_byte: usize,
        len_bytes: usize,
    },
    TruncatedFile {
        path: String,
        original_bytes: usize,
        head_lines: usize,
    },
    NotSaved {
        reason: String,
    },
}

impl GuidanceKind {
    pub(super) fn path(&self) -> Option<&str> {
        match self {
            Self::SavedLines { path, .. }
            | Self::SavedBytes { path, .. }
            | Self::TruncatedFile { path, .. } => Some(path),
            Self::NotSaved { .. } => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MarkerNumbers {
    pub byte_basis: bool,
    pub omitted_start: usize,
    pub omitted_end: usize,
    pub omitted_count: usize,
    pub omitted_bytes: usize,
    pub total_lines: usize,
    pub byte_start_line: usize,
    pub byte_end_line: usize,
    pub head_len: usize,
    pub tail_len: usize,
}

#[derive(Debug, Clone)]
pub(super) struct ParsedMarker {
    pub stream: Stream,
    pub base_marker: String,
    pub numbers: MarkerNumbers,
    pub guidance: GuidanceKind,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct HistoryView<'a> {
    pub head: &'a str,
    pub tail: &'a str,
    pub head_ends_at_newline: bool,
    pub tail_starts_line: bool,
    pub length_changed: bool,
}

#[derive(Debug, Clone)]
pub(super) struct GuidanceEntry {
    pub marker: ParsedMarker,
    pub path_redacted: bool,
    pub max_len: usize,
}

impl GuidanceEntry {
    pub(super) fn cost(&self) -> usize {
        self.max_len + 1
    }
}

pub(super) fn parse_markers(content: &str) -> Vec<ParsedMarker> {
    let mut markers = Vec::new();
    let mut line_start = 0usize;
    while line_start <= content.len() {
        let line_end = content[line_start..]
            .find('\n')
            .map(|offset| line_start + offset)
            .unwrap_or(content.len());
        let line = &content[line_start..line_end];
        if line.starts_with(MARKER_PREFIX)
            && line.contains("]; ")
            && let Some(marker) = parse_marker_line(content, line_start, line_end, line)
        {
            markers.push(marker);
        }
        if line_end == content.len() {
            break;
        }
        line_start = line_end + 1;
    }
    markers
}

pub(super) fn heading_position(
    text: &str,
    line_start: usize,
    head_len: usize,
) -> Option<(usize, Stream)> {
    let (pos, stream, _head_text, _extra) = locate_head(text, line_start, head_len)?;
    Some((pos, stream))
}

fn parse_marker_line(
    content: &str,
    line_start: usize,
    line_end: usize,
    line: &str,
) -> Option<ParsedMarker> {
    let separator = line.find("]; ")?;
    let base_marker = &line[..=separator];
    let guidance_text = &line[separator + 3..];
    let numbers = parse_base_marker(base_marker)?;
    let guidance = parse_guidance(guidance_text)?;
    validate_guidance_numbers(&numbers, &guidance)?;
    if content.as_bytes().get(line_end) != Some(&b'\n') {
        return None;
    }

    let head_len = numbers.head_len;
    let (_heading_end, stream, head_text, _extra_newline) =
        locate_head(content, line_start, head_len)?;
    let tail_len = numbers.tail_len;
    let tail_start = line_end.checked_add(1)?;
    let tail_end = tail_start.checked_add(tail_len)?;
    if tail_end > content.len() {
        return None;
    }
    if tail_end < content.len() {
        let rest = &content[tail_end..];
        let boundary_ok =
            rest.starts_with("\nstderr:\n") || rest.as_bytes().first() == Some(&b'\n');
        if !boundary_ok {
            return None;
        }
    }
    let tail_text = &content[tail_start..tail_end];
    validate_geometry_text(&numbers, head_text, tail_text)?;

    Some(ParsedMarker {
        stream,
        base_marker: base_marker.to_string(),
        numbers,
        guidance,
    })
}

fn locate_head(
    content: &str,
    line_start: usize,
    head_len: usize,
) -> Option<(usize, Stream, &str, bool)> {
    if let Some(pos) = line_start.checked_sub(head_len)
        && let Some(stream) = heading_stream(&content[..pos])
    {
        return Some((pos, stream, &content[pos..line_start], false));
    }
    if head_len > 0
        && let Some(pos) = line_start.checked_sub(head_len + 1)
    {
        let extra = content.as_bytes().get(line_start - 1);
        if extra == Some(&b'\n')
            && !content[pos..line_start - 1].ends_with('\n')
            && let Some(stream) = heading_stream(&content[..pos])
        {
            return Some((pos, stream, &content[pos..line_start - 1], true));
        }
    }
    None
}

fn heading_stream(prefix: &str) -> Option<Stream> {
    if prefix.ends_with("\nstderr:\n") {
        Some(Stream::Stderr)
    } else if prefix == "stdout:\n" || prefix.ends_with("\nstdout:\n") {
        Some(Stream::Stdout)
    } else {
        None
    }
}

fn validate_geometry_text(numbers: &MarkerNumbers, head_text: &str, tail_text: &str) -> Option<()> {
    let head_newlines = head_text.bytes().filter(|byte| *byte == b'\n').count();
    let tail_lines = tail_text.lines().count();
    if numbers.total_lines == 0
        || numbers.head_len != head_text.len()
        || numbers.tail_len != tail_text.len()
    {
        return None;
    }
    if numbers.byte_basis {
        if numbers.omitted_start != numbers.head_len + 1 {
            return None;
        }
        if numbers.omitted_end < numbers.omitted_start {
            return None;
        }
        if numbers.omitted_bytes != numbers.omitted_end - numbers.omitted_start + 1 {
            return None;
        }
        if numbers.byte_start_line != head_newlines + 1 {
            return None;
        }
        if numbers.byte_start_line == 0
            || numbers.byte_end_line < numbers.byte_start_line
            || numbers.byte_end_line > numbers.total_lines
        {
            return None;
        }
    } else {
        let first = numbers.omitted_start;
        let last = numbers.omitted_end;
        let total = numbers.total_lines;
        if first == 0 || first > last || last > total {
            return None;
        }
        if numbers.omitted_count != last - first + 1 {
            return None;
        }
        if numbers.omitted_bytes == 0 {
            return None;
        }
        if first != head_newlines + 1 {
            return None;
        }
        if last != total.saturating_sub(tail_lines) {
            return None;
        }
    }
    Some(())
}

fn validate_guidance_numbers(numbers: &MarkerNumbers, guidance: &GuidanceKind) -> Option<()> {
    match guidance {
        GuidanceKind::SavedLines {
            path,
            sed_end: sed_end_guidance,
        } => {
            if numbers.byte_basis {
                return None;
            }
            let first = numbers.omitted_start;
            let last = numbers.omitted_end;
            let expected_end = first.saturating_add(199).min(last.max(first));
            if *sed_end_guidance != expected_end {
                return None;
            }
            validate_spill_path(path)?;
        }
        GuidanceKind::SavedBytes {
            path,
            start_byte,
            len_bytes,
        } => {
            if !numbers.byte_basis {
                return None;
            }
            if *start_byte != numbers.head_len + 1
                || *start_byte != numbers.omitted_start
                || *len_bytes != numbers.omitted_bytes
            {
                return None;
            }
            validate_spill_path(path)?;
        }
        GuidanceKind::TruncatedFile {
            path,
            original_bytes,
            head_lines,
        } => {
            let total = numbers
                .head_len
                .checked_add(numbers.omitted_bytes)?
                .checked_add(numbers.tail_len)?;
            if *original_bytes != total {
                return None;
            }
            if *head_lines == 0 || *head_lines > numbers.total_lines {
                return None;
            }
            validate_spill_path(path)?;
        }
        GuidanceKind::NotSaved { reason } => {
            if !valid_not_saved_reason(reason) {
                return None;
            }
        }
    }
    Some(())
}

fn valid_not_saved_reason(reason: &str) -> bool {
    matches!(
        reason,
        "unsafe_dir" | "spill_limit" | "io_error" | "unsupported_platform" | "cleanup_unsafe"
    )
}

fn validate_spill_path(path: &str) -> Option<()> {
    if !path.starts_with('/') {
        return None;
    }
    let (dir, file) = path.rsplit_once('/')?;
    let dir_name = dir.rsplit('/').next().unwrap_or(dir);
    if dir_name != "bash" {
        return None;
    }
    let stem = file.strip_suffix(".log")?;
    let (digits, stream) = stem.split_once('-')?;
    if digits.len() < 3 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if stream != "stdout" && stream != "stderr" {
        return None;
    }
    Some(())
}

struct Cursor<'a> {
    text: &'a str,
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(text: &'a str) -> Self {
        Self { text, pos: 0 }
    }

    fn rest(&self) -> &'a str {
        &self.text[self.pos..]
    }

    fn consume(&mut self, literal: &str) -> Option<()> {
        if self.rest().starts_with(literal) {
            self.pos += literal.len();
            Some(())
        } else {
            None
        }
    }

    fn parse_usize(&mut self) -> Option<usize> {
        let digits = self
            .rest()
            .bytes()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        if digits == 0 {
            return None;
        }
        let value = self.rest()[..digits].parse().ok()?;
        self.pos += digits;
        Some(value)
    }

    fn parse_spill_token(&mut self) -> Option<String> {
        let rest = self.rest();
        if let Some(after_quote) = rest.strip_prefix('\'') {
            let mut out = String::new();
            let mut remainder = after_quote;
            loop {
                let end = remainder.find('\'')?;
                out.push_str(&remainder[..end]);
                remainder = &remainder[end + 1..];
                if let Some(next) = remainder.strip_prefix("\\''") {
                    out.push('\'');
                    remainder = next;
                } else {
                    break;
                }
            }
            self.pos += rest.len() - remainder.len();
            if out.is_empty() {
                return None;
            }
            Some(out)
        } else {
            let len = rest
                .bytes()
                .take_while(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'/' | b'-')
                })
                .count();
            if len == 0 {
                return None;
            }
            let token = rest[..len].to_string();
            self.pos += len;
            Some(token)
        }
    }

    fn is_end(&self) -> bool {
        self.pos == self.text.len()
    }
}

fn parse_guidance(text: &str) -> Option<GuidanceKind> {
    let mut cursor = Cursor::new(text);
    if cursor.consume("full output saved to ").is_some() {
        let first = cursor.parse_spill_token()?;
        if cursor
            .consume("; read the omitted lines with sed -n '")
            .is_some()
        {
            let _sed_start = cursor.parse_usize()?;
            cursor.consume(",")?;
            let sed_end = cursor.parse_usize()?;
            cursor.consume("p' ")?;
            let second = cursor.parse_spill_token()?;
            cursor.consume(" or grep -n PATTERN ")?;
            let third = cursor.parse_spill_token()?;
            cursor.consume(" (at most 200 lines per call)")?;
            if !cursor.is_end() {
                return None;
            }
            if first != second || first != third {
                return None;
            }
            return Some(GuidanceKind::SavedLines {
                path: first,
                sed_end,
            });
        }
        if cursor
            .consume("; read the omitted bytes with tail -c +")
            .is_some()
        {
            let start_byte = cursor.parse_usize()?;
            cursor.consume(" ")?;
            let second = cursor.parse_spill_token()?;
            cursor.consume(" | head -c ")?;
            let len_bytes = cursor.parse_usize()?;
            cursor.consume(" or grep -n -o PATTERN ")?;
            let third = cursor.parse_spill_token()?;
            if !cursor.is_end() {
                return None;
            }
            if first != second || first != third {
                return None;
            }
            return Some(GuidanceKind::SavedBytes {
                path: first,
                start_byte,
                len_bytes,
            });
        }
        return None;
    }
    if cursor
        .consume("truncated output (first 2 MiB and last 2 MiB of ")
        .is_some()
    {
        let original_bytes = cursor.parse_usize()?;
        cursor.consume(" bytes) saved to ")?;
        let first = cursor.parse_spill_token()?;
        cursor.consume("; original lines 1-")?;
        let head_lines = cursor.parse_usize()?;
        cursor
            .consume(" keep their numbers, the gap is marked in the file; use grep -n PATTERN ")?;
        let second = cursor.parse_spill_token()?;
        if !cursor.is_end() || first != second {
            return None;
        }
        return Some(GuidanceKind::TruncatedFile {
            path: first,
            original_bytes,
            head_lines,
        });
    }
    if cursor.consume("full output not saved: ").is_some() {
        let reason = cursor.rest().to_string();
        return Some(GuidanceKind::NotSaved { reason });
    }
    None
}

fn parse_base_marker(base: &str) -> Option<MarkerNumbers> {
    let mut cursor = Cursor::new(base);
    cursor.consume(MARKER_PREFIX)?;
    if cursor.consume("omitted lines ").is_some() {
        let omitted_start = cursor.parse_usize()?;
        cursor.consume("-")?;
        let omitted_end = cursor.parse_usize()?;
        cursor.consume(" (")?;
        let omitted_count = cursor.parse_usize()?;
        cursor.consume(" lines, ")?;
        let omitted_bytes = cursor.parse_usize()?;
        cursor.consume(" bytes) of ")?;
        let total_lines = cursor.parse_usize()?;
        cursor.consume("; kept first ")?;
        let head_len = cursor.parse_usize()?;
        cursor.consume(" and last ")?;
        let tail_len = cursor.parse_usize()?;
        cursor.consume(" bytes]")?;
        if !cursor.is_end() {
            return None;
        }
        return Some(MarkerNumbers {
            byte_basis: false,
            omitted_start,
            omitted_end,
            omitted_count,
            omitted_bytes,
            total_lines,
            byte_start_line: 0,
            byte_end_line: 0,
            head_len,
            tail_len,
        });
    }
    if cursor.consume("omitted bytes ").is_some() {
        let omitted_start = cursor.parse_usize()?;
        cursor.consume("-")?;
        let omitted_end = cursor.parse_usize()?;
        cursor.consume(" (")?;
        let omitted_bytes = cursor.parse_usize()?;
        cursor.consume(" bytes) on line")?;
        if cursor.consume(" ").is_some() {
            let byte_start_line = cursor.parse_usize()?;
            cursor.consume(" of ")?;
            let total_lines = cursor.parse_usize()?;
            cursor.consume("; kept first ")?;
            let head_len = cursor.parse_usize()?;
            cursor.consume(" and last ")?;
            let tail_len = cursor.parse_usize()?;
            cursor.consume(" bytes]")?;
            if !cursor.is_end() {
                return None;
            }
            return Some(MarkerNumbers {
                byte_basis: true,
                omitted_start,
                omitted_end,
                omitted_count: omitted_bytes,
                omitted_bytes,
                total_lines,
                byte_start_line,
                byte_end_line: byte_start_line,
                head_len,
                tail_len,
            });
        }
        if cursor.consume("s ").is_some() {
            let byte_start_line = cursor.parse_usize()?;
            cursor.consume("-")?;
            let byte_end_line = cursor.parse_usize()?;
            cursor.consume(" of ")?;
            let total_lines = cursor.parse_usize()?;
            cursor.consume("; kept first ")?;
            let head_len = cursor.parse_usize()?;
            cursor.consume(" and last ")?;
            let tail_len = cursor.parse_usize()?;
            cursor.consume(" bytes]")?;
            if !cursor.is_end() {
                return None;
            }
            return Some(MarkerNumbers {
                byte_basis: true,
                omitted_start,
                omitted_end,
                omitted_count: omitted_bytes,
                omitted_bytes,
                total_lines,
                byte_start_line,
                byte_end_line,
                head_len,
                tail_len,
            });
        }
        return None;
    }
    None
}

fn line_count_in_visible_head(head: &str) -> usize {
    head.bytes().filter(|byte| *byte == b'\n').count()
}

pub(super) fn complete_tail_lines(tail: &str, tail_starts_line: bool) -> usize {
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

fn byte_basis_ranges(
    marker: &ParsedMarker,
    view: &HistoryView<'_>,
) -> (usize, usize, usize, usize, usize, usize) {
    let numbers = &marker.numbers;
    let total_bytes = numbers
        .head_len
        .saturating_add(numbers.omitted_bytes)
        .saturating_add(numbers.tail_len);
    let head_visible = view.head.len().min(numbers.head_len);
    let tail_visible = view.tail.len().min(numbers.tail_len);
    let start_byte = head_visible.saturating_add(1);
    let end_byte = total_bytes.saturating_sub(tail_visible).max(start_byte);
    let omitted = end_byte.saturating_sub(start_byte).saturating_add(1);
    let command_start = if view.length_changed { 1 } else { start_byte };
    let command_len = omitted.clamp(1, 3_000);
    (
        start_byte,
        end_byte,
        total_bytes,
        command_start,
        command_len,
        omitted,
    )
}

fn line_basis_ranges(
    marker: &ParsedMarker,
    view: &HistoryView<'_>,
) -> (usize, usize, usize, usize) {
    let first = 1 + line_count_in_visible_head(view.head) + usize::from(view.head_ends_at_newline);
    let total = marker.numbers.total_lines;
    let complete = complete_tail_lines(view.tail, view.tail_starts_line);
    let last = total.saturating_sub(complete);
    let total_bytes = marker
        .numbers
        .head_len
        .saturating_add(marker.numbers.omitted_bytes)
        .saturating_add(marker.numbers.tail_len);
    let average = (total_bytes / total.max(1)).max(1);
    let count = (3_000 / average).clamp(1, 200);
    let sed_end = first.saturating_add(count - 1).min(last);
    (first, last, total, sed_end)
}

pub(super) fn render_guidance_line(
    marker: &ParsedMarker,
    view: &HistoryView<'_>,
    path_redacted: bool,
) -> String {
    let stream = marker.stream.as_str();
    let numbers = &marker.numbers;
    if numbers.byte_basis {
        let (start_byte, end_byte, total_bytes, command_start, command_len, _) =
            byte_basis_ranges(marker, view);
        match &marker.guidance {
            GuidanceKind::NotSaved { reason } => format!(
                "[commandagent: full {stream} output not saved: {reason}; bytes {start_byte}-{end_byte} of {total_bytes} are omitted above; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
            ),
            GuidanceKind::TruncatedFile {
                path, head_lines, ..
            } if path_redacted => {
                let _ = path;
                let _ = head_lines;
                format!(
                    "[commandagent: truncated {stream} saved, but its path is redacted here; bytes {start_byte}-{end_byte} of {total_bytes} are omitted above; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
                )
            }
            GuidanceKind::TruncatedFile {
                path, head_lines, ..
            } => {
                let quoted = crate::tools::output_spill::quote_spill_path(path);
                format!(
                    "[commandagent: truncated {stream} saved to {quoted}; bytes {start_byte}-{end_byte} of {total_bytes} are omitted above; read them with tail -c +{command_start} {quoted} | head -c {command_len} or grep -n -o PATTERN {quoted}; original lines 1-{head_lines} keep their numbers; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
                )
            }
            GuidanceKind::SavedBytes { path, .. } if path_redacted => {
                let _ = path;
                format!(
                    "[commandagent: full {stream} saved, but its path is redacted here; bytes {start_byte}-{end_byte} of {total_bytes} are omitted above; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
                )
            }
            GuidanceKind::SavedBytes { path, .. } => {
                let quoted = crate::tools::output_spill::quote_spill_path(path);
                format!(
                    "[commandagent: full {stream} saved to {quoted}; bytes {start_byte}-{end_byte} of {total_bytes} are omitted above; read them with tail -c +{command_start} {quoted} | head -c {command_len} or grep -n -o PATTERN {quoted}; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
                )
            }
            GuidanceKind::SavedLines { path, .. } => {
                let _ = path;
                unreachable!("line guidance cannot carry a byte-basis marker")
            }
        }
    } else {
        let (first, last, total, mut sed_end) = line_basis_ranges(marker, view);
        let truncated_head_lines = match &marker.guidance {
            GuidanceKind::TruncatedFile { head_lines, .. } => Some(*head_lines),
            _ => None,
        };
        let sed_end_option = match truncated_head_lines {
            Some(head_lines) if first > head_lines => None,
            Some(head_lines) => {
                sed_end = sed_end.min(head_lines);
                Some(sed_end)
            }
            None => Some(sed_end),
        };
        match &marker.guidance {
            GuidanceKind::NotSaved { reason } => format!(
                "[commandagent: full {stream} output not saved: {reason}; lines {first}-{last} of {total} are omitted above; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
            ),
            GuidanceKind::TruncatedFile { path, .. } if path_redacted => {
                let _ = path;
                format!(
                    "[commandagent: truncated {stream} saved, but its path is redacted here; lines {first}-{last} of {total} are omitted above; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
                )
            }
            GuidanceKind::TruncatedFile {
                path, head_lines, ..
            } => {
                let quoted = crate::tools::output_spill::quote_spill_path(path);
                let read = match sed_end_option {
                    Some(end) => {
                        format!("sed -n '{first},{end}p' {quoted} or grep -n PATTERN {quoted}")
                    }
                    None => format!("grep -n PATTERN {quoted}"),
                };
                format!(
                    "[commandagent: truncated {stream} saved to {quoted}; lines {first}-{last} of {total} are omitted above; read them with {read}; original lines 1-{head_lines} keep their numbers; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
                )
            }
            GuidanceKind::SavedLines { path, .. } if path_redacted => {
                let _ = path;
                format!(
                    "[commandagent: full {stream} saved, but its path is redacted here; lines {first}-{last} of {total} are omitted above; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
                )
            }
            GuidanceKind::SavedLines { path, .. } => {
                let quoted = crate::tools::output_spill::quote_spill_path(path);
                let end = sed_end_option.unwrap_or(sed_end);
                format!(
                    "[commandagent: full {stream} saved to {quoted}; lines {first}-{last} of {total} are omitted above; read them with sed -n '{first},{end}p' {quoted} or grep -n PATTERN {quoted}; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
                )
            }
            GuidanceKind::SavedBytes { .. } => {
                unreachable!("byte guidance cannot carry a line-basis marker")
            }
        }
    }
}

pub(super) fn max_guidance_len(marker: &ParsedMarker, path_redacted: bool) -> usize {
    let total_bytes = marker
        .numbers
        .head_len
        .saturating_add(marker.numbers.omitted_bytes)
        .saturating_add(marker.numbers.tail_len);
    let digits = total_bytes
        .max(marker.numbers.total_lines)
        .max(1)
        .to_string()
        .len()
        .max(4);
    let wide = 10usize.saturating_pow(digits as u32).saturating_sub(1);
    let wide = wide.max(1);
    let stream = marker.stream.as_str();
    match &marker.guidance {
        GuidanceKind::NotSaved { reason } => {
            if marker.numbers.byte_basis {
                format!(
                    "[commandagent: full {stream} output not saved: {reason}; bytes {wide}-{wide} of {wide} are omitted above; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
                )
                .len()
            } else {
                format!(
                    "[commandagent: full {stream} output not saved: {reason}; lines {wide}-{wide} of {wide} are omitted above; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
                )
                .len()
            }
        }
        GuidanceKind::SavedLines { path, .. } => {
            if path_redacted {
                format!(
                    "[commandagent: full {stream} saved, but its path is redacted here; lines {wide}-{wide} of {wide} are omitted above; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
                )
                .len()
            } else {
                let quoted = crate::tools::output_spill::quote_spill_path(path);
                format!(
                    "[commandagent: full {stream} saved to {quoted}; lines {wide}-{wide} of {wide} are omitted above; read them with sed -n '{wide},{wide}p' {quoted} or grep -n PATTERN {quoted}; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
                )
                .len()
            }
        }
        GuidanceKind::SavedBytes { path, .. } => {
            if path_redacted {
                format!(
                    "[commandagent: full {stream} saved, but its path is redacted here; bytes {wide}-{wide} of {wide} are omitted above; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
                )
                .len()
            } else {
                let quoted = crate::tools::output_spill::quote_spill_path(path);
                format!(
                    "[commandagent: full {stream} saved to {quoted}; bytes {wide}-{wide} of {wide} are omitted above; read them with tail -c +{wide} {quoted} | head -c {wide} or grep -n -o PATTERN {quoted}; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
                )
                .len()
            }
        }
        GuidanceKind::TruncatedFile {
            path, head_lines, ..
        } => {
            let _ = head_lines;
            if marker.numbers.byte_basis {
                if path_redacted {
                    format!(
                        "[commandagent: truncated {stream} saved, but its path is redacted here; bytes {wide}-{wide} of {wide} are omitted above; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
                    )
                    .len()
                } else {
                    let quoted = crate::tools::output_spill::quote_spill_path(path);
                    format!(
                        "[commandagent: truncated {stream} saved to {quoted}; bytes {wide}-{wide} of {wide} are omitted above; read them with tail -c +{wide} {quoted} | head -c {wide} or grep -n -o PATTERN {quoted}; original lines 1-{wide} keep their numbers; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
                    )
                    .len()
                }
            } else if path_redacted {
                format!(
                    "[commandagent: truncated {stream} saved, but its path is redacted here; lines {wide}-{wide} of {wide} are omitted above; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
                )
                .len()
            } else {
                let quoted = crate::tools::output_spill::quote_spill_path(path);
                format!(
                    "[commandagent: truncated {stream} saved to {quoted}; lines {wide}-{wide} of {wide} are omitted above; read them with sed -n '{wide},{wide}p' {quoted} or grep -n PATTERN {quoted}; original lines 1-{wide} keep their numbers; {RESULT_KEPT_PHRASE} {BASH_HISTORY_MAX_BYTES} bytes]"
                )
                .len()
            }
        }
    }
}

pub(super) fn select_entries(
    markers: Vec<ParsedMarker>,
    scrub: &dyn Fn(&str) -> String,
) -> (Vec<GuidanceEntry>, usize) {
    let entries: Vec<GuidanceEntry> = markers
        .into_iter()
        .map(|marker| {
            let path_redacted = marker
                .guidance
                .path()
                .is_some_and(|path| scrub(path) != path);
            let max_len = max_guidance_len(&marker, path_redacted);
            GuidanceEntry {
                marker,
                path_redacted,
                max_len,
            }
        })
        .collect();
    let mut kept = Vec::new();
    let mut total = 0usize;
    for entry in entries.into_iter().rev() {
        let cost = entry.cost();
        if cost > HISTORY_GUIDANCE_MAX_BYTES || total + cost > HISTORY_GUIDANCE_MAX_BYTES {
            break;
        }
        total += cost;
        kept.push(entry);
    }
    kept.reverse();
    (kept, total)
}
