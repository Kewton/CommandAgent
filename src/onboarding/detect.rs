//! Parallel, read-only first-run probes (Issue #1359).
//!
//! Every URL is validated before use: only http(s) with a host, allowed
//! characters, and no credentials, query, or fragment. Requests carry no
//! credential header, never follow redirects, never use a proxy, and never
//! read more than the fixed response bound. The caller's deadline is hard:
//! each probe runs on a detached thread and the caller returns when the
//! deadline passes, discarding later answers.

use std::io::Read;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use reqwest::Url;

pub(crate) const PROBE_DEADLINE: Duration = Duration::from_millis(1500);
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
const MAX_MODELS: usize = 50;
const MAX_MODEL_BYTES: usize = 200;
const DEFAULT_OLLAMA_URL: &str = "http://localhost:11434";
const DEFAULT_LM_STUDIO_URL: &str = "http://localhost:1234";
const DEFAULT_KEV_URL: &str = "http://127.0.0.1:18081";

pub(crate) fn default_base(kind: LocalProbeKind) -> &'static str {
    match kind {
        LocalProbeKind::Ollama => DEFAULT_OLLAMA_URL,
        LocalProbeKind::LmStudio => DEFAULT_LM_STUDIO_URL,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum LocalProbeKind {
    Ollama,
    LmStudio,
}

pub(crate) trait EnvLookup {
    fn get(&self, name: &str) -> Option<String>;
}

pub(crate) struct ProcessEnv;

impl EnvLookup for ProcessEnv {
    fn get(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ProbeEndpoints {
    pub(crate) ollama: Url,
    pub(crate) lm_studio: Url,
    pub(crate) commandinfer: Option<Url>,
    pub(crate) vllm: Option<Url>,
    pub(crate) kev: Option<Url>,
    pub(crate) offline: bool,
}

impl ProbeEndpoints {
    pub(crate) fn from_env(env: &dyn EnvLookup, offline: bool) -> Self {
        let default = |text: &str| Url::parse(text).expect("fixed probe URL parses");
        let env_url = |name: &str| env.get(name).and_then(|raw| url_from_raw(&raw));
        let kev = match env.get("KEV_BASE_URL") {
            Some(raw) => env_url_value(&raw),
            None => Some(default(DEFAULT_KEV_URL)),
        };
        Self {
            ollama: default(DEFAULT_OLLAMA_URL),
            lm_studio: default(DEFAULT_LM_STUDIO_URL),
            commandinfer: env_url("COMMANDINFER_BASE_URL"),
            vllm: env_url("VLLM_BASE_URL"),
            kev,
            offline,
        }
    }
}

fn env_url_value(raw: &str) -> Option<Url> {
    url_from_base(raw)
}

fn url_from_raw(raw: &str) -> Option<Url> {
    env_url_value(raw)
}

pub(crate) fn url_from_base(raw: &str) -> Option<Url> {
    let normalized = validate_base_url(raw)?;
    Url::parse(&normalized).ok()
}

/// Validate an environment-supplied base URL against the same safety guards as
/// the onboarding probes. A set but unusable value is refused with a fixed
/// message that never echoes the value.
pub(crate) fn validated_env_url(env: &dyn EnvLookup, name: &str) -> Result<Option<Url>, String> {
    let Some(raw) = env.get(name) else {
        return Ok(None);
    };
    if raw.trim().is_empty() {
        return Ok(None);
    }
    url_from_base(&raw).map(Some).ok_or_else(|| {
        format!("{name} must be an http(s) base URL without credentials, query, or fragment")
    })
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ProbedModel {
    pub(crate) id: String,
    pub(crate) writable: bool,
}

impl ProbedModel {
    pub(crate) fn display(&self) -> String {
        display_safe(&self.id)
    }
}

#[derive(Clone, PartialEq, Eq, Default)]
pub(crate) struct Detection {
    pub(crate) ollama: Option<Vec<ProbedModel>>,
    pub(crate) ollama_base: Option<String>,
    pub(crate) lm_studio: Option<Vec<ProbedModel>>,
    pub(crate) lm_studio_base: Option<String>,
    pub(crate) commandinfer: Option<Vec<ProbedModel>>,
    pub(crate) commandinfer_base: Option<String>,
    pub(crate) commandinfer_max_model_len: Option<usize>,
    pub(crate) vllm: Option<Vec<ProbedModel>>,
    pub(crate) vllm_base: Option<String>,
    pub(crate) kev_reachable: bool,
}

impl Detection {
    pub(crate) fn empty() -> Self {
        Self::default()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TargetKind {
    Ollama,
    LmStudio,
    CommandInfer,
    Vllm,
    Kev,
}

struct Task {
    kind: TargetKind,
    base: String,
    request_url: String,
}

enum Answer {
    Models {
        models: Vec<ProbedModel>,
        max_model_len: Option<usize>,
    },
    Kev(bool),
}

fn is_allowed_base_url_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'.' | b':' | b'/' | b'-' | b'_' | b'~' | b'%' | b'[' | b']'
        )
}

fn allowed_base_url_text(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(is_allowed_base_url_char)
}

/// Validate a raw base URL and return its normalized form. The checks run on
/// the raw string before normalization so characters the WHATWG parser would
/// silently strip are refused.
pub(crate) fn validate_base_url(raw: &str) -> Option<String> {
    if !allowed_base_url_text(raw) {
        return None;
    }
    let normalized = crate::config::normalize_openai_compatible_base_url(raw).ok()?;
    let parsed = Url::parse(&normalized).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host().is_none() {
        return None;
    }
    if !allowed_base_url_text(&normalized) {
        return None;
    }
    Some(normalized)
}

pub(crate) fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        Some(url::Host::Domain(name)) => name == "localhost",
        None => false,
    }
}

pub(crate) fn model_id_writable(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_MODEL_BYTES
        && id.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'.' | b'_' | b':' | b'/' | b'@' | b'+' | b'-')
        })
}

pub(crate) fn display_safe(id: &str) -> String {
    id.chars()
        .filter(|character| {
            !character.is_control()
                && !matches!(*character as u32, 0x202A..=0x202E | 0x2066..=0x2069)
        })
        .collect()
}

fn build_tasks(endpoints: &ProbeEndpoints) -> Vec<Task> {
    let mut tasks = Vec::new();
    let mut push = |kind: TargetKind, url: &Url, path: &str, loopback_only: bool| {
        let Some(normalized) = validate_base_url(url.as_str()) else {
            return;
        };
        if loopback_only && !is_loopback(url) {
            return;
        }
        tasks.push(Task {
            kind,
            base: normalized.clone(),
            request_url: format!("{normalized}{path}"),
        });
    };
    push(
        TargetKind::Ollama,
        &endpoints.ollama,
        "/api/tags",
        endpoints.offline,
    );
    push(
        TargetKind::LmStudio,
        &endpoints.lm_studio,
        "/v1/models",
        endpoints.offline,
    );
    if let Some(url) = endpoints.commandinfer.as_ref() {
        push(
            TargetKind::CommandInfer,
            url,
            "/v1/models",
            endpoints.offline,
        );
    }
    if let Some(url) = endpoints.vllm.as_ref() {
        push(TargetKind::Vllm, url, "/v1/models", endpoints.offline);
    }
    if let Some(url) = endpoints.kev.as_ref() {
        push(TargetKind::Kev, url, "/health", true);
    }
    tasks
}

fn budget_blocks_probe() -> bool {
    crate::structured_budget::entry::selected()
        || crate::structured_budget::entry::refuse_a_control_the_start_takes().is_err()
}

/// Probe one local provider only, with the same bounds and budget rules as
/// [`probe`]. An offline run never contacts a non-loopback address.
pub(crate) fn probe_one(
    kind: LocalProbeKind,
    base: &Url,
    offline: bool,
    deadline: Duration,
) -> Detection {
    probe_one_with(kind, base, offline, deadline, budget_blocks_probe())
}

fn probe_one_with(
    kind: LocalProbeKind,
    base: &Url,
    offline: bool,
    deadline: Duration,
    budget_selected: bool,
) -> Detection {
    if budget_selected {
        return Detection::empty();
    }
    let Some(normalized) = validate_base_url(base.as_str()) else {
        return Detection::empty();
    };
    if offline && !is_loopback(base) {
        return Detection::empty();
    }
    let target = match kind {
        LocalProbeKind::Ollama => TargetKind::Ollama,
        LocalProbeKind::LmStudio => TargetKind::LmStudio,
    };
    let path = match kind {
        LocalProbeKind::Ollama => "/api/tags",
        LocalProbeKind::LmStudio => "/v1/models",
    };
    let start = Instant::now();
    let request_url = format!("{normalized}{path}");
    let timeout = deadline.max(Duration::from_millis(1));
    let (sender, receiver) = mpsc::channel::<(TargetKind, String, Answer)>();
    std::thread::spawn(move || {
        if let Some(answer) = fetch(target, &request_url, timeout) {
            let _ = sender.send((target, normalized, answer));
        }
    });
    let mut detection = Detection::empty();
    let Some(remaining) = deadline.checked_sub(start.elapsed()) else {
        return detection;
    };
    if remaining.is_zero() {
        return detection;
    }
    if let Ok((answered, base, answer)) = receiver.recv_timeout(remaining) {
        match (answered, answer) {
            (TargetKind::Ollama, Answer::Models { models, .. }) => {
                detection.ollama = Some(models);
                detection.ollama_base = Some(base);
            }
            (TargetKind::LmStudio, Answer::Models { models, .. }) => {
                detection.lm_studio = Some(models);
                detection.lm_studio_base = Some(base);
            }
            _ => {}
        }
    }
    detection
}

pub(crate) fn probe(endpoints: &ProbeEndpoints, deadline: Duration) -> Detection {
    probe_with_connect_url(endpoints, deadline, &|url| url.to_string())
}

#[cfg(test)]
pub(crate) fn probe_with_connect_url_for_test(
    endpoints: &ProbeEndpoints,
    deadline: Duration,
    connect_url: &dyn Fn(&str) -> String,
) -> Detection {
    probe_with_connect_url(endpoints, deadline, connect_url)
}

fn probe_with_connect_url(
    endpoints: &ProbeEndpoints,
    deadline: Duration,
    connect_url: &dyn Fn(&str) -> String,
) -> Detection {
    if crate::structured_budget::entry::selected()
        || crate::structured_budget::entry::refuse_a_control_the_start_takes().is_err()
    {
        return Detection::empty();
    }
    let start = Instant::now();
    let tasks = build_tasks(endpoints);
    let mut detection = Detection::empty();
    if tasks.is_empty() {
        return detection;
    }
    let (sender, receiver) = mpsc::channel::<(TargetKind, String, Answer)>();
    let timeout = deadline.max(Duration::from_millis(1));
    for task in tasks.iter() {
        let kind = task.kind;
        let base = task.base.clone();
        let request_url = connect_url(&task.request_url);
        let sender = sender.clone();
        std::thread::spawn(move || {
            if let Some(answer) = fetch(kind, &request_url, timeout) {
                let _ = sender.send((kind, base, answer));
            }
        });
    }
    drop(sender);
    let end = start + deadline;
    let mut pending = tasks.len();
    while pending > 0 {
        let Some(remaining) = end.checked_duration_since(Instant::now()) else {
            break;
        };
        if remaining.is_zero() {
            break;
        }
        match receiver.recv_timeout(remaining) {
            Ok((kind, base, answer)) => {
                pending -= 1;
                match (kind, answer) {
                    (TargetKind::Ollama, Answer::Models { models, .. }) => {
                        detection.ollama = Some(models);
                        detection.ollama_base = Some(base);
                    }
                    (TargetKind::LmStudio, Answer::Models { models, .. }) => {
                        detection.lm_studio = Some(models);
                        detection.lm_studio_base = Some(base);
                    }
                    (
                        TargetKind::CommandInfer,
                        Answer::Models {
                            models,
                            max_model_len,
                        },
                    ) => {
                        detection.commandinfer = Some(models);
                        detection.commandinfer_base = Some(base);
                        detection.commandinfer_max_model_len = max_model_len;
                    }
                    (TargetKind::Vllm, Answer::Models { models, .. }) => {
                        detection.vllm = Some(models);
                        detection.vllm_base = Some(base);
                    }
                    (TargetKind::Kev, Answer::Kev(reachable)) => {
                        detection.kev_reachable = reachable;
                    }
                    _ => {}
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout | mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    detection
}

fn build_client(timeout: Duration) -> Option<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .retry(reqwest::retry::never())
        .pool_max_idle_per_host(0)
        .timeout(timeout)
        .connect_timeout(timeout)
        .build()
        .ok()
}

fn fetch(kind: TargetKind, url: &str, timeout: Duration) -> Option<Answer> {
    let client = build_client(timeout)?;
    let response = client.get(url).send().ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut body = Vec::new();
    let mut limited = response.take(MAX_RESPONSE_BYTES as u64 + 1);
    limited.read_to_end(&mut body).ok()?;
    if body.len() > MAX_RESPONSE_BYTES {
        return None;
    }
    if kind == TargetKind::Kev {
        return Some(Answer::Kev(true));
    }
    let text = std::str::from_utf8(&body).ok()?;
    let (ids, max_model_len) = match kind {
        TargetKind::Ollama => (
            crate::providers::ollama::parse_tags_response(text).ok()?,
            None,
        ),
        _ => {
            let metadata = crate::providers::lm_studio::parse_models_metadata(text).ok()?;
            let max_model_len = metadata
                .iter()
                .find(|model| model_id_writable(&model.id))
                .and_then(|model| model.max_model_len);
            (
                metadata
                    .into_iter()
                    .map(|model| model.id)
                    .collect::<Vec<_>>(),
                max_model_len,
            )
        }
    };
    let models = ids
        .into_iter()
        .take(MAX_MODELS)
        .map(|id| {
            let writable = model_id_writable(&id);
            ProbedModel { id, writable }
        })
        .collect();
    Some(Answer::Models {
        models,
        max_model_len,
    })
}

#[cfg(test)]
mod probe_one_tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::*;

    fn serve_once(body: &str) -> (Url, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0_u8; 2048];
            let _ = stream.read(&mut request);
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        });
        (Url::parse(&format!("http://{address}")).unwrap(), handle)
    }

    #[test]
    fn probes_the_one_requested_provider_and_never_the_other() {
        let (ollama_url, handle) = serve_once(r#"{"models":[{"name":"candidate-1"}]}"#);
        let lm_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        lm_listener.set_nonblocking(true).unwrap();
        let detection = probe_one(
            LocalProbeKind::Ollama,
            &ollama_url,
            false,
            Duration::from_secs(2),
        );
        handle.join().unwrap();
        let models = detection.ollama.expect("ollama models");
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "candidate-1");
        assert!(models[0].writable);
        assert!(detection.lm_studio.is_none());
        assert!(
            lm_listener.accept().is_err(),
            "the LM Studio endpoint was contacted"
        );

        let (lm_url, handle) = serve_once(r#"{"data":[{"id":"lm-model-1"}]}"#);
        let detection = probe_one(
            LocalProbeKind::LmStudio,
            &lm_url,
            false,
            Duration::from_secs(2),
        );
        handle.join().unwrap();
        let models = detection.lm_studio.expect("lm studio models");
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "lm-model-1");
        assert!(detection.ollama.is_none());
    }

    #[test]
    fn an_offline_probe_skips_a_non_loopback_address() {
        let url = Url::parse("http://192.0.2.10:11434").unwrap();
        let detection = probe_one(
            LocalProbeKind::Ollama,
            &url,
            true,
            Duration::from_millis(100),
        );
        assert!(detection.ollama.is_none());
        assert!(detection.lm_studio.is_none());
    }

    #[test]
    fn a_selected_run_budget_never_contacts_the_mock() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let detection = probe_one_with(
            LocalProbeKind::Ollama,
            &url,
            false,
            Duration::from_millis(500),
            true,
        );
        assert!(detection.ollama.is_none());
        assert!(detection.lm_studio.is_none());
        assert!(
            listener.accept().is_err(),
            "probe_one contacted the mock under a run budget"
        );
    }
}
