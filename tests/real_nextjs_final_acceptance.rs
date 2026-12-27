//! Issue #1258 (part 1, B) — real-execution coverage for the Next.js final
//! acceptance path that the four slow `planner::runner` tests (T1-T4) used to
//! cover only as a side effect: dependency reconciliation (`npm install
//! --ignore-scripts`) followed by the completion contract's build verification
//! (`npm run build`, which runs `next build`).
//!
//! The planner and the executor are scripted fake clients, so no real provider
//! is reached. The package manager, the registry, and the build are real: the
//! test fails, it does not skip, when `npm` is missing, the registry is
//! unreachable, or the build fails. It is a normal integration test: nextest
//! runs it with no path filter, it is not `#[ignore]`d, and it does not return
//! early. The next build is real; the screen interaction check uses a fake
//! Playwright module, so the test never depends on a machine-installed one.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OpenAiApi, PlanPreset, PromptLayout,
    Provider,
};
use commandagent::minimal_loop::interaction_probe::{self, ProbeAvailability};
use commandagent::planner::runner::run_ultra_plan;
use commandagent::planner::step_plan::{PlanStep, StepPlan};
use commandagent::planner::ultra_plan::{UltraPhase, UltraPlan};
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, ToolCall};
use commandagent::tools::registry::ToolSpec;
use serde_json::{Value, json};

const LOGICAL_PORT: u16 = 3011;
const FAKE_PLAYWRIGHT: &str = r##"
const http = require("http");

function fetchPage(url) {
  return new Promise((resolve, reject) => {
    const parsed = new URL(url);
    const request = http.get({
      hostname: parsed.hostname,
      port: parsed.port,
      path: `${parsed.pathname || "/"}${parsed.search || ""}`,
      timeout: 10000,
      headers: {
        "Connection": "close",
        "User-Agent": "commandagent-fake-playwright"
      }
    }, (response) => {
      let body = "";
      response.setEncoding("utf8");
      response.on("data", (chunk) => { body += chunk; });
      response.on("error", (err) => {
        reject(new Error(`fake_playwright_response_error:${err && err.message ? err.message : String(err)}`));
      });
      response.on("aborted", () => {
        reject(new Error("fake_playwright_response_aborted"));
      });
      response.on("end", () => resolve({ status: response.statusCode || 0, html: body }));
    });
    request.on("timeout", () => request.destroy(new Error("fake_playwright_timeout")));
    request.on("error", reject);
  });
}

function parseClickableElements(scope) {
  const elements = [];
  const tagPattern = /<([a-zA-Z][a-zA-Z0-9-]*)\b([^>]*)>/g;
  let match;
  while ((match = tagPattern.exec(scope)) !== null) {
    const tag = match[1].toLowerCase();
    const attrs = {};
    const attrPattern = /([a-zA-Z0-9_:-]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+)))?/g;
    let attr;
    while ((attr = attrPattern.exec(match[2])) !== null) {
      const name = attr[1].toLowerCase();
      const value = attr[2] !== undefined ? attr[2] : attr[3] !== undefined ? attr[3] : attr[4] !== undefined ? attr[4] : "";
      attrs[name] = value;
    }
    const role = String(attrs.role || "").toLowerCase();
    const clickable =
      ["button", "input", "select", "textarea", "canvas", "summary"].includes(tag) ||
      ["button", "checkbox", "switch", "tab"].includes(role) ||
      Object.prototype.hasOwnProperty.call(attrs, "data-anvil-action") ||
      Object.prototype.hasOwnProperty.call(attrs, "data-anvil-state") ||
      Object.prototype.hasOwnProperty.call(attrs, "contenteditable");
    if (!clickable) continue;
    elements.push({
      tagName: tag.toUpperCase(),
      getAttribute: (name) => (Object.prototype.hasOwnProperty.call(attrs, name) ? attrs[name] : null),
      getBoundingClientRect: () => ({ width: 120, height: 40, left: 0, top: 0, right: 120, bottom: 40 })
    });
  }
  return elements;
}

function stripEmbeddedBlocks(html) {
  return html
    .replace(/<script\b[^>]*>[\s\S]*?<\/script>/gi, " ")
    .replace(/<style\b[^>]*>[\s\S]*?<\/style>/gi, " ");
}

function pageDocument(html) {
  const stripped = stripEmbeddedBlocks(html);
  const main = stripped.match(/<main\b[^>]*>([\s\S]*?)<\/main>/i);
  const body = stripped.match(/<body\b[^>]*>([\s\S]*?)<\/body>/i);
  const scope = main
    ? main[1]
    : body
      ? body[1]
      : stripped
        .replace(/<head\b[\s\S]*?<\/head>/gi, " ")
        .replace(/<title\b[^>]*>[\s\S]*?<\/title>/gi, " ");
  const text = scope
    .replace(/<[^>]+>/g, " ")
    .replace(/&nbsp;/gi, " ")
    .replace(/\s+/g, " ")
    .trim();
  const clickable = parseClickableElements(stripped);
  const document = {
    title: (html.match(/<title\b[^>]*>([\s\S]*?)<\/title>/i) || ["", ""])[1].replace(/<[^>]+>/g, "").trim(),
    body: { innerText: text, innerHTML: html, textContent: text },
    documentElement: { innerText: text, innerHTML: html },
    querySelectorAll: (selector) => {
      const value = String(selector);
      if (value.includes("button") || value.includes("canvas") || value.includes("data-anvil-")) {
        return clickable;
      }
      return [];
    },
    querySelector: (selector) => document.querySelectorAll(selector)[0] || null
  };
  return {
    document,
    window: {
      getComputedStyle: () => ({ display: "block", visibility: "visible", opacity: "1" }),
      innerWidth: 1280,
      innerHeight: 720
    }
  };
}

class FakePage {
  constructor() {
    this.urlValue = "";
    this.html = "";
    this.listeners = {};
  }
  on(name, handler) {
    if (!this.listeners[name]) this.listeners[name] = [];
    this.listeners[name].push(handler);
  }
  url() { return this.urlValue; }
  async goto(url) {
    this.urlValue = String(url);
    const page = await fetchPage(this.urlValue);
    if (page.status < 200 || page.status >= 300) {
      throw new Error(`fake_playwright_http_${page.status}`);
    }
    this.html = page.html;
  }
  async reload() {
    if (!this.urlValue) throw new Error("fake_playwright_no_url");
    const page = await fetchPage(this.urlValue);
    if (page.status < 200 || page.status >= 300) {
      throw new Error(`fake_playwright_http_${page.status}`);
    }
    this.html = page.html;
  }
  async waitForTimeout(ms) {
    await new Promise((resolve) => setTimeout(resolve, ms));
  }
  async evaluate(fn, ...args) {
    const globals = pageDocument(this.html);
    global.document = globals.document;
    global.window = globals.window;
    return await fn(...args);
  }
}

module.exports = {
  chromium: {
    launch: async () => ({
      newPage: async () => new FakePage(),
      close: async () => {}
    })
  }
};
"##;
const FAKE_PLAYWRIGHT_PACKAGE: &str = "fake-playwright";

static PROCESS_ENV_LOCK: Mutex<()> = Mutex::new(());

fn install_fake_playwright(package_dir: &Path) {
    std::fs::create_dir_all(package_dir).unwrap();
    std::fs::write(
        package_dir.join("package.json"),
        "{\"name\":\"playwright\",\"version\":\"0.0.0-fake\",\"main\":\"index.js\"}\n",
    )
    .unwrap();
    std::fs::write(package_dir.join("index.js"), FAKE_PLAYWRIGHT).unwrap();
}

fn package_json() -> String {
    // The closed static goal has no explicit port, so the profile contract
    // checks the scripts on the default 3011. `start` is omitted: the browser
    // probe then starts the real Next server on the free port taken from the
    // phase plan text (`npx --no-install next start -p <port>`).
    //
    // The next build is real; the screen interaction check uses a fake
    // Playwright. The fake fetches the opened URL's real HTML and reports the
    // real <main> text and whether anything clickable is present.
    // `playwright` is a workspace-local file dependency so the real
    // `npm install --ignore-scripts` after dependency reconciliation installs
    // the fake module (an unlisted `node_modules/playwright` could be pruned).
    format!(
        r#"{{"dependencies":{{"next":"^14.2.0","react":"^18.3.0","react-dom":"^18.3.0"}},"devDependencies":{{"typescript":"^5.5.0","@types/node":"^20.14.0","@types/react":"^18.3.0","@types/react-dom":"^18.3.0","tailwindcss":"^3.4.19","postcss":"^8.5.15","autoprefixer":"^10.4.20","playwright":"file:./fake-playwright"}},"scripts":{{"build":"next build","dev":"next dev -p {LOGICAL_PORT}"}}}}"#
    )
}

fn free_local_port() -> u16 {
    loop {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        if port != LOGICAL_PORT && port != 3000 {
            return port;
        }
    }
}

fn host_command_path(name: &str) -> PathBuf {
    let output = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("command -v {name}"))
        .output()
        .unwrap_or_else(|err| panic!("failed to resolve {name}: {err}"));
    assert!(
        output.status.success(),
        "{name} must be available on PATH: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    assert!(
        !text.is_empty(),
        "{name} must resolve to an executable path"
    );
    let path = PathBuf::from(text);
    assert!(
        path.is_absolute(),
        "{name} must resolve to an absolute path: {}",
        path.display()
    );
    assert!(
        path.is_file(),
        "{name} must resolve to a file: {}",
        path.display()
    );
    path
}

fn machine_independent_env(root: &Path) -> Vec<(&'static str, Option<OsString>)> {
    let mut path_entries = Vec::new();
    for name in ["node", "npm", "npx"] {
        let path = host_command_path(name);
        let parent = path
            .parent()
            .unwrap_or_else(|| panic!("{name} has no parent directory: {}", path.display()))
            .to_path_buf();
        if !path_entries.contains(&parent) {
            path_entries.push(parent);
        }
    }
    for fallback in ["/usr/bin", "/bin", "/usr/sbin", "/sbin"] {
        let path = PathBuf::from(fallback);
        if path.is_dir() && !path_entries.contains(&path) {
            path_entries.push(path);
        }
    }
    let path = std::env::join_paths(path_entries.iter().map(|entry| entry.as_os_str()))
        .expect("join PATH entries");
    let home = root.join("empty-home");
    let prefix = root.join("empty-prefix");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&prefix).unwrap();
    vec![
        ("PATH", Some(path)),
        ("HOME", Some(home.into_os_string())),
        ("COMMANDAGENT_PLAYWRIGHT_DIR", None),
        ("ANVIL_PLAYWRIGHT_DIR", None),
        ("NODE_PATH", None),
        ("NODE_ENV", None),
        ("npm_config_prefix", Some(prefix.into_os_string())),
    ]
}

struct EnvRestore {
    saved: Vec<(&'static str, Option<OsString>)>,
}

impl EnvRestore {
    fn apply(changes: Vec<(&'static str, Option<OsString>)>) -> Self {
        let mut saved = Vec::with_capacity(changes.len());
        for (key, value) in changes {
            saved.push((key, std::env::var_os(key)));
            // SAFETY: callers hold PROCESS_ENV_LOCK; this test binary has no
            // other test thread reading these variables while the guard lives.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
        Self { saved }
    }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        // SAFETY: PROCESS_ENV_LOCK is still held while this guard is dropped.
        unsafe {
            for (key, value) in &self.saved {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }
}

fn assert_workspace_fake_playwright(root: &Path) {
    let resolution = match interaction_probe::playwright_availability(root) {
        ProbeAvailability::Available(resolution) => resolution,
        ProbeAvailability::Unavailable(reason) => {
            panic!("expected the workspace fake Playwright, got unavailable: {reason}")
        }
    };
    assert_eq!(resolution.location, "workspace_root", "{resolution:?}");
    assert_eq!(resolution.version, "0.0.0-fake", "{resolution:?}");
    let module_path = std::fs::canonicalize(&resolution.module_path).unwrap_or_else(|err| {
        panic!(
            "canonicalize resolved Playwright module {}: {err}",
            resolution.module_path
        )
    });
    let root = std::fs::canonicalize(root).expect("canonicalize workspace root");
    assert!(
        module_path.starts_with(&root),
        "Playwright module {} must be inside the workspace {}",
        module_path.display(),
        root.display()
    );
}

#[test]
fn fake_playwright_resolution_is_machine_independent() {
    let _env_lock = PROCESS_ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = tempfile::tempdir().unwrap();
    install_fake_playwright(&dir.path().join("node_modules").join("playwright"));
    assert_workspace_fake_playwright(dir.path());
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
    "export default function Page(){return <main>Static Next.js page</main>;}\n"
}

fn config(root: PathBuf) -> Config {
    Config {
        workspace_root: root.clone(),
        state_dir: root.join("state"),
        eval_events_path: None,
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
        profile: "generic".to_string(),
        profile_explicit: false,
        profile_inference: None,
        style: "default".to_string(),
        action: Action::Repl,
    }
}

#[derive(Clone)]
struct ScriptedClient {
    label: &'static str,
    state: Arc<Mutex<ScriptedState>>,
}

struct ScriptedState {
    replies: Vec<AssistantReply>,
}

impl ScriptedClient {
    fn new(label: &'static str, replies: Vec<AssistantReply>) -> Self {
        Self {
            label,
            state: Arc::new(Mutex::new(ScriptedState { replies })),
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
        let mut state = self.state.lock().unwrap();
        if state.replies.is_empty() {
            anyhow::bail!("{} fake replies exhausted", self.label);
        }
        Ok(state.replies.remove(0))
    }
}

fn write_tool(path: &str, content: &str) -> ToolCall {
    ToolCall::new("Write", json!({"path": path, "content": content}))
}

fn setup_step_plan(goal: &str, check_path: &str) -> String {
    let mut expected_paths = vec![
        "package.json".to_string(),
        "tsconfig.json".to_string(),
        "postcss.config.js".to_string(),
        "tailwind.config.ts".to_string(),
        "src/app/layout.tsx".to_string(),
        "src/app/page.tsx".to_string(),
        "src/app/globals.css".to_string(),
        "src/app/global.d.ts".to_string(),
    ];
    expected_paths.push(check_path.to_string());
    serde_json::to_string(&StepPlan {
        goal: goal.to_string(),
        steps: vec![PlanStep {
            id: "create-and-check-artifacts".to_string(),
            kind: "setup".to_string(),
            expected_result: "pass".to_string(),
            instruction: format!(
                "Create the declared artifacts including {check_path} and keep the Next.js files coherent"
            ),
            expected_paths,
            verify: Vec::new(),
        }],
    })
    .unwrap()
}

/// The final acceptance runs the real dependency reconciliation and the real
/// build verification. The next build is real; the screen interaction check
/// uses a fake Playwright. A missing `npm`, an unreachable registry, or a
/// failing build fails this test through the assertions below.
#[test]
fn final_acceptance_reconciles_dependencies_and_runs_the_real_next_build() {
    let _env_lock = PROCESS_ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let _env = EnvRestore::apply(machine_independent_env(dir.path()));
    install_fake_playwright(&dir.path().join(FAKE_PLAYWRIGHT_PACKAGE));
    let port = free_local_port();
    let events_path = dir.path().join("events.jsonl");
    let mut cfg = config(dir.path().to_path_buf());
    cfg.eval_events_path = Some(events_path.clone());

    let package = package_json();
    let goal = "Create a Next.js static page";
    let mut planner = ScriptedClient::new(
        "planner",
        vec![
            AssistantReply::text(setup_step_plan(goal, "check_scaffold.py")),
            AssistantReply::text(setup_step_plan(goal, "check_finish.py")),
        ],
    );
    let mut execution = ScriptedClient::new(
        "executor",
        vec![
            AssistantReply {
                content: String::new(),
                tool_calls: vec![
                    write_tool("package.json", &package),
                    write_tool("tsconfig.json", tsconfig_json()),
                    write_tool("postcss.config.js", postcss_config()),
                    write_tool("tailwind.config.ts", tailwind_config()),
                    write_tool("src/app/page.tsx", page_source()),
                    write_tool("src/app/layout.tsx", layout_source()),
                    write_tool("src/app/globals.css", globals_css()),
                    write_tool("src/app/global.d.ts", "declare module \"*.css\";\n"),
                    write_tool("check_scaffold.py", "x = 1\n"),
                ],
                prompt_tokens: None,
                completion_tokens: None,
            },
            AssistantReply {
                content: String::new(),
                tool_calls: vec![write_tool("check_finish.py", "x = 2\n")],
                prompt_tokens: None,
                completion_tokens: None,
            },
        ],
    );
    let plan = UltraPlan {
        goal: goal.to_string(),
        profile: "nextjs".to_string(),
        style: "default".to_string(),
        intent: "create".to_string(),
        phases: vec![
            UltraPhase {
                id: "scaffold".to_string(),
                prompt: format!("Scaffold the static page on port {port}"),
            },
            UltraPhase {
                id: "finish".to_string(),
                prompt: format!("Finish the static page on port {port}"),
            },
        ],
    };

    let result = run_ultra_plan(&mut planner, &mut execution, &plan, &cfg).map_err(|err| {
        format!(
            "{err:#}\nevents:\n{}",
            std::fs::read_to_string(&events_path).unwrap_or_default()
        )
    });

    // The real install and build left their artifacts in the workspace.
    assert!(
        dir.path().join("node_modules/next/package.json").is_file(),
        "npm install did not create node_modules/next"
    );
    assert!(
        dir.path().join("node_modules/.bin/next").is_file(),
        "npm install did not create node_modules/.bin/next"
    );
    assert!(
        dir.path().join(".next").is_dir(),
        "next build did not create .next"
    );
    assert!(
        dir.path()
            .join("node_modules/playwright/package.json")
            .is_file(),
        "npm install did not keep the workspace fake Playwright"
    );
    assert_workspace_fake_playwright(dir.path());

    let event_text = std::fs::read_to_string(&events_path).unwrap();
    let events = event_text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();

    // The final acceptance before the reconciliation saw the build verification
    // fail only because the dependencies were missing.
    let blocked = events
        .iter()
        .find(|event| {
            event["event"] == "ultra_final_acceptance"
                && event["external_contract_checked"] == true
                && event["external_contract_ok"] == false
        })
        .unwrap_or_else(|| panic!("no dependency-blocked acceptance in:\n{event_text}"));
    assert_eq!(
        blocked["final_acceptance_status"], "incomplete",
        "{blocked:#?}"
    );
    assert!(
        blocked["primary_reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("dependency_setup_missing")),
        "{blocked:#?}"
    );

    // The dependency reconciliation ran the real npm install and passed.
    let reconciliation = events
        .iter()
        .find(|event| event["event"] == "dependency_setup_reconciliation")
        .unwrap_or_else(|| panic!("no dependency reconciliation in:\n{event_text}"));
    assert_eq!(reconciliation["status"], "passed", "{reconciliation:#?}");
    assert_eq!(reconciliation["attempted"], true, "{reconciliation:#?}");
    assert_eq!(
        reconciliation["command"], "npm install --ignore-scripts",
        "{reconciliation:#?}"
    );
    assert!(
        reconciliation["added"]
            .as_array()
            .is_some_and(|added| added.iter().any(|path| path == "node_modules/next")),
        "{reconciliation:#?}"
    );

    // The completion contract's build verification passed after the install.
    let accepted = events
        .iter()
        .find(|event| {
            event["event"] == "ultra_final_acceptance"
                && event["external_contract_checked"] == true
                && event["external_contract_ok"] == true
        })
        .unwrap_or_else(|| panic!("no passed build verification in:\n{event_text}"));
    assert_eq!(
        accepted["final_acceptance_status"], "full_success",
        "{accepted:#?}"
    );
    assert_eq!(accepted["release_gate_status"], "pass", "{accepted:#?}");
    let build_diagnosis = accepted["command_diagnoses"]
        .as_array()
        .and_then(|diagnoses| {
            diagnoses
                .iter()
                .find(|diagnosis| diagnosis["command"] == "npm run build")
        })
        .unwrap_or_else(|| panic!("no npm run build diagnosis in:\n{accepted:#?}"));
    assert_eq!(build_diagnosis["kind"], "build", "{build_diagnosis:#?}");
    assert!(
        build_diagnosis["execution_failure"].is_null(),
        "{build_diagnosis:#?}"
    );

    assert_eq!(
        result.unwrap(),
        "ultra-plan-run complete: 2 phases",
        "final acceptance must pass after the real install and build"
    );
    assert!(
        events
            .iter()
            .any(|event| event["event"] == "ultra_plan_complete"),
        "run did not complete:\n{event_text}"
    );
}
