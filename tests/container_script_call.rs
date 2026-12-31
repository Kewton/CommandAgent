//! Issue #1660: `[cd DIR &&] bash|sh FILE [ARGS]` under the container scope.
//!
//! The table holds what the scope and the Bash checks say about each form,
//! beside the direct call `./FILE` of the same form. Nothing in it is run.

use std::path::{Path, PathBuf};
use std::process::Command;

use commandagent::tools::workspace_scope::{self, ScopeGuard};
use tempfile::TempDir;

fn scratch_tempdir() -> TempDir {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/scratch/container-script-call");
    std::fs::create_dir_all(&base).unwrap();
    tempfile::Builder::new()
        .prefix("call-")
        .tempdir_in(&base)
        .unwrap()
}

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    home: PathBuf,
    outside: PathBuf,
    _scope: ScopeGuard,
}

impl Fixture {
    /// The text of a row with its places filled in.
    fn fill(&self, form: &str) -> String {
        form.replace("{ws}", &self.root.to_string_lossy())
            .replace("{home}", &self.home.to_string_lossy())
            .replace("{out}", &self.outside.to_string_lossy())
    }
}

fn fixture() -> Fixture {
    let temp = scratch_tempdir();
    let base = temp.path().canonicalize().unwrap();
    let root = base.join("workspace");
    let home = base.join("home");
    let outside = base.join("outside");
    let state = home.join(".local/state/commandagent");
    for folder in [
        root.join("ssl"),
        root.join("tools"),
        root.join("folder.sh"),
        root.join(".commandagent"),
        home.join(".ssh"),
        state.clone(),
        outside.clone(),
    ] {
        std::fs::create_dir_all(folder).unwrap();
    }
    for script in [
        "gen.sh",
        "ssl/gen.sh",
        "tools/check.sh",
        ".commandagent/x.sh",
    ] {
        std::fs::write(root.join(script), "echo ran\n").unwrap();
    }
    // No script of this fixture has the execute bit.
    std::fs::write(outside.join("out.sh"), "echo outside\n").unwrap();
    std::fs::write(root.join("a.txt"), "notes\n").unwrap();
    std::fs::write(root.join(".env"), "KEY=fake\n").unwrap();
    for (target, link) in [
        (root.join("gen.sh"), "link-in.sh"),
        (outside.join("out.sh"), "link-out.sh"),
        (root.join(".commandagent/x.sh"), "link-record.sh"),
        (root.join("ssl"), "dirlink"),
        (outside.clone(), "dirlink-out"),
    ] {
        std::os::unix::fs::symlink(target, root.join(link)).unwrap();
    }
    let made = Command::new("mkfifo")
        .args([root.join("fifo.sh"), root.join("ssl/fifo.sh")])
        .status()
        .unwrap();
    assert!(made.success());
    let scope =
        workspace_scope::install_for_test(true, &root, &home, &state, None, &base.join("spill"));
    Fixture {
        _temp: temp,
        root,
        home,
        outside,
        _scope: scope,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Relaxed,
    NotRelaxed,
    Refused,
}
use Outcome::{NotRelaxed, Refused, Relaxed};

/// Relaxed, refused by the scope or by the ordinary checks, or run with the
/// ordinary confinement.
fn outcome(root: &Path, command: &str) -> Outcome {
    let answer = workspace_scope::bash_answer_for_test(command, root, &[], true);
    match answer.as_str() {
        "relaxed" => Relaxed,
        "not relaxed" => {
            let refused = commandagent::tools::bash::blocked_reason(command, false).is_some()
                || commandagent::tools::bash::path_confinement_rejection(command, root).is_some();
            if refused { Refused } else { NotRelaxed }
        }
        _ => Refused,
    }
}

/// `{sh}` stands for `bash` and for `sh`; the second text is the same form of
/// the direct call, or empty where there is none.
type Row = (&'static str, &'static str, Outcome, Outcome);

/// The relaxed form. Only the answers of these rows may change.
const RELAXED_FORM: &[Row] = &[
    ("{sh} gen.sh", "./gen.sh", Relaxed, Relaxed),
    ("{sh} ssl/gen.sh", "./ssl/gen.sh", Relaxed, Relaxed),
    ("{sh} {ws}/ssl/gen.sh", "{ws}/ssl/gen.sh", Relaxed, Relaxed),
    ("{sh} tools/check.sh", "./tools/check.sh", Relaxed, Relaxed),
    ("{sh} ./gen.sh", "./gen.sh", Relaxed, Relaxed),
    ("{sh} link-in.sh", "./link-in.sh", Relaxed, Relaxed),
    (
        "{sh} gen.sh a b=c --flag",
        "./gen.sh a b=c --flag",
        Relaxed,
        Relaxed,
    ),
    (
        "{sh} ssl/gen.sh -c x",
        "./ssl/gen.sh -c x",
        Relaxed,
        Relaxed,
    ),
    ("{sh} gen.sh\n", "./gen.sh\n", Relaxed, Relaxed),
    (
        "cd ssl && {sh} gen.sh",
        "cd ssl && ./gen.sh",
        Relaxed,
        Relaxed,
    ),
    (
        "cd {ws} && {sh} ssl/gen.sh",
        "cd {ws} && ./ssl/gen.sh",
        Relaxed,
        Relaxed,
    ),
    (
        "cd {ws}/ssl && {sh} gen.sh",
        "cd {ws}/ssl && ./gen.sh",
        Relaxed,
        Relaxed,
    ),
    (
        "{sh} gen.sh > out.txt",
        "./gen.sh > out.txt",
        Relaxed,
        Relaxed,
    ),
    (
        "{sh} gen.sh >> out.txt",
        "./gen.sh >> out.txt",
        Relaxed,
        Relaxed,
    ),
    (
        "{sh} gen.sh 2> err.txt",
        "./gen.sh 2> err.txt",
        Relaxed,
        Relaxed,
    ),
    (
        "{sh} gen.sh > out.txt 2>&1",
        "./gen.sh > out.txt 2>&1",
        Relaxed,
        Relaxed,
    ),
    (
        "{sh} gen.sh > {out}/log",
        "./gen.sh > {out}/log",
        Relaxed,
        Relaxed,
    ),
    (
        "{sh} gen.sh | tail -n 5",
        "./gen.sh | tail -n 5",
        Relaxed,
        Relaxed,
    ),
    (
        "{sh} gen.sh | tee out.txt",
        "./gen.sh | tee out.txt",
        Relaxed,
        Relaxed,
    ),
    (
        "{sh} ssl/gen.sh 2>&1 | grep x | head",
        "./ssl/gen.sh 2>&1 | grep x | head",
        Relaxed,
        Relaxed,
    ),
];

/// Readers of the pipe that can write a file by themselves. They start with the
/// shell, so they can replace FILE before it is opened; `./FILE` has the same.
const WRITING_READERS: &[Row] = &[
    (
        "{sh} gen.sh | cat > copy.sh",
        "./gen.sh | cat > copy.sh",
        Relaxed,
        Relaxed,
    ),
    (
        "{sh} gen.sh | tee gen.sh",
        "./gen.sh | tee gen.sh",
        Relaxed,
        Relaxed,
    ),
    (
        "{sh} gen.sh | tar -x",
        "./gen.sh | tar -x",
        Relaxed,
        Relaxed,
    ),
    (
        "{sh} gen.sh | tar -xf - -C ssl",
        "./gen.sh | tar -xf - -C ssl",
        Relaxed,
        Relaxed,
    ),
    (
        "{sh} gen.sh | sed -i s/a/b/ gen.sh",
        "./gen.sh | sed -i s/a/b/ gen.sh",
        Relaxed,
        Relaxed,
    ),
    (
        "{sh} gen.sh | sed -n 'w gen.sh'",
        "./gen.sh | sed -n 'w gen.sh'",
        NotRelaxed,
        NotRelaxed,
    ),
    (
        "{sh} gen.sh | awk '{print > \"gen.sh\"}'",
        "./gen.sh | awk '{print > \"gen.sh\"}'",
        Relaxed,
        Relaxed,
    ),
    (
        "{sh} gen.sh | sort -o gen.sh",
        "./gen.sh | sort -o gen.sh",
        NotRelaxed,
        NotRelaxed,
    ),
    (
        "{sh} gen.sh | uniq - gen.sh",
        "./gen.sh | uniq - gen.sh",
        Relaxed,
        Relaxed,
    ),
    (
        "{sh} gen.sh | gzip -f a.txt",
        "./gen.sh | gzip -f a.txt",
        Relaxed,
        Relaxed,
    ),
    (
        "{sh} gen.sh | gunzip -f a.txt.gz",
        "./gen.sh | gunzip -f a.txt.gz",
        Relaxed,
        Relaxed,
    ),
    (
        "{sh} gen.sh | xz -f a.txt",
        "./gen.sh | xz -f a.txt",
        NotRelaxed,
        NotRelaxed,
    ),
    (
        "{sh} gen.sh | base64 -o gen.sh",
        "./gen.sh | base64 -o gen.sh",
        Relaxed,
        Relaxed,
    ),
    (
        "{sh} gen.sh | xxd -r - gen.sh",
        "./gen.sh | xxd -r - gen.sh",
        Relaxed,
        Relaxed,
    ),
    (
        "{sh} gen.sh | gpg -o gen.sh -d",
        "./gen.sh | gpg -o gen.sh -d",
        NotRelaxed,
        NotRelaxed,
    ),
    (
        "{sh} gen.sh | less -o gen.sh",
        "./gen.sh | less -o gen.sh",
        Relaxed,
        Relaxed,
    ),
];

/// Forms that stay as they are.
const NOT_RELAXED: &[Row] = &[
    // Options, no operand, and input.
    ("{sh} -c 'echo x'", "", NotRelaxed, Relaxed),
    ("{sh} -c 'cat ssl/gen.sh'", "", NotRelaxed, Relaxed),
    ("{sh} -s", "", NotRelaxed, Relaxed),
    ("{sh} -e gen.sh", "", NotRelaxed, Relaxed),
    ("{sh} +O extglob gen.sh", "", NotRelaxed, Relaxed),
    ("{sh} +o noglob gen.sh", "", NotRelaxed, Relaxed),
    ("{sh} +o noglob /tmp/out.sh", "", NotRelaxed, Relaxed),
    ("{sh} --rcfile x gen.sh", "", NotRelaxed, Relaxed),
    ("{sh} -- gen.sh", "", NotRelaxed, Relaxed),
    ("{sh}", "", NotRelaxed, Relaxed),
    ("{sh} < gen.sh", "", NotRelaxed, Relaxed),
    (
        "{sh} gen.sh < a.txt",
        "./gen.sh < a.txt",
        NotRelaxed,
        NotRelaxed,
    ),
    ("echo x | {sh}", "", NotRelaxed, Relaxed),
    (
        "echo x | {sh} gen.sh",
        "echo x | ./gen.sh",
        NotRelaxed,
        NotRelaxed,
    ),
    // Words that are not literal.
    ("{sh} \"$f\"", "", Refused, Relaxed),
    ("{sh} $f", "", Refused, Relaxed),
    ("{sh} *.sh", "", Refused, Relaxed),
    ("{sh} gen.s?", "", NotRelaxed, Relaxed),
    ("{sh} $(echo gen.sh)", "", Refused, Relaxed),
    ("{sh} `echo gen.sh`", "", Refused, Relaxed),
    ("{sh} ~/x.sh", "", Refused, Relaxed),
    (
        "{sh} gen.sh \"a b\"",
        "./gen.sh \"a b\"",
        NotRelaxed,
        NotRelaxed,
    ),
    ("{sh} gen.sh $HOME", "./gen.sh $HOME", Refused, Refused),
    ("{sh} gen.sh *", "./gen.sh *", Refused, Refused),
    // `..` and links as folders.
    ("{sh} ../x.sh", "", Refused, Relaxed),
    ("{sh} ssl/../gen.sh", "", Refused, Relaxed),
    ("cd .. && {sh} gen.sh", "", Refused, Relaxed),
    ("cd ssl/.. && {sh} gen.sh", "", Refused, Relaxed),
    ("cd dirlink && {sh} gen.sh", "", NotRelaxed, Relaxed),
    ("cd dirlink-out && {sh} out.sh", "", Refused, Relaxed),
    // Folders and the way to them.
    ("cd /tmp && {sh} gen.sh", "", Refused, Relaxed),
    ("cd $D && {sh} gen.sh", "", Refused, Relaxed),
    ("cd -P ssl && {sh} gen.sh", "", NotRelaxed, Relaxed),
    ("cd nowhere && {sh} gen.sh", "", NotRelaxed, Relaxed),
    (
        "cd ssl; {sh} gen.sh",
        "cd ssl; ./gen.sh",
        NotRelaxed,
        Relaxed,
    ),
    (
        "cd ssl\n{sh} gen.sh",
        "cd ssl\n./gen.sh",
        NotRelaxed,
        Relaxed,
    ),
    (
        "cd ssl || {sh} gen.sh",
        "cd ssl || ./gen.sh",
        NotRelaxed,
        Relaxed,
    ),
    ("cd ssl && cd . && {sh} gen.sh", "", NotRelaxed, Relaxed),
    ("cd && {sh} gen.sh", "", Refused, Relaxed),
    ("cd - && {sh} gen.sh", "", Refused, Relaxed),
    // Commands after the script, and before it.
    (
        "{sh} gen.sh && echo x",
        "./gen.sh && echo x",
        NotRelaxed,
        Relaxed,
    ),
    (
        "cd ssl && {sh} gen.sh && echo x",
        "cd ssl && ./gen.sh && echo x",
        NotRelaxed,
        Relaxed,
    ),
    (
        "{sh} gen.sh; echo x",
        "./gen.sh; echo x",
        NotRelaxed,
        Relaxed,
    ),
    ("{sh} gen.sh;", "./gen.sh;", NotRelaxed, Relaxed),
    (
        "{sh} gen.sh || echo x",
        "./gen.sh || echo x",
        NotRelaxed,
        Relaxed,
    ),
    ("{sh} gen.sh &", "./gen.sh &", NotRelaxed, NotRelaxed),
    ("{sh} gen.sh | sh", "", NotRelaxed, Relaxed),
    (
        "{sh} gen.sh | python3 x",
        "./gen.sh | python3 x",
        NotRelaxed,
        NotRelaxed,
    ),
    (
        "echo x && {sh} gen.sh",
        "echo x && ./gen.sh",
        NotRelaxed,
        Relaxed,
    ),
    (
        "tar -xf a.tar && {sh} gen.sh",
        "tar -xf a.tar && ./gen.sh",
        NotRelaxed,
        Relaxed,
    ),
    ("echo x > gen.sh && {sh} gen.sh", "", NotRelaxed, Relaxed),
    ("({sh} gen.sh)", "(./gen.sh)", NotRelaxed, NotRelaxed),
    // Nothing to run.
    ("{sh} missing.sh", "./missing.sh", NotRelaxed, Relaxed),
    ("{sh} folder.sh", "./folder.sh", NotRelaxed, Relaxed),
    ("{sh} fifo.sh", "./fifo.sh", NotRelaxed, Relaxed),
    ("{sh} ./fifo.sh", "./fifo.sh", Refused, Relaxed),
    ("{sh} ssl/fifo.sh", "./ssl/fifo.sh", Refused, Relaxed),
    (
        "cd ssl && {sh} fifo.sh",
        "cd ssl && ./fifo.sh",
        NotRelaxed,
        Relaxed,
    ),
    (
        "cd {ws} && {sh} ssl/fifo.sh",
        "cd {ws} && ./ssl/fifo.sh",
        Refused,
        Relaxed,
    ),
    // A shell name as an argument, and a command in a substitution.
    ("{sh} gen.sh sh", "./gen.sh sh", NotRelaxed, Refused),
    (
        "{sh} gen.sh | grep $(cat a.txt)",
        "./gen.sh | grep $(cat a.txt)",
        Refused,
        Refused,
    ),
    // Another spelling of the word.
    ("\"{sh}\" gen.sh", "", NotRelaxed, Relaxed),
    ("\\{sh} gen.sh", "", NotRelaxed, Relaxed),
    ("./{sh} gen.sh", "", Refused, Relaxed),
    ("/bin/{sh} gen.sh", "", NotRelaxed, Relaxed),
    ("env {sh} gen.sh", "", NotRelaxed, Relaxed),
    ("A=b {sh} gen.sh", "", NotRelaxed, Relaxed),
    ("timeout 60 {sh} gen.sh", "", NotRelaxed, Relaxed),
    ("nohup {sh} gen.sh", "", NotRelaxed, Relaxed),
    ("dash gen.sh", "", NotRelaxed, Relaxed),
    ("source gen.sh", "", NotRelaxed, Relaxed),
    (". gen.sh", "", NotRelaxed, Relaxed),
];

/// Protected places, and links that lead out of the workspace.
const REFUSED: &[Row] = &[
    ("{sh} link-out.sh", "./link-out.sh", Refused, Relaxed),
    ("{sh} ./link-out.sh", "./link-out.sh", Refused, Relaxed),
    (
        "{sh} dirlink-out/out.sh",
        "./dirlink-out/out.sh",
        Refused,
        Relaxed,
    ),
    (
        "{sh} .commandagent/x.sh",
        "./.commandagent/x.sh",
        Refused,
        Refused,
    ),
    ("{sh} link-record.sh", "./link-record.sh", Refused, Refused),
    (
        "cd .commandagent && {sh} x.sh",
        "cd .commandagent && ./x.sh",
        Refused,
        Refused,
    ),
    ("{sh} .env", "./.env", Refused, Refused),
    ("{sh} gen.sh .env", "./gen.sh .env", Refused, Refused),
    (
        "{sh} gen.sh --key=.env",
        "./gen.sh --key=.env",
        Refused,
        Refused,
    ),
    (
        "{sh} gen.sh {home}/.ssh/id_rsa",
        "./gen.sh {home}/.ssh/id_rsa",
        Refused,
        Refused,
    ),
    (
        "{sh} gen.sh > .commandagent/log",
        "./gen.sh > .commandagent/log",
        Refused,
        Refused,
    ),
];

/// Compare a whole table, so one run shows every row that differs.
#[test]
fn every_form_has_its_answer_beside_the_direct_call() {
    let fixture = fixture();
    let mut wrong = Vec::new();
    for (form, direct, expected, expected_direct) in
        [RELAXED_FORM, WRITING_READERS, NOT_RELAXED, REFUSED]
            .into_iter()
            .flatten()
    {
        let mut check = |form: &str, expected: Outcome| {
            let command = fixture.fill(form);
            let actual = outcome(&fixture.root, &command);
            if actual != expected {
                wrong.push(format!("{command:?}: {actual:?}, expected {expected:?}"));
            }
        };
        for shell in ["bash", "sh"] {
            check(&form.replace("{sh}", shell), *expected);
        }
        if !direct.is_empty() {
            check(direct, *expected_direct);
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// ---- appended after the first commit: tests that fail on the base ----

use std::sync::{Arc, Mutex};

use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, SessionSnapshot, ToolCall};
use commandagent::tools::os_sandbox::{self, SandboxAvailability, SandboxMode, SandboxPolicy};
use commandagent::tools::registry::ToolSpec;
use serde_json::json;

/// The OS sandbox state is process-wide, so tests that run commands take turns.
static RUN_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn run_lock() -> std::sync::MutexGuard<'static, ()> {
    RUN_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Clone)]
struct FakeModel {
    replies: Arc<Mutex<Vec<AssistantReply>>>,
}

impl ChatClient for FakeModel {
    fn label(&self) -> &str {
        "fake"
    }

    fn boxed_clone(&self) -> Box<dyn ChatClient> {
        Box::new(self.clone())
    }

    fn supports_native_tools(&self, _model: &str) -> bool {
        true
    }

    fn chat(
        &mut self,
        _model: &str,
        _messages: &[ConversationMessage],
        _tools: &[ToolSpec],
        _native_tools_enabled: bool,
    ) -> anyhow::Result<AssistantReply> {
        Ok(self.replies.lock().unwrap().remove(0))
    }
}

fn fake_config(root: &Path) -> Config {
    Config {
        workspace_root: root.to_path_buf(),
        state_dir: root.join("state"),
        eval_events_path: None,
        completion_contract_path: None,
        yes: true,
        offline: false,
        context_budget: 100_000,
        model: "m".to_string(),
        provider: Provider::Ollama,
        tool_protocol: None,
        openai_api: OpenAiApi::ChatCompletions,
        prompt_layout: PromptLayout::Stable,
        plan_preset: PlanPreset::None,
        intent_override: None,
        planner_model: "m".to_string(),
        planner_provider: Provider::Ollama,
        planner_think: Some(OllamaThink::False),
        classifier_model: "m".to_string(),
        classifier_provider: Provider::Ollama,
        openai_compatible: None,
        ollama_host: "http://127.0.0.1:9".to_string(),
        ollama_think: None,
        lm_studio_host: "http://127.0.0.1:9".to_string(),
        num_predict: 100,
        max_iterations: 6,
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
        profile: "generic".to_string(),
        profile_explicit: false,
        profile_inference: None,
        style: "default".to_string(),
        action: Action::Repl,
    }
}

/// The three commands of the Issue run in a session.
#[test]
fn a_session_runs_the_three_commands_of_the_issue() {
    let _turn = run_lock();
    let fixture = fixture();
    let root = &fixture.root;
    std::fs::write(root.join("ssl/gen.sh"), "echo gen >> ran.txt\n").unwrap();
    std::fs::write(root.join("tools/check.sh"), "echo check >> ran.txt\n").unwrap();
    let mut replies: Vec<AssistantReply> = [
        "bash ssl/gen.sh",
        "bash {ws}/ssl/gen.sh",
        "sh tools/check.sh",
    ]
    .iter()
    .map(|command| AssistantReply {
        content: String::new(),
        tool_calls: vec![ToolCall::new(
            "Bash",
            json!({"command": fixture.fill(command)}),
        )],
        prompt_tokens: None,
        completion_tokens: None,
    })
    .collect();
    replies.push(AssistantReply::text("done"));
    let mut client = FakeModel {
        replies: Arc::new(Mutex::new(replies)),
    };
    let outcome = commandagent::minimal_loop::loop_run::run_session_with_outcome_with_ui(
        &mut client,
        &mut SessionSnapshot::new(),
        "what do the scripts print?",
        &[],
        &fake_config(root),
        &commandagent::tui::NOOP_UI,
    );
    let ran = std::fs::read_to_string(root.join("ran.txt")).unwrap_or_default();
    let text = outcome.map(|outcome| outcome.final_text);
    assert_eq!(ran, "gen\ngen\ncheck\n", "{text:?}");
    assert_eq!(text.unwrap(), "done");
}

/// Write an executable in another process, so no descriptor stays open here.
fn executable(root: &Path, name: &str, body: &str) {
    let made = Command::new("sh")
        .args([
            "-c",
            "printf '#!/bin/sh\\n%s\\n' \"$2\" > \"$1\" && chmod 755 \"$1\"",
            "sh",
        ])
        .args([name, body])
        .current_dir(root)
        .status()
        .unwrap();
    assert!(made.success());
}

const ENV_CHILD: &str = "CONTAINER_SCRIPT_CALL_ENV_CHILD";

/// The test runs itself again with `BASH_ENV` and `ENV` in the environment.
#[test]
fn the_relaxed_form_sees_neither_bash_env_nor_env() {
    if std::env::var_os(ENV_CHILD).is_none() {
        let temp = scratch_tempdir();
        let startup = temp.path().canonicalize().unwrap().join("startup.sh");
        std::fs::write(&startup, "echo sourced\n").unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "the_relaxed_form_sees_neither_bash_env_nor_env",
                "--nocapture",
            ])
            .env(ENV_CHILD, "1")
            .env("BASH_ENV", &startup)
            .env("ENV", &startup)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&child.stdout);
        let errors = String::from_utf8_lossy(&child.stderr);
        assert!(child.status.success(), "{text}{errors}");
        assert!(text.contains("1 passed"), "{text}");
        return;
    }
    let fixture = fixture();
    let root = &fixture.root;
    executable(
        root,
        "env.sh",
        "echo \"BASH_ENV=${BASH_ENV:+set} ENV=${ENV:+set}\"",
    );
    let run = |command: &str| workspace_scope::bash_run_for_test(command, root).unwrap();
    let at_root = format!("cd {} && sh env.sh", root.display());
    for command in [
        "bash env.sh",
        "sh env.sh",
        "bash ./env.sh",
        at_root.as_str(),
    ] {
        let text = run(command);
        assert!(text.contains("BASH_ENV= ENV=\n"), "{command}: {text}");
        assert!(!text.contains("sourced"), "{command}: {text}");
    }
    // The child environment is a list of names, so the direct call and a shell
    // under the ordinary sandbox get neither one as well.
    for command in ["./env.sh", "sh -e env.sh"] {
        let text = run(command);
        assert!(text.contains("BASH_ENV= ENV=\n"), "{command}: {text}");
    }
}

/// The one difference from the direct call: the shell needs no execute bit.
#[test]
fn a_script_without_the_execute_bit_runs_only_through_the_shell() {
    let _turn = run_lock();
    let fixture = fixture();
    let run = |command: &str| workspace_scope::bash_run_for_test(command, &fixture.root).unwrap();
    for command in ["bash ssl/gen.sh", "sh ssl/gen.sh"] {
        let text = run(command);
        assert!(text.contains("outcome: Success"), "{command}: {text}");
    }
    let direct = run("./ssl/gen.sh");
    assert!(!direct.contains("outcome: Success"), "{direct}");
}

/// Writes and reads of the relaxed form end as those of the direct call.
#[test]
fn the_relaxed_form_has_the_sandbox_of_the_direct_call() {
    let _turn = run_lock();
    if let SandboxAvailability::Unavailable(reason) = os_sandbox::probe() {
        eprintln!("SKIP: sandbox backend unavailable: {reason}");
        return;
    }
    let fixture = fixture();
    let root = &fixture.root;
    std::fs::write(fixture.home.join(".ssh/id_rsa"), "canary-key\n").unwrap();
    let run_tmp = fixture.home.parent().unwrap().join("run-tmp");
    std::fs::create_dir_all(&run_tmp).unwrap();
    // The output names each place by its number: a line that names a record
    // does not reach the result.
    let body = fixture.fill(
        "n=0; for f in {out}/written.txt inside.txt .commandagent/record {home}/.ssh/new; do \
         n=$((n+1)); if (echo x > \"$f\") 2>/dev/null; then echo \"ok $n\"; else echo \"no $n\"; fi; \
         done; cat {home}/.ssh/id_rsa 2>/dev/null || echo unread",
    );
    executable(root, "probe.sh", &body);
    os_sandbox::install_for_test(
        SandboxMode::Auto,
        SandboxPolicy::with_home(root, &run_tmp, fixture.home.clone()),
        SandboxAvailability::Available,
    );
    let stdout = |command: &str| {
        let text = workspace_scope::bash_run_for_test(command, root).unwrap();
        let after = text.split_once("stdout:\n").expect("stdout").1;
        after.split("\nstderr:").next().unwrap().to_string()
    };
    let direct = stdout("./probe.sh");
    let calls = ["bash probe.sh", "sh probe.sh"].map(stdout);
    os_sandbox::reset_for_test();
    assert!(!direct.contains("canary-key"), "{direct}");
    assert_eq!(direct.lines().count(), 5, "{direct:?}");
    #[cfg(target_os = "macos")]
    assert!(direct.contains("no 3"), "{direct}");
    for call in calls {
        assert_eq!(call, direct);
    }
}
