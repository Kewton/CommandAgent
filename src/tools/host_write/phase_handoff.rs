//! Wiring from the host-write refusal decision into phase handoffs.

use crate::config::Config;
use crate::planner::verify::VerificationReport;

pub(crate) fn prefix_verification_report_scope_refusal(
    config: &Config,
    report: &VerificationReport,
) -> VerificationReport {
    let prefix = |text: &str| {
        super::prefix_scope_refusal(
            &config.workspace_root,
            config.eval_events_path.as_deref(),
            text,
        )
    };
    let mut report = report.clone();
    report.dependency_missing = report
        .dependency_missing
        .iter()
        .map(|reason| prefix(reason))
        .collect();
    report.profile_failures = report
        .profile_failures
        .iter()
        .map(|reason| prefix(reason))
        .collect();
    for failure in &mut report.command_failures {
        failure.reason = prefix(&failure.reason);
    }
    for failure in &mut report.verifier_command_false_negatives {
        failure.reason = prefix(&failure.reason);
    }
    report
}

pub(crate) fn prefix_scope_refusal_handoff(
    config: &Config,
    raw_reason: &str,
    failure_evidence: &[String],
) -> (String, Vec<String>) {
    let prefixed_reason = if raw_reason.trim().is_empty() {
        raw_reason.to_string()
    } else {
        super::prefix_scope_refusal(
            &config.workspace_root,
            config.eval_events_path.as_deref(),
            raw_reason,
        )
    };
    let prefixed_evidence = if failure_evidence.is_empty() {
        vec![prefixed_reason.clone()]
    } else {
        failure_evidence
            .iter()
            .map(|line| {
                if prefixed_reason != raw_reason && line.contains(raw_reason) {
                    line.replacen(raw_reason, &prefixed_reason, 1)
                } else {
                    line.clone()
                }
            })
            .collect()
    };
    (prefixed_reason, prefixed_evidence)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use serde_json::json;

    fn config_for(root: &std::path::Path, events: &std::path::Path) -> Config {
        let mut config = Config::from_cli(crate::cli::Cli::parse_from([
            "commandagent",
            "--no-preset",
            "--cwd",
            root.to_str().unwrap(),
            "--state-dir",
            root.join("state").to_str().unwrap(),
            "--provider",
            "ollama",
            "--model",
            "m",
            "--planner-provider",
            "ollama",
            "--planner-model",
            "m",
            "--offline",
        ]))
        .unwrap();
        config.eval_events_path = Some(events.to_path_buf());
        config
    }

    #[test]
    fn directive_continuation_guide_does_not_inherit_earlier_refusal_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let events = root.join("events.jsonl");
        let lines = [
            json!({"event": "run_start"}),
            json!({
                "event": "host_write_suppressed",
                "operation": "write",
                "path": "src/app/one.tsx",
                "trigger": "scaffold",
                "allow_scope": "read",
            }),
            json!({"event": "loop_stop", "missing_paths": ["src/app/one.tsx"]}),
            json!({
                "event": "tui_command_stop",
                "status": "failed",
                "ok": false,
                "stop_reason": "phase phase-1 failed: missing scaffold paths: src/app/one.tsx",
            }),
            json!({"event": "human_directive_continuation_started"}),
        ];
        std::fs::write(
            &events,
            lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
                + "\n",
        )
        .unwrap();
        let config = config_for(&root, &events);
        let raw = "phase phase-2 failed: dependency_setup_missing: missing build";
        let (reason, evidence) = prefix_scope_refusal_handoff(&config, raw, &[]);
        assert_eq!(
            reason, raw,
            "continuation guide inherited the earlier prefix"
        );
        assert_eq!(evidence, vec![raw.to_string()]);
    }
}
