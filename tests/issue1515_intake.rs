use std::path::Path;

use clap::Parser;
use commandagent::cli::Cli;
use commandagent::config::{Config, ConfigFieldSources};

fn base_args(dir: &Path) -> Vec<String> {
    vec![
        "commandagent".to_string(),
        "--cwd".to_string(),
        dir.display().to_string(),
        "--provider".to_string(),
        "ollama".to_string(),
        "--model".to_string(),
        "m".to_string(),
        "--planner-provider".to_string(),
        "ollama".to_string(),
        "--planner-model".to_string(),
        "m".to_string(),
    ]
}

fn config(dir: &Path, extra: &[&str]) -> anyhow::Result<Config> {
    let mut args = base_args(dir);
    args.extend(extra.iter().map(|value| (*value).to_string()));
    Config::from_cli(Cli::parse_from(args))
}

fn no_preset_config(dir: &Path, extra: &[&str]) -> anyhow::Result<Config> {
    let mut args = vec!["--no-preset".to_string()];
    args.extend(extra.iter().map(|value| (*value).to_string()));
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    config(dir, &refs)
}

#[test]
fn default_config_field_sources_has_no_declaration() {
    let sources = ConfigFieldSources::default();
    assert!(!sources.declared_verify.is_active());
    assert!(sources.declared_verify.commands.is_empty());
    assert!(sources.declared_verify.source.is_empty());
    assert!(sources.declared_verify.suppressed_inference.is_none());
}

#[test]
fn flag_declaration_is_normalized_repeatable_and_sourced() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = no_preset_config(
        dir.path(),
        &[
            "--verify-cmd",
            "cargo   test",
            "--verify-cmd",
            "python3 -m pytest -q",
        ],
    )
    .unwrap();
    let declared = &cfg.field_sources.declared_verify;
    assert!(declared.is_active());
    assert_eq!(declared.source, "flag");
    assert_eq!(
        declared.commands,
        vec!["cargo test".to_string(), "python3 -m pytest -q".to_string()]
    );
    assert!(declared.suppressed_inference.is_none());
}

#[test]
fn flag_wins_over_the_preset_declaration() {
    let dir = tempfile::tempdir().unwrap();
    let config_dir = dir.path().join(".commandagent");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("config.toml"),
        "default_preset = \"local\"\n[preset.local]\nprovider = \"ollama\"\nmodel = \"m\"\nplanner_provider = \"ollama\"\nplanner_model = \"m\"\nverify_commands = [\"pytest -q\"]\n",
    )
    .unwrap();
    let from_preset = config(dir.path(), &[]).unwrap();
    assert_eq!(
        from_preset.field_sources.declared_verify.commands,
        vec!["pytest -q".to_string()]
    );
    assert_eq!(
        from_preset.field_sources.declared_verify.source,
        "preset:local"
    );

    let from_flag = config(dir.path(), &["--verify-cmd", "cargo test"]).unwrap();
    assert_eq!(
        from_flag.field_sources.declared_verify.commands,
        vec!["cargo test".to_string()]
    );
    assert_eq!(from_flag.field_sources.declared_verify.source, "flag");
}

#[test]
fn preset_declaration_resolves_and_inherits_from_extends() {
    let dir = tempfile::tempdir().unwrap();
    let config_dir = dir.path().join(".commandagent");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("config.toml"),
        "[preset.base]\nprovider = \"ollama\"\nmodel = \"m\"\nplanner_provider = \"ollama\"\nplanner_model = \"m\"\nverify_commands = [\"cargo test\"]\n[preset.child]\nextends = \"base\"\n",
    )
    .unwrap();
    let cfg = config(dir.path(), &["--preset", "child"]).unwrap();
    assert_eq!(
        cfg.field_sources.declared_verify.commands,
        vec!["cargo test".to_string()]
    );
    assert_eq!(cfg.field_sources.declared_verify.source, "preset:base");
}

#[test]
fn preset_declaration_keeps_env_references_for_the_shell() {
    let dir = tempfile::tempdir().unwrap();
    let config_dir = dir.path().join(".commandagent");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("config.toml"),
        "default_preset = \"local\"\n[preset.local]\nprovider = \"ollama\"\nmodel = \"m\"\nplanner_provider = \"ollama\"\nplanner_model = \"m\"\nverify_commands = [\"python3 check.py ${KEEP_LITERAL}\"]\n",
    )
    .unwrap();
    let cfg = config(dir.path(), &[]).unwrap();
    assert_eq!(
        cfg.field_sources.declared_verify.commands,
        vec!["python3 check.py ${KEEP_LITERAL}".to_string()]
    );
}

#[test]
fn declaration_survives_config_and_field_sources_clones() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = no_preset_config(dir.path(), &["--verify-cmd", "cargo test"]).unwrap();
    let cloned = cfg.clone();
    assert_eq!(
        cloned.field_sources.declared_verify,
        cfg.field_sources.declared_verify
    );
    let sources = cfg.field_sources.clone();
    assert_eq!(
        sources.declared_verify.commands,
        vec!["cargo test".to_string()]
    );
    let mut fresh = ConfigFieldSources::default();
    fresh.declared_verify = cfg.field_sources.declared_verify.clone();
    assert!(fresh.declared_verify.is_active());
}

#[test]
fn commands_that_run_nothing_are_refused_at_startup() {
    let dir = tempfile::tempdir().unwrap();
    for command in [
        "true",
        ":",
        "echo ok",
        "exit 0",
        "cargo test --no-run",
        "pytest --collect-only",
        "npm test -- --help",
        "cargo test --version",
        "node --test --passWithNoTests",
    ] {
        assert!(
            no_preset_config(dir.path(), &["--verify-cmd", command]).is_err(),
            "command should be refused: {command:?}"
        );
    }
}

#[test]
fn explicit_non_generic_profile_and_fix_or_investigate_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    assert!(
        no_preset_config(
            dir.path(),
            &["--profile", "nextjs", "--verify-cmd", "cargo test"]
        )
        .is_err()
    );
    for intent in ["fix", "investigate"] {
        assert!(
            no_preset_config(
                dir.path(),
                &["--intent", intent, "--verify-cmd", "cargo test"]
            )
            .is_err(),
            "intent {intent} should be refused"
        );
    }
    assert!(
        no_preset_config(
            dir.path(),
            &[
                "--profile",
                "generic",
                "--intent",
                "create",
                "--verify-cmd",
                "cargo test",
            ]
        )
        .is_ok()
    );
}

#[test]
fn ultra_plan_run_refuses_goal_guessed_fix_and_investigate() {
    let dir = tempfile::tempdir().unwrap();
    for goal in ["Fix the parser", "Research the failure"] {
        assert!(
            no_preset_config(
                dir.path(),
                &["--verify-cmd", "cargo test", "--ultra-plan-run", goal]
            )
            .is_err(),
            "goal should be refused: {goal}"
        );
    }
    assert!(
        no_preset_config(
            dir.path(),
            &[
                "--verify-cmd",
                "cargo test",
                "--ultra-plan-run",
                "Create a small app"
            ]
        )
        .is_ok()
    );
}

#[test]
fn preset_declaration_does_not_break_unrelated_actions() {
    let dir = tempfile::tempdir().unwrap();
    let config_dir = dir.path().join(".commandagent");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("config.toml"),
        "default_preset = \"local\"\n[preset.local]\nprovider = \"ollama\"\nmodel = \"m\"\nplanner_provider = \"ollama\"\nplanner_model = \"m\"\nverify_commands = [\"cargo test\"]\n",
    )
    .unwrap();
    for extra in [
        vec!["--doctor"],
        vec!["--model-probe"],
        vec!["--plan-steps", "Create a small app"],
        vec!["--ultra-plan", "Create a small app"],
    ] {
        let cfg = config(dir.path(), &extra).unwrap();
        assert!(
            !cfg.field_sources.declared_verify.is_active(),
            "preset declaration must not apply to {extra:?}"
        );
    }

    let refused = config(dir.path(), &["--plan-run", "Create a small app"]).unwrap_err();
    let message = format!("{refused:#}");
    assert!(
        message.contains("preset `local` verify_commands"),
        "{message}"
    );
    assert!(!message.contains("--verify-cmd"), "{message}");

    let flag =
        no_preset_config(dir.path(), &["--verify-cmd", "cargo test", "--doctor"]).unwrap_err();
    let message = format!("{flag:#}");
    assert!(
        message.contains("--verify-cmd is not supported with --doctor"),
        "{message}"
    );
}

#[test]
fn invalid_preset_declaration_does_not_break_unrelated_actions() {
    let dir = tempfile::tempdir().unwrap();
    let config_dir = dir.path().join(".commandagent");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("config.toml"),
        "default_preset = \"local\"\n[preset.local]\nprovider = \"ollama\"\nmodel = \"m\"\nplanner_provider = \"ollama\"\nplanner_model = \"m\"\nverify_commands = [\"true\"]\n",
    )
    .unwrap();
    for extra in [
        vec!["--doctor"],
        vec!["--model-probe"],
        vec!["--plan-steps", "Create a small app"],
        vec!["--ultra-plan", "Create a small app"],
    ] {
        let cfg = config(dir.path(), &extra).unwrap();
        assert!(
            !cfg.field_sources.declared_verify.is_active(),
            "invalid preset declaration must not apply to {extra:?}"
        );
    }
    assert!(
        config(dir.path(), &["--prompt", "Create a small app"]).is_err(),
        "the invalid declaration is still validated when the action uses it"
    );
}

#[test]
fn plan_actions_are_refused_before_any_provider_call() {
    let dir = tempfile::tempdir().unwrap();
    for action in [
        vec!["--plan-run", "the goal"],
        vec!["--run-plan", "plan.yaml"],
        vec!["--run-ultra-plan", "ultra.yaml"],
    ] {
        let mut extra = vec!["--verify-cmd", "cargo test"];
        extra.extend(action.clone());
        assert!(
            no_preset_config(dir.path(), &extra).is_err(),
            "action should be refused: {action:?}"
        );
    }
}

#[test]
fn declaration_suppresses_direct_profile_inference_and_records_it() {
    let dir = tempfile::tempdir().unwrap();
    let inferred = no_preset_config(dir.path(), &["--prompt", "Build a Next.js app"]).unwrap();
    assert_eq!(inferred.profile, "nextjs");
    assert_eq!(inferred.profile_inference.unwrap().profile, "nextjs");

    let declared = no_preset_config(
        dir.path(),
        &[
            "--prompt",
            "Build a Next.js app",
            "--verify-cmd",
            "cargo test",
        ],
    )
    .unwrap();
    assert_eq!(declared.profile, "generic");
    assert!(declared.profile_inference.is_none());
    assert_eq!(
        declared
            .field_sources
            .declared_verify
            .suppressed_inference
            .unwrap()
            .profile,
        "nextjs"
    );
}
