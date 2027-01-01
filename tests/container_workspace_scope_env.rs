//! The proxy and package-index variables of `--workspace-scope container`,
//! measured with the real binary and a fake provider on the loopback address.
//!
//! Every variable is set only for the started program. The passwords are made
//! up, and every proxy address is a closed loopback port.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tempfile::TempDir;

#[path = "support/exec_fixture.rs"]
mod exec_fixture;

const PROXY: &str = "http://robot:made%2fup-pw-1@127.0.0.1:9";
const INDEX: &str = "https://madeup-token-2:@127.0.0.1:9/simple";
/// The password as written, with its `%xx` in upper case, decoded, with its user, in base64, and the tokens.
const HIDDEN: [&str; 8] = [
    "made%2fup-pw-1",
    "made%2Fup-pw-1",
    "made/up-pw-1",
    "robot:made",
    "cm9ib3Q6bWFkZS91cC1wdy0x",
    "madeup-token-2",
    "bWFkZXVwLXRva2VuLTI6",
    "orchard-token-9931",
];

struct Server {
    host: String,
    stop: Arc<AtomicBool>,
    seen: Arc<Mutex<Vec<String>>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Server {
    /// `reply` gives the assistant message for the text of a chat request.
    fn start(reply: impl Fn(usize, &str) -> Value + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let host = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (ended, record) = (stop.clone(), seen.clone());
        let handle = std::thread::spawn(move || {
            let mut chats = 0;
            while !ended.load(Ordering::Acquire) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                stream.set_nonblocking(false).unwrap();
                let Some((head, body)) = read_request(&mut stream) else {
                    continue;
                };
                let answer = if head.starts_with("POST /api/chat ") {
                    chats += 1;
                    let message = reply(chats - 1, &body);
                    json!({"model": "test-model", "message": message, "done": true})
                } else if head.starts_with("POST /api/show ") {
                    json!({"capabilities": ["completion", "tools"]})
                } else {
                    json!({"models": [{"name": "test-model"}]})
                };
                record.lock().unwrap().push(format!("{head}\n{body}"));
                let answer = answer.to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                    answer.len()
                );
            }
        });
        Self {
            host,
            stop,
            seen,
            handle: Some(handle),
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn read_request(stream: &mut TcpStream) -> Option<(String, String)> {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .ok()?;
    let mut data = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        let count = stream.read(&mut buffer).ok().filter(|count| *count > 0)?;
        data.extend_from_slice(&buffer[..count]);
        let Some(end) = data.windows(4).position(|window| window == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&data[..end]).into_owned();
        let length = head
            .to_ascii_lowercase()
            .lines()
            .find_map(|line| line.strip_prefix("content-length:")?.trim().parse().ok())
            .unwrap_or(0usize);
        if data.len() >= end + 4 + length {
            let body = String::from_utf8_lossy(&data[end + 4..]).into_owned();
            return Some((head, body));
        }
    }
}

fn text(content: &str) -> Value {
    json!({"role": "assistant", "content": content})
}

fn call(name: &str, arguments: Value) -> Value {
    json!({"role": "assistant", "content": "", "tool_calls": [{"function": {"name": name, "arguments": arguments}}]})
}

/// A program of the fixture that writes the environment it was started with.
const DUMP_SCRIPT: &str = "import os\nopen('dump.txt', 'w').write(''.join(f'{k}={v}\\n' for k, v in os.environ.items()))\n";
const DUMP_AND_SHOW: &str = "python3 dump.py && cat dump.txt";

/// Print the environment, read the file it was written to, and end.
fn print_the_environment(at: usize, _request: &str) -> Value {
    match at {
        0 => call("Bash", json!({"command": DUMP_AND_SHOW})),
        1 => call("Read", json!({"path": "dump.txt"})),
        _ => text("Printed the environment."),
    }
}

struct Fixture {
    temp: TempDir,
    work: PathBuf,
}

struct Ran {
    shown: String,
    stderr: String,
    success: bool,
}

impl Fixture {
    fn new() -> Self {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/scratch/container-env-tests");
        std::fs::create_dir_all(&base).unwrap();
        let temp = tempfile::Builder::new()
            .prefix("env-")
            .tempdir_in(&base)
            .unwrap();
        for directory in ["workspace", "home", "tmp", "state", "evidence", "bin"] {
            std::fs::create_dir_all(temp.path().join(directory)).unwrap();
        }
        let work = temp.path().canonicalize().unwrap().join("workspace");
        std::fs::write(work.join("dump.py"), DUMP_SCRIPT).unwrap();
        Self { temp, work }
    }

    fn run(&self, host: &str, arguments: &[&str], variables: &[(&str, &str)]) -> Ran {
        let at = |name: &str| self.temp.path().join(name);
        let path = std::env::var("PATH").unwrap_or_default();
        let output = Command::new(env!("CARGO_BIN_EXE_commandagent"))
            .env_clear()
            .env("PATH", format!("{}:{path}", at("bin").display()))
            .env("HOME", at("home"))
            .env("TMPDIR", at("tmp"))
            .env("COMMANDAGENT_EVAL_EVENTS", at("evidence/events.jsonl"))
            .envs(variables.iter().copied())
            .current_dir(&self.work)
            .args(
                ["--provider", "ollama"]
                    .iter()
                    .filter(|_| !arguments.contains(&"--provider")),
            )
            .args(
                ["--planner-provider", "ollama"]
                    .iter()
                    .filter(|_| !arguments.contains(&"--planner-provider")),
            )
            .args(["--model", "test-model", "--planner-model", "test-model"])
            .args(["--ollama-host", host])
            .args(["--lm-studio-host", "http://127.0.0.1:9"])
            .args(["--tool-protocol", "native", "--chat-timeout-secs", "30"])
            .arg("--state-dir")
            .arg(at("state"))
            .args(["--yes", "--no-footer"])
            .args(arguments)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        Ran {
            shown: format!("{}\n{stderr}", String::from_utf8_lossy(&output.stdout)),
            stderr,
            success: output.status.success(),
        }
    }

    /// The environment that a child wrote to `name` in the workspace.
    fn dump(&self, name: &str, ran: &Ran) -> BTreeMap<String, String> {
        let text = std::fs::read_to_string(self.work.join(name))
            .unwrap_or_else(|error| panic!("{name}: {error}\n{}", ran.shown));
        text.lines()
            .filter_map(|line| line.split_once('='))
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    /// The files below the fixture that hold a hidden text, without the files
    /// that a child wrote itself.
    fn files_with_a_hidden_text(&self) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut folders = vec![self.temp.path().to_path_buf()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() && !path.is_symlink() {
                    folders.push(path);
                } else if let Ok(bytes) = std::fs::read(&path) {
                    let own = path.file_name().is_some_and(|name| name == "dump.txt");
                    if !own && holds_a_hidden_text(&String::from_utf8_lossy(&bytes)) {
                        found.push(path);
                    }
                }
            }
        }
        found
    }

    fn assert_nothing_is_shown(&self, ran: &Ran, server: &Server) {
        assert!(!holds_a_hidden_text(&ran.shown), "{}", ran.shown);
        assert_eq!(self.files_with_a_hidden_text(), Vec::<PathBuf>::new());
        for request in server.seen.lock().unwrap().iter() {
            assert!(!holds_a_hidden_text(request), "{request}");
        }
    }
}

fn holds_a_hidden_text(text: &str) -> bool {
    HIDDEN.iter().any(|hidden| text.contains(hidden))
}

const CONTAINER: [&str; 4] = ["--workspace-scope", "container", "--sandbox", "off"];
const PROMPT: [&str; 2] = ["--prompt", "Print the environment."];

fn with(first: &[&'static str], second: &[&'static str]) -> Vec<&'static str> {
    [first, second].concat()
}

const VARIABLES: [(&str, &str); 14] = [
    ("http_proxy", PROXY),
    ("https_proxy", PROXY),
    ("no_proxy", "127.0.0.1,localhost"),
    ("HTTP_PROXY", PROXY),
    ("HTTPS_PROXY", PROXY),
    ("NO_PROXY", "127.0.0.1,localhost"),
    ("PIP_INDEX_URL", INDEX),
    ("PIP_PROXY", PROXY),
    ("UV_X", "plain"),
    ("ALL_PROXY", "http://127.0.0.1:9"),
    ("all_proxy", "http://127.0.0.1:9"),
    ("AWS_X", "madeup-other-1"),
    ("XPIP_X", "madeup-other-2"),
    ("GEMINI_API_KEY", "madeup-provider-key-3"),
];
/// How many of `VARIABLES`, from the start, pass.
const PASSING: usize = 9;

#[test]
fn bash_gets_the_named_variables_with_their_values_and_no_other() {
    for sandbox in ["off", "auto"] {
        let fixture = Fixture::new();
        let server = Server::start(print_the_environment);
        let mut arguments = with(&["--workspace-scope", "container", "--sandbox"], &[sandbox]);
        arguments.extend(PROMPT);
        let ran = fixture.run(&server.host, &arguments, &VARIABLES);
        let dump = fixture.dump("dump.txt", &ran);
        for (name, value) in &VARIABLES[..PASSING] {
            assert_eq!(dump.get(*name).map(String::as_str), Some(*value), "{name}");
        }
        for (name, _) in &VARIABLES[PASSING..] {
            assert!(!dump.contains_key(*name), "{name}");
        }
        assert!(!ran.stderr.contains("package-index"), "{}", ran.stderr);
    }
}

#[test]
fn no_password_is_shown_saved_or_sent() {
    let fixture = Fixture::new();
    let server = Server::start(print_the_environment);
    let mut arguments = with(&CONTAINER, &PROMPT);
    arguments.push("--summary-json");
    let ran = fixture.run(&server.host, &arguments, &VARIABLES);
    assert_eq!(fixture.dump("dump.txt", &ran)["https_proxy"], PROXY);
    let asked = server.seen.lock().unwrap().join("\n");
    assert!(asked.contains("PIP_INDEX_URL=https://"), "{asked}");
    assert!(ran.shown.contains("\"workspace_scope\""), "{}", ran.shown);
    fixture.assert_nothing_is_shown(&ran, &server);
}

#[test]
fn base64_decoded_and_upper_case_forms_that_a_command_prints_are_hidden() {
    let fixture = Fixture::new();
    std::fs::write(
        fixture.work.join("forms.py"),
        "import base64, os, urllib.parse\n\
         user, pw = os.environ['https_proxy'].split('//')[1].split('@')[0].split(':')\n\
         print('upper case:', os.environ['https_proxy'].replace('%2f', '%2F'))\n\
         pw = urllib.parse.unquote(pw)\n\
         print(pw, user + ':' + pw, base64.b64encode((user + ':' + pw).encode()).decode())\n\
         print('forms were printed')\n",
    )
    .unwrap();
    let server = Server::start(|at, _| match at {
        0 => call("Bash", json!({"command": "python3 forms.py"})),
        _ => text("Printed the forms."),
    });
    let ran = fixture.run(&server.host, &with(&CONTAINER, &PROMPT), &VARIABLES);
    let asked = server.seen.lock().unwrap().join("\n");
    assert!(asked.contains("upper case: http://"), "{asked}");
    assert!(asked.contains("forms were printed"), "{asked}");
    fixture.assert_nothing_is_shown(&ran, &server);
}

#[test]
fn a_token_in_the_user_part_is_hidden_when_only_the_password_is_starred() {
    let fixture = Fixture::new();
    std::fs::write(
        fixture.work.join("stars.py"),
        "import os\n\
         scheme, rest = os.environ['PIP_INDEX_URL'].split('//')\n\
         info, host = rest.split('@')\n\
         print('Looking in indexes: ' + scheme + '//' + info.split(':')[0] + ':****@' + host)\n",
    )
    .unwrap();
    for password in ["x-oauth-basic", "x"] {
        let server = Server::start(|at, _| match at {
            0 => call("Bash", json!({"command": "python3 stars.py"})),
            _ => text("Printed the index."),
        });
        let index = format!("https://orchard-token-9931:{password}@127.0.0.1:9/s");
        let ran = fixture.run(
            &server.host,
            &with(&CONTAINER, &PROMPT),
            &[("PIP_INDEX_URL", &index)],
        );
        let asked = server.seen.lock().unwrap().join("\n");
        assert!(asked.contains("Looking in indexes: "), "{asked}");
        fixture.assert_nothing_is_shown(&ran, &server);
    }
}

#[test]
fn without_the_option_the_child_environment_is_the_one_without_the_variables() {
    let mut dumps = Vec::new();
    let fixture = Fixture::new();
    for variables in [&VARIABLES[..], &[]] {
        let server = Server::start(print_the_environment);
        let arguments = with(&["--sandbox", "off"], &PROMPT);
        let ran = fixture.run(&server.host, &arguments, variables);
        let mut dump = fixture.dump("dump.txt", &ran);
        // The folder of the run has a new name in every run.
        if let Some(folder) = dump.get_mut("TMPDIR") {
            *folder = "the folder of the run".to_string();
        }
        assert!(!ran.stderr.contains("package-index"), "{}", ran.stderr);
        dumps.push(dump);
        std::fs::remove_file(fixture.work.join("dump.txt")).unwrap();
    }
    assert!(dumps[0].contains_key("PATH"));
    assert_eq!(dumps[0], dumps[1]);
}

#[test]
fn offline_keeps_every_proxy_name_back() {
    let fixture = Fixture::new();
    let server = Server::start(print_the_environment);
    let mut arguments = with(&CONTAINER, &PROMPT);
    arguments.push("--offline");
    let ran = fixture.run(&server.host, &arguments, &VARIABLES);
    let dump = fixture.dump("dump.txt", &ran);
    for name in dump.keys() {
        assert!(!name.to_ascii_uppercase().contains("PROXY"), "{name}");
    }
    assert_eq!(dump["PIP_INDEX_URL"], INDEX);
    assert_eq!(dump["UV_X"], "plain");
}

#[test]
fn a_verification_command_gets_the_variables() {
    let fixture = Fixture::new();
    std::fs::write(
        fixture.work.join("verify.py"),
        "import os\nopen('dump.txt', 'w').write(''.join(f'{k}={v}\\n' for k, v in os.environ.items()))\n",
    )
    .unwrap();
    let server = Server::start(|at, _| match at {
        0 => call("Write", json!({"path": "notes.md", "content": "notes\n"})),
        _ => text("Wrote the notes."),
    });
    let mut arguments = with(&CONTAINER, &["--verify-cmd", "python3 verify.py"]);
    arguments.extend(["--prompt", "Write notes.md."]);
    let ran = fixture.run(&server.host, &arguments, &VARIABLES);
    let dump = fixture.dump("dump.txt", &ran);
    assert_eq!(dump["https_proxy"], PROXY);
    assert!(!dump.contains_key("AWS_X"));
    fixture.assert_nothing_is_shown(&ran, &server);
}

fn ultra_plan(profile: &str, goal: &str) -> Value {
    text(&format!(
        "goal: \"{goal}\"\nprofile: \"{profile}\"\nstyle: \"default\"\nintent: \"create\"\nphases:\n  - id: \"first\"\n    prompt: \"Do the work\"\n  - id: \"close-out\"\n    prompt: \"Report the result\"\n"
    ))
}

#[test]
fn dependency_setup_gets_the_variables() {
    let fixture = Fixture::new();
    let work = &fixture.work;
    std::fs::create_dir_all(work.join("src/app")).unwrap();
    for (path, content) in [
        (
            "package.json",
            r#"{"name":"made-up","scripts":{"build":"next build","dev":"next dev -p 3999","start":"next start -p 3999"},"dependencies":{"next":"^14.2.0","react":"^18.3.0","react-dom":"^18.3.0"}}"#,
        ),
        (
            "src/app/layout.js",
            "export default function Layout({children}){return children;}\n",
        ),
        (
            "src/app/page.js",
            "export default function Page(){return <>ok</>;}\n",
        ),
        ("src/app/globals.css", "body{margin:0}\n"),
    ] {
        std::fs::write(work.join(path), content).unwrap();
    }
    // This program stands in for npm: it installs nothing.
    exec_fixture::stage(
        &fixture.temp.path().join("bin/npm"),
        Some("#!/bin/sh\nif [ \"$1\" = install ]; then env > dump.txt; cat dump.txt; fi\nexit 1\n"),
        "755",
    );
    let goal = "Create a small Next.js app on port 3999";
    let server = Server::start(move |_, request| {
        if request.contains("Create an UltraPlan YAML for this task") {
            ultra_plan("nextjs", goal)
        } else if request.contains("Create a step plan for this task") {
            text(
                r#"{"goal":"Build the interface","steps":[{"id":"build","kind":"verify","expected_result":"pass","instruction":"Verify the Next.js build","expected_paths":[],"verify":["npm run build"]}]}"#,
            )
        } else if request.contains("\"role\":\"tool\"") {
            text("done")
        } else {
            call("Read", json!({"path": "src/app/page.js"}))
        }
    });
    let mut arguments = with(&CONTAINER, &["--profile", "nextjs", "--ultra-plan-run"]);
    arguments.push(goal);
    let ran = fixture.run(&server.host, &arguments, &VARIABLES);
    let dump = fixture.dump("dump.txt", &ran);
    assert_eq!(dump["PIP_INDEX_URL"], INDEX);
    assert_eq!(dump["https_proxy"], PROXY);
    assert!(!dump.contains_key("AWS_X"));
    fixture.assert_nothing_is_shown(&ran, &server);
}

#[test]
fn a_workflow_node_in_another_folder_shows_no_password() {
    let fixture = Fixture::new();
    let origin = fixture.temp.path().join("origin");
    std::fs::create_dir_all(origin.join(".anvil/runs/origin-run")).unwrap();
    std::fs::create_dir_all(origin.join(".anvil/plans")).unwrap();
    std::fs::write(
        origin.join(".anvil/runs/origin-run/events.jsonl"),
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
    std::fs::write(origin.join("dump.py"), DUMP_SCRIPT).unwrap();
    let workflow = fixture.temp.path().join("workflow.yaml");
    std::fs::write(
        &workflow,
        "workflow: made-up-child\nversion: 0.2\nentry: create\nnodes:\n  create: { intent: create, profile: generic }\n  rebuild: { intent: create, profile: generic }\nroutes:\n  - { from: create, on: failed, when: recovery_yaml_present, to: rebuild, carry: [workspace, recovery_yaml] }\nterminal: {}\n",
    )
    .unwrap();
    let server = Server::start(|_, request| {
        if request.contains("Create an UltraPlan YAML for this task") {
            ultra_plan("generic", "origin goal")
        } else if request.contains("Create a step plan for this task") {
            text(
                r#"{"goal":"Print","steps":[{"id":"print","kind":"implement","expected_result":"pass","instruction":"Print the environment into notes.md","expected_paths":["notes.md"],"verify":["test -f notes.md"]}]}"#,
            )
        } else if request.contains("PIP_INDEX_URL=") {
            text("Printed the environment.")
        } else {
            call("Bash", json!({"command": DUMP_AND_SHOW}))
        }
    });
    let (workflow, origin) = (workflow.to_str().unwrap(), origin.to_str().unwrap());
    let mut arguments = CONTAINER.to_vec();
    arguments.extend(["--workflow", workflow, "--origin", origin]);
    let ran = fixture.run(&server.host, &arguments, &VARIABLES);
    let dump = std::fs::read_to_string(Path::new(origin).join("dump.txt"))
        .unwrap_or_else(|error| panic!("{error}\n{}", ran.shown));
    assert!(dump.contains(PROXY), "{dump}");
    fixture.assert_nothing_is_shown(&ran, &server);
}

#[test]
fn a_secret_that_cannot_be_hidden_gives_one_line() {
    let short = (
        "http://robot:pw-1@127.0.0.1:9",
        true,
        [
            "warning: a proxy or package-index variable holds a password or token shorter than 8 characters. It is passed to commands, but CommandAgent cannot hide it in the output.",
            "警告: proxy または package-index の変数に、8 文字より短い password か token が入っています。コマンドには渡しますが、出力の中では伏せられません。",
        ],
    );
    let withheld = (
        "robot-pw-1@127.0.0.1:9",
        false,
        [
            "warning: one or more proxy or package-index variables are not passed to commands, because CommandAgent cannot hide the password or token in them.",
            "警告: proxy または package-index の変数のうち 1 つ以上を、コマンドに渡しません。中の password か token を、出力で伏せられないためです。",
        ],
    );
    for (value, passes, lines) in [short, withheld] {
        for (language, line) in ["en", "ja"].into_iter().zip(lines) {
            let fixture = Fixture::new();
            let server = Server::start(|at, _| match at {
                0 => call("Bash", json!({"command": "python3 dump.py"})),
                _ => text("Printed the environment."),
            });
            let mut arguments = with(&CONTAINER, &PROMPT);
            arguments.extend(["--lang", language]);
            let ran = fixture.run(
                &server.host,
                &arguments,
                &[
                    ("PIP_PROXY", value),
                    ("PIP_INDEX_URL", value),
                    ("UV_X", "plain"),
                ],
            );
            let dump = fixture.dump("dump.txt", &ran);
            for name in ["PIP_PROXY", "PIP_INDEX_URL"] {
                assert_eq!(dump.contains_key(name), passes, "{name}");
                assert!(!ran.shown.contains(name), "{}", ran.shown);
            }
            assert_eq!(dump["UV_X"], "plain");
            assert_eq!(ran.shown.matches(line).count(), 1, "{}", ran.shown);
            assert_eq!(ran.stderr.matches("package-index").count(), 1);
            assert!(!ran.shown.contains("pw-1"), "{}", ran.shown);
        }
    }
}

#[test]
fn the_configured_key_variable_does_not_pass() {
    let fixture = Fixture::new();
    let server = Server::start(print_the_environment);
    // The planner has the compatible provider, and this run asks no planner.
    let mut arguments = with(&CONTAINER, &PROMPT);
    arguments.extend(["--planner-provider", "openai-compatible"]);
    arguments.extend(["--base-url", "http://127.0.0.1:9/v1"]);
    arguments.extend(["--api-key-env", "PIP_KEY"]);
    let ran = fixture.run(
        &server.host,
        &arguments,
        &[("PIP_KEY", "madeup-provider-key-4"), ("PIP_X", "plain")],
    );
    let dump = fixture.dump("dump.txt", &ran);
    assert!(!dump.contains_key("PIP_KEY"));
    assert_eq!(dump["PIP_X"], "plain");
}

#[test]
fn doctor_and_a_refused_configuration_show_no_password() {
    let fixture = Fixture::new();
    let doctor = with(&CONTAINER, &["--doctor", "--json"]);
    let ran = fixture.run("http://127.0.0.1:9", &doctor, &VARIABLES);
    assert!(ran.shown.contains('{'), "{}", ran.shown);
    assert!(!holds_a_hidden_text(&ran.shown), "{}", ran.shown);

    let mut refused = with(&CONTAINER, &PROMPT);
    refused.extend(["--provider", "openai-compatible"]);
    refused.extend(["--base-url", "${HTTPS_PROXY}"]);
    let value = "robot:made%2Fup-pw-1@127.0.0.1:9";
    let ran = fixture.run("http://127.0.0.1:9", &refused, &[("HTTPS_PROXY", value)]);
    assert!(!ran.success, "{}", ran.shown);
    assert!(ran.stderr.contains("base"), "{}", ran.shown);
    assert!(!holds_a_hidden_text(&ran.shown), "{}", ran.shown);
}

/// Profile tools and adapters clear the environment and start their program
/// themselves, so the one place that adds the variables is not on their way.
#[test]
fn one_place_adds_the_variables_and_the_isolated_launches_do_not_use_it() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let read = |path: &str| std::fs::read_to_string(source.join(path)).unwrap();
    let place = "workspace_scope::env::passes(";
    assert_eq!(read("bounded_process.rs").matches(place).count(), 1);
    // `profile_tools/process.rs` starts the command that `isolation.rs` builds.
    for (path, builds) in [
        ("tools/profile_tools/isolation.rs", true),
        ("tools/profile_tools/process.rs", false),
        ("planner/artifact_contract_checks/process.rs", true),
    ] {
        let text = read(path);
        // The tests of a file may name the scope.
        let text = text.split("\nmod tests {").next().unwrap();
        assert_eq!(text.contains(".env_clear()"), builds, "{path}");
        assert!(!text.contains("bounded_process::spawn_child("), "{path}");
        assert!(!text.contains("workspace_scope"), "{path}");
    }
}
