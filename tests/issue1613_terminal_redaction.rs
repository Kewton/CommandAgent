//! Issue #1613 terminal redaction: path tests run in child processes with
//! made-up canary values. No real credential or environment mutation is used.

use std::path::PathBuf;
use std::process::{Command, Output};

const CANARY: &str = "H1613_CANARY_TERMINAL_7f3a2b";
const CANARY_EQUALS_END: &str = "Zk9QxLm4Rt7WvB2cQQ==";
const CANARY_EQUALS_MIDDLE: &str = "Lm4Rt7Wv=B2cQQZk9Qx";
const FIXED_UNAVAILABLE: &str = "message withheld (terminal redaction unavailable)";

fn scratch_root(label: &str) -> PathBuf {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/scratch/issue1613-tests")
        .join(format!("{}-{label}", std::process::id()));
    std::fs::create_dir_all(&root).expect("scratch root");
    root
}

fn commandagent() -> Command {
    Command::new(env!("CARGO_BIN_EXE_commandagent"))
}

fn run_clean(mut command: Command) -> Output {
    let explicit: Vec<(std::ffi::OsString, Option<std::ffi::OsString>)> = command
        .get_envs()
        .map(|(key, value)| (key.to_os_string(), value.map(|value| value.to_os_string())))
        .collect();
    let tmp = scratch_root("tmp");
    let path = std::env::var_os("PATH").unwrap_or_default();
    command
        .env_clear()
        .env("PATH", path)
        .env("HOME", scratch_root("home-placeholder"))
        .env("TMPDIR", tmp);
    for (key, value) in explicit {
        match value {
            Some(value) => {
                command.env(key, value);
            }
            None => {
                command.env_remove(key);
            }
        }
    }
    command
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run child")
}

fn assert_redacted(output: &Output, label: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stderr.contains(CANARY),
        "{label}: raw canary reached stderr:\n{stderr}"
    );
    assert!(
        !stdout.contains(CANARY),
        "{label}: raw canary reached stdout:\n{stdout}"
    );
    assert!(
        stderr.contains("<redacted>") || stderr.contains(FIXED_UNAVAILABLE),
        "{label}: no redaction marker in stderr:\n{stderr}"
    );
}

#[test]
fn entry_fails_closed_before_base_is_built() {
    const CANARY: &str = "H1613_UNBUILT_BASE_CANARY_2d7f";
    for mode in [
        commandagent::sensitive_data::RedactionMode::FinalError,
        commandagent::sensitive_data::RedactionMode::InPanic,
    ] {
        assert_eq!(
            commandagent::sensitive_data::redact_terminal_text(CANARY, mode),
            commandagent::sensitive_data::TerminalRedaction::Unavailable(
                FIXED_UNAVAILABLE.to_string()
            )
        );
    }
}

#[test]
fn cli_argument_error_redacts_registered_env_value() {
    let mut unknown = commandagent();
    unknown
        .arg(format!("--{CANARY}"))
        .env("OPENAI_API_KEY", CANARY);
    let unknown = run_clean(unknown);
    assert_eq!(unknown.status.code(), Some(2), "{unknown:?}");
    assert_redacted(&unknown, "unknown argument");

    let mut invalid_value = commandagent();
    invalid_value
        .args(["--provider", CANARY])
        .env("OPENAI_API_KEY", CANARY);
    let invalid_value = run_clean(invalid_value);
    assert_eq!(invalid_value.status.code(), Some(2), "{invalid_value:?}");
    assert_redacted(&invalid_value, "invalid provider value");
}

#[test]
fn cli_argument_error_redacts_key_prefix_before_first_equals() {
    for canary in [CANARY_EQUALS_END, CANARY_EQUALS_MIDDLE] {
        let head = canary.chars().take(8).collect::<String>();
        for argument in [format!("--{canary}"), format!("--provider={canary}")] {
            let mut command = commandagent();
            command.arg(&argument).env("OPENAI_API_KEY", canary);
            let output = run_clean(command);
            assert_eq!(output.status.code(), Some(2), "{output:?}");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                !stderr.contains(&head),
                "key head leaked for {argument}:\n{stderr}"
            );
            assert!(
                !stderr.contains(canary),
                "full key leaked for {argument}:\n{stderr}"
            );
            assert!(
                stderr.contains("<redacted>") || stderr.contains(FIXED_UNAVAILABLE),
                "no redaction marker for {argument}:\n{stderr}"
            );
        }
    }
}

#[test]
fn cli_api_key_env_argument_name_is_read_before_clap() {
    for arguments in [
        vec![
            "--api-key-env=MYKEY".to_string(),
            "--provider".to_string(),
            CANARY.to_string(),
        ],
        vec![
            "--api-key-env".to_string(),
            "MYKEY".to_string(),
            "--provider".to_string(),
            CANARY.to_string(),
        ],
    ] {
        let mut command = commandagent();
        command.args(&arguments).env("MYKEY", CANARY);
        let output = run_clean(command);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert_redacted(&output, "custom api key env argument");
    }
}

#[test]
fn cli_final_error_line_redacts_registered_env_value_before_scope() {
    let root = scratch_root("final-error");
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&workspace).expect("workspace");
    let missing = root.join(format!("{CANARY}.yaml"));
    let mut command = commandagent();
    command
        .args([
            "--cwd",
            workspace.to_str().expect("cwd"),
            "--state-dir",
            root.join("state").to_str().expect("state"),
            "--provider",
            "ollama",
            "--planner-provider",
            "ollama",
            "--model",
            "m",
            "--planner-model",
            "m",
            "--no-preset",
            "--yes",
            "--run-plan",
            missing.to_str().expect("plan"),
        ])
        .env("OPENAI_API_KEY", CANARY);
    let output = run_clean(command);
    assert!(
        !output.status.success(),
        "missing plan must fail: {output:?}"
    );
    assert_redacted(&output, "final error line");
    assert!(
        output.stderr.windows(6).any(|window| window == b"error:"),
        "missing final error prefix:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn main_first_statement_installs_process_hook() {
    for relative in ["src/main.rs", "src/bin/gui_server.rs"] {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(relative);
        let text = std::fs::read_to_string(&path).expect("read main source");
        let first = first_main_statement(&text);
        assert!(
            first.contains("install_process_panic_hook"),
            "{relative}: first main statement is not the hook install: {first:?}"
        );
    }
}

fn first_main_statement(text: &str) -> String {
    let mut lines = text.lines();
    let mut in_main = false;
    let mut collected = String::new();
    for line in &mut lines {
        let trimmed = line.trim();
        if !in_main {
            if trimmed.starts_with("fn main(") {
                in_main = true;
                collected.push_str(trimmed);
                if trimmed.contains('{') {
                    let after = trimmed.split_once('{').map(|(_, rest)| rest).unwrap_or("");
                    if !after.trim().is_empty() {
                        collected = after.trim().to_string();
                        if collected.contains(';') {
                            return collected;
                        }
                    } else {
                        collected.clear();
                    }
                }
            }
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with("//") {
            continue;
        }
        collected.push_str(trimmed);
        if trimmed.contains(';') {
            return collected;
        }
    }
    collected
}

#[test]
fn cli_clap_argument_error_matches_clap_render_with_and_without_color() {
    let error =
        commandagent::provider_cli::parse_from(["commandagent", "--provider", CANARY]).unwrap_err();
    let expected_plain = error.render().to_string().replace(CANARY, "<redacted>");
    let expected_ansi = error
        .render()
        .ansi()
        .to_string()
        .replace(CANARY, "<redacted>");

    let mut plain = commandagent();
    plain
        .args(["--provider", CANARY])
        .env("OPENAI_API_KEY", CANARY);
    let plain = run_clean(plain);
    let actual_plain = String::from_utf8_lossy(&plain.stderr).to_string();
    assert_eq!(actual_plain, expected_plain);
    assert!(!actual_plain.contains('\u{1b}'));
    assert_eq!(plain.status.code(), Some(2));

    let mut colored = commandagent();
    colored
        .args(["--provider", CANARY])
        .env("OPENAI_API_KEY", CANARY)
        .env("CLICOLOR_FORCE", "1");
    let colored = run_clean(colored);
    let actual_colored = String::from_utf8_lossy(&colored.stderr).to_string();
    assert_eq!(actual_colored, expected_ansi);
    assert!(actual_colored.contains('\u{1b}'), "{actual_colored:?}");
    assert_eq!(colored.status.code(), Some(2));
}

#[test]
fn cli_help_matches_clap_render_and_version_keeps_shape() {
    let mut help = commandagent();
    help.arg("--help");
    let help = run_clean(help);
    assert_eq!(help.status.code(), Some(0), "{help:?}");
    let rendered = commandagent::provider_cli::parse_from(["commandagent", "--help"])
        .unwrap_err()
        .render()
        .to_string();
    assert_eq!(String::from_utf8_lossy(&help.stdout), rendered);

    let mut version = commandagent();
    version.arg("--version");
    let version = run_clean(version);
    assert_eq!(version.status.code(), Some(0), "{version:?}");
    let stdout = String::from_utf8_lossy(&version.stdout);
    let line = stdout.trim_end();
    assert!(!line.contains('\n'), "version must be one line: {stdout:?}");
    assert!(line.starts_with("commandagent "), "{stdout:?}");
    assert!(line["commandagent ".len()..].contains('.'), "{stdout:?}");

    let mut completions = commandagent();
    completions.args(["--completions", "bash"]);
    let completions = run_clean(completions);
    assert_eq!(completions.status.code(), Some(0), "{completions:?}");
    assert!(!completions.stdout.is_empty());
}

#[test]
fn cli_error_in_empty_staging_window_redacts_base_value() {
    let root = scratch_root("staging-window");
    let workspace = root.join(format!("workspace-{CANARY}"));
    let config_dir = workspace.join(".commandagent");
    std::fs::create_dir_all(&config_dir).expect("config dir");
    std::fs::write(config_dir.join("config.toml"), "unknown_top_level = 1\n").expect("config file");
    let mut command = commandagent();
    command
        .args([
            "--cwd",
            workspace.to_str().expect("cwd"),
            "--state-dir",
            root.join("state").to_str().expect("state"),
            "--provider",
            "ollama",
            "--model",
            "m",
            "--no-preset",
        ])
        .env("OPENAI_API_KEY", CANARY);
    let output = run_clean(command);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert_redacted(&output, "staging-window error");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("unknown config key"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn short_credential_keeps_the_original_refusal_text() {
    let root = scratch_root("short-key");
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&workspace).expect("workspace");
    let mut command = commandagent();
    command
        .args([
            "--cwd",
            workspace.to_str().expect("cwd"),
            "--state-dir",
            root.join("state").to_str().expect("state"),
            "--provider",
            "openai",
            "--planner-provider",
            "ollama",
            "--model",
            "m",
            "--planner-model",
            "m",
            "--no-preset",
            "--yes",
            "--offline",
            "--prompt",
            "inspect",
        ])
        .env("OPENAI_API_KEY", "abc");
    let output = run_clean(command);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("refusing to register the credential value for OPENAI_API_KEY"),
        "{stderr}"
    );
    assert!(stderr.contains("shorter than 8 characters"), "{stderr}");
    assert!(!stderr.contains("message withheld"), "{stderr}");
}

#[cfg(unix)]
fn refused_store_home(label: &str, file_mode: u32, contents_size: usize) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let home = scratch_root(label).join("home");
    let store_dir = home.join(".commandagent");
    std::fs::create_dir_all(&store_dir).expect("store dir");
    let store = store_dir.join("credentials.env");
    std::fs::write(&store, "A".repeat(contents_size)).expect("store file");
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(file_mode))
        .expect("store file perms");
    home
}

#[cfg(unix)]
#[test]
fn valid_credentials_store_values_are_redacted_in_argument_error() {
    use std::os::unix::fs::PermissionsExt;
    const VALUE: &str = "H1613_STORE_CREDENTIAL_VALUE_7e4a";
    let home = scratch_root("valid-store").join("home");
    let store_dir = home.join(".commandagent");
    std::fs::create_dir_all(&store_dir).expect("store dir");
    let store = store_dir.join("credentials.env");
    std::fs::write(&store, format!("MY_ARBITRARY_KEY_NAME={VALUE}\n")).expect("store file");
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o600))
        .expect("store file perms");
    let head = &VALUE[..8];
    let mut command = commandagent();
    command.args(["--provider", VALUE]).env("HOME", &home);
    let output = run_clean(command);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains(VALUE), "store value leaked:\n{stderr}");
    assert!(!stderr.contains(head), "store value head leaked:\n{stderr}");
    assert!(
        stderr.contains("<redacted>") || stderr.contains(FIXED_UNAVAILABLE),
        "no redaction marker:\n{stderr}"
    );
    assert!(stderr.contains("invalid value '<redacted>'"), "{stderr}");
}

#[cfg(unix)]
#[test]
fn refused_store_mode_shows_fixed_sentence_and_reason() {
    let home = refused_store_home("store-mode-644", 0o644, 32);
    let mut command = commandagent();
    command
        .args(["--provider", "not-a-provider"])
        .env("HOME", &home);
    let output = run_clean(command);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("error: message withheld (terminal redaction unavailable: failed to read "),
        "{stderr}"
    );
    assert!(
        stderr.contains("credentials.env is accessible by group or others; use mode 0600"),
        "{stderr}"
    );
    assert!(!stderr.contains("invalid value"), "{stderr}");
}

#[cfg(unix)]
#[test]
fn too_large_store_shows_fixed_sentence_and_reason() {
    let home = refused_store_home("store-too-large", 0o600, (1024 * 1024) + 1);
    let mut command = commandagent();
    command
        .args(["--provider", "not-a-provider"])
        .env("HOME", &home);
    let output = run_clean(command);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("error: message withheld (terminal redaction unavailable: "),
        "{stderr}"
    );
    assert!(stderr.contains("exceeded the"), "{stderr}");
    assert!(stderr.contains("collection cap"), "{stderr}");
    assert!(!stderr.contains("invalid value"), "{stderr}");
}

#[cfg(feature = "gui")]
#[test]
fn gui_argument_error_redacts_registered_env_value() {
    let mut command = Command::new(env!("CARGO_BIN_EXE_gui_server"));
    command
        .arg(format!("--{CANARY}"))
        .env("OPENAI_API_KEY", CANARY);
    let output = run_clean(command);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert_redacted(&output, "gui argument error");
}

#[cfg(feature = "gui")]
#[test]
fn gui_argument_error_redacts_key_prefix_before_first_equals() {
    for canary in [CANARY_EQUALS_END, CANARY_EQUALS_MIDDLE] {
        let head = canary.chars().take(8).collect::<String>();
        let mut command = Command::new(env!("CARGO_BIN_EXE_gui_server"));
        command
            .arg(format!("--{canary}"))
            .env("OPENAI_API_KEY", canary)
            .env("HOME", scratch_root("gui-equals-home"));
        let output = run_clean(command);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !stderr.contains(&head),
            "gui key head leaked for --{canary}:\n{stderr}"
        );
        assert!(
            !stderr.contains(canary),
            "gui full key leaked for --{canary}:\n{stderr}"
        );
        assert!(
            stderr.contains("<redacted>") || stderr.contains(FIXED_UNAVAILABLE),
            "gui no redaction marker:\n{stderr}"
        );
    }
}

#[cfg(feature = "gui")]
#[test]
fn gui_argument_key_env_name_is_read_before_clap() {
    let mut command = Command::new(env!("CARGO_BIN_EXE_gui_server"));
    command
        .args([
            "--openai-compatible-api-key-env=GUI_KEY_NAME",
            "--port",
            CANARY,
        ])
        .env("GUI_KEY_NAME", CANARY)
        .env("HOME", scratch_root("gui-key-env-home"));
    let output = run_clean(command);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert_redacted(&output, "gui custom key env argument");
}

#[cfg(feature = "gui")]
#[test]
fn gui_final_error_line_redacts_registered_env_value() {
    let root = scratch_root("gui-final-error");
    let missing = root.join(CANARY);
    let mut command = Command::new(env!("CARGO_BIN_EXE_gui_server"));
    command
        .args(["--repository-root", missing.to_str().expect("root")])
        .env("OPENAI_API_KEY", CANARY);
    let output = run_clean(command);
    assert!(
        !output.status.success(),
        "missing repository root must fail: {output:?}"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains(CANARY), "raw canary:\n{stderr}");
    assert!(
        stderr.starts_with("Error:"),
        "Error prefix missing:\n{stderr}"
    );
    assert!(
        stderr.contains("<redacted>") || stderr.contains(FIXED_UNAVAILABLE),
        "no redaction marker:\n{stderr}"
    );
}

#[cfg(not(feature = "gui"))]
#[test]
fn gui_tests_require_gui_feature_notice() {
    // The gui_server binary target requires `--features gui`; these tests are
    // compiled and run when that feature is enabled, as with tests/gui_server.rs.
    assert!(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("src/bin/gui_server.rs")
            .is_file()
    );
}
