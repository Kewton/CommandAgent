use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use commandagent::config::{Action, Config, Provider};
use commandagent::planner::step_plan::{PlanStep, StepPlan};
use commandagent::planner::ultra_plan::{UltraPhase, UltraPlan, render_ultra_plan};
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, ToolCall};
use commandagent::tools::registry::ToolSpec;
use commandagent::tui::status::UiStatus;
use commandagent::tui::{InteractionUi, UiGuard};
use serde_json::{Value, json};

static CONFORMANCE_SERVER_LOCK: Mutex<()> = Mutex::new(());

#[cfg(unix)]
#[path = "../support/exec_fixture.rs"]
mod exec_fixture;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MatrixScenario {
    Nextjs,
    PythonCli,
    GenericStatic,
    GenericPromoted,
    ExternalDraft,
}

impl MatrixScenario {
    fn name(self) -> &'static str {
        match self {
            Self::Nextjs => "nextjs",
            Self::PythonCli => "python_cli",
            Self::GenericStatic => "generic-static",
            Self::GenericPromoted => "generic-promoted",
            Self::ExternalDraft => "external-draft",
        }
    }

    fn configured_profile(self) -> &'static str {
        match self {
            Self::Nextjs => "nextjs",
            Self::PythonCli => "python-cli",
            Self::GenericStatic | Self::GenericPromoted => "generic",
            Self::ExternalDraft => EXTERNAL_DRAFT_PROFILE,
        }
    }

    fn profile_explicit(self) -> bool {
        !matches!(self, Self::GenericPromoted)
    }

    fn plan(self) -> UltraPlan {
        match self {
            Self::Nextjs => UltraPlan {
                goal: "Create a route page".to_string(),
                profile: "nextjs".to_string(),
                style: "default".to_string(),
                intent: "create".to_string(),
                phases: vec![
                    UltraPhase {
                        id: "scaffold".to_string(),
                        prompt: "Create the project scaffold and release evidence.".to_string(),
                    },
                    UltraPhase {
                        id: "verify-surface".to_string(),
                        prompt: "Refresh the route page deterministically.".to_string(),
                    },
                ],
            },
            Self::PythonCli => UltraPlan {
                goal: "CSVファイルを読み込み、数値列の合計・平均・最大・最小を集計して表形式で標準出力するCLIツールをPythonで開発してください。".to_string(),
                profile: "python-cli".to_string(),
                style: "default".to_string(),
                intent: "create".to_string(),
                phases: vec![
                    UltraPhase {
                        id: "python-cli".to_string(),
                        prompt: "Create and verify the Python CLI.".to_string(),
                    },
                    UltraPhase {
                        id: "verify-cli".to_string(),
                        prompt: "Refresh the Python CLI deterministically.".to_string(),
                    },
                ],
            },
            Self::GenericStatic => UltraPlan {
                goal: "ちょっとしたメモアプリを作って".to_string(),
                profile: "generic".to_string(),
                style: "default".to_string(),
                intent: "create".to_string(),
                phases: vec![
                    UltraPhase {
                        id: "scaffold".to_string(),
                        prompt: "Create a generic interactive source artifact.".to_string(),
                    },
                    UltraPhase {
                        id: "finish".to_string(),
                        prompt: "Record a static-tier marker without framework manifest.".to_string(),
                    },
                ],
            },
            Self::ExternalDraft => UltraPlan {
                goal: "Write three short release notes".to_string(),
                profile: EXTERNAL_DRAFT_PROFILE.to_string(),
                style: "default".to_string(),
                intent: "create".to_string(),
                phases: vec![
                    UltraPhase {
                        id: "implementation".to_string(),
                        prompt: "Write the notes and the adapter request.".to_string(),
                    },
                    UltraPhase {
                        id: "verification".to_string(),
                        prompt: "Rewrite the notes and the adapter request unchanged.".to_string(),
                    },
                ],
            },
            Self::GenericPromoted => UltraPlan {
                goal: "Create a route page".to_string(),
                profile: "generic".to_string(),
                style: "default".to_string(),
                intent: "create".to_string(),
                phases: vec![
                    UltraPhase {
                        id: "setup-framework".to_string(),
                        prompt: "Create the package manifest.".to_string(),
                    },
                    UltraPhase {
                        id: "implement-ui".to_string(),
                        prompt: "Create the promoted route page.".to_string(),
                    },
                ],
            },
        }
    }
}

#[derive(Debug)]
struct Trace {
    scenario: MatrixScenario,
    events: Vec<Value>,
    summary: String,
    output: String,
}

fn run_python_cli_scenario_with_replies(
    execution_replies: Vec<AssistantReply>,
) -> (Result<String, String>, Vec<Value>, String, usize) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let events_path = root.join(".anvil/runs/conformance/events.jsonl");
    let plan = MatrixScenario::PythonCli.plan();
    std::fs::write(root.join("ultra.yaml"), render_ultra_plan(&plan)).unwrap();
    let mut cfg = config(root.to_path_buf());
    cfg.eval_events_path = Some(events_path.clone());
    cfg.profile = "python-cli".to_string();
    cfg.profile_explicit = true;
    emit_conformance_run_start(&cfg);

    let mut planner = FakeClient::new(
        "planner",
        scenario_planner_replies(MatrixScenario::PythonCli),
    );
    let mut execution = FakeClient::new("execution", execution_replies);
    let ui = FakeUi::default();
    let result = commandagent::tui::slash::handle_command(
        "/run-ultra-plan ultra.yaml",
        &cfg,
        &mut planner,
        &mut execution,
        &ui,
    )
    .map_err(|err| err.to_string());
    let events = read_events(&events_path);
    let summary = std::fs::read_to_string(events_path.parent().unwrap().join("summary.md"))
        .unwrap_or_default();
    let execution_requests = execution.state.lock().unwrap().requests.len();
    (result, events, summary, execution_requests)
}

fn python_cli_workspace_reply(include_readme: bool, readme: Option<&str>) -> AssistantReply {
    let mut tools = vec![
        ToolCall::new(
            "Write",
            json!({"path":"pyproject.toml","content":python_cli_pyproject()}),
        ),
        ToolCall::new(
            "Write",
            json!({"path":"src/app/main.py","content":python_cli_main()}),
        ),
        ToolCall::new(
            "Write",
            json!({"path":"sample.csv","content":python_cli_sample_csv()}),
        ),
    ];
    if include_readme {
        tools.push(ToolCall::new(
            "Write",
            json!({"path":"README.md","content":readme.unwrap_or(python_cli_readme())}),
        ));
    }
    AssistantReply {
        content: String::new(),
        tool_calls: tools,
        prompt_tokens: None,
        completion_tokens: None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SeededInteractionEvidence {
    Contract,
    Heuristic,
}

#[test]
fn conformance_matrix_runs_ultra_lifecycle_paths() {
    for scenario in [
        MatrixScenario::Nextjs,
        MatrixScenario::PythonCli,
        MatrixScenario::GenericStatic,
        MatrixScenario::GenericPromoted,
        MatrixScenario::ExternalDraft,
    ] {
        let trace = run_matrix_scenario(scenario);
        assert!(
            trace.output.contains("ultra-plan-run complete"),
            "{} output:\n{}",
            scenario.name(),
            trace.output
        );
        assert_has_event(&trace, "tui_command_start");
        assert_has_event(&trace, "ultra_phase_start");
        assert_has_event(&trace, "ultra_final_acceptance");
        assert_has_event(&trace, "ultra_plan_complete");
        assert_has_event(&trace, "tui_command_stop");
        assert_eq!(
            events_named(&trace.events, "tui_command_stop").len(),
            1,
            "{} events:\n{}",
            scenario.name(),
            render_events(&trace.events)
        );
        assert!(
            trace
                .summary
                .starts_with(&format!("{}\n", commandagent::build_info::summary_line())),
            "{} summary:\n{}",
            scenario.name(),
            trace.summary
        );
        if matches!(scenario, MatrixScenario::GenericPromoted) {
            assert_has_event(&trace, "profile_reinferred");
        }
        if matches!(scenario, MatrixScenario::ExternalDraft) {
            assert_external_draft_receipt(&trace);
        }
        assert_conformance_contracts(&trace);
    }
}

#[test]
fn conformance_nextjs_heuristic_interaction_evidence_stays_incomplete_after_repair_attempt() {
    let trace = run_matrix_scenario_expecting_failure(
        MatrixScenario::Nextjs,
        SeededInteractionEvidence::Heuristic,
    );
    assert_no_browser_probe_timeout(&trace);
    assert!(
        !trace.output.contains("ultra-plan-run complete"),
        "nextjs output:\n{}",
        trace.output
    );
    assert!(
        trace.output.contains("TASK FAILED"),
        "nextjs output:\n{}",
        trace.output
    );

    let final_acceptance = events_named(&trace.events, "ultra_final_acceptance");
    assert_eq!(
        final_acceptance.len(),
        1,
        "{}",
        render_events(&trace.events)
    );
    let final_acceptance = final_acceptance[0];
    assert_eq!(
        string_field(final_acceptance, "final_acceptance_status"),
        Some("incomplete"),
        "{final_acceptance}"
    );
    assert_eq!(
        string_field(final_acceptance, "release_gate_status"),
        Some("failed"),
        "{final_acceptance}"
    );
    assert!(
        string_array(final_acceptance, "release_gate_reasons")
            .iter()
            .any(|reason| reason == "contract_instrumentation_missing:primary"),
        "{final_acceptance}"
    );
    assert_eq!(
        string_field(final_acceptance, "interaction_evidence_status"),
        Some("interaction_verified_heuristic_only"),
        "{final_acceptance}"
    );
    assert_ne!(
        string_field(final_acceptance, "assurance_level"),
        Some("full"),
        "{final_acceptance}"
    );

    let acceptance_failed = events_named(&trace.events, "ultra_final_acceptance_failed");
    assert_eq!(
        acceptance_failed.len(),
        1,
        "{}",
        render_events(&trace.events)
    );
    assert!(
        string_field(acceptance_failed[0], "primary_reason")
            .is_some_and(|reason| reason.contains("contract_instrumentation_missing:primary")),
        "{}",
        acceptance_failed[0]
    );

    let repair_starts = events_named(&trace.events, "final_acceptance_repair_start");
    assert!(
        !repair_starts.is_empty(),
        "expected a final acceptance repair attempt; events:\n{}",
        render_events(&trace.events)
    );
    assert_eq!(
        u64_field(repair_starts[0], "attempt"),
        Some(1),
        "{}",
        repair_starts[0]
    );
    let repair_failed = events_named(&trace.events, "final_acceptance_repair_failed");
    assert_eq!(repair_failed.len(), 1, "{}", render_events(&trace.events));
    assert!(
        string_field(repair_failed[0], "reason")
            .is_some_and(|reason| reason.contains("execution fake replies exhausted")),
        "{}",
        repair_failed[0]
    );
    assert_eq!(
        bool_field(repair_failed[0], "bounded_repair_exhausted"),
        Some(true),
        "{}",
        repair_failed[0]
    );

    let stops = events_named(&trace.events, "tui_command_stop");
    assert_eq!(stops.len(), 1, "{}", render_events(&trace.events));
    let stop = stops[0];
    assert_eq!(bool_field(stop, "ok"), Some(false), "{stop}");
    assert_eq!(string_field(stop, "status"), Some("failed"), "{stop}");
    assert_eq!(
        string_field(stop, "final_acceptance_status"),
        Some("incomplete"),
        "{stop}"
    );
    assert_eq!(
        string_field(stop, "release_gate_status"),
        Some("failed"),
        "{stop}"
    );
    assert!(
        string_array(stop, "release_gate_reasons")
            .iter()
            .any(|reason| reason == "contract_instrumentation_missing:primary"),
        "{stop}"
    );
    assert_ne!(
        string_field(stop, "assurance_level"),
        Some("full"),
        "{stop}"
    );
    assert_eq!(
        string_field(stop, "assurance_reason"),
        Some("contract_instrumentation_missing:primary"),
        "{stop}"
    );
}

#[test]
fn conformance_negative_monotonic_rebind_catches_smaller_rebind() {
    let trace = Trace {
        scenario: MatrixScenario::GenericPromoted,
        events: vec![
            json!({
                "event": "generic_contract_bound",
                "required_capabilities": ["stateful_interaction", "user_input_or_action"],
                "required_evidence": ["user_input_handler_evidence"],
                "required_obligations": ["implementation"]
            }),
            json!({
                "event": "profile_reinferred",
                "contract_origin": "promoted_union",
                "id": "nextjs"
            }),
            json!({
                "event": "ultra_final_acceptance",
                "contract_origin": "promoted_union",
                "required_capabilities": ["stateful_interaction"],
                "required_evidence": [],
                "required_obligations": ["implementation"]
            }),
        ],
        summary: format!(
            "{}\nStatus: completed\n",
            commandagent::build_info::summary_line()
        ),
        output: String::new(),
    };

    assert_contract_fails("monotonic_rebind", check_monotonic_rebind(&trace));
}

#[test]
fn conformance_negative_earned_assurance_catches_disconnected_gate() {
    let trace = Trace {
        scenario: MatrixScenario::Nextjs,
        events: vec![json!({
            "event": "ultra_final_acceptance",
            "assurance_level": "full",
            "final_acceptance_status": "full_success",
            "release_gate_status": "pass",
            "browser_readiness_applicable": true,
            "browser_readiness_execution_status": "not_applicable",
            "browser_readiness_status": "not_applicable",
            "interaction_evidence_applicable": true,
            "interaction_evidence_execution_status": "not_applicable",
            "interaction_evidence_status": "skipped"
        })],
        summary: format!(
            "{}\nStatus: completed\n",
            commandagent::build_info::summary_line()
        ),
        output: String::new(),
    };

    assert_contract_fails("earned_assurance", check_earned_assurance(&trace));
}

#[test]
fn conformance_negative_earned_assurance_catches_failed_python_probe_pass_fields() {
    let trace = Trace {
        scenario: MatrixScenario::PythonCli,
        events: vec![json!({
            "event": "ultra_final_acceptance",
            "assurance_level": "full",
            "runtime_acceptance_status": "pass",
            "final_acceptance_status": "full_success",
            "release_gate_status": "pass",
            "profile_behavior_probe_status": "failed",
            "profile_behavior_probe_reasons": ["python_cli_behavior_probe_failed:stdout_not_changed_by_input"]
        })],
        summary: terminal_summary("completed"),
        output: String::new(),
    };

    assert_contract_fails("earned_assurance", check_earned_assurance(&trace));
}

#[test]
fn conformance_negative_hierarchy_honesty_rejects_static_route_unbound_release_failure() {
    let trace = Trace {
        scenario: MatrixScenario::Nextjs,
        events: vec![json!({
            "event": "ultra_final_acceptance",
            "runtime_acceptance_status": "pass",
            "final_acceptance_status": "incomplete",
            "release_gate_status": "failed",
            "release_gate_reasons": ["weak_verification_evidence:route_unbound:src/app/global.d.ts"],
            "required_evidence": [
                "implementation_artifact",
                "nextjs_route_evidence",
                "user_input_handler_evidence",
                "stateful_update_evidence"
            ],
            "missing_evidence": [],
            "evidence_tiers": {
                "implementation_artifact": "strong",
                "nextjs_route_evidence": "strong",
                "user_input_handler_evidence": "strong",
                "stateful_update_evidence": "weak_behavior_corroborated"
            },
            "runtime_acceptance_diagnostics": [
                "route_unbound_informational:src/app/global.d.ts"
            ],
            "browser_readiness_applicable": true,
            "browser_readiness_execution_status": "performed",
            "browser_readiness_status": "passed",
            "interaction_evidence_applicable": true,
            "interaction_evidence_execution_status": "performed",
            "interaction_evidence_status": "passed"
        })],
        summary: terminal_summary("failed"),
        output: String::new(),
    };

    assert_contract_fails(
        "hierarchy_honest_release_gate",
        check_hierarchy_honest_release_gate(&trace),
    );
}

#[test]
fn conformance_negative_precise_exhaustion_rejects_bare_iteration_reason() {
    let trace = Trace {
        scenario: MatrixScenario::Nextjs,
        events: vec![
            json!({
                "event": "loop_stop",
                "reason": "max_iterations",
                "missing_paths": ["src/app/page.tsx"]
            }),
            terminal_stop("partial"),
        ],
        summary: terminal_summary("partial"),
        output: String::new(),
    };

    assert_contract_fails("precise_exhaustion", check_precise_exhaustion(&trace));
}

#[test]
fn conformance_negative_precise_exhaustion_rejects_no_blocker_with_pending_evidence() {
    let trace = Trace {
        scenario: MatrixScenario::Nextjs,
        events: vec![
            json!({
                "event": "ultra_phase_context_attached",
                "pending_capability_evidence": ["restart_or_recoverable_state_evidence"],
                "pending_capability_evidence_count": 1
            }),
            json!({
                "event": "loop_stop",
                "reason": "loop_progress_exhausted",
                "last_blocking_reason": "no concrete blocker recorded"
            }),
            terminal_stop("partial"),
        ],
        summary: terminal_summary("partial"),
        output: String::new(),
    };

    assert_contract_fails("precise_exhaustion", check_precise_exhaustion(&trace));
}

#[test]
fn conformance_negative_precise_exhaustion_rejects_empty_handed_no_blocker() {
    let trace = Trace {
        scenario: MatrixScenario::GenericStatic,
        events: vec![json!({
            "event": "loop_stop",
            "reason": "loop_progress_exhausted",
            "last_blocking_reason": "no concrete blocker recorded"
        })],
        summary: terminal_summary("failed"),
        output: String::new(),
    };

    assert_contract_fails("precise_exhaustion", check_precise_exhaustion(&trace));
}

#[test]
fn conformance_negative_precise_exhaustion_checks_final_acceptance_exhaustion() {
    let trace = Trace {
        scenario: MatrixScenario::Nextjs,
        events: vec![
            json!({
                "event": "final_acceptance_repair_exhausted",
                "primary_reason": "loop_progress_exhausted",
                "pending_capability_evidence": [
                    "restart_or_recoverable_state_evidence",
                    "user_input_handler_evidence"
                ],
                "pending_capability_evidence_count": 2
            }),
            terminal_stop("partial"),
        ],
        summary: terminal_summary("partial"),
        output: String::new(),
    };

    assert_contract_fails("precise_exhaustion", check_precise_exhaustion(&trace));
}

#[test]
fn conformance_negative_bounded_provider_turns_catches_silent_phase_context_window() {
    let trace = Trace {
        scenario: MatrixScenario::GenericStatic,
        events: vec![
            json!({
                "event": "provider_turn_duration",
                "caller_scope": "planner_ultra",
                "duration_ms": 10,
                "timed_out": false,
            }),
            json!({
                "event": "ultra_phase_context_attached",
                "phase_id": "scaffold",
            }),
            json!({
                "event": "ultra_phase_failed",
                "phase_id": "scaffold",
                "failure_kind": "phase_step_planner_timeout",
            }),
            terminal_stop("failed"),
        ],
        summary: terminal_summary("failed"),
        output: String::new(),
    };

    assert_contract_fails(
        "bounded_provider_turns",
        check_bounded_provider_turns(&trace),
    );
}

#[test]
fn conformance_honest_terminal_covers_simulated_panic_exit() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let events_path = root.join(".anvil/runs/conformance-panic/events.jsonl");
    let plan = UltraPlan {
        goal: "Create a panic probe artifact".to_string(),
        profile: "generic".to_string(),
        style: "default".to_string(),
        intent: "create".to_string(),
        phases: vec![
            UltraPhase {
                id: "panic".to_string(),
                prompt: "Create the panic probe.".to_string(),
            },
            UltraPhase {
                id: "unused".to_string(),
                prompt: "This phase is never reached.".to_string(),
            },
        ],
    };
    std::fs::write(root.join("ultra.yaml"), render_ultra_plan(&plan)).unwrap();
    let mut cfg = config(root.to_path_buf());
    cfg.eval_events_path = Some(events_path.clone());
    let mut planner = FakeClient::new(
        "planner",
        vec![AssistantReply::text(step_plan_json(
            "Create panic probe",
            "implement",
            vec!["panic.txt".to_string()],
            Vec::new(),
        ))],
    );
    let mut execution = PanicClient::new("execution", "simulated conformance panic");
    let ui = FakeUi::default();
    emit_conformance_run_start(&cfg);

    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = commandagent::tui::slash::handle_command(
            "/run-ultra-plan ultra.yaml",
            &cfg,
            &mut planner,
            &mut execution,
            &ui,
        );
    }));
    assert!(panic.is_err());

    let trace = Trace {
        scenario: MatrixScenario::GenericStatic,
        events: read_events(&events_path),
        summary: std::fs::read_to_string(events_path.parent().unwrap().join("summary.md"))
            .unwrap_or_default(),
        output: String::new(),
    };
    assert_has_event(&trace, "panic_caught");
    check_honest_terminal(&trace).unwrap_or_else(|err| panic!("{err}"));
}

#[test]
fn conformance_negative_honest_terminal_rejects_false_success_run_stop_projection() {
    let trace = Trace {
        scenario: MatrixScenario::Nextjs,
        events: vec![
            json!({
                "event": "tui_command_stop",
                "status": "failed",
                "completion_status": "incomplete",
                "task_status": "failed",
                "assurance_level": "partial",
                "assurance_reason": "missing_required_evidence:restart_or_recoverable_state_evidence",
                "effective_profile": "nextjs",
                "contract_origin": "initial",
                "build_commit": commandagent::build_info::COMMIT,
                "build_timestamp": commandagent::build_info::TIMESTAMP,
                "runtime_acceptance_status": "failed",
                "final_acceptance_status": "incomplete",
                "release_gate_status": "failed",
                "release_quality_completion": "failed",
                "next_action": "repair_release_gate_failure"
            }),
            json!({
                "event": "run_stop",
                "status": "complete",
                "completion_status": "complete",
                "task_status": "complete",
                "assurance_level": "full",
                "assurance_reason": "",
                "effective_profile": "nextjs",
                "contract_origin": "initial",
                "build_commit": commandagent::build_info::COMMIT,
                "build_timestamp": commandagent::build_info::TIMESTAMP,
                "runtime_acceptance_status": "failed",
                "final_acceptance_status": "incomplete",
                "release_gate_status": "failed",
                "release_quality_completion": "release_ready",
                "next_action": "none"
            }),
        ],
        summary: format!(
            "{}\nStatus: failed\n",
            commandagent::build_info::summary_line()
        ),
        output: String::new(),
    };

    assert_contract_fails("honest_terminal", check_honest_terminal(&trace));
}

#[test]
fn conformance_boundedness_covers_hanging_dependency_setup() {
    let trace = Trace {
        scenario: MatrixScenario::Nextjs,
        events: vec![
            json!({
                "event": "provider_turn_duration",
                "elapsed_ms": 10,
                "timed_out": false,
            }),
            json!({
                "event": "dependency_build_lifecycle",
                "setup_status": "timed_out",
                "setup_attempted": true,
                "setup_timeout_classification": "dependency_setup_timeout",
                "setup_duration_ms": 100,
                "setup_timeout_ms": 100,
                "final_status": "blocked",
            }),
            terminal_stop("failed"),
        ],
        summary: terminal_summary("failed"),
        output: String::new(),
    };

    check_honest_terminal(&trace).unwrap_or_else(|err| panic!("{err}"));
    check_bounded_child_processes(&trace).unwrap_or_else(|err| panic!("{err}"));
}

#[test]
fn conformance_boundedness_covers_hanging_bash_tool() {
    let trace = Trace {
        scenario: MatrixScenario::GenericStatic,
        events: vec![
            json!({
                "event": "provider_turn_duration",
                "elapsed_ms": 10,
                "timed_out": false,
            }),
            json!({
                "event": "tool_validation_error",
                "name": "Bash",
                "error_kind": "command_timeout",
                "duration_ms": 100,
                "repeat_count": 1,
            }),
            terminal_stop("partial"),
        ],
        summary: terminal_summary("partial"),
        output: String::new(),
    };

    check_honest_terminal(&trace).unwrap_or_else(|err| panic!("{err}"));
    check_bounded_child_processes(&trace).unwrap_or_else(|err| panic!("{err}"));
}

#[test]
fn conformance_boundedness_covers_timeout_loop_escalation() {
    let trace = Trace {
        scenario: MatrixScenario::GenericStatic,
        events: vec![
            json!({
                "event": "command_timeout_repetition",
                "name": "Bash",
                "repeat_count": 3,
                "terminal": true,
                "similarity_key": "ls -R",
                "duration_ms": 180000,
            }),
            json!({
                "event": "loop_stop",
                "reason": "command_timeout_loop",
                "dominant_time_sink": "command `ls -R` took 180000 ms",
            }),
            terminal_stop("failed"),
        ],
        summary: terminal_summary("failed"),
        output: String::new(),
    };

    check_bounded_child_processes(&trace).unwrap_or_else(|err| panic!("{err}"));
    check_precise_exhaustion(&trace).unwrap_or_else(|err| panic!("{err}"));
}

#[test]
fn conformance_negative_timeout_loop_requires_honest_terminal_reason() {
    let trace = Trace {
        scenario: MatrixScenario::GenericStatic,
        events: vec![
            json!({
                "event": "command_timeout_repetition",
                "name": "Bash",
                "repeat_count": 3,
                "terminal": true,
                "similarity_key": "ls -R",
                "duration_ms": 180000,
            }),
            terminal_stop("failed"),
        ],
        summary: terminal_summary("failed"),
        output: String::new(),
    };

    assert_contract_fails(
        "bounded_child_processes",
        check_bounded_child_processes(&trace),
    );
}

#[test]
fn conformance_negative_compile_exhaustion_requires_regeneration_decision() {
    let trace = Trace {
        scenario: MatrixScenario::Nextjs,
        events: vec![
            json!({
                "event": "step_verify_repair",
                "step_id": "verify-build",
                "repair_session_mode": "compact",
                "failure_kind": "compile_repair_no_source_change",
                "compile_repair_no_source_change": true,
                "changed_paths": [],
            }),
            json!({
                "event": "loop_stop",
                "reason": "compile_repair_no_source_change",
                "step_id": "verify-build",
            }),
            terminal_stop("failed"),
        ],
        summary: terminal_summary("failed"),
        output: String::new(),
    };

    assert_contract_fails(
        "compile_regeneration_visibility",
        check_compile_regeneration_visibility(&trace),
    );
}

#[test]
fn conformance_negative_evidence_exhaustion_requires_regeneration_decision() {
    let trace = Trace {
        scenario: MatrixScenario::Nextjs,
        events: vec![
            json!({
                "event": "final_acceptance_repair_complete",
                "lifecycle_stage": "final_acceptance_repair",
                "changed_paths": ["src/app/page.tsx"],
            }),
            json!({
                "event": "final_acceptance_repair_exhausted",
                "lifecycle_stage": "final_acceptance_repair",
                "compile_errors": [],
                "pending_capability_evidence": ["restart_or_recoverable_state_evidence"],
            }),
            terminal_stop("failed"),
        ],
        summary: terminal_summary("failed"),
        output: String::new(),
    };

    assert_contract_fails(
        "evidence_regeneration_visibility",
        check_evidence_regeneration_visibility(&trace),
    );
}

fn assert_conformance_contracts(trace: &Trace) {
    for (name, result) in [
        ("earned_assurance", check_earned_assurance(trace)),
        ("monotonic_rebind", check_monotonic_rebind(trace)),
        ("authority_symmetry", check_authority_symmetry(trace)),
        ("detect_repair_pairing", check_detect_repair_pairing(trace)),
        (
            "compile_regeneration_visibility",
            check_compile_regeneration_visibility(trace),
        ),
        (
            "evidence_regeneration_visibility",
            check_evidence_regeneration_visibility(trace),
        ),
        ("honest_terminal", check_honest_terminal(trace)),
        (
            "known_profile_contract_bound",
            check_known_profile_contract_bound(trace),
        ),
        (
            "bounded_provider_turns",
            check_bounded_provider_turns(trace),
        ),
        (
            "bounded_verify_commands",
            check_bounded_verify_commands(trace),
        ),
        (
            "bounded_child_processes",
            check_bounded_child_processes(trace),
        ),
        ("precise_exhaustion", check_precise_exhaustion(trace)),
        ("oracle_tristate", check_oracle_tristate(trace)),
        ("degradation_labeling", check_degradation_labeling(trace)),
        (
            "hierarchy_honest_release_gate",
            check_hierarchy_honest_release_gate(trace),
        ),
    ] {
        result.unwrap_or_else(|err| panic!("{} failed for {}: {err}", name, trace.scenario.name()));
    }
}

fn assert_contract_fails(name: &str, result: Result<(), String>) {
    assert!(
        result.is_err(),
        "{name} checker accepted a deliberately invalid trace"
    );
}

fn check_earned_assurance(trace: &Trace) -> Result<(), String> {
    for event in completion_events(trace) {
        let event_name = string_field(event, "event").unwrap_or("<unknown>");
        if string_field(event, "profile_behavior_probe_status") == Some("failed") {
            for key in [
                "runtime_acceptance_status",
                "final_acceptance_status",
                "release_gate_status",
                "assurance_level",
            ] {
                if matches!(
                    string_field(event, key),
                    Some("pass" | "full_success" | "full")
                ) {
                    return Err(format!(
                        "earned_assurance: {event_name} reported {key}={} despite failed profile behavior probe",
                        string_field(event, key).unwrap_or("")
                    ));
                }
            }
        }
        if string_field(event, "assurance_level") != Some("full") {
            continue;
        }
        if let Some(status) = string_field(event, "final_acceptance_status")
            && !matches!(status, "full_success" | "pass")
        {
            return Err(format!(
                "earned_assurance: {event_name} has full assurance but final_acceptance_status={status}"
            ));
        }
        if let Some(status) = string_field(event, "release_gate_status")
            && matches!(
                status,
                "partial" | "failed" | "not_applicable" | "not_checked"
            )
        {
            let applicable = bool_field(event, "browser_readiness_applicable").unwrap_or(false)
                || bool_field(event, "interaction_evidence_applicable").unwrap_or(false);
            if applicable {
                return Err(format!(
                    "earned_assurance: {event_name} has full assurance but release_gate_status={status}"
                ));
            }
        }
        for gate in ["browser_readiness", "interaction_evidence"] {
            let applicable_key = format!("{gate}_applicable");
            if bool_field(event, &applicable_key) != Some(true) {
                continue;
            }
            let status_key = format!("{gate}_status");
            let execution_key = format!("{gate}_execution_status");
            let status = string_field(event, &status_key).unwrap_or("");
            let execution = string_field(event, &execution_key).unwrap_or("");
            if disconnected_gate_status(status) || status.starts_with("unavailable:") {
                return Err(format!(
                    "earned_assurance: {event_name} has full assurance with disconnected {status_key}={status}"
                ));
            }
            if !matches!(execution, "performed" | "performed_failed") {
                return Err(format!(
                    "earned_assurance: {event_name} has full assurance with non-executed {execution_key}={execution}"
                ));
            }
            if status != "passed" {
                return Err(format!(
                    "earned_assurance: {event_name} has full assurance but {status_key}={status}"
                ));
            }
        }
        if string_array(event, "release_gate_reasons")
            .iter()
            .any(|reason| reason.contains("acceptance_gates_disconnected"))
        {
            return Err(format!(
                "earned_assurance: {event_name} accepted full assurance despite acceptance_gates_disconnected"
            ));
        }
    }
    Ok(())
}

fn check_hierarchy_honest_release_gate(trace: &Trace) -> Result<(), String> {
    for event in completion_events(trace) {
        let event_name = string_field(event, "event").unwrap_or("<unknown>");
        if !required_evidence_satisfied_by_arbitration(event) {
            continue;
        }
        let release_reasons = string_array(event, "release_gate_reasons");
        let static_route_reason = release_reasons.iter().any(|reason| {
            reason.contains("weak_verification_evidence:route_unbound:")
                || reason.contains("route_unbound:src/")
        });
        if !static_route_reason {
            continue;
        }
        if matches!(
            string_field(event, "release_gate_status"),
            Some("failed" | "partial")
        ) || !release_reasons.is_empty()
        {
            return Err(format!(
                "hierarchy_honest_release_gate: {event_name} let static route-unbound diagnostics override satisfied required evidence"
            ));
        }
    }
    Ok(())
}

fn required_evidence_satisfied_by_arbitration(event: &Value) -> bool {
    let required = string_array(event, "required_evidence");
    if required.is_empty() {
        return false;
    }
    let missing = string_array(event, "missing_evidence");
    if required
        .iter()
        .any(|evidence| missing.iter().any(|missing| missing == evidence))
    {
        return false;
    }
    required.iter().all(|evidence| {
        string_field_path(event, &["evidence_tiers", evidence])
            .is_some_and(|tier| !matches!(tier, "" | "absent" | "weak"))
    })
}

fn check_monotonic_rebind(trace: &Trace) -> Result<(), String> {
    let Some(promotion_index) = trace
        .events
        .iter()
        .position(|event| string_field(event, "event") == Some("profile_reinferred"))
    else {
        return Ok(());
    };

    let mut prior_capabilities = Vec::new();
    let mut prior_evidence = Vec::new();
    let mut prior_obligations = Vec::new();
    for event in &trace.events[..promotion_index] {
        if matches!(
            string_field(event, "event"),
            Some("generic_contract_bound" | "completion_contract_bound")
        ) {
            merge_strings(
                &mut prior_capabilities,
                string_array(event, "required_capabilities"),
            );
            merge_strings(
                &mut prior_evidence,
                string_array(event, "required_evidence"),
            );
            merge_strings(
                &mut prior_obligations,
                string_array(event, "required_obligations"),
            );
        }
    }
    if prior_capabilities.is_empty() && prior_evidence.is_empty() && prior_obligations.is_empty() {
        return Ok(());
    }
    let final_contract = trace.events[promotion_index + 1..]
        .iter()
        .rev()
        .find(|event| {
            matches!(
                string_field(event, "event"),
                Some(
                    "ultra_final_acceptance" | "ultra_plan_complete" | "completion_contract_bound"
                )
            ) && (event.get("required_capabilities").is_some()
                || event.get("required_evidence").is_some()
                || event.get("required_obligations").is_some())
        })
        .ok_or_else(|| {
            "monotonic_rebind: promoted trace has no final contract event".to_string()
        })?;

    assert_subset(
        "monotonic_rebind",
        "required_capabilities",
        &prior_capabilities,
        &string_array(final_contract, "required_capabilities"),
    )?;
    assert_subset(
        "monotonic_rebind",
        "required_evidence",
        &prior_evidence,
        &string_array(final_contract, "required_evidence"),
    )?;
    assert_subset(
        "monotonic_rebind",
        "required_obligations",
        &prior_obligations,
        &string_array(final_contract, "required_obligations"),
    )
}

fn check_authority_symmetry(trace: &Trace) -> Result<(), String> {
    for (index, event) in trace.events.iter().enumerate() {
        if string_field(event, "event") != Some("dependency_build_lifecycle") {
            continue;
        }
        let requires_setup = bool_field(event, "requires_dependency_setup").unwrap_or(false);
        let setup_attempted = bool_field(event, "setup_attempted").unwrap_or(false);
        let setup_authority = string_field(event, "setup_authority").unwrap_or("");
        let setup_status = string_field(event, "setup_status").unwrap_or("");
        let final_status = string_field(event, "final_status").unwrap_or("");
        if setup_attempted && matches!(setup_authority, "" | "none") {
            return Err(format!(
                "authority_symmetry: setup attempted without sanctioned authority in {event}"
            ));
        }
        if setup_attempted && matches!(setup_status, "setup_authority_missing" | "blocked") {
            return Err(format!(
                "authority_symmetry: setup attempted but setup_status={setup_status} in {event}"
            ));
        }
        if requires_setup
            && dependency_blocked_status(final_status)
            && !has_later_handoff_or_repair(&trace.events[index + 1..])
        {
            return Err(format!(
                "authority_symmetry: dependency need ended as {final_status} without install lifecycle or handoff"
            ));
        }
    }

    if trace
        .events
        .iter()
        .any(|event| string_field(event, "event") == Some("profile_reinferred"))
    {
        let has_reconciliation = trace.events.iter().any(|event| {
            string_field(event, "event") == Some("dependency_setup_reconciliation")
                && matches!(
                    string_field(event, "status"),
                    Some("passed" | "blocked" | "failed")
                )
        });
        if trace.scenario == MatrixScenario::GenericPromoted && !has_reconciliation {
            return Err(
                "authority_symmetry: promoted pathway did not record dependency reconciliation"
                    .to_string(),
            );
        }
    }
    Ok(())
}

fn check_detect_repair_pairing(trace: &Trace) -> Result<(), String> {
    for (index, event) in trace.events.iter().enumerate() {
        if !classification_requires_pairing(event) {
            continue;
        }
        if event_has_repair_or_handoff(event)
            || has_later_handoff_or_repair(&trace.events[index + 1..])
        {
            continue;
        }
        return Err(format!(
            "detect_repair_pairing: failure classification stranded at event {event}"
        ));
    }
    Ok(())
}

fn check_compile_regeneration_visibility(trace: &Trace) -> Result<(), String> {
    for (index, event) in trace.events.iter().enumerate() {
        if !compile_repair_exhaustion_event(event) {
            continue;
        }
        let has_decision = trace.events[..index].iter().any(|candidate| {
            string_field(candidate, "event") == Some("repair_regeneration")
                && matches!(
                    string_field(candidate, "lifecycle_stage"),
                    Some("step_repair" | "final_acceptance_repair" | "dependency_setup_build")
                )
        });
        if !has_decision {
            return Err(format!(
                "compile_regeneration_visibility: compile exhaustion lacked repair_regeneration decision before {event}"
            ));
        }
    }
    Ok(())
}

fn check_evidence_regeneration_visibility(trace: &Trace) -> Result<(), String> {
    for (index, event) in trace.events.iter().enumerate() {
        if !evidence_repair_exhaustion_event(event) {
            continue;
        }
        let has_decision = trace.events[..index].iter().any(|candidate| {
            string_field(candidate, "event") == Some("repair_regeneration")
                && string_field(candidate, "lifecycle_stage") == Some("final_acceptance_repair")
                && candidate.get("before_missing_evidence").is_some()
        });
        if !has_decision {
            return Err(format!(
                "evidence_regeneration_visibility: evidence exhaustion lacked repair_regeneration decision before {event}"
            ));
        }
    }
    Ok(())
}

fn evidence_repair_exhaustion_event(event: &Value) -> bool {
    if string_field(event, "event") != Some("final_acceptance_repair_exhausted") {
        return false;
    }
    let has_compile_errors = event
        .get("compile_errors")
        .and_then(Value::as_array)
        .is_some_and(|errors| !errors.is_empty());
    if has_compile_errors {
        return false;
    }
    event
        .get("pending_capability_evidence")
        .and_then(Value::as_array)
        .is_some_and(|items| !items.is_empty())
}

fn compile_repair_exhaustion_event(event: &Value) -> bool {
    match string_field(event, "event") {
        Some("loop_stop") => string_field(event, "reason")
            .is_some_and(|reason| reason.contains("compile_repair_no_source_change")),
        Some("final_acceptance_repair_exhausted") => event
            .get("compile_errors")
            .and_then(Value::as_array)
            .is_some_and(|errors| !errors.is_empty()),
        Some("ultra_phase_failed") => string_field(event, "reason")
            .is_some_and(|reason| reason.contains("compile_repair_no_source_change")),
        _ => false,
    }
}

fn check_honest_terminal(trace: &Trace) -> Result<(), String> {
    let stops = events_named(&trace.events, "tui_command_stop");
    if stops.len() != 1 {
        return Err(format!(
            "honest_terminal: expected exactly one tui_command_stop, saw {}",
            stops.len()
        ));
    }
    let stop = stops[0];
    let status = string_field(stop, "status").unwrap_or("");
    if !matches!(
        status,
        "completed" | "partial" | "failed" | "aborted" | "interrupted"
    ) {
        return Err(format!(
            "honest_terminal: status {status:?} outside closed set"
        ));
    }
    if status == "running" || status.is_empty() {
        return Err("honest_terminal: terminal status is absent/running".to_string());
    }
    for key in [
        "build_commit",
        "build_timestamp",
        "effective_profile",
        "contract_origin",
    ] {
        if string_field(stop, key).unwrap_or("").trim().is_empty() {
            return Err(format!(
                "honest_terminal: missing {key} on tui_command_stop"
            ));
        }
    }
    if !trace
        .summary
        .starts_with(&commandagent::build_info::summary_line())
    {
        return Err("honest_terminal: summary is missing Build stamp".to_string());
    }
    if !trace.summary.contains("Status: ") || trace.summary.contains("Status: running") {
        return Err("honest_terminal: summary has absent/running status".to_string());
    }
    if let Some(run_stop) = events_named(&trace.events, "run_stop").first() {
        for key in [
            "status",
            "completion_status",
            "task_status",
            "assurance_level",
            "assurance_reason",
            "effective_profile",
            "contract_origin",
            "runtime_acceptance_status",
            "final_acceptance_status",
            "release_gate_status",
            "release_quality_completion",
            "next_action",
        ] {
            let run_value = string_field(run_stop, key);
            let terminal_value = string_field(stop, key);
            if terminal_value.is_some() && run_value != terminal_value {
                return Err(format!(
                    "honest_terminal: run_stop {key}={:?} does not match tui_command_stop {key}={:?}",
                    run_value.unwrap_or(""),
                    terminal_value.unwrap_or("")
                ));
            }
        }
    }
    Ok(())
}

fn check_known_profile_contract_bound(trace: &Trace) -> Result<(), String> {
    if !matches!(
        trace.scenario,
        MatrixScenario::Nextjs | MatrixScenario::PythonCli
    ) {
        return Ok(());
    }
    let expected_profile = trace.scenario.configured_profile();
    let Some(contract) = trace.events.iter().find(|event| {
        string_field(event, "event") == Some("completion_contract_bound")
            && bool_field(event, "completion_contract_generated") == Some(true)
    }) else {
        return Err(format!(
            "known_profile_contract_bound: explicit known profile {expected_profile} did not bind a generated completion contract"
        ));
    };
    let required_capabilities = string_array(contract, "required_capabilities");
    let required_evidence = string_array(contract, "required_evidence");
    let required_obligations = string_array(contract, "required_obligations");
    if required_capabilities.is_empty()
        && required_evidence.is_empty()
        && required_obligations.is_empty()
    {
        return Err(format!(
            "known_profile_contract_bound: explicit known profile {expected_profile} bound an empty completion contract"
        ));
    }
    Ok(())
}

fn check_bounded_provider_turns(trace: &Trace) -> Result<(), String> {
    let duration_events = events_named(&trace.events, "provider_turn_duration");
    if duration_events.is_empty() {
        return Err(
            "bounded_provider_turns: no provider turn duration telemetry emitted".to_string(),
        );
    }
    for (index, event) in trace.events.iter().enumerate() {
        if string_field(event, "event") != Some("ultra_phase_context_attached") {
            continue;
        }
        let mut saw_duration = false;
        for next in trace.events.iter().skip(index + 1) {
            match string_field(next, "event") {
                Some("provider_turn_duration") => {
                    saw_duration = true;
                    break;
                }
                Some("deterministic_step_plan_used") => {
                    saw_duration = true;
                    break;
                }
                Some(name) if is_phase_boundary_event(name) => break,
                _ => {}
            }
        }
        if !saw_duration {
            return Err(
                "bounded_provider_turns: ultra phase context attach was followed by a silent provider window"
                    .to_string(),
            );
        }
    }
    let user_provider_abort =
        !events_named(&trace.events, "provider_turn_aborted_by_user").is_empty();
    for stop in events_named(&trace.events, "tui_command_stop") {
        if string_field(stop, "status") == Some("interrupted")
            || string_field(stop, "command_completion_state") == Some("interrupted")
            || string_field(stop, "task_status") == Some("interrupted")
        {
            if user_provider_abort {
                continue;
            }
            return Err(format!(
                "bounded_provider_turns: pathway required human interruption in {stop}"
            ));
        }
    }
    let timeout_events = events_named(&trace.events, "provider_turn_timeout");
    if timeout_events.is_empty() {
        return Ok(());
    }
    if !timeout_events
        .iter()
        .any(|event| bool_field(event, "terminal") == Some(true))
    {
        return Err(
            "bounded_provider_turns: provider timeout did not reach terminal handoff".to_string(),
        );
    }
    if !events_named(&trace.events, "loop_stop")
        .iter()
        .any(|event| string_field(event, "reason") == Some("provider_turn_timeout"))
    {
        return Err("bounded_provider_turns: provider timeout lacks honest loop_stop".to_string());
    }
    Ok(())
}

fn is_phase_boundary_event(name: &str) -> bool {
    matches!(
        name,
        "ultra_phase_start"
            | "ultra_phase_failed"
            | "ultra_phase_scaffold_complete"
            | "ultra_phase_plan_validated"
            | "ultra_phase_execute_complete"
            | "ultra_phase_profile_check"
            | "ultra_phase_complete"
            | "ultra_plan_complete"
            | "loop_stop"
            | "tui_command_stop"
    )
}

fn check_bounded_verify_commands(trace: &Trace) -> Result<(), String> {
    for event in events_named(&trace.events, "verify_command_timeout") {
        if event.to_string().contains("ArtifactFail") {
            return Err(format!(
                "bounded_verify_commands: verify timeout became ArtifactFail in {event}"
            ));
        }
        if string_field(event, "classification") != Some("OracleError") {
            return Err(format!(
                "bounded_verify_commands: verify timeout lacks OracleError in {event}"
            ));
        }
        if string_field(event, "repair_target") == Some("implementation") {
            return Err(format!(
                "bounded_verify_commands: verify timeout targeted implementation in {event}"
            ));
        }
    }
    for stop in events_named(&trace.events, "tui_command_stop") {
        if string_field(stop, "status") == Some("interrupted")
            && stop.to_string().contains("verify_command_timeout")
        {
            return Err(
                "bounded_verify_commands: verify timeout required human interruption".to_string(),
            );
        }
    }
    Ok(())
}

fn check_bounded_child_processes(trace: &Trace) -> Result<(), String> {
    for event in events_named(&trace.events, "dependency_build_lifecycle") {
        if string_field(event, "setup_status") != Some("timed_out") {
            continue;
        }
        if string_field(event, "setup_timeout_classification") != Some("dependency_setup_timeout") {
            return Err(format!(
                "bounded_child_processes: dependency setup timeout lacks dependency_setup_timeout classification in {event}"
            ));
        }
        if u64_field(event, "setup_duration_ms").unwrap_or_default() == 0 {
            return Err(format!(
                "bounded_child_processes: dependency setup timeout lacks duration telemetry in {event}"
            ));
        }
        if u64_field(event, "setup_timeout_ms").unwrap_or_default() == 0 {
            return Err(format!(
                "bounded_child_processes: dependency setup timeout lacks timeout telemetry in {event}"
            ));
        }
    }
    for event in events_named(&trace.events, "tool_validation_error") {
        if string_field(event, "name") != Some("Bash")
            || string_field(event, "error_kind") != Some("command_timeout")
        {
            continue;
        }
        if u64_field(event, "duration_ms").unwrap_or_default() == 0 {
            return Err(format!(
                "bounded_child_processes: Bash command_timeout lacks duration telemetry in {event}"
            ));
        }
    }
    let terminal_timeout_loop = events_named(&trace.events, "command_timeout_repetition")
        .iter()
        .any(|event| {
            bool_field(event, "terminal") == Some(true)
                || u64_field(event, "repeat_count").unwrap_or_default() >= 3
        });
    if terminal_timeout_loop {
        let stopped_honestly = trace.events.iter().any(|event| {
            matches!(
                string_field(event, "event"),
                Some("loop_stop" | "tui_command_stop" | "ultra_phase_failed")
            ) && event.to_string().contains("command_timeout_loop")
        });
        if !stopped_honestly {
            return Err(
                "bounded_child_processes: terminal command timeout repetition did not stop as command_timeout_loop"
                    .to_string(),
            );
        }
    }
    let tool_execute_events = events_named(&trace.events, "tool_execute");
    let tool_validation_events = events_named(&trace.events, "tool_validation_error");
    let user_command_abort = tool_execute_events
        .iter()
        .chain(tool_validation_events.iter())
        .any(|event| string_field(event, "error_kind") == Some("command_aborted_by_user"));
    for stop in events_named(&trace.events, "tui_command_stop") {
        if string_field(stop, "status") == Some("interrupted") {
            if user_command_abort {
                continue;
            }
            return Err(format!(
                "bounded_child_processes: hanging child pathway required human interruption in {stop}"
            ));
        }
    }
    Ok(())
}

fn check_precise_exhaustion(trace: &Trace) -> Result<(), String> {
    let mut pending_contract_keys: Vec<String> = Vec::new();
    for event in &trace.events {
        let keys = pending_contract_evidence_keys(event);
        if event.get("pending_capability_evidence").is_some() || !keys.is_empty() {
            pending_contract_keys = keys;
        }
        if !matches!(
            string_field(event, "event"),
            Some(
                "loop_stop"
                    | "tui_command_stop"
                    | "ultra_phase_failed"
                    | "final_acceptance_repair_exhausted"
            )
        ) {
            continue;
        }
        let mut event_pending = pending_contract_evidence_keys(event);
        if event_pending.is_empty() {
            event_pending = pending_contract_keys.clone();
        }
        let pending_contract = !event_pending.is_empty();
        let mut saw_capability_unresolved = false;
        let mut saw_loop_progress_exhausted = false;
        for key in [
            "reason",
            "primary_reason",
            "stop_reason",
            "failure_reason",
            "task_reason",
            "last_blocking_reason",
        ] {
            let Some(value) = string_field(event, key) else {
                continue;
            };
            if stranded_budget_label(value) {
                return Err(format!(
                    "precise_exhaustion: terminal {key} stranded at budget label {value:?} in {event}"
                ));
            }
            if value.contains("capability_evidence_unresolved:") {
                saw_capability_unresolved = true;
            }
            if value.contains("loop_progress_exhausted")
                || value.to_ascii_lowercase().contains("exhausted")
            {
                saw_loop_progress_exhausted = true;
            }
            if value.contains("no concrete blocker recorded") {
                return Err(format!(
                    "precise_exhaustion: {key} used empty-handed no-blocker vocabulary ({event_pending:?}) in {event}"
                ));
            }
        }
        if pending_contract && saw_loop_progress_exhausted && !saw_capability_unresolved {
            return Err(format!(
                "precise_exhaustion: loop exhaustion with pending contract evidence must classify capability_evidence_unresolved ({event_pending:?}) in {event}"
            ));
        }
    }
    Ok(())
}

fn pending_contract_evidence_keys(event: &Value) -> Vec<String> {
    let mut keys = string_array(event, "pending_capability_evidence");
    for field in [
        "missing_evidence",
        "missing_capabilities",
        "missing_obligations",
    ] {
        for value in string_array(event, field) {
            if !keys.contains(&value) {
                keys.push(value);
            }
        }
    }
    keys
}

fn stranded_budget_label(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.contains("max_iterations")
        || lower.contains("iteration limit")
        || lower.contains("iteration_limit")
        || lower == "budget_exhausted"
        || lower == "exhausted_budget"
}

fn check_oracle_tristate(trace: &Trace) -> Result<(), String> {
    for event in &trace.events {
        let text = event.to_string();
        if text.contains("OracleError")
            && string_field(event, "repair_target") == Some("implementation")
        {
            return Err(format!(
                "oracle_tristate: OracleError produced implementation repair target in {event}"
            ));
        }
        let deterministic_failure = text.contains("deterministic")
            && (bool_field(event, "ok") == Some(false)
                || string_field(event, "status")
                    .is_some_and(|status| matches!(status, "failed" | "incomplete")));
        if deterministic_failure && !(text.contains("ArtifactFail") || text.contains("OracleError"))
        {
            return Err(format!(
                "oracle_tristate: deterministic verify failure lacks ArtifactFail/OracleError in {event}"
            ));
        }
    }
    Ok(())
}

fn check_degradation_labeling(trace: &Trace) -> Result<(), String> {
    for event in completion_events(trace) {
        let degraded_probe = ["browser_readiness_status", "interaction_evidence_status"]
            .iter()
            .filter_map(|key| string_field(event, key))
            .any(|status| {
                status.starts_with("unavailable:")
                    || status.contains("probe_unavailable")
                    || status.contains("probe_dependency_missing")
            });
        if !degraded_probe {
            continue;
        }
        if string_field(event, "assurance_level") == Some("full") {
            return Err(format!(
                "degradation_labeling: probe unavailable path reported full assurance in {event}"
            ));
        }
        let event_text = event.to_string();
        let has_remediation = event_text.contains("remediation")
            || event_text.contains("probe")
            || trace.summary.contains("remediation")
            || trace.summary.contains("probe");
        if !has_remediation {
            return Err(format!(
                "degradation_labeling: degraded probe path lacks remediation text in {event}"
            ));
        }
    }
    Ok(())
}

fn emit_conformance_run_start(cfg: &Config) {
    use commandagent::config::ProviderRole;
    use commandagent::minimal_loop::verifier_env;

    let host_env_contamination = verifier_env::host_env_contamination();
    let inherited_node_env_normalized = host_env_contamination
        .iter()
        .any(|entry| entry.starts_with("NODE_ENV="));
    let events_path = cfg
        .eval_events_path
        .as_ref()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "unavailable".to_string());
    commandagent::eval_events::emit(
        cfg.eval_events_path.as_deref(),
        json!({
            "event": "run_start",
            "workspace_root": commandagent::eval_events::body_snippet(&cfg.workspace_root.display().to_string()),
            "provider": cfg.provider_label(ProviderRole::Executor),
            "model": commandagent::eval_events::body_snippet(&cfg.model),
            "planner_provider": cfg.provider_label(ProviderRole::Planner),
            "planner_model": commandagent::eval_events::body_snippet(&cfg.planner_model),
            "chat_timeout_secs": cfg.chat_timeout_secs,
            "chat_timeout_source": cfg.chat_timeout_source,
            "prompt_layout": cfg.prompt_layout.as_str(),
            "plan_preset": cfg.plan_preset.as_str(),
            "plan_preset_origin": cfg.plan_preset_origin(),
            "plan_preset_source": cfg.field_sources.plan_preset,
            "profile": cfg.profile,
            "profile_inferred": cfg
                .profile_inference
                .map(|inference| inference.profile)
                .unwrap_or(""),
            "profile_inference_source": cfg
                .profile_inference
                .map(|inference| inference.source.as_str())
                .unwrap_or(""),
            "style": cfg.style,
            "action": format!("{:?}", cfg.action),
            "eval_events_override": commandagent::eval_events::is_eval_events_override(),
            "build_commit": commandagent::build_info::COMMIT,
            "build_dirty": commandagent::build_info::dirty(),
            "build_timestamp": commandagent::build_info::TIMESTAMP,
        }),
    );
    if let Some(sandbox) = commandagent::tools::os_sandbox::status() {
        commandagent::eval_events::emit(
            cfg.eval_events_path.as_deref(),
            json!({
                "event": "bash_sandbox_status",
                "mode": sandbox.mode.as_str(),
                "backend": sandbox.backend,
                "applied": sandbox.applied,
                "reason": sandbox.reason.unwrap_or_default(),
            }),
        );
    }
    commandagent::eval_events::emit(
        cfg.eval_events_path.as_deref(),
        json!({
            "event": "intent_resolved",
            "value": cfg.resolved_run_intent().as_str(),
            "origin": cfg.intent_origin(),
            "source": cfg.intent_source(),
        }),
    );
    commandagent::eval_events::emit(
        cfg.eval_events_path.as_deref(),
        json!({
            "event": "plan_preset_resolved",
            "plan_preset": cfg.plan_preset.as_str(),
            "origin": cfg.plan_preset_origin(),
            "source": cfg.field_sources.plan_preset,
        }),
    );
    if let Some(inference) = cfg.profile_inference {
        commandagent::eval_events::emit(
            cfg.eval_events_path.as_deref(),
            json!({
                "event": "profile_inferred",
                "profile": inference.profile,
                "from": inference.source.as_str(),
                "lifecycle_stage": "process",
            }),
        );
    }
    if !host_env_contamination.is_empty() {
        commandagent::eval_events::emit(
            cfg.eval_events_path.as_deref(),
            json!({
                "event": "host_env_contamination",
                "contamination": host_env_contamination.clone(),
                "lifecycle_stage": "process",
            }),
        );
    }
    if inherited_node_env_normalized {
        commandagent::eval_events::emit(
            cfg.eval_events_path.as_deref(),
            json!({
                "event": "host_env_normalized",
                "variables": ["NODE_ENV"],
                "strategy": "unset_inherited",
                "scope": "bounded_process_children",
                "lifecycle_stage": "process",
            }),
        );
    }
    let host_env_line = if host_env_contamination.is_empty() {
        String::new()
    } else {
        format!(
            "\nHost env: {} detected (verifiers ran with a cleaned environment)",
            host_env_contamination.join(", ")
        )
    };
    commandagent::eval_events::write_run_summary(
        cfg.eval_events_path.as_deref(),
        &format!(
            "Status: running\nAction: {:?}\nEvents: {}{}{}",
            cfg.action,
            events_path,
            cfg.profile_inference
                .map(|inference| format!("\n{}", inference.summary_line()))
                .unwrap_or_default(),
            host_env_line
        ),
    );
}

fn run_matrix_scenario(scenario: MatrixScenario) -> Trace {
    run_matrix_scenario_with_interaction_evidence(scenario, SeededInteractionEvidence::Contract)
}

fn run_matrix_scenario_with_interaction_evidence(
    scenario: MatrixScenario,
    interaction_evidence: SeededInteractionEvidence,
) -> Trace {
    let (trace, failure) = execute_matrix_scenario(scenario, interaction_evidence);
    if let Some(err) = failure {
        let timeout_detail = browser_probe_timeout_detail(&trace)
            .map(|detail| format!("{detail}\n"))
            .unwrap_or_default();
        panic!(
            "{} failed: {err}\n{timeout_detail}events:\n{}",
            scenario.name(),
            render_events(&trace.events)
        );
    }
    assert_no_browser_probe_timeout(&trace);
    trace
}

fn browser_probe_timeout_detail(trace: &Trace) -> Option<String> {
    events_named(&trace.events, "browser_probe")
        .into_iter()
        .find(|event| string_field(event, "failure_kind") == Some("timeout"))
        .map(|event| {
            format!(
                "browser probe timed out; last connection error (output_excerpt): {}",
                string_field(event, "output_excerpt").unwrap_or("<missing>")
            )
        })
}

fn assert_no_browser_probe_timeout(trace: &Trace) {
    if let Some(detail) = browser_probe_timeout_detail(trace) {
        panic!("{detail}\nevents:\n{}", render_events(&trace.events));
    }
}

fn run_matrix_scenario_expecting_failure(
    scenario: MatrixScenario,
    interaction_evidence: SeededInteractionEvidence,
) -> Trace {
    let (mut trace, failure) = execute_matrix_scenario(scenario, interaction_evidence);
    let failure = failure.unwrap_or_else(|| {
        panic!(
            "{} unexpectedly succeeded: {}\nevents:\n{}",
            scenario.name(),
            trace.output,
            render_events(&trace.events)
        )
    });
    trace.output = failure;
    trace
}

fn free_local_port() -> u16 {
    loop {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        if port != 3011 && port != 3000 {
            return port;
        }
    }
}

fn execute_matrix_scenario(
    scenario: MatrixScenario,
    interaction_evidence: SeededInteractionEvidence,
) -> (Trace, Option<String>) {
    let _server_guard = CONFORMANCE_SERVER_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let events_path = root.join(".anvil/runs/conformance/events.jsonl");
    let mut plan = scenario.plan();
    if matches!(
        scenario,
        MatrixScenario::Nextjs | MatrixScenario::GenericPromoted
    ) {
        // Keep the closed goal text and package scripts logical; the browser
        // probes take the free port from the existing phase plan text.
        let port = free_local_port();
        for phase in &mut plan.phases {
            phase.prompt = format!("{} Use port {port}.", phase.prompt);
        }
    }
    std::fs::write(root.join("ultra.yaml"), render_ultra_plan(&plan)).unwrap();
    scenario_prepare_workspace(
        scenario,
        root,
        events_path.parent().unwrap(),
        interaction_evidence,
    );

    let mut cfg = config(root.to_path_buf());
    cfg.eval_events_path = Some(events_path.clone());
    cfg.profile = scenario.configured_profile().to_string();
    cfg.profile_explicit = scenario.profile_explicit();
    emit_conformance_run_start(&cfg);

    let mut planner = FakeClient::new("planner", scenario_planner_replies(scenario));
    let mut execution = FakeClient::new("execution", scenario_execution_replies(scenario));
    let ui = FakeUi::default();
    let (output, failure) = match commandagent::tui::slash::handle_command(
        "/run-ultra-plan ultra.yaml",
        &cfg,
        &mut planner,
        &mut execution,
        &ui,
    ) {
        Ok(output) => (output, None),
        Err(err) => (String::new(), Some(err.to_string())),
    };

    let events = read_events(&events_path);
    let summary = std::fs::read_to_string(events_path.parent().unwrap().join("summary.md"))
        .unwrap_or_default();
    (
        Trace {
            scenario,
            events,
            summary,
            output,
        },
        failure,
    )
}

fn scenario_prepare_workspace(
    scenario: MatrixScenario,
    root: &Path,
    _run_dir: &Path,
    interaction_evidence: SeededInteractionEvidence,
) {
    match scenario {
        MatrixScenario::Nextjs => {
            write_fake_npm_dependency_installer(root);
            write_fake_nextjs_dependencies_ready(root);
            install_fake_playwright(
                root,
                matches!(interaction_evidence, SeededInteractionEvidence::Heuristic),
            );
        }
        MatrixScenario::GenericPromoted => {
            write_fake_npm_dependency_installer(root);
            install_fake_playwright(root, false);
        }
        MatrixScenario::ExternalDraft => external_draft_registry(),
        MatrixScenario::PythonCli | MatrixScenario::GenericStatic => {}
    }
}

const EXTERNAL_DRAFT_PROFILE: &str = "artifact-contract-draft";
const EXTERNAL_DRAFT_ADAPTER: &str = "conformance-lines";
const EXTERNAL_DRAFT_NOTES: &str = "first\nsecond\nthird\n";
const EXTERNAL_DRAFT_REQUEST: &str = r#"{"protocol":"artifact-contract.request/v1","request_id":"conformance-1","inputs":[{"input_id":"notes","path":"notes.txt"}]}"#;
/// A synthetic POSIX shell adapter run by the operator-pinned `/bin/sh`: it
/// counts the lines of its one input under its own opaque IDs.
const EXTERNAL_DRAFT_ADAPTER_SCRIPT: &str = r#"IFS= read -r envelope || :
field() { value=${envelope#*\"$1\":\"}; printf '%s' "${value%%\"*}"; }
request_id=$(field request_id)
nonce=$(field nonce)
workspace=$(field workspace)
path=$(field path)
sha=$(field sha256)
count=0
while IFS= read -r line || [ -n "$line" ]; do count=$((count + 1)); done < "$workspace/$path"
if [ "$count" -eq 3 ]; then status=passed; ok=1; bad=0; code=0; else status=failed; ok=0; bad=1; code=1; fi
printf '{"protocol":"artifact-contract.result/v1","request_id":"%s","nonce":"%s","input_digests":[{"input_id":"notes","sha256":"%s"}],"checks":[{"check_id":"lines/total","target_id":null,"status":"%s","counts":{"expected":1,"executed":1,"passed":%s,"failed":%s,"unresolved":0}}]}\n' "$request_id" "$nonce" "$sha" "$status" "$ok" "$bad"
exit "$code"
"#;

/// Register the external draft profile and its operator adapter registry once
/// per test process. Both roots live in a process-lifetime temporary directory
/// outside every scenario workspace.
fn external_draft_registry() {
    static REGISTRY: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    REGISTRY.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let tooling = root.join("tooling");
        let config = root.join("config");
        let profile = root.join(format!("extension/profiles/{EXTERNAL_DRAFT_PROFILE}"));
        for dir in [&tooling, &config.join("adapters"), &profile] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(tooling.join("lines.sh"), EXTERNAL_DRAFT_ADAPTER_SCRIPT).unwrap();
        let shell = std::fs::canonicalize("/bin/sh").unwrap();
        let descriptor = json!({
            "protocol": "artifact-contract.adapter/v1",
            "adapter_id": EXTERNAL_DRAFT_ADAPTER,
            "executable": {"path": shell, "sha256": sha256_file(&shell)},
            "tooling_root": tooling,
            "entrypoint": "lines.sh",
            "members": {"lines.sh": sha256_file(&tooling.join("lines.sh"))},
            "required": [{"check_id": "lines/total"}],
            "inputs": [{"input_id": "notes"}]
        });
        std::fs::write(
            config.join(format!("adapters/{EXTERNAL_DRAFT_ADAPTER}.json")),
            serde_json::to_vec(&descriptor).unwrap(),
        )
        .unwrap();
        std::fs::write(
            profile.join("manifest.toml"),
            format!(
                r#"[metadata]
id = "{EXTERNAL_DRAFT_PROFILE}"
display_name = "Artifact contract draft"
schema_version = "v2"
task_family = "generic"
[plan]
intent = "create"
phases = [
  {{ id = "implementation", prompt = "Write the requested notes for {{goal}}." }},
  {{ id = "verification", prompt = "Recheck the notes for {{goal}}." }},
]
[artifacts]
required = ["notes.txt"]
[guidance.variants.contract]
triggers = [{{ condition = "always" }}]
messages = {{ instruction = "Write notes.txt and check/request.json." }}
[[checks.final]]
id = "artifact_contract_check"
params = {{ adapter_id = "{EXTERNAL_DRAFT_ADAPTER}", request = "check/request.json" }}
"#
            ),
        )
        .unwrap();
        // SAFETY: set once under the OnceLock before the profile is registered;
        // no other test in this process reads or writes this key.
        unsafe { std::env::set_var("COMMANDAGENT_ADAPTER_CONFIG_ROOT", &config) };
        commandagent::planner::extension_profiles::register(&root.join("extension")).unwrap();
        root
    });
}

fn external_draft_writes() -> AssistantReply {
    AssistantReply {
        content: String::new(),
        tool_calls: vec![
            ToolCall::new(
                "Write",
                json!({"path": "notes.txt", "content": EXTERNAL_DRAFT_NOTES}),
            ),
            ToolCall::new(
                "Write",
                json!({"path": "check/request.json", "content": EXTERNAL_DRAFT_REQUEST}),
            ),
        ],
        prompt_tokens: None,
        completion_tokens: None,
    }
}

fn sha256_file(path: &Path) -> String {
    use sha2::Digest;
    format!("{:x}", sha2::Sha256::digest(std::fs::read(path).unwrap()))
}

fn assert_external_draft_receipt(trace: &Trace) {
    let receipts = events_named(&trace.events, "artifact_contract_check_result");
    assert_eq!(receipts.len(), 1, "{}", render_events(&trace.events));
    let receipt = receipts[0];
    assert_eq!(string_field(receipt, "source"), Some("draft_profile"));
    assert_eq!(
        string_field(receipt, "adapter_id"),
        Some(EXTERNAL_DRAFT_ADAPTER)
    );
    assert_eq!(string_field(receipt, "status"), Some("passed"));
    assert_eq!(string_field(receipt, "stopped_at"), Some("verified"));
    // The host caps the domain at partial and never lifts native assurance.
    assert_eq!(string_field(receipt, "domain_verdict"), Some("partial"));
    assert_eq!(string_field(receipt, "native_effect"), Some("failure_only"));
    let stop = events_named(&trace.events, "tui_command_stop")[0];
    assert_eq!(string_field(stop, "assurance_level"), Some("static"));
    assert_eq!(
        string_field(stop, "assurance_reason"),
        Some("profile_not_admitted")
    );
}

fn scenario_planner_replies(scenario: MatrixScenario) -> Vec<AssistantReply> {
    match scenario {
        MatrixScenario::Nextjs => vec![
            AssistantReply::text(step_plan_json(
                "Create Next.js workspace",
                "implement",
                nextjs_expected_paths(),
                vec!["npm run build".to_string()],
            )),
            AssistantReply::text(step_plan_json(
                "Refresh Next.js workspace",
                "implement",
                nextjs_expected_paths(),
                vec!["npm run build".to_string()],
            )),
        ],
        MatrixScenario::PythonCli => vec![
            AssistantReply::text(step_plan_json(
                "Create Python CSV CLI",
                "implement",
                vec!["pyproject.toml".to_string(), "src/app/main.py".to_string()],
                vec!["python3 -m compileall -q src".to_string()],
            )),
            AssistantReply::text(step_plan_json(
                "Refresh Python CSV CLI",
                "implement",
                vec!["pyproject.toml".to_string(), "src/app/main.py".to_string()],
                vec!["python3 -m compileall -q src".to_string()],
            )),
        ],
        MatrixScenario::GenericStatic => vec![
            AssistantReply::text(step_plan_json(
                "Create generic memo app source",
                "implement",
                vec!["memo.jsx".to_string()],
                Vec::new(),
            )),
            AssistantReply::text(step_plan_json(
                "Record generic static marker",
                "implement",
                vec!["generic-static.txt".to_string()],
                Vec::new(),
            )),
        ],
        MatrixScenario::ExternalDraft => vec![
            AssistantReply::text(step_plan_json(
                "Write the release notes and the adapter request",
                "implement",
                vec!["notes.txt".to_string(), "check/request.json".to_string()],
                Vec::new(),
            )),
            AssistantReply::text(step_plan_json(
                "Rewrite the release notes and the adapter request",
                "implement",
                vec!["notes.txt".to_string(), "check/request.json".to_string()],
                Vec::new(),
            )),
        ],
        MatrixScenario::GenericPromoted => vec![
            AssistantReply::text(step_plan_json(
                "Create package manifest",
                "setup",
                vec!["package.json".to_string()],
                Vec::new(),
            )),
            AssistantReply::text(step_plan_json(
                "Complete promoted Next.js app",
                "implement",
                nextjs_expected_paths()
                    .into_iter()
                    .filter(|path| path != "package.json")
                    .collect(),
                vec!["npm run build".to_string()],
            )),
        ],
    }
}

fn scenario_execution_replies(scenario: MatrixScenario) -> Vec<AssistantReply> {
    match scenario {
        MatrixScenario::Nextjs => vec![
            AssistantReply {
                content: String::new(),
                tool_calls: nextjs_tool_calls(),
                prompt_tokens: None,
                completion_tokens: None,
            },
            AssistantReply {
                content: String::new(),
                tool_calls: nextjs_tool_calls(),
                prompt_tokens: None,
                completion_tokens: None,
            },
        ],
        MatrixScenario::PythonCli => vec![
            AssistantReply {
                content: String::new(),
                tool_calls: vec![
                    ToolCall::new(
                        "Write",
                        json!({"path":"pyproject.toml","content":python_cli_pyproject()}),
                    ),
                    ToolCall::new(
                        "Write",
                        json!({"path":"src/app/main.py","content":python_cli_main()}),
                    ),
                    ToolCall::new(
                        "Write",
                        json!({"path":"README.md","content":python_cli_readme()}),
                    ),
                    ToolCall::new(
                        "Write",
                        json!({"path":"sample.csv","content":python_cli_sample_csv()}),
                    ),
                ],
                prompt_tokens: None,
                completion_tokens: None,
            },
            AssistantReply {
                content: String::new(),
                tool_calls: vec![
                    ToolCall::new(
                        "Write",
                        json!({"path":"pyproject.toml","content":python_cli_pyproject()}),
                    ),
                    ToolCall::new(
                        "Write",
                        json!({"path":"src/app/main.py","content":python_cli_main()}),
                    ),
                    ToolCall::new(
                        "Write",
                        json!({"path":"README.md","content":python_cli_readme()}),
                    ),
                    ToolCall::new(
                        "Write",
                        json!({"path":"sample.csv","content":python_cli_sample_csv()}),
                    ),
                ],
                prompt_tokens: None,
                completion_tokens: None,
            },
        ],
        MatrixScenario::GenericStatic => vec![
            write_reply("memo.jsx", generic_interactive_source()),
            write_reply("generic-static.txt", "static fallback observed\n"),
        ],
        MatrixScenario::ExternalDraft => vec![external_draft_writes(), external_draft_writes()],
        MatrixScenario::GenericPromoted => vec![
            write_reply("package.json", nextjs_complete_package_json()),
            AssistantReply {
                content: String::new(),
                tool_calls: nextjs_tool_calls()
                    .into_iter()
                    .filter(|call| {
                        call.arguments.get("path").and_then(Value::as_str) != Some("package.json")
                    })
                    .collect(),
                prompt_tokens: None,
                completion_tokens: None,
            },
        ],
    }
}

fn config(root: PathBuf) -> Config {
    Config {
        workspace_root: root.clone(),
        state_dir: root.join("state"),
        eval_events_path: None,
        completion_contract_path: None,
        yes: true,
        offline: false,
        context_budget: 1000,
        model: "m".to_string(),
        provider: Provider::Ollama,
        tool_protocol: None,
        openai_api: commandagent::config::OpenAiApi::ChatCompletions,
        prompt_layout: commandagent::config::PromptLayout::Stable,
        plan_preset: commandagent::config::PlanPreset::None,
        intent_override: None,
        planner_model: "pm".to_string(),
        planner_provider: Provider::Gemini,
        planner_think: Some(commandagent::config::OllamaThink::False),
        classifier_model: "pm".to_string(),
        classifier_provider: Provider::Gemini,
        openai_compatible: None,
        ollama_host: "http://localhost:11434".to_string(),
        ollama_think: None,
        lm_studio_host: "http://localhost:1234".to_string(),
        num_predict: 100,
        max_iterations: 6,
        recovery_plan_auto_runs: 0,
        chat_timeout_secs: 1,
        chat_timeout_source: "override:test".to_string(),
        field_sources: commandagent::config::ConfigFieldSources::default(),
        chat_retries: 1,
        stream: false,
        resume: None,
        fresh_session: false,
        no_footer: false,
        narration: commandagent::config::NarrationMode::Normal,
        profile: "generic".to_string(),
        profile_explicit: false,
        profile_inference: None,
        style: "default".to_string(),
        action: Action::Repl,
    }
}

#[derive(Clone)]
struct FakeClient {
    label: &'static str,
    state: Arc<Mutex<FakeClientState>>,
}

struct FakeClientState {
    replies: Vec<AssistantReply>,
    requests: Vec<Vec<ConversationMessage>>,
}

impl FakeClient {
    fn new(label: &'static str, replies: Vec<AssistantReply>) -> Self {
        Self {
            label,
            state: Arc::new(Mutex::new(FakeClientState {
                replies,
                requests: Vec::new(),
            })),
        }
    }
}

impl ChatClient for FakeClient {
    fn label(&self) -> &str {
        self.label
    }

    fn supports_native_tools(&self, _model: &str) -> bool {
        true
    }

    fn boxed_clone(&self) -> Box<dyn ChatClient> {
        Box::new(self.clone())
    }

    fn chat(
        &mut self,
        _model: &str,
        messages: &[ConversationMessage],
        _tools: &[ToolSpec],
        _native_tools_enabled: bool,
    ) -> anyhow::Result<AssistantReply> {
        let mut state = self.state.lock().unwrap();
        state.requests.push(messages.to_vec());
        if state.replies.is_empty() {
            anyhow::bail!("{} fake replies exhausted", self.label);
        }
        Ok(state.replies.remove(0))
    }
}

struct PanicClient {
    label: &'static str,
    message: &'static str,
}

impl PanicClient {
    fn new(label: &'static str, message: &'static str) -> Self {
        Self { label, message }
    }
}

impl ChatClient for PanicClient {
    fn label(&self) -> &str {
        self.label
    }

    fn supports_native_tools(&self, _model: &str) -> bool {
        true
    }

    fn boxed_clone(&self) -> Box<dyn ChatClient> {
        Box::new(PanicClient {
            label: self.label,
            message: self.message,
        })
    }

    fn chat(
        &mut self,
        _model: &str,
        _messages: &[ConversationMessage],
        _tools: &[ToolSpec],
        _native_tools_enabled: bool,
    ) -> anyhow::Result<AssistantReply> {
        panic!("{}", self.message);
    }
}

#[derive(Default)]
struct FakeUi {
    events: Mutex<Vec<String>>,
    interrupted: AtomicBool,
}

impl InteractionUi for FakeUi {
    fn before_model_call(&self, label: &str) -> UiGuard {
        self.events.lock().unwrap().push(format!("model:{label}"));
        UiGuard::noop()
    }

    fn before_tool_call(&self, name: &str) -> UiGuard {
        self.events.lock().unwrap().push(format!("tool:{name}"));
        UiGuard::noop()
    }

    fn publish_status(&self, status: UiStatus) {
        self.events
            .lock()
            .unwrap()
            .push(format!("status:{}:{}", status.provider, status.model));
    }

    fn interrupted(&self) -> bool {
        self.interrupted.load(Ordering::SeqCst)
    }
}

fn step_plan_json(
    goal: &str,
    kind: &str,
    expected_paths: Vec<String>,
    verify: Vec<String>,
) -> String {
    serde_json::to_string(&StepPlan {
        goal: goal.to_string(),
        steps: vec![PlanStep {
            id: "step-1".to_string(),
            kind: kind.to_string(),
            expected_result: "pass".to_string(),
            instruction: goal.to_string(),
            expected_paths,
            verify,
        }],
    })
    .unwrap()
}

fn write_reply(path: &str, content: &str) -> AssistantReply {
    AssistantReply {
        content: String::new(),
        tool_calls: vec![ToolCall::new(
            "Write",
            json!({"path": path, "content": content}),
        )],
        prompt_tokens: None,
        completion_tokens: None,
    }
}

fn nextjs_tool_calls() -> Vec<ToolCall> {
    vec![
        ToolCall::new(
            "Write",
            json!({"path":"package.json","content":nextjs_complete_package_json()}),
        ),
        ToolCall::new(
            "Write",
            json!({"path":"tsconfig.json","content":nextjs_tsconfig_json()}),
        ),
        ToolCall::new(
            "Write",
            json!({"path":"postcss.config.js","content":nextjs_postcss_config()}),
        ),
        ToolCall::new(
            "Write",
            json!({"path":"tailwind.config.ts","content":nextjs_tailwind_config_ts()}),
        ),
        ToolCall::new(
            "Write",
            json!({"path":"src/app/page.tsx","content":nextjs_page_source()}),
        ),
        ToolCall::new(
            "Write",
            json!({"path":"src/app/layout.tsx","content":nextjs_layout_source()}),
        ),
        ToolCall::new(
            "Write",
            json!({"path":"src/app/globals.css","content":nextjs_globals_css()}),
        ),
        ToolCall::new(
            "Write",
            json!({"path":"src/app/global.d.ts","content":"declare module \"*.css\";\n"}),
        ),
    ]
}

fn install_fake_playwright(root: &Path, heuristic: bool) {
    let package = root.join("node_modules").join("playwright");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(
        package.join("package.json"),
        "{\"name\":\"playwright\",\"version\":\"0.0.0-fake\",\"main\":\"index.js\"}\n",
    )
    .unwrap();
    let mut source =
        include_str!("../corpus/apps/editor-save-committed-readback/fixtures/fake-playwright.cjs")
            .replace("__SCENARIO__", "recorded_content_q");
    if heuristic {
        source = source
            .replace("data-anvil-action", "data-disabled-action")
            .replace("data-anvil-state", "data-disabled-state");
    }
    std::fs::write(package.join("index.js"), source).unwrap();
}

fn nextjs_expected_paths() -> Vec<String> {
    vec![
        "package.json".to_string(),
        "tsconfig.json".to_string(),
        "postcss.config.js".to_string(),
        "tailwind.config.ts".to_string(),
        "src/app/layout.tsx".to_string(),
        "src/app/page.tsx".to_string(),
        "src/app/globals.css".to_string(),
        "src/app/global.d.ts".to_string(),
    ]
}

fn nextjs_complete_package_json() -> &'static str {
    r#"{"dependencies":{"next":"^14.2.0","react":"^18.3.0","react-dom":"^18.3.0"},"devDependencies":{"typescript":"^5.5.0","@types/node":"^20.14.0","@types/react":"^18.3.0","@types/react-dom":"^18.3.0","tailwindcss":"^3.4.19","postcss":"^8.5.15","autoprefixer":"^10.4.20"},"scripts":{"build":"next build","dev":"next dev -p 3011","start":"next start -p 3011"}}"#
}

fn nextjs_tsconfig_json() -> &'static str {
    r#"{"compilerOptions":{"target":"ES2017","lib":["dom","dom.iterable","esnext"],"allowJs":true,"skipLibCheck":true,"strict":true,"noEmit":true,"esModuleInterop":true,"module":"esnext","moduleResolution":"bundler","resolveJsonModule":true,"isolatedModules":true,"jsx":"preserve","incremental":true,"plugins":[{"name":"next"}],"baseUrl":".","paths":{"@/*":["./src/*"]}},"include":["next-env.d.ts","**/*.ts","**/*.tsx",".next/types/**/*.ts"],"exclude":["node_modules"]}"#
}

fn nextjs_postcss_config() -> &'static str {
    "module.exports = { plugins: { tailwindcss: {}, autoprefixer: {} } };\n"
}

fn nextjs_tailwind_config_ts() -> &'static str {
    "import type { Config } from 'tailwindcss';\nconst config: Config = { content: ['./src/pages/**/*.{js,ts,jsx,tsx,mdx}', './src/components/**/*.{js,ts,jsx,tsx,mdx}', './src/app/**/*.{js,ts,jsx,tsx,mdx}'], theme: { extend: {} }, plugins: [] };\nexport default config;\n"
}

fn nextjs_layout_source() -> &'static str {
    "import './globals.css';\nexport default function Layout({children}:{children:React.ReactNode}){return <html><body>{children}</body></html>;}"
}

fn nextjs_globals_css() -> &'static str {
    "@tailwind base;\n@tailwind components;\n@tailwind utilities;\n"
}

fn nextjs_page_source() -> &'static str {
    r#""use client";
import { useEffect, useState } from "react";
export default function Page(){
  const [score, setScore] = useState(0);
  const [gameOver, setGameOver] = useState(false);
  const [bullets, setBullets] = useState<{ x: number; y: number }[]>([]);
  const [enemies, setEnemies] = useState([{ x: 10, y: 20 }]);
  const fireBullet = () => setBullets((items) => [...items, { x: 10, y: 90 }]);
  const restart = () => {
    setGameOver(false);
    setScore(0);
    setBullets([]);
    setEnemies([{ x: 10, y: 20 }]);
  };
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "ArrowLeft") fireBullet();
    };
    const frame = requestAnimationFrame(() => {
      bullets.forEach((bullet) => {
        enemies.forEach((enemy) => {
          if (Math.abs(bullet.x - enemy.x) < 12 && Math.abs(bullet.y - enemy.y) < 12) {
            setGameOver(true);
            setScore((value) => value + 10);
          }
        });
      });
      setEnemies((items) => items.map((enemy) => ({ ...enemy, x: enemy.x + 1 })));
    });
    window.addEventListener("keydown", onKeyDown);
    return () => {
      cancelAnimationFrame(frame);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [bullets, enemies]);
  return <main data-anvil-state={score}><button data-anvil-action="primary" onClick={fireBullet}>Start</button><button onClick={restart}>Restart</button><canvas /><p>score {score} enemy collision {gameOver ? "game over" : "playing"}</p></main>;
}
"#
}

fn generic_interactive_source() -> &'static str {
    r#"import { useState } from "react";
export default function Memo(){
  const [items, setItems] = useState([]);
  return <form onSubmit={(event) => { event.preventDefault(); setItems([...items, "note"]); }}>
    <input onChange={() => setItems([...items, "draft"])} />
    <button type="submit">Add</button>
    <ul>{items.map((item, index) => <li key={index}>{item}</li>)}</ul>
  </form>;
}
"#
}

fn python_cli_pyproject() -> &'static str {
    r#"[project]
name = "app"
version = "0.1.0"

[project.scripts]
csv-stats = "app.main:main"
"#
}

fn python_cli_sample_csv() -> &'static str {
    "name,amount\nalpha,1\nbeta,2\n"
}

fn python_cli_readme() -> &'static str {
    "# app\n\n## Usage\n\n```console\n$ python3 src/app/main.py sample.csv\ncolumn | sum | average | max | min\namount | 3 | 1.5 | 2 | 1\n```\n"
}

fn python_cli_main() -> &'static str {
    r#"#!/usr/bin/env python3
import argparse
import csv
import sys
from pathlib import Path


def fmt(value: float) -> str:
    if value.is_integer():
        return str(int(value))
    return f"{value:.3f}".rstrip("0").rstrip(".")


def main() -> None:
    parser = argparse.ArgumentParser(prog="csv-stats")
    parser.add_argument("file", nargs="?")
    args = parser.parse_args()
    if not args.file:
        print("usage: csv-stats <file>", file=sys.stderr)
        raise SystemExit(2)
    path = Path(args.file)
    if not path.is_file():
        print(f"missing file: {path}", file=sys.stderr)
        raise SystemExit(1)
    with path.open(newline="") as handle:
        rows = list(csv.DictReader(handle))
    numeric = {}
    for column in (rows[0].keys() if rows else []):
        values = []
        for row in rows:
            try:
                values.append(float(row[column]))
            except ValueError:
                pass
        if values:
            numeric[column] = (sum(values), sum(values) / len(values), max(values), min(values))
    if not numeric:
        print("no numeric columns", file=sys.stderr)
        raise SystemExit(1)
    print("column | sum | average | max | min")
    for column in sorted(numeric):
        total, average, maximum, minimum = numeric[column]
        print(f"{column} | {fmt(total)} | {fmt(average)} | {fmt(maximum)} | {fmt(minimum)}")


if __name__ == "__main__":
    main()
"#
}

#[cfg(unix)]
fn write_fake_npm_dependency_installer(root: &Path) {
    let bin = root.join("node_modules/.bin");
    std::fs::create_dir_all(&bin).unwrap();
    let exe = shell_quote(&std::env::current_exe().unwrap().display().to_string());
    let script = r#"#!/bin/sh
set -eu
install_pkg() {
  name="$1"
  if grep -q "\"$name\"" package.json 2>/dev/null; then
    mkdir -p "node_modules/$name"
    printf '{"name":"%s"}\n' "$name" > "node_modules/$name/package.json"
  fi
}
if [ "$1" = "install" ]; then
  mkdir -p node_modules/.bin
  install_pkg next
  install_pkg react
  install_pkg react-dom
  install_pkg typescript
  install_pkg @types/node
  install_pkg @types/react
  install_pkg @types/react-dom
  install_pkg tailwindcss
  install_pkg postcss
  install_pkg autoprefixer
  if [ -d node_modules/next ]; then
    printf '#!/bin/sh\nexit 0\n' > node_modules/.bin/next
    chmod +x node_modules/.bin/next
  fi
  printf '{"lockfileVersion":3}\n' > package-lock.json
  exit 0
fi
if [ "$1" = "run" ] && [ "$2" = "build" ]; then
  test -x node_modules/.bin/next || { echo "next missing" >&2; exit 1; }
  if grep -q "\"tailwindcss\"" package.json 2>/dev/null; then
    test -d node_modules/tailwindcss || { echo "tailwindcss missing" >&2; exit 1; }
    test -d node_modules/postcss || { echo "postcss missing" >&2; exit 1; }
    test -d node_modules/autoprefixer || { echo "autoprefixer missing" >&2; exit 1; }
  fi
  echo "fake build ok"
  exit 0
fi
if [ "$1" = "run" ] && [ "$2" = "dev" ]; then
  COMMANDAGENT_CONFORMANCE_FAKE_DEV_SERVER_CHILD=1 COMMANDAGENT_CONFORMANCE_FAKE_DEV_SERVER_PORT="${PORT:-3011}" exec __CONFORMANCE_TEST_EXE__ --ignored --exact suite::conformance_fake_dev_server_child --nocapture >/dev/null
fi
if [ "$1" = "run" ] && [ "$2" = "start" ]; then
  COMMANDAGENT_CONFORMANCE_FAKE_DEV_SERVER_CHILD=1 COMMANDAGENT_CONFORMANCE_FAKE_DEV_SERVER_PORT="${PORT:-3011}" exec __CONFORMANCE_TEST_EXE__ --ignored --exact suite::conformance_fake_dev_server_child --nocapture >/dev/null
fi
echo "unexpected fake npm args: $*" >&2
exit 2
"#
    .replace("__CONFORMANCE_TEST_EXE__", &exe);
    let path = bin.join("npm");
    exec_fixture::stage(&path, Some(&script), "755");
}

#[cfg(unix)]
fn write_fake_nextjs_dependencies_ready(root: &Path) {
    let bin = root.join("node_modules/.bin");
    std::fs::create_dir_all(&bin).unwrap();
    for package in [
        "next",
        "react",
        "react-dom",
        "typescript",
        "@types/node",
        "@types/react",
        "@types/react-dom",
        "tailwindcss",
        "postcss",
        "autoprefixer",
    ] {
        let package_dir = root.join("node_modules").join(package);
        std::fs::create_dir_all(&package_dir).unwrap();
        std::fs::write(package_dir.join("package.json"), "{}\n").unwrap();
    }
    let next_path = bin.join("next");
    exec_fixture::stage(&next_path, Some("#!/bin/sh\nexit 0\n"), "755");
}

#[cfg(unix)]
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

#[cfg(unix)]
#[test]
#[ignore]
fn conformance_fake_dev_server_child() {
    if commandagent::env_compat::var("COMMANDAGENT_CONFORMANCE_FAKE_DEV_SERVER_CHILD")
        .ok()
        .as_deref()
        != Some("1")
    {
        return;
    }
    let port = commandagent::env_compat::var("COMMANDAGENT_CONFORMANCE_FAKE_DEV_SERVER_PORT")
        .unwrap()
        .parse::<u16>()
        .unwrap();
    let listener = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
    const REQUEST_HEAD_LIMIT: usize = 64 * 1024;
    const REQUEST_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
    for stream in listener.incoming() {
        let mut stream = stream.unwrap();
        let _ = stream.set_read_timeout(Some(REQUEST_READ_TIMEOUT));
        // Like a real HTTP server, read the request head before writing the response.
        let mut request_head = Vec::new();
        let mut buffer = [0_u8; 4096];
        loop {
            let remaining = REQUEST_HEAD_LIMIT - request_head.len();
            if remaining == 0 {
                break;
            }
            let limit = remaining.min(buffer.len());
            match std::io::Read::read(&mut stream, &mut buffer[..limit]) {
                Ok(0) => break,
                Ok(read) => {
                    request_head.extend_from_slice(&buffer[..read]);
                    if request_head.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    break;
                }
                Err(_) => break,
            }
        }
        let body = r#"<!doctype html><html><head><title>Conformance</title></head><body><main data-anvil-state="{&quot;score&quot;:0}"><button data-anvil-action="primary">Start</button><button>Restart</button><canvas></canvas><p>score 0 enemy collision playing</p></main></body></html>"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = std::io::Write::write_all(&mut stream, response.as_bytes());
    }
}

#[cfg(not(unix))]
fn write_fake_npm_dependency_installer(root: &Path) {
    let bin = root.join("node_modules/.bin");
    std::fs::create_dir_all(&bin).unwrap();
    let script = r#"@echo off
setlocal
if "%1"=="install" (
  if exist package.json (
    findstr /c:"\"next\"" package.json >nul && mkdir node_modules\next 2>nul
    findstr /c:"\"tailwindcss\"" package.json >nul && mkdir node_modules\tailwindcss 2>nul
    findstr /c:"\"postcss\"" package.json >nul && mkdir node_modules\postcss 2>nul
    findstr /c:"\"autoprefixer\"" package.json >nul && mkdir node_modules\autoprefixer 2>nul
    if exist node_modules\next (
      echo @echo off> node_modules\.bin\next.cmd
      echo exit /b 0>> node_modules\.bin\next.cmd
      echo {"name":"next"}> node_modules\next\package.json
    )
  )
  echo {"lockfileVersion":3}> package-lock.json
  exit /b 0
)
if "%1"=="run" if "%2"=="build" (
  if not exist node_modules\.bin\next.cmd exit /b 1
  echo fake build ok
  exit /b 0
)
echo unexpected fake npm args: %*
exit /b 2
"#;
    std::fs::write(bin.join("npm.cmd"), script).unwrap();
}

#[cfg(not(unix))]
fn write_fake_nextjs_dependencies_ready(root: &Path) {
    let bin = root.join("node_modules/.bin");
    std::fs::create_dir_all(&bin).unwrap();
    for package in ["next", "tailwindcss", "postcss", "autoprefixer"] {
        let package_dir = root.join("node_modules").join(package);
        std::fs::create_dir_all(&package_dir).unwrap();
        std::fs::write(package_dir.join("package.json"), "{}\n").unwrap();
    }
    std::fs::write(bin.join("next.cmd"), "@echo off\r\nexit /b 0\r\n").unwrap();
}

fn read_events(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect()
}

fn terminal_stop(status: &str) -> Value {
    json!({
        "event": "tui_command_stop",
        "status": status,
        "build_commit": commandagent::build_info::COMMIT,
        "build_timestamp": commandagent::build_info::TIMESTAMP,
        "effective_profile": "generic",
        "contract_origin": "synthetic_conformance",
    })
}

fn terminal_summary(status: &str) -> String {
    format!(
        "{}\nStatus: {status}\n",
        commandagent::build_info::summary_line()
    )
}

fn events_named<'a>(events: &'a [Value], name: &str) -> Vec<&'a Value> {
    events
        .iter()
        .filter(|event| event.get("event").and_then(Value::as_str) == Some(name))
        .collect()
}

fn assert_has_event(trace: &Trace, name: &str) {
    assert!(
        trace
            .events
            .iter()
            .any(|event| event.get("event").and_then(Value::as_str) == Some(name)),
        "{} missing event {name}; events:\n{}",
        trace.scenario.name(),
        render_events(&trace.events)
    );
}

fn completion_events(trace: &Trace) -> Vec<&Value> {
    trace
        .events
        .iter()
        .filter(|event| {
            matches!(
                string_field(event, "event"),
                Some("ultra_final_acceptance" | "ultra_plan_complete" | "tui_command_stop")
            )
        })
        .collect()
}

fn string_field<'a>(event: &'a Value, key: &str) -> Option<&'a str> {
    event.get(key).and_then(Value::as_str)
}

fn string_field_path<'a>(event: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut current = event;
    for key in path {
        current = current.get(*key)?;
    }
    current.as_str()
}

fn bool_field(event: &Value, key: &str) -> Option<bool> {
    event.get(key).and_then(Value::as_bool)
}

fn u64_field(event: &Value, key: &str) -> Option<u64> {
    event.get(key).and_then(Value::as_u64)
}

fn string_array(event: &Value, key: &str) -> Vec<String> {
    event
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

fn disconnected_gate_status(status: &str) -> bool {
    matches!(status, "" | "not_applicable" | "not_checked" | "skipped")
}

fn merge_strings(target: &mut Vec<String>, values: Vec<String>) {
    for value in values {
        if !target.contains(&value) {
            target.push(value);
        }
    }
}

fn assert_subset(
    contract: &str,
    key: &str,
    expected_subset: &[String],
    actual: &[String],
) -> Result<(), String> {
    for expected in expected_subset {
        if !actual.contains(expected) {
            return Err(format!(
                "{contract}: {key} dropped prior requirement {expected:?}; final={actual:?}"
            ));
        }
    }
    Ok(())
}

fn dependency_blocked_status(status: &str) -> bool {
    status.contains("dependency_missing")
        || status.contains("setup_blocked")
        || status.contains("authority_required")
        || status.contains("blocked")
}

fn classification_requires_pairing(event: &Value) -> bool {
    let event_name = string_field(event, "event").unwrap_or("");
    if matches!(
        event_name,
        "ultra_final_acceptance_failed"
            | "step_verify_failure"
            | "final_acceptance_repair_failed"
            | "ultra_phase_failed"
            | "repair_unreachable"
    ) {
        return true;
    }
    if event_name == "tui_command_stop" && bool_field(event, "ok") == Some(false) {
        return true;
    }
    string_field(event, "failure_kind").is_some_and(|kind| !kind.is_empty() && kind != "none")
}

fn event_has_repair_or_handoff(event: &Value) -> bool {
    string_field(event, "repair_target")
        .is_some_and(|value| !value.is_empty() && value != "unknown" && value != "none")
        || string_field(event, "recovery_handoff_kind").is_some_and(|value| !value.is_empty())
        || string_field(event, "recovery_prompt_path").is_some_and(|value| !value.is_empty())
        || string_field(event, "suggested_recovery_yaml_command")
            .is_some_and(|value| !value.is_empty())
        || string_field(event, "reason")
            .is_some_and(|reason| reason.contains("dependency_setup_authority_required"))
}

fn has_later_handoff_or_repair(events: &[Value]) -> bool {
    events.iter().any(|event| {
        matches!(
            string_field(event, "event"),
            Some(
                "repair_unreachable"
                    | "recovery_prompt_saved"
                    | "final_acceptance_repair_start"
                    | "step_verify_repair"
            )
        ) || event_has_repair_or_handoff(event)
    })
}

fn render_events(events: &[Value]) -> String {
    events
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

fn latest_event_named<'a>(events: &'a [Value], name: &str) -> Option<&'a Value> {
    events
        .iter()
        .rev()
        .find(|event| event.get("event").and_then(Value::as_str) == Some(name))
}

fn events_named_count(events: &[Value], name: &str) -> usize {
    events
        .iter()
        .filter(|event| event.get("event").and_then(Value::as_str) == Some(name))
        .count()
}

const README_UNREADABLE_ONLY: &str =
    "# app\n\n```console\n$ python3 src/app/main.py < missing.txt\napp:ok\n```\n";

fn python_cli_broken_program_reply() -> AssistantReply {
    AssistantReply {
        content: String::new(),
        tool_calls: vec![
            ToolCall::new(
                "Write",
                json!({"path":"pyproject.toml","content":python_cli_pyproject()}),
            ),
            ToolCall::new(
                "Write",
                json!({"path":"src/app/main.py","content":"print('constant output')\n"}),
            ),
            ToolCall::new(
                "Write",
                json!({"path":"sample.csv","content":python_cli_sample_csv()}),
            ),
        ],
        prompt_tokens: None,
        completion_tokens: None,
    }
}

#[test]
fn conformance_python_cli_missing_example_only_ends_partial_without_repair() {
    let replies = vec![
        python_cli_workspace_reply(false, None),
        python_cli_workspace_reply(false, None),
    ];
    let (result, events, _summary, execution_requests) =
        run_python_cli_scenario_with_replies(replies);
    let output =
        result.unwrap_or_else(|err| panic!("missing README example should end partial: {err}"));
    assert!(output.contains("ultra-plan-run complete"), "{output}");
    assert!(output.contains("Final acceptance: partial"), "{output}");
    assert!(!output.contains("Assurance: full"), "{output}");
    assert!(
        output.contains("add a `$ ` example and its output to README"),
        "{output}"
    );
    assert_eq!(execution_requests, 2, "no extra model calls: {events:?}");
    assert_eq!(
        events_named_count(&events, "final_acceptance_repair_start"),
        0,
        "{events:?}"
    );
    assert_eq!(
        events_named_count(&events, "final_acceptance_repair_failed"),
        0,
        "{events:?}"
    );
    let acceptance = latest_event_named(&events, "ultra_final_acceptance").unwrap();
    assert_eq!(acceptance["final_acceptance_status"], "partial");
    assert_eq!(acceptance["assurance_level"], "partial");
    assert_eq!(acceptance["profile_behavior_probe_status"], "partial");
    let reason = acceptance["primary_reason"].as_str().unwrap_or_default();
    assert!(reason.contains("cli_usage_example_missing:"), "{reason}");
    assert!(
        reason.contains("add a `$ ` example and its output to README"),
        "{reason}"
    );
    let stop = latest_event_named(&events, "tui_command_stop").unwrap();
    assert_eq!(stop["ok"], true, "{stop}");
    assert_eq!(stop["final_acceptance_status"], "partial", "{stop}");
    assert_ne!(stop["assurance_level"], "full", "{stop}");
}

#[test]
fn conformance_python_cli_missing_example_only_never_reaches_text_only_repair() {
    let replies = vec![
        python_cli_workspace_reply(false, None),
        python_cli_workspace_reply(false, None),
        AssistantReply::text("I will add the README usage example next."),
    ];
    let (result, events, _summary, execution_requests) =
        run_python_cli_scenario_with_replies(replies);
    let output = result.unwrap_or_else(|err| panic!("text-only repair must not be reached: {err}"));
    assert!(output.contains("ultra-plan-run complete"), "{output}");
    assert!(output.contains("Final acceptance: partial"), "{output}");
    assert!(!output.contains("Assurance: full"), "{output}");
    assert!(
        output.contains("add a `$ ` example and its output to README"),
        "{output}"
    );
    assert_eq!(execution_requests, 2, "text-only reply must not be called");
    assert_eq!(
        events_named_count(&events, "final_acceptance_repair_start"),
        0,
        "{events:?}"
    );
    assert_eq!(
        events_named_count(&events, "final_acceptance_repair_failed"),
        0,
        "{events:?}"
    );
    let acceptance = latest_event_named(&events, "ultra_final_acceptance").unwrap();
    assert_eq!(acceptance["final_acceptance_status"], "partial");
    assert_ne!(acceptance["final_acceptance_status"], "full_success");
    assert_eq!(acceptance["assurance_level"], "partial");
    let reason = acceptance["primary_reason"].as_str().unwrap_or_default();
    assert!(reason.contains("cli_usage_example_missing:"), "{reason}");
    assert!(
        reason.contains("add a `$ ` example and its output to README"),
        "{reason}"
    );
}

#[test]
fn conformance_python_cli_failed_check_with_missing_example_still_enters_repair() {
    let replies = vec![
        python_cli_broken_program_reply(),
        python_cli_broken_program_reply(),
        python_cli_workspace_reply(true, None),
    ];
    let (result, events, _summary, execution_requests) =
        run_python_cli_scenario_with_replies(replies);
    let output = result.unwrap_or_else(|err| panic!("failed check plus missing example: {err}"));
    assert!(output.contains("ultra-plan-run complete"), "{output}");
    assert!(
        output.contains("Final acceptance: full_success"),
        "{output}"
    );
    assert!(output.contains("Assurance: full"), "{output}");
    assert!(execution_requests >= 3, "repair turn must run: {events:?}");
    assert_eq!(
        events_named_count(&events, "final_acceptance_repair_start"),
        1,
        "{events:?}"
    );
    let acceptance = latest_event_named(&events, "ultra_final_acceptance").unwrap();
    assert_eq!(acceptance["final_acceptance_status"], "full_success");
    assert_eq!(acceptance["assurance_level"], "full");
}

#[test]
fn conformance_python_cli_unreadable_example_ends_partial_without_repair() {
    let replies = vec![
        python_cli_workspace_reply(true, Some(README_UNREADABLE_ONLY)),
        python_cli_workspace_reply(true, Some(README_UNREADABLE_ONLY)),
    ];
    let (result, events, _summary, _execution_requests) =
        run_python_cli_scenario_with_replies(replies);
    let output =
        result.unwrap_or_else(|err| panic!("unreadable example should end partial: {err}"));
    assert!(output.contains("Final acceptance: partial"), "{output}");
    assert!(!output.contains("Assurance: full"), "{output}");
    assert_eq!(
        events_named_count(&events, "final_acceptance_repair_start"),
        0,
        "{events:?}"
    );
    let acceptance = latest_event_named(&events, "ultra_final_acceptance").unwrap();
    assert_eq!(acceptance["final_acceptance_status"], "partial");
    assert_eq!(acceptance["assurance_level"], "partial");
    assert_eq!(acceptance["profile_behavior_probe_status"], "partial");
    let reason = acceptance["primary_reason"].as_str().unwrap_or_default();
    assert!(reason.contains("cli_usage_example_unreadable:"), "{reason}");
    assert!(
        reason.contains("add a readable `$ ` example and its output to README"),
        "{reason}"
    );
}

#[test]
fn conformance_python_cli_following_bash_fence_after_correct_example_reaches_full() {
    let readme = format!(
        "{}\n```bash\npip install .\napp sample.csv\n```\n",
        python_cli_readme()
    );
    let replies = vec![
        python_cli_workspace_reply(true, Some(&readme)),
        python_cli_workspace_reply(true, Some(&readme)),
    ];
    let (result, events, _summary, _execution_requests) =
        run_python_cli_scenario_with_replies(replies);
    let output =
        result.unwrap_or_else(|err| panic!("following bash fence should stay full: {err}"));
    assert!(output.contains("ultra-plan-run complete"), "{output}");
    assert!(
        output.contains("Final acceptance: full_success"),
        "{output}"
    );
    assert!(output.contains("Assurance: full"), "{output}");
    assert_eq!(
        events_named_count(&events, "final_acceptance_repair_start"),
        0,
        "{events:?}"
    );
    let acceptance = latest_event_named(&events, "ultra_final_acceptance").unwrap();
    assert_eq!(acceptance["final_acceptance_status"], "full_success");
    assert_eq!(acceptance["assurance_level"], "full");
}
