pub(crate) mod cli;
pub(crate) mod data;
mod declared;
pub(crate) mod ingest;
mod intent;
use crate::config::Config;
use crate::eval_events::{CompletionProjection, CompletionSnapshot};
use crate::planner::profile_admission::cap_assurance;

pub(crate) fn apply_config_completion_metadata(config: &Config, snapshot: &mut CompletionSnapshot) {
    if let Some(inference) = config.profile_inference {
        snapshot.profile_inferred = inference.profile.to_string();
        snapshot.profile_inference_source = inference.source.as_str().to_string();
    }
    if snapshot.profile.trim().is_empty() {
        snapshot.profile = config.profile.clone();
    }
    if snapshot.effective_profile.trim().is_empty() {
        snapshot.effective_profile = snapshot.profile.clone();
    }
    if snapshot.prompt_layout.trim().is_empty() {
        snapshot.prompt_layout = config.prompt_layout.as_str().to_string();
    }
    declared::apply_snapshot(config, snapshot);
    crate::planner::profile::apply_config_completion_snapshot(config, snapshot);
}

pub(crate) use cli::{apply_full_snapshot, apply_generic_snapshot};

pub(crate) fn apply_config_completion_projection(config: &Config, p: &mut CompletionProjection) {
    declared::apply_terminal_projection(config, p);
    crate::planner::profile::apply_config_completion_projection(config, p);
    let (level, reason) = (&mut p.assurance_level, &mut p.assurance_reason);
    cap_assurance(&p.effective_profile, level, reason);
    crate::planner::adjudication::lower_release_completion(
        matches!(p.command_completion.as_str(), "completed" | "partial"),
        &p.assurance_level,
        &mut p.release_quality_completion,
        &mut p.next_action,
    );
}
