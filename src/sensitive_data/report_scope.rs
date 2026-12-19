//! Issue #1079: the catalog a rendered report uses.
//!
//! A report (`summary.md`, the Gate 3/Gate 4 transcript and its display) puts
//! its own labels and line breaks between pieces of a value. A registered value
//! that spans a label and its value would then not match as a whole, and the
//! piece the report kept would stay. So while a report is rendered, every
//! registered value also contributes its own pieces: each line, and what stands
//! before and after a `:`, `：` or `=` in it. A piece shorter than
//! [`MIN_GENERIC_SECRET_LEN`] characters, or one that is fixed text, is not
//! added. The pieces belong to the report only: the run's catalog, which masks
//! provider requests and file contents, never holds them.
//!
//! [`report_still_holds`] is the last check on a rendered report: a registered
//! value still standing in it, as it is or with its white space folded, makes
//! the caller mask the whole report down to its headings and labels.

use std::path::Path;

use super::{MIN_GENERIC_SECRET_LEN, RedactionContext, SecretCatalog};

/// The catalog a report is masked with: the registered values and their pieces.
pub fn report_context(context: &RedactionContext) -> RedactionContext {
    let registered = context.catalog().values();
    let mut catalog = SecretCatalog {
        values: registered.to_vec(),
        ..SecretCatalog::default()
    };
    for value in registered {
        for line in value.split(['\n', '\r']) {
            let mut pieces = vec![line];
            for (at, mark) in line.match_indices([':', '：', '=']) {
                pieces.push(&line[..at]);
                pieces.push(&line[at + mark.len()..]);
            }
            for piece in pieces {
                let piece = trim_markup(piece);
                if piece.chars().count() >= MIN_GENERIC_SECRET_LEN
                    && !super::collides_with_fixed_identifier(piece)
                    && !catalog.values.iter().any(|known| known == piece)
                {
                    catalog.values.push(piece.to_string());
                }
            }
        }
    }
    catalog
        .values
        .sort_by(|left, right| right.len().cmp(&left.len()).then_with(|| left.cmp(right)));
    catalog.refresh_marker();
    RedactionContext::from_catalog(catalog)
}

/// The workspace root implied by a standard run events path
/// (`<ws>/.commandagent/runs/<id>/events.jsonl` or the `.anvil` variant).
fn workspace_root_from_events_path(events_path: &Path) -> Option<std::path::PathBuf> {
    let run_dir = events_path.parent()?;
    let run_name = run_dir.file_name()?.to_str()?;
    if run_name.is_empty() {
        return None;
    }
    let runs_dir = run_dir.parent()?;
    let state_dir = runs_dir.parent()?;
    if events_path.file_name()?.to_str()? == "events.jsonl"
        && runs_dir.file_name()?.to_str()? == "runs"
        && matches!(state_dir.file_name()?.to_str()?, ".commandagent" | ".anvil")
    {
        state_dir
            .parent()
            .filter(|workspace| !workspace.as_os_str().is_empty())
            .map(Path::to_path_buf)
    } else {
        None
    }
}

/// The report catalog for the scope registered for the events path, then the
/// workspace root, then the current scope. When the workspace root is not
/// supplied, a standard events path derives it.
pub fn report_context_for(
    events_path: Option<&Path>,
    workspace_root: Option<&Path>,
) -> Option<RedactionContext> {
    let workspace_root = workspace_root
        .map(Path::to_path_buf)
        .or_else(|| events_path.and_then(workspace_root_from_events_path));
    super::registered_for(events_path)
        .or_else(|| super::registered_for(workspace_root.as_deref()))
        .or_else(super::current)
        .map(|context| report_context(&context))
}

/// Whether a registered value still stands in `text`, as it is or with its
/// white space folded. Only the registered values are checked, not their
/// pieces: a piece that is ordinary text elsewhere in the report is masked by
/// the report catalog already.
pub fn report_still_holds(context: &RedactionContext, text: &str) -> bool {
    let folded = fold(text);
    // A value that is itself fixed text (only the forced test path registers
    // one) stays where the product writes it as a protected fixed value.
    context.catalog().values().iter().any(|value| {
        !super::collides_with_fixed_identifier(value)
            && (text.contains(value.as_str()) || {
                let value = fold(value);
                !value.is_empty() && folded.contains(&value)
            })
    })
}

fn trim_markup(piece: &str) -> &str {
    piece
        .trim()
        .trim_start_matches(['-', '#', ' ', '`', '*'])
        .trim_end_matches('`')
        .trim()
}

fn fold(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Characters that are neither white space nor a control character and that no
/// registered value contains.
fn characters_outside_values(values: &[String]) -> impl Iterator<Item = char> + '_ {
    (0x21u32..=0x10ffff)
        .filter_map(char::from_u32)
        .filter(|character| !character.is_whitespace() && !character.is_control())
        .filter(move |character| !values.iter().any(|value| value.contains(*character)))
}

/// Candidate separator lines for the boundary transcript. A line is used only
/// when none of its characters appears in any registered value.
const SEPARATOR_LINES: &[&str] = &["---", "***", "___", "===", "~~~", "...", "///", "+++"];

fn overlaps_values(candidate: &str, values: &[String]) -> bool {
    candidate
        .chars()
        .any(|character| values.iter().any(|value| value.contains(character)))
}

fn choose_separator_line(
    values: &[String],
    candidates: &[&str],
    characters: impl Iterator<Item = char>,
) -> Option<String> {
    if let Some(candidate) = candidates
        .iter()
        .find(|candidate| !overlaps_values(candidate, values))
    {
        return Some((*candidate).to_string());
    }
    characters.map(|character| character.to_string()).next()
}

/// A separator line string whose every character is absent from every
/// registered value. The fixed candidates are tried first; the fallback is a
/// single non-whitespace character absent from every registered value. Returns
/// `None` when no candidate is safe.
pub fn safe_report_separator_line(context: Option<&RedactionContext>) -> Option<String> {
    let values: &[String] = context
        .map(|context| context.catalog().values())
        .unwrap_or(&[]);
    choose_separator_line(values, SEPARATOR_LINES, characters_outside_values(values))
}

fn choose_marker(
    named: &[String],
    characters: impl Iterator<Item = char>,
    clean: impl Fn(&str) -> bool,
) -> Option<String> {
    if let Some(marker) = named.iter().find(|marker| clean(marker)) {
        return Some(marker.clone());
    }
    characters
        .map(|character| character.to_string())
        .find(|candidate| clean(candidate))
}

/// Issue #1079 rule 3: the marker of a report masked as a whole. `build` makes
/// the exact texts that are written with a candidate marker; the first
/// candidate that leaves no registered value standing in any of them wins.
/// Returns `None` when no candidate is clean.
pub fn safe_masking_marker(
    context: &RedactionContext,
    build: impl Fn(&str) -> Vec<String>,
) -> Option<String> {
    let clean = |marker: &str| {
        build(marker)
            .iter()
            .all(|text| !report_still_holds(context, text))
    };
    let report_marker = report_context(context).marker().to_string();
    let named = vec![
        report_marker,
        "<redacted>".to_string(),
        "[redacted]".to_string(),
        "[hidden]".to_string(),
        "\u{fffd}".to_string(),
    ];
    choose_marker(
        &named,
        characters_outside_values(context.catalog().values()),
        clean,
    )
}

#[cfg(test)]
mod tests {
    use super::{choose_marker, choose_separator_line, overlaps_values};

    #[test]
    fn candidate_selection_returns_none_when_candidates_are_exhausted() {
        let values = vec!["SYNTHETIC-SECRET".to_string()];
        assert!(overlaps_values("---", &values));
        assert!(!overlaps_values("***", &values));
        assert_eq!(
            choose_separator_line(&values, &["---"], std::iter::empty()),
            None
        );
        assert_eq!(
            choose_separator_line(&values, &["***"], std::iter::empty()),
            Some("***".to_string())
        );
        assert_eq!(
            choose_separator_line(&values, &[], std::iter::empty()),
            None
        );
        assert_eq!(
            choose_marker(&["named".to_string()], std::iter::empty(), |_| { false }),
            None
        );
        assert_eq!(
            choose_marker(&["named".to_string()], std::iter::empty(), |_| true),
            Some("named".to_string())
        );
    }
}
