use std::path::Path;

use clap::Parser;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::super::{
    Config, FinalProbeValue, ProfileId, ProfileRuntime, ProfileRuntimeRegistry,
    ReleaseEvidenceKind, ReleaseEvidenceStatus, ReleaseGateSummary, RequiredChecks,
    RuntimeAcceptanceReport, browser_release_gate_from_value, classify_release_evidence_json,
    test_probe_value,
};
use crate::cli::Cli;
use crate::minimal_loop::interaction_probe;
use crate::planner::required_checks::{
    RequiredCheckObservation, resolve_required_intent, testimony_performed, unmet,
};
use crate::planner::runner::{
    ultra_final_acceptance_report, ultra_final_acceptance_report_with_cycle,
    verify_plan_final_contract,
};
use crate::planner::step_plan::{PlanStep, StepPlan};
use crate::planner::ultra_plan::{UltraPhase, UltraPlan};

fn config(root: &Path) -> Config {
    let mut config = Config::from_cli(Cli::parse_from(["commandagent", "--ux-demo"])).unwrap();
    config.workspace_root = root.to_path_buf();
    config.eval_events_path = Some(root.join("events.jsonl"));
    config.profile = crate::planner::profile_descriptor::NEXTJS_PROFILE_ID.to_string();
    config
}

fn write(root: &Path, relative: &str, content: &str) {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, content).unwrap();
}

fn passed_report() -> RuntimeAcceptanceReport {
    RuntimeAcceptanceReport {
        passed: true,
        primary_reason: "pass".to_string(),
        ..RuntimeAcceptanceReport::default()
    }
}

fn probe_pass() -> serde_json::Value {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/corpus/apps/issue1610-contract-added-checks/fixtures/probe-pass.json"
    )))
    .unwrap()
}

fn screen_only_value(interactive_elements: &[&str]) -> serde_json::Value {
    let mut screen = probe_pass();
    if let Some(object) = screen.as_object_mut() {
        for key in [
            "interaction_success",
            "interaction_performed",
            "input_event_observed",
            "start_transition",
            "start_control_found",
            "primary_start_transition",
            "primary_start_transition_missing",
            "input_state_evaluated_after_start",
            "input_state_change",
            "input_state_changed",
            "state_changed",
            "visible_state_changed",
            "probe_mode",
            "contract_hook_status",
            "contract_hooks",
            "action_hooks",
            "state_dimensions_changed",
            "restart_hook_reachable_after_start",
            "restart_hook_count_after_start",
            "recovery_transition",
            "recovery_transition_status",
            "recovery_control",
            "text_entry",
            "typed_token",
            "token_echoed",
            "token_echoed_after_reload",
            "text_input_state_change",
            "persistence_after_reload",
            "persistence_after_reload_reason",
            "persistence_changed_dimensions",
            "persistence_before_reload_marker",
            "persistence_after_reload_marker",
            "before_marker",
            "after_marker",
            "input_before_marker",
            "input_after_marker",
            "recovery_before_marker",
            "recovery_after_marker",
            "failure_kind",
            "has_canvas",
            "post_js_has_canvas",
            "post_js_canvas_count",
            "canvas_count",
            "interactive_control_count",
            "post_js_interactive_control_count",
            "surface_fit",
        ] {
            object.remove(key);
        }
        object.insert(
            "interactive_elements".to_string(),
            json!(interactive_elements),
        );
        object.insert(
            "steps".to_string(),
            json!([
                "warmup_navigation",
                "measured_navigation",
                "screen_rendered"
            ]),
        );
    }
    screen
}

fn screen_only_probe(interactive_elements: &[&str]) -> FinalProbeValue {
    test_probe_value(
        Some(probe_pass()),
        Some(screen_only_value(interactive_elements)),
        None,
        false,
    )
}

fn passing_probe() -> FinalProbeValue {
    test_probe_value(Some(probe_pass()), None, Some(probe_pass()), true)
}

fn browser_gate(
    cfg: &Config,
    checks: &RequiredChecks,
    probe: &FinalProbeValue,
) -> ReleaseGateSummary {
    browser_release_gate_from_value(cfg, false, checks, probe)
}

fn unavailable_probe() -> FinalProbeValue {
    FinalProbeValue::unavailable("browser_unavailable:dev_server_probe_disabled_in_tests")
}

#[test]
fn canvas_goal_with_ok_true_and_canvas_found_false_fails_release_gate() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let checks = RequiredChecks::new(["browser_route", "interaction_state"]);
    let interaction = serde_json::json!({
        "ok": true,
        "interaction_performed": true,
        "start_transition": true,
        "input_state_change": true,
        "state_changed": true,
        "canvas_found": false
    });
    let probe = test_probe_value(Some(probe_pass()), None, Some(interaction), true);
    let gate = browser_release_gate_from_value(&cfg, true, &checks, &probe);
    assert_eq!(gate.status, "failed", "{gate:?}");
    assert_eq!(
        gate.interaction_evidence_status,
        "failed:canvas_unavailable"
    );
    assert!(
        gate.reasons
            .iter()
            .any(|reason| reason == "browser_interaction_failed:canvas_unavailable"),
        "{gate:?}"
    );
}

#[test]
fn static_plain_screen_passes_with_screen_only_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let checks = RequiredChecks::new(["build", "browser_route", "T1_testimony"]);
    let probe = screen_only_probe(&[]);
    let gate = browser_gate(&cfg, &checks, &probe);
    assert_eq!(gate.status, "pass", "{gate:?}");
    assert_eq!(gate.browser_readiness_status, "passed");
    assert_eq!(gate.interaction_evidence_status, "not_applicable");
    assert!(gate.reasons.is_empty(), "{gate:?}");
}

#[test]
fn static_screen_with_interactive_elements_is_partial_naming_interaction() {
    for element in [
        "button",
        "canvas",
        "summary",
        "div[role=button]",
        "input",
        "select",
        "textarea",
        "div[contenteditable]",
        "div[data-anvil-action=primary]",
        "div[data-anvil-state]",
        "div[role=checkbox]",
        "div[role=switch]",
        "div[role=tab]",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(dir.path());
        let checks = RequiredChecks::new(["build", "browser_route", "T1_testimony"]);
        let probe = screen_only_probe(&[element]);
        let gate = browser_gate(&cfg, &checks, &probe);
        assert_eq!(gate.status, "partial", "{element}: {gate:?}");
        assert!(
            gate.reasons
                .contains(&"required_check_not_run:interaction_state".to_string()),
            "{element}: {gate:?}"
        );
    }
}

#[test]
fn static_screen_missing_evidence_names_browser_route_and_setup() {
    for availability in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        interaction_probe::write_test_availability_override(dir.path(), availability);
        let cfg = config(dir.path());
        let checks = RequiredChecks::new(["build", "browser_route", "T1_testimony"]);
        let probe = test_probe_value(Some(probe_pass()), None, None, false);
        let gate = browser_gate(&cfg, &checks, &probe);
        assert_eq!(gate.status, "partial", "{availability}: {gate:?}");
        assert!(
            gate.reasons
                .contains(&"required_check_not_run:browser_route".to_string()),
            "{availability}: {gate:?}"
        );
        assert!(
            gate.reasons
                .iter()
                .any(|reason| reason.contains("/setup-interaction-probe")),
            "{availability}: {gate:?}"
        );
    }
}

#[test]
fn static_screen_link_only_evidence_passes() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let checks = RequiredChecks::new(["build", "browser_route", "T1_testimony"]);
    let probe = screen_only_probe(&[]);
    let gate = browser_gate(&cfg, &checks, &probe);
    assert_eq!(gate.status, "pass", "{gate:?}");
    assert_eq!(gate.interaction_evidence_status, "not_applicable");
}

#[test]
fn static_screen_http_failure_fails_the_gate() {
    for (ok, status) in [(false, 500), (true, 404)] {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(dir.path());
        let checks = RequiredChecks::new(["build", "browser_route", "T1_testimony"]);
        let mut screen = probe_pass();
        screen["ok"] = json!(ok);
        screen["http_status"] = json!(status);
        screen["screen_rendered"] = json!(ok);
        screen["interactive_elements"] = json!([]);
        let probe = test_probe_value(Some(probe_pass()), Some(screen), None, false);
        let gate = browser_gate(&cfg, &checks, &probe);
        assert_eq!(gate.status, "failed", "{status}: {gate:?}");
        assert_ne!(
            gate.reasons,
            vec!["required_check_not_run:browser_route".to_string()]
        );
        assert!(
            gate.reasons
                .iter()
                .any(|reason| reason.starts_with("browser_route_failed:")),
            "{status}: {gate:?}"
        );
    }
}

#[test]
fn static_screen_render_failure_fails_the_gate() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let checks = RequiredChecks::new(["build", "browser_route", "T1_testimony"]);
    let mut screen = probe_pass();
    screen["ok"] = json!(false);
    screen["status"] = json!("failed");
    screen["screen_rendered"] = json!(false);
    screen["interactive_elements"] = json!([]);
    screen["failure_kind"] = json!("browser_route_not_rendered");
    let probe = test_probe_value(Some(probe_pass()), Some(screen), None, false);
    let gate = browser_gate(&cfg, &checks, &probe);
    assert_eq!(gate.status, "failed", "{gate:?}");
    assert!(
        gate.reasons
            .contains(&"browser_route_failed:browser_route_not_rendered".to_string()),
        "{gate:?}"
    );
}

#[test]
fn screen_only_evidence_is_never_read_or_classified_as_interaction_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let screen_only_value = screen_only_value(&[]);
    assert!(matches!(
        classify_release_evidence_json(ReleaseEvidenceKind::Interaction, &screen_only_value),
        ReleaseEvidenceStatus::Unavailable(_)
    ));
    let checks = RequiredChecks::new(["interaction_state"]);
    let probe = test_probe_value(Some(probe_pass()), Some(screen_only_value), None, false);
    let gate = browser_gate(&cfg, &checks, &probe);
    assert_eq!(gate.status, "partial", "{gate:?}");
    assert!(
        gate.interaction_evidence_status.starts_with("unavailable:"),
        "{gate:?}"
    );
}
#[test]
fn wordless_create_without_playwright_is_partial_naming_both_checks_and_setup() {
    let dir = tempfile::tempdir().unwrap();
    interaction_probe::write_test_availability_override(dir.path(), false);
    let cfg = config(dir.path());
    let runtime = ProfileRuntimeRegistry::resolve(&ProfileId::Nextjs);
    let checks = runtime.required_checks("create", "Create a calculator app");
    assert!(checks.browser_route());
    assert!(checks.interaction_state());
    let gate = super::super::create_required_checks::final_acceptance_release_gate_with_checks(
        &cfg,
        runtime,
        Some(&passed_report()),
        true,
        super::super::create_required_checks::AcceptanceGateInputs {
            signal_text: "Create a calculator app",
            required_capabilities: &[],
            required_checks: &checks,
            recovery_reason: None,
            probe: &unavailable_probe(),
        },
    );
    assert_eq!(gate.status, "partial", "{gate:?}");
    for expected in [
        "required_check_not_run:browser_route",
        "required_check_not_run:interaction_state",
    ] {
        assert!(
            gate.reasons.iter().any(|reason| reason == expected),
            "{expected}: {gate:?}"
        );
    }
    assert!(
        gate.reasons
            .iter()
            .any(|reason| reason.contains("/setup-interaction-probe")),
        "{gate:?}"
    );
}

#[test]
fn wordless_create_with_passing_evidence_passes() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let checks = RequiredChecks::new([
        "build",
        "browser_route",
        "interaction_state",
        "T1_testimony",
    ]);
    let probe = passing_probe();
    let gate = browser_gate(&cfg, &checks, &probe);
    assert_eq!(gate.status, "pass", "{gate:?}");
    assert_eq!(gate.browser_readiness_status, "passed");
    assert_eq!(gate.interaction_evidence_status, "passed");
}

#[test]
fn unmet_names_missing_checks_and_counts_t1_claims_absent_as_performed() {
    let required = RequiredChecks::new([
        "build",
        "browser_route",
        "interaction_state",
        "T1_testimony",
    ]);
    let observations = [
        RequiredCheckObservation::new("build", true, true),
        RequiredCheckObservation::new("browser_route", true, true),
        RequiredCheckObservation::new("interaction_state", true, true),
        RequiredCheckObservation::new("T1_testimony", true, testimony_performed("claims_absent")),
    ];
    assert!(unmet(&required, &observations).is_empty());
    let missing = unmet(
        &required,
        &[
            RequiredCheckObservation::new("build", true, true),
            RequiredCheckObservation::new("browser_route", true, true),
            RequiredCheckObservation::new("interaction_state", true, false),
            RequiredCheckObservation::new("T1_testimony", true, true),
        ],
    );
    assert_eq!(missing, vec!["required_check_not_run:interaction_state"]);
    assert!(testimony_performed("claims_absent"));
    assert!(testimony_performed("passed"));
    assert!(testimony_performed("pass"));
    assert!(!testimony_performed("not_run"));
}

#[test]
fn required_check_unmet_treats_t1_claims_absent_as_performed() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let runtime = ProfileRuntimeRegistry::resolve(&ProfileId::Nextjs);
    let checks = runtime.required_checks("create", "Create a calculator app");
    let probe = passing_probe();
    let gate = browser_gate(&cfg, &checks, &probe);
    assert_eq!(gate.status, "pass", "{gate:?}");
    let telemetry = super::super::create_required_checks::acceptance_gate_telemetry_with_checks(
        crate::planner::profile_descriptor::NEXTJS_PROFILE_ID,
        &checks,
        "Create a calculator app",
        &[],
        &[],
        &gate,
    );
    let unmet_reasons = super::super::create_required_checks::required_check_unmet(
        &checks,
        &telemetry,
        super::super::build_observation::BuildObservation::Passed,
        Some("claims_absent"),
    );
    assert!(unmet_reasons.is_empty(), "{unmet_reasons:?}");
    let missing_testimony = super::super::create_required_checks::required_check_unmet(
        &checks,
        &telemetry,
        super::super::build_observation::BuildObservation::Passed,
        None,
    );
    assert_eq!(
        missing_testimony,
        vec!["required_check_not_run:T1_testimony".to_string()]
    );
}

#[test]
fn recovery_intent_maps_to_original_intent_or_create_with_recorded_reason() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let missing = resolve_required_intent(&cfg, "recover");
    assert_eq!(missing.intent, "create");
    assert_eq!(
        missing.reason.as_deref(),
        Some("recovery_original_intent_unavailable:missing")
    );
    let runtime = ProfileRuntimeRegistry::resolve(&ProfileId::Nextjs);
    let (checks, reason, _) = super::super::create_required_checks::resolved_required_checks(
        &cfg,
        runtime,
        "recover",
        "Create a calculator app",
        &[],
        &[],
        &crate::planner::required_checks::ContractRequirement::None,
    );
    assert!(checks.browser_route() && checks.interaction_state());
    assert_eq!(
        reason.as_deref(),
        Some("recovery_original_intent_unavailable:missing")
    );

    write(
        dir.path(),
        ".commandagent/recovery-runtime/inspection-context.json",
        "{not json",
    );
    let broken = resolve_required_intent(&cfg, "recover");
    assert_eq!(broken.intent, "create");
    assert_eq!(
        broken.reason.as_deref(),
        Some("recovery_original_intent_unavailable:invalid_record")
    );

    let contract_path = dir.path().join("contract.json");
    write(
        dir.path(),
        "contract.json",
        r#"{"required_paths":[],"verify_commands":[]}"#,
    );
    let contract_bytes = std::fs::read(&contract_path).unwrap();
    let hash = format!("{:x}", Sha256::digest(&contract_bytes));
    let mut fix_cfg = config(dir.path());
    fix_cfg.completion_contract_path = Some(contract_path);
    write(
        dir.path(),
        ".commandagent/recovery-runtime/inspection-context.json",
        &serde_json::to_string(&json!({
            "version": 1,
            "original_intent": "fix",
            "original_goal": "Create a calculator app",
            "diagnostics": "",
            "contract_sha256": hash,
            "instruction": "",
            "read_paths": [],
            "scoped_reads": false,
            "read_ranges": []
        }))
        .unwrap(),
    );
    let fixed = resolve_required_intent(&fix_cfg, "recover");
    assert_eq!(fixed.intent, "fix");
    assert!(fixed.reason.is_none());
    let (fix_checks, fix_reason, _) =
        super::super::create_required_checks::resolved_required_checks(
            &fix_cfg,
            runtime,
            "recover",
            "Create a calculator app",
            &[],
            &[],
            &crate::planner::required_checks::ContractRequirement::None,
        );
    assert!(!fix_checks.browser_route());
    assert!(fix_reason.is_none());
}

#[test]
fn plan_phase_text_does_not_change_required_checks() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let runtime = ProfileRuntimeRegistry::resolve(&ProfileId::Nextjs);
    let static_plan = crate::planner::ultra_plan::UltraPlan {
        goal: "Create a static page".to_string(),
        profile: crate::planner::profile_descriptor::NEXTJS_PROFILE_ID.to_string(),
        style: "default".to_string(),
        intent: "create".to_string(),
        phases: vec![crate::planner::ultra_plan::UltraPhase {
            id: "final".to_string(),
            prompt: "Add a quiz form with a toggle, counter and timer".to_string(),
        }],
    };
    let (static_checks, _, _) =
        super::super::create_required_checks::resolved_required_checks_for_plan(
            &cfg,
            runtime,
            &static_plan,
            &[],
            &[],
            &crate::planner::required_checks::ContractRequirement::None,
        );
    assert!(static_checks.browser_route());
    assert!(!static_checks.interaction_state());

    let app_plan = crate::planner::ultra_plan::UltraPlan {
        goal: "Create a calculator app".to_string(),
        profile: crate::planner::profile_descriptor::NEXTJS_PROFILE_ID.to_string(),
        style: "default".to_string(),
        intent: "create".to_string(),
        phases: vec![crate::planner::ultra_plan::UltraPhase {
            id: "final".to_string(),
            prompt: "Only build a static page with no interactive elements".to_string(),
        }],
    };
    let (app_checks, _, _) =
        super::super::create_required_checks::resolved_required_checks_for_plan(
            &cfg,
            runtime,
            &app_plan,
            &[],
            &[],
            &crate::planner::required_checks::ContractRequirement::None,
        );
    assert!(app_checks.browser_route());
    assert!(app_checks.interaction_state());
}

#[test]
fn directive_or_auto_recovery_plan_intent_recover_resolves_original_intent() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let runtime = ProfileRuntimeRegistry::resolve(&ProfileId::Nextjs);
    let plan = crate::planner::ultra_plan::UltraPlan {
        goal: "Create a counter app".to_string(),
        profile: crate::planner::profile_descriptor::NEXTJS_PROFILE_ID.to_string(),
        style: "default".to_string(),
        intent: "recover".to_string(),
        phases: vec![crate::planner::ultra_plan::UltraPhase {
            id: "repair".to_string(),
            prompt: "repair".to_string(),
        }],
    };
    let (checks, reason, _) =
        super::super::create_required_checks::resolved_required_checks_for_plan(
            &cfg,
            runtime,
            &plan,
            &[],
            &[],
            &crate::planner::required_checks::ContractRequirement::None,
        );
    assert!(checks.browser_route() && checks.interaction_state());
    assert_eq!(
        reason.as_deref(),
        Some("recovery_original_intent_unavailable:missing")
    );
}

#[test]
fn screen_only_probe_writes_only_screen_evidence_and_normal_reader_rejects_it() {
    let screen_value = screen_only_value(&[]);
    let screen_dir = tempfile::tempdir().unwrap();
    interaction_probe::write_test_availability_override(screen_dir.path(), true);
    interaction_probe::write_test_result_override(screen_dir.path(), &screen_value);
    let run_dir = screen_dir.path().join("run");
    std::fs::create_dir_all(&run_dir).unwrap();
    let evidence_path = run_dir.join("browser-interaction.json");
    let outcome = crate::minimal_loop::interaction_probe::screen_only::with_active(true, || {
        interaction_probe::probe_browser_interaction_against_running_server_with_options(
            screen_dir.path(),
            3000,
            &run_dir,
            &evidence_path,
            std::time::Duration::from_secs(1),
            Default::default(),
        )
    });
    let observation = outcome.observation().expect("screen observation");
    assert!(observation.ok, "{observation:?}");
    assert!(run_dir.join("browser-screen.json").is_file());
    assert!(!evidence_path.exists());
    let written: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(run_dir.join("browser-screen.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(written["screen_rendered"], true);
    assert_eq!(written["interactive_elements"], json!([]));

    let normal_dir = tempfile::tempdir().unwrap();
    interaction_probe::write_test_availability_override(normal_dir.path(), true);
    interaction_probe::write_test_result_override(normal_dir.path(), &screen_value);
    let normal_run = normal_dir.path().join("run");
    std::fs::create_dir_all(&normal_run).unwrap();
    let normal_evidence = normal_run.join("browser-interaction.json");
    let outcome = interaction_probe::probe_browser_interaction_against_running_server_with_options(
        normal_dir.path(),
        3000,
        &normal_run,
        &normal_evidence,
        std::time::Duration::from_secs(1),
        Default::default(),
    );
    let observation = outcome.observation().expect("normal observation");
    assert!(!observation.ok, "{observation:?}");
}

#[test]
fn recovery_continuation_wordless_goal_starts_browser_checks() {
    let dir = tempfile::tempdir().unwrap();
    interaction_probe::write_test_availability_override(dir.path(), false);
    let cfg = config(dir.path());
    let runtime = ProfileRuntimeRegistry::resolve(&ProfileId::Nextjs);
    let (checks, reason, _) = super::super::create_required_checks::resolved_required_checks(
        &cfg,
        runtime,
        "recover",
        "Create a counter app",
        &[],
        &[],
        &crate::planner::required_checks::ContractRequirement::None,
    );
    assert!(checks.browser_route() && checks.interaction_state());
    let gate = super::super::create_required_checks::final_acceptance_release_gate_with_checks(
        &cfg,
        runtime,
        Some(&passed_report()),
        true,
        super::super::create_required_checks::AcceptanceGateInputs {
            signal_text: "Create a counter app",
            required_capabilities: &[],
            required_checks: &checks,
            recovery_reason: reason.as_deref(),
            probe: &unavailable_probe(),
        },
    );
    assert_eq!(gate.status, "partial", "{gate:?}");
    assert!(
        gate.reasons
            .iter()
            .any(|reason| reason == "required_check_not_run:browser_route"),
        "{gate:?}"
    );
    assert!(
        gate.reasons
            .iter()
            .any(|reason| reason == "required_check_not_run:interaction_state"),
        "{gate:?}"
    );
    assert!(
        gate.reasons
            .iter()
            .any(|reason| reason == "recovery_original_intent_unavailable:missing"),
        "{gate:?}"
    );
}

#[cfg(unix)]
static FAKE_PROBE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(unix)]
fn fake_probe_guard() -> impl Sized {
    crate::tools::os_sandbox::sandbox_then_lock(&FAKE_PROBE_LOCK)
}

#[cfg(unix)]
fn write_fake_probe_workspace(root: &Path, port: u16, page: &str) {
    std::fs::create_dir_all(root.join(".anvil/evidence")).unwrap();
    std::fs::write(root.join(".anvil/evidence/dev-server-test-transport"), "1").unwrap();
    std::fs::write(root.join(".anvil/enable-dev-server-probe-tests"), "1").unwrap();
    write(
        root,
        "package.json",
        &format!(
            r#"{{"scripts":{{"dev":"next dev -p {port}","build":"next build"}},"dependencies":{{"next":"^14.2.0","react":"^18.3.0","react-dom":"^18.3.0"}}}}"#
        ),
    );
    write(root, "src/app/page.tsx", page);
    let bin = root.join("node_modules/.bin");
    std::fs::create_dir_all(&bin).unwrap();
    let exe = std::env::current_exe().unwrap().display().to_string();
    let quoted = format!("'{}'", exe.replace('\'', "'\\''"));
    let script = format!(
        "#!/bin/sh\n\
if [ \"$1\" = \"run\" ] && [ \"$2\" = \"build\" ]; then\n\
  echo \"fake build ok\"\n\
  exit 0\n\
fi\n\
if [ \"$1\" = \"run\" ] && [ \"$2\" = \"dev\" ]; then\n\
  COMMANDAGENT_FAKE_DEV_SERVER_CHILD=1 COMMANDAGENT_FAKE_DEV_SERVER_GRANDCHILD=0 exec {quoted} --ignored --exact planner::runner::tests::fake_dev_server_package_manager_child --nocapture\n\
fi\n\
echo \"unexpected fake npm args: $*\" >&2\n\
exit 2\n"
    );
    let npm = bin.join("npm");
    let next = bin.join("next");
    crate::exec_fixture::stage(&npm, Some(&script), "755");
    crate::exec_fixture::stage(&next, Some("#!/bin/sh\nexit 0\n"), "755");
}

#[test]
#[cfg(unix)]
fn wordless_nextjs_create_starts_browser_probe_with_fake_evidence() {
    let _probe_guard = fake_probe_guard();
    let dir = tempfile::tempdir().unwrap();
    let events = dir.path().join(".anvil/runs/wordless/events.jsonl");
    write_fake_probe_workspace(
        dir.path(),
        3011,
        "export default function Page(){return <main>App</main>;}\n",
    );
    interaction_probe::write_test_availability_override(dir.path(), true);
    interaction_probe::write_test_result_override(
        dir.path(),
        &json!({
            "ok": true,
            "status": "passed",
            "probe_mode": "contract",
            "contract_hook_status": "usable",
            "action_hooks": ["primary", "restart"],
            "state_dimensions_changed": ["playerX", "score"],
            "restart_hook_reachable_after_start": true,
            "restart_hook_count_after_start": 1,
            "interaction_success": true,
            "interaction_performed": true,
            "input_event_observed": true,
            "start_transition": true,
            "input_state_evaluated_after_start": true,
            "input_state_change": true,
            "state_changed": true,
            "visible_state_changed": true,
            "steps": ["surface_visible", "start_transition", "control_input_dispatched", "input_state_evaluated_after_start", "input_state_change", "recovery_transition"],
            "before_marker": "screen=menu score=0",
            "after_marker": "screen=playing score=0",
            "input_before_marker": "player=20 score=0",
            "input_after_marker": "player=15 score=1",
            "recovery_transition": true,
            "recovery_transition_status": "observed",
            "duration_ms": 19
        }),
    );
    let mut cfg = config(dir.path());
    cfg.eval_events_path = Some(events);
    let runtime = ProfileRuntimeRegistry::resolve(&ProfileId::Nextjs);
    let goal = "Create a calculator app on port 3011";
    let checks = runtime.required_checks("create", goal);
    let probe = super::super::run_plan_final_browser_probe(
        &cfg,
        runtime,
        goal,
        &checks,
        &[],
        Some(&passed_report()),
    );
    let gate = super::super::create_required_checks::final_acceptance_release_gate_with_checks(
        &cfg,
        runtime,
        Some(&passed_report()),
        true,
        super::super::create_required_checks::AcceptanceGateInputs {
            signal_text: goal,
            required_capabilities: &[],
            required_checks: &checks,
            recovery_reason: None,
            probe: &probe,
        },
    );
    assert_eq!(gate.status, "pass", "{gate:?}");
    assert_eq!(gate.browser_readiness_status, "passed", "{gate:?}");
    assert_eq!(gate.interaction_evidence_status, "passed", "{gate:?}");
    let readiness = super::super::nextjs_dev_route_evidence_path(&cfg);
    assert!(readiness.is_file());
    assert!(
        readiness
            .with_file_name("browser-interaction.json")
            .is_file()
    );
}

#[test]
fn static_goal_profile_checks_pass_with_screen_only_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let runtime = ProfileRuntimeRegistry::resolve(&ProfileId::Nextjs);
    let checks = runtime.required_checks("create", "Create a static page");
    let probe = screen_only_probe(&[]);
    let gate = super::super::create_required_checks::final_acceptance_release_gate_with_checks(
        &cfg,
        runtime,
        Some(&passed_report()),
        true,
        super::super::create_required_checks::AcceptanceGateInputs {
            signal_text: "Create a static page",
            required_capabilities: &[],
            required_checks: &checks,
            recovery_reason: None,
            probe: &probe,
        },
    );
    assert_eq!(gate.status, "pass", "{gate:?}");
    assert_eq!(gate.browser_readiness_status, "passed");
    assert_eq!(gate.interaction_evidence_status, "not_applicable");
}

#[test]
fn clear_final_acceptance_browser_probe_evidence_removes_stale_screen_evidence() {
    // The old "delete everything" expectation existed so stale evidence could
    // not pass; reading nothing from root/.anvil now gives that guarantee
    // without deleting user files. Keep workspace-root and .anvil files
    // byte-identical, and prove their contract-mode pass content does not
    // affect status, reasons or assurance at all.
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "src/app/page.tsx",
        "export default function Page(){return <main>App</main>;}\n",
    );
    write(
        dir.path(),
        "package.json",
        r#"{"scripts":{"build":"next build","dev":"next dev"},"dependencies":{"next":"^14.2.0"}}"#,
    );
    let plan = crate::planner::ultra_plan::UltraPlan {
        goal: "Create an interactive calculator app".to_string(),
        profile: crate::planner::profile_descriptor::NEXTJS_PROFILE_ID.to_string(),
        style: "default".to_string(),
        intent: "create".to_string(),
        phases: Vec::new(),
    };
    let mut baseline_cfg = config(dir.path());
    baseline_cfg.eval_events_path = Some(dir.path().join("events-baseline.jsonl"));
    super::super::ultra_final_acceptance_report_inner(&plan, &baseline_cfg, 0).unwrap();
    let baseline = final_event_fields(&dir.path().join("events-baseline.jsonl"));

    let pass = probe_pass();
    let pass_text = serde_json::to_string_pretty(&pass).unwrap();
    assert!(
        matches!(
            classify_release_evidence_json(ReleaseEvidenceKind::Interaction, &pass),
            ReleaseEvidenceStatus::Passed
        ),
        "the seeded content must be a contract-mode pass"
    );
    let mut seeded = Vec::new();
    for relative in [
        "browser-readiness.json",
        "browser-interaction.json",
        "browser-screen.json",
        "interaction.json",
        "interaction-evidence.json",
        ".anvil/evidence/browser-readiness.json",
        ".anvil/evidence/browser-interaction.json",
        ".anvil/evidence/browser-screen.json",
        ".anvil/evidence/interaction.json",
        ".anvil/browser-screen.json",
        ".anvil/runs/earlier/browser-readiness.json",
        ".anvil/runs/earlier/browser-screen.json",
    ] {
        write(dir.path(), relative, &pass_text);
        seeded.push(relative.to_string());
    }
    let before = snapshot_files(dir.path(), &seeded);
    let cfg = config(dir.path());
    write(
        dir.path(),
        ".commandagent/evidence/browser-screen.json",
        &pass_text,
    );
    super::super::clear_final_acceptance_browser_probe_evidence(&cfg);
    assert!(
        !dir.path()
            .join(".commandagent/evidence/browser-screen.json")
            .exists(),
        "our own .commandagent/evidence record is cleared"
    );
    assert_eq!(
        before,
        snapshot_files(dir.path(), &seeded),
        "root and .anvil files stay byte-identical after clearing"
    );

    let mut seeded_cfg = config(dir.path());
    seeded_cfg.eval_events_path = Some(dir.path().join("events-seeded.jsonl"));
    super::super::ultra_final_acceptance_report_inner(&plan, &seeded_cfg, 0).unwrap();
    assert_eq!(
        before,
        snapshot_files(dir.path(), &seeded),
        "root and .anvil files stay byte-identical after a run"
    );
    let after = final_event_fields(&dir.path().join("events-seeded.jsonl"));
    assert_eq!(
        baseline, after,
        "contract-mode pass files at root/.anvil do not affect status, reasons or assurance"
    );
}

fn snapshot_files(root: &Path, relatives: &[String]) -> Vec<(String, Vec<u8>)> {
    relatives
        .iter()
        .map(|relative| {
            (
                relative.clone(),
                std::fs::read(root.join(relative)).unwrap_or_default(),
            )
        })
        .collect()
}

fn latest_event_value(path: &Path, name: &str) -> serde_json::Value {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .rfind(|value: &serde_json::Value| value["event"] == name)
        .unwrap_or_else(|| panic!("missing event {name} in {}", path.display()))
}

fn final_event_fields(path: &Path) -> (String, Vec<String>, String, String, String) {
    let events = std::fs::read_to_string(path).unwrap_or_default();
    let event = events
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|value| value["event"] == "ultra_final_acceptance")
        .unwrap_or_else(|| panic!("ultra_final_acceptance event missing in {events}"));
    (
        event["final_acceptance_status"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        event["release_gate_reasons"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|value| value.as_str().map(str::to_string))
            .collect(),
        event["assurance_level"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        event["assurance_reason"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        event["release_gate_status"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
    )
}
#[test]
fn static_screen_unreadable_missing_key_or_wrong_type_is_partial_naming_browser_route() {
    let mut missing_key = screen_only_value(&[]);
    missing_key
        .as_object_mut()
        .unwrap()
        .remove("interactive_elements");
    let mut wrong_type = screen_only_value(&[]);
    wrong_type["interactive_elements"] = json!("button");
    let mut wrong_item_type = screen_only_value(&[]);
    wrong_item_type["interactive_elements"] = json!(["button", 1]);
    let unavailable = json!({
        "ok": false,
        "status": "unavailable",
        "screen_rendered": false,
        "failure_kind": "browser_screen_evidence_unreadable"
    });
    let cases: Vec<(&str, Option<serde_json::Value>)> = vec![
        ("missing_key", Some(missing_key)),
        ("wrong_type", Some(wrong_type)),
        ("wrong_item_type", Some(wrong_item_type)),
        ("invalid_json", Some(unavailable.clone())),
        ("unreadable_utf8", Some(unavailable)),
        ("missing_file", None),
    ];
    for (label, screen) in cases {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(dir.path());
        assert!(
            screen.as_ref().is_none_or(|value| {
                interaction_probe::screen_only::interactive_elements(value).is_none()
            }),
            "{label}"
        );
        let checks = RequiredChecks::new(["build", "browser_route", "T1_testimony"]);
        let probe = test_probe_value(Some(probe_pass()), screen, None, false);
        let gate = browser_gate(&cfg, &checks, &probe);
        assert_eq!(gate.status, "partial", "{label}: {gate:?}");
        assert!(
            gate.reasons
                .contains(&"required_check_not_run:browser_route".to_string()),
            "{label}: {gate:?}"
        );
    }
}
#[test]
fn unverified_screen_check_evidence_is_partial_naming_browser_route() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let mut screen = screen_only_value(&[]);
    screen["ok"] = json!(false);
    screen["status"] = json!("unavailable");
    screen["screen_rendered"] = json!(true);
    screen["steps"] = json!(["screen_check_unverified"]);
    screen["failure_kind"] = json!("screen_check_unverified");
    screen["remediation"] = json!("not verified because network activity did not finish");
    let checks = RequiredChecks::new(["build", "browser_route", "T1_testimony"]);
    let probe = test_probe_value(Some(probe_pass()), Some(screen), None, false);
    let gate = browser_gate(&cfg, &checks, &probe);
    assert_eq!(gate.status, "partial", "{gate:?}");
    assert!(
        gate.reasons
            .contains(&"required_check_not_run:browser_route".to_string()),
        "{gate:?}"
    );
    assert!(
        gate.reasons
            .contains(&"not verified because network activity did not finish".to_string()),
        "{gate:?}"
    );
}
#[test]
fn f17a6a5e_comparison_only_reduces_the_static_shape_phase_words_exception() {
    let scenarios = [
        ("create", "create", None),
        ("fix", "fix", None),
        ("recover-origin-create", "recover", Some("create")),
        ("recover-origin-fix", "recover", Some("fix")),
        ("recover-missing", "recover", Some("missing")),
        ("recover-broken", "recover", Some("broken")),
    ];
    let phase_words = [
        "",
        "Verify in the browser",
        "Draw on a canvas",
        "Create a game",
        "Add a save action",
    ];
    let runtime = ProfileRuntimeRegistry::resolve(&ProfileId::Nextjs);
    let mut reductions = Vec::new();
    for (label, raw_intent, origin) in scenarios {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "contract.json",
            r#"{"required_paths":[],"verify_commands":[]}"#,
        );
        let mut cfg = config(dir.path());
        for static_request in [true, false] {
            let goal = if static_request {
                "Create a static page"
            } else {
                "Create a calculator app"
            };
            for contract_interaction in [false, true] {
                for promotion_carryover in [false, true] {
                    if contract_interaction {
                        write(
                            dir.path(),
                            "contract.json",
                            r#"{"required_paths":[],"verify_commands":[],"required_capabilities":["stateful_interaction"]}"#,
                        );
                        cfg.completion_contract_path = Some(dir.path().join("contract.json"));
                    } else {
                        write(
                            dir.path(),
                            "contract.json",
                            r#"{"required_paths":[],"verify_commands":[]}"#,
                        );
                        cfg.completion_contract_path = None;
                    }
                    match origin {
                        Some("create" | "fix") => write_inspection_record(
                            dir.path(),
                            if origin == Some("create") {
                                "create"
                            } else {
                                "fix"
                            },
                        ),
                        Some("broken") => write(
                            dir.path(),
                            ".commandagent/recovery-runtime/inspection-context.json",
                            "{not json",
                        ),
                        Some("missing") => {
                            let path = dir
                                .path()
                                .join(".commandagent/recovery-runtime/inspection-context.json");
                            let _ = std::fs::remove_file(path);
                        }
                        _ => {}
                    }
                    let resolved_intent = resolve_required_intent(&cfg, raw_intent).intent;
                    for phase in phase_words {
                        let signal = signal_text(goal, phase);
                        let mut merged_capabilities = runtime.required_capabilities(goal);
                        if contract_interaction {
                            merged_capabilities.push("stateful_interaction".to_string());
                        }
                        if promotion_carryover {
                            merged_capabilities.push("stateful_interaction".to_string());
                        }
                        merged_capabilities.sort();
                        merged_capabilities.dedup();
                        let contract = if contract_interaction {
                            crate::planner::required_checks::ContractRequirement::Known {
                                capabilities: vec!["stateful_interaction".to_string()],
                                evidence: Vec::new(),
                            }
                        } else {
                            crate::planner::required_checks::ContractRequirement::None
                        };
                        let merged_evidence = runtime.required_evidence(goal, &merged_capabilities);
                        let (checks, reason, added) =
                            super::super::create_required_checks::resolved_required_checks(
                                &cfg,
                                runtime,
                                raw_intent,
                                goal,
                                &merged_capabilities,
                                &merged_evidence,
                                &contract,
                            );
                        let expected_added =
                            resolved_intent == "create" && static_request && contract_interaction;
                        assert_eq!(
                            added.contains(&"interaction_state".to_string()),
                            expected_added,
                            "{label} static={static_request} contract={contract_interaction} promotion={promotion_carryover} phase={phase:?} checks={checks:?} added={added:?}"
                        );
                        let gate =
                            super::super::create_required_checks::final_acceptance_release_gate_with_checks(
                                &cfg,
                                runtime,
                                Some(&passed_report()),
                                true,
                                super::super::create_required_checks::AcceptanceGateInputs {
                                    signal_text: &signal,
                                    required_capabilities: &merged_capabilities,
                                    required_checks: &checks,
                                    recovery_reason: reason.as_deref(),
                                    probe: &unavailable_probe(),
                                },
                            );
                        let new_browser = gate
                            .reasons
                            .iter()
                            .any(|reason| reason == "required_check_not_run:browser_route");
                        let new_interaction = gate
                            .reasons
                            .iter()
                            .any(|reason| reason == "required_check_not_run:interaction_state");
                        let (old_browser, old_interaction) =
                            f17a6a5e_rule(runtime, &signal, &merged_capabilities);
                        let browser_reduced = old_browser && !new_browser;
                        let interaction_reduced = old_interaction && !new_interaction;
                        let reduced = browser_reduced || interaction_reduced;
                        let exception = resolved_intent == "create"
                            && static_request
                            && !phase.is_empty()
                            && !contract_interaction
                            && !promotion_carryover
                            && old_browser;
                        assert_eq!(
                            reduced, exception,
                            "{label} static={static_request} contract={contract_interaction} promotion={promotion_carryover} phase={phase:?} old=({old_browser},{old_interaction}) new=({new_browser},{new_interaction}) gate={gate:?} checks={checks:?}"
                        );
                        if reduced {
                            reductions.push((
                                label,
                                static_request,
                                contract_interaction,
                                promotion_carryover,
                                phase,
                            ));
                        }
                    }
                }
            }
        }
    }
    assert!(
        reductions.iter().all(
            |(_, static_request, contract, promotion, phase)| *static_request
                && !*contract
                && !*promotion
                && *phase != "Add a save action"
        ),
        "unexpected reduction: {reductions:?}"
    );
    assert!(
        reductions
            .iter()
            .any(|(_, _, _, _, phase)| *phase == "Verify in the browser"),
        "the named static-shape phase-words exception must appear: {reductions:?}"
    );
}

fn f17a6a5e_rule(
    runtime: &dyn ProfileRuntime,
    signal_text: &str,
    capabilities: &[String],
) -> (bool, bool) {
    let required = runtime.browser_release_gate_profile()
        && (capabilities.iter().any(|capability| {
            matches!(
                capability.as_str(),
                "stateful_interaction"
                    | "player_control"
                    | "user_input_or_action"
                    | "visible_state_change"
                    | "persistence"
                    | "adversary_or_challenge"
                    | "progression_or_score"
                    | "failure_or_collision_rule"
            )
        }) || f17a6a5e_browser_probe_token(signal_text));
    (required, required)
}

fn f17a6a5e_browser_probe_token(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let contains = |tokens: &[&str]| {
        tokens.iter().any(|token| {
            if token.chars().any(|ch| ch.is_ascii_alphabetic()) {
                lower.contains(&token.to_ascii_lowercase())
            } else {
                text.contains(token)
            }
        })
    };
    const BROWSER: &[&str] = &["interactive", "keyboard", "browser", "操作", "入力"];
    const GAME: &[&str] = &[
        "game",
        "playable",
        "player",
        "enemy",
        "enemies",
        "adversary",
        "opponent",
        "obstacle",
        "collision",
        "bullet",
        "lives",
        "game over",
        "ゲーム",
        "シューティング",
    ];
    const CANVAS: &[&str] = &["canvas", "キャンバス", "カンバス"];
    contains(BROWSER) || contains(GAME) || contains(CANVAS)
}

#[test]
fn contract_interaction_evidence_adds_interaction_state_on_table_and_gate() {
    for evidence in [
        "browser_interaction",
        "playable_ui",
        "interactive_ui_source_evidence",
        "visible_interactive_surface_evidence",
        "user_input_handler_evidence",
        "stateful_update_evidence",
        "non_static_screen_evidence",
        "persistence_evidence",
        "challenge_or_adversary_evidence",
        "score_or_progression_evidence",
        "failure_or_collision_evidence",
    ] {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "contract.json",
            &serde_json::to_string(&json!({
                "required_paths": [],
                "verify_commands": [],
                "required_evidence": [evidence],
            }))
            .unwrap(),
        );
        let mut cfg = config(dir.path());
        cfg.completion_contract_path = Some(dir.path().join("contract.json"));
        let runtime = ProfileRuntimeRegistry::resolve(&ProfileId::Nextjs);
        let contract = crate::planner::required_checks::ContractRequirement::from_config(&cfg);
        let goal = "Create a static page";
        let merged_capabilities = runtime.required_capabilities(goal);
        let merged_evidence = vec![evidence.to_string()];
        let (checks, _, added) = super::super::create_required_checks::resolved_required_checks(
            &cfg,
            runtime,
            "create",
            goal,
            &merged_capabilities,
            &merged_evidence,
            &contract,
        );
        assert!(checks.interaction_state(), "{evidence}: {checks:?}");
        assert_eq!(added, vec!["interaction_state".to_string()], "{evidence}");
        let gate = super::super::create_required_checks::final_acceptance_release_gate_with_checks(
            &cfg,
            runtime,
            Some(&passed_report()),
            true,
            super::super::create_required_checks::AcceptanceGateInputs {
                signal_text: goal,
                required_capabilities: &merged_capabilities,
                required_checks: &checks,
                recovery_reason: None,
                probe: &unavailable_probe(),
            },
        );
        assert!(
            gate.reasons
                .iter()
                .any(|reason| reason == "required_check_not_run:interaction_state"),
            "{evidence}: {gate:?}"
        );
    }
}

#[test]
fn promotion_carryover_adds_interaction_state_without_contract_reason() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let runtime = ProfileRuntimeRegistry::resolve(&ProfileId::Nextjs);
    let objective = "Create a static page";
    let capabilities = vec!["stateful_interaction".to_string()];
    let (checks, _, added) = super::super::create_required_checks::resolved_required_checks(
        &cfg,
        runtime,
        "create",
        objective,
        &capabilities,
        &[],
        &crate::planner::required_checks::ContractRequirement::None,
    );
    assert!(checks.interaction_state());
    assert!(added.is_empty(), "{added:?}");
}

#[test]
fn generated_contract_does_not_claim_added_checks() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let runtime = ProfileRuntimeRegistry::resolve(&ProfileId::Nextjs);
    let capabilities = vec!["stateful_interaction".to_string()];
    let contract = crate::planner::required_checks::ContractRequirement::from_bound_contract(
        &crate::minimal_loop::completion::CompletionContract {
            protected_paths: Vec::new(),
            required_paths: Vec::new(),
            verify_commands: Vec::new(),
            fix_reproducer_command: None,
            profile: Some(crate::planner::profile_descriptor::NEXTJS_PROFILE_ID.to_string()),
            goal: None,
            required_capabilities: capabilities.clone(),
            deterministic_oracles: Vec::new(),
            required_evidence: Vec::new(),
            evidence_hint_tokens: Vec::new(),
            required_obligations: Vec::new(),
            deferred_verify_requirements: Vec::new(),
            verify_repair_cap: 2,
        },
        true,
    );
    let (checks, _, added) = super::super::create_required_checks::resolved_required_checks(
        &cfg,
        runtime,
        "create",
        "Create a static page",
        &capabilities,
        &[],
        &contract,
    );
    assert!(checks.interaction_state());
    assert!(added.is_empty(), "{added:?}");
}

#[test]
fn every_profile_with_build_requirement_has_a_production_build_in_preferred_verify() {
    let dir = tempfile::tempdir().unwrap();
    for id in ProfileRuntimeRegistry::registered() {
        let runtime = ProfileRuntimeRegistry::resolve(&id);
        let name = id.as_str();
        let checks = runtime.required_checks("create", "Create a calculator app");
        if !checks.build() {
            continue;
        }
        let preferred = runtime
            .quality_expectations(dir.path(), "Create a calculator app")
            .preferred_verify;
        assert!(
            preferred.iter().any(|command| {
                crate::planner::profile::is_production_build_command(Some(name), command)
            }),
            "{name}: {preferred:?}"
        );
    }
}

fn card_identity_with_requirement(
    root: &Path,
    requirement: crate::planner::required_checks::ContractRequirement,
    goal: &str,
) -> crate::tui::boundary_shell::confirmation::ConfirmationIdentity {
    let candidate = crate::tui::boundary_shell::route::RouteCandidate {
        profile: ProfileId::Nextjs,
        intent: crate::planner::adjudication::contract::IntentId::Create,
        family: crate::tui::boundary_shell::family_catalog::TaskFamilyId::Unknown,
        bases: vec![crate::tui::boundary_shell::route::RouteBasis {
            rule: "fixture",
            observation: "fixture".to_string(),
        }],
        contract_ref: "docs/nextjs-profile-contract.md",
    };
    let band = crate::tui::boundary_shell::band_catalog::BandValue {
        profile: crate::planner::profile_descriptor::NEXTJS_PROFILE_ID,
        intent: crate::planner::adjudication::contract::IntentId::Create,
        family: crate::tui::boundary_shell::family_catalog::TaskFamilyId::Unknown,
        full: 0,
        denominator: 0,
        display_rate: "未計測",
        arm: "未計測",
        measurement: "未計測",
        source: "未計測",
        full_meaning: "fixture full meaning",
    };
    let mut identity = crate::tui::boundary_shell::confirmation::ConfirmationIdentity::new(
        "Create a static page".to_string(),
        root,
        &candidate,
        &band,
        crate::tui::boundary_shell::confirmation::ExecutionPins {
            planner_provider: "ollama".to_string(),
            planner_model: "planner".to_string(),
            executor_provider: "ollama".to_string(),
            executor_model: "executor".to_string(),
            preset: "profile".to_string(),
            think: None,
            openai_compatible_base_url: None,
            openai_compatible_context_budget: None,
        },
        crate::tui::boundary_shell::confirmation::PackSelection::None,
    )
    .unwrap();
    identity.apply_card_contract_context(Some(
        &crate::tui::boundary_shell::GateOneContractContext {
            requirement: requirement.clone(),
            goal: goal.to_string(),
        },
    ));
    let base = crate::planner::required_checks::RequiredChecks::new(
        crate::planner::required_checks::required_checks_for(
            crate::planner::profile_descriptor::NEXTJS_PROFILE_ID,
            "create",
            goal,
        ),
    );
    let (capabilities, evidence): (&[String], &[String]) = match &requirement {
        crate::planner::required_checks::ContractRequirement::Known {
            capabilities,
            evidence,
        } => (capabilities, evidence),
        _ => (&[], &[]),
    };
    let (verdict, _) = crate::planner::required_checks::resolve_required_checks_with_contract(
        base,
        capabilities,
        evidence,
        &requirement,
    );
    assert_eq!(identity.contract_checks, verdict.into_ids());
    identity
}

fn env_contract_requirement_body() {
    let cfg = config(Path::new(env!("CARGO_MANIFEST_DIR")));
    let requirement = crate::planner::required_checks::ContractRequirement::from_config(&cfg);
    match &requirement {
        crate::planner::required_checks::ContractRequirement::Known { capabilities, .. } => {
            assert_eq!(capabilities, &vec!["stateful_interaction".to_string()])
        }
        other => panic!("expected env contract, got {other:?}"),
    }
    let dir = tempfile::tempdir().unwrap();
    let identity = card_identity_with_requirement(dir.path(), requirement, "Create a static page");
    assert!(
        identity
            .contract_checks
            .iter()
            .any(|check| check == "interaction_state")
    );
}

fn flag_contract_requirement_body() {
    let dir = tempfile::tempdir().unwrap();
    let flag = dir.path().join("flag-contract.json");
    write(
        dir.path(),
        "flag-contract.json",
        r#"{"required_paths":[],"verify_commands":[],"required_capabilities":["user_input_or_action"]}"#,
    );
    let mut cfg = config(dir.path());
    cfg.completion_contract_path = Some(flag);
    let loaded = crate::minimal_loop::completion::CompletionContract::load_for_config(&cfg)
        .unwrap()
        .unwrap();
    assert_eq!(
        loaded.required_capabilities,
        vec!["user_input_or_action".to_string()]
    );
    let requirement = crate::planner::required_checks::ContractRequirement::from_config(&cfg);
    match &requirement {
        crate::planner::required_checks::ContractRequirement::Known { capabilities, .. } => {
            assert_eq!(capabilities, &vec!["user_input_or_action".to_string()])
        }
        other => panic!("expected flag contract, got {other:?}"),
    }
    let identity = card_identity_with_requirement(dir.path(), requirement, "Create a static page");
    assert!(
        identity
            .contract_checks
            .iter()
            .any(|check| check == "interaction_state")
    );
}

#[test]
fn contract_requirement_reads_the_env_loader_without_a_flag() {
    let scratch =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("target/scratch/issue1610-env-contract.json");
    if let Some(parent) = scratch.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(
        &scratch,
        r#"{"required_paths":[],"verify_commands":[],"required_capabilities":["stateful_interaction"]}"#,
    )
    .unwrap();
    let scratch_text = scratch.to_string_lossy().to_string();
    crate::cli_pack::tests::own_process::run_with_env(
        "planner::runner::adjudication_create::testimony_partial_tests::required_checks_tests::contract_requirement_reads_the_env_loader_without_a_flag",
        env_contract_requirement_body,
        &[("COMMANDAGENT_COMPLETION_CONTRACT", &scratch_text)],
        &[],
    );
    let _ = std::fs::remove_file(&scratch);
}
#[test]
fn p2_only_reduction_static_shape_with_phase_words_interactive_screen_is_partial() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let checks = RequiredChecks::new(["build", "browser_route", "T1_testimony"]);
    let probe = screen_only_probe(&["button"]);
    let gate = browser_gate(&cfg, &checks, &probe);
    assert_eq!(gate.status, "partial", "{gate:?}");
    assert!(
        gate.reasons
            .contains(&"required_check_not_run:interaction_state".to_string()),
        "{gate:?}"
    );
}
fn old_word_rule_required(runtime: &dyn ProfileRuntime, signal_text: &str, goal: &str) -> bool {
    runtime.browser_release_gate_profile()
        && (runtime
            .required_capabilities(goal)
            .iter()
            .any(|capability| {
                matches!(
                    capability.as_str(),
                    "stateful_interaction"
                        | "player_control"
                        | "user_input_or_action"
                        | "visible_state_change"
                        | "persistence"
                        | "adversary_or_challenge"
                        | "progression_or_score"
                        | "failure_or_collision_rule"
                )
            })
            || crate::planner::signals::contains_browser_probe_token(signal_text))
}

fn signal_text(goal: &str, phase: &str) -> String {
    if phase.is_empty() {
        goal.to_string()
    } else {
        format!("{goal}\n{phase}")
    }
}

fn effective_required_now(
    runtime: &dyn ProfileRuntime,
    checks: &RequiredChecks,
    signal: &str,
    goal: &str,
) -> (bool, bool) {
    let capabilities = runtime.required_capabilities(goal);
    let browser = checks.browser_route()
        || super::super::create_required_checks::browser_probe_required(
            runtime,
            checks,
            signal,
            &capabilities,
        );
    let interaction = checks.interaction_state()
        || (!checks.browser_route() && !checks.interaction_state() && browser);
    (browser, interaction)
}

fn write_inspection_record(root: &Path, original_intent: &str) {
    let contract_path = root.join("contract.json");
    let bytes = std::fs::read(&contract_path).unwrap();
    let hash = format!("{:x}", Sha256::digest(&bytes));
    write(
        root,
        ".commandagent/recovery-runtime/inspection-context.json",
        &serde_json::to_string(&json!({
            "version": 1,
            "original_intent": original_intent,
            "original_goal": "Repair the page",
            "diagnostics": "",
            "contract_sha256": hash,
            "instruction": "",
            "read_paths": [],
            "scoped_reads": false,
            "read_ranges": []
        }))
        .unwrap(),
    );
}

#[test]
fn every_old_word_rule_request_stays_required_across_intents_and_recovery_origins() {
    let word_rule_requests = [
        ("Create an interactive page", ""),
        ("Build a browser dashboard", ""),
        ("Add keyboard shortcuts", ""),
        ("操作できるページを作って", ""),
        ("入力できる画面を作って", ""),
        ("Create a canvas drawing app", ""),
        ("キャンバスに描画するアプリ", ""),
        ("カンバスを使うページ", ""),
        ("Create a game", ""),
        ("Create a playable page", ""),
        ("Add a player", ""),
        ("Add an enemy", ""),
        ("Add enemies", ""),
        ("Add an adversary", ""),
        ("Add an opponent", ""),
        ("Add an obstacle", ""),
        ("Add collision detection", ""),
        ("Add a bullet", ""),
        ("Show lives", ""),
        ("Show game over", ""),
        ("ゲームを作って", ""),
        ("シューティングを作って", ""),
        ("Create a page with localstorage", ""),
        ("Create a page with local storage", ""),
        ("Create a page with storage", ""),
        ("Create a page that persists", ""),
        ("Show saved items", ""),
        ("Add a save action", ""),
        ("ローカルストレージを使う", ""),
        ("保存できるページ", ""),
        ("永続化するページ", ""),
        ("永続するページ", ""),
        ("jsonファイルを出すページ", ""),
        ("Create a page with a button", ""),
        ("Create a form", ""),
        ("Add keyboard support", ""),
        ("Add an input field", ""),
        ("Add interactive controls", ""),
        ("Show a score", ""),
        ("Create a todo list", ""),
        ("Render markdown", ""),
        ("Add a note", ""),
        ("Add notes", ""),
        ("Add an editor", ""),
        ("Add edit controls", ""),
        ("Add delete controls", ""),
        ("Add a filter", ""),
        ("Add preview", ""),
        ("操作を追加", ""),
        ("追加できるページ", ""),
        ("完了できるページ", ""),
        ("削除できるページ", ""),
        ("フィルタできるページ", ""),
        ("編集できるページ", ""),
        ("一覧できるページ", ""),
        ("プレビューできるページ", ""),
        ("入力できるページ", ""),
        ("Create a canvas-based interactive browser game", ""),
        ("Create a persistent todo app", ""),
        ("Repair the page", "keyboard input in the browser form"),
    ];
    let wordless_requests = [
        "Create a quiz app",
        "Create a calculator app",
        "Create a counter app",
        "Create a weather dashboard",
        "Create a Pomodoro timer",
        "Create a kanban board",
        "Create an expense tracker",
        "Create a survey app",
        "Create an inventory table",
        "Create a static Quiz page",
        "Create a quiz app, not a static page",
        "Create a static page for pricing",
        "Create a static about page",
        "静的なページにフォームを置いて",
        "電卓アプリを作ってください",
        "天気ダッシュボードを作成してください",
        "カウンターを作ってください",
        "家計簿アプリを作ってください",
    ];
    let scenarios = [
        ("create", "create", None, "create", None::<&str>),
        ("fix", "fix", None, "fix", None::<&str>),
        (
            "recover-origin-create",
            "recover",
            Some("create"),
            "create",
            None,
        ),
        ("recover-origin-fix", "recover", Some("fix"), "fix", None),
        (
            "recover-missing",
            "recover",
            Some("missing"),
            "create",
            Some("recovery_original_intent_unavailable:missing"),
        ),
        (
            "recover-broken",
            "recover",
            Some("broken"),
            "create",
            Some("recovery_original_intent_unavailable:invalid_record"),
        ),
    ];
    let runtime = ProfileRuntimeRegistry::resolve(&ProfileId::Nextjs);
    for (label, intent, record, expected_intent, expected_reason) in scenarios {
        let dir = tempfile::tempdir().unwrap();
        let cfg = match record {
            Some(origin @ ("create" | "fix")) => {
                write(
                    dir.path(),
                    "contract.json",
                    r#"{"required_paths":[],"verify_commands":[]}"#,
                );
                let mut cfg = config(dir.path());
                cfg.completion_contract_path = Some(dir.path().join("contract.json"));
                write_inspection_record(dir.path(), origin);
                cfg
            }
            Some("broken") => {
                write(
                    dir.path(),
                    ".commandagent/recovery-runtime/inspection-context.json",
                    "{not json",
                );
                config(dir.path())
            }
            _ => config(dir.path()),
        };
        let resolved = resolve_required_intent(&cfg, intent);
        assert_eq!(resolved.intent, expected_intent, "{label}");
        assert_eq!(resolved.reason.as_deref(), expected_reason, "{label}");
        for (goal, phase) in word_rule_requests {
            let signal = signal_text(goal, phase);
            assert!(
                old_word_rule_required(runtime, &signal, goal),
                "{label} old rule must require {goal}"
            );
            let checks = runtime.required_checks(&resolved.intent, goal);
            let (browser, interaction) = effective_required_now(runtime, &checks, &signal, goal);
            assert!(browser, "{label}: browser required for {goal}");
            assert!(interaction, "{label}: interaction required for {goal}");
        }
        for goal in wordless_requests {
            let signal = signal_text(goal, "");
            assert!(
                !old_word_rule_required(runtime, &signal, goal),
                "{label} expected old rule without requirement for {goal}"
            );
            if resolved.intent == "create" {
                let checks = runtime.required_checks(&resolved.intent, goal);
                let (browser, interaction) =
                    effective_required_now(runtime, &checks, &signal, goal);
                assert!(browser, "{label}: browser required for wordless {goal}");
                assert!(
                    interaction,
                    "{label}: interaction required for wordless {goal}"
                );
            }
        }
    }
}

#[test]
fn recover_from_fix_with_phase_browser_words_starts_browser_gate_without_changing_fix_table() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "contract.json",
        r#"{"required_paths":[],"verify_commands":[]}"#,
    );
    let mut cfg = config(dir.path());
    cfg.completion_contract_path = Some(dir.path().join("contract.json"));
    write_inspection_record(dir.path(), "fix");
    let runtime = ProfileRuntimeRegistry::resolve(&ProfileId::Nextjs);
    let plan = crate::planner::ultra_plan::UltraPlan {
        goal: "Repair the page".to_string(),
        profile: crate::planner::profile_descriptor::NEXTJS_PROFILE_ID.to_string(),
        style: "default".to_string(),
        intent: "recover".to_string(),
        phases: vec![crate::planner::ultra_plan::UltraPhase {
            id: "repair".to_string(),
            prompt: "keyboard input in the browser form".to_string(),
        }],
    };
    let resolved = resolve_required_intent(&cfg, "recover");
    assert_eq!(resolved.intent, "fix");
    let (checks, reason, _) =
        super::super::create_required_checks::resolved_required_checks_for_plan(
            &cfg,
            runtime,
            &plan,
            &[],
            &[],
            &crate::planner::required_checks::ContractRequirement::None,
        );
    assert!(reason.is_none());
    assert_eq!(
        checks.ids(),
        ["before_fails", "after_passes", "no_regression"]
    );
    let signal = super::super::ultra_plan_signal_text(&plan);
    let capabilities = runtime.required_capabilities(&plan.goal);
    assert!(
        super::super::create_required_checks::browser_probe_required(
            runtime,
            &checks,
            &signal,
            &capabilities
        )
    );
    let gate = super::super::create_required_checks::final_acceptance_release_gate_with_checks(
        &cfg,
        runtime,
        Some(&passed_report()),
        true,
        super::super::create_required_checks::AcceptanceGateInputs {
            signal_text: &signal,
            required_capabilities: &capabilities,
            required_checks: &checks,
            recovery_reason: reason.as_deref(),
            probe: &unavailable_probe(),
        },
    );
    assert_eq!(gate.status, "partial", "{gate:?}");
    assert!(
        gate.reasons
            .iter()
            .any(|reason| reason == "required_check_not_run:browser_route"),
        "{gate:?}"
    );
    assert!(
        gate.reasons
            .iter()
            .any(|reason| reason == "required_check_not_run:interaction_state"),
        "{gate:?}"
    );
}

#[test]
fn recovery_record_reason_is_added_only_when_the_table_has_a_browser_check() {
    for (profile_id, name) in [
        (ProfileId::PythonCli, "python-cli"),
        (ProfileId::Data, "data"),
        (ProfileId::Ingest, "ingest"),
        (ProfileId::Generic, "generic"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config(dir.path());
        cfg.profile = name.to_string();
        let runtime = ProfileRuntimeRegistry::resolve(&profile_id);
        let (checks, reason, _) = super::super::create_required_checks::resolved_required_checks(
            &cfg,
            runtime,
            "recover",
            "Create a thing",
            &[],
            &[],
            &crate::planner::required_checks::ContractRequirement::None,
        );
        assert!(
            !checks.browser_route() && !checks.interaction_state(),
            "{name}: {checks:?}"
        );
        assert_eq!(
            reason.as_deref(),
            Some("recovery_original_intent_unavailable:missing"),
            "{name}"
        );
        let gate = super::super::create_required_checks::final_acceptance_release_gate_with_checks(
            &cfg,
            runtime,
            Some(&passed_report()),
            true,
            super::super::create_required_checks::AcceptanceGateInputs {
                signal_text: "Create a thing",
                required_capabilities: &[],
                required_checks: &checks,
                recovery_reason: reason.as_deref(),
                probe: &unavailable_probe(),
            },
        );
        assert!(
            !gate
                .reasons
                .iter()
                .any(|reason| reason == "recovery_original_intent_unavailable:missing"),
            "{name}: {gate:?}"
        );
    }

    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let runtime = ProfileRuntimeRegistry::resolve(&ProfileId::Nextjs);
    let static_checks = RequiredChecks::new(["build", "browser_route", "T1_testimony"]);
    let gate = super::super::create_required_checks::final_acceptance_release_gate_with_checks(
        &cfg,
        runtime,
        Some(&passed_report()),
        true,
        super::super::create_required_checks::AcceptanceGateInputs {
            signal_text: "Create a static page",
            required_capabilities: &[],
            required_checks: &static_checks,
            recovery_reason: Some("recovery_original_intent_unavailable:missing"),
            probe: &unavailable_probe(),
        },
    );
    assert!(
        gate.reasons
            .iter()
            .any(|reason| reason == "recovery_original_intent_unavailable:missing"),
        "{gate:?}"
    );
}

#[test]
fn contract_requirement_flag_wins_over_env_for_card_and_verdict_loader() {
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/scratch/issue1610-env-competing-contract.json");
    if let Some(parent) = scratch.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(
        &scratch,
        r#"{"required_paths":[],"verify_commands":[],"required_capabilities":["player_control"]}"#,
    )
    .unwrap();
    let scratch_text = scratch.to_string_lossy().to_string();
    crate::cli_pack::tests::own_process::run_with_env(
        "planner::runner::adjudication_create::testimony_partial_tests::required_checks_tests::contract_requirement_flag_wins_over_env_for_card_and_verdict_loader",
        flag_contract_requirement_body,
        &[("COMMANDAGENT_COMPLETION_CONTRACT", &scratch_text)],
        &[],
    );
    let _ = std::fs::remove_file(&scratch);
}

#[test]
fn final_acceptance_modules_never_call_path_reading_gates() {
    for (path, expected_value_call) in [
        ("src/planner/adjudication/create.rs", true),
        ("src/planner/adjudication/create_required_checks.rs", false),
        ("src/planner/adjudication/browser_probe_value.rs", false),
        ("src/planner/runner/acceptance.rs", true),
    ] {
        let source = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(path))
            .unwrap_or_else(|err| panic!("read {path}: {err}"));
        assert!(
            !source.contains("::enforce_release_gate("),
            "{path} must not call the path-reading gate"
        );
        assert!(
            !source.contains("read_release_evidence")
                && !source.contains("release_evidence_interactive_elements"),
            "{path} must not read release evidence paths for the gate"
        );
        if expected_value_call {
            assert!(
                source.contains("::enforce_release_gate_value("),
                "{path} must call the value gate"
            );
        }
    }
}

#[test]
fn summary_reader_treats_missing_and_empty_contract_added_checks_the_same() {
    let fixture_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/corpus/apps/issue1610-contract-added-checks/fixtures");
    let missing_text =
        std::fs::read_to_string(fixture_root.join("events-without-field.jsonl")).unwrap();
    let empty_text =
        std::fs::read_to_string(fixture_root.join("events-with-empty-field.jsonl")).unwrap();
    assert!(!missing_text.contains("contract_added_checks"));
    assert!(empty_text.contains("\"contract_added_checks\":[]"));

    let dir = tempfile::tempdir().unwrap();
    let events_path = dir.path().join("events.jsonl");
    let mut cfg = config(dir.path());
    cfg.eval_events_path = Some(events_path.clone());
    let render = |text: &str| {
        std::fs::write(&events_path, text).unwrap();
        let events = crate::eval_events::terminal_report::read_events(Some(&events_path));
        let report = crate::eval_events::terminal_report::project(
            &events,
            Some(&events_path),
            Some(dir.path()),
            Some(crate::eval_events::terminal_report::TerminalStatus::Completed),
            Some(0),
        );
        let source = crate::headless_summary::Source::from_config(&cfg, None);
        (report, crate::headless_summary::render(&source))
    };
    let missing = render(&missing_text);
    let empty = render(&empty_text);
    assert_eq!(missing, empty);
}

#[test]
fn browser_interaction_contract_without_probe_never_full_for_every_profile_and_entry() {
    let profiles: Vec<String> = ProfileRuntimeRegistry::registered()
        .map(|profile| profile.as_str().to_string())
        .collect();
    assert!(!profiles.is_empty());
    for profile in &profiles {
        for entry in ["plan-run", "ultra", "request-run", "recovery"] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(dir.path().join("src/app")).unwrap();
            std::fs::write(
                dir.path().join("src/app/page.tsx"),
                "export default function Page(){return <main>App</main>;}\n",
            )
            .unwrap();
            let contract = dir.path().join("contract.json");
            std::fs::write(
                &contract,
                serde_json::to_string_pretty(&serde_json::json!({
                    "required_paths": ["src/app/page.tsx"],
                    "required_capabilities": ["browser_interaction"],
                    "verify_repair_cap": 1
                }))
                .unwrap(),
            )
            .unwrap();
            let events = dir.path().join(".anvil/runs/table/events.jsonl");
            let mut cfg = config(dir.path());
            cfg.profile = profile.clone();
            cfg.eval_events_path = Some(events.clone());
            cfg.completion_contract_path = Some(contract);
            let plan = UltraPlan {
                goal: "Create contracted implementation".to_string(),
                profile: profile.clone(),
                style: "default".to_string(),
                intent: "create".to_string(),
                phases: vec![UltraPhase {
                    id: "final".to_string(),
                    prompt: "Final acceptance".to_string(),
                }],
            };
            let report = match entry {
                "plan-run" => {
                    let step = StepPlan {
                        goal: plan.goal.clone(),
                        steps: vec![PlanStep {
                            id: "app".to_string(),
                            kind: "implement".to_string(),
                            expected_result: "pass".to_string(),
                            instruction: "Create the app".to_string(),
                            expected_paths: vec!["src/app/page.tsx".to_string()],
                            verify: Vec::new(),
                        }],
                    };
                    let _ = verify_plan_final_contract(&step, &[], &cfg, None);
                    let event = latest_event_value(&events, "plan_final_contract");
                    assert_ne!(
                        event["final_acceptance_status"], "full_success",
                        "{profile}/{entry}: {event}"
                    );
                    assert!(
                        event["inconclusive_reasons"]
                            .as_array()
                            .is_some_and(|items| items.iter().any(|item| item
                                .as_str()
                                .is_some_and(|reason| reason
                                    == "browser_readiness_unavailable:browser_readiness_evidence_missing"))),
                        "{profile}/{entry}: {event}"
                    );
                    continue;
                }
                "ultra" => ultra_final_acceptance_report(&plan, &cfg).unwrap(),
                "request-run" => ultra_final_acceptance_report_with_cycle(&plan, &cfg, 0).unwrap(),
                "recovery" => crate::planner::runner::recovery_acceptance::final_acceptance_report(
                    &plan, &cfg,
                )
                .unwrap(),
                other => panic!("unknown entry {other}"),
            };
            assert!(!report.is_pass(), "{profile}/{entry}: {report:?}");
            assert!(
                report.profile_failures.iter().any(|reason| reason.contains(
                    "inconclusive_acceptance:browser_readiness_unavailable:browser_readiness_evidence_missing"
                )),
                "{profile}/{entry}: {report:?}"
            );
            let event = latest_event_value(&events, "ultra_final_acceptance");
            assert_ne!(
                event["final_acceptance_status"], "full_success",
                "{profile}/{entry}: {event}"
            );
        }
    }
}

#[test]
fn generic_ultra_browser_interaction_contract_without_probe_is_not_full() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src/app")).unwrap();
    std::fs::write(
        dir.path().join("src/app/page.tsx"),
        "export default function Page(){return <main>App</main>;}\n",
    )
    .unwrap();
    let contract = dir.path().join("contract.json");
    std::fs::write(
        &contract,
        serde_json::to_string_pretty(&serde_json::json!({
            "required_paths": ["src/app/page.tsx"],
            "required_capabilities": ["browser_interaction"],
            "verify_repair_cap": 1
        }))
        .unwrap(),
    )
    .unwrap();
    let events = dir.path().join(".anvil/runs/browser-contract/events.jsonl");
    let mut cfg = config(dir.path());
    cfg.eval_events_path = Some(events.clone());
    cfg.completion_contract_path = Some(contract);
    let plan = UltraPlan {
        goal: "Create contracted implementation".to_string(),
        profile: "generic".to_string(),
        style: "default".to_string(),
        intent: "create".to_string(),
        phases: vec![UltraPhase {
            id: "final".to_string(),
            prompt: "Final acceptance".to_string(),
        }],
    };
    let report = ultra_final_acceptance_report(&plan, &cfg).unwrap();
    assert!(!report.is_pass(), "{report:?}");
    assert!(
        report.profile_failures.iter().any(|reason| reason.contains(
            "inconclusive_acceptance:browser_readiness_unavailable:browser_readiness_evidence_missing"
        )),
        "{report:?}"
    );
    let ultra = latest_event_value(&events, "ultra_final_acceptance");
    assert_eq!(
        ultra.get("final_acceptance_status").and_then(Value::as_str),
        Some("incomplete"),
        "{ultra}"
    );
    assert!(
        ultra
            .get("inconclusive_reasons")
            .and_then(Value::as_array)
            .is_some_and(|items| items
                .iter()
                .any(|item| item.as_str().is_some_and(|reason| reason
                    == "browser_readiness_unavailable:browser_readiness_evidence_missing"))),
        "{ultra}"
    );
}

#[test]
fn generic_display_only_reading_cannot_satisfy_a_required_check() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src/app")).unwrap();
    std::fs::write(
        dir.path().join("src/app/page.tsx"),
        "export default function Page(){return <main>Static text only</main>;}\n",
    )
    .unwrap();
    let contract = dir.path().join("contract.json");
    std::fs::write(
        &contract,
        serde_json::to_string_pretty(&serde_json::json!({
            "required_paths": ["src/app/page.tsx"],
            "required_evidence": ["implementation_artifact", "user_input_handler_evidence"],
            "verify_repair_cap": 1
        }))
        .unwrap(),
    )
    .unwrap();
    let run_dir = dir.path().join(".anvil/runs/display-only");
    std::fs::create_dir_all(&run_dir).unwrap();
    let pass: Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/corpus/apps/issue1610-contract-added-checks/fixtures/probe-pass.json"
    )))
    .unwrap();
    std::fs::write(
        run_dir.join("browser-interaction.json"),
        serde_json::to_string_pretty(&pass).unwrap(),
    )
    .unwrap();
    let events = run_dir.join("events.jsonl");
    let mut cfg = config(dir.path());
    cfg.eval_events_path = Some(events.clone());
    cfg.completion_contract_path = Some(contract);
    let plan = UltraPlan {
        goal: "Create contracted implementation".to_string(),
        profile: "generic".to_string(),
        style: "default".to_string(),
        intent: "create".to_string(),
        phases: vec![UltraPhase {
            id: "final".to_string(),
            prompt: "Final acceptance".to_string(),
        }],
    };
    let report = ultra_final_acceptance_report(&plan, &cfg).unwrap();
    assert!(!report.is_pass(), "{report:?}");
    let ultra = latest_event_value(&events, "ultra_final_acceptance");
    assert_eq!(
        ultra
            .get("evidence_arbitration_summary")
            .and_then(Value::as_str),
        Some("behavioral (probe ok)"),
        "the event display reads the record"
    );
    assert_ne!(
        ultra.get("final_acceptance_status").and_then(Value::as_str),
        Some("full_success"),
        "{ultra}"
    );
    assert_ne!(
        ultra.get("assurance_level").and_then(Value::as_str),
        Some("full"),
        "{ultra}"
    );
    assert_ne!(
        ultra.get("release_gate_status").and_then(Value::as_str),
        Some("pass"),
        "{ultra}"
    );
    assert_eq!(
        ultra
            .get("runtime_acceptance_passed")
            .and_then(Value::as_bool),
        Some(false),
        "{ultra}"
    );
}
