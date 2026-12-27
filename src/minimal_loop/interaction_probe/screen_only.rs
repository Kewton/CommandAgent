use std::cell::Cell;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{BrowserInteractionObservation, BrowserInteractionProbeOptions};

thread_local! {
    static SCREEN_ONLY: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn active() -> bool {
    SCREEN_ONLY.with(Cell::get)
}

pub(crate) fn with_active<R>(active: bool, f: impl FnOnce() -> R) -> R {
    let previous = SCREEN_ONLY.with(|flag| {
        let previous = flag.get();
        flag.set(active);
        previous
    });
    let result = f();
    SCREEN_ONLY.with(|flag| flag.set(previous));
    result
}

pub(crate) fn run_evidence_path(evidence_path: &Path) -> PathBuf {
    evidence_path.with_file_name("browser-screen.json")
}

pub(crate) fn effective_evidence_path(screen_only: bool, evidence_path: &Path) -> PathBuf {
    if screen_only {
        run_evidence_path(evidence_path)
    } else {
        evidence_path.to_path_buf()
    }
}

pub(crate) fn probe_options(screen_only: bool, options: BrowserInteractionProbeOptions) -> Value {
    if screen_only {
        serde_json::json!({
            "persistence_required": options.persistence_required,
            "text_entry_required": options.text_entry_required,
            "token_echo_required": options.token_echo_required,
            "screen_only": true,
        })
    } else {
        serde_json::to_value(options)
            .unwrap_or_else(|_| serde_json::json!({"persistence_required": false}))
    }
}

#[cfg(test)]
pub(crate) fn write_probe_result(
    root: &Path,
    screen_only: bool,
    evidence_path: &Path,
    value: &Value,
    observation: &BrowserInteractionObservation,
) {
    if screen_only {
        write_value(root, evidence_path, value);
    } else {
        super::write_interaction_value(
            root,
            evidence_path,
            &super::interaction_observation_json(observation),
        );
    }
}

pub(crate) fn after_probe_result(
    root: &Path,
    screen_only: bool,
    evidence_path: &Path,
    value: &Value,
    observation: &BrowserInteractionObservation,
) {
    if screen_only {
        write_value(root, evidence_path, value);
    } else {
        super::mirror_interaction_observation(root, evidence_path, observation);
    }
}

pub(crate) fn workspace_evidence_path(root: &Path) -> PathBuf {
    crate::runtime_paths::evidence_dir(root).join("browser-screen.json")
}

pub(crate) fn write_value(root: &Path, evidence_path: &Path, value: &Value) {
    let mut value = value.clone();
    if let Some(context) = crate::sensitive_data::active_for(Some(root)) {
        context.scrub_value_lenient(&mut value);
    }
    if let Ok(text) = serde_json::to_string_pretty(&value) {
        let text = format!("{text}\n");
        let path = run_evidence_path(evidence_path);
        write_text(&path, &text);
        let workspace = workspace_evidence_path(root);
        if workspace != path {
            write_text(&workspace, &text);
        }
    }
}

fn write_text(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, text);
}

pub(crate) fn interactive_elements(value: &Value) -> Vec<String> {
    value
        .get("interactive_elements")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    #[test]
    fn interaction_probe_uses_one_required_interactive_selector() {
        let source = include_str!("../assets/interaction_probe.js");
        let selector = "canvas, button, [role=button], input, select, textarea, [contenteditable], [data-anvil-action], [data-anvil-state], summary, [role=checkbox], [role=switch], [role=tab]";
        assert_eq!(
            source
                .matches(&format!(
                    "const INTERACTIVE_ELEMENTS_SELECTOR = \"{selector}\";"
                ))
                .count(),
            1
        );
        assert_eq!(
            source
                .matches("page.locator(INTERACTIVE_ELEMENTS_SELECTOR).first()")
                .count(),
            2
        );
        assert_eq!(
            source
                .matches("document.querySelectorAll(selector)")
                .count(),
            2
        );
        assert!(!source.contains("[contenteditable='true']"));
        assert!(!selector.contains("a[href]"));
        assert!(!selector.contains("[role=link]"));
    }
}
