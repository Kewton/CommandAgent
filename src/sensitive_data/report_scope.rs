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

use super::{MIN_GENERIC_SECRET_LEN, RedactionContext, SecretCatalog, active_for};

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

/// The report catalog for the scope registered for `path` (or the current one).
pub fn report_context_for(path: Option<&Path>) -> Option<RedactionContext> {
    active_for(path).map(|context| report_context(&context))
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
/// when it neither contains nor is contained in any registered value.
const SEPARATOR_LINES: &[&str] = &["---", "***", "___", "===", "~~~", "...", "///", "+++"];

fn overlaps_values(candidate: &str, values: &[String]) -> bool {
    values
        .iter()
        .any(|value| value.contains(candidate) || candidate.contains(value.as_str()))
}

/// A separator line string that neither contains nor is contained in any
/// registered value. The fixed candidates are tried first; the fallback is a
/// single non-whitespace character no registered value contains.
pub fn safe_report_separator_line(context: Option<&RedactionContext>) -> String {
    let values: &[String] = context
        .map(|context| context.catalog().values())
        .unwrap_or(&[]);
    if let Some(candidate) = SEPARATOR_LINES
        .iter()
        .find(|candidate| !overlaps_values(candidate, values))
    {
        return (*candidate).to_string();
    }
    characters_outside_values(values)
        .next()
        .expect("a character contained in no registered value exists")
        .to_string()
}

/// Issue #1079 rule 3: the marker of a report masked as a whole. `build` makes
/// the exact texts that are written with a candidate marker; the first
/// candidate that leaves no registered value standing in any of them wins. A
/// character that no registered value contains always does unless a value lies
/// within the fixed pieces alone, which rule 4 refuses at registration.
pub fn safe_masking_marker(
    context: &RedactionContext,
    build: impl Fn(&str) -> Vec<String>,
) -> String {
    let clean = |marker: &str| {
        build(marker)
            .iter()
            .all(|text| !report_still_holds(context, text))
    };
    let report_marker = report_context(context).marker().to_string();
    let named = [
        report_marker.as_str(),
        "<redacted>",
        "[redacted]",
        "[hidden]",
        "\u{fffd}",
    ];
    if let Some(marker) = named.into_iter().find(|marker| clean(marker)) {
        return marker.to_string();
    }
    characters_outside_values(context.catalog().values())
        .map(|character| character.to_string())
        .find(|candidate| clean(candidate))
        .expect("a character contained in no registered value exists")
}
