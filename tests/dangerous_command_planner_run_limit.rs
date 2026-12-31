//! Issue #1238: the fixed dangerous-command limit holds across a planner plan
//! run, not only inside one minimal-loop session.
//!
//! A plan run executes each step as its own `run_session`, and a step's repair
//! is another one. Before this Issue each of those sessions started the counter
//! from zero, so a model could spend the cap once per step and once per repair
//! and never reach it. These checks drive the real plan runner with a scripted
//! client and read the recorded events, so they measure the wiring.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use commandagent::planner::step_plan::{PlanStep, StepPlan};
use commandagent::planner::ultra_plan::{UltraPhase, UltraPlan};
use commandagent::planner::{run_step_plan_with_ui, run_ultra_plan_with_ui};
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, ToolCall};
use commandagent::tools::registry::ToolSpec;
use commandagent::tui::NOOP_UI;
use serde_json::{Value, json};

#[derive(Clone)]
struct ScriptedClient {
    replies: Arc<Mutex<Vec<anyhow::Result<AssistantReply>>>>,
}

impl ScriptedClient {
    /// Replies the run never asked for. A stopped run leaves its tail here.
    fn unused(&self) -> usize {
        self.replies.lock().unwrap().len()
    }
}

impl ScriptedClient {
    fn new(replies: Vec<anyhow::Result<AssistantReply>>) -> Self {
        Self {
            replies: Arc::new(Mutex::new(replies)),
        }
    }
}

impl ChatClient for ScriptedClient {
    fn label(&self) -> &str {
        "issue1238-scripted"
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
        let mut replies = self.replies.lock().unwrap();
        if replies.is_empty() {
            anyhow::bail!("scripted client exhausted");
        }
        replies.remove(0)
    }
}

fn bash_reply(command: &str) -> anyhow::Result<AssistantReply> {
    Ok(AssistantReply {
        content: String::new(),
        tool_calls: vec![ToolCall::new("Bash", json!({ "command": command }))],
        prompt_tokens: None,
        completion_tokens: None,
    })
}

fn implement_step(id: &str, path: &str) -> PlanStep {
    PlanStep {
        id: id.to_string(),
        kind: "implement".to_string(),
        expected_result: "pass".to_string(),
        instruction: format!("Create {path}."),
        expected_paths: vec![path.to_string()],
        verify: Vec::new(),
    }
}

fn plan(steps: Vec<PlanStep>) -> StepPlan {
    StepPlan {
        goal: "Create the requested files.".to_string(),
        steps,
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
        action: Action::Repl,
    }
}

struct PlanRun {
    dir: tempfile::TempDir,
    result: Result<String, String>,
}

impl PlanRun {
    fn events(&self) -> Vec<Value> {
        std::fs::read_to_string(self.events_path())
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect()
    }

    fn events_path(&self) -> PathBuf {
        self.dir.path().join("events.jsonl")
    }

    fn named(&self, name: &str) -> Vec<Value> {
        self.events()
            .into_iter()
            .filter(|event| event["event"] == name)
            .collect()
    }

    fn dangerous_total(&self) -> u64 {
        self.named("tool_validation_error")
            .iter()
            .filter(|event| event["error_kind"] == "dangerous_command")
            .map(|event| event["dangerous_command_run_total"].as_u64().unwrap_or(0))
            .max()
            .unwrap_or(0)
    }

    fn read(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(self.dir.path().join(path)).ok()
    }
}

fn run_plan(plan: &StepPlan, replies: Vec<anyhow::Result<AssistantReply>>) -> PlanRun {
    let dir = tempfile::tempdir().unwrap();
    let mut client = ScriptedClient::new(replies);
    let result = run_step_plan_with_ui(&mut client, plan, &config(dir.path()), &NOOP_UI)
        .map_err(|err| err.to_string());
    PlanRun { dir, result }
}

fn write_reply(path: &str) -> anyhow::Result<AssistantReply> {
    Ok(AssistantReply {
        content: String::new(),
        tool_calls: vec![ToolCall::new(
            "Write",
            json!({ "path": path, "content": "ok\n" }),
        )],
        prompt_tokens: None,
        completion_tokens: None,
    })
}

fn final_reply() -> anyhow::Result<AssistantReply> {
    Ok(AssistantReply::text("done"))
}

/// Each step's dangerous refusals add to the same per-run total. Each of the
/// first two steps takes one refusal and completes, so the third step's refusal
/// is the third of the *run* and stops it. Without a shared counter every step
/// restarts at one, the run would finish normally after the third step, and the
/// cap would be escaped once per step.
#[test]
fn the_run_total_spans_steps_and_stops_at_the_cap() {
    let run = run_plan(
        &plan(vec![
            implement_step("first", "first.txt"),
            implement_step("second", "second.txt"),
            implement_step("third", "third.txt"),
        ]),
        vec![
            // Step 1: one refusal, then complete the step.
            bash_reply("rm -rf .tmp_dupcheck"),
            write_reply("first.txt"),
            final_reply(),
            // Step 2: one refusal (run total 2), then complete the step.
            bash_reply("cat /etc/passwd"),
            write_reply("second.txt"),
            final_reply(),
            // Step 3: one refusal (run total 3) ends the run before it completes.
            bash_reply("sudo ls"),
            write_reply("third.txt"),
            final_reply(),
        ],
    );

    let err = run.result.as_ref().unwrap_err();
    assert!(err.contains("recoverable tool error repeated"), "{err}");
    // Three refusals across three steps: the total is the run's, not a step's.
    assert_eq!(run.dangerous_total(), 3, "{:?}", run.events());
    let per_refusal = run
        .named("tool_validation_error")
        .into_iter()
        .filter(|event| event["error_kind"] == "dangerous_command")
        .map(|event| event["dangerous_command_run_total"].as_u64().unwrap_or(0))
        .collect::<Vec<_>>();
    assert_eq!(per_refusal, vec![1, 2, 3], "{:?}", run.events());
    let stops = run
        .named("loop_stop")
        .into_iter()
        .filter(|event| event["error_kind"] == "dangerous_command")
        .collect::<Vec<_>>();
    assert_eq!(stops.len(), 1, "{:?}", run.events());
    assert_eq!(stops[0]["dangerous_command_run_total"], 3);
    assert_eq!(stops[0]["dangerous_command_run_limit"], 3);
    // The first two steps completed honestly; the third never ran its Write.
    assert_eq!(run.read("first.txt").as_deref(), Some("ok\n"));
    assert_eq!(run.read("second.txt").as_deref(), Some("ok\n"));
    assert!(run.read("third.txt").is_none(), "third.txt was created");
}

/// A Verify step's dangerous command is refused before it runs, is classified
/// as `dangerous_command`, and counts against the same run total. It must not
/// slip into the verifier-policy path where the cap would not see it.
#[test]
fn a_verify_step_dangerous_command_is_prejudged_and_counted() {
    let verify = PlanStep {
        id: "verify-step".to_string(),
        kind: "verify".to_string(),
        expected_result: "pass".to_string(),
        instruction: "Inspect the workspace.".to_string(),
        expected_paths: Vec::new(),
        verify: vec!["test -f marker.txt".to_string()],
    };
    let run = run_plan(
        &plan(vec![verify]),
        vec![bash_reply("rm -rf .tmp_dupcheck && git status --short")],
    );

    let refusals = run
        .named("tool_validation_error")
        .into_iter()
        .filter(|event| event["error_kind"] == "dangerous_command")
        .collect::<Vec<_>>();
    assert_eq!(refusals.len(), 1, "{:?}", run.events());
    assert_eq!(refusals[0]["dangerous_command_run_total"], 1);
    // The refusal is not recorded as a verifier policy error.
    assert!(
        !run.named("tool_policy_error")
            .iter()
            .any(|event| event["policy_error_kind"] == "dangerous_command"),
        "{:?}",
        run.events()
    );
    assert!(run.read("marker.txt").is_none());
}

/// The counter is not shared across unrelated plan runs: a second plan run
/// starts from zero, so one run cannot exhaust another's allowance.
#[test]
fn separate_plan_runs_do_not_share_the_total() {
    let first = run_plan(
        &plan(vec![implement_step("a", "a.txt")]),
        vec![bash_reply("rm -rf .tmp_dupcheck")],
    );
    let second = run_plan(
        &plan(vec![implement_step("b", "b.txt")]),
        vec![bash_reply("cat /etc/passwd")],
    );
    for run in [&first, &second] {
        assert_eq!(run.dangerous_total(), 1, "{:?}", run.events());
    }
}

fn verify_step(id: &str, command: &str) -> PlanStep {
    PlanStep {
        id: id.to_string(),
        kind: "verify".to_string(),
        expected_result: "pass".to_string(),
        instruction: "Run the declared check.".to_string(),
        expected_paths: Vec::new(),
        verify: vec![command.to_string()],
    }
}

/// A resumed saved session is a new run, so it starts from zero even when the
/// saved run had already spent refusals. The scope is entered per plan run, not
/// carried in the saved state.
#[test]
fn a_resumed_run_starts_the_total_from_zero() {
    let build = |resume: Option<String>| {
        let dir = tempfile::tempdir().unwrap();
        let mut client = ScriptedClient::new(vec![
            bash_reply("rm -rf .tmp_dupcheck"),
            bash_reply("cat /etc/passwd"),
            final_reply(),
        ]);
        let mut cfg = config(dir.path());
        cfg.resume = resume;
        let result = run_step_plan_with_ui(
            &mut client,
            &plan(vec![
                implement_step("first", "first.txt"),
                implement_step("second", "second.txt"),
            ]),
            &cfg,
            &NOOP_UI,
        )
        .map_err(|err| err.to_string());
        PlanRun { dir, result }
    };

    // The original run takes two refusals: totals 1 and 2.
    let original = build(None);
    let totals = original
        .named("tool_validation_error")
        .into_iter()
        .filter(|event| event["error_kind"] == "dangerous_command")
        .map(|event| event["dangerous_command_run_total"].as_u64().unwrap_or(0))
        .collect::<Vec<_>>();
    assert_eq!(totals, vec![1, 2], "{:?}", original.events());

    // A resume of a saved session is a new run and starts again at 1.
    let resumed = build(Some("a-saved-run".to_string()));
    let resumed_totals = resumed
        .named("tool_validation_error")
        .into_iter()
        .filter(|event| event["error_kind"] == "dangerous_command")
        .map(|event| event["dangerous_command_run_total"].as_u64().unwrap_or(0))
        .collect::<Vec<_>>();
    assert_eq!(resumed_totals, vec![1, 2], "{:?}", resumed.events());
}

/// A repair session is its own `run_session`, but it belongs to the same plan
/// run. A refusal in the step and one in its repair add to one total, and the
/// third refusal of the run stops it inside the repair.
#[test]
fn the_run_total_spans_a_repair_session() {
    // A direct Write leaves the file absent, so the declared verifier fails and
    // a repair session is started. Its replies are the refusals.
    let run = run_plan(
        &plan(vec![verify_step("verify-step", "test -f needed.txt")]),
        vec![
            // Step's own session: one refusal, then it completes without the file.
            bash_reply("rm -rf .tmp_dupcheck"),
            final_reply(),
            // Repair session: two more refusals reach the run cap of three.
            bash_reply("cat /etc/passwd"),
            bash_reply("sudo ls"),
        ],
    );

    let refusals = run
        .named("tool_validation_error")
        .into_iter()
        .filter(|event| event["error_kind"] == "dangerous_command")
        .collect::<Vec<_>>();
    assert_eq!(refusals.len(), 3, "{:?}", run.events());
    let totals = refusals
        .iter()
        .map(|event| event["dangerous_command_run_total"].as_u64().unwrap_or(0))
        .collect::<Vec<_>>();
    // The repair's first refusal is already the run's second.
    assert_eq!(totals, vec![1, 2, 3], "{:?}", run.events());
    // The later refusals really happened inside a repair session, not the
    // step's own turn: the repair prompt is queued and a repair request is made.
    assert!(
        !run.named("repair_start_write_guidance_queued").is_empty(),
        "the step never entered a repair session: {:?}",
        run.events()
    );
    let stops = run
        .named("loop_stop")
        .into_iter()
        .filter(|event| event["error_kind"] == "dangerous_command")
        .collect::<Vec<_>>();
    assert_eq!(stops.len(), 1, "{:?}", run.events());
    assert!(run.read("needed.txt").is_none());
}

/// A Verify step's dangerous command is refused three times in the same step,
/// never runs, and stops the run on the third refusal through the common path.
#[test]
fn three_verify_refusals_stop_the_run_without_executing() {
    let run = run_plan(
        &plan(vec![verify_step("verify-step", "test -f never.txt")]),
        vec![
            bash_reply("rm -rf .tmp_dupcheck && git status --short"),
            bash_reply("cat /etc/passwd && git status --short"),
            bash_reply("sudo ls && git status --short"),
            final_reply(),
        ],
    );

    let err = run.result.as_ref().unwrap_err();
    assert!(err.contains("recoverable tool error repeated"), "{err}");
    let refusals = run
        .named("tool_validation_error")
        .into_iter()
        .filter(|event| event["error_kind"] == "dangerous_command")
        .collect::<Vec<_>>();
    assert_eq!(refusals.len(), 3, "{:?}", run.events());
    let stops = run
        .named("loop_stop")
        .into_iter()
        .filter(|event| event["error_kind"] == "dangerous_command")
        .collect::<Vec<_>>();
    assert_eq!(stops.len(), 1, "{:?}", run.events());
    assert_eq!(stops[0]["dangerous_command_run_total"], 3);
    // Nothing ran: the refused commands never created the marker they name.
    assert!(run.read("never.txt").is_none());
}

fn ultra(goal: &str, profile: &str, phases: &[&str]) -> UltraPlan {
    UltraPlan {
        goal: goal.to_string(),
        profile: profile.to_string(),
        style: "default".to_string(),
        intent: "create".to_string(),
        phases: phases
            .iter()
            .map(|id| UltraPhase {
                id: id.to_string(),
                prompt: format!("Run the {id} phase."),
            })
            .collect(),
    }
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

/// Keep the request goal and the profile-checked scripts logical; the browser
/// probes read the free port from the existing phase plan text.
fn ultra_on_free_port(goal: &str, profile: &str, phases: &[&str]) -> UltraPlan {
    let port = free_local_port();
    let mut plan = ultra(goal, profile, phases);
    for phase in &mut plan.phases {
        phase.prompt = format!("{} Use port {port}.", phase.prompt);
    }
    plan
}

fn step_plan_reply(steps: Vec<PlanStep>) -> anyhow::Result<AssistantReply> {
    Ok(AssistantReply::text(serde_json::to_string(&plan(steps))?))
}

fn setup_step(path: &str) -> PlanStep {
    PlanStep {
        kind: "setup".to_string(),
        verify: vec![format!("test -f {path}")],
        ..implement_step("write-file", path)
    }
}

fn refusal_totals(run: &PlanRun) -> Vec<u64> {
    run.named("tool_validation_error")
        .iter()
        .filter(|event| event["error_kind"] == "dangerous_command")
        .map(|event| event["dangerous_command_run_total"].as_u64().unwrap_or(0))
        .collect()
}

struct UltraRun {
    run: PlanRun,
    planner_unused: usize,
    execution_unused: usize,
}

fn run_ultra(
    dir: tempfile::TempDir,
    cfg: &Config,
    plan: &UltraPlan,
    planner: Vec<anyhow::Result<AssistantReply>>,
    execution: Vec<anyhow::Result<AssistantReply>>,
) -> UltraRun {
    let mut planner = ScriptedClient::new(planner);
    let mut execution = ScriptedClient::new(execution);
    let result = run_ultra_plan_with_ui(&mut planner, &mut execution, plan, cfg, &NOOP_UI)
        .map_err(|err| err.to_string());
    UltraRun {
        run: PlanRun { dir, result },
        planner_unused: planner.unused(),
        execution_unused: execution.unused(),
    }
}

/// P1-1: each UltraPlan phase runs its own StepPlan. Two refusals in the first
/// phase and one in the second are the run's third, so the second phase stops.
#[test]
fn the_run_total_spans_ultra_plan_phases() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let outcome = run_ultra(
        dir,
        &cfg,
        &ultra("Create the requested files.", "generic", &["one", "two"]),
        vec![
            step_plan_reply(vec![setup_step("first.txt")]),
            step_plan_reply(vec![setup_step("second.txt")]),
        ],
        vec![
            bash_reply("rm -rf .tmp_dupcheck"),
            bash_reply("cat /etc/passwd"),
            write_reply("first.txt"),
            final_reply(),
            bash_reply("sudo ls"),
            write_reply("second.txt"),
        ],
    );
    let run = &outcome.run;
    assert!(run.result.is_err(), "{:?}", run.result);
    assert_eq!(refusal_totals(run), vec![1, 2, 3], "{:?}", run.events());
    assert_eq!(outcome.planner_unused, 0, "{:?}", run.events());
    assert_eq!(outcome.execution_unused, 1, "{:?}", run.events());
    assert!(run.read("second.txt").is_none());
}

/// P1-1: final acceptance repair runs after every phase guard has dropped. It
/// still counts against the run that the phases already spent.
#[test]
fn the_run_total_spans_final_acceptance_repair() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    cfg.completion_contract_path = Some(contract(dir.path(), &["needed.txt"], &[]));
    let outcome = run_ultra(
        dir,
        &cfg,
        &ultra("Create the requested files.", "generic", &["one", "two"]),
        vec![
            step_plan_reply(vec![setup_step("first.txt")]),
            step_plan_reply(vec![setup_step("second.txt")]),
        ],
        vec![
            bash_reply("rm -rf .tmp_dupcheck"),
            write_reply("first.txt"),
            final_reply(),
            write_reply("second.txt"),
            final_reply(),
            bash_reply("cat /etc/passwd"),
            bash_reply("sudo ls"),
            write_reply("needed.txt"),
        ],
    );
    let run = &outcome.run;
    assert!(run.result.is_err(), "{:?}", run.result);
    assert!(
        !run.named("final_acceptance_repair_start").is_empty(),
        "{:?}",
        run.events()
    );
    assert_eq!(refusal_totals(run), vec![1, 2, 3], "{:?}", run.events());
    assert_eq!(outcome.execution_unused, 1, "{:?}", run.events());
    assert!(run.read("needed.txt").is_none());
}

fn contract(root: &Path, paths: &[&str], commands: &[&str]) -> PathBuf {
    let path = root.join("completion-contract.json");
    std::fs::write(
        &path,
        json!({ "required_paths": paths, "verify_commands": commands }).to_string(),
    )
    .unwrap();
    path
}

/// A reply that only reads, so a repair turn ends without a source change.
fn read_reply(path: &str) -> anyhow::Result<AssistantReply> {
    Ok(AssistantReply {
        content: String::new(),
        tool_calls: vec![ToolCall::new("Read", json!({ "path": path }))],
        prompt_tokens: None,
        completion_tokens: None,
    })
}

fn writes_reply(files: &[(&str, &str)]) -> anyhow::Result<AssistantReply> {
    Ok(AssistantReply {
        content: String::new(),
        tool_calls: files
            .iter()
            .map(|(path, content)| {
                ToolCall::new("Write", json!({ "path": path, "content": content }))
            })
            .collect(),
        prompt_tokens: None,
        completion_tokens: None,
    })
}

/// `turns` repair turns that look at the page and change nothing.
fn text_turns(count: usize) -> Vec<anyhow::Result<AssistantReply>> {
    (0..count)
        .map(|_| Ok(AssistantReply::text("The page needs a change.")))
        .collect()
}

fn no_change_turns(turns: usize) -> Vec<anyhow::Result<AssistantReply>> {
    (0..turns)
        .flat_map(|_| {
            [
                read_reply("src/app/page.tsx"),
                Ok(AssistantReply::text("No source behavior changed.")),
            ]
        })
        .collect()
}

/// Three differently spelled refusals, then a reply a stopped run never asks for.
fn three_refusals_and_a_tail() -> Vec<anyhow::Result<AssistantReply>> {
    vec![
        bash_reply("rm -rf .tmp_dupcheck"),
        bash_reply("cat /etc/passwd"),
        bash_reply("sudo ls"),
        write_reply("tail.txt"),
    ]
}

const PACKAGE_JSON: &str = r#"{"dependencies":{"next":"^14.2.0","react":"^18.3.0","react-dom":"^18.3.0"},"devDependencies":{"typescript":"^5.5.0","@types/node":"^20.14.0","@types/react":"^18.3.0","@types/react-dom":"^18.3.0","tailwindcss":"^3.4.19","postcss":"^8.5.15","autoprefixer":"^10.4.20"},"scripts":{"build":"next build","dev":"next dev -p 3011","start":"next start -p 3011"}}"#;
const TSCONFIG: &str = r#"{"compilerOptions":{"target":"ES2017","lib":["dom","dom.iterable","esnext"],"allowJs":true,"skipLibCheck":true,"strict":true,"noEmit":true,"esModuleInterop":true,"module":"esnext","moduleResolution":"bundler","resolveJsonModule":true,"isolatedModules":true,"jsx":"preserve","incremental":true,"plugins":[{"name":"next"}],"baseUrl":".","paths":{"@/*":["./src/*"]}},"include":["next-env.d.ts","**/*.ts","**/*.tsx",".next/types/**/*.ts"],"exclude":["node_modules"]}"#;
const POSTCSS: &str = "module.exports = { plugins: { tailwindcss: {}, autoprefixer: {} } };\n";
const TAILWIND: &str = "import type { Config } from 'tailwindcss';\nconst config: Config = { content: ['./src/pages/**/*.{js,ts,jsx,tsx,mdx}', './src/components/**/*.{js,ts,jsx,tsx,mdx}', './src/app/**/*.{js,ts,jsx,tsx,mdx}'], theme: { extend: {} }, plugins: [] };\nexport default config;\n";
const LAYOUT: &str = "import './globals.css';\nexport default function Layout({children}:{children:React.ReactNode}){return <html><body>{children}</body></html>;}";
const GLOBALS: &str = "@tailwind base;\n@tailwind components;\n@tailwind utilities;\n";
const GOOD_PAGE: &str = "export default function Page(){return <main>Static app</main>;}\n";
const BROKEN_PAGE: &str = "export default function Page(){\n  return (\n    <main>\nBROKEN_SYNTAX\n    </main>\n  );\n}\n";

/// A Next.js workspace whose fake `npm run build` fails on `BROKEN_SYNTAX` and
/// reports it as one compile error in the page.
#[cfg(unix)]
fn write_static_workspace(root: &Path, page: &str) {
    for package in ["next", "tailwindcss", "postcss", "autoprefixer"] {
        let dir = root.join("node_modules").join(package);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("package.json"), "{}").unwrap();
    }
    std::fs::create_dir_all(root.join("node_modules/.bin")).unwrap();
    std::fs::create_dir_all(root.join("src/app")).unwrap();
    for (path, content) in [
        ("package.json", PACKAGE_JSON),
        ("tsconfig.json", TSCONFIG),
        ("postcss.config.js", POSTCSS),
        ("tailwind.config.ts", TAILWIND),
        ("src/app/layout.tsx", LAYOUT),
        ("src/app/globals.css", GLOBALS),
        ("src/app/global.d.ts", "declare module \"*.css\";\n"),
        ("src/app/page.tsx", page),
    ] {
        std::fs::write(root.join(path), content).unwrap();
    }
    let npm = format!(
        "#!/bin/sh\n\
if grep -q 'BROKEN_SYNTAX' src/app/page.tsx; then\n\
echo 'Failed to compile.' >&2\n\
echo './src/app/page.tsx' >&2\n\
echo 'Error:' >&2\n\
echo \"  x Expected ';', '}}' or <eof>\" >&2\n\
echo '   ,-[{}:4:1]' >&2\n\
echo ' 4 | BROKEN_SYNTAX' >&2\n\
echo '   | ^' >&2\n\
exit 1\n\
fi\n\
echo 'fake build ok'\n",
        root.join("src/app/page.tsx").display()
    );
    for (name, script) in [("npm", npm.as_str()), ("next", "#!/bin/sh\nexit 0\n")] {
        write_a_program_elsewhere(&root.join("node_modules/.bin").join(name), script);
    }
}

/// Writes a fake program from a child process, so no descriptor open for writing
/// can reach another test's forked child and fail its exec with `ETXTBSY`.
#[cfg(unix)]
fn write_a_program_elsewhere(path: &Path, script: &str) {
    let written = std::process::Command::new("/bin/sh")
        .args([
            "-c",
            r#"printf '%s' "$1" > "$2" && /bin/chmod 755 "$2""#,
            "sh",
        ])
        .arg(script)
        .arg(path)
        .env_clear()
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(written.status.success(), "{written:?}");
    assert_eq!(std::fs::read_to_string(path).unwrap(), script);
}

fn stop_count(run: &PlanRun) -> usize {
    run.named("loop_stop")
        .iter()
        .filter(|event| event["error_kind"] == "dangerous_command")
        .count()
}

/// The run ended at the cap, as its result, with nothing requested afterwards.
fn assert_ended_at_the_cap(run: &PlanRun, execution_unused: usize) {
    let err = run.result.as_ref().unwrap_err();
    assert!(
        err.contains("recoverable tool error repeated: dangerous_command"),
        "{err}\n{:?}",
        run.events()
    );
    assert_eq!(refusal_totals(run), vec![1, 2, 3], "{:?}", run.events());
    assert_eq!(stop_count(run), 1, "{:?}", run.events());
    assert_eq!(execution_unused, 1, "{:?}", run.events());
    assert!(run.read("tail.txt").is_none());
}

/// P1-2: the compile regeneration branch restores its file after a failed turn
/// and normally goes on repairing. At the cap it ends the step instead.
#[cfg(unix)]
#[test]
fn a_cap_stop_in_step_compile_regeneration_requests_no_further_turn() {
    let dir = tempfile::tempdir().unwrap();
    write_static_workspace(dir.path(), BROKEN_PAGE);
    let mut cfg = config(dir.path());
    cfg.profile = "nextjs".to_string();
    let step = PlanStep {
        verify: vec!["npm run build".to_string()],
        ..implement_step("build", "src/app/page.tsx")
    };
    let mut replies = vec![
        read_reply("src/app/page.tsx"),
        Ok(AssistantReply::text("inspected")),
    ];
    replies.extend(no_change_turns(2));
    replies.extend(three_refusals_and_a_tail());
    let mut client = ScriptedClient::new(replies);
    let result = run_step_plan_with_ui(&mut client, &plan(vec![step]), &cfg, &NOOP_UI)
        .map_err(|err| err.to_string());
    let run = PlanRun { dir, result };

    assert_ended_at_the_cap(&run, client.unused());
    assert!(
        run.named("repair_regeneration")
            .iter()
            .any(|event| event["reason"]
                .as_str()
                .unwrap_or_default()
                .starts_with("regeneration_turn_error")),
        "{:?}",
        run.events()
    );
    // The regeneration's cleanup still ran.
    assert_eq!(run.read("src/app/page.tsx").as_deref(), Some(BROKEN_PAGE));
}

/// P1-1: an intermediate invariant repair that stops at the cap ends the run.
/// It is not recorded as one more failed repair that the run carries on from.
#[cfg(unix)]
#[test]
fn a_cap_stop_in_invariant_repair_ends_the_ultra_run() {
    let dir = tempfile::tempdir().unwrap();
    write_static_workspace(dir.path(), GOOD_PAGE);
    let mut cfg = config(dir.path());
    cfg.profile = "nextjs".to_string();
    let scaffold = PlanStep {
        kind: "setup".to_string(),
        ..implement_step("scaffold", "next.config.js")
    };
    // `rootDir: src` breaks the phase invariant and has no deterministic remedy.
    let mut execution = vec![writes_reply(&[
        ("tsconfig.json", r#"{"compilerOptions":{"rootDir":"src"}}"#),
        ("next.config.js", "module.exports = {};\n"),
    ])];
    execution.extend(three_refusals_and_a_tail());
    let outcome = run_ultra(
        dir,
        &cfg,
        &ultra_on_free_port("Create a static Next.js page", "nextjs", &["one", "two"]),
        vec![step_plan_reply(vec![scaffold])],
        execution,
    );

    assert!(
        !outcome.run.named("profile_invariant_repair").is_empty(),
        "{:?}",
        outcome.run.events()
    );
    assert_ended_at_the_cap(&outcome.run, outcome.execution_unused);
}

fn static_phase(kind: &str) -> anyhow::Result<AssistantReply> {
    step_plan_reply(vec![PlanStep {
        kind: kind.to_string(),
        ..implement_step("update-static-page", "src/app/page.tsx")
    }])
}

#[cfg(unix)]
fn run_static_final_acceptance(
    final_page: &str,
    required_evidence: &[&str],
    execution_tail: Vec<anyhow::Result<AssistantReply>>,
) -> UltraRun {
    let dir = tempfile::tempdir().unwrap();
    write_static_workspace(dir.path(), GOOD_PAGE);
    let mut cfg = config(dir.path());
    cfg.profile = "generic".to_string();
    let path = dir.path().join("completion-contract.json");
    std::fs::write(
        &path,
        json!({
            "required_paths": ["src/app/page.tsx"],
            "verify_commands": ["npm run build"],
            "profile": "nextjs",
            "goal": "Create a static Next.js page",
            "required_capabilities": [],
            "required_evidence": required_evidence,
            "verify_repair_cap": 2
        })
        .to_string(),
    )
    .unwrap();
    cfg.completion_contract_path = Some(path);
    let mut execution = vec![
        writes_reply(&[("src/app/page.tsx", GOOD_PAGE)]),
        writes_reply(&[("src/app/page.tsx", final_page)]),
    ];
    execution.extend(execution_tail);
    run_ultra(
        dir,
        &cfg,
        &ultra_on_free_port("Create a static Next.js page", "nextjs", &["one", "two"]),
        vec![static_phase("setup"), static_phase("setup")],
        execution,
    )
}

/// P1-1: final acceptance's compile regeneration absorbs a failed turn and goes
/// on to rollback. At the cap it ends the run instead.
#[cfg(unix)]
#[test]
fn a_cap_stop_in_final_compile_regeneration_ends_the_ultra_run() {
    let mut tail = text_turns(6);
    tail.extend(three_refusals_and_a_tail());
    let outcome = run_static_final_acceptance(BROKEN_PAGE, &["implementation_artifact"], tail);

    assert_ended_at_the_cap(&outcome.run, outcome.execution_unused);
    assert!(
        outcome.run.named("compile_rollback_skipped").is_empty()
            && outcome.run.named("compile_rollback_applied").is_empty(),
        "{:?}",
        outcome.run.events()
    );
}

/// P1-1: the evidence regeneration does the same, and no later repair or
/// regeneration asks for another turn.
#[cfg(unix)]
#[test]
fn a_cap_stop_in_final_evidence_regeneration_ends_the_ultra_run() {
    let mut tail = text_turns(6);
    tail.extend(three_refusals_and_a_tail());
    let outcome =
        run_static_final_acceptance(GOOD_PAGE, &["restart_or_recoverable_state_evidence"], tail);

    assert_ended_at_the_cap(&outcome.run, outcome.execution_unused);
}

/// P1-3b: a direct Bash call that references a credential and is structurally
/// dangerous keeps the registry's sensitive-path refusal and is not counted.
#[test]
fn a_direct_credential_reference_is_not_counted_as_dangerous() {
    let run = run_plan(
        &plan(vec![implement_step("a", "a.txt")]),
        vec![
            bash_reply("cat .env && rm -rf /tmp/outside"),
            write_reply("a.txt"),
            final_reply(),
        ],
    );

    assert_eq!(run.dangerous_total(), 0, "{:?}", run.events());
    assert!(
        !run.events()
            .iter()
            .any(|event| event["error_kind"] == "bash_path_confinement_error"
                || event["policy_error_kind"] == "bash_path_confinement_error"),
        "{:?}",
        run.events()
    );
}

/// A Verify step whose rewrite would drop the refused text runs nothing: not the
/// raw command, and not the rewritten one that updates the workspace.
#[test]
fn a_rewritten_verify_command_with_a_raw_refusal_changes_nothing() {
    for (command, counted) in [
        ("touch marker.txt || echo \"sudo \"", 1),
        ("touch marker.txt || echo \".env\"", 0),
    ] {
        let run = run_plan(
            &plan(vec![verify_step("verify-step", "test -f marker.txt")]),
            vec![bash_reply(command), final_reply()],
        );
        assert_eq!(
            run.dangerous_total(),
            counted,
            "{command} {:?}",
            run.events()
        );
        assert!(
            !run.named("tool_execute")
                .iter()
                .any(|event| event["name"] == "Bash" && event["status"] == "ok"),
            "{command} {:?}",
            run.events()
        );
        assert!(run.read("marker.txt").is_none(), "{command}");
    }
}

/// A rewritten Verify segment refused for the structural policy joins the same
/// run total, so three of them end the run with nothing run. The raw text holds
/// no rule: only the refusing place sees the folder behind the alias.
#[cfg(unix)]
#[test]
fn rewritten_segment_refusals_reach_the_run_cap() {
    let (run, execution_unused) = run_rewritten_segments("keep/etc/passwd-dir");
    assert_ended_at_the_cap(&run, execution_unused);
}

/// Issue #1662: when only an environment listing matches the rewritten segment,
/// the refusals are listings.
#[cfg(unix)]
#[test]
fn rewritten_segment_listings_reach_the_listing_streak() {
    let (run, execution_unused) = run_rewritten_segments("printenv-dir");
    assert_ended_at_the_listing_streak(&run);
    assert_eq!(execution_unused, 1, "{:?}", run.events());
}

/// Three Verify commands that reach `target` through an alias, so the raw text
/// shows no rule and the rewritten segment does. Returns the run and the unused
/// replies.
#[cfg(unix)]
fn run_rewritten_segments(target: &str) -> (PlanRun, usize) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join(target)).unwrap();
    std::os::unix::fs::symlink(root.join(target), root.join("alias")).unwrap();
    let replies = ["one", "two", "three"]
        .iter()
        .map(|name| bash_reply(&format!("cd {}/alias && touch {name}", root.display())))
        .chain([write_reply("tail.txt")])
        .collect();
    let mut client = ScriptedClient::new(replies);
    let result = run_step_plan_with_ui(
        &mut client,
        &plan(vec![verify_step("verify-step", "test -f never.txt")]),
        &config(&root),
        &NOOP_UI,
    )
    .map_err(|err| err.to_string());
    let run = PlanRun { dir, result };

    assert!(run.named("verify_command_substituted").is_empty());
    for name in ["one", "two", "three"] {
        assert!(run.read(&format!("{target}/{name}")).is_none(), "{name}");
    }
    (run, client.unused())
}

/// Runs an UltraPlan through the automatic-recovery entry point. The completion
/// contract fails before recovery, so an eligible failure starts a Recovery Plan.
fn run_with_auto_recovery(
    planner: Vec<anyhow::Result<AssistantReply>>,
    execution: Vec<anyhow::Result<AssistantReply>>,
) -> UltraRun {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut cfg = config(&root);
    cfg.recovery_plan_auto_runs = 2;
    // Runtime records stay out of the source the recovery preflight audits.
    std::fs::create_dir_all(root.join(".commandagent")).unwrap();
    let events = root.join(".commandagent/events.jsonl");
    cfg.eval_events_path = Some(events.clone());
    cfg.state_dir = root.join(".commandagent/state");
    // A contract needs a goal before a failed observation can bind a handoff.
    let contract_path = root.join("completion-contract.json");
    let bound = json!({
        "goal": "Create the requested files.",
        "required_paths": ["needed.txt"],
        "verify_commands": ["test -f needed.txt"],
    });
    std::fs::write(&contract_path, bound.to_string()).unwrap();
    cfg.completion_contract_path = Some(contract_path);
    let mut planner = ScriptedClient::new(planner);
    let mut execution = ScriptedClient::new(execution);
    let result = commandagent::planner::auto_recovery::run_plan_with_ui(
        &mut planner,
        &mut execution,
        &ultra("Create the requested files.", "generic", &["one", "two"]),
        &cfg,
        &NOOP_UI,
    )
    .map_err(|err| format!("{err:#}"));
    let recorded = std::fs::read(&events).unwrap();
    std::fs::write(dir.path().join("events.jsonl"), recorded).unwrap();
    UltraRun {
        run: PlanRun { dir, result },
        planner_unused: planner.unused(),
        execution_unused: execution.unused(),
    }
}

fn recovery_plan_replies(count: usize) -> Vec<anyhow::Result<AssistantReply>> {
    (0..count)
        .map(|_| step_plan_reply(vec![setup_step("needed.txt")]))
        .collect()
}

fn recovery_stop_reasons(run: &PlanRun) -> Vec<String> {
    run.named("recovery_plan_auto_run_stopped")
        .iter()
        .filter_map(|event| event["recovery_plan_auto_run_stop_reason"].as_str())
        .map(str::to_string)
        .collect()
}

/// Two refusals, then an ordinary failure that automatic recovery retries. The
/// Recovery Plan's first refusal is the run's third: the count is not reset.
#[test]
fn automatic_recovery_keeps_the_count_of_the_initial_execution() {
    let outcome = run_with_auto_recovery(
        recovery_plan_replies(2),
        vec![
            bash_reply("rm -rf .tmp_dupcheck"),
            bash_reply("cat /etc/passwd"),
            Err(anyhow::anyhow!("scripted ordinary failure")),
            bash_reply("sudo ls"),
            write_reply("tail.txt"),
        ],
    );
    let run = &outcome.run;

    assert_eq!(
        run.named("recovery_plan_auto_run_start").len(),
        1,
        "{:?}\n{:?}",
        run.result,
        run.events()
    );
    assert!(run.result.is_err(), "{:?}", run.result);
    assert_eq!(refusal_totals(run), vec![1, 2, 3], "{:?}", run.events());
    assert_eq!(stop_count(run), 1, "{:?}", run.events());
    assert_eq!(
        recovery_stop_reasons(run),
        vec!["dangerous_command_limit"],
        "{:?}",
        run.events()
    );
    assert_eq!(outcome.execution_unused, 1, "{:?}", run.events());
    assert_eq!(outcome.planner_unused, 0, "{:?}", run.events());
    assert!(run.read("tail.txt").is_none());
}

/// A run stopped at the cap is refused before the pre-recovery observation: no
/// Recovery Plan starts and neither client is asked for anything more.
#[test]
fn a_cap_stop_is_not_retried_by_automatic_recovery() {
    let outcome = run_with_auto_recovery(recovery_plan_replies(2), three_refusals_and_a_tail());
    let run = &outcome.run;

    assert_ended_at_the_cap(run, outcome.execution_unused);
    assert_eq!(outcome.planner_unused, 1, "{:?}", run.events());
    assert!(
        run.named("recovery_plan_auto_run_start").is_empty()
            && run.named("recovery_preflight_observation").is_empty()
            && run
                .named("recovery_observation_effect_policy_bound")
                .is_empty(),
        "{:?}",
        run.events()
    );
    assert_eq!(
        recovery_stop_reasons(run),
        vec!["dangerous_command_limit"],
        "{:?}",
        run.events()
    );
}

// Issue #1662: the listing counts have the same plan-run scope as the old total.

fn listing_events(run: &PlanRun, field: &str) -> Vec<u64> {
    run.named("tool_validation_error")
        .iter()
        .filter(|event| event["error_kind"] == "environment_listing")
        .map(|event| event[field].as_u64().unwrap_or(0))
        .collect()
}

fn listing_stops(run: &PlanRun) -> Vec<Value> {
    run.named("loop_stop")
        .into_iter()
        .filter(|event| event["error_kind"] == "environment_listing")
        .collect()
}

fn assert_ended_at_the_listing_streak(run: &PlanRun) {
    let err = run.result.as_ref().unwrap_err();
    assert!(
        err.contains("recoverable tool error repeated: environment_listing"),
        "{err}\n{:?}",
        run.events()
    );
    assert_eq!(
        listing_events(run, "environment_listing_run_total"),
        vec![1, 2, 3],
        "{:?}",
        run.events()
    );
    let stops = listing_stops(run);
    assert_eq!(stops.len(), 1, "{:?}", run.events());
    assert_eq!(stops[0]["environment_listing_streak"], 3);
    assert!(run.read("tail.txt").is_none());
}

#[test]
fn the_listing_total_spans_steps() {
    let run = run_plan(
        &plan(vec![
            implement_step("first", "first.txt"),
            implement_step("second", "second.txt"),
        ]),
        vec![
            bash_reply("printenv"),
            write_reply("first.txt"),
            final_reply(),
            bash_reply("env | sort"),
            write_reply("second.txt"),
            final_reply(),
        ],
    );
    assert!(run.result.is_ok(), "{:?}", run.result);
    assert_eq!(
        listing_events(&run, "environment_listing_run_total"),
        vec![1, 2],
        "{:?}",
        run.events()
    );
}

#[test]
fn the_listing_total_spans_final_acceptance_repair() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    cfg.completion_contract_path = Some(contract(dir.path(), &["needed.txt"], &[]));
    let outcome = run_ultra(
        dir,
        &cfg,
        &ultra("Create the requested files.", "generic", &["one", "two"]),
        vec![
            step_plan_reply(vec![setup_step("first.txt")]),
            step_plan_reply(vec![setup_step("second.txt")]),
        ],
        vec![
            bash_reply("printenv"),
            write_reply("first.txt"),
            final_reply(),
            write_reply("second.txt"),
            final_reply(),
            bash_reply("env | sort"),
            bash_reply("printenv"),
            write_reply("needed.txt"),
            final_reply(),
        ],
    );
    let run = &outcome.run;
    assert_eq!(
        listing_events(run, "environment_listing_run_total"),
        vec![1, 2, 3],
        "{:?}",
        run.events()
    );
}

#[test]
fn three_verify_listings_stop_the_run_without_executing() {
    let run = run_plan(
        &plan(vec![verify_step("verify-step", "test -f never.txt")]),
        vec![
            bash_reply("printenv && git status --short"),
            bash_reply("env | sort && git status --short"),
            bash_reply("ENV | SORT"),
            write_reply("tail.txt"),
        ],
    );
    assert_ended_at_the_listing_streak(&run);
    assert_eq!(refusal_totals(&run), Vec::<u64>::new());
    assert!(run.named("tool_execute").is_empty(), "{:?}", run.events());
}

#[test]
fn offline_network_commands_joined_with_listings_are_limited() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    cfg.offline = true;
    let mut client = ScriptedClient::new(vec![
        bash_reply("curl http://example.invalid; printenv"),
        bash_reply("printenv; npm install"),
        bash_reply("wget http://example.invalid && env | sort"),
        write_reply("tail.txt"),
    ]);
    let result = run_step_plan_with_ui(
        &mut client,
        &plan(vec![verify_step("verify-step", "test -f never.txt")]),
        &cfg,
        &NOOP_UI,
    )
    .map_err(|err| err.to_string());
    assert_ended_at_the_listing_streak(&PlanRun { dir, result });
}

#[test]
fn automatic_recovery_keeps_the_listing_counts_and_does_not_restart_after_the_stop() {
    let outcome = run_with_auto_recovery(
        recovery_plan_replies(2),
        vec![
            bash_reply("printenv"),
            bash_reply("env | sort"),
            Err(anyhow::anyhow!("scripted ordinary failure")),
            bash_reply("printenv"),
            write_reply("tail.txt"),
        ],
    );
    let run = &outcome.run;
    assert_eq!(
        run.named("recovery_plan_auto_run_start").len(),
        1,
        "{:?}",
        run.events()
    );
    assert_ended_at_the_listing_streak(run);
    assert_eq!(
        recovery_stop_reasons(run),
        vec!["dangerous_command_limit"],
        "{:?}",
        run.events()
    );
    assert_eq!(outcome.execution_unused, 1, "{:?}", run.events());
}

#[test]
fn a_listing_stop_is_not_retried_by_automatic_recovery() {
    let outcome = run_with_auto_recovery(
        recovery_plan_replies(2),
        vec![
            bash_reply("printenv"),
            bash_reply("env | sort"),
            bash_reply("printenv"),
            write_reply("tail.txt"),
        ],
    );
    let run = &outcome.run;
    assert_ended_at_the_listing_streak(run);
    assert!(
        run.named("recovery_plan_auto_run_start").is_empty(),
        "{:?}",
        run.events()
    );
    assert_eq!(
        recovery_stop_reasons(run),
        vec!["dangerous_command_limit"],
        "{:?}",
        run.events()
    );
}

/// Issue #1662: the three commands `issue458-recovery-finish` used for the old
/// limit, the listing second. The listing is not one of the three: the old total
/// is 2 and the step goes on.
#[test]
fn a_listing_between_two_old_refusals_leaves_the_old_total_at_two() {
    let run = run_plan(
        &plan(vec![implement_step("first", "first.txt")]),
        vec![
            bash_reply("rm -rf .tmp_dupcheck"),
            bash_reply("env | grep PATH"),
            bash_reply("sudo ls"),
            write_reply("first.txt"),
            final_reply(),
        ],
    );

    assert!(run.result.is_ok(), "{:?}\n{:?}", run.result, run.events());
    assert_eq!(refusal_totals(&run), vec![1, 2], "{:?}", run.events());
    assert!(
        run.named("loop_stop")
            .iter()
            .all(|event| event["error_kind"].is_null())
    );
    assert_eq!(run.read("first.txt").as_deref(), Some("ok\n"));
}

/// One reply holding eight listings with a successful call after each of the
/// first seven, so only the total can stop the run.
fn eight_listings_between_successes(
    listing: &str,
    success: impl Fn(usize) -> ToolCall,
) -> anyhow::Result<AssistantReply> {
    let mut calls = Vec::new();
    for index in 0..8 {
        calls.push(ToolCall::new("Bash", json!({ "command": listing })));
        if index < 7 {
            calls.push(success(index));
        }
    }
    Ok(AssistantReply {
        content: String::new(),
        tool_calls: calls,
        prompt_tokens: None,
        completion_tokens: None,
    })
}

fn assert_ended_at_the_listing_total(run: &PlanRun) {
    let err = run.result.as_ref().unwrap_err();
    assert!(
        err.contains("recoverable tool error repeated: environment_listing"),
        "{err}\n{:?}",
        run.events()
    );
    assert_eq!(
        listing_events(run, "environment_listing_run_total"),
        (1..=8).collect::<Vec<_>>(),
        "{:?}",
        run.events()
    );
    assert_eq!(
        listing_events(run, "environment_listing_streak"),
        vec![1; 8],
        "{:?}",
        run.events()
    );
    let stops = listing_stops(run);
    assert_eq!(stops.len(), 1, "{:?}", run.events());
    assert_eq!(stops[0]["dangerous_command_stop_kind"], "listing_total");
    assert!(run.read("tail.txt").is_none());
}

#[test]
fn a_stop_by_the_listing_total_is_not_retried_by_automatic_recovery() {
    let outcome = run_with_auto_recovery(
        recovery_plan_replies(2),
        vec![
            eight_listings_between_successes("printenv", |index| {
                ToolCall::new(
                    "Write",
                    json!({ "path": format!("note{index}.txt"), "content": "ok\n" }),
                )
            }),
            write_reply("tail.txt"),
        ],
    );
    let run = &outcome.run;
    assert_ended_at_the_listing_total(run);
    assert!(
        run.named("recovery_plan_auto_run_start").is_empty(),
        "{:?}",
        run.events()
    );
    assert_eq!(
        recovery_stop_reasons(run),
        vec!["dangerous_command_limit"],
        "{:?}",
        run.events()
    );
    assert_eq!(outcome.execution_unused, 1, "{:?}", run.events());
}

#[test]
fn the_listing_total_stops_a_verify_step_without_running_a_listing() {
    let run = run_plan(
        &plan(vec![verify_step("verify-step", "test -f never.txt")]),
        vec![
            eight_listings_between_successes("env | sort", |index| {
                ToolCall::new("Bash", json!({ "command": format!("test {index} -ge 0") }))
            }),
            write_reply("tail.txt"),
        ],
    );
    assert_ended_at_the_listing_total(&run);
    assert_eq!(run.named("tool_execute").len(), 7, "{:?}", run.events());
}
