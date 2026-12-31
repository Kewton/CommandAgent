use std::path::PathBuf;

use clap::{ArgAction, ArgGroup, Parser, ValueEnum};
use clap_complete::Shell;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ProviderArg {
    Ollama,
    LmStudio,
    Openai,
    Gemini,
    Anthropic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ToolProtocolArg {
    Native,
    Text,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OpenAiApiArg {
    ChatCompletions,
    Responses,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum FooterArg {
    On,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum StreamArg {
    On,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OllamaThinkArg {
    #[value(name = "true")]
    True,
    #[value(name = "false")]
    False,
    Low,
    Medium,
    High,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PromptLayoutArg {
    Stable,
    Legacy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum LangArg {
    En,
    Ja,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PlanPresetArg {
    Profile,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum IntentArg {
    Create,
    Fix,
    Investigate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RequestPatternArg {
    Off,
    Jev,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RunEventFilterArg {
    Phase,
    Tool,
    Provider,
}

impl RunEventFilterArg {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Phase => "phase",
            Self::Tool => "tool",
            Self::Provider => "provider",
        }
    }
}

fn parse_positive_usize(value: &str) -> Result<usize, String> {
    let parsed = value
        .parse::<usize>()
        .map_err(|error| format!("invalid positive integer `{value}`: {error}"))?;
    if parsed == 0 {
        return Err("value must be at least 1".to_string());
    }
    Ok(parsed)
}

#[derive(Debug, Clone, Parser)]
#[command(name = "commandagent")]
#[command(
    about = "Local-first coding agent for verified minimal-loop and structured-plan workflows: Pre-flight Approval, Run, Verification Status, and Admin Policy"
)]
#[command(version = crate::build_info::VERSION)]
#[command(group(
    ArgGroup::new("pack_direct_action")
        .args(["packs", "pack_verify", "pack_pin"])
        .multiple(false)
))]
#[command(group(
    ArgGroup::new("json_action")
        .args(["doctor", "extensions", "runs", "operator_check"])
        .multiple(false)
))]
pub struct Cli {
    #[arg(
        long,
        value_enum,
        help_heading = "Quick Start",
        help = "Select the executor provider."
    )]
    pub provider: Option<ProviderArg>,
    #[arg(
        long,
        add = clap_complete::ArgValueCompleter::new(crate::cli_completion::complete_model_ids),
        help_heading = "Quick Start",
        help = "Set the executor model ID."
    )]
    pub model: Option<String>,
    #[arg(
        long,
        add = clap_complete::ArgValueCompleter::new(crate::cli_completion::complete_preset_names),
        help_heading = "Quick Start",
        help = "Select a named `[preset.<name>]` assembled from configuration files."
    )]
    pub preset: Option<String>,
    #[arg(
        long,
        conflicts_with = "preset",
        help_heading = "Quick Start",
        help = "Ignore `default_preset` and the preset it names for this invocation. Conflicts with `--preset`."
    )]
    pub no_preset: bool,
    #[arg(
        long,
        action = ArgAction::SetTrue,
        conflicts_with_all = [
            "extensions", "packs", "pack_verify", "pack_pin", "workflow", "prompt",
            "plan_steps", "plan_run", "run_plan", "ultra_plan", "ultra_plan_run", "run_ultra_plan",
            "validate_plan", "setup_interaction_probe", "runs", "ux_demo", "model_probe", "doctor",
            "operator_check", "completions", "generate_man", "init_config", "validate_manifest",
            "init_profile", "json", "summary_json", "goal"
        ],
        help_heading = "Actions (use one)",
        help = "Run the interactive first-run setup wizard to detect a local provider or configure an API key, writing configuration without overwriting existing files."
    )]
    pub init: bool,
    #[arg(
        long,
        action = ArgAction::SetTrue,
        help_heading = "Actions (use one)",
        help = "Diagnose configuration files, provider readiness, interaction probes, and the local environment. Depending on the configured provider, reachability checks connect to that host (for example OpenAI /v1/models or Responses, Ollama, or LM Studio); a check is skipped when its API key is absent."
    )]
    pub doctor: bool,
    #[arg(
        long,
        help_heading = "Actions (use one)",
        help = "Execute one minimal-loop Run with this prompt instead of entering the TUI."
    )]
    pub prompt: Option<String>,
    #[arg(
        hide_short_help = true,
        long,
        action = ArgAction::SetTrue,
        conflicts_with_all = [
            "pack", "pack_hash", "packs", "pack_verify", "pack_pin", "profile", "intent",
            "workflow", "prompt", "plan_steps", "plan_run", "run_plan", "ultra_plan",
            "ultra_plan_run", "run_ultra_plan", "validate_plan", "setup_interaction_probe",
            "runs", "ux_demo", "model_probe", "doctor", "completions", "generate_man",
            "init_config", "validate_manifest", "init_profile", "goal"
        ],
        help_heading = "Actions (use one)",
        help = "Inspect profiles, overlays, packs, usability reasons, and the latest journal record under the extension root."
    )]
    pub extensions: bool,
    #[arg(
        hide_short_help = true,
        long,
        action = ArgAction::SetTrue,
        requires_all = ["profile", "intent"],
        conflicts_with_all = [
            "pack", "pack_hash", "workflow", "prompt", "plan_steps", "plan_run", "run_plan",
            "ultra_plan", "ultra_plan_run", "run_ultra_plan", "setup_interaction_probe", "runs",
            "ux_demo", "model_probe", "doctor", "completions", "generate_man"
        ],
        help_heading = "Actions (use one)",
        help = "List compatible admitted Pinned Rule Packs and conformant packs found under `--extension-root`, including each source. Requires `--profile` and `--intent`."
    )]
    pub packs: bool,
    #[arg(
        hide_short_help = true,
        long,
        value_name = "DIR",
        conflicts_with_all = [
            "pack", "pack_hash", "extension_root", "workflow", "prompt", "plan_steps", "plan_run",
            "run_plan", "ultra_plan", "ultra_plan_run", "run_ultra_plan", "setup_interaction_probe",
            "runs", "ux_demo", "model_probe", "doctor", "completions", "generate_man"
        ],
        help_heading = "Actions (use one)",
        help = "Run strict conformance for one pack directory and print the same JSON report as `pack_conformance`."
    )]
    pub pack_verify: Option<PathBuf>,
    #[arg(
        hide_short_help = true,
        long,
        value_name = "DIR",
        conflicts_with_all = [
            "pack", "pack_hash", "extension_root", "workflow", "prompt", "plan_steps", "plan_run",
            "run_plan", "ultra_plan", "ultra_plan_run", "run_ultra_plan", "setup_interaction_probe",
            "runs", "ux_demo", "model_probe", "doctor", "completions", "generate_man"
        ],
        help_heading = "Actions (use one)",
        help = "Create `pack.sha256` after green conformance, keep an identical pin unchanged, and reject a stale pin."
    )]
    pub pack_pin: Option<PathBuf>,
    #[arg(
        hide_short_help = true,
        long,
        conflicts_with = "intent",
        help_heading = "Actions (use one)",
        help = "Run a declarative workflow-circle definition. Mutually exclusive with `--intent`."
    )]
    pub workflow: Option<PathBuf>,
    #[arg(
        hide_short_help = true,
        long,
        action = ArgAction::SetTrue,
        help_heading = "Actions (use one)",
        help = "Generate and save a step plan for the trailing goal."
    )]
    pub plan_steps: bool,
    #[arg(
        hide_short_help = true,
        long,
        action = ArgAction::SetTrue,
        help_heading = "Actions (use one)",
        help = "Generate and run a step plan for the trailing goal."
    )]
    pub plan_run: bool,
    #[arg(
        hide_short_help = true,
        long,
        help_heading = "Actions (use one)",
        help = "Run an existing step-plan YAML file."
    )]
    pub run_plan: Option<PathBuf>,
    #[arg(
        hide_short_help = true,
        long,
        action = ArgAction::SetTrue,
        help_heading = "Actions (use one)",
        help = "Generate and save an UltraPlan for the trailing goal."
    )]
    pub ultra_plan: bool,
    #[arg(
        hide_short_help = true,
        long,
        action = ArgAction::SetTrue,
        help_heading = "Actions (use one)",
        help = "Generate and run an UltraPlan for the trailing goal."
    )]
    pub ultra_plan_run: bool,
    #[arg(
        hide_short_help = true,
        long,
        help_heading = "Actions (use one)",
        help = "Run an existing UltraPlan YAML file."
    )]
    pub run_ultra_plan: Option<PathBuf>,
    #[arg(
        hide_short_help = true,
        long,
        value_name = "PATH",
        conflicts_with_all = [
            "packs", "pack_verify", "pack_pin", "workflow", "prompt", "plan_steps", "plan_run",
            "run_plan", "ultra_plan", "ultra_plan_run", "run_ultra_plan",
            "setup_interaction_probe", "runs", "ux_demo", "model_probe", "doctor", "completions",
            "generate_man", "init_config", "validate_manifest", "init_profile", "goal"
        ],
        help_heading = "Actions (use one)",
        help = "Validate a step-plan or UltraPlan YAML file without executing it; errors include line and column numbers."
    )]
    pub validate_plan: Option<PathBuf>,
    #[arg(
        hide_short_help = true,
        long,
        action = ArgAction::SetTrue,
        help_heading = "Actions (use one)",
        help = "Install or validate the managed Playwright interaction probe."
    )]
    pub setup_interaction_probe: bool,
    #[arg(
        hide_short_help = true,
        long,
        value_name = "ID",
        num_args = 0..=1,
        conflicts_with_all = [
            "extensions", "completions", "generate_man", "init_config", "validate_manifest",
            "init_profile", "doctor"
        ],
        help_heading = "Actions (use one)",
        help = "List recent Runs, or show one Run by ID, without creating provider clients."
    )]
    pub runs: Option<Option<String>>,
    #[arg(
        hide_short_help = true,
        long,
        action = ArgAction::SetTrue,
        help_heading = "Actions (use one)",
        help = "Run the offline presentation UX demo."
    )]
    pub ux_demo: bool,
    #[arg(
        hide_short_help = true,
        long,
        action = ArgAction::SetTrue,
        help_heading = "Actions (use one)",
        help = "Run the bounded model behavior probe battery."
    )]
    pub model_probe: bool,
    #[arg(
        hide_short_help = true,
        long,
        action = ArgAction::SetTrue,
        conflicts_with_all = [
            "extensions", "packs", "pack_verify", "pack_pin", "workflow", "prompt",
            "plan_steps", "plan_run", "run_plan", "ultra_plan", "ultra_plan_run", "run_ultra_plan",
            "validate_plan", "setup_interaction_probe", "runs", "ux_demo", "model_probe", "doctor",
            "completions", "generate_man", "init_config", "validate_manifest", "init_profile",
            "summary_json", "goal"
        ],
        help_heading = "Actions (use one)",
        help = "Check, without a provider call and leaving nothing behind, whether a non-interactive --prompt Run's admission accepts the Admin Policy declarations (Admin Policy Directory = operator root, Pinned Custom Tools = profile tools, structured stages, Spend Cap = run budget) for this configuration, and show their pins. The isolation probe makes and removes a temporary area under the system temporary directory, holds a loopback socket, and starts a sandboxed child. Exit 0 when every check passes, 1 when one fails."
    )]
    pub operator_check: bool,
    #[arg(
        hide_short_help = true,
        long,
        value_enum,
        value_name = "SHELL",
        conflicts_with_all = [
            "extensions", "packs", "pack_verify", "pack_pin", "workflow", "prompt",
            "plan_steps", "plan_run", "run_plan", "ultra_plan", "ultra_plan_run", "run_ultra_plan",
            "validate_plan", "setup_interaction_probe", "runs", "ux_demo", "model_probe", "doctor",
            "generate_man", "init_config", "validate_manifest", "init_profile", "goal"
        ],
        help_heading = "Actions (use one)",
        help = "Generate a completion script from the current Clap definition and write it to stdout."
    )]
    pub completions: Option<Shell>,
    #[arg(
        hide_short_help = true,
        long,
        action = ArgAction::SetTrue,
        conflicts_with_all = [
            "extensions", "packs", "pack_verify", "pack_pin", "workflow", "prompt",
            "plan_steps", "plan_run", "run_plan", "ultra_plan", "ultra_plan_run", "run_ultra_plan",
            "validate_plan", "setup_interaction_probe", "runs", "ux_demo", "model_probe", "doctor",
            "completions", "init_config", "validate_manifest", "init_profile", "goal"
        ],
        help_heading = "Actions (use one)",
        help = "Generate the `commandagent(1)` man page from the current Clap definition and write it to stdout."
    )]
    pub generate_man: bool,
    #[arg(
        hide_short_help = true,
        long,
        action = ArgAction::SetTrue,
        conflicts_with_all = [
            "packs", "pack_verify", "pack_pin", "workflow", "prompt", "plan_steps", "plan_run",
            "run_plan", "ultra_plan", "ultra_plan_run", "run_ultra_plan",
            "setup_interaction_probe", "runs", "ux_demo", "model_probe", "doctor", "completions",
            "generate_man", "validate_manifest", "init_profile"
        ],
        help_heading = "Actions (use one)",
        help = "Create `.commandagent/config.toml` from a starter template without overwriting an existing file."
    )]
    pub init_config: bool,
    #[arg(
        hide_short_help = true,
        long,
        value_name = "PATH",
        conflicts_with_all = [
            "packs", "pack_verify", "pack_pin", "workflow", "prompt", "plan_steps", "plan_run",
            "run_plan", "ultra_plan", "ultra_plan_run", "run_ultra_plan",
            "setup_interaction_probe", "runs", "ux_demo", "model_probe", "doctor", "completions",
            "generate_man", "init_config", "init_profile"
        ],
        help_heading = "Actions (use one)",
        help = "Validate an external profile manifest without running it."
    )]
    pub validate_manifest: Option<PathBuf>,
    #[arg(
        hide_short_help = true,
        long,
        value_name = "ID",
        requires = "extension_root",
        conflicts_with_all = [
            "packs", "pack_verify", "pack_pin", "workflow", "prompt", "plan_steps", "plan_run",
            "run_plan", "ultra_plan", "ultra_plan_run", "run_ultra_plan",
            "setup_interaction_probe", "runs", "ux_demo", "model_probe", "doctor", "completions",
            "generate_man", "init_config", "validate_manifest"
        ],
        help_heading = "Actions (use one)",
        help = "Initialize a draft profile manifest under `--extension-root`."
    )]
    pub init_profile: Option<String>,
    #[arg(
        hide_short_help = true,
        long,
        help_heading = "Models and Providers",
        help = "Set the approximate conversation compaction budget."
    )]
    pub context_budget: Option<usize>,
    #[arg(
        hide_short_help = true,
        long = "api",
        value_enum,
        value_name = "chat-completions|responses",
        help_heading = "Models and Providers",
        help = "Explicitly select the OpenAI-compatible API surface; model names never select it implicitly."
    )]
    pub openai_api: Option<OpenAiApiArg>,
    #[arg(
        hide_short_help = true,
        long,
        value_enum,
        value_name = "native|text",
        help_heading = "Models and Providers",
        help = "Explicitly select native function tools or the established text/XML tool protocol."
    )]
    pub tool_protocol: Option<ToolProtocolArg>,
    #[arg(
        hide_short_help = true,
        long,
        add = clap_complete::ArgValueCompleter::new(crate::cli_completion::complete_model_ids),
        help_heading = "Models and Providers",
        help = "Set the planner model ID. Required when planner and executor providers differ."
    )]
    pub planner_model: Option<String>,
    #[arg(
        hide_short_help = true,
        long,
        value_enum,
        help_heading = "Models and Providers",
        help = "Select the planner provider."
    )]
    pub planner_provider: Option<ProviderArg>,
    #[arg(
        hide_short_help = true,
        long,
        help_heading = "Models and Providers",
        help = "Set the Ollama server base URL used by CommandAgent; overrides a preset ollama_host [default: http://localhost:11434]"
    )]
    pub ollama_host: Option<String>,
    #[arg(
        hide_short_help = true,
        long,
        value_enum,
        value_name = "true|false|low|medium|high",
        num_args = 0..=1,
        default_missing_value = "true",
        require_equals = true,
        help_heading = "Models and Providers",
        help = "Enable Ollama thinking for every Ollama provider role. A bare flag means `true`; explicit values require `=`, for example `--think=high`."
    )]
    pub think: Option<OllamaThinkArg>,
    #[arg(
        hide_short_help = true,
        long,
        default_value = "http://localhost:1234",
        help_heading = "Models and Providers",
        help = "Set the LM Studio base URL; an optional trailing `/v1` is normalized."
    )]
    pub lm_studio_host: String,
    #[arg(
        hide_short_help = true,
        long,
        help_heading = "Models and Providers",
        help = "Set the maximum provider output-token request."
    )]
    pub num_predict: Option<usize>,
    #[arg(
        hide_short_help = true,
        long,
        default_value_t = 12,
        value_parser = parse_positive_usize,
        help_heading = "Models and Providers",
        help = "Set the minimal-loop iteration budget."
    )]
    pub max_iterations: usize,
    #[arg(
        hide_short_help = true,
        long,
        value_parser = clap::value_parser!(u64).range(1..),
        help_heading = "Models and Providers",
        help = "Set connect and whole-request timeouts for provider calls."
    )]
    pub chat_timeout_secs: Option<u64>,
    // Issue #1192: kept out of the public flag count (like `--completion-contract-json`)
    // so the advertised application-flag total, documented in the guide index, is
    // unchanged. The flags are real and documented in the CLI reference; they are
    // simply not part of the counted public set.
    #[arg(
        hide_short_help = true,
        long,
        hide = true,
        value_parser = clap::value_parser!(u64).range(1..),
        help_heading = "Models and Providers",
        help = "Set the idle (inter-chunk) deadline for streamed provider turns: abort when no stream chunk arrives for this many seconds. Unset keeps only the total cap."
    )]
    pub stream_idle_timeout_secs: Option<u64>,
    #[arg(
        hide_short_help = true,
        long,
        hide = true,
        value_parser = clap::value_parser!(u64).range(1..),
        help_heading = "Models and Providers",
        help = "Set the total wall-clock cap for streamed provider turns. Unset keeps `chat_timeout_secs` as the total even when the idle deadline is set."
    )]
    pub stream_total_timeout_secs: Option<u64>,
    #[arg(
        hide_short_help = true,
        long,
        hide = true,
        help_heading = "Models and Providers",
        help = "Set the per-stage wall-clock cap in seconds for a structured-stage run (default 900; a run without structured stages keeps one cap for the whole step)."
    )]
    pub step_wall_clock_cap_secs: Option<u64>,
    #[arg(
        hide_short_help = true,
        long,
        hide = true,
        value_parser = clap::value_parser!(u64).range(1..),
        help_heading = "Models and Providers",
        help = "Set the time limit in seconds of one Bash command of the model (default 180; never longer than the time left for the step)."
    )]
    pub bash_timeout_secs: Option<u64>,
    #[arg(
        hide_short_help = true,
        long,
        default_value_t = 1,
        help_heading = "Models and Providers",
        help = "Set retries after the initial provider attempt."
    )]
    pub chat_retries: usize,
    #[arg(
        hide_short_help = true,
        long,
        value_name = "ID@VERSION",
        help_heading = "Planning and Verification",
        help = "Activate an exact-version Pinned Rule Pack. A conflicting preset pack is rejected before the Run."
    )]
    pub pack: Option<String>,
    #[arg(
        hide_short_help = true,
        long,
        value_name = "SHA256",
        requires = "pack",
        help_heading = "Planning and Verification",
        help = "Require the selected pack's exact-byte hash. Requires `--pack`."
    )]
    pub pack_hash: Option<String>,
    #[arg(
        hide_short_help = true,
        long,
        value_name = "DIR",
        help_heading = "Planning and Verification",
        help = "Load local Pinned Rule Packs and `profiles/<id>/manifest.toml` draft profiles (Stack Presets). External profiles are forced to draft and pinned by exact-byte hash."
    )]
    pub extension_root: Option<PathBuf>,
    #[arg(
        hide_short_help = true,
        long,
        value_enum,
        value_name = "stable|legacy",
        help_heading = "Planning and Verification",
        help = "Choose prompt section order for A/B measurement."
    )]
    pub prompt_layout: Option<PromptLayoutArg>,
    #[arg(
        hide_short_help = true,
        long,
        value_enum,
        value_name = "profile|none",
        help_heading = "Planning and Verification",
        help = "Override planner-tier UltraPlan preset selection. `data/fix` can synthesize F1–F3 steps; `nextjs/fix` remains none-equivalent."
    )]
    pub plan_preset: Option<PlanPresetArg>,
    #[arg(
        hide_short_help = true,
        long,
        value_enum,
        value_name = "create|fix|investigate",
        help_heading = "Planning and Verification",
        help = "Force intent instead of goal-based resolution."
    )]
    pub intent: Option<IntentArg>,
    #[arg(
        hide_short_help = true,
        long,
        value_enum,
        value_name = "off|jev",
        help_heading = "Planning and Verification",
        help = "Classify a direct `--prompt` request with TypeSafe jev (key from JEV_API_KEY) to add request guidance. Default off."
    )]
    pub request_pattern: Option<RequestPatternArg>,
    #[arg(
        hide_short_help = true,
        long,
        requires = "workflow",
        help_heading = "Planning and Verification",
        help = "Supply the existing failed origin run workspace for `--workflow`."
    )]
    pub origin: Option<PathBuf>,
    #[arg(
        hide_short_help = true,
        long,
        help_heading = "Planning and Verification",
        help = "Select a Stack Preset: a compiled profile or an external draft ID. An external ID requires the extension root that declares `profiles/<id>/manifest.toml`."
    )]
    pub profile: Option<String>,
    #[arg(
        hide_short_help = true,
        long,
        default_value = "default",
        help_heading = "Planning and Verification",
        help = "Pass the plan presentation/generation style."
    )]
    pub style: String,
    #[arg(
        hide_short_help = true,
        long,
        default_value_t = 0,
        value_parser = clap::value_parser!(u8).range(0..=20),
        help_heading = "Planning and Verification",
        help = "Automatically execute at most this many validated Recovery Plans after a failed UltraPlan execution, including direct actions, matching REPL commands, and resume (0 disables; total plan executions are at most 1 + this value)."
    )]
    pub recovery_plan_auto_runs: u8,
    #[arg(
        hide_short_help = true,
        long = "verify-cmd",
        value_name = "COMMAND",
        action = ArgAction::Append,
        help_heading = "Planning and Verification",
        help = "Declare verification command(s) to run (repeatable); passing shows only that the given command(s) passed on the final tree and does not vouch for how strong the command is."
    )]
    pub verify_cmd: Vec<String>,
    // Issue #1236: kept out of the public flag count (like `--completion-contract-json`)
    // so the advertised application-flag total and its bilingual references stay
    // unchanged. `N` means "stop the step on the Nth occurrence of the same
    // recoverable tool error"; the default is 3.
    #[arg(
        hide_short_help = true,
        long,
        hide = true,
        value_parser = parse_positive_usize,
        help_heading = "Planning and Verification",
        help = "Stop a minimal-loop step on this occurrence of the same recoverable tool error."
    )]
    pub recoverable_tool_error_repeat_limit: Option<usize>,
    #[arg(
        hide_short_help = true,
        long,
        action = ArgAction::SetTrue,
        help_heading = "Workspace and State",
        help = "Allow every tool and skip resume confirmation; recognized Bash writes remain workspace-confined. It never auto-kills a busy-port owner. Skips the first-run setup question; a first bare start in a terminal without it still asks. Use only in a trusted workspace."
    )]
    pub yes: bool,
    #[arg(
        hide_short_help = true,
        long,
        value_name = "read|write|bash:verify",
        value_delimiter = ',',
        action = ArgAction::Append,
        help_heading = "Workspace and State",
        help = "Allow only the selected tool classes; repeat or comma-separate read, write, and bash:verify. Selected mutations are auto-approved, while omitted classes are blocked."
    )]
    pub allow: Vec<crate::tools::allow_policy::AllowTarget>,
    #[arg(
        hide_short_help = true,
        long,
        help_heading = "Workspace and State",
        help = "Load the named saved minimal-loop session for a direct `--prompt` run."
    )]
    pub resume: Option<String>,
    #[arg(
        hide_short_help = true,
        long,
        action = ArgAction::SetTrue,
        help_heading = "Workspace and State",
        help = crate::tools::offline_policy::CLI_HELP
    )]
    pub offline: bool,
    #[arg(
        hide_short_help = true,
        long,
        value_enum,
        value_name = "auto|required|off",
        default_value = "auto",
        help_heading = "Workspace and State",
        help = "Select the OS write sandbox for Bash and verifier commands. `auto` applies it when the backend is available and otherwise continues with lexical checks only; `required` fails those commands when the backend is unavailable; `off` keeps the previous behavior."
    )]
    pub sandbox: crate::tools::os_sandbox::SandboxMode,
    #[arg(
        hide_short_help = true,
        long = "workspace-scope",
        value_enum,
        value_name = "container",
        help_heading = "Workspace and State",
        help = "Relax the workspace path checks of Bash, Read, Write, and Edit for a disposable container: relative paths still start at --cwd (.. and absolute paths outside are allowed). Credential files (including /run/secrets and /var/run/secrets), /proc/.../environ and other /proc environment paths, records and state, destructive commands, --allow, --offline, and profile-tool isolation stay in force; verification commands keep write confinement when the OS sandbox is applied. Refused with --sandbox required, COMMANDAGENT_RUN_BUDGET, or a state dir equal to or above the workspace. Proxy and package-index variables (http_proxy, https_proxy, no_proxy, their upper-case forms, PIP_*, UV_*) are passed to child commands; with --offline the proxy variables are not. On Linux a program started from Bash such as Python can rewrite record and state files outside the workspace (see the CLI reference). Use only in a disposable container."
    )]
    pub workspace_scope: Option<crate::tools::workspace_scope::WorkspaceScopeArg>,
    #[arg(
        hide_short_help = true,
        long,
        action = ArgAction::SetTrue,
        help_heading = "Workspace and State",
        help = "Opt in to scrubbed provider request and response traces under the active run directory."
    )]
    pub trace: bool,
    #[arg(
        hide_short_help = true,
        long,
        help_heading = "Workspace and State",
        help = "Override saved session and REPL history storage; the default loader retains the legacy `anvilminimal` fallback."
    )]
    pub state_dir: Option<PathBuf>,
    #[arg(
        hide_short_help = true,
        long,
        help_heading = "Workspace and State",
        help = "Set and canonicalize the active workspace before config discovery and execution."
    )]
    pub cwd: Option<PathBuf>,
    #[arg(
        hide_short_help = true,
        long,
        action = ArgAction::SetTrue,
        help_heading = "Workspace and State",
        help = "Ignore `--resume` and create a session for a direct `--prompt` run."
    )]
    pub fresh_session: bool,
    #[arg(
        hide_short_help = true,
        long,
        value_enum,
        value_name = "en|ja",
        help_heading = "Display",
        help = "Select the language for CLI Pre-flight Approval (Gate 1) confirmation cards (en or ja). Precedence: this flag > top-level lang > LC_ALL/LC_MESSAGES/LANG > default en (ja for ja* locales)."
    )]
    pub lang: Option<LangArg>,
    #[arg(
        hide_short_help = true,
        long,
        action = ArgAction::SetTrue,
        requires = "runs",
        help_heading = "Display",
        help = "Show the selected run's events in chronological order. Requires `--runs <ID>`."
    )]
    pub events: bool,
    #[arg(
        hide_short_help = true,
        long,
        value_enum,
        value_name = "phase|tool|provider",
        requires = "events",
        help_heading = "Display",
        help = "Filter a selected run's events by phase, tool, or provider."
    )]
    pub filter: Option<RunEventFilterArg>,
    #[arg(
        hide_short_help = true,
        long,
        action = ArgAction::SetTrue,
        requires = "json_action",
        help_heading = "Display",
        help = "Render --doctor, --extensions, --runs, or --operator-check output as stable machine-readable JSON."
    )]
    pub json: bool,
    #[arg(
        hide_short_help = true,
        long,
        action = ArgAction::SetTrue,
        help_heading = "Display",
        help = "Suppress presentation narration."
    )]
    pub quiet: bool,
    #[arg(
        hide_short_help = true,
        long,
        action = ArgAction::SetTrue,
        help_heading = "Display",
        help = "Append one machine-readable terminal run summary as the final stdout line. Omitting it preserves existing stdout bytes."
    )]
    pub summary_json: bool,
    #[arg(
        hide_short_help = true,
        long,
        value_enum,
        value_name = "on|off",
        help_heading = "Display",
        help = "Carry provider output as a stream and, where an interactive stdin and stdout TTY makes visible chunks possible, render executor and repair chunks (planner machine output stays hidden). An explicit `on` also streams the `openai-compatible` transport where nothing is rendered."
    )]
    pub stream: Option<StreamArg>,
    #[arg(
        hide_short_help = true,
        long,
        value_enum,
        value_name = "on|off",
        help_heading = "Display",
        help = "Control the fixed TUI footer; off keeps scrollback breadcrumbs."
    )]
    pub footer: Option<FooterArg>,
    #[arg(
        hide_short_help = true,
        long,
        action = ArgAction::SetTrue,
        conflicts_with = "footer",
        help_heading = "Display",
        help = "Disable the fixed TUI footer. Equivalent in effect to `--footer off`."
    )]
    pub no_footer: bool,
    #[arg(long, hide = true)]
    pub completion_contract_json: Option<PathBuf>,
    #[arg(long, action = ArgAction::SetTrue, hide = true)]
    pub enable_kev: bool,
    #[arg(
        trailing_var_arg = true,
        help_heading = "Goal",
        help = "Describe the goal for plan actions; multiple trailing words are joined."
    )]
    pub goal: Vec<String>,
}

impl Cli {
    pub fn trailing_goal(&self) -> Option<String> {
        let joined = self.goal.join(" ");
        let trimmed = joined.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn help_does_not_include_engine() {
        let help = Cli::command().render_long_help().to_string();
        assert!(!help.contains("--engine"));
    }

    #[test]
    fn yes_help_preserves_trusted_workspace_warning() {
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("recognized Bash writes remain workspace-confined"));
        assert!(help.contains("Use only in a trusted workspace"));
    }

    #[test]
    fn allow_parses_repeated_and_comma_delimited_policy() {
        let cli = Cli::try_parse_from([
            "commandagent",
            "--allow",
            "read,write",
            "--allow",
            "bash:verify",
        ])
        .unwrap();

        assert_eq!(
            cli.allow,
            [
                crate::tools::allow_policy::AllowTarget::Read,
                crate::tools::allow_policy::AllowTarget::Write,
                crate::tools::allow_policy::AllowTarget::BashVerify,
            ]
        );
        assert!(Cli::try_parse_from(["commandagent", "--allow", "bash"]).is_err());
    }

    #[test]
    fn offline_help_states_the_enforcement_boundary() {
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("npm/pnpm/yarn/cargo install"), "{help}");
        assert!(help.contains("Provider/API requests"), "{help}");
        assert!(
            !help.contains("network-capable commands are unaffected"),
            "{help}"
        );
        // The help wraps, so compare the whole sentence on normalized spaces.
        let flat = help.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            flat.contains(
                "Refuse runtime dependency setup and Bash commands containing npm/pnpm/yarn/cargo install, curl, or wget (lexical check, always). When --sandbox applies an OS backend, the OS also refuses outbound network connections from sandboxed commands: macOS allows only loopback (TCP and UDP) and unix sockets; Linux needs Landlock ABI4 (kernel 6.7) or later and then allows TCP only to the dev-server port(s) without restricting UDP, while below ABI4 the network is not confined and only the lexical check applies. Without a backend only the lexical check applies. Provider/API requests are unaffected."
            ),
            "{flat}"
        );
    }

    #[test]
    fn help_includes_no_footer() {
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("--no-footer"));
    }

    #[test]
    fn help_includes_footer_mode() {
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("--footer"));
        assert!(help.contains("on|off"));
    }

    #[test]
    fn help_includes_stream_mode() {
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("--stream"));
        assert!(help.contains("on|off"));
    }

    #[test]
    fn think_parses_bare_and_explicit_values() {
        let bare = Cli::try_parse_from(["commandagent", "--think"]).unwrap();
        assert_eq!(bare.think, Some(OllamaThinkArg::True));

        for (input, expected) in [
            ("true", OllamaThinkArg::True),
            ("false", OllamaThinkArg::False),
            ("low", OllamaThinkArg::Low),
            ("medium", OllamaThinkArg::Medium),
            ("high", OllamaThinkArg::High),
        ] {
            let argument = format!("--think={input}");
            let cli = Cli::try_parse_from(["commandagent", argument.as_str()]).unwrap();
            assert_eq!(cli.think, Some(expected));
        }
    }

    #[test]
    fn think_requires_equals_for_an_explicit_value() {
        let cli = Cli::try_parse_from(["commandagent", "--think", "high"]).unwrap();

        assert_eq!(cli.think, Some(OllamaThinkArg::True));
        assert_eq!(cli.goal, vec!["high"]);
    }

    #[test]
    fn invalid_think_value_is_rejected_before_execution() {
        let error = Cli::try_parse_from(["commandagent", "--think=maximum"]).unwrap_err();
        assert!(error.to_string().contains("invalid value 'maximum'"));
    }

    #[test]
    fn help_includes_think_values() {
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("--think[=<true|false|low|medium|high>]"));
        assert!(help.contains("A bare flag means `true`"));
    }

    #[test]
    fn help_includes_prompt_layout() {
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("--prompt-layout"));
        assert!(help.contains("stable|legacy"));
    }

    #[test]
    fn help_includes_plan_preset() {
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("--plan-preset"));
        assert!(help.contains("profile|none"));
        assert!(help.contains("Override planner-tier UltraPlan preset selection"));
        assert!(help.contains("`data/fix` can synthesize F1–F3 steps"));
        assert!(help.contains("`nextjs/fix` remains none-equivalent"));
    }

    #[test]
    fn help_includes_intent() {
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("--intent"));
        assert!(help.contains("create|fix|investigate"));
        assert!(help.contains("Force intent instead of goal-based resolution"));
    }

    #[test]
    fn help_includes_pack_direct_actions() {
        let help = Cli::command().render_long_help().to_string();
        for flag in ["--packs", "--pack-verify <DIR>", "--pack-pin <DIR>"] {
            assert!(help.contains(flag), "missing {flag} from help:\n{help}");
        }
    }

    #[test]
    fn extensions_is_an_exclusive_json_capable_action() {
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("--extensions"), "{help}");
        assert!(help.contains("latest journal record"), "{help}");

        let cli = Cli::try_parse_from([
            "commandagent",
            "--extensions",
            "--extension-root",
            "extensions",
            "--json",
        ])
        .unwrap();
        assert!(cli.extensions);
        assert!(cli.json);

        assert!(Cli::try_parse_from(["commandagent", "--json"]).is_err());
        let error = Cli::try_parse_from([
            "commandagent",
            "--extensions",
            "--profile",
            "python-cli",
            "--intent",
            "create",
            "--packs",
        ])
        .unwrap_err();
        assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn pack_direct_actions_are_mutually_exclusive() {
        for arguments in [
            vec![
                "--profile",
                "python-cli",
                "--intent",
                "create",
                "--packs",
                "--pack-verify",
                "packs/cli-assist/1.0.0",
            ],
            vec![
                "--profile",
                "python-cli",
                "--intent",
                "create",
                "--packs",
                "--pack-pin",
                "packs/cli-assist/1.0.0",
            ],
            vec![
                "--pack-verify",
                "packs/cli-assist/1.0.0",
                "--pack-pin",
                "packs/cli-assist/1.0.0",
            ],
        ] {
            let error =
                Cli::try_parse_from(std::iter::once("commandagent").chain(arguments)).unwrap_err();
            assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
        }
    }

    #[test]
    fn pack_direct_actions_conflict_with_run_and_selection_actions() {
        for arguments in [
            vec!["--pack-verify", "pack-dir", "--prompt", "run something"],
            vec!["--pack-pin", "pack-dir", "--pack", "cli-assist@1.0.0"],
            vec![
                "--profile",
                "python-cli",
                "--intent",
                "create",
                "--packs",
                "--runs",
            ],
        ] {
            let error =
                Cli::try_parse_from(std::iter::once("commandagent").chain(arguments)).unwrap_err();
            assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
        }
    }

    #[test]
    fn packs_requires_profile_and_intent_but_allows_an_extension_root() {
        for arguments in [
            vec!["commandagent", "--packs"],
            vec!["commandagent", "--profile", "python-cli", "--packs"],
        ] {
            assert!(Cli::try_parse_from(arguments).is_err());
        }
        let cli = Cli::try_parse_from([
            "commandagent",
            "--extension-root",
            "local-packs",
            "--profile",
            "python-cli",
            "--intent",
            "create",
            "--packs",
        ])
        .unwrap();
        assert!(cli.packs);
    }

    #[test]
    fn intent_parses_three_values_and_omission() {
        let create = Cli::try_parse_from(["commandagent", "--intent", "create"]).unwrap();
        let fix = Cli::try_parse_from(["commandagent", "--intent", "fix"]).unwrap();
        let investigate = Cli::try_parse_from(["commandagent", "--intent", "investigate"]).unwrap();
        let omitted = Cli::try_parse_from(["commandagent"]).unwrap();

        assert_eq!(create.intent, Some(IntentArg::Create));
        assert_eq!(fix.intent, Some(IntentArg::Fix));
        assert_eq!(investigate.intent, Some(IntentArg::Investigate));
        assert_eq!(omitted.intent, None);
    }

    #[test]
    fn invalid_intent_is_rejected_before_execution() {
        let error = Cli::try_parse_from(["commandagent", "--intent", "research"]).unwrap_err();
        assert!(error.to_string().contains("invalid value 'research'"));
    }

    #[test]
    fn help_includes_runs() {
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("--runs"));
        assert!(help.contains("--events"));
        assert!(help.contains("--filter"));
        assert!(help.contains("--trace"));
    }

    #[test]
    fn runs_accepts_optional_id_events_filter_and_json() {
        let list = Cli::try_parse_from(["commandagent", "--runs"]).unwrap();
        assert_eq!(list.runs, Some(None));

        let detail = Cli::try_parse_from([
            "commandagent",
            "--runs",
            "018f-run",
            "--events",
            "--filter",
            "provider",
            "--json",
        ])
        .unwrap();
        assert_eq!(detail.runs, Some(Some("018f-run".to_string())));
        assert!(detail.events);
        assert_eq!(detail.filter, Some(RunEventFilterArg::Provider));
        assert!(detail.json);

        let trace = Cli::try_parse_from(["commandagent", "--trace", "--prompt", "debug"]).unwrap();
        assert!(trace.trace);

        assert!(Cli::try_parse_from(["commandagent", "--events"]).is_err());
    }

    #[test]
    fn validate_plan_is_an_exclusive_action() {
        let cli = Cli::try_parse_from(["commandagent", "--validate-plan", "plan.yaml"]).unwrap();
        assert_eq!(
            cli.validate_plan.as_deref(),
            Some(std::path::Path::new("plan.yaml"))
        );

        let error = Cli::try_parse_from([
            "commandagent",
            "--validate-plan",
            "plan.yaml",
            "--run-plan",
            "plan.yaml",
        ])
        .unwrap_err();
        assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn help_describes_located_plan_validation() {
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("--validate-plan <PATH>"));
        assert!(help.contains("errors include line and column numbers"));
    }

    #[test]
    fn help_includes_ux_demo() {
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("--ux-demo"));
    }

    #[test]
    fn help_includes_model_probe() {
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("--model-probe"));
    }

    #[test]
    fn help_includes_doctor_and_json() {
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("--doctor"));
        assert!(help.contains("--json"));
        assert!(help.contains("machine-readable JSON"));
    }

    #[test]
    fn help_includes_headless_summary_json() {
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("--summary-json"));
        assert!(help.contains("final stdout line"));
    }

    #[test]
    fn help_includes_generated_cli_artifacts() {
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("--completions <SHELL>"));
        assert!(help.contains("bash"));
        assert!(help.contains("zsh"));
        assert!(help.contains("fish"));
        assert!(help.contains("powershell"));
        assert!(help.contains("--generate-man"));
    }

    #[test]
    fn help_groups_public_flags_by_user_task() {
        let help = Cli::command().render_long_help().to_string();
        for heading in [
            "Actions (use one):",
            "Models and Providers:",
            "Planning and Verification:",
            "Workspace and State:",
            "Display:",
        ] {
            assert!(
                help.contains(heading),
                "missing {heading} from help:\n{help}"
            );
        }
    }

    #[test]
    fn zero_iteration_and_timeout_values_are_rejected_by_clap() {
        for arguments in [
            ["commandagent", "--max-iterations", "0"],
            ["commandagent", "--chat-timeout-secs", "0"],
        ] {
            let error = Cli::try_parse_from(arguments).unwrap_err();
            assert_eq!(error.kind(), clap::error::ErrorKind::ValueValidation);
        }
    }

    #[test]
    fn manifest_lane_arguments_parse_without_backend_behavior() {
        let validate = Cli::try_parse_from([
            "commandagent",
            "--validate-manifest",
            "profiles/static-site/manifest.toml",
        ])
        .unwrap();
        assert_eq!(
            validate.validate_manifest.as_deref(),
            Some(std::path::Path::new("profiles/static-site/manifest.toml"))
        );

        let init = Cli::try_parse_from([
            "commandagent",
            "--extension-root",
            "extensions",
            "--init-profile",
            "static-site",
        ])
        .unwrap();
        assert_eq!(init.init_profile.as_deref(), Some("static-site"));

        let error =
            Cli::try_parse_from(["commandagent", "--init-profile", "static-site"]).unwrap_err();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn generated_cli_artifacts_are_mutually_exclusive() {
        let error =
            Cli::try_parse_from(["commandagent", "--completions", "bash", "--generate-man"])
                .unwrap_err();
        assert!(error.to_string().contains("cannot be used with"));
    }

    #[test]
    fn json_requires_doctor_or_extensions() {
        let error = Cli::try_parse_from(["commandagent", "--json"]).unwrap_err();
        assert!(error.to_string().contains("--doctor"));

        let cli = Cli::try_parse_from(["commandagent", "--doctor", "--json"]).unwrap();
        assert!(cli.doctor);
        assert!(cli.json);
    }

    #[test]
    fn help_includes_quiet() {
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("--quiet"));
    }

    #[test]
    fn help_includes_lang_and_accepts_only_en_or_ja() {
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("--lang"), "{help}");
        assert!(help.contains("en|ja"), "{help}");
        assert_eq!(
            Cli::try_parse_from(["commandagent", "--lang", "en"])
                .unwrap()
                .lang,
            Some(LangArg::En)
        );
        assert_eq!(
            Cli::try_parse_from(["commandagent", "--lang", "ja"])
                .unwrap()
                .lang,
            Some(LangArg::Ja)
        );
        assert!(Cli::try_parse_from(["commandagent", "--lang", "fr"]).is_err());
    }

    #[test]
    fn help_includes_sandbox() {
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("--sandbox"));
    }

    #[test]
    fn help_hides_completion_contract_json() {
        let help = Cli::command().render_long_help().to_string();
        assert!(!help.contains("--completion-contract-json"));
    }

    #[test]
    fn version_includes_embedded_build_commit_or_unknown() {
        let version = Cli::command().render_version().to_string();
        assert!(version.contains(env!("CARGO_PKG_VERSION")), "{version}");
        assert!(
            version.contains(crate::build_info::COMMIT) || version.contains("unknown"),
            "{version}"
        );
        assert!(version.contains(crate::build_info::TIMESTAMP), "{version}");
    }

    #[test]
    fn sidecar_model_is_rejected_by_default() {
        let err = Cli::try_parse_from(["commandagent", "--sidecar-model", "x"]).unwrap_err();
        assert!(err.to_string().contains("unexpected argument"));
    }

    #[test]
    fn num_predict_defaults_to_source_minimal_budget() {
        let cli = Cli::parse_from(["commandagent"]);
        assert_eq!(cli.num_predict, None);
    }

    #[test]
    fn config_preset_fields_are_absent_until_resolved() {
        let cli = Cli::parse_from(["commandagent"]);
        assert_eq!(cli.model, None);
        assert_eq!(cli.provider, None);
        assert_eq!(cli.context_budget, None);
    }

    #[test]
    fn lm_studio_provider_and_host_parse() {
        let cli = Cli::parse_from([
            "commandagent",
            "--provider",
            "lm-studio",
            "--planner-provider",
            "lm-studio",
            "--lm-studio-host",
            "http://127.0.0.1:4321/v1",
        ]);

        assert_eq!(cli.provider, Some(ProviderArg::LmStudio));
        assert_eq!(cli.planner_provider, Some(ProviderArg::LmStudio));
        assert_eq!(cli.lm_studio_host, "http://127.0.0.1:4321/v1");
    }

    #[test]
    fn chat_timeout_defaults_to_source_config() {
        let cli = Cli::parse_from(["commandagent"]);
        assert_eq!(cli.chat_timeout_secs, None);
    }

    #[test]
    fn ultra_plan_run_allows_profile_before_goal() {
        let cli = Cli::try_parse_from([
            "commandagent",
            "--provider",
            "ollama",
            "--model",
            "qwen3.6:27b-coding-nvfp4",
            "--planner-provider",
            "gemini",
            "--planner-model",
            "gemini-3.5-flash",
            "--ultra-plan-run",
            "--profile",
            "nextjs",
            "3011 port app",
        ])
        .unwrap();
        assert!(cli.ultra_plan_run);
        assert_eq!(cli.profile.as_deref(), Some("nextjs"));
        assert_eq!(cli.trailing_goal().as_deref(), Some("3011 port app"));
    }

    #[test]
    fn recovery_plan_auto_runs_accepts_only_zero_through_twenty() {
        assert_eq!(
            Cli::try_parse_from(["commandagent", "--recovery-plan-auto-runs", "0"])
                .unwrap()
                .recovery_plan_auto_runs,
            0
        );
        for value in ["1", "20"] {
            assert_eq!(
                Cli::try_parse_from(["commandagent", "--recovery-plan-auto-runs", value])
                    .unwrap()
                    .recovery_plan_auto_runs
                    .to_string(),
                value
            );
        }
        for value in ["-1", "21", "1.5", "one"] {
            assert!(
                Cli::try_parse_from(["commandagent", "--recovery-plan-auto-runs", value]).is_err(),
                "accepted {value}"
            );
        }
        assert_eq!(Cli::parse_from(["commandagent"]).recovery_plan_auto_runs, 0);
    }

    #[test]
    fn profile_absent_is_distinguishable_from_explicit_generic() {
        let implicit = Cli::parse_from(["commandagent"]);
        assert_eq!(implicit.profile, None);
        let explicit = Cli::parse_from(["commandagent", "--profile", "generic"]);
        assert_eq!(explicit.profile.as_deref(), Some("generic"));
    }
}
