//! Issue #1079: the report catalog scope used while a report is rendered, and
//! the fixed pieces of a report masked as a whole.

// While a report is rendered, the report catalog (the registered values and
// their pieces) is installed here, so a value cut to a length limit is masked
// with it first. Outside a report the run's catalog is used.
thread_local! {
    static REPORT_SCOPE: std::cell::RefCell<Option<crate::sensitive_data::RedactionContext>> =
        const { std::cell::RefCell::new(None) };
}

pub(crate) struct ReportScope {
    previous: Option<crate::sensitive_data::RedactionContext>,
}

impl ReportScope {
    pub(crate) fn enter(context: Option<crate::sensitive_data::RedactionContext>) -> Self {
        let previous = REPORT_SCOPE.with(|scope| {
            let mut scope = scope.borrow_mut();
            let previous = scope.clone();
            if context.is_some() {
                *scope = context;
            }
            previous
        });
        Self { previous }
    }

    /// Enter `context` only when no report scope is active, so a caller's
    /// path scope is not replaced by the thread's current one.
    pub(crate) fn enter_if_absent(
        context: impl FnOnce() -> Option<crate::sensitive_data::RedactionContext>,
    ) -> Self {
        let active = REPORT_SCOPE.with(|scope| scope.borrow().is_some());
        Self::enter(if active { None } else { context() })
    }
}

impl Drop for ReportScope {
    fn drop(&mut self) {
        let previous = self.previous.take();
        REPORT_SCOPE.with(|scope| *scope.borrow_mut() = previous);
    }
}

pub(crate) fn active_report_context(
    events_path: Option<&std::path::Path>,
    workspace_root: Option<&std::path::Path>,
) -> Option<crate::sensitive_data::RedactionContext> {
    crate::sensitive_data::report_context_for(events_path, workspace_root)
}

pub(super) fn flatten_newlines(value: &str) -> String {
    value.replace(['\n', '\r'], " ")
}

pub(super) fn collapse_whitespace(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The legacy secret-like token heuristic, preserving whitespace and
/// indentation. A token is replaced by `marker` when it starts with `sk-` or
/// `AIza` (case-sensitive) or contains `api_key` (case-insensitive).
fn secret_like(value: &str, marker: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for piece in value.split_inclusive(|ch: char| ch.is_whitespace()) {
        let token = piece.trim_end_matches(char::is_whitespace);
        let lead = token
            .char_indices()
            .find(|(_, ch)| ch.is_alphanumeric() || *ch == '_')
            .map(|(index, _)| index)
            .unwrap_or(0);
        let tail = token[lead..]
            .char_indices()
            .rev()
            .find(|(_, ch)| ch.is_alphanumeric() || *ch == '_')
            .map(|(index, ch)| lead + index + ch.len_utf8())
            .unwrap_or(lead);
        let core = &token[lead..tail];
        if core.starts_with("sk-")
            || core.starts_with("AIza")
            || core.to_ascii_lowercase().contains("api_key")
        {
            out.push_str(&token[..lead]);
            out.push_str(marker);
            out.push_str(&token[tail..]);
            out.push_str(&piece[token.len()..]);
        } else {
            out.push_str(piece);
        }
    }
    out
}

fn home_paths(value: &str) -> String {
    let mut out = value.to_string();
    for prefix in ["/Users/", "/home/"] {
        let mut search_from = 0usize;
        while let Some(relative_start) = out[search_from..].find(prefix) {
            let start = search_from + relative_start;
            let name_start = start + prefix.len();
            let Some(rest_end) = out[name_start..].find('/') else {
                break;
            };
            let name_end = name_start + rest_end;
            if &out[name_start..name_end] == "<user>" {
                search_from = name_end;
                continue;
            }
            out.replace_range(name_start..name_end, "<user>");
            search_from = name_start + "<user>".len();
        }
    }
    out
}

pub(super) fn legacy_heuristics(value: &str, marker: &str) -> String {
    home_paths(&secret_like(value, marker))
}

pub(super) fn snippet_secret_like(value: &str, marker: &str) -> String {
    value
        .split_whitespace()
        .map(|part| {
            if part.starts_with("sk-")
                || part.starts_with("AIza")
                || part.to_ascii_lowercase().contains("api_key")
            {
                marker
            } else {
                part
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn snippet_heuristics(value: &str, marker: &str) -> String {
    home_paths(&snippet_secret_like(value, marker))
}

enum FieldHeading<'a> {
    Formatted(&'a str),
    Boundary,
}

fn match_heading<'a>(
    line: &str,
    field_headings: &'a [&str],
    boundary_headings: &'a [&str],
) -> Option<FieldHeading<'a>> {
    let formatted = field_headings
        .iter()
        .filter(|heading| line.starts_with(**heading))
        .map(|heading| (*heading, FieldHeading::Formatted(heading)));
    let boundary = boundary_headings
        .iter()
        .filter(|heading| line.starts_with(**heading))
        .map(|heading| (*heading, FieldHeading::Boundary));
    formatted
        .chain(boundary)
        .max_by_key(|(heading, _)| heading.len())
        .map(|(_, kind)| kind)
}

/// Split a formatted layout on fixed heading prefixes. A formatted heading
/// owns its whole continuation block; a boundary heading is a single line and
/// never absorbs the next line. Unmatched lines stay independent and take the
/// opt-in line cap.
fn format_fields<F>(
    text: &str,
    field_headings: &[&str],
    boundary_headings: &[&str],
    line_cap: Option<usize>,
    format_field: &F,
) -> String
where
    F: Fn(&str, &str) -> Option<String>,
{
    if field_headings.is_empty() && boundary_headings.is_empty() {
        return text.to_string();
    }
    let heading_for = |line: &str| match_heading(line, field_headings, boundary_headings);
    let lines: Vec<&str> = text.split('\n').collect();
    let mut output = Vec::with_capacity(lines.len());
    let mut index = 0usize;
    while index < lines.len() {
        match heading_for(lines[index]) {
            Some(FieldHeading::Boundary) => {
                output.push(lines[index].to_string());
                index += 1;
            }
            Some(FieldHeading::Formatted(heading)) => {
                let mut end = index + 1;
                while end < lines.len() && heading_for(lines[end]).is_none() {
                    end += 1;
                }
                let mut content = lines[index][heading.len()..].to_string();
                for line in &lines[index + 1..end] {
                    content.push('\n');
                    content.push_str(line);
                }
                if let Some(formatted) = format_field(heading, &content) {
                    let value = match line_cap {
                        Some(cap) if formatted.chars().count() > cap => {
                            super::truncate_whole_tokens(&formatted, cap)
                        }
                        _ => formatted,
                    };
                    output.push(format!("{heading}{value}"));
                } else {
                    output.extend(lines[index..end].iter().map(|line| (*line).to_string()));
                }
                index = end;
            }
            None => {
                let line = match line_cap {
                    Some(cap) if lines[index].chars().count() > cap => {
                        super::truncate_whole_tokens(lines[index], cap)
                    }
                    _ => lines[index].to_string(),
                };
                output.push(line);
                index += 1;
            }
        }
    }
    output.join("\n")
}

fn fill_template(template: &str, marker: &str) -> String {
    template.replace("{marker}", marker)
}

fn finish_sink(
    context: Option<&crate::sensitive_data::RedactionContext>,
    formatted: String,
    fail_closed_template: Option<&'static str>,
) -> String {
    match context {
        Some(context) if crate::sensitive_data::report_still_holds(context, &formatted) => {
            let build = |marker: &str| match fail_closed_template {
                Some(template) => fill_template(template, marker),
                None => marker.to_string(),
            };
            let marker =
                crate::sensitive_data::safe_masking_marker(context, |marker| vec![build(marker)]);
            match marker {
                Some(marker) => build(&marker),
                None => String::new(),
            }
        }
        _ => formatted,
    }
}

/// The one final text sink for a rendered output: resolve the scope once,
/// scrub the whole raw text once with its report catalog, then apply legacy
/// heuristics. When the scope is known, verify the finished output with the
/// whitespace-folded last check and fail closed to a safe marker or a
/// compile-time template supplied by the caller.
pub(crate) fn final_sink(
    raw: &str,
    events_path: Option<&std::path::Path>,
    workspace_root: Option<&std::path::Path>,
) -> String {
    final_sink_with_format(
        raw,
        events_path,
        workspace_root,
        &[],
        &[],
        None,
        None,
        |_, _| None,
    )
}

/// The shared final sink for a layout whose fields are delimited by fixed
/// heading prefixes. Scrubbing happens once on the raw text; formatted fields
/// own their whole continuation block, boundary headings are single lines,
/// and unmatched lines stay independent. The last check runs on the finished
/// output; on a hit only the caller's constant template (with `{marker}`) or
/// a fixed safe marker is returned.
#[allow(
    clippy::too_many_arguments,
    reason = "the shared sink keeps scope, field layout, cap and fail-closed template explicit"
)]
pub(crate) fn final_sink_with_format<F>(
    raw: &str,
    events_path: Option<&std::path::Path>,
    workspace_root: Option<&std::path::Path>,
    field_headings: &[&str],
    boundary_headings: &[&str],
    line_cap: Option<usize>,
    fail_closed_template: Option<&'static str>,
    format_field: F,
) -> String
where
    F: Fn(&str, &str) -> Option<String>,
{
    let context = active_report_context(events_path, workspace_root);
    let marker = context
        .as_ref()
        .map(|context| context.marker().to_string())
        .unwrap_or_else(|| crate::sensitive_data::REDACTED.to_string());
    let scrubbed = match &context {
        Some(context) => context.scrub_text(raw),
        None => raw.to_string(),
    };
    let heuristics = legacy_heuristics(&scrubbed, &marker);
    let formatted = format_fields(
        &heuristics,
        field_headings,
        boundary_headings,
        line_cap,
        &format_field,
    );
    finish_sink(context.as_ref(), formatted, fail_closed_template)
}

pub(super) fn scrub_for_snippet(body: &str) -> String {
    REPORT_SCOPE
        .with(|scope| {
            scope
                .borrow()
                .as_ref()
                .map(|context| context.scrub_text(body))
        })
        .unwrap_or_else(|| crate::sensitive_data::scrub_active(body))
}

/// Issue #1079 rule 4: the fixed pieces that stay in a report masked as a
/// whole, for every language.
pub(crate) fn masked_report_pieces() -> &'static [String] {
    static PIECES: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    PIECES.get_or_init(|| {
        let mut pieces = super::human_summary::masked_pieces();
        pieces.extend(masked_gate_pieces());
        pieces.retain(|piece| !piece.trim().is_empty());
        pieces.sort();
        pieces.dedup();
        pieces
    })
}

/// The Gate 3/Gate 4 transcript entry and display masked as a whole: the
/// heading and the `Sheet path:` label stay; everything else is the marker.
pub fn masked_gate_transcript(full: bool, marker: &str) -> String {
    format!("# {}\n\n{marker}\n\nSheet path: {marker}", gate_title(full))
}

pub fn masked_gate_display(full: bool, marker: &str) -> String {
    format!("# {}\n\n{marker}", gate_title(full))
}

fn gate_title(full: bool) -> &'static str {
    if full {
        "Gate 3 — Acceptance"
    } else {
        "Gate 4 — Failure and next action"
    }
}

fn masked_gate_pieces() -> Vec<String> {
    const CUT: &str = "\u{0}";
    let mut pieces = Vec::new();
    for full in [true, false] {
        let gate = if full { "Gate 3" } else { "Gate 4" };
        // As `transcript::append` writes it, one entry after another.
        let entry = format!(
            "{CUT}\n\n\n## {gate}\n\n{}\n\n{CUT}",
            masked_gate_transcript(full, CUT)
        );
        pieces.extend(entry.split(CUT).map(str::to_string));
        pieces.extend(
            masked_gate_display(full, CUT)
                .split(CUT)
                .map(str::to_string),
        );
    }
    pieces
}
