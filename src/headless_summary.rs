use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

use crate::config::Config;
use crate::eval_events::terminal_report;
use crate::providers::BilledCostUsd;
use crate::providers::compatible_effort::CompatibleEffortSetting;
use crate::structured_budget::reservation::Money;

pub(crate) use crate::eval_events::terminal_report::TerminalStatus;
pub(crate) use declarations::{emit_end_of_run, markdown_sections as declaration_sections};

mod declarations;

const SCHEMA_VERSION: &str = "commandagent.headless-summary/v1";

#[derive(Debug, Clone)]
pub(crate) struct Source {
    events_path: Option<PathBuf>,
    workspace_root: Option<PathBuf>,
    terminal_status: Option<TerminalStatus>,
    exit_code: Option<i32>,
    model_metadata: Option<ModelMetadata>,
    pack: Option<crate::cli_pack::ResolvedPack>,
}

/// A summary source shared with a run's display hook, the SIGINT finalizer and
/// the final `--summary-json` render, so a resolved model can be shown by all.
pub(crate) type SourceHandle = std::sync::Arc<std::sync::Mutex<Source>>;

pub(crate) fn lock_source(handle: &SourceHandle) -> std::sync::MutexGuard<'_, Source> {
    handle
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Source {
    pub(crate) fn from_config(
        config: &Config,
        pack: Option<&crate::cli_pack::ResolvedPack>,
    ) -> Self {
        Self::from_config_with_compatible_effort(
            config,
            pack,
            CompatibleEffortSetting::from_process_env(),
        )
    }

    /// Rebuild `model_metadata` from the resolved configuration after an
    /// unchosen default model was resolved before display. Only the existing
    /// metadata values change; the schema and the source's other fields stay.
    pub(crate) fn refresh_model_metadata(&mut self, config: &Config) {
        self.model_metadata = Some(model_metadata(
            config,
            CompatibleEffortSetting::from_process_env(),
        ));
    }

    fn from_config_with_compatible_effort(
        config: &Config,
        pack: Option<&crate::cli_pack::ResolvedPack>,
        compatible_effort: CompatibleEffortSetting,
    ) -> Self {
        Self {
            events_path: config.eval_events_path.clone(),
            workspace_root: Some(config.workspace_root.clone()),
            terminal_status: None,
            exit_code: None,
            model_metadata: Some(model_metadata(config, compatible_effort)),
            pack: pack.cloned(),
        }
    }

    /// Whether the run persisted event evidence to project.
    pub(crate) fn has_persisted_events(&self) -> bool {
        !terminal_report::read_events(self.events_path.as_deref()).is_empty()
    }

    /// Whether a pack was selected.
    ///
    /// A selected pack is run-independent evidence, so a read-only action that
    /// resolved one can still project an honest summary (with no run fields).
    pub(crate) fn has_selected_pack(&self) -> bool {
        self.pack.is_some()
    }

    #[allow(dead_code, reason = "staged API for Issue #221 consumer")]
    pub(crate) fn with_terminal_status(mut self, status: TerminalStatus) -> Self {
        self.terminal_status = Some(status);
        self
    }

    #[allow(dead_code, reason = "staged API for Issue #221 consumer")]
    pub(crate) fn with_exit_code(mut self, exit_code: i32) -> Self {
        self.exit_code = Some(exit_code);
        self
    }

    #[cfg(test)]
    fn from_events_path(path: impl Into<PathBuf>) -> Self {
        Self {
            events_path: Some(path.into()),
            workspace_root: None,
            terminal_status: None,
            exit_code: None,
            model_metadata: None,
            pack: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct ModelMetadata {
    executor_provider: String,
    executor_model: String,
    planner_provider: String,
    planner_model: String,
    ollama_think: Option<&'static str>,
    ollama_think_request_field_present: bool,
    /// Issue #931: the per-role declaration of the OpenAI-compatible reasoning
    /// effort. It records what was configured to be sent, not what the server
    /// applied; the `provider_request` event is the evidence of a send.
    compatible_reasoning_effort: Value,
}

fn model_metadata(config: &Config, compatible_effort: CompatibleEffortSetting) -> ModelMetadata {
    ModelMetadata {
        executor_provider: config
            .provider_label(crate::config::ProviderRole::Executor)
            .to_string(),
        executor_model: config.model.clone(),
        planner_provider: config
            .provider_label(crate::config::ProviderRole::Planner)
            .to_string(),
        planner_model: config.planner_model.clone(),
        ollama_think: config.ollama_think.map(crate::config::OllamaThink::as_str),
        ollama_think_request_field_present: config.ollama_think.is_some(),
        compatible_reasoning_effort: crate::providers::compatible_effort::declaration(
            config,
            compatible_effort,
        ),
    }
}

#[derive(Debug, Serialize)]
struct HeadlessSummary {
    schema_version: &'static str,
    run_id: Option<String>,
    verdict: Option<String>,
    assurance: Option<String>,
    score: Option<f64>,
    acceptance_sheet_path: Option<String>,
    artifacts_dir: Option<String>,
    events_path: Option<String>,
    duration_secs: Option<f64>,
    provider_cost_usd: Option<f64>,
    /// Issue #1003: the sum of the amounts the provider reported it billed, one
    /// per `provider_turn_duration`. A decimal string, never a float.
    provider_billed_cost_usd_total: Option<String>,
    provider_billed_cost_complete: Option<bool>,
    provider_billed_cost_calls: u64,
    provider_usage_by_role: Value,
    stop_class: Option<String>,
    directive_round: u64,
    status: Option<&'static str>,
    gate: Option<String>,
    stop_reason: Option<String>,
    next_action: Option<String>,
    changed_files: Vec<String>,
    verify_commands: Vec<String>,
    exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model_metadata: Option<ModelMetadata>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pack: Option<crate::cli_pack::ResolvedPack>,
    /// Issue #1015: the wallet at the end of the run, only for a run that selected one.
    #[serde(skip_serializing_if = "Option::is_none")]
    run_budget: Option<crate::structured_budget::summary::RunBudgetSummary>,
    /// Issue #1015: the declared stages at the end of the run, only for a run that declared them.
    #[serde(skip_serializing_if = "Option::is_none")]
    structured_stages: Option<crate::planner::structured_stages::summary::StagesSummary>,
    /// Issue #1515: declared verification results, only when a declaration exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    verify_command_results: Option<Vec<Value>>,
    /// Issue #1515: profile inference suppressed by a declaration, when one applied.
    #[serde(skip_serializing_if = "Option::is_none")]
    profile_inference_suppressed: Option<String>,
    /// Container workspace scope recorded by `run_start`, only when active.
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace_scope: Option<String>,
}

pub(crate) fn render(source: &Source) -> String {
    let mut value =
        serde_json::to_value(project(source)).expect("headless summary projection is infallible");
    // Resolve the scope from the source's own events path, workspace root, or
    // current scope, so a product thread that never installed the thread-local
    // scope — the SIGINT completion thread — still projects a scrubbed summary.
    let context = crate::eval_events::active_report_context(
        source.events_path.as_deref(),
        source.workspace_root.as_deref(),
    );
    let marker = match &context {
        Some(context) => {
            context.scrub_value_lenient(&mut value);
            context.marker().to_string()
        }
        None => crate::sensitive_data::REDACTED.to_string(),
    };
    crate::eval_events::post_catalog_headless_value(&marker, &mut value);
    serde_json::to_string(&value).expect("headless summary serialization is infallible")
}

fn project(source: &Source) -> HeadlessSummary {
    let events_path = source.events_path.as_deref();
    // Never report a path to an event stream that was not persisted: a summary
    // that points at a missing events.jsonl misleads the reader about the run.
    let persisted_events_path = events_path.filter(|path| path.is_file());
    let events = terminal_report::read_events(events_path);
    let report = terminal_report::project(
        &events,
        events_path,
        source.workspace_root.as_deref(),
        source.terminal_status,
        source.exit_code,
    );
    let interrupted = report.status == Some(TerminalStatus::Interrupted);
    let terminal = latest_terminal(&events);
    let failed = terminal
        .and_then(|event| event.get("ok"))
        .and_then(Value::as_bool)
        == Some(false);
    let assurance = terminal
        .and_then(|event| text(event, "assurance_level"))
        .or_else(|| latest_event_text(&events, "community_profile_verification", "assurance"));
    let verdict = latest_event_text(&events, "ultra_final_acceptance", "verdict")
        .or_else(|| latest_event_text(&events, "workflow_adjudicated", "verdict"))
        .or_else(|| latest_event_text(&events, "community_profile_verification", "verdict"))
        .or_else(|| assurance.clone());
    let duration_secs = terminal
        .and_then(|event| number(event, "time_profile_total_ms"))
        .or_else(|| latest_nested_number(&events, "time_profile", "profile", "total_ms"))
        .map(|milliseconds| milliseconds / 1_000.0);
    let summary_path = persisted_events_path
        .and_then(Path::parent)
        .map(|parent| parent.join("summary.md"))
        .filter(|path| path.is_file());
    let provider_usage_by_role =
        crate::time_profile::aggregate_events(&events).provider_usage_by_role_json();
    let billed = billed_cost_total(&events);
    let current_events = declarations::current_run(&events);
    let declared_result = latest_event(current_events, "declared_verify_result");
    let declared_configured = latest_event(current_events, "declared_verify_configured");
    let verify_command_results = declared_result
        .and_then(|event| event.get("verify_command_results"))
        .and_then(Value::as_array)
        .cloned()
        .or_else(|| {
            declared_configured.and_then(|event| {
                let commands = event.get("commands")?.as_array()?;
                Some(
                    commands
                        .iter()
                        .filter_map(Value::as_str)
                        .map(|command| {
                            serde_json::json!({
                                "command": command,
                                "exit_code": Value::Null,
                                "status": "not_run",
                                "source": "declared",
                            })
                        })
                        .collect(),
                )
            })
        })
        .filter(|items| !items.is_empty());
    let profile_inference_suppressed = declared_configured
        .and_then(|event| event.get("profile_inference_suppressed"))
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(ToOwned::to_owned);

    HeadlessSummary {
        schema_version: SCHEMA_VERSION,
        run_id: persisted_events_path
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .map(|value| value.to_string_lossy().into_owned()),
        verdict,
        assurance,
        score: latest_number(&events, &["score"])
            .or_else(|| latest_nested_number(&events, "score_checkpoint", "vector", "score")),
        acceptance_sheet_path: summary_path.map(display_path),
        artifacts_dir: latest_event_text(&events, "run_start", "workspace_root"),
        workspace_scope: latest_event_text(&events, "run_start", "workspace_scope")
            .filter(|value| value == "container"),
        events_path: persisted_events_path.map(display_path),
        duration_secs,
        provider_cost_usd: latest_number(&events, &["provider_cost_usd", "cost_usd"]),
        provider_billed_cost_usd_total: billed.total,
        provider_billed_cost_complete: billed.complete,
        provider_billed_cost_calls: billed.reported_calls,
        provider_usage_by_role,
        stop_class: failed
            .then(|| {
                if interrupted {
                    // An interruption must not adopt a failure class from an
                    // unrelated event that preceded it. Only an
                    // interruption-specific value survives; otherwise this is
                    // null.
                    terminal.and_then(|event| text(event, "failure_kind"))
                } else {
                    latest_event_text(&events, "planner_quality_retry_exhausted", "stop_class")
                        .or_else(|| {
                            latest_event_text(
                                &events,
                                "community_profile_verification",
                                "violation",
                            )
                            .filter(|value| !value.is_empty())
                            .map(|_| "community_profile_violation".to_string())
                        })
                        .or_else(|| terminal.and_then(|event| text(event, "failure_kind")))
                }
            })
            .flatten(),
        directive_round: latest_integer(&events, "directive_round").unwrap_or(0),
        status: report.status.map(TerminalStatus::as_str),
        gate: report.gate,
        stop_reason: report.stop_reason,
        next_action: report.next_action,
        changed_files: report.changed_files,
        verify_commands: report
            .verifications
            .into_iter()
            .map(|observation| observation.command)
            .collect(),
        exit_code: report.exit_code,
        model_metadata: source.model_metadata.clone(),
        pack: source.pack.clone(),
        run_budget: declarations::run_budget(&events),
        structured_stages: declarations::structured_stages(&events),
        verify_command_results,
        profile_inference_suppressed,
    }
}

/// The provider-billed amounts of one run (Issue #1003).
///
/// An amount is counted once per `provider_turn_duration`; the `provider_response`
/// of the same turn carries the same value and is never added. A value that is
/// not a string holding an unsigned decimal within `BilledCostUsd::MAX` is
/// "not reported", never zero.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct BilledCostTotal {
    /// Decimal text of the sum, or `None` when nothing was reported or the sum overflowed.
    pub(crate) total: Option<String>,
    /// `None` without any provider call; `true` only when every call reported an amount.
    pub(crate) complete: Option<bool>,
    pub(crate) reported_calls: u64,
    pub(crate) provider_calls: u64,
}

pub(crate) fn billed_cost_total(events: &[Value]) -> BilledCostTotal {
    let mut provider_calls = 0_u64;
    let mut reported_calls = 0_u64;
    // `None` once the sum has overflowed.
    let mut sum = Some(Money::ZERO);
    for event in events {
        if event.get("event").and_then(Value::as_str) != Some("provider_turn_duration") {
            continue;
        }
        provider_calls += 1;
        let Some(billed) = event
            .get("provider_billed_cost_usd")
            .and_then(Value::as_str)
            .and_then(BilledCostUsd::from_json_token)
        else {
            continue;
        };
        reported_calls += 1;
        sum = Money::from_billed(&billed)
            .ok()
            .and_then(|amount| sum.and_then(|current| current.checked_add(amount)));
    }
    let (total, complete) = if provider_calls == 0 {
        (None, None)
    } else if reported_calls == 0 {
        (None, Some(false))
    } else {
        (
            sum.map(Money::decimal_text),
            Some(sum.is_some() && reported_calls == provider_calls),
        )
    };
    BilledCostTotal {
        total,
        complete,
        reported_calls,
        provider_calls,
    }
}

/// The `Provider billed cost` line of `summary.md`, only when at least one
/// amount was reported and the sum did not overflow.
pub(crate) fn billed_cost_summary_line(events: &[Value]) -> Option<String> {
    let billed = billed_cost_total(events);
    let total = billed.total?;
    let incomplete = if billed.complete == Some(true) {
        ""
    } else {
        " (incomplete)"
    };
    Some(format!(
        "Provider billed cost: ${total} ({}/{} calls reported){incomplete}",
        billed.reported_calls, billed.provider_calls
    ))
}

fn latest_terminal(events: &[Value]) -> Option<&Value> {
    events
        .iter()
        .rev()
        .find(|event| event.get("event").and_then(Value::as_str) == Some("tui_command_stop"))
        .or_else(|| {
            events
                .iter()
                .rev()
                .find(|event| event.get("event").and_then(Value::as_str) == Some("run_stop"))
        })
}

fn latest_event<'a>(events: &'a [Value], event_name: &str) -> Option<&'a Value> {
    events
        .iter()
        .rev()
        .find(|event| event.get("event").and_then(Value::as_str) == Some(event_name))
}

fn latest_event_text(events: &[Value], event_name: &str, key: &str) -> Option<String> {
    events.iter().rev().find_map(|event| {
        (event.get("event").and_then(Value::as_str) == Some(event_name))
            .then(|| text(event, key))
            .flatten()
    })
}

fn latest_number(events: &[Value], keys: &[&str]) -> Option<f64> {
    events
        .iter()
        .rev()
        .find_map(|event| keys.iter().find_map(|key| number(event, key)))
}

fn latest_nested_number(
    events: &[Value],
    event_name: &str,
    object_key: &str,
    value_key: &str,
) -> Option<f64> {
    events.iter().rev().find_map(|event| {
        (event.get("event").and_then(Value::as_str) == Some(event_name))
            .then(|| {
                event
                    .get(object_key)
                    .and_then(|object| number(object, value_key))
            })
            .flatten()
    })
}

fn latest_integer(events: &[Value], key: &str) -> Option<u64> {
    events
        .iter()
        .rev()
        .find_map(|event| event.get(key).and_then(Value::as_u64))
}

fn text(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn number(value: &Value, key: &str) -> Option<f64> {
    value.get(key).and_then(Value::as_f64)
}

fn display_path(path: impl AsRef<Path>) -> String {
    path.as_ref().display().to_string()
}

#[cfg(test)]
mod golden_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(case: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/corpus/apps/cm0-headless-summary/fixtures")
            .join(case)
            .join("events.jsonl")
    }

    fn summary(case: &str) -> Value {
        serde_json::from_str(&render(&Source::from_events_path(fixture(case)))).unwrap()
    }

    #[test]
    fn full_fixture_projects_existing_terminal_values() {
        let value = summary("full");
        assert_eq!(value["verdict"], "full");
        assert_eq!(value["assurance"], "full");
        assert_eq!(value["score"], 92.5);
        assert_eq!(value["duration_secs"], 12.5);
        assert_eq!(value["provider_cost_usd"], 0.0123);
        assert_eq!(
            value["provider_usage_by_role"]["planner"]["duration_ms"],
            4_500
        );
        assert_eq!(
            value["provider_usage_by_role"]["planner"]["prompt_tokens"],
            700
        );
        assert_eq!(
            value["provider_usage_by_role"]["planner"]["generation_tokens"],
            120
        );
        assert_eq!(
            value["provider_usage_by_role"]["planner"]["thinking_tokens"],
            40
        );
        assert_eq!(
            value["provider_usage_by_role"]["planner"]["prefill_ratio"],
            0.25
        );
        assert_eq!(
            value["provider_usage_by_role"]["executor"]["duration_ms"],
            8_000
        );
        assert!(value["provider_usage_by_role"]["executor"]["thinking_tokens"].is_null());
        assert!(value["stop_class"].is_null());
        assert_eq!(value["directive_round"], 0);
        assert_eq!(value["status"], "completed");
        assert_eq!(value["gate"], "pass");
        assert_eq!(value["stop_reason"], "completed");
        assert_eq!(value["next_action"], "none");
        assert_eq!(value["changed_files"], serde_json::json!([]));
        assert_eq!(
            value["verify_commands"],
            serde_json::json!(["cargo test --test smoke"])
        );
        assert_eq!(value["exit_code"], 0);
    }

    #[test]
    fn failed_fixture_keeps_failure_class_without_upgrading_verdict() {
        let value = summary("failed");
        assert_eq!(value["verdict"], "failed");
        assert_eq!(value["assurance"], "failed");
        assert_eq!(value["stop_class"], "direct_cli_command_failed");
        assert_eq!(value["directive_round"], 1);
        assert_eq!(value["status"], "failed");
        assert_eq!(value["gate"], "failed");
        assert_eq!(value["stop_reason"], "verification failed");
        assert_eq!(value["next_action"], "fix_command_failure");
        assert_eq!(
            value["verify_commands"],
            serde_json::json!(["cargo test --test smoke"])
        );
        assert_eq!(value["exit_code"], 1);
    }

    #[test]
    fn static_fixture_keeps_static_assurance_and_absent_measurements() {
        let value = summary("static");
        assert_eq!(value["verdict"], "static");
        assert_eq!(value["assurance"], "static");
        assert!(value["score"].is_null());
        assert!(value["provider_cost_usd"].is_null());
        assert_eq!(value["provider_usage_by_role"], serde_json::json!({}));
        assert!(value["stop_class"].is_null());
        assert_eq!(value["status"], "completed");
        assert_eq!(value["exit_code"], 0);
    }

    fn billed_fields(value: &Value) -> (Value, Value, Value) {
        (
            value["provider_billed_cost_usd_total"].clone(),
            value["provider_billed_cost_complete"].clone(),
            value["provider_billed_cost_calls"].clone(),
        )
    }

    #[test]
    fn billed_fixture_sums_once_per_turn_without_float_error() {
        let value = summary("billed");
        assert_eq!(
            billed_fields(&value),
            (
                serde_json::json!("0.50154"),
                serde_json::json!(true),
                serde_json::json!(3)
            )
        );
        assert!(value["provider_cost_usd"].is_null());
    }

    #[test]
    fn billed_incomplete_fixture_sums_the_known_calls() {
        assert_eq!(
            billed_fields(&summary("billed-incomplete")),
            (
                serde_json::json!("0.00154"),
                serde_json::json!(false),
                serde_json::json!(2)
            )
        );
    }

    #[test]
    fn calls_without_a_billed_amount_are_not_reported_as_zero() {
        for case in ["billed-none", "full"] {
            let value = summary(case);
            assert_eq!(
                billed_fields(&value),
                (Value::Null, serde_json::json!(false), serde_json::json!(0)),
                "{case}"
            );
        }
        assert_eq!(summary("full")["provider_cost_usd"], 0.0123);
    }

    #[test]
    fn a_run_without_provider_calls_has_no_billed_verdict() {
        assert_eq!(
            billed_fields(&summary("static")),
            (Value::Null, Value::Null, serde_json::json!(0))
        );
    }

    fn turn(billed: Value) -> Value {
        serde_json::json!({"event": "provider_turn_duration", "provider_billed_cost_usd": billed})
    }

    #[test]
    fn unacceptable_billed_values_are_not_reported() {
        let events = vec![
            turn(serde_json::json!("0.25")),
            turn(serde_json::json!("-0.25")),
            turn(serde_json::json!("-0")),
            turn(serde_json::json!(0.5)),
            turn(serde_json::json!("9007199254740992")),
            turn(serde_json::json!("1e400")),
            turn(serde_json::json!("0x10")),
            turn(Value::Null),
        ];
        let billed = billed_cost_total(&events);
        assert_eq!(billed.total.as_deref(), Some("0.25"));
        assert_eq!(billed.complete, Some(false));
        assert_eq!(billed.reported_calls, 1);
        assert_eq!(billed.provider_calls, 8);
    }

    #[test]
    fn the_largest_accepted_amount_and_explicit_zero_are_reported() {
        let events = vec![
            turn(serde_json::json!(BilledCostUsd::MAX)),
            turn(serde_json::json!("0")),
        ];
        let billed = billed_cost_total(&events);
        assert_eq!(billed.total.as_deref(), Some(BilledCostUsd::MAX));
        assert_eq!(billed.complete, Some(true));
        assert_eq!(billed.reported_calls, 2);
    }

    #[test]
    fn a_provider_response_alone_is_never_counted() {
        let events = vec![serde_json::json!(
            {"event": "provider_response", "provider_billed_cost_usd": "1"}
        )];
        let billed = billed_cost_total(&events);
        assert_eq!(billed.total, None);
        assert_eq!(billed.complete, None);
        assert_eq!(billed.reported_calls, 0);
    }

    #[test]
    fn an_overflowing_sum_gives_a_null_total_and_an_incomplete_verdict() {
        // Each amount is within `BilledCostUsd::MAX` (~9.0e33 units), and u128 holds ~3.4e38, so
        // 40,000 of them overflow the sum.
        let events = (0..40_000)
            .map(|_| turn(serde_json::json!(BilledCostUsd::MAX)))
            .collect::<Vec<_>>();
        let billed = billed_cost_total(&events);
        assert_eq!(billed.total, None);
        assert_eq!(billed.complete, Some(false));
        assert_eq!(billed.reported_calls, 40_000);
        assert_eq!(billed_cost_summary_line(&events), None);
    }

    #[test]
    fn money_decimal_text_has_no_trailing_zeros_or_float() {
        let text = |amount: &str| {
            Money::from_billed(&BilledCostUsd::from_json_token(amount).unwrap())
                .unwrap()
                .decimal_text()
        };
        assert_eq!(text("0"), "0");
        assert_eq!(text("0.50"), "0.5");
        assert_eq!(text("12"), "12");
        assert_eq!(text("1.000000000000000001"), "1.000000000000000001");
        assert_eq!(text("1e-400"), "0.000000000000000001");
        assert_eq!(text("5e-3"), "0.005");
    }

    #[test]
    fn issue500_unverified_run_keeps_process_status_and_names_next_action() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(
            "tests/corpus/apps/issue500-unverified-minimal-loop/fixtures/e2e-3b-events.jsonl",
        );
        let value: Value = serde_json::from_str(&render(&Source::from_events_path(path))).unwrap();

        assert_eq!(value["schema_version"], SCHEMA_VERSION);
        assert_eq!(value["status"], "completed");
        assert_eq!(value["exit_code"], 0);
        assert_eq!(value["verdict"], "reduced");
        assert_eq!(value["assurance"], "reduced");
        assert_eq!(value["gate"], "not_applicable");
        assert_eq!(
            value["next_action"],
            crate::eval_events::ACCEPTANCE_UNVERIFIED_NEXT_ACTION
        );
        assert_ne!(value["next_action"], "none");
        assert!(value["stop_class"].is_null());
    }

    #[test]
    fn issue513_plan_verify_observations_populate_verify_commands() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(
            "tests/corpus/apps/issue513-plan-verify-projection/fixtures/plan-verify-events.jsonl",
        );
        let value: Value = serde_json::from_str(&render(&Source::from_events_path(path))).unwrap();

        assert_eq!(value["schema_version"], SCHEMA_VERSION);
        assert_eq!(value["status"], "failed");
        let commands = value["verify_commands"]
            .as_array()
            .expect("verify_commands is always an array")
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>();
        assert!(
            !commands.is_empty(),
            "a run that executed plan verify must not report an empty verify_commands"
        );
        for command in [
            "cargo test --test smoke",
            "python3 -m pytest tests",
            "npm run build",
        ] {
            assert!(
                commands.contains(&command),
                "missing {command}: {commands:?}"
            );
        }
    }

    #[test]
    fn missing_event_stream_is_not_reported_as_run_evidence() {
        let missing = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/corpus/apps/issue513-plan-verify-projection/fixtures/absent.jsonl");
        assert!(!missing.is_file(), "fixture path must not exist");

        let value: Value =
            serde_json::from_str(&render(&Source::from_events_path(missing))).unwrap();

        assert_eq!(value["schema_version"], SCHEMA_VERSION);
        assert!(
            value["run_id"].is_null(),
            "a run-less action must not claim a run id"
        );
        assert!(
            value["events_path"].is_null(),
            "a summary must not point at an event stream that was not persisted"
        );
        assert_eq!(value["verify_commands"], serde_json::json!([]));
    }

    #[test]
    fn explicit_ollama_think_is_recorded_in_model_metadata() {
        let source = Source {
            events_path: Some(fixture("full")),
            workspace_root: None,
            terminal_status: None,
            exit_code: None,
            model_metadata: Some(ModelMetadata {
                executor_provider: "openai".to_string(),
                executor_model: "gpt-5.6-luna".to_string(),
                planner_provider: "ollama".to_string(),
                planner_model: "qwen3.8:27b-mlx".to_string(),
                ollama_think: Some("medium"),
                ollama_think_request_field_present: true,
                compatible_reasoning_effort: Value::Null,
            }),
            pack: None,
        };
        let value: Value = serde_json::from_str(&render(&source)).unwrap();

        assert_eq!(value["model_metadata"]["ollama_think"], "medium");
        assert_eq!(
            value["model_metadata"]["ollama_think_request_field_present"],
            true
        );
        assert_eq!(value["model_metadata"]["planner_model"], "qwen3.8:27b-mlx");
    }

    fn compatible_effort_metadata(
        extra: &[&str],
        setting: CompatibleEffortSetting,
    ) -> (Value, String) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_string_lossy().into_owned();
        let state = dir.path().join("state").to_string_lossy().into_owned();
        let mut arguments = vec!["commandagent", "--cwd", &root, "--state-dir", &state];
        arguments.extend_from_slice(extra);
        let parsed = crate::provider_cli::parse_from(arguments).unwrap();
        let config =
            Config::from_cli_with_provider_options(parsed.cli, parsed.provider_options).unwrap();
        let source = Source::from_config_with_compatible_effort(&config, None, setting);
        let rendered = render(&source);
        let value: Value = serde_json::from_str(&rendered).unwrap();
        (value["model_metadata"].clone(), rendered)
    }

    #[test]
    fn compatible_reasoning_effort_is_declared_per_role_without_touching_ollama_think() {
        let mixed = [
            "--provider",
            "openai-compatible",
            "--base-url",
            "http://127.0.0.1:9/v1",
            "--model",
            "served",
            "--planner-provider",
            "ollama",
            "--planner-model",
            "planner",
            "--think=high",
        ];
        let (metadata, _) = compatible_effort_metadata(
            &mixed,
            CompatibleEffortSetting::parse(Some(std::ffi::OsStr::new(" low "))),
        );
        let effort = &metadata["compatible_reasoning_effort"];
        assert_eq!(effort["status"], "declared");
        assert_eq!(effort["requested_value"], "low");
        assert_eq!(effort["source"], "env");
        assert_eq!(effort["server_support_verified"], false);
        assert_eq!(effort["roles"][0]["role"], "executor");
        assert_eq!(effort["roles"][0]["status"], "declared");
        assert_eq!(effort["roles"][1]["role"], "planner");
        assert_eq!(effort["roles"][1]["status"], "not_applicable");
        assert!(effort["roles"][1]["requested_value"].is_null());
        assert_eq!(metadata["ollama_think"], "high");
        assert_eq!(metadata["ollama_think_request_field_present"], true);

        let (metadata, _) = compatible_effort_metadata(&mixed, CompatibleEffortSetting::Omitted);
        assert_eq!(metadata["compatible_reasoning_effort"]["status"], "omitted");
        assert!(metadata["compatible_reasoning_effort"]["requested_value"].is_null());

        let (metadata, rendered) =
            compatible_effort_metadata(&mixed, CompatibleEffortSetting::Invalid);
        assert_eq!(metadata["compatible_reasoning_effort"]["status"], "invalid");
        assert!(metadata["compatible_reasoning_effort"]["requested_value"].is_null());
        assert!(
            !rendered.contains("\"requested_value\":\"low\""),
            "{rendered}"
        );

        let (metadata, _) = compatible_effort_metadata(
            &["--provider", "ollama", "--model", "m"],
            CompatibleEffortSetting::parse(Some(std::ffi::OsStr::new("low"))),
        );
        assert_eq!(
            metadata["compatible_reasoning_effort"]["status"],
            "not_applicable"
        );
        assert!(metadata["compatible_reasoning_effort"]["requested_value"].is_null());
    }

    #[test]
    fn v1_additive_terminal_fields_are_always_present() {
        let value = summary("full");
        for field in [
            "status",
            "gate",
            "stop_reason",
            "next_action",
            "changed_files",
            "verify_commands",
            "exit_code",
        ] {
            assert!(
                value.get(field).is_some(),
                "missing additive v1 field {field}"
            );
        }
        assert_eq!(value["schema_version"], SCHEMA_VERSION);
    }

    #[test]
    fn typed_terminal_override_supports_interrupted_headless_handoff() {
        let source = Source::from_events_path(fixture("full"))
            .with_terminal_status(TerminalStatus::Interrupted)
            .with_exit_code(130);
        let value: Value = serde_json::from_str(&render(&source)).unwrap();

        assert_eq!(value["status"], "interrupted");
        assert_eq!(value["exit_code"], 130);
        assert_eq!(value["schema_version"], SCHEMA_VERSION);
    }

    #[test]
    fn product_thread_resolves_the_scope_from_the_events_path() {
        // Regression for the SIGINT completion thread: it never installs the
        // thread-local scope, so render must resolve the scope by events path.
        crate::sensitive_data::reset_scopes_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("run/events.jsonl");
        std::fs::create_dir_all(events.parent().unwrap()).unwrap();
        std::fs::write(&events, "").unwrap();
        let canary = "H05_HEADLESS_CANARY_7781";
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog.register(canary);
        crate::sensitive_data::install_scope(catalog, Some(dir.path()), Some(&events));

        let source = Source {
            events_path: Some(events),
            workspace_root: Some(dir.path().to_path_buf()),
            terminal_status: None,
            exit_code: None,
            model_metadata: Some(ModelMetadata {
                executor_provider: "openai".to_string(),
                executor_model: canary.to_string(),
                planner_provider: "openai".to_string(),
                planner_model: canary.to_string(),
                ollama_think: None,
                ollama_think_request_field_present: false,
                compatible_reasoning_effort: Value::Null,
            }),
            pack: None,
        };

        assert!(!render(&source).contains(canary));
        let value = std::thread::spawn(move || render(&source)).join().unwrap();
        assert!(!value.contains(canary), "{value}");
        crate::sensitive_data::reset_scopes_for_tests();
    }

    fn write_events(lines: &[Value]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("run/events.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let body = lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&path, format!("{body}\n")).unwrap();
        (dir, path)
    }

    #[test]
    fn interrupted_run_does_not_adopt_a_pre_interruption_stop_class() {
        let (_dir, path) = write_events(&[
            serde_json::json!({
                "event": "planner_quality_retry_exhausted",
                "stop_class": "planner_quality_exhausted",
            }),
            serde_json::json!({
                "event": "tui_command_stop",
                "ok": false,
                "status": "interrupted",
                "failure_kind": "direct_cli_command_interrupted",
                "stop_reason": "interrupted by user",
                "next_action": "resume_or_rerun_command",
            }),
        ]);
        let value: Value = serde_json::from_str(&render(&Source::from_events_path(path))).unwrap();

        assert_eq!(value["status"], "interrupted");
        assert_eq!(
            value["stop_class"], "direct_cli_command_interrupted",
            "an interruption must not inherit a pre-interruption failure class"
        );
        assert_eq!(value["next_action"], "resume_or_rerun_command");
    }

    #[test]
    fn interrupted_run_without_a_specific_class_reports_no_stop_class() {
        let (_dir, path) = write_events(&[
            serde_json::json!({
                "event": "planner_quality_retry_exhausted",
                "stop_class": "planner_quality_exhausted",
            }),
            serde_json::json!({
                "event": "tui_command_stop",
                "ok": false,
                "status": "interrupted",
            }),
        ]);
        let value: Value = serde_json::from_str(&render(&Source::from_events_path(path))).unwrap();

        assert_eq!(value["status"], "interrupted");
        assert!(
            value["stop_class"].is_null(),
            "no interruption-specific value exists, so stop_class must be null: {value}"
        );
    }

    #[test]
    fn headless_summary_resolves_workspace_scope_and_keeps_post_heuristics_without_scope() {
        crate::sensitive_data::reset_scopes_for_tests();
        crate::sensitive_data::set_current(None);
        let canary = "SYNTHETIC_HEADLESS_WORKSPACE_CANARY_42";
        let (_dir, path) = write_events(&[
            serde_json::json!({
                "event": "verify_command_observed",
                "effective_command": format!("cargo test {canary}"),
                "status": "failed",
            }),
            serde_json::json!({
                "event": "tui_command_stop",
                "ok": false,
                "status": "failed",
                "stop_reason": format!("verification failed {canary}"),
            }),
        ]);
        let workspace = path.parent().unwrap().parent().unwrap().to_path_buf();
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog
            .register_credential("SYNTHETIC_API_KEY", canary)
            .unwrap();
        crate::sensitive_data::install_scope(catalog, Some(&workspace), None);
        crate::sensitive_data::set_current(None);
        let source = Source {
            events_path: Some(path),
            workspace_root: Some(workspace),
            terminal_status: None,
            exit_code: None,
            model_metadata: None,
            pack: None,
        };
        let rendered = render(&source);
        assert!(!rendered.contains(canary), "{rendered}");
        assert!(rendered.contains("<redacted>"), "{rendered}");
        crate::sensitive_data::reset_scopes_for_tests();

        crate::sensitive_data::set_current(None);
        let long = "x".repeat(520);
        let command =
            format!("sk-synthetic-1234 AIzaSynthetic5678 /Users/synthetic-name/project {long}");
        let stop_reason = format!("failed /home/synthetic-name/secret {long}");
        let (_dir, path) = write_events(&[
            serde_json::json!({
                "event": "verify_command_observed",
                "effective_command": command,
                "status": "failed",
            }),
            serde_json::json!({
                "event": "tui_command_stop",
                "ok": false,
                "status": "failed",
                "stop_reason": stop_reason,
            }),
        ]);
        let value: Value = serde_json::from_str(&render(&Source::from_events_path(path))).unwrap();
        let rendered = value.to_string();
        for leaked in ["sk-synthetic-1234", "AIzaSynthetic5678", "synthetic-name"] {
            assert!(!rendered.contains(leaked), "{leaked} leaked: {rendered}");
        }
        let command = value["verify_commands"][0].as_str().unwrap();
        assert!(command.chars().count() <= 500, "{command}");
        assert!(command.contains("/Users/<user>/project"), "{command}");
        let stop_reason = value["stop_reason"].as_str().unwrap();
        assert!(stop_reason.chars().count() <= 500, "{stop_reason}");
        assert!(stop_reason.contains("/home/<user>/secret"), "{stop_reason}");
        crate::sensitive_data::reset_scopes_for_tests();
    }

    #[test]
    fn headless_summary_scrubs_raw_before_transforms_and_heuristics_with_path_scope() {
        crate::sensitive_data::reset_scopes_for_tests();
        crate::sensitive_data::set_current(None);
        let spaced = "SYNTHETIC_HEADLESS_SPACE_A  SYNTHETIC_HEADLESS_SPACE_B";
        let boundary = "ZZZ_HEADLESS_BOUNDARY_END";
        let alpha = "SYNTHETIC_HEADLESS_OVERLAP_ALPHA";
        let spanning = format!("Stop reason: {alpha}");
        let tail = "ALPHA_BETA  TAIL";
        let combined = format!("{alpha}_BETA  TAIL");
        let command = format!("{}   {boundary}", "x".repeat(495));
        let (_dir, path) = write_events(&[
            serde_json::json!({
                "event": "verify_command_observed",
                "effective_command": command,
                "status": "failed",
            }),
            serde_json::json!({
                "event": "tui_command_stop",
                "ok": false,
                "status": "failed",
                "stop_reason": format!("{spaced} {combined}"),
            }),
        ]);
        let workspace = path.parent().unwrap().parent().unwrap().to_path_buf();
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        for value in [spaced, boundary, spanning.as_str(), tail] {
            catalog
                .register_credential("SYNTHETIC_API_KEY", value)
                .unwrap();
        }
        crate::sensitive_data::install_scope(catalog, Some(&workspace), Some(&path));
        crate::sensitive_data::set_current(None);
        let rendered = render(&Source::from_events_path(path));
        crate::sensitive_data::reset_scopes_for_tests();
        for leaked in [
            "SYNTHETIC_HEADLESS",
            "SYNTHETIC_HEADLESS_SPACE",
            "BETA  TAIL",
            "_BETA",
            "ZZ",
        ] {
            assert!(!rendered.contains(leaked), "{leaked} leaked: {rendered}");
        }
        assert!(rendered.contains("<redacted>"), "{rendered}");
    }

    #[test]
    fn failed_run_still_reports_the_planner_quality_stop_class() {
        let (_dir, path) = write_events(&[
            serde_json::json!({
                "event": "planner_quality_retry_exhausted",
                "stop_class": "planner_quality_exhausted",
            }),
            serde_json::json!({
                "event": "tui_command_stop",
                "ok": false,
                "status": "failed",
            }),
        ]);
        let value: Value = serde_json::from_str(&render(&Source::from_events_path(path))).unwrap();

        assert_eq!(value["status"], "failed");
        assert_eq!(value["stop_class"], "planner_quality_exhausted");
    }
    #[test]
    fn declared_verification_fields_are_omitted_without_a_declaration() {
        let value = summary("full");
        assert!(value.get("verify_command_results").is_none(), "{value}");
        assert!(
            value.get("profile_inference_suppressed").is_none(),
            "{value}"
        );
    }

    #[test]
    fn declared_verification_fields_follow_the_current_run_events() {
        let (_dir, path) = write_events(&[
            serde_json::json!({
                "event": "run_start",
                "workspace_root": "/tmp/workspace",
            }),
            serde_json::json!({
                "event": "declared_verify_configured",
                "commands": ["python3 -m pytest -q"],
                "source": "flag",
                "profile_inference_suppressed": "nextjs",
            }),
            serde_json::json!({
                "event": "declared_verify_result",
                "commands": ["python3 -m pytest -q"],
                "source": "declared",
                "verify_command_results": [{
                    "command": "python3 -m pytest -q",
                    "exit_code": 0,
                    "status": "passed",
                    "source": "declared",
                }],
                "commands_passed": true,
            }),
            serde_json::json!({
                "event": "tui_command_stop",
                "ok": true,
                "status": "completed",
                "assurance_level": "reduced",
            }),
        ]);
        let value: Value = serde_json::from_str(&render(&Source::from_events_path(path))).unwrap();
        assert_eq!(
            value["verify_commands"],
            serde_json::json!(["python3 -m pytest -q"])
        );
        assert_eq!(
            value["verify_command_results"],
            serde_json::json!([{
                "command": "python3 -m pytest -q",
                "exit_code": 0,
                "status": "passed",
                "source": "declared",
            }])
        );
        assert_eq!(value["profile_inference_suppressed"], "nextjs");
    }

    #[test]
    fn declared_verification_fields_do_not_leak_from_an_earlier_run() {
        let (_dir, path) = write_events(&[
            serde_json::json!({"event": "run_start"}),
            serde_json::json!({
                "event": "declared_verify_configured",
                "commands": ["cargo test"],
                "profile_inference_suppressed": "rust",
            }),
            serde_json::json!({
                "event": "declared_verify_result",
                "commands": ["cargo test"],
                "verify_command_results": [{
                    "command": "cargo test",
                    "exit_code": 0,
                    "status": "passed",
                    "source": "declared",
                }],
                "commands_passed": true,
            }),
            serde_json::json!({"event": "run_start"}),
            serde_json::json!({
                "event": "tui_command_stop",
                "ok": true,
                "status": "completed",
                "assurance_level": "reduced",
            }),
        ]);
        let value: Value = serde_json::from_str(&render(&Source::from_events_path(path))).unwrap();
        assert!(value.get("verify_command_results").is_none(), "{value}");
        assert!(
            value.get("profile_inference_suppressed").is_none(),
            "{value}"
        );
    }

    #[test]
    fn force_stopped_run_without_final_event_keeps_null_next_action() {
        let (_dir, path) = write_events(&[
            serde_json::json!({
                "event": "plan_final_contract",
                "next_action": "repair_release_gate_failure",
            }),
            serde_json::json!({
                "event": "ultra_final_acceptance",
                "verdict": "full",
                "assurance_level": "reduced",
                "next_action": "none",
            }),
        ]);

        let value: Value = serde_json::from_str(&render(&Source::from_events_path(path))).unwrap();

        assert!(value.as_object().unwrap().contains_key("next_action"));
        assert!(value["next_action"].is_null(), "{value}");
        assert_ne!(value["next_action"], "none", "{value}");
        assert!(value["status"].is_null(), "{value}");
    }

    #[test]
    fn configured_declaration_without_result_reports_not_run() {
        let (_dir, path) = write_events(&[
            serde_json::json!({"event": "run_start"}),
            serde_json::json!({
                "event": "declared_verify_configured",
                "commands": ["cargo test"],
                "source": "preset:local",
            }),
            serde_json::json!({
                "event": "tui_command_stop",
                "ok": false,
                "status": "failed",
            }),
        ]);
        let value: Value = serde_json::from_str(&render(&Source::from_events_path(path))).unwrap();
        assert_eq!(
            value["verify_command_results"],
            serde_json::json!([{
                "command": "cargo test",
                "exit_code": null,
                "status": "not_run",
                "source": "declared",
            }])
        );
        assert!(
            value.get("profile_inference_suppressed").is_none(),
            "{value}"
        );
    }
}
