#![cfg(unix)]

//! Issue #1610 round 3: build, browser, and interaction checks are decided
//! from real execution records at each of the three entry points.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OpenAiApi, PlanPreset, PromptLayout,
    Provider,
};
use commandagent::planner::runner::{run_step_plan, run_ultra_plan};
use commandagent::planner::step_plan::{PlanStep, StepPlan};
use commandagent::planner::ultra_plan::{UltraPhase, UltraPlan, render_ultra_plan};
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, ToolCall};
use commandagent::tools::registry::ToolSpec;
use commandagent::tui::NOOP_UI;
use commandagent::tui::slash::handle_command;
use serde_json::{Value, json};

const FAKE_PLAYWRIGHT: &str =
    include_str!("corpus/apps/editor-save-committed-readback/fixtures/fake-playwright.cjs");
const GOAL: &str = "Create an interactive calculator app";

fn nextjs_paths() -> Vec<String> {
    [
        "package.json",
        "tsconfig.json",
        "postcss.config.js",
        "tailwind.config.ts",
        "src/app/layout.tsx",
        "src/app/page.tsx",
        "src/app/globals.css",
        "src/app/global.d.ts",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

fn package_json(port: u16) -> String {
    format!(
        r#"{{"dependencies":{{"next":"^14.2.0","react":"^18.3.0","react-dom":"^18.3.0"}},"devDependencies":{{"typescript":"^5.5.0","@types/node":"^20.14.0","@types/react":"^18.3.0","@types/react-dom":"^18.3.0","tailwindcss":"^3.4.19","postcss":"^8.5.15","autoprefixer":"^10.4.20"}},"scripts":{{"build":"next build","dev":"next dev -p {port}","start":"next start -p {port}"}}}}"#
    )
}

fn tsconfig_json() -> &'static str {
    r#"{"compilerOptions":{"target":"ES2017","lib":["dom","dom.iterable","esnext"],"allowJs":true,"skipLibCheck":true,"strict":true,"noEmit":true,"esModuleInterop":true,"module":"esnext","moduleResolution":"bundler","resolveJsonModule":true,"isolatedModules":true,"jsx":"preserve","incremental":true,"plugins":[{"name":"next"}],"baseUrl":".","paths":{"@/*":["./src/*"]}},"include":["next-env.d.ts","**/*.ts","**/*.tsx",".next/types/**/*.ts"],"exclude":["node_modules"]}"#
}

fn layout_source() -> &'static str {
    "import './globals.css';\nexport default function Layout({children}:{children:React.ReactNode}){return <html><body>{children}</body></html>;}"
}

fn globals_css() -> &'static str {
    "@tailwind base;\n@tailwind components;\n@tailwind utilities;\n"
}

fn tailwind_config() -> &'static str {
    "import type { Config } from 'tailwindcss';\nconst config: Config = { content: ['./src/pages/**/*.{js,ts,jsx,tsx,mdx}', './src/components/**/*.{js,ts,jsx,tsx,mdx}', './src/app/**/*.{js,ts,jsx,tsx,mdx}'], theme: { extend: {} }, plugins: [] };\nexport default config;\n"
}

fn postcss_config() -> &'static str {
    "module.exports = { plugins: { tailwindcss: {}, autoprefixer: {} } };\n"
}

fn page_source() -> &'static str {
    r#""use client";
import { useState } from "react";
export default function Page() {
  const [count, setCount] = useState(0);
  const start = () => setCount((value) => value + 1);
  const restart = () => setCount(0);
  return (
    <main data-anvil-state={JSON.stringify({ count })}>
      <button data-anvil-action="primary" onClick={start}>Start</button>
      <button data-anvil-action="restart" onClick={restart}>Restart</button>
      <input data-anvil-action="input" value={count} onChange={(event) => setCount(Number(event.target.value) || 0)} />
      <p>Count {count}</p>
    </main>
  );
}
"#
}

fn write_tool(path: &str, content: &str) -> ToolCall {
    ToolCall::new("Write", json!({"path": path, "content": content}))
}

fn write_files_reply(port: u16) -> AssistantReply {
    AssistantReply {
        content: String::new(),
        tool_calls: vec![
            write_tool("package.json", &package_json(port)),
            write_tool("tsconfig.json", tsconfig_json()),
            write_tool("postcss.config.js", postcss_config()),
            write_tool("tailwind.config.ts", tailwind_config()),
            write_tool("src/app/page.tsx", page_source()),
            write_tool("src/app/layout.tsx", layout_source()),
            write_tool("src/app/globals.css", globals_css()),
            write_tool("src/app/global.d.ts", "declare module \"*.css\";\n"),
        ],
        prompt_tokens: None,
        completion_tokens: None,
    }
}

fn write_files_with_new_page_reply(port: u16) -> AssistantReply {
    let mut reply = write_files_reply(port);
    reply.tool_calls.push(write_tool(
        "src/app/new-page.tsx",
        "export default function NewPage(){return <main>Initial</main>;}\n",
    ));
    reply
}

fn write_page_reply() -> AssistantReply {
    AssistantReply {
        content: String::new(),
        tool_calls: vec![write_tool(
            "src/app/new-page.tsx",
            "export default function NewPage(){return <main>New page</main>;}\n",
        )],
        prompt_tokens: None,
        completion_tokens: None,
    }
}

fn tool_reply(tool_calls: Vec<ToolCall>) -> AssistantReply {
    AssistantReply {
        content: String::new(),
        tool_calls,
        prompt_tokens: None,
        completion_tokens: None,
    }
}

fn bash_reply(command: &str) -> AssistantReply {
    tool_reply(vec![ToolCall::new("Bash", json!({"command": command}))])
}

fn write_broken_page_reply() -> AssistantReply {
    tool_reply(vec![write_tool(
        "src/app/page.tsx",
        "// BROKEN_BUILD\nexport default function Page(){return <main>Broken</main>;}\n",
    )])
}

fn write_readme_reply() -> AssistantReply {
    tool_reply(vec![write_tool("README.md", "# notes\n")])
}

fn write_contract_file(root: &Path, name: &str, value: Value) -> PathBuf {
    let path = root.join(name);
    std::fs::write(&path, serde_json::to_string_pretty(&value).unwrap()).unwrap();
    path
}

fn config(root: PathBuf) -> Config {
    let events_path = root.join(".anvil/runs/test/events.jsonl");
    std::fs::create_dir_all(events_path.parent().unwrap()).unwrap();
    Config {
        state_dir: root.join("state"),
        workspace_root: root,
        eval_events_path: Some(events_path),
        completion_contract_path: None,
        yes: true,
        offline: false,
        context_budget: 1000,
        model: "m".to_string(),
        provider: Provider::Ollama,
        tool_protocol: None,
        openai_api: OpenAiApi::ChatCompletions,
        prompt_layout: PromptLayout::Stable,
        plan_preset: PlanPreset::None,
        intent_override: None,
        planner_model: "pm".to_string(),
        planner_provider: Provider::Ollama,
        planner_think: None,
        classifier_model: "cm".to_string(),
        classifier_provider: Provider::Ollama,
        openai_compatible: None,
        ollama_host: "http://localhost:11434".to_string(),
        ollama_think: None,
        lm_studio_host: "http://localhost:1234".to_string(),
        num_predict: 100,
        max_iterations: 6,
        recovery_plan_auto_runs: 0,
        chat_timeout_secs: 1,
        chat_timeout_source: "override:test".to_string(),
        field_sources: ConfigFieldSources::default(),
        chat_retries: 1,
        stream: false,
        resume: None,
        fresh_session: false,
        no_footer: false,
        narration: NarrationMode::Normal,
        profile: "nextjs".to_string(),
        profile_explicit: true,
        profile_inference: None,
        style: "default".to_string(),
        action: Action::Repl,
    }
}

#[derive(Clone)]
struct ScriptedClient {
    label: &'static str,
    replies: Arc<Mutex<Vec<AssistantReply>>>,
}

impl ScriptedClient {
    fn new(label: &'static str, replies: Vec<AssistantReply>) -> Self {
        Self {
            label,
            replies: Arc::new(Mutex::new(replies)),
        }
    }
}

impl ChatClient for ScriptedClient {
    fn label(&self) -> &str {
        self.label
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
        replies
            .pop()
            .ok_or_else(|| anyhow::anyhow!("{} fake replies exhausted", self.label))
    }
}

fn write_executable(path: &Path, content: &str) {
    std::fs::write(path, content).unwrap();
    let mut permissions = std::fs::metadata(path).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(path, permissions).unwrap();
}

fn install_fake_npm(root: &Path, blocked_build: bool) {
    install_fake_npm_for_steps(root, blocked_build, 1);
}

fn install_fake_npm_for_steps(root: &Path, blocked_build: bool, final_steps: usize) {
    if blocked_build {
        install_fake_npm_with_build(root, "echo 'blocked by test' >&2\nexit 1\n", final_steps);
    } else {
        install_fake_npm_with_build(root, default_fake_build_body(), final_steps);
    }
}

fn default_fake_build_body() -> &'static str {
    "echo build >> build-count.log\nif grep -q '\"event\":\"plan_step_completed\"' .anvil/runs/test/events.jsonl 2>/dev/null && grep -R \"BROKEN_BUILD\" src >/dev/null 2>&1; then\n  echo 'build failed: broken source' >&2\n  exit 1\nfi\necho 'fake build ok'\nexit 0\n"
}

fn install_fake_npm_with_build(root: &Path, build: &str, final_steps: usize) {
    let bin = root.join("node_modules/.bin");
    std::fs::create_dir_all(&bin).unwrap();
    for package in ["next", "tailwindcss", "postcss", "autoprefixer"] {
        let dir = root.join("node_modules").join(package);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("package.json"), "{}").unwrap();
    }
    let final_marker = format!(
        "if [ -f .anvil/runs/test/events.jsonl ] && [ \"$(grep -c '\"event\":\"plan_step_completed\"' .anvil/runs/test/events.jsonl)\" -ge {final_steps} ]; then echo build >> final-build-count.log; fi\n"
    );
    let script = format!(
        "#!/bin/sh\nif [ \"$1\" = \"run\" ] && [ \"$2\" = \"build\" ]; then\n{final_marker}{build}fi\nif [ \"$1\" = \"run\" ] && [ \"$2\" = \"start\" ]; then\n  exec node server.js\nfi\nif [ \"$1\" = \"run\" ] && [ \"$2\" = \"dev\" ]; then\n  exec node server.js\nfi\nif [ \"$1\" = \"install\" ]; then\n  exit 0\nfi\necho \"unexpected fake npm args: $*\" >&2\nexit 2\n"
    );
    write_executable(&bin.join("npm"), &script);
    write_executable(
        &bin.join("next"),
        &format!(
            "#!/bin/sh\nif [ \"$1\" = \"build\" ]; then\n  {final_marker}  echo build >> build-count.log\n  if grep -R \"BROKEN_BUILD\" src >/dev/null 2>&1; then\n    echo 'build failed: broken source' >&2\n    exit 1\n  fi\nfi\nexit 0\n"
        ),
    );
    write_executable(
        &bin.join("npx"),
        "#!/bin/sh\nif [ \"$1\" = \"next\" ] && [ \"$2\" = \"build\" ]; then\n  exec \"$(dirname \"$0\")/next\" build\nfi\nexec \"$@\"\n",
    );
    std::fs::write(
        root.join("server.js"),
        "const http = require(\"http\");\nconst port = Number(process.env.PORT || 3011);\nhttp.createServer((req, res) => { res.writeHead(200, {\"Content-Type\": \"text/html\"}); res.end(\"<!doctype html><title>App</title><main>App</main>\"); }).listen(port, \"127.0.0.1\");\n",
    )
    .unwrap();
}

fn build_count(root: &Path) -> usize {
    count_lines(&root.join("build-count.log"))
}

fn final_build_count(root: &Path) -> usize {
    count_lines(&root.join("final-build-count.log"))
}

fn count_lines(path: &Path) -> usize {
    std::fs::read_to_string(path)
        .map(|text| text.lines().filter(|line| !line.is_empty()).count())
        .unwrap_or(0)
}

fn install_fake_playwright(root: &Path) {
    let playwright = root.join("node_modules/playwright");
    std::fs::create_dir_all(&playwright).unwrap();
    std::fs::write(
        playwright.join("package.json"),
        "{\"name\":\"playwright\",\"version\":\"0.0.0-fake\",\"main\":\"index.js\"}\n",
    )
    .unwrap();
    std::fs::write(
        playwright.join("index.js"),
        FAKE_PLAYWRIGHT.replace("__SCENARIO__", "recorded_content_q"),
    )
    .unwrap();
}

fn write_browser_evidence(root: &Path, cfg: &Config) {
    let readiness = r#"{"ok":true,"http_status":200,"route_rendered":true}"#;
    let interaction = serde_json::to_string(&json!({
        "ok": true,
        "status": "passed",
        "probe_mode": "contract",
        "contract_hook_status": "usable",
        "contract_hooks": {
            "usable": true,
            "primary_present": true,
            "restart_present": true,
            "valid_state_count": 1
        },
        "action_hooks": ["primary", "restart"],
        "state_dimensions_changed": ["count"],
        "restart_hook_reachable_after_start": true,
        "restart_hook_count_after_start": 1,
        "interaction_success": true,
        "interaction_performed": true,
        "input_event_observed": true,
        "start_transition": true,
        "input_state_evaluated_after_start": true,
        "input_state_change": true,
        "state_changed": true,
        "visible_state_changed": true,
        "steps": [
            "surface_visible",
            "start_transition",
            "control_input_dispatched",
            "input_state_evaluated_after_start",
            "input_state_change",
            "recovery_transition"
        ],
        "before_marker": "count=0",
        "after_marker": "count=1",
        "input_before_marker": "count=1",
        "input_after_marker": "count=2",
        "recovery_transition": true,
        "recovery_transition_status": "observed",
        "duration_ms": 19
    }))
    .unwrap();
    let mut dirs = vec![root.to_path_buf()];
    if let Some(run_dir) = cfg.eval_events_path.as_ref().and_then(|path| path.parent()) {
        dirs.push(run_dir.to_path_buf());
    }
    for dir in dirs {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("browser-readiness.json"), readiness).unwrap();
        std::fs::write(dir.join("browser-interaction.json"), &interaction).unwrap();
        std::fs::write(dir.join("interaction-evidence.json"), &interaction).unwrap();
    }
}

fn free_local_port() -> u16 {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.local_addr().unwrap().port()
}

fn plan_step_plan(goal: &str, steps: Vec<PlanStep>) -> StepPlan {
    let mut plan = StepPlan {
        goal: goal.to_string(),
        steps,
    };
    if plan.steps.is_empty() {
        plan.steps.push(PlanStep {
            id: "create-app".to_string(),
            kind: "implement".to_string(),
            expected_result: "pass".to_string(),
            instruction: "Create the calculator app".to_string(),
            expected_paths: nextjs_paths(),
            verify: Vec::new(),
        });
    }
    plan
}

fn single_step_plan(goal: &str, verify: Vec<String>) -> StepPlan {
    plan_step_plan(
        goal,
        vec![PlanStep {
            id: "create-app".to_string(),
            kind: "implement".to_string(),
            expected_result: "pass".to_string(),
            instruction: "Create the calculator app".to_string(),
            expected_paths: nextjs_paths(),
            verify,
        }],
    )
}

fn finish_step_plan(goal: &str) -> StepPlan {
    StepPlan {
        goal: goal.to_string(),
        steps: vec![PlanStep {
            id: "finish".to_string(),
            kind: "implement".to_string(),
            expected_result: "pass".to_string(),
            instruction: "Finish the calculator app".to_string(),
            expected_paths: vec!["src/app/page.tsx".to_string()],
            verify: Vec::new(),
        }],
    }
}

fn ultra_plan(goal: &str) -> UltraPlan {
    UltraPlan {
        goal: goal.to_string(),
        profile: "nextjs".to_string(),
        style: "default".to_string(),
        intent: "create".to_string(),
        phases: vec![
            UltraPhase {
                id: "implement".to_string(),
                prompt: "Implement the calculator app".to_string(),
            },
            UltraPhase {
                id: "finish".to_string(),
                prompt: "Finish the calculator app".to_string(),
            },
        ],
    }
}

fn event_values(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect()
}

fn last_event<'a>(events: &'a [Value], name: &str) -> &'a Value {
    events
        .iter()
        .rev()
        .find(|event| event["event"] == name)
        .unwrap_or_else(|| panic!("no {name} event in {events:#?}"))
}

fn assert_full_without_build_reason(event: &Value) {
    assert_eq!(
        event["final_acceptance_status"], "full_success",
        "{event:#?}"
    );
    assert_eq!(event["release_gate_status"], "pass", "{event:#?}");
    let reasons = event["release_gate_reasons"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        !reasons
            .iter()
            .any(|reason| reason.as_str() == Some("required_check_not_run:build")),
        "{event:#?}"
    );
}

fn assert_build_not_run_reason(event: &Value) {
    assert_ne!(
        event["final_acceptance_status"], "full_success",
        "{event:#?}"
    );
    let reasons = event["release_gate_reasons"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        reasons
            .iter()
            .any(|reason| reason.as_str() == Some("required_check_not_run:build")),
        "{event:#?}"
    );
}

#[test]
fn plan_run_entrance_build_browser_interaction_pass_is_full() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_local_port();
    let cfg = config(dir.path().to_path_buf());
    install_fake_npm(dir.path(), false);
    write_browser_evidence(dir.path(), &cfg);
    let goal = format!("{GOAL} on port {port}");
    let plan = single_step_plan(&goal, Vec::new());
    let mut execution = ScriptedClient::new("exec", vec![write_files_reply(port)]);
    let output = run_step_plan(&mut execution, &plan, &cfg).unwrap();
    assert!(output.contains("plan-run complete"), "{output}");
    assert_eq!(build_count(dir.path()), 1);
    assert_eq!(final_build_count(dir.path()), 1);
    let events = event_values(cfg.eval_events_path.as_ref().unwrap());
    let event = last_event(&events, "plan_final_contract");
    assert_full_without_build_reason(event);
}

#[test]
fn ultra_plan_run_entrance_build_browser_interaction_pass_is_full() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_local_port();
    let cfg = config(dir.path().to_path_buf());
    install_fake_npm_for_steps(dir.path(), false, 2);
    install_fake_playwright(dir.path());
    let goal = format!("{GOAL} on port {port}");
    let step_plan = single_step_plan(&goal, Vec::new());
    let step_json = serde_json::to_string(&step_plan).unwrap();
    let finish_json = serde_json::to_string(&finish_step_plan(&goal)).unwrap();
    let plan = ultra_plan(&goal);
    let mut planner = ScriptedClient::new(
        "planner",
        vec![
            AssistantReply::text(finish_json),
            AssistantReply::text(step_json),
        ],
    );
    let mut execution = ScriptedClient::new(
        "exec",
        vec![
            AssistantReply::text("done"),
            write_page_reply(),
            AssistantReply::text("done"),
            write_files_reply(port),
        ],
    );
    let output = run_ultra_plan(&mut planner, &mut execution, &plan, &cfg).unwrap();
    assert!(output.contains("ultra-plan-run complete"), "{output}");
    assert_eq!(build_count(dir.path()), 1);
    assert_eq!(final_build_count(dir.path()), 1);
    let events = event_values(cfg.eval_events_path.as_ref().unwrap());
    let event = last_event(&events, "ultra_final_acceptance");
    assert_full_without_build_reason(event);
}

#[test]
fn create_request_after_confirmation_build_browser_interaction_pass_is_full() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_local_port();
    let cfg = config(dir.path().to_path_buf());
    install_fake_npm_for_steps(dir.path(), false, 2);
    install_fake_playwright(dir.path());
    let goal = format!("{GOAL} on port {port}");
    let plan = ultra_plan(&goal);
    let step_plan = single_step_plan(&goal, Vec::new());
    let step_json = serde_json::to_string(&step_plan).unwrap();
    let finish_json = serde_json::to_string(&finish_step_plan(&goal)).unwrap();
    let mut planner = ScriptedClient::new(
        "planner",
        vec![
            AssistantReply::text(finish_json),
            AssistantReply::text(step_json),
            AssistantReply::text(render_ultra_plan(&plan)),
        ],
    );
    let mut execution = ScriptedClient::new(
        "exec",
        vec![
            AssistantReply::text("done"),
            write_page_reply(),
            AssistantReply::text("done"),
            write_files_reply(port),
        ],
    );
    let command = format!("/ultra-plan-run --profile nextjs {goal}");
    let output = handle_command(&command, &cfg, &mut planner, &mut execution, &NOOP_UI).unwrap();
    assert!(output.contains("ultra-plan-run complete"), "{output}");
    assert_eq!(build_count(dir.path()), 1);
    assert_eq!(final_build_count(dir.path()), 1);
    let events = event_values(cfg.eval_events_path.as_ref().unwrap());
    let event = last_event(&events, "ultra_final_acceptance");
    assert_full_without_build_reason(event);
}

#[test]
fn plan_run_step_build_then_source_change_rebuilds_and_is_full() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_local_port();
    let cfg = config(dir.path().to_path_buf());
    install_fake_npm(dir.path(), false);
    write_browser_evidence(dir.path(), &cfg);
    let goal = format!("{GOAL} on port {port}");
    let plan = plan_step_plan(
        &goal,
        vec![
            PlanStep {
                id: "build-app".to_string(),
                kind: "implement".to_string(),
                expected_result: "pass".to_string(),
                instruction: "Create and build the app".to_string(),
                expected_paths: nextjs_paths(),
                verify: vec!["npm run build".to_string()],
            },
            PlanStep {
                id: "edit-app".to_string(),
                kind: "implement".to_string(),
                expected_result: "pass".to_string(),
                instruction: "Add a source file after the build".to_string(),
                expected_paths: vec!["src/app/new-page.tsx".to_string()],
                verify: Vec::new(),
            },
        ],
    );
    let mut execution = ScriptedClient::new(
        "exec",
        vec![
            AssistantReply::text("done"),
            write_page_reply(),
            AssistantReply::text("done"),
            write_files_with_new_page_reply(port),
        ],
    );
    let output = run_step_plan(&mut execution, &plan, &cfg).unwrap();
    assert!(output.contains("plan-run complete"), "{output}");
    assert_eq!(build_count(dir.path()), 2);
    assert_eq!(final_build_count(dir.path()), 1);
    let events = event_values(cfg.eval_events_path.as_ref().unwrap());
    let event = last_event(&events, "plan_final_contract");
    assert_full_without_build_reason(event);
}

#[test]
fn plan_run_blocked_build_names_build_not_run() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_local_port();
    let mut cfg = config(dir.path().to_path_buf());
    install_fake_npm(dir.path(), true);
    write_browser_evidence(dir.path(), &cfg);
    let contract_path = dir.path().join("completion-contract.json");
    std::fs::write(
        &contract_path,
        serde_json::to_string_pretty(&json!({
            "required_paths": ["src/app/page.tsx"],
            "verify_commands": ["npm run build"],
            "profile": "nextjs",
            "goal": format!("{GOAL} on port {port}"),
            "required_capabilities": [],
            "required_evidence": ["implementation_artifact"],
            "verify_repair_cap": 2
        }))
        .unwrap(),
    )
    .unwrap();
    cfg.completion_contract_path = Some(contract_path);
    let goal = format!("{GOAL} on port {port}");
    let mut plan = single_step_plan(&goal, Vec::new());
    plan.steps[0].kind = "setup".to_string();
    let mut execution = ScriptedClient::new(
        "exec",
        vec![AssistantReply::text("done"), write_files_reply(port)],
    );
    let result = run_step_plan(&mut execution, &plan, &cfg);
    assert!(
        result.is_err(),
        "blocked build must not pass the final contract"
    );
    let events = event_values(cfg.eval_events_path.as_ref().unwrap());
    let event = last_event(&events, "plan_final_contract");
    assert!(
        event["primary_reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("build_verify_blocked")),
        "{event:#?}"
    );
    assert_build_not_run_reason(event);
}

#[test]
fn plan_run_without_step_build_runs_final_build_and_is_full() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_local_port();
    let cfg = config(dir.path().to_path_buf());
    install_fake_npm(dir.path(), false);
    write_browser_evidence(dir.path(), &cfg);
    let goal = format!("{GOAL} on port {port}");
    let plan = single_step_plan(&goal, Vec::new());
    let mut execution = ScriptedClient::new(
        "exec",
        vec![AssistantReply::text("done"), write_files_reply(port)],
    );
    let output = run_step_plan(&mut execution, &plan, &cfg).unwrap();
    assert!(output.contains("plan-run complete"), "{output}");
    assert_eq!(final_build_count(dir.path()), 1);
    let events = event_values(cfg.eval_events_path.as_ref().unwrap());
    let event = last_event(&events, "plan_final_contract");
    assert_full_without_build_reason(event);
}

#[test]
fn plan_run_final_build_runs_exactly_once_for_contract_variants() {
    for (label, commands) in [
        ("contract_without_build", Some(Vec::<String>::new())),
        (
            "contract_with_npm_build",
            Some(vec!["npm run build".to_string()]),
        ),
        (
            "contract_with_npx_next_build",
            Some(vec!["npx next build".to_string()]),
        ),
        ("no_contract", None),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let port = free_local_port();
        let mut cfg = config(dir.path().to_path_buf());
        install_fake_npm(dir.path(), false);
        write_browser_evidence(dir.path(), &cfg);
        let goal = format!("{GOAL} on port {port}");
        if let Some(commands) = commands {
            let path = write_contract_file(
                dir.path(),
                "completion-contract.json",
                json!({
                    "required_paths": ["src/app/page.tsx"],
                    "verify_commands": commands,
                    "profile": "nextjs",
                    "goal": goal,
                    "required_capabilities": [],
                    "required_evidence": ["implementation_artifact"],
                    "verify_repair_cap": 2
                }),
            );
            cfg.completion_contract_path = Some(path);
        }
        let plan = single_step_plan(&goal, Vec::new());
        let mut execution = ScriptedClient::new("exec", vec![write_files_reply(port)]);
        let output = run_step_plan(&mut execution, &plan, &cfg).unwrap();
        assert!(output.contains("plan-run complete"), "{label}: {output}");
        assert_eq!(final_build_count(dir.path()), 1, "{label}");
        let events = event_values(cfg.eval_events_path.as_ref().unwrap());
        let event = last_event(&events, "plan_final_contract");
        assert_full_without_build_reason(event);
    }
}

#[test]
fn repl_plan_run_twice_with_editor_change_does_not_reuse_first_build() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_local_port();
    let cfg = config(dir.path().to_path_buf());
    install_fake_npm(dir.path(), false);
    write_browser_evidence(dir.path(), &cfg);
    let goal = format!("{GOAL} on port {port}");
    let plan = single_step_plan(&goal, vec!["npm run build".to_string()]);
    let plan_json = serde_json::to_string(&plan).unwrap();
    let command = format!("/plan-run {goal}");

    let mut planner = ScriptedClient::new("planner", vec![AssistantReply::text(plan_json.clone())]);
    let mut execution = ScriptedClient::new(
        "exec",
        vec![AssistantReply::text("done"), write_files_reply(port)],
    );
    let output = handle_command(&command, &cfg, &mut planner, &mut execution, &NOOP_UI).unwrap();
    assert!(output.contains("plan-run complete"), "{output}");
    assert_eq!(final_build_count(dir.path()), 1);
    let events = event_values(cfg.eval_events_path.as_ref().unwrap());
    let first = events
        .iter()
        .rev()
        .find(|event| event["event"] == "plan_final_contract")
        .unwrap();
    assert_eq!(
        first["final_acceptance_status"], "full_success",
        "{first:#?}"
    );

    std::fs::write(
        dir.path().join("src/app/page.tsx"),
        format!("{}// BROKEN_BUILD\n", page_source()),
    )
    .unwrap();
    std::fs::write(cfg.eval_events_path.as_ref().unwrap(), "").unwrap();
    let mut planner = ScriptedClient::new("planner", vec![AssistantReply::text(plan_json)]);
    let mut execution = ScriptedClient::new(
        "exec",
        vec![AssistantReply::text("done"), write_readme_reply()],
    );
    let result = handle_command(&command, &cfg, &mut planner, &mut execution, &NOOP_UI);
    assert!(
        result.is_err(),
        "a second run that reuses the first build must not stay full"
    );
    assert_eq!(build_count(dir.path()), 4);
    assert_eq!(final_build_count(dir.path()), 2);
    let events = event_values(cfg.eval_events_path.as_ref().unwrap());
    let second = events
        .iter()
        .rev()
        .find(|event| event["event"] == "plan_final_contract")
        .unwrap();
    assert!(
        second["primary_reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("build_verify_failed")),
        "{second:#?}"
    );
    assert_ne!(second["final_acceptance_status"], "full_success");
}

#[test]
fn plan_run_bash_sed_edit_after_step_build_fails_final_build() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_local_port();
    let cfg = config(dir.path().to_path_buf());
    install_fake_npm(dir.path(), false);
    write_browser_evidence(dir.path(), &cfg);
    let goal = format!("{GOAL} on port {port}");
    let plan = plan_step_plan(
        &goal,
        vec![
            PlanStep {
                id: "build-app".to_string(),
                kind: "implement".to_string(),
                expected_result: "pass".to_string(),
                instruction: "Create and build the app".to_string(),
                expected_paths: nextjs_paths(),
                verify: vec!["npm run build".to_string()],
            },
            PlanStep {
                id: "break-app".to_string(),
                kind: "setup".to_string(),
                expected_result: "pass".to_string(),
                instruction: "Break the page with sed".to_string(),
                expected_paths: Vec::new(),
                verify: Vec::new(),
            },
        ],
    );
    let mut execution = ScriptedClient::new(
        "exec",
        vec![
            AssistantReply::text("done"),
            bash_reply("sed -i '' 's/use client/BROKEN_BUILD/' src/app/page.tsx"),
            AssistantReply::text("done"),
            write_files_reply(port),
        ],
    );
    let result = run_step_plan(&mut execution, &plan, &cfg);
    assert!(
        result.is_err(),
        "the final build must see the Bash sed -i change"
    );
    assert_eq!(build_count(dir.path()), 2);
    assert_eq!(final_build_count(dir.path()), 1);
    let events = event_values(cfg.eval_events_path.as_ref().unwrap());
    let event = last_event(&events, "plan_final_contract");
    assert!(
        event["primary_reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("build_verify_failed")),
        "{event:#?}"
    );
}

#[test]
fn plan_run_editor_write_after_step_build_fails_final_build() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_local_port();
    let cfg = config(dir.path().to_path_buf());
    install_fake_npm(dir.path(), false);
    write_browser_evidence(dir.path(), &cfg);
    let goal = format!("{GOAL} on port {port}");
    let plan = plan_step_plan(
        &goal,
        vec![
            PlanStep {
                id: "build-app".to_string(),
                kind: "implement".to_string(),
                expected_result: "pass".to_string(),
                instruction: "Create and build the app".to_string(),
                expected_paths: nextjs_paths(),
                verify: vec!["npm run build".to_string()],
            },
            PlanStep {
                id: "break-app".to_string(),
                kind: "setup".to_string(),
                expected_result: "pass".to_string(),
                instruction: "Break the page with the editor".to_string(),
                expected_paths: Vec::new(),
                verify: Vec::new(),
            },
        ],
    );
    let mut execution = ScriptedClient::new(
        "exec",
        vec![
            AssistantReply::text("done"),
            write_broken_page_reply(),
            AssistantReply::text("done"),
            write_files_reply(port),
        ],
    );
    let result = run_step_plan(&mut execution, &plan, &cfg);
    assert!(
        result.is_err(),
        "the final build must see the editor change"
    );
    assert_eq!(build_count(dir.path()), 2);
    assert_eq!(final_build_count(dir.path()), 1);
    let events = event_values(cfg.eval_events_path.as_ref().unwrap());
    let event = last_event(&events, "plan_final_contract");
    assert!(
        event["primary_reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("build_verify_failed")),
        "{event:#?}"
    );
}

#[test]
fn plan_run_readme_change_after_step_build_reaches_full() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_local_port();
    let cfg = config(dir.path().to_path_buf());
    install_fake_npm(dir.path(), false);
    write_browser_evidence(dir.path(), &cfg);
    let goal = format!("{GOAL} on port {port}");
    let plan = plan_step_plan(
        &goal,
        vec![
            PlanStep {
                id: "build-app".to_string(),
                kind: "implement".to_string(),
                expected_result: "pass".to_string(),
                instruction: "Create and build the app".to_string(),
                expected_paths: nextjs_paths(),
                verify: vec!["npm run build".to_string()],
            },
            PlanStep {
                id: "write-readme".to_string(),
                kind: "setup".to_string(),
                expected_result: "pass".to_string(),
                instruction: "Write README.md".to_string(),
                expected_paths: Vec::new(),
                verify: Vec::new(),
            },
        ],
    );
    let mut execution = ScriptedClient::new(
        "exec",
        vec![
            AssistantReply::text("done"),
            write_readme_reply(),
            AssistantReply::text("done"),
            write_files_reply(port),
        ],
    );
    let output = run_step_plan(&mut execution, &plan, &cfg).unwrap();
    assert!(output.contains("plan-run complete"), "{output}");
    assert_eq!(build_count(dir.path()), 2);
    assert_eq!(final_build_count(dir.path()), 1);
    let events = event_values(cfg.eval_events_path.as_ref().unwrap());
    let event = last_event(&events, "plan_final_contract");
    assert_full_without_build_reason(event);
}

#[test]
fn plan_run_dependency_missing_final_build_is_partial_and_ok() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_local_port();
    let cfg = config(dir.path().to_path_buf());
    write_browser_evidence(dir.path(), &cfg);
    let goal = format!("{GOAL} on port {port}");
    let plan = single_step_plan(&goal, Vec::new());
    let mut execution = ScriptedClient::new("exec", vec![write_files_reply(port)]);
    let output = run_step_plan(&mut execution, &plan, &cfg).unwrap();
    assert!(output.contains("plan-run complete"), "{output}");
    assert_eq!(build_count(dir.path()), 0);
    let events = event_values(cfg.eval_events_path.as_ref().unwrap());
    let event = last_event(&events, "plan_final_contract");
    assert_build_not_run_reason(event);
    assert_eq!(event["ok"], true, "{event:#?}");
    assert!(
        !event["primary_reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("build_verify_failed")),
        "{event:#?}"
    );
}

#[test]
fn plan_run_blocked_final_build_is_partial_and_ok() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_local_port();
    let cfg = config(dir.path().to_path_buf());
    install_fake_npm(dir.path(), true);
    write_browser_evidence(dir.path(), &cfg);
    let goal = format!("{GOAL} on port {port}");
    let plan = single_step_plan(&goal, Vec::new());
    let mut execution = ScriptedClient::new("exec", vec![write_files_reply(port)]);
    let output = run_step_plan(&mut execution, &plan, &cfg).unwrap();
    assert!(output.contains("plan-run complete"), "{output}");
    let events = event_values(cfg.eval_events_path.as_ref().unwrap());
    let event = last_event(&events, "plan_final_contract");
    assert_build_not_run_reason(event);
    assert_eq!(event["ok"], true, "{event:#?}");
    assert!(
        !event["primary_reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("build_verify_blocked")),
        "{event:#?}"
    );
}

#[test]
fn plan_run_interrupted_final_build_is_not_full() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_local_port();
    let cfg = config(dir.path().to_path_buf());
    install_fake_npm_with_build(
        dir.path(),
        "echo build >> build-count.log\nkill -TERM $$\nsleep 1\nexit 143\n",
        1,
    );
    write_browser_evidence(dir.path(), &cfg);
    let goal = format!("{GOAL} on port {port}");
    let plan = single_step_plan(&goal, Vec::new());
    let mut execution = ScriptedClient::new("exec", vec![write_files_reply(port)]);
    let result = run_step_plan(&mut execution, &plan, &cfg);
    assert!(
        result.is_err(),
        "an interrupted final build must not be full"
    );
    assert_eq!(final_build_count(dir.path()), 1);
    let events = event_values(cfg.eval_events_path.as_ref().unwrap());
    let event = last_event(&events, "plan_final_contract");
    assert_ne!(
        event["final_acceptance_status"], "full_success",
        "{event:#?}"
    );
    assert!(
        event["primary_reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("build_verify_failed")),
        "{event:#?}"
    );
}

#[test]
fn plan_run_static_shape_with_interaction_contract_adds_interaction_state() {
    let dir = tempfile::tempdir().unwrap();
    let port = 3011;
    let mut cfg = config(dir.path().to_path_buf());
    install_fake_npm(dir.path(), false);
    write_browser_evidence(dir.path(), &cfg);
    let contract = write_contract_file(
        dir.path(),
        "completion-contract.json",
        json!({
            "required_paths": ["src/app/page.tsx"],
            "verify_commands": [],
            "profile": "nextjs",
            "goal": "Create a static page",
            "required_capabilities": ["stateful_interaction"],
            "required_evidence": [],
            "verify_repair_cap": 2
        }),
    );
    cfg.completion_contract_path = Some(contract);
    let goal = "Create a static page";
    let plan = single_step_plan(goal, Vec::new());
    let mut execution = ScriptedClient::new(
        "exec",
        vec![AssistantReply::text("done"), write_files_reply(port)],
    );
    let output = run_step_plan(&mut execution, &plan, &cfg).unwrap();
    assert!(output.contains("plan-run complete"), "{output}");
    let events = event_values(cfg.eval_events_path.as_ref().unwrap());
    let event = last_event(&events, "plan_final_contract");
    assert_eq!(
        event["contract_added_checks"],
        json!(["interaction_state"]),
        "{event:#?}"
    );
    assert_eq!(
        event["final_acceptance_status"], "full_success",
        "{event:#?}"
    );
    assert_eq!(event["interaction_evidence_status"], "passed", "{event:#?}");
}

#[test]
fn ultra_plan_run_static_shape_with_interaction_contract_adds_interaction_state() {
    let dir = tempfile::tempdir().unwrap();
    let port = 3011;
    let mut cfg = config(dir.path().to_path_buf());
    install_fake_npm_for_steps(dir.path(), false, 2);
    install_fake_playwright(dir.path());
    let contract = write_contract_file(
        dir.path(),
        "completion-contract.json",
        json!({
            "required_paths": ["src/app/page.tsx"],
            "verify_commands": [],
            "profile": "nextjs",
            "goal": "Create a static page",
            "required_capabilities": ["stateful_interaction"],
            "required_evidence": [],
            "verify_repair_cap": 2
        }),
    );
    cfg.completion_contract_path = Some(contract);
    let goal = "Create a static page";
    let step_plan = single_step_plan(goal, Vec::new());
    let step_json = serde_json::to_string(&step_plan).unwrap();
    let finish_json = serde_json::to_string(&finish_step_plan(goal)).unwrap();
    let plan = ultra_plan(goal);
    let mut planner = ScriptedClient::new(
        "planner",
        vec![
            AssistantReply::text(finish_json),
            AssistantReply::text(step_json),
        ],
    );
    let mut execution = ScriptedClient::new(
        "exec",
        vec![
            AssistantReply::text("done"),
            write_page_reply(),
            AssistantReply::text("done"),
            write_files_reply(port),
        ],
    );
    let output = run_ultra_plan(&mut planner, &mut execution, &plan, &cfg).unwrap();
    assert!(output.contains("ultra-plan-run complete"), "{output}");
    let events = event_values(cfg.eval_events_path.as_ref().unwrap());
    let event = last_event(&events, "ultra_final_acceptance");
    assert_eq!(
        event["contract_added_checks"],
        json!(["interaction_state"]),
        "{event:#?}"
    );
    assert_eq!(
        event["final_acceptance_status"], "full_success",
        "{event:#?}"
    );
    assert_eq!(event["interaction_evidence_status"], "passed", "{event:#?}");
}

#[test]
fn ultra_plan_run_user_contract_without_build_failure_repairs_and_passing_build_is_full() {
    let cases = [
        (
            "module_not_found",
            "echo \"Module not found: Can't resolve 'date-fns'\" >&2\nexit 1\n",
        ),
        (
            "cannot_find_module_next",
            "echo \"Error: Cannot find module 'next'\" >&2\nexit 1\n",
        ),
        ("blocked", "echo 'blocked by test' >&2\nexit 1\n"),
    ];
    for (label, build_body) in cases {
        let dir = tempfile::tempdir().unwrap();
        let port = free_local_port();
        let mut cfg = config(dir.path().to_path_buf());
        install_fake_npm_with_build(dir.path(), build_body, 2);
        install_fake_playwright(dir.path());
        let goal = format!("{GOAL} on port {port}");
        let contract = write_contract_file(
            dir.path(),
            "completion-contract.json",
            json!({
                "required_paths": ["src/app/page.tsx"],
                "verify_commands": [],
                "profile": "nextjs",
                "goal": goal,
                "required_capabilities": [],
                "required_evidence": ["implementation_artifact"],
                "verify_repair_cap": 2
            }),
        );
        cfg.completion_contract_path = Some(contract);
        let step_plan = single_step_plan(&goal, Vec::new());
        let step_json = serde_json::to_string(&step_plan).unwrap();
        let finish_json = serde_json::to_string(&finish_step_plan(&goal)).unwrap();
        let plan = ultra_plan(&goal);
        let mut planner = ScriptedClient::new(
            "planner",
            vec![
                AssistantReply::text(finish_json),
                AssistantReply::text(step_json),
            ],
        );
        let mut execution = ScriptedClient::new(
            "exec",
            vec![
                AssistantReply::text("done"),
                write_page_reply(),
                AssistantReply::text("done"),
                write_files_reply(port),
            ],
        );
        let result = run_ultra_plan(&mut planner, &mut execution, &plan, &cfg);
        assert!(
            result.is_err(),
            "{label}: a failing final build must fail and repair"
        );
        let events = event_values(cfg.eval_events_path.as_ref().unwrap());
        assert!(
            events
                .iter()
                .any(|event| event["event"] == "final_acceptance_repair_start"),
            "{label}: final repair did not start: {events:#?}"
        );
    }

    let dir = tempfile::tempdir().unwrap();
    let port = free_local_port();
    let mut cfg = config(dir.path().to_path_buf());
    install_fake_npm_for_steps(dir.path(), false, 2);
    install_fake_playwright(dir.path());
    let goal = format!("{GOAL} on port {port}");
    let contract = write_contract_file(
        dir.path(),
        "completion-contract.json",
        json!({
            "required_paths": ["src/app/page.tsx"],
            "verify_commands": [],
            "profile": "nextjs",
            "goal": goal,
            "required_capabilities": [],
            "required_evidence": ["implementation_artifact"],
            "verify_repair_cap": 2
        }),
    );
    cfg.completion_contract_path = Some(contract);
    let step_plan = single_step_plan(&goal, Vec::new());
    let step_json = serde_json::to_string(&step_plan).unwrap();
    let finish_json = serde_json::to_string(&finish_step_plan(&goal)).unwrap();
    let plan = ultra_plan(&goal);
    let mut planner = ScriptedClient::new(
        "planner",
        vec![
            AssistantReply::text(finish_json),
            AssistantReply::text(step_json),
        ],
    );
    let mut execution = ScriptedClient::new(
        "exec",
        vec![
            AssistantReply::text("done"),
            write_page_reply(),
            AssistantReply::text("done"),
            write_files_reply(port),
        ],
    );
    let output = run_ultra_plan(&mut planner, &mut execution, &plan, &cfg).unwrap();
    assert!(output.contains("ultra-plan-run complete"), "{output}");
    assert_eq!(build_count(dir.path()), 1);
    let events = event_values(cfg.eval_events_path.as_ref().unwrap());
    let event = last_event(&events, "ultra_final_acceptance");
    assert_full_without_build_reason(event);
}
