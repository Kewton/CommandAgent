//! Issue #1195: the step wall clock is measured per structured stage and the
//! cap is configurable. Each run is the real `commandagent` binary against a
//! fake provider on 127.0.0.1; the tools are a fixed script for `/bin/bash`.
//! No model, key, external provider, or Jev call is used.

#[cfg(target_os = "macos")]
mod with_the_strict_isolation {
    use std::collections::BTreeSet;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::path::{Path, PathBuf};
    use std::process::Output;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use commandagent::config::{
        Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
        PromptLayout, Provider, StepWallClockCap,
    };
    use commandagent::minimal_loop::loop_run::run_session_with_outcome_with_ui;
    use commandagent::providers::client_from_config;
    use commandagent::state::{SessionSnapshot, SessionStore};
    use commandagent::tools::os_sandbox::{
        SandboxAvailability, SandboxMode, SandboxPolicy, install_for_test, reset_for_test,
    };
    use commandagent::tools::profile_tools::directory_pin;
    use commandagent::tui::NOOP_UI;
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};

    const REGISTRY_ENV: &str = "COMMANDAGENT_ADAPTER_CONFIG_ROOT";
    const CAP_ENV: &str = "COMMANDAGENT_STEP_WALL_CLOCK_CAP_MS";
    const EVENTS_ENV: &str = "COMMANDAGENT_EVAL_EVENTS";
    const PROFILE: &str = "wall-clock-three";
    const ASIDE_PROFILE: &str = "wall-clock-aside";
    const UPPER_TOOL_ID: &str = "wall-clock-upper-tool";
    const LOWER_TOOL_ID: &str = "wall-clock-lower-tool";
    const THIRD_TOOL_ID: &str = "wall-clock-third-tool";
    const ASIDE_TOOL_ID: &str = "wall-clock-aside-tool";
    const UPPER_TOOL: &str = "ProposeUpper";
    const LOWER_TOOL: &str = "ProposeLower";
    const THIRD_TOOL: &str = "ProposeThird";
    const ASIDE_TOOL: &str = "ProposeAside";
    const UPPER_OUTPUT: &str = "out/upper.json";
    const LOWER_OUTPUT: &str = "out/lower.json";
    const THIRD_OUTPUT: &str = "out/third.json";
    const ASIDE_OUTPUT: &str = "out/aside.json";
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
        manifest_with(
            profile,
            &[UPPER_TOOL_ID, LOWER_TOOL_ID, THIRD_TOOL_ID],
            &[
                ("upper", UPPER_TOOL_ID),
                ("middle", LOWER_TOOL_ID),
                ("third", THIRD_TOOL_ID),
            ],
        )
    }

    fn aside_manifest() -> String {
        manifest_with(
            ASIDE_PROFILE,
            &[UPPER_TOOL_ID, ASIDE_TOOL_ID],
            &[("upper", UPPER_TOOL_ID), ("aside", ASIDE_TOOL_ID)],
        )
    }

    fn manifest_with(profile: &str, tools: &[&str], stages: &[(&str, &str)]) -> String {
        let declared = tools
            .iter()
            .map(|id| format!("  {{ id = \"{id}\", effect = \"propose-artifacts\" }},\n"))
            .collect::<String>();
        let staged = stages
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
                for (profile, text) in [
                    (PROFILE, manifest(PROFILE)),
                    (ASIDE_PROFILE, aside_manifest()),
                ] {
                    let directory = extension_root.join(format!("profiles/{profile}"));
                    std::fs::create_dir_all(&directory).unwrap();
                    std::fs::write(directory.join("manifest.toml"), text).unwrap();
                }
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
            self.write_tool_with_script(tool, inputs, &tool_script());
        }

        fn write_tool_with_script(&self, tool: (&str, &str, &str), inputs: &[&str], body: &str) {
            let (tool_id, name, output) = tool;
            let directory = self.tools.join(tool_id);
            std::fs::create_dir_all(&directory).unwrap();
            let script = directory.join("tool.sh");
            std::fs::write(&script, body).unwrap();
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

        /// Two independent stages: the later one can seal first.
        fn write_aside_tools(&self) {
            self.write_tool((UPPER_TOOL_ID, UPPER_TOOL, UPPER_OUTPUT), &[FIXED_INPUT]);
            self.write_tool((ASIDE_TOOL_ID, ASIDE_TOOL, ASIDE_OUTPUT), &[FIXED_INPUT]);
        }

        /// The same walk, with the middle stage's own process busy for two
        /// seconds in the shell. Its time is the stage's, but not a sink.
        fn write_three_tools_with_slow_middle(&self) {
            self.write_tool((UPPER_TOOL_ID, UPPER_TOOL, UPPER_OUTPUT), &[FIXED_INPUT]);
            self.write_tool_with_script(
                (LOWER_TOOL_ID, LOWER_TOOL, LOWER_OUTPUT),
                &[UPPER_OUTPUT, FIXED_INPUT],
                &tool_script().replace(
                    "status=passed;",
                    "start=$SECONDS; while (( SECONDS - start < 6 )); do :; done\nstatus=passed;",
                ),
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
            let events = self.events();
            events
                .iter()
                .find(|event| {
                    event["event"] == "loop_stop" && event["reason"] == "step_wall_clock_exhausted"
                })
                .cloned()
                .unwrap_or_else(|| panic!("no step_wall_clock_exhausted record; events={events:?}"))
        }

        fn ledger_path(&self) -> PathBuf {
            let root = self.evidence.join("state/structured-stages");
            let mut directories = std::fs::read_dir(&root)
                .unwrap_or_else(|err| panic!("read ledger root {}: {err}", root.display()))
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.is_dir())
                .collect::<Vec<_>>();
            directories.sort();
            assert_eq!(
                directories.len(),
                1,
                "expected one structured-stage ledger under {}: {directories:?}",
                root.display()
            );
            directories[0].join("ledger.json")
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

    fn bash_reply(command: &str) -> String {
        let arguments = json!({"command": command}).to_string();
        json!({"choices": [{"message": {
            "role": "assistant",
            "content": "",
            "tool_calls": [{
                "id": "call-bash",
                "type": "function",
                "function": {"name": "Bash", "arguments": arguments},
            }],
        }}]})
        .to_string()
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
    /// `cap_ms` is `None` when the test wants the environment explicitly unset.
    fn run_binary(
        fixture: &Fixture,
        url: &str,
        profile: &str,
        cap_ms: Option<&str>,
        extra: &[&str],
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
            .env(EVENTS_ENV, fixture.evidence.join("events.jsonl"));
        match cap_ms {
            Some(cap_ms) => {
                command.env(CAP_ENV, cap_ms);
            }
            None => {
                command.env_remove(CAP_ENV);
            }
        }
        command.args(extra);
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

    fn in_process_config(root: &Path, evidence: &Path, url: &str) -> Config {
        Config {
            workspace_root: root.to_path_buf(),
            state_dir: evidence.join("state"),
            eval_events_path: Some(evidence.join("events.jsonl")),
            completion_contract_path: None,
            yes: true,
            offline: false,
            context_budget: 100_000,
            model: "m".to_string(),
            provider: Provider::LmStudio,
            tool_protocol: None,
            openai_api: OpenAiApi::ChatCompletions,
            prompt_layout: PromptLayout::Stable,
            plan_preset: PlanPreset::None,
            intent_override: None,
            planner_model: "m".to_string(),
            planner_provider: Provider::LmStudio,
            planner_think: Some(OllamaThink::False),
            classifier_model: "m".to_string(),
            classifier_provider: Provider::LmStudio,
            openai_compatible: None,
            ollama_host: "http://localhost:11434".to_string(),
            ollama_think: None,
            lm_studio_host: url.to_string(),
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
            profile: PROFILE.to_string(),
            profile_explicit: true,
            profile_inference: None,
            style: "default".to_string(),
            action: Action::Repl,
        }
    }

    const P2_CHILD_ENV: &str = "STAGE_WALL_CLOCK_P2_CHILD";

    /// Not a test by itself: the parent starts this in a child process so the
    /// environment (and the cap) is set without touching this process, while two
    /// sessions over one ledger run in a single process.
    #[test]
    fn p2_child() {
        let Some(_marker) = std::env::var_os(P2_CHILD_ENV) else {
            return;
        };
        let root = PathBuf::from(std::env::var_os("P2_ROOT").expect("P2_ROOT"));
        let evidence = PathBuf::from(std::env::var_os("P2_EVIDENCE").expect("P2_EVIDENCE"));
        let extension = PathBuf::from(std::env::var_os("P2_EXTENSION").expect("P2_EXTENSION"));
        let url = std::env::var("P2_URL").expect("P2_URL");
        let url2 = std::env::var("P2_URL2").expect("P2_URL2");
        commandagent::planner::extension_profiles::register(&extension).unwrap();
        let tmp = evidence.join("sandbox/run");
        std::fs::create_dir_all(&tmp).unwrap();
        install_for_test(
            SandboxMode::Auto,
            SandboxPolicy::new(&root, &tmp),
            SandboxAvailability::Available,
        );
        let events_path = evidence.join("events.jsonl");
        let mut first = in_process_config(&root, &evidence, &url);
        first.field_sources.step_wall_clock_cap = StepWallClockCap {
            cap: Duration::from_secs(100_000),
            source: "flag".to_string(),
        };
        {
            let mut client = client_from_config(&first, false).unwrap();
            let _ = run_session_with_outcome_with_ui(
                client.as_mut(),
                &mut SessionSnapshot::new(),
                PROMPT,
                &[],
                &first,
                &NOOP_UI,
            );
        }
        let boundary = std::fs::read_to_string(&events_path)
            .unwrap_or_default()
            .lines()
            .count();
        let second = in_process_config(&root, &evidence, &url2);
        {
            let mut client = client_from_config(&second, false).unwrap();
            let _ = run_session_with_outcome_with_ui(
                client.as_mut(),
                &mut SessionSnapshot::new(),
                PROMPT,
                &[],
                &second,
                &NOOP_UI,
            );
        }
        reset_for_test();
        let events = std::fs::read_to_string(&events_path).unwrap_or_default();
        let stop = events
            .lines()
            .skip(boundary)
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|event| {
                event["event"] == "loop_stop" && event["reason"] == "step_wall_clock_exhausted"
            })
            .unwrap_or_else(|| panic!("no wall-clock stop in the second session; events={events}"));
        assert_eq!(
            stop["stage"], "middle",
            "stage={}; reason={}; stop={stop}; events={events}",
            stop["stage"], stop["reason"]
        );
        assert_eq!(
            stop["bound"], "per_stage",
            "stage={}; reason={}; stop={stop}; events={events}",
            stop["stage"], stop["reason"]
        );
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
                std::thread::sleep(Duration::from_millis(900));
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
        let output = run_binary(&fixture, &http.url, PROFILE, Some("2500"), &[], true);
        let elapsed = started.elapsed();
        http.finish();
        assert!(
            output.status.success(),
            "the run stopped: {}",
            stderr(&output)
        );
        assert!(
            elapsed > Duration::from_millis(2500),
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
                std::thread::sleep(Duration::from_millis(4800));
                tool_reply(UPPER_TOOL, "good", "initial")
            }
            2 => tool_reply(LOWER_TOOL, "good", &downstream_revision(body)),
            3 => tool_reply(THIRD_TOOL, "good", &downstream_revision(body)),
            _ => text_reply("done"),
        });
        let http = FakeHttp::start(responder);
        let output = run_binary(&fixture, &http.url, PROFILE, Some("1800"), &[], true);
        http.finish();
        let error = stderr(&output);
        let events = fixture.events();
        let stop = events
            .iter()
            .find(|event| {
                event["event"] == "loop_stop" && event["reason"] == "step_wall_clock_exhausted"
            })
            .cloned();
        assert!(
            !output.status.success(),
            "the cap must stop the run; stop={stop:?}; events={events:?}"
        );
        assert!(
            error.contains("step_wall_clock_exhausted"),
            "error={error}; stop={stop:?}; events={events:?}"
        );
        assert!(
            error.contains("provider"),
            "error={error}; stop={stop:?}; events={events:?}"
        );
        let stop = stop
            .unwrap_or_else(|| panic!("no step_wall_clock_exhausted record; events={events:?}"));
        assert_eq!(stop["cap_source"], "env", "{stop}; events={events:?}");
        assert_eq!(stop["bound"], "per_stage", "{stop}; events={events:?}");
        assert_eq!(stop["stage"], "upper", "{stop}; events={events:?}");
        assert_eq!(stop["stage_count"], 3, "{stop}; events={events:?}");
        assert_eq!(stop["run_cap_ms"], 5400, "{stop}; events={events:?}");
        assert!(
            stop["dominant_time_sink"]
                .as_str()
                .unwrap_or_default()
                .contains("provider"),
            "{stop}; events={events:?}"
        );
    }

    /// With no structured stage, the record keeps exactly today's fields.
    #[test]
    fn a_run_without_a_stage_keeps_the_record_unchanged() {
        let _serial = serial();
        let fixture = Fixture::new(false);
        let responder: Responder = Arc::new(|_, _| text_reply("never asked"));
        let http = FakeHttp::start(responder);
        let output = run_binary(
            &fixture,
            &http.url,
            "generic",
            None,
            &["--step-wall-clock-cap-secs", "0"],
            false,
        );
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
        assert_eq!(stop["event"], "loop_stop", "{stop}");
        assert_eq!(stop["reason"], "step_wall_clock_exhausted", "{stop}");
        assert_eq!(
            stop["dominant_time_sink"], "no timed command/provider recorded",
            "{stop}"
        );
        assert_eq!(stop["top_time_sinks"], json!([]), "{stop}");
        assert_eq!(stop["session_scope"], "minimal-loop", "{stop}");
        assert_eq!(stop["step_kind"], "", "{stop}");
        assert_eq!(stop["phase_scope"], "", "{stop}");
        assert!(stop["elapsed_ms"].is_number(), "{stop}");
    }

    /// The cap is judged after the provider turn: the same 4350 ms cap and
    /// 5250 ms response finish, then the run stops at the boundary instead of
    /// succeeding. The wait itself is left alone (Issue #1226).
    #[test]
    fn a_provider_wait_past_the_cap_ends_with_the_wall_clock_stop() {
        let _serial = serial();
        let fixture = Fixture::new(true);
        fixture.write_three_tools();
        let responder: Responder = Arc::new(|index, body| match index {
            1 => {
                std::thread::sleep(Duration::from_millis(5250));
                tool_reply(UPPER_TOOL, "good", "initial")
            }
            2 => tool_reply(LOWER_TOOL, "good", &downstream_revision(body)),
            3 => tool_reply(THIRD_TOOL, "good", &downstream_revision(body)),
            _ => text_reply("done"),
        });
        let http = FakeHttp::start(responder);
        let output = run_binary(&fixture, &http.url, PROFILE, Some("4350"), &[], true);
        http.finish();
        let events = fixture.events();
        let stop = events
            .iter()
            .find(|event| {
                event["event"] == "loop_stop" && event["reason"] == "step_wall_clock_exhausted"
            })
            .cloned();
        assert!(
            !output.status.success(),
            "the cap must stop the run; stop={stop:?}; events={events:?}"
        );
        assert!(
            events
                .iter()
                .any(|event| event["event"] == "provider_response"),
            "the provider turn has to finish before the boundary check: stop={stop:?}; events={events:?}"
        );
        assert!(
            !fixture.root.join("out/upper.json").exists(),
            "the tool after the exceeded provider turn must not run; stop={stop:?}; events={events:?}"
        );
        let stop = stop
            .unwrap_or_else(|| panic!("no step_wall_clock_exhausted record; events={events:?}"));
        assert_eq!(stop["bound"], "per_stage", "{stop}; events={events:?}");
        assert!(
            stop["dominant_time_sink"]
                .as_str()
                .unwrap_or("")
                .contains("provider"),
            "{stop}; events={events:?}"
        );
    }

    /// The cap is judged after the verification: the same 4800 ms cap and
    /// 15.6 s verify finish, then the run stops at the boundary instead of
    /// recording completion_contract_satisfied. The wait itself is left alone
    /// (Issue #1226).
    #[test]
    fn a_slow_contract_verify_finishes_then_ends_with_the_wall_clock_stop() {
        let _serial = serial();
        let fixture = Fixture::new(true);
        fixture.write_three_tools();
        std::fs::write(fixture.root.join("notes.txt"), "the notes\n").unwrap();
        std::fs::write(
            fixture.root.join("verify_slow.py"),
            "import time\ntime.sleep(15.6)\n",
        )
        .unwrap();
        let contract = fixture.root.join("contract.json");
        std::fs::write(
            &contract,
            r#"{"verify_commands":["python3 verify_slow.py"]}"#,
        )
        .unwrap();
        let contract_arg = contract.to_string_lossy().to_string();
        let responder: Responder = Arc::new(|index, body| match index {
            1 => {
                std::thread::sleep(Duration::from_millis(100));
                tool_reply(UPPER_TOOL, "good", "initial")
            }
            2 => {
                std::thread::sleep(Duration::from_millis(100));
                tool_reply(LOWER_TOOL, "good", &downstream_revision(body))
            }
            3 => {
                std::thread::sleep(Duration::from_millis(100));
                tool_reply(THIRD_TOOL, "good", &downstream_revision(body))
            }
            _ => text_reply("done"),
        });
        let http = FakeHttp::start(responder);
        let output = run_binary(
            &fixture,
            &http.url,
            PROFILE,
            Some("4800"),
            &["--completion-contract-json", &contract_arg],
            true,
        );
        http.finish();
        let error = stderr(&output);
        let events = fixture.events();
        let wall_clock_stop = events
            .iter()
            .find(|event| {
                event["event"] == "loop_stop" && event["reason"] == "step_wall_clock_exhausted"
            })
            .cloned();
        assert!(
            !output.status.success(),
            "the cap must stop the run: stop={wall_clock_stop:?}; events={events:?}; error={error}"
        );
        assert!(
            error.contains("step_wall_clock_exhausted"),
            "stop={wall_clock_stop:?}; events={events:?}; error={error}"
        );
        assert!(
            !error.contains("completion_contract_satisfied"),
            "stop={wall_clock_stop:?}; events={events:?}; error={error}"
        );
        let verify = events
            .iter()
            .position(|event| event["event"] == "completion_verify")
            .unwrap_or_else(|| {
                panic!("the verify has to finish: stop={wall_clock_stop:?}; events={events:?}")
            });
        let stop = events
            .iter()
            .position(|event| {
                event["event"] == "loop_stop" && event["reason"] == "step_wall_clock_exhausted"
            })
            .unwrap_or_else(|| panic!("no wall-clock stop: {events:?}"));
        assert_eq!(
            events[stop]["bound"], "per_stage",
            "{:?}; events={events:?}",
            events[stop]
        );
        assert!(
            events[stop]["dominant_time_sink"]
                .as_str()
                .unwrap_or("")
                .contains("verify"),
            "{:?}; events={events:?}",
            events[stop]
        );
        assert!(
            verify < stop,
            "completion_verify after the stop: {:?}; events={events:?}",
            events[stop]
        );
    }

    /// P1: an unfixable verification past the cap records one terminal stop, not
    /// the unreachable reason followed by the wall-clock reason.
    #[test]
    fn a_slow_unfixable_verify_emits_one_stop() {
        let _serial = serial();
        let fixture = Fixture::new(true);
        fixture.write_three_tools();
        std::fs::write(fixture.root.join("notes.txt"), "the notes\n").unwrap();
        std::fs::write(
            fixture.root.join("verify_missing.py"),
            "import time\ntime.sleep(15.6)\nraise ModuleNotFoundError(\"No module named 'missing_dependency'\")\n",
        )
        .unwrap();
        let contract = fixture.root.join("contract.json");
        std::fs::write(
            &contract,
            r#"{"verify_commands":["python3 verify_missing.py"]}"#,
        )
        .unwrap();
        let contract_arg = contract.to_string_lossy().to_string();
        let responder: Responder = Arc::new(|index, body| match index {
            1 => {
                std::thread::sleep(Duration::from_millis(100));
                tool_reply(UPPER_TOOL, "good", "initial")
            }
            2 => {
                std::thread::sleep(Duration::from_millis(100));
                tool_reply(LOWER_TOOL, "good", &downstream_revision(body))
            }
            3 => {
                std::thread::sleep(Duration::from_millis(100));
                tool_reply(THIRD_TOOL, "good", &downstream_revision(body))
            }
            _ => text_reply("done"),
        });
        let http = FakeHttp::start(responder);
        let output = run_binary(
            &fixture,
            &http.url,
            PROFILE,
            Some("4800"),
            &["--completion-contract-json", &contract_arg],
            true,
        );
        http.finish();
        let events = fixture.events();
        let error = stderr(&output);
        assert!(
            !output.status.success(),
            "the cap must stop the run: events={events:?}; stderr={error}"
        );
        assert!(
            events
                .iter()
                .any(|event| event["event"] == "completion_verify"),
            "{events:?} stderr: {error}"
        );
        assert!(
            events
                .iter()
                .any(|event| event["event"] == "repair_unreachable"),
            "{events:?} stderr: {error}"
        );
        let stops = events
            .iter()
            .filter(|event| event["event"] == "loop_stop")
            .collect::<Vec<_>>();
        assert_eq!(stops.len(), 1, "{stops:?}; events={events:?}");
        assert_eq!(
            stops[0]["reason"], "step_wall_clock_exhausted",
            "{stops:?}; events={events:?}"
        );
    }

    /// P1: a verification that finishes in time still records completion_verify
    /// before the loop_stop; only a cut-off verification goes silent.
    #[test]
    fn a_completed_verify_records_before_the_stop() {
        let _serial = serial();
        let fixture = Fixture::new(true);
        fixture.write_three_tools();
        std::fs::write(fixture.root.join("notes.txt"), "the notes\n").unwrap();
        let contract = fixture.root.join("contract.json");
        std::fs::write(&contract, r#"{"verify_commands":["test -f notes.txt"]}"#).unwrap();
        let contract_arg = contract.to_string_lossy().to_string();
        let responder: Responder = Arc::new(|index, body| match index {
            1 => tool_reply(UPPER_TOOL, "good", "initial"),
            2 => tool_reply(LOWER_TOOL, "good", &downstream_revision(body)),
            3 => tool_reply(THIRD_TOOL, "good", &downstream_revision(body)),
            _ => text_reply("done"),
        });
        let http = FakeHttp::start(responder);
        let output = run_binary(
            &fixture,
            &http.url,
            PROFILE,
            Some("30000"),
            &["--completion-contract-json", &contract_arg],
            true,
        );
        http.finish();
        assert!(output.status.success(), "{}", stderr(&output));
        let events = fixture.events();
        let verify = events
            .iter()
            .position(|event| event["event"] == "completion_verify")
            .unwrap_or_else(|| panic!("no completion_verify: {events:?}"));
        let stop = events
            .iter()
            .position(|event| event["event"] == "loop_stop")
            .unwrap_or_else(|| panic!("no loop_stop: {events:?}"));
        assert!(
            verify < stop,
            "completion_verify after the stop: {events:?}"
        );
    }

    /// P1: a final response that arrives past the stage allowance must not be a
    /// success. The response is allowed to finish, then the boundary check
    /// stops the run instead of returning it; the wait is not cut (Issue #1226).
    #[test]
    fn a_final_response_past_the_stage_cap_does_not_succeed() {
        let _serial = serial();
        let fixture = Fixture::new(true);
        fixture.write_three_tools();
        let responder: Responder = Arc::new(|index, body| match index {
            1 => {
                std::thread::sleep(Duration::from_millis(100));
                tool_reply(UPPER_TOOL, "good", "initial")
            }
            2 => {
                std::thread::sleep(Duration::from_millis(100));
                tool_reply(LOWER_TOOL, "good", &downstream_revision(body))
            }
            3 => {
                std::thread::sleep(Duration::from_millis(100));
                tool_reply(THIRD_TOOL, "good", &downstream_revision(body))
            }
            4 => {
                std::thread::sleep(Duration::from_millis(3250));
                text_reply("done")
            }
            _ => text_reply("done"),
        });
        let http = FakeHttp::start(responder);
        let output = run_binary(&fixture, &http.url, PROFILE, Some("2000"), &[], true);
        http.finish();
        let error = stderr(&output);
        assert!(
            !output.status.success(),
            "a response past the cap must not succeed: {error}"
        );
        assert!(error.contains("step_wall_clock_exhausted"), "{error}");
        let stop = fixture.wall_clock_stop();
        assert_eq!(stop["bound"], "per_stage", "{stop}");
    }

    /// P2: a later session in the same process starts from the ledger. The upper
    /// stage was sealed by the earlier session, so the middle timeout names
    /// "middle" rather than the first declared stage.
    #[test]
    fn a_later_session_names_the_ledgers_stage() {
        let _serial = serial();
        let fixture = Fixture::new(true);
        fixture.write_three_tools();
        for directory in ["home", "state-home", "tmp"] {
            std::fs::create_dir_all(fixture.evidence.join(directory)).unwrap();
        }
        let first: Responder = Arc::new(|index, _| match index {
            1 => tool_reply(UPPER_TOOL, "good", "initial"),
            _ => text_reply("stopping"),
        });
        let second: Responder = Arc::new(|index, _| match index {
            1 => tool_reply(LOWER_TOOL, "good", "not-a-revision"),
            2 => {
                std::thread::sleep(Duration::from_millis(3600));
                text_reply("done")
            }
            _ => text_reply("done"),
        });
        let first_http = FakeHttp::start(first);
        let second_http = FakeHttp::start(second);
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "with_the_strict_isolation::p2_child",
                "--test-threads=1",
            ])
            .env_clear()
            .env(
                "PATH",
                std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
            )
            .env("HOME", fixture.evidence.join("home"))
            .env("XDG_STATE_HOME", fixture.evidence.join("state-home"))
            .env("TMPDIR", fixture.evidence.join("tmp"))
            .env(REGISTRY_ENV, &fixture.registry)
            .env(CAP_ENV, "1500")
            .env(P2_CHILD_ENV, "1")
            .env("P2_ROOT", &fixture.root)
            .env("P2_EVIDENCE", &fixture.evidence)
            .env("P2_EXTENSION", &fixture.extension_root)
            .env("P2_URL", &first_http.url)
            .env("P2_URL2", &second_http.url)
            .output()
            .expect("run the P2 child");
        first_http.finish();
        second_http.finish();
        let events = fixture.events();
        assert!(
            child.status.success(),
            "child failed (cap 1500 ms, second responder sleep 3600 ms):\nstdout:\n{}\nstderr:\n{}\nevents={events:?}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
    }

    /// A stage-less run keeps develop's stop record: the new general tool time
    /// is not added to the run-level sinks.
    #[test]
    fn a_stage_less_stop_keeps_the_develop_record() {
        let _serial = serial();
        let fixture = Fixture::new(false);
        let responder: Responder = Arc::new(|index, _| match index {
            1 => bash_reply("sleep 3.6"),
            _ => text_reply("done"),
        });
        let http = FakeHttp::start(responder);
        let output = run_binary(&fixture, &http.url, "generic", Some("3000"), &[], false);
        http.finish();
        let events = fixture.events();
        let stop = events
            .iter()
            .find(|event| {
                event["event"] == "loop_stop" && event["reason"] == "step_wall_clock_exhausted"
            })
            .cloned();
        assert!(
            !output.status.success(),
            "the cap must stop the run; stop={stop:?}; events={events:?}"
        );
        let stop = stop
            .unwrap_or_else(|| panic!("no step_wall_clock_exhausted record; events={events:?}"));
        let kinds = stop["top_time_sinks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|sink| sink["kind"].as_str().unwrap_or(""))
            .collect::<Vec<_>>();
        assert!(!kinds.contains(&"tool"), "{stop}; events={events:?}");
        assert!(kinds.contains(&"command"), "{stop}; events={events:?}");
        let dominant = stop["dominant_time_sink"].as_str().unwrap_or("");
        assert!(dominant.contains("command"), "{stop}; events={events:?}");
        assert!(!dominant.contains("tool"), "{stop}; events={events:?}");
        let error = stderr(&output);
        assert!(
            error.contains("step_wall_clock_exhausted"),
            "{stop}; events={events:?}; error={error}"
        );
        assert!(
            !error.contains("tool `Bash`"),
            "{stop}; events={events:?}; error={error}"
        );
    }

    /// P1: a later CLI process starts at the saved ledger's current stage. The
    /// first process seals only "upper"; the second process must measure
    /// "middle" as the current stage, not the first declared one.
    #[test]
    fn a_later_cli_process_starts_at_the_saved_stage() {
        let _serial = serial();
        let fixture = Fixture::new(true);
        fixture.write_three_tools();
        let first: Responder = Arc::new(|index, _| match index {
            1 => tool_reply(UPPER_TOOL, "good", "initial"),
            _ => text_reply("stopping"),
        });
        let first_http = FakeHttp::start(first);
        let first_output = run_binary(&fixture, &first_http.url, PROFILE, Some("30000"), &[], true);
        first_http.finish();
        let first_events = fixture.events();
        let ledger_path = fixture.ledger_path();
        let ledger_text = std::fs::read_to_string(&ledger_path)
            .unwrap_or_else(|err| panic!("read ledger {}: {err}", ledger_path.display()));
        let ledger: Value = serde_json::from_str(&ledger_text)
            .unwrap_or_else(|err| panic!("parse ledger {}: {err}", ledger_path.display()));
        let body = &ledger["body"];
        let upper_sealed = body["targets"].as_array().is_some_and(|targets| {
            targets.iter().any(|target| {
                target["key"]["stage"] == "upper"
                    && target["key"]["target"] == "main"
                    && target["phase"] == "sealed"
            })
        });
        assert!(
            upper_sealed,
            "setup: first process (cap 30000 ms, profile {PROFILE}) must seal upper in the ledger body before the second process; ledger_path={}; first_status={}; first_stderr={}; ledger={ledger}; events={first_events:?}",
            ledger_path.display(),
            first_output.status,
            stderr(&first_output)
        );
        let mut session = SessionSnapshot::new();
        session.id = "resume-test".to_string();
        SessionStore::new(fixture.evidence.join("state"))
            .save(&session)
            .unwrap();
        let second: Responder = Arc::new(|index, _| match index {
            1 => {
                std::thread::sleep(Duration::from_millis(3600));
                tool_reply(LOWER_TOOL, "good", "initial")
            }
            _ => text_reply("done"),
        });
        let second_http = FakeHttp::start(second);
        let output = run_binary(
            &fixture,
            &second_http.url,
            PROFILE,
            Some("2400"),
            &["--resume", "resume-test"],
            true,
        );
        second_http.finish();
        let events = fixture.events();
        assert!(
            !output.status.success(),
            "the cap must stop the second run; events={events:?}"
        );
        let stop = events
            .iter()
            .rev()
            .find(|event| {
                event["event"] == "loop_stop" && event["reason"] == "step_wall_clock_exhausted"
            })
            .cloned()
            .unwrap_or_else(|| {
                panic!("no wall-clock stop for stage middle (stage_index 2); events={events:?}")
            });
        assert_eq!(
            stop["stage"], "middle",
            "stage={}; reason={}; events={events:?}; stop={stop}",
            stop["stage"], stop["reason"]
        );
        assert_eq!(
            stop["stage_index"], 2,
            "stage={}; reason={}; events={events:?}; stop={stop}",
            stop["stage"], stop["reason"]
        );
    }

    /// P1: a resumed process rechecks the saved artifacts before choosing the
    /// current stage; a fresh session ignores the saved ledger and starts upper.
    #[test]
    fn a_resumed_cli_rechecks_saved_artifacts_and_fresh_starts_at_upper() {
        let _serial = serial();
        let fixture = Fixture::new(true);
        fixture.write_three_tools();
        let first: Responder = Arc::new(|index, body| match index {
            1 => tool_reply(UPPER_TOOL, "good", "initial"),
            2 => tool_reply(LOWER_TOOL, "good", &downstream_revision(body)),
            _ => text_reply("stopping"),
        });
        let first_http = FakeHttp::start(first);
        let _ = run_binary(&fixture, &first_http.url, PROFILE, Some("5000"), &[], true);
        first_http.finish();
        std::fs::remove_file(fixture.root.join(LOWER_OUTPUT)).unwrap();
        let mut session = SessionSnapshot::new();
        session.id = "resume-middle".to_string();
        SessionStore::new(fixture.evidence.join("state"))
            .save(&session)
            .unwrap();
        let second: Responder = Arc::new(|_, _| {
            std::thread::sleep(Duration::from_millis(3600));
            tool_reply(LOWER_TOOL, "good", "initial")
        });
        let second_http = FakeHttp::start(second);
        let output = run_binary(
            &fixture,
            &second_http.url,
            PROFILE,
            Some("2400"),
            &["--resume", "resume-middle"],
            true,
        );
        second_http.finish();
        let events = fixture.events();
        let stop = events
            .iter()
            .rev()
            .find(|event| {
                event["event"] == "loop_stop" && event["reason"] == "step_wall_clock_exhausted"
            })
            .cloned();
        assert!(
            !output.status.success(),
            "the cap must stop the resumed run; stop={stop:?}; events={events:?}"
        );
        let stop = stop.unwrap_or_else(|| panic!("no resumed wall-clock stop; events={events:?}"));
        assert_eq!(
            stop["stage"], "middle",
            "stage={}; reason={}; stop={stop}; events={events:?}",
            stop["stage"], stop["reason"]
        );
        let third: Responder = Arc::new(|_, _| {
            std::thread::sleep(Duration::from_millis(3600));
            tool_reply(UPPER_TOOL, "good", "initial")
        });
        let third_http = FakeHttp::start(third);
        let output = run_binary(
            &fixture,
            &third_http.url,
            PROFILE,
            Some("2400"),
            &["--resume", "resume-middle", "--fresh-session"],
            true,
        );
        third_http.finish();
        let events = fixture.events();
        let stop = events
            .iter()
            .rev()
            .find(|event| {
                event["event"] == "loop_stop" && event["reason"] == "step_wall_clock_exhausted"
            })
            .cloned();
        assert!(
            !output.status.success(),
            "the cap must stop the fresh run; stop={stop:?}; events={events:?}"
        );
        let stop = stop.unwrap_or_else(|| panic!("no fresh wall-clock stop; events={events:?}"));
        assert_eq!(
            stop["stage"], "upper",
            "stage={}; reason={}; stop={stop}; events={events:?}",
            stop["stage"], stop["reason"]
        );
    }

    /// P2: a later, independent stage sealing first does not restart the
    /// current stage's clock; the current stage's allowance still stops the run.
    #[test]
    fn an_independent_later_stage_sealing_does_not_reset_the_clock() {
        let _serial = serial();
        let fixture = Fixture::new(true);
        fixture.write_aside_tools();
        let responder: Responder = Arc::new(|index, _| match index {
            1 => {
                std::thread::sleep(Duration::from_millis(2400));
                tool_reply(UPPER_TOOL, "good", "initial")
            }
            2 => {
                std::thread::sleep(Duration::from_millis(3600));
                tool_reply(ASIDE_TOOL, "good", "initial")
            }
            _ => text_reply("done"),
        });
        let http = FakeHttp::start(responder);
        let output = run_binary(&fixture, &http.url, ASIDE_PROFILE, Some("5400"), &[], true);
        http.finish();
        let events = fixture.events();
        let stop = events
            .iter()
            .find(|event| {
                event["event"] == "loop_stop" && event["reason"] == "step_wall_clock_exhausted"
            })
            .cloned();
        assert!(
            !output.status.success(),
            "the current stage's clock must stop the run: stop={stop:?}; events={events:?}; error={}",
            stderr(&output)
        );
        let stop = stop
            .unwrap_or_else(|| panic!("no step_wall_clock_exhausted record; events={events:?}"));
        assert_eq!(
            stop["stage"], "aside",
            "stage={}; reason={}; stop={stop}; events={events:?}",
            stop["stage"], stop["reason"]
        );
        assert_eq!(
            stop["bound"], "per_stage",
            "stage={}; reason={}; stop={stop}; events={events:?}",
            stop["stage"], stop["reason"]
        );
    }

    /// P4: a middle stage that spent its time in its own process is named by
    /// that stage's provider, not by the earlier stage's longer provider.
    #[test]
    fn a_stage_stop_names_that_stages_sink() {
        let _serial = serial();
        let fixture = Fixture::new(true);
        fixture.write_three_tools_with_slow_middle();
        let responder: Responder = Arc::new(|index, body| match index {
            1 => {
                std::thread::sleep(Duration::from_millis(2000));
                tool_reply(UPPER_TOOL, "good", "initial")
            }
            2 => {
                std::thread::sleep(Duration::from_millis(50));
                tool_reply(LOWER_TOOL, "good", &downstream_revision(body))
            }
            _ => text_reply("done"),
        });
        let http = FakeHttp::start(responder);
        let output = run_binary(&fixture, &http.url, PROFILE, Some("5000"), &[], true);
        http.finish();
        assert!(!output.status.success(), "the cap must stop the run");
        let stop = fixture.wall_clock_stop();
        assert_eq!(stop["stage"], "middle", "{stop}");
        assert!(
            stop["elapsed_ms"].as_u64().unwrap_or(0) >= 5000,
            "the sealed stage's elapsed must survive the switch: {stop}"
        );
        assert!(
            stop["stage_elapsed_ms"].as_u64().unwrap_or(0) >= 5000,
            "the sealed stage's elapsed must survive the switch: {stop}"
        );
        let dominant = stop["dominant_time_sink"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        assert!(dominant.contains(LOWER_TOOL), "{stop}");
        assert!(dominant.contains("tool"), "{stop}");
        assert!(!dominant.contains("2000 ms"), "{stop}");
    }
}
