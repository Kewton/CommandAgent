//! Issue #1079: fixed summary/transcript labels cannot be registered as
//! secrets, and a registered value spanning a label and its value is removed by
//! masking the whole labelled line. Every value here is synthetic.

use std::sync::{Mutex, MutexGuard};

use clap::Parser;
use commandagent::sensitive_data::{
    CollectionRefusal, FIXED_LABELS, RegistrationRefusal, ReservedKind, SecretCatalog,
    collect_scoped_dotenv, collides_with_fixed_identifier, install_scope, reset_scopes_for_tests,
};

/// Extract the label part of each rendered line (`:` prefix, heading after the
/// `#` markers, or a key=value key) and require the common reservation
/// judgment to reject every one. This drives the test from rendered output,
/// not from a hand-written label table.
fn assert_inventory(rendered: &str, source: &str) {
    commandagent::sensitive_data::assert_rendered_labels_are_reserved(rendered, source, 5);
}

static REGISTRY_TEST_LOCK: Mutex<()> = Mutex::new(());

fn registry_guard() -> MutexGuard<'static, ()> {
    REGISTRY_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[test]
fn fixed_labels_and_their_fragments_cannot_be_registered_as_credentials() {
    for label in FIXED_LABELS {
        assert!(
            collides_with_fixed_identifier(label),
            "fixed label not reserved: {label:?}"
        );
        let mut catalog = SecretCatalog::new();
        let error = catalog
            .register_credential("SYNTHETIC_API_KEY", label)
            .unwrap_err();
        assert!(
            matches!(
                error,
                RegistrationRefusal::Reserved {
                    kind: ReservedKind::FixedIdentifier,
                    ..
                } | RegistrationRefusal::TooShort { .. }
            ),
            "{label:?}: {error}"
        );
        assert!(catalog.is_empty(), "{label:?} was registered");

        let chars: Vec<char> = label.chars().collect();
        let minimum = commandagent::sensitive_data::MIN_FIXED_LABEL_FRAGMENT_LEN;
        if chars.len() >= minimum {
            for start in 0..=(chars.len() - minimum) {
                let fragment: String = chars[start..start + minimum].iter().collect();
                if fragment.trim_end().chars().count() < minimum {
                    continue;
                }
                assert!(
                    commandagent::sensitive_data::collides_with_fixed_label(&fragment),
                    "fragment of {label:?} is not reserved: {fragment:?}"
                );
                let mut catalog = SecretCatalog::new();
                assert!(
                    catalog
                        .register_credential("SYNTHETIC_API_KEY", &fragment)
                        .is_err(),
                    "{fragment:?} was registered"
                );
                assert!(catalog.is_empty());
                break;
            }
        }
    }

    for label in ["Sheet path: ", "Machine details", "## Machine details"] {
        let mut catalog = SecretCatalog::new();
        assert!(matches!(
            catalog.register_credential("SYNTHETIC_API_KEY", label),
            Err(RegistrationRefusal::Reserved {
                kind: ReservedKind::FixedIdentifier,
                ..
            })
        ));
        assert!(catalog.is_empty());
    }

    // The forced test-only path does not register a fixed label either.
    let mut forced = SecretCatalog::new();
    forced.register("Sheet path: ");
    forced.register("## Machine details");
    assert!(forced.is_empty());
    assert!(!forced.contains("Sheet path: "));
}

#[test]
fn short_fragments_and_general_words_are_registrable_unless_exact_labels() {
    let general = [
        "Provider",
        "Workspace",
        "Lifecycle",
        "duration",
        "weighted",
        "required",
        "verified",
        "metadata",
        "rollback",
        "guidance",
        "reasoning",
        "activity",
        "accepted",
    ];
    let mut fragment_rejections = Vec::new();
    for word in general {
        let exact = commandagent::sensitive_data::is_fixed_label(word);
        if exact {
            let mut catalog = SecretCatalog::new();
            assert!(
                catalog
                    .register_credential("SYNTHETIC_API_KEY", word)
                    .is_err(),
                "exact label was registrable: {word}"
            );
        } else if commandagent::sensitive_data::collides_with_fixed_label(word) {
            fragment_rejections.push(word);
        } else if !collides_with_fixed_identifier(word) {
            let mut catalog = SecretCatalog::new();
            assert!(
                catalog
                    .register_credential("SYNTHETIC_API_KEY", word)
                    .is_ok(),
                "general word was refused: {word}"
            );
        }
    }
    assert!(
        fragment_rejections.is_empty(),
        "general words refused as fragments: {fragment_rejections:?}"
    );

    for value in [
        "## token",
        "### data",
        "#######1",
        "- - - - e",
        "Browser re",
    ] {
        assert!(
            !collides_with_fixed_identifier(value),
            "marked-up short value was reserved: {value:?}"
        );
        let mut catalog = SecretCatalog::new();
        assert!(
            catalog
                .register_credential("SYNTHETIC_API_KEY", value)
                .is_ok(),
            "marked-up short value was refused: {value:?}"
        );
    }

    for value in [
        "Sheet path: synthetic-target",
        "## Section 5\n\nsynthetic value",
        "- Stop reason: synthetic value",
    ] {
        assert!(
            !collides_with_fixed_identifier(value),
            "label-spanning value was reserved: {value:?}"
        );
        let mut catalog = SecretCatalog::new();
        assert!(
            catalog
                .register_credential("SYNTHETIC_API_KEY", value)
                .is_ok(),
            "label-spanning value was refused: {value:?}"
        );
    }

    for value in [
        "Run budget (usage_tariff):",
        "Run budget (usage_tariff, synthetic-wallet)",
        "- Run budget (basis, id):",
        "Run budget (",
    ] {
        assert!(
            collides_with_fixed_identifier(value),
            "dynamic run-budget label was not reserved: {value:?}"
        );
        assert!(
            SecretCatalog::new()
                .register_credential("SYNTHETIC_API_KEY", value)
                .is_err(),
            "dynamic run-budget label was registered: {value:?}"
        );
    }
}

#[test]
fn label_markup_and_colon_variants_are_refused_without_sweeping_ordinary_secrets() {
    for variant in [
        "Status:",
        "Status: ",
        "- Status:",
        "- Status: ",
        "## Status",
        "Release gate:",
        "- Release gate:",
        "## Release gate",
        "Machine details",
        "## Machine details",
        "- Machine details:",
        "Sheet path:",
        "Sheet path: ",
        "- Sheet path:",
    ] {
        assert!(
            collides_with_fixed_identifier(variant),
            "variant not reserved: {variant:?}"
        );
        let mut catalog = SecretCatalog::new();
        assert!(
            catalog
                .register_credential("SYNTHETIC_API_KEY", variant)
                .is_err(),
            "variant was registered: {variant:?}"
        );
        assert!(catalog.is_empty());
    }
    let mut catalog = SecretCatalog::new();
    catalog
        .register_credential("SYNTHETIC_API_KEY", "synthetic-credential-1079-not-real")
        .unwrap();
    catalog
        .register_credential("SYNTHETIC_API_KEY", "status: synthetic ordinary value")
        .unwrap();
}

#[test]
fn a_configuration_secret_equal_to_a_fixed_label_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(".env"), "SYNTHETIC_API_KEY=Sheet path: \n").unwrap();
    let failure = collect_scoped_dotenv(dir.path()).unwrap_err();
    assert!(
        failure.refusals.iter().any(|refusal| matches!(
            refusal,
            CollectionRefusal::ReservedValue { name } if name == "SYNTHETIC_API_KEY"
        )),
        "{:?}",
        failure.refusals
    );
    assert!(failure.catalog.is_empty());
}

#[test]
fn a_spanning_status_value_is_masked_from_summary_md() {
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let events = dir.path().join(".commandagent/runs/spanning/events.jsonl");
    std::fs::create_dir_all(events.parent().unwrap()).unwrap();

    let spanning = "Status: retry_once";
    let mut catalog = SecretCatalog::new();
    catalog
        .register_credential("SYNTHETIC_API_KEY", spanning)
        .unwrap();
    install_scope(catalog, Some(dir.path()), Some(&events));

    commandagent::eval_events::write_run_summary(
        Some(&events),
        "Status: retry_once\nStop reason: synthetic-failure\n",
    );
    let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
    reset_scopes_for_tests();

    assert!(!summary.contains(spanning), "{summary}");
    assert!(!summary.contains("retry_once"), "{summary}");
    assert!(summary.contains("<redacted>"), "{summary}");
}

/// A projection that activates every completion-summary branch.
fn rich_projection() -> commandagent::eval_events::CompletionProjection {
    use commandagent::eval_events::{CompletionSnapshot, project_completion};
    let mut snapshot = CompletionSnapshot::empty();
    snapshot.profile = "python-cli".to_string();
    snapshot.effective_profile = "python-cli".to_string();
    snapshot.prompt_layout = "default".to_string();
    snapshot.contract_origin = "promoted_union".to_string();
    snapshot.assurance_level = "partial".to_string();
    snapshot.assurance_reason = "synthetic_reason".to_string();
    snapshot.profile_inferred = "python-cli".to_string();
    snapshot.profile_inference_source = "workspace".to_string();
    snapshot.requested_port = "3000".to_string();
    snapshot.runtime_acceptance_status = "pass".to_string();
    snapshot.final_acceptance_status = "partial".to_string();
    snapshot.release_gate_status = "partial".to_string();
    snapshot.profile_behavior_probe_status = "passed".to_string();
    snapshot.profile_behavior_probe_evidence_path = "probe.txt".to_string();
    snapshot.completion_contract_verification_enabled = true;
    snapshot.completion_contract_path_merge_enabled = true;
    snapshot.completion_contract_path = "contract.json".to_string();
    snapshot.completion_contract_generated = true;
    snapshot.external_contract_checked = true;
    snapshot.external_contract_ok = true;
    snapshot.release_gate_reasons = vec![
        "interaction_unverified:probe_unavailable".to_string(),
        "probe_dependency_missing".to_string(),
    ];
    snapshot.unverified_evidence = vec![
        "stateful_update_evidence:unverified:probe_unavailable".to_string(),
        "browser_interaction:unverified:terminal_state_not_reached".to_string(),
    ];
    snapshot.browser_readiness_applicable = true;
    snapshot.browser_readiness_execution_status = "failed".to_string();
    snapshot.browser_readiness_status = "failed".to_string();
    snapshot.browser_readiness_evidence_path = "browser.txt".to_string();
    snapshot.interaction_evidence_applicable = true;
    snapshot.interaction_evidence_execution_status = "failed".to_string();
    snapshot.interaction_evidence_status = "failed".to_string();
    snapshot.interaction_evidence_path = "interaction.txt".to_string();
    snapshot.probe_preflight_status = "failed".to_string();
    snapshot.probe_preflight_reason = "reason".to_string();
    snapshot.probe_preflight_remediation = "remediation".to_string();
    snapshot.probe_preflight_message = "message".to_string();
    snapshot.state_dimensions_changed = vec!["state".to_string()];
    snapshot.action_hooks = vec!["hook".to_string()];
    snapshot.surface_fit_summary = "fit".to_string();
    snapshot.surface_fit_guidance = "guidance".to_string();
    snapshot.text_entry_target = "target".to_string();
    snapshot.typed_token = "token".to_string();
    snapshot.token_echoed = "echoed".to_string();
    snapshot.text_input_state_change = "changed".to_string();
    snapshot.persistence_after_reload = "persisted".to_string();
    snapshot.persistence_after_reload_reason = "reason".to_string();
    snapshot.evidence_arbitration_summary =
        "static (probe infrastructure failure: synthetic)".to_string();
    snapshot.depth_profile_summary = "depth".to_string();
    snapshot.recovery_prompt_path = "prompt.txt".to_string();
    snapshot.recovery_ultra_plan_path = "plan.yaml".to_string();
    snapshot.suggested_recovery_command = "/resume".to_string();
    snapshot.suggested_recovery_yaml_command = "/resume plan.yaml".to_string();
    snapshot.plan_adherence_present = vec!["present".to_string()];
    snapshot.plan_adherence_missing = vec!["missing".to_string()];
    snapshot.planner_verify_normalization_count = 1;
    snapshot.planner_retry_count = 1;
    snapshot.planner_quality_warning_count = 1;
    snapshot.planner_quality_issue_count = 1;
    snapshot.planner_repaired = true;
    snapshot.planner_release_risk = true;
    snapshot.context_truncation_warning_count = 1;
    snapshot.compile_rollback_summaries = vec!["rollback".to_string()];
    let mut projection = project_completion(false, &snapshot);
    projection.command_completion = "failed".to_string();
    projection.status = "failed".to_string();
    projection.task_status = "failed".to_string();
    projection.release_gate = "partial".to_string();
    projection.release_gate_reasons = snapshot.release_gate_reasons;
    projection.unverified_evidence = snapshot.unverified_evidence;
    projection.evidence_arbitration_summary = snapshot.evidence_arbitration_summary;
    projection.surface_fit_guidance = snapshot.surface_fit_guidance;
    projection.compile_rollback_summaries = snapshot.compile_rollback_summaries;
    projection.plan_adherence_present = snapshot.plan_adherence_present;
    projection.plan_adherence_missing = snapshot.plan_adherence_missing;
    projection.recovery_prompt_path = snapshot.recovery_prompt_path;
    projection.recovery_ultra_plan_path = snapshot.recovery_ultra_plan_path;
    projection.suggested_recovery_command = snapshot.suggested_recovery_command;
    projection.suggested_recovery_yaml_command = snapshot.suggested_recovery_yaml_command;
    projection.release_quality_completion = "partial".to_string();
    projection.next_action = "fix_command_failure".to_string();
    projection.probe_preflight_status = "failed".to_string();
    projection.probe_preflight_reason = "reason".to_string();
    projection.probe_preflight_remediation = "remediation".to_string();
    projection
}

#[test]
fn every_rendered_summary_label_is_reserved() {
    const CHILD_ENV: &str = "COMMANDAGENT_ISSUE1079_LABEL_FIXTURE_CHILD";
    if std::env::var_os(CHILD_ENV).is_none() {
        let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "--exact",
                "every_rendered_summary_label_is_reserved",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD_ENV, "1")
            .env("NODE_ENV", "production")
            .output()
            .expect("run label fixture child");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "label fixture child failed: {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status
        );
        return;
    }
    use commandagent::eval_events::{
        append_completion_summary, append_run_summary, emit, write_run_summary,
        write_tui_command_completion_summary,
    };
    let projection = rich_projection();
    let dir = tempfile::tempdir().unwrap();
    let events = dir.path().join(".commandagent/runs/labels/events.jsonl");
    std::fs::create_dir_all(events.parent().unwrap()).unwrap();
    for event in [
        serde_json::json!({"event": "run_start", "profile": "python-cli", "ok": true}),
        serde_json::json!({
            "event": "profile_reinferred",
            "from_profile": "generic",
            "to_profile": "python-cli",
            "from": "workspace",
            "at_phase": 1,
        }),
        serde_json::json!({
            "event": "ultra_phase_start",
            "phase_id": "setup",
            "phase_index": 1,
            "total_phases": 2,
        }),
        serde_json::json!({
            "event": "ultra_phase_complete",
            "phase_id": "setup",
            "phase_index": 1,
            "total_phases": 2,
        }),
        serde_json::json!({
            "event": "ultra_phase_failed",
            "phase_id": "implement",
            "phase_index": 2,
            "total_phases": 2,
        }),
        serde_json::json!({
            "event": "provider_turn_duration",
            "caller_scope": "planner_step",
            "duration_ms": 20_000,
            "estimated_prompt_tokens_sent": 2000,
            "prompt_eval_count": 1200,
            "eval_count": 200,
            "prompt_eval_duration": 4_000_000_000u64,
            "eval_duration": 12_000_000_000u64,
            "load_duration": 2_000_000_000u64,
            "total_duration": 20_000_000_000u64,
            "provider_billed_cost_usd": "0.0012",
        }),
        serde_json::json!({
            "event": "dependency_build_lifecycle",
            "setup_duration_ms": 10_000,
        }),
        serde_json::json!({
            "event": "run_budget_summary",
            "record": "observed",
            "accounting_basis": "usage_tariff",
            "budget_id": "synthetic-wallet",
            "policy_sha256": "a".repeat(64),
            "workspace_sha256": "b".repeat(64),
            "limit_usd": "5",
            "spent_usd": "0.25",
            "held_usd": "0.01",
            "declared_tariff_charge_usd_total": "0.25",
            "sends": {"settled": 1, "reserved": 1, "started": 0, "unknown": 1},
            "unknown": [{"physical": 2, "cause": {"kind": "transport", "reason": "timeout"}}],
            "latch": {"cause": "unknown_billing", "physical": 2},
            "stop": {"kind": "limit", "limit": "cost_usd", "refusal": "Wallet(Budget(CostExceeded))"},
        }),
        serde_json::json!({
            "event": "structured_stages_summary",
            "record": "observed",
            "complete": false,
            "ledger_intact": false,
            "contract_sha256": "c".repeat(64),
            "run_nonce": "synthetic-nonce",
            "stages": [
                {
                    "stage": "alpha",
                    "target": "main",
                    "phase": "sealed",
                    "sealed": true,
                    "attempts": {"used": 1, "limit": 8},
                    "artifact": {"path": "out/alpha.json", "committed_sha256": "d".repeat(64)},
                },
                {
                    "stage": "beta",
                    "target": "main",
                    "phase": "proposed",
                    "sealed": false,
                    "attempts": {"used": 2, "limit": 8},
                    "artifact": {"path": "out/beta.json", "committed_sha256": null},
                },
            ],
        }),
        serde_json::json!({
            "event": "tui_command_stop",
            "effective_profile": "python-cli",
            "status": "failed",
            "ok": false,
            "stop_reason": "synthetic failure",
        }),
    ] {
        emit(Some(&events), event);
    }

    write_tui_command_completion_summary(
        Some(&events),
        "/ultra-plan-run",
        "synthetic failure",
        "failure_kind",
        "failed",
        &projection,
    );
    let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
    for expected in [
        "Provider billed cost:",
        "Run budget (",
        "Declared tariff charge:",
        "Run budget sends:",
        "Run budget unknown sends:",
        "Run budget latch:",
        "Run budget stop:",
        "Structured stages:",
        "Host env:",
    ] {
        assert!(summary.contains(expected), "missing {expected}: {summary}");
    }
    assert_inventory(&summary, "tui summary");

    let events2 = dir.path().join(".commandagent/runs/append/events.jsonl");
    std::fs::create_dir_all(events2.parent().unwrap()).unwrap();
    append_completion_summary(
        Some(&events2),
        "process",
        Some("action"),
        Some("/command"),
        "stop reason",
        "failure_kind",
        &projection,
    );
    let summary2 = std::fs::read_to_string(events2.parent().unwrap().join("summary.md")).unwrap();
    assert_inventory(&summary2, "completion summary");

    let events3 = dir.path().join(".commandagent/runs/plain/events.jsonl");
    write_run_summary(
        Some(&events3),
        "Status: failed\nResult: failed\nStop reason: synthetic failure\nPaths:\n- synthetic/path\nCommands:\n- synthetic-command\n",
    );
    append_run_summary(Some(&events3), "Status: failed\nLifecycle: process\n");
    let summary3 = std::fs::read_to_string(events3.parent().unwrap().join("summary.md")).unwrap();
    assert!(summary3.contains("Paths:"), "{summary3}");
    assert!(summary3.contains("Commands:"), "{summary3}");
    assert_inventory(&summary3, "plain summary");

    let card = commandagent::eval_events::render_terminal_summary_card(
        Some(&events),
        "synthetic failure",
        &projection,
    );
    assert_inventory(&card, "terminal summary card");
    let terminal_output =
        commandagent::eval_events::render_tui_completion_output("synthetic output", &projection);
    assert_inventory(&terminal_output, "terminal completion output");
    let failure = commandagent::eval_events::render_tui_command_failure_block(
        Some(&events),
        "synthetic failure",
        &projection,
    );
    assert_inventory(&failure, "terminal failure block");
}

#[test]
fn headless_summary_scrubs_verification_commands_and_label_spanning_values() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path();
    let state = workspace.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let events = workspace.join("run/events.jsonl");
    std::fs::create_dir_all(events.parent().unwrap()).unwrap();
    let part = "SYNTHETIC_HEADLESS_VALUE";
    let spanning = format!("- Stop reason: {part}_TAIL");
    let command = format!(
        "sk-synthetic-1234 AIzaSyntheticKey5678 api_key_synthetic /Users/synthetic-name/project {spanning}"
    );
    std::fs::write(
        &events,
        format!(
            "{}\n",
            serde_json::json!({
                "event": "verify_command_observed",
                "effective_command": command,
                "status": "failed",
            })
        ),
    )
    .unwrap();
    std::fs::write(
        workspace.join(".env"),
        format!("SYNTHETIC_API_KEY=\"{part}\"\nOTHER_SECRET_TOKEN=\"{spanning}\"\n"),
    )
    .unwrap();

    let output = std::process::Command::new(env!("CARGO_BIN_EXE_commandagent"))
        .args([
            "--offline",
            "--provider",
            "openai",
            "--model",
            "synthetic-model",
            "--planner-provider",
            "openai",
            "--planner-model",
            "synthetic-model",
            "--prompt",
            "hi",
            "--profile",
            "community-mini-app",
            "--cwd",
            workspace.to_str().unwrap(),
            "--state-dir",
            state.to_str().unwrap(),
            "--no-footer",
            "--summary-json",
        ])
        .env("COMMANDAGENT_EVAL_EVENTS", &events)
        .env_remove("OPENAI_API_KEY")
        .env_remove("GEMINI_API_KEY")
        .env_remove("LM_STUDIO_API_TOKEN")
        .env_remove("JEV_API_KEY")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let last = stdout.lines().last().expect("summary JSON line");
    let summary: serde_json::Value = serde_json::from_str(last).unwrap();
    assert_eq!(
        summary["schema_version"],
        "commandagent.headless-summary/v1",
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rendered = summary.to_string();
    for leaked in [
        part,
        "SYNTHETIC_HEADLESS",
        "sk-synthetic-1234",
        "AIzaSyntheticKey5678",
        "api_key_synthetic",
        "synthetic-name",
    ] {
        assert!(!rendered.contains(leaked), "{leaked} leaked: {rendered}");
    }
    assert!(rendered.contains("<redacted>"), "{rendered}");
    let commands = summary["verify_commands"].as_array().unwrap();
    assert!(
        commands.iter().any(|value| value
            .as_str()
            .unwrap_or_default()
            .contains("/Users/<user>/project")),
        "{rendered}"
    );
}

#[test]
fn verification_commands_are_heuristic_redacted_in_summary() {
    let dir = tempfile::tempdir().unwrap();
    let events = dir
        .path()
        .join(".commandagent/runs/heuristics/events.jsonl");
    std::fs::create_dir_all(events.parent().unwrap()).unwrap();
    for event in [
        serde_json::json!({
            "event": "verify_command_observed",
            "effective_command": "sk-synthetic-1234 AIzaSyntheticKey5678 api_key_synthetic /Users/synthetic-name/project",
            "status": "passed",
        }),
        serde_json::json!({
            "event": "tui_command_stop",
            "effective_profile": "python-cli",
            "status": "failed",
            "ok": false,
            "stop_reason": "synthetic failure",
        }),
    ] {
        commandagent::eval_events::emit(Some(&events), event);
    }
    commandagent::eval_events::write_run_summary(Some(&events), "Status: failed\n");
    let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
    for leaked in [
        "sk-synthetic-1234",
        "AIzaSyntheticKey5678",
        "api_key_synthetic",
        "synthetic-name",
    ] {
        assert!(!summary.contains(leaked), "{leaked} leaked: {summary}");
    }
    assert!(summary.contains("/Users/<user>/project"), "{summary}");
    assert!(summary.contains("<redacted>"), "{summary}");
}

#[test]
fn summary_scrubs_registered_values_before_transformations() {
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let events = dir
        .path()
        .join(".commandagent/runs/transforms/events.jsonl");
    std::fs::create_dir_all(events.parent().unwrap()).unwrap();
    let multiline = "SYNTHETIC_NEWLINE_ALPHA\nSYNTHETIC_NEWLINE_BETA";
    let spaced = "SYNTHETIC_SPACE_ALPHA  SYNTHETIC_SPACE_BETA";
    let boundary_secret = "SYNTHETIC_BOUNDARY_SECRET_ENDING";
    let long_command = format!("{}   {}", "x".repeat(495), boundary_secret);
    let combined = format!("/Users/synthetic-user/{multiline}/{spaced}/{boundary_secret}");
    std::fs::write(
        &events,
        format!(
            "{}\n{}\n",
            serde_json::json!({
                "event": "run_stop",
                "ok": false,
                "status": "failed",
                "stop_reason": format!("failed {multiline} and {spaced}"),
                "next_action": format!("resume {combined}"),
            }),
            serde_json::json!({
                "event": "verify_command_observed",
                "effective_command": long_command,
                "status": "failed",
            })
        ),
    )
    .unwrap();
    let mut catalog = SecretCatalog::new();
    for value in [multiline, spaced, boundary_secret, &combined] {
        catalog
            .register_credential("SYNTHETIC_API_KEY", value)
            .unwrap();
    }
    install_scope(catalog, Some(dir.path()), Some(&events));
    commandagent::eval_events::write_run_summary(
        Some(&events),
        &format!("Status: failed\nDetail: {multiline}\nSpaced: {spaced}\n"),
    );
    let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
    reset_scopes_for_tests();
    for value in [multiline, spaced, boundary_secret, &combined] {
        for part in value.split('\n') {
            if part.chars().count() >= 8 {
                assert!(
                    !summary.contains(part),
                    "fragment {part:?} leaked: {summary}"
                );
            }
        }
    }
    for fragment in [
        "SYNTHETIC_NEWLINE",
        "SYNTHETIC_SPACE",
        "SYNTHETIC_BOUNDARY",
        "synthetic-user",
    ] {
        assert!(!summary.contains(fragment), "{fragment} leaked: {summary}");
    }
}

#[test]
fn label_spanning_stop_reason_fallback_is_masked_whole_line() {
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let events = dir.path().join(".commandagent/runs/fallback/events.jsonl");
    let value = "SYNTHETIC_FALLBACK_VALUE_TAIL";
    let part = "SYNTHETIC_FALLBACK_VALUE";
    let english = format!("- Stop reason: {value}");
    let japanese = format!("- 停止理由: {value}");
    let mut catalog = SecretCatalog::new();
    for registered in [part, &english, &japanese] {
        catalog
            .register_credential("SYNTHETIC_API_KEY", registered)
            .unwrap();
    }
    install_scope(catalog, Some(dir.path()), Some(&events));
    commandagent::eval_events::write_run_summary(
        Some(&events),
        &format!("Status: failed\nStop reason: {value}\n"),
    );
    let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
    reset_scopes_for_tests();
    for forbidden in [&english, &japanese, part, value] {
        assert!(
            !summary.contains(forbidden),
            "leaked {forbidden:?}: {summary}"
        );
    }
    // Design v7: the labels stay; only the value and its pieces are masked.
    assert!(summary.contains("<redacted>"), "{summary}");

    // The append path must also keep the raw body until the joined document is
    // scrubbed once.
    let append_events = dir
        .path()
        .join(".commandagent/runs/fallback-append/events.jsonl");
    reset_scopes_for_tests();
    let mut append_catalog = SecretCatalog::new();
    for registered in [part, &english, &japanese] {
        append_catalog
            .register_credential("SYNTHETIC_API_KEY", registered)
            .unwrap();
    }
    install_scope(append_catalog, Some(dir.path()), Some(&append_events));
    commandagent::eval_events::append_run_summary(
        Some(&append_events),
        &format!("Status: failed\nStop reason: {value}\n"),
    );
    let appended =
        std::fs::read_to_string(append_events.parent().unwrap().join("summary.md")).unwrap();
    reset_scopes_for_tests();
    for forbidden in [&english, &japanese, part, value] {
        assert!(
            !appended.contains(forbidden),
            "append leaked {forbidden:?}: {appended}"
        );
    }
    // Design v7: the labels stay; only the value and its pieces are masked.
    assert!(appended.contains("<redacted>"), "{appended}");
}

#[test]
fn multiline_machine_body_stop_reason_is_scrubbed_before_first_line() {
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let events = dir.path().join(".commandagent/runs/multiline/events.jsonl");
    std::fs::create_dir_all(events.parent().unwrap()).unwrap();
    let head = "SYNTHETIC_MACHINE_HEAD_ALPHA";
    let tail = "SYNTHETIC_MACHINE_TAIL_BETA";
    let multiline = format!("{head}\n{tail}");
    let mut catalog = SecretCatalog::new();
    catalog
        .register_credential("SYNTHETIC_API_KEY", &multiline)
        .unwrap();
    install_scope(catalog, Some(dir.path()), Some(&events));
    commandagent::eval_events::write_run_summary(
        Some(&events),
        &format!("Status: failed\nStop reason: {multiline}\n"),
    );
    let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
    reset_scopes_for_tests();
    assert!(!summary.contains("SYNTHETIC_MACHINE"), "{summary}");
    assert!(summary.contains("<redacted>"), "{summary}");
}

#[test]
fn overlapping_registered_values_leave_no_fragment_in_summary() {
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let events = dir.path().join(".commandagent/runs/overlap/events.jsonl");
    std::fs::create_dir_all(events.parent().unwrap()).unwrap();
    let first = "H07_OVERLAP_ALPHA_BETA_LEFT";
    let second = "BETA_LEFT_RIGHT_GAMMA_END";
    let combined = "H07_OVERLAP_ALPHA_BETA_LEFT_RIGHT_GAMMA_END";
    std::fs::write(
        &events,
        format!(
            "{}\n",
            serde_json::json!({
                "event": "run_stop",
                "ok": false,
                "status": "failed",
                "stop_reason": format!("failed prefix {combined} suffix"),
                "next_action": format!("resume_with {combined}"),
            })
        ),
    )
    .unwrap();
    let mut catalog = SecretCatalog::new();
    catalog
        .register_credential("SYNTHETIC_API_KEY", first)
        .unwrap();
    catalog
        .register_credential("SYNTHETIC_API_KEY", second)
        .unwrap();
    install_scope(catalog, Some(dir.path()), Some(&events));
    commandagent::eval_events::write_run_summary(
        Some(&events),
        &format!("Status: failed\nDetail: prefix {combined} suffix\n"),
    );
    let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
    reset_scopes_for_tests();
    assert!(!summary.contains(combined), "{summary}");
    assert!(!summary.contains(first), "{summary}");
    assert!(!summary.contains(second), "{summary}");
    assert!(!summary.contains("OVERLAP_ALPHA"), "{summary}");
    assert!(!summary.contains("BETA_LEFT"), "{summary}");
    assert!(!summary.contains("RIGHT_GAMMA"), "{summary}");
    assert!(summary.contains("<redacted>"), "{summary}");
}

#[test]
fn a_spanning_summary_header_line_is_masked_whole() {
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let events = dir.path().join(".commandagent/runs/header/events.jsonl");
    std::fs::create_dir_all(events.parent().unwrap()).unwrap();

    commandagent::eval_events::write_run_summary(Some(&events), "Status: completed\n");
    let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
    let result_line = summary
        .lines()
        .find(|line| {
            line.starts_with("- ") && (line.contains("completed") || line.contains("完了"))
        })
        .unwrap()
        .to_string();
    assert!(result_line.contains("Result") || result_line.contains("結果"));

    let mut catalog = SecretCatalog::new();
    catalog
        .register_credential("SYNTHETIC_API_KEY", &result_line)
        .unwrap();
    install_scope(catalog, Some(dir.path()), Some(&events));
    commandagent::eval_events::write_run_summary(Some(&events), "Status: completed\n");
    let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
    reset_scopes_for_tests();

    assert!(!summary.contains(&result_line), "{summary}");
    assert!(summary.contains("<redacted>"), "{summary}");
    // Design v7 rule 3: the value spans the header label, so the last check
    // masks the whole document down to its headings and labels.
    assert!(summary.starts_with("Build: <redacted>\n"), "{summary}");
}

#[test]
fn summary_sink_masks_label_spanning_and_multiline_values_before_transforms() {
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let events = dir
        .path()
        .join(".commandagent/runs/completion/events.jsonl");
    std::fs::create_dir_all(events.parent().unwrap()).unwrap();

    let part = "SYNTHETIC_COMPLETION_VALUE";
    let command = format!("{part}_TAIL");
    let command_line = format!("Command: {command}");
    let failed_line = format!("TUI command failed: {part}_FAIL");
    let mut catalog = SecretCatalog::new();
    catalog
        .register_credential("SYNTHETIC_API_KEY", &command_line)
        .unwrap();
    catalog
        .register_credential("SYNTHETIC_API_KEY", &failed_line)
        .unwrap();
    catalog
        .register_credential("SYNTHETIC_API_KEY", part)
        .unwrap();
    let _scope = install_scope(catalog, Some(dir.path()), Some(&events));
    commandagent::sensitive_data::set_current(None);
    let projection = {
        let snapshot = commandagent::eval_events::CompletionSnapshot::empty();
        commandagent::eval_events::project_completion(false, &snapshot)
    };
    commandagent::eval_events::append_completion_summary(
        Some(&events),
        "tui_command",
        Some("synthetic"),
        Some(&command),
        &format!("{part}_FAIL"),
        "synthetic_failure",
        &projection,
    );
    let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
    reset_scopes_for_tests();
    assert!(!summary.contains(&command_line), "{summary}");
    assert!(!summary.contains(&failed_line), "{summary}");
    assert!(!summary.contains("SYNTHETIC_COMPLETION_VALUE"), "{summary}");
    // The value is masked before the cut (r6 B3), so the fixed label stays
    // and only the value becomes the marker.
    assert!(
        summary.contains("TUI command failed: <redacted>"),
        "{summary}"
    );

    // The same failure route with an unregistered stop reason must show the
    // TUI command failed label, so the negative assertion above is not vacuous.
    let control = tempfile::tempdir().unwrap();
    let control_events = control
        .path()
        .join(".commandagent/runs/completion-control/events.jsonl");
    std::fs::create_dir_all(control_events.parent().unwrap()).unwrap();
    commandagent::eval_events::append_completion_summary(
        Some(&control_events),
        "tui_command",
        Some("synthetic"),
        Some("/run-ultra"),
        "synthetic failure",
        "synthetic_failure",
        &projection,
    );
    let control_summary =
        std::fs::read_to_string(control_events.parent().unwrap().join("summary.md")).unwrap();
    assert!(
        control_summary.contains("TUI command failed: synthetic failure"),
        "{control_summary}"
    );
}

#[test]
fn summary_sink_scrubs_newline_crlf_space_and_boundary_secrets_before_caps() {
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let events = dir
        .path()
        .join(".commandagent/runs/transforms2/events.jsonl");
    let newline = "SYNTHETIC_LINE_ALPHA\nSYNTHETIC_LINE_BETA";
    let crlf = "SYNTHETIC_CRLF_ALPHA\r\nSYNTHETIC_CRLF_BETA";
    let spaced = "SYNTHETIC_SPACED_ALPHA  SYNTHETIC_SPACED_BETA";
    let boundary_head = "SYNTHETIC_BOUNDARY_HEAD";
    let boundary_tail = "SYNTHETIC_BOUNDARY_TAIL";
    let boundary = format!("{boundary_head}\n{boundary_tail}");
    let mut catalog = SecretCatalog::new();
    for value in [newline, crlf, spaced, boundary.as_str()] {
        catalog
            .register_credential("SYNTHETIC_API_KEY", value)
            .unwrap();
    }
    let _scope = install_scope(catalog, Some(dir.path()), Some(&events));
    let long = "z".repeat(7_800);
    let body = format!(
        "Status: failed\nNewline: {newline}\nCrlf: {crlf}\nSpaced: {spaced}\nHead: {long}{boundary_head}\n{boundary_tail}\n"
    );
    commandagent::eval_events::write_run_summary(Some(&events), &body);
    let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
    reset_scopes_for_tests();
    for leaked in [
        "SYNTHETIC_LINE_ALPHA",
        "SYNTHETIC_LINE_BETA",
        "SYNTHETIC_CRLF_ALPHA",
        "SYNTHETIC_CRLF_BETA",
        "SYNTHETIC_SPACED_ALPHA",
        "SYNTHETIC_SPACED_BETA",
        boundary_head,
        boundary_tail,
    ] {
        assert!(!summary.contains(leaked), "{leaked} leaked: {summary}");
    }
}

#[test]
#[ignore = "Issue #1414: the terminal summary card is outside #1079 (summary.md and transcript); develop behaves the same"]
fn terminal_display_sinks_use_path_scope_and_scrub_before_normalization() {
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let events = dir.path().join(".commandagent/runs/terminal/events.jsonl");
    std::fs::create_dir_all(events.parent().unwrap()).unwrap();
    let head = "SYNTHETIC_TERMINAL_HEAD_ALPHA";
    let tail = "SYNTHETIC_TERMINAL_TAIL_BETA";
    let multiline = format!("{head}\r\n{tail}");
    let spaced = "SYNTHETIC_TERMINAL_SPACE_A  SYNTHETIC_TERMINAL_SPACE_B";
    let boundary_secret = "SYNTHETIC_TERMINAL_BOUNDARY_END";
    let long_command = format!("{}   {boundary_secret}", "x".repeat(495));
    let span_part = "SYNTHETIC_CARD_SPAN";
    let span_line = format!("- Primary stop reason: {span_part}_TAIL");
    let failure_line = format!("Primary stop reason: {span_part}_FAIL");
    let mut catalog = SecretCatalog::new();
    for value in [
        multiline.as_str(),
        spaced,
        boundary_secret,
        long_command.as_str(),
        span_line.as_str(),
        failure_line.as_str(),
        span_part,
    ] {
        catalog
            .register_credential("SYNTHETIC_API_KEY", value)
            .unwrap();
    }
    let _scope = install_scope(catalog, Some(dir.path()), Some(&events));
    commandagent::sensitive_data::set_current(None);
    let projection = {
        let snapshot = commandagent::eval_events::CompletionSnapshot::empty();
        commandagent::eval_events::project_completion(false, &snapshot)
    };
    let card = commandagent::eval_events::render_terminal_summary_card(
        Some(&events),
        &format!("failed {multiline} {spaced}"),
        &projection,
    );
    assert!(!card.contains("SYNTHETIC_TERMINAL"), "{card}");
    assert!(!card.contains(span_part), "{card}");
    let spanning_card = commandagent::eval_events::render_terminal_summary_card(
        Some(&events),
        &format!("{span_part}_TAIL"),
        &projection,
    );
    assert!(!spanning_card.contains(span_part), "{spanning_card}");
    assert!(
        !spanning_card.contains("Primary stop reason:"),
        "{spanning_card}"
    );
    let boundary_card = commandagent::eval_events::render_terminal_summary_card(
        Some(&events),
        &long_command,
        &projection,
    );
    assert!(
        !boundary_card.contains("SYNTHETIC_TERMINAL_BOUNDARY"),
        "{boundary_card}"
    );

    let event = serde_json::json!({
        "event": "run_stop",
        "ok": false,
        "status": "failed",
        "primary_reason": format!("failed {multiline} {spaced}"),
    });
    std::fs::write(&events, format!("{event}\n")).unwrap();
    let block = commandagent::eval_events::render_tui_command_failure_block(
        Some(&events),
        "fallback",
        &projection,
    );
    assert!(!block.contains("SYNTHETIC_TERMINAL"), "{block}");
    assert!(!block.contains(span_part), "{block}");
    let span_event = serde_json::json!({
        "event": "run_stop",
        "ok": false,
        "status": "failed",
        "primary_reason": format!("{span_part}_FAIL"),
    });
    std::fs::write(&events, format!("{span_event}\n")).unwrap();
    let spanning_block = commandagent::eval_events::render_tui_command_failure_block(
        Some(&events),
        "fallback",
        &projection,
    );
    reset_scopes_for_tests();
    assert!(!spanning_block.contains(span_part), "{spanning_block}");
    assert!(
        !spanning_block.contains("Primary stop reason:"),
        "{spanning_block}"
    );
}

#[test]
fn completion_summary_sink_scrubs_transform_sensitive_secrets_before_caps() {
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let events = dir
        .path()
        .join(".commandagent/runs/completion-transforms/events.jsonl");
    std::fs::create_dir_all(events.parent().unwrap()).unwrap();
    let newline = "SYNTHETIC_COMPLETION_LINE_A\nSYNTHETIC_COMPLETION_LINE_B";
    let crlf = "SYNTHETIC_COMPLETION_CRLF_A\r\nSYNTHETIC_COMPLETION_CRLF_B";
    let spaced = "SYNTHETIC_COMPLETION_SPACE_A  SYNTHETIC_COMPLETION_SPACE_B";
    let boundary = "SYNTHETIC_COMPLETION_BOUNDARY_END";
    let mut catalog = SecretCatalog::new();
    for value in [newline, crlf, spaced, boundary] {
        catalog
            .register_credential("SYNTHETIC_API_KEY", value)
            .unwrap();
    }
    install_scope(catalog, Some(dir.path()), Some(&events));
    commandagent::sensitive_data::set_current(None);
    let projection = {
        let snapshot = commandagent::eval_events::CompletionSnapshot::empty();
        commandagent::eval_events::project_completion(false, &snapshot)
    };
    let stop_reason = format!(
        "failed {newline} {crlf} {spaced} {} {boundary}",
        "y".repeat(480)
    );
    commandagent::eval_events::append_completion_summary(
        Some(&events),
        "tui_command",
        None,
        Some("/run-ultra"),
        &stop_reason,
        "verification_failed",
        &projection,
    );
    let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
    reset_scopes_for_tests();
    for leaked in [
        "SYNTHETIC_COMPLETION_LINE",
        "SYNTHETIC_COMPLETION_CRLF",
        "SYNTHETIC_COMPLETION_SPACE",
        "SYNTHETIC_COMPLETION_BOUNDARY",
    ] {
        assert!(!summary.contains(leaked), "{leaked} leaked: {summary}");
    }
    assert!(summary.contains("<redacted>"), "{summary}");
}

#[test]
fn secret_free_public_snippet_entries_match_pre_fix6_output() {
    let sample = "first line\n  indented\tline  with   gaps\r\nsecond\t\tline  end  ";
    let flat = "first line indented line with gaps second line end";
    assert_eq!(commandagent::eval_events::body_snippet(sample), flat);
    assert_eq!(
        commandagent::eval_events::body_snippet_whole_tokens(sample),
        flat
    );

    let parts = commandagent::eval_events::StopReasonParts {
        free_text: " first line\n  indented\tline  with   gaps\r\nsecond\tline ".to_string(),
        paths: vec![
            "/Users/example/project\n  src  file".to_string(),
            "  ".to_string(),
            "/tmp/a\n  b  c".to_string(),
        ],
        commands: vec!["cmd\n\targ   1".to_string()],
    };
    assert_eq!(
        commandagent::eval_events::render_stop_reason(&parts),
        "first line indented line with gaps second line\nPaths:\n- /Users/<user>/project src file\n- /tmp/a b c\nCommands:\n- cmd arg 1"
    );
    let raw = "first line\n  indented\tline  with   gaps\r\nsecond\tline\nPaths:\n- /Users/example/project\nCommands:\n- cmd";
    assert_eq!(
        commandagent::eval_events::render_stop_reason_text(raw),
        "first line indented line with gaps second line\nPaths:\n- /Users/<user>/project\nCommands:\n- cmd"
    );
}

#[test]
fn json_lenient_scrub_keeps_hidden_home_paths_without_registered_values() {
    let context =
        commandagent::sensitive_data::RedactionContext::from_catalog(SecretCatalog::new());
    let original = serde_json::json!({
        "schema_version": "doctor-report/v1",
        "path": "/home/.name/config.toml",
        "nested": {
            "path": "/home/.hidden/nested/file.toml",
            "items": ["/home/.array/item", {"env": "OPENAI_API_KEY"}],
        }
    });
    let mut value = original.clone();
    context.scrub_value_lenient(&mut value);
    assert_eq!(value, original);
}

#[test]
fn summary_header_and_machine_details_scrub_multiline_header_values() {
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let events = dir.path().join(".commandagent/runs/headers/events.jsonl");
    let part_a = "SYNTHETIC_HEADER_PART_A";
    let part_b = "SYNTHETIC_HEADER_PART_B";
    let part_c = "SYNTHETIC_HEADER_PART_C";
    let secret = format!("{part_a}  {part_b}\r\n  {part_c}");
    let mut catalog = SecretCatalog::new();
    catalog
        .register_credential("SYNTHETIC_API_KEY", &secret)
        .unwrap();
    for prefix in [
        "- Result: ",
        "- 結果: ",
        "- Assurance: ",
        "- 保証: ",
        "- Gate: ",
        "- ゲート: ",
        "- Next action: ",
        "- 次の一手: ",
        "- Stop reason: ",
        "- 停止理由: ",
    ] {
        catalog
            .register_credential("SYNTHETIC_API_KEY", &format!("{prefix}{part_a}"))
            .unwrap();
    }
    install_scope(catalog, Some(dir.path()), Some(&events));
    commandagent::sensitive_data::set_current(None);
    commandagent::eval_events::write_run_summary(
        Some(&events),
        &format!(
            "Status: {secret}\nAssurance: {secret}\nRelease gate: {secret}\nStop reason: {secret}\nNext action: {secret}\n"
        ),
    );
    let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
    reset_scopes_for_tests();
    for leaked in [part_a, part_b, part_c, "SYNTHETIC_HEADER"] {
        assert!(!summary.contains(leaked), "{leaked} leaked: {summary}");
    }
    assert!(summary.contains("<redacted>"), "{summary}");
    for label in [
        "\nStatus:",
        "\nAssurance:",
        "\nRelease gate:",
        "\nStop reason:",
        "\nNext action:",
    ] {
        assert!(
            summary.matches(label).count() <= 1,
            "{label} duplicated in header prefill: {summary}"
        );
    }
}

#[test]
fn run_budget_label_substring_values_are_registrable_and_scrubbed() {
    let _guard = registry_guard();
    for value in [
        "Run budget (usage_tariff): synthetic secret value",
        "Run budget (basis, synthetic-id) extra text",
        "Run budget (basis) extra (parenthesized)",
    ] {
        assert!(!collides_with_fixed_identifier(value), "{value}");
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("SYNTHETIC_API_KEY", value)
            .unwrap();
        let rendered = catalog.scrub(&format!("before {value} after"));
        assert!(!rendered.contains(value), "{rendered}");
        assert!(rendered.contains("<redacted>"), "{rendered}");
    }
    for label in [
        "Run budget (",
        "Run budget (usage_tariff)",
        "Run budget (basis, id):",
    ] {
        assert!(collides_with_fixed_identifier(label), "{label}");
        assert!(
            SecretCatalog::new()
                .register_credential("SYNTHETIC_API_KEY", label)
                .is_err(),
            "{label}"
        );
    }
    for value in ["Run budget (basis\nmore)", "Run budget (basis\r\nmore)"] {
        assert!(!collides_with_fixed_identifier(value), "{value:?}");
        let mut catalog = SecretCatalog::new();
        assert!(
            catalog
                .register_credential("SYNTHETIC_API_KEY", value)
                .is_ok(),
            "{value:?}"
        );
    }
}

#[test]
fn summary_headers_use_the_same_empty_label_selection_on_all_three_paths() {
    let _guard = registry_guard();
    for path_kind in ["write", "append", "completion-marked"] {
        reset_scopes_for_tests();
        let secret = "SYNTHETIC_EMPTY_LABEL_VALUE_TAIL";
        let body = format!(
            "Status:\nStatus: {secret}\nAssurance:\nAssurance: {secret}\nRelease gate:\nRelease gate: {secret}\nStop reason:\nStop reason: {secret}\nNext action:\nNext action: {secret}\n"
        );
        let control = tempfile::tempdir().unwrap();
        let control_events = control.path().join("events.jsonl");
        commandagent::eval_events::write_run_summary(Some(&control_events), &body);
        let control_summary =
            std::fs::read_to_string(control_events.parent().unwrap().join("summary.md")).unwrap();
        let header_lines = control_summary
            .lines()
            .filter(|line| line.starts_with("- ") && line.contains(secret))
            .map(ToOwned::to_owned)
            .collect::<Vec<_>>();
        assert_eq!(header_lines.len(), 5, "{control_summary}");

        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join(".commandagent/runs/b2/events.jsonl");
        std::fs::create_dir_all(events.parent().unwrap()).unwrap();
        let mut catalog = SecretCatalog::new();
        for line in &header_lines {
            catalog
                .register_credential("SYNTHETIC_API_KEY", line)
                .unwrap();
        }
        catalog
            .register_credential("SYNTHETIC_API_KEY", secret)
            .unwrap();
        install_scope(catalog, Some(dir.path()), Some(&events));
        commandagent::sensitive_data::set_current(None);
        let projection = {
            let snapshot = commandagent::eval_events::CompletionSnapshot::empty();
            commandagent::eval_events::project_completion(false, &snapshot)
        };
        match path_kind {
            "write" => {
                commandagent::eval_events::write_run_summary(Some(&events), &body);
            }
            "append" => {
                commandagent::eval_events::append_run_summary(Some(&events), &body);
            }
            "completion-marked" => {
                std::fs::write(events.parent().unwrap().join("summary.md"), &body).unwrap();
                commandagent::eval_events::append_completion_summary(
                    Some(&events),
                    "process",
                    Some("action"),
                    Some("/command"),
                    "synthetic failure",
                    "synthetic_failure",
                    &projection,
                );
            }
            _ => unreachable!(),
        }
        let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
        reset_scopes_for_tests();
        assert!(!summary.contains(secret), "{path_kind}: {summary}");
        for line in &header_lines {
            // Design v7: the fixed label prefix may stay; the line does not.
            assert!(!summary.contains(line), "{path_kind}: {line}: {summary}");
        }
    }
}

fn fold_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A Gate 3/Gate 4 terminal fixture: a real pinned pack under an extension
/// root, a config whose state dir may carry a registered value, and the
/// identity/terminal/sheet the REPL passes to `present_and_record_terminal`.
struct GateTerminal {
    _temp: tempfile::TempDir,
    extension: std::path::PathBuf,
    config: commandagent::config::Config,
    identity: commandagent::tui::boundary_shell::confirmation::ConfirmationIdentity,
    terminal: commandagent::tui::boundary_shell::acceptance::TerminalPresentation,
    context: commandagent::tui::repl::pack_selection::ReplPackContext,
    sheet_path: std::path::PathBuf,
}

impl GateTerminal {
    fn new(state_secret: Option<&str>) -> Self {
        use commandagent::planner::adjudication::contract::IntentId;
        use commandagent::planner::pack::catalog::{PackLocator, PackSource};
        use commandagent::planner::profile::ProfileId;
        use commandagent::tui::boundary_shell::acceptance::TerminalPresentation;
        use commandagent::tui::boundary_shell::band_catalog;
        use commandagent::tui::boundary_shell::confirmation::{
            ConfirmationIdentity, ExecutionPins, PackSelection,
        };
        use commandagent::tui::boundary_shell::family_catalog::TaskFamilyId;
        use commandagent::tui::boundary_shell::route::{RouteBasis, RouteCandidate};
        use commandagent::tui::boundary_shell::sheet::{self, GeneratedSheet};
        use commandagent::tui::repl::pack_selection::ReplPackContext;

        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        let extension = temp.path().join("extension");
        std::fs::create_dir_all(&workspace).unwrap();
        let base = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("packs/cli-assist/1.0.0/assist.yaml"),
        )
        .unwrap();
        let bytes = format!(
            "{}\n# marker: issue1079-r6\n",
            base.replacen("id: cli-assist", "id: canary-pack", 1)
        );
        let pack_dir = extension.join("canary-pack/1.0.0");
        std::fs::create_dir_all(&pack_dir).unwrap();
        std::fs::write(pack_dir.join("assist.yaml"), &bytes).unwrap();
        let hash = commandagent::planner::pack::exact_byte_hash(Some(bytes.as_bytes()), None);
        std::fs::write(pack_dir.join("pack.sha256"), format!("{hash}\n")).unwrap();

        let mut config =
            commandagent::config::Config::from_cli(commandagent::cli::Cli::parse_from([
                "commandagent",
                "--cwd",
                workspace.to_str().unwrap(),
                "--profile",
                "python-cli",
                "--intent",
                "create",
            ]))
            .unwrap();
        config.state_dir = match state_secret {
            Some(secret) => temp.path().join(format!("state-{secret}")),
            None => temp.path().join("state"),
        };
        let locator = PackLocator::with_extension_root(&workspace, Some(extension.clone()));
        let route = RouteCandidate {
            profile: ProfileId::PythonCli,
            intent: IntentId::Create,
            family: TaskFamilyId::Filter,
            bases: vec![RouteBasis {
                rule: "fixture",
                observation: "synthetic".to_string(),
            }],
            contract_ref: "docs/python-cli-profile-contract.md",
        };
        let band =
            band_catalog::value_for("python-cli", IntentId::Create, TaskFamilyId::Filter).unwrap();
        let pins = ExecutionPins {
            planner_provider: "ollama".to_string(),
            planner_model: "planner".to_string(),
            executor_provider: "ollama".to_string(),
            executor_model: "executor".to_string(),
            preset: "profile".to_string(),
            think: None,
        };
        let selection = PackSelection::Pinned {
            id: "canary-pack".to_string(),
            version: "1.0.0".to_string(),
            hash,
            point: "cli-validation".to_string(),
            source: PackSource::Local,
        };
        let identity = ConfirmationIdentity::new_with_locator(
            "Python CLI filter".to_string(),
            &workspace,
            &route,
            band,
            pins,
            selection,
            &locator,
        )
        .unwrap();
        let terminal = TerminalPresentation::new(
            identity.card_hash().unwrap(),
            "# sheet\n\n- Command succeeded: false\n\n## 5. Stop reason\nSYNTHETIC_STOP_SECRET_42 (in phase two)".to_string(),
            false,
            Some("SYNTHETIC_STOP_SECRET_42 (in phase two)".to_string()),
        )
        .unwrap();
        let generated = GeneratedSheet {
            markdown: "# sheet".to_string(),
            full: false,
            section5: Some("failed".to_string()),
        };
        let sheet_path = sheet::persist(&config.state_dir, &identity, &generated).unwrap();
        let context = ReplPackContext::new(workspace.clone(), Some(extension.clone()));
        Self {
            _temp: temp,
            extension,
            config,
            identity,
            terminal,
            context,
            sheet_path,
        }
    }

    fn present(&self) -> String {
        commandagent::tui::repl::present_and_record_terminal_for_test(
            &self.config,
            &self.identity,
            &self.terminal,
            &self.context,
            &self.sheet_path,
        )
        .unwrap()
    }

    fn transcript(&self) -> String {
        std::fs::read_to_string(self.config.state_dir.join("boundary-transcript.md")).unwrap()
    }

    fn move_pack(&self) {
        std::fs::rename(
            self.extension.join("canary-pack"),
            self.extension.join("canary-pack-moved"),
        )
        .unwrap();
    }
}

/// Issue #1079 r6 B1: the last check reads the text `transcript::append`
/// actually writes (the `## Gate` heading and the tail of the previous entry),
/// so a value spanning the heading or the body is masked in transcript and
/// display alike.
#[test]
fn gate_transcript_and_display_apply_the_last_check_to_the_written_entry() {
    let _guard = registry_guard();
    let cases = [
        (
            "## Gate 4\n\n# Gate 4 — Failure and next action\n\n- 通過: なし",
            false,
        ),
        (
            "## Gate 4\n\n# Gate 4 — Failure and next action\n\n- 実行後の検証パック再確認に失敗しました:",
            true,
        ),
    ];
    for (value, failing) in cases {
        let fixture = GateTerminal::new(None);
        reset_scopes_for_tests();
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("SYNTHETIC_API_KEY", value)
            .unwrap();
        let _scope = install_scope(
            catalog,
            Some(&fixture.config.workspace_root),
            fixture.config.eval_events_path.as_deref(),
        );
        if failing {
            fixture.move_pack();
        }
        let _ = fixture.present();
        let display = fixture.present();
        reset_scopes_for_tests();
        let transcript = fixture.transcript();
        for (name, text) in [("transcript", &transcript), ("display", &display)] {
            assert!(
                !text.contains(value.trim()),
                "{name} kept the registered value {value:?} (failing={failing}): {text}"
            );
            assert!(
                !fold_whitespace(text).contains(&fold_whitespace(value)),
                "{name} kept the folded registered value {value:?} (failing={failing}): {text}"
            );
        }
    }
}

/// Issue #1079 fix1 B1: a value spanning the previous entry's tail and the
/// next `## Gate` heading is broken by a separator line before appending, and
/// the whole-mask marker is never empty.
#[test]
fn gate_transcript_breaks_a_value_spanning_previous_tail_and_next_heading() {
    let _guard = registry_guard();
    for value in [".md\n\n\n## Gate 4", ".md ## Gate 4"] {
        let fixture = GateTerminal::new(None);
        reset_scopes_for_tests();
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("SYNTHETIC_API_KEY", value)
            .unwrap();
        let plain = catalog.clone();
        let _scope = install_scope(
            catalog,
            Some(&fixture.config.workspace_root),
            fixture.config.eval_events_path.as_deref(),
        );
        let _first = fixture.present();
        let display = fixture.present();
        reset_scopes_for_tests();
        let transcript = fixture.transcript();
        for (name, text) in [("transcript", &transcript), ("display", &display)] {
            assert!(!text.contains(value), "{name} kept {value:?}: {text}");
            assert!(
                !fold_whitespace(text).contains(&fold_whitespace(value)),
                "{name} kept the folded {value:?}: {text}"
            );
            assert!(
                !text.contains("# Gate 4 — Failure and next action\n\n\n"),
                "{name} has an empty whole-mask marker: {text}"
            );
            assert!(
                !text.contains("Sheet path: \n"),
                "{name} has an empty whole-mask marker: {text}"
            );
        }
        let context = commandagent::sensitive_data::RedactionContext::from_catalog(plain);
        assert!(
            !commandagent::sensitive_data::report_still_holds(&context, &transcript),
            "the actual transcript still holds the registered value: {transcript}"
        );
        let marker = commandagent::sensitive_data::safe_masking_marker(&context, |marker| {
            vec![commandagent::eval_events::masked_gate_transcript(
                false, marker,
            )]
        });
        assert!(
            marker.is_some_and(|marker| !marker.is_empty()),
            "safe masking marker was empty"
        );
    }
}

/// Issue #1079 fix1 B2: the terminal scope resolves the events path, then the
/// workspace root, then the current scope, and that same report masks the
/// pack-change reason.
#[test]
fn gate_terminal_uses_the_workspace_scope_before_another_current_run() {
    let _guard = registry_guard();
    let workspace_secret = "SYNTHETIC_STOP_SECRET_42";
    let pack_identity = "canary-pack@1.0.0";
    for failing in [false, true] {
        let mut fixture = GateTerminal::new(None);
        fixture.config.eval_events_path = None;
        reset_scopes_for_tests();
        let mut workspace_catalog = SecretCatalog::new();
        for value in [workspace_secret, pack_identity] {
            workspace_catalog
                .register_credential("SYNTHETIC_API_KEY", value)
                .unwrap();
        }
        let _workspace_scope = install_scope(
            workspace_catalog,
            Some(&fixture.config.workspace_root),
            None,
        );
        let other = tempfile::tempdir().unwrap();
        let mut other_catalog = SecretCatalog::new();
        other_catalog
            .register_credential("SYNTHETIC_API_KEY", "SYNTHETIC_OTHER_RUN_SECRET_99")
            .unwrap();
        let _other_scope = install_scope(other_catalog, Some(other.path()), None);
        if failing {
            fixture.move_pack();
        }
        let display = fixture.present();
        reset_scopes_for_tests();
        let transcript = fixture.transcript();
        for (name, text) in [("transcript", &transcript), ("display", &display)] {
            assert!(
                !text.contains(workspace_secret),
                "{name} did not mask the workspace scope value (failing={failing}): {text}"
            );
            assert!(
                text.contains("<redacted>"),
                "{name} has no marker (failing={failing}): {text}"
            );
            if failing {
                assert!(
                    !text.contains(pack_identity),
                    "{name} leaked the pack-change reason's registered value: {text}"
                );
            }
        }
    }
}

/// Issue #1079 fix3: the separator line must not share any character with a
/// registered value, so a value spanning the previous tail and the separator
/// does not remain in the transcript.
#[test]
fn gate_separator_line_does_not_complete_a_value_spanning_the_previous_tail() {
    let _guard = registry_guard();
    let value = ".md\n\n\n--";
    let fixture = GateTerminal::new(None);
    reset_scopes_for_tests();
    let mut catalog = SecretCatalog::new();
    catalog
        .register_credential("SYNTHETIC_API_KEY", value)
        .unwrap();
    let _scope = install_scope(
        catalog,
        Some(&fixture.config.workspace_root),
        fixture.config.eval_events_path.as_deref(),
    );
    let _ = fixture.present();
    let display = fixture.present();
    reset_scopes_for_tests();
    let transcript = fixture.transcript();
    for (name, text) in [("transcript", &transcript), ("display", &display)] {
        assert!(!text.contains(value), "{name} kept {value:?}: {text}");
        assert!(
            !fold_whitespace(text).contains(&fold_whitespace(value)),
            "{name} kept the folded {value:?}: {text}"
        );
    }
}

/// Issue #1079 fix3: a value that would span the separator line and the next
/// `## Gate` heading must not reach the transcript or make the marker search
/// panic.
#[test]
fn gate_separator_line_avoids_a_value_across_the_heading() {
    let _guard = registry_guard();
    for value in ["--\n\n## Gate 4", "-\n\n## Gate 4"] {
        let fixture = GateTerminal::new(None);
        reset_scopes_for_tests();
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("SYNTHETIC_API_KEY", value)
            .unwrap();
        let _scope = install_scope(
            catalog,
            Some(&fixture.config.workspace_root),
            fixture.config.eval_events_path.as_deref(),
        );
        let _ = fixture.present();
        let display = fixture.present();
        reset_scopes_for_tests();
        let transcript = fixture.transcript();
        for (name, text) in [("transcript", &transcript), ("display", &display)] {
            assert!(!text.contains(value), "{name} kept {value:?}: {text}");
            assert!(
                !fold_whitespace(text).contains(&fold_whitespace(value)),
                "{name} kept the folded {value:?}: {text}"
            );
        }
    }
}

/// Issue #1079 fix2: a registered value in the previous entry must not flip
/// the next entry to the whole mask and create a new value spanning the entry
/// boundary.
#[test]
fn gate_second_entry_with_previous_registered_value_keeps_its_lines() {
    let _guard = registry_guard();
    let v1 = "SYNTHETIC_STOP_SECRET_42";
    let v2 = ".md\n\n\n## Gate 4\n\n# Gate 4 — Failure and next action\n\n<red";
    let fixture = GateTerminal::new(None);
    reset_scopes_for_tests();
    let first = fixture.present();
    assert!(
        first.contains("# Gate 4 — Failure and next action"),
        "{first}"
    );

    let mut catalog = SecretCatalog::new();
    for value in [v1, v2] {
        catalog
            .register_credential("SYNTHETIC_API_KEY", value)
            .unwrap();
    }
    let _scope = install_scope(
        catalog,
        Some(&fixture.config.workspace_root),
        fixture.config.eval_events_path.as_deref(),
    );
    let display = fixture.present();
    reset_scopes_for_tests();
    let transcript = fixture.transcript();

    assert!(!transcript.contains(v2), "transcript kept V2: {transcript}");
    assert!(
        !fold_whitespace(&transcript).contains(&fold_whitespace(v2)),
        "transcript kept folded V2: {transcript}"
    );
    assert!(!display.contains(v2), "display kept V2: {display}");
    assert!(
        display.contains("- 通過:"),
        "the second display was whole-masked: {display}"
    );
    assert!(
        !display.contains("# Gate 4 — Failure and next action\n\n<redacted>"),
        "the second display was whole-masked: {display}"
    );
}

/// Issue #1079 r6 B1/B2: a value spanning the fixed heading and body is
/// masked down to the skeleton, and the marker of that whole mask is chosen so
/// it does not itself contain a registered value.
#[test]
fn gate_whole_mask_uses_a_marker_without_a_registered_value() {
    let _guard = registry_guard();
    let spanning = "## Gate 4\n\n# Gate 4 — Failure and next action\n\n- 通過: なし";
    let marker_fragment = "edacted>";
    let fixture = GateTerminal::new(None);
    reset_scopes_for_tests();
    let mut catalog = SecretCatalog::new();
    for value in [spanning, marker_fragment] {
        catalog
            .register_credential("SYNTHETIC_API_KEY", value)
            .unwrap();
    }
    let _scope = install_scope(
        catalog,
        Some(&fixture.config.workspace_root),
        fixture.config.eval_events_path.as_deref(),
    );
    let _ = fixture.present();
    let display = fixture.present();
    reset_scopes_for_tests();
    let transcript = fixture.transcript();
    for (name, text) in [("transcript", &transcript), ("display", &display)] {
        for forbidden in [spanning, marker_fragment] {
            assert!(
                !text.contains(forbidden),
                "{name} kept {forbidden:?} after the whole mask: {text}"
            );
        }
        assert!(
            text.contains("# Gate 4 — Failure and next action\n\n[redacted]"),
            "{name} did not choose a marker clear of the registered value: {text}"
        );
    }
}

/// Issue #1079 r6 B3: both completion-summary entry points enter their path's
/// report catalog before the stop reason is rendered, masked, and cut.
#[test]
fn completion_summary_enters_the_path_report_catalog_at_entry() {
    use commandagent::eval_events::{CompletionSnapshot, project_completion};
    let _guard = registry_guard();
    let projection = project_completion(false, &CompletionSnapshot::empty());
    let path_secret = "/Users/synthetic-r6/SYNTHETIC_SECRET_42/key.pem";
    let stop_reason = format!("phase failed\nPaths:\n- {path_secret}");

    for entry in ["append", "tui"] {
        reset_scopes_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join(".commandagent/runs/cut/events.jsonl");
        std::fs::create_dir_all(events.parent().unwrap()).unwrap();
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("SYNTHETIC_API_KEY", path_secret)
            .unwrap();
        install_scope(catalog, Some(dir.path()), Some(&events));
        commandagent::sensitive_data::set_current(None);
        match entry {
            "append" => commandagent::eval_events::append_completion_summary(
                Some(&events),
                "tui_command",
                None,
                Some("/run-ultra"),
                &stop_reason,
                "failed",
                &projection,
            ),
            "tui" => commandagent::eval_events::write_tui_command_completion_summary(
                Some(&events),
                "/run-ultra",
                &stop_reason,
                "command_failed",
                "failed",
                &projection,
            ),
            _ => unreachable!(),
        }
        let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
        reset_scopes_for_tests();
        for leaked in [path_secret, "SYNTHETIC_SECRET_42"] {
            assert!(
                !summary.contains(leaked),
                "{entry}: {leaked} leaked: {summary}"
            );
        }
    }
}

/// Issue #1079 r6 B4: `redact_stop_reason_detail` masks with the catalog
/// before the home-path and `sk-` heuristics rewrite the value, so the
/// registered value is not left behind by the rewrite.
#[test]
fn stop_reason_detail_is_masked_before_the_heuristic_rewrites_it() {
    use commandagent::eval_events::{CompletionSnapshot, project_completion};
    let _guard = registry_guard();
    let projection = project_completion(false, &CompletionSnapshot::empty());
    let cases = [
        (
            "/Users/synthetic-r6/SYNTHETIC_SECRET_42/key.pem",
            "phase failed\nPaths:\n- /Users/synthetic-r6/SYNTHETIC_SECRET_42/key.pem",
            "SYNTHETIC_SECRET_42",
        ),
        (
            "sk-synthetic-r6 SYNTHETIC_SECRET_42",
            "phase failed\nCommands:\n- sk-synthetic-r6 SYNTHETIC_SECRET_42",
            "SYNTHETIC_SECRET_42",
        ),
    ];
    for (value, stop_reason, fragment) in cases {
        reset_scopes_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join(".commandagent/runs/detail/events.jsonl");
        std::fs::create_dir_all(events.parent().unwrap()).unwrap();
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("SYNTHETIC_API_KEY", value)
            .unwrap();
        install_scope(catalog, Some(dir.path()), Some(&events));
        commandagent::eval_events::append_completion_summary(
            Some(&events),
            "tui_command",
            None,
            Some("/run-ultra"),
            stop_reason,
            "failed",
            &projection,
        );
        let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
        reset_scopes_for_tests();
        assert!(
            !summary.contains(value),
            "registered value leaked: {summary}"
        );
        assert!(
            !summary.contains(fragment),
            "heuristic kept {fragment} instead of masking the value: {summary}"
        );
        assert!(summary.contains("<redacted>"), "{summary}");
    }
}

#[test]
fn corpus_fixture_covers_refused_labels_and_masked_label_spanning_values() {
    let fixture =
        include_str!("corpus/apps/issue1079-fixed-labels-not-secrets/fixtures/cases.json");
    let value: serde_json::Value = serde_json::from_str(fixture).unwrap();
    let cases = value["cases"].as_array().unwrap();
    assert!(cases.len() >= 6, "{fixture}");
    let _guard = registry_guard();
    let mut refused = 0usize;
    let mut masked = 0usize;
    for case in cases {
        let id = case["id"].as_str().unwrap();
        let group = case["group"].as_str().unwrap();
        let input = case["value"].as_str().unwrap();
        let expect = case["expect"].as_str().unwrap();
        match (group, expect) {
            ("label-refused", "refused") => {
                refused += 1;
                let mut catalog = SecretCatalog::new();
                assert!(
                    catalog
                        .register_credential("SYNTHETIC_API_KEY", input)
                        .is_err(),
                    "{id}: label was registered"
                );
                assert!(catalog.is_empty(), "{id}");
            }
            ("label-spanning-masked", "masked") => {
                masked += 1;
                reset_scopes_for_tests();
                let dir = tempfile::tempdir().unwrap();
                let events = dir.path().join(".commandagent/runs/corpus/events.jsonl");
                std::fs::create_dir_all(events.parent().unwrap()).unwrap();
                let mut catalog = SecretCatalog::new();
                catalog
                    .register_credential("SYNTHETIC_API_KEY", input)
                    .unwrap();
                install_scope(catalog, Some(dir.path()), Some(&events));
                commandagent::eval_events::write_run_summary(
                    Some(&events),
                    "Status: completed\nStop reason: SYNTHETIC_CORPUS_VALUE\n",
                );
                let summary =
                    std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
                reset_scopes_for_tests();
                assert!(!summary.contains(input), "{id}: {summary}");
                assert!(
                    !summary.contains("SYNTHETIC_CORPUS_VALUE"),
                    "{id}: {summary}"
                );
                assert!(summary.starts_with("Build: "), "{id}: {summary}");
            }
            other => panic!("unexpected fixture case {id}: {other:?}"),
        }
    }
    assert!(
        refused >= 4,
        "fixture has too few refused labels: {refused}"
    );
    assert!(masked >= 2, "fixture has too few masked values: {masked}");
}
