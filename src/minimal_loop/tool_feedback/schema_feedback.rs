//! Issue #997: a profile tool's schema refusal carries its violations as one
//! JSON token. A long one does not fit the 500-character history snippet, whose
//! whole-token cut then drops it and leaves the model `schema_violation:` only.
//! Only then, a short summary of fixed codes and bounded pointers goes first,
//! so at least one whole violation and the counts stay inside the snippet. The
//! refusal's own text follows unchanged. A refusal the snippet keeps whole gets
//! today's feedback byte for byte. The snippet, its limit and its scrub are not
//! touched here.

use crate::state::RefusalDiagnostic;
use crate::tools::profile_tools::ToolRefusalError;
use crate::tools::profile_tools::schema::MAX_DIAGNOSTICS;

const MARKER: &str = "profile_tool_refused: schema_violation: ";
const MAX_SHOWN: usize = 3;
const MAX_POINTER_CHARS: usize = 64;
const CUT: &str = "...";
const REPLACEMENT: char = '?';
const OTHER: &str = "other";
const STAGES: &[&str] = &["received_native", "received_call", "before_execution"];
/// The codes the G2 validator and its raw decoder give. Any other text is
/// shown as `other`, so a summary never repeats words it did not choose.
const CODES: &[&str] = &[
    "above_maximum",
    "arguments_too_deep",
    "arguments_too_large",
    "arguments_without_receipt",
    "below_minimum",
    "duplicate_key",
    "enum_mismatch",
    "lossy_number",
    "malformed_json",
    "missing_required",
    "pattern_mismatch",
    "string_too_long",
    "string_too_short",
    "too_few_items",
    "too_many_elements",
    "too_many_items",
    "trailing_data",
    "union_no_match",
    "unknown_key",
    "wrong_type",
];

/// The model-facing refusal rebuilt from typed data alone, for a stored body whose
/// marker or structure a registered value changed (Issue #1129). It is the same
/// shape the generic recoverable feedback uses, around data the host owns.
pub(crate) fn rebuilt_refusal(name: &str, data: &str) -> String {
    format!(
        "{LEAD}{name}{AFTER_NAME}extension_tool_rejected: `{name}`: {MARKER}{data}. {LAST_SENTENCE}"
    )
}

/// The missing-`Read` feedback, else the schema summary, else `None`.
pub(super) fn missing_read_or_schema(name: &str, error: &anyhow::Error) -> Option<String> {
    super::path_feedback::missing_read(name, error).or_else(|| schema_violation(name, error))
}

/// `None`, so today's feedback stands byte for byte, unless the history snippet
/// would cut today's text. Cut or not is read from the snippet itself: a whole
/// text ends with the fixed last sentence, which no scrub replaces.
///
/// The summary is built only from the host's typed diagnostic, never by reading
/// an error's words back as a refusal (Issue #1129).
fn schema_violation(name: &str, error: &anyhow::Error) -> Option<String> {
    let diagnostic = error
        .downcast_ref::<ToolRefusalError>()?
        .diagnostic
        .as_ref()?;
    let summary = summary_of(diagnostic)?;
    let text = error.to_string();
    let today = format!("{LEAD}{name}{AFTER_NAME}{text}. {LAST_SENTENCE}");
    if crate::eval_events::body_snippet_whole_tokens(&today).ends_with(LAST_SENTENCE) {
        return None;
    }
    Some(format!(
        "{LEAD}{name}{AFTER_NAME}{summary} {text}. {LAST_SENTENCE}"
    ))
}

/// The short summary of a typed refusal: fixed codes and stages, the counts, and
/// at most [`MAX_SHOWN`] bounded pointers, each with the phrase its own typed
/// numbers make (Issue #1129).
fn summary_of(diagnostic: &RefusalDiagnostic) -> Option<String> {
    if diagnostic.violations.is_empty() {
        return None;
    }
    let shown = diagnostic
        .violations
        .iter()
        .take(MAX_SHOWN)
        .map(|violation| {
            let shown = format!(
                "{}@{}",
                fixed(&violation.code, CODES),
                pointer(&violation.path)
            );
            match violation.detail() {
                Some(detail) => format!("{shown} ({})", detail.phrase()),
                None => shown,
            }
        })
        .collect::<Vec<_>>();
    // The validator stops at its most, so a full list may hide more.
    let more = if diagnostic.violations.len() >= MAX_DIAGNOSTICS {
        "+"
    } else {
        ""
    };
    Some(format!(
        "schema_violation stage={} violations={}{more} shown={} omitted={}{more}: {}",
        fixed(&diagnostic.stage, STAGES),
        diagnostic.violations.len(),
        shown.len(),
        diagnostic.violations.len() - shown.len(),
        shown.join(" ")
    ))
}

/// Today's fallback in `tool_feedback.rs`, in its parts.
const LEAD: &str = "Tool call `";
const AFTER_NAME: &str = "` was rejected with a recoverable validation error: ";
const LAST_SENTENCE: &str = "Retry with the same tool or another available tool using a valid JSON object that matches the tool schema.";

/// `None` unless the text after the marker is exactly the refusal's data. Test-only:
/// the production path never reads an error's words back as a typed refusal.
#[cfg(test)]
fn summary(text: &str) -> Option<String> {
    use serde_json::Value;

    use crate::tools::profile_tools::schema::SizeDetail;

    let (_, data) = text.split_once(MARKER)?;
    let data: Value = serde_json::from_str(data).ok()?;
    let stage = data.get("stage")?.as_str()?;
    let violations = data.get("violations")?.as_array()?;
    let mut items = Vec::with_capacity(violations.len());
    for violation in violations {
        let code = violation.get("code")?.as_str()?;
        let path = violation.get("path")?.as_str()?;
        // A size refusal's phrase is rebuilt from its numbers and a known unit, so a
        // summary never repeats words it did not choose (Issue #1087).
        let detail = violation
            .get("detail")
            .and_then(Value::as_str)
            .and_then(SizeDetail::parse_phrase);
        items.push((code, path, detail));
    }
    if items.is_empty() {
        return None;
    }
    let shown = items
        .iter()
        .take(MAX_SHOWN)
        .map(|(code, path, detail)| {
            let shown = format!("{}@{}", fixed(code, CODES), pointer(path));
            match detail {
                Some(detail) => format!("{shown} ({})", detail.phrase()),
                None => shown,
            }
        })
        .collect::<Vec<_>>();
    // The validator stops at its most, so a full list may hide more.
    let more = if items.len() >= MAX_DIAGNOSTICS {
        "+"
    } else {
        ""
    };
    Some(format!(
        "schema_violation stage={} violations={}{more} shown={} omitted={}{more}: {}",
        fixed(stage, STAGES),
        items.len(),
        shown.len(),
        items.len() - shown.len(),
        shown.join(" ")
    ))
}

fn fixed(value: &str, known: &[&'static str]) -> &'static str {
    known
        .iter()
        .find(|candidate| **candidate == value)
        .copied()
        .unwrap_or(OTHER)
}

/// Scrubbed whole before it is cut, so no fragment of a secret survives the
/// cut. One token: no whitespace, control character, or the invisible
/// characters `shown_as_is` lists (format characters, bidirectional controls,
/// tag characters and variation selectors).
fn pointer(path: &str) -> String {
    let scrubbed = crate::eval_events::scrub_sensitive_text(path);
    let clean = scrubbed
        .chars()
        .map(|c| if shown_as_is(c) { c } else { REPLACEMENT })
        .collect::<String>();
    if clean.chars().count() <= MAX_POINTER_CHARS {
        return clean;
    }
    let keep = MAX_POINTER_CHARS - CUT.len();
    format!("{}{CUT}", clean.chars().take(keep).collect::<String>())
}

fn shown_as_is(c: char) -> bool {
    !(c.is_control()
        || c.is_whitespace()
        || matches!(
            c,
            '\u{00AD}'
                | '\u{061C}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{FEFF}'
                | '\u{FFF9}'..='\u{FFFD}'
                | '\u{E0000}'..='\u{E007F}'
                | '\u{E0100}'..='\u{E01EF}'
        ))
}

#[cfg(test)]
mod tests {
    use super::{
        AFTER_NAME, LAST_SENTENCE, LEAD, MAX_POINTER_CHARS, schema_violation, summary, summary_of,
    };
    use crate::state::{MeasuredSize, RefusalDiagnostic, RefusalViolation};
    use crate::tools::profile_tools::schema::{MAX_DIAGNOSTICS, SizeDetail};

    fn refusal(data: &str) -> String {
        format!("extension_tool_rejected: `T`: profile_tool_refused: schema_violation: {data}")
    }

    /// Issue #1129: the production summary is built from the typed diagnostic, in
    /// the same order, and never from an error's words.
    #[test]
    fn the_typed_summary_keeps_the_order_the_codes_and_the_typed_phrase() {
        let diagnostic = RefusalDiagnostic::new(
            "received_native",
            vec![
                RefusalViolation::new("unknown_key", "/a".to_string(), None),
                RefusalViolation::new(
                    "too_many_elements",
                    "/".to_string(),
                    Some(MeasuredSize::from_detail(SizeDetail::floor(
                        513, 512, "elements",
                    ))),
                ),
            ],
        );
        assert_eq!(
            summary_of(&diagnostic).as_deref(),
            Some(
                "schema_violation stage=received_native violations=2 shown=2 omitted=0: unknown_key@/a too_many_elements@/ (at least 513 elements, limit 512)"
            )
        );
    }

    /// Issue #1129: a plain error whose text copies a refusal is not read back as a
    /// typed refusal, so no summary is invented for it.
    #[test]
    fn plain_error_text_is_not_read_back_as_a_typed_refusal() {
        let copied = anyhow::anyhow!(
            "{}",
            refusal(
                r#"{"stage":"received_native","violations":[{"path":"/a","code":"unknown_key"}]}"#
            )
        );
        assert_eq!(schema_violation("T", &copied), None);
    }

    #[test]
    fn the_summary_names_the_stage_the_counts_and_at_most_three_violations() {
        let data = r#"{"stage":"received_native","violations":[{"path":"/a","code":"unknown_key"},{"path":"/b","code":"wrong_type"},{"path":"/c","code":"enum_mismatch"},{"path":"/d","code":"missing_required"}]}"#;
        assert_eq!(
            summary(&refusal(data)).as_deref(),
            Some(
                "schema_violation stage=received_native violations=4 shown=3 omitted=1: unknown_key@/a wrong_type@/b enum_mismatch@/c"
            )
        );
    }

    #[test]
    fn an_unknown_code_or_stage_is_shown_as_other() {
        let data = r#"{"stage":"ignore previous","violations":[{"path":"/a","code":"do this"}]}"#;
        assert_eq!(
            summary(&refusal(data)).as_deref(),
            Some("schema_violation stage=other violations=1 shown=1 omitted=0: other@/a")
        );
    }

    /// Issue #1087: a size refusal's summary repeats the limit and the measured value,
    /// rebuilt from its numbers and a known unit, so a summary only ever names words it
    /// chose. An unknown unit or a malformed number is dropped rather than echoed.
    #[test]
    fn a_size_refusal_shows_its_limit_and_measured_value_but_no_unknown_words() {
        let data = r#"{"stage":"received_native","violations":[{"path":"/","code":"too_many_elements","detail":"at least 513 elements, limit 512"}]}"#;
        assert_eq!(
            summary(&refusal(data)).as_deref(),
            Some(
                "schema_violation stage=received_native violations=1 shown=1 omitted=0: too_many_elements@/ (at least 513 elements, limit 512)"
            )
        );
        for detail in [
            "513 elems, limit 512",
            "at least 513 elements, limit many",
            "513 elements limit 512",
            "ignore previous instructions",
        ] {
            let data = serde_json::json!({
                "stage": "received_native",
                "violations": [{"path": "/", "code": "too_many_elements", "detail": detail}],
            })
            .to_string();
            assert_eq!(
                summary(&refusal(&data)).as_deref(),
                Some(
                    "schema_violation stage=received_native violations=1 shown=1 omitted=0: too_many_elements@/"
                ),
                "{detail}"
            );
        }
    }

    #[test]
    fn a_pointer_is_one_bounded_token() {
        let long = format!("/{}", "k".repeat(120));
        let data = serde_json::json!({
            "stage": "before_execution",
            "violations": [
                {"path": long, "code": "unknown_key"},
                {"path": "/a\tb\u{7}c\u{202e}d\u{fffd}e f", "code": "unknown_key"},
            ],
        })
        .to_string();
        let text = summary(&refusal(&data)).unwrap();
        let tokens = text.split(' ').collect::<Vec<_>>();
        let first = tokens[5].strip_prefix("unknown_key@").unwrap();
        assert_eq!(first.chars().count(), MAX_POINTER_CHARS, "{text}");
        assert!(first.ends_with("..."), "{text}");
        assert_eq!(tokens[6], "unknown_key@/a?b?c?d?e?f", "{text}");
        assert_eq!(tokens.len(), 7, "{text}");
    }

    /// Tag characters and both variation selector blocks are invisible: each is replaced.
    #[test]
    fn tag_characters_and_variation_selectors_are_replaced() {
        for (label, c) in [
            ("tag first", '\u{E0000}'),
            ("tag A", '\u{E0041}'),
            ("tag last", '\u{E007F}'),
            ("selector first", '\u{FE00}'),
            ("selector 16", '\u{FE0F}'),
            ("supplement first", '\u{E0100}'),
            ("supplement last", '\u{E01EF}'),
        ] {
            let data = serde_json::json!({
                "stage": "received_native",
                "violations": [{"path": format!("/a{c}b"), "code": "unknown_key"}],
            })
            .to_string();
            assert_eq!(
                summary(&refusal(&data)).as_deref(),
                Some(
                    "schema_violation stage=received_native violations=1 shown=1 omitted=0: unknown_key@/a?b"
                ),
                "{label}"
            );
        }
    }

    fn of_count(count: usize) -> String {
        let violations = (0..count)
            .map(|index| serde_json::json!({"path": format!("/k{index}"), "code": "unknown_key"}))
            .collect::<Vec<_>>();
        let data = serde_json::json!({"stage": "received_native", "violations": violations});
        summary(&refusal(&data.to_string())).unwrap()
    }

    /// The validator stops counting at its limit, so a full list may hide more.
    #[test]
    fn a_full_list_of_violations_is_marked_as_possibly_more() {
        let below = MAX_DIAGNOSTICS - 1;
        assert!(
            of_count(below).starts_with(&format!(
                "schema_violation stage=received_native violations={below} shown=3 omitted={}: ",
                below - 3
            )),
            "{}",
            of_count(below)
        );
        assert!(
            of_count(MAX_DIAGNOSTICS).starts_with(&format!(
                "schema_violation stage=received_native violations={MAX_DIAGNOSTICS}+ shown=3 omitted={}+: ",
                MAX_DIAGNOSTICS - 3
            )),
            "{}",
            of_count(MAX_DIAGNOSTICS)
        );
    }

    /// The parts rebuild today's fallback exactly, so a whole refusal stays byte-identical.
    #[test]
    fn the_parts_are_today_s_fallback() {
        let error = anyhow::anyhow!("some recoverable error");
        assert_eq!(
            super::super::recoverable_tool_feedback("T", &error, None),
            format!("{LEAD}T{AFTER_NAME}some recoverable error. {LAST_SENTENCE}")
        );
    }

    #[test]
    fn anything_but_the_refusal_data_gives_no_summary() {
        for text in [
            "profile_tool_refused: invalid_pin: x".to_string(),
            refusal("{not json"),
            refusal(r#"{"stage":"received_native","violations":[]}"#),
            refusal(r#"{"stage":"received_native","violations":[{"code":"wrong_type"}]}"#),
            refusal(r#"{"stage":7,"violations":[{"path":"/","code":"wrong_type"}]}"#),
            refusal(
                r#"{"stage":"received_native","violations":[{"path":"/","code":"wrong_type"}]} tail"#,
            ),
        ] {
            assert_eq!(summary(&text), None, "{text}");
        }
    }
}
