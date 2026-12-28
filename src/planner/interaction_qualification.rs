use std::path::Path;

use serde_json::Value;

use crate::minimal_loop::interaction_probe::BrowserInteractionProbeOptions;

mod restart_attribution;
mod restart_terminal;

pub const INTERACTION_VERIFIED_HEURISTIC_ONLY: &str = "interaction_verified_heuristic_only";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InteractionFullQualification {
    pub full_eligible: bool,
    pub evidence_status: String,
    pub release_gate_reasons: Vec<String>,
}

pub fn qualify_interaction_evidence(
    value: &Value,
    restart_required: bool,
) -> InteractionFullQualification {
    let details = value
        .get("browser_details")
        .or_else(|| value.get("details"))
        .filter(|details| details.is_object());
    let probe_mode = text_field_deep(value, details, "probe_mode").unwrap_or("heuristic");
    if probe_mode != "contract" {
        return InteractionFullQualification {
            full_eligible: false,
            evidence_status: INTERACTION_VERIFIED_HEURISTIC_ONLY.to_string(),
            release_gate_reasons: vec!["contract_instrumentation_missing:primary".to_string()],
        };
    }

    let contract_hooks = object_field_deep(value, details, "contract_hooks");
    let hook_status = text_field_deep(value, details, "contract_hook_status").unwrap_or("");
    let primary_present = string_array_contains_deep(value, details, "action_hooks", "primary")
        || bool_field_deep(value, details, "primary_present") == Some(true)
        || contract_hooks
            .and_then(|hooks| hooks.get("primary_present"))
            .and_then(Value::as_bool)
            == Some(true);
    let state_changed = nonempty_string_array_deep(value, details, "state_dimensions_changed");
    let restart = restart_attribution::attribute_restart(value, details, contract_hooks);

    let mut reasons = Vec::new();
    if hook_status != "usable" || !primary_present {
        reasons.push("contract_instrumentation_missing:primary".to_string());
    }
    if !state_changed {
        reasons.push("contract_instrumentation_missing:state_change".to_string());
    }
    if restart_required && restart == restart_attribution::RestartAttribution::Missing {
        reasons.push("contract_instrumentation_missing:restart".to_string());
    }
    if reasons.is_empty()
        && restart_required
        && restart == restart_attribution::RestartAttribution::Declared
    {
        restart_attribution::restart_not_exercised_partial()
    } else if reasons.is_empty() {
        InteractionFullQualification {
            full_eligible: true,
            evidence_status: "passed".to_string(),
            release_gate_reasons: reasons,
        }
    } else {
        InteractionFullQualification {
            full_eligible: false,
            evidence_status: format!("failed:{}", reasons[0]),
            release_gate_reasons: reasons,
        }
    }
}

pub fn contract_requires_restart(
    required_capabilities: &[String],
    required_evidence: &[String],
) -> bool {
    required_capabilities
        .iter()
        .any(|item| item == "start_or_restart_flow")
        || required_evidence
            .iter()
            .any(|item| item == "restart_or_recoverable_state_evidence")
}

pub(crate) fn release_interaction_entry_observed(value: &Value, details: Option<&Value>) -> bool {
    let transition_observed = bool_field_deep(value, details, "start_transition") == Some(true)
        || bool_field_deep(value, details, "transition_observed") == Some(true)
        || string_array_contains_deep(value, details, "steps", "start_transition")
        || string_array_contains_deep(value, details, "steps", "recovery_transition");
    let surface_visible = bool_field_deep(value, details, "surface_visible") == Some(true)
        || bool_field_deep(value, details, "interactive_surface") == Some(true)
        || string_array_contains_deep(value, details, "steps", "surface_visible");
    let start_control_absent = [
        "start_control_found",
        "start_control_present",
        "start_like_control_found",
        "start_like_control_present",
        "primary_action_found",
        "primary_action_present",
        "primary_control_found",
        "primary_control_present",
    ]
    .iter()
    .any(|key| bool_field_deep(value, details, key) == Some(false));
    transition_observed || (surface_visible && start_control_absent)
}

pub(crate) fn release_interaction_detail_observed(value: &Value, details: Option<&Value>) -> bool {
    let input_state_changed = [
        "input_state_change",
        "state_changed",
        "visible_state_changed",
    ]
    .iter()
    .any(|key| bool_field_deep(value, details, key) == Some(true))
        || string_array_contains_deep(value, details, "steps", "input_state_change");
    input_state_changed && release_interaction_entry_observed(value, details)
}

pub(crate) fn browser_interaction_probe_options(
    required_capabilities: &[String],
    required_evidence: &[String],
) -> BrowserInteractionProbeOptions {
    let mut requirements = required_capabilities.iter().chain(required_evidence.iter());
    let text_entry_required = requirements.clone().any(|value| {
        let lower = value.to_ascii_lowercase();
        lower.contains("text")
            || lower.contains("editor")
            || lower.contains("note")
            || lower.contains("todo")
            || lower.contains("content")
            || lower.contains("preview")
            || lower.contains("render")
            || lower == "input_output_contract"
            || lower == "requested_content"
            || lower == "requested_content_evidence"
            || lower == "live_preview"
            || lower == "live_preview_evidence"
    });
    let token_echo_required = requirements.any(|value| {
        let lower = value.to_ascii_lowercase();
        lower.contains("preview")
            || lower.contains("render")
            || lower.contains("content")
            || lower == "requested_content"
            || lower == "requested_content_evidence"
            || lower == "live_preview"
            || lower == "live_preview_evidence"
    });
    BrowserInteractionProbeOptions {
        persistence_required: required_capabilities
            .iter()
            .any(|capability| capability == "persistence")
            || required_evidence
                .iter()
                .any(|evidence| evidence == "persistence_evidence"),
        text_entry_required,
        token_echo_required,
    }
}

pub(crate) fn enforce_release_gate_value(
    release_gate_status: &mut String,
    release_gate_reasons: &mut Vec<String>,
    interaction_evidence_status: &mut String,
    interaction_value: Option<&Value>,
    restart_required: bool,
    root: &Path,
    profile: &str,
) {
    if interaction_evidence_status != "passed" {
        return;
    }
    let qualification = qualification_from_value(interaction_value, restart_required);
    if qualification.full_eligible {
        return;
    }
    // Partial only ever replaces a gate that has not failed yet; it never lifts one.
    if matches!(release_gate_status.as_str(), "pass" | "partial")
        && let Some(partial) = restart_attribution::is_restart_not_exercised(&qualification)
            .then(|| qualification.clone())
            .or_else(|| {
                restart_terminal::overlay_only_restart_partial(&qualification, root, profile)
            })
    {
        *release_gate_status = "partial".to_string();
        *interaction_evidence_status = partial.evidence_status;
        for reason in partial.release_gate_reasons {
            if !release_gate_reasons.contains(&reason) {
                release_gate_reasons.push(reason);
            }
        }
        return;
    }
    *release_gate_status = "failed".to_string();
    *interaction_evidence_status = qualification.evidence_status;
    for reason in qualification.release_gate_reasons {
        if !release_gate_reasons.contains(&reason) {
            release_gate_reasons.push(reason);
        }
    }
}

#[cfg(test)]
pub(crate) fn enforce_release_gate(
    release_gate_status: &mut String,
    release_gate_reasons: &mut Vec<String>,
    interaction_evidence_status: &mut String,
    interaction_evidence_path: &str,
    restart_required: bool,
    root: &Path,
    profile: &str,
) {
    let value = Path::new(interaction_evidence_path)
        .is_file()
        .then(|| std::fs::read_to_string(interaction_evidence_path).ok())
        .flatten()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    enforce_release_gate_value(
        release_gate_status,
        release_gate_reasons,
        interaction_evidence_status,
        value.as_ref(),
        restart_required,
        root,
        profile,
    );
}

fn qualification_from_value(
    value: Option<&Value>,
    restart_required: bool,
) -> InteractionFullQualification {
    match value {
        Some(value) if value.get("ok").and_then(Value::as_bool) == Some(false) => {
            InteractionFullQualification {
                full_eligible: false,
                evidence_status: "failed:interaction_probe_failed".to_string(),
                release_gate_reasons: vec!["interaction_probe_failed".to_string()],
            }
        }
        Some(value) => qualify_interaction_evidence(value, restart_required),
        None => InteractionFullQualification {
            full_eligible: false,
            evidence_status: "failed:contract_instrumentation_evidence_unreadable".to_string(),
            release_gate_reasons: vec!["contract_instrumentation_evidence_unreadable".to_string()],
        },
    }
}

fn text_field_deep<'a>(value: &'a Value, details: Option<&'a Value>, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str).or_else(|| {
        details
            .and_then(|details| details.get(key))
            .and_then(Value::as_str)
    })
}

fn bool_field_deep(value: &Value, details: Option<&Value>, key: &str) -> Option<bool> {
    value.get(key).and_then(Value::as_bool).or_else(|| {
        details
            .and_then(|details| details.get(key))
            .and_then(Value::as_bool)
    })
}

fn numeric_field_deep(value: &Value, details: Option<&Value>, key: &str) -> Option<i64> {
    value.get(key).and_then(Value::as_i64).or_else(|| {
        details
            .and_then(|details| details.get(key))
            .and_then(Value::as_i64)
    })
}

fn object_field_deep<'a>(
    value: &'a Value,
    details: Option<&'a Value>,
    key: &str,
) -> Option<&'a Value> {
    value.get(key).filter(|item| item.is_object()).or_else(|| {
        details
            .and_then(|details| details.get(key))
            .filter(|item| item.is_object())
    })
}

fn array_field_deep<'a>(
    value: &'a Value,
    details: Option<&'a Value>,
    key: &str,
) -> Option<&'a Vec<Value>> {
    value.get(key).and_then(Value::as_array).or_else(|| {
        details
            .and_then(|details| details.get(key))
            .and_then(Value::as_array)
    })
}

fn string_array_contains_deep(
    value: &Value,
    details: Option<&Value>,
    key: &str,
    expected: &str,
) -> bool {
    array_field_deep(value, details, key)
        .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(expected)))
}

fn nonempty_string_array_deep(value: &Value, details: Option<&Value>, key: &str) -> bool {
    array_field_deep(value, details, key).is_some_and(|items| {
        items
            .iter()
            .any(|item| item.as_str().is_some_and(|item| !item.trim().is_empty()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn contract_mode_requires_primary_and_observed_state_dimension() {
        let qualified = qualify_interaction_evidence(
            &json!({
                "probe_mode": "contract",
                "contract_hook_status": "usable",
                "action_hooks": ["primary"],
                "state_dimensions_changed": ["score"]
            }),
            false,
        );

        assert!(qualified.full_eligible, "{qualified:?}");
        assert_eq!(qualified.evidence_status, "passed");
    }

    #[test]
    fn restart_contract_requires_restart_hook_evidence() {
        let qualified = qualify_interaction_evidence(
            &json!({
                "probe_mode": "contract",
                "contract_hook_status": "usable",
                "action_hooks": ["primary"],
                "state_dimensions_changed": ["score"]
            }),
            true,
        );

        assert!(!qualified.full_eligible);
        assert_eq!(
            qualified.release_gate_reasons,
            ["contract_instrumentation_missing:restart"]
        );
    }

    #[test]
    fn heuristic_pass_remains_diagnostic_but_is_not_full_eligible() {
        let qualified = qualify_interaction_evidence(
            &json!({
                "probe_mode": "heuristic",
                "contract_hook_status": "primary_missing",
                "candidate_table": [{"rank": 1, "changed": true}],
                "input_state_change": true
            }),
            false,
        );

        assert!(!qualified.full_eligible);
        assert_eq!(
            qualified.evidence_status,
            INTERACTION_VERIFIED_HEURISTIC_ONLY
        );
        assert_eq!(
            qualified.release_gate_reasons,
            ["contract_instrumentation_missing:primary"]
        );
    }

    #[test]
    fn release_interaction_detail_accepts_startless_form_and_started_game() {
        let form = serde_json::from_str(include_str!(
            "../../tests/corpus/apps/issue421-nextjs-form-startless-interaction/fixtures/browser-interaction.json"
        ))
        .unwrap();
        let game = serde_json::from_str(include_str!(
            "../../tests/corpus/apps/nextjs-testimony-quiz/browser-interaction.json"
        ))
        .unwrap();

        assert!(release_interaction_detail_observed(&form, None));
        assert!(release_interaction_detail_observed(&game, None));
    }

    #[test]
    fn release_interaction_detail_still_requires_input_state_change() {
        let evidence = serde_json::from_str(include_str!(
            "../../tests/corpus/apps/issue421-nextjs-form-startless-interaction/fixtures/browser-interaction-missing-input-state.json"
        ))
        .unwrap();

        assert!(!release_interaction_detail_observed(&evidence, None));
    }
}
