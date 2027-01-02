use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use anyhow::Context;
use serde::Serialize;
use serde_json::{Value, json};

use crate::cli::{Cli, RequestPatternArg};
use crate::config::credentials_store::{self, StoreState};
use crate::config::{Config, OllamaThink, OpenAiApi, Provider, ProviderCliOptions, ProviderRole};
use crate::minimal_loop::interaction_probe::{
    INTERACTION_PROBE_SETUP_REMEDIATION, ProbeAvailability,
};
use crate::providers::guidance::default_model;
use crate::tools::os_sandbox::SandboxMode;

mod compatible_effort;
mod kev;
mod openrouter_routing;
mod os_sandbox;

const SCHEMA_VERSION: &str = "1";
const OLLAMA_TIMEOUT: Duration = Duration::from_secs(2);
const OPENAI_ENDPOINT: &str = "https://api.openai.com";

#[derive(Debug, Clone, Copy)]
struct ReportOptions {
    sandbox_mode: SandboxMode,
    offline: bool,
    kev_enabled: bool,
    request_pattern: Option<RequestPatternArg>,
}

#[derive(Debug, Clone, Copy)]
struct PresetSelection<'a> {
    name: Option<&'a str>,
    error: Option<&'a str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    Pass,
    Warn,
    Fail,
}

impl CheckStatus {
    fn symbol(self) -> &'static str {
        match self {
            Self::Pass => "✓",
            Self::Warn => "!",
            Self::Fail => "✗",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DoctorCheck {
    pub id: String,
    pub category: String,
    pub label: String,
    pub status: CheckStatus,
    pub message: String,
    pub remediation: Option<String>,
    pub details: Value,
}

impl DoctorCheck {
    fn new(
        id: impl Into<String>,
        category: impl Into<String>,
        label: impl Into<String>,
        status: CheckStatus,
        message: impl Into<String>,
        remediation: Option<String>,
        details: Value,
    ) -> Self {
        Self {
            id: id.into(),
            category: category.into(),
            label: label.into(),
            status,
            message: single_line(message.into()),
            remediation: remediation.map(single_line),
            details,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StepWallClockReport {
    pub cap_ms: u64,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BashTimeoutReport {
    pub secs: u64,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DoctorReport {
    pub schema_version: &'static str,
    pub status: CheckStatus,
    pub checks: Vec<DoctorCheck>,
    /// Shown in JSON only when a layer declares the cap, so the pre-#1013
    /// whole-JSON golden stays byte-identical when it is unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_wall_clock: Option<StepWallClockReport>,
    /// The default cap and source, shown in the human report only.
    #[serde(skip)]
    pub step_wall_clock_default: Option<StepWallClockReport>,
    /// Shown in JSON only when a source declares the limit, as the cap is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bash_timeout: Option<BashTimeoutReport>,
    /// The default limit and source, shown in the human report only.
    #[serde(skip)]
    pub bash_timeout_default: Option<BashTimeoutReport>,
}

impl DoctorReport {
    fn from_checks(checks: Vec<DoctorCheck>) -> Self {
        let status = if checks.iter().any(|check| check.status == CheckStatus::Fail) {
            CheckStatus::Fail
        } else if checks.iter().any(|check| check.status == CheckStatus::Warn) {
            CheckStatus::Warn
        } else {
            CheckStatus::Pass
        };
        Self {
            schema_version: SCHEMA_VERSION,
            status,
            checks,
            step_wall_clock: None,
            step_wall_clock_default: None,
            bash_timeout: None,
            bash_timeout_default: None,
        }
    }

    pub fn failed(&self) -> bool {
        self.status == CheckStatus::Fail
    }

    pub fn render_human(&self) -> String {
        let width = self
            .checks
            .iter()
            .map(|check| check.label.chars().count())
            .max()
            .unwrap_or(0);
        let mut lines = vec![format!(
            "CommandAgent doctor: {}",
            status_label(self.status)
        )];
        for check in &self.checks {
            lines.push(format!(
                "{} {:width$}  {}",
                check.status.symbol(),
                check.label,
                check.message,
                width = width
            ));
            if check.status != CheckStatus::Pass
                && let Some(remediation) = &check.remediation
            {
                lines.push(format!("  Remediation: {remediation}"));
            }
        }
        if let Some(line) = self
            .step_wall_clock
            .as_ref()
            .or(self.step_wall_clock_default.as_ref())
        {
            lines.push(format!(
                "Step wall-clock cap: {} ms per structured stage (source={})",
                line.cap_ms, line.source
            ));
        }
        if let Some(line) = self
            .bash_timeout
            .as_ref()
            .or(self.bash_timeout_default.as_ref())
        {
            lines.push(format!(
                "Bash command time limit: {} s (source={})",
                line.secs, line.source
            ));
        }
        lines.join("\n")
    }

    pub fn render_json(&self) -> anyhow::Result<String> {
        serde_json::to_string_pretty(self).context("failed to serialize doctor report")
    }
}

pub fn run_cli(cli: Cli) -> anyhow::Result<()> {
    run_cli_with_provider_options(cli, ProviderCliOptions::default())
}

pub fn run_cli_with_provider_options(
    cli: Cli,
    provider_options: ProviderCliOptions,
) -> anyhow::Result<()> {
    let render_json = cli.json;
    let report = diagnose_cli_with_provider_options(&cli, provider_options)?;
    if render_json {
        println!("{}", report.render_json()?);
    } else {
        println!("{}", report.render_human());
    }
    if report.failed() {
        anyhow::bail!("doctor found failed checks");
    }
    Ok(())
}

pub fn diagnose_cli(cli: &Cli) -> anyhow::Result<DoctorReport> {
    diagnose_cli_with_provider_options(cli, ProviderCliOptions::default())
}

pub fn diagnose_cli_with_provider_options(
    cli: &Cli,
    provider_options: ProviderCliOptions,
) -> anyhow::Result<DoctorReport> {
    let requested_root = cli
        .cwd
        .clone()
        .unwrap_or(std::env::current_dir().context("failed to read current directory")?);
    let root = requested_root
        .canonicalize()
        .unwrap_or_else(|_| requested_root.clone());
    let resolved = Config::from_cli_with_provider_options(cli.clone(), provider_options);
    let fallback_state_dir = cli
        .state_dir
        .clone()
        .unwrap_or_else(crate::config::default_state_dir);
    let resolution_error = resolved
        .as_ref()
        .err()
        .map(|error| crate::sensitive_data::scrub_everything(&format!("{error:#}")));
    let pack = resolved
        .as_ref()
        .ok()
        .map(|config| crate::cli_pack::resolve_for_doctor(cli, config));
    let (effective_preset_name, preset_error) =
        match crate::config::default_preset::resolve_effective_preset_name(
            &root,
            cli.preset.as_deref(),
            cli.no_preset,
        ) {
            Ok(name) => (name, None),
            Err(error) => (
                None,
                Some(crate::sensitive_data::scrub_everything(&format!(
                    "{error:#}"
                ))),
            ),
        };
    Ok(collect_report(
        &root,
        resolved.as_ref().ok(),
        resolution_error.as_deref(),
        PresetSelection {
            name: effective_preset_name.as_deref(),
            error: preset_error.as_deref(),
        },
        &fallback_state_dir,
        pack,
        ReportOptions {
            sandbox_mode: cli.sandbox,
            offline: cli.offline,
            kev_enabled: cli.enable_kev,
            request_pattern: cli.request_pattern,
        },
    ))
}

pub fn diagnose(config: &Config) -> DoctorReport {
    let preset = selected_preset(config);
    collect_report(
        &config.workspace_root,
        Some(config),
        None,
        PresetSelection {
            name: preset.as_deref(),
            error: None,
        },
        &config.state_dir,
        Some(Ok(None)),
        ReportOptions {
            sandbox_mode: SandboxMode::Auto,
            offline: config.offline,
            kev_enabled: crate::minimal_loop::kev_client::is_kev_enabled(),
            request_pattern: None,
        },
    )
}

fn collect_report(
    root: &Path,
    resolved: Option<&Config>,
    resolution_error: Option<&str>,
    preset: PresetSelection<'_>,
    fallback_state_dir: &Path,
    pack: Option<Result<Option<crate::cli_pack::ResolvedPack>, String>>,
    options: ReportOptions,
) -> DoctorReport {
    let mut checks = Vec::new();
    match resolved {
        Some(config) => add_resolved_configuration_checks(&mut checks, config),
        None => checks.push(DoctorCheck::new(
            "config.resolution",
            "configuration",
            "Configuration",
            CheckStatus::Fail,
            resolution_error.unwrap_or("configuration could not be resolved"),
            Some("fix the reported config or preset problem, then rerun --doctor".to_string()),
            json!({ "error": resolution_error.unwrap_or("unknown") }),
        )),
    }
    add_config_file_checks(
        &mut checks,
        root,
        preset.name,
        preset.error,
        resolution_error.is_some(),
    );
    checks.push(pack_selection_check(pack));
    checks.push(extension_profiles_check());
    if let Some(config) = resolved {
        add_provider_checks(&mut checks, config);
    }
    let state_dir = resolved
        .map(|config| config.state_dir.as_path())
        .unwrap_or(fallback_state_dir);
    let dev_server_ports = resolved
        .map(|config| {
            crate::tools::os_sandbox::dev_server_ports(
                &config.profile,
                crate::config::action_goal(&config.action),
            )
        })
        .unwrap_or_default();
    checks.push(os_sandbox::check(
        options.sandbox_mode,
        root,
        state_dir,
        options.offline,
        dev_server_ports,
    ));
    add_interaction_probe_check(&mut checks, root);
    if let Some(check) = kev::check_for_cli(
        root,
        resolved,
        options.kev_enabled,
        options.request_pattern,
        options.offline,
    ) {
        checks.push(check);
    }
    checks.push(writable_directory_check(
        "state.directory_writable",
        "state",
        "State directory",
        state_dir,
        "create the state directory and grant the current user write access",
    ));
    add_terminal_checks(&mut checks, resolved);
    checks.push(writable_directory_check(
        "workspace.root_writable",
        "workspace",
        "Workspace",
        root,
        "grant the current user write access or select a writable --cwd",
    ));
    checks.push(dotenv_check(root));
    if let Some(check) = credentials_store_check(resolved) {
        checks.push(check);
    }
    scrub_checks(&mut checks, root, resolved);
    let mut report = DoctorReport::from_checks(checks);
    let step_wall_clock = resolved.map(|config| StepWallClockReport {
        cap_ms: u64::try_from(config.field_sources.step_wall_clock_cap.cap.as_millis())
            .unwrap_or(u64::MAX),
        source: config.field_sources.step_wall_clock_cap.source.clone(),
    });
    if let Some(cap) = step_wall_clock {
        if cap.source == "default" {
            report.step_wall_clock_default = Some(cap);
        } else {
            report.step_wall_clock = Some(cap);
        }
    }
    if resolved.is_some() {
        let installed = crate::config::bash_timeout::installed();
        let limit = BashTimeoutReport {
            secs: installed.secs(),
            source: installed.source().to_string(),
        };
        if limit.source == "default" {
            report.bash_timeout_default = Some(limit);
        } else {
            report.bash_timeout = Some(limit);
        }
    }
    report
}

/// Scrub every diagnostic message and detail with the run and `${ENV}` staging
/// scope, so a Config resolution error or a resolved value (e.g. a model from a
/// preset) never appears in human or JSON output. Non-value diagnostics (field,
/// source, env name, error kind) are preserved.
fn scrub_checks(checks: &mut [DoctorCheck], root: &Path, resolved: Option<&Config>) {
    let context = crate::sensitive_data::active_for(
        resolved
            .map(|config| config.workspace_root.as_path())
            .or(Some(root)),
    );
    for check in checks {
        check.message = crate::sensitive_data::scrub_everything(&check.message);
        if let Some(remediation) = check.remediation.take() {
            check.remediation = Some(crate::sensitive_data::scrub_everything(&remediation));
        }
        crate::sensitive_data::config_staging::scrub_value_lenient(&mut check.details);
        if let Some(context) = &context {
            context.scrub_value_lenient(&mut check.details);
        }
        scrub_detail_strings(&mut check.details);
    }
}

fn scrub_detail_strings(value: &mut Value) {
    match value {
        Value::String(text) => *text = crate::sensitive_data::scrub_everything(text),
        Value::Array(items) => items.iter_mut().for_each(scrub_detail_strings),
        Value::Object(map) => map.values_mut().for_each(scrub_detail_strings),
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn extension_profiles_check() -> DoctorCheck {
    let profiles = crate::planner::extension_profiles::registered();
    if profiles.is_empty() {
        return DoctorCheck::new(
            "profile.extensions",
            "profile",
            "Draft profiles",
            CheckStatus::Pass,
            "no external draft profiles loaded",
            None,
            json!({ "profiles": [] }),
        );
    }
    DoctorCheck::new(
        "profile.extensions",
        "profile",
        "Draft profiles",
        CheckStatus::Warn,
        format!(
            "loaded {} unapproved profile(s): {}",
            profiles.len(),
            profiles
                .iter()
                .map(|profile| format!("{} ({})", profile.id, profile.manifest_hash))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Some(
            "review each exact-byte manifest hash; external profiles remain capped at static"
                .to_string(),
        ),
        json!({
            "profiles": profiles.iter().map(|profile| json!({
                "id": profile.id,
                "status": "draft",
                "source": profile.source.as_str(),
                "path": profile.manifest_path,
                "manifest_hash": profile.manifest_hash,
                "assurance_ceiling": profile.assurance_ceiling(),
                "base_profile": profile.base_profile,
                "warnings": profile.warnings,
            })).collect::<Vec<_>>()
        }),
    )
}

fn pack_selection_check(
    selection: Option<Result<Option<crate::cli_pack::ResolvedPack>, String>>,
) -> DoctorCheck {
    match selection {
        Some(Ok(Some(pack))) => DoctorCheck::new(
            "pack.selection",
            "pack",
            "Pack selection",
            CheckStatus::Pass,
            format!(
                "resolved {}@{} ({})",
                pack.id,
                pack.version,
                pack.source.as_str()
            ),
            None,
            json!({ "selection": pack }),
        ),
        Some(Ok(None)) => DoctorCheck::new(
            "pack.selection",
            "pack",
            "Pack selection",
            CheckStatus::Pass,
            "no pack selected",
            None,
            json!({ "selection": null }),
        ),
        Some(Err(error)) => DoctorCheck::new(
            "pack.selection",
            "pack",
            "Pack selection",
            CheckStatus::Fail,
            &error,
            Some("correct the pack selector, pin, hash, profile, or extension root".to_string()),
            json!({ "error": error }),
        ),
        None => DoctorCheck::new(
            "pack.selection",
            "pack",
            "Pack selection",
            CheckStatus::Fail,
            "pack selection unavailable because configuration did not resolve",
            Some("fix configuration resolution, then rerun --doctor".to_string()),
            json!({ "selection": null }),
        ),
    }
}

fn add_resolved_configuration_checks(checks: &mut Vec<DoctorCheck>, config: &Config) {
    checks.push(offline_mode_check(config.offline));
    add_setting_check(
        checks,
        "config.model",
        "Model",
        &config.model,
        &config.field_sources.model,
    );
    add_setting_check(
        checks,
        "config.provider",
        "Provider",
        config.provider_label(ProviderRole::Executor),
        &config.field_sources.provider,
    );
    add_setting_check(
        checks,
        "config.planner_model",
        "Planner model",
        &config.planner_model,
        &config.field_sources.planner_model,
    );
    add_setting_check(
        checks,
        "config.planner_provider",
        "Planner provider",
        config.provider_label(ProviderRole::Planner),
        &config.field_sources.planner_provider,
    );
    checks.push(context_budget_check(
        config.context_budget,
        &config.field_sources.context_budget,
        config.provider,
        config.planner_provider,
    ));
    // Show the resolved output limit and its source only when a flag or preset
    // declares one. The built-in `8192` keeps the pre-#1013 `--doctor` output
    // byte-identical, the same rule `compatible_reasoning_replay_check` follows
    // for its default source.
    if config.field_sources.num_predict != "default" {
        checks.push(num_predict_check(
            config.num_predict,
            &config.field_sources.num_predict,
        ));
    }
    add_setting_check(
        checks,
        "config.profile",
        "Profile",
        &config.profile,
        &config.field_sources.profile,
    );
    checks.push(ollama_think_check(
        config.provider,
        config.planner_provider,
        config.ollama_think,
    ));
    checks.push(compatible_effort::compatible_reasoning_effort_check(config));
    if let Some(check) = compatible_reasoning_replay_check(config) {
        checks.push(check);
    }
    checks.push(openrouter_routing::routing_check(config));
    if let Some(check) = stream_timeouts_check(config) {
        checks.push(check);
    }
}

/// Issue #1192: the effective idle deadline and total cap of a streamed turn,
/// with the source of each. Reported only when at least one is set, so a
/// configuration that names neither keeps its prior `--doctor` output byte for
/// byte (the same rule `num_predict` and `compatible_reasoning_replay` follow).
fn stream_timeouts_check(config: &Config) -> Option<DoctorCheck> {
    let resolved = &config.field_sources.stream_timeouts;
    if !resolved.is_configured() {
        return None;
    }
    let idle = match (resolved.idle_secs(), resolved.idle_source()) {
        (Some(secs), Some(source)) => format!("{secs}s (source={source})"),
        _ => "unset".to_string(),
    };
    // An unset total falls back to `chat_timeout_secs`, whose own source is the
    // effective one; say so rather than reporting a bare number.
    let total = match (resolved.total_secs(), resolved.total_source()) {
        (Some(secs), Some(source)) => format!("{secs}s (source={source})"),
        _ => format!(
            "{}s (source={}; from chat_timeout_secs)",
            config.chat_timeout_secs, config.chat_timeout_source
        ),
    };
    Some(DoctorCheck::new(
        "config.stream_timeouts",
        "configuration",
        "Stream deadlines",
        CheckStatus::Pass,
        format!("idle {idle}; total {total}"),
        None,
        json!({
            "idle_secs": resolved.idle_secs(),
            "idle_source": resolved.idle_source(),
            "total_secs": resolved.effective_total_secs(config.chat_timeout_secs),
            "total_source": resolved.total_source().unwrap_or(config.chat_timeout_source.as_str()),
            "total_from_chat_timeout": resolved.total_secs().is_none(),
        }),
    ))
}

/// `compatible_reasoning_replay`: whether reasoning replay actually applies and
/// where the decision came from (`env`, `preset:<name>`, or `default`). Never
/// shows reasoning text. An explicit "on" that the configuration cannot honour
/// (no `openai-compatible` role, or the Responses API) is reported as not applied
/// with its reason. A configuration that names nothing and cannot replay keeps
/// its prior doctor output byte for byte.
fn compatible_reasoning_replay_check(config: &Config) -> Option<DoctorCheck> {
    let resolved = &config.field_sources.compatible_reasoning_replay;
    if config.openai_compatible.is_none()
        && resolved.source == crate::config::compatible_reasoning_replay::DEFAULT_SOURCE
    {
        return None;
    }
    let effective = crate::config::compatible_reasoning_replay::effective(config);
    let (message, details) = match effective.reason {
        Some(reason) => (
            format!("not applied (source={}; reason={reason})", effective.source),
            json!({
                "enabled": false,
                "source": effective.source,
                "requested": true,
                "reason": reason,
            }),
        ),
        None => (
            format!(
                "{} (source={})",
                if effective.enabled {
                    "enabled"
                } else {
                    "disabled"
                },
                effective.source
            ),
            json!({ "enabled": effective.enabled, "source": effective.source }),
        ),
    };
    Some(DoctorCheck::new(
        "config.compatible_reasoning_replay",
        "configuration",
        "Compatible reasoning replay",
        CheckStatus::Pass,
        message,
        None,
        details,
    ))
}

fn offline_mode_check(enabled: bool) -> DoctorCheck {
    let scope = crate::tools::offline_policy::doctor_scope(enabled);
    DoctorCheck::new(
        "mode.offline",
        "mode",
        "Offline scope",
        CheckStatus::Pass,
        scope.message(),
        None,
        json!({
            "enabled": scope.enabled,
            "blocked_bash_command_families": crate::tools::offline_policy::BLOCKED_BASH_COMMAND_FAMILIES,
            "runtime_dependency_setup_blocked": scope.runtime_dependency_setup_blocked,
            "provider_requests_blocked": scope.provider_requests_blocked,
        }),
    )
}

fn context_budget_check(
    context_budget: usize,
    source_detail: &str,
    provider: Provider,
    planner_provider: Provider,
) -> DoctorCheck {
    let source = source_class(source_detail);
    let ollama_roles = [
        (provider == Provider::Ollama).then_some("executor"),
        (planner_provider == Provider::Ollama).then_some("planner"),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    let ollama_num_ctx = (!ollama_roles.is_empty()).then_some(context_budget);
    let ollama_detail = ollama_num_ctx
        .map(|num_ctx| format!("; Ollama num_ctx={num_ctx} for {}", ollama_roles.join(", ")))
        .unwrap_or_default();

    DoctorCheck::new(
        "config.context_budget",
        "configuration",
        "Context budget",
        CheckStatus::Pass,
        format!(
            "{} tokens (source={source}; detail={source_detail}{ollama_detail})",
            context_budget
        ),
        None,
        json!({
            "value": context_budget,
            "source": source.to_ascii_lowercase(),
            "source_detail": source_detail,
            "ollama_num_ctx": ollama_num_ctx,
            "ollama_roles": ollama_roles,
        }),
    )
}

fn num_predict_check(num_predict: usize, source_detail: &str) -> DoctorCheck {
    let source = source_class(source_detail);
    DoctorCheck::new(
        "config.num_predict",
        "configuration",
        "Output token limit",
        CheckStatus::Pass,
        format!("{num_predict} tokens (source={source}; detail={source_detail})"),
        None,
        json!({
            "value": num_predict,
            "source": source.to_ascii_lowercase(),
            "source_detail": source_detail,
        }),
    )
}

fn ollama_think_check(
    provider: Provider,
    planner_provider: Provider,
    configured: Option<OllamaThink>,
) -> DoctorCheck {
    let think = configured.map(OllamaThink::as_str);
    let roles = [
        (provider == Provider::Ollama).then_some("executor"),
        (planner_provider == Provider::Ollama).then_some("planner"),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    DoctorCheck::new(
        "config.ollama_think",
        "configuration",
        "Ollama think",
        CheckStatus::Pass,
        match think {
            Some(value) => format!(
                "{value} (explicit; request field present for {})",
                roles.join(", ")
            ),
            None => "omitted (request field absent)".to_string(),
        },
        None,
        json!({
            "declared": think.is_some(),
            "effective_value": think,
            "request_field_present": think.is_some(),
            "ollama_roles": roles,
        }),
    )
}

fn add_setting_check(
    checks: &mut Vec<DoctorCheck>,
    id: &str,
    label: &str,
    value: &str,
    source_detail: &str,
) {
    let source = source_class(source_detail);
    checks.push(DoctorCheck::new(
        id,
        "configuration",
        label,
        CheckStatus::Pass,
        format!("{value} (source={source}; detail={source_detail})"),
        None,
        json!({
            "value": value,
            "source": source.to_ascii_lowercase(),
            "source_detail": source_detail,
        }),
    ));
}

fn add_config_file_checks(
    checks: &mut Vec<DoctorCheck>,
    root: &Path,
    preset_name: Option<&str>,
    preset_error: Option<&str>,
    resolution_failed: bool,
) {
    let inspection = crate::config::inspect_config_files(root, preset_name);
    let inspection_errors = inspection
        .inspection_errors
        .into_iter()
        .map(|error| crate::sensitive_data::scrub_everything(&error))
        .collect::<Vec<_>>();
    const IDS: [&str; 4] = [
        "config.file.workspace_commandagent",
        "config.file.workspace_anvil",
        "config.file.home_commandagent",
        "config.file.home_anvil",
    ];
    for (index, file) in inspection.paths.into_iter().enumerate() {
        let id = IDS.get(index).copied().unwrap_or("config.file.additional");
        let path = file.path.display().to_string();
        if let Some(error) = file.parse_error {
            checks.push(DoctorCheck::new(
                id,
                "config_file",
                "Config file",
                CheckStatus::Fail,
                format!("{path}: invalid ({error})"),
                Some(format!(
                    "fix the syntax or unsupported key in {path}, then rerun --doctor"
                )),
                json!({ "path": path, "exists": true, "parseable": false, "error": error }),
            ));
        } else {
            checks.push(DoctorCheck::new(
                id,
                "config_file",
                "Config file",
                CheckStatus::Pass,
                if file.exists {
                    format!("{path}: present and parseable")
                } else {
                    format!("{path}: not found (optional)")
                },
                None,
                json!({ "path": path, "exists": file.exists, "parseable": file.exists }),
            ));
        }
    }
    if let Some(error) = preset_error {
        checks.push(DoctorCheck::new(
            "config.preset",
            "configuration",
            "Preset",
            CheckStatus::Fail,
            format!("default_preset could not be resolved: {error}"),
            Some(
                "set default_preset to a literal existing preset name or remove it, then rerun --doctor"
                    .to_string(),
            ),
            json!({ "error": error }),
        ));
    }
    if let Some(preset) = inspection.preset {
        let missing_keys = preset.missing_keys.join(", ");
        let (status, message, remediation) = if resolution_failed && !inspection_errors.is_empty() {
            (
                CheckStatus::Fail,
                format!(
                    "preset '{}' could not be inspected: {}",
                    preset.name,
                    inspection_errors.join("; ")
                ),
                Some("fix the reported config file error, then rerun --doctor".to_string()),
            )
        } else if !preset.found {
            (
                CheckStatus::Fail,
                format!("preset '{}' was not found", preset.name),
                Some(format!(
                    "define [preset.{}] in a searched config file or select an existing preset",
                    preset.name
                )),
            )
        } else if !preset.complete && resolution_failed {
            (
                CheckStatus::Fail,
                format!(
                    "preset '{}' is incomplete and resolution failed; missing keys: {missing_keys}",
                    preset.name
                ),
                Some(format!(
                    "define the missing preset keys for '{}' or supply equivalent CLI values",
                    preset.name
                )),
            )
        } else if !preset.complete {
            (
                CheckStatus::Pass,
                format!(
                    "preset '{}' resolved with fallbacks; keys not defined by the preset: {missing_keys}",
                    preset.name
                ),
                None,
            )
        } else {
            (
                CheckStatus::Pass,
                format!("preset '{}' is complete", preset.name),
                None,
            )
        };
        checks.push(DoctorCheck::new(
            "config.preset",
            "configuration",
            "Preset",
            status,
            message,
            remediation,
            json!({
                "name": preset.name,
                "found": preset.found,
                "complete": preset.complete,
                "missing_keys": preset.missing_keys,
                "inspection_errors": inspection_errors,
            }),
        ));
    }
}

fn add_provider_checks(checks: &mut Vec<DoctorCheck>, config: &Config) {
    if let Some(refused) = run_budget_check(config) {
        checks.push(refused);
        return;
    }
    let ollama_roles = [
        (
            "executor",
            config.provider,
            config.model.as_str(),
            default_model::uses_builtin_default(&config.field_sources.model, &config.model),
        ),
        (
            "planner",
            config.planner_provider,
            config.planner_model.as_str(),
            default_model::planner_uses_builtin_default(
                &config.field_sources.planner_model,
                &config.planner_model,
                config.planner_provider,
                &config.field_sources.model,
                &config.model,
                config.provider,
            ),
        ),
    ]
    .into_iter()
    .filter_map(|(role, provider, model, builtin_default)| {
        (provider == Provider::Ollama).then_some((role, model, builtin_default))
    })
    .collect::<Vec<_>>();
    if !ollama_roles.is_empty() {
        checks.extend(ollama_checks(&config.ollama_host, &ollama_roles));
    }

    let lm_studio_roles = [
        (
            "executor",
            ProviderRole::Executor,
            config.provider,
            config.model.as_str(),
        ),
        (
            "planner",
            ProviderRole::Planner,
            config.planner_provider,
            config.planner_model.as_str(),
        ),
    ]
    .into_iter()
    .filter_map(|(name, role, provider, model)| {
        (provider == Provider::LmStudio
            && !config
                .openai_compatible
                .as_ref()
                .is_some_and(|compatible| compatible.applies_to(role)))
        .then_some((name, model))
    })
    .collect::<Vec<_>>();
    if !lm_studio_roles.is_empty() {
        let resolved = resolved_credential(crate::providers::lm_studio::LM_STUDIO_API_TOKEN_ENV);
        let api_token = resolved.as_ref().map(|(value, _)| value.clone());
        let (message, source) = match resolved.as_ref().map(|(_, source)| *source) {
            Some(CredentialSource::ProcessEnvironment) => (
                "configured in the process environment".to_string(),
                "process_environment",
            ),
            Some(CredentialSource::CredentialsStore) => (
                "configured in credentials.env".to_string(),
                "credentials_store",
            ),
            None => (
                "not configured (optional unless server authentication is enabled)".to_string(),
                "process_environment",
            ),
        };
        checks.push(DoctorCheck::new(
            "provider.lm_studio.api_token",
            "provider",
            "LM Studio token",
            CheckStatus::Pass,
            message,
            None,
            json!({ "configured": api_token.is_some(), "source": source }),
        ));
        checks.extend(lm_studio_checks(
            &config.lm_studio_host,
            api_token,
            &lm_studio_roles,
        ));
    }

    if let Some(compatible) = &config.openai_compatible {
        let roles = [
            ("executor", ProviderRole::Executor, config.model.as_str()),
            (
                "planner",
                ProviderRole::Planner,
                config.planner_model.as_str(),
            ),
            (
                "classifier",
                ProviderRole::Classifier,
                config.classifier_model.as_str(),
            ),
        ]
        .into_iter()
        .filter_map(|(name, role, model)| compatible.applies_to(role).then_some((name, model)))
        .collect::<Vec<_>>();
        let resolved = compatible
            .api_key_env
            .as_deref()
            .and_then(resolved_credential);
        let api_token = resolved.as_ref().map(|(value, _)| value.clone());
        let source = match resolved.as_ref().map(|(_, source)| *source) {
            Some(CredentialSource::CredentialsStore) => "credentials_store",
            _ => "process_environment",
        };
        checks.push(DoctorCheck::new(
            "provider.openai_compatible.api_key",
            "provider",
            "OpenAI-compatible key",
            if compatible.api_key_env.is_some() && api_token.is_none() {
                CheckStatus::Fail
            } else {
                CheckStatus::Pass
            },
            compatible.api_key_env.as_deref().map_or_else(
                || "not configured (optional for unauthenticated servers)".to_string(),
                |name| match resolved.as_ref().map(|(_, source)| *source) {
                    Some(CredentialSource::ProcessEnvironment) => {
                        format!("configured in process environment variable {name}")
                    }
                    Some(CredentialSource::CredentialsStore) => {
                        format!("configured in credentials.env variable {name}")
                    }
                    None => format!("{name} is not set in the process environment"),
                },
            ),
            compatible.api_key_env.as_deref().and_then(|name| {
                api_token
                    .is_none()
                    .then(|| format!("set {name} in the process environment or remove api_key_env"))
            }),
            json!({
                "configured": api_token.is_some(),
                "environment_variable": compatible.api_key_env,
                "source": source,
            }),
        ));
        let skip_commandinfer_offline_probe = config.offline
            && compatible.commandinfer.declared
            && compatible.commandinfer.host_kind
                == Some(crate::config::commandinfer::HostKind::Remote);
        if !skip_commandinfer_offline_probe {
            checks.extend(openai_compatible_checks(
                &compatible.base_url,
                compatible.api_key_env.clone(),
                api_token,
                &roles,
            ));
        }
    }

    if config.provider == Provider::Openai || config.planner_provider == Provider::Openai {
        for (role, provider, model) in [
            ("executor", config.provider, config.model.as_str()),
            (
                "planner",
                config.planner_provider,
                config.planner_model.as_str(),
            ),
        ] {
            if provider == Provider::Openai {
                checks.push(openai_model_identity_check(role, model));
            }
        }
        let openai_resolved = resolved_credential("OPENAI_API_KEY");
        let openai_key = openai_resolved.as_ref().map(|(value, _)| value.clone());
        checks.push(match openai_resolved {
            Some((value, source)) => configured_credential_check(
                "OPENAI_API_KEY",
                "provider.openai.api_key",
                "OpenAI key",
                value,
                source,
                "environment",
            ),
            None => process_credential_check_with(
                "OPENAI_API_KEY",
                "provider.openai.api_key",
                "OpenAI key",
                |_| None,
            ),
        });
        checks.push(if config.openai_api == OpenAiApi::Responses {
            openai_responses_reachability_check(openai_key.as_deref())
        } else {
            openai_reachability_check(openai_key.as_deref())
        });
    }
    if config.provider == Provider::Gemini || config.planner_provider == Provider::Gemini {
        let mut check = match resolved_credential("GEMINI_API_KEY") {
            Some((value, source)) => configured_credential_check(
                "GEMINI_API_KEY",
                "provider.gemini.api_key",
                "Gemini key",
                value,
                source,
                "environment",
            ),
            None => credential_check_with(
                "GEMINI_API_KEY",
                "provider.gemini.api_key",
                "Gemini key",
                &crate::config::read_dotenv(&config.workspace_root),
                |_| None,
            ),
        };
        if check.status == CheckStatus::Pass && check.details["source"] == json!(".env") {
            check.message = format!(
                "{}; the workspace .env fallback is deprecated; move GEMINI_API_KEY to ~/.commandagent/credentials.env",
                check.message
            );
        }
        checks.push(check);
    }
    let anthropic_selected = config.provider == Provider::Anthropic
        || config.planner_provider == Provider::Anthropic
        || config.classifier_provider == Provider::Anthropic;
    if anthropic_selected {
        let resolved = resolved_credential("ANTHROPIC_API_KEY");
        let anthropic_key = resolved.as_ref().map(|(value, _)| value.clone());
        checks.push(match resolved {
            Some((value, source)) => configured_credential_check(
                "ANTHROPIC_API_KEY",
                "provider.anthropic.api_key",
                "Anthropic key",
                value,
                source,
                "environment",
            ),
            None => process_credential_check_with(
                "ANTHROPIC_API_KEY",
                "provider.anthropic.api_key",
                "Anthropic key",
                |_| None,
            ),
        });
        checks.push(anthropic_reachability_check_with(
            anthropic_key.as_deref(),
            config.offline,
            |key| {
                use crate::providers::anthropic::ANTHROPIC_BASE_URL;
                anthropic_reachability_probe(ANTHROPIC_BASE_URL, key)
            },
        ));
    }
    checks.extend(commandinfer_checks(config));
}

/// New CommandInfer diagnostics (Issue #1516). They report the host kind,
/// negotiated model, and budget, and never print the URL. Non-CommandInfer
/// configurations keep their existing doctor output unless the environment
/// names `COMMANDINFER_BASE_URL`.
fn commandinfer_checks(config: &Config) -> Vec<DoctorCheck> {
    use crate::config::commandinfer::{EnvProbe, Outcome};
    if let Some(compatible) = &config.openai_compatible {
        if compatible.commandinfer.declared {
            return vec![commandinfer_status_check(config, &compatible.commandinfer)];
        }
        return Vec::new();
    }
    match crate::config::commandinfer::env_probe(config.offline) {
        EnvProbe::Unset => Vec::new(),
        EnvProbe::Invalid => vec![DoctorCheck::new(
            "provider.commandinfer.configuration",
            "provider",
            "CommandInfer configuration",
            CheckStatus::Fail,
            "COMMANDINFER_BASE_URL is not a usable http(s) base URL without credentials, query, or fragment (value not shown)",
            Some(
                "set COMMANDINFER_BASE_URL to an http(s) base URL without embedded credentials or query"
                    .to_string(),
            ),
            json!({ "valid": false }),
        )],
        EnvProbe::Probed {
            host_kind,
            outcome,
            negotiated_model,
            max_model_len,
            headroom,
            safe_context_budget,
        } => {
            let host = host_kind.as_str();
            match outcome {
                Outcome::Negotiated => {
                    let model = negotiated_model.as_deref().unwrap_or("<none>");
                    let max_detail = match max_model_len {
                        Some(value) => format!(
                            "max_model_len={value}; headroom={}",
                            headroom.unwrap_or(crate::config::commandinfer::headroom_for(value))
                        ),
                        None => "max_model_len=not reported".to_string(),
                    };
                    vec![DoctorCheck::new(
                        "provider.commandinfer.detected",
                        "provider",
                        "CommandInfer server",
                        CheckStatus::Pass,
                        format!(
                            "host={host}; model={model}; {max_detail}; suggested_context_budget={safe_context_budget} (declared by {})",
                            crate::config::commandinfer::BASE_URL_ENV
                        ),
                        None,
                        json!({
                            "host_kind": host,
                            "model": negotiated_model,
                            "max_model_len": max_model_len,
                            "headroom": headroom,
                            "suggested_context_budget": safe_context_budget,
                        }),
                    )]
                }
                other => {
                    let detail = match other {
                        Outcome::OfflineSkipped => {
                            "reason=offline; non-loopback host was not probed".to_string()
                        }
                        Outcome::NotNegotiated { reason } => format!("reason={reason}"),
                        _ => "reason=not negotiated".to_string(),
                    };
                    vec![DoctorCheck::new(
                        "provider.commandinfer.detected",
                        "provider",
                        "CommandInfer server",
                        CheckStatus::Warn,
                        format!("not negotiated (host={host}; {detail}); suggested_context_budget={safe_context_budget}"),
                        Some("start the CommandInfer server and rerun commandagent --doctor".to_string()),
                        json!({
                            "host_kind": host,
                            "negotiated": false,
                            "suggested_context_budget": safe_context_budget,
                        }),
                    )]
                }
            }
        }
    }
}

fn commandinfer_status_check(
    config: &Config,
    status: &crate::config::commandinfer::Status,
) -> DoctorCheck {
    use crate::config::commandinfer::Outcome;
    let host = status
        .host_kind
        .map(|kind| kind.as_str())
        .unwrap_or("loopback");
    let model = status
        .negotiated_model
        .as_deref()
        .unwrap_or(config.model.as_str());
    let budget = config.context_budget;
    let source = &config.field_sources.context_budget;
    let mut output_margin = None;
    let (check_status, message, remediation) = match &status.outcome {
        Outcome::Negotiated => {
            let mut check_status = CheckStatus::Pass;
            let mut margin_warning = String::new();
            let max_detail = match status.max_model_len {
                Some(max_len) => {
                    let headroom = status
                        .headroom
                        .unwrap_or(crate::config::commandinfer::headroom_for(max_len));
                    if !status.budget_clamped && budget > max_len.saturating_sub(headroom) {
                        let margin = max_len.saturating_sub(budget);
                        output_margin = Some(margin);
                        check_status = CheckStatus::Warn;
                        margin_warning = format!(
                            "; warning: output margin {margin} is below recommended headroom {headroom}"
                        );
                    }
                    let source_model = if status.multiple_role_models {
                        status
                            .max_model_len_model
                            .as_deref()
                            .map(|model| format!(" (model={model})"))
                            .unwrap_or_default()
                    } else {
                        String::new()
                    };
                    format!(
                        "max_model_len={max_len}{source_model}; headroom={headroom}; clamped={}",
                        status.budget_clamped
                    )
                }
                None => "max_model_len=not reported; budget unchanged".to_string(),
            };
            (
                check_status,
                format!(
                    "host={host}; model={model}; {max_detail}; run-wide context_budget={budget} (source={source}){margin_warning}"
                ),
                None,
            )
        }
        Outcome::OfflineSkipped => (
            CheckStatus::Warn,
            format!(
                "not negotiated (host={host}; reason=offline; non-loopback host was not probed); model={model}; context_budget={budget}"
            ),
            Some("rerun online or point the server at a loopback host".to_string()),
        ),
        Outcome::NotNegotiated { reason } => (
            CheckStatus::Warn,
            format!(
                "not negotiated (host={host}; reason={reason}); keeping model={model}; context_budget={budget}"
            ),
            Some("start the CommandInfer server and rerun commandagent --doctor".to_string()),
        ),
        Outcome::ProbeSkippedConfigured => (
            CheckStatus::Pass,
            format!(
                "probe skipped (host={host}; the API key is set, and the models and context budget are configured); model={model}; context_budget={budget} (source={source})"
            ),
            None,
        ),
        Outcome::NotDeclared => (
            CheckStatus::Pass,
            format!("not declared; host={host}; model={model}; context_budget={budget}"),
            None,
        ),
    };
    DoctorCheck::new(
        "provider.commandinfer.negotiation",
        "provider",
        "CommandInfer negotiation",
        check_status,
        message,
        remediation,
        json!({
            "declared": status.declared,
            "host_kind": status.host_kind.map(|kind| kind.as_str()),
            "negotiated": matches!(&status.outcome, Outcome::Negotiated),
            "probe_skipped": matches!(&status.outcome, Outcome::ProbeSkippedConfigured),
            "model": model,
            "max_model_len": status.max_model_len,
            "max_model_len_model": status.max_model_len_model,
            "multiple_role_models": status.multiple_role_models,
            "headroom": status.headroom,
            "context_budget": budget,
            "context_budget_scope": "run-wide",
            "context_budget_source": source,
            "output_margin": output_margin,
            "clamped": status.budget_clamped,
            "chat_timeout_secs": config.chat_timeout_secs,
            "chat_timeout_source": config.chat_timeout_source,
            "timeout_default_applied": status.timeout_default_applied,
        }),
    )
}

/// Why no provider check is sent, when none is. A provider check is a send no run budget counts,
/// so with one selected none is sent. Nor is one sent when the key's variable is a control of the
/// run budget, selected or not: on macOS the start takes that variable out of the environment,
/// so a selection under that name would not be seen. The doctor returns before the run's own
/// check of the names, so it makes the same ones here: the name the configuration kept, and the
/// name the start took.
fn run_budget_check(config: &Config) -> Option<DoctorCheck> {
    use crate::structured_budget::entry::{
        Unmetered, refuse, refuse_a_control_named_as_key, refuse_a_control_the_start_takes,
    };
    let (refusal, message, remediation) = match (
        refuse(Unmetered::ProviderCheck),
        refuse_a_control_named_as_key(config).and_then(|()| refuse_a_control_the_start_takes()),
    ) {
        (Ok(()), Ok(())) => return None,
        (Err(refusal), _) => (
            refusal,
            "a run budget is selected, so no provider check is sent: nothing would count it",
            "check the providers in a process with no run budget selected",
        ),
        (Ok(()), Err(refusal)) => (
            refusal,
            "the key's variable is a control of the run budget, so no provider check is sent",
            "name the key with a variable of its own",
        ),
    };
    Some(DoctorCheck::new(
        "provider.run_budget",
        "provider",
        "Run budget",
        CheckStatus::Fail,
        message,
        Some(remediation.to_string()),
        json!({ "refusal": refusal.to_string() }),
    ))
}

/// A credential as the run itself resolves it, so the report matches what the run will use.
pub(crate) fn process_credential(name: &str) -> Option<String> {
    crate::startup_credentials::var(name).ok()
}

/// Where a resolved credential came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CredentialSource {
    ProcessEnvironment,
    CredentialsStore,
}

impl CredentialSource {
    fn value_label(self) -> &'static str {
        match self {
            Self::ProcessEnvironment => "environment",
            Self::CredentialsStore => "credentials.env",
        }
    }

    fn is_store(self) -> bool {
        matches!(self, Self::CredentialsStore)
    }
}

/// Resolve a credential the run's order uses: process environment, then the
/// loaded credentials store.
pub(crate) fn resolved_credential(name: &str) -> Option<(String, CredentialSource)> {
    if let Some(value) = process_credential(name).filter(|value| !value.trim().is_empty()) {
        return Some((value, CredentialSource::ProcessEnvironment));
    }
    credentials_store::snapshot_store()
        .and_then(|store| credentials_store::resolve(store, name))
        .map(|value| (value.to_string(), CredentialSource::CredentialsStore))
}

fn configured_credential_check(
    key: &str,
    id: &str,
    label: &str,
    value: String,
    source: CredentialSource,
    process_source_detail: &'static str,
) -> DoctorCheck {
    let redacted = crate::config::redact(&value);
    let detail = if source.is_store() {
        "credentials_store"
    } else {
        process_source_detail
    };
    DoctorCheck::new(
        id,
        "provider",
        label,
        CheckStatus::Pass,
        format!(
            "{key} is set (source={}; value={redacted})",
            source.value_label()
        ),
        None,
        json!({ "key": key, "present": true, "source": detail, "value": redacted }),
    )
}

fn credentials_store_check(resolved: Option<&Config>) -> Option<DoctorCheck> {
    let built_in = crate::startup_credentials::BUILT_IN_CREDENTIAL_NAMES
        .iter()
        .filter_map(|name| {
            process_credential(name)
                .filter(|value| !value.trim().is_empty())
                .map(|value| (name.to_string(), value))
        })
        .collect::<Vec<_>>();
    let compatible = resolved
        .and_then(|config| config.openai_compatible.as_ref())
        .and_then(|compatible| compatible.api_key_env.as_deref())
        .and_then(|name| {
            process_credential(name)
                .filter(|value| !value.trim().is_empty())
                .map(|value| (name.to_string(), value))
        });
    let held = crate::startup_credentials::held_values();
    credentials_store_check_with(
        credentials_store::snapshot(),
        &built_in,
        compatible
            .as_ref()
            .map(|(name, value)| (name.as_str(), value.as_str())),
        &held,
    )
}

fn credentials_store_check_with(
    state: &StoreState,
    built_in: &[(String, String)],
    compatible: Option<(&str, &str)>,
    held: &[&str],
) -> Option<DoctorCheck> {
    match state {
        StoreState::Absent => None,
        StoreState::Ignored(reason) => {
            let (advice, remediation) = if reason.contains("symlink") {
                (
                    "replace the symlink with a real directory (0700) to use it",
                    "remove the symlink at ~/.commandagent or replace it with a real directory (0700) to use the store",
                )
            } else {
                (
                    "replace it with a real directory (0700) to use it",
                    "replace ~/.commandagent with a real directory (0700) to use the store",
                )
            };
            Some(DoctorCheck::new(
                "credentials.store",
                "credentials",
                "Credentials store",
                CheckStatus::Warn,
                format!("{reason}; credentials.env is not read; {advice}"),
                Some(remediation.to_string()),
                json!({ "state": "ignored" }),
            ))
        }
        StoreState::Refused(refusal) => Some(DoctorCheck::new(
            "credentials.store",
            "credentials",
            "Credentials store",
            CheckStatus::Fail,
            refusal.to_string(),
            Some(
                "fix the permissions (~/.commandagent 0700, credentials.env 0600), ownership, or symlinks, then rerun --doctor"
                    .to_string(),
            ),
            json!({ "state": "refused" }),
        )),
        StoreState::Loaded(store) => {
            let mut catalog = crate::sensitive_data::SecretCatalog::new();
            for (name, value) in built_in {
                let _ = catalog.register_credential(name, value);
            }
            if let Some((name, value)) = compatible {
                let _ = catalog.register_credential(name, value);
            }
            for value in held {
                if value.trim().chars().count() >= crate::sensitive_data::MIN_GENERIC_SECRET_LEN {
                    let _ = catalog.register_credential("received", value);
                }
            }
            match credentials_store::register_store(&mut catalog, store) {
                Ok(()) => Some(DoctorCheck::new(
                    "credentials.store",
                    "credentials",
                    "Credentials store",
                    CheckStatus::Pass,
                    format!("credentials.env is loaded with {} key(s)", store.len()),
                    None,
                    json!({ "state": "loaded", "keys": store.len(), "fits": true }),
                )),
                Err(_) => Some(DoctorCheck::new(
                    "credentials.store",
                    "credentials",
                    "Credentials store",
                    CheckStatus::Fail,
                    "credentials.env does not fit the secret catalog",
                    Some(
                        "remove unused entries from ~/.commandagent/credentials.env and rerun --doctor"
                            .to_string(),
                    ),
                    json!({ "state": "loaded", "keys": store.len(), "fits": false }),
                )),
            }
        }
    }
}

fn openai_model_identity_check(role: &str, model: &str) -> DoctorCheck {
    let Some(identity) = crate::openai_model::identity(model) else {
        return DoctorCheck::new(
            format!("provider.openai.{role}_model_identity"),
            "provider",
            format!("OpenAI {role} model identity"),
            CheckStatus::Pass,
            format!("{model} is outside the registered GPT-5.6 family policy"),
            None,
            json!({
                "role": role,
                "requested_model": model,
                "registered_family": false,
                "snapshot_pinned": null,
            }),
        );
    };
    DoctorCheck::new(
        format!("provider.openai.{role}_model_identity"),
        "provider",
        format!("OpenAI {role} model identity"),
        CheckStatus::Pass,
        if identity.snapshot_pinned {
            format!("{model} is a date-qualified {} snapshot", identity.family_id)
        } else {
            format!("{model} is an exact model ID; no snapshot pin is declared")
        },
        (!identity.snapshot_pinned).then(|| {
            format!(
                "prefer a provider-published {} date snapshot when one is available for repeatable measurement",
                identity.family_id
            )
        }),
        json!({
            "role": role,
            "requested_model": model,
            "registered_family": true,
            "family_id": identity.family_id,
            "strict_id": true,
            "snapshot_pinned": identity.snapshot_pinned,
        }),
    )
}

fn openai_reachability_check(api_key: Option<&str>) -> DoctorCheck {
    openai_reachability_check_with(api_key, |key| {
        let client = reqwest::blocking::Client::builder()
            .connect_timeout(OLLAMA_TIMEOUT)
            .timeout(OLLAMA_TIMEOUT)
            .build()
            .map_err(|error| error.to_string())?;
        client
            .get(format!("{OPENAI_ENDPOINT}/v1/models"))
            .bearer_auth(key)
            .send()
            .map(|response| response.status().as_u16())
            .map_err(|error| error.to_string())
    })
}

fn openai_responses_reachability_check(api_key: Option<&str>) -> DoctorCheck {
    openai_responses_reachability_check_with(api_key, |key| {
        let client = reqwest::blocking::Client::builder()
            .connect_timeout(OLLAMA_TIMEOUT)
            .timeout(OLLAMA_TIMEOUT)
            .build()
            .map_err(|error| error.to_string())?;
        client
            .post(format!("{OPENAI_ENDPOINT}/v1/responses"))
            .bearer_auth(key)
            // Deliberately incomplete and therefore non-billable: HTTP 400
            // proves the authenticated Responses route exists without a turn.
            .json(&json!({}))
            .send()
            .map(|response| response.status().as_u16())
            .map_err(|error| error.to_string())
    })
}

fn openai_responses_reachability_check_with(
    api_key: Option<&str>,
    probe: impl FnOnce(&str) -> Result<u16, String>,
) -> DoctorCheck {
    let endpoint = format!("{OPENAI_ENDPOINT}/v1/responses");
    let Some(api_key) = api_key else {
        return DoctorCheck::new(
            "provider.openai.responses_reachable",
            "provider",
            "OpenAI Responses",
            CheckStatus::Warn,
            "reachability was not attempted because OPENAI_API_KEY is missing",
            Some("set OPENAI_API_KEY in the process environment and rerun --doctor".to_string()),
            json!({ "endpoint": endpoint, "reachable": null, "status": null }),
        );
    };
    match probe(api_key) {
        Ok(status) if (200..300).contains(&status) || status == 400 => DoctorCheck::new(
            "provider.openai.responses_reachable",
            "provider",
            "OpenAI Responses",
            CheckStatus::Pass,
            format!("{endpoint} reachable"),
            None,
            json!({ "endpoint": endpoint, "reachable": true, "status": status }),
        ),
        Ok(status) => DoctorCheck::new(
            "provider.openai.responses_reachable",
            "provider",
            "OpenAI Responses",
            CheckStatus::Warn,
            format!("{endpoint} reachable but returned HTTP {status}"),
            Some(
                "verify OpenAI Responses access, account permissions, and the process environment key"
                    .to_string(),
            ),
            json!({ "endpoint": endpoint, "reachable": true, "status": status }),
        ),
        Err(error) => {
            let error = single_line(error.replace(api_key, "<redacted>"));
            DoctorCheck::new(
                "provider.openai.responses_reachable",
                "provider",
                "OpenAI Responses",
                CheckStatus::Warn,
                format!("{endpoint} unreachable ({error})"),
                Some("verify network access to api.openai.com and rerun --doctor".to_string()),
                json!({
                    "endpoint": endpoint,
                    "reachable": false,
                    "status": null,
                    "error": error,
                }),
            )
        }
    }
}

fn openai_reachability_check_with(
    api_key: Option<&str>,
    probe: impl FnOnce(&str) -> Result<u16, String>,
) -> DoctorCheck {
    let Some(api_key) = api_key else {
        return DoctorCheck::new(
            "provider.openai.reachable",
            "provider",
            "OpenAI",
            CheckStatus::Warn,
            "reachability was not attempted because OPENAI_API_KEY is missing",
            Some("set OPENAI_API_KEY in the process environment and rerun --doctor".to_string()),
            json!({ "endpoint": OPENAI_ENDPOINT, "reachable": null, "status": null }),
        );
    };
    match probe(api_key) {
        Ok(status) if (200..300).contains(&status) => DoctorCheck::new(
            "provider.openai.reachable",
            "provider",
            "OpenAI",
            CheckStatus::Pass,
            format!("{OPENAI_ENDPOINT}/v1/models reachable"),
            None,
            json!({ "endpoint": OPENAI_ENDPOINT, "reachable": true, "status": status }),
        ),
        Ok(status) => DoctorCheck::new(
            "provider.openai.reachable",
            "provider",
            "OpenAI",
            CheckStatus::Warn,
            format!("{OPENAI_ENDPOINT}/v1/models reachable but returned HTTP {status}"),
            Some(
                "verify OpenAI access, account permissions, and the process environment key"
                    .to_string(),
            ),
            json!({ "endpoint": OPENAI_ENDPOINT, "reachable": true, "status": status }),
        ),
        Err(error) => {
            let error = single_line(error.replace(api_key, "<redacted>"));
            DoctorCheck::new(
                "provider.openai.reachable",
                "provider",
                "OpenAI",
                CheckStatus::Warn,
                format!("{OPENAI_ENDPOINT}/v1/models unreachable ({error})"),
                Some("verify network access to api.openai.com and rerun --doctor".to_string()),
                json!({
                    "endpoint": OPENAI_ENDPOINT,
                    "reachable": false,
                    "status": null,
                    "error": error,
                }),
            )
        }
    }
}

/// The doctor's Anthropic reachability send. It follows no redirect, so a
/// 307/308 is a terminal status and the key's header is never replayed to
/// another host.
fn anthropic_reachability_probe(base_url: &str, api_key: &str) -> Result<u16, String> {
    use crate::providers::anthropic::ANTHROPIC_VERSION;
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(OLLAMA_TIMEOUT)
        .timeout(OLLAMA_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| error.to_string())?;
    client
        .get(format!("{base_url}/v1/models"))
        .header("x-api-key", api_key)
        .header("anthropic-version", ANTHROPIC_VERSION)
        .send()
        .map(|response| response.status().as_u16())
        .map_err(|error| error.to_string())
}

/// Anthropic reachability. A `GET /v1/models` is not a POST, so the doctor's
/// single registered POST is unchanged. `--offline` never sends the probe.
fn anthropic_reachability_check_with(
    api_key: Option<&str>,
    offline: bool,
    probe: impl FnOnce(&str) -> Result<u16, String>,
) -> DoctorCheck {
    use crate::providers::anthropic::ANTHROPIC_BASE_URL;
    let endpoint = format!("{ANTHROPIC_BASE_URL}/v1/models");
    if offline {
        return DoctorCheck::new(
            "provider.anthropic.reachable",
            "provider",
            "Anthropic",
            CheckStatus::Warn,
            "reachability was not attempted because the session is offline",
            Some("rerun --doctor without --offline to check Anthropic reachability".to_string()),
            json!({ "endpoint": endpoint, "reachable": null, "status": null, "offline": true }),
        );
    }
    let Some(api_key) = api_key else {
        return DoctorCheck::new(
            "provider.anthropic.reachable",
            "provider",
            "Anthropic",
            CheckStatus::Warn,
            "reachability was not attempted because ANTHROPIC_API_KEY is missing",
            Some(
                "set ANTHROPIC_API_KEY in the process environment or credentials.env and rerun --doctor"
                    .to_string(),
            ),
            json!({ "endpoint": endpoint, "reachable": null, "status": null }),
        );
    };
    match probe(api_key) {
        Ok(status) if (200..300).contains(&status) => DoctorCheck::new(
            "provider.anthropic.reachable",
            "provider",
            "Anthropic",
            CheckStatus::Pass,
            format!("{endpoint} reachable"),
            None,
            json!({ "endpoint": endpoint, "reachable": true, "status": status }),
        ),
        Ok(status) => DoctorCheck::new(
            "provider.anthropic.reachable",
            "provider",
            "Anthropic",
            CheckStatus::Warn,
            format!("{endpoint} reachable but returned HTTP {status}"),
            Some(
                "verify Anthropic access, account permissions, and the process environment key"
                    .to_string(),
            ),
            json!({ "endpoint": endpoint, "reachable": true, "status": status }),
        ),
        Err(error) => {
            let error = single_line(error.replace(api_key, "<redacted>"));
            DoctorCheck::new(
                "provider.anthropic.reachable",
                "provider",
                "Anthropic",
                CheckStatus::Warn,
                format!("{endpoint} unreachable ({error})"),
                Some("verify network access to api.anthropic.com and rerun --doctor".to_string()),
                json!({
                    "endpoint": endpoint,
                    "reachable": false,
                    "status": null,
                    "error": error,
                }),
            )
        }
    }
}

fn ollama_checks(host: &str, roles: &[(&str, &str, bool)]) -> Vec<DoctorCheck> {
    let client = crate::providers::ollama::OllamaClient::new(
        host.to_string(),
        OLLAMA_TIMEOUT.as_secs(),
        1,
        0,
    );
    let models = client.and_then(|client| client.list_models());
    match models {
        Ok(models) => {
            let mut checks = vec![DoctorCheck::new(
                "provider.ollama.reachable",
                "provider",
                "Ollama",
                CheckStatus::Pass,
                format!("{host}/api/tags reachable; {} model tag(s)", models.len()),
                None,
                json!({ "host": host, "reachable": true, "tag_count": models.len() }),
            )];
            for (role, model, builtin_default) in roles {
                let present = models.iter().any(|candidate| candidate == model);
                checks.push(DoctorCheck::new(
                    format!("provider.ollama.{role}_model"),
                    "provider",
                    format!("Ollama {role} model"),
                    if present {
                        CheckStatus::Pass
                    } else {
                        CheckStatus::Fail
                    },
                    if present {
                        format!("{model} is present in /api/tags")
                    } else {
                        format!("{model} is absent from /api/tags")
                    },
                    (!present).then(|| {
                        if *builtin_default {
                            default_model::missing_default_model_guidance(model)
                        } else {
                            format!(
                                "pull '{model}' on the configured Ollama host or choose an installed model"
                            )
                        }
                    }),
                    json!({
                        "role": role,
                        "model": model,
                        "present": present,
                    }),
                ));
            }
            checks
        }
        Err(error) => vec![DoctorCheck::new(
            "provider.ollama.reachable",
            "provider",
            "Ollama",
            CheckStatus::Fail,
            format!("{host}/api/tags unreachable ({error:#})"),
            Some(
                "start Ollama and verify --ollama-host, networking, and firewall settings"
                    .to_string(),
            ),
            json!({ "host": host, "reachable": false, "error": format!("{error:#}") }),
        )],
    }
}

fn lm_studio_checks(
    host: &str,
    api_token: Option<String>,
    roles: &[(&str, &str)],
) -> Vec<DoctorCheck> {
    let client = crate::providers::lm_studio::LmStudioClient::new(
        host.to_string(),
        api_token,
        OLLAMA_TIMEOUT.as_secs(),
        1,
        0,
        OpenAiApi::ChatCompletions,
        None,
    );
    let models = client.and_then(|client| client.list_models());
    match models {
        Ok(models) => {
            let mut checks = vec![DoctorCheck::new(
                "provider.lm_studio.reachable",
                "provider",
                "LM Studio",
                CheckStatus::Pass,
                format!(
                    "{host}/v1/models reachable; {} visible model(s)",
                    models.len()
                ),
                None,
                json!({ "host": host, "reachable": true, "model_count": models.len() }),
            )];
            for (role, model) in roles {
                let present = models.iter().any(|candidate| candidate == model);
                checks.push(DoctorCheck::new(
                    format!("provider.lm_studio.{role}_model"),
                    "provider",
                    format!("LM Studio {role} model"),
                    if present {
                        CheckStatus::Pass
                    } else {
                        CheckStatus::Fail
                    },
                    if present {
                        format!("{model} is visible in /v1/models")
                    } else {
                        format!("{model} is absent from /v1/models")
                    },
                    (!present).then(|| {
                        format!(
                            "load '{model}' in LM Studio, enable Just-In-Time loading, or choose a visible model"
                        )
                    }),
                    json!({ "role": role, "model": model, "present": present }),
                ));
            }
            checks
        }
        Err(error) => {
            let message = single_line(format!("{error:#}"));
            let authentication_failed = message.contains("401") || message.contains("403");
            vec![DoctorCheck::new(
                "provider.lm_studio.reachable",
                "provider",
                "LM Studio",
                CheckStatus::Fail,
                format!("{host}/v1/models unreachable ({message})"),
                Some(if authentication_failed {
                    format!(
                        "set {} in the process environment to a valid LM Studio API token",
                        crate::providers::lm_studio::LM_STUDIO_API_TOKEN_ENV
                    )
                } else {
                    "start the LM Studio server and verify --lm-studio-host, networking, and firewall settings"
                        .to_string()
                }),
                json!({
                    "host": host,
                    "reachable": false,
                    "authentication_failed": authentication_failed,
                    "error": message,
                }),
            )]
        }
    }
}

fn openai_compatible_checks(
    base_url: &str,
    api_key_env: Option<String>,
    api_token: Option<String>,
    roles: &[(&str, &str)],
) -> Vec<DoctorCheck> {
    let client = crate::providers::lm_studio::LmStudioClient::new_openai_compatible(
        base_url.to_string(),
        api_key_env.clone(),
        api_token,
        OLLAMA_TIMEOUT.as_secs(),
        1,
        0,
        OpenAiApi::ChatCompletions,
        None,
    );
    match client.and_then(|client| client.list_models()) {
        Ok(models) => {
            let mut checks = vec![DoctorCheck::new(
                "provider.openai_compatible.reachable",
                "provider",
                "OpenAI-compatible",
                CheckStatus::Pass,
                format!(
                    "{base_url}/v1/models reachable; {} visible model(s)",
                    models.len()
                ),
                None,
                json!({ "base_url": base_url, "reachable": true, "model_count": models.len() }),
            )];
            for (role, model) in roles {
                let present = models.iter().any(|candidate| candidate == model);
                checks.push(DoctorCheck::new(
                    format!("provider.openai_compatible.{role}_model"),
                    "provider",
                    format!("OpenAI-compatible {role} model"),
                    if present {
                        CheckStatus::Pass
                    } else {
                        CheckStatus::Fail
                    },
                    if present {
                        format!("{model} is visible in /v1/models")
                    } else {
                        format!("{model} is absent from /v1/models")
                    },
                    (!present).then(|| {
                        format!(
                            "serve '{model}' at the configured base URL or choose a visible model"
                        )
                    }),
                    json!({ "role": role, "model": model, "present": present }),
                ));
            }
            checks
        }
        Err(error) => {
            let message = single_line(format!("{error:#}"));
            let authentication_failed = message.contains("401") || message.contains("403");
            vec![DoctorCheck::new(
                "provider.openai_compatible.reachable",
                "provider",
                "OpenAI-compatible",
                CheckStatus::Fail,
                format!("{base_url}/v1/models unreachable ({message})"),
                Some(if authentication_failed {
                    api_key_env.map_or_else(
                        || "configure server authentication or verify that the endpoint permits unauthenticated access".to_string(),
                        |name| format!("set {name} in the process environment to a valid API key"),
                    )
                } else {
                    "start the server and verify --base-url, networking, and firewall settings"
                        .to_string()
                }),
                json!({
                    "base_url": base_url,
                    "reachable": false,
                    "authentication_failed": authentication_failed,
                    "error": message,
                }),
            )]
        }
    }
}

fn credential_check_with(
    key: &str,
    id: &str,
    label: &str,
    dotenv: &HashMap<String, String>,
    get_env: impl Fn(&str) -> Option<String>,
) -> DoctorCheck {
    let credential = get_env(key)
        .filter(|value| !value.trim().is_empty())
        .map(|value| (value, "environment"))
        .or_else(|| {
            dotenv
                .get(key)
                .filter(|value| !value.trim().is_empty())
                .cloned()
                .map(|value| (value, ".env"))
        });
    match credential {
        Some((value, source)) => {
            let redacted = crate::config::redact(&value);
            DoctorCheck::new(
                id,
                "provider",
                label,
                CheckStatus::Pass,
                format!("{key} is set (source={source}; value={redacted})"),
                None,
                json!({ "key": key, "present": true, "source": source, "value": redacted }),
            )
        }
        None => DoctorCheck::new(
            id,
            "provider",
            label,
            CheckStatus::Fail,
            format!("{key} is not set in the environment or workspace .env"),
            Some(format!(
                "set {key} in the process environment or workspace .env without printing it"
            )),
            json!({ "key": key, "present": false, "source": null, "value": null }),
        ),
    }
}

fn process_credential_check_with(
    key: &str,
    id: &str,
    label: &str,
    get_env: impl Fn(&str) -> Option<String>,
) -> DoctorCheck {
    match get_env(key).filter(|value| !value.trim().is_empty()) {
        Some(value) => {
            let redacted = crate::config::redact(&value);
            DoctorCheck::new(
                id,
                "provider",
                label,
                CheckStatus::Pass,
                format!("{key} is set (source=environment; value={redacted})"),
                None,
                json!({ "key": key, "present": true, "source": "environment", "value": redacted }),
            )
        }
        None => DoctorCheck::new(
            id,
            "provider",
            label,
            CheckStatus::Fail,
            format!("{key} is not set in the process environment"),
            Some(format!(
                "set {key} in the process environment without printing it"
            )),
            json!({ "key": key, "present": false, "source": null, "value": null }),
        ),
    }
}

fn add_interaction_probe_check(checks: &mut Vec<DoctorCheck>, root: &Path) {
    match crate::minimal_loop::interaction_probe::playwright_availability(root) {
        ProbeAvailability::Available(resolution) => checks.push(DoctorCheck::new(
            "interaction.playwright",
            "interaction_probe",
            "Playwright probe",
            CheckStatus::Pass,
            format!(
                "playwright {} available ({})",
                resolution.version, resolution.location
            ),
            None,
            json!({
                "available": true,
                "version": resolution.version,
                "location": resolution.location,
                "module_path": resolution.module_path,
            }),
        )),
        ProbeAvailability::Unavailable(reason) => checks.push(DoctorCheck::new(
            "interaction.playwright",
            "interaction_probe",
            "Playwright probe",
            CheckStatus::Warn,
            format!("unavailable ({reason})"),
            Some(INTERACTION_PROBE_SETUP_REMEDIATION.to_string()),
            json!({ "available": false, "reason": reason }),
        )),
    }
}

fn writable_directory_check(
    id: &str,
    category: &str,
    label: &str,
    path: &Path,
    remediation: &str,
) -> DoctorCheck {
    match probe_directory_write(path) {
        Ok(()) => DoctorCheck::new(
            id,
            category,
            label,
            CheckStatus::Pass,
            format!(
                "{} is writable (temporary file created and removed)",
                path.display()
            ),
            None,
            json!({ "path": path, "writable": true, "probe_file_removed": true }),
        ),
        Err(error) => DoctorCheck::new(
            id,
            category,
            label,
            CheckStatus::Fail,
            format!("{} is not writable ({error:#})", path.display()),
            Some(remediation.to_string()),
            json!({ "path": path, "writable": false, "error": format!("{error:#}") }),
        ),
    }
}

fn probe_directory_write(path: &Path) -> anyhow::Result<()> {
    if !path.is_dir() {
        anyhow::bail!("directory does not exist");
    }
    let probe_path = path.join(format!(".commandagent-doctor-{}.tmp", uuid::Uuid::now_v7()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe_path)
        .with_context(|| format!("failed to create {}", probe_path.display()))?;
    if let Err(error) = file.write_all(b"commandagent doctor write probe\n") {
        drop(file);
        let _ = fs::remove_file(&probe_path);
        return Err(error).context("failed to write temporary probe file");
    }
    drop(file);
    fs::remove_file(&probe_path)
        .with_context(|| format!("failed to remove {}", probe_path.display()))?;
    Ok(())
}

fn add_terminal_checks(checks: &mut Vec<DoctorCheck>, config: Option<&Config>) {
    let stdin_tty = crate::tui::terminal::stdin_is_tty();
    let stdout_tty = crate::tui::terminal::stdout_is_tty();
    let stderr_tty = crate::tui::terminal::stderr_is_tty();
    let tty_ready = stdin_tty && stdout_tty;
    checks.push(DoctorCheck::new(
        "terminal.tty",
        "terminal",
        "TTY",
        if tty_ready {
            CheckStatus::Pass
        } else {
            CheckStatus::Warn
        },
        format!("stdin={stdin_tty}, stdout={stdout_tty}, stderr={stderr_tty}"),
        (!tty_ready)
            .then(|| "run from an interactive terminal when validating TUI behavior".to_string()),
        json!({ "stdin": stdin_tty, "stdout": stdout_tty, "stderr": stderr_tty }),
    ));

    let no_color = crate::tui::terminal::no_color();
    checks.push(DoctorCheck::new(
        "terminal.color",
        "terminal",
        "Color",
        CheckStatus::Pass,
        if no_color {
            "disabled because NO_COLOR is set"
        } else {
            "enabled (NO_COLOR is not set)"
        },
        None,
        json!({ "enabled": !no_color, "no_color": no_color }),
    ));

    let width = stdout_tty
        .then(|| crossterm::terminal::size().ok().map(|(width, _)| width))
        .flatten();
    checks.push(DoctorCheck::new(
        "terminal.width",
        "terminal",
        "Terminal width",
        if width.is_some() {
            CheckStatus::Pass
        } else {
            CheckStatus::Warn
        },
        width
            .map(|width| format!("{width} columns"))
            .unwrap_or_else(|| "unavailable".to_string()),
        width
            .is_none()
            .then(|| "run from a TTY whose terminal size can be queried".to_string()),
        json!({ "columns": width }),
    ));

    if let Some(config) = config {
        let footer = crate::tui::footer::FooterEnv::detect(config);
        let disabled_by_env = crate::tui::terminal::env_non_empty("COMMANDAGENT_NO_FOOTER");
        let reason = if footer.enabled {
            "enabled".to_string()
        } else if config.no_footer {
            "disabled by resolved footer configuration".to_string()
        } else if disabled_by_env {
            "disabled by COMMANDAGENT_NO_FOOTER (or legacy fallback)".to_string()
        } else if !stdout_tty {
            "disabled because stdout is not a TTY".to_string()
        } else {
            "disabled by terminal conditions".to_string()
        };
        checks.push(DoctorCheck::new(
            "terminal.footer",
            "terminal",
            "Footer",
            if footer.enabled {
                CheckStatus::Pass
            } else {
                CheckStatus::Warn
            },
            reason,
            (!footer.enabled).then(|| {
                "use a stdout TTY and remove footer-disable flags or environment settings if the fixed footer is desired"
                    .to_string()
            }),
            json!({ "enabled": footer.enabled, "color_enabled": footer.use_color }),
        ));
    } else {
        checks.push(DoctorCheck::new(
            "terminal.footer",
            "terminal",
            "Footer",
            CheckStatus::Warn,
            "cannot resolve footer readiness until configuration is valid",
            Some("fix configuration resolution, then rerun --doctor".to_string()),
            json!({ "enabled": null, "color_enabled": null }),
        ));
    }
}

fn dotenv_check(root: &Path) -> DoctorCheck {
    let path = root.join(".env");
    match fs::read_to_string(&path) {
        Ok(_) => {
            let mut keys = crate::config::read_dotenv(root)
                .into_keys()
                .filter(|key| !key.trim().is_empty())
                .collect::<Vec<_>>();
            keys.sort();
            DoctorCheck::new(
                "workspace.dotenv",
                "workspace",
                "Workspace .env",
                CheckStatus::Pass,
                if keys.is_empty() {
                    format!("{} is present; no keys are defined", path.display())
                } else {
                    format!("{} is present; keys: {}", path.display(), keys.join(", "))
                },
                None,
                json!({ "path": path, "exists": true, "keys": keys }),
            )
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => DoctorCheck::new(
            "workspace.dotenv",
            "workspace",
            "Workspace .env",
            CheckStatus::Pass,
            format!("{} is not present", path.display()),
            None,
            json!({ "path": path, "exists": false, "keys": [] }),
        ),
        Err(error) => DoctorCheck::new(
            "workspace.dotenv",
            "workspace",
            "Workspace .env",
            CheckStatus::Fail,
            format!("{} cannot be read ({error})", path.display()),
            Some(
                "grant the current user read access to .env or remove the unreadable file"
                    .to_string(),
            ),
            json!({ "path": path, "exists": true, "error": error.to_string() }),
        ),
    }
}

fn selected_preset(config: &Config) -> Option<String> {
    [
        &config.field_sources.model,
        &config.field_sources.provider,
        &config.field_sources.planner_model,
        &config.field_sources.planner_provider,
        &config.field_sources.profile,
    ]
    .into_iter()
    .find_map(|source| source.strip_prefix("preset:").map(ToString::to_string))
}

fn source_class(source: &str) -> &'static str {
    if source == "flag" {
        "CLI"
    } else if source.starts_with("preset:") {
        "preset"
    } else if source.starts_with("config:") {
        "config"
    } else {
        "default"
    }
}

fn status_label(status: CheckStatus) -> &'static str {
    match status {
        CheckStatus::Pass => "passed",
        CheckStatus::Warn => "warnings",
        CheckStatus::Fail => "failed",
    }
}

fn single_line(value: String) -> String {
    value.replace(['\n', '\r'], " ")
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::*;

    #[test]
    fn scrub_checks_scrubs_detail_strings_without_a_scope() {
        crate::sensitive_data::reset_scopes_for_tests();
        crate::sensitive_data::config_staging::begin();
        let secret = "issue1355-doctor-detail-secret-98765";
        crate::sensitive_data::config_staging::register_credential(
            "ISSUE1355_DOCTOR_SECRET",
            secret,
        )
        .unwrap();
        let mut checks = vec![DoctorCheck::new(
            "test.details",
            "test",
            "Test",
            CheckStatus::Fail,
            "message",
            None,
            json!({ "name": secret, "nested": [secret], "count": 1 }),
        )];
        let root = tempfile::tempdir().unwrap();
        scrub_checks(&mut checks, root.path(), None);
        let _ = crate::sensitive_data::config_staging::take();
        crate::sensitive_data::reset_scopes_for_tests();

        let details = &checks[0].details;
        let text = serde_json::to_string(details).unwrap();
        assert!(!text.contains(secret), "{text}");
        assert!(text.contains("<redacted>"), "{text}");
        assert_eq!(details["count"], serde_json::json!(1));
    }

    #[test]
    fn aggregate_status_and_human_rendering_use_symbols_and_failure_remediation() {
        let report = DoctorReport::from_checks(vec![
            DoctorCheck::new(
                "ok",
                "test",
                "Short",
                CheckStatus::Pass,
                "ready",
                None,
                json!({}),
            ),
            DoctorCheck::new(
                "warn",
                "test",
                "Long label",
                CheckStatus::Warn,
                "degraded",
                Some("do the safe thing".to_string()),
                json!({}),
            ),
        ]);

        assert_eq!(report.status, CheckStatus::Warn);
        let text = report.render_human();
        assert!(text.contains("✓ Short"), "{text}");
        assert!(text.contains("! Long label"), "{text}");
        assert!(text.contains("Remediation: do the safe thing"), "{text}");
    }

    #[test]
    fn missing_preset_environment_reference_is_a_failed_doctor_check() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".commandagent")).unwrap();
        std::fs::write(
            dir.path().join(".commandagent/config.toml"),
            "[preset.issue255_env]\nmodel = \"${COMMANDAGENT_ISSUE255_DOCTOR_MISSING_4A6C}\"\n",
        )
        .unwrap();
        let cwd = dir.path().to_string_lossy().into_owned();
        let state_dir = dir.path().join("state").to_string_lossy().into_owned();
        let cli = <Cli as clap::Parser>::parse_from([
            "commandagent",
            "--cwd",
            &cwd,
            "--state-dir",
            &state_dir,
            "--preset",
            "issue255_env",
            "--doctor",
        ]);

        let report = diagnose_cli(&cli).unwrap();
        let check = report
            .checks
            .iter()
            .find(|check| check.id == "config.resolution")
            .expect("configuration failure check");

        assert_eq!(check.status, CheckStatus::Fail);
        assert!(
            check
                .message
                .contains("COMMANDAGENT_ISSUE255_DOCTOR_MISSING_4A6C"),
            "{}",
            check.message
        );
        assert!(report.render_human().contains("✗ Configuration"));
    }

    #[test]
    fn compatible_reasoning_replay_check_reports_enabled_and_source() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".commandagent")).unwrap();
        std::fs::write(
            dir.path().join(".commandagent/config.toml"),
            "[preset.thinking]\nprovider = \"openai-compatible\"\nbase_url = \"http://127.0.0.1:9/v1\"\ncompatible_reasoning_replay = true\n",
        )
        .unwrap();
        let cwd = dir.path().to_string_lossy().into_owned();
        let state_dir = dir.path().join("state").to_string_lossy().into_owned();
        let cli = <Cli as clap::Parser>::parse_from([
            "commandagent",
            "--cwd",
            &cwd,
            "--state-dir",
            &state_dir,
            "--preset",
            "thinking",
            "--model",
            "m-1",
        ]);
        let config = Config::from_cli(cli).unwrap();
        let check = compatible_reasoning_replay_check(&config).expect("a replay check");
        assert_eq!(check.status, CheckStatus::Pass);
        assert_eq!(check.details["enabled"], true);
        assert_eq!(check.details["source"], "preset:thinking");
        assert!(check.message.contains("enabled"), "{}", check.message);
        assert!(
            check.message.contains("preset:thinking"),
            "{}",
            check.message
        );
    }

    #[test]
    fn stream_timeouts_check_is_absent_when_unset_and_reports_the_fallback_total() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".commandagent")).unwrap();
        std::fs::write(
            dir.path().join(".commandagent/config.toml"),
            "[preset.streaming]\nstream_idle_timeout_secs = 5\n",
        )
        .unwrap();
        let cwd = dir.path().to_string_lossy().into_owned();
        let state_dir = dir.path().join("state").to_string_lossy().into_owned();
        let base = ["commandagent", "--cwd", &cwd, "--state-dir", &state_dir];

        // Unset: no check, so a prior `--doctor` output is unchanged.
        let unset = Config::from_cli(<Cli as clap::Parser>::parse_from(base)).unwrap();
        assert!(stream_timeouts_check(&unset).is_none());

        let cli =
            <Cli as clap::Parser>::parse_from(base.into_iter().chain(["--preset", "streaming"]));
        let config = Config::from_cli(cli).unwrap();
        let check = stream_timeouts_check(&config).expect("a stream-deadline check");
        assert_eq!(check.id, "config.stream_timeouts");
        assert_eq!(check.details["idle_secs"], 5);
        assert_eq!(check.details["idle_source"], "preset:streaming");
        assert_eq!(check.details["total_from_chat_timeout"], true);
        assert_eq!(
            check.details["total_secs"], config.chat_timeout_secs,
            "an unset total reports the chat cap"
        );
        assert!(check.message.contains("idle 5s"), "{}", check.message);
        assert!(
            check.message.contains("from chat_timeout_secs"),
            "{}",
            check.message
        );
    }

    #[test]
    fn credential_prefers_environment_and_never_exposes_value() {
        let dotenv = HashMap::from([("OPENAI_API_KEY".to_string(), "dotenv-secret".to_string())]);
        let check = credential_check_with(
            "OPENAI_API_KEY",
            "provider.openai.api_key",
            "OpenAI key",
            &dotenv,
            |_| Some("environment-secret".to_string()),
        );
        let serialized = serde_json::to_string(&check).unwrap();

        assert_eq!(check.status, CheckStatus::Pass);
        assert!(check.message.contains("source=environment"));
        assert!(check.message.contains("<redacted>"));
        assert!(!serialized.contains("environment-secret"));
        assert!(!serialized.contains("dotenv-secret"));
    }

    #[test]
    fn credential_falls_back_to_dotenv_and_missing_is_failure() {
        let dotenv = HashMap::from([("GEMINI_API_KEY".to_string(), "dotenv-secret".to_string())]);
        let present = credential_check_with(
            "GEMINI_API_KEY",
            "provider.gemini.api_key",
            "Gemini key",
            &dotenv,
            |_| None,
        );
        let missing = credential_check_with(
            "OPENAI_API_KEY",
            "provider.openai.api_key",
            "OpenAI key",
            &dotenv,
            |_| None,
        );

        assert!(present.message.contains("source=.env"));
        assert_eq!(missing.status, CheckStatus::Fail);
    }

    #[test]
    fn openai_credential_is_environment_only() {
        let check = process_credential_check_with(
            "OPENAI_API_KEY",
            "provider.openai.api_key",
            "OpenAI key",
            |_| None,
        );

        assert_eq!(check.status, CheckStatus::Fail);
        assert!(check.message.contains("process environment"));
        assert!(!check.message.contains(".env"));
    }

    #[test]
    fn anthropic_reachability_passes_and_redacts_the_key() {
        let secret = "sk-ant-doctor-secret-123456789";
        let reachable = anthropic_reachability_check_with(Some(secret), false, |_| Ok(200));
        let reflected = anthropic_reachability_check_with(Some(secret), false, |_| {
            Err(format!("upstream reflected {secret}"))
        });
        let serialized = serde_json::to_string(&(reachable.clone(), reflected.clone())).unwrap();

        assert_eq!(reachable.status, CheckStatus::Pass);
        assert!(reachable.message.contains("/v1/models"));
        assert_eq!(reflected.status, CheckStatus::Warn);
        assert!(reflected.message.contains("<redacted>"));
        assert!(!serialized.contains(secret), "{serialized}");
    }

    #[test]
    fn anthropic_reachability_skips_offline_and_missing_keys() {
        let offline = anthropic_reachability_check_with(Some("sk-ant-x"), true, |_| {
            panic!("an offline doctor must not probe")
        });
        let missing = anthropic_reachability_check_with(None, false, |_| {
            panic!("a missing key must not probe")
        });

        assert_eq!(offline.status, CheckStatus::Warn);
        assert!(offline.message.contains("offline"));
        assert_eq!(offline.details["offline"], true);
        assert_eq!(missing.status, CheckStatus::Warn);
        assert!(missing.message.contains("ANTHROPIC_API_KEY"));
    }

    #[test]
    fn anthropic_reachability_probe_does_not_follow_a_redirect() {
        let second = TcpListener::bind("127.0.0.1:0").unwrap();
        let location = format!(
            "http://{}/v1/models",
            second.local_addr().expect("second address")
        );
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().expect("address"));
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = [0_u8; 1024];
            let _ = stream.read(&mut request).expect("request");
            write!(
                stream,
                "HTTP/1.1 307 Temporary Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .expect("response");
        });

        let status = anthropic_reachability_probe(&base_url, "sk-ant-doctor-redirect-not-real")
            .expect("status");
        server.join().expect("server");
        second.set_nonblocking(true).expect("nonblocking");

        assert_eq!(status, 307);
        assert!(
            second.accept().is_err(),
            "the doctor probe followed a redirect to another host"
        );
    }

    #[test]
    fn openai_reachability_reports_status_without_exposing_key() {
        let secret = "sk-proj-doctor-secret-123456789";
        let reachable = openai_reachability_check_with(Some(secret), |_| Ok(200));
        let reflected = openai_reachability_check_with(Some(secret), |_| {
            Err(format!("upstream reflected {secret}"))
        });
        let serialized = serde_json::to_string(&(reachable.clone(), reflected.clone())).unwrap();

        assert_eq!(reachable.status, CheckStatus::Pass);
        assert_eq!(reflected.status, CheckStatus::Warn);
        assert!(serialized.contains("<redacted>"));
        assert!(!serialized.contains(secret));
    }

    #[test]
    fn responses_reachability_accepts_non_billable_probe_and_redacts_key() {
        let secret = "sk-proj-doctor-responses-secret-123456789";
        let reachable = openai_responses_reachability_check_with(Some(secret), |_| Ok(400));
        let reflected = openai_responses_reachability_check_with(Some(secret), |_| {
            Err(format!("upstream reflected {secret}"))
        });
        let serialized = serde_json::to_string(&(reachable.clone(), reflected.clone())).unwrap();

        assert_eq!(reachable.status, CheckStatus::Pass);
        assert_eq!(reflected.status, CheckStatus::Warn);
        assert!(serialized.contains("/v1/responses"));
        assert!(serialized.contains("<redacted>"));
        assert!(!serialized.contains(secret));
    }

    #[test]
    fn provider_reachability_checks_are_named_and_skipped_without_a_key() {
        let openai = openai_reachability_check_with(Some("sk-proj-doctor-issue514"), |_| Ok(200));
        assert_eq!(openai.id, "provider.openai.reachable");
        assert_eq!(openai.details["reachable"], true);

        let responses =
            openai_responses_reachability_check_with(Some("sk-proj-doctor-issue514"), |_| Ok(400));
        assert_eq!(responses.id, "provider.openai.responses_reachable");
        assert_eq!(responses.details["reachable"], true);

        let openai_skipped = openai_reachability_check_with(None, |_| {
            unreachable!("doctor must not probe OpenAI without a key")
        });
        assert_eq!(openai_skipped.id, "provider.openai.reachable");
        assert!(openai_skipped.details["reachable"].is_null());
        assert!(openai_skipped.message.contains("not attempted"));

        let responses_skipped = openai_responses_reachability_check_with(None, |_| {
            unreachable!("doctor must not probe the Responses route without a key")
        });
        assert_eq!(responses_skipped.id, "provider.openai.responses_reachable");
        assert!(responses_skipped.details["reachable"].is_null());
        assert!(responses_skipped.message.contains("not attempted"));
    }

    #[test]
    fn terra_doctor_identity_is_strict_and_recommends_snapshot_pin() {
        let exact = openai_model_identity_check("executor", "gpt-5.6-terra");
        let pinned = openai_model_identity_check("planner", "gpt-5.6-terra-2026-08-18");

        assert_eq!(exact.status, CheckStatus::Pass);
        assert_eq!(exact.details["strict_id"], true);
        assert_eq!(exact.details["snapshot_pinned"], false);
        assert!(
            exact
                .remediation
                .as_deref()
                .unwrap()
                .contains("provider-published")
        );
        assert_eq!(pinned.details["snapshot_pinned"], true);
        assert!(pinned.remediation.is_none());
    }

    #[test]
    fn ollama_think_metadata_distinguishes_omitted_and_explicit_values() {
        let omitted = ollama_think_check(Provider::Ollama, Provider::Openai, None);
        let explicit = ollama_think_check(
            Provider::Openai,
            Provider::Ollama,
            Some(OllamaThink::Medium),
        );

        assert_eq!(omitted.details["declared"], false);
        assert!(omitted.details["effective_value"].is_null());
        assert_eq!(omitted.details["request_field_present"], false);
        assert_eq!(omitted.details["ollama_roles"], json!(["executor"]));
        assert_eq!(explicit.details["effective_value"], "medium");
        assert_eq!(explicit.details["request_field_present"], true);
        assert_eq!(explicit.details["ollama_roles"], json!(["planner"]));
    }

    #[test]
    fn context_budget_check_exposes_ollama_num_ctx_and_source() {
        let check = context_budget_check(32_768, "flag", Provider::Ollama, Provider::Ollama);

        assert_eq!(check.id, "config.context_budget");
        assert_eq!(check.details["value"], 32_768);
        assert_eq!(check.details["ollama_num_ctx"], 32_768);
        assert_eq!(
            check.details["ollama_roles"],
            json!(["executor", "planner"])
        );
        assert!(check.message.contains("Ollama num_ctx=32768"));
        assert!(check.message.contains("source=CLI"));
    }

    #[test]
    fn num_predict_check_reports_value_and_source() {
        let check = num_predict_check(16_384, "preset:thinking");

        assert_eq!(check.id, "config.num_predict");
        assert_eq!(check.details["value"], 16_384);
        assert_eq!(check.details["source"], "preset");
        assert_eq!(check.details["source_detail"], "preset:thinking");
        assert!(check.message.contains("16384 tokens"));
        assert!(check.message.contains("source=preset"));
    }

    #[test]
    fn writable_probe_removes_its_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        probe_directory_write(dir.path()).unwrap();
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn ollama_tags_check_covers_reachability_and_each_role_model() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let read = stream.read(&mut request).unwrap();
            assert!(String::from_utf8_lossy(&request[..read]).contains("GET /api/tags"));
            let body = r#"{"models":[{"name":"executor:latest"}]}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
        });

        let host = format!("http://{address}");
        let checks = ollama_checks(
            &host,
            &[
                ("executor", "executor:latest", false),
                ("planner", "missing:latest", false),
            ],
        );
        server.join().unwrap();

        assert_eq!(checks[0].status, CheckStatus::Pass);
        assert_eq!(checks[1].status, CheckStatus::Pass);
        assert_eq!(checks[2].status, CheckStatus::Fail);
        assert!(
            checks[2]
                .remediation
                .as_deref()
                .unwrap()
                .contains("pull 'missing:latest'")
        );
    }

    #[test]
    fn built_in_default_model_failure_lists_models_instead_of_pulling() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let read = stream.read(&mut request).unwrap();
            assert!(String::from_utf8_lossy(&request[..read]).contains("GET /api/tags"));
            let body = r#"{"models":[]}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
        });

        let host = format!("http://{address}");
        let checks = ollama_checks(&host, &[("executor", crate::config::DEFAULT_MODEL, true)]);
        server.join().unwrap();

        let check = &checks[1];
        assert_eq!(check.status, CheckStatus::Fail);
        let remediation = check.remediation.as_deref().unwrap();
        assert!(remediation.contains("built-in default"), "{remediation}");
        assert!(remediation.contains("ollama list"), "{remediation}");
        assert!(
            remediation.contains("commandagent --provider ollama --model"),
            "{remediation}"
        );
        assert!(
            remediation.contains(".commandagent/config.toml"),
            "{remediation}"
        );
        assert!(!remediation.contains("pull"), "{remediation}");
    }

    #[test]
    fn lm_studio_models_check_covers_reachability_auth_and_role_models() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 2048];
            let read = stream.read(&mut request).unwrap();
            let request = String::from_utf8_lossy(&request[..read]);
            assert!(request.contains("GET /v1/models"));
            assert!(request.contains("authorization: Bearer lm-doctor-token"));
            let body = r#"{"object":"list","data":[{"id":"executor/model"}]}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
        });

        let host = format!("http://{address}/v1");
        let checks = lm_studio_checks(
            &host,
            Some("lm-doctor-token".to_string()),
            &[("executor", "executor/model"), ("planner", "missing/model")],
        );
        server.join().unwrap();

        assert_eq!(checks[0].status, CheckStatus::Pass);
        assert_eq!(checks[1].status, CheckStatus::Pass);
        assert_eq!(checks[2].status, CheckStatus::Fail);
        assert!(checks[2].remediation.as_deref().unwrap().contains("load"));
    }

    #[test]
    fn lm_studio_auth_failure_has_token_remediation() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request).unwrap();
            write!(
                stream,
                "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
        });

        let checks = lm_studio_checks(
            &format!("http://{address}"),
            None,
            &[("executor", "executor/model")],
        );
        server.join().unwrap();

        assert_eq!(checks[0].status, CheckStatus::Fail);
        assert!(
            checks[0]
                .remediation
                .as_deref()
                .unwrap()
                .contains(crate::providers::lm_studio::LM_STUDIO_API_TOKEN_ENV)
        );
    }

    #[test]
    fn configured_credential_check_reports_the_store_source_without_the_value() {
        let secret = "iss1358-doctor-credential-secret-123456";
        let check = configured_credential_check(
            "GEMINI_API_KEY",
            "provider.gemini.api_key",
            "Gemini key",
            secret.to_string(),
            CredentialSource::CredentialsStore,
            "environment",
        );
        let serialized = serde_json::to_string(&check).unwrap();

        assert_eq!(check.status, CheckStatus::Pass);
        assert!(
            check.message.contains("source=credentials.env"),
            "{}",
            check.message
        );
        assert_eq!(check.details["source"], "credentials_store");
        assert!(serialized.contains("<redacted>"), "{serialized}");
        assert!(!serialized.contains(secret), "{serialized}");
        assert!(!check.message.contains(secret), "{}", check.message);
    }

    #[cfg(unix)]
    fn store_state_for_doctor(contents: &str) -> (tempfile::TempDir, StoreState) {
        use std::io::Write as _;
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

        let dir = tempfile::tempdir().unwrap();
        let store_dir = dir.path().join("home/.commandagent");
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&store_dir)
            .unwrap();
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true).mode(0o600);
        let mut file = options.open(store_dir.join("credentials.env")).unwrap();
        file.write_all(contents.as_bytes()).unwrap();
        let state = credentials_store::load_from_home(&dir.path().join("home"));
        (dir, state)
    }

    #[cfg(unix)]
    #[test]
    fn credentials_store_check_reports_each_state_without_leaking_values_or_names() {
        assert!(credentials_store_check_with(&StoreState::Absent, &[], None, &[]).is_none());

        let ignored = credentials_store_check_with(
            &StoreState::Ignored("~/.commandagent is a symlink".to_string()),
            &[],
            None,
            &[],
        )
        .unwrap();
        assert_eq!(ignored.id, "credentials.store");
        assert_eq!(ignored.status, CheckStatus::Warn);
        assert!(ignored.message.contains("symlink"), "{}", ignored.message);
        assert!(
            ignored.message.contains("replace the symlink"),
            "{}",
            ignored.message
        );

        let refusal = crate::sensitive_data::CollectionRefusal::Read {
            path: "~/.commandagent/credentials.env".to_string(),
            message: "credentials.env is a symlink".to_string(),
        };
        let refused =
            credentials_store_check_with(&StoreState::Refused(refusal), &[], None, &[]).unwrap();
        assert_eq!(refused.status, CheckStatus::Fail);
        assert!(refused.message.contains("symlink"), "{}", refused.message);

        let secret = "iss1358-doctor-store-secret-123456";
        let (_dir, state) = store_state_for_doctor(&format!("CUSTOM_KEY={secret}\n"));
        let loaded = credentials_store_check_with(&state, &[], None, &[]).unwrap();
        assert_eq!(loaded.status, CheckStatus::Pass);
        assert!(loaded.message.contains('1'), "{}", loaded.message);
        let serialized = serde_json::to_string(&loaded).unwrap();
        assert!(!serialized.contains(secret), "{serialized}");
        assert!(!serialized.contains("CUSTOM_KEY"), "{serialized}");

        let rows = (0..crate::sensitive_data::MAX_CATALOG_VALUES - 2)
            .map(|index| format!("CUSTOM_{index}_KEY=iss1358-doctor-value-{index:05}-padded\n"))
            .collect::<String>();
        let (_over_dir, over) = store_state_for_doctor(&rows);
        let built_in = vec![
            (
                "OPENAI_API_KEY".to_string(),
                "iss1358-doctor-openai-0001".to_string(),
            ),
            (
                "GEMINI_API_KEY".to_string(),
                "iss1358-doctor-gemini-0002".to_string(),
            ),
            (
                "LM_STUDIO_API_TOKEN".to_string(),
                "iss1358-doctor-lmstudio-0003".to_string(),
            ),
        ];
        let overflow = credentials_store_check_with(&over, &built_in, None, &[]).unwrap();
        assert_eq!(overflow.status, CheckStatus::Fail);
        assert!(
            overflow.message.contains("does not fit the secret catalog"),
            "{}",
            overflow.message
        );
    }
}
