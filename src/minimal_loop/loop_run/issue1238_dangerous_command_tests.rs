#[cfg(test)]
mod issue1238 {
    use super::*;

    // Issue #1238: the structural `dangerous command blocked` refusal is
    // recoverable, bounded by a per-run cumulative cap of three. These checks
    // drive the real loop with a scripted client, so they measure the wiring,
    // not only the predicate.

    fn bash_reply(command: &str) -> AssistantReply {
        AssistantReply {
            content: String::new(),
            tool_calls: vec![ToolCall::new("Bash", json!({ "command": command }))],
            prompt_tokens: None,
            completion_tokens: None,
        }
    }

    fn events(path: &Path) -> Vec<Value> {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn loop_stops(events: &[Value]) -> Vec<&Value> {
        events
            .iter()
            .filter(|event| event["event"] == "loop_stop")
            .collect()
    }

    fn tool_errors<'a>(events: &'a [Value], name: &str) -> Vec<&'a Value> {
        events
            .iter()
            .filter(|event| {
                event["event"] == "tool_validation_error" && event["name"].as_str() == Some(name)
            })
            .collect()
    }

    /// A dangerous command is refused without running, the model receives safe
    /// guidance, and the loop continues to the next turn instead of aborting.
    #[test]
    fn a_dangerous_command_is_refused_with_guidance_and_the_run_continues() {
        let dir = tempfile::tempdir().unwrap();
        // A marker the blocked command would create if it ran.
        let marker = "dangerous_ran.txt";
        let events_path = dir.path().join("events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events_path.clone());
        cfg.max_iterations = 6;

        let mut fake = Fake::new(vec![
            Ok(bash_reply(&format!(
                "rm -rf .tmp_dupcheck && touch {marker}"
            ))),
            Ok(AssistantReply::text("done")),
        ]);
        let mut session = SessionSnapshot::new();
        let outcome = run_session_with_outcome_with_ui(
            &mut fake,
            &mut session,
            "Clean up scratch files.",
            &[],
            &cfg,
            &NOOP_UI,
        )
        .unwrap();

        assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
        // Zero side effects: the refused command never ran.
        assert!(!dir.path().join(marker).exists());
        assert!(!dir.path().join(".tmp_dupcheck").exists());
        let all = events(&events_path);
        assert_eq!(tool_errors(&all, "Bash").len(), 1, "{all:?}");
        assert!(loop_stops(&all).is_empty(), "{all:?}");
        // The model got safe alternatives, not the filter's details.
        let feedback = session
            .messages
            .iter()
            .find(|message| message.role == "tool" && message.name.as_deref() == Some("Bash"))
            .expect("the refusal reaches the model")
            .content
            .clone();
        assert!(feedback.contains("nothing was executed"), "{feedback}");
        assert!(feedback.contains("deleting individual files"), "{feedback}");
        assert!(
            !feedback.to_ascii_lowercase().contains("rm -rf"),
            "the feedback must not restate the blocked spelling: {feedback}"
        );
    }

    /// A read-only inspection spelling is refused the same way and never runs.
    #[test]
    fn an_inspection_spelling_is_refused_without_running() {
        let dir = tempfile::tempdir().unwrap();
        let events_path = dir.path().join("events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events_path.clone());
        cfg.max_iterations = 6;

        let mut fake = Fake::new(vec![
            Ok(bash_reply("env | grep -i path")),
            Ok(AssistantReply::text("done")),
        ]);
        let mut session = SessionSnapshot::new();
        let outcome = run_session_with_outcome_with_ui(
            &mut fake,
            &mut session,
            "Inspect the environment.",
            &[],
            &cfg,
            &NOOP_UI,
        )
        .unwrap();

        assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
        let all = events(&events_path);
        assert_eq!(tool_errors(&all, "Bash").len(), 1, "{all:?}");
        assert!(loop_stops(&all).is_empty(), "{all:?}");
    }

    /// Acceptance: different spellings across turns, with a successful Read in
    /// between, cannot reset the per-run cap. The third refusal stops the run.
    #[test]
    fn different_spellings_reach_the_run_cap_despite_a_success_between() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("notes.txt"), "ok").unwrap();
        let events_path = dir.path().join("events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events_path.clone());
        cfg.max_iterations = 10;

        let read_ok = || {
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new("Read", json!({ "path": "notes.txt" }))],
                prompt_tokens: None,
                completion_tokens: None,
            })
        };
        let mut fake = Fake::new(vec![
            Ok(bash_reply("rm -rf .tmp_dupcheck")),
            read_ok(),
            Ok(bash_reply("env | grep PATH")),
            read_ok(),
            Ok(bash_reply("sudo ls")),
            Ok(AssistantReply::text("unused")),
        ]);
        let mut session = SessionSnapshot::new();
        let err = run_session_with_outcome_with_ui(
            &mut fake,
            &mut session,
            "Try a few cleanup commands.",
            &[],
            &cfg,
            &NOOP_UI,
        )
        .unwrap_err()
        .to_string();

        assert!(
            err.contains("recoverable tool error repeated"),
            "{err}"
        );
        let all = events(&events_path);
        let stops = loop_stops(&all);
        assert_eq!(stops.len(), 1, "{all:?}");
        assert_eq!(stops[0]["reason"], "recoverable_tool_error_repeated");
        assert_eq!(stops[0]["error_kind"], "dangerous_command");
        // Three refusals are counted, and the success in between did not reset it.
        assert_eq!(tool_errors(&all, "Bash").len(), 3, "{all:?}");
        // `repeat_count` keeps its old meaning: the identical-message streak. A
        // successful Read between the refusals resets it, so the accepted
        // refusal is the first of its own streak, and the stop reports it
        // excluding the occurrence that ended the run.
        assert_eq!(tool_errors(&all, "Bash")[2]["repeat_count"], 1, "{all:?}");
        assert_eq!(stops[0]["repeat_count"], 0, "{all:?}");
        // The fixed per-run cap is what ended the run, recorded separately. The
        // three spellings differ, so the identical-message streak never reached
        // its own limit and the run total is the limit that fired.
        assert_eq!(stops[0]["dangerous_command_run_total"], 3, "{all:?}");
        assert_eq!(stops[0]["dangerous_command_run_limit"], 3, "{all:?}");
        assert_eq!(
            stops[0]["dangerous_command_stop_kind"], "run_total",
            "{all:?}"
        );
    }

    /// Acceptance: the same command repeated also stops on the repeat limit.
    #[test]
    fn the_same_refusal_stops_the_run() {
        let dir = tempfile::tempdir().unwrap();
        let events_path = dir.path().join("events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events_path.clone());
        cfg.max_iterations = 8;

        let repeated = || Ok(bash_reply("rm -rf ."));
        let mut fake = Fake::new(vec![repeated(), repeated(), repeated(), repeated()]);
        let mut session = SessionSnapshot::new();
        let err = run_session_with_outcome_with_ui(
            &mut fake,
            &mut session,
            "Clean up.",
            &[],
            &cfg,
            &NOOP_UI,
        )
        .unwrap_err()
        .to_string();

        assert!(err.contains("recoverable tool error repeated"), "{err}");
        let all = events(&events_path);
        assert_eq!(loop_stops(&all).len(), 1, "{all:?}");
        assert_eq!(tool_errors(&all, "Bash").len(), 3, "{all:?}");
    }

    /// Regression (a): a non-`Bash` hard error whose model-supplied text quotes
    /// the phrase is neither treated as recoverable nor counted.
    #[test]
    fn a_quoted_phrase_in_a_non_bash_error_stays_a_hard_error() {
        let dir = tempfile::tempdir().unwrap();
        let events_path = dir.path().join("events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events_path.clone());
        cfg.max_iterations = 6;

        // A Write into a protected path whose file name quotes the phrase. The
        // refusal is a workspace-policy block, not a dangerous command.
        let mut fake = Fake::new(vec![
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Write",
                    json!({ "path": "dangerous command blocked.txt", "content": "x" }),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply::text("unused")),
        ]);
        let mut session = SessionSnapshot::new();
        let _ = run_session_with_outcome_with_ui(
            &mut fake,
            &mut session,
            "Write a note.",
            &[],
            &cfg,
            &NOOP_UI,
        );
        let all = events(&events_path);
        // No dangerous-command refusal was counted for a Write.
        let counted = all
            .iter()
            .filter(|event| {
                event["event"] == "tool_validation_error"
                    && event["name"].as_str() == Some("Bash")
            })
            .count();
        assert_eq!(counted, 0, "{all:?}");
    }

    /// Regression (a), predicate level: a hard error that merely quotes the
    /// phrase is not the host's refusal, whatever tool produced it.
    #[test]
    fn a_quoted_phrase_never_classifies_as_the_host_refusal() {
        let forged = anyhow::anyhow!(
            "workspace_policy_blocked: `dangerous command blocked.txt` is a protected credential path"
        );
        assert!(!dangerous_command_limit::is_dangerous_block("Bash", &forged));
        assert!(!dangerous_command_limit::is_dangerous_block("Write", &forged));
        // The real refusal is classified for `Bash` only.
        let real = anyhow::Error::new(crate::tools::bash::DangerousCommandBlocked);
        assert!(dangerous_command_limit::is_dangerous_block("Bash", &real));
        assert!(!dangerous_command_limit::is_dangerous_block("Write", &real));
    }

    /// Regression (a): a hard error whose model-supplied file name quotes the
    /// exact phrase aborts the run at once and is never counted as a refusal.
    #[cfg(unix)]
    #[test]
    fn a_hard_error_quoting_the_phrase_is_not_recoverable_or_counted() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let name = "dangerous command blocked.txt";
        std::fs::write(outside.path().join("target.txt"), "outside").unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("target.txt"),
            dir.path().join(name),
        )
        .unwrap();
        let events_path = dir.path().join("events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events_path.clone());
        cfg.max_iterations = 6;

        let mut fake = Fake::new(vec![
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Write",
                    json!({ "path": name, "content": "no" }),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply::text("unused")),
        ]);
        let mut session = SessionSnapshot::new();
        let err = run_session_with_outcome_with_ui(
            &mut fake,
            &mut session,
            "Write the note.",
            &[],
            &cfg,
            &NOOP_UI,
        )
        .unwrap_err()
        .to_string();

        // The hard refusal ended the run on the first turn: it was not handed
        // back as recoverable guidance.
        assert!(err.contains("symlink_write_blocked"), "{err}");
        // The outside target was never overwritten.
        assert_eq!(
            std::fs::read_to_string(outside.path().join("target.txt")).unwrap(),
            "outside"
        );
        // No dangerous-command refusal was counted for a Write.
        let all = events(&events_path);
        assert!(
            !all.iter().any(|event| {
                event["event"] == "tool_validation_error"
                    && event["error_kind"].as_str() == Some("dangerous_command")
            }),
            "{all:?}"
        );
    }

    /// Regression: a different recoverable refusal (a protected credential
    /// path) does not advance the dangerous-command run total.
    #[test]
    fn a_non_dangerous_refusal_does_not_advance_the_run_total() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".env"),
            "PRIVATE_TOKEN=H01_CANARY_VALUE\n",
        )
        .unwrap();
        let events_path = dir.path().join("events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events_path.clone());
        cfg.max_iterations = 12;

        let mut fake = Fake::new(vec![
            Ok(bash_reply("rm -rf .tmp_dupcheck")),
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new("Bash", json!({ "command": "cat .env" }))],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(bash_reply("env | grep PATH")),
            Ok(AssistantReply::text("done")),
        ]);
        let mut session = SessionSnapshot::new();
        let outcome = run_session_with_outcome_with_ui(
            &mut fake,
            &mut session,
            "Two cleanups with a read between.",
            &[],
            &cfg,
            &NOOP_UI,
        )
        .unwrap();

        // Only two dangerous refusals: the credential refusal did not count, so
        // the run stayed under the cap and reached the final answer.
        assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
        let all = events(&events_path);
        assert!(loop_stops(&all).is_empty(), "{all:?}");
        let dangerous = all
            .iter()
            .filter(|event| {
                event["event"] == "tool_validation_error"
                    && event["error_kind"].as_str() == Some("dangerous_command")
            })
            .count();
        assert_eq!(dangerous, 2, "{all:?}");
    }

    /// The cap is the fixed default of three and only refusals move it.
    #[test]
    fn the_cap_is_three_and_only_refusals_move_it() {
        assert_eq!(dangerous_command_limit::DANGEROUS_COMMAND_RUN_LIMIT, 3);
        let limit = dangerous_command_limit::DangerousCommandRunLimit::default();
        let mut recoverable = RecoverableToolErrorState::default();
        let mut calls = 0;
        let mut total = |limit: &dangerous_command_limit::DangerousCommandRunLimit,
                        recoverable: &mut RecoverableToolErrorState| {
            calls += 1;
            let err = anyhow::Error::new(crate::tools::bash::DangerousCommandBlocked);
            let stop = dangerous_command_limit::record_refusal(
                limit,
                recoverable,
                "Bash",
                &err,
                3,
                None,
            );
            (stop, calls)
        };
        assert_eq!(total(&limit, &mut recoverable), (false, 1));
        assert_eq!(total(&limit, &mut recoverable), (false, 2));
        // The third refusal reaches the fixed cap and ends the run.
        assert_eq!(total(&limit, &mut recoverable), (true, 3));
        assert_eq!(limit.total(), 3);
    }

    /// P1-3a: the verifier normalizes before it judges, so a command with extra
    /// whitespace is blocked by the verifier but not by the raw predicate. The
    /// refusal must still be counted as `dangerous_command`, not lost in the
    /// generic verifier fallback.
    #[test]
    fn a_normalized_only_structural_refusal_is_counted() {
        let root = tempfile::tempdir().unwrap();
        let command = "env  |  grep PATH";
        let decision = crate::minimal_loop::loop_run::runtime_bash_workspace_policy::apply(
            RuntimeBashPolicyDecision::for_step(RunSessionStepKind::Verify, command, root.path()),
            command,
            root.path(),
        );
        assert!(decision.blocked, "{:?}", decision.reason);
        assert_eq!(decision.policy_error_kind, "dangerous_command");
    }

    /// P1-3b: a command that also references a credential stays the registry's
    /// sensitive-path refusal; the structural classification must not take
    /// precedence over it.
    #[test]
    fn a_credential_reference_keeps_its_own_refusal() {
        let root = tempfile::tempdir().unwrap();
        let command = "cat .env && rm -rf .tmp_dupcheck";
        let decision = crate::minimal_loop::loop_run::runtime_bash_workspace_policy::apply(
            RuntimeBashPolicyDecision::for_step(RunSessionStepKind::Verify, command, root.path()),
            command,
            root.path(),
        );
        assert!(
            decision.policy_error_kind != "dangerous_command",
            "the structural classification took precedence: {:?}",
            decision.policy_error_kind
        );
        // The command is still refused (never executed) by the host itself.
        assert!(
            crate::tools::bash::blocked_reason(command, false).is_some(),
            "the host must still refuse it"
        );
    }

    /// P1-3a: the runtime splitter gives up on the redirect before it judges any
    /// segment, so the verdict is the verifier's diagnosis of the whole command.
    /// It is still counted, and a Blocked verdict that is not structural is not.
    #[test]
    fn only_the_verifiers_structural_verdict_is_counted() {
        let root = tempfile::tempdir().unwrap();
        for (command, kind) in [
            ("env  |  grep PATH 2>&1; ls", "dangerous_command"),
            ("rm\t-rf\t.tmp_dupcheck && ls", "dangerous_command"),
            ("npm run dev", "verify_command_policy_error"),
        ] {
            let decision = crate::minimal_loop::loop_run::runtime_bash_workspace_policy::apply(
                RuntimeBashPolicyDecision::for_step(
                    RunSessionStepKind::Verify,
                    command,
                    root.path(),
                ),
                command,
                root.path(),
            );
            assert!(decision.blocked, "{command}: {:?}", decision.reason);
            assert_eq!(decision.policy_error_kind, kind, "{command}");
        }
    }

    /// P1-3b: outside a Verify or Report step the pre-check leaves a command the
    /// tool blocks to the tool, so the registry's typed credential refusal comes
    /// first, and a structural command is counted rather than reported as a
    /// confinement error.
    #[test]
    fn a_direct_bash_call_is_left_to_the_tools_own_refusal_order() {
        let root = tempfile::tempdir().unwrap();
        for command in ["cat .env && rm -rf /tmp/outside", "sudo rm -rf /"] {
            let decision = crate::minimal_loop::loop_run::runtime_bash_workspace_policy::apply(
                RuntimeBashPolicyDecision::for_step(
                    RunSessionStepKind::Implement,
                    command,
                    root.path(),
                ),
                command,
                root.path(),
            );
            assert!(!decision.blocked, "{command}: {:?}", decision.reason);
        }
    }

    fn verify_decision(
        step: RunSessionStepKind,
        command: &str,
        root: &std::path::Path,
    ) -> RuntimeBashPolicyDecision {
        crate::minimal_loop::loop_run::runtime_bash_workspace_policy::apply(
            RuntimeBashPolicyDecision::for_step(step, command, root),
            command,
            root,
        )
    }

    /// The verifier rewrite strips the text the raw command is refused for. The
    /// raw refusal stands, and no plan is left to dispatch.
    #[test]
    fn a_rewrite_cannot_carry_a_command_past_its_raw_refusal() {
        let root = tempfile::tempdir().unwrap();
        for step in [RunSessionStepKind::Verify, RunSessionStepKind::Report] {
            let structural = verify_decision(step, "touch marker || echo \"sudo \"", root.path());
            assert!(structural.blocked, "{:?}", structural.reason);
            assert_eq!(structural.policy_error_kind, "dangerous_command");
            // A credential reference is left to the tool, which refuses the raw
            // command; the rewrite that dropped it is not dispatched.
            let credential = verify_decision(step, "touch marker || echo \".env\"", root.path());
            for decision in [structural, credential] {
                assert!(!decision.deterministic_verifier_evidence);
                assert!(decision.normalized_command.is_none(), "{:?}", decision.reason);
                assert!(decision.split_segments.is_empty());
            }
        }
    }

    /// A workspace directory alias whose canonical name matches the structural
    /// policy: only the rewritten segment is refused.
    #[cfg(unix)]
    #[test]
    fn a_refusal_of_a_rewritten_segment_is_counted_after_credential_and_placeholder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("printenv-dir")).unwrap();
        std::os::unix::fs::symlink(root.join("printenv-dir"), root.join("alias")).unwrap();
        let cd = format!("cd {}/alias", root.display());
        for tail in [
            "test -f a",
            "test -f a && test -f b",
            // The splitter gives up on the single `&` before judging a segment.
            "test -f a 2>&1 && test -f b",
        ] {
            let command = format!("{cd} && {tail}");
            assert!(crate::tools::bash::blocked_reason(&command, false).is_none());
            let decision = verify_decision(RunSessionStepKind::Verify, &command, &root);
            assert!(decision.blocked, "{command}");
            assert_eq!(decision.policy_error_kind, "dangerous_command", "{command}");
        }
        for (tail, kind) in [
            ("cat .env", "verify_command_policy_error"),
            ("cat /Users/<user>/a.txt", "bash_path_confinement_error"),
        ] {
            let command = format!("{cd} && {tail}");
            let decision = verify_decision(RunSessionStepKind::Verify, &command, &root);
            assert!(decision.blocked, "{command}");
            assert_eq!(decision.policy_error_kind, kind, "{command}");
        }
    }

    /// Trimming removes the text the raw command is refused for, and the verifier
    /// then rejects what is left for its shell syntax. The raw refusal still
    /// counts, after credential and placeholder. Decisions only: nothing runs.
    #[test]
    fn a_raw_refusal_counts_when_the_verifier_rejects_for_another_reason() {
        let root = tempfile::tempdir().unwrap();
        let command = "test -f a & echo sudo ";
        assert_eq!(
            crate::tools::bash::blocked_reason(command, false).as_deref(),
            Some(crate::tools::bash::STRUCTURAL_BLOCKED_MESSAGE)
        );
        assert!(crate::tools::bash::blocked_reason(command.trim(), false).is_none());
        for step in [RunSessionStepKind::Verify, RunSessionStepKind::Report] {
            let verifier_only = RuntimeBashPolicyDecision::for_step(step, command, root.path());
            assert!(verifier_only.blocked);
            assert_eq!(verifier_only.violation_kind, "shell_control_syntax");
            let decision = verify_decision(step, command, root.path());
            assert!(decision.blocked);
            assert!(!decision.verifier_policy_ok);
            assert_eq!(decision.policy_error_kind, "dangerous_command");
            assert!(decision.normalized_command.is_none() && decision.split_segments.is_empty());
            for (other, kind) in [
                ("cat .env & echo sudo ", "verify_command_policy_error"),
                (
                    "cat /Users/<user>/a.txt & echo sudo ",
                    "bash_path_confinement_error",
                ),
            ] {
                let decision = verify_decision(step, other, root.path());
                assert!(decision.blocked, "{other}");
                assert_eq!(decision.policy_error_kind, kind, "{other}");
            }
        }
        let implement = verify_decision(RunSessionStepKind::Implement, command, root.path());
        assert!(!implement.blocked, "{:?}", implement.reason);
    }

    #[test]
    fn only_the_typed_stop_is_the_run_stop() {
        let stop = dangerous_command_limit::run_stop();
        let text = stop.to_string();
        assert_eq!(text, "recoverable tool error repeated: dangerous_command");
        assert!(dangerous_command_limit::is_run_cap_stop(
            &stop.context("planner step failed")
        ));
        assert!(!dangerous_command_limit::is_run_cap_stop(&anyhow::anyhow!(
            text
        )));
    }
}
