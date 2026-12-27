use std::cell::Cell;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{BrowserInteractionObservation, BrowserInteractionProbeOptions};

thread_local! {
    static SCREEN_ONLY: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn active() -> bool {
    SCREEN_ONLY.with(Cell::get)
}

pub(crate) fn with_active<R>(active: bool, f: impl FnOnce() -> R) -> R {
    let previous = SCREEN_ONLY.with(|flag| {
        let previous = flag.get();
        flag.set(active);
        previous
    });
    let result = f();
    SCREEN_ONLY.with(|flag| flag.set(previous));
    result
}

pub(crate) fn run_evidence_path(evidence_path: &Path) -> PathBuf {
    evidence_path.with_file_name("browser-screen.json")
}

pub(crate) fn effective_evidence_path(screen_only: bool, evidence_path: &Path) -> PathBuf {
    if screen_only {
        run_evidence_path(evidence_path)
    } else {
        evidence_path.to_path_buf()
    }
}

pub(crate) fn probe_options(screen_only: bool, options: BrowserInteractionProbeOptions) -> Value {
    if screen_only {
        serde_json::json!({
            "persistence_required": options.persistence_required,
            "text_entry_required": options.text_entry_required,
            "token_echo_required": options.token_echo_required,
            "screen_only": true,
        })
    } else {
        serde_json::to_value(options)
            .unwrap_or_else(|_| serde_json::json!({"persistence_required": false}))
    }
}

#[cfg(test)]
pub(crate) fn write_probe_result(
    root: &Path,
    screen_only: bool,
    evidence_path: &Path,
    value: &Value,
    observation: &BrowserInteractionObservation,
) {
    if screen_only {
        write_value(root, evidence_path, value);
    } else {
        super::write_interaction_value(
            root,
            evidence_path,
            &super::interaction_observation_json(observation),
        );
    }
}

pub(crate) fn after_probe_result(
    root: &Path,
    screen_only: bool,
    evidence_path: &Path,
    value: &Value,
    observation: &BrowserInteractionObservation,
) {
    if screen_only {
        write_value(root, evidence_path, value);
    } else {
        super::mirror_interaction_observation(root, evidence_path, observation);
    }
}

pub(crate) fn workspace_evidence_path(root: &Path) -> PathBuf {
    crate::runtime_paths::evidence_dir(root).join("browser-screen.json")
}

pub(crate) fn write_value(root: &Path, evidence_path: &Path, value: &Value) {
    let mut value = value.clone();
    if let Some(context) = crate::sensitive_data::active_for(Some(root)) {
        context.scrub_value_lenient(&mut value);
    }
    if let Ok(text) = serde_json::to_string_pretty(&value) {
        let text = format!("{text}\n");
        let path = run_evidence_path(evidence_path);
        write_text(&path, &text);
        let workspace = workspace_evidence_path(root);
        if workspace != path {
            write_text(&workspace, &text);
        }
    }
}

fn write_text(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, text);
}

pub(crate) fn interactive_elements(value: &Value) -> Option<Vec<String>> {
    value
        .get("interactive_elements")?
        .as_array()?
        .iter()
        .map(|item| item.as_str().map(str::to_string))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};

    use serde_json::Value;

    use super::super::{
        BrowserInteractionProbeOptions, PlaywrightResolution,
        probe_browser_interaction_against_running_server,
        probe_browser_interaction_against_running_server_with_options,
        write_test_availability_override, write_test_availability_override_with_resolution,
        write_test_node_program_override,
    };

    #[test]
    fn interaction_probe_uses_one_required_interactive_selector() {
        let source = include_str!("../assets/interaction_probe.js");
        let selector = "canvas, button, [role=button], input, select, textarea, [contenteditable], [data-anvil-action], [data-anvil-state], summary, [role=checkbox], [role=switch], [role=tab]";
        assert_eq!(
            source
                .matches(&format!(
                    "const INTERACTIVE_ELEMENTS_SELECTOR = \"{selector}\";"
                ))
                .count(),
            1
        );
        assert_eq!(
            source
                .matches("page.locator(INTERACTIVE_ELEMENTS_SELECTOR).first()")
                .count(),
            2
        );
        assert_eq!(
            source
                .matches("document.querySelectorAll(selector)")
                .count(),
            2
        );
        assert!(!source.contains("[contenteditable='true']"));
        assert!(!selector.contains("a[href]"));
        assert!(!selector.contains("[role=link]"));
    }

    #[test]
    fn interactive_elements_requires_a_string_array() {
        assert_eq!(super::interactive_elements(&serde_json::json!({})), None);
        assert_eq!(
            super::interactive_elements(&serde_json::json!({"interactive_elements": "button"})),
            None
        );
        assert_eq!(
            super::interactive_elements(
                &serde_json::json!({"interactive_elements": ["button", 1]})
            ),
            None
        );
        assert_eq!(
            super::interactive_elements(
                &serde_json::json!({"interactive_elements": ["button", "canvas"]})
            ),
            Some(vec!["button".to_string(), "canvas".to_string()])
        );
    }

    fn node_available() -> bool {
        matches!(
            Command::new("node")
                .arg("--version")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status(),
            Ok(status) if status.success()
        )
    }

    fn spawn_http_server() -> Option<(u16, thread::JoinHandle<()>)> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).ok()?;
        let port = listener.local_addr().ok()?.port();
        listener.set_nonblocking(true).ok()?;
        let handle = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(15);
            while Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let mut buffer = [0_u8; 1024];
                        let _ = stream.read(&mut buffer);
                        let body = "<!doctype html><title>fake probe</title>";
                        let response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(response.as_bytes());
                        return;
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => return,
                }
            }
        });
        Some((port, handle))
    }

    fn install_fake_playwright(root: &Path, scenario: &str) -> PlaywrightResolution {
        let node_modules = root.join("node_modules");
        let playwright_dir = node_modules.join("playwright");
        std::fs::create_dir_all(&playwright_dir).unwrap();
        std::fs::write(
            playwright_dir.join("package.json"),
            "{\"name\":\"playwright\",\"version\":\"0.0.0-fake\",\"main\":\"index.js\"}\n",
        )
        .unwrap();
        let module = r#"
const scenario = "__SCENARIO__";
const started = Date.now();
let calls = 0;
class FakePage {
  constructor() { this.urlValue = ""; this.listeners = {}; }
  on(name, handler) { this.listeners[name] = handler; }
  emit(name, value) { const handler = this.listeners[name]; if (handler) handler(value); }
  url() { return this.urlValue; }
  async goto(url) { this.urlValue = url; }
  async reload() {}
  async waitForTimeout(ms) { await new Promise((resolve) => setTimeout(resolve, ms)); }
  async evaluate(fn, ...args) {
    calls += 1;
    const elapsed = Date.now() - started;
    let interactive = [];
    let text = "";
    let visible = false;
    let signature = "";
    if (scenario === "late_button") {
      text = "App";
      if (elapsed >= 500) {
        interactive = [{ tag: "BUTTON", action: "primary" }];
        visible = true;
        signature = "button";
      } else {
        signature = "loading";
      }
    } else if (scenario === "late_content") {
      if (elapsed >= 500) {
        text = "Static page";
        visible = true;
        signature = "static";
      } else {
        signature = "empty";
      }
    } else if (scenario === "empty_root") {
      signature = '<div id="root"></div>';
    } else if (scenario === "never_settles") {
      text = "Loading";
      visible = true;
      signature = "tick-" + calls;
    } else if (scenario === "pending_request") {
      if (!this.pendingRequest) {
        this.pendingRequest = {};
        this.emit("request", this.pendingRequest);
      }
      text = "Loading";
      visible = true;
      signature = "loading";
    } else if (scenario === "late_input_fetch") {
      if (!this.fetchRequest) {
        this.fetchRequest = {};
        this.emit("request", this.fetchRequest);
      }
      if (elapsed >= 1000) {
        if (!this.fetchFinished) {
          this.fetchFinished = true;
          this.emit("requestfinished", this.fetchRequest);
        }
        interactive = [{ tag: "INPUT", action: "" }];
        text = "Loaded";
        visible = true;
        signature = "input";
      } else {
        text = "Loading";
        visible = true;
        signature = "loading";
      }
    } else if (scenario === "static_text") {
      text = "Static page";
      visible = true;
      signature = "static";
    }
    const elements = interactive.map((item) => ({
      tagName: item.tag,
      getAttribute: (name) => name === "data-anvil-action" ? item.action : null,
      getBoundingClientRect: () => ({ width: 120, height: 40 }),
    }));
    const visibleElements = visible ? [{
      tagName: "MAIN",
      getAttribute: () => null,
      getBoundingClientRect: () => ({ width: 200, height: 100 }),
    }] : [];
    global.document = {
      body: { innerText: text, innerHTML: signature },
      documentElement: { innerText: text, innerHTML: signature },
      querySelectorAll: (selector) => selector.includes("role=tab") ? elements : visibleElements,
    };
    global.window = {
      getComputedStyle: () => ({ display: "block", visibility: "visible", opacity: "1" }),
    };
    return await fn(...args);
  }
}
module.exports = {
  chromium: {
    launch: async () => ({
      newPage: async () => new FakePage(),
      close: async () => {},
    }),
  },
};
"#
        .replace("__SCENARIO__", scenario);
        std::fs::write(playwright_dir.join("index.js"), module).unwrap();
        PlaywrightResolution {
            module_path: playwright_dir.join("index.js").display().to_string(),
            module_dir: playwright_dir.display().to_string(),
            node_path: Some(node_modules.display().to_string()),
            location: "fake_playwright".to_string(),
            version: "0.0.0-fake".to_string(),
        }
    }

    fn run_screen_probe(scenario: &str) -> Option<(tempfile::TempDir, Value)> {
        if !node_available() {
            eprintln!("skipping screen-only probe scenario because node is unavailable");
            return None;
        }
        let dir = tempfile::tempdir().unwrap();
        let resolution = install_fake_playwright(dir.path(), scenario);
        write_test_availability_override_with_resolution(dir.path(), true, Some(&resolution));
        let (port, server) = spawn_http_server()?;
        let run_dir = dir.path().join(".anvil/runs/screen");
        let evidence_path = run_dir.join("browser-interaction.json");
        let outcome = super::with_active(true, || {
            probe_browser_interaction_against_running_server_with_options(
                dir.path(),
                port,
                &run_dir,
                &evidence_path,
                Duration::from_secs(15),
                BrowserInteractionProbeOptions::default(),
            )
        });
        let _ = server.join();
        assert!(!evidence_path.exists(), "{scenario}: {outcome:?}");
        let screen = run_dir.join("browser-screen.json");
        assert!(screen.is_file(), "{scenario}: {outcome:?}");
        let value = serde_json::from_str(&std::fs::read_to_string(screen).unwrap()).unwrap();
        Some((dir, value))
    }

    #[test]
    #[cfg(unix)]
    fn stale_screen_record_with_no_child_output_is_not_pass() {
        let dir = tempfile::tempdir().unwrap();
        let fake_node = dir.path().join("fake-node.sh");
        crate::exec_fixture::stage(&fake_node, Some("#!/bin/sh\nexit 0\n"), "755");
        write_test_availability_override(dir.path(), true);
        write_test_node_program_override(dir.path(), &fake_node);
        let run_dir = dir.path().join(".anvil/runs/stale-screen");
        std::fs::create_dir_all(&run_dir).unwrap();
        let evidence_path = run_dir.join("browser-interaction.json");
        let screen_path = run_dir.join("browser-screen.json");
        std::fs::write(
            &screen_path,
            r#"{"ok":true,"status":"passed","screen_rendered":true,"interactive_elements":[]}"#,
        )
        .unwrap();
        let outcome = super::with_active(true, || {
            probe_browser_interaction_against_running_server(
                dir.path(),
                34001,
                &run_dir,
                &evidence_path,
                Duration::from_secs(1),
            )
        });
        let observation = outcome.observation().expect("observation");
        assert!(!observation.ok, "{observation:?}");
        assert_eq!(
            observation.failure_kind,
            "probe_infrastructure_failed:probe_evidence_missing"
        );
        let written = std::fs::read_to_string(&screen_path).unwrap();
        assert!(written.contains("\"ok\": false"), "{written}");
    }

    #[test]
    fn screen_check_reports_a_late_interactive_element_as_present() {
        let Some((_dir, value)) = run_screen_probe("late_button") else {
            return;
        };
        assert_eq!(value["ok"], true, "{value}");
        assert_eq!(value["status"], "passed", "{value}");
        assert_eq!(value["screen_rendered"], true, "{value}");
        assert_eq!(
            value["interactive_elements"],
            serde_json::json!(["button[data-anvil-action=primary]"]),
            "{value}"
        );
    }

    #[test]
    fn screen_check_accepts_visible_content_appearing_within_bound() {
        let Some((_dir, value)) = run_screen_probe("late_content") else {
            return;
        };
        assert_eq!(value["ok"], true, "{value}");
        assert_eq!(value["status"], "passed", "{value}");
        assert_eq!(value["screen_rendered"], true, "{value}");
        assert_eq!(
            value["interactive_elements"],
            serde_json::json!([]),
            "{value}"
        );
    }

    #[test]
    fn screen_check_does_not_count_an_empty_root_div_as_rendered() {
        let Some((_dir, value)) = run_screen_probe("empty_root") else {
            return;
        };
        assert_eq!(value["ok"], false, "{value}");
        assert_eq!(value["status"], "unavailable", "{value}");
        assert_eq!(value["screen_rendered"], false, "{value}");
        assert_eq!(value["failure_kind"], "screen_check_unverified", "{value}");
    }

    #[test]
    fn screen_check_marks_never_settling_content_unverified() {
        let Some((_dir, value)) = run_screen_probe("never_settles") else {
            return;
        };
        assert_eq!(value["ok"], false, "{value}");
        assert_eq!(value["status"], "unavailable", "{value}");
        assert_eq!(value["screen_rendered"], true, "{value}");
        assert_eq!(value["failure_kind"], "screen_check_unverified", "{value}");
    }

    #[test]
    fn screen_check_marks_unfinished_network_at_bound_unverified_with_reason() {
        let Some((_dir, value)) = run_screen_probe("pending_request") else {
            return;
        };
        assert_eq!(value["ok"], false, "{value}");
        assert_eq!(value["status"], "unavailable", "{value}");
        assert_eq!(value["failure_kind"], "screen_check_unverified", "{value}");
        assert_eq!(
            value["remediation"], "not verified because network activity did not finish",
            "{value}"
        );
    }

    #[test]
    fn screen_check_accepts_input_after_fetch_within_bound() {
        let Some((_dir, value)) = run_screen_probe("late_input_fetch") else {
            return;
        };
        assert_eq!(value["ok"], true, "{value}");
        assert_eq!(value["status"], "passed", "{value}");
        assert_eq!(
            value["interactive_elements"],
            serde_json::json!(["input"]),
            "{value}"
        );
    }

    #[test]
    fn screen_check_static_text_without_network_passes() {
        let Some((_dir, value)) = run_screen_probe("static_text") else {
            return;
        };
        assert_eq!(value["ok"], true, "{value}");
        assert_eq!(value["status"], "passed", "{value}");
        assert_eq!(
            value["interactive_elements"],
            serde_json::json!([]),
            "{value}"
        );
    }
}
