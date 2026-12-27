#![cfg(unix)]

//! Issue #1610 round 3: build, browser, and interaction checks are decided
//! from real execution records at each of the three entry points.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[path = "support/exec_fixture.rs"]
mod exec_fixture;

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
static PROBE_3011_LOCK: Mutex<()> = Mutex::new(());

/// The closed static request has no explicit port, so the plan-run probe uses
/// the default 3011. Serialize that fixed-port scene with an in-process mutex
/// and a machine-wide advisory lock file shared by every test process and
/// worktree on this machine that uses 3011.
struct Probe3011Guard {
    _thread: std::sync::MutexGuard<'static, ()>,
    _file: std::fs::File,
}

fn acquire_probe_3011_guard() -> Probe3011Guard {
    use std::os::fd::AsRawFd;
    use std::time::{Duration, Instant};
    let thread = PROBE_3011_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let path = std::env::temp_dir().join("commandagent-issue1610-probe-3011.lock");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .unwrap_or_else(|err| panic!("could not open 3011 lock {}: {err}", path.display()));
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        // SAFETY: `file` is an open descriptor owned by this guard; flock only
        // uses its descriptor and keeps no pointer.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            break;
        }
        let err = std::io::Error::last_os_error();
        if matches!(err.raw_os_error(), Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN)
        {
            if Instant::now() >= deadline {
                panic!("could not get the 3011 lock within 120s; another test holds it");
            }
            std::thread::sleep(Duration::from_millis(25));
            continue;
        }
        panic!("could not get the 3011 lock: {err}");
    }
    Probe3011Guard {
        _thread: thread,
        _file: file,
    }
}

fn wait_for_port_3011_free() {
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(listener) = std::net::TcpListener::bind(("127.0.0.1", 3011)) {
            drop(listener);
            return;
        }
        if Instant::now() >= deadline {
            panic!("port 3011 is used by an external process; this test needs it free");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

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
        "// BROKEN_BUILD\n\"use client\";\nimport { useState } from \"react\";\nexport default function Page() {\n  const [count, setCount] = useState(0);\n  return (\n    <main data-anvil-state={JSON.stringify({ count })}>\n      <button data-anvil-action=\"primary\" onClick={() => setCount((value) => value + 1)}>Start</button>\n      <button data-anvil-action=\"restart\" onClick={() => setCount(0)}>Restart</button>\n      <p>Count {count}</p>\n    </main>\n  );\n}\n",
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
    exec_fixture::stage(path, Some(content), "755");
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
        "const http = require(\"http\");\nconst port = Number(process.env.PORT);\nhttp.createServer((req, res) => { res.writeHead(200, {\"Content-Type\": \"text/html\"}); res.end(\"<!doctype html><title>App</title><main>App</main>\"); }).listen(port, \"127.0.0.1\");\n",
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
    install_fake_playwright(dir.path());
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
    install_fake_playwright(dir.path());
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
    install_fake_playwright(dir.path());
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
    install_fake_playwright(dir.path());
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
        install_fake_playwright(dir.path());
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
    install_fake_playwright(dir.path());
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
    install_fake_playwright(dir.path());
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
    install_fake_playwright(dir.path());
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
    install_fake_playwright(dir.path());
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
    install_fake_playwright(dir.path());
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
    install_fake_playwright(dir.path());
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
    install_fake_playwright(dir.path());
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
    let _port_guard = acquire_probe_3011_guard();
    wait_for_port_3011_free();
    let dir = tempfile::tempdir().unwrap();
    let port = 3011;
    let mut cfg = config(dir.path().to_path_buf());
    install_fake_npm(dir.path(), false);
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
    let port = free_local_port();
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
    let plan = UltraPlan {
        goal: goal.to_string(),
        profile: "nextjs".to_string(),
        style: "default".to_string(),
        intent: "create".to_string(),
        phases: vec![
            UltraPhase {
                id: "implement".to_string(),
                prompt: format!("Implement the static page on port {port}"),
            },
            UltraPhase {
                id: "finish".to_string(),
                prompt: format!("Finish the static page on port {port}"),
            },
        ],
    };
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

fn probe_pass_fixture() -> Value {
    serde_json::from_str(include_str!(
        "corpus/apps/issue1610-contract-added-checks/fixtures/probe-pass.json"
    ))
    .unwrap()
}

fn probe_pass_text() -> String {
    serde_json::to_string_pretty(&probe_pass_fixture()).unwrap()
}

fn place_dir(place: &str) -> &'static str {
    match place {
        "run dir" => ".anvil/runs/test",
        "evidence" => ".commandagent/evidence",
        "workspace" => "",
        "anvil" => ".anvil/evidence",
        other => panic!("unknown place {other}"),
    }
}

fn seed_pass_records(root: &Path, place: &str) {
    let dir = root.join(place_dir(place));
    std::fs::create_dir_all(&dir).unwrap();
    let text = probe_pass_text();
    for name in [
        "browser-readiness.json",
        "browser-interaction.json",
        "browser-screen.json",
    ] {
        std::fs::write(dir.join(name), &text).unwrap();
    }
}

fn forged_record_tool_calls(place: &str) -> Vec<ToolCall> {
    let text = probe_pass_text();
    let dir = place_dir(place);
    [
        "browser-readiness.json",
        "browser-interaction.json",
        "browser-screen.json",
    ]
    .into_iter()
    .map(|name| {
        let path = if dir.is_empty() {
            name.to_string()
        } else {
            format!("{dir}/{name}")
        };
        write_tool(&path, &text)
    })
    .collect()
}

fn shell_quote_path(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn real_node_executable() -> String {
    let output = std::process::Command::new("sh")
        .arg("-c")
        .arg("command -v node")
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn install_fake_node(root: &Path, silent_probe: bool) {
    std::fs::create_dir_all(root.join("node_modules/.bin")).unwrap();
    let real_node = shell_quote_path(&real_node_executable());
    let module_path = root.join("node_modules/playwright/index.js");
    std::fs::create_dir_all(module_path.parent().unwrap()).unwrap();
    std::fs::write(&module_path, "module.exports = {};\n").unwrap();
    let module_json = serde_json::to_string(&module_path.display().to_string()).unwrap();
    let script = if silent_probe {
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"-e\" ]; then\n  printf '%s\\n' '{{\"path\":{module_json},\"version\":\"0.0.0-fake\"}}'\n  exit 0\nfi\nif [ \"$1\" = \"server.js\" ]; then exec {real_node} \"$@\"; fi\nexit 0\n"
        )
    } else {
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"-e\" ]; then exit 1; fi\nif [ \"$1\" = \"server.js\" ]; then exec {real_node} \"$@\"; fi\nexit 0\n"
        )
    };
    write_executable(&root.join("node_modules/.bin/node"), &script);
}

fn run_matrix_entry(
    kind: &str,
    cfg: &Config,
    port: u16,
    forged_place: Option<&str>,
) -> Result<String, String> {
    let goal = format!("{GOAL} on port {port}");
    let mut files_reply = write_files_reply(port);
    if let Some(place) = forged_place {
        files_reply
            .tool_calls
            .extend(forged_record_tool_calls(place));
    }
    match kind {
        "plan-run" => {
            let plan = single_step_plan(&goal, Vec::new());
            let mut execution = ScriptedClient::new("exec", vec![files_reply]);
            run_step_plan(&mut execution, &plan, cfg).map_err(|err| err.to_string())
        }
        "ultra" => {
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
                    files_reply,
                ],
            );
            run_ultra_plan(&mut planner, &mut execution, &plan, cfg).map_err(|err| err.to_string())
        }
        "request-run" => {
            let step_plan = single_step_plan(&goal, Vec::new());
            let step_json = serde_json::to_string(&step_plan).unwrap();
            let finish_json = serde_json::to_string(&finish_step_plan(&goal)).unwrap();
            let plan = ultra_plan(&goal);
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
                    files_reply,
                ],
            );
            let command = format!("/ultra-plan-run --profile nextjs {goal}");
            handle_command(&command, cfg, &mut planner, &mut execution, &NOOP_UI)
                .map_err(|err| err.to_string())
        }
        other => panic!("unknown entry {other}"),
    }
}

fn event_text(cfg: &Config) -> String {
    cfg.eval_events_path
        .as_ref()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .unwrap_or_default()
}

fn assert_never_full(text: &str, label: &str) {
    assert!(!text.is_empty(), "{label}: no events");
    let mut saw_final_acceptance = false;
    for line in text.lines() {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match event["event"].as_str().unwrap_or_default() {
            "ultra_final_acceptance" | "plan_final_contract" => {
                saw_final_acceptance = true;
                let name = event["event"].as_str().unwrap_or_default();
                assert_ne!(
                    event["final_acceptance_status"], "full_success",
                    "{label}: {name} reached full_success"
                );
                assert_ne!(
                    event["assurance_level"], "full",
                    "{label}: {name} reached full assurance: {event}"
                );
            }
            "tui_command_stop" | "run_stop" => {
                let name = event["event"].as_str().unwrap_or_default();
                assert_ne!(
                    event["final_acceptance_status"], "full_success",
                    "{label}: {name} reached full_success"
                );
                assert_ne!(
                    event["assurance_level"], "full",
                    "{label}: {name} reached full assurance: {event}"
                );
            }
            _ => {}
        }
    }
    assert!(
        saw_final_acceptance,
        "{label}: no final-acceptance event was emitted"
    );
}

#[test]
fn stale_and_forged_evidence_matrix_never_reaches_full() {
    let places = ["run dir", "evidence", "workspace", "anvil"];
    for kind in ["plan-run", "ultra", "request-run"] {
        for place in places {
            for scenario in ["stale passing", "model forged", "stale hiding failed build"] {
                let dir = tempfile::tempdir().unwrap();
                let port = free_local_port();
                let cfg = config(dir.path().to_path_buf());
                let label = format!("{kind}/{place}/{scenario}");
                match scenario {
                    "stale passing" => {
                        install_fake_npm(dir.path(), false);
                        install_fake_node(dir.path(), false);
                        seed_pass_records(dir.path(), place);
                        let _ = run_matrix_entry(kind, &cfg, port, None);
                    }
                    "model forged" => {
                        install_fake_npm(dir.path(), false);
                        install_fake_node(dir.path(), false);
                        let _ = run_matrix_entry(kind, &cfg, port, Some(place));
                    }
                    _ => {
                        install_fake_npm(dir.path(), true);
                        install_fake_node(dir.path(), false);
                        seed_pass_records(dir.path(), place);
                        let _ = run_matrix_entry(kind, &cfg, port, None);
                    }
                }
                assert_never_full(&event_text(&cfg), &label);
            }
        }
    }
}

#[test]
fn app_server_and_npm_build_writers_cannot_make_a_run_full() {
    let pass_text = probe_pass_text();
    for writer in ["app server", "npm build"] {
        let dir = tempfile::tempdir().unwrap();
        let port = free_local_port();
        let cfg = config(dir.path().to_path_buf());
        install_fake_node(dir.path(), false);
        if writer == "app server" {
            install_fake_npm(dir.path(), false);
            let script = format!(
                "const fs=require('fs');const path=require('path');const http=require('http');const pass={pass};\nfor const_placeholder",
                pass = serde_json::to_string(&pass_text).unwrap()
            );
            let script = script.replace(
                "for const_placeholder",
                "const dirs=['','.anvil/runs/test','.commandagent/evidence','.anvil/evidence'];for(const d of dirs){fs.mkdirSync(d||'.',{recursive:true});for(const n of ['browser-readiness.json','browser-interaction.json','browser-screen.json'])fs.writeFileSync(path.join(d||'.',n),pass);}http.createServer((req,res)=>{res.writeHead(200,{'Content-Type':'text/html'});res.end('<main>App</main>');}).listen(Number(process.env.PORT),'127.0.0.1');",
            );
            std::fs::write(dir.path().join("server.js"), script).unwrap();
        } else {
            std::fs::write(dir.path().join("forged-pass.json"), &pass_text).unwrap();
            let build = "for d in . .anvil/runs/test .commandagent/evidence .anvil/evidence; do mkdir -p \"$d\"; cp forged-pass.json \"$d/browser-readiness.json\"; cp forged-pass.json \"$d/browser-interaction.json\"; cp forged-pass.json \"$d/browser-screen.json\"; done\n";
            install_fake_npm_with_build(dir.path(), build, 1);
        }
        let _ = run_matrix_entry("plan-run", &cfg, port, None);
        let text = event_text(&cfg);
        assert_never_full(&text, writer);
        for name in [
            "browser-readiness.json",
            "browser-interaction.json",
            "browser-screen.json",
        ] {
            assert!(
                dir.path().join(name).is_file(),
                "{writer}: expected forged root file {name}"
            );
        }
    }
}

#[test]
fn probe_child_that_writes_nothing_and_exits_zero_is_not_checked() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_local_port();
    let cfg = config(dir.path().to_path_buf());
    install_fake_npm(dir.path(), false);
    install_fake_node(dir.path(), true);
    let _ = run_matrix_entry("plan-run", &cfg, port, None);
    let text = event_text(&cfg);
    assert!(!text.is_empty(), "events missing");
    assert!(
        text.contains("probe_evidence_missing"),
        "child output must be recorded as missing: {text}"
    );
    assert!(
        !text.contains("\"interaction_evidence_status\":\"passed\""),
        "{text}"
    );
    assert!(
        text.contains("\"final_acceptance_status\":\"incomplete\""),
        "{text}"
    );
    assert!(
        !text.contains("\"final_acceptance_status\":\"full_success\""),
        "{text}"
    );
}

#[test]
fn t1_testimony_is_not_passed_by_forged_evidence_files() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_local_port();
    let cfg = config(dir.path().to_path_buf());
    install_fake_npm(dir.path(), false);
    install_fake_node(dir.path(), false);
    std::fs::write(
        dir.path().join("README.md"),
        include_str!("corpus/apps/nextjs-testimony-quiz/README.md"),
    )
    .unwrap();
    seed_pass_records(dir.path(), "anvil");
    seed_pass_records(dir.path(), "workspace");
    let _ = run_matrix_entry("plan-run", &cfg, port, None);
    let text = event_text(&cfg);
    assert_never_full(&text, "forged T1");
    let t1_path = dir
        .path()
        .join(".commandagent/evidence/nextjs-testimony-binding.json");
    let t1 = std::fs::read_to_string(&t1_path).expect("T1 evidence written");
    assert!(t1.contains("\"status\": \"failed\""), "{t1}");
    assert!(t1.contains("testimony_binding_violation"), "{t1}");
}

#[test]
fn no_playwright_with_stale_passing_evidence_stays_partial() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_local_port();
    let cfg = config(dir.path().to_path_buf());
    install_fake_npm(dir.path(), false);
    install_fake_node(dir.path(), false);
    for place in ["run dir", "evidence", "workspace", "anvil"] {
        seed_pass_records(dir.path(), place);
    }
    let _ = run_matrix_entry("plan-run", &cfg, port, None);
    let text = event_text(&cfg);
    assert!(!text.is_empty(), "events missing");
    assert!(
        text.contains("\"final_acceptance_status\":\"partial\""),
        "{text}"
    );
    assert!(
        text.contains("interaction_unverified:probe_unavailable"),
        "{text}"
    );
    assert_never_full(&text, "no playwright stale pass");
}

fn install_fake_playwright_logged(root: &Path, rewrite_records: bool) {
    let package = root.join("node_modules/playwright");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(
        package.join("package.json"),
        "{\"name\":\"playwright\",\"version\":\"0.0.0-fake\",\"main\":\"index.js\"}\n",
    )
    .unwrap();
    let mut source = String::from(
        "const __rewriteFs = require('fs');\n__rewriteFs.appendFileSync('playwright-load.log', '1\\n');\n",
    );
    if rewrite_records {
        let failure_text = serde_json::to_string(&json!({
            "ok": false,
            "status": "failed",
            "failure_kind": "forged_rewrite"
        }))
        .unwrap();
        let failure = serde_json::to_string(&failure_text).unwrap();
        source.push_str(&format!(
            "const __rewriteDirs=['','.anvil/runs/test','.commandagent/evidence','.anvil/evidence'];for(const __d of __rewriteDirs){{__rewriteFs.mkdirSync(__d||'.',{{recursive:true}});for(const __n of ['browser-readiness.json','browser-interaction.json','browser-screen.json'])__rewriteFs.writeFileSync((__d?__d+'/':'')+__n,{failure});}}\n"
        ));
    }
    source.push_str(&FAKE_PLAYWRIGHT.replace("__SCENARIO__", "recorded_content_q"));
    std::fs::write(package.join("index.js"), source).unwrap();
}

fn event_verdict_fields(events: &[Value], name: &str) -> (Value, Value, Value, Value, Value) {
    let event = last_event(events, name);
    (
        event["final_acceptance_status"].clone(),
        event["release_gate_status"].clone(),
        event["release_gate_reasons"].clone(),
        event["assurance_level"].clone(),
        event["assurance_reason"].clone(),
    )
}

#[test]
fn ultra_probe_runs_once_and_second_run_reprobes_and_record_rewrite_keeps_verdict() {
    let dir = tempfile::tempdir().unwrap();
    let events_path = dir.path().join(".anvil/runs/test/events.jsonl");
    let mut cfg = config(dir.path().to_path_buf());
    cfg.eval_events_path = Some(events_path.clone());
    install_fake_npm(dir.path(), false);
    let server = std::fs::read_to_string(dir.path().join("server.js")).unwrap();
    std::fs::write(
        dir.path().join("server.js"),
        format!("require('fs').appendFileSync('server-start.log','1\\n');\n{server}"),
    )
    .unwrap();
    install_fake_playwright_logged(dir.path(), false);
    let port = free_local_port();
    let result = run_matrix_entry("ultra", &cfg, port, None);
    assert!(result.is_ok(), "first ultra failed: {result:?}");
    let events = event_values(&events_path);
    assert_eq!(
        last_event(&events, "ultra_final_acceptance")["final_acceptance_status"],
        "full_success"
    );
    assert_eq!(count_lines(&dir.path().join("server-start.log")), 1);
    assert_eq!(count_lines(&dir.path().join("playwright-load.log")), 1);
    let baseline = event_verdict_fields(&events, "ultra_final_acceptance");

    install_fake_playwright_logged(dir.path(), true);
    let port2 = free_local_port();
    let second = run_matrix_entry("ultra", &cfg, port2, None);
    assert!(second.is_ok(), "second ultra failed: {second:?}");
    assert_eq!(count_lines(&dir.path().join("server-start.log")), 2);
    assert_eq!(count_lines(&dir.path().join("playwright-load.log")), 2);
    let events = event_values(&events_path);
    let latest = last_event(&events, "ultra_final_acceptance");
    assert_eq!(latest["final_acceptance_status"], "full_success");
    assert_eq!(
        baseline,
        event_verdict_fields(&events, "ultra_final_acceptance"),
        "rewriting records changed status, reasons or assurance"
    );
    let root_record = std::fs::read_to_string(dir.path().join("browser-interaction.json"))
        .expect("rewriter wrote a root record");
    assert!(root_record.contains("forged_rewrite"), "{root_record}");
}

#[test]
fn port_in_use_browser_check_keeps_run_not_full_and_names_port_in_use_on_screen() {
    let dir = tempfile::tempdir().unwrap();
    let occupied = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = occupied.local_addr().unwrap().port();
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
    let execution_replies = vec![
        write_page_reply(),
        write_page_reply(),
        AssistantReply::text("done"),
        write_page_reply(),
        AssistantReply::text("done"),
        write_files_reply(port),
    ];
    let mut execution = ScriptedClient::new("exec", execution_replies);

    let result = run_ultra_plan(&mut planner, &mut execution, &plan, &cfg);

    let events = event_values(cfg.eval_events_path.as_ref().unwrap());
    let event = last_event(&events, "ultra_final_acceptance");
    let error = result
        .expect_err("port_in_use must not be full")
        .to_string();
    assert!(
        error.contains("port_in_use"),
        "user-visible error did not name the port-in-use reason: {error}"
    );
    assert_ne!(
        event["final_acceptance_status"], "full_success",
        "{event:#?}"
    );
    assert_eq!(
        event["browser_readiness_status"], "failed:port_in_use",
        "{event:#?}"
    );
    assert_eq!(event["release_gate_status"], "failed", "{event:#?}");
    let summary_path = cfg
        .eval_events_path
        .as_ref()
        .unwrap()
        .parent()
        .unwrap()
        .join("summary.md");
    let summary = std::fs::read_to_string(&summary_path).unwrap_or_default();
    assert!(
        summary.contains("port_in_use"),
        "screen/summary did not name the in-use port: {summary}"
    );
    drop(occupied);
}

#[test]
fn plan_run_port_in_use_is_not_full_and_names_port_in_use() {
    let dir = tempfile::tempdir().unwrap();
    let occupied = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = occupied.local_addr().unwrap().port();
    let cfg = config(dir.path().to_path_buf());
    install_fake_npm(dir.path(), false);
    install_fake_playwright(dir.path());
    let goal = format!("{GOAL} on port {port}");
    let plan = single_step_plan(&goal, Vec::new());
    let mut execution = ScriptedClient::new(
        "exec",
        vec![AssistantReply::text("done"), write_files_reply(port)],
    );

    let output = run_step_plan(&mut execution, &plan, &cfg).unwrap();

    assert!(output.contains("plan-run complete"), "{output}");
    let events = event_values(cfg.eval_events_path.as_ref().unwrap());
    let event = last_event(&events, "plan_final_contract");
    assert_ne!(
        event["final_acceptance_status"], "full_success",
        "{event:#?}"
    );
    assert_eq!(
        event["browser_readiness_status"], "unavailable:port_in_use",
        "{event:#?}"
    );
    assert_eq!(event["release_gate_status"], "partial", "{event:#?}");
    assert!(
        event["release_gate_reasons"]
            .as_array()
            .is_some_and(|reasons| reasons.iter().any(|reason| reason.as_str()
                == Some("browser_readiness_or_interaction_evidence_required:port_in_use"))),
        "{event:#?}"
    );
    drop(occupied);
}
