//! Shared rendered-label inventory used by the summary, Gate and transcript
//! tests (Issue #1079).

use super::{collides_with_fixed_identifier, collides_with_fixed_label};

/// Extract rendered label forms from `rendered` and return `(checked, missing)`.
/// Every extracted form is judged with both registration-side predicates.
pub fn rendered_label_inventory(rendered: &str) -> (usize, Vec<String>) {
    let mut checked = 0usize;
    let mut missing = Vec::new();
    for line in rendered.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('|') || trimmed.starts_with("```") {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('#') {
            let label = rest.trim_start_matches('#').trim_start();
            if label.is_empty() {
                continue;
            }
            let label = label.trim_end_matches(':').trim_end();
            checked += 1;
            check_forms(
                &[
                    label.to_string(),
                    format!("{label}:"),
                    format!("## {label}"),
                ],
                &mut missing,
            );
            continue;
        }
        let stripped = trimmed.strip_prefix("- ").unwrap_or(trimmed).trim_start();
        let label = if let Some((label, _)) = stripped.split_once(": ") {
            Some(label.trim())
        } else if let Some(label) = stripped.strip_suffix(':') {
            Some(label.trim())
        } else if let Some((label, _)) = stripped.split_once('：') {
            Some(label.trim())
        } else if let Some((key, _)) = stripped.split_once('=')
            && key
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
            && key.len() >= 2
        {
            Some(key)
        } else {
            None
        };
        let Some(label) = label else {
            continue;
        };
        if label.is_empty() || label.contains('`') || label.starts_with('/') {
            continue;
        }
        checked += 1;
        let mut forms = vec![label.to_string(), format!("{label}:")];
        if trimmed.starts_with("- ") {
            forms.push(format!("- {label}"));
            forms.push(format!("- {label}:"));
        }
        check_forms(&forms, &mut missing);
    }
    missing.sort();
    missing.dedup();
    (checked, missing)
}

fn check_forms(forms: &[String], missing: &mut Vec<String>) {
    for form in forms {
        if !collides_with_fixed_label(form) || !collides_with_fixed_identifier(form) {
            missing.push(form.clone());
        }
    }
}

/// Shared assertion used by the three label inventories.
pub fn assert_rendered_labels_are_reserved(rendered: &str, source: &str, minimum: usize) {
    let (checked, missing) = rendered_label_inventory(rendered);
    assert!(
        missing.is_empty(),
        "{source}: rendered labels missing from FIXED_LABELS: {missing:?}\n{rendered}"
    );
    assert!(
        checked >= minimum,
        "{source}: label extraction found too few lines: {checked} < {minimum}\n{rendered}"
    );
}
