use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use clap::Parser;
use commandagent::cli::Cli;
use commandagent::config::Config;
use commandagent::minimal_loop::loop_run::run_session_with_required_paths;
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, SessionSnapshot, ToolCall};
use commandagent::tools::registry::ToolSpec;
use serde_json::{Value, json};

const TARGET: &str = "src/lib/persistence.cjs";
const SOURCE: &str = include_str!("../corpus/apps/missing-read-correction/implementation.cjs");

#[derive(Clone)]
struct Replay {
    batches: Arc<Mutex<VecDeque<Vec<ToolCall>>>>,
}

impl ChatClient for Replay {
    fn label(&self) -> &str {
        "missing-read-bounded-replay"
    }
    fn boxed_clone(&self) -> Box<dyn ChatClient> {
        Box::new(self.clone())
    }
    fn supports_native_tools(&self, _: &str) -> bool {
        true
    }
    fn chat(
        &mut self,
        _: &str,
        _: &[ConversationMessage],
        _: &[ToolSpec],
        _: bool,
    ) -> anyhow::Result<AssistantReply> {
        let Some(tool_calls) = self.batches.lock().unwrap().pop_front() else {
            return Ok(AssistantReply::text("done"));
        };
        Ok(AssistantReply {
            content: String::new(),
            tool_calls,
            prompt_tokens: None,
            completion_tokens: None,
        })
    }
}

fn execute(batches: Vec<Vec<ToolCall>>) -> (bool, Vec<Value>, bool) {
    let root = tempfile::tempdir().unwrap();
    let batches = expand_absolute_placeholders(batches, root.path());
    std::fs::write(root.path().join("ready.txt"), "existing source").unwrap();
    let contract = root.path().join("completion-contract.json");
    let bytes = serde_json::to_vec(&json!({
        "required_paths": [TARGET, "verify.cjs"], "verify_commands": ["node verify.cjs"],
        "protected_paths": ["verify.cjs"], "verify_repair_cap": 1,
    }))
    .unwrap();
    std::fs::write(&contract, &bytes).unwrap();
    let verifier = include_str!("../corpus/apps/missing-read-correction/verify.cjs");
    std::fs::write(root.path().join("verify.cjs"), verifier).unwrap();
    let mut config = Config::from_cli(Cli::parse_from([
        "commandagent",
        "--yes",
        "--cwd",
        root.path().to_str().unwrap(),
        "--prompt",
        "Create the persistence module required by the registered check",
    ]))
    .unwrap();
    config.workspace_root = root.path().into();
    config.profile = "generic".into();
    config.profile_explicit = true;
    config.completion_contract_path = Some(contract.clone());
    config.eval_events_path = Some(root.path().join("events.jsonl"));
    config.max_iterations = 8;
    let mut replay = Replay {
        batches: Arc::new(Mutex::new(batches.into())),
    };
    let result = run_session_with_required_paths(
        &mut replay,
        &mut SessionSnapshot::new(),
        "Create the persistence module required by the registered check",
        &[TARGET.into()],
        &config,
    );
    let events = std::fs::read_to_string(config.eval_events_path.unwrap())
        .unwrap_or_else(|error| panic!("events unavailable: {error}; loop result: {result:?}"))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(std::fs::read(contract).unwrap(), bytes);
    assert_eq!(
        std::fs::read_to_string(root.path().join("verify.cjs")).unwrap(),
        verifier
    );
    (result.is_ok(), events, root.path().join(TARGET).exists())
}

/// Issue #1250: the corpus may spell a call as a workspace-internal absolute
/// path (`$ROOT/...`). The placeholder is expanded here because the temp root
/// is only known at run time; every other spelling is passed through unchanged.
fn expand_absolute_placeholders(
    batches: Vec<Vec<ToolCall>>,
    root: &std::path::Path,
) -> Vec<Vec<ToolCall>> {
    let root = root.to_path_buf();
    batches
        .into_iter()
        .map(|batch| {
            batch
                .into_iter()
                .map(|mut call| {
                    let expanded = call
                        .arguments
                        .get("path")
                        .and_then(Value::as_str)
                        .and_then(|value| value.strip_prefix("$ROOT/"))
                        .map(|relative| root.join(relative).to_string_lossy().into_owned());
                    if let (Some(expanded), Some(object)) =
                        (expanded, call.arguments.as_object_mut())
                    {
                        object.insert("path".to_string(), Value::from(expanded));
                    }
                    call
                })
                .collect()
        })
        .collect()
}

fn write(content: &str) -> Vec<ToolCall> {
    vec![ToolCall::new(
        "Write",
        json!({"path":TARGET, "content":content}),
    )]
}

#[test]
fn corpus_repetitions_stop_but_distinct_missing_inspection_can_continue() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../corpus/apps/missing-read-correction/cases.json"
    ))
    .unwrap();
    for case in fixture["cases"].as_array().unwrap() {
        let mut batches: Vec<Vec<ToolCall>> = case["batches"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .map(|(index, paths)| {
                paths
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|path| {
                        ToolCall::new("Read", json!({"path":path, "start_line": index + 1}))
                    })
                    .collect()
            })
            .collect();
        batches.push(write(SOURCE));
        let (ok, events, exists) = execute(batches);
        let stop = case["stop"].as_bool().unwrap();
        assert_eq!(ok, !stop, "{case}: {events:?}");
        assert_eq!(exists, !stop, "{case}: {events:?}");
        let terminal = events.iter().find(|event| {
            event["event"] == "loop_stop" && event["reason"] == "recoverable_tool_error_repeated"
        });
        assert_eq!(terminal.is_some(), stop, "{case}: {events:?}");
        if let Some(terminal) = terminal {
            assert_eq!(terminal["error_kind"], "read_path_missing");
            assert_eq!(terminal["repeat_count"], fixture["repeat_limit"]);
            assert!(events.iter().any(
                |event| event["event"] == "tool_validation_error" && event["repeat_count"] == 3
            ));
        } else {
            assert!(
                events
                    .iter()
                    .any(|event| event["event"] == "completion_verify" && event["ok"] == true)
            );
        }
    }
}

/// Issue #1250 regression: the `astropy__astropy-13398` shape — a nonexistent
/// workspace-internal absolute `Read` in the same turn as a `Bash` call. Both
/// calls are dispatched, the miss is recoverable, and the run continues to the
/// registered verifier instead of aborting on the first occurrence.
///
/// r1: the assertions now pin the two facts the reviewer asked for — the Read
/// went through `tool_args_path_normalized`, and the same-batch Bash actually
/// executed (not skipped) after it.
#[test]
fn absolute_missing_read_shares_a_turn_with_bash_and_still_recovers() {
    let batches = vec![
        vec![
            ToolCall::new("Read", json!({"path":"$ROOT/astropy/altaz.py"})),
            ToolCall::new(
                "Bash",
                json!({"command":"sed -n '1,120p' astropy/altaz.py || true"}),
            ),
        ],
        write(SOURCE),
    ];
    let (ok, events, exists) = execute(batches);
    assert!(ok, "{events:?}");
    assert!(exists, "{events:?}");
    assert!(
        events.iter().any(|event| {
            event["event"] == "tool_args_path_normalized"
                && event["tool"] == "Read"
                && event["normalized"] == "astropy/altaz.py"
        }),
        "the Read must take the normalization boundary: {events:?}"
    );
    assert!(
        events.iter().any(|event| {
            event["event"] == "tool_validation_error"
                && event["name"] == "Read"
                && event["error_kind"] == "read_path_missing"
        }),
        "{events:?}"
    );
    // The same-batch Bash ran; a skipped sibling would leave no ok/execute event
    // for it between the Read miss and the following turn's Write.
    let bash_ok = events
        .iter()
        .position(|event| {
            event["event"] == "tool_execute" && event["name"] == "Bash" && event["status"] == "ok"
        })
        .expect("the same-batch Bash must execute, not be skipped");
    let read_miss = events
        .iter()
        .position(|event| event["event"] == "tool_validation_error" && event["name"] == "Read")
        .expect("the Read miss is recorded");
    assert!(
        read_miss < bash_ok,
        "Bash must run after the Read miss in the same batch: {events:?}"
    );
    assert!(
        !events.iter().any(|event| {
            event["event"] == "tool_execute"
                && event["name"] == "Read"
                && event["status"] == "error"
        }),
        "an ordinary miss must not be a fatal tool_execute error: {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|event| event["event"] == "completion_verify" && event["ok"] == true),
        "{events:?}"
    );
}

/// Issue #1250 r1 blocker 2: a multi-call batch whose Bash changes into a
/// not-yet-created directory (the route Bash actually uses — there is no
/// `cwd` argument) must not stop the batch. The failing Bash and the following
/// call in the same batch still run, and the run continues to verification.
#[test]
fn bash_cd_into_a_missing_directory_does_not_stop_the_rest_of_the_batch() {
    let batches = vec![
        vec![
            ToolCall::new(
                "Bash",
                json!({"command":"cd not-created-dir && sed -n '1,5p' astropy/altaz.py"}),
            ),
            ToolCall::new("Read", json!({"path":"ready.txt"})),
        ],
        write(SOURCE),
    ];
    let (ok, events, exists) = execute(batches);
    assert!(ok, "{events:?}");
    assert!(exists, "{events:?}");
    let bash_failed = events
        .iter()
        .position(|event| {
            event["event"] == "tool_execute" && event["name"] == "Bash" && event["status"] == "ok"
        })
        .expect("the failing-cd Bash still executes as an ordinary outcome");
    let later_read = events
        .iter()
        .position(|event| {
            event["event"] == "tool_execute" && event["name"] == "Read" && event["status"] == "ok"
        })
        .expect("the later call in the same batch must still run");
    assert!(
        bash_failed < later_read,
        "the later call runs after the in-command cd failure: {events:?}"
    );
    assert!(
        !events.iter().any(|event| {
            event["event"] == "tool_validation_error"
                && event["name"] == "Bash"
                && event["error_kind"] == "bash_path_confinement_error"
        }),
        "a nonexistent working directory is not a confinement refusal: {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|event| event["event"] == "completion_verify" && event["ok"] == true),
        "{events:?}"
    );
}

#[test]
fn wrong_or_empty_content_is_rejected_by_the_original_registered_verifier() {
    for content in ["", "module.exports = { loadProjects: () => ['wrong'] };\n"] {
        let (ok, events, exists) = execute(vec![
            vec![ToolCall::new("Read", json!({"path":TARGET}))],
            write(content),
        ]);
        assert!(!ok, "{events:?}");
        assert!(exists);
        assert!(
            events
                .iter()
                .any(|event| event["event"] == "completion_verify" && event["ok"] == false),
            "{events:?}"
        );
        assert!(
            !events
                .iter()
                .any(|event| event["event"] == "completion_verify" && event["ok"] == true)
        );
    }
}

#[test]
fn missing_read_followed_by_done_is_not_completion() {
    let (ok, events, exists) = execute(vec![vec![ToolCall::new("Read", json!({"path":TARGET}))]]);
    assert!(!ok);
    assert!(!exists);
    assert!(
        !events
            .iter()
            .any(|event| event["event"] == "completion_verify" && event["ok"] == true)
    );
}

#[test]
fn novel_missing_paths_stop_at_the_existing_artifact_recovery_budget() {
    let batches = (0..20)
        .map(|index| {
            vec![ToolCall::new(
                "Read",
                json!({"path":format!("missing-{index}")}),
            )]
        })
        .collect();
    let (ok, events, exists) = execute(batches);
    assert!(!ok);
    assert!(!exists);
    let failures = events
        .iter()
        .filter(|event| {
            event["event"] == "tool_validation_error" && event["error_kind"] == "read_path_missing"
        })
        .count();
    // Completion contracts already add a bounded artifact-recovery allowance
    // beyond max_iterations. This fixture exhausts its three repair attempts.
    assert_eq!(failures, 12, "{events:?}");
    let stop = events
        .iter()
        .find(|event| {
            event["event"] == "loop_stop" && event["reason"] == "artifact_recovery_exhausted"
        })
        .expect("original artifact-recovery limit must stop the run");
    assert_eq!(stop["attempts"], 3);
}
