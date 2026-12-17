use std::process::Command;

use clap::Parser;
use commandagent::cli::Cli;
use commandagent::doctor::{CheckStatus, diagnose_cli};

const SECRET_ENV: &str = "ISSUE1355_DEFAULT_PRESET_SECRET";
const SECRET_VALUE: &str = "issue1355-default-preset-secret-12345";

fn run_child(name: &str, env: &[(&str, &str)]) -> bool {
    let home = tempfile::tempdir().unwrap();
    let exe = std::env::current_exe().unwrap();
    let mut command = Command::new(exe);
    command.args(["--exact", "--ignored", "--nocapture", name]);
    command.env("HOME", home.path());
    for (key, value) in env {
        command.env(key, value);
    }
    command.status().unwrap().success()
}

#[test]
fn default_preset_env_reference_is_rejected_without_leaking_to_doctor_json() {
    assert!(run_child(
        "default_preset_env_reference_child",
        &[(SECRET_ENV, SECRET_VALUE)]
    ));
}

#[test]
#[ignore]
fn default_preset_env_reference_child() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_string_lossy().into_owned();
    let state_dir = dir.path().join("state").to_string_lossy().into_owned();
    std::fs::create_dir_all(dir.path().join(".commandagent")).unwrap();
    std::fs::write(
        dir.path().join(".commandagent/config.toml"),
        format!("default_preset = \"${{{SECRET_ENV}}}\"\n"),
    )
    .unwrap();
    let cli = Cli::parse_from([
        "commandagent",
        "--cwd",
        &cwd,
        "--state-dir",
        &state_dir,
        "--doctor",
    ]);

    let report = diagnose_cli(&cli).unwrap();
    let preset = report
        .checks
        .iter()
        .find(|check| check.id == "config.preset")
        .expect("config.preset check");
    let json = report.render_json().unwrap();
    let human = report.render_human();
    assert_eq!(preset.status, CheckStatus::Fail);
    assert!(preset.details.get("name").is_none(), "{json}");
    assert!(
        !preset.message.contains("was not found"),
        "{}",
        preset.message
    );
    assert!(!json.contains(SECRET_VALUE), "{json}");
    assert!(!json.contains(SECRET_ENV), "{json}");
    assert!(!human.contains(SECRET_VALUE), "{human}");
}

#[test]
fn multiline_string_does_not_inject_a_fake_default_preset() {
    assert!(run_child("multiline_string_fake_default_preset_child", &[]));
}

#[test]
#[ignore]
fn multiline_string_fake_default_preset_child() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_string_lossy().into_owned();
    let state_dir = dir.path().join("state").to_string_lossy().into_owned();
    std::fs::create_dir_all(dir.path().join(".commandagent")).unwrap();
    std::fs::write(
        dir.path().join(".commandagent/config.toml"),
        "narration = \"\"\"\ndefault_preset = \"injected\"\n\"\"\"\n",
    )
    .unwrap();
    let cli = Cli::parse_from([
        "commandagent",
        "--cwd",
        &cwd,
        "--state-dir",
        &state_dir,
        "--doctor",
    ]);

    let report = diagnose_cli(&cli).unwrap();
    let json = report.render_json().unwrap();
    let human = report.render_human();
    assert!(!json.contains("injected"), "{json}");
    assert!(!human.contains("injected"), "{human}");
}

#[test]
fn triple_quoted_default_preset_is_not_a_preset_name() {
    assert!(run_child("triple_quoted_default_preset_child", &[]));
}

#[test]
#[ignore]
fn triple_quoted_default_preset_child() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_string_lossy().into_owned();
    let state_dir = dir.path().join("state").to_string_lossy().into_owned();
    std::fs::create_dir_all(dir.path().join(".commandagent")).unwrap();
    std::fs::write(
        dir.path().join(".commandagent/config.toml"),
        "default_preset = \"\"\"\nlocal\n\"\"\"\n",
    )
    .unwrap();
    let cli = Cli::parse_from([
        "commandagent",
        "--cwd",
        &cwd,
        "--state-dir",
        &state_dir,
        "--doctor",
    ]);

    let report = diagnose_cli(&cli).unwrap();
    let json = report.render_json().unwrap();
    let preset = report
        .checks
        .iter()
        .find(|check| check.id == "config.preset")
        .expect("config.preset check");
    assert_eq!(preset.status, CheckStatus::Fail);
    assert!(preset.details.get("name").is_none(), "{json}");
    assert!(
        !preset.message.contains("was not found"),
        "{}",
        preset.message
    );
}
