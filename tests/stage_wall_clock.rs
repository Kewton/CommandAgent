//! Issue #1195: the step wall clock is measured per structured stage and the
//! cap is configurable. Each run is the real `commandagent` binary against a
//! fake provider on 127.0.0.1; the tools are a fixed script for `/bin/bash`.
//! No model, key, external provider, or Jev call is used.

#[cfg(target_os = "macos")]
mod with_the_strict_isolation {
    use std::collections::BTreeSet;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::process::Output;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use commandagent::tools::profile_tools::directory_pin;
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};

    const REGISTRY_ENV: &str = "COMMANDAGENT_ADAPTER_CONFIG_ROOT";
    const CAP_ENV: &str = "COMMANDAGENT_STEP_WALL_CLOCK_CAP_MS";
    const EVENTS_ENV: &str = "COMMANDAGENT_EVAL_EVENTS";
    const PROFILE: &str = "wall-clock-three";
    const UPPER_TOOL_ID: &str = "wall-clock-upper-tool";
    const LOWER_TOOL_ID: &str = "wall-clock-lower-tool";
    const THIRD_TOOL_ID: &str = "wall-clock-third-tool";
    const UPPER_TOOL: &str = "ProposeUpper";
    const LOWER_TOOL: &str = "ProposeLower";
    const THIRD_TOOL: &str = "ProposeThird";
    const UPPER_OUTPUT: &str = "out/upper.json";
    const LOWER_OUTPUT: &str = "out/lower.json";
    const THIRD_OUTPUT: &str = "out/third.json";
    const FIXED_INPUT: &str = "fixed/seed.json";
    const CANDIDATE: &[u8] = b"{\"stage\":\"candidate\"}\n";
    const PROMPT: &str = "Submit all three stages.";

    static SERIAL: Mutex<()> = Mutex::new(());

    fn serial() -> std::sync::MutexGuard<'static, ()> {
        SERIAL
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn sha256(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    fn encode_base64(bytes: &[u8]) -> String {
        const SYMBOLS: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut text = String::new();
        for chunk in bytes.chunks(3) {
            let word = (u32::from(chunk[0]) << 16)
                | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
                | u32::from(*chunk.get(2).unwrap_or(&0));
            for index in 0..4 {
                if index <= chunk.len() {
                    text.push(SYMBOLS[(word >> (18 - 6 * index) & 63) as usize] as char);
                } else {
                    text.push('=');
                }
            }
        }
        text
    }

    fn manifest(profile: &str) -> String {
        let declared = [UPPER_TOOL_ID, LOWER_TOOL_ID, THIRD_TOOL_ID]
            .iter()
            .map(|id| format!("  {{ id = \"{id}\", effect = \"propose-artifacts\" }},\n"))
            .collect::<String>();
        let staged = [
            ("upper", UPPER_TOOL_ID),
            ("middle", LOWER_TOOL_ID),
            ("third", THIRD_TOOL_ID),
        ]
        .iter()
        .map(|(stage, tool)| {
            format!(
                "  {{ id = \"{stage}\", targets = [{{ id = \"main\", tool_id = \"{tool}\" }}] }},\n"
            )
        })
        .collect::<String>();
        format!(
            "[metadata]\nid = \"{profile}\"\ndisplay_name = \"Wall clock {profile}\"\nschema_version = \"v2\"\ntask_family = \"generic\"\n[plan]\nintent = \"create\"\nphases = [\n  {{ id = \"implementation\", prompt = \"Write the notes for {{goal}}.\" }},\n]\n[artifacts]\nrequired = [\"notes.txt\"]\n[guidance.variants.contract]\ntriggers = [{{ condition = \"always\" }}]\nmessages = {{ instruction = \"Write notes.txt.\" }}\n[[checks.final]]\nid = \"scaffold_files_present\"\nparams = {{ files = [\"notes.txt\"] }}\n[profile_tools]\nschema_version = \"profile-tool.declaration/v2\"\nbuiltin_tools = [\"Read\"]\ntools = [\n{declared}]\n[profile_tools.stages]\nstages = [\n{staged}]\n"
        )
    }

    /// Passes unless the arguments ask it not to. Bash has no digest or base64
    /// builtin, so both are computed here and written into the fixed script.
    fn tool_script() -> String {
        format!(
            r#"IFS= read -r request
take() {{ local pattern="\"$1\":\"([^\"]+)\""; [[ $request =~ $pattern ]] && printf -v "$2" '%s' "${{BASH_REMATCH[1]}}"; }}
take request_id rid; take tool_id tid; take runtime_sha256 run; take input_revision rev; take schema_sha256 sch
status=passed; said='[]'
if [[ $request == *'"mode":"bad"'* ]]; then status=failed; said='[{{"code":"shape","message":"the shape is off"}}]'; fi
printf '%s' "{{\"protocol\":\"profile-tool.result/v1\",\"request_id\":\"$rid\",\"tool_id\":\"$tid\",\"runtime_sha256\":\"$run\",\"input_revision\":\"$rev\",\"schema_sha256\":\"$sch\",\"checks\":[{{\"id\":\"shape\",\"status\":\"$status\"}}],\"outputs\":[{{\"id\":\"artifact\",\"sha256\":\"{digest}\",\"bytes_base64\":\"{encoded}\"}}],\"diagnostics\":$said}}"
"#,
            digest = sha256(CANDIDATE),
            encoded = encode_base64(CANDIDATE),
        )
    }

    fn stage_schema(inputs: &[&str]) -> Value {
        json!({
            "protocol": "profile-tool.schema/v1",
            "root": {
                "type": "object",
                "additionalProperties": false,
                "required": ["mode", "expected_revision"],
                "properties": {
                    "mode": {"type": "string", "enum": ["good", "bad"]},
                    "expected_revision": {"type": "string"},
                },
            },
            "inputs": inputs,
        })
    }

    fn floor() -> Value {
        json!({
            "required_checks": ["shape"],
            "attempts_per_target": 4,
            "attempts_per_run": 16,
            "deadline_seconds": 600,
        })
    }

    /// One run's workspace, evidence directory, and admitted stage set.
    struct Fixture {
        _workspace: tempfile::TempDir,
        _evidence: tempfile::TempDir,
        _operator: tempfile::TempDir,
        root: PathBuf,
        evidence: PathBuf,
        registry: PathBuf,
        tools: PathBuf,
        extension_root: PathBuf,
    }

    impl Fixture {
        fn new(with_stages: bool) -> Self {
            let workspace = tempfile::tempdir().unwrap();
            let evidence = tempfile::tempdir().unwrap();
            let operator = tempfile::tempdir().unwrap();
            let root = std::fs::canonicalize(workspace.path()).unwrap();
            let evidence_path = std::fs::canonicalize(evidence.path()).unwrap();
            let base = std::fs::canonicalize(operator.path()).unwrap();
            let (registry, tools, extension_root) = (
                base.join("registry"),
                base.join("tools"),
                base.join("extension"),
            );
            std::fs::create_dir_all(registry.join("profile-tools")).unwrap();
            std::fs::create_dir_all(&tools).unwrap();
            std::fs::create_dir_all(root.join("fixed")).unwrap();
            std::fs::write(root.join(FIXED_INPUT), b"a fixed seed").unwrap();
            if with_stages {
                let directory = extension_root.join(format!("profiles/{PROFILE}"));
                std::fs::create_dir_all(&directory).unwrap();
                std::fs::write(directory.join("manifest.toml"), manifest(PROFILE)).unwrap();
            }
            Self {
                _workspace: workspace,
                _evidence: evidence,
                _operator: operator,
                root,
                evidence: evidence_path,
                registry,
                tools,
                extension_root,
            }
        }

        fn write_tool(&self, tool: (&str, &str, &str), inputs: &[&str]) {
            let (tool_id, name, output) = tool;
            let directory = self.tools.join(tool_id);
            std::fs::create_dir_all(&directory).unwrap();
            let script = directory.join("tool.sh");
            std::fs::write(&script, tool_script()).unwrap();
            let shell = std::fs::canonicalize("/bin/bash").unwrap();
            let schema = stage_schema(inputs);
            let descriptor = json!({
                "protocol": "profile-tool.descriptor/v1",
                "tool_id": tool_id,
                "name": name,
                "version": "1.0.0",
                "description": "Propose one artifact for a synthetic fixture.",
                "effect": "propose-artifacts",
                "stage": floor(),
                "parameters": [],
                "schema_sha256": sha256(serde_json::to_string(&schema).unwrap().as_bytes()),
                "schema": schema,
                "runtime": {"kind": "pinned_process", "id": "fixed-script"},
                "limits": {"max_input_bytes": 1 << 20, "max_output_bytes": 64 * 1024},
                "process": {
                    "protocol": "profile-tool.process/v1",
                    "executable": {
                        "path": shell,
                        "sha256": sha256(&std::fs::read(&shell).unwrap()),
                    },
                    "dependency_directories": [{
                        "path": directory,
                        "sha256": directory_pin(&directory).unwrap(),
                    }],
                    "argv": [script],
                    "cwd": directory,
                    "env": {"TOOL_MODE": "fixture"},
                    "limits": {"timeout_ms": 10_000, "max_result_bytes": 64 * 1024},
                    "outputs": [{"id": "artifact", "path": output}],
                },
            });
            std::fs::write(
                self.registry.join(format!("profile-tools/{tool_id}.json")),
                descriptor.to_string(),
            )
            .unwrap();
        }

        fn write_three_tools(&self) {
            self.write_tool((UPPER_TOOL_ID, UPPER_TOOL, UPPER_OUTPUT), &[FIXED_INPUT]);
            self.write_tool(
                (LOWER_TOOL_ID, LOWER_TOOL, LOWER_OUTPUT),
                &[UPPER_OUTPUT, FIXED_INPUT],
            );
            self.write_tool(
                (THIRD_TOOL_ID, THIRD_TOOL, THIRD_OUTPUT),
                &[LOWER_OUTPUT, FIXED_INPUT],
            );
        }

        fn events(&self) -> Vec<Value> {
            std::fs::read_to_string(self.evidence.join("events.jsonl"))
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .collect()
        }

        fn wall_clock_stop(&self) -> Value {
            self.events()
                .into_iter()
                .find(|event| {
                    event["event"] == "loop_stop" && event["reason"] == "step_wall_clock_exhausted"
                })
                .unwrap_or_else(|| panic!("no step_wall_clock_exhausted record"))
        }
    }

    type Responder = Arc<dyn Fn(usize, &Value) -> String + Send + Sync>;

    struct FakeHttp {
        url: String,
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl FakeHttp {
        fn start(responder: Responder) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let stop = Arc::new(AtomicBool::new(false));
            let thread = {
                let stop = stop.clone();
                std::thread::spawn(move || {
                    let mut requests = 0usize;
                    while !stop.load(Ordering::SeqCst) {
                        match listener.accept() {
                            Ok((stream, _)) => {
                                requests += 1;
                                serve(stream, requests, &responder)
                            }
                            Err(_) => std::thread::sleep(Duration::from_millis(2)),
                        }
                    }
                })
            };
            Self {
                url,
                stop,
                thread: Some(thread),
            }
        }

        fn finish(mut self) {
            self.stop.store(true, Ordering::SeqCst);
            self.thread.take().unwrap().join().unwrap();
        }
    }

    fn serve(mut stream: std::net::TcpStream, index: usize, responder: &Responder) {
        stream.set_nonblocking(false).unwrap();
        let mut bytes = Vec::new();
        let mut chunk = [0u8; 8192];
        let body_start = loop {
            let read = stream.read(&mut chunk).unwrap_or(0);
            if read == 0 {
                return;
            }
            bytes.extend_from_slice(&chunk[..read]);
            if let Some(position) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
                break position + 4;
            }
        };
        let head = String::from_utf8_lossy(&bytes[..body_start]).to_ascii_lowercase();
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(0);
        while bytes.len() < body_start + length {
            let read = stream.read(&mut chunk).unwrap_or(0);
            if read == 0 {
                break;
            }
            bytes.extend_from_slice(&chunk[..read]);
        }
        let body: Value = serde_json::from_slice(&bytes[body_start..]).unwrap_or(Value::Null);
        let reply = responder(index, &body);
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
            reply.len()
        );
        let _ = stream.write_all(response.as_bytes());
    }

    fn text_reply(content: &str) -> String {
        json!({"choices": [{"message": {"role": "assistant", "content": content}}]}).to_string()
    }

    fn tool_reply(name: &str, mode: &str, revision: &str) -> String {
        let arguments = json!({"mode": mode, "expected_revision": revision}).to_string();
        json!({"choices": [{"message": {
            "role": "assistant",
            "content": "",
            "tool_calls": [{
                "id": "call-0",
                "type": "function",
                "function": {"name": name, "arguments": arguments},
            }],
        }}]})
        .to_string()
    }

    /// The revision the last seal named for the stage below it.
    fn downstream_revision(body: &Value) -> String {
        body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .find(|message| message["role"] == "tool")
            .and_then(|message| message["content"].as_str())
            .and_then(|text| serde_json::from_str::<Value>(text).ok())
            .and_then(|answer| {
                answer["stage"]["downstream"][0]["revision"]
                    .as_str()
                    .map(str::to_string)
            })
            .unwrap_or_else(|| panic!("no downstream revision: {body}"))
    }

    /// Runs the shipped binary with a clean environment. The cap and adapter
    /// registry go to the child only; this process's environment is untouched.
    fn run_binary(
        fixture: &Fixture,
        url: &str,
        profile: &str,
        cap_ms: &str,
        extension_root: bool,
    ) -> Output {
        let home = fixture.evidence.join("home");
        let state_home = fixture.evidence.join("state-home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&state_home).unwrap();
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_commandagent"));
        command
            .args(["--prompt", PROMPT, "--profile", profile, "--cwd"])
            .arg(&fixture.root)
            .args(["--state-dir"])
            .arg(fixture.evidence.join("state"))
            .args([
                "--provider",
                "lm-studio",
                "--model",
                "m",
                "--planner-provider",
                "lm-studio",
                "--planner-model",
                "m",
                "--lm-studio-host",
                url,
                "--yes",
                "--no-footer",
            ])
            .env_clear()
            .env(
                "PATH",
                std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
            )
            .env("HOME", &home)
            .env("XDG_STATE_HOME", &state_home)
            .env("TMPDIR", fixture.evidence.join("tmp"))
            .env(REGISTRY_ENV, &fixture.registry)
            .env(EVENTS_ENV, fixture.evidence.join("events.jsonl"))
            .env(CAP_ENV, cap_ms);
        std::fs::create_dir_all(fixture.evidence.join("tmp")).unwrap();
        if extension_root {
            command
                .args(["--extension-root"])
                .arg(&fixture.extension_root);
        }
        command.output().expect("run commandagent")
    }

    fn stderr(output: &Output) -> String {
        String::from_utf8_lossy(&output.stderr).into_owned()
    }

    /// The three stages, each under a 1200 ms per-stage allowance, whose total
    /// still passes it. The same run stopped on the single cap before #1195.
    #[test]
    fn a_multi_stage_prompt_past_the_old_cap_is_not_stopped() {
        let _serial = serial();
        let fixture = Fixture::new(true);
        fixture.write_three_tools();
        let responder: Responder = Arc::new(|index, body| {
            if index <= 3 {
                std::thread::sleep(Duration::from_millis(350));
            }
            match index {
                1 => tool_reply(UPPER_TOOL, "good", "initial"),
                2 => tool_reply(LOWER_TOOL, "good", &downstream_revision(body)),
                3 => tool_reply(THIRD_TOOL, "good", &downstream_revision(body)),
                _ => text_reply("done"),
            }
        });
        let http = FakeHttp::start(responder);
        let started = Instant::now();
        let output = run_binary(&fixture, &http.url, PROFILE, "1200", true);
        let elapsed = started.elapsed();
        http.finish();
        assert!(
            output.status.success(),
            "the run stopped: {}",
            stderr(&output)
        );
        assert!(
            elapsed > Duration::from_millis(1200),
            "the run has to outlast the single cap: {elapsed:?}"
        );
        for output in [UPPER_OUTPUT, LOWER_OUTPUT, THIRD_OUTPUT] {
            assert_eq!(
                std::fs::read(fixture.root.join(output)).unwrap(),
                CANDIDATE,
                "{output}"
            );
        }
    }

    /// A stage that seals past its own allowance still ends the run, names the
    /// dominant sink, and records the cap, its source, and the stage.
    #[test]
    fn a_stage_over_its_allowance_stops_and_names_the_sink_and_stage() {
        let _serial = serial();
        let fixture = Fixture::new(true);
        fixture.write_three_tools();
        let responder: Responder = Arc::new(|index, body| match index {
            1 => {
                std::thread::sleep(Duration::from_millis(800));
                tool_reply(UPPER_TOOL, "good", "initial")
            }
            2 => tool_reply(LOWER_TOOL, "good", &downstream_revision(body)),
            3 => tool_reply(THIRD_TOOL, "good", &downstream_revision(body)),
            _ => text_reply("done"),
        });
        let http = FakeHttp::start(responder);
        let output = run_binary(&fixture, &http.url, PROFILE, "300", true);
        http.finish();
        assert!(!output.status.success(), "the cap must stop the run");
        let error = stderr(&output);
        assert!(error.contains("step_wall_clock_exhausted"), "{error}");
        assert!(error.contains("provider"), "{error}");
        let stop = fixture.wall_clock_stop();
        assert_eq!(stop["cap_source"], "env", "{stop}");
        assert_eq!(stop["bound"], "per_stage", "{stop}");
        assert_eq!(stop["stage"], "upper", "{stop}");
        assert_eq!(stop["stage_count"], 3, "{stop}");
        assert_eq!(stop["run_cap_ms"], 900, "{stop}");
        assert!(
            stop["dominant_time_sink"]
                .as_str()
                .unwrap_or_default()
                .contains("provider"),
            "{stop}"
        );
    }

    /// With no structured stage, the record keeps exactly today's fields.
    #[test]
    fn a_run_without_a_stage_keeps_the_record_unchanged() {
        let _serial = serial();
        let fixture = Fixture::new(false);
        let responder: Responder = Arc::new(|_, _| text_reply("never asked"));
        let http = FakeHttp::start(responder);
        let output = run_binary(&fixture, &http.url, "generic", "0", false);
        http.finish();
        assert!(
            !output.status.success(),
            "a zero cap stops at once: {}",
            stderr(&output)
        );
        let stop = fixture.wall_clock_stop();
        let keys = stop
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        assert_eq!(
            keys,
            BTreeSet::from([
                "cap_ms",
                "dominant_time_sink",
                "elapsed_ms",
                "event",
                "phase_scope",
                "reason",
                "schema_version",
                "session_scope",
                "step_kind",
                "top_time_sinks",
            ]),
            "{stop}"
        );
        assert_eq!(stop["cap_ms"], 0, "{stop}");
    }
}
