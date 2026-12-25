//! Issue #1219: config file readers must not silently skip a `config.toml`
//! file whose value fails validation and fall through to a lower layer or the
//! default, while keeping unused lower-layer `${ENV}` expansion and unselected
//! `[preset.*]` validation separated from top-level key resolution.
//!
//! Every `commandagent` invocation runs in an isolated child process with a
//! cleared environment, a temporary `HOME`, and a temporary workspace. Provider
//! call detection uses a real loopback `TcpListener` held open for the full
//! child lifetime and drained after child exit.

use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use clap::Parser;
use commandagent::cli::Cli;
use commandagent::config::{Config, NarrationMode, PlanPreset, PromptLayout};

const CHILD_ENV: &str = "COMMANDAGENT_ISSUE1219_CHILD_CASE";
const CHILD_TEST: &str = "child_case";
const OK: &str = "ISSUE1219_OK";
const LOWER_SECRET_ENV: &str = "COMMANDAGENT_ISSUE1219_LOWER_ENV";
const LOWER_SECRET_VALUE: &str = "SYNTHETIC_CANARY_LOWER_ENV_1219";

struct CliOutput {
    code: Option<i32>,
    stdout: String,
    stderr: String,
    temp_paths: Vec<String>,
}

/// Exact textual forms of `root`: the path as given, its canonical form, and
/// the macOS `/private`-prefixed or stripped counterpart of each.
fn temporary_path_forms(root: &Path) -> Vec<String> {
    let mut bases = vec![root.to_string_lossy().into_owned()];
    if let Ok(canonical) = fs::canonicalize(root) {
        let canonical = canonical.to_string_lossy().into_owned();
        if !bases.contains(&canonical) {
            bases.push(canonical);
        }
    }
    let mut forms = Vec::new();
    for base in bases {
        if base.is_empty() {
            continue;
        }
        let alternate = if let Some(stripped) = base.strip_prefix("/private/") {
            format!("/{stripped}")
        } else if base.starts_with('/') {
            format!("/private{base}")
        } else {
            String::new()
        };
        for form in [base, alternate] {
            if !form.is_empty() && !forms.contains(&form) {
                forms.push(form);
            }
        }
    }
    forms.sort_by_key(|form| std::cmp::Reverse(form.len()));
    forms
}

/// Removes only the exact temporary directory path strings, leaving every
/// other character on the line intact.
fn strip_temporary_paths(text: &str, temp_paths: &[String]) -> String {
    let mut stripped = text.to_string();
    for path in temp_paths {
        stripped = stripped.replace(path, "<TEMP_DIR>");
    }
    stripped
}

fn write_files(root: &Path, files: &[(&str, &str)]) {
    fs::create_dir_all(root.join("home")).unwrap();
    fs::create_dir_all(root.join("work/ext")).unwrap();
    fs::create_dir_all(root.join("work/ext-cli")).unwrap();
    fs::create_dir_all(root.join("state")).unwrap();
    for (rel, content) in files {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
}

fn run_commandagent_with_env(
    root: &Path,
    extra_args: &[&str],
    extra_env: &[(&str, &str)],
) -> CliOutput {
    let temp_paths = temporary_path_forms(root);
    let work = root.join("work");
    let state = root.join("state");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_commandagent"));
    cmd.args(["--cwd", work.to_str().unwrap()])
        .args(["--state-dir", state.to_str().unwrap()])
        .args(extra_args)
        .env_clear()
        .env("HOME", root.join("home"))
        .current_dir(&work);
    for &(key, value) in extra_env {
        cmd.env(key, value);
    }
    let output = cmd.output().expect("run commandagent");
    CliOutput {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        temp_paths,
    }
}

fn run_commandagent(root: &Path, extra_args: &[&str]) -> CliOutput {
    run_commandagent_with_env(root, extra_args, &[])
}

fn run_child_config_case(case: &str, files: &[(&str, &str)]) -> String {
    let dir = tempfile::tempdir().expect("tempdir");
    write_files(dir.path(), files);
    let output = Command::new(std::env::current_exe().expect("test binary"))
        .args(["--exact", CHILD_TEST, "--nocapture", "--test-threads=1"])
        .env_clear()
        .env("HOME", dir.path().join("home"))
        .env(CHILD_ENV, case)
        .current_dir(dir.path().join("work"))
        .output()
        .expect("run child test");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("1 passed") && stdout.contains(OK),
        "child case `{case}` failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    stdout
}

fn read_http_body(stream: &mut TcpStream) -> String {
    stream.set_nonblocking(false).expect("blocking stream");
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut header_end = None;
    let mut content_length = 0usize;
    loop {
        let n = stream.read(&mut chunk).expect("read request");
        if n == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..n]);
        if header_end.is_none()
            && let Some(pos) = buffer.windows(4).position(|w| w == b"\r\n\r\n")
        {
            let end = pos + 4;
            header_end = Some(end);
            let headers = String::from_utf8_lossy(&buffer[..end]);
            content_length = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.trim()
                        .eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
        }
        if let Some(end) = header_end
            && buffer.len() >= end + content_length
        {
            break;
        }
    }
    let body = match header_end {
        Some(end) => String::from_utf8_lossy(&buffer[end..end + content_length]).into_owned(),
        None => String::from_utf8_lossy(&buffer).into_owned(),
    };
    let reply = r#"{"id":"c-1219","object":"chat.completion","model":"test-model","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#;
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
        reply.len()
    )
    .expect("write response");
    stream.flush().expect("flush response");
    body
}

struct ProbeState {
    requests: Vec<String>,
    accept_errors: Vec<String>,
}

struct ProbeListener {
    addr: SocketAddr,
    listener: Option<TcpListener>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<ProbeState>>,
}

struct ProbeOutcome {
    requests: Vec<String>,
    accept_errors: Vec<String>,
}

impl ProbeOutcome {
    fn assert_no_accept_errors(&self) {
        assert!(
            self.accept_errors.is_empty(),
            "listener encountered accept error(s): {:?}",
            self.accept_errors
        );
    }

    fn assert_zero_connections(&self) {
        self.assert_no_accept_errors();
        assert!(
            self.requests.is_empty(),
            "expected 0 provider connections, got {}: {:?}",
            self.requests.len(),
            self.requests
        );
    }
}

impl ProbeListener {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).expect("nonblocking");
        let listener_clone = listener.try_clone().expect("clone listener");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            let mut state = ProbeState {
                requests: Vec::new(),
                accept_errors: Vec::new(),
            };
            while !stop_flag.load(Ordering::Acquire) {
                match listener_clone.accept() {
                    Ok((mut stream, _)) => state.requests.push(read_http_body(&mut stream)),
                    Err(err) if err.kind() == ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(err) => {
                        state.accept_errors.push(err.to_string());
                        break;
                    }
                }
            }
            state
        });
        Self {
            addr,
            listener: Some(listener),
            stop,
            handle: Some(handle),
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}/v1", self.addr)
    }

    /// Stops the background accept loop after the child process exits, then
    /// drains any remaining connections queued in the listener backlog.
    fn finish(mut self) -> ProbeOutcome {
        self.stop.store(true, Ordering::Release);
        let mut state = self
            .handle
            .take()
            .expect("join handle")
            .join()
            .expect("listener thread");
        let listener = self.listener.take().expect("listener");
        loop {
            match listener.accept() {
                Ok((mut stream, _)) => state.requests.push(read_http_body(&mut stream)),
                Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                Err(err) => {
                    state.accept_errors.push(err.to_string());
                    break;
                }
            }
        }
        ProbeOutcome {
            requests: state.requests,
            accept_errors: state.accept_errors,
        }
    }
}

fn run_against_probe(
    files: &[(&str, &str)],
    extra_args: &[&str],
    extra_env: &[(&str, &str)],
) -> (CliOutput, ProbeOutcome) {
    run_against_probe_prepared(|_| {}, files, extra_args, extra_env)
}

/// The same, with a hook that creates directories under the temp root first.
fn run_against_probe_prepared(
    prepare: impl FnOnce(&Path),
    files: &[(&str, &str)],
    extra_args: &[&str],
    extra_env: &[(&str, &str)],
) -> (CliOutput, ProbeOutcome) {
    let dir = tempfile::tempdir().expect("tempdir");
    run_against_probe_in_root(dir.path(), prepare, files, extra_args, extra_env)
}

/// The same, using `root` as the temporary root created by the caller.
fn run_against_probe_in_root(
    root: &Path,
    prepare: impl FnOnce(&Path),
    files: &[(&str, &str)],
    extra_args: &[&str],
    extra_env: &[(&str, &str)],
) -> (CliOutput, ProbeOutcome) {
    write_files(root, files);
    prepare(root);
    let probe = ProbeListener::start();
    let base_url = probe.base_url();
    let mut args = vec![
        "--provider",
        "openai-compatible",
        "--model",
        "test-model",
        "--base-url",
        &base_url,
        "--prompt",
        "hello",
        "--yes",
    ];
    args.extend_from_slice(extra_args);
    let out = run_commandagent_with_env(root, &args, extra_env);
    let outcome = probe.finish();
    (out, outcome)
}

fn assert_diagnostic(
    out: &CliOutput,
    expected_file: &str,
    expected_line: usize,
    expected_key: &str,
    forbidden_values: &[&str],
) {
    assert_eq!(
        out.code,
        Some(2),
        "expected exit code 2 for `{expected_key}`, got {:?}\nstdout: {}\nstderr: {}",
        out.code,
        out.stdout,
        out.stderr
    );
    let location = format!("{expected_file}:{expected_line}");
    assert!(
        out.stderr.contains(&location),
        "diagnostic for `{expected_key}` missing `{location}`:\n{}",
        out.stderr
    );
    assert!(
        out.stderr.contains(expected_key),
        "diagnostic missing key `{expected_key}`:\n{}",
        out.stderr
    );
    let stdout = strip_temporary_paths(&out.stdout, &out.temp_paths);
    let stderr = strip_temporary_paths(&out.stderr, &out.temp_paths);
    for forbidden in forbidden_values {
        assert!(
            !stderr.contains(forbidden) && !stdout.contains(forbidden),
            "diagnostic leaked offending value `{forbidden}`:\n{}",
            out.stderr
        );
    }
}

#[test]
fn fixed_temp_dir_name_containing_forbidden_value_does_not_fail_diagnostic() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join(".tmpSfUr99");
    let (out, outcome) = run_against_probe_in_root(
        &root,
        |_| {},
        &[("work/.commandagent/config.toml", "extension_root = 99\n")],
        &[],
        &[],
    );
    outcome.assert_zero_connections();
    assert_diagnostic(
        &out,
        ".commandagent/config.toml",
        1,
        "extension_root",
        &["99"],
    );
}

#[test]
fn temp_directory_paths_in_stdout_and_stderr_are_ignored() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join(".tmpSfUr99");
    fs::create_dir_all(&root).unwrap();
    let plain = root.join("work/.commandagent/config.toml");
    let canonical = fs::canonicalize(&root)
        .unwrap()
        .join("work/.commandagent/config.toml");
    let out = CliOutput {
        code: Some(2),
        stdout: format!("{}:1 extension_root diagnostic\n", canonical.display()),
        stderr: format!("{}:1 extension_root diagnostic\n", plain.display()),
        temp_paths: temporary_path_forms(&root),
    };
    assert_diagnostic(
        &out,
        ".commandagent/config.toml",
        1,
        "extension_root",
        &["99"],
    );
}

#[test]
#[should_panic(expected = "diagnostic leaked offending value `99`")]
fn forbidden_value_on_same_line_as_temp_path_in_stderr_is_still_detected() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join(".tmpSfUr99");
    let path = root.join("work/.commandagent/config.toml");
    let out = CliOutput {
        code: Some(2),
        stdout: String::new(),
        stderr: format!("{}:1 extension_root leaked 99\n", path.display()),
        temp_paths: temporary_path_forms(&root),
    };
    assert_diagnostic(
        &out,
        ".commandagent/config.toml",
        1,
        "extension_root",
        &["99"],
    );
}

#[test]
#[should_panic(expected = "diagnostic leaked offending value `99`")]
fn forbidden_value_on_same_line_as_temp_path_in_stdout_is_still_detected() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join(".tmpSfUr99");
    let path = root.join("work/.commandagent/config.toml");
    let out = CliOutput {
        code: Some(2),
        stdout: format!("{}:1 extension_root leaked 99\n", path.display()),
        stderr: format!("{}:1 extension_root diagnostic\n", path.display()),
        temp_paths: temporary_path_forms(&root),
    };
    assert_diagnostic(
        &out,
        ".commandagent/config.toml",
        1,
        "extension_root",
        &["99"],
    );
}

#[test]
fn probe_listener_detects_provider_connection_on_valid_config() {
    let (out, outcome) = run_against_probe(
        &[(
            "work/.commandagent/config.toml",
            "narration = \"quiet\"\nfooter = \"off\"\n",
        )],
        &[],
        &[],
    );
    outcome.assert_no_accept_errors();
    assert_eq!(
        out.code,
        Some(0),
        "valid run failed:\nstdout: {}\nstderr: {}",
        out.stdout,
        out.stderr
    );
    assert!(
        !outcome.requests.is_empty(),
        "positive control expected at least 1 provider connection"
    );
}

#[test]
fn invalid_top_level_values_stop_before_provider_call_and_do_not_fall_through() {
    let cases: &[(&str, &str, &str, &[&str])] = &[
        (
            "extension_root",
            "extension_root = 12345\n",
            "extension_root = \"extensions\"\n",
            &["12345"],
        ),
        (
            "narration",
            "narration = \"CANARY_LOUD\"\n",
            "narration = \"quiet\"\n",
            &["CANARY_LOUD"],
        ),
        (
            "footer",
            "footer = \"CANARY_BLINK\"\n",
            "footer = \"off\"\n",
            &["CANARY_BLINK"],
        ),
        (
            "stream",
            "stream = \"CANARY_YES\"\n",
            "stream = \"on\"\n",
            &["CANARY_YES"],
        ),
        (
            "prompt_layout",
            "prompt_layout = \"CANARY_MODERN\"\n",
            "prompt_layout = \"stable\"\n",
            &["CANARY_MODERN"],
        ),
        (
            "plan_preset",
            "plan_preset = \"CANARY_ALWAYS\"\n",
            "plan_preset = \"profile\"\n",
            &["CANARY_ALWAYS"],
        ),
        (
            "request_pattern",
            "request_pattern = \"CANARY_AUTO\"\n",
            "request_pattern = \"off\"\n",
            &["CANARY_AUTO"],
        ),
        (
            "request_pattern_threshold",
            "request_pattern_threshold = 1.75\n",
            "request_pattern_threshold = 0.5\n",
            &["1.75"],
        ),
    ];

    for &(key, invalid_line, valid_fallback, forbidden) in cases {
        let invalid_with_comment = format!("# header comment\n{invalid_line}");
        let (out, outcome) = run_against_probe(
            &[
                ("work/.commandagent/config.toml", &invalid_with_comment),
                ("home/.commandagent/config.toml", valid_fallback),
                ("work/.anvil/config", valid_fallback),
            ],
            &[],
            &[],
        );
        outcome.assert_zero_connections();
        assert_diagnostic(&out, ".commandagent/config.toml", 2, key, forbidden);
    }
}

#[test]
fn invalid_non_string_and_unset_env_top_level_values_fail_startup() {
    for (content, key) in [
        ("footer = false\n", "footer"),
        ("stream = true\n", "stream"),
        (
            "extension_root = \"${COMMANDAGENT_ISSUE1219_UNSET_EXT_ROOT}\"\n",
            "extension_root",
        ),
    ] {
        let (out, outcome) =
            run_against_probe(&[("work/.commandagent/config.toml", content)], &[], &[]);
        outcome.assert_zero_connections();
        assert_diagnostic(&out, ".commandagent/config.toml", 1, key, &[]);
    }
}

#[test]
fn overridden_lower_layer_does_not_block_while_active_invalid_layer_fails() {
    // Part A: when an upper layer or CLI overrides all keys, invalid values in
    // unused lower layers are not consulted and do not fail startup.
    let upper_valid = "\
extension_root = \"ext\"
narration = \"quiet\"
footer = \"off\"
stream = \"off\"
prompt_layout = \"stable\"
plan_preset = \"none\"
request_pattern = \"off\"
request_pattern_threshold = 0.5
";
    let (out, outcome) = run_against_probe(
        &[
            ("work/.commandagent/config.toml", upper_valid),
            (
                "home/.anvil/config.toml",
                "extension_root = 99\nnarration = \"CANARY_LOUD\"\nfooter = \"CANARY_BLINK\"\nstream = \"CANARY_YES\"\nprompt_layout = \"CANARY_MODERN\"\nplan_preset = \"CANARY_ALWAYS\"\n",
            ),
        ],
        &[
            "--extension-root",
            "ext-cli",
            "--quiet",
            "--no-footer",
            "--stream",
            "off",
            "--prompt-layout",
            "legacy",
            "--plan-preset",
            "profile",
            "--request-pattern",
            "off",
        ],
        &[],
    );
    outcome.assert_no_accept_errors();
    assert_eq!(out.code, Some(0), "stderr: {}", out.stderr);
    assert!(!outcome.requests.is_empty());

    // Part B: when the upper layer omits a key and the active lower layer sets
    // an invalid value for that key, startup fails without falling through to a
    // still-lower config.toml or legacy extensionless config.
    let active_lower_cases: &[(&str, &str, &str, &[&str])] = &[
        (
            "extension_root",
            "extension_root = 99\n",
            "extension_root = \"ext\"\n",
            &["99"],
        ),
        (
            "narration",
            "narration = \"CANARY_LOUD\"\n",
            "narration = \"quiet\"\n",
            &["CANARY_LOUD"],
        ),
        (
            "footer",
            "footer = \"CANARY_BLINK\"\n",
            "footer = \"off\"\n",
            &["CANARY_BLINK"],
        ),
        (
            "stream",
            "stream = \"CANARY_YES\"\n",
            "stream = \"off\"\n",
            &["CANARY_YES"],
        ),
        (
            "prompt_layout",
            "prompt_layout = \"CANARY_MODERN\"\n",
            "prompt_layout = \"stable\"\n",
            &["CANARY_MODERN"],
        ),
        (
            "plan_preset",
            "plan_preset = \"CANARY_ALWAYS\"\n",
            "plan_preset = \"none\"\n",
            &["CANARY_ALWAYS"],
        ),
    ];

    for &(key, invalid_line, valid_fallback, forbidden) in active_lower_cases {
        let (out, outcome) = run_against_probe(
            &[
                ("work/.commandagent/config.toml", "# omits key\n"),
                ("home/.commandagent/config.toml", invalid_line),
                ("home/.anvil/config.toml", valid_fallback),
                ("work/.anvil/config", valid_fallback),
            ],
            &[],
            &[],
        );
        outcome.assert_zero_connections();
        assert_diagnostic(&out, "home/.commandagent/config.toml", 1, key, forbidden);
    }
}

#[test]
fn unselected_preset_invalid_value_does_not_block_startup_and_keeps_top_level() {
    let config = "footer = \"off\"\n\n[preset.unused]\nprovider = \"CANARY_BAD_PROVIDER\"\n";
    let (out, outcome) = run_against_probe(&[("work/.commandagent/config.toml", config)], &[], &[]);
    outcome.assert_no_accept_errors();
    assert_eq!(out.code, Some(0), "stderr: {}", out.stderr);
    assert!(!outcome.requests.is_empty());

    // Top-level `footer = "off"` in the same file is still applied.
    run_child_config_case(
        "unselected-preset-keeps-top-level",
        &[("work/.commandagent/config.toml", config)],
    );

    // Selecting that preset still rejects the invalid preset value.
    let (selected_out, selected_outcome) = run_against_probe(
        &[("work/.commandagent/config.toml", config)],
        &["--preset", "unused"],
        &[],
    );
    selected_outcome.assert_zero_connections();
    assert_diagnostic(
        &selected_out,
        ".commandagent/config.toml",
        4,
        "preset.unused.provider",
        &["CANARY_BAD_PROVIDER"],
    );
}

fn run_and_capture_provider_body(
    files: &[(&str, &str)],
    extra_args: &[&str],
    prompt: &str,
    extra_env: &[(&str, &str)],
) -> String {
    run_and_capture_provider_body_in(|_| {}, files, extra_args, prompt, extra_env)
}

/// The same, with a hook to create directories under the temp root before the
/// run: a `--extension-root` or a config `extension_root` must be an existing
/// directory, and neither may sit under the read config layers.
fn run_and_capture_provider_body_in(
    prepare: impl FnOnce(&Path),
    files: &[(&str, &str)],
    extra_args: &[&str],
    prompt: &str,
    extra_env: &[(&str, &str)],
) -> String {
    let dir = tempfile::tempdir().expect("tempdir");
    write_files(dir.path(), files);
    prepare(dir.path());
    let probe = ProbeListener::start();
    let base_url = probe.base_url();
    let mut args = vec![
        "--provider",
        "openai-compatible",
        "--model",
        "test-model",
        "--base-url",
        &base_url,
        "--prompt",
        prompt,
        "--yes",
    ];
    args.extend_from_slice(extra_args);
    let out = run_commandagent_with_env(dir.path(), &args, extra_env);
    let outcome = probe.finish();
    outcome.assert_no_accept_errors();
    assert_eq!(out.code, Some(0), "args={args:?} stderr: {}", out.stderr);
    assert_eq!(outcome.requests.len(), 1, "expected 1 provider request");
    strip_workspace_path(&outcome.requests.into_iter().next().unwrap())
}

/// The system prompt embeds the per-run workspace path, which differs between
/// invocations. Only that path is replaced, so the rest of the body can be
/// compared byte for byte.
fn strip_workspace_path(body: &str) -> String {
    let Some(start) = body.find("workspace `").map(|at| at + "workspace `".len()) else {
        return body.to_string();
    };
    let Some(end) = body[start..].find('`').map(|at| start + at) else {
        return body.to_string();
    };
    format!("{}<WORKSPACE>{}", &body[..start], &body[end..])
}

#[test]
fn cli_overridden_extension_root_is_still_registered_for_redaction() {
    let prompt_arg = format!("echo {LOWER_SECRET_VALUE}");
    let env = [(LOWER_SECRET_ENV, LOWER_SECRET_VALUE)];
    let redacted = commandagent::sensitive_data::REDACTED;

    // (b) Develop evaluated `configured_extension_root` before `Option::or`
    // chose the CLI flag, so a config `extension_root = "${ENV}"` that the flag
    // overrode still registered that expansion for redaction.
    let cli_override_body = run_and_capture_provider_body(
        &[(
            "work/.commandagent/config.toml",
            &format!(
                "extension_root = \"${{{LOWER_SECRET_ENV}}}\"\n\
                 narration = \"quiet\"\n\
                 footer = \"off\"\n\
                 stream = \"off\"\n\
                 prompt_layout = \"stable\"\n\
                 plan_preset = \"none\"\n"
            ),
        )],
        &["--extension-root", "ext-cli"],
        &prompt_arg,
        &env,
    );
    assert!(
        !cli_override_body.contains(LOWER_SECRET_VALUE) && cli_override_body.contains(redacted),
        "a CLI-overridden extension_root must still be redacted:\n{cli_override_body}"
    );
}

#[test]
fn flagged_extension_root_wins_over_an_invalid_overridden_value() {
    let prompt_arg = format!("echo {LOWER_SECRET_VALUE}");
    let env = [(LOWER_SECRET_ENV, LOWER_SECRET_VALUE)];
    let redacted = commandagent::sensitive_data::REDACTED;
    // Workspace sets all five other keys too, so no other reader reaches
    // `home`; only a flagged `extension_root` read can register `home`'s
    // `${ENV}`. Develop skipped the workspace file at the invalid value and
    // read `home` next, so the canary must still be redacted.
    let broken = "\
extension_root = 12345
narration = \"quiet\"
footer = \"off\"
stream = \"off\"
prompt_layout = \"stable\"
plan_preset = \"none\"
";
    let lower = format!("extension_root = \"${{{LOWER_SECRET_ENV}}}\"\n");

    // The flag wins (public contract: the CLI flag overrides the config file)
    // and the run proceeds with the flag's root.
    let body = run_and_capture_provider_body(
        &[
            ("work/.commandagent/config.toml", broken),
            ("home/.commandagent/config.toml", &lower),
        ],
        &["--extension-root", "ext-cli"],
        &prompt_arg,
        &env,
    );
    assert!(
        !body.contains(LOWER_SECRET_VALUE) && body.contains(redacted),
        "the skipped file's later layer must stay redacted:\n{body}"
    );

    // Without the flag, the same invalid value is a startup error naming the
    // file, line and key.
    let (out, outcome) = run_against_probe(
        &[
            ("work/.commandagent/config.toml", broken),
            ("home/.commandagent/config.toml", &lower),
        ],
        &[],
        &[],
    );
    outcome.assert_zero_connections();
    assert_diagnostic(
        &out,
        ".commandagent/config.toml",
        1,
        "extension_root",
        &["12345"],
    );
}

#[test]
fn key_read_from_a_lower_file_registers_that_files_other_expansions() {
    let prompt_arg = format!("echo {LOWER_SECRET_VALUE}");
    let env = [(LOWER_SECRET_ENV, LOWER_SECRET_VALUE)];
    let redacted = commandagent::sensitive_data::REDACTED;

    // (a) Workspace sets `extension_root`, `home` supplies `footer`. Develop
    // parsed the whole `home` file for `footer`, so `home`'s unused
    // `extension_root = "${ENV}"` was registered too.
    let home_body = run_and_capture_provider_body(
        &[
            (
                "work/.commandagent/config.toml",
                "extension_root = \"ext\"\nnarration = \"quiet\"\nstream = \"off\"\nprompt_layout = \"stable\"\nplan_preset = \"none\"\n",
            ),
            (
                "home/.commandagent/config.toml",
                &format!("extension_root = \"${{{LOWER_SECRET_ENV}}}\"\nfooter = \"off\"\n"),
            ),
        ],
        &[],
        &prompt_arg,
        &env,
    );
    assert!(
        !home_body.contains(LOWER_SECRET_VALUE) && home_body.contains(redacted),
        "a key read from a file must register that file's other expansions:\n{home_body}"
    );
}

#[test]
fn every_value_develop_redacted_is_still_redacted_for_each_key_layer_and_flag() {
    let redacted = commandagent::sensitive_data::REDACTED;
    // Only `extension_root` accepts a synthetic string; a `${ENV}` in the five
    // enum keys is invalid, so no run registers one. The outer table still runs
    // every key × layer × flag so each combination is pinned.
    let keys = [
        "extension_root",
        "narration",
        "footer",
        "stream",
        "prompt_layout",
        "plan_preset",
    ];
    let layers = [
        "work/.commandagent/config.toml",
        "work/.anvil/config.toml",
        "home/.commandagent/config.toml",
        "home/.anvil/config.toml",
    ];
    let flag_root = "flag-root";

    for key in keys {
        for (index, layer) in layers.iter().copied().enumerate() {
            // A higher layer that abandons itself at an invalid extension_root
            // must not stop a lower layer's reference from registering: this is
            // the shape r3 rejected. Layers below `layer` are placed one at a
            // time as the source of the reference.
            for (below_index, below) in layers.iter().copied().enumerate().skip(index + 1) {
                for flag in [false, true] {
                    let env_value = format!(
                        "SYNTHETIC_{}_{index}_{below_index}_{flag}",
                        key.to_uppercase()
                    );
                    let env = [(LOWER_SECRET_ENV, env_value.as_str())];
                    let prompt = format!("echo {env_value}");
                    let reference_line = format!("{key} = \"${{{LOWER_SECRET_ENV}}}\"\n");
                    let prepare = |root: &Path| {
                        fs::create_dir_all(root.join("work").join(flag_root)).unwrap();
                        fs::create_dir_all(root.join("work").join(&env_value)).unwrap();
                    };
                    let mut args: Vec<&str> = Vec::new();
                    if flag {
                        args.extend(["--extension-root", flag_root]);
                    }

                    // The five enum keys reject `${ENV}`, so the lower file is
                    // abandoned and the run stops on it whether or not a flag is
                    // present (the flag changes the root, not the enum key).
                    if key != "extension_root" {
                        let (out, outcome) = run_against_probe_prepared(
                            prepare,
                            &[(below, &reference_line)],
                            &args,
                            &env,
                        );
                        outcome.assert_zero_connections();
                        assert_diagnostic(&out, below, 1, key, &[&env_value]);
                        continue;
                    }

                    // `extension_root`: the higher layer holds an integer, so
                    // develop abandoned it and read `below`, registering its
                    // reference. The higher layer also pins the other five keys
                    // to a valid literal, so no other reader opens `below` — only
                    // the flagged extension_root read can register it (r3). An
                    // unflagged run stops on the higher layer before any send.
                    let broken = "extension_root = 12345\nnarration = \"quiet\"\nfooter = \"off\"\n\
                         stream = \"off\"\nprompt_layout = \"stable\"\nplan_preset = \"none\"\n";
                    if !flag {
                        let (out, outcome) = run_against_probe_prepared(
                            prepare,
                            &[(layer, broken), (below, &reference_line)],
                            &args,
                            &env,
                        );
                        outcome.assert_zero_connections();
                        assert_diagnostic(&out, layer, 1, "extension_root", &["12345"]);
                        continue;
                    }
                    let body = run_and_capture_provider_body_in(
                        prepare,
                        &[(layer, broken), (below, &reference_line)],
                        &args,
                        &prompt,
                        &env,
                    );
                    assert!(
                        !body.contains(&env_value) && body.contains(redacted),
                        "extension_root in {below} under a broken {layer} (flag={flag}) \
                         must stay redacted:\n{body}"
                    );
                }
            }
        }
    }
    let _ = flag_root;
}

#[test]
fn flagged_read_skips_headers_and_blank_lines_before_a_lower_expansion() {
    let redacted = commandagent::sensitive_data::REDACTED;
    let env_value = "SYNTHETIC_HEADER_BEFORE_EXPANSION";
    let env = [(LOWER_SECRET_ENV, env_value)];
    let prompt = format!("echo {env_value}");
    let flag_root = "flag-root";
    // Workspace pins all six keys and holds an integer extension_root, so
    // develop abandons it at that value and reads `home` next. The header
    // comment and blank line before the home value must not stop the walk.
    let workspace = "extension_root = 12345\nnarration = \"quiet\"\nfooter = \"off\"\n\
                     stream = \"off\"\nprompt_layout = \"stable\"\nplan_preset = \"none\"\n";
    let reference = format!(
        "# header comment before the value\n\nextension_root = \"${{{LOWER_SECRET_ENV}}}\"\n"
    );

    let body = run_and_capture_provider_body_in(
        |root| {
            fs::create_dir_all(root.join("work").join(flag_root)).unwrap();
            fs::create_dir_all(root.join("work").join(env_value)).unwrap();
        },
        &[
            ("work/.commandagent/config.toml", workspace),
            ("home/.commandagent/config.toml", &reference),
        ],
        &["--extension-root", flag_root],
        &prompt,
        &env,
    );
    assert!(
        !body.contains(env_value) && body.contains(redacted),
        "a header or blank line before the home expansion must not stop the walk:\n{body}"
    );
}

#[test]
fn flagged_first_accepted_root_stops_before_registering_lower_expansions() {
    let env_value = "SYNTHETIC_UNUSED_LOWER_LAYER";
    let env = [(LOWER_SECRET_ENV, env_value)];
    let prompt = format!("echo {env_value}");
    let flag_root = "flag-root";
    // The workspace states all six settings, so develop accepts it, finds its
    // extension_root, and stops before reading `home`. The home expansion is
    // therefore never registered, and the flagged body equals the baseline.
    let workspace = "extension_root = \"ext\"\nnarration = \"quiet\"\nfooter = \"off\"\n\
                     stream = \"off\"\nprompt_layout = \"stable\"\nplan_preset = \"none\"\n";
    let home = format!("extension_root = \"${{{LOWER_SECRET_ENV}}}\"\n");
    let prepare = |root: &Path| {
        fs::create_dir_all(root.join("work").join(flag_root)).unwrap();
        fs::create_dir_all(root.join("work").join(env_value)).unwrap();
    };

    let baseline = run_and_capture_provider_body_in(
        prepare,
        &[("work/.commandagent/config.toml", workspace)],
        &["--extension-root", flag_root],
        &prompt,
        &env,
    );
    assert!(
        baseline.contains(env_value),
        "the baseline body must keep the unused value plain:\n{baseline}"
    );
    let layered = run_and_capture_provider_body_in(
        prepare,
        &[
            ("work/.commandagent/config.toml", workspace),
            ("home/.commandagent/config.toml", &home),
        ],
        &["--extension-root", flag_root],
        &prompt,
        &env,
    );
    assert_eq!(
        layered, baseline,
        "an accepted workspace root must stop the walk before an unused home expansion"
    );
}

#[test]
fn layer_no_reader_opens_is_not_registered_for_redaction() {
    let prompt_arg = format!("echo {LOWER_SECRET_VALUE}");
    let env = [(LOWER_SECRET_ENV, LOWER_SECRET_VALUE)];

    let upper_all = "\
extension_root = \"ext\"
narration = \"quiet\"
footer = \"off\"
stream = \"off\"
prompt_layout = \"stable\"
plan_preset = \"none\"
";
    let lower_env_file = format!(
        "extension_root = \"${{{LOWER_SECRET_ENV}}}\"\n\
         narration = \"${{{LOWER_SECRET_ENV}}}\"\n\
         footer = \"${{{LOWER_SECRET_ENV}}}\"\n\
         stream = \"${{{LOWER_SECRET_ENV}}}\"\n\
         prompt_layout = \"${{{LOWER_SECRET_ENV}}}\"\n\
         plan_preset = \"${{{LOWER_SECRET_ENV}}}\"\n"
    );

    let baseline = run_and_capture_provider_body(
        &[("work/.commandagent/config.toml", upper_all)],
        &[],
        &prompt_arg,
        &env,
    );
    assert!(
        baseline.contains(LOWER_SECRET_VALUE),
        "baseline body should contain synthetic text unredacted: {baseline}"
    );

    // Develop never opened `home`, so its `${ENV}` values were never registered
    // and the body is byte-identical to the single-layer baseline.
    let layered = run_and_capture_provider_body(
        &[
            ("work/.commandagent/config.toml", upper_all),
            ("home/.commandagent/config.toml", &lower_env_file),
            ("home/.anvil/config.toml", &lower_env_file),
        ],
        &[],
        &prompt_arg,
        &env,
    );
    assert_eq!(layered, baseline);
}

#[test]
fn extension_root_flag_wins_in_every_reader_over_config_precedence() {
    let dir = tempfile::tempdir().expect("tempdir");
    write_files(
        dir.path(),
        &[(
            "work/.commandagent/config.toml",
            "extension_root = \"config-root\"\n",
        )],
    );
    let flag_root = dir.path().join("flag-root");
    fs::create_dir_all(&flag_root).unwrap();
    let flag_root = flag_root.to_str().unwrap().to_string();

    // `--extensions` reads the extension root through the same resolver the
    // run startup, `--pack`, and the REPL use. With both a config value and a
    // flag, the flag must win (docs/guide/en/cli-reference.md).
    let ext = run_commandagent(
        dir.path(),
        &["--extensions", "--json", "--extension-root", &flag_root],
    );
    assert_eq!(ext.code, Some(0), "stderr: {}", ext.stderr);
    assert!(
        ext.stdout.contains(&flag_root),
        "the flag's root must be reported, not the config's:\n{}",
        ext.stdout
    );
    assert!(
        !ext.stdout.contains("config-root"),
        "the shadowed config root must not be read:\n{}",
        ext.stdout
    );

    // A `--flag` whose overridden config value is a type error still proceeds
    // on the flag, as develop's `--extension-root` did.
    write_files(
        dir.path(),
        &[("work/.commandagent/config.toml", "extension_root = 12345\n")],
    );
    let broken = run_commandagent(
        dir.path(),
        &["--extensions", "--json", "--extension-root", &flag_root],
    );
    assert_eq!(
        broken.code,
        Some(0),
        "a broken overridden value must not stop a flagged --extensions:\n{}",
        broken.stderr
    );
    assert!(broken.stdout.contains(&flag_root), "{}", broken.stdout);

    // Without the flag the same broken value is still reported.
    let no_flag = run_commandagent(dir.path(), &["--extensions", "--json"]);
    assert_ne!(no_flag.code, Some(0));
    assert!(
        no_flag
            .stderr
            .contains(".commandagent/config.toml:1 extension_root"),
        "{}",
        no_flag.stderr
    );
}

#[test]
fn extension_inventory_and_doctor_surface_extension_root_error_without_fallthrough() {
    let dir = tempfile::tempdir().expect("tempdir");
    write_files(
        dir.path(),
        &[
            ("work/.commandagent/config.toml", "extension_root = 123\n"),
            (
                "home/.commandagent/config.toml",
                "extension_root = \"fallback-ext\"\n",
            ),
        ],
    );

    let ext_out = run_commandagent(dir.path(), &["--extensions", "--json"]);
    assert_ne!(ext_out.code, Some(0));
    assert!(
        ext_out
            .stderr
            .contains(".commandagent/config.toml:1 extension_root"),
        "expected extension_root diagnostic in --extensions:\n{}",
        ext_out.stderr
    );

    let doc_out = run_commandagent(dir.path(), &["--doctor", "--json"]);
    assert_ne!(doc_out.code, Some(0));
    assert!(
        doc_out
            .stdout
            .contains(".commandagent/config.toml:1 extension_root")
            || doc_out
                .stderr
                .contains(".commandagent/config.toml:1 extension_root"),
        "expected extension_root diagnostic in --doctor:\nstdout:\n{}\nstderr:\n{}",
        doc_out.stdout,
        doc_out.stderr
    );
}

#[test]
fn valid_layered_configs_and_unselected_preset_env_refs_remain_unchanged() {
    run_child_config_case(
        "valid-layered",
        &[
            (
                "work/.commandagent/config.toml",
                "narration = \"quiet\"\nfooter = \"off\"\n\n[preset.future]\nmodel = \"${COMMANDAGENT_ISSUE1219_UNSET_MODEL}\"\n",
            ),
            (
                "home/.commandagent/config.toml",
                "stream = \"off\"\nprompt_layout = \"stable\"\nplan_preset = \"profile\"\n\n[other.section]\nanything = 1\n",
            ),
            ("work/.anvil/config", "bogus line\nfooter = on\n"),
        ],
    );
}

#[test]
fn child_case() {
    let Some(case) = std::env::var_os(CHILD_ENV) else {
        return;
    };
    let case = case.into_string().expect("case name");
    let root = std::env::current_dir()
        .expect("child workspace")
        .canonicalize()
        .unwrap();
    match case.as_str() {
        "valid-layered" => {
            let cli = Cli::parse_from(["commandagent", "--cwd", root.to_str().unwrap()]);
            let config = Config::from_cli(cli).expect("valid layered config loads");
            assert_eq!(config.narration, NarrationMode::Quiet);
            assert!(config.no_footer);
            assert!(!config.stream);
            assert_eq!(config.prompt_layout, PromptLayout::Stable);
            assert_eq!(config.plan_preset, PlanPreset::Profile);
            assert_eq!(config.field_sources.narration, "config:config.toml");
            assert_eq!(config.field_sources.footer, "config:config.toml");
            assert_eq!(config.field_sources.stream, "config:config.toml");
            assert_eq!(config.field_sources.prompt_layout, "config:config.toml");
            assert_eq!(config.field_sources.plan_preset, "config:config.toml");
        }
        "unselected-preset-keeps-top-level" => {
            let cli = Cli::parse_from(["commandagent", "--cwd", root.to_str().unwrap()]);
            let config = Config::from_cli(cli).expect("unselected preset must not block startup");
            assert!(config.no_footer);
            assert_eq!(config.field_sources.footer, "config:config.toml");
        }
        other => panic!("unknown child case `{other}`"),
    }
    println!("{OK}");
}
