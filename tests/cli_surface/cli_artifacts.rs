use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use clap::Parser;
use commandagent::cli::Cli;
use commandagent::config::Config;

fn commandagent(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_commandagent"))
        .args(args)
        .output()
        .unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
}

#[derive(Clone, Copy)]
enum StubReply {
    Close,
    Body(&'static str),
}

struct StubServer {
    url: String,
    port: u16,
    accepted: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl StubServer {
    fn responding(body: &'static str) -> Self {
        Self::start(StubReply::Body(body))
    }

    fn closing() -> Self {
        Self::start(StubReply::Close)
    }

    fn port(&self) -> u16 {
        self.port
    }

    fn connections(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }

    fn start(reply: StubReply) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let url = format!("http://127.0.0.1:{port}");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let accepted = Arc::new(AtomicUsize::new(0));
        let accepted_count = Arc::clone(&accepted);
        let handle = std::thread::spawn(move || {
            while !stop_flag.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        accepted_count.fetch_add(1, Ordering::SeqCst);
                        stream.set_nonblocking(false).unwrap();
                        match reply {
                            StubReply::Close => drop(stream),
                            StubReply::Body(body) => {
                                let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                                let mut buffer = [0u8; 2048];
                                let _ = stream.read(&mut buffer);
                                let response = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                    body.len(),
                                    body
                                );
                                let _ = stream.write_all(response.as_bytes());
                                let _ = stream.flush();
                            }
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            url,
            port,
            accepted,
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for StubServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn run_init_config_env(
    directory: &Path,
    ollama_host: &str,
    lm_studio_host: &str,
    extra: &[&str],
    env: &[(&str, &str)],
) -> Output {
    let home = tempfile::tempdir().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_commandagent"));
    command
        .args([
            "--init-config",
            "--ollama-host",
            ollama_host,
            "--lm-studio-host",
            lm_studio_host,
        ])
        .args(extra)
        .current_dir(directory)
        .env("HOME", home.path())
        .env_remove("COMMANDINFER_BASE_URL")
        .env_remove("VLLM_BASE_URL");
    for (key, value) in env {
        command.env(key, value);
    }
    command.output().unwrap()
}

fn run_init_config(
    directory: &Path,
    ollama_host: &str,
    lm_studio_host: &str,
    extra: &[&str],
) -> Output {
    run_init_config_env(directory, ollama_host, lm_studio_host, extra, &[])
}

fn strict_config(directory: &Path, extra: &[&str]) -> Config {
    let mut args = vec!["commandagent", "--cwd", directory.to_str().unwrap()];
    args.extend_from_slice(extra);
    Config::from_cli(Cli::parse_from(args))
        .expect("strict config parser accepts the generated template")
}

#[test]
fn help_lists_completion_shells_and_man_generation() {
    let output = commandagent(&["--help"]);
    let text = stdout(&output);

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(text.contains("--completions <SHELL>"), "{text}");
    for shell in ["bash", "elvish", "fish", "powershell", "zsh"] {
        assert!(text.contains(shell), "missing {shell} in:\n{text}");
    }
    assert!(text.contains("--generate-man"), "{text}");
}

#[test]
fn completion_scripts_are_generated_to_stdout_for_supported_shells() {
    for shell in ["bash", "zsh", "fish", "powershell", "elvish"] {
        let output = commandagent(&["--completions", shell]);
        let generated = stdout(&output);
        let error = stderr(&output);
        assert!(output.status.success(), "{shell}: {error}");
        assert!(error.is_empty(), "{shell}: {error}");
        assert!(generated.contains("COMPLETE"), "{shell}: {generated}");
        assert!(generated.contains(shell), "{shell}: {generated}");
        assert!(generated.contains("commandagent"), "{shell}: {generated}");
    }
}

#[test]
fn invalid_completion_shell_has_clap_error_and_possible_values() {
    let output = commandagent(&["--completions", "tcsh"]);
    let error = stderr(&output);

    assert_eq!(output.status.code(), Some(2), "{error}");
    assert!(stdout(&output).is_empty());
    assert!(error.contains("invalid value 'tcsh'"), "{error}");
    assert!(error.contains("possible values"), "{error}");
    assert!(error.contains("bash"), "{error}");
    assert!(error.contains("zsh"), "{error}");
    assert!(error.contains("fish"), "{error}");
    assert!(error.contains("powershell"), "{error}");
}

#[test]
fn man_page_is_generated_to_stdout_from_the_cli_definition() {
    let output = commandagent(&["--generate-man"]);
    let generated = stdout(&output);
    let error = stderr(&output);

    assert!(output.status.success(), "{error}");
    assert!(error.is_empty(), "{error}");
    assert!(generated.contains(".TH commandagent 1"), "{generated}");
    assert!(generated.contains("\\-\\-completions"), "{generated}");
    assert!(generated.contains("\\-\\-generate\\-man"), "{generated}");
}

#[test]
fn artifact_generation_does_not_write_to_the_working_directory() {
    for args in [
        ["--completions", "bash"].as_slice(),
        ["--generate-man"].as_slice(),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_commandagent"))
            .args(args)
            .current_dir(directory.path())
            .output()
            .unwrap();

        assert!(output.status.success(), "{}", stderr(&output));
        assert!(
            fs::read_dir(directory.path()).unwrap().next().is_none(),
            "generation created a file for {args:?}"
        );
    }
}

#[test]
fn init_config_creates_a_template_once_without_overwriting() {
    let directory = tempfile::tempdir().unwrap();
    let closed_ollama = StubServer::closing();
    let closed_lm_studio = StubServer::closing();
    let first = run_init_config(
        directory.path(),
        &closed_ollama.url,
        &closed_lm_studio.url,
        &[],
    );
    assert!(first.status.success(), "{}", stderr(&first));
    assert!(stderr(&first).is_empty(), "{}", stderr(&first));

    let path = directory.path().join(".commandagent/config.toml");
    let original = fs::read_to_string(&path).unwrap();
    let parsed = original.parse::<toml::Value>().unwrap();
    assert!(!original.contains("qwen3.6:27b-coding-nvfp4"), "{original}");
    assert!(parsed.get("default_preset").is_none(), "{original}");
    assert!(
        original.contains("# default_preset = \"default\""),
        "{original}"
    );
    assert!(original.contains("# [preset.default]"), "{original}");
    assert!(
        original.contains("# model = \"<your-model>\""),
        "{original}"
    );
    assert!(original.contains("commandagent --init"), "{original}");
    let config = strict_config(directory.path(), &["--no-preset"]);
    assert!(!config.model.is_empty());

    let second = run_init_config(
        directory.path(),
        &closed_ollama.url,
        &closed_lm_studio.url,
        &[],
    );
    assert_eq!(second.status.code(), Some(1), "{}", stderr(&second));
    assert!(stderr(&second).contains("refusing to overwrite"));
    assert_eq!(fs::read_to_string(path).unwrap(), original);
}

#[test]
fn init_config_writes_detected_ollama_model() {
    let directory = tempfile::tempdir().unwrap();
    let ollama = StubServer::responding(r#"{"models":[{"name":"mock-ollama:latest"}]}"#);
    let closed_lm_studio = StubServer::closing();
    let output = run_init_config(directory.path(), &ollama.url, &closed_lm_studio.url, &[]);
    assert!(output.status.success(), "{}", stderr(&output));

    let contents = fs::read_to_string(directory.path().join(".commandagent/config.toml")).unwrap();
    assert!(!contents.contains("qwen3.6:27b-coding-nvfp4"), "{contents}");
    let parsed = contents.parse::<toml::Value>().unwrap();
    assert_eq!(parsed["default_preset"].as_str(), Some("default"));
    assert_eq!(
        parsed["preset"]["default"]["provider"].as_str(),
        Some("ollama")
    );
    assert_eq!(
        parsed["preset"]["default"]["model"].as_str(),
        Some("mock-ollama:latest")
    );
    let config = strict_config(directory.path(), &[]);
    assert_eq!(config.model, "mock-ollama:latest");
}

#[test]
fn init_config_writes_detected_lm_studio_model_with_base_url() {
    let directory = tempfile::tempdir().unwrap();
    let closed_ollama = StubServer::closing();
    let lm_studio = StubServer::responding(r#"{"data":[{"id":"mock-lm-model"}]}"#);
    let output = run_init_config(directory.path(), &closed_ollama.url, &lm_studio.url, &[]);
    assert!(output.status.success(), "{}", stderr(&output));

    let contents = fs::read_to_string(directory.path().join(".commandagent/config.toml")).unwrap();
    let parsed = contents.parse::<toml::Value>().unwrap();
    assert_eq!(parsed["default_preset"].as_str(), Some("default"));
    assert_eq!(
        parsed["preset"]["default"]["provider"].as_str(),
        Some("openai-compatible")
    );
    assert_eq!(
        parsed["preset"]["default"]["base_url"].as_str(),
        Some(lm_studio.url.as_str())
    );
    assert_eq!(
        parsed["preset"]["default"]["model"].as_str(),
        Some("mock-lm-model")
    );
    let config = strict_config(directory.path(), &[]);
    assert_eq!(config.model, "mock-lm-model");
}

#[test]
fn init_config_offline_probes_loopback_mock() {
    let directory = tempfile::tempdir().unwrap();
    let ollama = StubServer::responding(r#"{"models":[{"name":"mock-offline:latest"}]}"#);
    let closed_lm_studio = StubServer::closing();
    let output = run_init_config(
        directory.path(),
        &ollama.url,
        &closed_lm_studio.url,
        &["--offline"],
    );
    assert!(output.status.success(), "{}", stderr(&output));

    let contents = fs::read_to_string(directory.path().join(".commandagent/config.toml")).unwrap();
    let parsed = contents.parse::<toml::Value>().unwrap();
    assert_eq!(
        parsed["preset"]["default"]["model"].as_str(),
        Some("mock-offline:latest")
    );
}

#[test]
fn init_config_rejects_invalid_host_urls_without_writing() {
    for (flag, invalid) in [
        ("--ollama-host", "not a url"),
        ("--lm-studio-host", "ftp://127.0.0.1:1234"),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let stub = StubServer::closing();
        let mut command = Command::new(env!("CARGO_BIN_EXE_commandagent"));
        command
            .current_dir(directory.path())
            .env("HOME", home.path());
        if flag == "--ollama-host" {
            command.args([
                "--init-config",
                "--ollama-host",
                invalid,
                "--lm-studio-host",
                &stub.url,
            ]);
        } else {
            command.args([
                "--init-config",
                "--ollama-host",
                &stub.url,
                "--lm-studio-host",
                invalid,
            ]);
        }
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
        let error = stderr(&output);
        assert!(error.contains(flag), "{error}");
        assert!(!directory.path().join(".commandagent").exists());
    }
}

#[test]
fn init_config_probes_commandinfer_environment_host_and_writes_preset() {
    let directory = tempfile::tempdir().unwrap();
    let commandinfer = StubServer::responding(
        r#"{"data":[{"id":"env-commandinfer:latest","max_model_len":8192}]}"#,
    );
    let closed_ollama = StubServer::closing();
    let closed_lm_studio = StubServer::closing();
    let output = run_init_config_env(
        directory.path(),
        &closed_ollama.url,
        &closed_lm_studio.url,
        &[],
        &[("COMMANDINFER_BASE_URL", commandinfer.url.as_str())],
    );
    let combined = format!("{}{}", stdout(&output), stderr(&output));
    assert!(output.status.success(), "{combined}");
    assert!(
        commandinfer.connections() >= 1,
        "init-config did not probe COMMANDINFER_BASE_URL"
    );
    assert!(!combined.contains(&commandinfer.url), "{combined}");
    assert!(
        !combined.contains(&format!("127.0.0.1:{}", commandinfer.port())),
        "{combined}"
    );

    let contents = fs::read_to_string(directory.path().join(".commandagent/config.toml")).unwrap();
    let parsed = contents.parse::<toml::Value>().unwrap();
    assert_eq!(
        parsed["default_preset"].as_str(),
        Some("default"),
        "{contents}"
    );
    assert_eq!(
        parsed["preset"]["default"]["provider"].as_str(),
        Some("commandinfer"),
        "{contents}"
    );
    assert_eq!(
        parsed["preset"]["default"]["base_url"].as_str(),
        Some("${COMMANDINFER_BASE_URL}"),
        "{contents}"
    );
    assert_eq!(
        parsed["preset"]["default"]["model"].as_str(),
        Some("env-commandinfer:latest"),
        "{contents}"
    );
    assert_eq!(
        parsed["preset"]["default"]["context_budget"].as_integer(),
        Some(6144),
        "{contents}"
    );
    assert!(!contents.contains(&commandinfer.url), "{contents}");
}

#[test]
fn init_config_never_connects_to_vllm_environment_host() {
    let directory = tempfile::tempdir().unwrap();
    let vllm = StubServer::responding(r#"{"data":[{"id":"env-vllm:latest"}]}"#);
    let closed_ollama = StubServer::closing();
    let closed_lm_studio = StubServer::closing();
    let output = run_init_config_env(
        directory.path(),
        &closed_ollama.url,
        &closed_lm_studio.url,
        &[],
        &[("VLLM_BASE_URL", vllm.url.as_str())],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(vllm.connections(), 0);
    let contents = fs::read_to_string(directory.path().join(".commandagent/config.toml")).unwrap();
    let parsed = contents.parse::<toml::Value>().unwrap();
    assert!(parsed.get("default_preset").is_none(), "{contents}");
    assert!(
        contents.contains("# default_preset = \"default\""),
        "{contents}"
    );
}

#[test]
fn init_config_offline_skips_non_loopback_commandinfer_and_never_echoes_url_or_credentials() {
    let directory = tempfile::tempdir().unwrap();
    let commandinfer = StubServer::responding(r#"{"data":[{"id":"env-commandinfer:latest"}]}"#);
    let closed_ollama = StubServer::closing();
    let closed_lm_studio = StubServer::closing();
    let non_loopback = format!("http://0.0.0.0:{}", commandinfer.port());
    let output = run_init_config_env(
        directory.path(),
        &closed_ollama.url,
        &closed_lm_studio.url,
        &["--offline"],
        &[("COMMANDINFER_BASE_URL", non_loopback.as_str())],
    );
    let combined = format!("{}{}", stdout(&output), stderr(&output));
    assert!(output.status.success(), "{combined}");
    assert_eq!(commandinfer.connections(), 0);
    assert!(!combined.contains("0.0.0.0"), "{combined}");
    assert!(!combined.contains(&non_loopback), "{combined}");
    let contents = fs::read_to_string(directory.path().join(".commandagent/config.toml")).unwrap();
    assert!(
        contents.contains("# default_preset = \"default\""),
        "{contents}"
    );

    let directory = tempfile::tempdir().unwrap();
    let credential_url = format!(
        "http://user:issue1516-secret@0.0.0.0:{}",
        commandinfer.port()
    );
    let output = run_init_config_env(
        directory.path(),
        &closed_ollama.url,
        &closed_lm_studio.url,
        &["--offline"],
        &[("COMMANDINFER_BASE_URL", credential_url.as_str())],
    );
    let combined = format!("{}{}", stdout(&output), stderr(&output));
    assert!(!output.status.success(), "{combined}");
    assert_eq!(commandinfer.connections(), 0);
    assert!(
        combined.contains("COMMANDINFER_BASE_URL must be an http(s) base URL without credentials"),
        "{combined}"
    );
    assert!(!combined.contains("issue1516-secret"), "{combined}");
    assert!(!combined.contains("0.0.0.0"), "{combined}");
    assert!(!directory.path().join(".commandagent/config.toml").exists());
}

#[test]
fn init_config_falls_back_to_placeholder_for_unusable_model_ids() {
    let directory = tempfile::tempdir().unwrap();
    let ollama = StubServer::responding(r#"{"models":[{"name":"bad\nmodel"}]}"#);
    let closed_lm_studio = StubServer::closing();
    let output = run_init_config(directory.path(), &ollama.url, &closed_lm_studio.url, &[]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(ollama.connections() >= 1);

    let contents = fs::read_to_string(directory.path().join(".commandagent/config.toml")).unwrap();
    let parsed = contents.parse::<toml::Value>().unwrap();
    assert!(parsed.get("default_preset").is_none(), "{contents}");
    assert!(parsed.get("preset").is_none(), "{contents}");
    assert!(
        contents.contains("# default_preset = \"default\""),
        "{contents}"
    );
    assert!(contents.contains("# [preset.default]"), "{contents}");
    assert!(contents.contains("commandagent --init"), "{contents}");
}

#[test]
fn init_config_run_budget_prevents_probing() {
    let directory = tempfile::tempdir().unwrap();
    let ollama = StubServer::responding(r#"{"models":[{"name":"mock-budget:latest"}]}"#);
    let lm_studio = StubServer::responding(r#"{"data":[{"id":"mock-budget-lm"}]}"#);
    let output = run_init_config_env(
        directory.path(),
        &ollama.url,
        &lm_studio.url,
        &[],
        &[("COMMANDAGENT_RUN_BUDGET", "1")],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(ollama.connections(), 0);
    assert_eq!(lm_studio.connections(), 0);

    let contents = fs::read_to_string(directory.path().join(".commandagent/config.toml")).unwrap();
    let parsed = contents.parse::<toml::Value>().unwrap();
    assert!(parsed.get("default_preset").is_none(), "{contents}");
    assert!(
        contents.contains("# default_preset = \"default\""),
        "{contents}"
    );
}

#[test]
fn init_config_offline_skips_non_loopback_hosts_without_connecting() {
    let directory = tempfile::tempdir().unwrap();
    let ollama = StubServer::responding(r#"{"models":[{"name":"mock-remote:latest"}]}"#);
    let closed_lm_studio = StubServer::closing();
    let non_loopback = format!("http://0.0.0.0:{}", ollama.port());
    let output = run_init_config(
        directory.path(),
        &non_loopback,
        &closed_lm_studio.url,
        &["--offline"],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(ollama.connections(), 0);

    let contents = fs::read_to_string(directory.path().join(".commandagent/config.toml")).unwrap();
    let parsed = contents.parse::<toml::Value>().unwrap();
    assert!(parsed.get("default_preset").is_none(), "{contents}");
    assert!(
        contents.contains("# default_preset = \"default\""),
        "{contents}"
    );
}
