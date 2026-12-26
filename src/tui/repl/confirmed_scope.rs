//! Scope and outcome helpers for a confirmed REPL dispatch.
//!
//! The allow-policy guard itself lives in `tools::allow_policy`; this leaf
//! remembers where the current confirmed dispatch started in the event stream
//! and decides whether the run stopped for a missing approval so the Gate 4
//! next action can name it.

use std::cell::Cell;
use std::path::{Path, PathBuf};

use serde_json::Value;

thread_local! {
    static DISPATCH_START: Cell<Option<(PathBuf, u64)>> = const { Cell::new(None) };
}

/// Record the event-stream offset just before a confirmed dispatch starts.
pub(super) fn mark_dispatch_start(events_path: Option<&Path>) {
    let marker = events_path.map(|path| {
        let offset = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
        (path.to_path_buf(), offset)
    });
    DISPATCH_START.with(|slot| slot.set(marker));
}

/// Whether the current confirmed dispatch failed because a tool was refused for
/// missing approval or for being outside the confirmed grant.
pub(super) fn approval_refusal_after_dispatch(events_path: Option<&Path>) -> bool {
    let Some(path) = events_path else {
        return false;
    };
    let bytes = std::fs::read(path).unwrap_or_default();
    let start = DISPATCH_START.with(|slot| match slot.take() {
        Some((marked, offset)) if marked == path => offset.min(bytes.len() as u64) as usize,
        other => {
            slot.set(other);
            0
        }
    });
    let text = String::from_utf8_lossy(&bytes[start..]);
    let events = text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect::<Vec<_>>();
    approval_refusal_in_events(&events)
}

fn event_name(event: &Value) -> Option<&str> {
    event.get("event").and_then(Value::as_str)
}

fn stop_is_failure(event: &Value) -> bool {
    match event.get("status").and_then(Value::as_str) {
        Some("failed") => true,
        Some(_) => false,
        None => event.get("ok").and_then(Value::as_bool) == Some(false),
    }
}

fn reports_success(event: &Value) -> bool {
    if event.get("ok").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    if let Some(status) = event.get("status").and_then(Value::as_str)
        && matches!(
            status,
            "ok" | "passed" | "completed" | "success" | "full_success"
        )
    {
        return true;
    }
    event_name(event).is_some_and(|name| {
        name.ends_with("_passed") || name.ends_with("_completed") || name.ends_with("_succeeded")
    })
}

fn refusal_is_terminal_cause(tail: &[Value], index: usize) -> bool {
    !tail[index + 1..].iter().any(reports_success)
}

/// Pure event-stream check for one run interval: the run failed and stopped
/// because a tool was refused by the allow policy (`recoverable_tool_error_repeated`
/// with `error_kind: allow_policy_rejected`) or by missing approval
/// (`tool_execute` error with `error_kind: approval_required`). A later success
/// in the same interval means the run moved on and is not a refusal stop.
pub(super) fn approval_refusal_in_events(events: &[Value]) -> bool {
    let start = events
        .iter()
        .rposition(|event| event_name(event) == Some("tui_command_start"))
        .map_or(0, |index| index + 1);
    let tail = &events[start..];
    let failed = tail
        .iter()
        .rev()
        .find(|event| event_name(event) == Some("tui_command_stop"))
        .is_some_and(stop_is_failure);
    if !failed {
        return false;
    }
    let policy_stop = tail.iter().rposition(|event| {
        event_name(event) == Some("loop_stop")
            && event.get("reason").and_then(Value::as_str)
                == Some("recoverable_tool_error_repeated")
            && event.get("error_kind").and_then(Value::as_str) == Some("allow_policy_rejected")
    });
    let missing_approval = tail.iter().rposition(|event| {
        event_name(event) == Some("tool_execute")
            && event.get("status").and_then(Value::as_str) == Some("error")
            && event.get("error_kind").and_then(Value::as_str) == Some("approval_required")
    });
    policy_stop
        .into_iter()
        .chain(missing_approval)
        .any(|index| refusal_is_terminal_cause(tail, index))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use clap::Parser;
    use serde_json::json;

    use crate::config::Config;
    use crate::planner::adjudication::contract::IntentId;
    use crate::planner::profile::ProfileId;
    use crate::providers::{AssistantReply, ChatClient};
    use crate::state::{ConversationMessage, ToolCall};
    use crate::tools::allow_policy::{
        AllowTarget, ConfirmedScope, authorize_current, effective_confirmed_scope, install,
        install_confirmed_scope,
    };
    use crate::tools::registry::ToolSpec;
    use crate::tui::boundary_shell::BoundaryShell;
    use crate::tui::boundary_shell::ambiguity::{
        ClassifierProvenance, ProposalStatus, RouteProposal,
    };
    use crate::tui::boundary_shell::confirmation::{
        ConfirmationIdentity, ExecutionPins, PackSelection,
    };
    use crate::tui::boundary_shell::family_catalog::TaskFamilyId;
    use crate::tui::boundary_shell::generic_route::{
        GENERIC_UNMEASURED_CONTRACT_REF, GENERIC_UNMEASURED_FALLBACK_RULE,
    };
    use crate::tui::boundary_shell::locale::GateOneLocale;
    use crate::tui::boundary_shell::route::{RouteBasis, RouteCandidate};

    use super::approval_refusal_in_events;

    const ULTRA_PLAN: &str = "goal: \"Write the answer file\"\nprofile: \"generic\"\nstyle: \"default\"\nintent: \"create\"\nphases:\n  - id: \"phase-1\"\n    prompt: \"Write src/answer.txt\"\n  - id: \"phase-2\"\n    prompt: \"Confirm src/answer.txt\"\n";

    fn test_config(root: &Path) -> Config {
        let state = root.join("state");
        let mut config = Config::from_cli(crate::cli::Cli::parse_from([
            "commandagent",
            "--cwd",
            root.to_str().unwrap(),
            "--state-dir",
            state.to_str().unwrap(),
            "--profile",
            "generic",
            "--intent",
            "create",
            "--provider",
            "ollama",
            "--model",
            "executor",
            "--planner-provider",
            "ollama",
            "--planner-model",
            "planner",
            "--no-preset",
            "--no-footer",
        ]))
        .unwrap();
        config.eval_events_path = Some(root.join("events.jsonl"));
        config.yes = false;
        config.state_dir = state;
        config
    }

    fn pins_for(config: &Config) -> ExecutionPins {
        ExecutionPins {
            planner_provider: config
                .provider_label(crate::config::ProviderRole::Planner)
                .to_string(),
            planner_model: config.planner_model.clone(),
            executor_provider: config
                .provider_label(crate::config::ProviderRole::Executor)
                .to_string(),
            executor_model: config.model.clone(),
            preset: "profile".to_string(),
            think: None,
            openai_compatible_base_url: None,
            openai_compatible_context_budget: None,
        }
    }

    fn generic_proposal() -> RouteProposal {
        RouteProposal {
            selected: Some(RouteCandidate {
                profile: ProfileId::Generic,
                intent: IntentId::Create,
                family: TaskFamilyId::Unknown,
                bases: vec![RouteBasis {
                    rule: GENERIC_UNMEASURED_FALLBACK_RULE,
                    observation: "fixture".to_string(),
                }],
                contract_ref: GENERIC_UNMEASURED_CONTRACT_REF,
            }),
            alternatives: Vec::new(),
            classifier: ClassifierProvenance {
                used: false,
                provider: "ollama".to_string(),
                model: "planner".to_string(),
                prompt_version: "issue1601",
                candidate_keys: Vec::new(),
                raw_response_hash: None,
                parse_reason: "deterministic_unique".to_string(),
            },
            status: ProposalStatus::AwaitingConfirmation,
            confirmation_required: true,
        }
    }

    fn generic_shell(config: &Config) -> (BoundaryShell, ConfirmationIdentity) {
        let mut shell = BoundaryShell::new(
            config.state_dir.join("boundary-confirmations"),
            config.eval_events_path.clone(),
        );
        let identity = shell
            .begin_gate_one(
                generic_proposal(),
                "Write the answer file",
                &config.workspace_root,
                pins_for(config),
                PackSelection::None,
            )
            .unwrap()
            .clone();
        (shell, identity)
    }

    fn write_allowed(root: &Path) -> bool {
        authorize_current(
            "Write",
            &json!({"path": "src/answer.txt"}),
            root,
            false,
            false,
        )
        .is_ok()
    }

    fn bash_allowed(root: &Path, command: &str) -> bool {
        authorize_current("Bash", &json!({"command": command}), root, false, false).is_ok()
    }

    #[derive(Clone)]
    struct ScriptedPlanner {
        calls: Arc<AtomicUsize>,
    }

    impl ChatClient for ScriptedPlanner {
        fn label(&self) -> &str {
            "issue1601-planner"
        }

        fn boxed_clone(&self) -> Box<dyn ChatClient> {
            Box::new(self.clone())
        }

        fn supports_native_tools(&self, _model: &str) -> bool {
            true
        }

        fn chat(
            &mut self,
            _model: &str,
            messages: &[ConversationMessage],
            _tools: &[ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            let joined = messages
                .iter()
                .map(|message| message.content.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            if call == 0 || joined.contains("ultra planner") {
                return Ok(AssistantReply::text(ULTRA_PLAN));
            }
            let step_plan = json!({
                "goal": "Write the answer file",
                "steps": [{
                    "id": "write-answer",
                    "kind": "implement",
                    "expected_result": "pass",
                    "instruction": "Write src/answer.txt",
                    "expected_paths": ["src/answer.txt"],
                    "verify": [],
                }]
            });
            Ok(AssistantReply::text(step_plan.to_string()))
        }
    }

    #[derive(Clone)]
    struct ScriptedExecutor {
        calls: Arc<AtomicUsize>,
        threads: Arc<Mutex<Vec<std::thread::ThreadId>>>,
    }

    impl ChatClient for ScriptedExecutor {
        fn label(&self) -> &str {
            "issue1601-executor"
        }

        fn boxed_clone(&self) -> Box<dyn ChatClient> {
            Box::new(self.clone())
        }

        fn supports_native_tools(&self, _model: &str) -> bool {
            true
        }

        fn chat(
            &mut self,
            _model: &str,
            messages: &[ConversationMessage],
            _tools: &[ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            self.threads
                .lock()
                .unwrap()
                .push(std::thread::current().id());
            self.calls.fetch_add(1, Ordering::SeqCst);
            if messages.iter().any(|message| message.role == "tool") {
                return Ok(AssistantReply::text("done"));
            }
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Write",
                    json!({"path": "src/answer.txt", "content": "ok\n"}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            })
        }
    }

    #[test]
    fn issue1601_confirmed_repl_run_without_yes_writes_file() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let config = test_config(&root);
        let context = super::super::pack_selection::ReplPackContext::from_config(&config);
        let (mut shell, identity) = generic_shell(&config);
        let card_hash = identity.card_hash().unwrap();
        let confirmed =
            super::super::confirm_gate_one(&mut shell, &config, &context, None, &card_hash)
                .unwrap();
        let mut dispatch_config = config.clone();
        super::super::apply_confirmed_identity(&mut dispatch_config, &confirmed);
        let command = format!(
            "/ultra-plan-run --profile {} {}",
            confirmed.profile, confirmed.request
        );
        let mut planner = ScriptedPlanner {
            calls: Arc::new(AtomicUsize::new(0)),
        };
        let threads = Arc::new(Mutex::new(Vec::new()));
        let mut execution = ScriptedExecutor {
            calls: Arc::new(AtomicUsize::new(0)),
            threads: Arc::clone(&threads),
        };
        let result = shell.dispatch(|_| {
            super::super::with_confirmed_pack_in(&context, &dispatch_config, &confirmed, || {
                crate::tui::slash::handle_command(
                    &command,
                    &dispatch_config,
                    &mut planner,
                    &mut execution,
                    &crate::tui::NOOP_UI,
                )
            })
        });
        let written = root.join("src/answer.txt");
        assert!(
            written.is_file(),
            "confirmed run without --yes did not write the file: {result:?}"
        );
        assert_eq!(std::fs::read_to_string(&written).unwrap(), "ok\n");
        assert!(
            result
                .as_ref()
                .err()
                .is_none_or(|error| !error.to_string().contains("approval required")),
            "{result:?}"
        );
        let main_thread = std::thread::current().id();
        let seen = threads.lock().unwrap().clone();
        assert!(!seen.is_empty(), "provider was never called");
        // Provider turns run on provider worker threads (provider_call spawns one,
        // and speculative phase planning spawns a prefetch worker). Tools never
        // run there: the Write above succeeded on the dispatch thread, which is
        // the only thread holding the confirmed grant (see the thread-local test).
        assert!(
            seen.iter().any(|thread| *thread != main_thread),
            "expected a provider worker thread: {seen:?}"
        );
        assert!(
            !write_allowed(&root),
            "grant must be restored after the confirmed dispatch"
        );
    }

    #[test]
    fn issue1601_confirmed_grant_restores_on_success_failure_interrupt_and_panic() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let _startup = install(false, &[]);

        {
            let _grant = install_confirmed_scope();
            assert!(write_allowed(&root));
        }
        assert!(!write_allowed(&root));

        let failed: anyhow::Result<()> = {
            let _grant = install_confirmed_scope();
            assert!(write_allowed(&root));
            Err(anyhow::anyhow!("interrupted by user"))
        };
        assert!(failed.is_err());
        assert!(!write_allowed(&root));

        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _grant = install_confirmed_scope();
            assert!(write_allowed(&root));
            panic!("simulated panic inside the confirmed run");
        }));
        assert!(panicked.is_err());
        assert!(!write_allowed(&root));

        let config = test_config(&root);
        let context = super::super::pack_selection::ReplPackContext::from_config(&config);
        let (_shell, identity) = generic_shell(&config);
        let ok: anyhow::Result<()> =
            super::super::with_confirmed_pack_in(&context, &config, &identity, || {
                assert!(write_allowed(&root));
                Ok(())
            });
        assert!(ok.is_ok());
        assert!(!write_allowed(&root));
        let interrupted: anyhow::Result<()> =
            super::super::with_confirmed_pack_in(&context, &config, &identity, || {
                assert!(write_allowed(&root));
                anyhow::bail!("interrupted by user")
            });
        assert!(interrupted.is_err());
        assert!(!write_allowed(&root));
    }

    #[test]
    fn issue1601_confirmed_grant_never_widens_the_writable_scope() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let root = base.join("workspace");
        std::fs::create_dir_all(&root).unwrap();
        let _startup = install(false, &[]);
        let _grant = install_confirmed_scope();
        let registry = crate::tools::registry::ToolRegistry::default();
        let context = crate::tools::registry::ToolContext {
            root: root.clone(),
            mode: crate::mode::ExecutionMode::Act,
            auto_approve: false,
            interactive_approval: false,
            offline: true,
            workspace_policy: crate::tools::workspace_policy::WorkspacePolicy::for_task_request(),
            eval_events_path: None,
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };
        registry
            .execute(
                "Write",
                &json!({"path": "src/ok.txt", "content": "ok\n"}),
                &context,
            )
            .unwrap();
        assert!(root.join("src/ok.txt").is_file());

        let escaped = registry.execute(
            "Write",
            &json!({"path": "../escape.txt", "content": "bad\n"}),
            &context,
        );
        assert!(escaped.is_err(), "{escaped:?}");
        assert!(!base.join("escape.txt").exists());

        let outside = base.join("escape-abs.txt");
        let outside_refused = registry.execute(
            "Write",
            &json!({"path": outside.to_string_lossy(), "content": "bad\n"}),
            &context,
        );
        assert!(outside_refused.is_err(), "{outside_refused:?}");
        assert!(!outside.exists());
    }

    #[test]
    fn issue1601_confirmed_grant_is_thread_local() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let _startup = install(false, &[]);
        let _grant = install_confirmed_scope();
        assert!(write_allowed(&root));
        let other_root = root.clone();
        let other_scope = std::thread::spawn(move || {
            assert!(
                !write_allowed(&other_root),
                "a spawned thread must not inherit the confirmed grant"
            );
            effective_confirmed_scope()
        })
        .join()
        .unwrap();
        assert_eq!(
            other_scope,
            ConfirmedScope::Targets(BTreeSet::from([
                AllowTarget::Read,
                AllowTarget::Write,
                AllowTarget::BashVerify,
            ]))
        );
        assert!(write_allowed(&root));
    }

    fn render_cards(config: &Config, identity: &ConfirmationIdentity) -> [String; 5] {
        let context = super::super::pack_selection::ReplPackContext::from_config(config);
        let full_en =
            crate::tui::boundary_shell::presentation::render_gate_one_for_events_with_locale(
                identity,
                context.locator(),
                None,
                GateOneLocale::En,
            )
            .unwrap();
        let full_ja =
            crate::tui::boundary_shell::presentation::render_gate_one_for_events_with_locale(
                identity,
                context.locator(),
                None,
                GateOneLocale::Ja,
            )
            .unwrap();
        let compact_en =
            crate::tui::boundary_shell::compact_presentation::render_gate_one_compact_with_locale(
                identity,
                context.locator(),
                None,
                GateOneLocale::En,
            )
            .unwrap();
        let compact_ja =
            crate::tui::boundary_shell::compact_presentation::render_gate_one_compact_with_locale(
                identity,
                context.locator(),
                None,
                GateOneLocale::Ja,
            )
            .unwrap();
        let directive = super::super::render_directive_proposal_for_test(
            config,
            "Gate 4",
            "instruction",
            "directive-hash",
            "run-1",
            1,
        );
        [full_en, full_ja, compact_en, compact_ja, directive]
    }

    #[test]
    fn issue1601_confirmed_scope_cards_match_real_decisions() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let config = test_config(&root);
        let (_shell, identity) = generic_shell(&config);

        {
            let _startup = install(false, &[]);
            assert_eq!(
                effective_confirmed_scope(),
                ConfirmedScope::Targets(BTreeSet::from([
                    AllowTarget::Read,
                    AllowTarget::Write,
                    AllowTarget::BashVerify,
                ]))
            );
            let [full_en, full_ja, compact_en, compact_ja, directive] =
                render_cards(&config, &identity);
            for card in [&full_en, &compact_en, &directive] {
                assert!(card.contains("read"), "{card}");
                assert!(card.contains("write"), "{card}");
                assert!(card.contains("bash:verify"), "{card}");
                assert!(card.contains("other commands are refused"), "{card}");
            }
            for card in [&full_ja, &compact_ja] {
                assert!(card.contains("read"), "{card}");
                assert!(card.contains("write"), "{card}");
                assert!(card.contains("bash:verify"), "{card}");
                assert!(card.contains("その他のコマンドは拒否されます"), "{card}");
            }
            let _grant = install_confirmed_scope();
            assert!(write_allowed(&root));
            assert!(bash_allowed(&root, "cargo test"));
            assert!(!bash_allowed(&root, "npm install"));
        }

        {
            let _startup = install(false, &[AllowTarget::Read, AllowTarget::Write]);
            assert_eq!(
                effective_confirmed_scope(),
                ConfirmedScope::Targets(BTreeSet::from([AllowTarget::Read, AllowTarget::Write,]))
            );
            let [full_en, full_ja, compact_en, compact_ja, directive] =
                render_cards(&config, &identity);
            for card in [&full_en, &compact_en, &directive] {
                assert!(card.contains("read"), "{card}");
                assert!(card.contains("write"), "{card}");
                assert!(!card.contains("bash:verify"), "{card}");
            }
            for card in [&full_ja, &compact_ja] {
                assert!(card.contains("read"), "{card}");
                assert!(card.contains("write"), "{card}");
                assert!(!card.contains("bash:verify"), "{card}");
            }
            let _grant = install_confirmed_scope();
            assert!(write_allowed(&root));
            assert!(!bash_allowed(&root, "cargo test"));
            assert!(!bash_allowed(&root, "npm install"));
        }

        {
            let _startup = install(false, &[AllowTarget::Read]);
            let _grant = install_confirmed_scope();
            assert!(!write_allowed(&root));
            assert!(!bash_allowed(&root, "cargo test"));
            assert!(
                authorize_current(
                    "Read",
                    &json!({"path": "src/answer.txt"}),
                    &root,
                    false,
                    false
                )
                .is_ok()
            );
        }

        {
            let _startup = install(true, &[]);
            assert_eq!(effective_confirmed_scope(), ConfirmedScope::All);
            let [full_en, full_ja, compact_en, compact_ja, directive] =
                render_cards(&config, &identity);
            for card in [&full_en, &compact_en, &directive] {
                assert!(card.contains("all tools (--yes)"), "{card}");
                assert!(!card.contains("other commands are refused"), "{card}");
            }
            for card in [&full_ja, &compact_ja] {
                assert!(card.contains("すべてのツール（--yes）"), "{card}");
                assert!(!card.contains("その他のコマンドは拒否されます"), "{card}");
            }
            let _grant = install_confirmed_scope();
            assert!(write_allowed(&root));
            assert!(bash_allowed(&root, "npm install"));
        }
    }

    #[test]
    fn issue1601_approval_refusal_detection_requires_terminal_cause_after_start() {
        let start = json!({"event": "tui_command_start"});
        let failed = json!({"event": "tui_command_stop", "status": "failed", "ok": false});

        assert!(approval_refusal_in_events(&[
            start.clone(),
            json!({"event": "tool_validation_error", "error_kind": "allow_policy_rejected"}),
            json!({
                "event": "loop_stop",
                "reason": "recoverable_tool_error_repeated",
                "error_kind": "allow_policy_rejected",
            }),
            failed.clone(),
        ]));
        assert!(approval_refusal_in_events(&[
            start.clone(),
            json!({
                "event": "tool_execute",
                "status": "error",
                "error_kind": "approval_required",
            }),
            failed.clone(),
        ]));
        assert!(!approval_refusal_in_events(&[
            start.clone(),
            json!({"event": "tool_validation_error", "error_kind": "allow_policy_rejected"}),
            json!({"event": "loop_stop", "reason": "step_failed"}),
            failed.clone(),
        ]));
        let mut earlier_run = vec![
            json!({"event": "tui_command_start"}),
            json!({
                "event": "loop_stop",
                "reason": "recoverable_tool_error_repeated",
                "error_kind": "allow_policy_rejected",
            }),
            json!({"event": "tui_command_stop", "status": "failed", "ok": false}),
        ];
        earlier_run.push(start.clone());
        earlier_run.push(json!({"event": "loop_stop", "reason": "step_failed"}));
        earlier_run.push(failed.clone());
        assert!(!approval_refusal_in_events(&earlier_run));
        assert!(!approval_refusal_in_events(&[
            start.clone(),
            json!({
                "event": "loop_stop",
                "reason": "recoverable_tool_error_repeated",
                "error_kind": "allow_policy_rejected",
            }),
            json!({"event": "tool_execute", "status": "ok"}),
            failed.clone(),
        ]));
        assert!(!approval_refusal_in_events(&[
            start,
            json!({
                "event": "tool_execute",
                "status": "error",
                "error_kind": "approval_required",
            }),
            json!({"event": "tui_command_stop", "status": "completed", "ok": true}),
        ]));
    }

    #[test]
    fn issue1601_dispatch_offset_ignores_earlier_run_events() {
        let temp = tempfile::tempdir().unwrap();
        let events_path = temp.path().join("events.jsonl");
        let earlier = format!(
            "{}\n{}\n{}\n",
            json!({"event": "loop_stop", "reason": "recoverable_tool_error_repeated", "error_kind": "allow_policy_rejected"}),
            json!({"event": "tui_command_stop", "status": "failed", "ok": false}),
            json!({"event": "time_profile"}),
        );
        std::fs::write(&events_path, &earlier).unwrap();
        super::mark_dispatch_start(Some(&events_path));
        let current_failure = format!(
            "{earlier}{}\n{}\n",
            json!({"event": "tui_command_start"}),
            json!({"event": "tui_command_stop", "status": "failed", "ok": false}),
        );
        std::fs::write(&events_path, &current_failure).unwrap();
        assert!(!super::approval_refusal_after_dispatch(Some(&events_path)));

        super::mark_dispatch_start(Some(&events_path));
        let refused = format!(
            "{current_failure}{}\n{}\n{}\n",
            json!({"event": "tui_command_start"}),
            json!({
                "event": "loop_stop",
                "reason": "recoverable_tool_error_repeated",
                "error_kind": "allow_policy_rejected",
            }),
            json!({"event": "tui_command_stop", "status": "failed", "ok": false}),
        );
        std::fs::write(&events_path, refused).unwrap();
        assert!(super::approval_refusal_after_dispatch(Some(&events_path)));
    }

    #[test]
    fn issue1601_approval_refusal_recommends_approval_required_instead_of_elevated_model() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let config = test_config(&root);
        let context = super::super::pack_selection::ReplPackContext::from_config(&config);
        let (_shell, identity) = generic_shell(&config);
        let terminal = crate::tui::boundary_shell::acceptance::TerminalPresentation::new(
            identity.card_hash().unwrap(),
            "# D-3c acceptance sheet\n\n## 2. Terminal projection\n\n- Status: failed\n\n## 5. Stop reason\n\nfailed"
                .to_string(),
            false,
            Some("failed".to_string()),
        )
        .unwrap();

        let refused = super::super::render_terminal(&identity, &terminal, &context, true).unwrap();
        let summary = refused.split_once("\n\nConfirmed Full meaning:").unwrap().0;
        let recommended = summary
            .lines()
            .find(|line| line.starts_with("- 次の一手:"))
            .unwrap();
        assert!(recommended.contains("`approval_required`"), "{refused}");
        assert!(!recommended.contains("elevated_model"), "{refused}");
        assert!(
            refused.contains("approval_required: available"),
            "{refused}"
        );
        assert!(!refused.contains("elevated_model"), "{refused}");

        let ordinary =
            super::super::render_terminal(&identity, &terminal, &context, false).unwrap();
        assert!(!ordinary.contains("approval_required"), "{ordinary}");
        assert!(ordinary.contains("elevated_model: available"), "{ordinary}");
    }
}
