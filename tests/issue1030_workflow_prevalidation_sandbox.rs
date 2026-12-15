//! Issue #1030: workflow prevalidation reconciles the installed OS sandbox with
//! the origin workspace before running any origin-derived reproducer candidate.
//!
//! Every fixture is synthetic: a temporary origin, a local counting endpoint as
//! the fake provider, and a deterministic sandbox state. No real provider is
//! contacted.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;

use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use commandagent::tools::os_sandbox::{self, SandboxAvailability, SandboxMode, SandboxPolicy};
use serde_json::Value;

static SANDBOX_LOCK: Mutex<()> = Mutex::new(());

/// Serializes the process-wide sandbox install and clears it on drops.
struct SandboxGuard {
    _lock: MutexGuard<'static, ()>,
}

impl SandboxGuard {
    fn acquire() -> Self {
        let lock = SANDBOX_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        os_sandbox::reset_for_test();
        Self { _lock: lock }
    }
}

impl Drop for SandboxGuard {
    fn drop(&mut self) {
        os_sandbox::reset_for_test();
    }
}

/// A loopback endpoint that counts connections and answers none itself.
struct CountingEndpoint {
    url: String,
    count: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl CountingEndpoint {
    fn start() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let count = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (count, stop) = (count.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            count.fetch_add(1, Ordering::SeqCst);
                            drop(stream);
                        }
                        Err(_) => std::thread::sleep(std::time::Duration::from_millis(2)),
                    }
                }
            })
        };
        Self {
            url,
            count,
            stop,
            thread: Some(thread),
        }
    }

    fn finish(mut self) -> usize {
        self.stop.store(true, Ordering::SeqCst);
        self.thread.take().unwrap().join().unwrap();
        self.count.load(Ordering::SeqCst)
    }
}

fn synthetic_origin(root: &Path, script: &str) -> (PathBuf, PathBuf, PathBuf) {
    let outer = root.join("outer");
    let origin = root.join("origin");
    let run_dir = origin.join(".anvil/runs/origin-run");
    std::fs::create_dir_all(&outer).unwrap();
    std::fs::create_dir_all(&run_dir).unwrap();
    std::fs::create_dir_all(origin.join(".anvil/plans")).unwrap();
    std::fs::create_dir_all(origin.join("pipeline")).unwrap();
    std::fs::write(
        run_dir.join("events.jsonl"),
        concat!(
            r#"{"event":"run_start","action":"Prompt(\"origin goal\")"}"#,
            "\n",
            r#"{"event":"run_stop","status":"failed"}"#,
            "\n"
        ),
    )
    .unwrap();
    std::fs::write(
        origin.join(".anvil/plans/recovery-origin.yaml"),
        "version: 1\n",
    )
    .unwrap();
    std::fs::write(origin.join("pipeline/main.py"), script).unwrap();
    let definition = root.join("workflow.yaml");
    // The route's reproducer_lineage carry is absent, so the edge does not
    // fire and no child node or provider call starts after prevalidation.
    std::fs::write(
        &definition,
        "workflow: issue1030-prevalidation\nversion: 0.1\nentry: create\nnodes:\n  create: { intent: create, profile: generic }\n  investigate: { intent: investigate, profile: generic }\nroutes:\n  - { from: create, on: failed, when: recovery_yaml_present, to: investigate, carry: [workspace, recovery_yaml, reproducer_lineage] }\nterminal: {}\n",
    )
    .unwrap();
    (outer, origin, definition)
}

fn workflow_config(
    workspace: &Path,
    origin: &Path,
    definition: &Path,
    fake_provider_url: &str,
) -> Config {
    Config {
        workspace_root: workspace.to_path_buf(),
        state_dir: workspace.join(".commandagent"),
        eval_events_path: Some(workspace.join("events.jsonl")),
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
        ollama_host: fake_provider_url.to_string(),
        ollama_think: None,
        lm_studio_host: "http://127.0.0.1:1".to_string(),
        num_predict: 100,
        max_iterations: 8,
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
        profile_explicit: true,
        profile_inference: None,
        style: "default".to_string(),
        action: Action::Workflow(definition.to_path_buf(), origin.to_path_buf()),
    }
}

fn install_sandbox(
    mode: SandboxMode,
    workspace: &Path,
    run_tmp: &Path,
    availability: SandboxAvailability,
) {
    std::fs::create_dir_all(run_tmp).unwrap();
    os_sandbox::install_for_test(
        mode,
        SandboxPolicy::with_home(workspace, run_tmp, workspace.join("home")),
        availability,
    );
}

fn json_events(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn event_lines(path: &Path, name: &str) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter(|line| {
            serde_json::from_str::<Value>(line)
                .map(|value| value["event"] == name)
                .unwrap_or(false)
        })
        .map(str::to_string)
        .collect()
}

fn event_names(events: &[Value]) -> Vec<String> {
    events
        .iter()
        .map(|event| event["event"].as_str().unwrap().to_string())
        .collect()
}

fn stable_elapsed(text: &str) -> String {
    regex::Regex::new(r"elapsed_ms: [0-9]+")
        .unwrap()
        .replace_all(text, "elapsed_ms: <V>")
        .into_owned()
}

fn workflow_circle(origin: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(origin.join("evidence/workflow-circle.json")).unwrap())
        .unwrap()
}

#[test]
fn mismatched_origin_auto_records_not_applied_and_binds_no_sandbox_write_failure() {
    let _guard = SandboxGuard::acquire();
    let provider = CountingEndpoint::start();
    let temp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    let (outer, origin, definition) = synthetic_origin(
        &root,
        "open(\"reproducer-ran\", \"w\").close()\nraise SystemExit(0)\n",
    );
    install_sandbox(
        SandboxMode::Auto,
        &outer,
        &root.join("run-tmp"),
        SandboxAvailability::Available,
    );
    let config = workflow_config(&outer, &origin, &definition, &provider.url);

    commandagent::workflow::orchestrator::run_workflow(&config, &definition, &origin).unwrap();

    assert_eq!(provider.finish(), 0, "no provider call may run");
    assert!(
        !origin.join("reproducer-ran").exists(),
        "the candidate must not run under the run workspace policy"
    );
    let events = json_events(&origin.join("evidence/workflow-events.jsonl"));
    let statuses = events
        .iter()
        .filter(|event| event["event"] == "bash_sandbox_status")
        .collect::<Vec<_>>();
    assert_eq!(statuses.len(), 1, "{events:?}");
    assert_eq!(statuses[0]["applied"], false);
    assert!(
        statuses[0]["reason"]
            .as_str()
            .unwrap()
            .contains("not applied"),
        "{}",
        statuses[0]["reason"]
    );
    let prevalidated = events
        .iter()
        .find(|event| event["event"] == "workflow_reproducer_prevalidated")
        .expect("prevalidation record");
    assert_eq!(prevalidated["outcome"], "unavailable");
    assert_eq!(prevalidated["subject_failure"], false);
    assert!(
        prevalidated["reason"]
            .as_str()
            .unwrap()
            .contains("not applied"),
        "{}",
        prevalidated["reason"]
    );
    assert!(
        !events
            .iter()
            .any(|event| event["event"] == "workflow_reproducer_bound"),
        "{events:?}"
    );
    let circle = workflow_circle(&origin);
    assert_eq!(circle["verdict"], "circle_failed");
    assert_eq!(circle["reproducer_suggestion"]["status"], "not_derived");
    assert!(
        circle["reproducer_suggestion"].get("bound").is_none(),
        "{circle}"
    );
    let status = os_sandbox::status().unwrap();
    assert!(!status.applied);
    assert!(status.reason.unwrap().contains("not applied"));
}

#[test]
fn required_mismatch_refuses_prevalidation_and_binds_no_false_reproducer() {
    let _guard = SandboxGuard::acquire();
    let provider = CountingEndpoint::start();
    let temp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    let (outer, origin, definition) = synthetic_origin(
        &root,
        "open(\"reproducer-ran\", \"w\").close()\nraise SystemExit(0)\n",
    );
    install_sandbox(
        SandboxMode::Required,
        &outer,
        &root.join("run-tmp"),
        SandboxAvailability::Available,
    );
    let config = workflow_config(&outer, &origin, &definition, &provider.url);

    commandagent::workflow::orchestrator::run_workflow(&config, &definition, &origin).unwrap();

    assert_eq!(provider.finish(), 0, "no provider call may run");
    assert!(
        !origin.join("reproducer-ran").exists(),
        "required must refuse before the candidate runs"
    );
    let events = json_events(&origin.join("evidence/workflow-events.jsonl"));
    let statuses = events
        .iter()
        .filter(|event| event["event"] == "bash_sandbox_status")
        .collect::<Vec<_>>();
    assert_eq!(statuses.len(), 1, "{events:?}");
    assert_eq!(statuses[0]["applied"], false);
    assert!(
        statuses[0]["reason"]
            .as_str()
            .unwrap()
            .contains("not applied"),
        "{}",
        statuses[0]["reason"]
    );
    let prevalidated = events
        .iter()
        .find(|event| event["event"] == "workflow_reproducer_prevalidated")
        .expect("prevalidation record");
    assert_eq!(prevalidated["outcome"], "unavailable");
    assert_eq!(prevalidated["subject_failure"], false);
    let reason = prevalidated["reason"].as_str().unwrap();
    assert!(reason.contains("bash_sandbox_unavailable"), "{reason}");
    assert!(reason.contains("not applied"), "{reason}");
    assert!(
        !events
            .iter()
            .any(|event| event["event"] == "workflow_reproducer_bound"),
        "{events:?}"
    );
    let circle = workflow_circle(&origin);
    assert_eq!(circle["verdict"], "circle_failed");
    assert_eq!(circle["reproducer_suggestion"]["status"], "not_derived");
    assert!(
        circle["reproducer_suggestion"].get("bound").is_none(),
        "{circle}"
    );
    let status = os_sandbox::status().unwrap();
    assert!(!status.applied);
}

#[test]
fn matching_origin_keeps_prevalidation_events_and_records_byte_identical() {
    let _guard = SandboxGuard::acquire();
    let script = "open(\"reproducer-ran\", \"w\").close()\nraise SystemExit(1)\n";

    let provider = CountingEndpoint::start();
    let installed_temp = tempfile::tempdir().unwrap();
    let installed_root = std::fs::canonicalize(installed_temp.path()).unwrap();
    let (outer, origin, definition) = synthetic_origin(&installed_root, script);
    let availability = os_sandbox::probe();
    install_sandbox(
        SandboxMode::Auto,
        &origin,
        &installed_root.join("run-tmp"),
        availability,
    );
    let config = workflow_config(&outer, &origin, &definition, &provider.url);
    commandagent::workflow::orchestrator::run_workflow(&config, &definition, &origin).unwrap();
    assert_eq!(provider.finish(), 0, "no provider call may run");
    assert!(origin.join("reproducer-ran").exists());
    let installed_events_path = origin.join("evidence/workflow-events.jsonl");
    let installed_events = json_events(&installed_events_path);
    assert_eq!(
        event_names(&installed_events),
        [
            "workflow_started",
            "workflow_reproducer_prevalidated",
            "workflow_adjudicated"
        ]
    );
    let installed_circle = workflow_circle(&origin);
    assert_eq!(
        installed_circle["reproducer_suggestion"]["bound"]["command"],
        "python3 -B pipeline/main.py"
    );
    let installed_lines = event_lines(&installed_events_path, "workflow_reproducer_prevalidated");
    let installed_suggestion = installed_circle["reproducer_suggestion"].clone();
    assert!(!installed_lines.is_empty());

    os_sandbox::reset_for_test();

    let provider = CountingEndpoint::start();
    let plain_temp = tempfile::tempdir().unwrap();
    let plain_root = std::fs::canonicalize(plain_temp.path()).unwrap();
    let (outer, origin, definition) = synthetic_origin(&plain_root, script);
    let config = workflow_config(&outer, &origin, &definition, &provider.url);
    commandagent::workflow::orchestrator::run_workflow(&config, &definition, &origin).unwrap();
    assert_eq!(provider.finish(), 0, "no provider call may run");
    assert!(origin.join("reproducer-ran").exists());
    let plain_events_path = origin.join("evidence/workflow-events.jsonl");
    let plain_events = json_events(&plain_events_path);
    assert_eq!(
        event_names(&plain_events),
        [
            "workflow_started",
            "workflow_reproducer_prevalidated",
            "workflow_adjudicated"
        ]
    );
    let plain_circle = workflow_circle(&origin);
    assert_eq!(
        plain_circle["reproducer_suggestion"]["bound"]["command"],
        "python3 -B pipeline/main.py"
    );
    let installed_lines = installed_lines
        .into_iter()
        .map(|line| stable_elapsed(&line))
        .collect::<Vec<_>>();
    let plain_lines = event_lines(&plain_events_path, "workflow_reproducer_prevalidated")
        .into_iter()
        .map(|line| stable_elapsed(&line))
        .collect::<Vec<_>>();
    assert_eq!(installed_lines, plain_lines);
    assert_eq!(
        stable_elapsed(&serde_json::to_string(&installed_suggestion).unwrap()),
        stable_elapsed(&serde_json::to_string(&plain_circle["reproducer_suggestion"]).unwrap())
    );
}
