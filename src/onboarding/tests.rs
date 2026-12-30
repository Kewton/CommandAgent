use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use clap::Parser;
use reqwest::Url;

use super::detect::{self, Detection, EnvLookup, ProbeEndpoints, ProbedModel};
use super::term::{self, HiddenOutcome, PollResult, ReadResult, TerminalOps};
use super::write_config::{self, ConfigOutcome, ConfigTargetState, PresetDraft, PresetProvider};
use super::write_credentials::{self, CredentialsOutcome, SecretInput, ValueRefusal};
use super::*;

const SYNTHETIC_KEY: &str = "sk-synthetic-init-0000000000";
const SECOND_KEY: &str = "sk-synthetic-init-second-000000";

fn secret_from(text: &str) -> SecretInput {
    SecretInput::from_bytes(text.as_bytes()).expect("secret fits the input buffer")
}

#[allow(
    clippy::unnecessary_cast,
    reason = "termios cc index types differ across unix targets"
)]
fn default_termios() -> libc::termios {
    // SAFETY: an all-zero `termios` is a valid plain-data value to fill in.
    let mut modes = unsafe { std::mem::zeroed::<libc::termios>() };
    modes.c_lflag = libc::ECHO | libc::ECHONL | libc::ISIG | libc::ICANON | libc::IEXTEN;
    modes.c_cc[libc::VMIN as usize] = 1;
    modes.c_cc[libc::VTIME as usize] = 0;
    modes
}

fn private_dir(base: &Path) -> PathBuf {
    let dir = base.join(".commandagent");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .expect("create private .commandagent directory");
    dir
}

fn write_file_with_mode(path: &Path, bytes: &[u8], mode: u32) {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true).mode(mode);
    let mut file = options.open(path).expect("open file");
    file.write_all(bytes).expect("write file");
    // SAFETY: `file` is open and the mode fits `mode_t` on this platform.
    let result = unsafe {
        libc::fchmod(
            file.as_raw_fd(),
            libc::mode_t::try_from(mode).expect("mode fits mode_t"),
        )
    };
    assert_eq!(result, 0, "fchmod failed");
}

fn write_private_file(path: &Path, bytes: &[u8]) {
    write_file_with_mode(path, bytes, 0o600);
}

fn list_tree(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.push(path);
            }
        }
    }
    out
}

fn file_contains(path: &Path, needle: &str) -> bool {
    std::fs::read(path)
        .ok()
        .map(|bytes| String::from_utf8_lossy(&bytes).contains(needle))
        .unwrap_or(false)
}

fn assert_no_temp_files(dir: &Path) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            assert!(!name.contains(".tmp-"), "temporary file remained: {name}");
        }
    }
}

fn metadata_snapshot(path: &Path) -> (u64, i64, i64, Vec<u8>) {
    let metadata = std::fs::metadata(path).expect("metadata");
    (
        metadata.ino(),
        metadata.mtime(),
        metadata.mtime_nsec(),
        std::fs::read(path).expect("read bytes"),
    )
}

struct MapEnv(BTreeMap<String, String>);

impl MapEnv {
    fn new(entries: &[(&str, &str)]) -> Self {
        Self(
            entries
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
        )
    }
}

impl EnvLookup for MapEnv {
    fn get(&self, name: &str) -> Option<String> {
        self.0.get(name).cloned()
    }
}

// ------------------------------------------------------------ HTTP mock

struct MockServer {
    port: u16,
    stop: Arc<AtomicBool>,
    accepts: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<String>>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl MockServer {
    fn start<F>(responder: F) -> Self
    where
        F: Fn(&str) -> Option<Vec<u8>> + Send + 'static,
    {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind mock");
        let port = listener.local_addr().expect("mock address").port();
        listener.set_nonblocking(true).expect("nonblocking mock");
        let stop = Arc::new(AtomicBool::new(false));
        let accepts = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop_thread = stop.clone();
        let accepts_thread = accepts.clone();
        let requests_thread = requests.clone();
        let handle = std::thread::spawn(move || {
            while !stop_thread.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        accepts_thread.fetch_add(1, Ordering::SeqCst);
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                        let _ = stream.set_write_timeout(Some(Duration::from_millis(3000)));
                        let mut request = String::new();
                        while !stop_thread.load(Ordering::SeqCst) {
                            let mut buffer = [0_u8; 4096];
                            match stream.read(&mut buffer) {
                                Ok(0) => break,
                                Ok(read) => {
                                    request = String::from_utf8_lossy(&buffer[..read]).to_string();
                                    break;
                                }
                                Err(error)
                                    if error.kind() == std::io::ErrorKind::WouldBlock
                                        || error.kind() == std::io::ErrorKind::TimedOut
                                        || error.kind() == std::io::ErrorKind::Interrupted =>
                                {
                                    continue;
                                }
                                Err(_) => break,
                            }
                        }
                        if request.is_empty() {
                            continue;
                        }
                        requests_thread
                            .lock()
                            .expect("requests lock")
                            .push(request.clone());
                        match responder(&request) {
                            Some(response) => {
                                let _ = stream.write_all(&response);
                                let _ = stream.flush();
                            }
                            None => {
                                while !stop_thread.load(Ordering::SeqCst) {
                                    std::thread::sleep(Duration::from_millis(5));
                                }
                            }
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            port,
            stop,
            accepts,
            requests,
            handle: Some(handle),
        }
    }

    fn base(&self) -> Url {
        Url::parse(&format!("http://127.0.0.1:{}", self.port)).expect("mock URL")
    }

    fn accepts(&self) -> usize {
        self.accepts.load(Ordering::SeqCst)
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().expect("requests lock").clone()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn request_path(request: &str) -> &str {
    request
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("")
}

fn http_response(status: &str, content_type: &str, body: &[u8], extra_headers: &str) -> Vec<u8> {
    let mut response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n{extra_headers}\r\n",
        body.len()
    )
    .into_bytes();
    response.extend_from_slice(body);
    response
}

fn tags_body(ids: &[String]) -> Vec<u8> {
    let models = ids
        .iter()
        .map(|id| serde_json::json!({ "name": id }))
        .collect::<Vec<_>>();
    serde_json::json!({ "models": models })
        .to_string()
        .into_bytes()
}

fn models_body(ids: &[String]) -> Vec<u8> {
    let data = ids
        .iter()
        .map(|id| serde_json::json!({ "id": id }))
        .collect::<Vec<_>>();
    serde_json::json!({ "data": data }).to_string().into_bytes()
}

fn model_server(models: &[&str]) -> MockServer {
    let models = models
        .iter()
        .map(|model| model.to_string())
        .collect::<Vec<_>>();
    MockServer::start(move |request| {
        let path = request_path(request);
        if path == "/api/tags" {
            Some(http_response(
                "200 OK",
                "application/json",
                &tags_body(&models),
                "",
            ))
        } else if path == "/v1/models" {
            Some(http_response(
                "200 OK",
                "application/json",
                &models_body(&models),
                "",
            ))
        } else {
            Some(http_response("404 Not Found", "text/plain", b"no", ""))
        }
    })
}

fn skip_url() -> Url {
    Url::parse("http://user@127.0.0.1:1").expect("userinfo URL")
}

fn endpoints_for(
    ollama: Url,
    lm_studio: Url,
    commandinfer: Option<Url>,
    vllm: Option<Url>,
    kev: Option<Url>,
    offline: bool,
) -> ProbeEndpoints {
    ProbeEndpoints {
        ollama,
        lm_studio,
        commandinfer,
        vllm,
        kev,
        offline,
    }
}

// ------------------------------------------------------------ scripted terminal

struct ScriptedTerminal {
    stdin_tty: bool,
    stdout_tty: bool,
    lines: VecDeque<LineOutcome>,
    secrets: VecDeque<Result<SecretRead, WizardExit>>,
    out: String,
    err: String,
    prompts: Vec<String>,
}

impl ScriptedTerminal {
    fn new(stdin_tty: bool, stdout_tty: bool) -> Self {
        Self {
            stdin_tty,
            stdout_tty,
            lines: VecDeque::new(),
            secrets: VecDeque::new(),
            out: String::new(),
            err: String::new(),
            prompts: Vec::new(),
        }
    }

    fn tty() -> Self {
        Self::new(true, true)
    }

    fn with_lines(mut self, lines: &[&str]) -> Self {
        for line in lines {
            self.lines
                .push_back(LineOutcome::Line(line.as_bytes().to_vec()));
        }
        self
    }

    fn with_secrets(mut self, secrets: &[SecretRead]) -> Self {
        for secret in secrets {
            self.secrets.push_back(Ok(clone_secret_read(secret)));
        }
        self
    }

    fn combined(&self) -> String {
        format!("{}{}", self.out, self.err)
    }
}

fn clone_secret_read(secret: &SecretRead) -> SecretRead {
    match secret {
        SecretRead::Value(value) => {
            SecretRead::Value(secret_from(value.as_str().expect("utf8 secret")))
        }
        SecretRead::Skipped => SecretRead::Skipped,
        SecretRead::Unavailable => SecretRead::Unavailable,
        SecretRead::TooLong => SecretRead::TooLong,
    }
}

impl Terminal for ScriptedTerminal {
    fn stdin_is_tty(&self) -> bool {
        self.stdin_tty
    }

    fn stdout_is_tty(&self) -> bool {
        self.stdout_tty
    }

    fn print_line(&mut self, text: &str) {
        self.out.push_str(text);
        self.out.push('\n');
    }

    fn print_err_line(&mut self, text: &str) {
        self.err.push_str(text);
        self.err.push('\n');
    }

    fn read_line(&mut self, prompt: &str) -> LineOutcome {
        self.prompts.push(prompt.to_string());
        self.out.push_str(prompt);
        self.lines.pop_front().unwrap_or(LineOutcome::Eof)
    }

    fn read_secret(&mut self, prompt: &str) -> Result<SecretRead, WizardExit> {
        self.prompts.push(prompt.to_string());
        self.out.push_str(prompt);
        self.secrets.pop_front().unwrap_or(Ok(SecretRead::Skipped))
    }
}

// ------------------------------------------------------------ wizard seams

struct WizardConfig<'a> {
    home: Option<&'a Path>,
    workspace: &'a Path,
    env: &'a dyn EnvLookup,
    offline: bool,
    probe_blocked: bool,
    detection: Detection,
    keys: Vec<String>,
    store: StoreState,
    create_ops: CreateOps,
}

impl<'a> WizardConfig<'a> {
    fn new(home: &'a Path, workspace: &'a Path, env: &'a dyn EnvLookup) -> Self {
        Self {
            home: Some(home),
            workspace,
            env,
            offline: false,
            probe_blocked: false,
            detection: Detection::empty(),
            keys: Vec::new(),
            store: StoreState::Absent,
            create_ops: default_create_ops(),
        }
    }

    fn keys(mut self, keys: &[&str]) -> Self {
        self.keys = keys.iter().map(|key| key.to_string()).collect();
        self
    }

    fn detection(mut self, detection: Detection) -> Self {
        self.detection = detection;
        self
    }
}

fn run_explicit_ctx(
    config: &WizardConfig,
    terminal: &mut dyn Terminal,
    cli: &Cli,
    provider_options: &ProviderCliOptions,
    probe_calls: &AtomicUsize,
) -> anyhow::Result<bool> {
    let probe_runner = |_endpoints: &ProbeEndpoints, _deadline: Duration| {
        probe_calls.fetch_add(1, Ordering::SeqCst);
        config.detection.clone()
    };
    let key_present = |name: &str| config.keys.iter().any(|key| key == name);
    let snapshot = || config.store.clone();
    let ctx = Context {
        home: config.home,
        workspace_root: config.workspace,
        env: config.env,
        offline: config.offline,
        probe_blocked: config.probe_blocked,
        probe_runner: &probe_runner,
        key_present: &key_present,
        credentials_snapshot: &snapshot,
        create_ops: config.create_ops,
        probe_deadline: Duration::from_millis(50),
        ollama_host: None,
        lm_studio_host: None,
    };
    run_explicit_init_with(terminal, &ctx, cli, provider_options)
}

fn run_bare_ctx(
    config: &WizardConfig,
    terminal: &mut dyn Terminal,
    cli: &Cli,
    provider_options: &ProviderCliOptions,
    preset_check: &dyn Fn(&Path) -> anyhow::Result<Option<String>>,
    probe_calls: &AtomicUsize,
) -> anyhow::Result<bool> {
    let probe_runner = |_endpoints: &ProbeEndpoints, _deadline: Duration| {
        probe_calls.fetch_add(1, Ordering::SeqCst);
        config.detection.clone()
    };
    let key_present = |name: &str| config.keys.iter().any(|key| key == name);
    let snapshot = || config.store.clone();
    let ctx = Context {
        home: config.home,
        workspace_root: config.workspace,
        env: config.env,
        offline: config.offline,
        probe_blocked: config.probe_blocked,
        probe_runner: &probe_runner,
        key_present: &key_present,
        credentials_snapshot: &snapshot,
        create_ops: config.create_ops,
        probe_deadline: Duration::from_millis(50),
        ollama_host: None,
        lm_studio_host: None,
    };
    run_bare_prompt_with(terminal, &ctx, cli, provider_options, preset_check)
}

fn parse_cli(args: &[&str]) -> (Cli, ProviderCliOptions) {
    let parsed = crate::provider_cli::parse_from(
        std::iter::once("commandagent").chain(args.iter().copied()),
    )
    .expect("parse CLI args");
    (parsed.cli, parsed.provider_options)
}

fn ollama_detection(model: &str) -> Detection {
    let mut detection = Detection::empty();
    detection.ollama = Some(vec![ProbedModel {
        id: model.to_string(),
        writable: true,
    }]);
    detection.ollama_base = Some("http://localhost:11434".to_string());
    detection
}

fn lm_studio_detection(model: &str, base: &str) -> Detection {
    let mut detection = Detection::empty();
    detection.lm_studio = Some(vec![ProbedModel {
        id: model.to_string(),
        writable: true,
    }]);
    detection.lm_studio_base = Some(base.to_string());
    detection
}

fn commandinfer_detection(model: &str, base: &str) -> Detection {
    let mut detection = Detection::empty();
    detection.commandinfer = Some(vec![ProbedModel {
        id: model.to_string(),
        writable: true,
    }]);
    detection.commandinfer_base = Some(base.to_string());
    detection
}

fn make_fifo(path: &Path) {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c_path = CString::new(path.as_os_str().as_bytes()).expect("fifo path");
    // SAFETY: `c_path` is a valid NUL-terminated path.
    let result = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
    assert_eq!(result, 0, "mkfifo failed");
}

fn dummy_draft() -> PresetDraft {
    PresetDraft {
        provider: PresetProvider::Ollama,
        base_url: None,
        model: "qwen3:latest".to_string(),
    }
}

fn failing_write(_fd: RawFd, _bytes: &[u8]) -> std::io::Result<()> {
    Err(std::io::Error::other("injected write failure"))
}

fn conflicting_rename(
    dir_fd: RawFd,
    _from: &std::ffi::CStr,
    to: &std::ffi::CStr,
) -> std::io::Result<()> {
    // SAFETY: `dir_fd` is open and `to` is NUL-terminated.
    let fd = unsafe {
        libc::openat(
            dir_fd,
            to.as_ptr(),
            libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` was just returned by `openat` and is owned here once.
    let _owned = unsafe { OwnedFd::from_raw_fd(fd) };
    let content = b"existing by someone else";
    // SAFETY: `content` is readable and `fd` is open for writing.
    let written = unsafe { libc::write(fd, content.as_ptr().cast(), content.len()) };
    assert_eq!(written as usize, content.len());
    Err(std::io::Error::from_raw_os_error(libc::EEXIST))
}

fn eopnotsupp_rename(
    _dir_fd: RawFd,
    _from: &std::ffi::CStr,
    _to: &std::ffi::CStr,
) -> std::io::Result<()> {
    Err(std::io::Error::from_raw_os_error(libc::EOPNOTSUPP))
}

// ------------------------------------------------------------ value validation

#[test]
fn credential_values_are_validated_without_echoing_the_value() {
    let rejections = [
        ("1234567", ValueRefusal::Registration),
        (crate::sensitive_data::REDACTED, ValueRefusal::Registration),
        ("completed", ValueRefusal::Registration),
        ("sk-synthetic\u{00A0}init-0000", ValueRefusal::Character),
        ("sk-synthetic\u{0007}init-0000", ValueRefusal::Character),
        ("sk-synthetic=init-0000", ValueRefusal::Character),
        ("sk-synthetic$init-0000", ValueRefusal::Character),
        ("sk-synthetic#init-0000", ValueRefusal::Character),
        ("", ValueRefusal::Empty),
        ("\r\n", ValueRefusal::Empty),
        ("\n", ValueRefusal::Empty),
    ];
    for (value, expected) in rejections {
        let err = write_credentials::validate_credential_value("OPENAI_API_KEY", value)
            .expect_err("value must be refused");
        assert_eq!(err, expected, "{value:?}");
        if !value.is_empty() && value.trim().len() > 1 && !value.contains('\n') {
            assert!(!err.message().contains(value), "{}", err.message());
        }
    }
    let too_long = "a".repeat(513);
    assert_eq!(
        write_credentials::validate_credential_value("OPENAI_API_KEY", &too_long)
            .expect_err("too long must be refused"),
        ValueRefusal::TooLong
    );
    assert!(!ValueRefusal::TooLong.message().contains("513"));
    assert_eq!(
        write_credentials::validate_credential_value("OPENAI_API_KEY", SYNTHETIC_KEY)
            .expect("valid key"),
        SYNTHETIC_KEY
    );
    assert_eq!(
        write_credentials::validate_credential_value(
            "OPENAI_API_KEY",
            &format!("{SYNTHETIC_KEY}\r\n")
        )
        .expect("trailing newline stripped once"),
        SYNTHETIC_KEY
    );
}

#[test]
fn written_credentials_round_trip_through_loader_and_catalog() {
    let home = tempfile::tempdir().expect("home");
    let outcome = write_credentials::write_credentials(
        home.path(),
        "OPENAI_API_KEY",
        &secret_from(SYNTHETIC_KEY),
        &default_create_ops(),
    )
    .expect("write credentials");
    assert!(matches!(outcome, CredentialsOutcome::Written(_)));
    let path = home.path().join(".commandagent/credentials.env");
    let metadata = std::fs::metadata(&path).expect("credentials metadata");
    assert_eq!(metadata.mode() & 0o777, 0o600);
    assert_eq!(metadata.nlink(), 1);

    match crate::config::credentials_store::load_from_home(home.path()) {
        crate::config::credentials_store::StoreState::Loaded(store) => {
            assert_eq!(
                crate::config::credentials_store::resolve(&store, "OPENAI_API_KEY"),
                Some(SYNTHETIC_KEY)
            );
            crate::config::credentials_store::register_store(
                &mut crate::sensitive_data::SecretCatalog::new(),
                &store,
            )
            .expect("catalog registration");
        }
        other => panic!("expected Loaded, got {other:?}"),
    }
}

#[test]
fn write_credentials_rejects_empty_values_and_creates_no_file() {
    let home = tempfile::tempdir().expect("home");
    for raw in ["", "\r\n", "\n", "\r"] {
        let err = write_credentials::write_credentials(
            home.path(),
            "OPENAI_API_KEY",
            &secret_from(raw),
            &default_create_ops(),
        )
        .expect_err("empty value must be refused");
        assert!(err.to_string().contains("empty"), "{err:#}");
        assert_eq!(
            crate::cli_error_exit_code(&err),
            1,
            "refusal is not a CLI argument error"
        );
        assert!(
            !home.path().join(".commandagent/credentials.env").exists(),
            "no credentials file for {raw:?}"
        );
    }
}

#[test]
fn existing_credentials_and_config_are_not_rewritten() {
    let home = tempfile::tempdir().expect("home");
    let dir = private_dir(home.path());
    let config_path = dir.join("config.toml");
    let config_bytes =
        b"default_preset = \"existing\"\n[preset.default]\nprovider = \"ollama\"\nmodel = \"m\"\n";
    write_private_file(&config_path, config_bytes);
    let before = metadata_snapshot(&config_path);
    let outcome = write_config::write_config(home.path(), &dummy_draft(), &default_create_ops())
        .expect("existing config classification");
    match outcome {
        ConfigOutcome::Existing { fragment, path } => {
            assert_eq!(path, config_path);
            assert!(fragment.contains("default_preset = \"default-2\""));
            assert!(fragment.contains("[preset.default-2]"));
        }
        other => panic!("expected Existing, got {other:?}"),
    }
    assert_eq!(metadata_snapshot(&config_path), before);

    let credentials_path = dir.join("credentials.env");
    let credentials_bytes = format!("GEMINI_API_KEY={SYNTHETIC_KEY}\n");
    write_private_file(&credentials_path, credentials_bytes.as_bytes());
    let before = metadata_snapshot(&credentials_path);
    let outcome = write_credentials::write_credentials(
        home.path(),
        "OPENAI_API_KEY",
        &secret_from(SECOND_KEY),
        &default_create_ops(),
    )
    .expect("existing credentials classification");
    assert!(matches!(outcome, CredentialsOutcome::Existing(_)));
    assert_eq!(metadata_snapshot(&credentials_path), before);
}

#[test]
fn config_new_file_is_private_and_writes_default_preset() {
    let home = tempfile::tempdir().expect("home");
    let outcome = write_config::write_config(home.path(), &dummy_draft(), &default_create_ops())
        .expect("write config");
    let ConfigOutcome::Written(path) = outcome else {
        panic!("expected Written");
    };
    assert_eq!(path, home.path().join(".commandagent/config.toml"));
    let metadata = std::fs::metadata(&path).expect("config metadata");
    assert_eq!(metadata.mode() & 0o777, 0o600);
    assert_eq!(metadata.nlink(), 1);
    let text = std::fs::read_to_string(&path).expect("config text");
    assert!(text.contains("default_preset = \"default\""));
    assert!(text.contains("[preset.default]"));
    assert!(text.contains("provider = \"ollama\""));
    assert!(text.contains("model = \"qwen3:latest\""));
    let dir_metadata = std::fs::metadata(home.path().join(".commandagent")).expect("dir metadata");
    assert_eq!(dir_metadata.mode() & 0o777, 0o700);
}

#[test]
fn workspace_config_target_is_supported() {
    let workspace = tempfile::tempdir().expect("workspace");
    let outcome =
        write_config::write_config(workspace.path(), &dummy_draft(), &default_create_ops())
            .expect("write workspace config");
    match outcome {
        ConfigOutcome::Written(path) => {
            assert_eq!(path, workspace.path().join(".commandagent/config.toml"));
        }
        other => panic!("expected Written, got {other:?}"),
    }
}

#[test]
fn temp_file_is_removed_on_write_failure() {
    let home = tempfile::tempdir().expect("home");
    let ops = super::secure_fs::CreateOps {
        write: Some(failing_write),
        rename: None,
    };
    let err = write_config::write_config(home.path(), &dummy_draft(), &ops)
        .expect_err("injected write failure");
    assert!(err.to_string().contains("temporary file"), "{err:#}");
    let entries = std::fs::read_dir(home.path().join(".commandagent"))
        .expect("list .commandagent")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect::<Vec<_>>();
    assert!(
        entries.iter().all(|name| !name.contains(".tmp-")),
        "temporary file remained: {entries:?}"
    );
    assert!(!home.path().join(".commandagent/config.toml").exists());
}

#[test]
fn rename_existing_conflict_does_not_overwrite() {
    let home = tempfile::tempdir().expect("home");
    let ops = super::secure_fs::CreateOps {
        write: None,
        rename: Some(conflicting_rename),
    };
    let outcome = write_config::write_config(home.path(), &dummy_draft(), &ops)
        .expect("existing conflict becomes Existing");
    assert!(matches!(outcome, ConfigOutcome::Existing { .. }));
    let final_path = home.path().join(".commandagent/config.toml");
    assert_eq!(
        std::fs::read(&final_path).expect("final config"),
        b"existing by someone else"
    );
    let entries = std::fs::read_dir(home.path().join(".commandagent"))
        .expect("list .commandagent")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect::<Vec<_>>();
    assert!(
        entries.iter().all(|name| !name.contains(".tmp-")),
        "temporary file remained: {entries:?}"
    );

    let home2 = tempfile::tempdir().expect("home2");
    let outcome = write_credentials::write_credentials(
        home2.path(),
        "OPENAI_API_KEY",
        &secret_from(SYNTHETIC_KEY),
        &ops,
    )
    .expect("existing conflict becomes Existing");
    assert!(matches!(outcome, CredentialsOutcome::Existing(_)));
    assert_eq!(
        std::fs::read(home2.path().join(".commandagent/credentials.env")).expect("final file"),
        b"existing by someone else"
    );
}

#[test]
fn unsupported_rename_leaves_no_files_and_reports_unsupported() {
    let ops = super::secure_fs::CreateOps {
        write: None,
        rename: Some(eopnotsupp_rename),
    };
    let home = tempfile::tempdir().expect("home");
    let outcome = write_config::write_config(home.path(), &dummy_draft(), &ops)
        .expect("unsupported rename outcome");
    assert!(matches!(outcome, ConfigOutcome::Unsupported(_)));
    assert!(!home.path().join(".commandagent/config.toml").exists());
    assert_no_temp_files(&home.path().join(".commandagent"));

    let home2 = tempfile::tempdir().expect("home2");
    let outcome = write_credentials::write_credentials(
        home2.path(),
        "OPENAI_API_KEY",
        &secret_from(SYNTHETIC_KEY),
        &ops,
    )
    .expect("unsupported rename outcome");
    assert!(matches!(outcome, CredentialsOutcome::Unsupported(_)));
    assert!(!home2.path().join(".commandagent/credentials.env").exists());
    assert_no_temp_files(&home2.path().join(".commandagent"));
}

#[test]
fn wizard_prints_manual_steps_when_atomic_rename_is_unsupported() {
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let (cli, provider_options) = parse_cli(&[]);
    let env = MapEnv::new(&[]);
    let mut config = WizardConfig::new(home.path(), workspace.path(), &env);
    config.create_ops = super::secure_fs::CreateOps {
        write: None,
        rename: Some(eopnotsupp_rename),
    };
    let mut terminal = ScriptedTerminal::tty()
        .with_lines(&["1", ""])
        .with_secrets(&[SecretRead::Value(secret_from(SYNTHETIC_KEY))]);
    let probe_calls = AtomicUsize::new(0);
    let exit = run_explicit_ctx(
        &config,
        &mut terminal,
        &cli,
        &provider_options,
        &probe_calls,
    )
    .expect("unsupported rename wizard");
    assert!(exit);
    let combined = terminal.combined();
    assert!(
        combined.contains("export OPENAI_API_KEY=<your key>"),
        "{combined}"
    );
    assert!(
        combined.contains("add this fragment manually"),
        "{combined}"
    );
    assert!(
        combined.contains("default_preset = \"default\""),
        "{combined}"
    );
    assert!(!home.path().join(".commandagent/config.toml").exists());
    assert!(!home.path().join(".commandagent/credentials.env").exists());
    assert_no_temp_files(&home.path().join(".commandagent"));
}

#[test]
fn symlink_directory_config_and_credentials_are_refused() {
    let home = tempfile::tempdir().expect("home");
    let real = tempfile::tempdir().expect("real");
    write_private_file(&real.path().join("sentinel"), b"untouched");
    symlink(real.path(), home.path().join(".commandagent")).expect("dir symlink");
    let err = write_config::write_config(home.path(), &dummy_draft(), &default_create_ops())
        .expect_err("symlink directory refused");
    assert!(err.to_string().contains("symlink"), "{err:#}");
    let err = write_credentials::write_credentials(
        home.path(),
        "OPENAI_API_KEY",
        &secret_from(SYNTHETIC_KEY),
        &default_create_ops(),
    )
    .expect_err("symlink directory refused for credentials");
    assert!(err.to_string().contains("symlink"), "{err:#}");
    assert!(!real.path().join("config.toml").exists());
    assert!(!real.path().join("credentials.env").exists());
    assert_eq!(
        std::fs::read(real.path().join("sentinel")).expect("sentinel"),
        b"untouched"
    );

    let home2 = tempfile::tempdir().expect("home2");
    let dir2 = private_dir(home2.path());
    let target = home2.path().join("real-config.toml");
    write_private_file(&target, b"target config");
    let before = metadata_snapshot(&target);
    symlink(&target, dir2.join("config.toml")).expect("config symlink");
    let err = write_config::write_config(home2.path(), &dummy_draft(), &default_create_ops())
        .expect_err("config symlink refused");
    assert!(err.to_string().contains("symlink"), "{err:#}");
    assert_eq!(metadata_snapshot(&target), before);

    let home3 = tempfile::tempdir().expect("home3");
    let dir3 = private_dir(home3.path());
    let target3 = home3.path().join("real-credentials.env");
    write_private_file(&target3, b"target credentials");
    let before3 = metadata_snapshot(&target3);
    symlink(&target3, dir3.join("credentials.env")).expect("credentials symlink");
    let err = write_credentials::write_credentials(
        home3.path(),
        "OPENAI_API_KEY",
        &secret_from(SYNTHETIC_KEY),
        &default_create_ops(),
    )
    .expect_err("credentials symlink refused");
    assert!(err.to_string().contains("symlink"), "{err:#}");
    assert_eq!(metadata_snapshot(&target3), before3);
}

#[test]
fn existing_directory_and_fifo_are_refused_without_blocking() {
    let home = tempfile::tempdir().expect("home");
    let dir = private_dir(home.path());
    std::fs::create_dir(dir.join("config.toml")).expect("config directory");
    let err = write_config::write_config(home.path(), &dummy_draft(), &default_create_ops())
        .expect_err("config directory refused");
    assert!(err.to_string().contains("not a regular file"), "{err:#}");

    std::fs::create_dir(dir.join("credentials.env")).expect("credentials directory");
    let err = write_credentials::write_credentials(
        home.path(),
        "OPENAI_API_KEY",
        &secret_from(SYNTHETIC_KEY),
        &default_create_ops(),
    )
    .expect_err("credentials directory refused");
    assert!(err.to_string().contains("not a regular file"), "{err:#}");

    let home2 = tempfile::tempdir().expect("home2");
    let dir2 = private_dir(home2.path());
    make_fifo(&dir2.join("config.toml"));
    let started = Instant::now();
    let err = write_config::write_config(home2.path(), &dummy_draft(), &default_create_ops())
        .expect_err("config FIFO refused");
    assert!(err.to_string().contains("not a regular file"), "{err:#}");
    assert!(started.elapsed() < Duration::from_secs(1));

    let home3 = tempfile::tempdir().expect("home3");
    let dir3 = private_dir(home3.path());
    make_fifo(&dir3.join("credentials.env"));
    let started = Instant::now();
    let err = write_credentials::write_credentials(
        home3.path(),
        "OPENAI_API_KEY",
        &secret_from(SYNTHETIC_KEY),
        &default_create_ops(),
    )
    .expect_err("credentials FIFO refused");
    assert!(err.to_string().contains("not a regular file"), "{err:#}");
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[test]
fn config_state_reports_absent_until_a_file_exists() {
    let home = tempfile::tempdir().expect("home");
    assert_eq!(
        write_config::config_state(home.path()).expect("state"),
        ConfigTargetState::Absent
    );
    let _ = write_config::write_config(home.path(), &dummy_draft(), &default_create_ops())
        .expect("write");
    assert_eq!(
        write_config::config_state(home.path()).expect("state"),
        ConfigTargetState::Existing
    );
}

// ------------------------------------------------------------ probe

#[test]
fn probe_does_not_follow_redirects() {
    let target_models = models_body(&["redirected-model".to_string()]);
    let target = MockServer::start(move |_| {
        Some(http_response(
            "200 OK",
            "application/json",
            &target_models,
            "",
        ))
    });
    let target_port = target.port;
    let origin = MockServer::start(move |_| {
        let location = format!("http://127.0.0.1:{target_port}/v1/models");
        Some(http_response(
            "302 Found",
            "text/plain",
            b"",
            &format!("Location: {location}\r\n"),
        ))
    });
    let base = origin.base();
    let endpoints = endpoints_for(base.clone(), base, None, None, None, false);
    let detection = detect::probe(&endpoints, Duration::from_millis(3000));
    assert_eq!(target.accepts(), 0, "redirect target was contacted");
    assert!(detection.ollama.is_none());
    assert!(detection.lm_studio.is_none());
    assert!(origin.accepts() >= 1);
    assert!(
        origin
            .requests()
            .iter()
            .all(|request| !request.to_ascii_lowercase().contains("authorization"))
    );
}

#[test]
fn probe_discards_a_response_over_one_mebibyte() {
    let huge = Arc::new(vec![b' '; 1024 * 1024 + 64]);
    let huge_for_server = huge.clone();
    let server = MockServer::start(move |_| {
        Some(http_response(
            "200 OK",
            "application/json",
            huge_for_server.as_slice(),
            "",
        ))
    });
    let base = server.base();
    let endpoints = endpoints_for(base.clone(), base, None, None, None, false);
    let detection = detect::probe(&endpoints, Duration::from_millis(3000));
    assert!(detection.ollama.is_none());
    assert!(detection.lm_studio.is_none());
}

#[test]
fn probe_returns_by_the_deadline_for_a_slow_server() {
    let slow = MockServer::start(|_| None);
    let base = slow.base();
    let endpoints = endpoints_for(base.clone(), base, None, None, None, false);
    let started = Instant::now();
    let detection = detect::probe(&endpoints, detect::PROBE_DEADLINE);
    let elapsed = started.elapsed();
    assert!(
        elapsed <= detect::PROBE_DEADLINE + Duration::from_millis(1500),
        "probe took {elapsed:?}"
    );
    assert!(detection.ollama.is_none());
    assert!(detection.lm_studio.is_none());
}

#[test]
fn probe_marks_unsafe_model_ids_as_display_only() {
    let long_id = "a".repeat(201);
    let server = model_server(&[
        "qwen3:latest",
        "bad\nname",
        "bad\u{202e}rtl",
        "quote\"id",
        "${OPENAI_API_KEY}",
        "with space",
        long_id.as_str(),
    ]);
    let endpoints = endpoints_for(skip_url(), server.base(), None, None, None, false);
    let detection = detect::probe(&endpoints, Duration::from_millis(3000));
    let models = detection.lm_studio.expect("lm studio models");
    assert_eq!(models.len(), 7);
    let valid = models
        .iter()
        .find(|model| model.id == "qwen3:latest")
        .expect("valid model");
    assert!(valid.writable);
    for model in models.iter().filter(|model| model.id != "qwen3:latest") {
        assert!(!model.writable, "{} should not be writable", model.id);
    }
    for model in &models {
        let display = model.display();
        assert!(
            !display.chars().any(char::is_control),
            "control character in display {:?}",
            display
        );
        assert!(
            !display.chars().any(|character| matches!(
                character as u32,
                0x202A..=0x202E | 0x2066..=0x2069
            )),
            "bidi control in display {:?}",
            display
        );
    }
    assert_eq!(
        models
            .iter()
            .find(|model| model.id == "bad\nname")
            .map(ProbedModel::display),
        Some("badname".to_string())
    );
    assert_eq!(
        models
            .iter()
            .find(|model| model.id == "bad\u{202e}rtl")
            .map(ProbedModel::display),
        Some("badrtl".to_string())
    );
}

#[test]
fn probe_skips_userinfo_urls_and_invalid_env_base_urls() {
    let server = model_server(&["m1"]);
    let base = format!("http://127.0.0.1:{}", server.port);
    let userinfo = format!("http://user:pass@127.0.0.1:{}", server.port);
    let endpoints = endpoints_for(
        skip_url(),
        skip_url(),
        Some(Url::parse(&format!("{userinfo}/v1")).expect("url")),
        Some(Url::parse(&format!("{userinfo}/v1")).expect("url")),
        Some(Url::parse(&format!("{userinfo}/health")).expect("url")),
        false,
    );
    let detection = detect::probe(&endpoints, Duration::from_millis(3000));
    assert_eq!(server.accepts(), 0);
    assert!(detection.commandinfer.is_none());
    assert!(detection.vllm.is_none());
    assert!(!detection.kev_reachable);

    let bad_values = [
        format!("{base}/v1\n"),
        format!("{base}/v1\tx"),
        format!("{base}/v1\"x"),
        format!("{base}/v1\\x"),
        format!("{base}/${{OPENAI_API_KEY}}"),
        format!("{base}/{{x}}"),
        format!("{base}/x y"),
        userinfo,
    ];
    for bad in &bad_values {
        assert!(
            detect::validate_base_url(bad).is_none(),
            "{bad:?} should be rejected"
        );
        let env = MapEnv::new(&[
            ("COMMANDINFER_BASE_URL", bad.as_str()),
            ("VLLM_BASE_URL", bad.as_str()),
            ("KEV_BASE_URL", bad.as_str()),
        ]);
        let env_endpoints = ProbeEndpoints::from_env(&env, false);
        assert!(env_endpoints.commandinfer.is_none(), "{bad:?}");
        assert!(env_endpoints.vllm.is_none(), "{bad:?}");
        assert!(env_endpoints.kev.is_none(), "{bad:?}");
        let endpoints = endpoints_for(
            skip_url(),
            skip_url(),
            env_endpoints.commandinfer,
            env_endpoints.vllm,
            env_endpoints.kev,
            false,
        );
        let detection = detect::probe(&endpoints, Duration::from_millis(500));
        assert_eq!(server.accepts(), 0, "{bad:?} reached the mock");
        assert!(detection.commandinfer.is_none());
        assert!(detection.vllm.is_none());
        assert!(!detection.kev_reachable);
    }
}

#[test]
fn offline_skips_non_loopback_remote_endpoints_and_kev_is_always_loopback_only() {
    let remote_host = |port| format!("http://remote.invalid:{port}");
    let resolve_to_mock = |url: &str| {
        url.strip_prefix("http://remote.invalid:")
            .map(|rest| format!("http://127.0.0.1:{rest}"))
            .unwrap_or_else(|| url.to_string())
    };
    let reachable = model_server(&["m1"]);
    let commandinfer = Url::parse(&format!("{}/v1", remote_host(reachable.port))).expect("url");
    let endpoints = endpoints_for(
        skip_url(),
        skip_url(),
        Some(commandinfer),
        None,
        None,
        false,
    );
    let detection = detect::probe_with_connect_url_for_test(
        &endpoints,
        Duration::from_millis(3000),
        &resolve_to_mock,
    );
    assert!(
        reachable.accepts() >= 1,
        "control: an online non-loopback URL reaches its resolved target"
    );
    assert!(detection.commandinfer.is_some());

    let offline_server = model_server(&["m1"]);
    let commandinfer =
        Url::parse(&format!("{}/v1", remote_host(offline_server.port))).expect("url");
    let vllm = Url::parse(&format!("{}/v1", remote_host(offline_server.port))).expect("url");
    let kev = Url::parse(&remote_host(offline_server.port)).expect("url");
    let endpoints = endpoints_for(
        skip_url(),
        skip_url(),
        Some(commandinfer),
        Some(vllm),
        Some(kev),
        true,
    );
    let detection = detect::probe_with_connect_url_for_test(
        &endpoints,
        Duration::from_millis(3000),
        &resolve_to_mock,
    );
    assert_eq!(offline_server.accepts(), 0);
    assert!(detection.commandinfer.is_none());
    assert!(detection.vllm.is_none());
    assert!(!detection.kev_reachable);

    let online_kev_server = model_server(&["m1"]);
    let kev = Url::parse(&remote_host(online_kev_server.port)).expect("url");
    let endpoints = endpoints_for(skip_url(), skip_url(), None, None, Some(kev), false);
    let detection = detect::probe_with_connect_url_for_test(
        &endpoints,
        Duration::from_millis(3000),
        &resolve_to_mock,
    );
    assert_eq!(online_kev_server.accepts(), 0);
    assert!(!detection.kev_reachable);
}

#[test]
fn probe_uses_the_v1_models_path_for_both_trailing_v1_and_bare_base_urls() {
    let server = model_server(&["qwen-test"]);
    let base = format!("http://127.0.0.1:{}", server.port);
    let endpoints = endpoints_for(
        skip_url(),
        skip_url(),
        Some(Url::parse(&format!("{base}/v1")).expect("url")),
        Some(Url::parse(&base).expect("url")),
        None,
        false,
    );
    let detection = detect::probe(&endpoints, Duration::from_millis(3000));
    let commandinfer = detection.commandinfer.expect("commandinfer detected");
    let vllm = detection.vllm.expect("vllm detected");
    assert_eq!(commandinfer[0].id, "qwen-test");
    assert_eq!(vllm[0].id, "qwen-test");
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert!(
            request.starts_with("GET /v1/models "),
            "unexpected request: {request}"
        );
        assert!(!request.contains("/v1/v1/"));
        assert!(!request.to_ascii_lowercase().contains("authorization"));
    }
}

#[test]
fn probe_endpoints_from_env_use_loopback_defaults_and_validated_env_urls() {
    let empty = MapEnv::new(&[]);
    let defaults = ProbeEndpoints::from_env(&empty, false);
    assert_eq!(defaults.ollama.host_str(), Some("localhost"));
    assert_eq!(defaults.lm_studio.host_str(), Some("localhost"));
    assert!(defaults.commandinfer.is_none());
    assert!(defaults.vllm.is_none());
    let kev = defaults.kev.expect("default kev");
    assert_eq!(kev.host_str(), Some("127.0.0.1"));
    assert_eq!(kev.port(), Some(18081));

    let env = MapEnv::new(&[
        ("COMMANDINFER_BASE_URL", "http://127.0.0.1:8001/v1"),
        ("VLLM_BASE_URL", "http://127.0.0.1:8002"),
        ("KEV_BASE_URL", "http://127.0.0.1:8003"),
    ]);
    let endpoints = ProbeEndpoints::from_env(&env, true);
    let commandinfer = endpoints.commandinfer.expect("commandinfer");
    assert_eq!(commandinfer.host_str(), Some("127.0.0.1"));
    assert_eq!(commandinfer.port(), Some(8001));
    let vllm = endpoints.vllm.expect("vllm");
    assert_eq!(vllm.host_str(), Some("127.0.0.1"));
    assert_eq!(vllm.port(), Some(8002));
    let kev = endpoints.kev.expect("kev");
    assert_eq!(kev.host_str(), Some("127.0.0.1"));
    assert_eq!(kev.port(), Some(8003));
    assert!(endpoints.offline);
}

// ------------------------------------------------------------ preset rendering

#[test]
fn preset_toml_rejects_invalid_values() {
    assert!(write_config::preset_toml("default", &dummy_draft()).is_some());
    for bad_model in [
        "",
        "with space",
        "quote\"id",
        "line\nbreak",
        "${OPENAI_API_KEY}",
        "slash\\id",
        &"a".repeat(201),
    ] {
        let draft = PresetDraft {
            provider: PresetProvider::Ollama,
            base_url: None,
            model: bad_model.to_string(),
        };
        assert!(
            write_config::preset_toml("default", &draft).is_none(),
            "{bad_model:?} must be refused"
        );
    }
    let alias = PresetDraft {
        provider: PresetProvider::OpenAi,
        base_url: None,
        model: "gpt-5.6".to_string(),
    };
    assert!(write_config::preset_toml("default", &alias).is_none());

    let missing_base = PresetDraft {
        provider: PresetProvider::OpenAiCompatible,
        base_url: None,
        model: "m1".to_string(),
    };
    assert!(write_config::preset_toml("default", &missing_base).is_none());
    for bad_base in [
        "http://user:pass@127.0.0.1:8000",
        "http://127.0.0.1:8000/${OPENAI_API_KEY}",
        "http://127.0.0.1:8000/quote\"x",
        "http://127.0.0.1:8000/newline\n",
    ] {
        let draft = PresetDraft {
            provider: PresetProvider::OpenAiCompatible,
            base_url: Some(bad_base.to_string()),
            model: "m1".to_string(),
        };
        assert!(
            write_config::preset_toml("default", &draft).is_none(),
            "{bad_base:?} must be refused"
        );
    }
    let normalized = PresetDraft {
        provider: PresetProvider::OpenAiCompatible,
        base_url: Some("http://127.0.0.1:8000/v1".to_string()),
        model: "m1".to_string(),
    };
    let text = write_config::preset_toml("default", &normalized).expect("fragment");
    assert!(text.contains("base_url = \"http://127.0.0.1:8000\"\n"));
    assert!(!text.contains("/v1\""));
    let lm_studio = PresetDraft {
        provider: PresetProvider::LmStudio,
        base_url: Some("http://localhost:9999".to_string()),
        model: "m1".to_string(),
    };
    assert!(write_config::preset_toml("default", &lm_studio).is_none());
}

const CHILD_ENV: &str = "ONBOARDING_TEST_CHILD";
const WORKSPACE_ENV: &str = "ONBOARDING_TEST_WORKSPACE";
const OLLAMA_HOST_CHILD_ENV: &str = "ONBOARDING_TEST_OLLAMA_HOST_CHILD";
const EXPECTED_OLLAMA_HOST_ENV: &str = "ONBOARDING_TEST_EXPECTED_OLLAMA_HOST";

fn run_child_test(test: &str, env: &[(&str, &str)]) -> String {
    let (_, module) = module_path!().split_once("::").expect("module path");
    let mut command = std::process::Command::new(std::env::current_exe().expect("test binary"));
    command
        .args(["--exact", &format!("{module}::{test}"), "--nocapture"])
        .env_clear()
        .env("TMPDIR", std::env::temp_dir())
        .envs(env.iter().copied());
    let output = std::process::Command::output(&mut command).expect("spawn child test");
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    stdout
}

#[test]
fn preset_parser_child() {
    if std::env::var_os(CHILD_ENV).is_none() {
        return;
    }
    let workspace = PathBuf::from(std::env::var_os(WORKSPACE_ENV).expect("workspace env"));
    let cli = Cli::parse_from(["commandagent", "--cwd", workspace.to_str().expect("utf8")]);
    let config = crate::config::Config::from_cli(cli).expect("strict config parser accepts preset");
    assert!(!config.model.is_empty());
}

#[test]
fn ollama_host_preset_child() {
    if std::env::var_os(OLLAMA_HOST_CHILD_ENV).is_none() {
        return;
    }
    let workspace = PathBuf::from(std::env::var_os(WORKSPACE_ENV).expect("workspace env"));
    let expected = std::env::var(EXPECTED_OLLAMA_HOST_ENV).expect("expected ollama host");
    let cli = Cli::parse_from(["commandagent", "--cwd", workspace.to_str().expect("utf8")]);
    let config = crate::config::Config::from_cli(cli).expect("strict config parser accepts preset");
    assert_eq!(config.provider, crate::config::Provider::Ollama);
    assert_eq!(config.ollama_host, expected);
}

#[test]
fn preset_toml_passes_strict_config_parser_for_every_provider() {
    let cases = [
        (
            PresetDraft {
                provider: PresetProvider::Ollama,
                base_url: None,
                model: "qwen3:latest".to_string(),
            },
            "provider = \"ollama\"",
        ),
        (
            PresetDraft {
                provider: PresetProvider::LmStudio,
                base_url: None,
                model: "lm-model".to_string(),
            },
            "provider = \"lm-studio\"",
        ),
        (
            PresetDraft {
                provider: PresetProvider::OpenAiCompatible,
                base_url: Some("http://127.0.0.1:8000/v1".to_string()),
                model: "vllm-model".to_string(),
            },
            "provider = \"openai-compatible\"",
        ),
        (
            PresetDraft {
                provider: PresetProvider::OpenAi,
                base_url: None,
                model: "gpt-5.6-terra".to_string(),
            },
            "provider = \"openai\"",
        ),
        (
            PresetDraft {
                provider: PresetProvider::Gemini,
                base_url: None,
                model: "gemini-3.5-flash".to_string(),
            },
            "provider = \"gemini\"",
        ),
    ];
    for (draft, expected) in cases {
        let fragment = write_config::preset_toml("default", &draft).expect("fragment");
        assert!(fragment.contains(expected), "{fragment}");
        let workspace = tempfile::tempdir().expect("workspace");
        let home = tempfile::tempdir().expect("home");
        let dir = private_dir(workspace.path());
        write_private_file(&dir.join("config.toml"), fragment.as_bytes());
        run_child_test(
            "preset_parser_child",
            &[
                (CHILD_ENV, "1"),
                ("HOME", home.path().to_str().expect("utf8")),
                (WORKSPACE_ENV, workspace.path().to_str().expect("utf8")),
            ],
        );
    }
}

// ------------------------------------------------------------ wizard wiring

#[test]
fn explicit_init_non_tty_returns_exit_2_without_probing_or_writing() {
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let (cli, provider_options) = parse_cli(&[]);
    let env = MapEnv::new(&[]);
    let config = WizardConfig::new(home.path(), workspace.path(), &env)
        .detection(ollama_detection("qwen3:latest"));
    let mut terminal = ScriptedTerminal::new(false, true);
    let probe_calls = AtomicUsize::new(0);
    let err = run_explicit_ctx(
        &config,
        &mut terminal,
        &cli,
        &provider_options,
        &probe_calls,
    )
    .expect_err("non-TTY --init must fail");
    assert_eq!(crate::cli_error_exit_code(&err), 2);
    assert!(err.to_string().contains("interactive terminal"), "{err:#}");
    assert_eq!(probe_calls.load(Ordering::SeqCst), 0);
    assert!(terminal.prompts.is_empty());
    assert!(!home.path().join(".commandagent").exists());
    assert!(list_tree(workspace.path()).is_empty());
}

#[test]
fn bare_non_tty_never_prompts_probes_or_blocks() {
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let (cli, provider_options) = parse_cli(&[]);
    let env = MapEnv::new(&[]);
    let config = WizardConfig::new(home.path(), workspace.path(), &env)
        .detection(ollama_detection("qwen3:latest"));
    let mut terminal = ScriptedTerminal::new(false, false);
    let probe_calls = AtomicUsize::new(0);
    let proceed = run_bare_ctx(
        &config,
        &mut terminal,
        &cli,
        &provider_options,
        &|_| Ok(None),
        &probe_calls,
    )
    .expect("bare non-TTY");
    assert!(!proceed);
    assert_eq!(probe_calls.load(Ordering::SeqCst), 0);
    assert!(terminal.prompts.is_empty());
    assert!(terminal.out.is_empty());
    assert!(!home.path().join(".commandagent").exists());
    assert!(list_tree(workspace.path()).is_empty());
    assert!(
        bare_prompt_decision(
            &cli,
            &provider_options,
            false,
            true,
            &|| Some(workspace.path().to_path_buf()),
            &|_| Ok(None),
        )
        .is_none()
    );
}

#[test]
fn bare_prompt_declines_when_asked_no_and_continues_with_yes() {
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let (cli, provider_options) = parse_cli(&[]);
    let env = MapEnv::new(&[]);
    let config = WizardConfig::new(home.path(), workspace.path(), &env)
        .detection(ollama_detection("qwen3:latest"));

    let mut declined = ScriptedTerminal::tty().with_lines(&["n"]);
    let probe_calls = AtomicUsize::new(0);
    let proceed = run_bare_ctx(
        &config,
        &mut declined,
        &cli,
        &provider_options,
        &|_| Ok(None),
        &probe_calls,
    )
    .expect("declined bare prompt");
    assert!(!proceed, "declining continues to the REPL");
    assert_eq!(probe_calls.load(Ordering::SeqCst), 0);
    assert_eq!(declined.prompts[0], "設定を始めますか [Y/n] ");
    assert!(!home.path().join(".commandagent/config.toml").exists());

    let mut accepted = ScriptedTerminal::tty().with_lines(&["y", ""]);
    let probe_calls = AtomicUsize::new(0);
    let proceed = run_bare_ctx(
        &config,
        &mut accepted,
        &cli,
        &provider_options,
        &|_| Ok(None),
        &probe_calls,
    )
    .expect("accepted bare prompt");
    assert!(!proceed, "local provider continues into the REPL");
    assert_eq!(probe_calls.load(Ordering::SeqCst), 1);
    let text = std::fs::read_to_string(home.path().join(".commandagent/config.toml"))
        .expect("config written");
    assert!(text.contains("default_preset = \"default\""));
    assert!(text.contains("model = \"qwen3:latest\""));
}

#[test]
fn bare_prompt_with_yes_skips_first_run_question() {
    // Decision (Issue #1600): a first run with `--yes` does not show the
    // first-run setup question; a bare first run without it still asks.
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let (cli, provider_options) = parse_cli(&["--yes"]);
    let (plain_cli, plain_provider_options) = parse_cli(&[]);
    let root = || Some(workspace.path().to_path_buf());
    assert!(
        bare_prompt_decision(
            &plain_cli,
            &plain_provider_options,
            true,
            true,
            &root,
            &|_| Ok(None),
        )
        .is_some(),
        "without --yes a first run still asks"
    );
    assert!(
        bare_prompt_decision(&cli, &provider_options, true, true, &root, &|_| Ok(None)).is_none(),
        "--yes must not offer the first-run wizard"
    );

    let env = MapEnv::new(&[]);
    let config = WizardConfig::new(home.path(), workspace.path(), &env)
        .detection(ollama_detection("qwen3:latest"));
    let mut terminal = ScriptedTerminal::tty();
    let probe_calls = AtomicUsize::new(0);
    let proceed = run_bare_ctx(
        &config,
        &mut terminal,
        &cli,
        &provider_options,
        &|_| Ok(None),
        &probe_calls,
    )
    .expect("first run with --yes");
    assert!(!proceed, "--yes continues to the REPL");
    assert_eq!(probe_calls.load(Ordering::SeqCst), 0);
    assert!(terminal.prompts.is_empty());
    assert!(terminal.out.is_empty());
    assert!(!home.path().join(".commandagent").exists());
    assert!(list_tree(workspace.path()).is_empty());
}

#[test]
fn bare_prompt_decision_skips_broken_config_and_offers_for_commented_template() {
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let (cli, provider_options) = parse_cli(&[]);
    let dir = private_dir(workspace.path());
    write_private_file(
        &dir.join("config.toml"),
        b"# default_preset = \"default\"\n# [preset.default]\n",
    );
    let commented_check = |root: &Path| {
        crate::config::default_preset::resolve_effective_preset_name_with_home(
            root,
            None,
            false,
            Some(home.path()),
        )
    };
    assert_eq!(
        bare_prompt_decision(
            &cli,
            &provider_options,
            true,
            true,
            &|| Some(workspace.path().to_path_buf()),
            &commented_check,
        ),
        Some(workspace.path().to_path_buf())
    );

    write_private_file(
        &dir.join("config.toml"),
        b"default_preset = \"unterminated\n",
    );
    assert!(
        bare_prompt_decision(
            &cli,
            &provider_options,
            true,
            true,
            &|| Some(workspace.path().to_path_buf()),
            &commented_check,
        )
        .is_none(),
        "a broken config must not enter the wizard"
    );
    let env = MapEnv::new(&[]);
    let config = WizardConfig::new(home.path(), workspace.path(), &env)
        .detection(ollama_detection("qwen3:latest"));
    let mut terminal = ScriptedTerminal::tty().with_lines(&["y", ""]);
    let probe_calls = AtomicUsize::new(0);
    let proceed = run_bare_ctx(
        &config,
        &mut terminal,
        &cli,
        &provider_options,
        &commented_check,
        &probe_calls,
    )
    .expect("broken config remains on the normal path");
    assert!(!proceed);
    assert_eq!(probe_calls.load(Ordering::SeqCst), 0);
    assert!(terminal.prompts.is_empty());

    write_private_file(
        &dir.join("config.toml"),
        b"default_preset = \"active\"\n\n[preset.active]\nprovider = \"ollama\"\nmodel = \"m\"\n",
    );
    assert!(
        bare_prompt_decision(
            &cli,
            &provider_options,
            true,
            true,
            &|| Some(workspace.path().to_path_buf()),
            &commented_check,
        )
        .is_none()
    );
}

#[test]
fn bare_prompt_decision_skips_canonicalize_failures_and_selector_flags() {
    let workspace = tempfile::tempdir().expect("workspace");
    let missing = workspace.path().join("missing-workspace-1359");
    let (bad_cli, provider_options) = parse_cli(&["--cwd", missing.to_str().expect("utf8")]);
    assert!(bare_workspace_root(&bad_cli).is_none());
    assert!(
        bare_prompt_decision(
            &bad_cli,
            &provider_options,
            true,
            true,
            &|| bad_cli.cwd.as_ref().and_then(|cwd| cwd.canonicalize().ok()),
            &|_| Ok(None),
        )
        .is_none()
    );
    let config_error = crate::config::Config::from_cli(bad_cli.clone())
        .expect_err("missing workspace root must fail config resolution");
    assert_eq!(
        crate::cli_error_exit_code(&crate::cli_argument_error(config_error)),
        2
    );

    let (cli, provider_options) = parse_cli(&[]);
    let root = || Some(workspace.path().to_path_buf());
    assert_eq!(
        bare_prompt_decision(&cli, &provider_options, true, true, &root, &|_| Ok(None)),
        Some(workspace.path().to_path_buf())
    );

    let selector_cases: &[&[&str]] = &[
        &["--model", "m"],
        &["--provider", "ollama"],
        &["--planner-model", "m"],
        &["--planner-provider", "ollama"],
        &["--preset", "preset"],
        &["--no-preset"],
        &["--prompt", "hi"],
        &["--doctor"],
        &["--ux-demo"],
        &["--init-config"],
        &["--init"],
        &["--extensions"],
        &["--workflow", "workflow.yaml"],
        &["just a goal"],
    ];
    for args in selector_cases {
        let (cli, provider_options) = parse_cli(args);
        assert!(
            bare_prompt_decision(&cli, &provider_options, true, true, &root, &|_| Ok(None))
                .is_none(),
            "{args:?} must not offer the wizard"
        );
    }
    let base_url_options = ProviderCliOptions {
        base_url: Some("http://127.0.0.1:8000".to_string()),
        ..ProviderCliOptions::default()
    };
    assert!(
        bare_prompt_decision(&cli, &base_url_options, true, true, &root, &|_| Ok(None)).is_none()
    );
    let api_key_options = ProviderCliOptions {
        api_key_env: Some("GATEWAY_KEY".to_string()),
        ..ProviderCliOptions::default()
    };
    assert!(
        bare_prompt_decision(&cli, &api_key_options, true, true, &root, &|_| Ok(None)).is_none()
    );
}

#[test]
fn explicit_init_local_ollama_writes_private_config_and_continues_to_repl() {
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let (cli, provider_options) = parse_cli(&[]);
    let env = MapEnv::new(&[]);
    let config = WizardConfig::new(home.path(), workspace.path(), &env)
        .detection(ollama_detection("qwen3:latest"));
    let mut terminal = ScriptedTerminal::tty().with_lines(&[""]);
    let probe_calls = AtomicUsize::new(0);
    let exit = run_explicit_ctx(
        &config,
        &mut terminal,
        &cli,
        &provider_options,
        &probe_calls,
    )
    .expect("explicit init");
    assert!(!exit, "local provider continues to the REPL");
    assert_eq!(probe_calls.load(Ordering::SeqCst), 1);
    let path = home.path().join(".commandagent/config.toml");
    let text = std::fs::read_to_string(&path).expect("config text");
    assert!(text.contains("default_preset = \"default\""));
    assert!(text.contains("provider = \"ollama\""));
    assert!(text.contains("model = \"qwen3:latest\""));
    assert!(!text.contains("ollama_host"), "{text}");
    let metadata = std::fs::metadata(&path).expect("config metadata");
    assert_eq!(metadata.mode() & 0o777, 0o600);
    assert_eq!(metadata.nlink(), 1);
    assert!(terminal.combined().contains("Ollama"));
}

#[test]
fn explicit_init_custom_ollama_host_writes_preset_and_resolves() {
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let (cli, provider_options) = parse_cli(&[]);
    let env = MapEnv::new(&[]);
    let mut detection = ollama_detection("qwen3:latest");
    detection.ollama_base = Some("http://127.0.0.1:18011".to_string());
    let config = WizardConfig::new(home.path(), workspace.path(), &env).detection(detection);
    let mut terminal = ScriptedTerminal::tty().with_lines(&[""]);
    let probe_calls = AtomicUsize::new(0);
    let exit = run_explicit_ctx(
        &config,
        &mut terminal,
        &cli,
        &provider_options,
        &probe_calls,
    )
    .expect("explicit init");
    assert!(!exit);
    let text = std::fs::read_to_string(home.path().join(".commandagent/config.toml"))
        .expect("config text");
    assert!(text.contains("default_preset = \"default\""), "{text}");
    assert!(text.contains("provider = \"ollama\""), "{text}");
    assert!(
        text.contains("ollama_host = \"http://127.0.0.1:18011\""),
        "{text}"
    );
    assert!(text.contains("model = \"qwen3:latest\""), "{text}");
    run_child_test(
        "ollama_host_preset_child",
        &[
            (OLLAMA_HOST_CHILD_ENV, "1"),
            ("HOME", home.path().to_str().expect("utf8")),
            (WORKSPACE_ENV, workspace.path().to_str().expect("utf8")),
            (EXPECTED_OLLAMA_HOST_ENV, "http://127.0.0.1:18011"),
        ],
    );
}

#[test]
fn preset_toml_writes_ollama_host_only_when_non_default() {
    let draft = PresetDraft {
        provider: PresetProvider::Ollama,
        base_url: None,
        model: "qwen3:latest".to_string(),
    };
    let default = write_config::preset_toml_with_ollama_host(
        "default",
        &draft,
        Some("http://localhost:11434/"),
    )
    .expect("fragment");
    assert_eq!(
        default,
        "default_preset = \"default\"\n\n[preset.default]\nprovider = \"ollama\"\nmodel = \"qwen3:latest\"\n"
    );
    let custom = write_config::preset_toml_with_ollama_host(
        "default",
        &draft,
        Some("http://127.0.0.1:18011/v1/"),
    )
    .expect("fragment");
    assert!(
        custom.contains("ollama_host = \"http://127.0.0.1:18011\"\n"),
        "{custom}"
    );
    for bad in [
        "http://user:secret@127.0.0.1:11434",
        "http://127.0.0.1:11434?token=secret",
        "ftp://127.0.0.1:11434",
    ] {
        assert!(
            write_config::preset_toml_with_ollama_host("default", &draft, Some(bad)).is_none(),
            "{bad:?} must be refused"
        );
    }
    let wrong_provider = PresetDraft {
        provider: PresetProvider::OpenAi,
        base_url: None,
        model: "gpt-5.6-terra".to_string(),
    };
    assert!(write_config::preset_toml_with_ollama_host("default", &wrong_provider, None).is_some());
    assert!(
        write_config::preset_toml_with_ollama_host(
            "default",
            &wrong_provider,
            Some("http://127.0.0.1:18011"),
        )
        .is_none()
    );
}

#[test]
fn explicit_init_lm_studio_default_and_custom_base_url_presets() {
    let (cli, provider_options) = parse_cli(&[]);
    let env = MapEnv::new(&[]);

    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let default_config = WizardConfig::new(home.path(), workspace.path(), &env)
        .detection(lm_studio_detection("lm-model", "http://localhost:1234"));
    let mut terminal = ScriptedTerminal::tty().with_lines(&[""]);
    let probe_calls = AtomicUsize::new(0);
    let exit = run_explicit_ctx(
        &default_config,
        &mut terminal,
        &cli,
        &provider_options,
        &probe_calls,
    )
    .expect("default LM Studio");
    assert!(!exit);
    let text = std::fs::read_to_string(home.path().join(".commandagent/config.toml"))
        .expect("config text");
    assert!(text.contains("provider = \"lm-studio\""));
    assert!(!text.contains("base_url"));

    let home2 = tempfile::tempdir().expect("home2");
    let workspace2 = tempfile::tempdir().expect("workspace2");
    let custom_config = WizardConfig::new(home2.path(), workspace2.path(), &env)
        .detection(lm_studio_detection("lm-model", "http://127.0.0.1:9999"));
    let mut terminal2 = ScriptedTerminal::tty().with_lines(&[""]);
    let probe_calls2 = AtomicUsize::new(0);
    let exit = run_explicit_ctx(
        &custom_config,
        &mut terminal2,
        &cli,
        &provider_options,
        &probe_calls2,
    )
    .expect("custom LM Studio");
    assert!(!exit);
    let text = std::fs::read_to_string(home2.path().join(".commandagent/config.toml"))
        .expect("config text");
    assert!(text.contains("provider = \"openai-compatible\""));
    assert!(text.contains("base_url = \"http://127.0.0.1:9999\""));
    assert!(text.contains("model = \"lm-model\""));
}

#[test]
fn explicit_init_commandinfer_and_vllm_write_openai_compatible_presets() {
    let (cli, provider_options) = parse_cli(&[]);
    let env = MapEnv::new(&[]);
    for detection in [
        commandinfer_detection("ci-model", "http://127.0.0.1:8000"),
        {
            let mut detection = Detection::empty();
            detection.vllm = Some(vec![ProbedModel {
                id: "vllm-model".to_string(),
                writable: true,
            }]);
            detection.vllm_base = Some("http://127.0.0.1:8001".to_string());
            detection
        },
    ] {
        let home = tempfile::tempdir().expect("home");
        let workspace = tempfile::tempdir().expect("workspace");
        let config = WizardConfig::new(home.path(), workspace.path(), &env).detection(detection);
        let mut terminal = ScriptedTerminal::tty().with_lines(&[""]);
        let probe_calls = AtomicUsize::new(0);
        let exit = run_explicit_ctx(
            &config,
            &mut terminal,
            &cli,
            &provider_options,
            &probe_calls,
        )
        .expect("commandinfer/vllm");
        assert!(!exit);
        let text = std::fs::read_to_string(home.path().join(".commandagent/config.toml"))
            .expect("config text");
        assert!(text.contains("provider = \"openai-compatible\""));
        assert!(text.contains("base_url = \"http://127.0.0.1:800"));
        assert!(text.contains("default_preset = \"default\""));
    }
}

#[test]
fn explicit_init_remote_saves_key_privately_and_requests_restart() {
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let (cli, provider_options) = parse_cli(&[]);
    let env = MapEnv::new(&[]);
    let config = WizardConfig::new(home.path(), workspace.path(), &env);
    let mut terminal = ScriptedTerminal::tty()
        .with_lines(&["1", ""])
        .with_secrets(&[SecretRead::Value(secret_from(SYNTHETIC_KEY))]);
    let probe_calls = AtomicUsize::new(0);
    let exit = run_explicit_ctx(
        &config,
        &mut terminal,
        &cli,
        &provider_options,
        &probe_calls,
    )
    .expect("remote save key");
    assert!(exit, "a newly saved key asks for a restart");

    let credentials_path = home.path().join(".commandagent/credentials.env");
    let content = std::fs::read_to_string(&credentials_path).expect("credentials");
    assert_eq!(content, format!("OPENAI_API_KEY={SYNTHETIC_KEY}\n"));
    let metadata = std::fs::metadata(&credentials_path).expect("credentials metadata");
    assert_eq!(metadata.mode() & 0o777, 0o600);
    assert_eq!(metadata.nlink(), 1);

    let config_path = home.path().join(".commandagent/config.toml");
    let config_text = std::fs::read_to_string(&config_path).expect("config");
    assert!(config_text.contains("provider = \"openai\""));
    assert!(config_text.contains("model = \"gpt-5.6-terra\""));
    assert!(!terminal.combined().contains(SYNTHETIC_KEY));
    assert!(terminal.combined().contains("Saved OPENAI_API_KEY"));
    for path in list_tree(home.path()) {
        if path != credentials_path {
            assert!(
                !file_contains(&path, SYNTHETIC_KEY),
                "secret leaked into {}",
                path.display()
            );
        }
    }
    for path in list_tree(workspace.path()) {
        assert!(!file_contains(&path, SYNTHETIC_KEY));
    }
    assert!(list_tree(workspace.path()).is_empty());
}

#[test]
fn explicit_init_remote_skips_key_with_manual_steps_and_never_shows_editor_on_skip() {
    let (cli, provider_options) = parse_cli(&[]);
    let env = MapEnv::new(&[]);
    for secret in [
        SecretRead::Skipped,
        SecretRead::Unavailable,
        SecretRead::TooLong,
    ] {
        let home = tempfile::tempdir().expect("home");
        let workspace = tempfile::tempdir().expect("workspace");
        let config = WizardConfig::new(home.path(), workspace.path(), &env);
        let mut terminal = ScriptedTerminal::tty()
            .with_lines(&["1", ""])
            .with_secrets(&[secret]);
        let probe_calls = AtomicUsize::new(0);
        let exit = run_explicit_ctx(
            &config,
            &mut terminal,
            &cli,
            &provider_options,
            &probe_calls,
        )
        .expect("remote skip key");
        assert!(exit, "a skipped key leaves manual steps and exits");
        assert!(
            !home.path().join(".commandagent/credentials.env").exists(),
            "no credential file is created on skip"
        );
        assert!(
            terminal
                .combined()
                .contains("export OPENAI_API_KEY=<your key>"),
            "manual export step missing: {}",
            terminal.combined()
        );
        assert!(!terminal.combined().contains("$EDITOR"));
        assert!(!terminal.combined().contains(SYNTHETIC_KEY));
        assert!(home.path().join(".commandagent/config.toml").exists());
    }
}

#[test]
fn explicit_init_remote_with_configured_key_continues_to_repl_without_prompting() {
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let (cli, provider_options) = parse_cli(&[]);
    let env = MapEnv::new(&[]);
    let config = WizardConfig::new(home.path(), workspace.path(), &env).keys(&["OPENAI_API_KEY"]);
    let mut terminal = ScriptedTerminal::tty().with_lines(&["1", ""]);
    let probe_calls = AtomicUsize::new(0);
    let exit = run_explicit_ctx(
        &config,
        &mut terminal,
        &cli,
        &provider_options,
        &probe_calls,
    )
    .expect("configured key");
    assert!(!exit, "configured key continues to the REPL");
    assert!(
        terminal
            .prompts
            .iter()
            .all(|prompt| !prompt.contains("Enter a key")),
        "hidden prompt should not be shown"
    );
    assert!(home.path().join(".commandagent/config.toml").exists());
    assert!(!home.path().join(".commandagent/credentials.env").exists());
    assert!(terminal.combined().contains("OPENAI_API_KEY: configured"));
}

#[test]
fn explicit_init_offers_anthropic_and_asks_for_a_model() {
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let (cli, provider_options) = parse_cli(&[]);
    let env = MapEnv::new(&[]);
    let config =
        WizardConfig::new(home.path(), workspace.path(), &env).keys(&["ANTHROPIC_API_KEY"]);
    let mut terminal = ScriptedTerminal::tty().with_lines(&["3", "", "claude-x"]);
    let probe_calls = AtomicUsize::new(0);
    let exit = run_explicit_ctx(
        &config,
        &mut terminal,
        &cli,
        &provider_options,
        &probe_calls,
    )
    .expect("anthropic setup");

    assert!(!exit, "a configured key continues to the REPL");
    assert!(terminal.combined().contains("Anthropic (remote)"));
    assert!(
        terminal
            .combined()
            .contains("ANTHROPIC_API_KEY: configured")
    );
    assert!(
        terminal.combined().contains("Enter a model ID."),
        "an Anthropic model has no default: {}",
        terminal.combined()
    );
    let config_text =
        std::fs::read_to_string(home.path().join(".commandagent/config.toml")).expect("config");
    assert!(
        config_text.contains("provider = \"anthropic\""),
        "{config_text}"
    );
    assert!(
        config_text.contains("model = \"claude-x\""),
        "{config_text}"
    );
}

#[test]
fn explicit_init_remote_with_existing_credentials_file_shows_editor_steps() {
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let dir = private_dir(home.path());
    let credentials_path = dir.join("credentials.env");
    let existing = format!("GEMINI_API_KEY={SYNTHETIC_KEY}\n");
    write_private_file(&credentials_path, existing.as_bytes());
    let before = metadata_snapshot(&credentials_path);
    let (cli, provider_options) = parse_cli(&[]);
    let env = MapEnv::new(&[]);
    let config = WizardConfig::new(home.path(), workspace.path(), &env);
    let mut terminal = ScriptedTerminal::tty().with_lines(&["2", ""]);
    let probe_calls = AtomicUsize::new(0);
    let exit = run_explicit_ctx(
        &config,
        &mut terminal,
        &cli,
        &provider_options,
        &probe_calls,
    )
    .expect("existing credentials");
    assert!(exit);
    assert!(terminal.combined().contains("$EDITOR"));
    assert!(
        terminal
            .combined()
            .contains(&credentials_path.display().to_string())
    );
    assert!(
        terminal
            .combined()
            .contains("export GEMINI_API_KEY=<your key>")
    );
    assert!(
        terminal
            .prompts
            .iter()
            .all(|prompt| !prompt.contains("Enter a key"))
    );
    assert!(!terminal.combined().contains(SYNTHETIC_KEY));
    assert_eq!(metadata_snapshot(&credentials_path), before);
    let config_text =
        std::fs::read_to_string(home.path().join(".commandagent/config.toml")).expect("config");
    assert!(config_text.contains("provider = \"gemini\""));
}

#[test]
fn explicit_init_existing_config_shows_fragment_and_leaves_bytes_unchanged() {
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let dir = private_dir(home.path());
    let config_path = dir.join("config.toml");
    let existing =
        b"default_preset = \"thing\"\n\n[preset.default]\nprovider = \"ollama\"\nmodel = \"m\"\n";
    write_private_file(&config_path, existing);
    let before = metadata_snapshot(&config_path);
    let (cli, provider_options) = parse_cli(&[]);
    let env = MapEnv::new(&[]);
    let config = WizardConfig::new(home.path(), workspace.path(), &env)
        .detection(ollama_detection("qwen3:latest"));
    let mut terminal = ScriptedTerminal::tty().with_lines(&[""]);
    let probe_calls = AtomicUsize::new(0);
    let exit = run_explicit_ctx(
        &config,
        &mut terminal,
        &cli,
        &provider_options,
        &probe_calls,
    )
    .expect("existing config");
    assert!(exit, "existing config shows a fragment and exits 0");
    assert!(terminal.combined().contains("already exists"));
    assert!(
        terminal
            .combined()
            .contains("default_preset = \"default-2\"")
    );
    assert!(terminal.combined().contains("[preset.default-2]"));
    assert_eq!(metadata_snapshot(&config_path), before);
}

#[test]
fn explicit_init_workspace_config_wins_and_home_is_untouched() {
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let dir = private_dir(workspace.path());
    let existing = b"[preset.default]\nprovider = \"ollama\"\nmodel = \"m\"\n";
    write_private_file(&dir.join("config.toml"), existing);
    let (cli, provider_options) = parse_cli(&[]);
    let env = MapEnv::new(&[]);
    let config = WizardConfig::new(home.path(), workspace.path(), &env)
        .detection(ollama_detection("qwen3:latest"));
    let mut terminal = ScriptedTerminal::tty().with_lines(&[""]);
    let probe_calls = AtomicUsize::new(0);
    let exit = run_explicit_ctx(
        &config,
        &mut terminal,
        &cli,
        &provider_options,
        &probe_calls,
    )
    .expect("workspace existing config");
    assert!(exit);
    assert!(terminal.combined().contains("default-2"));
    assert!(!home.path().join(".commandagent").exists());
    assert_eq!(
        std::fs::read(dir.join("config.toml")).expect("workspace config"),
        existing
    );
}

#[test]
fn explicit_init_writes_workspace_config_when_home_is_unset() {
    let workspace = tempfile::tempdir().expect("workspace");
    let (cli, provider_options) = parse_cli(&[]);
    let env = MapEnv::new(&[]);
    let mut config = WizardConfig::new(Path::new("/nonexistent-home-1359"), workspace.path(), &env)
        .detection(ollama_detection("qwen3:latest"));
    config.home = None;
    let mut terminal = ScriptedTerminal::tty().with_lines(&[""]);
    let probe_calls = AtomicUsize::new(0);
    let exit = run_explicit_ctx(
        &config,
        &mut terminal,
        &cli,
        &provider_options,
        &probe_calls,
    )
    .expect("workspace config without HOME");
    assert!(!exit);
    assert!(workspace.path().join(".commandagent/config.toml").exists());
}

#[test]
fn existing_config_over_limit_or_non_utf8_uses_fallback_name() {
    let home = tempfile::tempdir().expect("home");
    let dir = private_dir(home.path());
    let config_path = dir.join("config.toml");
    let huge = vec![b'#'; 1024 * 1024 + 32];
    write_private_file(&config_path, &huge);
    let outcome = write_config::write_config(home.path(), &dummy_draft(), &default_create_ops())
        .expect("huge config");
    match outcome {
        ConfigOutcome::Existing { fragment, .. } => {
            assert!(
                fragment.contains("default_preset = \"default-2\""),
                "{fragment}"
            );
        }
        other => panic!("expected Existing, got {other:?}"),
    }

    let home2 = tempfile::tempdir().expect("home2");
    let dir2 = private_dir(home2.path());
    write_private_file(&dir2.join("config.toml"), &[0xff, 0xfe, 0x00, 0x01]);
    let outcome = write_config::write_config(home2.path(), &dummy_draft(), &default_create_ops())
        .expect("non-UTF8 config");
    match outcome {
        ConfigOutcome::Existing { fragment, .. } => {
            assert!(
                fragment.contains("default_preset = \"default\""),
                "{fragment}"
            );
        }
        other => panic!("expected Existing, got {other:?}"),
    }
}

#[test]
fn wizard_stops_on_existing_credentials_symlink_dir_or_fifo_without_editor() {
    let (cli, provider_options) = parse_cli(&[]);
    let env = MapEnv::new(&[]);

    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let dir = private_dir(home.path());
    let target = home.path().join("real-credentials.env");
    write_private_file(&target, b"target contents stay");
    let before = metadata_snapshot(&target);
    symlink(&target, dir.join("credentials.env")).expect("symlink");
    let state = crate::config::credentials_store::load_from_home(home.path());
    assert!(matches!(
        state,
        crate::config::credentials_store::StoreState::Refused(_)
    ));
    assert_credentials_file_stops(
        &cli,
        &provider_options,
        &env,
        home.path(),
        workspace.path(),
        state,
        "symlink",
    );
    assert_eq!(metadata_snapshot(&target), before);

    for kind in ["dir", "fifo", "mode0644", "nlink2", "commandagent_symlink"] {
        let home = tempfile::tempdir().expect("home");
        let workspace = tempfile::tempdir().expect("workspace");
        if kind == "commandagent_symlink" {
            let real = tempfile::tempdir().expect("real");
            symlink(real.path(), home.path().join(".commandagent")).expect("dir symlink");
            let state = crate::config::credentials_store::load_from_home(home.path());
            assert!(
                matches!(
                    state,
                    crate::config::credentials_store::StoreState::Ignored(_)
                        | crate::config::credentials_store::StoreState::Refused(_)
                ),
                "{kind}: {state:?}"
            );
            assert_credentials_file_stops(
                &cli,
                &provider_options,
                &env,
                home.path(),
                workspace.path(),
                state,
                kind,
            );
            assert!(!real.path().join("config.toml").exists());
            continue;
        }
        let dir = private_dir(home.path());
        let credentials = dir.join("credentials.env");
        match kind {
            "dir" => std::fs::create_dir(&credentials).expect("dir"),
            "fifo" => make_fifo(&credentials),
            "mode0644" => write_file_with_mode(
                &credentials,
                b"OPENAI_API_KEY=synthetic-mode-value-0000\n",
                0o644,
            ),
            "nlink2" => {
                write_private_file(&credentials, b"OPENAI_API_KEY=synthetic-link-value-0000\n");
                std::fs::hard_link(&credentials, dir.join("credentials.second"))
                    .expect("hard link");
            }
            _ => unreachable!(),
        }
        let state = crate::config::credentials_store::load_from_home(home.path());
        assert!(
            matches!(
                state,
                crate::config::credentials_store::StoreState::Refused(_)
            ),
            "{kind}: {state:?}"
        );
        assert_credentials_file_stops(
            &cli,
            &provider_options,
            &env,
            home.path(),
            workspace.path(),
            state,
            kind,
        );
    }
}

fn assert_credentials_file_stops(
    cli: &Cli,
    provider_options: &ProviderCliOptions,
    env: &MapEnv,
    home: &Path,
    workspace: &Path,
    state: crate::config::credentials_store::StoreState,
    label: &str,
) {
    let mut config = WizardConfig::new(home, workspace, env);
    config.store = state;
    let mut terminal = ScriptedTerminal::tty().with_lines(&["1", ""]);
    let probe_calls = AtomicUsize::new(0);
    let started = Instant::now();
    let err = match run_explicit_ctx(&config, &mut terminal, cli, provider_options, &probe_calls) {
        Ok(_) => panic!("{label}: expected an error"),
        Err(err) => err,
    };
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{label}: blocked"
    );
    assert_eq!(crate::cli_error_exit_code(&err), 1, "{label}");
    let combined = terminal.combined();
    assert!(!combined.contains("$EDITOR"), "{label}: {combined}");
    assert!(!combined.contains("Saved"), "{label}: {combined}");
    assert!(
        !home.join(".commandagent/config.toml").exists(),
        "{label}: config.toml must not be created"
    );
}

#[test]
fn existing_credentials_with_refused_snapshot_shows_export_without_editor() {
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let dir = private_dir(home.path());
    let credentials = dir.join("credentials.env");
    let huge = vec![b'A'; 1024 * 1024 + 64];
    write_private_file(&credentials, &huge);
    let state = crate::config::credentials_store::load_from_home(home.path());
    assert!(matches!(
        state,
        crate::config::credentials_store::StoreState::Refused(_)
    ));
    let (cli, provider_options) = parse_cli(&[]);
    let env = MapEnv::new(&[]);
    let mut config = WizardConfig::new(home.path(), workspace.path(), &env);
    config.store = state;
    let mut terminal = ScriptedTerminal::tty().with_lines(&["1", ""]);
    let probe_calls = AtomicUsize::new(0);
    let exit = run_explicit_ctx(
        &config,
        &mut terminal,
        &cli,
        &provider_options,
        &probe_calls,
    )
    .expect("valid oversized credentials file");
    assert!(exit);
    let combined = terminal.combined();
    assert!(
        combined.contains("export OPENAI_API_KEY=<your key>"),
        "{combined}"
    );
    assert!(!combined.contains("$EDITOR"), "{combined}");
    assert!(
        terminal
            .prompts
            .iter()
            .all(|prompt| !prompt.contains("Enter a key")),
        "{combined}"
    );
    assert_eq!(
        std::fs::metadata(&credentials).expect("metadata").len(),
        huge.len() as u64
    );
    assert!(home.path().join(".commandagent/config.toml").exists());
}

#[test]
fn post_start_loaded_snapshot_still_rechecks_the_credentials_file() {
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let dir = private_dir(home.path());
    let credentials = dir.join("credentials.env");
    write_private_file(&credentials, b"OPENAI_API_KEY=\n");
    let state = crate::config::credentials_store::load_from_home(home.path());
    assert!(matches!(
        state,
        crate::config::credentials_store::StoreState::Loaded(_)
    ));
    std::fs::remove_file(&credentials).expect("remove");
    let target = home.path().join("swapped-target");
    write_private_file(&target, b"swapped target stays");
    let before = metadata_snapshot(&target);
    symlink(&target, &credentials).expect("swap to symlink");
    let (cli, provider_options) = parse_cli(&[]);
    let env = MapEnv::new(&[]);
    let mut config = WizardConfig::new(home.path(), workspace.path(), &env);
    config.store = state;
    let mut terminal = ScriptedTerminal::tty().with_lines(&["1", ""]);
    let probe_calls = AtomicUsize::new(0);
    let err = match run_explicit_ctx(
        &config,
        &mut terminal,
        &cli,
        &provider_options,
        &probe_calls,
    ) {
        Ok(_) => panic!("post-start symlink swap must error"),
        Err(err) => err,
    };
    assert_eq!(crate::cli_error_exit_code(&err), 1);
    assert!(!terminal.combined().contains("$EDITOR"));
    assert!(!home.path().join(".commandagent/config.toml").exists());
    assert_eq!(metadata_snapshot(&target), before);
}

#[test]
fn wizard_stops_on_existing_config_symlink_dir_or_fifo() {
    let (cli, provider_options) = parse_cli(&[]);
    let env = MapEnv::new(&[]);
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let dir = private_dir(home.path());
    let target = home.path().join("real-config.toml");
    write_private_file(&target, b"target config bytes");
    let before = metadata_snapshot(&target);
    symlink(&target, dir.join("config.toml")).expect("symlink");
    let config = WizardConfig::new(home.path(), workspace.path(), &env)
        .detection(ollama_detection("qwen3:latest"));
    let mut terminal = ScriptedTerminal::tty().with_lines(&[""]);
    let probe_calls = AtomicUsize::new(0);
    let err = run_explicit_ctx(
        &config,
        &mut terminal,
        &cli,
        &provider_options,
        &probe_calls,
    )
    .expect_err("config symlink must stop");
    assert_eq!(crate::cli_error_exit_code(&err), 1);
    assert_eq!(metadata_snapshot(&target), before);

    for kind in ["dir", "fifo"] {
        let home = tempfile::tempdir().expect("home");
        let workspace = tempfile::tempdir().expect("workspace");
        let dir = private_dir(home.path());
        if kind == "dir" {
            std::fs::create_dir(dir.join("config.toml")).expect("dir");
        } else {
            make_fifo(&dir.join("config.toml"));
        }
        let config = WizardConfig::new(home.path(), workspace.path(), &env)
            .detection(ollama_detection("qwen3:latest"));
        let mut terminal = ScriptedTerminal::tty().with_lines(&[""]);
        let probe_calls = AtomicUsize::new(0);
        let started = Instant::now();
        let err = run_explicit_ctx(
            &config,
            &mut terminal,
            &cli,
            &provider_options,
            &probe_calls,
        )
        .expect_err("existing non-regular config must stop");
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(crate::cli_error_exit_code(&err), 1);
    }
}

#[test]
fn kev_reachable_surfaces_an_informational_hint_and_is_not_enabled() {
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let mut detection = ollama_detection("qwen3:latest");
    detection.kev_reachable = true;
    let (cli, provider_options) = parse_cli(&[]);
    let env = MapEnv::new(&[]);
    let config = WizardConfig::new(home.path(), workspace.path(), &env).detection(detection);
    let mut terminal = ScriptedTerminal::tty().with_lines(&[""]);
    let probe_calls = AtomicUsize::new(0);
    let exit = run_explicit_ctx(
        &config,
        &mut terminal,
        &cli,
        &provider_options,
        &probe_calls,
    )
    .expect("kev hint");
    assert!(!exit);
    assert!(terminal.combined().contains("CommandKev"));
    let text =
        std::fs::read_to_string(home.path().join(".commandagent/config.toml")).expect("config");
    assert!(!text.to_ascii_lowercase().contains("kev"), "{text}");
}

#[test]
fn offline_wizard_omits_remote_guidance_and_remote_choices() {
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let (cli, provider_options) = parse_cli(&["--offline"]);
    let env = MapEnv::new(&[]);
    let mut config = WizardConfig::new(home.path(), workspace.path(), &env);
    config.offline = true;
    let mut terminal = ScriptedTerminal::tty();
    let probe_calls = AtomicUsize::new(0);
    let exit = run_explicit_ctx(
        &config,
        &mut terminal,
        &cli,
        &provider_options,
        &probe_calls,
    )
    .expect("offline with nothing detected");
    assert!(exit);
    let combined = terminal.combined();
    assert!(combined.contains("commandagent --ux-demo"), "{combined}");
    assert_eq!(
        combined.matches("No local provider was detected.").count(),
        1,
        "{combined}"
    );
    assert!(!combined.contains("OPENAI_API_KEY"), "{combined}");
    assert!(!combined.contains("GEMINI_API_KEY"), "{combined}");
    assert!(!combined.contains("OpenAI"), "{combined}");
    assert!(!combined.contains("Gemini"), "{combined}");
    assert!(terminal.prompts.is_empty());
    assert!(!home.path().join(".commandagent").exists());
}

#[test]
fn probe_blocked_shows_shortest_guidance_without_probing_or_writing() {
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let (cli, provider_options) = parse_cli(&[]);
    let env = MapEnv::new(&[]);
    let mut config = WizardConfig::new(home.path(), workspace.path(), &env)
        .detection(ollama_detection("qwen3:latest"));
    config.probe_blocked = true;
    let mut terminal = ScriptedTerminal::tty();
    let probe_calls = AtomicUsize::new(0);
    let exit = run_explicit_ctx(
        &config,
        &mut terminal,
        &cli,
        &provider_options,
        &probe_calls,
    )
    .expect("probe blocked");
    assert!(exit);
    assert_eq!(probe_calls.load(Ordering::SeqCst), 0);
    assert!(terminal.prompts.is_empty());
    assert!(terminal.combined().contains("commandagent --ux-demo"));
    assert!(!home.path().join(".commandagent").exists());
}

#[test]
fn provider_selection_eof_shows_guidance_and_exits_cleanly() {
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let (cli, provider_options) = parse_cli(&[]);
    let env = MapEnv::new(&[]);
    let config = WizardConfig::new(home.path(), workspace.path(), &env)
        .detection(ollama_detection("qwen3:latest"));
    let mut terminal = ScriptedTerminal::tty();
    let probe_calls = AtomicUsize::new(0);
    let exit = run_explicit_ctx(
        &config,
        &mut terminal,
        &cli,
        &provider_options,
        &probe_calls,
    )
    .expect("selection EOF");
    assert!(exit);
    assert!(terminal.combined().contains("commandagent --ux-demo"));
    assert!(!home.path().join(".commandagent").exists());
}

#[test]
fn secret_buffer_debug_is_redacted() {
    let input = secret_from(SYNTHETIC_KEY);
    assert_eq!(input.len(), SYNTHETIC_KEY.len());
    let shown = format!("{input:?} {input:#?}");
    assert_eq!(shown, "<redacted> <redacted>");
    assert!(!shown.contains(SYNTHETIC_KEY));
}

// ------------------------------------------------------------ terminal seam

struct FakeOps {
    stdin_fd: RawFd,
    orig: libc::termios,
    tcgetattr_ok: bool,
    set_ok: bool,
    register_ok: bool,
    bytes: VecDeque<u8>,
    stdin_results: VecDeque<ReadResult>,
    stdin_nval: bool,
    timeout_nval: bool,
    timeout_failed: bool,
    last_timeout_poll: bool,
    signal_nval: Option<usize>,
    signals: VecDeque<usize>,
    signal_results: VecDeque<ReadResult>,
    signal_read_fds: Vec<(RawFd, usize)>,
    next_pipe: usize,
    registered: Vec<(i32, u64)>,
    next_token: u64,
    set_calls: Vec<libc::tcflag_t>,
    unregistered: Vec<u64>,
    flushed: Vec<i32>,
    prompts: Vec<String>,
}

impl FakeOps {
    fn new(bytes: &[u8]) -> Self {
        Self {
            stdin_fd: 0,
            orig: default_termios(),
            tcgetattr_ok: true,
            set_ok: true,
            register_ok: true,
            bytes: bytes.iter().copied().collect(),
            stdin_results: VecDeque::new(),
            stdin_nval: false,
            timeout_nval: false,
            timeout_failed: false,
            last_timeout_poll: false,
            signal_nval: None,
            signals: VecDeque::new(),
            signal_results: VecDeque::new(),
            signal_read_fds: Vec::new(),
            next_pipe: 0,
            registered: Vec::new(),
            next_token: 1,
            set_calls: Vec::new(),
            unregistered: Vec::new(),
            flushed: Vec::new(),
            prompts: Vec::new(),
        }
    }

    fn signal(mut self, index: usize, read_result: ReadResult) -> Self {
        self.signals.push_back(index);
        self.signal_results.push_back(read_result);
        self
    }
}

impl TerminalOps for FakeOps {
    fn make_pipe(&mut self) -> Option<(OwnedFd, OwnedFd)> {
        let mut ends = [-1_i32; 2];
        // SAFETY: `ends` is writable for the two descriptors `pipe` fills in.
        if unsafe { libc::pipe(ends.as_mut_ptr()) } != 0 {
            return None;
        }
        // SAFETY: both descriptors were just returned by `pipe` and are owned here once.
        let read = unsafe { OwnedFd::from_raw_fd(ends[0]) };
        // SAFETY: as above.
        let write = unsafe { OwnedFd::from_raw_fd(ends[1]) };
        self.signal_read_fds
            .push((read.as_raw_fd(), self.next_pipe));
        self.next_pipe += 1;
        Some((read, write))
    }

    fn register_signal(&mut self, signal: i32, write: OwnedFd) -> Option<u64> {
        drop(write);
        if !self.register_ok {
            return None;
        }
        let token = self.next_token;
        self.next_token += 1;
        self.registered.push((signal, token));
        Some(token)
    }

    fn unregister(&mut self, token: u64) -> bool {
        self.unregistered.push(token);
        true
    }

    fn tcgetattr(&mut self, _fd: RawFd) -> Option<libc::termios> {
        self.tcgetattr_ok.then_some(self.orig)
    }

    fn tcsetattr(&mut self, _fd: RawFd, mode: &libc::termios) -> bool {
        self.set_calls.push(mode.c_lflag);
        self.set_ok
    }

    fn tcflush(&mut self, _fd: RawFd, queue: i32) {
        self.flushed.push(queue);
    }

    fn poll(&mut self, fds: &mut [libc::pollfd], timeout_ms: i32) -> PollResult {
        for fd in fds.iter_mut() {
            fd.revents = 0;
        }
        self.last_timeout_poll = timeout_ms >= 0;
        if self.stdin_nval {
            if let Some(slot) = fds.get_mut(0) {
                slot.revents = libc::POLLNVAL;
            }
            return PollResult::Ready(1);
        }
        if timeout_ms < 0 {
            if let Some(index) = self.signal_nval.take() {
                if let Some(slot) = fds.get_mut(index + 1) {
                    slot.revents = libc::POLLNVAL;
                }
                return PollResult::Ready(1);
            }
            if let Some(index) = self.signals.pop_front() {
                if let Some(slot) = fds.get_mut(index + 1) {
                    slot.revents = libc::POLLIN;
                }
                return PollResult::Ready(1);
            }
            if !self.bytes.is_empty() || !self.stdin_results.is_empty() {
                if let Some(slot) = fds.get_mut(0) {
                    slot.revents = libc::POLLIN;
                }
                return PollResult::Ready(1);
            }
            return PollResult::Ready(0);
        }
        if self.timeout_nval {
            if let Some(slot) = fds.get_mut(0) {
                slot.revents = libc::POLLNVAL;
            }
            return PollResult::Ready(1);
        }
        if !self.bytes.is_empty() || !self.stdin_results.is_empty() || self.timeout_failed {
            if let Some(slot) = fds.get_mut(0) {
                slot.revents = libc::POLLIN;
            }
            PollResult::Ready(1)
        } else {
            PollResult::Ready(0)
        }
    }

    fn read(&mut self, fd: RawFd, buffer: &mut [u8]) -> ReadResult {
        if fd == self.stdin_fd {
            if self.last_timeout_poll && self.timeout_failed {
                self.timeout_failed = false;
                return ReadResult::Failed;
            }
            if let Some(result) = self.stdin_results.pop_front() {
                return result;
            }
            let Some(byte) = self.bytes.pop_front() else {
                return ReadResult::Eof;
            };
            buffer[0] = byte;
            return ReadResult::Bytes(1);
        }
        if self
            .signal_read_fds
            .iter()
            .any(|(candidate, _)| *candidate == fd)
        {
            let result = self.signal_results.pop_front().unwrap_or(ReadResult::Eof);
            if let ReadResult::Bytes(_) = result {
                buffer[0] = b'X';
            }
            return result;
        }
        ReadResult::Failed
    }

    fn write_prompt(&mut self, prompt: &str) {
        self.prompts.push(prompt.to_string());
    }
}

fn expect_line(outcome: Result<HiddenOutcome, WizardExit>) -> String {
    match outcome.expect("hidden input") {
        HiddenOutcome::Line(secret) => secret.as_str().expect("utf8").to_string(),
        HiddenOutcome::TooLong => panic!("unexpected TooLong"),
        HiddenOutcome::Unavailable => panic!("unexpected Unavailable"),
    }
}

#[test]
fn term_tcgetattr_failure_yields_unavailable() {
    let mut ops = FakeOps::new(b"value\n");
    ops.tcgetattr_ok = false;
    let outcome = term::read_hidden_line(&mut ops, 0, "prompt: ");
    assert!(matches!(outcome, Ok(HiddenOutcome::Unavailable)));
    assert!(ops.set_calls.is_empty());
    assert!(ops.registered.is_empty());
}

#[test]
fn term_ctrl_c_and_ctrl_d_cancel_with_exit_130_and_restore_termios() {
    for byte in [0x03_u8, 0x04_u8] {
        let mut ops = FakeOps::new(&[byte]);
        let err = term::read_hidden_line(&mut ops, 0, "prompt: ")
            .err()
            .expect("cancel must fail");
        assert_eq!(err.code, 130);
        assert_eq!(ops.set_calls.len(), 2, "raw set and restore");
        let raw = ops.set_calls[0];
        assert_eq!(
            raw & (libc::ECHO | libc::ECHONL | libc::ISIG | libc::ICANON),
            0
        );
        assert_eq!(ops.set_calls[1], ops.orig.c_lflag);
        assert_eq!(ops.unregistered.len(), 3);
        let signals = ops
            .registered
            .iter()
            .map(|(signal, _)| *signal)
            .collect::<Vec<_>>();
        assert_eq!(signals, vec![libc::SIGINT, libc::SIGTERM, libc::SIGHUP]);
        assert_eq!(ops.prompts, vec!["prompt: ".to_string()]);
    }
}

#[test]
fn term_self_pipe_signals_return_their_distinct_exit_codes() {
    for (index, code) in [(0_usize, 130_i32), (1, 143), (2, 129)] {
        let mut ops = FakeOps::new(&[]).signal(index, ReadResult::Bytes(1));
        let err = term::read_hidden_line(&mut ops, 0, "prompt: ")
            .err()
            .expect("signal cancels");
        assert_eq!(err.code, code);
        assert_eq!(ops.set_calls.len(), 2);
        assert_eq!(ops.set_calls[1], ops.orig.c_lflag);
        assert_eq!(ops.unregistered.len(), 3);
    }
}

#[test]
fn term_eof_on_stdin_or_signal_pipe_is_cancel_130() {
    let mut stdin_ops = FakeOps::new(&[]);
    stdin_ops.stdin_results.push_back(ReadResult::Eof);
    let err = term::read_hidden_line(&mut stdin_ops, 0, "prompt: ")
        .err()
        .expect("stdin EOF cancels");
    assert_eq!(err.code, 130);

    let mut signal_ops = FakeOps::new(&[]).signal(1, ReadResult::Eof);
    let err = term::read_hidden_line(&mut signal_ops, 0, "prompt: ")
        .err()
        .expect("signal pipe EOF cancels");
    assert_eq!(err.code, 130);
}

fn assert_termios_restored(ops: &FakeOps) {
    assert_eq!(ops.set_calls.len(), 2, "raw set and restore");
    assert_eq!(ops.set_calls[1], ops.orig.c_lflag);
    assert_eq!(ops.unregistered.len(), 3);
}

#[test]
fn term_read_failure_and_poll_nval_cancel_and_restore_termios() {
    let mut failed = FakeOps::new(&[]);
    failed.stdin_results.push_back(ReadResult::Failed);
    let err = term::read_hidden_line(&mut failed, 0, "prompt: ")
        .err()
        .expect("failed read cancels");
    assert_eq!(err.code, 130);
    assert_termios_restored(&failed);

    let mut nval = FakeOps::new(&[]);
    nval.stdin_nval = true;
    let err = term::read_hidden_line(&mut nval, 0, "prompt: ")
        .err()
        .expect("POLLNVAL cancels");
    assert_eq!(err.code, 130);
    assert_termios_restored(&nval);

    let mut signal_failed = FakeOps::new(&[]).signal(1, ReadResult::Failed);
    let err = term::read_hidden_line(&mut signal_failed, 0, "prompt: ")
        .err()
        .expect("signal read failure cancels");
    assert_eq!(err.code, 130);
    assert_termios_restored(&signal_failed);
}

#[test]
fn term_read_retry_continues_to_the_line() {
    let mut ops = FakeOps::new(b"ok\n");
    ops.stdin_results.push_back(ReadResult::Retry);
    let line = expect_line(term::read_hidden_line(&mut ops, 0, "prompt: "));
    assert_eq!(line, "ok");
    assert_termios_restored(&ops);
}

#[test]
fn term_read_byte_timeout_nval_and_failure_cancel_and_restore() {
    let mut nval = FakeOps::new(&[0x1b]);
    nval.timeout_nval = true;
    let err = term::read_hidden_line(&mut nval, 0, "prompt: ")
        .err()
        .expect("timeout POLLNVAL cancels");
    assert_eq!(err.code, 130);
    assert_termios_restored(&nval);

    let mut failed = FakeOps::new(&[0x1b]);
    failed.timeout_failed = true;
    let err = term::read_hidden_line(&mut failed, 0, "prompt: ")
        .err()
        .expect("timeout read failure cancels");
    assert_eq!(err.code, 130);
    assert_termios_restored(&failed);
}

#[test]
fn term_signal_pipe_poll_nval_cancels_and_restores() {
    let mut ops = FakeOps::new(&[]);
    ops.signal_nval = Some(1);
    let err = term::read_hidden_line(&mut ops, 0, "prompt: ")
        .err()
        .expect("signal POLLNVAL cancels");
    assert_eq!(err.code, 130);
    assert_termios_restored(&ops);
}

#[test]
fn term_escape_sequences_are_consumed_and_backspace_edits() {
    let bytes = [
        0x1b, b'[', b'1', b';', b'5', b'R', b'a', b'b', 0x7f, b'c', 0x01, b'\n',
    ];
    let mut ops = FakeOps::new(&bytes);
    let line = expect_line(term::read_hidden_line(&mut ops, 0, "prompt: "));
    assert_eq!(line, "ac");

    let bytes = [0x1b, b'x', b'y', b'\n'];
    let mut ops = FakeOps::new(&bytes);
    assert_eq!(
        expect_line(term::read_hidden_line(&mut ops, 0, "prompt: ")),
        "xy"
    );

    let bytes = [0x1b, b'O', b'A', b'z', b'\n'];
    let mut ops = FakeOps::new(&bytes);
    assert_eq!(
        expect_line(term::read_hidden_line(&mut ops, 0, "prompt: ")),
        "z"
    );
}

#[test]
fn term_input_over_capacity_is_rejected_and_flushed() {
    let mut bytes = vec![b'a'; 4097];
    bytes.push(b'\n');
    let mut ops = FakeOps::new(&bytes);
    let outcome = term::read_hidden_line(&mut ops, 0, "prompt: ").expect("too long outcome");
    assert!(matches!(outcome, HiddenOutcome::TooLong));
    assert!(ops.flushed.contains(&libc::TCIFLUSH));
    assert_eq!(ops.set_calls.len(), 2);
    assert_eq!(ops.unregistered.len(), 3);
}

#[test]
fn term_tcsetattr_or_register_failure_yields_unavailable() {
    let mut set_fail = FakeOps::new(b"value\n");
    set_fail.set_ok = false;
    assert!(matches!(
        term::read_hidden_line(&mut set_fail, 0, "prompt: "),
        Ok(HiddenOutcome::Unavailable)
    ));
    assert_eq!(set_fail.unregistered.len(), 3);

    let mut register_fail = FakeOps::new(b"value\n");
    register_fail.register_ok = false;
    assert!(matches!(
        term::read_hidden_line(&mut register_fail, 0, "prompt: "),
        Ok(HiddenOutcome::Unavailable)
    ));
    assert!(register_fail.registered.is_empty());
    assert!(register_fail.set_calls.is_empty());
}

#[test]
fn cli_error_exit_code_maps_wizard_exit_codes() {
    for code in [129, 130, 143] {
        let error = anyhow::Error::new(WizardExit { code });
        assert_eq!(crate::cli_error_exit_code(&error), code);
    }
}

#[test]
fn wizard_applies_ollama_and_lm_studio_host_overrides_to_probe_endpoints() {
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let (cli, provider_options) = parse_cli(&[
        "--ollama-host",
        "http://127.0.0.1:18011",
        "--lm-studio-host",
        "http://127.0.0.1:18012/v1",
    ]);
    let env = MapEnv::new(&[]);
    #[derive(Clone, Debug, PartialEq, Eq)]
    struct SeenEndpoints {
        host: Option<String>,
        ollama_port: Option<u16>,
        lm_studio_port: Option<u16>,
    }
    let seen: Arc<Mutex<Option<SeenEndpoints>>> = Arc::new(Mutex::new(None));
    let seen_probe = seen.clone();
    let probe_runner = move |endpoints: &ProbeEndpoints, _deadline: Duration| {
        *seen_probe.lock().expect("seen lock") = Some(SeenEndpoints {
            host: endpoints.ollama.host_str().map(str::to_string),
            ollama_port: endpoints.ollama.port(),
            lm_studio_port: endpoints.lm_studio.port(),
        });
        Detection::empty()
    };
    let key_present = |_: &str| false;
    let snapshot = || StoreState::Absent;
    let config = WizardConfig::new(home.path(), workspace.path(), &env);
    let ctx = Context {
        home: config.home,
        workspace_root: config.workspace,
        env: config.env,
        offline: true,
        probe_blocked: false,
        probe_runner: &probe_runner,
        key_present: &key_present,
        credentials_snapshot: &snapshot,
        create_ops: default_create_ops(),
        probe_deadline: Duration::from_millis(50),
        ollama_host: cli.ollama_host.as_deref(),
        lm_studio_host: Some(&cli.lm_studio_host),
    };
    let mut terminal = ScriptedTerminal::tty();
    let exit = run_explicit_init_with(&mut terminal, &ctx, &cli, &provider_options).expect("init");
    assert!(exit);
    let seen = seen.lock().expect("seen lock").clone();
    assert_eq!(
        seen,
        Some(SeenEndpoints {
            host: Some("127.0.0.1".to_string()),
            ollama_port: Some(18011),
            lm_studio_port: Some(18012),
        })
    );
}

// ------------------------------------------------------------ startup credential presence

const OWN_PROCESS_ENV: &str = "ONBOARDING_TEST_OWN_PROCESS";

fn in_own_process(test: &str, scenario: fn()) {
    if std::env::var_os(OWN_PROCESS_ENV).is_some() {
        scenario();
        return;
    }
    let (_, module) = module_path!().split_once("::").expect("module path");
    let mut command = std::process::Command::new(std::env::current_exe().expect("test binary"));
    command
        .args(["--exact", &format!("{module}::{test}"), "--nocapture"])
        .env_clear()
        .env(OWN_PROCESS_ENV, "1")
        .env("TMPDIR", std::env::temp_dir());
    let output = std::process::Command::output(&mut command).expect("spawn own-process test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn is_present_reads_the_held_map_and_never_returns_a_value() {
    in_own_process(
        "is_present_reads_the_held_map_and_never_returns_a_value",
        || {
            crate::startup_credentials::hold_for_test(BTreeMap::from([
                ("OPENAI_API_KEY".to_string(), "   ".to_string()),
                ("GEMINI_API_KEY".to_string(), "value-1234".to_string()),
            ]));
            assert!(!crate::startup_credentials::is_present("OPENAI_API_KEY"));
            assert!(crate::startup_credentials::is_present("GEMINI_API_KEY"));
            assert!(!crate::startup_credentials::is_present("UNSET_NAME"));
        },
    );
}

#[test]
fn configured_store_key_continues_and_empty_store_key_stays_unset() {
    let (cli, provider_options) = parse_cli(&[]);
    let env = MapEnv::new(&[]);

    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let _ = write_credentials::write_credentials(
        home.path(),
        "OPENAI_API_KEY",
        &secret_from(SYNTHETIC_KEY),
        &default_create_ops(),
    )
    .expect("write credentials");
    let state = crate::config::credentials_store::load_from_home(home.path());
    assert!(matches!(state, StoreState::Loaded(_)));
    let mut config = WizardConfig::new(home.path(), workspace.path(), &env);
    config.store = state;
    let mut terminal = ScriptedTerminal::tty().with_lines(&["1", ""]);
    let probe_calls = AtomicUsize::new(0);
    let exit = run_explicit_ctx(
        &config,
        &mut terminal,
        &cli,
        &provider_options,
        &probe_calls,
    )
    .expect("loaded configured key");
    assert!(!exit, "a configured store key continues to the REPL");
    assert!(terminal.combined().contains("OPENAI_API_KEY: configured"));
    assert!(
        terminal
            .prompts
            .iter()
            .all(|prompt| !prompt.contains("Enter a key"))
    );
    assert!(home.path().join(".commandagent/config.toml").exists());

    let home2 = tempfile::tempdir().expect("home2");
    let workspace2 = tempfile::tempdir().expect("workspace2");
    let dir = private_dir(home2.path());
    write_private_file(&dir.join("credentials.env"), b"OPENAI_API_KEY=\n");
    let state = crate::config::credentials_store::load_from_home(home2.path());
    assert!(matches!(state, StoreState::Loaded(_)));
    let mut config = WizardConfig::new(home2.path(), workspace2.path(), &env);
    config.store = state;
    let mut terminal = ScriptedTerminal::tty().with_lines(&["1", ""]);
    let probe_calls = AtomicUsize::new(0);
    let exit = run_explicit_ctx(
        &config,
        &mut terminal,
        &cli,
        &provider_options,
        &probe_calls,
    )
    .expect("loaded empty key");
    assert!(
        exit,
        "an empty store value stays unset and shows manual steps"
    );
    assert!(terminal.combined().contains("$EDITOR"));
    assert!(
        terminal
            .prompts
            .iter()
            .all(|prompt| !prompt.contains("Enter a key"))
    );
    assert!(home2.path().join(".commandagent/config.toml").exists());
}

#[test]
fn existing_template_config_still_runs_remote_key_flow() {
    let (cli, provider_options) = parse_cli(&[]);
    let env = MapEnv::new(&[]);

    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let dir = private_dir(workspace.path());
    let config_path = dir.join("config.toml");
    let template = b"# default_preset = \"default\"\n# [preset.default]\n# provider = \"ollama\"\n# model = \"qwen3:latest\"\n";
    write_private_file(&config_path, template);
    let before = metadata_snapshot(&config_path);
    let config = WizardConfig::new(home.path(), workspace.path(), &env);
    let mut terminal = ScriptedTerminal::tty()
        .with_lines(&["1", ""])
        .with_secrets(&[SecretRead::Value(secret_from(SYNTHETIC_KEY))]);
    let probe_calls = AtomicUsize::new(0);
    let exit = run_explicit_ctx(
        &config,
        &mut terminal,
        &cli,
        &provider_options,
        &probe_calls,
    )
    .expect("template config save key");
    assert!(exit);
    let credentials_path = home.path().join(".commandagent/credentials.env");
    assert_eq!(
        std::fs::read_to_string(&credentials_path).expect("credentials"),
        format!("OPENAI_API_KEY={SYNTHETIC_KEY}\n")
    );
    assert!(terminal.combined().contains("Saved OPENAI_API_KEY"));
    assert!(terminal.combined().contains("already exists"));
    assert!(!terminal.combined().contains(SYNTHETIC_KEY));
    assert_eq!(metadata_snapshot(&config_path), before);
    assert_no_temp_files(&dir);

    let home2 = tempfile::tempdir().expect("home2");
    let workspace2 = tempfile::tempdir().expect("workspace2");
    let dir2 = private_dir(workspace2.path());
    let config_path2 = dir2.join("config.toml");
    write_private_file(
        &config_path2,
        crate::cli_config_template::TEMPLATE.as_bytes(),
    );
    let before2 = metadata_snapshot(&config_path2);
    let config = WizardConfig::new(home2.path(), workspace2.path(), &env);
    let mut terminal = ScriptedTerminal::tty()
        .with_lines(&["1", ""])
        .with_secrets(&[SecretRead::Skipped]);
    let probe_calls = AtomicUsize::new(0);
    let exit = run_explicit_ctx(
        &config,
        &mut terminal,
        &cli,
        &provider_options,
        &probe_calls,
    )
    .expect("template config skip key");
    assert!(exit);
    assert!(!home2.path().join(".commandagent/credentials.env").exists());
    let combined = terminal.combined();
    assert!(
        combined.contains("export OPENAI_API_KEY=<your key>"),
        "{combined}"
    );
    assert!(!combined.contains("$EDITOR"), "{combined}");
    assert!(combined.contains("already exists"), "{combined}");
    assert_eq!(metadata_snapshot(&config_path2), before2);
    assert_no_temp_files(&dir2);
}

#[test]
fn invalid_ollama_and_lm_studio_hosts_stop_with_cli_error() {
    let (cli, provider_options) = parse_cli(&[]);
    let env = MapEnv::new(&[]);
    for (ollama_host, lm_studio_host) in [
        (Some("http://user:pass@127.0.0.1:1"), None),
        (None, Some("not a url")),
    ] {
        let home = tempfile::tempdir().expect("home");
        let workspace = tempfile::tempdir().expect("workspace");
        let probe_calls = Arc::new(AtomicUsize::new(0));
        let probe_calls_runner = probe_calls.clone();
        let probe_runner = move |_endpoints: &ProbeEndpoints, _deadline: Duration| {
            probe_calls_runner.fetch_add(1, Ordering::SeqCst);
            Detection::empty()
        };
        let key_present = |_: &str| false;
        let snapshot = || StoreState::Absent;
        let ctx = Context {
            home: Some(home.path()),
            workspace_root: workspace.path(),
            env: &env,
            offline: true,
            probe_blocked: false,
            probe_runner: &probe_runner,
            key_present: &key_present,
            credentials_snapshot: &snapshot,
            create_ops: default_create_ops(),
            probe_deadline: Duration::from_millis(50),
            ollama_host,
            lm_studio_host,
        };
        let mut terminal = ScriptedTerminal::tty();
        let err = match run_explicit_init_with(&mut terminal, &ctx, &cli, &provider_options) {
            Ok(_) => panic!("invalid host must fail"),
            Err(err) => err,
        };
        assert_eq!(crate::cli_error_exit_code(&err), 2);
        assert_eq!(probe_calls.load(Ordering::SeqCst), 0);
        assert!(terminal.prompts.is_empty());
        assert!(!home.path().join(".commandagent").exists());
    }
}

const IS_PRESENT_ENV_CHILD: &str = "ONBOARDING_TEST_IS_PRESENT_ENV_CHILD";

#[test]
fn is_present_env_child() {
    if std::env::var_os(IS_PRESENT_ENV_CHILD).is_none() {
        return;
    }
    assert!(!crate::startup_credentials::is_present("OPENAI_API_KEY"));
    assert!(!crate::startup_credentials::is_present("GEMINI_API_KEY"));
    assert!(!crate::startup_credentials::is_present(
        "LM_STUDIO_API_TOKEN"
    ));
    assert!(crate::startup_credentials::is_present("JEV_API_KEY"));
}

#[test]
fn is_present_treats_empty_whitespace_and_non_utf8_env_as_absent() {
    let (_, module) = module_path!().split_once("::").expect("module path");
    let mut command = std::process::Command::new(std::env::current_exe().expect("test binary"));
    command
        .args([
            "--exact",
            &format!("{module}::is_present_env_child"),
            "--nocapture",
        ])
        .env_clear()
        .env(IS_PRESENT_ENV_CHILD, "1")
        .env("TMPDIR", std::env::temp_dir())
        .env("OPENAI_API_KEY", "")
        .env("LM_STUDIO_API_TOKEN", "   ")
        .env("JEV_API_KEY", "present-env-value-0000")
        .env(
            "GEMINI_API_KEY",
            std::ffi::OsStr::from_bytes(&[0xff, 0xfe, 0x80]),
        );
    let output = std::process::Command::output(&mut command).expect("spawn env child");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn home_unset_with_configured_env_key_writes_workspace_config_and_continues() {
    let workspace = tempfile::tempdir().expect("workspace");
    let (cli, provider_options) = parse_cli(&[]);
    let env = MapEnv::new(&[]);
    let mut config = WizardConfig::new(Path::new("/nonexistent-home-1359"), workspace.path(), &env);
    config.home = None;
    config.keys = vec!["OPENAI_API_KEY".to_string()];
    let mut terminal = ScriptedTerminal::tty().with_lines(&["1", ""]);
    let probe_calls = AtomicUsize::new(0);
    let exit = run_explicit_ctx(
        &config,
        &mut terminal,
        &cli,
        &provider_options,
        &probe_calls,
    )
    .expect("HOME unset with configured env key");
    assert!(!exit, "configured key continues to the REPL");
    assert!(terminal.combined().contains("OPENAI_API_KEY: configured"));
    assert!(
        terminal
            .prompts
            .iter()
            .all(|prompt| !prompt.contains("Enter a key"))
    );
    let path = workspace.path().join(".commandagent/config.toml");
    let text = std::fs::read_to_string(&path).expect("workspace config");
    assert!(text.contains("provider = \"openai\""));
    assert!(text.contains("model = \"gpt-5.6-terra\""));
}

#[test]
fn loaded_snapshot_with_missing_credentials_file_shows_export_only() {
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let dir = private_dir(home.path());
    let credentials = dir.join("credentials.env");
    write_private_file(&credentials, b"OPENAI_API_KEY=\n");
    let state = crate::config::credentials_store::load_from_home(home.path());
    assert!(matches!(state, StoreState::Loaded(_)));
    std::fs::remove_file(&credentials).expect("remove credentials file");
    let (cli, provider_options) = parse_cli(&[]);
    let env = MapEnv::new(&[]);
    let mut config = WizardConfig::new(home.path(), workspace.path(), &env);
    config.store = state;
    let mut terminal = ScriptedTerminal::tty().with_lines(&["1", ""]);
    let probe_calls = AtomicUsize::new(0);
    let exit = run_explicit_ctx(
        &config,
        &mut terminal,
        &cli,
        &provider_options,
        &probe_calls,
    )
    .expect("loaded snapshot without file");
    assert!(exit);
    let combined = terminal.combined();
    assert!(
        combined.contains("export OPENAI_API_KEY=<your key>"),
        "{combined}"
    );
    assert!(!combined.contains("$EDITOR"), "{combined}");
    assert!(
        terminal
            .prompts
            .iter()
            .all(|prompt| !prompt.contains("Enter a key")),
        "{combined}"
    );
    assert!(!credentials.exists());
    assert!(home.path().join(".commandagent/config.toml").exists());
}
