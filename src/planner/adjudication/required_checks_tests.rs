use std::path::Path;

use clap::Parser;
use serde_json::json;
use sha2::{Digest, Sha256};

use super::super::{
    Config, ProfileId, ProfileRuntime, ProfileRuntimeRegistry, ReleaseEvidenceKind,
    ReleaseEvidenceStatus, RequiredChecks, RuntimeAcceptanceReport, VerificationReport,
    browser_release_gate_with_options, classify_release_evidence_json, read_release_evidence,
};
use crate::cli::Cli;
use crate::minimal_loop::interaction_probe;
use crate::planner::required_checks::{
    RequiredCheckObservation, resolve_required_intent, testimony_performed, unmet,
};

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

fn screen_evidence(interactive_elements: &[&str]) -> String {
    serde_json::to_string(&json!({
        "ok": true,
        "status": "passed",
        "screen_rendered": true,
        "interactive_elements": interactive_elements,
        "steps": ["warmup_navigation", "measured_navigation", "screen_rendered"],
        "failure_kind": "",
        "remediation": ""
    }))
    .unwrap()
}

#[test]
fn static_plain_screen_passes_with_screen_only_evidence() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "browser-readiness.json",
        r#"{"ok":true,"http_status":200,"route_rendered":true}"#,
    );
    write(dir.path(), "browser-screen.json", &screen_evidence(&[]));
    let cfg = config(dir.path());
    let checks = RequiredChecks::new(["build", "browser_route", "T1_testimony"]);
    let gate = browser_release_gate_with_options(&cfg, false, Default::default(), None, &checks);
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
        write(
            dir.path(),
            "browser-readiness.json",
            r#"{"ok":true,"http_status":200,"route_rendered":true}"#,
        );
        write(
            dir.path(),
            "browser-screen.json",
            &screen_evidence(&[element]),
        );
        let cfg = config(dir.path());
        let checks = RequiredChecks::new(["build", "browser_route", "T1_testimony"]);
        let gate =
            browser_release_gate_with_options(&cfg, false, Default::default(), None, &checks);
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
        write(
            dir.path(),
            "browser-readiness.json",
            r#"{"ok":true,"http_status":200,"route_rendered":true}"#,
        );
        let cfg = config(dir.path());
        let checks = RequiredChecks::new(["build", "browser_route", "T1_testimony"]);
        let gate =
            browser_release_gate_with_options(&cfg, false, Default::default(), None, &checks);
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
    write(
        dir.path(),
        "browser-readiness.json",
        r#"{"ok":true,"http_status":200,"route_rendered":true}"#,
    );
    write(dir.path(), "browser-screen.json", &screen_evidence(&[]));
    let cfg = config(dir.path());
    let checks = RequiredChecks::new(["build", "browser_route", "T1_testimony"]);
    let gate = browser_release_gate_with_options(&cfg, false, Default::default(), None, &checks);
    assert_eq!(gate.status, "pass", "{gate:?}");
    assert_eq!(gate.interaction_evidence_status, "not_applicable");
}

#[test]
fn static_screen_http_failure_fails_the_gate() {
    for evidence in [
        r#"{"ok":false,"http_status":500,"screen_rendered":false,"interactive_elements":[]}"#,
        r#"{"ok":true,"http_status":404,"screen_rendered":true,"interactive_elements":[]}"#,
    ] {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "browser-readiness.json",
            r#"{"ok":true,"http_status":200,"route_rendered":true}"#,
        );
        write(dir.path(), "browser-screen.json", evidence);
        let cfg = config(dir.path());
        let checks = RequiredChecks::new(["build", "browser_route", "T1_testimony"]);
        let gate =
            browser_release_gate_with_options(&cfg, false, Default::default(), None, &checks);
        assert_eq!(gate.status, "failed", "{evidence}: {gate:?}");
        assert_ne!(
            gate.reasons,
            vec!["required_check_not_run:browser_route".to_string()]
        );
        assert!(
            gate.reasons
                .iter()
                .any(|reason| reason.starts_with("browser_route_failed:")),
            "{evidence}: {gate:?}"
        );
    }
}

#[test]
fn static_screen_render_failure_fails_the_gate() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "browser-readiness.json",
        r#"{"ok":true,"http_status":200,"route_rendered":true}"#,
    );
    write(
        dir.path(),
        "browser-screen.json",
        r#"{"ok":false,"status":"failed","screen_rendered":false,"interactive_elements":[],"failure_kind":"browser_route_not_rendered"}"#,
    );
    let cfg = config(dir.path());
    let checks = RequiredChecks::new(["build", "browser_route", "T1_testimony"]);
    let gate = browser_release_gate_with_options(&cfg, false, Default::default(), None, &checks);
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
    write(dir.path(), "browser-screen.json", &screen_evidence(&[]));
    let cfg = config(dir.path());
    let as_interaction = read_release_evidence(
        &cfg,
        &["browser-screen.json"],
        "interaction_evidence_missing",
        ReleaseEvidenceKind::Interaction,
    );
    assert!(
        matches!(as_interaction.status, ReleaseEvidenceStatus::Unavailable(_)),
        "{as_interaction:?}"
    );
    let value: serde_json::Value = serde_json::from_str(&screen_evidence(&[])).unwrap();
    assert!(matches!(
        classify_release_evidence_json(ReleaseEvidenceKind::Interaction, &value),
        ReleaseEvidenceStatus::Unavailable(_)
    ));
    let missing = read_release_evidence(
        &cfg,
        &[
            "browser-interaction.json",
            "interaction-evidence.json",
            "interaction.json",
        ],
        "interaction_evidence_missing",
        ReleaseEvidenceKind::Interaction,
    );
    assert!(
        matches!(missing.status, ReleaseEvidenceStatus::Unavailable(_)),
        "{missing:?}"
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
    write(
        dir.path(),
        "browser-readiness.json",
        r#"{"ok":true,"http_status":200,"route_rendered":true}"#,
    );
    write(
        dir.path(),
        "browser-interaction.json",
        r#"{"ok":true,"status":"passed","interaction_success":true,"interaction_performed":true,"start_transition":true,"input_state_changed":true,"input_state_change":true,"input_event_observed":true,"state_changed":true,"visible_state_changed":true,"steps":["surface_visible","start_transition","control_input_dispatched","input_state_evaluated_after_start","input_state_change"]}"#,
    );
    let cfg = config(dir.path());
    let checks = RequiredChecks::new([
        "build",
        "browser_route",
        "interaction_state",
        "T1_testimony",
    ]);
    let gate = browser_release_gate_with_options(&cfg, false, Default::default(), None, &checks);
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
    write(
        dir.path(),
        "browser-readiness.json",
        r#"{"ok":true,"http_status":200,"route_rendered":true}"#,
    );
    write(
        dir.path(),
        "browser-interaction.json",
        r#"{"ok":true,"status":"passed","interaction_success":true,"interaction_performed":true,"start_transition":true,"input_state_change":true,"input_event_observed":true,"state_changed":true,"visible_state_changed":true,"steps":["surface_visible","start_transition","control_input_dispatched","input_state_evaluated_after_start","input_state_change"]}"#,
    );
    let gate = browser_release_gate_with_options(&cfg, false, Default::default(), None, &checks);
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
        super::super::create_required_checks::BuildObservation::Passed,
        Some("claims_absent"),
    );
    assert!(unmet_reasons.is_empty(), "{unmet_reasons:?}");
    let missing_testimony = super::super::create_required_checks::required_check_unmet(
        &checks,
        &telemetry,
        super::super::create_required_checks::BuildObservation::Passed,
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
    let (checks, reason) = super::super::create_required_checks::resolved_required_checks(
        &cfg,
        runtime,
        "recover",
        "Create a calculator app",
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
    let (fix_checks, fix_reason) = super::super::create_required_checks::resolved_required_checks(
        &fix_cfg,
        runtime,
        "recover",
        "Create a calculator app",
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
    let (static_checks, _) =
        super::super::create_required_checks::resolved_required_checks_for_plan(
            &cfg,
            runtime,
            &static_plan,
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
    let (app_checks, _) = super::super::create_required_checks::resolved_required_checks_for_plan(
        &cfg, runtime, &app_plan,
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
    let (checks, reason) = super::super::create_required_checks::resolved_required_checks_for_plan(
        &cfg, runtime, &plan,
    );
    assert!(checks.browser_route() && checks.interaction_state());
    assert_eq!(
        reason.as_deref(),
        Some("recovery_original_intent_unavailable:missing")
    );
}

#[test]
fn screen_only_probe_writes_only_screen_evidence_and_normal_reader_rejects_it() {
    let screen_value = json!({
        "ok": true,
        "status": "passed",
        "screen_rendered": true,
        "interactive_elements": [],
        "steps": ["warmup_navigation", "measured_navigation", "screen_rendered"],
        "failure_kind": "",
        "remediation": ""
    });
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
    let (checks, reason) = super::super::create_required_checks::resolved_required_checks(
        &cfg,
        runtime,
        "recover",
        "Create a counter app",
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
    std::fs::write(&npm, script).unwrap();
    let next = bin.join("next");
    std::fs::write(&next, "#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&npm, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&next, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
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
    let gate = super::super::final_acceptance_release_gate_with_runtime(
        &cfg,
        ProfileRuntimeRegistry::resolve(&ProfileId::Nextjs),
        "Create a calculator app on port 3011",
        &[],
        Some(&passed_report()),
        true,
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
    write(
        dir.path(),
        "browser-readiness.json",
        r#"{"ok":true,"http_status":200,"route_rendered":true}"#,
    );
    write(dir.path(), "browser-screen.json", &screen_evidence(&[]));
    let cfg = config(dir.path());
    let gate = super::super::final_acceptance_release_gate_with_runtime(
        &cfg,
        ProfileRuntimeRegistry::resolve(&ProfileId::Nextjs),
        "Create a static page",
        &[],
        Some(&passed_report()),
        true,
    );
    assert_eq!(gate.status, "pass", "{gate:?}");
    assert_eq!(gate.browser_readiness_status, "passed");
    assert_eq!(gate.interaction_evidence_status, "not_applicable");
}

#[test]
fn clear_final_acceptance_browser_probe_evidence_removes_stale_screen_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    write(dir.path(), "browser-screen.json", &screen_evidence(&[]));
    write(
        dir.path(),
        ".anvil/evidence/browser-screen.json",
        &screen_evidence(&[]),
    );
    assert!(dir.path().join("browser-screen.json").is_file());
    super::super::clear_final_acceptance_browser_probe_evidence(&cfg);
    assert!(!dir.path().join("browser-screen.json").exists());
    assert!(
        !dir.path()
            .join(".anvil/evidence/browser-screen.json")
            .exists()
    );
}

#[test]
fn static_screen_unreadable_missing_key_or_wrong_type_is_partial_naming_browser_route() {
    let mut cases: Vec<(&str, Vec<u8>)> = vec![
        (
            "missing_key",
            br#"{"ok":true,"status":"passed","screen_rendered":true}"#.to_vec(),
        ),
        (
            "wrong_type",
            br#"{"ok":true,"status":"passed","screen_rendered":true,"interactive_elements":"button"}"#
                .to_vec(),
        ),
        (
            "wrong_item_type",
            br#"{"ok":true,"status":"passed","screen_rendered":true,"interactive_elements":["button",1]}"#
                .to_vec(),
        ),
        ("invalid_json", b"{not json".to_vec()),
        ("unreadable_utf8", vec![0xff, 0xfe, 0x00]),
    ];
    cases.push(("missing_file", Vec::new()));
    for (label, content) in cases {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "browser-readiness.json",
            r#"{"ok":true,"http_status":200,"route_rendered":true}"#,
        );
        if label != "missing_file" {
            let path = dir.path().join("browser-screen.json");
            std::fs::write(&path, content).unwrap();
        }
        let cfg = config(dir.path());
        assert_eq!(
            super::super::release_evidence_interactive_elements(
                &dir.path().join("browser-screen.json").display().to_string()
            ),
            None,
            "{label}"
        );
        let checks = RequiredChecks::new(["build", "browser_route", "T1_testimony"]);
        let gate =
            browser_release_gate_with_options(&cfg, false, Default::default(), None, &checks);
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
    write(
        dir.path(),
        "browser-readiness.json",
        r#"{"ok":true,"http_status":200,"route_rendered":true}"#,
    );
    write(
        dir.path(),
        "browser-screen.json",
        r#"{"ok":false,"status":"unavailable","screen_rendered":true,"interactive_elements":[],"steps":["screen_check_unverified"],"failure_kind":"screen_check_unverified","remediation":""}"#,
    );
    let cfg = config(dir.path());
    let checks = RequiredChecks::new(["build", "browser_route", "T1_testimony"]);
    let gate = browser_release_gate_with_options(&cfg, false, Default::default(), None, &checks);
    assert_eq!(gate.status, "partial", "{gate:?}");
    assert!(
        gate.reasons
            .contains(&"required_check_not_run:browser_route".to_string()),
        "{gate:?}"
    );
}

#[test]
fn build_observation_tracks_build_execution_not_overall_verification() {
    use super::super::create_required_checks::{
        BuildObservation, acceptance_gate_telemetry_with_checks, build_observation,
        build_observation_for_report, required_check_unmet,
    };
    let commands = vec!["npm run build".to_string()];
    let other_failure = VerificationReport::missing_path("promised.txt");
    let profile = crate::planner::profile_descriptor::NEXTJS_PROFILE_ID;
    assert_eq!(
        build_observation_for_report(profile, &commands, Some(&other_failure)),
        BuildObservation::Passed
    );
    assert_eq!(
        build_observation_for_report(profile, &[], Some(&other_failure)),
        BuildObservation::NotRun
    );
    let build_failure = VerificationReport::command_failed("npm run build", "build_verify_failed");
    assert_eq!(
        build_observation_for_report(profile, &commands, Some(&build_failure)),
        BuildObservation::Failed
    );
    assert_eq!(
        build_observation(profile, &commands, false),
        BuildObservation::Passed
    );
    let checks = RequiredChecks::new(["build"]);
    let gate = super::super::ReleaseGateSummary {
        status: "pass".to_string(),
        reasons: Vec::new(),
        browser_readiness_status: "performed".to_string(),
        browser_readiness_evidence_path: String::new(),
        interaction_evidence_status: "not_applicable".to_string(),
        interaction_evidence_path: String::new(),
    };
    let telemetry = acceptance_gate_telemetry_with_checks(
        crate::planner::profile_descriptor::NEXTJS_PROFILE_ID,
        &checks,
        "Create a calculator app",
        &[],
        &[],
        &gate,
    );
    assert!(required_check_unmet(&checks, &telemetry, BuildObservation::Passed, None).is_empty());
    assert!(required_check_unmet(&checks, &telemetry, BuildObservation::Failed, None).is_empty());
    assert_eq!(
        required_check_unmet(&checks, &telemetry, BuildObservation::NotRun, None),
        vec!["required_check_not_run:build".to_string()]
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
    let (checks, reason) = super::super::create_required_checks::resolved_required_checks_for_plan(
        &cfg, runtime, &plan,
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
        let (checks, reason) = super::super::create_required_checks::resolved_required_checks(
            &cfg,
            runtime,
            "recover",
            "Create a thing",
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
        },
    );
    assert!(
        gate.reasons
            .iter()
            .any(|reason| reason == "recovery_original_intent_unavailable:missing"),
        "{gate:?}"
    );
}
