//! Contract-stop helpers kept out of the contract outcome switch so its
//! production line budget holds the follow-up deferral.
use super::super::*;
use super::{ContractRepair, ContractStop};

pub(super) fn defer_final_answer_repair() -> ContractRepair {
    ContractRepair {
        pop_reply: false,
        defer_only: true,
        feedback: VerifyFailureFeedback {
            feedback:
                crate::planner::ultra_plan::follow_up_continuation::deferred_final_answer_feedback()
                    .to_string(),
            signature: crate::minimal_loop::repair_progress::VerificationSignature {
                missing_paths: Vec::new(),
                dependency_missing: Vec::new(),
                command_failures: Vec::new(),
                verifier_command_false_negatives: Vec::new(),
                profile_failures: Vec::new(),
                compile_errors: Vec::new(),
            },
            target: crate::minimal_loop::repair_target::RepairTarget::Unknown,
            error_context: super::super::RunSessionErrorContext::default(),
        },
    }
}

impl ContractStop {
    pub(in crate::minimal_loop::loop_run) fn emit(&self, eval_events_path: Option<&Path>) {
        if let Some(event) = &self.satisfied_event {
            eval_events::emit(eval_events_path, event.clone());
        }
    }

    pub(in crate::minimal_loop::loop_run) fn into_outcome(
        self,
        changed_paths: Vec<String>,
        iterations: usize,
        tool_calls: usize,
        verify_attempts: usize,
        last_blocking_reason: Option<String>,
        last_provider_error: Option<String>,
    ) -> RunSessionOutcome {
        RunSessionOutcome {
            final_text: self.final_text,
            stop_reason: self.stop_reason,
            changed_paths,
            iterations,
            tool_calls,
            missing_required_paths: self.observation.missing_paths,
            missing_capabilities: self.observation.missing_capabilities,
            missing_evidence: self.observation.missing_evidence,
            missing_obligations: self.observation.missing_obligations,
            verify_attempts,
            last_blocking_reason,
            last_provider_error,
        }
    }
}
