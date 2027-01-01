//! Issue #1635 through the binary: a generic run is judged by the files it
//! created or changed, whatever the folder already held, against a loopback
//! fake provider. The REPL rows, the second command of one REPL, resume and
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
    Server::spawn(move |_index, body| {
        let text = body["messages"].to_string();
        if text.contains("You are CommandAgent's ultra planner") {
            return text_reply(&format!(
                "goal: \"{GOAL}\"\nprofile: \"generic\"\nstyle: \"default\"\nintent: \"create\"\nphases:\n  - id: \"build\"\n    prompt: \"Build the app\"\n  - id: \"confirm\"\n    prompt: \"Confirm the app\"\n"
            ));
        }
        if text.contains("You are a deterministic planning component") {
            let mut paths = writes
                .iter()
                .map(|(path, _)| path.clone())
                .collect::<Vec<_>>();
            if paths.is_empty() {
                paths.push("README.md".to_string());
            }
            return text_reply(
                &json!({
                    "goal": GOAL,
                    "steps": [{
                        "id": "build-app",
                        "kind": "implement",
                        "expected_result": "pass",
                        "instruction": "Build the app",
                        "expected_paths": paths,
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

fn run_binary(root: &Path, server: Server, extra: &[&str]) -> Run {
    let base_url = format!("http://{}/v1", server.address);
    let events_path = root.join(".commandagent/runs/issue-1635/events.jsonl");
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
