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
/// A continuation reusing the same event stream starts a fresh dispatch, so
/// per-dispatch suppression dedupe and attribution state are cleared here.
pub(super) fn mark_dispatch_start(events_path: Option<&Path>) {
    crate::tools::host_write::clear_dispatch_state();
    let marker = events_path.map(|path| {
        let offset = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
        (path.to_path_buf(), offset)
    });
    DISPATCH_START.with(|slot| slot.set(marker));
}

/// Whether the current confirmed dispatch failed because a tool was refused for
/// missing approval or because a refused host write is linked to the failure.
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
    if approval_refusal_in_events(&events) {
        return true;
    }
    let root = crate::tools::host_write::workspace_root_for_events(Some(path))
        .or_else(|| workspace_root_from_events(&events));
    root.is_some_and(|root| {
        crate::tools::host_write::failure_names_host_write_refusal(&root, &events)
    })
}

fn workspace_root_from_events(events: &[Value]) -> Option<PathBuf> {
    events.iter().rev().find_map(|event| {
        (event_name(event) == Some("run_start"))
            .then(|| event.get("workspace_root").and_then(Value::as_str))
            .flatten()
            .filter(|root| !root.is_empty())
            .map(PathBuf::from)
    })
}

#[cfg(test)]
pub(super) fn host_write_refusal_in_events(events: &[Value], workspace_root: &Path) -> bool {
    crate::tools::host_write::failure_names_host_write_refusal(workspace_root, events)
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
    match event_name(event) {
        Some("plan_step_completed") => true,
        Some("tool_execute") => event.get("status").and_then(Value::as_str) == Some("ok"),
        _ => false,
    }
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

/// The next-action reason for an approval or allow-policy refusal. Built from
/// the same effective scope and copy the card uses, so it never claims more
/// than the run actually had.
pub(super) fn approval_required_reason() -> String {
    let summary = crate::tui::boundary_shell::locale::GateOneLocale::En
        .granted_scope_summary(&crate::tools::allow_policy::effective_confirmed_scope());
    format!(
        "this run's confirmation grants: {summary}. The refusal message names that scope as --allow."
    )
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

    fn python_cli_directive_proposal() -> RouteProposal {
        RouteProposal {
            selected: Some(RouteCandidate {
                profile: ProfileId::PythonCli,
                intent: IntentId::Create,
                family: TaskFamilyId::Filter,
                bases: vec![RouteBasis {
                    rule: "fixture",
                    observation: "python CLI filter".to_string(),
                }],
                contract_ref: "docs/python-cli-profile-contract.md",
            }),
            alternatives: Vec::new(),
            classifier: ClassifierProvenance {
                used: false,
                provider: "ollama".to_string(),
                model: "planner".to_string(),
                prompt_version: "issue1609",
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

    #[derive(Clone)]
    struct ScriptedRefusingExecutor;

    impl ChatClient for ScriptedRefusingExecutor {
        fn label(&self) -> &str {
            "issue1601-refusing-executor"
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
            _messages: &[ConversationMessage],
            _tools: &[ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new("Bash", json!({"command": "npm install"}))],
                prompt_tokens: None,
                completion_tokens: None,
            })
        }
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

        let panicked_in_dispatch = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            super::super::with_confirmed_pack_in(
                &context,
                &config,
                &identity,
                || -> anyhow::Result<()> {
                    assert!(write_allowed(&root));
                    panic!("simulated panic inside the confirmed dispatch");
                },
            )
        }));
        assert!(panicked_in_dispatch.is_err());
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
        // A provider turn finishing is not a later step/tool success.
        assert!(approval_refusal_in_events(&[
            start.clone(),
            json!({
                "event": "loop_stop",
                "reason": "recoverable_tool_error_repeated",
                "error_kind": "allow_policy_rejected",
            }),
            json!({"event": "provider_turn_duration", "ok": true}),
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
    fn issue1609_same_stream_second_round_hides_first_round_host_write_refusal() {
        use crate::tools::allow_policy::{AllowTarget, install};
        use crate::tools::host_write::{TestEventsGuard, reset_for_tests};

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let events_path = root.join("events.jsonl");
        let _events = TestEventsGuard::enter(&events_path);
        reset_for_tests();
        let start = format!(
            "{}\n",
            json!({"event": "run_start", "workspace_root": root.display().to_string()}),
        );
        std::fs::write(&events_path, start).unwrap();

        // Round 1: the scaffold write is refused and the round fails on the
        // missing file, so its next action is approval_required.
        super::mark_dispatch_start(Some(&events_path));
        let _read_only = install(false, &[AllowTarget::Read]);
        assert!(
            !crate::tools::host_write::write_file(
                &root,
                &root.join("pyproject.toml"),
                b"[project]\n",
                "scaffold",
            )
            .unwrap()
        );
        for event in [
            json!({"event": "tui_command_start"}),
            json!({
                "event": "loop_stop",
                "reason": "scaffold_artifact_follow_through_exhausted",
                "missing_paths": ["pyproject.toml"],
            }),
            json!({
                "event": "tui_command_stop",
                "status": "failed",
                "ok": false,
                "stop_reason": "scaffold_artifact_follow_through_exhausted: missing scaffold paths: pyproject.toml",
            }),
        ] {
            crate::eval_events::emit(Some(&events_path), event);
        }
        assert!(
            super::approval_refusal_after_dispatch(Some(&events_path)),
            "round 1 must show approval_required and the scope reason"
        );
        drop(_read_only);

        // Round 2 on the same stream starts here and fails for another reason,
        // naming the same missing path. It must not inherit round 1's refusal.
        super::mark_dispatch_start(Some(&events_path));
        for event in [
            json!({"event": "tui_command_start"}),
            json!({
                "event": "loop_stop",
                "reason": "step_failed",
                "missing_paths": ["pyproject.toml"],
            }),
            json!({
                "event": "tui_command_stop",
                "status": "failed",
                "ok": false,
                "stop_reason": "step failed: missing expected paths: pyproject.toml",
            }),
        ] {
            crate::eval_events::emit(Some(&events_path), event);
        }
        assert!(
            !super::approval_refusal_after_dispatch(Some(&events_path)),
            "round 2 must not show round 1's approval_required or scope reason"
        );
    }

    #[test]
    fn issue1601_real_repeated_allow_refusal_is_detected() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let mut config = test_config(&root);
        config.max_iterations = 12;
        config.recovery_plan_auto_runs = 0;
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
        let mut execution = ScriptedRefusingExecutor;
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
        assert!(result.is_err(), "{result:?}");
        let events_text =
            std::fs::read_to_string(config.eval_events_path.as_deref().unwrap()).unwrap();
        let events = events_text
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .collect::<Vec<_>>();
        assert!(
            events.iter().any(|event| event["event"] == "loop_stop"
                && event["reason"] == "recoverable_tool_error_repeated"
                && event["error_kind"] == "allow_policy_rejected"),
            "{events_text}"
        );
        assert!(
            events
                .iter()
                .any(|event| event["event"] == "tui_command_stop" && event["status"] == "failed"),
            "{events_text}"
        );
        assert!(super::approval_refusal_after_dispatch(
            config.eval_events_path.as_deref()
        ));
    }

    #[test]
    fn issue1601_approval_required_text_matches_effective_scope() {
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

        {
            let _startup = install(false, &[]);
            let rendered =
                super::super::render_terminal(&identity, &terminal, &context, true).unwrap();
            let action_line = rendered
                .lines()
                .find(|line| line.starts_with("- approval_required:"))
                .unwrap();
            assert!(
                action_line.contains(
                    "grants: read, write, verification commands (bash:verify); other commands are refused"
                ),
                "{rendered}"
            );
            let guidance = rendered
                .lines()
                .find(|line| line.starts_with("- 次の一手:"))
                .unwrap();
            assert!(guidance.contains("範囲内で依頼し直す"), "{rendered}");
            assert!(guidance.contains("--yes"), "{rendered}");
            assert!(!guidance.contains("`--allow` を広げ"), "{rendered}");
            let _grant = install_confirmed_scope();
            assert!(write_allowed(&root));
            assert!(bash_allowed(&root, "cargo test"));
            assert!(!bash_allowed(&root, "npm install"));
        }

        {
            let _startup = install(false, &[AllowTarget::Read]);
            let rendered =
                super::super::render_terminal(&identity, &terminal, &context, true).unwrap();
            let action_line = rendered
                .lines()
                .find(|line| line.starts_with("- approval_required:"))
                .unwrap();
            assert!(
                action_line.contains("grants: read; other commands are refused"),
                "{rendered}"
            );
            assert!(!action_line.contains("write"), "{action_line}");
            assert!(!action_line.contains("bash:verify"), "{action_line}");
            let guidance = rendered
                .lines()
                .find(|line| line.starts_with("- 次の一手:"))
                .unwrap();
            assert!(guidance.contains("`--allow` を広げ"), "{rendered}");
            assert!(guidance.contains("--yes"), "{rendered}");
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

    #[test]
    fn issue1609_host_write_refusal_with_read_success_names_scope_when_path_missing() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let events = vec![
            json!({"event": "tui_command_start"}),
            json!({
                "event": "host_write_suppressed",
                "operation": "write",
                "path": "src/app/page.tsx",
                "trigger": "scaffold",
                "allow_scope": "read",
            }),
            json!({"event": "tool_execute", "status": "ok"}),
            json!({
                "event": "loop_stop",
                "reason": "scaffold_artifact_follow_through_exhausted",
                "missing_paths": ["src/app/page.tsx"],
            }),
            json!({
                "event": "tui_command_stop",
                "status": "failed",
                "ok": false,
                "stop_reason": "scaffold_artifact_follow_through_exhausted: missing scaffold paths: src/app/page.tsx",
            }),
        ];
        assert!(super::host_write_refusal_in_events(&events, &root));
        assert!(
            crate::tools::host_write::failure_names_host_write_refusal(&root, &events),
            "Read success must not discard a linked host-write refusal"
        );
    }

    #[test]
    fn issue1609_host_write_refusal_does_not_blame_another_failure() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let other_cause = vec![
            json!({"event": "tui_command_start"}),
            json!({
                "event": "host_write_suppressed",
                "operation": "write",
                "path": "src/app/page.tsx",
                "trigger": "scaffold",
                "allow_scope": "read",
            }),
            json!({"event": "tool_execute", "status": "ok"}),
            json!({
                "event": "loop_stop",
                "missing_paths": ["src/app/other.tsx"],
            }),
            json!({
                "event": "tui_command_stop",
                "status": "failed",
                "ok": false,
                "stop_reason": "compile error in src/app/other.tsx",
            }),
        ];
        assert!(!super::host_write_refusal_in_events(&other_cause, &root));

        let suffix_only = vec![
            json!({"event": "tui_command_start"}),
            json!({
                "event": "host_write_suppressed",
                "operation": "write",
                "path": "main.py",
                "trigger": "scaffold",
                "allow_scope": "read",
            }),
            json!({"event": "tool_execute", "status": "ok"}),
            json!({"event": "loop_stop", "missing_paths": ["src/x/main.py"]}),
            json!({
                "event": "tui_command_stop",
                "status": "failed",
                "ok": false,
                "stop_reason": "missing expected paths: src/x/main.py",
            }),
        ];
        assert!(!super::host_write_refusal_in_events(&suffix_only, &root));

        let existing = root.join("package.json");
        std::fs::write(&existing, b"{}\n").unwrap();
        let repair_existing = vec![
            json!({"event": "tui_command_start"}),
            json!({
                "event": "host_write_suppressed",
                "operation": "write",
                "path": "package.json",
                "trigger": "manifest_repair",
                "allow_scope": "read",
            }),
            json!({"event": "tool_execute", "status": "ok"}),
            json!({"event": "loop_stop", "missing_paths": ["package.json"]}),
            json!({
                "event": "tui_command_stop",
                "status": "failed",
                "ok": false,
                "stop_reason": "final acceptance failed: package.json invalid",
            }),
        ];
        assert!(!super::host_write_refusal_in_events(
            &repair_existing,
            &root
        ));
    }

    #[test]
    fn issue1609_host_write_refusal_without_later_success_still_links_install_failure() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let events = vec![
            json!({"event": "tui_command_start"}),
            json!({
                "event": "host_write_suppressed",
                "operation": "install",
                "path": "node_modules",
                "trigger": "dependency_setup",
                "allow_scope": "read",
            }),
            json!({
                "event": "tui_command_stop",
                "status": "failed",
                "ok": false,
                "stop_reason": "dependency_setup_blocked: host write refused by --allow read: write is not granted",
            }),
        ];
        assert!(super::host_write_refusal_in_events(&events, &root));
    }

    #[derive(Clone)]
    struct Issue1609PlanRunPlanner;

    impl ChatClient for Issue1609PlanRunPlanner {
        fn label(&self) -> &str {
            "issue1609-plan-run-planner"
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
            _messages: &[ConversationMessage],
            _tools: &[ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            let plan = json!({
                "goal": "Scaffold a Python CLI",
                "steps": [{
                    "id": "scaffold",
                    "kind": "setup",
                    "expected_result": "pass",
                    "instruction": "Create pyproject.toml and src/app/main.py for a Python CLI",
                    "expected_paths": ["pyproject.toml", "src/app/main.py"],
                    "verify": [],
                }],
            });
            Ok(AssistantReply::text(plan.to_string()))
        }
    }

    #[derive(Clone)]
    struct Issue1609NoWriteExecutor;

    impl ChatClient for Issue1609NoWriteExecutor {
        fn label(&self) -> &str {
            "issue1609-no-write-executor"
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
            _messages: &[ConversationMessage],
            _tools: &[ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            Ok(AssistantReply::text(
                "I cannot create files while writes are refused.",
            ))
        }
    }

    #[test]
    fn issue1609_directive_continuation_reemits_refusal_and_recommends_scope() {
        use crate::tools::allow_policy::{AllowTarget, install};
        use crate::tools::host_write::{TestEventsGuard, reset_for_tests};

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let mut config = test_config(&root);
        config.profile = "python-cli".to_string();
        config.profile_explicit = true;
        config.max_iterations = 1;
        config.offline = true;
        let events_path = config.eval_events_path.clone().unwrap();
        let _events = TestEventsGuard::enter(&events_path);
        reset_for_tests();
        let plans = root.join(".commandagent/plans");
        std::fs::create_dir_all(&plans).unwrap();
        std::fs::write(
            plans.join("recovery.yaml"),
            "goal: \"repair the Python CLI\"\nprofile: \"python-cli\"\nstyle: \"default\"\nintent: \"recover\"\nphases:\n  - id: \"repair\"\n    prompt: \"repair the failing run\"\n  - id: \"verify\"\n    prompt: \"verify the repair\"\n",
        )
        .unwrap();
        let context = super::super::pack_selection::ReplPackContext::from_config(&config);
        let _startup = install(false, &[AllowTarget::Read]);
        let mut shell = BoundaryShell::new(
            config.state_dir.join("boundary-confirmations"),
            Some(events_path.clone()),
        )
        .with_workspace_root(root.clone());
        let identity = shell
            .begin_gate_one(
                python_cli_directive_proposal(),
                "Create a small Python CLI",
                &root,
                pins_for(&config),
                PackSelection::None,
            )
            .unwrap()
            .clone();
        let mut dispatch_config = config.clone();
        super::super::apply_confirmed_identity(&mut dispatch_config, &identity);
        let mut planner = Issue1609PlanRunPlanner;
        let mut execution = Issue1609NoWriteExecutor;
        let command = "/plan-run Create a small Python CLI";

        let refused = |planner: &mut Issue1609PlanRunPlanner,
                       execution: &mut Issue1609NoWriteExecutor| {
            super::super::with_confirmed_pack_in(&context, &dispatch_config, &identity, || {
                crate::tui::slash::handle_command(
                    command,
                    &dispatch_config,
                    planner,
                    execution,
                    &crate::tui::NOOP_UI,
                )
            })
        };
        let pyproject_suppression_count = || {
            std::fs::read_to_string(&events_path)
                .unwrap_or_default()
                .lines()
                .filter(|line| {
                    line.contains(r#""event":"host_write_suppressed""#)
                        && line.contains(r#""path":"pyproject.toml""#)
                })
                .count()
        };

        assert!(refused(&mut planner, &mut execution).is_err());
        assert_eq!(pyproject_suppression_count(), 1);
        assert!(!root.join("pyproject.toml").exists());
        assert!(!root.join("src/app/main.py").exists());
        assert!(
            super::approval_refusal_after_dispatch(Some(&events_path)),
            "round 1 missing-path refusal must recommend approval_required"
        );

        let card = identity.card_hash().unwrap();
        shell.confirm(&card).unwrap();
        shell.dispatch(|_| Ok("failed".to_string())).unwrap();
        crate::eval_events::emit(
            Some(&events_path),
            json!({
                "event": "tui_command_stop",
                "ok": false,
                "status": "failed",
                "profile": "python-cli",
                "effective_profile": "python-cli",
                "stop_reason": "failed",
                "recovery_ultra_plan_path": ".commandagent/plans/recovery.yaml",
            }),
        );
        shell
            .present_terminal(
                "# sheet\n\n## 5. Stop reason\nfailed".to_string(),
                false,
                Some("failed".to_string()),
            )
            .unwrap();
        let target_run_id = super::super::boundary_run_id(Some(&events_path)).unwrap();
        let directive = shell
            .begin_directive("Repair the Python CLI", &target_run_id, 1)
            .unwrap()
            .clone();
        shell.confirm_directive(directive.hash()).unwrap();
        let continuation = shell
            .prepare_confirmed_continuation(&root, &events_path, &identity, &directive)
            .unwrap();
        let result =
            shell.dispatch_directive(&continuation, || refused(&mut planner, &mut execution));
        assert!(result.is_err(), "continuation must fail: {result:?}");
        assert_eq!(
            pyproject_suppression_count(),
            2,
            "directive continuation on the same stream must emit its own suppression event"
        );
        assert!(!root.join("pyproject.toml").exists());
        assert!(!root.join("src/app/main.py").exists());
        assert!(
            super::approval_refusal_after_dispatch(Some(&events_path)),
            "continuation missing-path refusal must recommend approval_required"
        );

        let terminal = crate::tui::boundary_shell::acceptance::TerminalPresentation::new(
            identity.card_hash().unwrap(),
            "# D-3c acceptance sheet\n\n## 2. Terminal projection\n\n- Status: failed\n\n## 5. Stop reason\n\nfailed"
                .to_string(),
            false,
            Some("failed".to_string()),
        )
        .unwrap();
        let rendered = super::super::render_terminal(&identity, &terminal, &context, true).unwrap();
        let action_line = rendered
            .lines()
            .find(|line| line.starts_with("- approval_required:"))
            .unwrap_or_else(|| panic!("missing approval_required line:\n{rendered}"));
        assert!(action_line.contains("read"), "{action_line}");
        assert!(action_line.contains("--allow"), "{action_line}");
    }

    #[test]
    fn issue1609_confirmed_read_only_dispatch_leaves_no_writes_and_recommends_scope() {
        use crate::tools::allow_policy::{AllowTarget, install};
        use crate::tools::host_write::{TestEventsGuard, reset_for_tests};

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let mut config = test_config(&root);
        config.profile = "python-cli".to_string();
        config.profile_explicit = true;
        config.max_iterations = 1;
        config.offline = true;
        let events_path = config.eval_events_path.clone().unwrap();
        let _events = TestEventsGuard::enter(&events_path);
        reset_for_tests();
        let context = super::super::pack_selection::ReplPackContext::from_config(&config);
        let (_shell, identity) = generic_shell(&config);
        let _startup = install(false, &[AllowTarget::Read]);
        let mut planner = Issue1609PlanRunPlanner;
        let mut execution = Issue1609NoWriteExecutor;
        let terminal = crate::tui::boundary_shell::acceptance::TerminalPresentation::new(
            identity.card_hash().unwrap(),
            "# D-3c acceptance sheet\n\n## 2. Terminal projection\n\n- Status: failed\n\n## 5. Stop reason\n\nfailed"
                .to_string(),
            false,
            Some("failed".to_string()),
        )
        .unwrap();

        // A continuation reuses the same event stream as a new dispatch; its
        // refusal event must be emitted again and still link to approval_required.
        for round in 1..=2 {
            let result = super::super::with_confirmed_pack_in(&context, &config, &identity, || {
                crate::tui::slash::handle_command(
                    "/plan-run Create a small Python CLI",
                    &config,
                    &mut planner,
                    &mut execution,
                    &crate::tui::NOOP_UI,
                )
            });
            assert!(result.is_err(), "read-only dispatch must fail: {result:?}");
            assert!(
                !root.join("pyproject.toml").exists(),
                "confirmed read-only dispatch scaffolded pyproject.toml"
            );
            assert!(!root.join("src/app/main.py").exists());
            let events_text = std::fs::read_to_string(&events_path).unwrap_or_default();
            let pyproject_suppression_count = events_text
                .lines()
                .filter(|line| {
                    line.contains(r#""event":"host_write_suppressed""#)
                        && line.contains(r#""path":"pyproject.toml""#)
                })
                .count();
            assert_eq!(
                pyproject_suppression_count, round,
                "round {round} must emit its own host_write_suppressed event:\n{events_text}"
            );
            assert!(
                events_text.contains(r#""path":"pyproject.toml""#),
                "{events_text}"
            );
            assert!(
                super::approval_refusal_after_dispatch(Some(&events_path)),
                "round {round} missing-path refusal must recommend approval_required:\n{events_text}"
            );

            let rendered =
                super::super::render_terminal(&identity, &terminal, &context, true).unwrap();
            let action_line = rendered
                .lines()
                .find(|line| line.starts_with("- approval_required:"))
                .unwrap_or_else(|| panic!("missing approval_required line:\n{rendered}"));
            assert!(action_line.contains("read"), "{action_line}");
            assert!(action_line.contains("--allow"), "{action_line}");
            assert!(
                rendered.contains("approval_required: available"),
                "{rendered}"
            );
            assert!(!rendered.contains("elevated_model"), "{rendered}");
        }
        assert!(super::approval_required_reason().contains("--allow"));
    }
}
