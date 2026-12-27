use std::path::Path;

use serde_json::Value;

use crate::config::Config;
use crate::minimal_loop::build_verifier::{BuildVerifierLifecycleObservation, BuildVerifierStatus};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BuildObservation {
    NotRun,
    Passed,
    Failed,
}

impl BuildObservation {
    pub(crate) fn ran(self) -> bool {
        !matches!(self, Self::NotRun)
    }
}

pub(crate) fn observe_build_for_config(
    config: &Config,
    contract_lifecycles: &[BuildVerifierLifecycleObservation],
) -> BuildObservation {
    observe_build(
        &config.profile,
        contract_lifecycles,
        config.eval_events_path.as_deref(),
    )
}

pub(crate) fn observe_build(
    profile: &str,
    contract_lifecycles: &[BuildVerifierLifecycleObservation],
    eval_events_path: Option<&Path>,
) -> BuildObservation {
    if let Some(lifecycle) = contract_lifecycles
        .iter()
        .rev()
        .find(|lifecycle| is_build_command(profile, &lifecycle.requirement.command))
    {
        return map_status(lifecycle.final_status);
    }
    observe_step_events(profile, eval_events_path)
}

fn observe_step_events(profile: &str, eval_events_path: Option<&Path>) -> BuildObservation {
    let Some(path) = eval_events_path else {
        return BuildObservation::NotRun;
    };
    let events = crate::eval_events::terminal_report::read_events(Some(path));
    let Some((index, event)) = events.iter().enumerate().rev().find(|(_, event)| {
        event.get("event").and_then(Value::as_str) == Some("dependency_build_lifecycle")
            && event
                .get("command")
                .and_then(Value::as_str)
                .is_some_and(|command| is_build_command(profile, command))
    }) else {
        return BuildObservation::NotRun;
    };
    let observation = event
        .get("final_status")
        .and_then(Value::as_str)
        .map_or(BuildObservation::NotRun, map_status_str);
    if observation == BuildObservation::Passed && source_changed_after(&events, index, event) {
        return BuildObservation::NotRun;
    }
    observation
}

fn source_changed_after(events: &[Value], build_index: usize, build_event: &Value) -> bool {
    let build_step = build_event
        .get("step_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    events
        .iter()
        .skip(build_index + 1)
        .any(|event| event_changes_source_after_build(event, build_step))
}

fn event_changes_source_after_build(event: &Value, build_step: &str) -> bool {
    let name = event.get("event").and_then(Value::as_str).unwrap_or("");
    if name == "tool_execute" {
        return event.get("status").and_then(Value::as_str) == Some("ok")
            && matches!(
                event.get("name").and_then(Value::as_str),
                Some("Write" | "Edit")
            );
    }
    let changed_paths = ["changed_paths", "repair_turn_changed_paths"]
        .iter()
        .any(|key| {
            event
                .get(*key)
                .and_then(Value::as_array)
                .is_some_and(|paths| !paths.is_empty())
        });
    if !changed_paths {
        return false;
    }
    if matches!(name, "plan_step_completed" | "plan_step_failed") {
        let step = event.get("step_id").and_then(Value::as_str).unwrap_or("");
        return step != build_step;
    }
    true
}

fn is_build_command(profile: &str, command: &str) -> bool {
    crate::planner::profile::is_production_build_command(Some(profile), command)
}

fn map_status(status: BuildVerifierStatus) -> BuildObservation {
    match status {
        BuildVerifierStatus::Passed => BuildObservation::Passed,
        BuildVerifierStatus::Failed => BuildObservation::Failed,
        BuildVerifierStatus::Blocked
        | BuildVerifierStatus::DependencyMissing
        | BuildVerifierStatus::PolicyRejected => BuildObservation::NotRun,
    }
}

fn map_status_str(status: &str) -> BuildObservation {
    match status {
        "passed" => BuildObservation::Passed,
        "failed" => BuildObservation::Failed,
        _ => BuildObservation::NotRun,
    }
}
