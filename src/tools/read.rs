use std::path::Path;

use anyhow::bail;

use super::workspace_policy::{WorkspacePolicy, should_skip_path};
use crate::state::tool_history::READ_HISTORY_MAX_BYTES;

mod display;

const MAX_READ_BYTES: usize = 24_000;
const MAX_READ_LINES: usize = 400;
const SUMMARY_THRESHOLD_BYTES: usize = 6_000;
const SUMMARY_HEAD_LINES: usize = 120;
const SUMMARY_TAIL_LINES: usize = 80;

pub fn run(
    root: &Path,
    path: &Path,
    start_line: Option<usize>,
    end_line: Option<usize>,
    policy: WorkspacePolicy,
) -> anyhow::Result<String> {
    run_checked(root, None, path, start_line, end_line, policy)
}

/// The heading line of a Read of `path`, made from the same pair as
/// [`run_checked`]. A repeated Read uses it for its unchanged response, so
/// every heading Read prints comes from the current check (Issue #966).
pub(crate) fn heading(root: &Path, checked_root: Option<&Path>, path: &Path) -> String {
    display::heading(root, checked_root, path)
}

/// [`run`] for a target resolved by `path_guard::resolve_existing_checked`:
/// `checked_root` is the canonical root that resolution checked the target
/// against, and the heading is made from that pair (Issue #966). The checks,
/// the refusals, and the path that is opened are the same as [`run`].
pub fn run_checked(
    root: &Path,
    checked_root: Option<&Path>,
    path: &Path,
    start_line: Option<usize>,
    end_line: Option<usize>,
    policy: WorkspacePolicy,
) -> anyhow::Result<String> {
    run_checked_parts(root, checked_root, path, start_line, end_line, policy)
        .map(|output| output.text())
}

/// A Read result as two values (Issue #966): the heading made from the
/// checked pair, and the body. A heading may itself span lines (a path with a
/// LF), so the body is never recovered by cutting lines off the text.
pub(crate) struct ReadOutput {
    pub(crate) heading: String,
    pub(crate) body: String,
}

impl ReadOutput {
    /// The text a Read returns: the heading, a LF, and the body.
    pub(crate) fn text(&self) -> String {
        format!("{}\n{}", self.heading, self.body)
    }
}

/// Container-scope Read: open through a no-follow fd walk from `/` and decide
/// the target type from the opened fd's metadata.
pub(crate) fn run_container(
    root: &Path,
    prepared: &crate::tools::workspace_scope::paths::PreparedRead,
    start_line: Option<usize>,
    end_line: Option<usize>,
) -> anyhow::Result<String> {
    let mut file = if prepared.saved_output {
        crate::tools::workspace_scope::paths::open_saved_output(&prepared.resolved)?
    } else {
        crate::tools::dir_fd::open_read_absolute(&prepared.resolved)?
    };
    let metadata = file.metadata()?;
    let checked_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let heading = display::heading(root, Some(&checked_root), &prepared.resolved);
    if metadata.is_file() {
        use std::io::Read as _;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let content = crate::sensitive_data::scrub_file_content(
            root,
            String::from_utf8_lossy(&bytes).into_owned(),
        );
        if prepared.saved_output {
            let path = &prepared.resolved;
            return Ok(saved_output_text(
                heading, &content, path, start_line, end_line,
            ));
        }
        let body = read_body(&content, start_line, end_line);
        return Ok(ReadOutput { heading, body }.text());
    }
    if metadata.is_dir() {
        let mut entries = Vec::new();
        let mut excluded = 0usize;
        for entry in std::fs::read_dir(&prepared.resolved)? {
            let entry = entry?;
            let child = entry.path();
            let file_name = entry.file_name();
            let name = file_name.to_string_lossy();
            if matches!(name.as_ref(), ".git" | "node_modules" | "target") {
                excluded += 1;
                continue;
            }
            if crate::tools::workspace_scope::paths::rejection_for_word_path(&child).is_some() {
                excluded += 1;
                continue;
            }
            let Ok(metadata) = std::fs::symlink_metadata(&child) else {
                excluded += 1;
                continue;
            };
            if metadata.file_type().is_symlink() || (!metadata.is_file() && !metadata.is_dir()) {
                excluded += 1;
                continue;
            }
            let mut label = name.into_owned();
            if metadata.is_dir() {
                label.push('/');
            }
            entries.push(label);
        }
        entries.sort();
        let listing = entries.join("\n");
        let body = if excluded == 0 {
            listing
        } else if listing.is_empty() {
            crate::tools::sensitive_path::exclusion_notice(excluded)
        } else {
            format!(
                "{listing}\n{}",
                crate::tools::sensitive_path::exclusion_notice(excluded)
            )
        };
        return Ok(ReadOutput { heading, body }.text());
    }
    bail!(
        "not a regular file or directory: {}",
        prepared.resolved.display()
    )
}

/// Bytes of one very long line that the suggested command shows at a time,
/// small enough to stay whole in the history of a Bash result.
const LONG_LINE_STEP_BYTES: usize = 3_000;

/// The result of a Read of saved output. The history cuts a Read result at
/// [`READ_HISTORY_MAX_BYTES`] and keeps its head, so heading, text and note
/// stay within it after the history's scrubbing, and the note reaches the
/// model.
fn saved_output_text(
    heading: String,
    content: &str,
    path: &Path,
    start_line: Option<usize>,
    end_line: Option<usize>,
) -> String {
    let mut room = READ_HISTORY_MAX_BYTES.saturating_sub(heading.len() + 1);
    loop {
        let body = saved_output_body(content, path, start_line, end_line, room);
        let text = format!("{heading}\n{body}");
        let kept = crate::eval_events::scrub_sensitive_text(&text).len();
        if kept <= READ_HISTORY_MAX_BYTES || room == 0 {
            return text;
        }
        room = room.saturating_sub(kept - READ_HISTORY_MAX_BYTES);
    }
}

/// Saved output is returned in whole lines, text and note within `room`
/// bytes, and the result says where to go on when a line of the asked range is
/// left out.
fn saved_output_body(
    content: &str,
    path: &Path,
    start_line: Option<usize>,
    end_line: Option<usize>,
    room: usize,
) -> String {
    let lines: Vec<&str> = content.lines().collect();
    let total = lines.len();
    let start = start_line.unwrap_or(1).max(1);
    let end = end_line.unwrap_or(total).min(total);
    if start > end {
        return String::new();
    }
    // The text of the lines from `start` that fits, and the first line left.
    let fit = |room: usize| {
        let mut shown = String::new();
        let mut next = start;
        while next <= end && next - start < MAX_READ_LINES {
            let line = lines[next - 1];
            let separator = usize::from(next > start);
            if shown.len() + separator + line.len() > room {
                break;
            }
            if next > start {
                shown.push('\n');
            }
            shown.push_str(line);
            next += 1;
        }
        (shown, next)
    };
    let (shown, next) = fit(room);
    if next > end {
        return shown;
    }
    let cut_note = |last: usize, next: usize| {
        format!(
            "[commandagent: saved output cut at the Read bound; lines {start}-{last} of {total} shown; continue with start_line={next}]"
        )
    };
    let (shown, next) = fit(room.saturating_sub(cut_note(total, total).len() + 1));
    if next > start {
        return format!("{shown}\n{}", cut_note(next - 1, next));
    }
    let line = lines[start - 1];
    let quoted = super::output_spill::quote_spill_path(&path.to_string_lossy());
    let go_on = if start < end {
        format!("; continue with start_line={}", start + 1)
    } else {
        String::new()
    };
    let long_note = |from: usize, to: usize| {
        format!(
            "[commandagent: line {start} of {total} does not fit in one result and is cut; read more of it with sed -n '{start}p' {quoted} | cut -b {from}-{to}{go_on}]"
        )
    };
    // Room is kept for the note with the largest positions it can name.
    let largest = line.len() + LONG_LINE_STEP_BYTES;
    let part_room = room.saturating_sub(long_note(largest, largest).len() + 1);
    let part = crate::util::truncate_at_char_boundary(line, part_room);
    let next_part = crate::util::truncate_at_char_boundary(line, part.len() + LONG_LINE_STEP_BYTES);
    let note = long_note(part.len() + 1, next_part.len());
    if part.is_empty() {
        note
    } else {
        format!("{part}\n{note}")
    }
}

fn read_body(content: &str, start_line: Option<usize>, end_line: Option<usize>) -> String {
    if start_line.is_none() && end_line.is_none() && content.len() > SUMMARY_THRESHOLD_BYTES {
        return summarize_large_file(content);
    }
    let lines: Vec<&str> = content.lines().collect();
    let start = start_line.unwrap_or(1).max(1);
    let end = end_line.unwrap_or(lines.len()).min(lines.len());
    let selected = if start > end || lines.is_empty() {
        String::new()
    } else {
        let end = end.min(start.saturating_add(MAX_READ_LINES).saturating_sub(1));
        lines[start - 1..end].join("\n")
    };
    truncate_with_marker(&selected, MAX_READ_BYTES)
}

/// [`run_checked`], returning the heading and the body separately.
pub(crate) fn run_checked_parts(
    root: &Path,
    checked_root: Option<&Path>,
    path: &Path,
    start_line: Option<usize>,
    end_line: Option<usize>,
    policy: WorkspacePolicy,
) -> anyhow::Result<ReadOutput> {
    match super::sensitive_path::classify_workspace_path(root, path) {
        super::sensitive_path::PathVerdict::Credential(refusal) => {
            return Err(anyhow::Error::new(refusal));
        }
        super::sensitive_path::PathVerdict::Outside => {
            return Err(super::sensitive_path::confinement_error(path.display()));
        }
        super::sensitive_path::PathVerdict::Inside => {}
    }
    if path.is_dir() {
        return list_directory(root, checked_root, path, policy);
    }
    // Before any line selection or cap, so no cut leaves part of a value.
    let content = crate::sensitive_data::scrub_file_content(root, std::fs::read_to_string(path)?);
    if start_line.is_none() && end_line.is_none() && content.len() > SUMMARY_THRESHOLD_BYTES {
        let body = if crate::minimal_loop::kev_client::is_kev_enabled() {
            // Delegate large-file compression to CommandKev Context Gate instead of blindly
            // dropping middle lines; Fail-Open safely caps at 24 KB if Kev is unavailable.
            let numbered = content
                .lines()
                .enumerate()
                .map(|(idx, line)| format!("{}: {}", idx + 1, line))
                .collect::<Vec<_>>()
                .join("\n");
            truncate_with_marker(
                &numbered,
                crate::minimal_loop::kev_client::KEV_DELEGATED_MAX_BYTES,
            )
        } else {
            summarize_large_file(&content)
        };
        return Ok(ReadOutput {
            heading: display::heading(root, checked_root, path),
            body,
        });
    }
    let lines: Vec<&str> = content.lines().collect();
    let start = start_line.unwrap_or(1).max(1);
    let end = end_line.unwrap_or(lines.len()).min(lines.len());
    let selected = if start > end || lines.is_empty() {
        String::new()
    } else {
        let end = end.min(start.saturating_add(MAX_READ_LINES).saturating_sub(1));
        lines[start - 1..end].join("\n")
    };
    let selected = truncate_with_marker(&selected, MAX_READ_BYTES);
    Ok(ReadOutput {
        heading: display::heading(root, checked_root, path),
        body: selected,
    })
}

fn list_directory(
    root: &Path,
    checked_root: Option<&Path>,
    path: &Path,
    policy: WorkspacePolicy,
) -> anyhow::Result<ReadOutput> {
    let mut entries = Vec::new();
    let mut excluded = 0usize;
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let child = entry.path();
        if super::sensitive_path::sensitive_skip(root, &child).is_some() {
            excluded += 1;
            continue;
        }
        if should_skip_path(root, &child, policy) {
            continue;
        }
        // Issue #1332 review B1: the listing must resolve a symlink like the
        // `Grep` and `Glob` walkers do, so the same input names the same set.
        // A hidden, outside, or unresolvable target is skipped silently (the
        // exclusion count is not a hidden-path signal). The entry's own type
        // decides whether to look; an unreadable type still takes the
        // fail-closed resolution.
        let symlink_or_unknown = match entry.file_type() {
            Ok(kind) => kind.is_symlink(),
            Err(_) => true,
        };
        if symlink_or_unknown
            && super::symlink_walk_guard::resolved_hidden_skip(root, &child, policy)
        {
            continue;
        }
        let mut label = entry.file_name().to_string_lossy().to_string();
        if child.is_dir() {
            label.push('/');
        }
        entries.push(label);
    }
    entries.sort();
    let listing = entries.join("\n");
    Ok(ReadOutput {
        heading: display::heading(root, checked_root, path),
        body: with_exclusion_notice(listing, excluded),
    })
}

fn with_exclusion_notice(listing: String, excluded: usize) -> String {
    if excluded == 0 {
        return listing;
    }
    if listing.is_empty() {
        super::sensitive_path::exclusion_notice(excluded)
    } else {
        format!(
            "{listing}\n{}",
            super::sensitive_path::exclusion_notice(excluded)
        )
    }
}

fn summarize_large_file(content: &str) -> String {
    let lines: Vec<&str> = content.lines().collect();
    if lines.len() <= SUMMARY_HEAD_LINES + SUMMARY_TAIL_LINES {
        return truncate_with_marker(content, MAX_READ_BYTES);
    }
    let head = lines
        .iter()
        .take(SUMMARY_HEAD_LINES)
        .enumerate()
        .map(|(idx, line)| format!("{}: {}", idx + 1, line))
        .collect::<Vec<_>>()
        .join("\n");
    let tail_start = lines.len().saturating_sub(SUMMARY_TAIL_LINES);
    let tail = lines
        .iter()
        .enumerate()
        .skip(tail_start)
        .map(|(idx, line)| format!("{}: {}", idx + 1, line))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "{head}\n[commandagent: file summarized; omitted {} middle lines]\n{tail}",
        lines
            .len()
            .saturating_sub(SUMMARY_HEAD_LINES + SUMMARY_TAIL_LINES)
    )
}

fn truncate_with_marker(value: &str, max_bytes: usize) -> String {
    crate::util::excerpt_with_newline_marker(
        value,
        max_bytes,
        &format!("[commandagent: output truncated at {max_bytes} bytes]"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_large_file_is_truncated_with_marker() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large.txt");
        std::fs::write(&path, "x".repeat(MAX_READ_BYTES + 100)).unwrap();
        let output = run(dir.path(), &path, None, None, WorkspacePolicy::NormalTask).unwrap();
        assert!(output.contains("file summarized") || output.contains("output truncated"));
    }

    #[test]
    fn read_truncation_handles_multibyte_boundary() {
        let value = format!("{}{}", "x".repeat(MAX_READ_BYTES - 1), "日本語");
        let output = truncate_with_marker(&value, MAX_READ_BYTES);
        assert!(output.contains("output truncated"));
    }

    #[test]
    fn read_directory_lists_entries() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "ok").unwrap();
        std::fs::create_dir_all(dir.path().join("sub")).unwrap();
        let output = run(
            dir.path(),
            dir.path(),
            None,
            None,
            WorkspacePolicy::NormalTask,
        )
        .unwrap();
        assert!(output.contains("a.txt"));
        assert!(output.contains("sub/"));
    }

    #[test]
    fn explicit_range_is_not_large_file_summarized() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large.txt");
        let content = (0..500)
            .map(|idx| format!("line {idx}"))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&path, content).unwrap();
        let output = run(
            dir.path(),
            &path,
            Some(10),
            Some(12),
            WorkspacePolicy::NormalTask,
        )
        .unwrap();
        assert!(output.contains("line 9"));
        assert!(!output.contains("file summarized"));
    }
}
