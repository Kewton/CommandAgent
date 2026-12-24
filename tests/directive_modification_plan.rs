use std::path::Path;

use commandagent::planner::lint::lint_ultra_plan_report;
use commandagent::planner::plan::{PlanFileKind, validate_plan_file};
use commandagent::planner::ultra_plan::{
    UltraPhase, UltraPlan, parse_ultra_plan, render_ultra_plan,
};
use commandagent::tui::boundary_shell::directive;
use commandagent::tui::boundary_shell::directive_regression::{
    freeze_from_full, prepare_modification_continuation,
};

const PROFILE_PRESET_PHASE_IDS: &[&str] = &[
    "cli-scaffold",
    "cli-implementation",
    "cli-validation",
    "data-inspection",
    "data-cleaning",
    "data-aggregation",
    "data-reporting",
    "data-validation",
    "ingest-implement",
    "ingest-run",
    "ingest-structural-gate",
    "project-setup",
    "core-implementation",
    "contract-wiring",
    "build-verification",
];

fn contract_checks(profile: &str) -> Vec<String> {
    let checks: &[&str] = match profile {
        "python-cli" => &["C1", "C2", "C3", "C4"],
        "data" => &["E1", "E2", "E3", "E4"],
        "ingest" => &["N1", "N2", "N3", "N4", "N5"],
        "nextjs" => &[
            "build",
            "browser_route",
            "interaction_state",
            "T1_testimony",
        ],
        other => panic!("unexpected profile {other}"),
    };
    checks.iter().map(|check| (*check).to_string()).collect()
}

fn write_full_event(path: &Path, profile: &str) {
    let event = serde_json::json!({
        "event": "tui_command_stop",
        "ok": true,
        "status": "completed",
        "assurance_level": "full",
        "final_acceptance_status": "full_success",
        "effective_profile": profile,
        "profile": profile,
    });
    std::fs::write(path, format!("{event}\n")).unwrap();
}

#[test]
fn generated_modification_plan_passes_real_lint_and_validation_for_every_profile() {
    for profile in ["python-cli", "data", "ingest", "nextjs"] {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path();
        let events = workspace.join("events.jsonl");
        write_full_event(&events, profile);
        let freeze = freeze_from_full(
            &workspace.join("boundary-regression-freezes"),
            &events,
            "run-001",
            profile,
            "create",
            &contract_checks(profile),
        )
        .unwrap();
        let directive = directive::persist_for_gate(
            &workspace.join("boundary-directives"),
            "add a longest: line",
            "run-001",
            1,
            "gate_3",
            None,
            None,
        )
        .unwrap();
        let goal = format!("create a demo project for {profile}");
        let continuation =
            prepare_modification_continuation(workspace, &directive, freeze, &goal, None).unwrap();

        let text = std::fs::read_to_string(&continuation.plan_path).unwrap();
        let plan = parse_ultra_plan(&text).unwrap();
        assert_eq!(plan.goal, goal, "{profile}");
        assert_eq!(plan.profile, profile, "{profile}");
        assert_eq!(plan.phases.len(), 2, "{profile}");
        assert_eq!(plan.phases[0].id, "implement-fix", "{profile}");
        assert_eq!(plan.phases[1].id, "confirm-regressions", "{profile}");
        assert!(
            plan.phases
                .iter()
                .all(|phase| !PROFILE_PRESET_PHASE_IDS.contains(&phase.id.as_str())),
            "{profile} used a preset phase id: {:?}",
            plan.phases
                .iter()
                .map(|phase| phase.id.as_str())
                .collect::<Vec<_>>()
        );

        let report = lint_ultra_plan_report(&plan);
        assert!(report.is_pass(), "{profile}: {report:?}");
        let validation = validate_plan_file(&continuation.plan_path, workspace).unwrap();
        assert_eq!(validation.kind, PlanFileKind::Ultra, "{profile}");
    }
}

#[test]
fn one_phase_plan_from_a_person_or_a_model_is_still_rejected() {
    for profile in ["python-cli", "data", "ingest", "nextjs"] {
        let root = tempfile::tempdir().unwrap();
        let plan = UltraPlan {
            goal: "create a demo project".to_string(),
            profile: profile.to_string(),
            style: "default".to_string(),
            intent: "create".to_string(),
            phases: vec![UltraPhase {
                id: "implement-fix".to_string(),
                prompt: "Apply the change".to_string(),
            }],
        };
        let path = root.path().join("one-phase.yaml");
        std::fs::write(&path, render_ultra_plan(&plan)).unwrap();

        let report = lint_ultra_plan_report(&plan);
        assert!(!report.is_pass(), "{profile}: {report:?}");
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.message == "UltraPlan must have 2-8 phases"),
            "{profile}: {report:?}"
        );
        let error = validate_plan_file(&path, root.path()).unwrap_err();
        assert!(
            error.to_string().contains("UltraPlan must have 2-8 phases"),
            "{profile}: {error}"
        );
    }
}
