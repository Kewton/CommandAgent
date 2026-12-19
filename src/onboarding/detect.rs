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
    Models(Vec<ProbedModel>),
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
                    (TargetKind::Ollama, Answer::Models(models)) => {
                        detection.ollama = Some(models);
                        detection.ollama_base = Some(base);
                    }
                    (TargetKind::LmStudio, Answer::Models(models)) => {
                        detection.lm_studio = Some(models);
                        detection.lm_studio_base = Some(base);
                    }
                    (TargetKind::CommandInfer, Answer::Models(models)) => {
                        detection.commandinfer = Some(models);
                        detection.commandinfer_base = Some(base);
                    }
                    (TargetKind::Vllm, Answer::Models(models)) => {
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
    let ids = match kind {
        TargetKind::Ollama => crate::providers::ollama::parse_tags_response(text).ok()?,
        _ => crate::providers::lm_studio::parse_models_response(text).ok()?,
    };
    let models = ids
        .into_iter()
        .take(MAX_MODELS)
        .map(|id| {
            let writable = model_id_writable(&id);
            ProbedModel { id, writable }
        })
        .collect();
    Some(Answer::Models(models))
}
