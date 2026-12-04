//! Extracts the artifact paths a prompt asks for.
//!
//! Two sources feed the extraction. A `Required final artifacts` block is an
//! explicit declaration: its entries keep the long-standing parsing, special
//! characters included. Backticked spans in free text are only an inference,
//! so they pass three narrowing rules.
//!
//! First, a span that reads as code or quoted data — whitespace, quotes,
//! brackets, shell or expression symbols, an all-digit `03/04/2026` — is not
//! promoted to an obligation. Brackets are accepted only as a whole route
//! segment such as `[id]`, `[...slug]`, `[[...opt]]`, or `(shop)`.
//!
//! Second, a span spelled entirely as slash-separated unit symbols
//! (`m/s/s`, `km/h`, `kg/m/s`) is a physical unit or ratio, not a path. It is
//! kept only when the workspace already holds that name.
//!
//! Third, a span that names a path the workspace does not hold yet is an
//! obligation only when the line (or the colon-terminated line whose bullet
//! list it belongs to) instructs to create, write, or edit it, in English or
//! Japanese. Background mentions, quotations, and code fences are not
//! instructions, and nothing in a fence or a Markdown quote line is inferred.
//!
//! The explicit `Required final artifacts` block is a host-owned declaration:
//! the fence and quote rules never hide it, and a malformed or single-line
//! fence cannot swallow it.
//!
//! Both sources still pass the same workspace-relative, metadata, escape, and
//! symlink checks.

use std::collections::BTreeSet;
use std::path::Path;

use crate::tools::path_guard::{resolve_optional_existing, validate_workspace_relative};

#[cfg(test)]
mod tests;

pub(crate) fn extract_requested_artifact_paths(root: &Path, prompt: &str) -> Vec<String> {
    let mut paths = Vec::new();
    let mut seen = BTreeSet::new();
    let mut in_required_block = false;
    let mut in_code_fence = false;
    // Set by a create/output instruction line that ends with `:` / `：`; its
    // bullet list continues the instruction until a blank or non-list line.
    let mut list_instructs = false;
    for line in prompt.lines() {
        let trimmed = line.trim();
        // The explicit declaration is host-owned: read it regardless of any
        // fence state so a broken or single-line fence cannot hide it (B1).
        if trimmed
            .to_ascii_lowercase()
            .starts_with("required final artifacts")
        {
            in_required_block = true;
            in_code_fence = false;
            list_instructs = false;
            continue;
        }
        if in_required_block {
            if trimmed.is_empty() {
                continue;
            }
            if !is_artifact_list_line(trimmed) && looks_like_section_boundary(trimmed) {
                in_required_block = false;
            } else if let Some(candidate) = artifact_candidate_from_line(trimmed)
                && requested_artifact_path_allowed(root, &candidate)
                && seen.insert(candidate.clone())
            {
                paths.push(candidate);
                continue;
            }
        }
        if is_fence_line(trimmed) {
            in_code_fence = !in_code_fence;
            list_instructs = false;
            continue;
        }
        if in_code_fence || trimmed.starts_with('>') {
            continue;
        }
        if !is_artifact_list_line(trimmed) {
            list_instructs = is_colon_instruction_line(trimmed);
        }
        let instructs = line_states_create_or_output_instruction(line) || list_instructs;
        for candidate in backticked_candidates(trimmed) {
            if !looks_like_artifact_path(&candidate)
                || reads_as_code_or_quoted_data(&candidate)
                || !requested_artifact_path_allowed(root, &candidate)
            {
                continue;
            }
            let exists = root.join(&candidate).exists();
            let missing_and_unasked = !exists && !instructs;
            let missing_unit = !exists && reads_as_unit_or_ratio(&candidate);
            if missing_and_unasked || missing_unit {
                continue;
            }
            if seen.insert(candidate.clone()) {
                paths.push(candidate);
            }
        }
    }
    paths
}

/// A fence delimiter line: ``` at the start of the trimmed line. ```` ```code```
/// ```` opens and closes on one line and leaves the fence state unchanged.
fn is_fence_line(trimmed: &str) -> bool {
    let Some(rest) = trimmed.strip_prefix("```") else {
        return false;
    };
    !rest.contains("```")
}

/// Whether the trimmed line introduces a list that continues a create/output
/// request: it ends with `:` / `：` and ranks its heading by how clearly it
/// asks for an artifact.
///
/// - An unambiguous deliverable word (`Deliverables:`, `成果物：`) carries on
///   its own.
/// - A generic heading (`Relevant files:`, `関連ファイル：`, `Error output:`)
///   carries only when the heading also states a create/output verb. The
///   heading noun is dropped first, so `output` read as a noun in
///   `Error output:` is not mistaken for the verb (B2).
/// - Any other heading carries only when it states such a verb.
fn is_colon_instruction_line(trimmed: &str) -> bool {
    let Some(head) = trimmed
        .strip_suffix(':')
        .or_else(|| trimmed.strip_suffix('：'))
    else {
        return false;
    };
    if mentions_unambiguous_deliverable(head) {
        return true;
    }
    if mentions_generic_noun(head) {
        let without_heading_noun = strip_generic_nouns(head);
        return line_states_create_or_output_instruction(&without_heading_noun);
    }
    line_states_create_or_output_instruction(trimmed)
}

/// Words whose only reading is a deliverable: these start a carry-over alone.
const EN_UNAMBIGUOUS_DELIVERABLES: &[&str] = &["deliverable", "deliverables"];
const JA_UNAMBIGUOUS_DELIVERABLES: &[&str] = &["成果物", "提出物", "生成物", "出力物"];

/// Words that name artifacts generically. A heading made only of these (plus
/// prose) is ambiguous, so it starts a carry-over only with a verb.
const EN_GENERIC_NOUNS: &[&str] = &[
    "file",
    "files",
    "output",
    "outputs",
    "result",
    "results",
    "artifact",
    "artifacts",
];
const JA_GENERIC_NOUNS: &[&str] = &["ファイル"];

fn mentions_unambiguous_deliverable(head: &str) -> bool {
    let lower = head.to_ascii_lowercase();
    lower
        .split(|ch: char| !ch.is_ascii_alphabetic())
        .filter(|word| !word.is_empty())
        .any(|word| EN_UNAMBIGUOUS_DELIVERABLES.contains(&word))
        || JA_UNAMBIGUOUS_DELIVERABLES
            .iter()
            .any(|noun| head.contains(noun))
}

fn mentions_generic_noun(head: &str) -> bool {
    let lower = head.to_ascii_lowercase();
    lower
        .split(|ch: char| !ch.is_ascii_alphabetic())
        .filter(|word| !word.is_empty())
        .any(|word| EN_GENERIC_NOUNS.contains(&word))
        || JA_GENERIC_NOUNS.iter().any(|noun| head.contains(noun))
}

/// Remove the generic heading nouns so a noun such as `output` in
/// `Error output:` cannot be read as the instruction verb.
fn strip_generic_nouns(head: &str) -> String {
    let mut out = String::new();
    let mut word = String::new();
    for ch in head.chars() {
        if ch.is_ascii_alphabetic() {
            word.push(ch);
            continue;
        }
        if !word.is_empty() {
            if !EN_GENERIC_NOUNS.contains(&word.to_ascii_lowercase().as_str()) {
                out.push_str(&word);
            } else {
                out.push(' ');
            }
            word.clear();
        }
        out.push(ch);
    }
    if !word.is_empty() && !EN_GENERIC_NOUNS.contains(&word.to_ascii_lowercase().as_str()) {
        out.push_str(&word);
    }
    for noun in JA_GENERIC_NOUNS {
        out = out.replace(noun, " ");
    }
    out
}

fn requested_artifact_path_allowed(root: &Path, raw: &str) -> bool {
    if validate_workspace_relative(raw).is_err() {
        return false;
    }
    let path = Path::new(raw);
    let blocked = [
        ".commandagent",
        ".anvil",
        ".git",
        "target",
        "node_modules",
        ".next",
    ];
    if path.components().any(|component| {
        component
            .as_os_str()
            .to_str()
            .is_some_and(|part| blocked.contains(&part))
    }) {
        return false;
    }
    resolve_optional_existing(root, raw).is_ok()
}

/// Whether a backticked free-text span reads as code or quoted data rather
/// than a file path. Only the inference from free text applies this; an
/// explicit declaration is never filtered by it.
fn reads_as_code_or_quoted_data(value: &str) -> bool {
    const CODE_OR_DATA_CHARS: &[char] = &[
        ' ', '\t', '"', '\'', '`', '(', ')', '[', ']', '{', '}', '=', '<', '>', ';', '|', '&', '$',
        '*', '?', ',', '^', '+', '%', '!', '~', '\\',
    ];
    value
        .split('/')
        .filter(|segment| !is_route_segment(segment))
        .any(|segment| segment.contains(CODE_OR_DATA_CHARS))
        || all_segments_are_digits(value)
}

/// Symbols that name physical units, so a slash-separated run of them
/// (`m/s/s`, `km/h`, `kg/m/s`) is a ratio rather than a directory path.
const UNIT_SYMBOLS: &[&str] = &[
    "m", "s", "g", "kg", "km", "cm", "mm", "nm", "um", "ms", "us", "ns", "h", "hr", "min", "d",
    "y", "j", "w", "n", "a", "k", "v", "c", "pa", "hz", "mol", "cd", "lm", "lx", "rad", "sr",
    "erg", "pc", "kpc", "mpc", "au", "ly", "ev", "kev", "mev", "gev", "tev", "db", "rpm", "mph",
    "kph", "psi", "bar", "atm", "cal", "kcal", "aa", "kwh", "mah", "ah",
];

fn is_unit_symbol(segment: &str) -> bool {
    let stem = segment.trim_end_matches(|ch: char| ch.is_ascii_digit());
    !stem.is_empty()
        && stem.len() <= 4
        && stem.chars().all(|ch| ch.is_ascii_alphabetic())
        && UNIT_SYMBOLS.contains(&stem.to_ascii_lowercase().as_str())
}

/// `m/s/s`, `km/h`, and `kg/m/s` are ratios and unit expressions. A span with
/// a file extension, or with a segment that is not a unit symbol, is not one.
fn reads_as_unit_or_ratio(value: &str) -> bool {
    let segments: Vec<&str> = value.split('/').collect();
    segments.len() >= 2
        && Path::new(value).extension().is_none()
        && segments.iter().all(|segment| is_unit_symbol(segment))
}

/// Whether the line instructs to create, write, or edit an artifact, in
/// English or Japanese. Only free-text inference consults it: a path that
/// names a file the workspace already holds is an obligation either way.
fn line_states_create_or_output_instruction(line: &str) -> bool {
    const EN_VERBS: &[&str] = &[
        "create",
        "write",
        "save",
        "output",
        "generate",
        "add",
        "update",
        "edit",
        "modify",
        "fix",
        "implement",
        "produce",
        "make",
    ];
    const JA_STEMS: &[&str] = &[
        "作成",
        "作る",
        "作って",
        "作り",
        "作れ",
        "書く",
        "書いて",
        "書き出",
        "書き",
        "出力",
        "保存",
        "生成",
        "追加",
        "更新",
        "編集",
        "修正",
        "直す",
        "直し",
        "直せ",
        "実装",
    ];
    let lower = line.to_ascii_lowercase();
    let words: Vec<&str> = lower
        .split(|ch: char| !ch.is_ascii_alphabetic())
        .filter(|word| !word.is_empty())
        .collect();
    let english = words
        .iter()
        .any(|word| EN_VERBS.iter().any(|verb| word_is_verb_form(word, verb)))
        || (words
            .iter()
            .any(|word| word_is_verb_form(word, "put") || word_is_verb_form(word, "store"))
            && words
                .iter()
                .any(|word| matches!(*word, "in" | "into" | "to")));
    english || JA_STEMS.iter().any(|stem| line.contains(stem))
}

/// Whether `word` is `verb` or one of its regular inflections: `creates`,
/// `created`, `creating`, `saving`, `putting`, `stored`. Base-form matching
/// keeps `address` from matching `add`.
fn word_is_verb_form(word: &str, verb: &str) -> bool {
    if word == verb {
        return true;
    }
    let mut forms = vec![
        format!("{verb}s"),
        format!("{verb}es"),
        format!("{verb}ed"),
        format!("{verb}d"),
        format!("{verb}ing"),
    ];
    if let Some(stem) = verb.strip_suffix('e') {
        forms.push(format!("{stem}ing"));
    }
    if let Some(stem) = verb.strip_suffix('y') {
        forms.push(format!("{stem}ies"));
        forms.push(format!("{stem}ied"));
        forms.push(format!("{stem}ying"));
    }
    let last = verb.chars().last();
    if let Some(last) = last {
        forms.push(format!("{verb}{last}ing"));
        forms.push(format!("{verb}{last}ed"));
    }
    forms.iter().any(|form| form == word)
}

/// A whole path segment that names a route parameter or group:
/// `[name]`, `[...name]`, `[[...name]]`, or `(name)`, where `name` is a
/// non-empty run of ASCII letters, digits, `_`, or `-`. Only such a segment
/// may carry brackets; `x[0]` or `f(a)` still reads as code.
fn is_route_segment(segment: &str) -> bool {
    let name = segment
        .strip_prefix("[[...")
        .and_then(|rest| rest.strip_suffix("]]"))
        .or_else(|| {
            segment
                .strip_prefix("[...")
                .and_then(|rest| rest.strip_suffix(']'))
        })
        .or_else(|| {
            segment
                .strip_prefix('[')
                .and_then(|rest| rest.strip_suffix(']'))
        })
        .or_else(|| {
            segment
                .strip_prefix('(')
                .and_then(|rest| rest.strip_suffix(')'))
        });
    name.is_some_and(|name| {
        !name.is_empty()
            && name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
    })
}

/// `03/04/2026` and `1/2` are dates and fractions, not paths.
fn all_segments_are_digits(value: &str) -> bool {
    value.contains('/')
        && value
            .split('/')
            .all(|segment| !segment.is_empty() && segment.chars().all(|ch| ch.is_ascii_digit()))
}

fn is_artifact_list_line(line: &str) -> bool {
    let line = line.trim_start();
    line.starts_with("- ")
        || line.starts_with("* ")
        || line.chars().next().is_some_and(|ch| ch.is_ascii_digit())
}

fn looks_like_section_boundary(line: &str) -> bool {
    line.ends_with(':') || line.starts_with('#')
}

fn artifact_candidate_from_line(line: &str) -> Option<String> {
    let mut value = line.trim();
    value = value
        .trim_start_matches("- ")
        .trim_start_matches("* ")
        .trim_start();
    if let Some((head, tail)) = value.split_once(". ")
        && head.chars().all(|ch| ch.is_ascii_digit())
    {
        value = tail.trim_start();
    }
    let first = value.split_whitespace().next().unwrap_or_default();
    let candidate = first
        .trim_matches('`')
        .trim_matches('"')
        .trim_matches('\'')
        .trim_end_matches([',', ';']);
    if looks_like_artifact_path(candidate) {
        Some(candidate.to_string())
    } else {
        None
    }
}

fn backticked_candidates(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(start) = rest.find('`') {
        let after_start = &rest[start + 1..];
        let Some(end) = after_start.find('`') else {
            break;
        };
        out.push(after_start[..end].trim().to_string());
        rest = &after_start[end + 1..];
    }
    out
}

fn looks_like_artifact_path(value: &str) -> bool {
    if value.is_empty() || value.starts_with("http://") || value.starts_with("https://") {
        return false;
    }
    if value.contains('/') {
        return true;
    }
    matches!(
        value,
        "Cargo.toml"
            | "README.md"
            | "package.json"
            | "tsconfig.json"
            | "index.html"
            | "pyproject.toml"
    ) || Path::new(value).extension().is_some_and(|ext| {
        matches!(
            ext.to_str().unwrap_or_default(),
            "js" | "jsx"
                | "ts"
                | "tsx"
                | "rs"
                | "py"
                | "md"
                | "txt"
                | "csv"
                | "json"
                | "toml"
                | "yaml"
                | "yml"
                | "html"
                | "css"
        )
    })
}
