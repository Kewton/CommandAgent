//! Resolve an unchosen CommandInfer model before display (Issue #1631).
//!
//! When the startup `/v1/models` probe failed and a role's whole inheritance
//! chain still ends at the built-in default model, the first model-using request
//! resolves the first writable served model within the same bounded cold-start
//! wait as the provider client. This happens before the Gate 1 card/progress are
//! built (headless: before dispatch after the run guard and preflight; REPL: at
//! the start of each model-using request), so every display shows the model
//! that is actually sent. A chosen model (preset, flag, `/model`, or inherited
//! from one) never reaches this read.

use std::time::Duration;

use crate::config::commandinfer::HostKind;
use crate::config::{Action, Config, ProviderRole, cold_start};
use crate::providers::lm_studio;
use crate::providers::streaming::CancelToken;

/// Per-run or per-session memo for the "unchanged" read outcome. A read that
/// found no usable model (or a non-cold failure) is not retried on every
/// following request; `/model` and `/provider` reset the memo.
#[derive(Debug, Default)]
pub(crate) struct PendingModelResolution {
    unchanged_base_url: Option<String>,
}

impl PendingModelResolution {
    pub(crate) fn reset(&mut self) {
        self.unchanged_base_url = None;
    }
}

/// Whether this action builds a provider client at dispatch and may resolve
/// an unchosen built-in-default model before display.
pub(crate) fn action_resolves_default_models(config: &Config) -> bool {
    match &config.action {
        Action::Prompt(_)
            if config.profile == crate::planner::profiles::community_mini_app::PROFILE_ID
                && config.offline =>
        {
            false
        }
        Action::Prompt(_)
        | Action::PlanSteps(_)
        | Action::PlanRun(_)
        | Action::RunPlan(_)
        | Action::UltraPlan(_)
        | Action::UltraPlanRun(_)
        | Action::RunUltraPlan(_)
        | Action::ModelProbe => true,
        _ => false,
    }
}

/// Whether the action's own input is already refused by the path resolver the
/// `--run-plan` / `--run-ultra-plan` command uses (missing file, a path outside
/// the workspace, or an invalid path). The run then skips the model-resolving
/// wait and lets the command report its refusal itself (Issue #1631).
pub(crate) fn action_input_is_refused(config: &Config) -> bool {
    match &config.action {
        Action::RunPlan(path) | Action::RunUltraPlan(path) => {
            crate::planner::runner::resolve_plan_file_path(&config.workspace_root, path).is_err()
        }
        _ => false,
    }
}

fn pending_roles(config: &Config) -> Vec<ProviderRole> {
    let Some(compatible) = config.openai_compatible.as_ref() else {
        return Vec::new();
    };
    [
        ProviderRole::Executor,
        ProviderRole::Planner,
        ProviderRole::Classifier,
    ]
    .into_iter()
    .filter(|role| {
        compatible.applies_to(*role) && cold_start::renegotiate_default_model(config, *role)
    })
    .collect()
}

fn probes_allowed(config: &Config) -> bool {
    if config.offline
        && config
            .openai_compatible
            .as_ref()
            .and_then(|compatible| compatible.commandinfer.host_kind)
            == Some(HostKind::Remote)
    {
        return false;
    }
    if crate::structured_budget::entry::selected()
        || crate::structured_budget::entry::refuse_a_control_the_start_takes().is_err()
    {
        return false;
    }
    true
}

fn base_url(config: &Config) -> Option<&str> {
    config
        .openai_compatible
        .as_ref()
        .map(|compatible| compatible.base_url.as_str())
}

/// Whether resolving the pending default models would perform a `/v1/models`
/// read now (a pending role exists, probes are allowed, and the same base URL
/// has not been recorded as unchanged).
pub(crate) fn will_resolve_pending_default_models(
    config: &Config,
    state: &PendingModelResolution,
) -> bool {
    if pending_roles(config).is_empty() || !probes_allowed(config) {
        return false;
    }
    let Some(base_url) = base_url(config) else {
        return false;
    };
    state.unchanged_base_url.as_deref() != Some(base_url)
}

fn set_resolved_model(config: &mut Config, role: ProviderRole, model: &str) {
    match role {
        ProviderRole::Executor => {
            config.model = model.to_string();
            config.field_sources.model = "commandinfer:negotiated".to_string();
        }
        ProviderRole::Planner => {
            config.planner_model = model.to_string();
            config.field_sources.planner_model = "commandinfer:negotiated".to_string();
        }
        ProviderRole::Classifier => {
            config.classifier_model = model.to_string();
            config.field_sources.classifier_model = "commandinfer:negotiated".to_string();
        }
    }
}

fn negotiate(config: &Config, cancel: &dyn Fn() -> bool) -> anyhow::Result<Option<String>> {
    let token = CancelToken::default();
    let cancel_token = token.clone();
    let model = config.model.clone();
    std::thread::scope(|scope| {
        let handle = scope.spawn(move || {
            if let Some(context) =
                crate::sensitive_data::active_for(config.eval_events_path.as_deref())
            {
                crate::sensitive_data::set_current(Some(context));
            }
            lm_studio::negotiate_commandinfer_model_list(config, token, &model)
        });
        while !handle.is_finished() {
            if cancel() {
                cancel_token.cancel();
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        handle.join().unwrap_or_else(|_| {
            Err(anyhow::anyhow!(
                "CommandInfer model list read worker panicked"
            ))
        })
    })
}

/// Resolve pending built-in-default roles to the first writable served model
/// within the bounded cold-start wait, updating only their model ID and the
/// existing `commandinfer:negotiated` source. Returns whether the config
/// changed. The re-read never changes `context_budget` or `max_model_len`.
pub(crate) fn resolve_pending_default_models(
    config: &mut Config,
    cancel: &dyn Fn() -> bool,
    state: &mut PendingModelResolution,
) -> anyhow::Result<bool> {
    if !will_resolve_pending_default_models(config, state) {
        return Ok(false);
    }
    let pending = pending_roles(config);
    let base_url = base_url(config)
        .expect("pending roles require an openai-compatible configuration")
        .to_string();
    match negotiate(config, cancel)? {
        Some(model) => {
            for role in pending {
                set_resolved_model(config, role, &model);
            }
            Ok(true)
        }
        None => {
            state.unchanged_base_url = Some(base_url);
            config.field_sources.cold_start.mark_renegotiation_settled();
            Ok(false)
        }
    }
}
