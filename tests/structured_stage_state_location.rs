//! Issue #989 (G4): a state directory whose resolution passes through a workspace-owned entry
//! is refused before any provider or tool process, for explicit and default state paths.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use commandagent::minimal_loop::loop_run::run_session_with_outcome_with_ui;
use commandagent::planner::extension_profiles;
use commandagent::providers::profile_tool_schema::ProfileToolSchemaWire;
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, SessionSnapshot};
use commandagent::tools::os_sandbox::{
    SandboxAvailability, SandboxMode, SandboxPolicy, install_for_test, reset_for_test,
};
use commandagent::tools::profile_tools::directory_pin;
use commandagent::tools::registry::ToolSpec;
use commandagent::tui::NOOP_UI;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const CORPUS: &str = "tests/corpus/apps/structured-stage-state-location";
const CASES: &str = include_str!("corpus/apps/structured-stage-state-location/fixtures/cases.json");
const MANIFEST: &str =
    include_str!("corpus/apps/structured-stage-state-location/source-manifest.json");
const PROFILE: &str = "stage-location-profile";
const TOOL_ID: &str = "stage-location-tool";
const TOOL_NAME: &str = "ProposeLocation";
const OUTPUT: &str = "out/upper.json";
const FIXED_INPUT: &str = "fixed/seed.json";
const CHILD: &str = "state_location_child";
const CHILD_MARK: &str = "STATE_LOCATION_CHILD";

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn manifest() -> String {
    format!(
        "[metadata]\nid = \"{PROFILE}\"\ndisplay_name = \"Stage location\"\nschema_version = \"v2\"\ntask_family = \"generic\"\n[plan]\nintent = \"create\"\nphases = [\n  {{ id = \"implementation\", prompt = \"Write the notes for {{goal}}.\" }},\n]\n[artifacts]\nrequired = [\"notes.txt\"]\n[guidance.variants.contract]\ntriggers = [{{ condition = \"always\" }}]\nmessages = {{ instruction = \"Write notes.txt.\" }}\n[[checks.final]]\nid = \"scaffold_files_present\"\nparams = {{ files = [\"notes.txt\"] }}\n[profile_tools]\nschema_version = \"profile-tool.declaration/v2\"\nbuiltin_tools = [\"Read\"]\ntools = [\n  {{ id = \"{TOOL_ID}\", effect = \"propose-artifacts\" }},\n]\n[profile_tools.stages]\nstages = [\n  {{ id = \"only\", targets = [{{ id = \"main\", tool_id = \"{TOOL_ID}\" }}] }},\n]\n"
    )
}

fn schema() -> Value {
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
        "inputs": [FIXED_INPUT],
    })
}

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    workspace: PathBuf,
    extension: PathBuf,
    registry: PathBuf,
    safe: PathBuf,
    elsewhere: PathBuf,
    home: PathBuf,
    tmp: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let workspace = root.join("workspace");
        let extension = root.join("extension");
        let registry = root.join("registry");
        let safe = root.join("safe");
        let elsewhere = root.join("elsewhere");
        let home = root.join("home");
        let tmp = root.join("tmp");
        for path in [
            &workspace,
            &extension,
            &registry.join("profile-tools"),
            &safe,
            &elsewhere,
            &home,
            &tmp,
        ] {
            fs::create_dir_all(path).unwrap();
        }
        fs::create_dir_all(workspace.join("fixed")).unwrap();
        fs::write(workspace.join(FIXED_INPUT), b"a fixed seed").unwrap();
        let profile_dir = extension.join(format!("profiles/{PROFILE}"));
        fs::create_dir_all(&profile_dir).unwrap();
        fs::write(profile_dir.join("manifest.toml"), manifest()).unwrap();
        let tool_dir = registry.join(format!("tools/{TOOL_ID}"));
        fs::create_dir_all(&tool_dir).unwrap();
        let script = tool_dir.join("tool.sh");
        fs::write(&script, b"IFS= read -r request\nprintf '%s' '{}'\n").unwrap();
        let executable = fs::canonicalize(if cfg!(target_os = "macos") {
            "/bin/bash"
        } else {
            "/bin/sh"
        })
        .unwrap();
        let tool_schema = schema();
        let descriptor = json!({
            "protocol": "profile-tool.descriptor/v1",
            "tool_id": TOOL_ID,
            "name": TOOL_NAME,
            "version": "1.0.0",
            "description": "Propose one artifact for a synthetic location fixture.",
            "effect": "propose-artifacts",
            "parameters": [],
            "schema_sha256": sha256(serde_json::to_string(&tool_schema).unwrap().as_bytes()),
            "schema": tool_schema,
            "runtime": {"kind": "pinned_process", "id": "fixed-script"},
            "limits": {"max_input_bytes": 1 << 20, "max_output_bytes": 64 * 1024},
            "process": {
                "protocol": "profile-tool.process/v1",
                "executable": {
                    "path": executable,
                    "sha256": sha256(&fs::read(&executable).unwrap()),
                },
                "dependency_directories": [{
                    "path": tool_dir,
                    "sha256": directory_pin(&tool_dir).unwrap(),
                }],
                "argv": [script],
                "cwd": tool_dir,
                "env": {"TOOL_MODE": "fixture"},
                "limits": {"timeout_ms": 10_000, "max_result_bytes": 64 * 1024},
                "outputs": [{"id": "artifact", "path": OUTPUT}],
            },
            "stage": {
                "required_checks": ["shape"],
                "attempts_per_target": 4,
                "attempts_per_run": 16,
                "deadline_seconds": 600,
            },
        });
        fs::write(
            registry.join(format!("profile-tools/{TOOL_ID}.json")),
            descriptor.to_string(),
        )
        .unwrap();
        Self {
            _temp: temp,
            root,
            workspace,
            extension,
            registry,
            safe,
            elsewhere,
            home,
            tmp,
        }
    }
}

struct NoCallClient;

impl ChatClient for NoCallClient {
    fn label(&self) -> &str {
        "no-call"
    }

    fn boxed_clone(&self) -> Box<dyn ChatClient> {
        Box::new(Self)
    }

    fn profile_tool_schema_wire(&self) -> ProfileToolSchemaWire {
        ProfileToolSchemaWire::ChatCompletions
    }

    fn chat(
        &mut self,
        _model: &str,
        _messages: &[ConversationMessage],
        _tools: &[ToolSpec],
        _native_tools_enabled: bool,
    ) -> anyhow::Result<AssistantReply> {
        anyhow::bail!("the provider must not be called")
    }
}

struct TextClient;

impl ChatClient for TextClient {
    fn label(&self) -> &str {
        "text"
    }

    fn boxed_clone(&self) -> Box<dyn ChatClient> {
        Box::new(Self)
    }

    fn profile_tool_schema_wire(&self) -> ProfileToolSchemaWire {
        ProfileToolSchemaWire::ChatCompletions
    }

    fn chat(
        &mut self,
        _model: &str,
        _messages: &[ConversationMessage],
        _tools: &[ToolSpec],
        _native_tools_enabled: bool,
    ) -> anyhow::Result<AssistantReply> {
        Ok(AssistantReply::text("done"))
    }
}

fn config(state_dir: PathBuf, profile: &str, entry: &str) -> Config {
    let (resume, fresh_session) = match entry {
        "fresh" => (None, false),
        "resume" => (Some("saved-session".to_string()), false),
        "fresh-session" => (None, true),
        other => panic!("unknown entry {other}"),
    };
    Config {
        workspace_root: PathBuf::new(),
        state_dir,
        eval_events_path: None,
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
        ollama_host: "http://127.0.0.1:9".to_string(),
        ollama_think: None,
        lm_studio_host: "http://127.0.0.1:9".to_string(),
        num_predict: 1,
        max_iterations: 4,
        recovery_plan_auto_runs: 0,
        chat_timeout_secs: 30,
        chat_timeout_source: "override:test".to_string(),
        field_sources: ConfigFieldSources::default(),
        chat_retries: 0,
        stream: false,
        resume,
        fresh_session,
        no_footer: false,
        narration: NarrationMode::Normal,
        profile: profile.to_string(),
        profile_explicit: true,
        profile_inference: None,
        style: "default".to_string(),
        action: Action::Repl,
    }
}

/// Not a test on its own: the parent starts this exact test in a child process with the
/// fixture's environment, so no parent test process environment is changed.
#[test]
fn state_location_child() {
    let Ok(_) = std::env::var(CHILD_MARK) else {
        return;
    };
    let path_env = |name: &str| PathBuf::from(std::env::var_os(name).expect(name));
    let workspace = path_env("STATE_LOCATION_WORKSPACE");
    let extension = path_env("STATE_LOCATION_EXTENSION");
    let tmp = path_env("STATE_LOCATION_TMP");
    let synthetic_home = path_env("STATE_LOCATION_HOME");
    let profile = std::env::var("STATE_LOCATION_PROFILE").unwrap();
    let entry = std::env::var("STATE_LOCATION_ENTRY").unwrap();
    let expect = std::env::var("STATE_LOCATION_EXPECT").unwrap();
    let state_dir = match std::env::var_os("STATE_LOCATION_STATE_DIR") {
        Some(value) => PathBuf::from(value),
        None => commandagent::config::default_state_dir(),
    };
    extension_profiles::register(&extension).unwrap();
    install_for_test(
        SandboxMode::Auto,
        SandboxPolicy::with_home(&workspace, &tmp, synthetic_home),
        SandboxAvailability::Available,
    );
    let mut config = config(state_dir, &profile, &entry);
    config.workspace_root = workspace.clone();
    let outcome = if expect == "state_dir_inside_workspace" {
        let mut client = NoCallClient;
        run_session_with_outcome_with_ui(
            &mut client,
            &mut SessionSnapshot::new(),
            "Submit the only stage.",
            &[],
            &config,
            &NOOP_UI,
        )
        .map(|_| ())
        .map_err(|error| format!("{error:#}"))
    } else {
        let mut client = TextClient;
        run_session_with_outcome_with_ui(
            &mut client,
            &mut SessionSnapshot::new(),
            "Submit the only stage.",
            &[],
            &config,
            &NOOP_UI,
        )
        .map(|_| ())
        .map_err(|error| format!("{error:#}"))
    };
    reset_for_test();
    match expect.as_str() {
        "state_dir_inside_workspace" => {
            let error = outcome.expect_err("the dangerous location must be refused");
            assert!(error.contains("stage_ledger_refused"), "{error}");
            assert!(error.contains("state_dir_inside_workspace"), "{error}");
            assert!(
                !workspace.join(OUTPUT).exists(),
                "no tool process may have run: {error}"
            );
        }
        "allowed" => {
            let error = outcome.expect_err("the open stage must leave the session unsuccessful");
            assert!(!error.contains("state_dir_inside_workspace"), "{error}");
            assert!(!error.contains("state_dir_writable_by_commands"), "{error}");
        }
        other => panic!("unknown expectation {other}"),
    }
}

fn spawn_child(
    fixture: &Fixture,
    shape: &str,
    entry: &str,
    expect: &str,
) -> (Output, Option<PathBuf>) {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", CHILD, "--nocapture", "--test-threads=1"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env(CHILD_MARK, "1")
        .env("STATE_LOCATION_WORKSPACE", &fixture.workspace)
        .env("STATE_LOCATION_EXTENSION", &fixture.extension)
        .env("STATE_LOCATION_REGISTRY", &fixture.registry)
        .env("COMMANDAGENT_ADAPTER_CONFIG_ROOT", &fixture.registry)
        .env("STATE_LOCATION_PROFILE", PROFILE)
        .env("STATE_LOCATION_TMP", &fixture.tmp)
        .env("STATE_LOCATION_HOME", &fixture.home)
        .env("STATE_LOCATION_ENTRY", entry)
        .env("STATE_LOCATION_EXPECT", expect)
        .env("HOME", &fixture.home);
    let mut expected_state: Option<PathBuf> = None;
    match shape {
        "workspace-link-one-step" => {
            let state = fixture.workspace.join(".state");
            std::os::unix::fs::symlink(&fixture.safe, &state).unwrap();
            command.env("STATE_LOCATION_STATE_DIR", &state);
        }
        "workspace-link-two-step-dot" => {
            let inner = fixture.workspace.join("m");
            std::os::unix::fs::symlink(&fixture.safe, &inner).unwrap();
            let outer = fixture.root.join("outer");
            std::os::unix::fs::symlink(fixture.workspace.join("m").join("."), &outer).unwrap();
            command.env("STATE_LOCATION_STATE_DIR", &outer);
        }
        "workspace-link-relative" => {
            let inner = fixture.workspace.join("m");
            std::os::unix::fs::symlink("../safe", &inner).unwrap();
            let outer = fixture.root.join("outer");
            std::os::unix::fs::symlink("workspace/m/.", &outer).unwrap();
            command.env("STATE_LOCATION_STATE_DIR", &outer);
        }
        "outside-link" => {
            let outside = fixture.root.join("outside-link");
            std::os::unix::fs::symlink(&fixture.safe, &outside).unwrap();
            command.env("STATE_LOCATION_STATE_DIR", &outside);
        }
        "default-xdg-workspace-link" => {
            let state = fixture.workspace.join(".state");
            std::os::unix::fs::symlink(&fixture.safe, &state).unwrap();
            command.env("XDG_STATE_HOME", &state);
        }
        "default-home-workspace-link" => {
            let inner = fixture.workspace.join("m");
            std::os::unix::fs::symlink(&fixture.safe, &inner).unwrap();
            let home_link = fixture.root.join("home-link");
            std::os::unix::fs::symlink(fixture.workspace.join("m").join("."), &home_link).unwrap();
            command.env("HOME", &home_link);
        }
        "default-xdg-external" => {
            let xdg = fixture.root.join("xdg");
            fs::create_dir_all(&xdg).unwrap();
            command.env("XDG_STATE_HOME", &xdg);
            expected_state = Some(xdg.join("commandagent"));
        }
        "workspace-link-structured-stages" => {
            let state = fixture.root.join("state");
            fs::create_dir_all(&state).unwrap();
            let inner = fixture.workspace.join("m");
            std::os::unix::fs::symlink(&fixture.elsewhere, &inner).unwrap();
            let outer = fixture.root.join("outer");
            std::os::unix::fs::symlink(fixture.workspace.join("m").join("."), &outer).unwrap();
            std::os::unix::fs::symlink(&outer, state.join("structured-stages")).unwrap();
            command.env("STATE_LOCATION_STATE_DIR", &state);
        }
        "workspace-link-identity" => {
            let state = fixture.root.join("state");
            let leaf = state.join("structured-stages");
            fs::create_dir_all(&leaf).unwrap();
            let inner = fixture.workspace.join("m");
            std::os::unix::fs::symlink(&fixture.elsewhere, &inner).unwrap();
            let outer = fixture.root.join("outer");
            std::os::unix::fs::symlink(fixture.workspace.join("m").join("."), &outer).unwrap();
            let workspace = fs::canonicalize(&fixture.workspace).unwrap();
            use std::os::unix::ffi::OsStrExt;
            let mut identity = workspace.as_os_str().as_bytes().to_vec();
            identity.push(0);
            identity.extend_from_slice(PROFILE.as_bytes());
            let leaf = leaf.join(sha256(&identity));
            std::os::unix::fs::symlink(&outer, &leaf).unwrap();
            command.env("STATE_LOCATION_STATE_DIR", &state);
        }
        other => panic!("unknown shape {other}"),
    }
    if expected_state.is_none() && shape == "outside-link" {
        expected_state = Some(fixture.safe.clone());
    }
    (command.output().unwrap(), expected_state)
}

fn assert_child(output: &Output, shape: &str, entry: &str) {
    assert!(
        output.status.success(),
        "{shape} {entry}: child failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assert_no_record(root: &Path) {
    let structured = root.join("structured-stages");
    assert!(
        !structured.exists(),
        "a refused location created {}",
        structured.display()
    );
}

#[test]
fn placement_cases_from_the_corpus_are_refused_or_allowed_through_the_public_entry() {
    let document: Value = serde_json::from_str(CASES).unwrap();
    assert_eq!(document["issue"], "#989");
    for case in document["cases"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let shape = case["shape"].as_str().unwrap();
        let expect = case["expect"].as_str().unwrap();
        let entries = case["entries"].as_array().unwrap();
        for entry in entries {
            let entry = entry.as_str().unwrap();
            let fixture = Fixture::new();
            let (output, expected_state) = spawn_child(&fixture, shape, entry, expect);
            assert_child(&output, shape, entry);
            if expect == "state_dir_inside_workspace" {
                assert_no_record(&fixture.safe);
                assert_no_record(&fixture.elsewhere);
                assert_no_record(&fixture.workspace);
                assert!(!fixture.workspace.join(OUTPUT).exists(), "{id} {entry}");
            } else if let Some(state_dir) = expected_state {
                assert!(state_dir.join("structured-stages").is_dir(), "{id} {entry}");
            }
        }
    }
}

#[test]
fn the_corpus_manifest_pins_its_fixture_and_controls() {
    let manifest: Value = serde_json::from_str(MANIFEST).unwrap();
    assert_eq!(manifest["issue"], "#989");
    assert_eq!(manifest["kind"], "synthetic");
    assert_eq!(manifest["origin"], "synthetic");
    assert_eq!(
        manifest["fixture_sha256"]["cases.json"],
        sha256(CASES.as_bytes())
    );
    let document: Value = serde_json::from_str(CASES).unwrap();
    assert_eq!(document["kind"], "synthetic");
    let locations = include_str!("../src/planner/structured_stages/state_location.rs");
    let tests = include_str!("../src/planner/structured_stages/state_location_tests.rs");
    let ledger = include_str!("../src/planner/structured_stages/ledger.rs");
    for control in document["controls"].as_array().unwrap() {
        let name = control["test"].as_str().unwrap();
        let needle = format!("fn {name}(");
        assert!(
            locations.contains(&needle) || tests.contains(&needle) || ledger.contains(&needle),
            "{} names a test that does not exist",
            control["id"]
        );
    }
    let expectations = fs::read_to_string(Path::new(CORPUS).join("expectations.toml")).unwrap();
    assert!(expectations.contains("fixtures/cases.json:issue = \"#989\""));
    assert!(expectations.contains("source-manifest.json:origin = \"synthetic\""));
    for token in [
        "\"issue\": \"#989\"",
        "\"id\": \"one-step-workspace-link\"",
        "\"id\": \"two-step-workspace-link-dot\"",
        "\"id\": \"relative-workspace-link\"",
        "\"id\": \"outside-link-positive\"",
        "\"id\": \"default-xdg-one-step\"",
        "\"id\": \"default-home-two-step\"",
        "\"id\": \"default-xdg-external\"",
        "\"id\": \"structured-stages-workspace-link\"",
        "\"id\": \"identity-workspace-link\"",
    ] {
        assert!(CASES.contains(token), "missing corpus token {token}");
        assert!(
            expectations.contains(&token.replace('"', "\\\"")),
            "corpus expectations do not pin {token}"
        );
    }
}
