//! Issue #1635 through the binary: a generic run is judged by the files it
//! created or changed, whatever the folder already held, against a loopback
//! fake provider. A run of the recovery plan a failed run names counts what
//! that run left. The REPL rows, the second command of one REPL, resume and
//! the unmeasured cases are in `evidence/run_attribution.rs`.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

const MODEL: &str = "issue-1635-fake-model";
const GOAL: &str = "Create a todo list app in Lua";

const FORM: &str = r#"import { useState } from "react";

export default function Form() {
  const [items, setItems] = useState([]);
  const [text, setText] = useState("");
  return (
    <form onSubmit={(event) => { event.preventDefault(); setItems([...items, text]); }}>
      <input value={text} onChange={(event) => setText(event.target.value)} />
      <button type="submit">Add</button>
      <ul>{items.map((item) => <li key={item}>{item}</li>)}</ul>
    </form>
  );
}
"#;
const COUNTER: &str = r#"import { useState } from "react";

export default function Counter() {
  const [count, setCount] = useState(0);
  return <button onClick={() => setCount(count + 1)}>{count}</button>;
}
"#;
const PROGRAM: &str = "import sys\n\nprint(len(sys.stdin.read().split()))\n";
const STUB: &str = "-- not implemented\n";
const TODO: &str = r#"local items = {}

while true do
  io.write("add <text>, rm <number> or quit> ")
  local line = io.read()
  if not line or line == "quit" then
    break
  end
  if line:sub(1, 4) == "add " then
    table.insert(items, line:sub(5))
  elseif line:sub(1, 3) == "rm " then
    table.remove(items, tonumber(line:sub(4)))
  end
  for index, item in ipairs(items) do
    print(index .. ". " .. item)
  end
end
"#;

const EXISTING: [&str; 4] = ["none", "form", "counter", "program"];
const ACTIONS: [&str; 5] = ["read", "notes", "stub", "program", "change"];

fn existing_file(existing: &str) -> Option<(&'static str, &'static str)> {
    match existing {
        "none" => None,
        "form" => Some(("src/Form.jsx", FORM)),
        "counter" => Some(("src/Counter.jsx", COUNTER)),
        "program" => Some(("tool.py", PROGRAM)),
        other => panic!("unknown existing file {other}"),
    }
}

/// The files the model writes; `None` when the row does not exist.
fn writes(existing: &str, action: &str) -> Option<Vec<(String, String)>> {
    let one = |path: &str, content: &str| vec![(path.to_string(), content.to_string())];
    Some(match action {
        "read" => Vec::new(),
        "notes" => one("NOTES.md", "# Notes\n\nRead the project.\n"),
        "stub" => one("todo.lua", STUB),
        "program" => one("todo.lua", TODO),
        "change" => {
            let (path, content) = existing_file(existing)?;
            let changed = match existing {
                "form" => content.replace(
                    "<li key={item}>{item}</li>",
                    "<li key={item}>{item}<button onClick={() => setItems(items.filter((other) => other !== item))}>Done</button></li>",
                ),
                "counter" => FORM.replace("Form", "Counter"),
                _ => TODO.replace("add <text>", "todo: add <text>").replace("todo:", "tasks:"),
            };
            if existing == "program" {
                one(
                    path,
                    "items = []\nwhile True:\n    line = input(\"add <text> or quit> \")\n    if line == \"quit\":\n        break\n    items.append(line)\n    for index, item in enumerate(items):\n        print(index, item)\n",
                )
            } else {
                one(path, &changed)
            }
        }
        other => panic!("unknown action {other}"),
    })
}

fn read_call(path: &str) -> Value {
    json!({
        "id": "call-1635-read",
        "type": "function",
        "function": {"name": "Read", "arguments": json!({"path": path}).to_string()},
    })
}

fn server(writes: Vec<(String, String)>) -> Server {
    let mut expected = writes
        .iter()
        .map(|(path, _)| path.clone())
        .collect::<Vec<_>>();
    if expected.is_empty() {
        expected.push("README.md".to_string());
    }
    server_expecting(writes, expected)
}

/// A provider whose step plans ask for `expected` while its model writes
/// `writes`.
fn server_expecting(writes: Vec<(String, String)>, expected: Vec<String>) -> Server {
    Server::spawn(move |_index, body| {
        let text = body["messages"].to_string();
        if text.contains("You are CommandAgent's ultra planner") {
            return text_reply(&format!(
                "goal: \"{GOAL}\"\nprofile: \"generic\"\nstyle: \"default\"\nintent: \"create\"\nphases:\n  - id: \"build\"\n    prompt: \"Build the app\"\n  - id: \"confirm\"\n    prompt: \"Confirm the app\"\n"
            ));
        }
        if text.contains("You are a deterministic planning component") {
            return text_reply(
                &json!({
                    "goal": GOAL,
                    "steps": [{
                        "id": "build-app",
                        "kind": "implement",
                        "expected_result": "pass",
                        "instruction": "Build the app",
                        "expected_paths": expected,
                        "verify": [],
                    }]
                })
                .to_string(),
            );
        }
        let answered = body["messages"]
            .as_array()
            .and_then(|messages| messages.last())
            .is_some_and(|message| message["role"] == "tool");
        if answered {
            return text_reply("done");
        }
        if writes.is_empty() {
            return tool_reply(vec![read_call("README.md")]);
        }
        tool_reply(
            writes
                .iter()
                .enumerate()
                .map(|(index, (path, content))| {
                    write_call(path, content, &format!("call-1635-{index}"))
                })
                .collect(),
        )
    })
}

fn workspace(existing: &str) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let write = |rel: &str, content: &str| {
        let path = root.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    };
    write("README.md", "# project\n");
    if let Some((path, content)) = existing_file(existing) {
        write(path, content);
    }
    std::fs::create_dir_all(root.path().join(".commandagent/home")).unwrap();
    root
}

struct Run {
    code: Option<i32>,
    output: String,
    events: Vec<Value>,
}

const RUN: &str = "issue-1635";

fn run_binary(root: &Path, server: Server, extra: &[&str]) -> Run {
    run_binary_in(root, RUN, server, extra)
}

/// One process whose events go to the run record named `record`.
fn run_binary_in(root: &Path, record: &str, server: Server, extra: &[&str]) -> Run {
    let base_url = format!("http://{}/v1", server.address);
    let events_path = root.join(format!(".commandagent/runs/{record}/events.jsonl"));
    let child = Command::new(env!("CARGO_BIN_EXE_commandagent"))
        .current_dir(root)
        .env("HOME", root.join(".commandagent/home"))
        .env("COMMANDAGENT_EVAL_EVENTS", &events_path)
        .env_remove("OPENAI_API_KEY")
        .args(["--no-preset", "--cwd"])
        .arg(root)
        .arg("--state-dir")
        .arg(root.join(".commandagent/state"))
        .args(["--provider", "openai-compatible", "--base-url", &base_url])
        .args(["--model", MODEL, "--planner-provider", "openai-compatible"])
        .args(["--planner-model", MODEL, "--chat-timeout-secs", "30"])
        .args(["--max-iterations", "8", "--yes", "--no-footer"])
        .args(extra)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("commandagent");
    let output = child.wait_with_output().expect("commandagent output");
    server.finish();
    let events = std::fs::read_to_string(&events_path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect();
    Run {
        code: output.status.code(),
        output: format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
        events,
    }
}

struct Server {
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: std::thread::JoinHandle<Vec<Value>>,
}

impl Server {
    fn spawn<F>(responder: F) -> Self
    where
        F: Fn(usize, &Value) -> String + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        listener.set_nonblocking(true).expect("nonblocking");
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            let requests = Arc::new(Mutex::new(Vec::new()));
            while !thread_stop.load(Ordering::SeqCst) {
                let mut stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("accept: {error}"),
                };
                stream.set_nonblocking(false).expect("blocking stream");
                let (head, body) = read_request(&mut stream);
                let first_line = head.lines().next().unwrap_or_default().to_ascii_lowercase();
                let path = first_line.split_whitespace().nth(1).unwrap_or_default();
                let reply =
                    if first_line.starts_with("post ") && path.ends_with("/chat/completions") {
                        let mut recorded = requests.lock().unwrap();
                        let index = recorded.len();
                        recorded.push(body.clone());
                        drop(recorded);
                        responder(index, &body)
                    } else if path.ends_with("/models") {
                        json!({"object": "list", "data": [{"id": MODEL}]}).to_string()
                    } else {
                        "{}".to_string()
                    };
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                )
                .expect("response");
                stream.flush().expect("flush");
            }
            Arc::try_unwrap(requests)
                .expect("single owner")
                .into_inner()
                .unwrap()
        });
        Self {
            address,
            stop,
            handle,
        }
    }

    fn finish(self) -> Vec<Value> {
        self.stop.store(true, Ordering::SeqCst);
        self.handle.join().expect("server thread")
    }
}

fn read_request(stream: &mut TcpStream) -> (String, Value) {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("read timeout");
    let mut data = Vec::new();
    let mut buffer = [0_u8; 8192];
    loop {
        let read = stream.read(&mut buffer).expect("request");
        assert!(read > 0, "client closed before sending the request");
        data.extend_from_slice(&buffer[..read]);
        let Some(end) = data.windows(4).position(|window| window == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&data[..end]).to_string();
        let length = head
            .to_ascii_lowercase()
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(0);
        if data.len() >= end + 4 + length {
            let body = if length == 0 {
                Value::Null
            } else {
                serde_json::from_slice(&data[end + 4..end + 4 + length]).expect("request JSON")
            };
            return (head, body);
        }
    }
}

fn write_call(path: &str, content: &str, id: &str) -> Value {
    json!({
        "id": id,
        "type": "function",
        "function": {
            "name": "Write",
            "arguments": json!({"path": path, "content": content}).to_string(),
        }
    })
}

fn tool_reply(calls: Vec<Value>) -> String {
    json!({
        "id": "chatcmpl-1635",
        "object": "chat.completion",
        "model": MODEL,
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "", "tool_calls": calls},
            "finish_reason": "tool_calls",
        }],
        "usage": {"prompt_tokens": 20, "completion_tokens": 5},
    })
    .to_string()
}

fn text_reply(content: &str) -> String {
    json!({
        "id": "chatcmpl-1635",
        "object": "chat.completion",
        "model": MODEL,
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": content},
            "finish_reason": "stop",
        }],
        "usage": {"prompt_tokens": 20, "completion_tokens": 5},
    })
    .to_string()
}

const CONTRACT: &str = r#"{"required_evidence":["user_input_handler_evidence","stateful_update_evidence","visible_interactive_surface_evidence"]}"#;

#[derive(Clone, Copy, PartialEq)]
enum Entrance {
    UltraPlanRun,
    PlanRun,
    PromptWithContract,
}

fn run_row(entrance: Entrance, existing: &str, action: &str) -> Option<Run> {
    let writes = writes(existing, action)?;
    let root = workspace(existing);
    Some(run_in(entrance, &root, GOAL, writes, &[]))
}

fn run_in(
    entrance: Entrance,
    root: &tempfile::TempDir,
    goal: &str,
    writes: Vec<(String, String)>,
    extra: &[&str],
) -> Run {
    let contract = root.path().join(".commandagent/contract.json");
    std::fs::write(&contract, CONTRACT).unwrap();
    let mut args = extra.to_vec();
    args.extend(match entrance {
        Entrance::UltraPlanRun => vec!["--ultra-plan-run", goal],
        Entrance::PlanRun => vec!["--plan-run", goal],
        Entrance::PromptWithContract => vec![
            "--completion-contract-json",
            contract.to_str().unwrap(),
            "--prompt",
            goal,
        ],
    });
    run_binary(root.path(), server(writes), &args)
}

fn assert_table(entrance: Entrance) {
    for action in ACTIONS {
        let empty = run_row(entrance, "none", action);
        for existing in EXISTING {
            let Some(run) = run_row(entrance, existing, action) else {
                continue;
            };
            let row = format!("{existing}/{action}\n{}", run.output);
            let succeeded = run.code == Some(0);
            let satisfied_before = matches!(existing, "form" | "counter");
            match action {
                // Nothing was built: what the folder held does not matter.
                "read" | "notes" | "stub" => {
                    assert!(!succeeded, "{row}");
                    assert!(
                        run.events
                            .iter()
                            .all(|event| event["final_acceptance_status"] != "full_success"),
                        "{row}"
                    );
                }
                // The same program is judged as it is in an empty folder.
                "program" => {
                    let empty = empty.as_ref().expect("empty folder row");
                    assert_eq!(run.code, empty.code, "{row}");
                    if entrance != Entrance::PromptWithContract {
                        assert!(succeeded, "{row}");
                    }
                }
                _ => {
                    if satisfied_before || entrance != Entrance::PromptWithContract {
                        assert!(succeeded, "{row}");
                    }
                }
            }
            // The action prompt guard stops a read-only prompt before any check.
            let checked = !(entrance == Entrance::PromptWithContract && action == "read");
            if checked && action != "program" && action != "change" {
                assert_eq!(
                    run.output.contains("request_already_satisfied"),
                    satisfied_before,
                    "{row}"
                );
            }
        }
    }
}

#[test]
fn ultra_plan_run_counts_only_what_the_run_changed() {
    assert_table(Entrance::UltraPlanRun);
}

#[test]
fn plan_run_counts_only_what_the_run_changed() {
    assert_table(Entrance::PlanRun);
}

#[test]
fn prompt_with_a_contract_counts_only_what_the_run_changed() {
    assert_table(Entrance::PromptWithContract);
}

const SPLIT_PAGE: &str = r#"import { useState } from "react";
import TodoList from "../components/TodoList";

export default function Page() {
  const [items, setItems] = useState([]);
  const [text, setText] = useState("");
  const add = (event) => { event.preventDefault(); setItems([...items, text]); setText(""); };
  const remove = (item) => setItems(items.filter((other) => other !== item));
  return (
    <main>
      <form onSubmit={add}>
        <input value={text} onChange={(event) => setText(event.target.value)} />
        <button type="submit">Add</button>
      </form>
      <TodoList items={items} onRemove={remove} />
    </main>
  );
}
"#;
const SPLIT_LIST: &str = r#"export default function TodoList({ items, onRemove }) {
  return (
    <ul>
      {items.map((item) => (
        <li key={item}>{item}<button onClick={() => onRemove(item)}>Done</button></li>
      ))}
    </ul>
  );
}
"#;
const SPLIT_HTML: &str = r#"<!doctype html>
<html>
  <body>
    <form id="entry"><input id="text"><button type="submit">Add</button></form>
    <ul id="list"></ul>
    <script src="app.js"></script>
  </body>
</html>
"#;
const SPLIT_SCRIPT: &str = r#"let state = { items: [] };

function setState(next) {
  state = next;
  document.getElementById("list").innerHTML = state.items.map((item) => `<li>${item}</li>`).join("");
}

document.getElementById("entry").addEventListener("submit", (event) => {
  event.preventDefault();
  setState({ items: [...state.items, document.getElementById("text").value] });
});
"#;
const SPLIT_MAIN: &str = "import store\n\nwhile True:\n    line = input(\"add <text> or quit> \")\n    if line == \"quit\":\n        break\n    store.add(line)\n    for index, item in enumerate(store.items):\n        print(index, item)\n";
const SPLIT_STORE: &str = "items = []\n\n\ndef add(item):\n    items.append(item)\n";

const SPLIT_SWIFT: &str = "func onSubmit(_ s: Store, _ line: String) {\n    s.dispatch(line)\n}\n\nlet s = Store()\nwhile let line = readLine() {\n    onSubmit(s, line)\n}\n";
const SPLIT_SWIFT_STORE: &str = "class Store {\n    private var items: [String] = []\n\n    func dispatch(_ line: String) {\n        items.append(line)\n        print(items)\n    }\n}\n";

type Files = Vec<(&'static str, String)>;

fn workspace_of(files: &Files) -> tempfile::TempDir {
    let root = workspace("none");
    for (rel, content) in files {
        let path = root.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    root
}

/// Applications kept in two files, and a correct change to each of them alone.
fn split_applications() -> Vec<(Files, [(&'static str, String); 2])> {
    let two = |first: (&'static str, &str), second: (&'static str, &str)| {
        vec![
            (first.0, first.1.to_string()),
            (second.0, second.1.to_string()),
        ]
    };
    let page = SPLIT_PAGE.replace("../components/TodoList", "./TodoList");
    let guarded = "if (text) setItems([...items, text]);";
    let labelled = SPLIT_LIST.replace("<ul>", "<ul aria-label={`${items.length} items`}>");
    vec![
        (
            two(("src/App.jsx", &page), ("src/TodoList.jsx", SPLIT_LIST)),
            [
                (
                    "src/App.jsx",
                    page.replace("setItems([...items, text]);", guarded),
                ),
                ("src/TodoList.jsx", labelled.clone()),
            ],
        ),
        (
            two(
                ("src/app/page.tsx", SPLIT_PAGE),
                ("src/components/TodoList.tsx", SPLIT_LIST),
            ),
            [
                (
                    "src/app/page.tsx",
                    SPLIT_PAGE.replace("setItems([...items, text]);", guarded),
                ),
                ("src/components/TodoList.tsx", labelled.clone()),
            ],
        ),
        (
            two(
                (
                    "src/App.jsx",
                    &page.replace("./TodoList", "./components/TodoList"),
                ),
                ("src/components/TodoList/index.jsx", SPLIT_LIST),
            ),
            [
                (
                    "src/App.jsx",
                    page.replace("./TodoList", "./components/TodoList")
                        .replace("setItems([...items, text]);", guarded),
                ),
                ("src/components/TodoList/index.jsx", labelled.clone()),
            ],
        ),
        (
            two(
                ("main.swift", SPLIT_SWIFT),
                ("Store.swift", SPLIT_SWIFT_STORE),
            ),
            [
                (
                    "main.swift",
                    SPLIT_SWIFT.replace(
                        "    onSubmit(s, line)\n}\n",
                        "    if !line.isEmpty { onSubmit(s, line) }\n}\n",
                    ),
                ),
                (
                    "Store.swift",
                    SPLIT_SWIFT_STORE.replace("print(items)", "print(items.count, items)"),
                ),
            ],
        ),
        (
            two(("src/index.html", SPLIT_HTML), ("src/app.js", SPLIT_SCRIPT)),
            [
                (
                    "src/index.html",
                    SPLIT_HTML.replace("<body>", "<body>\n    <h1>Entries</h1>"),
                ),
                (
                    "src/app.js",
                    SPLIT_SCRIPT.replace("  setState({", "  if (!event) return;\n  setState({"),
                ),
            ],
        ),
        (
            two(("main.py", SPLIT_MAIN), ("store.py", SPLIT_STORE)),
            [
                (
                    "main.py",
                    SPLIT_MAIN.replace("    store.add(line)\n", "    store.add(line.strip())\n"),
                ),
                (
                    "store.py",
                    SPLIT_STORE.replace(
                        "    items.append(item)",
                        "    if item not in items:\n        items.append(item)",
                    ),
                ),
            ],
        ),
    ]
}

fn assert_split_applications(entrance: Entrance) {
    for (files, changes) in split_applications() {
        // The contract of this file asks for a screen, which a terminal
        // program does not have: these rows failed before the change too.
        if entrance == Entrance::PromptWithContract
            && ["main.py", "main.swift"].contains(&files[0].0)
        {
            continue;
        }
        for (path, content) in changes {
            let root = workspace_of(&files);
            let writes = vec![(path.to_string(), content)];
            let run = run_in(entrance, &root, GOAL, writes, &["--profile", "generic"]);
            assert_eq!(run.code, Some(0), "{path}\n{}", run.output);
            assert!(
                !run.output.contains("request_already_satisfied"),
                "{path}\n{}",
                run.output
            );
        }
    }
}

#[test]
fn ultra_plan_run_passes_a_change_to_one_file_of_a_split_application() {
    assert_split_applications(Entrance::UltraPlanRun);
}

#[test]
fn plan_run_passes_a_change_to_one_file_of_a_split_application() {
    assert_split_applications(Entrance::PlanRun);
}

#[test]
fn prompt_with_a_contract_passes_a_change_to_one_file_of_a_split_application() {
    assert_split_applications(Entrance::PromptWithContract);
}

/// Changes that belong to no application in the folder lend it nothing.
#[test]
fn a_change_that_joins_nothing_does_not_pass_on_the_pages_beside_it() {
    const SCRIPT: &str =
        "const fs = require(\"fs\");\nconsole.log(fs.readFileSync(0, \"utf8\").length);\n";
    const TOOL: &str =
        "from collections import Counter\nimport sys\n\nprint(Counter(sys.stdin.read().split()))\n";
    let files = vec![
        ("src/Form.jsx", FORM.to_string()),
        ("src/Counter.jsx", COUNTER.to_string()),
        ("tool.js", SCRIPT.to_string()),
        ("tool.py", TOOL.to_string()),
    ];
    let changes = [
        ("tool.js", SCRIPT.replace(".length", ".trim().length")),
        (
            "stub.js",
            "import \"./src/Form\";\n// not implemented\n".to_string(),
        ),
        ("README.md", "# project\n\nA todo list.\n".to_string()),
        (
            "tool.py",
            TOOL.replace("print(Counter", "print(len(Counter")
                .replace("()))", "())))"),
        ),
    ];
    for entrance in [
        Entrance::UltraPlanRun,
        Entrance::PlanRun,
        Entrance::PromptWithContract,
    ] {
        for (path, content) in &changes {
            // The Python row is judged against the contract's requirements.
            if *path == "tool.py" && entrance != Entrance::PromptWithContract {
                continue;
            }
            let root = workspace_of(&files);
            let writes = vec![(path.to_string(), content.clone())];
            // A goal that names no language, so that the run is asked for a
            // screen and its handlers.
            let run = run_in(entrance, &root, "Create a todo list app", writes, &[]);
            assert_ne!(run.code, Some(0), "{path}\n{}", run.output);
            assert!(
                run.events
                    .iter()
                    .all(|event| event["final_acceptance_status"] != "full_success"),
                "{path}\n{}",
                run.output
            );
        }
    }
}

#[test]
fn a_run_keeps_its_baseline_in_its_record_as_the_corpus_shows() {
    let expected: Value = serde_json::from_str(include_str!(
        "corpus/apps/issue1635-run-attribution/fixtures/run-attribution-1.json"
    ))
    .expect("fixture");
    let root = workspace("form");
    let writes = writes("form", "program").expect("row");
    let run = run_binary(root.path(), server(writes), &["--plan-run", GOAL]);
    let record = root.path().join(".commandagent/runs/issue-1635");

    let actual: Value = serde_json::from_str(
        &std::fs::read_to_string(record.join("run-attribution-1.json")).expect(&run.output),
    )
    .unwrap();
    for (key, value) in expected.as_object().unwrap() {
        match key.as_str() {
            "elapsed_ms" => assert!(actual[key].is_u64(), "{actual}"),
            // Digests are compared by path: the workspace holds these files.
            "entries" => assert_eq!(
                actual[key].as_object().unwrap().keys().collect::<Vec<_>>(),
                value.as_object().unwrap().keys().collect::<Vec<_>>(),
                "{actual}"
            ),
            _ => assert_eq!(&actual[key], value, "{key}: {actual}"),
        }
    }
    let written = std::fs::read_to_string(record.join("run-attribution-1.writes")).unwrap();
    assert_eq!(written, "\"todo.lua\"\n");
}

/// A run whose model writes `writes` while its step plans ask for `expected`.
fn run_expecting(
    root: &Path,
    record: &str,
    expected: &[&str],
    writes: &[(&str, &str)],
    args: &[&str],
) -> Run {
    let writes = writes
        .iter()
        .map(|(path, content)| (path.to_string(), content.to_string()))
        .collect();
    let expected = expected.iter().map(|path| path.to_string()).collect();
    let mut all = vec!["--profile", "generic"];
    all.extend_from_slice(args);
    run_binary_in(root, record, server_expecting(writes, expected), &all)
}

/// The recovery plan the latest failed run names.
fn recovery_plan(run: &Run) -> String {
    run.events
        .iter()
        .rev()
        .find_map(|event| {
            event["recovery_ultra_plan_path"]
                .as_str()
                .filter(|path| !path.is_empty())
        })
        .unwrap_or_else(|| panic!("no recovery plan\n{}", run.output))
        .to_string()
}

/// A run that wrote the page and not the script it loads, and failed.
fn run_missing_its_script(root: &Path) -> String {
    let failed = run_expecting(
        root,
        RUN,
        &["index.html", "app.js"],
        &[("index.html", SPLIT_HTML)],
        &["--ultra-plan-run", GOAL],
    );
    assert_ne!(failed.code, Some(0), "{}", failed.output);
    recovery_plan(&failed)
}

#[test]
fn the_recovery_plan_of_a_failed_run_passes_when_it_adds_the_missing_file() {
    // The screen application appends to the same record; a new command line
    // run takes a record of its own.
    for record in [RUN, "issue-1635-recovery"] {
        let root = workspace("none");
        let plan = run_missing_its_script(root.path());
        let run = run_expecting(
            root.path(),
            record,
            &["app.js"],
            &[("app.js", SPLIT_SCRIPT)],
            &["--run-ultra-plan", &plan],
        );
        assert_eq!(run.code, Some(0), "{record}\n{}", run.output);
        assert!(
            !run.output.contains("request_already_satisfied"),
            "{record}\n{}",
            run.output
        );
    }
}

#[test]
fn a_second_recovery_still_counts_from_the_first_run() {
    let root = workspace("none");
    let plan = run_missing_its_script(root.path());
    let failed = run_expecting(
        root.path(),
        "issue-1635-second",
        &["app.js", "style.css"],
        &[("app.js", SPLIT_SCRIPT)],
        &["--run-ultra-plan", &plan],
    );
    assert_ne!(failed.code, Some(0), "{}", failed.output);
    let plan = recovery_plan(&failed);
    let run = run_expecting(
        root.path(),
        "issue-1635-third",
        &["style.css"],
        &[("style.css", "ul { list-style: square; }\n")],
        &["--run-ultra-plan", &plan],
    );
    assert_eq!(run.code, Some(0), "{}", run.output);
}

fn assert_not_accepted(run: &Run, row: &str) {
    assert_ne!(run.code, Some(0), "{row}\n{}", run.output);
    assert!(
        run.events
            .iter()
            .all(|event| event["final_acceptance_status"] != "full_success"),
        "{row}\n{}",
        run.output
    );
}

#[test]
fn a_recovery_that_builds_nothing_or_follows_another_plan_does_not_pass() {
    const HAND: &str = "goal: \"Create a todo list app in Lua\"\nprofile: \"generic\"\nstyle: \"default\"\nintent: \"create\"\nphases:\n  - id: \"build\"\n    prompt: \"Build the app\"\n";
    let script: &[(&str, &str)] = &[("app.js", SPLIT_SCRIPT)];
    let rows: [(&str, &[(&str, &str)]); 4] = [
        ("nothing", &[]),
        (
            "unrelated",
            &[("NOTES.md", "# Notes\n"), ("todo.lua", STUB)],
        ),
        ("edited plan", script),
        ("written plan", script),
    ];
    for (row, writes) in rows {
        let root = workspace("none");
        let mut plan = run_missing_its_script(root.path());
        if row == "edited plan" {
            let path = root.path().join(&plan);
            let text = std::fs::read_to_string(&path).unwrap();
            std::fs::write(&path, format!("{text}\n# edited\n")).unwrap();
        }
        if row == "written plan" {
            plan = ".commandagent/plans/written.yaml".to_string();
            std::fs::write(root.path().join(&plan), HAND).unwrap();
        }
        let mut expected = writes.iter().map(|(path, _)| *path).collect::<Vec<_>>();
        if expected.is_empty() {
            expected.push("README.md");
        }
        let run = run_expecting(
            root.path(),
            "issue-1635-recovery",
            &expected,
            writes,
            &["--run-ultra-plan", &plan],
        );
        assert_not_accepted(&run, row);
    }
}

#[test]
fn a_page_from_before_the_failed_run_does_not_pass_its_recovery() {
    let root = workspace("form");
    let failed = run_expecting(
        root.path(),
        RUN,
        &["todo.lua", "store.lua"],
        &[("todo.lua", STUB)],
        &["--ultra-plan-run", GOAL],
    );
    assert_ne!(failed.code, Some(0), "{}", failed.output);
    let plan = recovery_plan(&failed);
    let run = run_expecting(
        root.path(),
        "issue-1635-recovery",
        &["README.md"],
        &[],
        &["--run-ultra-plan", &plan],
    );
    assert_not_accepted(&run, "page from before");
    // The files of the failed run are counted, so the notice does not call
    // them earlier files.
    assert!(
        run.output
            .contains("request_already_satisfied: these checks pass on the folder as a whole"),
        "{}",
        run.output
    );
    assert!(
        run.output.contains("or of a run it continues"),
        "{}",
        run.output
    );
}

#[test]
fn a_new_program_passes_beside_app_router_files() {
    let files = vec![
        (
            "src/app/layout.tsx",
            "export default function Layout({ children }) {\n  return <html><body>{children}</body></html>;\n}\n"
                .to_string(),
        ),
        ("src/app/page.tsx", FORM.to_string()),
        (
            "src/app/api/items/route.ts",
            "export async function GET() {\n  return Response.json([]);\n}\n".to_string(),
        ),
    ];
    for entrance in [Entrance::UltraPlanRun, Entrance::PlanRun] {
        let root = workspace_of(&files);
        let writes = vec![("todo.lua".to_string(), TODO.to_string())];
        let run = run_in(entrance, &root, GOAL, writes, &["--profile", "generic"]);
        assert_eq!(run.code, Some(0), "{}", run.output);
    }
}

/// Issue #1674: a Bash command over the check's bounds is refused, and the run
/// goes on to finish.
#[test]
fn a_run_goes_on_after_an_over_bound_command_is_refused() {
    let depth = 200;
    let mut command = String::new();
    for level in 0..depth {
        command.push_str(&format!("t <<E{level}\n"));
    }
    command.push_str("ls\n");
    for level in (0..depth).rev() {
        command.push_str(&format!("E{level}\n"));
    }
    let refused = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&refused);
    let server = Server::spawn(move |_index, body| {
        if body["messages"]
            .to_string()
            .contains("You are a deterministic planning component")
        {
            return text_reply(
                &json!({
                    "goal": GOAL,
                    "steps": [{
                        "id": "build-app",
                        "kind": "implement",
                        "expected_result": "pass",
                        "instruction": "Build the app",
                        "expected_paths": ["todo.lua"],
                        "verify": [],
                    }]
                })
                .to_string(),
            );
        }
        let last = body["messages"]
            .as_array()
            .and_then(|messages| messages.last())
            .cloned()
            .unwrap_or_default();
        if last["role"] != "tool" && !seen.load(Ordering::SeqCst) {
            return tool_reply(vec![json!({
                "id": "call-1674-bash",
                "type": "function",
                "function": {
                    "name": "Bash",
                    "arguments": json!({"command": command}).to_string(),
                },
            })]);
        }
        if last.to_string().contains("too long or nests too deeply") {
            seen.store(true, Ordering::SeqCst);
            return tool_reply(vec![write_call("todo.lua", TODO, "call-1674-write")]);
        }
        text_reply("done")
    });
    let root = workspace("none");
    let run = run_binary(
        root.path(),
        server,
        &["--profile", "generic", "--plan-run", GOAL],
    );
    assert!(refused.load(Ordering::SeqCst), "{}", run.output);
    assert_eq!(run.code, Some(0), "{}", run.output);
}
