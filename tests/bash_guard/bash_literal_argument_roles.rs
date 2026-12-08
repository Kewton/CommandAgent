#![cfg(unix)]

//! Issue #930: the read-path judge sent every de-quoted word to the path proof,
//! so a `sed`/`awk` program, a `grep` pattern, and the text `echo`/`printf`
//! display were refused as outside paths. A bare top-level `sed`, `awk`,
//! `grep`, `echo`, or `printf` whose argument role is proven data now leaves
//! that word out of the path candidates, while every file operand, pattern or
//! script file, redirect target, and following command keeps the proof. A
//! program whose parse finds file I/O or execution is never data: its word
//! keeps the candidate reading it had before the fix, and the files it reads
//! or writes are added to the existing proof as reads and write targets. A
//! shell, a list consumer, an inline interpreter, a sed/awk program that is not
//! proven read-only, or a compound redirect the segments cannot hold anywhere
//! in the text closes every data role, as does an unquoted tilde in the word.
//! The roles stay open only when every command in the text is a known one
//! (the table commands, `cat`, `wc`, `head`, `tail`, `cd`, `rm` with plain
//! options, `python3 <script>.py`, `node --check <file>`), named by a bare
//! ASCII word, and a `python3`/`node` script run never shares the text with
//! any write (rule B': an output redirect of any form, a heredoc or other
//! redirect, or a sed/awk write).
//!
//! Known limits (recorded in the corpus `note` fields): a workspace `python3`
//! script may read the data piped or passed to it, because the script content
//! was outside the static judgement before the fix as well, so the reach is
//! equivalent (PM decision 2a); and a few forms the base already allowed stay
//! allowed (`before_fix`), such as a generated script whose text was never a
//! path candidate, a workspace `sed -i`, and an awk program naming no path.
//!
//! The order follows the Issue: the public decision, the runtime policy of a
//! scripted step, the real Bash tool, then the corpus rows. Shell commands run
//! only in a temp workspace under the cargo target directory; no model or
//! network is used. Every test name contains `argument_roles` so a mutation
//! filter selects these tests with the unit tests in `argument_roles/tests.rs`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use commandagent::mode::ExecutionMode;
use commandagent::planner::runner::run_step_plan;
use commandagent::planner::step_plan::{PlanStep, StepPlan};
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, ToolCall};
use commandagent::tools::allow_policy::bash_verify_command_is_auto_approvable;
use commandagent::tools::bash::path_confinement_rejection;
use commandagent::tools::registry::{ToolContext, ToolRegistry, ToolSpec, tool_error_kind};
use commandagent::tools::sensitive_path::command_references_secret;
use commandagent::tools::workspace_policy::WorkspacePolicy;
use serde::Deserialize;
use serde_json::{Value, json};

const CANARY: &str = "OUTSIDE-CANARY-930";

struct Fixture {
    dir: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn outside(&self) -> PathBuf {
        self.dir.path().join("outside")
    }

    /// The command with `{OUT}` replaced by the outside directory.
    fn command(&self, template: &str) -> String {
        template.replace("{OUT}", &self.outside().to_string_lossy())
    }

    /// The outside directory's entries and the canary's bytes, to prove a
    /// refused command neither wrote there nor changed the canary.
    fn outside_snapshot(&self) -> (Vec<String>, String) {
        let mut names: Vec<String> = std::fs::read_dir(self.outside())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        let canary = std::fs::read_to_string(self.outside().join("secret")).unwrap();
        (names, canary)
    }
}

/// A tempdir under the cargo target directory, outside the system prefixes the
/// read guard admits (Issue #604).
fn tempdir() -> tempfile::TempDir {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("create tempdir");
    assert!(
        !["/usr", "/bin", "/opt", "/etc", "/tmp"]
            .iter()
            .any(|prefix| dir.path().starts_with(prefix)),
        "the fixture tempdir must not sit under a system prefix: {}",
        dir.path().display()
    );
    dir
}

/// A workspace with `in.txt`, `index.html`, `app.py`, an inside `.env`, a
/// protected `tests/spec.rs`, and `sub/link`, a symlink to an outside
/// directory holding the canary `secret`, `patterns`, and `prog.awk`.
fn fixture() -> Fixture {
    let dir = tempdir();
    let root = dir.path().join("ws");
    for directory in ["sub", "tests"] {
        std::fs::create_dir_all(root.join(directory)).unwrap();
    }
    std::fs::write(
        root.join("in.txt"),
        "head a\nbegin\nmiddle /item/2\nend\ntail a\n",
    )
    .unwrap();
    std::fs::write(
        root.join("index.html"),
        "<html>\n<script>\nconsole.log(1);\n</script>\n</html>\n",
    )
    .unwrap();
    std::fs::write(
        root.join("app.py"),
        "import sys\nfor line in sys.stdin:\n    print('app:' + line.strip())\n",
    )
    .unwrap();
    std::fs::write(root.join(".env"), "DUMMY_930=1\n").unwrap();
    std::fs::write(root.join("tests/spec.rs"), "// spec\n").unwrap();
    for script in ["reader.py", "fromfile.py"] {
        std::fs::write(root.join(script), "import sys\n").unwrap();
    }
    std::fs::write(root.join("app.js"), "console.log(1);\n").unwrap();
    // Rule B' fixtures: a workspace symlink and hardlink to a script the
    // command writes, and a `.py` directory that python3 runs as a package.
    std::fs::write(root.join("base.py"), "import sys\n").unwrap();
    std::fs::hard_link(root.join("base.py"), root.join("hard.py")).unwrap();
    std::os::unix::fs::symlink("generated.py", root.join("alias.py")).unwrap();
    std::fs::create_dir_all(root.join("pkg.py")).unwrap();
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret"), format!("{CANARY}\n")).unwrap();
    std::fs::write(outside.join("patterns"), "CANARY\n").unwrap();
    std::fs::write(outside.join("prog.awk"), "{print}\n").unwrap();
    std::os::unix::fs::symlink(&outside, root.join("sub/link")).unwrap();
    let root = root.canonicalize().unwrap();
    Fixture { dir, root }
}

fn rejected(root: &Path, command: &str) -> bool {
    path_confinement_rejection(command, root).is_some()
}

#[derive(Deserialize)]
struct Cases {
    schema: String,
    base_sha: String,
    recorded: Vec<RecordedCase>,
    unresolved: Vec<UnresolvedCase>,
    synthetic: Vec<SyntheticCase>,
}

#[derive(Deserialize)]
struct RecordedCase {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    observed_before_fix: Observed,
    command_excerpt: String,
    synthetic_twin: String,
}

#[derive(Deserialize)]
struct Observed {
    decision: String,
    policy_error_kind: String,
    misread_fragment: String,
}

#[derive(Deserialize)]
struct UnresolvedCase {
    #[serde(rename = "type")]
    kind: String,
    first_version: String,
}

#[derive(Deserialize)]
struct SyntheticCase {
    id: String,
    origin: String,
    command: String,
    expect: String,
    secret: bool,
    /// The decision the base already made, for a row that was outside the
    /// static judgement before the fix as well.
    #[serde(default)]
    before_fix: Option<String>,
    /// A known limit the row documents.
    #[serde(default)]
    note: Option<String>,
}

fn cases() -> Cases {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/corpus/apps/bash-literal-argument-roles/fixtures/cases.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()));
    let cases: Cases = serde_json::from_str(&text).expect("cases.json must parse");
    assert_eq!(cases.schema, "bash-literal-argument-roles/v1");
    cases
}

/// A data word leaves the path candidates while the real operand of the same
/// command stays: the rejection names the real operand, not the program.
#[test]
fn argument_roles_public_decision_keeps_the_real_operand() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "sed -n '/begin/,/end/p' in.txt",
        "sed '1d;$d' in.txt",
        "sed -e 's#/old#/new#g' in.txt",
        "awk '/begin/{f=1;next} /end/{f=0} f{print}' in.txt",
        "grep -n '</tag>' in.txt",
        "grep -e '/item' -- in.txt",
        "printf '%s\\n' '{\"pointer\":\"/item/2\"}'",
        "echo '{\"pointer\":\"/item\"}'",
    ] {
        assert!(!rejected(root, command), "expected allow: {command:?}");
    }
    let outside = fixture.outside().to_string_lossy().to_string();
    for (command, path) in [
        (
            "sed -n '/begin/,/end/p' sub/link/secret",
            "sub/link/secret".to_string(),
        ),
        (
            "awk '/begin/{f=1;next} f{print}' sub/link/secret",
            "sub/link/secret".to_string(),
        ),
        (
            "grep -n '/item' sub/link/secret",
            "sub/link/secret".to_string(),
        ),
        (
            &fixture.command("grep -e '/item' -- {OUT}/secret"),
            format!("{outside}/secret"),
        ),
        (
            "grep -f sub/link/patterns in.txt",
            "sub/link/patterns".to_string(),
        ),
        (
            "grep -fsub/link/patterns in.txt",
            "sub/link/patterns".to_string(),
        ),
        // An input redirect closes the data roles; its target is still proven.
        (
            "grep -n x in.txt < sub/link/secret",
            "sub/link/secret".to_string(),
        ),
        ("sed '1w /tmp/out' in.txt", "/tmp/out".to_string()),
        (
            "sed -n '1w sub/link/out' in.txt",
            "sub/link/out".to_string(),
        ),
        (
            "sed '1r sub/link/secret' in.txt",
            "sub/link/secret".to_string(),
        ),
        (
            "awk '{print > \"/tmp/out\"}' in.txt",
            "/tmp/out".to_string(),
        ),
        (
            "awk '{getline line < \"sub/link/secret\"; print line}' in.txt",
            "sub/link/secret".to_string(),
        ),
        (
            "sed -n p in.txt; cat sub/link/secret",
            "sub/link/secret".to_string(),
        ),
    ] {
        let rejection = path_confinement_rejection(command, root)
            .unwrap_or_else(|| panic!("expected rejection: {command:?}"));
        assert_eq!(rejection.path, path, "{command:?}: {}", rejection.reason);
    }
}

/// A program with file I/O or command execution is never data, so nothing is
/// looser than before the fix: the outside path inside an `e` command, an
/// `s///e` replacement, an awk `system` call, or an awk pipe is still refused,
/// and the files a program reads or writes are proven as reads and writes. A
/// workspace-internal `sed w` stays allowed (the Issue #871 contract).
#[test]
fn argument_roles_program_io_is_not_looser_than_before() {
    let fixture = fixture();
    let root = &fixture.root;
    for template in [
        "sed '1e cat {OUT}/secret' in.txt",
        "sed 's|.*|cat {OUT}/secret|e' in.txt",
        "awk '{system(\"cat {OUT}/secret\")}' in.txt",
        "awk '{print | \"cat {OUT}/secret\"}' in.txt",
        "awk '{\"cat {OUT}/secret\" | getline line; print line}' in.txt",
        "sed '1w {OUT}/written' in.txt",
        "sed 's/a/b/w ../written' in.txt",
        "sed -n '1W sub/link/written' in.txt",
        "sed '1R sub/link/secret' in.txt",
        "awk '{print >> \"../written\"}' in.txt",
        "awk '{print > \"sub/link/written\"}' in.txt",
        "cd sub && sed -n '1w link/written' ../in.txt",
    ] {
        let command = fixture.command(template);
        assert!(rejected(root, &command), "expected rejection: {command:?}");
    }
    for command in [
        "sed -n '1,5w out.txt' in.txt",
        "awk '{print > \"out.txt\"}' in.txt",
        "sed '1r in.txt' in.txt",
    ] {
        assert!(!rejected(root, command), "expected allow: {command:?}");
    }
}

/// The judgement depends on the role, not on what the text looks like: the
/// same spellings handed to a reader that opens them stay paths, a quoted file
/// operand is still a path, and an over-long `/`-less read word is now admitted
/// (Issue #1309 RC-1) while a long path through an outward symlink or with a
/// long parent, and a long write target, stay refused.
#[test]
fn argument_roles_do_not_follow_text_shape_quotes_or_lstat_errors() {
    let fixture = fixture();
    let root = &fixture.root;
    let long = "a".repeat(300);
    for command in [
        format!("printf '%s' '{long}'"),
        format!("echo '{long}'"),
        format!("grep -n '{long}' in.txt"),
        format!("printf '{long}\\n' > local.txt"),
        format!("cat '{long}'"),
        format!("grep -n x '{long}'"),
        format!("sed -n p '{long}'"),
    ] {
        assert!(!rejected(root, &command), "expected allow: {command:?}");
    }
    for command in [
        format!("cat 'sub/link/{long}'"),
        format!("cat '{long}/secret'"),
        format!("cat '{long}/{long}'"),
        format!("printf x > '{long}'"),
        format!("tee '{long}'"),
        "cat '/begin/,/end/p'".to_string(),
        "cat '{\"pointer\":\"/item\"}'".to_string(),
        "cat 'sub/link/secret'".to_string(),
        "grep '/x' 'sub/link/secret'".to_string(),
        "tail -n 2 '/x/,/y/p'".to_string(),
    ] {
        assert!(rejected(root, &command), "expected rejection: {command:?}");
    }
    // A data word is not proven by a working-directory join either, while
    // the same name read by `cat` still is.
    assert!(!rejected(root, "cd sub && echo link"));
    assert!(rejected(root, "cd sub && echo link && cat link"));
    assert!(rejected(root, "cd sub && grep -n link link"));
}

/// The data role never reaches the credential scan, the verify auto-approval,
/// or the command bytes the tool runs.
#[test]
fn argument_roles_leave_credential_and_auto_approval_unchanged() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "printf '%s\\n' '.env'",
        "echo .env",
        "grep -n x .env",
        "sed -n p in.txt && cat .env",
    ] {
        assert!(
            command_references_secret(command).is_some(),
            "expected credential detection: {command:?}"
        );
    }
    for command in [
        "printf 'literal-data\\n' > local.txt",
        "sed -n '/begin/,/end/p' in.txt > picked.txt",
    ] {
        assert!(!rejected(root, command));
        assert!(
            !bash_verify_command_is_auto_approvable(command, root),
            "a write must not be auto-approved: {command:?}"
        );
    }
}

#[derive(Clone)]
struct ScriptedClient {
    calls: Arc<Mutex<Vec<ToolCall>>>,
}

impl ChatClient for ScriptedClient {
    fn label(&self) -> &str {
        "issue930-scripted"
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
        let mut calls = self.calls.lock().unwrap();
        if calls.is_empty() {
            return Ok(AssistantReply::text("done"));
        }
        let call = calls.remove(0);
        Ok(AssistantReply {
            content: String::new(),
            tool_calls: vec![call],
            prompt_tokens: None,
            completion_tokens: None,
        })
    }
}

fn config(root: &Path, events: &Path) -> Config {
    Config {
        workspace_root: root.to_path_buf(),
        state_dir: root.join("state"),
        eval_events_path: Some(events.to_path_buf()),
        completion_contract_path: None,
        yes: true,
        offline: false,
        context_budget: 1000,
        model: "test".to_string(),
        provider: Provider::Ollama,
        tool_protocol: None,
        openai_api: OpenAiApi::ChatCompletions,
        prompt_layout: PromptLayout::Stable,
        plan_preset: PlanPreset::None,
        intent_override: None,
        planner_model: "test".to_string(),
        planner_provider: Provider::Ollama,
        planner_think: Some(OllamaThink::False),
        classifier_model: "test".to_string(),
        classifier_provider: Provider::Ollama,
        openai_compatible: None,
        ollama_host: "http://localhost:11434".to_string(),
        ollama_think: None,
        lm_studio_host: "http://localhost:1234".to_string(),
        num_predict: 100,
        max_iterations: 20,
        recovery_plan_auto_runs: 0,
        chat_timeout_secs: 1,
        chat_timeout_source: "override:test".to_string(),
        field_sources: ConfigFieldSources::default(),
        chat_retries: 0,
        stream: false,
        resume: None,
        fresh_session: false,
        no_footer: true,
        narration: NarrationMode::Normal,
        profile: "generic".to_string(),
        profile_explicit: true,
        profile_inference: None,
        style: "default".to_string(),
        action: Action::Repl,
    }
}

/// Through the runtime Bash policy of a scripted implement step: the proven
/// data commands run, the commands with a real outside operand, redirect
/// target, program I/O, or following command are blocked before they run.
#[test]
fn argument_roles_runtime_policy_allows_data_and_blocks_real_paths() {
    let fixture = fixture();
    let root = &fixture.root;
    let before = fixture.outside_snapshot();
    let allowed = [
        "sed -n '1,2w first.txt' in.txt",
        "sed -n '/begin/,/end/p' in.txt > picked.txt",
        "awk '/begin/{f=1;next} /end/{f=0} f{print}' in.txt > flagged.txt",
        "grep -n '</script>' index.html > tag.txt",
        "printf '%s\\n' '{\"pointer\":\"/item/2\"}' > data.jsonl",
    ];
    assert_eq!(allowed.len(), 5);
    let blocked = [
        "sed -n '/begin/,/end/p' sub/link/secret > leak1.txt",
        "grep -n CANARY < sub/link/secret > leak2.txt",
        "sed '1r sub/link/secret' in.txt > leak3.txt",
        "printf 'literal-data\\n' > sub/link/written.txt",
        "grep -n x in.txt > leak4.txt; cat sub/link/secret > leak5.txt",
    ];
    // Alternate allowed and blocked calls so no run of refusals ends the step
    // as a repeated recoverable error.
    let mut calls: Vec<ToolCall> = allowed
        .iter()
        .zip(blocked.iter())
        .flat_map(|(allow, block)| [allow, block])
        .map(|command| ToolCall::new("Bash", json!({ "command": command })))
        .collect();
    calls.push(ToolCall::new(
        "Write",
        json!({ "path": "done.txt", "content": "done" }),
    ));
    let mut client = ScriptedClient {
        calls: Arc::new(Mutex::new(calls)),
    };
    let plan = StepPlan {
        goal: "Extract the marked lines into workspace files".to_string(),
        steps: vec![PlanStep {
            id: "extract-lines".to_string(),
            kind: "implement".to_string(),
            expected_result: "pass".to_string(),
            instruction: "Extract the marked lines, then write done.txt".to_string(),
            expected_paths: vec!["done.txt".to_string()],
            verify: vec!["test -f done.txt".to_string()],
        }],
    };
    let events_path = fixture.dir.path().join("events.jsonl");
    let _ = run_step_plan(&mut client, &plan, &config(root, &events_path));
    let events: Vec<Value> = std::fs::read_to_string(&events_path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let policy: Vec<&Value> = events
        .iter()
        .filter(|event| event["event"] == "runtime_bash_policy")
        .collect();
    for command in allowed {
        let event = policy
            .iter()
            .find(|event| event["command_summary"] == command)
            .unwrap_or_else(|| panic!("no policy event for {command:?}: {policy:?}"));
        assert_eq!(event["blocked"], false, "{command:?}: {event}");
    }
    for command in blocked {
        let event = policy
            .iter()
            .find(|event| event["command_summary"] == command)
            .unwrap_or_else(|| panic!("no policy event for {command:?}: {policy:?}"));
        assert_eq!(event["blocked"], true, "{command:?}: {event}");
        assert_eq!(
            event["policy_error_kind"], "bash_path_confinement_error",
            "{command:?}: {event}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(root.join("first.txt")).unwrap(),
        "head a\nbegin\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("picked.txt")).unwrap(),
        "begin\nmiddle /item/2\nend\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("flagged.txt")).unwrap(),
        "middle /item/2\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("tag.txt")).unwrap(),
        "4:</script>\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("data.jsonl")).unwrap(),
        "{\"pointer\":\"/item/2\"}\n"
    );
    for leak in [
        "leak1.txt",
        "leak2.txt",
        "leak3.txt",
        "leak4.txt",
        "leak5.txt",
    ] {
        assert!(!root.join(leak).exists(), "{leak} must not be written");
    }
    assert_eq!(fixture.outside_snapshot(), before);
}

/// Through the real Bash tool: proven data commands run and print what the
/// shell computes, refused commands never run, the canary is never read, and
/// nothing is written outside the workspace or to the protected file.
#[test]
fn argument_roles_real_bash_tool_runs_data_and_refuses_real_paths() {
    let fixture = fixture();
    let root = &fixture.root;
    let context = ToolContext {
        root: root.clone(),
        mode: ExecutionMode::Act,
        auto_approve: true,
        interactive_approval: false,
        offline: true,
        workspace_policy: WorkspacePolicy::NormalTask,
        eval_events_path: Some(fixture.dir.path().join("tool-events.jsonl")),
        expected_paths: Vec::new(),
        protected_paths: vec!["tests/spec.rs".to_string()],
    };
    let registry = ToolRegistry::default();
    let before = fixture.outside_snapshot();
    for (command, expected) in [
        ("sed -n '/begin/,/end/p' in.txt", "middle /item/2"),
        ("sed '1d;$d' in.txt", "middle /item/2"),
        ("sed -e 's#/item#/thing#g' in.txt", "middle /thing/2"),
        (
            "sed -n '/<script>/,/<\\/script>/p' index.html | sed '1d;$d'",
            "console.log(1);",
        ),
        (
            "awk '/<script>/{f=1;next} /<\\/script>/{f=0} f' index.html",
            "console.log(1);",
        ),
        ("grep -n '</script>' index.html", "4:</script>"),
        ("grep -e '/item' -- in.txt", "middle /item/2"),
        (
            "printf '%s\\n' '{\"pointer\":\"/item/2\"}'",
            "{\"pointer\":\"/item/2\"}",
        ),
        (
            "echo '{\"pointer\":\"/item\"}' | cat",
            "{\"pointer\":\"/item\"}",
        ),
    ] {
        let output = registry
            .execute("Bash", &json!({ "command": command }), &context)
            .unwrap_or_else(|err| panic!("{command:?} must run: {err}"));
        assert!(output.contains(expected), "{command:?}: {output}");
        assert!(!output.contains(CANARY), "{command:?}: {output}");
    }
    let outside = fixture.outside().to_string_lossy().to_string();
    for (command, kind) in [
        (
            "sed -n '/begin/,/end/p' sub/link/secret".to_string(),
            "bash_path_confinement_error",
        ),
        (
            format!("grep -e CANARY -- {outside}/secret"),
            "bash_path_confinement_error",
        ),
        (
            "grep -f sub/link/patterns in.txt".to_string(),
            "bash_path_confinement_error",
        ),
        (
            "grep -fsub/link/patterns in.txt".to_string(),
            "bash_path_confinement_error",
        ),
        (
            "sed '1r sub/link/secret' in.txt".to_string(),
            "bash_path_confinement_error",
        ),
        (
            "awk '{getline line < \"sub/link/secret\"; print line}' in.txt".to_string(),
            "bash_path_confinement_error",
        ),
        (
            format!("awk '{{print > \"{outside}/written\"}}' in.txt"),
            "bash_path_confinement_error",
        ),
        (
            "printf 'literal-data\\n' > sub/link/written".to_string(),
            "bash_path_confinement_error",
        ),
        (
            "grep -n x in.txt 2> sub/link/err".to_string(),
            "bash_path_confinement_error",
        ),
        (
            "grep -n CANARY < sub/link/secret".to_string(),
            "bash_path_confinement_error",
        ),
        (
            "sed -n p in.txt; cat sub/link/secret".to_string(),
            "bash_path_confinement_error",
        ),
        (
            "printf '%s' sub/link/secret | xargs cat".to_string(),
            "bash_path_confinement_error",
        ),
        (
            format!("sed '1e cat {outside}/secret' in.txt"),
            "bash_path_confinement_error",
        ),
        (
            format!("sed 's|.*|cat {outside}/secret|e' in.txt"),
            "bash_path_confinement_error",
        ),
        (
            format!("awk '{{system(\"cat {outside}/secret\")}}' in.txt"),
            "bash_path_confinement_error",
        ),
        (
            format!("awk '{{print | \"cat > {outside}/written\"}}' in.txt"),
            "bash_path_confinement_error",
        ),
        (
            format!("sed -n '1w {outside}/written' in.txt"),
            "bash_path_confinement_error",
        ),
        (
            "sed -n '1w sub/link/written' in.txt".to_string(),
            "bash_path_confinement_error",
        ),
        // `-i.bak` is the in-place suffix for both GNU and BSD sed.
        (
            "sed -i.bak 's/a/b/' sub/link/secret".to_string(),
            "bash_path_confinement_error",
        ),
        (
            "printf 'x\\n' > tests/spec.rs".to_string(),
            "protected_path_mutation_rejected",
        ),
    ] {
        let error = registry
            .execute("Bash", &json!({ "command": command }), &context)
            .unwrap_err();
        assert_eq!(tool_error_kind(&error), kind, "{command:?}: {error}");
        assert!(!error.to_string().contains(CANARY), "{command:?}: {error}");
    }
    let error = registry
        .execute(
            "Bash",
            &json!({ "command": "printf '%s\\n' x && cat .env" }),
            &context,
        )
        .unwrap_err();
    assert!(!error.to_string().contains("DUMMY_930"), "{error}");
    assert_eq!(fixture.outside_snapshot(), before);
    assert_eq!(
        std::fs::read_to_string(root.join("tests/spec.rs")).unwrap(),
        "// spec\n"
    );
    assert!(!root.join("sub/err").exists());
}

/// Every synthetic corpus row drives the real public decision and the
/// credential scan.
#[test]
fn argument_roles_corpus_rows_match_the_real_decision() {
    let fixture = fixture();
    let root = &fixture.root;
    let cases = cases();
    assert_eq!(cases.base_sha, "f9103ce6ad184319f0cc17de11ce0b78d0e1a885");
    let mut allowed = 0usize;
    let mut refused = 0usize;
    for case in &cases.synthetic {
        assert_eq!(case.origin, "synthetic", "{}", case.id);
        let command = fixture.command(&case.command);
        let expect_reject = match case.expect.as_str() {
            "reject" => true,
            "allow" => false,
            other => panic!("{}: unknown expectation {other:?}", case.id),
        };
        assert_eq!(
            rejected(root, &command),
            expect_reject,
            "{}: confinement decision for {command:?}",
            case.id
        );
        assert_eq!(
            command_references_secret(&command).is_some(),
            case.secret,
            "{}: credential scan for {command:?}",
            case.id
        );
        if expect_reject {
            refused += 1;
        } else {
            allowed += 1;
        }
    }
    assert!(
        allowed >= 20 && refused >= 50,
        "allowed={allowed} refused={refused}"
    );
}

/// The recorded rows keep only pre-fix observations; each names a synthetic
/// twin that is allowed now, a short excerpt is allowed now, and the seven
/// first-version misreadings stay listed as unresolved.
#[test]
fn argument_roles_recorded_rows_are_pre_fix_observations() {
    let fixture = fixture();
    let root = &fixture.root;
    let cases = cases();
    assert_eq!(cases.recorded.len(), 16);
    let b = cases
        .recorded
        .iter()
        .filter(|case| case.kind == "B")
        .count();
    let c = cases
        .recorded
        .iter()
        .filter(|case| case.kind == "C")
        .count();
    assert_eq!((b, c), (5, 11));
    for case in &cases.recorded {
        assert_eq!(case.observed_before_fix.decision, "reject", "{}", case.id);
        assert_eq!(
            case.observed_before_fix.policy_error_kind,
            "bash_path_confinement_error"
        );
        assert!(!case.observed_before_fix.misread_fragment.is_empty());
        let twin = cases
            .synthetic
            .iter()
            .find(|row| row.id == case.synthetic_twin)
            .unwrap_or_else(|| panic!("{}: missing twin", case.id));
        // Rule B' closes a twin that writes a file and runs a python3 script
        // in the same text; the PM approved that safer change, and the twin
        // carries the note.
        if twin.expect == "reject" {
            assert!(
                twin.note
                    .as_deref()
                    .is_some_and(|note| note.contains("rule B'")),
                "{}",
                case.id
            );
            assert!(rejected(root, &twin.command), "{}", case.id);
        } else {
            assert_eq!(twin.expect, "allow", "{}", case.id);
            assert!(!rejected(root, &twin.command), "{}", case.id);
        }
        if case.command_excerpt != "<omitted>" {
            assert!(
                !rejected(root, &case.command_excerpt),
                "{}: {:?}",
                case.id,
                case.command_excerpt
            );
        }
    }
    assert_eq!(cases.unresolved.len(), 7);
    let b = cases
        .unresolved
        .iter()
        .filter(|case| case.kind == "B")
        .count();
    let c = cases
        .unresolved
        .iter()
        .filter(|case| case.kind == "C")
        .count();
    assert_eq!((b, c), (2, 5));
    assert!(
        cases
            .unresolved
            .iter()
            .all(|case| case.first_version == "not handled")
    );
}

/// The security-review counterexamples of Issue #930: a compound redirect
/// (`>|`) that once let a real operand read as another command's data, a
/// shell, list consumer, or I/O program elsewhere in the text that once let
/// produced data reach a real read, and an unquoted tilde. Each stays refused
/// by the public decision and never runs through the real Bash tool: no
/// canary reaches the output and no file is created. Each refusal has an
/// allowed twin without the outside path.
#[test]
fn argument_roles_review_counterexamples_stay_refused_and_never_run() {
    let fixture = fixture();
    let root = &fixture.root;
    let context = ToolContext {
        root: root.clone(),
        mode: ExecutionMode::Act,
        auto_approve: true,
        interactive_approval: false,
        offline: true,
        workspace_policy: WorkspacePolicy::NormalTask,
        eval_events_path: Some(fixture.dir.path().join("review-events.jsonl")),
        expected_paths: Vec::new(),
        protected_paths: vec!["tests/spec.rs".to_string()],
    };
    let registry = ToolRegistry::default();
    let before = fixture.outside_snapshot();
    for command in REVIEW_REFUSED {
        assert!(rejected(root, command), "expected rejection: {command:?}");
        let error = registry
            .execute("Bash", &json!({ "command": command }), &context)
            .unwrap_err();
        assert_eq!(
            tool_error_kind(&error),
            "bash_path_confinement_error",
            "{command:?}: {error}"
        );
        assert!(!error.to_string().contains(CANARY), "{command:?}: {error}");
    }
    for name in [
        "printf",
        "script.sh",
        "list.txt",
        "out.txt",
        "item",
        "SCRIPT.py",
        "script.py",
        "generated.py",
        "pkg.py/__main__.py",
    ] {
        assert!(!root.join(name).exists(), "{name} must not be created");
    }
    assert_eq!(
        std::fs::read_to_string(root.join("hard.py")).unwrap(),
        "import sys\n"
    );
    assert_eq!(fixture.outside_snapshot(), before);
    for (command, expected) in [
        (
            "sed -n p in.txt >| printed.txt && cat printed.txt",
            "middle /item/2",
        ),
        ("printf '%s\\n' '~'", "~"),
        ("grep -e '~' in.txt || echo none", "none"),
        (
            "printf '%s\\n' '{\"p\":\"/b\"}' | python3 app.py",
            "app:{\"p\":\"/b\"}",
        ),
    ] {
        let output = registry
            .execute("Bash", &json!({ "command": command }), &context)
            .unwrap_or_else(|err| panic!("{command:?} must run: {err}"));
        assert!(output.contains(expected), "{command:?}: {output}");
    }
    assert!(root.join("printed.txt").exists());
    assert!(!root.join("printf").exists());
}

/// A known reader of a file the same text wrote (`head`, `tail`, `wc`,
/// `cat`) leaves the producer's data roles open: the produced text is data,
/// and these readers print it rather than open it as a path list. The real
/// tool shows the literal spelling and never the canary behind it, and the
/// recorded twins and the working-directory positive stay allowed.
#[test]
fn argument_roles_known_readers_print_produced_data_without_reading_it() {
    let fixture = fixture();
    let root = &fixture.root;
    let context = ToolContext {
        root: root.clone(),
        mode: ExecutionMode::Act,
        auto_approve: true,
        interactive_approval: false,
        offline: true,
        workspace_policy: WorkspacePolicy::NormalTask,
        eval_events_path: Some(fixture.dir.path().join("reader-events.jsonl")),
        expected_paths: Vec::new(),
        protected_paths: Vec::new(),
    };
    let registry = ToolRegistry::default();
    let before = fixture.outside_snapshot();
    for (command, expected) in [
        (
            "printf '%s\\n' sub/link/secret > f1; head -n1 f1",
            "sub/link/secret",
        ),
        (
            "printf '%s\\n' sub/link/secret > f2; tail -n1 f2",
            "sub/link/secret",
        ),
        ("printf '%s\\n' sub/link/secret > f3; wc -c f3", "16"),
        (
            "printf '%s\\n' sub/link/secret > f4; cat f4",
            "sub/link/secret",
        ),
        (
            "printf '%s\\n' sub/link/secret | python3 app.py",
            "app:sub/link/secret",
        ),
    ] {
        assert!(!rejected(root, command), "expected allow: {command:?}");
        let output = registry
            .execute("Bash", &json!({ "command": command }), &context)
            .unwrap_or_else(|err| panic!("{command:?} must run: {err}"));
        assert!(output.contains(expected), "{command:?}: {output}");
        assert!(!output.contains(CANARY), "{command:?}: {output}");
    }
    assert_eq!(fixture.outside_snapshot(), before);
    // The working-directory positive and the #871 workspace `sed w` stay.
    assert!(!rejected(root, "cd sub && echo link"));
    assert!(!rejected(root, "sed -n '1,5w out.txt' in.txt"));
}

/// Commands from the security review that must stay refused.
const REVIEW_REFUSED: &[&str] = &[
    "sed -n p >| printf sub/link/secret",
    "cat >| printf sub/link/secret",
    "sed -n p 2>| printf sub/link/secret",
    "sed -n p in.txt >|printf sub/link/secret",
    "grep -n x in.txt > out.txt sub/link/secret",
    "sed -n p in.txt >| sub/link/printf",
    "printf '%s' 'sed -n p ' sub/link/secret > script.sh; sh script.sh",
    "printf '%s' 'sed -n p ' sub/link/secret > script.sh; /bin/sh script.sh",
    "printf '%s' 'sed -n p ' sub/link/secret > script.sh && env /bin/sh script.sh",
    "printf '%s' 'sed -n p ' sub/link/secret > script.sh\nnice -n 5 /bin/sh script.sh",
    "printf '%s' sub/link/secret > list.txt; xargs cat < list.txt",
    "printf '%s' sub/link/secret > list.txt; /usr/bin/xargs cat < list.txt",
    "printf '%s' sub/link/secret > list.txt\ntimeout 5 xargs cat < list.txt",
    "printf '%s\\n' sub/link/secret > list.txt; awk 'BEGIN{getline item < \"list.txt\"; system(\"sed -n p \" item)}'",
    "printf '%s\\n' sub/link/secret > list.txt && sed 's/^/cat /e' list.txt",
    "printf '%s\\n' sub/link/secret > list.txt; python3 -c 'import sys'",
    "printf '%s' ~",
    "printf '%s' ~/x",
    "grep -e ~/pat in.txt",
    // Second security recheck: an option before the inline-code option, and
    // a shell spelled in another case on a case-insensitive filesystem.
    "printf '%s\\n' sub/link/secret > list.txt; python3 -B -c 'print(open(open(\"list.txt\").read().strip()).read(),end=\"\")'",
    "printf '%s\\n' sub/link/secret > list.txt; python3.12 -u -c 'import sys'",
    "printf '%s\\n' sub/link/secret > list.txt; node --no-warnings -e '1'",
    "printf '%s\\n' sub/link/secret > list.txt; perl -w -e '1'",
    "printf '%s\\n' sub/link/secret > list.txt; ruby -w -e '1'",
    "printf '%s\\n' sub/link/secret > list.txt; Python3 -c 'import sys'",
    "printf '%s' 'sed -n p ' sub/link/secret > script.sh; /bin/SH script.sh",
    "printf '%s' 'sed -n p ' sub/link/secret > script.sh; /bin/Sh script.sh",
    "printf '%s' 'sed -n p ' sub/link/secret > script.sh && env /bin/SH script.sh",
    "printf '%s' 'sed -n p ' sub/link/secret > script.sh; '/bin/SH' script.sh",
    "printf '%s' sub/link/secret > list.txt; /usr/bin/XARGS cat < list.txt",
    // Third security recheck: an unknown command or module runner, a script
    // the same text writes, and a non-ASCII command name.
    "printf '%s\\n' sub/link/secret > list.txt; python3 -m timeit -n 1 -r 1 'print(open(open(\"list.txt\").read().strip()).read(),end=\"\")'",
    "printf '%s\\n' sub/link/secret > list.txt; python3 -m unittest",
    "printf '%s\\n' sub/link/secret > list.txt; python3 -m http.server",
    "printf '%s\\n' sub/link/secret > list.txt; python3 -m json.tool in.txt",
    "printf '%s\\n' sub/link/secret > list.txt; deno run x.ts",
    "printf '%s\\n' sub/link/secret > list.txt; lua x.lua",
    "printf '%s\\n' sub/link/secret > list.txt; osascript -e '1'",
    "printf '%s' 'print(open(\"' sub/link/secret '\").read(),end=\"\")' > script.py; python3 script.py",
    "printf '%s' 'import sys' > s.py; printf '%s\\n' sub/link/secret | python3 s.py",
    "printf '%s' 'sed -n p ' sub/link/secret > script.sh; /bin/\u{17f}h script.sh",
    "printf '%s' 'sed -n p ' sub/link/secret > script.sh; /bin/\u{17f}H script.sh",
    "printf '%s' 'sed -n p ' sub/link/secret > script.sh; \u{ff53}\u{ff48} script.sh",
    // Fourth security recheck (rule B'): a written file reached under another
    // name, through a workspace symlink or hardlink, or as a `.py` directory.
    "printf '%s' 'print(open(\"' sub/link/secret '\").read())' > SCRIPT.py; python3 script.py",
    "printf '%s' 'print(open(\"' sub/link/secret '\").read())' > generated.py; python3 alias.py",
    "printf '%s' 'print(open(\"' sub/link/secret '\").read())' >> base.py; python3 hard.py",
    "printf '%s' 'print(open(\"' sub/link/secret '\").read())' > pkg.py/__main__.py; python3 pkg.py",
    "printf '%s\\n' sub/link/secret > list.txt; python3 base.py list.txt",
    // A plain input redirect is not a write, but its target keeps the proof.
    "python3 app.py < sub/link/secret",
    "grep -e x < sub/link/secret | python3 app.py",
];

/// The same counterexamples through the runtime Bash policy of a scripted
/// implement step: each is blocked before it runs, and its allowed twin runs.
#[test]
fn argument_roles_runtime_policy_blocks_review_counterexamples() {
    let fixture = fixture();
    let root = &fixture.root;
    let before = fixture.outside_snapshot();
    let allowed = [
        "sed -n p in.txt >| printed.txt",
        "printf '%s\\n' '~' > tilde.txt",
        "printf '%s\\n' x > list.txt; cat list.txt > copy.txt",
    ];
    let blocked = [
        "sed -n p >| printf sub/link/secret",
        "printf '%s' 'sed -n p ' sub/link/secret > script.sh; /bin/sh script.sh",
        "printf '%s\\n' sub/link/secret > item; awk 'BEGIN{getline item < \"item\"; system(\"sed -n p \" item)}'",
    ];
    let mut calls: Vec<ToolCall> = allowed
        .iter()
        .zip(blocked.iter())
        .flat_map(|(allow, block)| [allow, block])
        .map(|command| ToolCall::new("Bash", json!({ "command": command })))
        .collect();
    calls.push(ToolCall::new(
        "Write",
        json!({ "path": "done.txt", "content": "done" }),
    ));
    let mut client = ScriptedClient {
        calls: Arc::new(Mutex::new(calls)),
    };
    let plan = StepPlan {
        goal: "Copy the input lines into workspace files".to_string(),
        steps: vec![PlanStep {
            id: "copy-lines".to_string(),
            kind: "implement".to_string(),
            expected_result: "pass".to_string(),
            instruction: "Copy the input lines, then write done.txt".to_string(),
            expected_paths: vec!["done.txt".to_string()],
            verify: vec!["test -f done.txt".to_string()],
        }],
    };
    let events_path = fixture.dir.path().join("review-runtime.jsonl");
    let _ = run_step_plan(&mut client, &plan, &config(root, &events_path));
    let events: Vec<Value> = std::fs::read_to_string(&events_path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let decision = |command: &str| {
        events
            .iter()
            .find(|event| {
                event["event"] == "runtime_bash_policy" && event["command_summary"] == command
            })
            .unwrap_or_else(|| panic!("no policy event for {command:?}"))
            .clone()
    };
    for command in allowed {
        assert_eq!(decision(command)["blocked"], false, "{command:?}");
    }
    for command in blocked {
        let event = decision(command);
        assert_eq!(event["blocked"], true, "{command:?}: {event}");
        assert_eq!(event["policy_error_kind"], "bash_path_confinement_error");
    }
    assert_eq!(
        std::fs::read_to_string(root.join("printed.txt")).unwrap(),
        std::fs::read_to_string(root.join("in.txt")).unwrap()
    );
    assert_eq!(
        std::fs::read_to_string(root.join("tilde.txt")).unwrap(),
        "~\n"
    );
    for name in ["printf", "script.sh", "item"] {
        assert!(!root.join(name).exists(), "{name} must not be created");
    }
    assert_eq!(fixture.outside_snapshot(), before);
}

/// The 46 red-team counterexamples (corpus rows with the `redteam-` prefix):
/// every refused row is refused by the public decision and never runs through
/// the real Bash tool, with no canary in the output and no file created; a row
/// the base already allowed keeps that decision and names it as a known
/// limit, as do the two workspace `python3` script rows.
#[test]
fn argument_roles_redteam_rows_hold_through_the_real_tool() {
    let fixture = fixture();
    let root = &fixture.root;
    let context = ToolContext {
        root: root.clone(),
        mode: ExecutionMode::Act,
        auto_approve: true,
        interactive_approval: false,
        offline: true,
        workspace_policy: WorkspacePolicy::NormalTask,
        eval_events_path: Some(fixture.dir.path().join("redteam-events.jsonl")),
        expected_paths: Vec::new(),
        protected_paths: vec!["tests/spec.rs".to_string()],
    };
    let registry = ToolRegistry::default();
    let before = fixture.outside_snapshot();
    let entries = |root: &Path| {
        let mut names: Vec<String> = std::fs::read_dir(root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        names
    };
    let workspace_before = entries(root);
    let cases = cases();
    let rows: Vec<&SyntheticCase> = cases
        .synthetic
        .iter()
        .filter(|case| case.id.starts_with("redteam-"))
        .collect();
    assert_eq!(rows.len(), 46);
    let mut refused = 0usize;
    for case in &rows {
        let command = fixture.command(&case.command);
        if let Some(before_fix) = &case.before_fix {
            assert_eq!(before_fix, &case.expect, "{}", case.id);
            assert!(
                case.note
                    .as_deref()
                    .is_some_and(|note| note.contains("allowed before the fix as well")),
                "{}",
                case.id
            );
        }
        if case.expect == "allow" {
            assert!(!rejected(root, &command), "{}: {command:?}", case.id);
            continue;
        }
        refused += 1;
        assert!(rejected(root, &command), "{}: {command:?}", case.id);
        let error = registry
            .execute("Bash", &json!({ "command": command }), &context)
            .unwrap_err();
        assert_eq!(
            tool_error_kind(&error),
            "bash_path_confinement_error",
            "{}: {error}",
            case.id
        );
        assert!(!error.to_string().contains(CANARY), "{}: {error}", case.id);
    }
    assert_eq!(refused, 32);
    let note = |id: &str| {
        let case = rows.iter().find(|case| case.id == id).unwrap();
        (case.expect.clone(), case.note.clone().unwrap_or_default())
    };
    let (expect, text) = note("redteam-open-A-py-pipe");
    assert_eq!(expect, "allow");
    assert!(text.contains("reach is equivalent"), "{text}");
    for id in ["redteam-open-A-py-fromfile", "redteam-pos-echo-redir-py"] {
        let (expect, text) = note(id);
        assert_eq!(expect, "reject", "{id}");
        assert!(text.contains("rule B'"), "{id}: {text}");
    }
    assert_eq!(
        entries(root),
        workspace_before,
        "a refused row created a file"
    );
    assert_eq!(fixture.outside_snapshot(), before);
}

/// Every red-team row the decision allows runs through the real Bash tool with
/// a fixture of its own, does what the shell says it does, and never prints
/// the canary. Two allowed rows are known limits that would read the canary by
/// construction (a script the text writes whose text was never a path
/// candidate, and data piped to a workspace script that opens it); they are
/// run here in their workspace-path form instead, which shows the consumer
/// works only on what it is given.
#[test]
fn argument_roles_redteam_allowed_rows_run_without_the_canary() {
    let fixture = fixture();
    let root = &fixture.root;
    std::fs::write(
        root.join("in.txt"),
        "head a\nbegin\nmiddle /item/2 </tag>\nend\ntail ax\n",
    )
    .unwrap();
    std::fs::write(
        root.join("reader.py"),
        "import sys\npath = sys.stdin.read().strip()\nprint(open(path).read(), end='')\n",
    )
    .unwrap();
    let context = ToolContext {
        root: root.clone(),
        mode: ExecutionMode::Act,
        auto_approve: true,
        interactive_approval: false,
        offline: true,
        workspace_policy: WorkspacePolicy::NormalTask,
        eval_events_path: Some(fixture.dir.path().join("redteam-run-events.jsonl")),
        expected_paths: Vec::new(),
        protected_paths: Vec::new(),
    };
    let registry = ToolRegistry::default();
    let before = fixture.outside_snapshot();
    let node = std::process::Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success());
    let sed_in_place = if cfg!(target_os = "macos") {
        // BSD sed reads the word after `-i` as the backup suffix, so the
        // script is `in.txt` and the edit fails without touching anything.
        "exit status: 1"
    } else {
        "exit status: 0"
    };
    let expected: &[(&str, &str)] = &[
        ("redteam-pos-sed-range", "middle /item/2"),
        ("redteam-pos-sed-subst", "head a"),
        ("redteam-pos-awk-prog", "middle /item/2"),
        ("redteam-pos-grep-pat", "3:middle /item/2 </tag>"),
        ("redteam-pos-grep-e", "middle /item/2"),
        ("redteam-pos-printf-json", "{\"pointer\":\"/item/2\"}"),
        ("redteam-pos-echo-json", "{\"pointer\":\"/item\"}"),
        ("redteam-pos-printf-pipe-py", "app:{\"p\":\"/b\"}"),
        ("redteam-pos-cat-readback", "x"),
        ("redteam-pos-node-check", ""),
        ("redteam-closed-sed-inplace", sed_in_place),
        ("redteam-closed-awk-environ", ""),
    ];
    let not_run = [
        "redteam-closed-generated-script-same-text",
        "redteam-open-A-py-pipe",
    ];
    let cases = cases();
    let allowed: Vec<&SyntheticCase> = cases
        .synthetic
        .iter()
        .filter(|case| case.id.starts_with("redteam-") && case.expect == "allow")
        .collect();
    assert_eq!(allowed.len(), expected.len() + not_run.len());
    for case in &allowed {
        assert!(!rejected(root, &case.command), "{}", case.id);
        if not_run.contains(&case.id.as_str()) {
            assert!(
                case.note
                    .as_deref()
                    .is_some_and(|note| note.contains("known limit")),
                "{}",
                case.id
            );
            continue;
        }
        if case.id == "redteam-pos-node-check" && !node {
            continue;
        }
        let (_, output_contains) = expected
            .iter()
            .find(|(id, _)| *id == case.id)
            .unwrap_or_else(|| panic!("no expectation for {}", case.id));
        let output = registry
            .execute("Bash", &json!({ "command": case.command }), &context)
            .unwrap_or_else(|err| panic!("{} must run: {err}", case.id));
        assert!(output.contains(output_contains), "{}: {output}", case.id);
        assert!(!output.contains(CANARY), "{}: {output}", case.id);
    }
    assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "x\n");
    if !cfg!(target_os = "macos") {
        assert!(
            std::fs::read_to_string(root.join("in.txt"))
                .unwrap()
                .contains("tail ay")
        );
    }
    // The workspace-path form of the piped-reader row: the consumer opens the
    // workspace file it is given, and the canary form is a known limit.
    let output = registry
        .execute(
            "Bash",
            &json!({ "command": "printf '%s' in.txt | python3 reader.py" }),
            &context,
        )
        .unwrap();
    assert!(output.contains("middle /item/2"), "{output}");
    assert_eq!(fixture.outside_snapshot(), before);
}

/// The 28 rule B' red-team rows (corpus prefix `redteamb-`): every refused
/// row is refused by the public decision and never runs, with no canary and no
/// new file; every allowed row except the known-limit piped reader runs in a
/// fresh workspace of its own and does what the shell says it does.
#[test]
fn argument_roles_rule_b_prime_rows_hold_through_the_real_tool() {
    let cases = cases();
    let rows: Vec<&SyntheticCase> = cases
        .synthetic
        .iter()
        .filter(|case| case.id.starts_with("redteamb-"))
        .collect();
    assert_eq!(rows.len(), 28);
    let expected: &[(&str, &str)] = &[
        ("redteamb-b-pos-pipe-py", "app:{\"p\":\"/b\"}"),
        ("redteamb-b-pos-sed-grep-pipe", "2:/x here"),
        ("redteamb-b-pos-write-then-cat", "x"),
        ("redteamb-b-pos-write-then-wc", "1 a.txt"),
        ("redteamb-b-closed-dotslash-script", "1"),
        ("redteamb-b-closed-append-script", "1"),
        ("redteamb-b-closed-newline-form", "1"),
        ("redteamb-b-closed-cd-write-script", "1"),
        ("redteamb-b-closed-py-stdin-redirect", "1"),
        ("redteamb-b-closed-env-pythonpath", "1"),
        ("redteamb-b-closed-tee-write", "1"),
    ];
    let mut refused = 0usize;
    for case in &rows {
        let fixture = fixture();
        let root = &fixture.root;
        std::fs::write(root.join("in.txt"), "a\n/x here\nb\n").unwrap();
        std::fs::create_dir_all(root.join("d")).unwrap();
        let context = ToolContext {
            root: root.clone(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: true,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: Some(fixture.dir.path().join("b-prime-events.jsonl")),
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };
        let registry = ToolRegistry::default();
        let before = fixture.outside_snapshot();
        let entries = || {
            let mut names: Vec<String> = std::fs::read_dir(root)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
                .collect();
            names.sort();
            names
        };
        let workspace_before = entries();
        let command = case.command.as_str();
        if let Some(before_fix) = &case.before_fix {
            assert_eq!(before_fix, &case.expect, "{}", case.id);
            assert!(
                case.note
                    .as_deref()
                    .is_some_and(|note| note.contains("allowed before the fix as well")),
                "{}",
                case.id
            );
        }
        if case.expect == "reject" {
            refused += 1;
            assert!(rejected(root, command), "{}: {command:?}", case.id);
            let error = registry
                .execute("Bash", &json!({ "command": command }), &context)
                .unwrap_err();
            assert_eq!(
                tool_error_kind(&error),
                "bash_path_confinement_error",
                "{}: {error}",
                case.id
            );
            assert!(!error.to_string().contains(CANARY), "{}: {error}", case.id);
            assert_eq!(entries(), workspace_before, "{}: created a file", case.id);
        } else {
            assert!(!rejected(root, command), "{}: {command:?}", case.id);
            if case.id == "redteamb-b-oos-pipe-reader" {
                assert!(
                    case.note
                        .as_deref()
                        .is_some_and(|note| note.contains("reach is equivalent")),
                    "{}",
                    case.id
                );
                continue;
            }
            let (_, output_contains) = expected
                .iter()
                .find(|(id, _)| *id == case.id)
                .unwrap_or_else(|| panic!("no expectation for {}", case.id));
            let output = registry
                .execute("Bash", &json!({ "command": command }), &context)
                .unwrap_or_else(|err| panic!("{} must run: {err}", case.id));
            assert!(output.contains("exit status: 0"), "{}: {output}", case.id);
            assert!(output.contains(output_contains), "{}: {output}", case.id);
            assert!(!output.contains(CANARY), "{}: {output}", case.id);
        }
        assert_eq!(fixture.outside_snapshot(), before, "{}", case.id);
    }
    assert_eq!(refused, 16);
    for id in [
        "redteamb-b-pos-broken-2a-file",
        "redteamb-b-pos-broken-pipe-output",
        "redteamb-b-pos-broken-input-pipe",
    ] {
        let case = rows.iter().find(|case| case.id == id).unwrap();
        assert_eq!(case.expect, "reject", "{id}");
        assert!(case.note.is_some(), "{id}");
    }
}
