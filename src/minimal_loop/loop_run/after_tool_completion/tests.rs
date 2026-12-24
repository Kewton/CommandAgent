use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::super::{
    RunSessionOptions, RunSessionScope, RunSessionStepKind, RunStopReason,
    run_session_with_outcome_with_options,
};
use super::{
    after_tool_stop_allowed, changed, looks_like_action_prompt, path_counts_as_change,
    required_paths_satisfied_after_tool, stop,
};
use crate::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use crate::providers::{AssistantReply, ChatClient};
use crate::state::{ConversationMessage, SessionSnapshot, ToolCall};
use crate::tools::registry::ToolSpec;
use crate::tui::NOOP_UI;

const STEP_KINDS: [RunSessionStepKind; 6] = [
    RunSessionStepKind::Inspect,
    RunSessionStepKind::Setup,
    RunSessionStepKind::Implement,
    RunSessionStepKind::Verify,
    RunSessionStepKind::Report,
    RunSessionStepKind::Unknown,
];

fn paths(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| item.to_string()).collect()
}

fn paths_change(root: &Path, items: &[&str]) -> bool {
    items.iter().any(|item| path_counts_as_change(root, item))
}

/// The decision the loop takes after a tool batch: the paths are satisfied
/// and the stop is allowed.
fn ends_after_tool(
    root: &Path,
    options: &RunSessionOptions,
    required: &[String],
    initially_missing: &[String],
    progress_seen: bool,
    edit_or_change_seen: bool,
) -> bool {
    required_paths_satisfied_after_tool(root, required, initially_missing, progress_seen)
        && after_tool_stop_allowed(options, edit_or_change_seen)
}

#[test]
fn direct_prompt_does_not_end_after_tool_for_preexisting_or_created_paths() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("dates.py"), "broken\n").unwrap();
    std::fs::write(dir.path().join("created.md"), "new\n").unwrap();
    let direct = RunSessionOptions::default();
    assert_eq!(direct.scope, RunSessionScope::MinimalLoop);
    assert_eq!(direct.step_kind, None);
    assert!(!after_tool_stop_allowed(&direct, false));
    assert!(!after_tool_stop_allowed(&direct, true));
    // (required, initially missing, progress seen, paths satisfied)
    let table: [(&[&str], &[&str], bool, bool); 8] = [
        // Every required path existed at the start (Issue #913).
        (&["dates.py"], &[], true, true),
        (&["dates.py"], &[], false, false),
        // A path missing at the start and present now, alone or next to a
        // path that already existed, with or without progress (Issue #921):
        // the paths are satisfied, but a direct prompt does not stop on that.
        (&["created.md"], &["created.md"], false, true),
        (&["created.md"], &["created.md"], true, true),
        (&["dates.py", "created.md"], &["created.md"], false, true),
        (&["dates.py", "created.md"], &["created.md"], true, true),
        // No required paths, or a path still missing: never satisfied.
        (&[], &[], true, false),
        (&["dates.py", "absent.py"], &["absent.py"], true, false),
    ];
    for (required, initially_missing, progress, satisfied) in table {
        let required = paths(required);
        let initially_missing = paths(initially_missing);
        assert_eq!(
            required_paths_satisfied_after_tool(
                dir.path(),
                &required,
                &initially_missing,
                progress
            ),
            satisfied,
            "{required:?} {initially_missing:?} progress={progress}"
        );
        for edited in [false, true] {
            assert!(
                !ends_after_tool(
                    dir.path(),
                    &direct,
                    &required,
                    &initially_missing,
                    progress,
                    edited
                ),
                "{required:?} {initially_missing:?} progress={progress} edited={edited}"
            );
        }
    }
}

#[test]
fn plan_steps_keep_the_after_tool_stop_for_preexisting_paths() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("dates.py"), "broken\n").unwrap();
    std::fs::write(dir.path().join("created.md"), "new\n").unwrap();
    let required = paths(&["dates.py"]);
    let created = paths(&["dates.py", "created.md"]);
    for kind in STEP_KINDS {
        for options in [
            RunSessionOptions::plan_step(kind),
            RunSessionOptions {
                scope: RunSessionScope::MinimalLoop,
                ..RunSessionOptions::plan_step(kind)
            },
            RunSessionOptions {
                step_kind: None,
                ..RunSessionOptions::plan_step(kind)
            },
        ] {
            for edited in [false, true] {
                assert!(
                    ends_after_tool(dir.path(), &options, &required, &[], true, edited),
                    "{kind:?} {:?} {:?} edited={edited}",
                    options.scope,
                    options.step_kind
                );
                // A plan step that created a missing path keeps the stop too.
                assert!(
                    ends_after_tool(
                        dir.path(),
                        &options,
                        &created,
                        &paths(&["created.md"]),
                        false,
                        edited
                    ),
                    "{kind:?} {:?} {:?} edited={edited}",
                    options.scope,
                    options.step_kind
                );
            }
        }
    }
    let final_repair = RunSessionOptions::final_acceptance_repair();
    assert!(!ends_after_tool(
        dir.path(),
        &final_repair,
        &required,
        &[],
        true,
        false
    ));
    assert!(ends_after_tool(
        dir.path(),
        &final_repair,
        &required,
        &[],
        true,
        true
    ));
}

#[test]
fn stop_emits_the_unchanged_event_only_when_allowed() {
    let dir = tempfile::tempdir().unwrap();
    let events = dir.path().join("events.jsonl");
    let required = paths(&["dates.py", "tests/test_dates.py"]);
    let direct = RunSessionOptions::default();
    // A direct prompt emits nothing, whether the paths existed or were created.
    assert!(stop(Some(&events), &direct, &required, false).is_none());
    assert!(stop(Some(&events), &direct, &required, true).is_none());
    assert!(!events.exists());

    let implement = RunSessionOptions::plan_step(RunSessionStepKind::Implement);
    let outcome = stop(Some(&events), &implement, &required, false)
        .unwrap()
        .into_outcome(paths(&["dates.py"]), 3, 2, 0, None, None);
    assert_eq!(
        outcome.final_text,
        "required artifacts satisfied: dates.py, tests/test_dates.py"
    );
    assert_eq!(
        outcome.stop_reason,
        RunStopReason::RequiredArtifactsSatisfiedAfterTool
    );
    assert_eq!(outcome.changed_paths, paths(&["dates.py"]));
    assert_eq!((outcome.iterations, outcome.tool_calls), (3, 2));
    let lines = std::fs::read_to_string(&events).unwrap();
    let values = lines
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(values.len(), 1);
    assert_eq!(values[0]["event"], "loop_stop");
    assert_eq!(
        values[0]["reason"],
        "required_artifacts_satisfied_after_tool"
    );
    assert_eq!(values[0]["required_paths"], json!(required));

    assert!(stop(None, &implement, &required, false).is_some());
}

#[test]
fn final_acceptance_repair_without_edit_does_not_emit_the_stop() {
    let dir = tempfile::tempdir().unwrap();
    let events = dir.path().join("events.jsonl");
    let required = paths(&["pyproject.toml", "src/app/main.py"]);
    let final_repair = RunSessionOptions::final_acceptance_repair();

    assert!(
        stop(
            Some(&events),
            &final_repair,
            &required,
            paths_change(dir.path(), &[])
        )
        .is_none()
    );
    assert!(!events.exists());
    assert!(
        stop(
            Some(&events),
            &final_repair,
            &required,
            paths_change(
                dir.path(),
                &[
                    "src/__pycache__/main.cpython-312.pyc",
                    ".next/cache/webpack.pack",
                    "node_modules/pkg/index.js"
                ]
            )
        )
        .is_none()
    );
    assert!(!events.exists());

    let outcome = stop(
        Some(&events),
        &final_repair,
        &required,
        paths_change(dir.path(), &["src/app/main.py"]),
    )
    .unwrap()
    .into_outcome(paths(&["src/app/main.py"]), 2, 2, 0, None, None);
    assert_eq!(
        outcome.stop_reason,
        RunStopReason::RequiredArtifactsSatisfiedAfterTool
    );
    let lines = std::fs::read_to_string(&events).unwrap();
    assert!(lines.contains("\"reason\":\"required_artifacts_satisfied_after_tool\""));
}

#[test]
fn bound_target_change_counts_and_byproduct_change_does_not() {
    let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("bound.txt"), "before\n").unwrap();
    let carryover = crate::minimal_loop::stagnation_carryover::EscalationCarryoverHandle::new();
    carryover.bind_repair_targets(&["bound.txt".to_string()]);
    let probe = carryover.clone();
    let options = crate::minimal_loop::stagnation_carryover::attach_to_options(
        RunSessionOptions::final_acceptance_repair(),
        carryover,
    );
    let cfg = config(dir.path());
    let completion = super::super::implementation_completion::ImplementationCompletion::capture(
        &cfg,
        &options,
        &[],
    );

    assert!(
        completion.feedback(&cfg, &options, false).is_some(),
        "the bound target starts unchanged and held"
    );
    assert!(!changed(&[], &cfg, &completion));
    assert!(!changed(
        &["src/__pycache__/main.cpython-312.pyc".to_string()],
        &cfg,
        &completion
    ));
    assert!(
        probe.take_repair_targets().is_none(),
        "capture consumed the binding once and did not take and rebound it"
    );

    std::fs::write(dir.path().join("bound.txt"), "after\n").unwrap();
    assert!(
        changed(&[], &cfg, &completion),
        "a bound target raw-byte change is a real change"
    );
}

#[test]
fn unbindable_bound_target_is_not_a_change() {
    let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("bound.txt"), "before\n").unwrap();
    let carryover = crate::minimal_loop::stagnation_carryover::EscalationCarryoverHandle::new();
    let targets = (0..130)
        .map(|index| format!("bound-{index}.txt"))
        .collect::<Vec<_>>();
    carryover.bind_repair_targets(&targets);
    let options = crate::minimal_loop::stagnation_carryover::attach_to_options(
        RunSessionOptions::final_acceptance_repair(),
        carryover,
    );
    let cfg = config(dir.path());
    let completion = super::super::implementation_completion::ImplementationCompletion::capture(
        &cfg,
        &options,
        &[],
    );

    assert!(!changed(&[], &cfg, &completion));
}

#[test]
fn implementation_completion_reads_bound_targets_without_take_or_rebind() {
    let source = include_str!("../implementation_completion.rs");
    assert!(
        !source.contains("take_repair_targets"),
        "ImplementationCompletion must not take shared repair targets"
    );
    assert!(
        !source.contains("bind_repair_targets"),
        "ImplementationCompletion must not rebind shared repair targets"
    );
}

#[test]
fn path_rule_matches_workspace_progress_by_products() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for by_product in [
        "src/__pycache__/main.cpython-312.pyc",
        "src/app/main.pyc",
        "src/app/main.pyo",
        ".next/cache/webpack.pack",
        "node_modules/pkg/index.js",
        ".venv/bin/python",
        "venv/bin/python",
        "target/debug/app",
        "coverage/lcov.info",
        ".cache/tool",
        ".pytest_cache/v/cache",
        ".commandagent/evidence/python-cli-behavior.json",
        ".commandagent-eval-x/state.json",
        ".anvil/run.json",
    ] {
        assert!(
            !path_counts_as_change(root, by_product),
            "by-product counted: {by_product}"
        );
    }
    for source in [
        "src/app/main.py",
        "src/lib/store.ts",
        "pyproject.toml",
        "tests/smoke_check.py",
        "src/helper.py",
        "dist/bundle.js",
        "build/out.js",
        "out/result.txt",
        "src/build/main.py",
    ] {
        assert!(
            path_counts_as_change(root, source),
            "source ignored: {source}"
        );
    }
    assert!(!paths_change(root, &[]));
}

#[test]
fn ordinary_file_named_venv_counts_but_file_under_venv_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/venv"), "ordinary file\n").unwrap();
    std::fs::create_dir_all(root.join("pkg/venv")).unwrap();
    std::fs::write(root.join("pkg/venv/main.py"), "x = 1\n").unwrap();

    assert!(path_counts_as_change(root, "src/venv"));
    assert!(!path_counts_as_change(root, "pkg/venv/main.py"));
    assert!(!path_counts_as_change(root, "pkg/venv"));
}

#[test]
fn intermediate_symlink_drives_the_same_path_decision() {
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("pkg/venv")).unwrap();
        std::fs::write(root.join("pkg/venv/main.py"), "x = 1\n").unwrap();
        symlink(root.join("pkg"), root.join("alias")).unwrap();

        assert!(
            path_counts_as_change(root, "alias/venv"),
            "an intermediate symlink stops the walk before the final directory name is checked"
        );
        assert!(!path_counts_as_change(root, "alias/venv/main.py"));
        assert!(!path_counts_as_change(root, "pkg/venv/main.py"));
    }
}

const REPAIR_REQUESTS: [&str; 14] = [
    "dates.py を直して",
    "dates.py を直してください",
    "dates.py を修正して",
    "dates.py のバグを直す",
    "fix dates.py",
    "repair dates.py",
    "dates.py を直してから説明して",
    "バグを直す",
    "dates.py を書き直して",
    "dates.py を作り直して",
    "dates.py の日付の順を直すこと。",
    "Repair dates.py.",
    "Please repair it.",
    "repair the parser",
];

const READ_ONLY_REQUESTS: [&str; 17] = [
    "直すのではなく、説明だけして",
    "dates.py は直してほしくない",
    "dates.py を直してもらう必要はない",
    "dates.py を直す方法を教えて",
    "dates.py の直すべき点を挙げて",
    "Please do not try to repair dates.py; only explain it.",
    "never attempt to repair it",
    "`repair_notes.md` を読んで説明して",
    "Explain correctness of dates.py.",
    "Explain unresolved items in dates.py.",
    "dates.py の見直し結果を説明して",
    "Do not repair dates.py; only explain it.",
    "dates.py の中身を説明して",
    "dates.py を見直して説明して",
    "dates.py は直すな。説明だけして",
    "Explain what \"repair\" means in dates.py.",
    "Read repair_notes.md and summarize it.",
];

#[test]
fn direct_prompt_counts_repair_requests_as_actions() {
    let direct = RunSessionOptions::default();
    for prompt in REPAIR_REQUESTS {
        assert!(looks_like_action_prompt(&direct, prompt), "{prompt}");
    }
    for prompt in READ_ONLY_REQUESTS {
        assert!(!looks_like_action_prompt(&direct, prompt), "{prompt}");
    }
}

#[test]
fn plan_steps_keep_the_shared_action_vocabulary() {
    // (prompt, action in every plan step)
    let table = [
        ("dates.py を直して", false),
        ("dates.py を直してください", false),
        ("dates.py のバグを直す", false),
        ("repair dates.py", false),
        ("dates.py を修正して", true),
        ("fix dates.py", true),
        ("create notes.md", true),
        ("dates.py の中身を説明して", false),
    ];
    for kind in STEP_KINDS {
        let options = RunSessionOptions::plan_step(kind);
        for (prompt, expected) in table {
            assert_eq!(
                looks_like_action_prompt(&options, prompt),
                expected,
                "{kind:?} {prompt}"
            );
        }
    }
}

#[derive(Clone)]
struct Scripted {
    replies: Arc<Mutex<Vec<AssistantReply>>>,
    pyc_probe: Option<(std::path::PathBuf, Arc<Mutex<Vec<bool>>>)>,
}

impl Scripted {
    fn new(replies: Vec<AssistantReply>) -> Self {
        Self {
            replies: Arc::new(Mutex::new(replies)),
            pyc_probe: None,
        }
    }

    fn observing_pyc(mut self, root: &Path) -> (Self, Arc<Mutex<Vec<bool>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        self.pyc_probe = Some((root.to_path_buf(), seen.clone()));
        (self, seen)
    }

    fn remaining(&self) -> usize {
        self.replies.lock().unwrap().len()
    }
}

fn compiled_pyc_files(root: &Path) -> Vec<std::path::PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "pyc") {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(&root.join("src"), &mut out);
    out
}

impl ChatClient for Scripted {
    fn label(&self) -> &str {
        "scripted"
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
        _messages: &[ConversationMessage],
        _tools: &[ToolSpec],
        _native_tools_enabled: bool,
    ) -> anyhow::Result<AssistantReply> {
        if let Some((root, seen)) = &self.pyc_probe {
            seen.lock()
                .unwrap()
                .push(!compiled_pyc_files(root).is_empty());
        }
        let mut replies = self.replies.lock().unwrap();
        if replies.is_empty() {
            anyhow::bail!("scripted client exhausted");
        }
        Ok(replies.remove(0))
    }
}

fn tool_reply(name: &str, arguments: Value) -> AssistantReply {
    AssistantReply {
        content: String::new(),
        tool_calls: vec![ToolCall::new(name, arguments)],
        prompt_tokens: None,
        completion_tokens: None,
    }
}

fn config(root: &Path) -> Config {
    Config {
        workspace_root: root.to_path_buf(),
        state_dir: root.join("state"),
        eval_events_path: Some(root.join("events.jsonl")),
        completion_contract_path: None,
        yes: true,
        offline: false,
        context_budget: 100_000,
        model: "m".to_string(),
        provider: Provider::Ollama,
        tool_protocol: None,
        openai_api: OpenAiApi::ChatCompletions,
        prompt_layout: PromptLayout::Stable,
        plan_preset: PlanPreset::None,
        intent_override: None,
        planner_model: "m".to_string(),
        planner_provider: Provider::Ollama,
        planner_think: Some(OllamaThink::False),
        classifier_model: "m".to_string(),
        classifier_provider: Provider::Ollama,
        openai_compatible: None,
        ollama_host: "http://localhost:11434".to_string(),
        ollama_think: None,
        lm_studio_host: "http://localhost:1234".to_string(),
        num_predict: 100,
        max_iterations: 6,
        recovery_plan_auto_runs: 0,
        chat_timeout_secs: 30,
        chat_timeout_source: "override:test".to_string(),
        field_sources: ConfigFieldSources::default(),
        chat_retries: 1,
        stream: false,
        resume: None,
        fresh_session: false,
        no_footer: false,
        narration: NarrationMode::Normal,
        profile: "generic".to_string(),
        profile_explicit: false,
        profile_inference: None,
        style: "default".to_string(),
        action: Action::Repl,
    }
}

#[test]
fn plan_implement_step_still_ends_after_a_successful_bash_on_existing_paths() {
    let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("dates.py"), "broken\n").unwrap();
    let mut client = Scripted::new(vec![
        tool_reply("Bash", json!({"command": "ls -la"})),
        AssistantReply::text("unused final"),
    ]);
    let mut session = SessionSnapshot::new();
    let outcome = run_session_with_outcome_with_options(
        &mut client,
        &mut session,
        "dates.py を直してください",
        &paths(&["dates.py"]),
        &config(dir.path()),
        &NOOP_UI,
        RunSessionOptions::plan_step(RunSessionStepKind::Implement),
    )
    .unwrap();

    assert_eq!(
        outcome.stop_reason,
        RunStopReason::RequiredArtifactsSatisfiedAfterTool
    );
    assert_eq!(outcome.final_text, "required artifacts satisfied: dates.py");
    assert_eq!(client.remaining(), 1, "the final reply is not consumed");
}

#[test]
fn final_acceptance_repair_does_not_end_after_a_read_only_bash_on_existing_paths() {
    let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src/app")).unwrap();
    std::fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"app\"\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("src/app/main.py"), "print('broken')\n").unwrap();
    assert!(
        compiled_pyc_files(dir.path()).is_empty(),
        "fresh temp directory must not start with a .pyc"
    );
    let required = paths(&["pyproject.toml", "src/app/main.py"]);
    let client = Scripted::new(vec![
        tool_reply("Bash", json!({"command": "python3 -m compileall -q src"})),
        tool_reply(
            "Write",
            json!({"path": "src/app/main.py", "content": "print('fixed')\n"}),
        ),
        AssistantReply::text("unused final"),
    ]);
    let (mut client, pyc_seen) = client.observing_pyc(dir.path());
    let mut session = SessionSnapshot::new();
    let outcome = run_session_with_outcome_with_options(
        &mut client,
        &mut session,
        "Repair the final acceptance failure",
        &required,
        &config(dir.path()),
        &NOOP_UI,
        RunSessionOptions::final_acceptance_repair(),
    )
    .unwrap();

    assert_eq!(
        outcome.stop_reason,
        RunStopReason::RequiredArtifactsSatisfiedAfterTool
    );
    assert_eq!(
        outcome.changed_paths,
        paths(&["src/app/main.py"]),
        "the compile-only batch did not stop; the later Write did"
    );
    assert_eq!(client.remaining(), 1, "the final reply is not consumed");
    assert_eq!(
        *pyc_seen.lock().unwrap(),
        vec![false, true],
        "compileall wrote the .pyc after the first turn and before the edit"
    );
    assert!(
        !compiled_pyc_files(dir.path()).is_empty(),
        "compileall must leave a .pyc behind"
    );
}

#[test]
fn plan_implement_step_still_ends_after_creating_a_missing_path() {
    let dir = tempfile::tempdir().unwrap();
    let mut client = Scripted::new(vec![
        tool_reply(
            "Write",
            json!({"path": "summary.md", "content": "# Summary\n"}),
        ),
        AssistantReply::text("unused final"),
    ]);
    let mut session = SessionSnapshot::new();
    let outcome = run_session_with_outcome_with_options(
        &mut client,
        &mut session,
        "create summary.md",
        &paths(&["summary.md"]),
        &config(dir.path()),
        &NOOP_UI,
        RunSessionOptions::plan_step(RunSessionStepKind::Implement),
    )
    .unwrap();

    assert_eq!(
        outcome.stop_reason,
        RunStopReason::RequiredArtifactsSatisfiedAfterTool
    );
    assert_eq!(
        outcome.final_text,
        "required artifacts satisfied: summary.md"
    );
    assert_eq!(outcome.changed_paths, paths(&["summary.md"]));
    assert_eq!(client.remaining(), 1, "the final reply is not consumed");
    let events = std::fs::read_to_string(dir.path().join("events.jsonl")).unwrap();
    let stops = events
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|event| event["event"] == "loop_stop")
        .collect::<Vec<_>>();
    assert_eq!(stops.len(), 1, "{stops:#?}");
    assert_eq!(
        stops[0]["reason"],
        "required_artifacts_satisfied_after_tool"
    );
    assert_eq!(stops[0]["required_paths"], json!(["summary.md"]));
}
