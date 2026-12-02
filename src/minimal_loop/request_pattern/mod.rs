//! Request pattern routing for the direct `--prompt` entry (Issue #918).
//!
//! With `--request-pattern jev` the request text is classified once, before the
//! run, into ANSWER, CREATE, MODIFY, or INVESTIGATE, and an adopted pattern adds
//! a short "Request guidance" block to the system prompt. Every failure, an
//! unknown label, a missing key, `--offline`, and a confidence below the
//! threshold fall back to DEFAULT, which adds no guidance. The pattern only
//! selects guidance: tool permissions, required artifacts, completion,
//! contracts, assurance, and success evidence never read it. `off` (the
//! default), an explicit `--intent`, the plan entries, and the TUI never call
//! the classifier and leave the request byte-identical.
//!
//! Independently of the mode, a direct prompt run reads the optional common
//! guidance `COMMANDAGENT_SYSTEM_GUIDANCE` once (Issue #925) and adds it to the
//! same block, after an adopted pattern's guidance. It never triggers or skips
//! classification; unset or empty, the request is byte-identical as above.

pub mod common_guidance;
mod guidance;
mod jev;
#[cfg(test)]
mod tests;

use std::cell::Cell;
use std::marker::PhantomData;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::loop_run::{
    RunSessionOptions, RunSessionOutcome, run_session_with_outcome_with_options,
};
use super::prompt::PromptGuidance;
use crate::cli::RequestPatternArg;
use crate::config::{self, Action, Config};
use crate::providers::ChatClient;
use crate::state::SessionSnapshot;
use crate::tui::InteractionUi;

pub use guidance::GUIDANCE_VERSION;
pub use jev::{
    JEV_API_KEY_ENV, JEV_ENDPOINT, JEV_MODEL, JEV_TIMEOUT, JevClassifier, parse_response,
    request_body,
};

pub const DEFAULT_THRESHOLD: f64 = 0.8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestPatternMode {
    Off,
    Jev,
}

impl RequestPatternMode {
    pub fn from_config_value(value: &str) -> Option<Self> {
        match value {
            "off" => Some(Self::Off),
            "jev" => Some(Self::Jev),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RequestPatternSettings {
    pub mode: RequestPatternMode,
    pub threshold: f64,
}

impl RequestPatternSettings {
    pub const OFF: Self = Self {
        mode: RequestPatternMode::Off,
        threshold: DEFAULT_THRESHOLD,
    };
}

impl Default for RequestPatternSettings {
    fn default() -> Self {
        Self::OFF
    }
}

/// A threshold is a finite number in `0..=1`.
pub fn parse_threshold(value: &str) -> Option<f64> {
    value
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|threshold| threshold.is_finite() && (0.0..=1.0).contains(threshold))
}

const MODE_KEY: &str = "request_pattern";
const THRESHOLD_KEY: &str = "request_pattern_threshold";
pub(crate) const ENDPOINT_KEY: &str = "request_pattern_endpoint";
pub(crate) const MODEL_KEY: &str = "request_pattern_model";
pub(crate) const TIMEOUT_SECS_KEY: &str = "request_pattern_timeout_secs";

const MAX_MODEL_CHARS: usize = 64;
const MIN_TIMEOUT_SECS: u64 = 1;
const MAX_TIMEOUT_SECS: u64 = 60;

/// The resolved System One target: where jev sends, which model it names, and
/// how long it waits. Its `Debug` shows only that each value is set, never a
/// configured endpoint, model, or timeout.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SystemOneTarget {
    pub endpoint: String,
    pub model: String,
    pub timeout: Duration,
}

impl std::fmt::Debug for SystemOneTarget {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SystemOneTarget")
            .field("endpoint", &"<configured>")
            .field("model", &"<configured>")
            .field("timeout", &"<configured>")
            .finish()
    }
}

fn config_mode(path: &Path, line_no: usize, key: &str, value: &str) -> Result<RequestPatternMode> {
    let value = config::parse_string_value(path, line_no, key, value)?;
    RequestPatternMode::from_config_value(&value).ok_or_else(|| {
        anyhow::anyhow!(
            "{}:{} {key} expects request_pattern off|jev",
            path.display(),
            line_no
        )
    })
}

fn config_threshold(path: &Path, line_no: usize, key: &str, value: &str) -> Result<f64> {
    parse_threshold(value).ok_or_else(|| {
        anyhow::anyhow!(
            "{}:{} {key} expects a number from 0 to 1",
            path.display(),
            line_no
        )
    })
}

/// A custom endpoint: an `http` or `https` URL with no userinfo. The diagnostic
/// names the key only, never the value.
///
/// Only userinfo is refused. The URL is otherwise accepted as the parser reads
/// it, so a path shorthand, an explicit default port, an upper-case or
/// internationalized host, an expanded IPv6 address, and a dot-segment path are
/// all fine. Userinfo is present when the parsed URL carries a username or
/// password, or when the input's authority — read the way the parser skips the
/// `:` and any run of `/` and `\` that follows it — carries `@`, which catches an
/// empty userinfo the parser strips (`http:/@host`, `http:///@host`,
/// `http:////@host`, and mixed-slash spellings). An `@` in the query or the path
/// is ordinary and stays accepted.
///
/// A value carrying any ASCII control character or whitespace is refused first.
/// The parser strips a tab, LF, or CR before the authority is read, so a tab
/// inside the empty userinfo's separators would otherwise slip past both checks;
/// a correct URL has none of these, so the accepted range is unchanged.
fn parse_endpoint(value: &str) -> Option<String> {
    if value
        .chars()
        .any(|ch| ch.is_ascii_control() || ch.is_whitespace())
    {
        return None;
    }
    let parsed = reqwest::Url::parse(value).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    if authority_contains_at(value) {
        return None;
    }
    Some(value.to_string())
}

/// Whether the input URL's authority carries `@`. The authority starts after the
/// scheme's `:` and any run of `/` or `\` the parser skips, and ends at the next
/// `/`, `\`, `?`, or `#`.
fn authority_contains_at(value: &str) -> bool {
    let Some((_, rest)) = value.split_once(':') else {
        return false;
    };
    let authority = rest.trim_start_matches(['/', '\\']);
    let end = authority
        .find(['/', '\\', '?', '#'])
        .unwrap_or(authority.len());
    authority[..end].contains('@')
}

/// A model id: printable ASCII with no whitespace, at most 64 characters. `/` is
/// allowed on the send side (repo-style ids), unlike the recorded response id.
fn parse_model(value: &str) -> Option<String> {
    let valid = !value.is_empty()
        && value.chars().count() <= MAX_MODEL_CHARS
        && value.chars().all(|ch| ch.is_ascii_graphic());
    valid.then(|| value.to_string())
}

/// Decodes one TOML value with the TOML parser the repository already uses, so
/// escapes such as `\t`, `\r`, `\n`, `\u0000`, and `\u{...}` are decoded as TOML
/// says. `None` when the snippet is not a single valid TOML value.
fn decode_toml_value(value: &str) -> Option<toml::Value> {
    format!("value = {value}")
        .parse::<toml::Table>()
        .ok()?
        .get("value")
        .cloned()
}

/// Decodes a quoted string with the TOML parser, without expanding `${ENV}`
/// references. These keys are taken literally so a key value can never be
/// routed into an endpoint's query or a model id; a decoded value that contains
/// the reference syntax is refused by a fixed sentence that names the file, line
/// and key only, never the value.
fn parse_literal_string(path: &Path, line_no: usize, key: &str, value: &str) -> Result<String> {
    let Some(decoded) = decode_toml_value(value) else {
        anyhow::bail!(
            "{}:{} {key} expects a quoted string",
            path.display(),
            line_no
        );
    };
    let Some(text) = decoded.as_str() else {
        anyhow::bail!(
            "{}:{} {key} expects a quoted string",
            path.display(),
            line_no
        );
    };
    if text.contains("${") {
        anyhow::bail!(
            "{}:{} {key} must not contain an environment reference",
            path.display(),
            line_no
        );
    }
    Ok(text.to_string())
}

fn config_endpoint(path: &Path, line_no: usize, key: &str, value: &str) -> Result<String> {
    let value = parse_literal_string(path, line_no, key, value)?;
    parse_endpoint(&value).ok_or_else(|| {
        anyhow::anyhow!(
            "{}:{} {key} expects an http or https URL without credentials",
            path.display(),
            line_no
        )
    })
}

fn config_model(path: &Path, line_no: usize, key: &str, value: &str) -> Result<String> {
    let value = parse_literal_string(path, line_no, key, value)?;
    parse_model(&value).ok_or_else(|| {
        anyhow::anyhow!(
            "{}:{} {key} expects printable ASCII without whitespace, at most 64 characters",
            path.display(),
            line_no
        )
    })
}

fn config_timeout_secs(path: &Path, line_no: usize, key: &str, value: &str) -> Result<u64> {
    let secs = decode_toml_value(value)
        .as_ref()
        .and_then(toml::Value::as_integer)
        .filter(|secs| (MIN_TIMEOUT_SECS as i64..=MAX_TIMEOUT_SECS as i64).contains(secs));
    match secs {
        Some(secs) => Ok(secs as u64),
        None => anyhow::bail!(
            "{}:{} {key} expects an integer from 1 to 60",
            path.display(),
            line_no
        ),
    }
}

/// Checks one `request_pattern*` value wherever a config file is parsed.
/// Diagnostics name the file, line and key only.
///
/// This is the last arm of the config file's top-level key match, which keeps
/// the growth-capped `config.rs` to one line: every other supported key is
/// handled there, so any key other than these is a bug.
pub(crate) fn check_config_value(
    path: &Path,
    line_no: usize,
    key: &str,
    value: &str,
) -> Result<()> {
    match key {
        MODE_KEY => config_mode(path, line_no, key, value).map(drop),
        THRESHOLD_KEY => config_threshold(path, line_no, key, value).map(drop),
        ENDPOINT_KEY => config_endpoint(path, line_no, key, value).map(drop),
        MODEL_KEY => config_model(path, line_no, key, value).map(drop),
        TIMEOUT_SECS_KEY => config_timeout_secs(path, line_no, key, value).map(drop),
        _ => unreachable!("SUPPORTED_TOP_LEVEL_KEYS contains unhandled key '{key}'"),
    }
}

/// Validates the three System One keys in every config layer at startup,
/// whatever `request_pattern` is set to. A bad value is refused before any
/// provider send, even under `off` or when it is hidden by a higher layer's
/// valid value. Diagnostics name the file, line and key only.
pub fn validate_systemone_config(root: &Path) -> Result<()> {
    for path in config::config_paths(root) {
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                return Err(err).with_context(|| format!("failed to read {}", path.display()));
            }
        };
        for (index, raw_line) in text.lines().enumerate() {
            let line = config::strip_toml_comment(raw_line).trim();
            if line.starts_with('[') {
                break;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let (key, value, line_no) = (key.trim(), value.trim(), index + 1);
            if matches!(key, ENDPOINT_KEY | MODEL_KEY | TIMEOUT_SECS_KEY) {
                check_config_value(&path, line_no, key, value)?;
            }
        }
    }
    Ok(())
}

/// The first value of `key` at the top level of `text`, if any. Only lines
/// before the first section header are read, matching the other top-level keys.
fn first_top_level_value(text: &str, key: &str) -> Option<(usize, String)> {
    for (index, raw_line) in text.lines().enumerate() {
        let line = config::strip_toml_comment(raw_line).trim();
        if line.starts_with('[') {
            break;
        }
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        if name.trim() == key {
            return Some((index + 1, value.trim().to_string()));
        }
    }
    None
}

/// Resolves the System One target: the first config layer that sets each key,
/// else the default (`JEV_ENDPOINT`, `JEV_MODEL`, 3s). A bad value is a
/// configuration error naming the file, line and key only.
pub(crate) fn systemone_target(root: &Path) -> Result<SystemOneTarget> {
    let mut endpoint = None;
    let mut model = None;
    let mut timeout = None;
    for path in config::config_paths(root) {
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                return Err(err).with_context(|| format!("failed to read {}", path.display()));
            }
        };
        if endpoint.is_none()
            && let Some((line_no, value)) = first_top_level_value(&text, ENDPOINT_KEY)
        {
            endpoint = Some(config_endpoint(&path, line_no, ENDPOINT_KEY, &value)?);
        }
        if model.is_none()
            && let Some((line_no, value)) = first_top_level_value(&text, MODEL_KEY)
        {
            model = Some(config_model(&path, line_no, MODEL_KEY, &value)?);
        }
        if timeout.is_none()
            && let Some((line_no, value)) = first_top_level_value(&text, TIMEOUT_SECS_KEY)
        {
            timeout = Some(config_timeout_secs(
                &path,
                line_no,
                TIMEOUT_SECS_KEY,
                &value,
            )?);
        }
    }
    Ok(SystemOneTarget {
        endpoint: endpoint.unwrap_or_else(|| JEV_ENDPOINT.to_string()),
        model: model.unwrap_or_else(|| JEV_MODEL.to_string()),
        timeout: Duration::from_secs(timeout.unwrap_or(JEV_TIMEOUT.as_secs())),
    })
}

/// Resolves the settings: the `--request-pattern` flag, else the first config
/// layer that sets `request_pattern`, else `off`; the threshold comes from the
/// first layer that sets `request_pattern_threshold`, else 0.8. Only these two
/// top-level keys are read, and a bad value in either is a configuration error.
pub fn settings(flag: Option<RequestPatternArg>, root: &Path) -> Result<RequestPatternSettings> {
    let mut mode = None;
    let mut threshold = None;
    for path in config::config_paths(root) {
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                return Err(err).with_context(|| format!("failed to read {}", path.display()));
            }
        };
        for (index, raw_line) in text.lines().enumerate() {
            let line = config::strip_toml_comment(raw_line).trim();
            if line.starts_with('[') {
                break;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let (key, value, line_no) = (key.trim(), value.trim(), index + 1);
            if key == MODE_KEY && mode.is_none() {
                mode = Some(config_mode(&path, line_no, key, value)?);
            } else if key == THRESHOLD_KEY && threshold.is_none() {
                threshold = Some(config_threshold(&path, line_no, key, value)?);
            }
        }
    }
    let mode = match flag {
        Some(RequestPatternArg::Off) => RequestPatternMode::Off,
        Some(RequestPatternArg::Jev) => RequestPatternMode::Jev,
        None => mode.unwrap_or(RequestPatternMode::Off),
    };
    Ok(RequestPatternSettings {
        mode,
        threshold: threshold.unwrap_or(DEFAULT_THRESHOLD),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestPattern {
    Answer,
    Create,
    Modify,
    Investigate,
}

impl RequestPattern {
    pub const ALL: [Self; 4] = [Self::Answer, Self::Create, Self::Modify, Self::Investigate];

    pub fn label(self) -> &'static str {
        match self {
            Self::Answer => "ANSWER",
            Self::Create => "CREATE",
            Self::Modify => "MODIFY",
            Self::Investigate => "INVESTIGATE",
        }
    }

    pub fn from_label(label: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|pattern| pattern.label() == label)
    }

    pub fn guidance(self) -> &'static str {
        guidance::text(self)
    }
}

/// What a classifier answered. `pattern` is `None` for a label outside the four.
#[derive(Debug, Clone, PartialEq)]
pub struct Classification {
    pub pattern: Option<RequestPattern>,
    pub confidence: f64,
    pub model: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClassifyFailure {
    Http,
    Timeout,
    Parse,
}

impl ClassifyFailure {
    fn reason(self) -> &'static str {
        match self {
            Self::Http => "http_error",
            Self::Timeout => "timeout",
            Self::Parse => "parse_error",
        }
    }
}

/// Classifies the request text. Implementations receive the request text only.
pub trait PatternClassifier {
    fn classify(&self, request: &str) -> Result<Classification, ClassifyFailure>;
}

/// The outcome of one routing decision; `pattern` is set only when adopted.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolution {
    pub pattern: Option<RequestPattern>,
    pub confidence: Option<f64>,
    pub reason: &'static str,
    pub model: Option<String>,
    pub latency_ms: u64,
}

impl Resolution {
    fn fallback(reason: &'static str) -> Self {
        Self {
            pattern: None,
            confidence: None,
            reason,
            model: None,
            latency_ms: 0,
        }
    }

    pub fn adopted(&self) -> bool {
        self.pattern.is_some()
    }

    pub fn guidance(&self) -> Option<&'static str> {
        self.pattern.map(RequestPattern::guidance)
    }

    /// The `request_pattern_resolved` event. It never carries the request text
    /// or the key.
    pub fn event(&self) -> Value {
        json!({
            "event": "request_pattern_resolved",
            "source": "jev",
            "pattern": self.pattern.map(RequestPattern::label).unwrap_or("default"),
            "confidence": self.confidence,
            "adopted": self.adopted(),
            "reason": self.reason,
            "model": self.model,
            "latency_ms": self.latency_ms,
            "guidance_version": self.adopted().then_some(GUIDANCE_VERSION),
        })
    }
}

/// Decides the pattern for `request`. A missing classifier means no key.
pub fn resolve(
    settings: RequestPatternSettings,
    request: &str,
    offline: bool,
    classifier: Option<&dyn PatternClassifier>,
) -> Resolution {
    if offline {
        return Resolution::fallback("offline");
    }
    let Some(classifier) = classifier else {
        return Resolution::fallback("missing_key");
    };
    let started = Instant::now();
    let answer = classifier.classify(request);
    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let classification = match answer {
        Ok(classification) => classification,
        Err(failure) => {
            return Resolution {
                latency_ms,
                ..Resolution::fallback(failure.reason())
            };
        }
    };
    let (pattern, reason) = match classification.pattern {
        None => (None, "unknown_label"),
        Some(_) if classification.confidence < settings.threshold => (None, "below_threshold"),
        Some(pattern) => (Some(pattern), "adopted"),
    };
    Resolution {
        pattern,
        confidence: Some(classification.confidence),
        reason,
        model: classification.model,
        latency_ms,
    }
}

/// Whether a direct prompt run with `config` routes at all: only `jev` mode,
/// and never with an explicit `--intent`.
pub fn routes(settings: RequestPatternSettings, config: &Config) -> bool {
    settings.mode == RequestPatternMode::Jev && config.intent_override.is_none()
}

/// Runs the direct prompt with the installed settings and the env classifier.
pub(crate) fn run_direct_prompt(
    client: &mut dyn ChatClient,
    session: &mut SessionSnapshot,
    prompt: &str,
    config: &Config,
    ui: &dyn InteractionUi,
) -> anyhow::Result<RunSessionOutcome> {
    let common = common_guidance::from_env()?;
    let settings = current();
    let classifier = if routes(settings, config) {
        JevClassifier::from_config(&config.workspace_root)?
    } else {
        None
    };
    run_direct_prompt_with_common(
        client,
        session,
        prompt,
        config,
        ui,
        settings,
        classifier
            .as_ref()
            .map(|classifier| classifier as &dyn PatternClassifier),
        common.as_deref(),
    )
}

/// Runs the direct prompt without common guidance.
pub fn run_direct_prompt_with(
    client: &mut dyn ChatClient,
    session: &mut SessionSnapshot,
    prompt: &str,
    config: &Config,
    ui: &dyn InteractionUi,
    settings: RequestPatternSettings,
    classifier: Option<&dyn PatternClassifier>,
) -> anyhow::Result<RunSessionOutcome> {
    run_direct_prompt_with_common(
        client, session, prompt, config, ui, settings, classifier, None,
    )
}

/// jev is a send no run budget counts. Under one, a run set to route is refused whatever else it
/// says, and never falls back to running unrouted. A direct prompt and `--operator-check` ask
/// this same question of the same settings.
pub(crate) fn refuse_unmetered(
    settings: RequestPatternSettings,
) -> Result<(), crate::structured_budget::entry::EntryRefusal> {
    if settings.mode == RequestPatternMode::Jev {
        crate::structured_budget::entry::refuse(
            crate::structured_budget::entry::Unmetered::RequestPattern,
        )?;
    }
    Ok(())
}

/// Runs the direct prompt. When routing applies, the decision is made once,
/// recorded as `request_pattern_resolved`, and its guidance (if adopted) goes
/// into the run options, followed by the checked `common` guidance; with
/// neither, the run is exactly the plain direct run.
#[allow(
    clippy::too_many_arguments,
    reason = "the direct entry plus its two guidance inputs"
)]
pub fn run_direct_prompt_with_common(
    client: &mut dyn ChatClient,
    session: &mut SessionSnapshot,
    prompt: &str,
    config: &Config,
    ui: &dyn InteractionUi,
    settings: RequestPatternSettings,
    classifier: Option<&dyn PatternClassifier>,
    common: Option<&str>,
) -> anyhow::Result<RunSessionOutcome> {
    refuse_unmetered(settings)?;
    crate::tools::profile_tools::refuse_for_client(config, &*client)?;
    let mut options = RunSessionOptions::default();
    let routed = routes(settings, config);
    if routed || common.is_some() {
        // jev and the provider get text the run's secret scope (the one the
        // loop installs) has scrubbed the same way first.
        let scope = config::install_run_secret_scope(config)?;
        let mut pattern = None;
        if routed {
            let request = scope.scrub_text(prompt);
            let resolution = resolve(settings, &request, config.offline, classifier);
            emit(config.eval_events_path.as_deref(), &resolution);
            pattern = resolution.guidance();
        }
        let common = common.map(|common| scope.scrub_text(common));
        options.request_guidance = common_guidance::compose(pattern, common.as_deref());
    }
    run_session_with_outcome_with_options(client, session, prompt, &[], config, ui, options)
}

fn emit(path: Option<&Path>, resolution: &Resolution) {
    crate::eval_events::emit(path, resolution.event());
}

impl RunSessionOptions {
    /// The system prompt guidance for this run: the profile block plus the
    /// request block a direct prompt run adopted.
    pub(crate) fn prompt_guidance<'a>(&'a self, profile: Option<&'a str>) -> PromptGuidance<'a> {
        PromptGuidance {
            profile,
            request: self.request_guidance.as_deref(),
        }
    }
}

thread_local! {
    static ACTIVE: Cell<RequestPatternSettings> = const { Cell::new(RequestPatternSettings::OFF) };
}

/// Restores the previous settings when dropped, on every exit path.
pub struct ScopedRequestPattern {
    previous: RequestPatternSettings,
    _not_send: PhantomData<Rc<()>>,
}

impl Drop for ScopedRequestPattern {
    fn drop(&mut self) {
        ACTIVE.with(|active| active.set(self.previous));
    }
}

/// Installs `settings` for a top-level direct `--prompt` run. Every other
/// action (plan entries, the TUI, workflows) gets `off`.
pub fn install(action: &Action, settings: RequestPatternSettings) -> ScopedRequestPattern {
    let next = if matches!(action, Action::Prompt(_)) {
        settings
    } else {
        RequestPatternSettings::OFF
    };
    ScopedRequestPattern {
        previous: ACTIVE.with(|active| active.replace(next)),
        _not_send: PhantomData,
    }
}

/// The settings installed for the current run, `off` outside one.
pub fn current() -> RequestPatternSettings {
    ACTIVE.with(Cell::get)
}
