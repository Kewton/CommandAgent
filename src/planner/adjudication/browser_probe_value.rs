#[cfg(test)]
use super::super::DevServerCleanupFn;
use super::{
    BrowserInteractionProbeOptions, BrowserReadinessObservation, Config, ReleaseEvidence,
    ReleaseEvidenceKind, ReleaseEvidenceStatus, ReleaseGateSummary, RequiredChecks, Value,
    bool_field_deep, classify_release_evidence_json, cleanup_dev_server_child, dedup_strings,
    dev_server_probe_runtime_enabled, interaction_probe,
    interaction_probe_infrastructure_failure_reason, interaction_probe_unavailable_reason,
    interaction_probe_unavailable_reason_value, numeric_field_deep,
    run_nextjs_dev_route_probe_value_with_runtime, text_field_deep,
};
use crate::minimal_loop::interaction_probe::InteractionProbeOutcome;
use std::path::Path;

#[cfg(test)]
pub(crate) fn run_nextjs_dev_route_probe_with_interaction_options(
    config: &Config,
    evidence_path: &Path,
    interaction_options: BrowserInteractionProbeOptions,
    requested_port: Option<u16>,
) -> Value {
    run_nextjs_dev_route_probe_value_with_interaction_options(
        config,
        evidence_path,
        interaction_options,
        requested_port,
    )
    .0
}

pub(crate) fn run_nextjs_dev_route_probe_value_with_interaction_options(
    config: &Config,
    evidence_path: &Path,
    interaction_options: BrowserInteractionProbeOptions,
    requested_port: Option<u16>,
) -> (Value, Option<InteractionProbeOutcome>) {
    let mut interaction = None;
    let evidence = run_nextjs_dev_route_probe_value_with_runtime(
        config,
        evidence_path,
        dev_server_probe_runtime_enabled(config),
        cleanup_dev_server_child,
        interaction_options,
        requested_port,
        &mut interaction,
    );
    (evidence, interaction)
}

#[cfg(test)]
#[allow(
    clippy::too_many_arguments,
    reason = "probe runtime inputs are explicit"
)]
pub(crate) fn run_nextjs_dev_route_probe_with_runtime(
    config: &Config,
    evidence_path: &Path,
    runtime_enabled: bool,
    cleanup_fn: DevServerCleanupFn,
    interaction_options: BrowserInteractionProbeOptions,
    requested_port: Option<u16>,
) -> Value {
    let mut interaction = None;
    run_nextjs_dev_route_probe_value_with_runtime(
        config,
        evidence_path,
        runtime_enabled,
        cleanup_fn,
        interaction_options,
        requested_port,
        &mut interaction,
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProbeEvidenceRecord {
    pub(crate) value: Value,
    pub(crate) path: String,
}

impl ProbeEvidenceRecord {
    pub(crate) fn new(value: Value, path: String) -> Self {
        Self { value, path }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FinalProbeEvidence {
    Observed(ProbeEvidenceRecord),
    Unavailable { reason: String, path: String },
}

impl FinalProbeEvidence {
    fn observed(value: Value, path: String) -> Self {
        Self::Observed(ProbeEvidenceRecord { value, path })
    }

    fn unavailable(reason: impl Into<String>) -> Self {
        Self::Unavailable {
            reason: reason.into(),
            path: String::new(),
        }
    }

    fn path(&self) -> &str {
        match self {
            Self::Observed(record) => &record.path,
            Self::Unavailable { path, .. } => path,
        }
    }

    fn value(&self) -> Option<&Value> {
        match self {
            Self::Observed(record) => Some(&record.value),
            Self::Unavailable { .. } => None,
        }
    }

    fn release(&self, kind: ReleaseEvidenceKind) -> ReleaseEvidence {
        let status = match self {
            Self::Observed(record) => classify_release_evidence_json(kind, &record.value),
            Self::Unavailable { reason, .. } => ReleaseEvidenceStatus::Unavailable(reason.clone()),
        };
        ReleaseEvidence {
            status,
            path: self.path().to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FinalProbeObservation {
    browser: FinalProbeEvidence,
    screen: Option<FinalProbeEvidence>,
    interaction: Option<FinalProbeEvidence>,
    interaction_probe_performed: bool,
    screen_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FinalProbeValue {
    Unavailable { reason: String },
    Observation(Box<FinalProbeObservation>),
}

fn interaction_observation_value(
    observation: &crate::minimal_loop::interaction_probe::BrowserInteractionObservation,
    screen_only: bool,
) -> Value {
    if screen_only && !observation.evidence_value.is_null() {
        observation.evidence_value.clone()
    } else {
        interaction_probe::interaction_observation_json(observation)
    }
}

fn interaction_performed_value(value: &Value) -> bool {
    let details = value
        .get("browser_details")
        .or_else(|| value.get("details"))
        .filter(|value| value.is_object());
    bool_field_deep(value, details, &["interaction_performed"]) == Some(true)
}

fn missing_evidence_reason(config: &Config, missing: &str) -> String {
    interaction_probe::playwright_availability(&config.workspace_root)
        .unavailable_reason()
        .map(str::to_string)
        .unwrap_or_else(|| missing.to_string())
}

#[cfg(test)]
pub(crate) fn test_probe_value(
    browser: Option<Value>,
    screen: Option<Value>,
    interaction: Option<Value>,
    interaction_probe_performed: bool,
) -> FinalProbeValue {
    let browser = browser
        .map(|value| FinalProbeEvidence::observed(value, String::new()))
        .unwrap_or_else(|| FinalProbeEvidence::unavailable("browser_readiness_evidence_missing"));
    let screen_only = screen.is_some() && interaction.is_none();
    FinalProbeValue::Observation(Box::new(FinalProbeObservation {
        browser,
        screen: screen.map(|value| FinalProbeEvidence::observed(value, String::new())),
        interaction: interaction.map(|value| FinalProbeEvidence::observed(value, String::new())),
        interaction_probe_performed,
        screen_only,
    }))
}

#[cfg(test)]
pub(crate) fn test_probe_value_with_browser_path(
    browser: Value,
    path: &str,
    interaction_probe_performed: bool,
) -> FinalProbeValue {
    FinalProbeValue::Observation(Box::new(FinalProbeObservation {
        browser: FinalProbeEvidence::observed(browser, path.to_string()),
        screen: None,
        interaction: None,
        interaction_probe_performed,
        screen_only: false,
    }))
}

type TestimonyValues<'a> = (Option<(&'a Value, &'a str)>, Option<(&'a Value, &'a str)>);

impl FinalProbeValue {
    pub(crate) fn unavailable(reason: impl Into<String>) -> Self {
        Self::Unavailable {
            reason: reason.into(),
        }
    }

    pub(crate) fn from_probe_outcome(
        config: &Config,
        browser: ProbeEvidenceRecord,
        outcome: Option<InteractionProbeOutcome>,
        screen_only: bool,
    ) -> Self {
        let browser = FinalProbeEvidence::Observed(browser);
        match outcome {
            Some(InteractionProbeOutcome::Observation(observation)) => {
                let value = interaction_observation_value(&observation, screen_only);
                let evidence = FinalProbeEvidence::observed(
                    value.clone(),
                    observation.evidence_path.display().to_string(),
                );
                let interaction_probe_performed = interaction_performed_value(&value);
                if screen_only {
                    Self::Observation(Box::new(FinalProbeObservation {
                        browser,
                        screen: Some(evidence),
                        interaction: None,
                        interaction_probe_performed: false,
                        screen_only: true,
                    }))
                } else {
                    Self::Observation(Box::new(FinalProbeObservation {
                        browser,
                        screen: None,
                        interaction: Some(evidence),
                        interaction_probe_performed,
                        screen_only: false,
                    }))
                }
            }
            Some(InteractionProbeOutcome::Unavailable(reason)) => {
                let evidence = FinalProbeEvidence::unavailable(reason);
                if screen_only {
                    Self::Observation(Box::new(FinalProbeObservation {
                        browser,
                        screen: Some(evidence),
                        interaction: None,
                        interaction_probe_performed: false,
                        screen_only: true,
                    }))
                } else {
                    Self::Observation(Box::new(FinalProbeObservation {
                        browser,
                        screen: None,
                        interaction: Some(evidence),
                        interaction_probe_performed: false,
                        screen_only: false,
                    }))
                }
            }
            None => {
                if screen_only {
                    Self::Observation(Box::new(FinalProbeObservation {
                        browser,
                        screen: Some(FinalProbeEvidence::unavailable(missing_evidence_reason(
                            config,
                            "browser_screen_evidence_missing",
                        ))),
                        interaction: None,
                        interaction_probe_performed: false,
                        screen_only: true,
                    }))
                } else {
                    Self::Observation(Box::new(FinalProbeObservation {
                        browser,
                        screen: None,
                        interaction: Some(FinalProbeEvidence::unavailable(
                            missing_evidence_reason(config, "interaction_evidence_missing"),
                        )),
                        interaction_probe_performed: false,
                        screen_only: false,
                    }))
                }
            }
        }
    }

    pub(crate) fn from_browser_observation(
        config: &Config,
        observation: &BrowserReadinessObservation,
        outcome: Option<InteractionProbeOutcome>,
        screen_only: bool,
    ) -> Self {
        let record = ProbeEvidenceRecord::new(
            crate::minimal_loop::browser_probe::browser_readiness_evidence_json(observation),
            observation.evidence_path.display().to_string(),
        );
        Self::from_probe_outcome(config, record, outcome, screen_only)
    }

    pub(crate) fn interaction_value(&self) -> Option<&Value> {
        match self {
            Self::Observation(observation) if !observation.screen_only => observation
                .interaction
                .as_ref()
                .and_then(FinalProbeEvidence::value),
            _ => None,
        }
    }

    pub(crate) fn interaction_probe_performed(&self) -> bool {
        match self {
            Self::Observation(observation) => observation.interaction_probe_performed,
            Self::Unavailable { .. } => false,
        }
    }

    pub(crate) fn write_run_dir_records(&self, config: &Config) {
        let Some(run_dir) = config
            .eval_events_path
            .as_deref()
            .and_then(Path::parent)
            .filter(|run_dir| !super::same_path(run_dir, &config.workspace_root))
        else {
            return;
        };
        let Self::Observation(observation) = self else {
            return;
        };
        let write = |name: &str, evidence: &FinalProbeEvidence| {
            if let FinalProbeEvidence::Observed(record) = evidence {
                super::write_release_evidence_json(&run_dir.join(name), &record.value);
            }
        };
        write("browser-readiness.json", &observation.browser);
        if let Some(screen) = &observation.screen {
            write("browser-screen.json", screen);
        }
        if let Some(interaction) = &observation.interaction {
            write("browser-interaction.json", interaction);
        }
    }

    pub(crate) fn testimony_values(&self) -> TestimonyValues<'_> {
        let Self::Observation(observation) = self else {
            return (None, None);
        };
        let browser = match &observation.browser {
            FinalProbeEvidence::Observed(record) => Some((&record.value, record.path.as_str())),
            FinalProbeEvidence::Unavailable { .. } => None,
        };
        let interaction = if observation.screen_only {
            None
        } else {
            observation
                .interaction
                .as_ref()
                .and_then(|evidence| match evidence {
                    FinalProbeEvidence::Observed(record) => {
                        Some((&record.value, record.path.as_str()))
                    }
                    FinalProbeEvidence::Unavailable { .. } => None,
                })
        };
        (browser, interaction)
    }
}

fn evidence_from_option(
    evidence: Option<&FinalProbeEvidence>,
    kind: ReleaseEvidenceKind,
    config: &Config,
    missing: &str,
) -> ReleaseEvidence {
    match evidence {
        Some(evidence) => evidence.release(kind),
        None => ReleaseEvidence {
            status: ReleaseEvidenceStatus::Unavailable(missing_evidence_reason(config, missing)),
            path: String::new(),
        },
    }
}

fn screen_remediation(value: Option<&Value>) -> Option<String> {
    let value = value?;
    let details = value
        .get("browser_details")
        .or_else(|| value.get("details"))
        .filter(|value| value.is_object());
    text_field_deep(value, details, &["remediation"]).filter(|remediation| !remediation.is_empty())
}

fn release_evidence_canvas_marker_is_false(value: Option<&Value>) -> bool {
    value.is_some_and(|value| {
        let details = value
            .get("browser_details")
            .or_else(|| value.get("details"))
            .filter(|value| value.is_object());
        bool_field_deep(value, details, &["ssr_has_canvas", "has_canvas"]) == Some(false)
    })
}

fn release_interaction_surface_authoritative(
    interaction: &ReleaseEvidence,
    interaction_value: Option<&Value>,
) -> bool {
    if interaction.path.is_empty() || interaction_value.is_none() {
        return false;
    }
    match &interaction.status {
        ReleaseEvidenceStatus::Passed => true,
        ReleaseEvidenceStatus::Failed(reason) => {
            !interaction_probe_infrastructure_failure_reason(reason)
        }
        ReleaseEvidenceStatus::Unavailable(_) => false,
    }
}

fn release_interaction_canvas_marker(value: Option<&Value>) -> Option<bool> {
    let value = value?;
    let details = value
        .get("browser_details")
        .or_else(|| value.get("details"))
        .filter(|value| value.is_object());
    if let Some(has_canvas) = bool_field_deep(
        value,
        details,
        &[
            "post_js_has_canvas",
            "has_canvas",
            "canvas_found",
            "canvas_available",
        ],
    ) {
        return Some(has_canvas);
    }
    numeric_field_deep(value, details, &["post_js_canvas_count", "canvas_count"])
        .map(|count| count > 0)
}

fn canvas_surface_missing(
    expected: bool,
    browser: &ReleaseEvidence,
    browser_value: Option<&Value>,
    interaction: &ReleaseEvidence,
    interaction_value: Option<&Value>,
) -> bool {
    if !expected {
        return false;
    }
    if release_interaction_surface_authoritative(interaction, interaction_value) {
        return release_interaction_canvas_marker(interaction_value) == Some(false);
    }
    matches!(browser.status, ReleaseEvidenceStatus::Passed)
        && release_evidence_canvas_marker_is_false(browser_value)
}

pub(crate) fn browser_release_gate_from_value(
    config: &Config,
    canvas_surface_expected: bool,
    required_checks: &RequiredChecks,
    probe: &FinalProbeValue,
) -> ReleaseGateSummary {
    let legacy_both = !required_checks.browser_route() && !required_checks.interaction_state();
    let browser_route_required = required_checks.browser_route() || legacy_both;
    let interaction_required = required_checks.interaction_state() || legacy_both;
    let screen_only = browser_route_required && !interaction_required;
    let (browser_evidence, screen_evidence, interaction_evidence) = match probe {
        FinalProbeValue::Observation(observation) => (
            Some(&observation.browser),
            observation.screen.as_ref(),
            observation.interaction.as_ref(),
        ),
        FinalProbeValue::Unavailable { reason } => {
            return unavailable_probe_gate(config, required_checks, screen_only, reason);
        }
    };
    let probe_performed = match probe {
        FinalProbeValue::Observation(observation) => observation.interaction_probe_performed,
        FinalProbeValue::Unavailable { .. } => false,
    };
    let browser = browser_evidence
        .map(|evidence| evidence.release(ReleaseEvidenceKind::BrowserReadiness))
        .unwrap_or(ReleaseEvidence {
            status: ReleaseEvidenceStatus::Unavailable(
                "browser_readiness_evidence_missing".to_string(),
            ),
            path: String::new(),
        });
    let browser_value = browser_evidence.and_then(FinalProbeEvidence::value);
    let browser_status = browser.status.as_status();
    if let ReleaseEvidenceStatus::Failed(reason) = &browser.status {
        let (interaction_status, interaction_path) = if screen_only {
            ("not_applicable".to_string(), String::new())
        } else {
            let interaction = evidence_from_option(
                interaction_evidence,
                ReleaseEvidenceKind::Interaction,
                config,
                "interaction_evidence_missing",
            );
            let mut status = interaction.status.as_status();
            if matches!(interaction.status, ReleaseEvidenceStatus::Unavailable(_)) {
                status = format!("not_exercised:{reason}");
            }
            (status, interaction.path)
        };
        return ReleaseGateSummary {
            status: "failed".to_string(),
            reasons: vec![format!("browser_readiness_failed:{reason}")],
            browser_readiness_status: browser_status,
            browser_readiness_evidence_path: browser.path,
            interaction_evidence_status: interaction_status,
            interaction_evidence_path: interaction_path,
        };
    }
    if screen_only {
        let screen = evidence_from_option(
            screen_evidence,
            ReleaseEvidenceKind::BrowserScreen,
            config,
            "browser_screen_evidence_missing",
        );
        let screen_value = screen_evidence.and_then(FinalProbeEvidence::value);
        if let ReleaseEvidenceStatus::Unavailable(reason) = &browser.status {
            let mut reasons = vec![
                format!("browser_readiness_or_interaction_evidence_required:{reason}"),
                "required_check_not_run:browser_route".to_string(),
            ];
            if interaction_probe_unavailable_reason_value(reason)
                || interaction_probe_unavailable_reason(&config.workspace_root).is_some()
            {
                reasons.push(interaction_probe::INTERACTION_PROBE_SETUP_REMEDIATION.to_string());
            }
            return ReleaseGateSummary {
                status: "partial".to_string(),
                reasons: dedup_strings(reasons),
                browser_readiness_status: browser_status,
                browser_readiness_evidence_path: browser.path,
                interaction_evidence_status: "not_applicable".to_string(),
                interaction_evidence_path: String::new(),
            };
        }
        match &screen.status {
            ReleaseEvidenceStatus::Failed(reason) => {
                return ReleaseGateSummary {
                    status: "failed".to_string(),
                    reasons: vec![format!("browser_route_failed:{reason}")],
                    browser_readiness_status: browser_status,
                    browser_readiness_evidence_path: browser.path,
                    interaction_evidence_status: "not_applicable".to_string(),
                    interaction_evidence_path: String::new(),
                };
            }
            ReleaseEvidenceStatus::Unavailable(reason) => {
                let mut reasons = vec![
                    format!("browser_readiness_or_interaction_evidence_required:{reason}"),
                    "required_check_not_run:browser_route".to_string(),
                ];
                if let Some(remediation) = screen_remediation(screen_value) {
                    reasons.push(remediation);
                }
                if reason != "screen_check_unverified"
                    || interaction_probe_unavailable_reason(&config.workspace_root).is_some()
                {
                    reasons
                        .push(interaction_probe::INTERACTION_PROBE_SETUP_REMEDIATION.to_string());
                }
                return ReleaseGateSummary {
                    status: "partial".to_string(),
                    reasons: dedup_strings(reasons),
                    browser_readiness_status: browser_status,
                    browser_readiness_evidence_path: browser.path,
                    interaction_evidence_status: "not_applicable".to_string(),
                    interaction_evidence_path: String::new(),
                };
            }
            ReleaseEvidenceStatus::Passed => {
                let Some(interactive) =
                    screen_value.and_then(interaction_probe::screen_only::interactive_elements)
                else {
                    return ReleaseGateSummary {
                        status: "partial".to_string(),
                        reasons: dedup_strings(vec![
                            "browser_readiness_or_interaction_evidence_required:browser_screen_evidence_unreadable"
                                .to_string(),
                            "required_check_not_run:browser_route".to_string(),
                        ]),
                        browser_readiness_status: browser_status,
                        browser_readiness_evidence_path: browser.path,
                        interaction_evidence_status: "not_applicable".to_string(),
                        interaction_evidence_path: String::new(),
                    };
                };
                if !interactive.is_empty() {
                    return ReleaseGateSummary {
                        status: "partial".to_string(),
                        reasons: vec!["required_check_not_run:interaction_state".to_string()],
                        browser_readiness_status: browser_status,
                        browser_readiness_evidence_path: browser.path,
                        interaction_evidence_status: "not_applicable".to_string(),
                        interaction_evidence_path: String::new(),
                    };
                }
                return ReleaseGateSummary {
                    status: "pass".to_string(),
                    reasons: Vec::new(),
                    browser_readiness_status: browser_status,
                    browser_readiness_evidence_path: browser.path,
                    interaction_evidence_status: "not_applicable".to_string(),
                    interaction_evidence_path: String::new(),
                };
            }
        }
    }
    let interaction = evidence_from_option(
        interaction_evidence,
        ReleaseEvidenceKind::Interaction,
        config,
        "interaction_evidence_missing",
    );
    let interaction_value = interaction_evidence.and_then(FinalProbeEvidence::value);
    let interaction_status = interaction.status.as_status();
    let canvas_surface_missing = canvas_surface_missing(
        canvas_surface_expected,
        &browser,
        browser_value,
        &interaction,
        interaction_value,
    );
    if let ReleaseEvidenceStatus::Failed(reason) = &interaction.status {
        if interaction_probe_infrastructure_failure_reason(reason) {
            let mut reasons = vec![
                reason.clone(),
                format!("app interaction untested (probe infrastructure failure: {reason})"),
            ];
            if let Some(remediation) = screen_remediation(interaction_value) {
                reasons.push(remediation);
            } else if reason == "probe_dependency_missing:browser_binaries_missing" {
                reasons.push(interaction_probe::INTERACTION_PROBE_SETUP_REMEDIATION.to_string());
            }
            return ReleaseGateSummary {
                status: "failed".to_string(),
                reasons: dedup_strings(reasons),
                browser_readiness_status: browser_status,
                browser_readiness_evidence_path: browser.path,
                interaction_evidence_status: interaction_status,
                interaction_evidence_path: interaction.path,
            };
        }
        return ReleaseGateSummary {
            status: "failed".to_string(),
            reasons: vec![format!("browser_interaction_failed:{reason}")],
            browser_readiness_status: browser_status,
            browser_readiness_evidence_path: browser.path,
            interaction_evidence_status: interaction_status,
            interaction_evidence_path: interaction.path,
        };
    }
    if let ReleaseEvidenceStatus::Unavailable(reason) = &browser.status {
        let mut reasons = vec![format!(
            "browser_readiness_or_interaction_evidence_required:{reason}"
        )];
        if required_checks.browser_route() || legacy_both {
            reasons.push("required_check_not_run:browser_route".to_string());
        }
        if required_checks.interaction_state() || legacy_both {
            reasons.push("required_check_not_run:interaction_state".to_string());
        }
        if interaction_probe_unavailable_reason_value(reason)
            || interaction_probe_unavailable_reason(&config.workspace_root).is_some()
        {
            reasons.push(interaction_probe::INTERACTION_PROBE_SETUP_REMEDIATION.to_string());
        }
        return ReleaseGateSummary {
            status: "partial".to_string(),
            reasons: dedup_strings(reasons),
            browser_readiness_status: browser_status,
            browser_readiness_evidence_path: browser.path,
            interaction_evidence_status: interaction_status,
            interaction_evidence_path: interaction.path,
        };
    }
    if let ReleaseEvidenceStatus::Unavailable(reason) = &interaction.status {
        let mut reasons = Vec::new();
        if canvas_surface_missing {
            reasons.push(
                "browser_readiness_or_interaction_evidence_required:rendered_without_expected_surface"
                    .to_string(),
            );
        }
        if interaction_probe_unavailable_reason_value(reason) {
            if probe_performed {
                reasons.push(
                    "browser_interaction_evidence_required:interaction_detail_missing".to_string(),
                );
                reasons.push("required_check_not_run:interaction_state".to_string());
                return ReleaseGateSummary {
                    status: "partial".to_string(),
                    reasons: dedup_strings(reasons),
                    browser_readiness_status: browser_status,
                    browser_readiness_evidence_path: browser.path,
                    interaction_evidence_status: interaction_status,
                    interaction_evidence_path: interaction.path,
                };
            }
            reasons.extend([
                "interaction_unverified:probe_unavailable".to_string(),
                interaction_probe::INTERACTION_PROBE_SETUP_REMEDIATION.to_string(),
            ]);
            if required_checks.browser_route() || legacy_both {
                reasons.push("required_check_not_run:browser_route".to_string());
            }
            if required_checks.interaction_state() || legacy_both {
                reasons.push("required_check_not_run:interaction_state".to_string());
            }
            return ReleaseGateSummary {
                status: "partial".to_string(),
                reasons: dedup_strings(reasons),
                browser_readiness_status: browser_status,
                browser_readiness_evidence_path: browser.path,
                interaction_evidence_status: interaction_status,
                interaction_evidence_path: interaction.path,
            };
        }
        reasons.push(format!("browser_interaction_evidence_required:{reason}"));
        if required_checks.browser_route() || legacy_both {
            reasons.push("required_check_not_run:browser_route".to_string());
        }
        if required_checks.interaction_state() || legacy_both {
            reasons.push("required_check_not_run:interaction_state".to_string());
        }
        return ReleaseGateSummary {
            status: "partial".to_string(),
            reasons: dedup_strings(reasons),
            browser_readiness_status: browser_status,
            browser_readiness_evidence_path: browser.path,
            interaction_evidence_status: interaction_status,
            interaction_evidence_path: interaction.path,
        };
    }
    ReleaseGateSummary {
        status: "pass".to_string(),
        reasons: Vec::new(),
        browser_readiness_status: browser_status,
        browser_readiness_evidence_path: browser.path,
        interaction_evidence_status: interaction_status,
        interaction_evidence_path: interaction.path,
    }
}

fn unavailable_probe_gate(
    config: &Config,
    required_checks: &RequiredChecks,
    screen_only: bool,
    reason: &str,
) -> ReleaseGateSummary {
    let legacy_both = !required_checks.browser_route() && !required_checks.interaction_state();
    let browser_status = format!("unavailable:{reason}");
    if screen_only {
        let mut reasons = vec![
            format!("browser_readiness_or_interaction_evidence_required:{reason}"),
            "required_check_not_run:browser_route".to_string(),
        ];
        if interaction_probe_unavailable_reason_value(reason)
            || interaction_probe_unavailable_reason(&config.workspace_root).is_some()
        {
            reasons.push(interaction_probe::INTERACTION_PROBE_SETUP_REMEDIATION.to_string());
        }
        return ReleaseGateSummary {
            status: "partial".to_string(),
            reasons: dedup_strings(reasons),
            browser_readiness_status: browser_status,
            browser_readiness_evidence_path: String::new(),
            interaction_evidence_status: "not_applicable".to_string(),
            interaction_evidence_path: String::new(),
        };
    }
    let interaction_reason = missing_evidence_reason(config, "interaction_evidence_missing");
    let mut reasons = vec![format!(
        "browser_readiness_or_interaction_evidence_required:{reason}"
    )];
    if required_checks.browser_route() || legacy_both {
        reasons.push("required_check_not_run:browser_route".to_string());
    }
    if required_checks.interaction_state() || legacy_both {
        reasons.push("required_check_not_run:interaction_state".to_string());
    }
    if interaction_probe_unavailable_reason_value(reason)
        || interaction_probe_unavailable_reason(&config.workspace_root).is_some()
    {
        reasons.push(interaction_probe::INTERACTION_PROBE_SETUP_REMEDIATION.to_string());
    }
    ReleaseGateSummary {
        status: "partial".to_string(),
        reasons: dedup_strings(reasons),
        browser_readiness_status: browser_status,
        browser_readiness_evidence_path: String::new(),
        interaction_evidence_status: format!("unavailable:{interaction_reason}"),
        interaction_evidence_path: String::new(),
    }
}
