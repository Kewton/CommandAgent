//! Ordinary commands beside one class of the command check (a follow-up of
//! Issue #1662), and the counting of its refusals in runs with a fake model.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, SessionSnapshot, ToolCall};
use commandagent::tools::registry::ToolSpec;
use commandagent::tools::workspace_scope;
use serde_json::{Value, json};

/// `(command, online, offline, verify)` as the check answered them before the
/// words of a command were read: `N` not refused, `O` refused as offline, `S`
/// refused by another check, and whether the verify command check accepted it.
#[rustfmt::skip]
const ORDINARY: &[(&str, char, char, bool)] = &[
    ("env VAR=x program", 'N', 'N', true),
    ("env VAR=x cargo test", 'N', 'N', true),
    ("/usr/bin/env python3", 'N', 'N', true),
    ("/usr/bin/env python3 script.py", 'N', 'N', true),
    ("cat .env.example", 'N', 'N', true),
    ("MYENV=1 ./run", 'N', 'N', true),
    ("grep env notes.txt", 'N', 'N', true),
    ("env -u NODE_ENV npm install --no-audit", 'N', 'O', true),
    ("env -u NODE_ENV npm run build", 'N', 'N', true),
    ("env -i PATH=/bin sh run.sh", 'N', 'N', true),
    ("env -C sub make", 'N', 'N', true),
    ("env -- ls", 'N', 'N', true),
    ("env --help", 'N', 'N', true),
    ("env --version", 'N', 'N', true),
    ("env -S 'ls -a'", 'N', 'N', true),
    ("set -e", 'N', 'N', true),
    ("set -euo pipefail", 'N', 'N', true),
    ("set -x; make", 'N', 'N', false),
    ("set +e", 'N', 'N', true),
    ("set -o pipefail && make", 'N', 'N', false),
    ("set -- a b", 'N', 'N', true),
    ("export FOO=1", 'N', 'N', true),
    ("export FOO", 'N', 'N', true),
    ("export PATH=\"$PATH:/opt/x\"", 'N', 'N', true),
    ("export -n FOO", 'N', 'N', true),
    ("export -f fn", 'N', 'N', true),
    ("declare -i n=0", 'N', 'N', true),
    ("declare -a arr=(1 2)", 'N', 'N', true),
    ("declare -A map", 'N', 'N', true),
    ("declare -f", 'N', 'N', true),
    ("declare -F", 'N', 'N', true),
    ("declare -p NAME", 'N', 'N', true),
    ("typeset -i n", 'N', 'N', true),
    ("readonly X=1", 'N', 'N', true),
    ("compgen -c", 'N', 'N', true),
    ("compgen -f", 'N', 'N', true),
    ("compgen -A function", 'N', 'N', true),
    ("compgen -W \"a b\" -- a", 'N', 'N', true),
    ("echo \"${!arr[@]}\"", 'S', 'S', false),
    ("echo ${!arr[*]}", 'N', 'N', true),
    ("echo \"${!name}\"", 'S', 'S', false),
    ("echo '${!AB@}'", 'N', 'N', true),
    ("command -v env", 'N', 'N', true),
    ("which env", 'N', 'N', true),
    ("type set", 'N', 'N', true),
    ("echo env", 'N', 'N', true),
    ("echo \"env\"", 'N', 'N', true),
    ("echo 'set'", 'N', 'N', true),
    ("printf '%s\\n' env set", 'N', 'N', true),
    ("git remote set-url origin x", 'N', 'N', true),
    ("npm config set fund false", 'N', 'N', true),
    ("go env", 'N', 'N', true),
    ("conda env list", 'N', 'N', true),
    ("docker run --env A=1 img true", 'N', 'N', true),
    ("ls env", 'N', 'N', true),
    ("cd env && ls", 'N', 'N', false),
    ("./env/bin/python -m pytest", 'N', 'N', true),
    ("source env/bin/activate", 'N', 'N', true),
    ("python -m venv env", 'N', 'N', true),
    ("python3 -c 'print(1)\nset'", 'N', 'N', true),
    ("cat environment.yml", 'N', 'N', true),
    ("grep -rn /proc/self/environ src", 'N', 'N', true),
    ("rg -e /proc/self/environ docs", 'N', 'N', true),
    ("echo /proc/self/environ", 'N', 'N', true),
    ("ls /proc/self/environ", 'N', 'N', true),
    ("test -r /proc/self/environ", 'N', 'N', true),
    ("cat /proc/self/status", 'N', 'N', true),
    ("case $1 in set) echo a;; env) echo b;; esac", 'N', 'N', false),
    ("set() { :; }", 'N', 'N', false),
    ("arr=(env set)", 'N', 'N', true),
    ("for x in env set; do echo \"$x\"; done", 'N', 'N', false),
    ("cat > f <<'EOF'\nenv\nset\nexport\nEOF", 'N', 'N', false),
    ("cat <<EOF > f\ndeclare\nEOF", 'N', 'N', false),
    ("ls # env", 'N', 'N', true),
    ("# set\nls", 'N', 'N', true),
    ("echo $((1 + 2))", 'N', 'N', false),
    ("x=$(command -v env) && echo \"$x\"", 'N', 'N', false),
    ("bash -c 'set -e; make'", 'N', 'N', true),
    ("sh run.sh env", 'N', 'N', true),
    ("bash script.sh -c env", 'N', 'N', true),
    ("declare -x NAME=value", 'N', 'N', true),
    ("declare -A m", 'N', 'N', true),
    ("declare -i n", 'N', 'N', true),
    ("export NAME=value", 'N', 'N', true),
    ("env -i program", 'N', 'N', true),
    ("env -u NAME program", 'N', 'N', true),
    ("echo 'env'", 'N', 'N', true),
    ("grep 'declare' f", 'N', 'N', true),
    ("cat > f <<'EOF'\ndeclare\ncompgen -v\nEOF", 'N', 'N', false),
    ("python3 -c 'import os; print(os.environ.get(\"HOME\"))'", 'N', 'N', true),
    ("set -e\nmake", 'N', 'N', true),
    ("grep -q 'export' Makefile", 'N', 'N', true),
    ("git commit -m 'env'", 'N', 'N', true),
    ("test -n \"$NAME\" && echo set", 'N', 'N', false),
    ("set -e; cargo test", 'N', 'N', false),
    ("npm run env", 'N', 'N', true),
    ("mode=get\n[[ $mode =~ ^(get|set)$ ]] && echo ok", 'N', 'N', false),
    ("mode=get; [[ $mode =~ ^(get|set)$ ]]", 'N', 'N', false),
    ("if [[ $m =~ ^(set|export|declare|env)$ ]]; then echo y; fi", 'N', 'N', false),
    ("[[ $m == set || $m == export ]] && echo y", 'N', 'N', false),
    ("[[ -n $m && ( $m == a || set == $m ) ]]", 'N', 'N', false),
    ("[[ $m == @(set|get) ]]", 'N', 'N', false),
    ("while [[ $x =~ (a|set) ]]; do break; done", 'N', 'N', false),
    ("! [[ $m =~ (x|set) ]]", 'N', 'N', false),
    ("time [[ $m =~ (x|set) ]]", 'N', 'N', false),
    ("[[ $a < set ]] && echo", 'N', 'N', false),
    ("case \"$mode\" in set) : ;; get) : ;; esac", 'N', 'N', false),
    ("mode=get\ncase \"$mode\" in\n  set) : ;;\n  get) : ;;\nesac", 'N', 'N', false),
    ("case \"$mode\" in\n  set)\n    echo s\n    ;;\n  export)\n    echo e\n    ;;\nesac", 'N', 'N', false),
    ("case $m in set|export) echo ;; *) echo ;; esac", 'N', 'N', false),
    ("case $m in\n  # one\n  a) echo ;;\n  set) echo ;;\nesac", 'N', 'N', false),
    ("case $m in (a) echo ;; (set) echo ;; esac", 'N', 'N', false),
    ("case $m in a) echo ;& set) echo ;;& export) echo ;; esac", 'N', 'N', false),
    ("case set in set) echo ;; esac", 'N', 'N', false),
    ("case $m in a) case $n in set) echo ;; esac ;; export) echo ;; esac", 'N', 'N', false),
    ("case $m in a) if true; then echo; fi ;; set) echo ;; esac", 'N', 'N', false),
    ("case $m in a) ;; set) ;; esac", 'N', 'N', false),
    ("x=$(case $m in a) echo 1 ;; set) echo 2 ;; esac)", 'N', 'N', false),
    ("f() {\n  case \"$1\" in\n    set) shift ;;\n    get) shift ;;\n  esac\n}\nf set", 'N', 'N', false),
    ("case $m in\n  a) echo \"x)\" ;;\n  set) echo ;;\nesac", 'N', 'N', false),
    ("case $m\nin\n  a) echo ;;\n  set) echo ;;\nesac", 'N', 'N', false),
    ("case $m in a) echo;; esac; case $n in set) echo;; esac", 'N', 'N', false),
    ("for o in set get; do case $o in set) : ;; get) : ;; esac; done", 'N', 'N', false),
    ("set() { echo; }\nset a", 'N', 'N', false),
    ("function set { echo; }", 'N', 'N', false),
    ("function export() { echo; }", 'N', 'N', false),
    ("declare_all() { echo; }; declare_all", 'N', 'N', false),
    ("f() { local set=1; echo \"$set\"; }; f", 'N', 'N', false),
    ("arr=(set export declare)", 'N', 'N', true),
    ("arr=(set)", 'N', 'N', true),
    ("arr+=(env)", 'N', 'N', true),
    ("declare -a arr=(set env)", 'N', 'N', true),
    ("local -a a=(set)", 'N', 'N', true),
    ("opts=( # the (set) of options\n  -v\n)\necho", 'N', 'N', true),
    ("cat <<EOF\nset\nexport\ndeclare\nenv\nEOF", 'N', 'N', false),
    ("cat > f.sh <<'EOF'\nset\nenv\ncompgen -v\nEOF", 'N', 'N', false),
    ("cat <<-EOF\n\tset\n\tEOF\necho done", 'N', 'N', false),
    ("x=$(cat <<EOF\nset\nEOF\n)", 'N', 'N', false),
    ("body=$(cat <<EOF\n1) first\nenv\nEOF\n)\necho \"$body\"", 'N', 'N', false),
    ("x=$(cat <<EOF\ncase a) b\nset\nEOF\n); echo", 'N', 'N', false),
    ("x=$(\n  # step 1) prepare\n  echo a\n)", 'N', 'N', false),
    ("x=$(\n  # don't\n  echo a\n)\ncase $x in set) : ;; esac", 'N', 'N', false),
    ("python3 - <<EOF\nif x:\n    set = 1\nenv\nEOF", 'N', 'N', false),
    ("echo \"use (set) here\"", 'N', 'N', true),
    ("echo 'a | set'", 'N', 'N', true),
    ("grep -E \"(get|set)\" f", 'N', 'N', true),
    ("sed -n \"/^set$/p\" f", 'N', 'N', true),
    ("awk '/set|export/{print}' f", 'N', 'N', true),
    ("echo a \\\n  set", 'N', 'N', false),
    ("echo $((set + 1))", 'N', 'N', false),
    ("((set++))", 'N', 'N', true),
    ("echo ${x//set/env}", 'N', 'N', true),
    ("echo ${x:-set}", 'N', 'N', true),
    ("select o in set get; do break; done", 'N', 'N', false),
    ("for ((set=0; set<2; set++)); do :; done", 'N', 'N', false),
    ("[ \"$m\" = set ] && echo", 'N', 'N', false),
    ("test \"$m\" = set || echo", 'N', 'N', false),
    ("if [ -z \"$m\" ]; then m=set; fi", 'N', 'N', false),
    ("read -r set env <<< \"a b\"", 'N', 'N', false),
    ("printf \"%s\\n\" set export env", 'N', 'N', true),
    ("echo x > set", 'N', 'N', false),
    ("mv set export", 'N', 'N', true),
    ("coproc set_name { cat; }", 'N', 'N', false),
    ("echo {set,get}", 'N', 'N', true),
    ("ls *(set)", 'N', 'N', true),
    ("echo a;# ;set", 'N', 'N', false),
];

/// The texts are only judged here; nothing runs them.
#[test]
fn ordinary_commands_answer_as_before() {
    let answer = |command: &str, offline: bool| match commandagent::tools::bash::blocked_reason(
        command, offline,
    )
    .as_deref()
    {
        None => 'N',
        Some(commandagent::tools::bash::STRUCTURAL_BLOCKED_MESSAGE) => 'C',
        Some(commandagent::tools::bash::OFFLINE_BLOCKED_MESSAGE) => 'O',
        Some(_) => 'S',
    };
    let changed: Vec<String> = ORDINARY
        .iter()
        .filter_map(|&(command, online, offline, verify)| {
            let now = commandagent::planner::verify::normalize_verify_command(command).is_ok();
            let found = (answer(command, false), answer(command, true), now);
            (found != (online, offline, verify)).then(|| format!("{command:?}: {found:?}"))
        })
        .collect();
    assert!(changed.is_empty(), "{changed:#?}");
}

/// Long texts of openings are judged too. Reading one again for each opening
/// would not end in the time of a test run. The ones that nest are beyond the
/// limit and are refused; commit 684309f4 refused none of these.
#[test]
fn long_nested_texts_are_judged() {
    let refused = Some(commandagent::tools::bash::STRUCTURAL_BLOCKED_MESSAGE);
    for (opening, expected) in [
        ("(", refused),
        ("$(", refused),
        ("((", refused),
        ("$((", refused),
        ("${", refused),
        ("`", None),
    ] {
        let command = opening.repeat(100_000);
        assert_eq!(
            commandagent::tools::bash::blocked_reason(&command, false).as_deref(),
            expected,
            "{opening:?}"
        );
    }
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

fn fake_config(root: &Path, events: &Path, calls: usize) -> Config {
    Config {
        workspace_root: root.to_path_buf(),
        state_dir: root.join("state"),
        eval_events_path: Some(events.to_path_buf()),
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
        max_iterations: calls + 3,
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

struct Run {
    result: Result<(), String>,
    /// The `error_kind` of every refused Bash call, in order.
    refused: Vec<String>,
    _temp: tempfile::TempDir,
    root: PathBuf,
}

/// One Bash call per command and then an answer, in a workspace that holds
/// `build` and `keep`.
fn run(container: bool, commands: &[&str]) -> Run {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/scratch/command-check-class");
    std::fs::create_dir_all(&base).unwrap();
    let temp = tempfile::tempdir_in(&base).unwrap();
    let base = temp.path().canonicalize().unwrap();
    let [root, home] = ["workspace", "home"].map(|name| base.join(name));
    for folder in [root.join("build"), root.join("keep"), home.join("state")] {
        std::fs::create_dir_all(folder).unwrap();
    }
    let events = base.join("events.jsonl");
    let _scope = workspace_scope::install_for_test(
        container,
        &root,
        &home,
        &home.join("state"),
        None,
        &base.join("spill"),
    );
    let mut replies: Vec<AssistantReply> = commands
        .iter()
        .map(|command| AssistantReply {
            content: String::new(),
            tool_calls: vec![ToolCall::new("Bash", json!({ "command": command }))],
            prompt_tokens: None,
            completion_tokens: None,
        })
        .collect();
    replies.push(AssistantReply::text("done"));
    let mut client = FakeModel {
        replies: Arc::new(Mutex::new(replies)),
    };
    let result = commandagent::minimal_loop::loop_run::run_session_with_outcome_with_ui(
        &mut client,
        &mut SessionSnapshot::new(),
        "look around.",
        &[],
        &fake_config(&root, &events, commands.len()),
        &commandagent::tui::NOOP_UI,
    )
    .map(|_| ())
    .map_err(|error| error.to_string());
    let refused = std::fs::read_to_string(&events)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|event| event["event"] == "tool_validation_error" && event["name"] == "Bash")
        .filter_map(|event| event["error_kind"].as_str().map(str::to_string))
        .collect();
    Run {
        result,
        refused,
        _temp: temp,
        root,
    }
}

const LISTING: &str = "environment_listing";
const DANGEROUS: &str = "dangerous_command";

/// Added forms stand between two calls of the other class. Were one of them
/// counted with those, the third refusal would end the run.
#[test]
fn added_forms_do_not_count_toward_the_limit_of_three() {
    for container in [false, true] {
        let run = run(
            container,
            &[
                "set",
                "export -p",
                "echo one",
                "sudo ls",
                "env|sort",
                "echo two",
                "sudo ls keep",
                "declare -x",
                "compgen -e",
                "echo three",
            ],
        );
        assert_eq!(run.result, Ok(()), "container={container}");
        assert_eq!(
            run.refused,
            [
                LISTING, LISTING, DANGEROUS, LISTING, DANGEROUS, LISTING, LISTING
            ],
            "container={container}"
        );
    }
}

/// Three in a row still end the run, as for the fixed texts of the class.
#[test]
fn three_added_forms_in_a_row_end_the_run() {
    for container in [false, true] {
        let run = run(container, &["set", "export -p", "declare -x", "echo no"]);
        let error = run.result.unwrap_err();
        assert!(error.contains(LISTING), "{error}");
        assert_eq!(run.refused, [LISTING; 3], "container={container}");
    }
}

/// Under the container scope a plain `rm -rf` call runs, and an added form
/// beside it is still refused. With the text of the `rm` call in it, the
/// command keeps the class that counts toward three, as with the fixed texts.
#[test]
fn a_relaxed_removal_does_not_carry_an_added_form() {
    let run = run(
        true,
        &[
            "rm -rf ./build",
            "rm -rf ./keep && set",
            "ls keep && set",
            "echo one",
            "rm -rf ./keep; export -p",
            "echo two",
            "rm -rf ./keep && compgen -A variable",
            "echo never",
        ],
    );
    let error = run.result.unwrap_err();
    assert!(error.contains(DANGEROUS), "{error}");
    assert_eq!(run.refused, [DANGEROUS, LISTING, DANGEROUS, DANGEROUS]);
    assert!(!run.root.join("build").exists());
    assert!(run.root.join("keep").exists());
}
