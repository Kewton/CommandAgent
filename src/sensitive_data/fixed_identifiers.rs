//! The one place the fixed identifiers live (Issue #548).
//!
//! A *fixed identifier* is a value the product itself owns: every `event` name,
//! every `commandagent.*` schema name, the status/verdict/result machine values,
//! and the built-in tool/protocol names. They must never be rewritten by the
//! secret scrub, and a credential value that equals one of them (or is a
//! substring of one) is refused at registration because redacting it would
//! corrupt the schema.
//!
//! There is no second copy: [`fixed_schema_keys`] and [`is_fixed_identifier`]
//! read these same constants, and the completeness test in `tests.rs` scans the
//! source literals and fails when a new event or schema name is missing here.

/// Keys whose value is a fixed identifier inside a schema container. Such a
/// value is preserved only when it is itself a fixed identifier
/// ([`is_fixed_identifier`]); any other value is scrubbed.
pub const FIXED_SCHEMA_KEYS: &[&str] = &[
    "event",
    "schema_version",
    "status",
    "verdict",
    "type",
    "kind",
    "classification",
    "level",
    "ok",
    "phase",
    "stage",
    "family",
    "envelope_version",
    "lifecycle_stage",
    "tool_name",
    "step_kind",
    "judgement",
    "direction",
    "action",
];

/// Keys whose direct children are themselves a fixed schema (their schema keys
/// are fixed at depth two). `evidence_envelope` is the real product case.
pub const FIXED_SCHEMA_CONTAINERS: &[&str] = &["evidence_envelope"];

/// Per-event schema keys (Issues #1106, #1128).
///
/// A key listed for an event is protected only in the **root object** of a
/// record whose `event` names that event: the scrub never renames it and the
/// strict scrub never refuses it. In another event, in a non-event document,
/// and in a nested object the key is an ordinary dynamic key — refused by the
/// strict scrub and projected by the lenient one. This keeps the over-budget
/// event's number keys and the `reasoning_replay_*` field names of
/// `provider_request` and `provider_response` readable without weakening the
/// scrub for any other JSON.
pub const EVENT_SCHEMA_KEYS: &[(&str, &[&str])] = &[
    (
        "bash_output_spill_reinspect",
        &["reinspect_count", "returned_bytes"],
    ),
    (
        "bash_output_spilled",
        &["file_truncated", "session_total_bytes", "spill_index"],
    ),
    (
        "compaction_applied",
        &[
            "compacted_blocks",
            "context_budget",
            "low_watermark_tokens",
            "over_budget",
            "projected_after_tokens",
            "projected_prompt_tokens",
            "removed_groups",
            "trigger_basis",
        ],
    ),
    (
        "compaction_over_budget",
        &["budget_chars", "context_budget", "remaining_chars"],
    ),
    ("kev_blob_reinspect", &["reinspect_count"]),
    (
        "provider_request",
        &[
            "reasoning_replay_compacted_blocks",
            "reasoning_replay_send_dropped_blocks",
            "reasoning_replay_send_dropped_types",
            "reasoning_replay_unsaved_blocks",
        ],
    ),
    (
        "provider_response",
        &[
            "reasoning_replay_blocks",
            "reasoning_replay_dropped_blocks",
            "reasoning_replay_dropped_types",
        ],
    ),
    ("repeat_failure_guard", &["history_len"]),
    (
        "stage_deadline_exceeded",
        &[
            "clock_scope",
            "deadline_seconds",
            "elapsed_ms",
            "elapsed_seconds",
        ],
    ),
    (
        "structured_stage_session_reset",
        &[
            "remaining_target_count",
            "session_message_count",
            "stage_ids",
        ],
    ),
];

/// Whether `key` is part of the root schema of the record whose event is `event`.
pub fn is_event_schema_key(event: &str, key: &str) -> bool {
    EVENT_SCHEMA_KEYS
        .iter()
        .any(|(name, keys)| *name == event && keys.contains(&key))
}

/// Every fixed identifier: all event names, every `commandagent.*` schema name,
/// the status/verdict/result machine values, and the built-in tool/protocol
/// names.
pub const FIXED_IDENTIFIERS: &[&str] = &[
    "Bash",
    "COMMANDAGENT_REQUIREMENT_PLAN",
    "Edit",
    "Glob",
    "Grep",
    "InvalidBudgetId",
    "KeyIsControl",
    "KeyReachesCommands",
    "NoOperatorRoot",
    "NoSandboxPolicy",
    "Policy(BudgetIdDiffers)",
    "Policy(FallbacksAllowed)",
    "Policy(InvalidAmount)",
    "Policy(InvalidBudgetId)",
    "Policy(InvalidLedgerDir)",
    "Policy(InvalidRoute)",
    "Policy(InvalidTariff)",
    "Policy(LimitTooLarge)",
    "Policy(Malformed)",
    "Policy(ReasoningNotInOutput)",
    "Policy(TooLarge)",
    "Policy(UnsupportedApi)",
    "Policy(WrongProtocol)",
    "Policy(ZeroBound)",
    "PolicyInCommandReach",
    "PolicyUnreadable",
    "PolicyV2(BudgetIdDiffers)",
    "PolicyV2(CacheWritePricesDiffer)",
    "PolicyV2(InvalidAmount)",
    "PolicyV2(InvalidBudgetId)",
    "PolicyV2(InvalidCacheWriteMode)",
    "PolicyV2(InvalidEndpoint)",
    "PolicyV2(InvalidInputBound)",
    "PolicyV2(InvalidLedgerDir)",
    "PolicyV2(InvalidPriceConditions)",
    "PolicyV2(InvalidResponseModels)",
    "PolicyV2(InvalidRoute)",
    "PolicyV2(InvalidTariff)",
    "PolicyV2(InvalidTiers)",
    "PolicyV2(LimitTooLarge)",
    "PolicyV2(Malformed)",
    "PolicyV2(TooLarge)",
    "PolicyV2(UnsupportedApi)",
    "PolicyV2(UnsupportedServiceTier)",
    "PolicyV2(WrongAccountingBasis)",
    "PolicyV2(WrongProtocol)",
    "PolicyV2(ZeroBound)",
    "Read",
    "RouteNotCountable",
    "SandboxOff",
    "SelectedWithNoWallet",
    "Unmetered(GuiSend)",
    "Unmetered(KevSidecar)",
    "Unmetered(ModelCompletion)",
    "Unmetered(ModelProbe)",
    "Unmetered(ProviderCheck)",
    "Unmetered(RequestPattern)",
    "Unmetered(StartupProbe)",
    "Unmetered(Workflow)",
    "Wallet(AccountingBasisChanged)",
    "Wallet(Corrupt)",
    "Wallet(DirectoryInsideWorkspace)",
    "Wallet(DirectoryWritableByCommands)",
    "Wallet(Diverged)",
    "Wallet(Held)",
    "Wallet(Missing)",
    "Wallet(PolicyChanged)",
    "Wallet(ProfileBlank)",
    "Wallet(ProfileChanged)",
    "Wallet(SandboxPolicyUnknown)",
    "Wallet(Unavailable)",
    "Wallet(Vanished)",
    "Wallet(WorkspaceChanged)",
    "Write",
    "aborted",
    "above_maximum",
    "absent",
    "accounted_by",
    "accounting_basis",
    "accounting_record",
    "actual_usage",
    "adapter",
    "adapter_diagnostics",
    "adopted_unreplayed",
    "anchor_stagnation_interlock",
    "arguments_too_deep",
    "arguments_too_large",
    "arguments_without_receipt",
    "artifact-check-diagnostics",
    "artifact_contract_check_result",
    "artifact_contract_refused",
    "artifact_stagnation_feedback",
    "attempt",
    "attempts",
    "baseline_unknown",
    "bash_failures_after_last_write",
    "bash_output_spill_reinspect",
    "bash_output_spill_skipped",
    "bash_output_spilled",
    "bash_path_confinement_rejected",
    "bash_results_after_last_write",
    "bash_results_after_prompt",
    "bash_sandbox_status",
    "bash_sandbox_unavailable",
    "before_execution",
    "below_minimum",
    "blocked",
    "blocked_by_dependency_setup",
    "body_truncated",
    "browser_interaction_probe",
    "browser_probe",
    "budget_closing",
    "budget_exhausted",
    "budget_id",
    "build_pass",
    "cache_write_field_missing",
    "cache_write_in_none_mode",
    "cache_write_split_mismatch",
    "cached_and_written_over_input",
    "calculated",
    "call_index",
    "cancelled",
    "captured",
    "changed_while_read",
    "character_budget",
    "check",
    "check_failed",
    "check_not_run",
    "check_unknown",
    "closed",
    "code",
    "collect_missing_final_acceptance_evidence",
    "collect_missing_release_evidence_or_continue_release_recovery",
    "command_timeout_repetition",
    "commandagent.eval.score/v0",
    "commandagent.extensions/v1",
    "commandagent.fetch-cache/v0",
    "commandagent.fetch-evidence/v0",
    "commandagent.fetch-recording/v0",
    "commandagent.fetch/v0",
    "commandagent.gui-contract/v1",
    "commandagent.gui-working-directory/v1",
    "commandagent.headless-summary/v1",
    "commandagent.operator-check/v1",
    "commandagent.pack.assist/v0",
    "commandagent.pack.eval/v0",
    "commandagent.pass/v1",
    "commandagent.run-trace/v1",
    "commandagent.runs/v1",
    "commandagent.score-checkpoint/v0",
    "commands_passed",
    "commit_failed",
    "committed_sha256",
    "community_profile_verification",
    "compaction_applied",
    "compaction_over_budget",
    "compile_error_extraction",
    "compile_no_snapshot_narrow_retry",
    "compile_rollback_applied",
    "compile_rollback_context_carried",
    "compile_rollback_failed",
    "compile_rollback_skipped",
    "compile_snapshot_saved",
    "complete",
    "completed",
    "completion_contract",
    "completion_contract_bound",
    "completion_contract_command_observation",
    "completion_obligation_review",
    "completion_tokens",
    "completion_verify",
    "conflicting_declaration",
    "context_truncation_suspected",
    "continues",
    "contract_attribute_repair_guidance",
    "contract_observation_incomplete",
    "contract_sha256",
    "cost_missing",
    "declarative_command_check_result",
    "declared_tariff_charge_usd_total",
    "declared_verify_baseline",
    "declared_verify_command_passed",
    "declared_verify_commands",
    "declared_verify_configured",
    "declared_verify_note",
    "declared_verify_result",
    "degraded",
    "dependency_build_lifecycle",
    "dependency_denial_guidance",
    "dependency_directory",
    "dependency_setup_reconciliation",
    "depth_profile",
    "descriptor_sha256",
    "deterministic_step_plan_used",
    "dev_server_lifecycle",
    "dev_server_port_in_use_retry",
    "disposition",
    "draft",
    "draft_profile",
    "duplicate_key",
    "edit_anchor_recovery",
    "edit_anchor_salvaged",
    "edits_after_prompt",
    "effect_env_refused",
    "effect_limit_exceeded",
    "effect_output_refused",
    "effect_path_refused",
    "effect_read_only",
    "empty_response_escalation",
    "empty_response_recovered",
    "enum_mismatch",
    "error",
    "escalation_carryover",
    "example_count",
    "executable",
    "exhausted_after_notice",
    "expected_fail_python_traceback_observed",
    "extension_tool_call",
    "extension_tool_rejected",
    "extension_tool_result",
    "extracted",
    "fail",
    "failed",
    "failed_checks",
    "fallback",
    "fallback_decision",
    "fallback_estimate",
    "final_acceptance_cycle_complete",
    "final_acceptance_cycle_summary",
    "final_acceptance_deterministic_remedies",
    "final_acceptance_repair_complete",
    "final_acceptance_repair_exhausted",
    "final_acceptance_repair_failed",
    "final_acceptance_repair_no_source_change",
    "final_acceptance_repair_start",
    "final_accepted",
    "final_check_started",
    "final_deferrals",
    "final_deferred",
    "final_repair_artifact_unchanged",
    "final_repair_attempts",
    "final_repair_seconds",
    "first_request",
    "fix_command_failure",
    "fix_evidence_recorded",
    "fix_plan_synthesized",
    "fix_regression_contract_bound",
    "fix_reproducer_suggested",
    "fixture",
    "follow_up_child_outcome",
    "follow_up_host_verdict",
    "follow_up_start_snapshot_unavailable",
    "foreign_toolchain_detected",
    "full",
    "function",
    "future_phase_annotation",
    "generic_contract_bound",
    "groups",
    "guard_reason",
    "gui_trial_stop_completed",
    "gui_trial_stop_requested",
    "h05_collision",
    "held_usd",
    "hidden_path_feedback",
    "hook_snapshot_feedback",
    "hook_snapshot_restored",
    "hook_snapshot_saved",
    "host_env_contamination",
    "host_env_normalized",
    "host_write_suppressed",
    "http_error",
    "human_directive_confirmed",
    "human_directive_continuation_started",
    "human_directive_continuation_stopped",
    "human_directive_proposed",
    "incomplete",
    "ingest_candidate_ids_injected",
    "ingest_plan_synthesized",
    "ingest_snapshot_structure_injected",
    "input_over_bound",
    "input_revision_mismatch",
    "input_revision_unavailable",
    "input_zero",
    "inspect_command_normalized",
    "inspect_internal_panic",
    "inspect_mutation_tool_rejected",
    "inspect_process_tree",
    "inspect_summary_and_resume_or_rerun",
    "insufficient_remaining_iterations",
    "intent_resolved",
    "interrupted",
    "interrupted by user",
    "interrupted_after_start",
    "invalid",
    "invalid_descriptor",
    "invalid_pin",
    "invalid_value",
    "investigation_adjudicated",
    "investigation_plan_synthesized",
    "isolation.probe_cleanup",
    "items",
    "iteration",
    "iteration_budget_exhausted",
    "iteration_limit",
    "iterations_used",
    "judged_as",
    "kev_advisory_semantic_repeat",
    "kev_advisory_stagnation",
    "kev_blob_reinspect",
    "kev_context_gate",
    "kev_guard_hard_block",
    "kev_guard_soft_nudge",
    "last_bash_after_last_write_succeeded",
    "last_successful_write_iteration",
    "ledger_intact",
    "legacy_detail",
    "limit_usd",
    "link_directory",
    "local_pack",
    "locally_valid",
    "logical_global",
    "logical_per_stage",
    "loop_stop",
    "lossy_number",
    "malformed_json",
    "message",
    "min_remaining_iterations",
    "missing",
    "missing_required",
    "model_missing",
    "model_not_declared",
    "name_collision",
    "native_tool_parse_retry_feedback",
    "next_action_selected",
    "next_final",
    "no_progress_feedback",
    "no_provider_request",
    "no_successful_edit",
    "no_tool_call_at_output_limit",
    "no_unresolved_failure",
    "non_test_diff_hash",
    "none",
    "normal_final_after_successful_edit",
    "normal_marker",
    "not_applicable",
    "not_applied",
    "not_checked",
    "not_checked_by_design",
    "not_provided",
    "not_ready",
    "not_recorded",
    "not_run",
    "note_chars",
    "notice",
    "num_predict",
    "obligation_count",
    "observed",
    "offline_command_blocked",
    "ok",
    "omitted",
    "openrouter_provider_observed",
    "os_sandbox",
    "other_path",
    "output_limit_feedback",
    "output_over_bound",
    "over_reservation",
    "overflow",
    "oversize",
    "owner",
    "pack_check_result",
    "pack_injected",
    "pack_refused",
    "panic_caught",
    "parse_failed",
    "partial",
    "pass",
    "passed",
    "path_fallback_evaluated",
    "pattern_mismatch",
    "pending",
    "verdict_pending",
    "phase_verification_result",
    "physical",
    "physical_sends",
    "pinned_process",
    "pipeline_dropped",
    "pipeline_error_extraction",
    "plan_final_contract",
    "plan_only_turn",
    "plan_preset_resolved",
    "plan_run_step",
    "plan_step_completed",
    "plan_step_started",
    "planner_error",
    "planner_fallback_plan",
    "planner_plan_sanitized",
    "planner_quality_issue",
    "planner_quality_retry",
    "planner_quality_retry_degraded",
    "planner_quality_retry_exhausted",
    "planner_quality_warning",
    "planner_raw_output_shape",
    "planner_verify_command_normalized",
    "policy_rejected_bash",
    "policy_sha256",
    "post_edit_bash_wrap_up",
    "post_edit_low_budget_wrap_up",
    "pre_edit_low_budget_wrap_up",
    "preclosure_verifier_replacements_validated",
    "preset_step_converted",
    "preset_ultra_plan_used",
    "probe_area_left",
    "probe_preflight",
    "process_failed",
    "profile-tool.commit-receipt/v1",
    "profile-tool.process/v1",
    "profile-tool.request/v1",
    "profile-tool.result/v1",
    "profile-tool.schema/v1",
    "profile_behavior_probe",
    "profile_inference_suppressed",
    "profile_inferred",
    "profile_invariant_repair",
    "profile_invariant_repair_build_verify",
    "profile_not_generic",
    "profile_reinferred",
    "profile_tool",
    "profile_tool_commit",
    "profile_tool_effect_call",
    "profile_tool_effect_rejected",
    "profile_tool_refused",
    "profile_tools",
    "prompt_version",
    "propose-artifacts",
    "protected_path_mutation_rejected",
    "provider_billed",
    "provider_billed_cost_calls",
    "provider_billed_cost_complete",
    "provider_billed_cost_usd",
    "provider_billed_cost_usd_total",
    "provider_cold_start_exhausted",
    "provider_cold_start_permanent_failure",
    "provider_cold_start_wait",
    "provider_error",
    "provider_parse_error",
    "provider_reasoning_tokens",
    "provider_request",
    "provider_response",
    "provider_retry",
    "provider_transient_retry",
    "provider_transient_retry_exhausted",
    "provider_turn_aborted_by_user",
    "provider_turn_duration",
    "provider_turn_timeout",
    "provider_turn_timeout_recovered",
    "provider_unsupported",
    "python_cli_implementation_plan_canonicalized",
    "read_only_stagnation_feedback",
    "read_only_tool_rejected",
    "read_without_lock",
    "ready",
    "reasoning_over_output",
    "received_call",
    "received_native",
    "recovery_boundary_snapshot",
    "recovery_candidate_completion_requirements_bound",
    "recovery_candidate_verify_commands_bound",
    "recovery_capability_observer_bound",
    "recovery_completion_contract_bound",
    "recovery_continuation_prepared",
    "recovery_control_retained",
    "recovery_fix_contract_resumed",
    "recovery_fix_safety_verification",
    "recovery_generated_completion_contract_completed",
    "recovery_handoff_fidelity_bound",
    "recovery_handoff_fidelity_failed",
    "recovery_host_final_success_verification_failed",
    "recovery_host_final_success_verification_passed",
    "recovery_observation_effect_policy_bound",
    "recovery_plan_auto_run_complete",
    "recovery_plan_auto_run_start",
    "recovery_preflight_control_audit",
    "recovery_preflight_effect_observation",
    "recovery_preflight_observation",
    "recovery_product_mutation_observed",
    "recovery_promotion_decision",
    "recovery_prompt_save_failed",
    "recovery_prompt_saved",
    "recovery_read_only_post_step_repair_suppressed",
    "recovery_repair_obligation_observed",
    "recovery_step_plan_verify_commands_bound",
    "recovery_treatment_delta",
    "recovery_treatment_promoted",
    "recovery_ultra_plan_save_failed",
    "recovery_verifier_obligations_formed",
    "recovery_verifier_owner_binding",
    "recovery_verifier_plan_admission",
    "recovery_verifier_plan_return_rejected",
    "recovery_verifier_repairability",
    "reduced",
    "registry_unavailable",
    "released",
    "remaining_calls",
    "remaining_calls_reached",
    "remaining_iterations",
    "repair_applied",
    "repair_binding",
    "repair_final_acceptance_failure",
    "repair_regeneration",
    "repair_release_gate_failure",
    "repair_start_write_guidance_queued",
    "repair_target_reclassified",
    "repair_unreachable",
    "repeat_error_advisory",
    "repeat_failure_guard",
    "replay_turn_unrecorded",
    "replayed",
    "report_ok",
    "reported",
    "request",
    "request_id",
    "request_pattern_resolved",
    "requested",
    "required_field_missing",
    "requirement_plan",
    "rerun",
    "reserved",
    "resolved_failures",
    "response_after_deadline",
    "response_after_final_repair_window",
    "response_malformed",
    "result_rejected",
    "result_sha256",
    "resume_or_rerun_command",
    "resume_start",
    "resumed_conversation",
    "retry_once",
    "route_confirmed",
    "route_proposed",
    "route_refused",
    "route_unbound_recovery",
    "row_status",
    "run_acceptance_or_review_changes",
    "run_budget",
    "run_budget.controls",
    "run_budget.declaration",
    "run_budget.ledger",
    "run_budget.route.executor",
    "run_budget.route.planner",
    "run_budget_refused",
    "run_budget_selected",
    "run_budget_summary",
    "run_completed",
    "run_failed",
    "run_interrupted",
    "run_nonce",
    "run_setup_interaction_probe_to_enable_interaction_release_checks",
    "run_stage_ledger",
    "run_start",
    "run_stop",
    "running",
    "runtime_bash_policy",
    "runtime_sha256",
    "same_command",
    "schema_limit_exceeded",
    "schema_mismatch",
    "schema_refusal_limit",
    "schema_scrubbed",
    "schema_sha256",
    "schema_unsupported",
    "schema_violation",
    "scope_exit_before_next_final",
    "score_checkpoint",
    "secret_scope",
    "secret_scope_refused",
    "selected_pack_invalid",
    "send_error",
    "server_reaped",
    "service_tier_missing",
    "service_tier_not_default",
    "setup_scaffold_completed",
    "side_effect_path_dropped",
    "skipped",
    "source",
    "speculative_phase_plan_adopted",
    "speculative_phase_plan_discarded",
    "speculative_phase_plan_not_started",
    "speculative_phase_plan_provider_call",
    "speculative_phase_plan_started",
    "spent_usd",
    "stage_contract_refused",
    "stage_deadline_exceeded",
    "stage_incomplete",
    "stage_ledger_refused",
    "stage_run_ended",
    "stage_schema_refusal_limit",
    "state_binding_diagnosis",
    "static",
    "step_capability_evidence_check",
    "step_completion_blocked",
    "step_obligation_scope",
    "step_oracle_tier_degraded",
    "step_prompt_contract",
    "step_short_circuited",
    "step_verify_failure",
    "step_verify_repair",
    "string_too_long",
    "string_too_short",
    "structured_stage_checks",
    "structured_stage_incomplete",
    "structured_stage_refused",
    "structured_stage_session_reset",
    "structured_stage_unmet",
    "structured_stages",
    "structured_stages_summary",
    "success",
    "successful_bash_after_prompt",
    "successful_bash_since_latest_edit",
    "successful_write_count",
    "target",
    "targets",
    "tariff_inconsistent",
    "temporary_parent",
    "terminal_handoff",
    "test_node_event",
    "time_profile",
    "too_few_items",
    "too_many_elements",
    "too_many_items",
    "tool",
    "tool_args_path_malformed",
    "tool_args_path_near_root_corruption",
    "tool_args_path_normalized",
    "tool_args_path_salvaged",
    "tool_args_recovered",
    "tool_arguments_truncated_at_output_limit",
    "tool_call",
    "tool_call_raw",
    "tool_execute",
    "tool_parse_failure",
    "tool_policy_error",
    "tool_read_unchanged",
    "tool_validation_error",
    "total_mismatch",
    "trailing_data",
    "transport",
    "tree_mark",
    "tree_stable",
    "triggered",
    "triggered_iteration",
    "truncated",
    "tui_command_start",
    "tui_command_stop",
    "ultra_context_initialized",
    "ultra_final_acceptance",
    "ultra_final_acceptance_failed",
    "ultra_partial_artifact_summary",
    "ultra_phase_complete",
    "ultra_phase_context_attached",
    "ultra_phase_context_updated",
    "ultra_phase_failed",
    "ultra_phase_start",
    "ultra_plan_complete",
    "ultra_plan_failed",
    "ultra_plan_generation_attempt",
    "ultra_plan_generation_failed",
    "ultra_plan_generation_metadata_normalized",
    "ultra_plan_generation_retry",
    "ultra_plan_generation_succeeded",
    "ultra_plan_generation_tool_call_rejected",
    "ultra_plan_raw_output_shape",
    "unavailable",
    "unchanged",
    "unconsumed",
    "union_no_match",
    "unknown",
    "unknown_billing",
    "unknown_field",
    "unknown_key",
    "unknown_tool_id",
    "unparseable",
    "unrequested",
    "unresolved",
    "unresolved_bash_failures",
    "unresolved_failure",
    "unresolved_write_failures",
    "unsettled",
    "unsuccessful_bash_after_prompt",
    "unverified",
    "usage_inconsistent",
    "usage_missing",
    "usage_not_object",
    "usage_tariff",
    "user_update",
    "valid_block",
    "verified_mark",
    "verify_canonicalized",
    "verify_command_normalized_at_runtime",
    "verify_command_observed",
    "verify_command_results",
    "verify_command_substituted",
    "verify_command_timeout",
    "verify_command_timeout_substitution",
    "verify_default_bound",
    "verify_demoted_advisory",
    "verify_install_substituted",
    "verify_refusal_feedback_queued",
    "verify_repair_progress",
    "verify_repair_turn",
    "veto",
    "wall_seconds",
    "workflow_adjudicated",
    "workflow_edge_fired",
    "workflow_node_run_created",
    "workflow_node_started",
    "workflow_reproducer_bound",
    "workflow_reproducer_prevalidated",
    "workflow_started",
    "workspace_cd_stripped",
    "workspace_descriptor",
    "workspace_sha256",
    "write_failure_after_last_write",
    "write_required_off_target_write_allowed",
    "wrong_type",
    "zero_charge",
];

/// The fixed labels rendered around values in `summary.md` and the Gate 3/Gate
/// 4 boundary transcript (Issue #1079). These are the labels written by
/// `eval_events::human_summary`, `summary_language`, `eval_events`'s summary
/// body, `tui::repl::present_and_record_terminal`, and
/// `tui::boundary_shell::transcript`. A secret equal to a label or a fragment
/// of one is refused so masking a whole labelled line cannot rewrite the
/// record's structure.
pub const FIXED_LABELS: &[&str] = &[
    "1. Confirmed identity",
    "2. Terminal projection",
    "3. Definition of done",
    "4. Machine evidence",
    "5. Stop reason",
    "Action",
    "Action hooks",
    "Active Goal",
    "Active Run ID",
    "Active command",
    "Active profile",
    "Active prompt layout",
    "Active requested port",
    "Active style",
    "Assurance",
    "Assurance ceiling",
    "Browser readiness",
    "Browser readiness evidence",
    "Build",
    "Card hash",
    "Changed files",
    "Command",
    "Command completion",
    "Command status",
    "Command succeeded",
    "Commands",
    "Compatible reasoning replay",
    "Compile rollback applied",
    "Completed before this plan",
    "Completed phases",
    "Completion status",
    "Confirmation ID",
    "Confirmed Full meaning",
    "Context budget",
    "Context truncation warning",
    "Continuation plan",
    "Continued modification",
    "Contract",
    "Contract checks",
    "Contract origin",
    "Current activity",
    "Current phase",
    "Current scope",
    "Current step",
    "D-3c acceptance sheet",
    "Declared tariff charge",
    "Depth profile",
    "Directive continuation metadata",
    "Directive hash",
    "Directive round",
    "Effective profile",
    "Event stream",
    "Evidence arbitration",
    "Exit code",
    "Failed phase",
    "Failed phases",
    "Failure kind",
    "Final acceptance",
    "Footer",
    "Full meaning",
    "Gate",
    "Gate 3",
    "Gate 3 — Acceptance",
    "Gate 4",
    "Gate 4 — Failure and next action",
    "Generation profile (duration-weighted eval tokens)",
    "Goal",
    "Host env",
    "Inference",
    "Interaction evidence",
    "Interaction evidence path",
    "Interaction probe preflight",
    "Interaction verification",
    "Lifecycle",
    "Machine details",
    "Manifest",
    "Manifest hash",
    "Manifest source",
    "Missing tokens",
    "Model",
    "Narration",
    "Next action",
    "Output token limit",
    "Overlay base",
    "Pack",
    "Pack source",
    "Paths",
    "Phases completed",
    "Pending phases",
    "Phase",
    "Phase list",
    "Plan",
    "Plan adherence",
    "Planner diagnostics",
    "Planner model",
    "Planner provider",
    "Planner release risk",
    "Primary stop reason",
    "Planner repaired",
    "Port",
    "Present tokens",
    "Probe",
    "Process",
    "Product summary",
    "Profile",
    "Profile promoted",
    "profile_inferred",
    "Prompt layout",
    "Provider",
    "Provider billed cost",
    "Provider usage by role",
    "Recovery UltraPlan YAML saved",
    "Recovery handoff",
    "Recovery next action",
    "Recovery UltraPlan command",
    "Recovery prompt command",
    "Recovery prompt saved",
    "Release gate",
    "Release gate reasons",
    "Release quality completion",
    "Request",
    "Requested port",
    "Restart verification",
    "Result",
    "Route",
    "Run budget sends",
    "Run budget latch",
    "Run budget stop",
    "Run budget unknown sends",
    "Run result",
    "Run summary",
    "Runtime acceptance",
    "Section 5",
    "Session/REPL status",
    "Sheet path",
    "State dimensions changed",
    "Status",
    "Stop reason",
    "Streaming",
    "Structured stages",
    "Suggested recovery command",
    "Suggested YAML command",
    "Suggested command",
    "Surface fit",
    "Surface fit guidance",
    "TUI command failed",
    "Target run ID",
    "Telemetry",
    "Terminal summary",
    "Task status",
    "Text entry target",
    "Text input state change",
    "Time profile",
    "Time profile by phase",
    "Timeout",
    "Token echoed",
    "Typed next actions",
    "Typed token",
    "UltraPlan accepted",
    "Unverified (probe required)",
    "Value tag at confirmation",
    "Verification",
    "Verification commands",
    "Workspace",
    "browser_readiness_applicable",
    "browser_readiness_execution_status",
    "resume",
    "close",
    "completion_contract_generated",
    "completion_contract_path",
    "completion_contract_path_merge_enabled",
    "completion_contract_verification_enabled",
    "elevated_model",
    "approval_required",
    "external_contract_checked",
    "external_contract_ok",
    "human_directive",
    "interaction_evidence_applicable",
    "interaction_evidence_execution_status",
    "pack_change",
    "plan normalized",
    "recovery_circle",
    "retry",
    "ゲート",
    "保証",
    "停止理由",
    "変更ファイル",
    "実行後の検証パック再確認に失敗しました",
    "実行結果",
    "未実行",
    "検証",
    "検証コマンド",
    "次の一手",
    "終了コード",
    "結果",
    "通過",
];

/// Whether `key` is a schema key whose value is a fixed identifier.
pub fn is_fixed_schema_key(key: &str) -> bool {
    FIXED_SCHEMA_KEYS.contains(&key)
}

/// Whether `key` names a container whose direct children are a fixed schema.
pub fn is_fixed_container(key: &str) -> bool {
    FIXED_SCHEMA_CONTAINERS.contains(&key)
}

/// Normalize a rendered label or candidate value so leading bullets/headings
/// and a trailing colon/space do not change whether it names a fixed label.
fn normalize_label(value: &str) -> String {
    let mut text = value.trim();
    loop {
        if let Some(rest) = text.strip_prefix("- ").or_else(|| text.strip_prefix("* ")) {
            text = rest.trim_start();
            continue;
        }
        if let Some(rest) = text.strip_prefix('#') {
            text = rest.trim_start_matches('#').trim_start();
            continue;
        }
        break;
    }
    let text = text.trim_end();
    let text = text
        .strip_suffix(':')
        .or_else(|| text.strip_suffix('：'))
        .unwrap_or(text)
        .trim_end();
    text.to_string()
}

/// The shortest normalized label fragment refused at registration. Eight
/// characters is the credential minimum; 12 keeps ordinary eight- and
/// nine-character words that happen to occur inside a longer label registrable
/// while still refusing any fragment long enough to be a likely label.
pub const MIN_FIXED_LABEL_FRAGMENT_LEN: usize = 12;

/// The dynamic `Run budget (…)` line is a fixed label whose parenthesized
/// basis/ID vary per run. Reserve only the exact fixed prefix or a complete
/// label body ending in `)` with no colon or inner closing parenthesis, so a
/// value that contains the label is not refused.
fn is_run_budget_label(normalized: &str) -> bool {
    const PREFIX: &str = "Run budget (";
    if normalized == PREFIX {
        return true;
    }
    let Some(body) = normalized
        .strip_prefix(PREFIX)
        .and_then(|rest| rest.strip_suffix(')'))
    else {
        return false;
    };
    !body.contains(['\n', '\r', ')']) && !normalized.contains([':', '：'])
}

/// Whether `value` is exactly one of the fixed identifiers.
pub fn is_fixed_identifier(value: &str) -> bool {
    FIXED_IDENTIFIERS.contains(&value)
}

/// Whether `value` is a fixed label after markup/colon normalization.
pub fn is_fixed_label(value: &str) -> bool {
    let normalized = normalize_label(value);
    !normalized.is_empty()
        && (is_run_budget_label(&normalized)
            || FIXED_LABELS
                .iter()
                .any(|label| normalize_label(label) == normalized))
}

/// Whether a credential/plain value collides with the fixed labels.
///
/// Only two shapes are refused: a normalized value equal to a normalized label,
/// or a normalized value that is a contiguous substring of a normalized label
/// and is at least [`MIN_FIXED_LABEL_FRAGMENT_LEN`] characters long. A label
/// that appears inside a longer value is not refused: the longer value spans
/// the label and is handled by the whole-line scrub.
pub fn collides_with_fixed_label(value: &str) -> bool {
    let normalized = normalize_label(value);
    if normalized.is_empty() {
        return false;
    }
    if is_run_budget_label(&normalized) {
        return true;
    }
    let normalized_len = normalized.chars().count();
    FIXED_LABELS.iter().any(|label| {
        let label = normalize_label(label);
        label == normalized
            || (normalized_len >= MIN_FIXED_LABEL_FRAGMENT_LEN && label.contains(&normalized))
    })
}

/// Issue #1079 rule 4: whether `value` is, at [`super::MIN_GENERIC_SECRET_LEN`]
/// characters or more, a substring of a fixed piece that stays in a report
/// after the whole report is masked (a heading or label with the real line
/// breaks around it), as it is or with white space folded. Such a value would
/// survive the masking, so it is refused instead.
pub fn collides_with_report_piece(value: &str) -> bool {
    let value = value.trim();
    if value.chars().count() < super::MIN_GENERIC_SECRET_LEN {
        return false;
    }
    let folded = fold_whitespace(value);
    crate::eval_events::masked_report_pieces()
        .iter()
        .any(|piece| piece.contains(value) || fold_whitespace(piece).contains(&folded))
}

fn fold_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether a credential/plain value collides with the fixed identifiers or
/// fixed labels.
///
/// True when the value equals a fixed identifier, is a substring of one, starts
/// with the reserved `commandagent.` schema prefix, or collides with a fixed
/// label under [`collides_with_fixed_label`]. The reverse — a fixed value
/// appearing only inside a longer value — is not a collision.
pub fn collides_with_fixed_identifier(value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    if value.starts_with("commandagent.")
        || collides_with_fixed_label(value)
        || collides_with_report_piece(value)
    {
        return true;
    }
    FIXED_IDENTIFIERS
        .iter()
        .any(|fixed| *fixed == value || fixed.contains(value))
}

/// Issue #973: the words the G2 schema protocol owns: its protocol ID, refusal
/// kinds, receipt stages, and diagnostic codes. A property name or an enum value an
/// operator chooses is not here: a scrub that changes one refuses the schema instead.
#[cfg(test)]
mod profile_tool_schema_tests {
    use super::{collides_with_fixed_identifier, is_fixed_identifier};
    use crate::sensitive_data::SecretCatalog;

    const WORDS: [&str; 31] = [
        "profile-tool.schema/v1",
        "schema_unsupported",
        "schema_limit_exceeded",
        "schema_scrubbed",
        "schema_mismatch",
        "input_revision_unavailable",
        "input_revision_mismatch",
        "schema_violation",
        "received_call",
        "received_native",
        "before_execution",
        "arguments_too_deep",
        "arguments_too_large",
        "arguments_without_receipt",
        "too_many_elements",
        "duplicate_key",
        "malformed_json",
        "trailing_data",
        "lossy_number",
        "missing_required",
        "unknown_key",
        "wrong_type",
        "enum_mismatch",
        "union_no_match",
        "string_too_short",
        "string_too_long",
        "pattern_mismatch",
        "below_minimum",
        "above_maximum",
        "too_few_items",
        "too_many_items",
    ];

    #[test]
    fn each_word_is_reserved_and_a_credential_equal_to_one_is_refused() {
        for word in WORDS {
            assert!(is_fixed_identifier(word), "{word}");
            assert!(collides_with_fixed_identifier(word), "{word}");
            assert!(
                SecretCatalog::new()
                    .register_credential("DUMMY_API_KEY", word)
                    .is_err(),
                "{word}"
            );
        }
    }

    #[test]
    fn a_normal_credential_leaves_the_words_unchanged() {
        let credential = "fake-credential-973-not-a-real-key";
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("DUMMY_API_KEY", credential)
            .unwrap();
        for word in WORDS {
            let text = format!("{word} {credential}");
            assert_eq!(catalog.scrub(&text), format!("{word} <redacted>"));
        }
    }
}

/// Issue #974: the words the G3 effect owns: its name, runtime kind, protocol IDs, refusal
/// kinds, events, and the receipt's digest fields. An output ID, a path, and a diagnostic
/// an operator's tool chooses are not here.
#[cfg(test)]
mod profile_tool_effect_tests {
    use super::{FIXED_IDENTIFIERS, collides_with_fixed_identifier, is_fixed_identifier};
    use crate::sensitive_data::SecretCatalog;

    const WORDS: [&str; 21] = [
        "propose-artifacts",
        "pinned_process",
        "profile-tool.process/v1",
        "profile-tool.request/v1",
        "profile-tool.result/v1",
        "profile-tool.commit-receipt/v1",
        "effect_read_only",
        "effect_limit_exceeded",
        "effect_output_refused",
        "effect_path_refused",
        "effect_env_refused",
        "process_failed",
        "result_rejected",
        "commit_failed",
        "profile_tool_effect_call",
        "profile_tool_effect_rejected",
        "profile_tool_commit",
        "committed_sha256",
        "result_sha256",
        "runtime_sha256",
        "unavailable",
    ];

    #[test]
    fn each_word_is_reserved_once_and_a_credential_equal_to_one_is_refused() {
        for word in WORDS {
            assert!(is_fixed_identifier(word), "{word}");
            assert!(collides_with_fixed_identifier(word), "{word}");
            assert_eq!(
                FIXED_IDENTIFIERS
                    .iter()
                    .filter(|fixed| **fixed == word)
                    .count(),
                1,
                "{word}"
            );
            assert!(
                SecretCatalog::new()
                    .register_credential("DUMMY_API_KEY", word)
                    .is_err(),
                "{word}"
            );
        }
    }

    #[test]
    fn a_normal_credential_leaves_the_words_unchanged() {
        let credential = "fake-credential-974-not-a-real-key";
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("DUMMY_API_KEY", credential)
            .unwrap();
        for word in WORDS {
            let text = format!("{word} {credential}");
            assert_eq!(catalog.scrub(&text), format!("{word} <redacted>"));
        }
    }
}

/// Issue #1265: the additive low-budget wrap-up event name.
#[cfg(test)]
mod low_budget_wrap_up_event_tests {
    use super::{FIXED_IDENTIFIERS, collides_with_fixed_identifier, is_fixed_identifier};
    use crate::sensitive_data::SecretCatalog;

    const WORD: &str = "post_edit_low_budget_wrap_up";

    #[test]
    fn the_event_name_is_reserved_once_in_name_order() {
        assert!(is_fixed_identifier(WORD));
        assert_eq!(
            FIXED_IDENTIFIERS
                .iter()
                .filter(|fixed| **fixed == WORD)
                .count(),
            1
        );
        let at = FIXED_IDENTIFIERS
            .iter()
            .position(|fixed| *fixed == WORD)
            .unwrap();
        assert!(
            FIXED_IDENTIFIERS[at - 1] < WORD,
            "{}",
            FIXED_IDENTIFIERS[at - 1]
        );
        assert!(
            WORD < FIXED_IDENTIFIERS[at + 1],
            "{}",
            FIXED_IDENTIFIERS[at + 1]
        );
    }

    #[test]
    fn a_credential_equal_to_the_event_name_or_a_fragment_is_refused_unnamed() {
        for value in [
            WORD,
            "low_budget_wrap_up",
            "post_edit_low_budget",
            "edit_low_budget_wr",
        ] {
            assert!(collides_with_fixed_identifier(value), "{value}");
            let mut catalog = SecretCatalog::new();
            let error = catalog
                .register_credential("DUMMY_API_KEY", value)
                .unwrap_err();
            assert!(!error.to_string().contains(value), "{error}");
            assert!(!format!("{error:?}").contains(value), "{error:?}");
        }
    }
}

/// Issue #1328: the additive early low-budget wrap-up event name.
#[cfg(test)]
mod pre_edit_low_budget_wrap_up_event_tests {
    use super::{FIXED_IDENTIFIERS, collides_with_fixed_identifier, is_fixed_identifier};
    use crate::sensitive_data::SecretCatalog;

    const WORD: &str = "pre_edit_low_budget_wrap_up";

    #[test]
    fn the_event_name_is_reserved_once_in_name_order() {
        assert!(is_fixed_identifier(WORD));
        assert_eq!(
            FIXED_IDENTIFIERS
                .iter()
                .filter(|fixed| **fixed == WORD)
                .count(),
            1
        );
        let at = FIXED_IDENTIFIERS
            .iter()
            .position(|fixed| *fixed == WORD)
            .unwrap();
        assert!(
            FIXED_IDENTIFIERS[at - 1] < WORD,
            "{}",
            FIXED_IDENTIFIERS[at - 1]
        );
        assert!(
            WORD < FIXED_IDENTIFIERS[at + 1],
            "{}",
            FIXED_IDENTIFIERS[at + 1]
        );
    }

    #[test]
    fn a_credential_equal_to_the_event_name_or_a_fragment_is_refused_unnamed() {
        for value in [WORD, "pre_edit_low_budget", "edit_low_budget_wr"] {
            assert!(collides_with_fixed_identifier(value), "{value}");
            let mut catalog = SecretCatalog::new();
            let error = catalog
                .register_credential("DUMMY_API_KEY", value)
                .unwrap_err();
            assert!(!error.to_string().contains(value), "{error}");
            assert!(!format!("{error:?}").contains(value), "{error:?}");
        }
    }
}

/// Issue #1059: the values the summary's projection treats as closed — the
/// assurance level, release-gate status, stop reason, and next action
/// vocabularies. Registering one as a credential would hide the very value the
/// acceptance decision compares and the display shows, so they are fixed
/// identifiers: a credential equal to one (or a fragment of one) is refused,
/// and a schema value equal to one is preserved rather than scrubbed.
#[cfg(test)]
mod summary_closed_value_tests {
    use super::{FIXED_IDENTIFIERS, collides_with_fixed_identifier, is_fixed_identifier};
    use crate::sensitive_data::{
        MIN_GENERIC_SECRET_LEN, RegistrationRefusal, ReservedKind, SecretCatalog,
    };

    /// The summary vocabularies from `eval_events`: assurance, gate, stop
    /// reason, and next action.
    const CLOSED: [&str; 19] = [
        "static",
        "reduced",
        "not_applicable",
        "not_recorded",
        "interrupted by user",
        "none",
        "fix_command_failure",
        "resume_or_rerun_command",
        "inspect_summary_and_resume_or_rerun",
        "inspect_process_tree",
        "inspect_internal_panic",
        "run_acceptance_or_review_changes",
        "run_setup_interaction_probe_to_enable_interaction_release_checks",
        "collect_missing_release_evidence_or_continue_release_recovery",
        "collect_missing_final_acceptance_evidence",
        "repair_release_gate_failure",
        "repair_final_acceptance_failure",
        "terminal_handoff",
        "retry_once",
    ];

    #[test]
    fn each_closed_value_is_fixed_once_and_cannot_be_a_credential() {
        for value in CLOSED {
            assert!(is_fixed_identifier(value), "{value}");
            assert_eq!(
                FIXED_IDENTIFIERS
                    .iter()
                    .filter(|fixed| **fixed == value)
                    .count(),
                1,
                "{value}"
            );
            // A closed value shorter than the secret minimum is already refused
            // as TooShort; the longer ones are refused as a fixed identifier.
            let error = SecretCatalog::new()
                .register_credential("DUMMY_API_KEY", value)
                .unwrap_err();
            if value.chars().count() < MIN_GENERIC_SECRET_LEN {
                assert_eq!(
                    error,
                    RegistrationRefusal::TooShort {
                        name: "DUMMY_API_KEY".to_string(),
                    },
                    "{value}"
                );
            } else {
                assert_eq!(
                    error,
                    RegistrationRefusal::Reserved {
                        name: "DUMMY_API_KEY".to_string(),
                        kind: ReservedKind::FixedIdentifier,
                    },
                    "{value}"
                );
            }
            // A credential that merely contains the closed value is not refused.
            let longer = format!("synthetic-{value}-credential-0123456789");
            assert!(!collides_with_fixed_identifier(&longer), "{value}");
        }
    }

    #[test]
    fn a_fragment_of_a_closed_value_is_refused() {
        for value in CLOSED {
            if value.chars().count() <= MIN_GENERIC_SECRET_LEN {
                continue;
            }
            let fragment = &value[..MIN_GENERIC_SECRET_LEN];
            assert!(collides_with_fixed_identifier(fragment), "{fragment}");
            assert!(
                SecretCatalog::new()
                    .register_credential("DUMMY_API_KEY", fragment)
                    .is_err(),
                "{fragment}"
            );
        }
    }
}

/// Issue #1059: the summary's `Status:`/`Result:` protection reads
/// `is_fixed_identifier`, so a closed value is preserved on the display without
/// masking while a free-text value is still scrubbed.
#[cfg(test)]
mod summary_closed_value_display_tests {
    use super::is_fixed_identifier;

    #[test]
    fn the_closed_values_the_summary_displays_are_recognized() {
        for value in [
            "completed",
            "interrupted by user",
            "none",
            "fix_command_failure",
        ] {
            assert!(is_fixed_identifier(value), "{value}");
        }
        assert!(!is_fixed_identifier("resume_with SYNTHETIC_SECRET_42"));
    }
}

/// Issue #947 (review B2): the event field `provider_billed_cost_usd` is a
/// fixed identifier, so a credential equal to it or to a fragment of it is
/// refused at registration instead of turning the field name into a marker.
#[cfg(test)]
mod billed_cost_field_tests {
    use serde_json::json;

    use super::{FIXED_IDENTIFIERS, collides_with_fixed_identifier, is_fixed_identifier};
    use crate::sensitive_data::{RegistrationRefusal, ReservedKind, SecretCatalog};

    const FIELD: &str = "provider_billed_cost_usd";

    #[test]
    fn the_field_is_reserved_once_in_name_order() {
        assert!(is_fixed_identifier(FIELD));
        assert_eq!(
            FIXED_IDENTIFIERS
                .iter()
                .filter(|fixed| **fixed == FIELD)
                .count(),
            1
        );
        let at = FIXED_IDENTIFIERS
            .iter()
            .position(|fixed| *fixed == FIELD)
            .unwrap();
        assert!(
            FIXED_IDENTIFIERS[at - 1] < FIELD,
            "{}",
            FIXED_IDENTIFIERS[at - 1]
        );
        assert!(
            FIELD < FIXED_IDENTIFIERS[at + 1],
            "{}",
            FIXED_IDENTIFIERS[at + 1]
        );
    }

    #[test]
    fn a_credential_equal_to_the_field_or_a_fragment_of_it_is_refused_unnamed() {
        for value in [
            FIELD,
            "provider_billed_cost",
            "billed_cost_usd",
            "_billed_cost_",
            "der_billed_c",
        ] {
            assert!(
                collides_with_fixed_identifier(value),
                "fragment {}",
                value.len()
            );
            let mut catalog = SecretCatalog::new();
            let error = catalog
                .register_credential("COMPAT_API_KEY", value)
                .unwrap_err();
            assert_eq!(
                error,
                RegistrationRefusal::Reserved {
                    name: "COMPAT_API_KEY".to_string(),
                    kind: ReservedKind::FixedIdentifier,
                }
            );
            assert!(catalog.is_empty());
            for text in [error.to_string(), format!("{error:?}")] {
                assert!(!text.contains(value), "the refusal names the value");
            }
        }
    }

    #[test]
    fn a_normal_credential_leaves_the_field_name_and_amount_unchanged() {
        let credential = "fake-credential-947-not-a-real-key";
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("COMPAT_API_KEY", credential)
            .unwrap();
        for event in ["provider_response", "provider_turn_duration"] {
            let mut value = json!({
                "event": event,
                "provider": "openai-compatible",
                FIELD: "0.012345",
                "body_snippet": format!("echo {credential}"),
            });
            catalog.scrub_value_lenient(&mut value);
            assert_eq!(value[FIELD], "0.012345", "{value}");
            assert_eq!(value["event"], event, "{value}");
            assert!(!value.to_string().contains(credential), "{value}");
            let object = value.as_object().unwrap();
            assert!(object.contains_key(FIELD), "{value}");
            assert_eq!(object.len(), 4, "{value}");
        }
    }
}

/// Issue #955: every fixed key and fixed value of the accepted-diagnostics
/// projection (the receipt field `adapter_diagnostics` and the repair block,
/// delimited by `artifact-check-diagnostics`) is a fixed identifier, so a
/// credential equal to one or to a fragment of one is refused and the event
/// scrub never rewrites the schema. The dynamic values under those keys stay
/// subject to the scrub.
#[cfg(test)]
mod artifact_diagnostics_field_tests {
    use serde_json::{Value, json};

    use super::{FIXED_IDENTIFIERS, collides_with_fixed_identifier, is_fixed_identifier};
    use crate::planner::artifact_contract_checks::diagnostics::status_word;
    use crate::planner::artifact_contract_checks::protocol::RowStatus;
    use crate::sensitive_data::{MIN_GENERIC_SECRET_LEN, SecretCatalog};
    use crate::verification::report::artifact_diagnostics::{
        ArtifactDiagnostic, ArtifactDiagnosticGroup, ArtifactDiagnostics,
    };

    /// Every name the projection writes itself.
    const NAMES: [&str; 20] = [
        "adapter_diagnostics",
        "artifact-check-diagnostics",
        "groups",
        "items",
        "omitted",
        "source",
        "owner",
        "adapter",
        "request",
        "request_id",
        "truncated",
        "check",
        "target",
        "row_status",
        "code",
        "message",
        "unresolved",
        "not_provided",
        "draft_profile",
        "local_pack",
    ];

    /// A projection with every optional part present.
    fn full() -> Value {
        let group = ArtifactDiagnosticGroup {
            source: "draft_profile".to_string(),
            owner: "o".to_string(),
            adapter: "a".to_string(),
            request: "r".to_string(),
            request_id: Some("i".to_string()),
            truncated: vec!["source", "owner", "adapter", "request", "request_id"],
            items: vec![ArtifactDiagnostic {
                check: "c".to_string(),
                target: Some("t".to_string()),
                row_status: "failed",
                code: "k".to_string(),
                message: "m".to_string(),
            }],
            omitted: 1,
        };
        serde_json::to_value(ArtifactDiagnostics {
            groups: vec![group],
            omitted: 1,
        })
        .unwrap()
    }

    fn keys(value: &Value, out: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                for (key, child) in map {
                    out.push(key.clone());
                    keys(child, out);
                }
            }
            Value::Array(items) => items.iter().for_each(|child| keys(child, out)),
            _ => {}
        }
    }

    #[test]
    fn every_fixed_key_and_value_of_the_projection_is_reserved() {
        let mut names = Vec::new();
        keys(&full(), &mut names);
        names.extend(
            full()["groups"][0]["truncated"]
                .as_array()
                .unwrap()
                .iter()
                .map(|name| name.as_str().unwrap().to_string()),
        );
        for status in [
            RowStatus::Failed,
            RowStatus::Unresolved,
            RowStatus::NotRun,
            RowStatus::NotProvided,
        ] {
            names.push(status_word(status).to_string());
        }
        names.extend(["draft_profile", "local_pack"].map(str::to_string));
        for name in &names {
            assert!(is_fixed_identifier(name), "{name} is not reserved");
        }
        let mut written = Vec::new();
        keys(&full(), &mut written);
        for key in written {
            assert!(NAMES.contains(&key.as_str()), "{key} is missing from NAMES");
        }
    }

    #[test]
    fn the_names_are_reserved_once_in_name_order() {
        for name in NAMES {
            assert!(is_fixed_identifier(name), "{name}");
            let at = FIXED_IDENTIFIERS
                .iter()
                .position(|fixed| *fixed == name)
                .unwrap();
            assert_eq!(
                FIXED_IDENTIFIERS
                    .iter()
                    .filter(|fixed| **fixed == name)
                    .count(),
                1,
                "{name}"
            );
            assert!(FIXED_IDENTIFIERS[at - 1] < name, "{name}");
            assert!(name < FIXED_IDENTIFIERS[at + 1], "{name}");
        }
    }

    #[test]
    fn every_registrable_fragment_of_a_name_is_refused() {
        for name in NAMES {
            if name.len() < MIN_GENERIC_SECRET_LEN {
                // Too short for any credential to be a fragment of it.
                continue;
            }
            for len in MIN_GENERIC_SECRET_LEN..=name.len() {
                for start in 0..=name.len() - len {
                    let value = &name[start..start + len];
                    assert!(collides_with_fixed_identifier(value), "{value}");
                    let mut catalog = SecretCatalog::new();
                    assert!(
                        catalog
                            .register_credential("COMPAT_API_KEY", value)
                            .is_err(),
                        "{value}"
                    );
                    assert!(catalog.is_empty(), "{value}");
                }
            }
        }
        for value in ["row_stat", "ow_statu", "request_", "unresolv", "not_prov"] {
            let mut catalog = SecretCatalog::new();
            assert!(
                catalog
                    .register_credential("COMPAT_API_KEY", value)
                    .is_err(),
                "{value}"
            );
        }
    }

    #[test]
    fn values_under_the_field_are_still_scrubbed() {
        let credential = "fake-credential-955-not-a-real-key";
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("COMPAT_API_KEY", credential)
            .unwrap();
        let mut value = json!({
            "event": "artifact_contract_check_result",
            "adapter_diagnostics": {
                "items": [{"check": "rows/alpha", "row_status": "failed", "code": credential, "message": format!("x {credential}")}],
                "omitted": 0,
            },
        });
        catalog.scrub_value_lenient(&mut value);
        assert!(value.get("adapter_diagnostics").is_some(), "{value}");
        assert!(!value.to_string().contains(credential), "{value}");
        let item = &value["adapter_diagnostics"]["items"][0];
        assert_eq!(item["check"], "rows/alpha");
        assert_eq!(item["row_status"], "failed");
    }
}

/// Issue #959: the nine budget-exhaustion `loop_stop` field names are fixed
/// identifiers, so a credential equal to one of them or to a fragment of one
/// is refused at registration instead of turning a field name into a marker.
#[cfg(test)]
mod budget_exhaustion_field_tests {
    use serde_json::json;

    use super::{FIXED_IDENTIFIERS, collides_with_fixed_identifier, is_fixed_identifier};
    use crate::sensitive_data::{RegistrationRefusal, ReservedKind, SecretCatalog};

    const FIELDS: [&str; 9] = [
        "iteration_limit",
        "iterations_used",
        "iteration_budget_exhausted",
        "successful_write_count",
        "last_successful_write_iteration",
        "bash_results_after_last_write",
        "bash_failures_after_last_write",
        "last_bash_after_last_write_succeeded",
        "write_failure_after_last_write",
    ];

    #[test]
    fn each_field_is_reserved_once_in_name_order() {
        for field in FIELDS {
            assert!(is_fixed_identifier(field), "{field}");
            assert_eq!(
                FIXED_IDENTIFIERS
                    .iter()
                    .filter(|fixed| **fixed == field)
                    .count(),
                1,
                "{field}"
            );
            let at = FIXED_IDENTIFIERS
                .iter()
                .position(|fixed| *fixed == field)
                .unwrap();
            assert!(FIXED_IDENTIFIERS[at - 1] < field, "{field}");
            assert!(field < FIXED_IDENTIFIERS[at + 1], "{field}");
        }
    }

    #[test]
    fn a_credential_equal_to_a_field_or_a_fragment_of_it_is_refused_unnamed() {
        let fragments = [
            "budget_exhausted",
            "ations_use",
            "_successful_write_",
            "results_after_last_wr",
            "failures_after_last",
            "after_last_write_succeeded",
            "write_failure_after",
        ];
        for value in FIELDS.into_iter().chain(fragments) {
            assert!(collides_with_fixed_identifier(value), "{value}");
            let mut catalog = SecretCatalog::new();
            let error = catalog
                .register_credential("COMPAT_API_KEY", value)
                .unwrap_err();
            assert_eq!(
                error,
                RegistrationRefusal::Reserved {
                    name: "COMPAT_API_KEY".to_string(),
                    kind: ReservedKind::FixedIdentifier,
                }
            );
            assert!(catalog.is_empty());
            for text in [error.to_string(), format!("{error:?}")] {
                assert!(!text.contains(value), "the refusal names the value");
            }
        }
    }

    #[test]
    fn a_normal_credential_leaves_the_field_names_and_values_unchanged() {
        let credential = "fake-credential-959-not-a-real-key";
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("COMPAT_API_KEY", credential)
            .unwrap();
        let mut value = json!({
            "event": "loop_stop",
            "reason": "model_stagnation:no_progress_recorded",
            "last_blocking_reason": format!("echo {credential}"),
            "iteration_limit": 15,
            "iterations_used": 15,
            "iteration_budget_exhausted": true,
            "successful_write_count": 2,
            "last_successful_write_iteration": 9,
            "bash_results_after_last_write": 3,
            "bash_failures_after_last_write": 1,
            "last_bash_after_last_write_succeeded": null,
            "write_failure_after_last_write": false,
        });
        catalog.scrub_value_lenient(&mut value);
        assert!(!value.to_string().contains(credential), "{value}");
        let object = value.as_object().unwrap();
        assert_eq!(object.len(), 12, "{value}");
        for field in FIELDS {
            assert!(object.contains_key(field), "{field}: {value}");
        }
        assert_eq!(value["iteration_limit"], 15);
        assert_eq!(value["iteration_budget_exhausted"], true);
        assert_eq!(value["last_bash_after_last_write_succeeded"], json!(null));
        assert_eq!(value["write_failure_after_last_write"], false);
        assert_eq!(value["reason"], "model_stagnation:no_progress_recorded");
    }
}

/// Issue #956: the held-completion reason, the additive `repair_binding`
/// field, and its count keys are fixed identifiers, so a credential equal to
/// one of them or to a fragment of one is refused at registration instead of
/// turning a field name into a marker.
#[cfg(test)]
mod repair_binding_field_tests {
    use serde_json::json;

    use super::{FIXED_IDENTIFIERS, collides_with_fixed_identifier, is_fixed_identifier};
    use crate::sensitive_data::{RegistrationRefusal, ReservedKind, SecretCatalog};

    const NAMES: [&str; 6] = [
        "final_repair_artifact_unchanged",
        "repair_binding",
        "targets",
        "unchanged",
        "absent",
        "unknown",
    ];

    #[test]
    fn each_name_is_reserved_once_in_name_order() {
        for name in NAMES {
            assert!(is_fixed_identifier(name), "{name}");
            assert_eq!(
                FIXED_IDENTIFIERS
                    .iter()
                    .filter(|fixed| **fixed == name)
                    .count(),
                1,
                "{name}"
            );
            let at = FIXED_IDENTIFIERS
                .iter()
                .position(|fixed| *fixed == name)
                .unwrap();
            assert!(FIXED_IDENTIFIERS[at - 1] < name, "{name}");
            assert!(name < FIXED_IDENTIFIERS[at + 1], "{name}");
        }
    }

    #[test]
    fn a_credential_equal_to_a_name_or_a_fragment_of_it_is_refused_unnamed() {
        let fragments = [
            "repair_bind",
            "air_bindi",
            "artifact_unch",
            "arget",
            "nknow",
        ];
        for value in NAMES.into_iter().chain(fragments) {
            assert!(collides_with_fixed_identifier(value), "{value}");
            let mut catalog = SecretCatalog::new();
            if value.chars().count() < crate::sensitive_data::MIN_GENERIC_SECRET_LEN {
                // Shorter than any credential: refused before the identifier check.
                let error = catalog
                    .register_credential("COMPAT_API_KEY", value)
                    .unwrap_err();
                assert_eq!(
                    error,
                    RegistrationRefusal::TooShort {
                        name: "COMPAT_API_KEY".to_string()
                    }
                );
                assert!(catalog.is_empty());
                continue;
            }
            let error = catalog
                .register_credential("COMPAT_API_KEY", value)
                .unwrap_err();
            assert_eq!(
                error,
                RegistrationRefusal::Reserved {
                    name: "COMPAT_API_KEY".to_string(),
                    kind: ReservedKind::FixedIdentifier,
                }
            );
            assert!(catalog.is_empty());
            for text in [error.to_string(), format!("{error:?}")] {
                assert!(!text.contains(value), "the refusal names the value");
            }
        }
    }

    #[test]
    fn a_normal_credential_leaves_the_event_keys_and_values_unchanged() {
        let credential = "fake-credential-956-not-a-real-key";
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("COMPAT_API_KEY", credential)
            .unwrap();
        let mut value = json!({
            "event": "step_completion_blocked",
            "reason": "final_repair_artifact_unchanged",
            "step_kind": "implement",
            "phase_scope": format!("echo {credential}"),
            "repair_binding": {"targets": 2, "unchanged": 1, "absent": 0, "unknown": 1},
        });
        catalog.scrub_value_lenient(&mut value);
        assert!(!value.to_string().contains(credential), "{value}");
        assert_eq!(value["reason"], "final_repair_artifact_unchanged");
        assert_eq!(
            value["repair_binding"],
            json!({"targets": 2, "unchanged": 1, "absent": 0, "unknown": 1})
        );
        assert_eq!(value.as_object().unwrap().len(), 5, "{value}");
    }
}

/// Issue #957: the `budget_closing` event name, its phases, guard reasons,
/// and field names are fixed identifiers, so a credential equal to one of
/// them or to a fragment of one is refused at registration.
#[cfg(test)]
mod budget_closing_field_tests {
    use serde_json::json;

    use super::{FIXED_IDENTIFIERS, collides_with_fixed_identifier, is_fixed_identifier};
    use crate::sensitive_data::{
        MIN_GENERIC_SECRET_LEN, RegistrationRefusal, ReservedKind, SecretCatalog,
    };

    const WORDS: [&str; 19] = [
        "budget_closing",
        "notice",
        "final_accepted",
        "final_deferred",
        "exhausted_after_notice",
        "remaining_calls_reached",
        "no_unresolved_failure",
        "unresolved_failure",
        "iteration_budget_exhausted",
        "guard_reason",
        "prompt_version",
        "iteration",
        "iteration_limit",
        "remaining_calls",
        "unresolved_bash_failures",
        "unresolved_write_failures",
        "resolved_failures",
        "policy_rejected_bash",
        "final_deferrals",
    ];

    #[test]
    fn each_word_is_reserved_once_in_name_order() {
        for word in WORDS {
            assert!(is_fixed_identifier(word), "{word}");
            assert_eq!(
                FIXED_IDENTIFIERS
                    .iter()
                    .filter(|fixed| **fixed == word)
                    .count(),
                1,
                "{word}"
            );
            let at = FIXED_IDENTIFIERS
                .iter()
                .position(|fixed| *fixed == word)
                .unwrap();
            assert!(FIXED_IDENTIFIERS[at - 1] < word, "{word}");
            assert!(word < FIXED_IDENTIFIERS[at + 1], "{word}");
        }
    }

    #[test]
    fn a_credential_equal_to_a_word_or_a_fragment_of_it_is_refused_unnamed() {
        let fragments = [
            "get_closi",
            "_after_noti",
            "al_deferr",
            "calls_reach",
            "unresolved_fail",
            "rd_reas",
            "bash_failur",
            "write_failures",
            "olved_failures",
            "rejected_ba",
            "deferrals",
        ];
        for value in WORDS.into_iter().chain(fragments) {
            assert!(collides_with_fixed_identifier(value), "{value}");
            if value.len() < MIN_GENERIC_SECRET_LEN {
                // Shorter values are refused as too short before the check.
                continue;
            }
            let mut catalog = SecretCatalog::new();
            let error = catalog
                .register_credential("COMPAT_API_KEY", value)
                .unwrap_err();
            assert_eq!(
                error,
                RegistrationRefusal::Reserved {
                    name: "COMPAT_API_KEY".to_string(),
                    kind: ReservedKind::FixedIdentifier,
                }
            );
            assert!(catalog.is_empty());
            for text in [error.to_string(), format!("{error:?}")] {
                assert!(!text.contains(value), "the refusal names the value");
            }
        }
    }

    #[test]
    fn a_normal_credential_leaves_the_event_words_unchanged() {
        let credential = "fake-credential-957-not-a-real-key";
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("COMPAT_API_KEY", credential)
            .unwrap();
        let mut value = json!({
            "event": "budget_closing",
            "phase": "final_deferred",
            "guard_reason": "unresolved_failure",
            "prompt_version": 1,
            "iteration": 14,
            "iteration_limit": 15,
            "remaining_calls": 2,
            "unresolved_bash_failures": 1,
            "unresolved_write_failures": 0,
            "resolved_failures": 0,
            "policy_rejected_bash": 1,
            "final_deferrals": 1,
            "note": format!("echo {credential}"),
        });
        catalog.scrub_value_lenient(&mut value);
        assert!(!value.to_string().contains(credential), "{value}");
        assert_eq!(value["event"], "budget_closing");
        assert_eq!(value["phase"], "final_deferred");
        assert_eq!(value["guard_reason"], "unresolved_failure");
        assert_eq!(value["remaining_calls"], 2);
        assert_eq!(value["final_deferrals"], 1);
    }
}

/// Issue #958: the `output_limit_feedback` event name, its two `kind`
/// values, its field names, and the already emitted but unreserved
/// `provider_reasoning_tokens` are fixed identifiers, so a credential equal
/// to one of them or to a fragment of one is refused at registration.
#[cfg(test)]
mod output_limit_feedback_field_tests {
    use serde_json::json;

    use super::{FIXED_IDENTIFIERS, collides_with_fixed_identifier, is_fixed_identifier};
    use crate::sensitive_data::{
        MIN_GENERIC_SECRET_LEN, RegistrationRefusal, ReservedKind, SecretCatalog,
    };

    /// `kind` itself is a fixed schema key ([`super::FIXED_SCHEMA_KEYS`]),
    /// whose values must be fixed identifiers to survive the scrub.
    const WORDS: [&str; 8] = [
        "output_limit_feedback",
        "no_tool_call_at_output_limit",
        "tool_arguments_truncated_at_output_limit",
        "provider_reasoning_tokens",
        "attempt",
        "num_predict",
        "completion_tokens",
        "prompt_version",
    ];

    #[test]
    fn each_word_is_reserved_once_in_name_order() {
        assert!(super::FIXED_SCHEMA_KEYS.contains(&"kind"));
        for word in WORDS {
            assert!(is_fixed_identifier(word), "{word}");
            assert_eq!(
                FIXED_IDENTIFIERS
                    .iter()
                    .filter(|fixed| **fixed == word)
                    .count(),
                1,
                "{word}"
            );
            let at = FIXED_IDENTIFIERS
                .iter()
                .position(|fixed| *fixed == word)
                .unwrap();
            assert!(FIXED_IDENTIFIERS[at - 1] < word, "{word}");
            assert!(word < FIXED_IDENTIFIERS[at + 1], "{word}");
        }
    }

    #[test]
    fn a_credential_equal_to_a_word_or_a_fragment_of_it_is_refused_unnamed() {
        let fragments = [
            "limit_feedba",
            "tool_call_at_outp",
            "arguments_truncat",
            "reasoning_tok",
            "der_reasoni",
            "num_predi",
            "letion_toke",
        ];
        for value in WORDS.into_iter().chain(fragments) {
            assert!(collides_with_fixed_identifier(value), "{value}");
            if value.len() < MIN_GENERIC_SECRET_LEN {
                // Shorter values are refused as too short before the check.
                continue;
            }
            let mut catalog = SecretCatalog::new();
            let error = catalog
                .register_credential("COMPAT_API_KEY", value)
                .unwrap_err();
            assert_eq!(
                error,
                RegistrationRefusal::Reserved {
                    name: "COMPAT_API_KEY".to_string(),
                    kind: ReservedKind::FixedIdentifier,
                }
            );
            assert!(catalog.is_empty());
            for text in [error.to_string(), format!("{error:?}")] {
                assert!(!text.contains(value), "the refusal names the value");
            }
        }
    }

    #[test]
    fn a_normal_credential_leaves_the_event_words_unchanged() {
        let credential = "fake-credential-958-not-a-real-key";
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("COMPAT_API_KEY", credential)
            .unwrap();
        for kind in [
            "no_tool_call_at_output_limit",
            "tool_arguments_truncated_at_output_limit",
        ] {
            let mut value = json!({
                "event": "output_limit_feedback",
                "kind": kind,
                "attempt": 1,
                "num_predict": 100,
                "completion_tokens": 100,
                "prompt_version": 1,
                "provider_reasoning_tokens": 96,
                "note": format!("echo {credential}"),
            });
            catalog.scrub_value_lenient(&mut value);
            assert!(!value.to_string().contains(credential), "{value}");
            assert_eq!(value["event"], "output_limit_feedback");
            assert_eq!(value["kind"], kind);
            assert_eq!(value["attempt"], 1);
            assert_eq!(value["provider_reasoning_tokens"], 96);
        }
    }
}

/// Issue #1015: the three end-of-run events, the two summary keys, their field names, and the
/// two accounting-basis words are fixed identifiers, so a credential equal to one of them or to
/// a fragment of one is refused at registration and the scrub never rewrites the schema.
#[cfg(test)]
mod run_end_summary_field_tests {
    use serde_json::json;

    use super::{FIXED_IDENTIFIERS, collides_with_fixed_identifier, is_fixed_identifier};
    use crate::sensitive_data::{
        MIN_GENERIC_SECRET_LEN, RegistrationRefusal, ReservedKind, SecretCatalog,
    };

    const WORDS: [&str; 22] = [
        "accounting_basis",
        "budget_id",
        "contract_sha256",
        "declared_tariff_charge_usd_total",
        "failed_checks",
        "held_usd",
        "ledger_intact",
        "limit_usd",
        "policy_sha256",
        "provider_billed",
        "run_budget",
        "run_budget_summary",
        "run_nonce",
        "spent_usd",
        "structured_stage_checks",
        "structured_stages",
        "structured_stages_summary",
        "unrequested",
        "usage_tariff",
        "workspace_sha256",
        "observed",
        "unavailable",
    ];

    #[test]
    fn each_word_is_reserved_once_in_name_order() {
        for word in WORDS {
            assert!(is_fixed_identifier(word), "{word}");
            assert_eq!(
                FIXED_IDENTIFIERS
                    .iter()
                    .filter(|fixed| **fixed == word)
                    .count(),
                1,
                "{word}"
            );
            let at = FIXED_IDENTIFIERS
                .iter()
                .position(|fixed| *fixed == word)
                .unwrap();
            assert!(FIXED_IDENTIFIERS[at - 1] < word, "{word}");
            assert!(word < FIXED_IDENTIFIERS[at + 1], "{word}");
        }
    }

    #[test]
    fn a_credential_equal_to_a_word_or_a_fragment_of_it_is_refused_unnamed() {
        let fragments = ["tariff_charge_us", "red_stages_summ", "budget_summar"];
        for value in WORDS.into_iter().chain(fragments) {
            assert!(collides_with_fixed_identifier(value), "{value}");
            if value.len() < MIN_GENERIC_SECRET_LEN {
                continue;
            }
            let mut catalog = SecretCatalog::new();
            let error = catalog
                .register_credential("COMPAT_API_KEY", value)
                .unwrap_err();
            assert_eq!(
                error,
                RegistrationRefusal::Reserved {
                    name: "COMPAT_API_KEY".to_string(),
                    kind: ReservedKind::FixedIdentifier,
                }
            );
            assert!(catalog.is_empty());
            for text in [error.to_string(), format!("{error:?}")] {
                assert!(!text.contains(value), "the refusal names the value");
            }
        }
    }

    #[test]
    fn a_normal_credential_leaves_the_event_words_unchanged() {
        let credential = "fake-credential-1015-not-a-real-key";
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("COMPAT_API_KEY", credential)
            .unwrap();
        let mut value = json!({
            "event": "run_budget_summary",
            "record": "observed",
            "accounting_basis": "usage_tariff",
            "budget_id": format!("wallet {credential}"),
            "spent_usd": "0.000419",
            "declared_tariff_charge_usd_total": "0.000419",
        });
        catalog.scrub_value_lenient(&mut value);
        assert!(!value.to_string().contains(credential), "{value}");
        assert_eq!(value["event"], "run_budget_summary");
        assert_eq!(value["record"], "observed");
        assert_eq!(value["accounting_basis"], "usage_tariff");
        assert_eq!(value["declared_tariff_charge_usd_total"], "0.000419");
    }
}

/// Issue #970: the speculative phase plan events. `pipeline.rs` passes these
/// names to a shared emitter as an argument, so the `"event": "…"` literal scan
/// (c28) does not see them; they are listed here instead.
#[cfg(test)]
mod speculative_phase_plan_event_tests {
    use serde_json::json;

    use super::{FIXED_IDENTIFIERS, collides_with_fixed_identifier, is_fixed_identifier};
    use crate::sensitive_data::{
        MIN_GENERIC_SECRET_LEN, RegistrationRefusal, ReservedKind, SecretCatalog,
    };

    /// The three names this Issue reserves.
    const ADDED: [&str; 3] = [
        "speculative_phase_plan_adopted",
        "speculative_phase_plan_discarded",
        "speculative_phase_plan_started",
    ];
    /// The two names reserved before this Issue; they stay reserved once.
    const EXISTING: [&str; 2] = [
        "speculative_phase_plan_not_started",
        "speculative_phase_plan_provider_call",
    ];

    #[test]
    fn each_name_is_reserved_once_in_name_order() {
        for name in ADDED.into_iter().chain(EXISTING) {
            assert!(is_fixed_identifier(name), "{name}");
            assert_eq!(
                FIXED_IDENTIFIERS
                    .iter()
                    .filter(|fixed| **fixed == name)
                    .count(),
                1,
                "{name}"
            );
            let at = FIXED_IDENTIFIERS
                .iter()
                .position(|fixed| *fixed == name)
                .unwrap();
            assert!(FIXED_IDENTIFIERS[at - 1] < name, "{name}");
            assert!(name < FIXED_IDENTIFIERS[at + 1], "{name}");
        }
        let family = FIXED_IDENTIFIERS
            .iter()
            .copied()
            .filter(|fixed| fixed.starts_with("speculative_phase_plan_"))
            .collect::<Vec<_>>();
        assert_eq!(
            family,
            [
                "speculative_phase_plan_adopted",
                "speculative_phase_plan_discarded",
                "speculative_phase_plan_not_started",
                "speculative_phase_plan_provider_call",
                "speculative_phase_plan_started",
            ],
            "the family is listed once each, in name order, and no prefix is reserved"
        );
    }

    #[test]
    fn a_credential_equal_to_a_name_or_a_fragment_of_it_is_refused_unnamed() {
        for name in ADDED {
            for len in MIN_GENERIC_SECRET_LEN..=name.len() {
                for start in 0..=name.len() - len {
                    let value = &name[start..start + len];
                    assert!(collides_with_fixed_identifier(value), "{value}");
                    let mut catalog = SecretCatalog::new();
                    let error = catalog
                        .register_credential("COMPAT_API_KEY", value)
                        .unwrap_err();
                    assert_eq!(
                        error,
                        RegistrationRefusal::Reserved {
                            name: "COMPAT_API_KEY".to_string(),
                            kind: ReservedKind::FixedIdentifier,
                        },
                        "{value}"
                    );
                    assert!(catalog.is_empty(), "{value}");
                    for text in [error.to_string(), format!("{error:?}")] {
                        assert!(!text.contains(value), "the refusal names the value");
                    }
                    let mut plain = SecretCatalog::new();
                    plain.register_plain(value).unwrap();
                    assert!(plain.is_empty(), "{value}");
                }
            }
        }
        // Fragments only the three names contain, refused only by this Issue.
        for value in ["phase_plan_adopted", "plan_started", "plan_discarded"] {
            assert!(collides_with_fixed_identifier(value), "{value}");
        }
    }

    #[test]
    fn a_long_ordinary_value_containing_a_name_keeps_the_collision_rule() {
        for name in ADDED {
            let value = format!("synthetic-970-{name}-0123456789");
            assert!(!collides_with_fixed_identifier(&value), "{value}");
            let mut catalog = SecretCatalog::new();
            catalog
                .register_credential("COMPAT_API_KEY", &value)
                .unwrap();
            assert!(catalog.contains(&value));
            let mut event = json!({
                "event": name,
                "current_phase_id": format!("phase {value}"),
                "next_phase_id": "phase-two",
                "reason": "gate_passed",
            });
            catalog.scrub_value_lenient(&mut event);
            assert!(!event.to_string().contains(&value), "{event}");
            assert_eq!(event["event"], name);
            assert_eq!(event["current_phase_id"], "phase <redacted>");
            assert_eq!(event["next_phase_id"], "phase-two");
            assert_eq!(event["reason"], "gate_passed");
            assert_eq!(event.as_object().unwrap().len(), 4, "{event}");
        }
    }
}

/// Issue #1096: the `compaction_over_budget` event name is a fixed identifier, so a credential
/// equal to it or to a fragment of it is refused at registration and the event scrub never
/// renames it. The event's fields carry only counts, so there is nothing for the scrub to mask;
/// the new name is the only identifier this Issue adds.
#[cfg(test)]
mod compaction_over_budget_field_tests {
    use serde_json::json;

    use super::{FIXED_IDENTIFIERS, collides_with_fixed_identifier, is_fixed_identifier};
    use crate::sensitive_data::SecretCatalog;

    const EVENT: &str = "compaction_over_budget";

    #[test]
    fn the_event_name_is_reserved_once_in_name_order() {
        assert!(is_fixed_identifier(EVENT));
        assert_eq!(
            FIXED_IDENTIFIERS
                .iter()
                .filter(|fixed| **fixed == EVENT)
                .count(),
            1
        );
        let at = FIXED_IDENTIFIERS
            .iter()
            .position(|fixed| *fixed == EVENT)
            .unwrap();
        assert!(FIXED_IDENTIFIERS[at - 1] < EVENT);
        assert!(EVENT < FIXED_IDENTIFIERS[at + 1]);
    }

    #[test]
    fn a_credential_equal_to_the_name_or_a_fragment_of_it_is_refused() {
        for value in [
            EVENT,
            "compaction_over",
            "paction_over_bud",
            "over_budget",
            "action_over_bu",
        ] {
            assert!(collides_with_fixed_identifier(value), "{value}");
            assert!(
                SecretCatalog::new()
                    .register_credential("COMPAT_API_KEY", value)
                    .is_err(),
                "{value}"
            );
        }
        // A longer value that merely contains the name is not refused.
        let longer = format!("synthetic-1096-{EVENT}-0123456789");
        assert!(!collides_with_fixed_identifier(&longer));
    }

    #[test]
    fn a_normal_credential_leaves_the_event_name_and_numbers_unchanged() {
        let credential = "fake-credential-1096-not-a-real-key";
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("COMPAT_API_KEY", credential)
            .unwrap();
        let mut value = json!({
            "event": EVENT,
            "remaining_chars": 5_000,
            "budget_chars": 4_000,
            "context_budget": 1_000,
            "note": format!("echo {credential}"),
        });
        catalog.scrub_value_lenient(&mut value);
        assert!(!value.to_string().contains(credential), "{value}");
        assert_eq!(value["event"], EVENT);
        assert_eq!(value["remaining_chars"], 5_000);
        assert_eq!(value["budget_chars"], 4_000);
        assert_eq!(value["context_budget"], 1_000);
        assert_eq!(value.as_object().unwrap().len(), 5, "{value}");
    }
}

/// Issue #1106: the three number keys of `compaction_over_budget` are per-event schema keys, not
/// global schema keys or fixed identifiers. A config value or credential equal to a key is still
/// registered and masked as a value; only the over-budget event's own field name is kept, and
/// only at that record's root. Adding the keys to `FIXED_SCHEMA_KEYS` would protect them in every
/// JSON root, which leaked a credential in a non-event document.
#[cfg(test)]
mod compaction_over_budget_schema_key_tests {
    use super::{
        FIXED_IDENTIFIERS, FIXED_SCHEMA_KEYS, collides_with_fixed_identifier, is_event_schema_key,
        is_fixed_identifier, is_fixed_schema_key,
    };
    use crate::sensitive_data::SecretCatalog;

    const EVENT: &str = "compaction_over_budget";
    const KEYS: [&str; 3] = ["budget_chars", "context_budget", "remaining_chars"];

    #[test]
    fn the_keys_are_per_event_schema_and_not_fixed_identifiers() {
        for key in KEYS {
            assert!(is_event_schema_key(EVENT, key), "{key}");
            assert!(!is_event_schema_key("provider_request", key), "{key}");
            assert!(!is_fixed_schema_key(key), "{key}");
            assert!(!FIXED_SCHEMA_KEYS.contains(&key), "{key}");
            assert!(!is_fixed_identifier(key), "{key}");
            assert!(!FIXED_IDENTIFIERS.contains(&key), "{key}");
            assert!(!collides_with_fixed_identifier(key), "{key}");
        }
        // Only the listed keys of the listed event are schema.
        assert!(!is_event_schema_key(EVENT, "event"));
        assert!(!is_event_schema_key(EVENT, "model"));
        assert!(!is_event_schema_key("run_stop", "remaining_chars"));
    }

    #[test]
    fn a_config_value_or_credential_equal_to_a_key_is_still_registered() {
        for key in KEYS {
            let mut config = SecretCatalog::new();
            config
                .register_plain(key)
                .expect("a config value is not reserved");
            assert!(config.contains(key), "{key}");

            let mut credential = SecretCatalog::new();
            credential
                .register_credential("COMPAT_API_KEY", key)
                .expect("a schema key is not a reserved identifier");
            assert!(credential.contains(key), "{key}");
        }
    }
}

/// Issue #1128: the six `reasoning_replay_*` field names are per-event schema keys only. The
/// reply-time counts belong to `provider_response` and the send-time counts to
/// `provider_request`; each is protected only in the root of the row that its owner emits. A
/// config value or credential equal to a name is still registered and masked as a value. Leaving
/// the names in `FIXED_SCHEMA_KEYS` protected them in every JSON root, which leaked a credential
/// in a non-event document.
#[cfg(test)]
mod reasoning_replay_schema_key_tests {
    use super::{
        FIXED_IDENTIFIERS, FIXED_SCHEMA_KEYS, collides_with_fixed_identifier, is_event_schema_key,
        is_fixed_identifier, is_fixed_schema_key,
    };
    use crate::sensitive_data::SecretCatalog;

    const RESPONSE_EVENT: &str = "provider_response";
    const REQUEST_EVENT: &str = "provider_request";
    const RESPONSE_KEYS: [&str; 3] = [
        "reasoning_replay_blocks",
        "reasoning_replay_dropped_blocks",
        "reasoning_replay_dropped_types",
    ];
    const REQUEST_KEYS: [&str; 4] = [
        "reasoning_replay_compacted_blocks",
        "reasoning_replay_send_dropped_blocks",
        "reasoning_replay_send_dropped_types",
        "reasoning_replay_unsaved_blocks",
    ];

    fn owned() -> impl Iterator<Item = (&'static str, &'static str)> {
        RESPONSE_KEYS
            .into_iter()
            .map(|key| (RESPONSE_EVENT, key))
            .chain(REQUEST_KEYS.into_iter().map(|key| (REQUEST_EVENT, key)))
    }

    #[test]
    fn the_field_names_are_per_event_schema_and_not_fixed_identifiers() {
        for (event, key) in owned() {
            assert!(is_event_schema_key(event, key), "{event}.{key}");
            let other = if event == RESPONSE_EVENT {
                REQUEST_EVENT
            } else {
                RESPONSE_EVENT
            };
            assert!(!is_event_schema_key(other, key), "{other}.{key}");
            assert!(!is_fixed_schema_key(key), "{key}");
            assert!(!FIXED_SCHEMA_KEYS.contains(&key), "{key}");
            assert!(!is_fixed_identifier(key), "{key}");
            assert!(!FIXED_IDENTIFIERS.contains(&key), "{key}");
            assert!(!collides_with_fixed_identifier(key), "{key}");
        }
        // Only the listed names of the listed event are schema.
        assert!(!is_event_schema_key(RESPONSE_EVENT, "event"));
        assert!(!is_event_schema_key(RESPONSE_EVENT, "model"));
        assert!(!is_event_schema_key("run_stop", "reasoning_replay_blocks"));
    }

    #[test]
    fn a_config_value_or_credential_equal_to_a_name_is_still_registered() {
        for (_, key) in owned() {
            let mut config = SecretCatalog::new();
            config
                .register_plain(key)
                .expect("a config value is not reserved");
            assert!(config.contains(key), "{key}");

            let mut credential = SecretCatalog::new();
            credential
                .register_credential("COMPAT_API_KEY", key)
                .expect("a schema key is not a reserved identifier");
            assert!(credential.contains(key), "{key}");
        }
    }
}

/// Issue #1276: the dedicated G4 deadline event and its scope word are fixed identifiers, and its
/// four number/scope keys are per-event schema keys only. The keys stay readable in this record's
/// root and nowhere else: an equal registered credential is still refused in another event's root
/// and in a nested object.
#[cfg(test)]
mod stage_deadline_field_tests {
    use serde_json::{Map, Value, json};

    use super::{
        FIXED_IDENTIFIERS, FIXED_SCHEMA_KEYS, collides_with_fixed_identifier, is_event_schema_key,
        is_fixed_identifier, is_fixed_schema_key,
    };
    use crate::sensitive_data::SecretCatalog;

    const EVENT: &str = "stage_deadline_exceeded";
    const SCOPE: &str = "run_stage_ledger";
    const KEYS: [&str; 4] = [
        "elapsed_ms",
        "elapsed_seconds",
        "deadline_seconds",
        "clock_scope",
    ];

    #[test]
    fn the_event_and_scope_are_reserved_once_in_name_order() {
        for name in [EVENT, SCOPE] {
            assert!(is_fixed_identifier(name), "{name}");
            assert_eq!(
                FIXED_IDENTIFIERS
                    .iter()
                    .filter(|fixed| **fixed == name)
                    .count(),
                1,
                "{name}"
            );
            let at = FIXED_IDENTIFIERS
                .iter()
                .position(|fixed| *fixed == name)
                .unwrap();
            assert!(FIXED_IDENTIFIERS[at - 1] < name, "{name}");
            assert!(name < FIXED_IDENTIFIERS[at + 1], "{name}");
        }
    }

    #[test]
    fn the_keys_are_per_event_schema_for_only_this_event() {
        for key in KEYS {
            assert!(is_event_schema_key(EVENT, key), "{key}");
            assert!(!is_event_schema_key("provider_request", key), "{key}");
            assert!(!is_fixed_schema_key(key), "{key}");
            assert!(!FIXED_SCHEMA_KEYS.contains(&key), "{key}");
            assert!(!is_fixed_identifier(key), "{key}");
            assert!(!collides_with_fixed_identifier(key), "{key}");
        }
        assert!(!is_event_schema_key(EVENT, "event"));
        assert!(!is_event_schema_key("run_stop", "elapsed_ms"));
    }

    /// The keys keep their place in this record's root, and an equal credential is still refused
    /// by the strict scrub in another event and in a nested object of this one.
    #[test]
    fn the_keys_survive_only_in_this_records_root() {
        for key in KEYS {
            let mut catalog = SecretCatalog::new();
            catalog
                .register_credential("COMPAT_API_KEY", key)
                .expect("a schema key is not a reserved identifier");

            // A document with no event, such as the GUI's evidence, refuses the key.
            let mut document = Map::new();
            document.insert(key.to_string(), json!(17));
            assert!(
                catalog.scrub_value(&mut Value::Object(document)).is_err(),
                "{key} in a document with no event"
            );

            // The writer's own row keeps it at the root.
            let mut event = json!({"event": EVENT, key: 17});
            catalog.scrub_event_lenient(&mut event);
            assert_eq!(event["event"], EVENT, "{key}");
            assert_eq!(event[key], 17, "{key}: {event}");

            // Another event's root does not protect it.
            let mut other = json!({"event": "provider_request", key: 17});
            catalog.scrub_event_lenient(&mut other);
            assert!(
                other.get(key).is_none(),
                "{key} stayed in another event: {other}"
            );

            // Neither does a nested object of this event.
            let mut nested = json!({"event": EVENT, "payload": {key: 17}});
            assert!(
                catalog.scrub_value(&mut nested).is_err(),
                "{key} nested under the event"
            );
        }
    }
}

/// Issue #1169: the stage-boundary session reset event is a fixed identifier, and its pre-reset
/// message count, remaining target count, and `stage_ids` list are its schema keys, so the scrub
/// never renames them. The stage IDs go under `stage_ids` because `stage` is a fixed-value key.
#[cfg(test)]
mod stage_session_reset_field_tests {
    use serde_json::json;

    use super::{
        FIXED_IDENTIFIERS, collides_with_fixed_identifier, is_event_schema_key, is_fixed_identifier,
    };
    use crate::sensitive_data::SecretCatalog;

    const EVENT: &str = "structured_stage_session_reset";
    const KEYS: [&str; 3] = [
        "remaining_target_count",
        "session_message_count",
        "stage_ids",
    ];

    #[test]
    fn the_event_name_is_reserved_once_in_name_order() {
        assert!(is_fixed_identifier(EVENT));
        assert_eq!(
            FIXED_IDENTIFIERS
                .iter()
                .filter(|fixed| **fixed == EVENT)
                .count(),
            1
        );
        let at = FIXED_IDENTIFIERS
            .iter()
            .position(|fixed| *fixed == EVENT)
            .unwrap();
        assert!(
            FIXED_IDENTIFIERS[at - 1] < EVENT,
            "{}",
            FIXED_IDENTIFIERS[at - 1]
        );
        assert!(
            EVENT < FIXED_IDENTIFIERS[at + 1],
            "{}",
            FIXED_IDENTIFIERS[at + 1]
        );
    }

    #[test]
    fn the_keys_are_per_event_schema_for_only_this_event() {
        for key in KEYS {
            assert!(is_event_schema_key(EVENT, key), "{key}");
            assert!(!is_event_schema_key("provider_response", key), "{key}");
        }
        assert!(
            !is_event_schema_key(EVENT, "stage"),
            "stage is a fixed-value key"
        );
    }

    #[test]
    fn a_credential_equal_to_the_name_or_a_fragment_of_it_is_refused() {
        for value in [EVENT, "session_reset", "stage_session_res"] {
            assert!(collides_with_fixed_identifier(value), "{value}");
            assert!(
                SecretCatalog::new()
                    .register_credential("COMPAT_API_KEY", value)
                    .is_err(),
                "{value}"
            );
        }
    }

    #[test]
    fn a_normal_credential_leaves_the_event_and_its_numbers_unchanged() {
        let credential = "fake-credential-1169-not-a-real-key";
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("COMPAT_API_KEY", credential)
            .unwrap();
        let mut value = json!({
            "event": EVENT,
            "session_message_count": 7,
            "remaining_target_count": 1,
            "stage_ids": ["upper"],
            "note": format!("echo {credential}"),
        });
        catalog.scrub_event_lenient(&mut value);
        assert!(!value.to_string().contains(credential), "{value}");
        assert_eq!(value["event"], EVENT);
        assert_eq!(value["session_message_count"], 7);
        assert_eq!(value["remaining_target_count"], 1);
        assert_eq!(value["stage_ids"][0], "upper");
    }
}

/// Issue #1275: `compaction_applied` and its three trigger words are fixed identifiers, and its
/// eight keys are per-event schema keys only. The keys stay readable in this record's root and
/// nowhere else, so a credential equal to a key is still refused outside its own event.
#[cfg(test)]
mod compaction_applied_field_tests {
    use serde_json::{Map, Value, json};

    use super::{
        FIXED_IDENTIFIERS, FIXED_SCHEMA_KEYS, is_event_schema_key, is_fixed_identifier,
        is_fixed_schema_key,
    };
    use crate::sensitive_data::SecretCatalog;

    const EVENT: &str = "compaction_applied";
    const WORDS: [&str; 3] = ["actual_usage", "character_budget", "fallback_estimate"];
    const KEYS: [&str; 8] = [
        "compacted_blocks",
        "context_budget",
        "low_watermark_tokens",
        "over_budget",
        "projected_after_tokens",
        "projected_prompt_tokens",
        "removed_groups",
        "trigger_basis",
    ];

    #[test]
    fn the_event_and_words_are_reserved_once_in_name_order() {
        for name in [EVENT].into_iter().chain(WORDS) {
            assert!(is_fixed_identifier(name), "{name}");
            assert_eq!(
                FIXED_IDENTIFIERS
                    .iter()
                    .filter(|fixed| **fixed == name)
                    .count(),
                1,
                "{name}"
            );
            let at = FIXED_IDENTIFIERS
                .iter()
                .position(|fixed| *fixed == name)
                .unwrap();
            assert!(FIXED_IDENTIFIERS[at - 1] < name, "{name}");
            assert!(name < FIXED_IDENTIFIERS[at + 1], "{name}");
        }
    }

    #[test]
    fn the_keys_are_per_event_schema_and_not_fixed_identifiers() {
        for key in KEYS {
            assert!(is_event_schema_key(EVENT, key), "{key}");
            assert!(!FIXED_SCHEMA_KEYS.contains(&key), "{key}");
            assert!(!is_fixed_schema_key(key), "{key}");
            assert!(!is_fixed_identifier(key), "{key}");
            // `context_budget` is the one key this event shares with
            // `compaction_over_budget`; every other key is unique to this event.
            if key != "context_budget" {
                assert!(!is_event_schema_key("compaction_over_budget", key), "{key}");
            }
        }
        assert!(!is_event_schema_key(EVENT, "event"));
        assert!(!is_event_schema_key("run_stop", "removed_groups"));
    }

    #[test]
    fn the_keys_survive_only_in_this_records_root() {
        for key in KEYS {
            let mut catalog = SecretCatalog::new();
            // `over_budget` is a substring of the event name `compaction_over_budget`, so a
            // credential equal to it is refused; for that one key the scrub has nothing to rename
            // and the root test below still holds the key in place.
            if catalog.register_credential("COMPAT_API_KEY", key).is_err() {
                assert_eq!(key, "over_budget", "{key}");
                continue;
            }

            // A document with no event refuses the key.
            let mut document = Map::new();
            document.insert(key.to_string(), json!(17));
            assert!(
                catalog.scrub_value(&mut Value::Object(document)).is_err(),
                "{key} in a document with no event"
            );

            // The writer's own row keeps it at the root.
            let mut event = json!({"event": EVENT, key: 17});
            catalog.scrub_event_lenient(&mut event);
            assert_eq!(event["event"], EVENT, "{key}");
            assert_eq!(event[key], 17, "{key}: {event}");

            // Another event's root does not protect it.
            let mut other = json!({"event": "provider_request", key: 17});
            catalog.scrub_event_lenient(&mut other);
            assert!(
                other.get(key).is_none(),
                "{key} stayed in another event: {other}"
            );

            // Neither does a nested object of this event.
            let mut nested = json!({"event": EVENT, "payload": {key: 17}});
            assert!(
                catalog.scrub_value(&mut nested).is_err(),
                "{key} nested under the event"
            );
        }
    }
}
