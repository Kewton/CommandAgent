use std::path::{Path, PathBuf};

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use commandagent::config::OllamaThink;
use commandagent::planner::adjudication::contract::{IntentId, intent_contract};
use commandagent::planner::pack::catalog::PackLocator;
use commandagent::planner::profile_descriptor::{
    DATA_PROFILE_ID, INGEST_PROFILE_ID, NEXTJS_PROFILE_ID, PYTHON_CLI_PROFILE_ID,
    descriptor_for_name,
};
use commandagent::tui::boundary_shell::BoundaryShell;
use commandagent::tui::boundary_shell::ambiguity::{
    ClassifierProvenance, ProposalStatus, RouteProposal,
};
use commandagent::tui::boundary_shell::confirmation::{
    ConfirmationIdentity, ExecutionPins, PackSelection,
};
use commandagent::tui::boundary_shell::gate_one_route::{
    GateOneRouteResolution, GateOneSurface, resolve_gate_one_route,
};
use commandagent::tui::boundary_shell::pack_catalog;
use commandagent::tui::boundary_shell::presentation::render_gate_one_for_gui;
use commandagent::tui::boundary_shell::route::{
    DeterministicResolution, DeterministicRouteResult, ExplicitRouteBinding, RouteBasis,
    RouteRequest, deterministic_route_excluding_top_level,
};
use commandagent::tui::boundary_shell::unmeasured_route::{
    is_supported_unmeasured_pair, is_unmeasured_identity, supported_intents_for,
    supported_pairs_description,
};
use serde::{Deserialize, Serialize};

use super::session_paths::{
    SESSION_WORKSPACES_DIRECTORY, proposal_confirmation_root, selected_gate_workspace,
};
use super::sessions::{SessionError, ambiguous_intent, internal, require_trial, unprocessable};
use super::{AppState, trial_options};

const MAX_GOAL_BYTES: usize = 16 * 1024;
const MAX_FIELD_BYTES: usize = 256;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionSpec {
    goal: String,
    #[serde(default)]
    pub(super) working_directory: Option<String>,
    profile: String,
    #[serde(default)]
    intent: Option<IntentId>,
    provider: String,
    model: String,
    planner_provider: String,
    planner_model: String,
    pack: Option<String>,
    #[serde(default)]
    think: Option<OllamaThink>,
    #[serde(default)]
    recovery_plan_auto_runs: u8,
}

#[derive(Debug, Serialize)]
pub struct SessionProposal {
    confirmation_required: bool,
    card_hash: String,
    card_markdown: String,
    identity: ConfirmationIdentity,
    price: BandPrice,
}

#[derive(Debug, Serialize)]
pub struct BandPrice {
    duration_n: usize,
    average_duration_seconds: Option<f64>,
    cost_n: usize,
    average_cost_usd: Option<f64>,
    source: String,
}

pub async fn proposal(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(spec): Json<SessionSpec>,
) -> Result<Json<SessionProposal>, SessionError> {
    let workspace = require_trial(&state, &headers, true)?;
    let gate_workspace = selected_gate_workspace(&workspace, spec.working_directory.as_deref())
        .map_err(|_| invalid_working_directory())?;
    let (_, identity, card_markdown) = gate_one(
        &state,
        &spec,
        &gate_workspace,
        proposal_confirmation_root(&workspace),
    )?;
    let price = band_price(&state.runs_root, &identity).await?;
    let card_hash = identity.card_hash().map_err(internal)?;
    Ok(Json(SessionProposal {
        confirmation_required: true,
        card_hash,
        card_markdown: super::public_projection::text(card_markdown, &workspace),
        identity: super::public_projection::identity(&identity, &workspace),
        price,
    }))
}

pub(super) fn invalid_working_directory() -> SessionError {
    unprocessable(
        "working_directory must identify an unchanged real directory below --execution-root",
    )
}

pub(super) fn gate_one(
    state: &AppState,
    spec: &SessionSpec,
    workspace: &Path,
    confirmation_root: PathBuf,
) -> Result<(BoundaryShell, ConfirmationIdentity, String), SessionError> {
    refuse_registered_secret_fields(spec)?;
    validate_spec(spec, state.openai_compatible.is_some())?;
    let descriptor = descriptor_for_name(&spec.profile)
        .ok_or_else(|| unprocessable(format!("profile `{}` is not registered", spec.profile)))?;
    let profile = descriptor.id.clone();
    let deterministic = deterministic_route_excluding_top_level(
        RouteRequest {
            request: &spec.goal,
            workspace,
            explicit: ExplicitRouteBinding {
                profile: Some(profile.clone()),
                intent: spec.intent,
                ..ExplicitRouteBinding::default()
            },
        },
        &[SESSION_WORKSPACES_DIRECTORY],
    );
    let selected =
        match resolve_gate_one_route(&deterministic, Some(&profile), None, GateOneSurface::Gui) {
            GateOneRouteResolution::Selected { candidate, .. } => candidate,
            _ => return Err(rejection(spec, &deterministic, profile.as_str())),
        };
    let locator =
        PackLocator::with_extension_root(&state.repository_root, state.extension_root.clone());
    let pack = match spec.pack.as_deref() {
        Some(selector) => pack_catalog::select_with_locator(
            selected.profile.as_str(),
            selected.intent.as_str(),
            selector,
            &locator,
        )
        .map_err(unprocessable)?,
        None => PackSelection::None,
    };
    let parse_reason = gui_parse_reason(&deterministic).to_string();
    let proposal = RouteProposal {
        selected: Some(selected),
        alternatives: deterministic.candidates,
        classifier: ClassifierProvenance {
            used: false,
            provider: spec.planner_provider.clone(),
            model: spec.planner_model.clone(),
            prompt_version: "g1-gui-deterministic-v1",
            candidate_keys: Vec::new(),
            raw_response_hash: None,
            parse_reason,
        },
        status: ProposalStatus::AwaitingConfirmation,
        confirmation_required: true,
    };
    let pins = ExecutionPins {
        planner_provider: spec.planner_provider.clone(),
        planner_model: spec.planner_model.clone(),
        executor_provider: spec.provider.clone(),
        executor_model: spec.model.clone(),
        preset: "profile".to_string(),
        think: spec.think,
        openai_compatible_base_url: None,
        openai_compatible_context_budget: None,
    };
    let uses_openai_compatible = trial_options::is_openai_compatible_provider(&spec.provider)
        || trial_options::is_openai_compatible_provider(&spec.planner_provider);
    let pins = if uses_openai_compatible {
        let endpoint = state
            .openai_compatible
            .as_ref()
            .expect("openai-compatible provider admission requires a configured endpoint");
        ExecutionPins {
            openai_compatible_base_url: Some(endpoint.base_url.clone()),
            openai_compatible_context_budget: Some(endpoint.context_budget),
            ..pins
        }
    } else {
        pins
    };
    let mut shell = BoundaryShell::new(confirmation_root, None);
    let identity = shell
        .begin_gate_one_with_locator_and_recovery(
            proposal,
            spec.goal.clone(),
            workspace,
            pins,
            pack,
            commandagent::tui::boundary_shell::GateOneOptions {
                locator: Some(&locator),
                recovery_plan_auto_runs: spec.recovery_plan_auto_runs,
            },
        )
        .map_err(unprocessable)?
        .clone();
    let card = render_gate_one_for_gui(&identity, &locator).map_err(internal)?;
    Ok((shell, identity, card))
}

fn gui_parse_reason(deterministic: &DeterministicRouteResult) -> &'static str {
    if deterministic.resolution == DeterministicResolution::Unique {
        "deterministic_unique"
    } else {
        "gui_unmeasured_family"
    }
}

fn rejection(
    spec: &SessionSpec,
    deterministic: &DeterministicRouteResult,
    profile: &str,
) -> SessionError {
    let candidates = deterministic
        .candidates
        .iter()
        .map(|candidate| {
            format!(
                "{} × {} × {}",
                candidate.profile,
                candidate.intent.as_str(),
                candidate.family
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    let multiple_intents = deterministic.candidates.first().is_some_and(|first| {
        deterministic
            .candidates
            .iter()
            .skip(1)
            .any(|candidate| candidate.intent != first.intent)
    });
    if spec.intent.is_none() && multiple_intents {
        return ambiguous_intent(format!(
            "Gate 1 requires one deterministic registered route; candidates: {candidates}"
        ));
    }
    if deterministic.resolution == DeterministicResolution::ContradictoryExplicitBinding {
        if let Some((observed, basis)) = workspace_profile_conflict(deterministic, profile) {
            return unprocessable(format!(
                "Gate 1 cannot use profile `{}` with this work folder because the work folder looks like `{observed}` ({}). Choose another work folder or the matching profile `{observed}`, then retry.",
                canonical_profile_name(profile),
                basis.rule
            ));
        }
        return unprocessable(
            "Gate 1 cannot use the explicit profile and intent because they conflict with the request wording; remove the conflicting wording or choose the matching profile and intent, then retry.",
        );
    }
    if deterministic.candidates.is_empty() {
        return unprocessable(empty_candidates_message(spec, deterministic, profile));
    }
    let family_observed = deterministic.observations.iter().any(|basis| {
        basis.rule == "explicit.family"
            || basis.rule == "request.family"
            || basis.rule.starts_with("material.family.")
    });
    let guidance = if family_observed {
        "keep one family term or remove the family wording, then retry"
    } else {
        "choose one profile and intent, then retry"
    };
    unprocessable(format!(
        "Gate 1 requires one deterministic registered route; candidates: {candidates}; {guidance}"
    ))
}

fn empty_candidates_message(
    spec: &SessionSpec,
    deterministic: &DeterministicRouteResult,
    profile: &str,
) -> String {
    let profile_name = canonical_profile_name(profile);
    let supported = supported_intents_for(profile_name);
    let intent = spec
        .intent
        .or_else(|| observed_request_intent(deterministic));
    match intent {
        Some(intent) if !is_supported_unmeasured_pair(profile_name, intent) => {
            if supported.is_empty() {
                format!(
                    "Gate 1 has no registered route for profile `{profile_name}`. Choose a supported profile × intent pair ({}), then retry.",
                    supported_pairs_description()
                )
            } else {
                format!(
                    "Gate 1 does not support profile `{profile_name}` with intent `{}`. Choose a supported profile × intent pair ({}), or change the execution intent to one this profile supports ({}), then retry.",
                    intent.as_str(),
                    supported_pairs_description(),
                    supported.join(", ")
                )
            }
        }
        Some(intent) => format!(
            "Gate 1 found no registered family for `{profile_name}` × `{}`. Remove family terms that do not belong to this profile and intent, or choose another profile and intent, then retry.",
            intent.as_str()
        ),
        None if supported.is_empty() => format!(
            "Gate 1 has no registered route for profile `{profile_name}`. Choose a supported profile × intent pair ({}), then retry.",
            supported_pairs_description()
        ),
        None => format!(
            "Gate 1 found no deterministic route for profile `{profile_name}`. Select an execution intent ({}) or include a registered family term, then retry.",
            supported.join(", ")
        ),
    }
}

fn observed_request_intent(deterministic: &DeterministicRouteResult) -> Option<IntentId> {
    let mut observed = None;
    for basis in &deterministic.observations {
        let Some(value) = basis.rule.strip_prefix("request.intent.") else {
            continue;
        };
        let Some(intent) = intent_contract(value).map(|contract| contract.id) else {
            continue;
        };
        if observed.is_some_and(|existing| existing != intent) {
            return None;
        }
        observed = Some(intent);
    }
    observed
}

fn workspace_profile_conflict<'a>(
    deterministic: &'a DeterministicRouteResult,
    profile: &str,
) -> Option<(&'static str, &'a RouteBasis)> {
    let selected = canonical_profile_name(profile);
    deterministic.observations.iter().find_map(|basis| {
        let observed = match basis.rule {
            "workspace.snapshots" => INGEST_PROFILE_ID,
            "workspace.cli_main" => PYTHON_CLI_PROFILE_ID,
            "workspace.nextjs_app_router" => NEXTJS_PROFILE_ID,
            "workspace.tabular_pipeline" => DATA_PROFILE_ID,
            _ => return None,
        };
        (observed != selected).then_some((observed, basis))
    })
}

fn canonical_profile_name(profile: &str) -> &str {
    descriptor_for_name(profile)
        .map(|descriptor| descriptor.canonical)
        .unwrap_or(profile)
}

fn refuse_registered_secret_fields(spec: &SessionSpec) -> Result<(), SessionError> {
    for value in [
        Some(spec.goal.as_str()),
        spec.working_directory.as_deref(),
        Some(spec.profile.as_str()),
        Some(spec.provider.as_str()),
        Some(spec.model.as_str()),
        Some(spec.planner_provider.as_str()),
        Some(spec.planner_model.as_str()),
        spec.pack.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        if super::public_projection::contains_provider_key_secret(value) {
            return Err(unprocessable(
                "session input must not contain a configured secret",
            ));
        }
    }
    Ok(())
}

fn validate_spec(
    spec: &SessionSpec,
    openai_compatible_configured: bool,
) -> Result<(), SessionError> {
    if spec.recovery_plan_auto_runs > 20 {
        return Err(unprocessable("recovery_plan_auto_runs must be in 0..=20"));
    }
    if spec.goal.trim().is_empty() || spec.goal.len() > MAX_GOAL_BYTES {
        return Err(unprocessable(format!(
            "goal must contain 1..={MAX_GOAL_BYTES} UTF-8 bytes"
        )));
    }
    if spec
        .working_directory
        .as_deref()
        .is_some_and(|path| path.trim().is_empty() || path.len() > 4096)
    {
        return Err(unprocessable(
            "working_directory must contain 1..=4096 UTF-8 bytes when selected",
        ));
    }
    for (name, value) in [
        ("profile", &spec.profile),
        ("provider", &spec.provider),
        ("model", &spec.model),
        ("planner_provider", &spec.planner_provider),
        ("planner_model", &spec.planner_model),
    ] {
        if value.trim().is_empty() || value.len() > MAX_FIELD_BYTES {
            return Err(unprocessable(format!(
                "{name} must contain 1..={MAX_FIELD_BYTES} UTF-8 bytes"
            )));
        }
        if matches!(name, "model" | "planner_model") && value.chars().any(char::is_control) {
            return Err(unprocessable(format!(
                "{name} must not contain control characters"
            )));
        }
    }
    if spec
        .pack
        .as_deref()
        .is_some_and(|pack| pack.trim().is_empty() || pack.len() > MAX_FIELD_BYTES)
    {
        return Err(unprocessable(format!(
            "pack must contain 1..={MAX_FIELD_BYTES} UTF-8 bytes when selected"
        )));
    }
    for provider in [&spec.provider, &spec.planner_provider] {
        let admitted = trial_options::is_admitted_provider(provider)
            || (openai_compatible_configured
                && trial_options::is_openai_compatible_provider(provider));
        if !admitted {
            return Err(unprocessable(format!(
                "provider `{provider}` is not admitted"
            )));
        }
    }
    if spec.think.is_some() && spec.provider != "ollama" && spec.planner_provider != "ollama" {
        return Err(unprocessable(
            "think requires provider or planner_provider to be ollama",
        ));
    }
    Ok(())
}

fn price_without_mean(identity: &ConfirmationIdentity) -> BandPrice {
    BandPrice {
        duration_n: 0,
        average_duration_seconds: None,
        cost_n: 0,
        average_cost_usd: None,
        source: identity.band_source.clone(),
    }
}

async fn band_price(
    runs_root: &Path,
    identity: &ConfirmationIdentity,
) -> Result<BandPrice, SessionError> {
    if identity.draft_manifest.is_some() || is_unmeasured_identity(identity) {
        return Ok(BandPrice {
            duration_n: 0,
            average_duration_seconds: None,
            cost_n: 0,
            average_cost_usd: None,
            source: "未計測".to_string(),
        });
    }
    let Some(file_name) = Path::new(&identity.band_source).file_name() else {
        return Ok(price_without_mean(identity));
    };
    let path = runs_root.join(file_name);
    let text = match tokio::fs::symlink_metadata(&path).await {
        Ok(metadata) if metadata.file_type().is_file() && !metadata.file_type().is_symlink() => {
            match tokio::fs::read_to_string(&path).await {
                Ok(text) => text,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(price_without_mean(identity));
                }
                Err(_) => return Err(internal("document read failed")),
            }
        }
        Ok(_) => return Ok(price_without_mean(identity)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(price_without_mean(identity));
        }
        Err(_) => return Err(internal("document read failed")),
    };
    let mut durations = Vec::new();
    let mut costs = Vec::new();
    let mut headers: Option<Vec<String>> = None;
    for line in text.lines() {
        if !line.trim_start().starts_with('|') {
            headers = None;
            continue;
        }
        let cells = markdown_cells(line);
        if cells.iter().all(|cell| {
            let trimmed = cell.trim_matches(['-', ':', ' ']);
            trimmed.is_empty()
        }) {
            continue;
        }
        if cells.iter().any(|cell| cell == "Family") && cells.iter().any(|cell| cell == "Seconds") {
            headers = Some(cells);
            continue;
        }
        let Some(header) = headers.as_ref() else {
            continue;
        };
        if cells.len() != header.len() {
            continue;
        }
        let field = |name: &str| {
            header
                .iter()
                .position(|value| value == name)
                .and_then(|index| cells.get(index))
                .map(String::as_str)
        };
        if field("Family") != Some(identity.task_family.as_str()) {
            continue;
        }
        if let Some(status) = field("Band status")
            && !status.contains(&identity.band_arm)
        {
            continue;
        }
        if let Some(seconds) = field("Seconds").and_then(parse_number) {
            durations.push(seconds);
        }
        if let Some(cost) = field("Cost USD").and_then(parse_number) {
            costs.push(cost);
        }
    }
    Ok(BandPrice {
        duration_n: durations.len(),
        average_duration_seconds: mean(&durations),
        cost_n: costs.len(),
        average_cost_usd: mean(&costs),
        source: identity.band_source.clone(),
    })
}

pub(super) async fn average_duration_seconds(
    runs_root: &Path,
    identity: &ConfirmationIdentity,
) -> Result<Option<f64>, SessionError> {
    Ok(band_price(runs_root, identity)
        .await?
        .average_duration_seconds)
}

fn markdown_cells(line: &str) -> Vec<String> {
    line.trim()
        .trim_matches('|')
        .split('|')
        .map(|cell| cell.trim().to_string())
        .collect()
}

fn parse_number(value: &str) -> Option<f64> {
    value
        .trim()
        .trim_start_matches('$')
        .replace(',', "")
        .parse()
        .ok()
}

fn mean(values: &[f64]) -> Option<f64> {
    (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gui_parse_reason_and_shared_entry_keep_gui_provenance() {
        let result = commandagent::tui::boundary_shell::route::DeterministicRouteResult {
            resolution: DeterministicResolution::Ambiguous,
            candidates: Vec::new(),
            observations: Vec::new(),
            inventory_omitted: 0,
            words_read: Vec::new(),
        };
        assert_eq!(gui_parse_reason(&result), "gui_unmeasured_family");
        let unique = commandagent::tui::boundary_shell::route::DeterministicRouteResult {
            resolution: DeterministicResolution::Unique,
            candidates: Vec::new(),
            observations: Vec::new(),
            inventory_omitted: 0,
            words_read: Vec::new(),
        };
        assert_eq!(gui_parse_reason(&unique), "deterministic_unique");
        let refused = resolve_gate_one_route(&result, None, None, GateOneSurface::Gui);
        assert!(matches!(refused, GateOneRouteResolution::Refused(_)));
    }

    #[test]
    fn lm_studio_is_admitted_for_both_session_roles() {
        let spec = SessionSpec {
            goal: "Inspect the workspace".to_string(),
            working_directory: None,
            profile: "generic".to_string(),
            intent: None,
            provider: "lm-studio".to_string(),
            model: "qwen/test".to_string(),
            planner_provider: "lm-studio".to_string(),
            planner_model: "qwen/test".to_string(),
            pack: None,
            think: None,
            recovery_plan_auto_runs: 0,
        };

        validate_spec(&spec, false).unwrap();
    }
}
