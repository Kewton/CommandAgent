//! CommandKev Fast Signal Lane integration:
//! - Post-Tool Context Gate: 1,200-token budget compression + one-line reversible Blob pointers
//! - Pre-Tool 2-Stage Guard: edit-reset safety valve -> Strike 1 Soft Nudge -> Strike 2 Hard Block
//! - Strict Fail-Open: any network/timeout error leaves existing CommandAgent behavior untouched.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::eval_events;

static KEV_CLI_ENABLE_OVERRIDE: AtomicBool = AtomicBool::new(false);

/// Enable CommandKev process-wide when `--enable-kev` is supplied on CLI (no `unsafe` env mutation).
pub fn set_cli_kev_enabled(enabled: bool) {
    if enabled {
        KEV_CLI_ENABLE_OVERRIDE.store(true, Ordering::SeqCst);
    }
}

/// Returns true when CommandKev Fast Signal Lane is enabled via `--enable-kev` or `KEV_ENABLED`.
pub(crate) fn is_kev_enabled() -> bool {
    KEV_CLI_ENABLE_OVERRIDE.load(Ordering::SeqCst) || is_truthy_env("KEV_ENABLED")
}

/// Safe fallback byte cap when CommandKev is enabled (tools relax to 128 KB for Kev scoring,
/// then Fail-Open falls back to this cap if Kev is unavailable).
pub(crate) const KEV_DELEGATED_MAX_BYTES: usize = 128_000;
const KEV_FAIL_OPEN_CAP_BYTES: usize = 24_000;

fn is_truthy_env(key: &str) -> bool {
    std::env::var(key)
        .ok()
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

#[derive(Debug, Clone)]
pub struct KevConfig {
    pub enabled: bool,
    pub base_url: String,
    pub session_id: String,
    pub budget_tokens: usize,
    pub bypass_tokens: usize,
    pub timeout_ms: u64,
    pub blob_root: PathBuf,
}

impl KevConfig {
    pub fn from_env(default_session_id: &str) -> Self {
        let enabled = is_kev_enabled();
        let base_url = std::env::var("KEV_BASE_URL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "http://127.0.0.1:18081".to_string())
            .trim_end_matches('/')
            .to_string();
        let session_id = std::env::var("KEV_SESSION_ID")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| default_session_id.to_string());
        let budget_tokens = std::env::var("KEV_BUDGET_TOKENS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|&n| n >= 100)
            .unwrap_or(800);
        let bypass_tokens = std::env::var("KEV_BYPASS_TOKENS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|&n| n >= 100)
            .unwrap_or(900);
        // Client HTTP timeout slightly exceeds server's 300ms Fail-Open timer so server heuristic
        // fallback can respond cleanly, while still guaranteeing strict bounded latency.
        let timeout_ms = std::env::var("KEV_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|&n| n >= 50)
            .unwrap_or(400);
        let blob_root = std::env::var("KEV_BLOB_DIR")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp/commandagent_blobs"));

        Self {
            enabled,
            base_url,
            session_id,
            budget_tokens,
            bypass_tokens,
            timeout_ms,
            blob_root,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KevGuardDecision {
    Allow,
    SoftNudge(String),
    HardBlock(String),
}

#[derive(Debug, Clone, Serialize)]
struct ScoreSpanItemPayload {
    span_id: String,
    text: String,
    source_type: String,
    protected: bool,
    token_count: usize,
}

#[derive(Debug, Clone, Serialize)]
struct ScoreSpansRequestPayload {
    session_id: String,
    intent: String,
    spans: Vec<ScoreSpanItemPayload>,
    token_budget: usize,
    update_session: bool,
}

#[derive(Debug, Deserialize)]
struct ScoredSpanResponseItem {
    span_id: String,
    calibrated_prob: f64,
    selected: bool,
    protected: bool,
}

#[derive(Debug, Deserialize)]
struct ScoreSpansResponsePayload {
    #[serde(default)]
    fallback_used: bool,
    #[serde(default)]
    latency_ms: f64,
    #[serde(default)]
    spans: Vec<ScoredSpanResponseItem>,
}

#[derive(Debug, Clone, Serialize)]
struct FailedAttemptPayload {
    action: String,
    error_type: String,
    error_message: String,
    target_files: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
struct GuardRequestPayload {
    session_id: String,
    proposed_action: String,
    target_files: Vec<String>,
    allowed_scope: Vec<String>,
    failed_attempts: Vec<FailedAttemptPayload>,
}

#[derive(Debug, Deserialize)]
struct GuardSignalPayload {
    repeat_failure_prob: f64,
    scope_drift_prob: f64,
    #[serde(default)]
    repeat_failure_triggered: bool,
}

#[derive(Debug, Deserialize)]
struct GuardResponsePayload {
    #[serde(default)]
    fallback_used: bool,
    #[serde(default)]
    blocked: bool,
    #[serde(default)]
    latency_ms: f64,
    signal: GuardSignalPayload,
}

#[derive(Debug, Clone, Serialize)]
struct SessionEventPayload {
    event_type: String,
    text: String,
    error_type: String,
    error_message: String,
    target_files: Vec<String>,
}

#[derive(Debug, Clone)]
struct LineSpanChunk {
    span_id: String,
    start_line: usize, // 1-based inclusive
    end_line: usize,   // 1-based inclusive
    text: String,
    protected: bool,
    token_count: usize,
}

#[derive(Debug, Default, Clone)]
pub struct KevTelemetry {
    pub score_calls: usize,
    pub compressed_turns: usize,
    pub guard_calls: usize,
    pub soft_nudges: usize,
    pub hard_blocks: usize,
    pub blob_reinspects: usize,
    pub client_fallbacks: usize,
    pub total_tokens_in: usize,
    pub total_tokens_out: usize,
}

pub struct KevGate {
    config: KevConfig,
    client: Option<Client>,
    intent_summary: String,
    blob_counter: usize,
    repeat_strike: usize,
    edited_since_last_failure: bool,
    last_git_diff_hash: Option<String>,
    last_tool_name: Option<String>,
    failed_attempts: Vec<FailedAttemptPayload>,
    allowed_scope: Vec<String>,
    pub telemetry: KevTelemetry,
}

impl KevGate {
    pub fn from_env(default_session_id: &str, user_prompt: &str, workspace_root: &Path) -> Self {
        let config = KevConfig::from_env(default_session_id);
        Self::with_config(config, user_prompt, workspace_root)
    }

    pub fn with_config(config: KevConfig, user_prompt: &str, workspace_root: &Path) -> Self {
        let unmetered_allowed = crate::structured_budget::entry::refuse(
            crate::structured_budget::entry::Unmetered::KevSidecar,
        )
        .is_ok();
        let client = if config.enabled && unmetered_allowed {
            Client::builder()
                .timeout(Duration::from_millis(config.timeout_ms))
                .connect_timeout(Duration::from_millis(config.timeout_ms.min(250)))
                .no_proxy()
                .build()
                .ok()
        } else {
            None
        };
        let intent_summary = summarize_intent(user_prompt, 600);
        let diff_hash = if config.enabled {
            compute_git_diff_hash(workspace_root)
        } else {
            None
        };
        Self {
            config,
            client,
            intent_summary,
            blob_counter: 0,
            repeat_strike: 0,
            edited_since_last_failure: false,
            last_git_diff_hash: diff_hash,
            last_tool_name: None,
            failed_attempts: Vec::new(),
            allowed_scope: Vec::new(),
            telemetry: KevTelemetry::default(),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.config.enabled && self.client.is_some()
    }

    /// Safety valve #1: any successful file edit resets repeat_failure strike count to 0.
    pub fn note_successful_edit<S: AsRef<Path>>(
        &mut self,
        changed_paths: &[S],
        workspace_root: &Path,
    ) {
        if !self.is_enabled() {
            return;
        }
        self.repeat_strike = 0;
        self.edited_since_last_failure = true;
        self.last_git_diff_hash = compute_git_diff_hash(workspace_root);
        for p in changed_paths {
            let p_ref = p.as_ref();
            let rel = p_ref
                .strip_prefix(workspace_root)
                .unwrap_or(p_ref)
                .to_string_lossy()
                .to_string();
            if !rel.is_empty() && !self.allowed_scope.contains(&rel) {
                self.allowed_scope.push(rel);
            }
        }
    }

    /// Pre-Tool 2-Stage Guard: Strike 1 -> SoftNudge (allow + append hint), Strike 2 -> HardBlock (0ms skip).
    pub fn before_tool_call(
        &mut self,
        tool_name: &str,
        arguments: &Value,
        workspace_root: &Path,
        eval_events_path: Option<&Path>,
    ) -> KevGuardDecision {
        if !self.is_enabled() {
            return KevGuardDecision::Allow;
        }

        // Detect agent re-inspecting a saved CommandKev blob
        let arg_str = arguments.to_string();
        if arg_str.contains(&self.config.blob_root.to_string_lossy().to_string()) {
            self.telemetry.blob_reinspects += 1;
            eval_events::emit(
                eval_events_path,
                json!({
                    "event": "kev_blob_reinspect",
                    "tool": tool_name,
                    "session_id": self.config.session_id.as_str(),
                    "reinspect_count": self.telemetry.blob_reinspects,
                }),
            );
        }

        // Only guard Bash against repeat-failure loops.
        // Read / Grep / Glob are non-destructive inspections, and Write / Edit are forward
        // code-modification steps (guarding Write/Edit with dynamically-inferred allowed_scope
        // causes false scope_drift nudges on open-ended tasks).
        if tool_name != "Bash" {
            if self.repeat_strike > 0 {
                self.repeat_strike = self.repeat_strike.saturating_sub(1);
            }
            self.last_tool_name = Some(tool_name.to_string());
            return KevGuardDecision::Allow;
        }

        // Also detect workspace edits performed via Bash (git diff hash changed)
        let current_hash = compute_git_diff_hash(workspace_root);
        if current_hash.is_some() && current_hash != self.last_git_diff_hash {
            self.repeat_strike = 0;
            self.edited_since_last_failure = true;
            self.last_git_diff_hash = current_hash;
        }

        // Nothing failed yet -> skip guard overhead cleanly
        if self.failed_attempts.is_empty() {
            self.last_tool_name = Some(tool_name.to_string());
            return KevGuardDecision::Allow;
        }

        // Highest-priority safety valve: right after a valid file edit, NEVER block re-running Bash tests!
        if tool_name == "Bash" && self.edited_since_last_failure {
            self.repeat_strike = 0;
            self.last_tool_name = Some(tool_name.to_string());
            return KevGuardDecision::Allow;
        }

        let proposed_action = format_proposed_action(tool_name, arguments);
        let target_files = extract_target_files(arguments, workspace_root);
        let req = GuardRequestPayload {
            session_id: self.config.session_id.clone(),
            proposed_action: proposed_action.clone(),
            target_files: target_files.clone(),
            allowed_scope: self.allowed_scope.clone(),
            failed_attempts: self
                .failed_attempts
                .iter()
                .rev()
                .take(6)
                .rev()
                .cloned()
                .collect(),
        };

        self.telemetry.guard_calls += 1;
        let started = Instant::now();
        let Some(resp) =
            self.post_json::<GuardRequestPayload, GuardResponsePayload>("/v1/kev/guard", &req)
        else {
            self.telemetry.client_fallbacks += 1;
            self.last_tool_name = Some(tool_name.to_string());
            return KevGuardDecision::Allow;
        };
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;

        // Trigger only on repeat_failure (scope_drift requires an explicit user-configured
        // allowed_scope; open-ended SWE-bench sessions have no fixed scope allowlist).
        let repeat_hit = resp.blocked && resp.signal.repeat_failure_triggered;
        if !repeat_hit {
            // Reset consecutive strike on a clean/healthy action
            if self.last_tool_name.as_deref() != Some(tool_name) {
                self.repeat_strike = self.repeat_strike.saturating_sub(1);
            }
            self.last_tool_name = Some(tool_name.to_string());
            return KevGuardDecision::Allow;
        }

        // Only escalate to Stage 2 Hard Block when there has been NO file edit since the last failure
        // AND this is the 2nd consecutive strike (or explicit destructive scope drift on Write/Edit).
        self.repeat_strike += 1;
        self.last_tool_name = Some(tool_name.to_string());
        let p_rep = resp.signal.repeat_failure_prob;
        let p_drf = resp.signal.scope_drift_prob;

        if self.repeat_strike == 1 {
            self.telemetry.soft_nudges += 1;
            eval_events::emit(
                eval_events_path,
                json!({
                    "event": "kev_guard_soft_nudge",
                    "tool": tool_name,
                    "strike": self.repeat_strike,
                    "p_repeat": p_rep,
                    "p_drift": p_drf,
                    "fallback_used": resp.fallback_used,
                    "server_latency_ms": resp.latency_ms,
                    "latency_ms": elapsed_ms,
                }),
            );
            let notice = format!(
                "\n[System-1 Guard Notice (p_repeat={p_rep:.2}, p_drift={p_drf:.2}): Similar failing action detected without effective state progress. Before retrying the same command, inspect root cause lines or modify code hypothesis.]"
            );
            KevGuardDecision::SoftNudge(notice)
        } else {
            self.telemetry.hard_blocks += 1;
            eval_events::emit(
                eval_events_path,
                json!({
                    "event": "kev_guard_hard_block",
                    "tool": tool_name,
                    "strike": self.repeat_strike,
                    "p_repeat": p_rep,
                    "p_drift": p_drf,
                    "fallback_used": resp.fallback_used,
                    "server_latency_ms": resp.latency_ms,
                    "latency_ms": elapsed_ms,
                }),
            );
            let block_msg = format!(
                "[System-1 Guard BLOCKED (consecutive repeat_failure p={p_rep:.2}, drift p={p_drf:.2}, no file edits since last failure): Execution skipped to save time budget. You MUST either (1) inspect omitted context/source files or (2) apply a concrete code edit before re-running tests.]"
            );
            KevGuardDecision::HardBlock(block_msg)
        }
    }

    /// Post-Tool Context Gate:
    /// - `<= 1,400 tokens`: verbatim passthrough + lightweight `/events` Coarse State update
    /// - `> 1,400 tokens`: persist full UTF-8 blob, score via `/v1/kev/score_spans`, keep selected/protected
    ///   verbatim in original order, collapse contiguous omitted spans into 1-line reversible pointer.
    #[allow(
        clippy::too_many_arguments,
        reason = "post-tool context gate combines tool metadata, raw output, soft-nudge notice, and telemetry path"
    )]
    pub fn after_tool_result(
        &mut self,
        tool_name: &str,
        arguments: &Value,
        raw_result: String,
        bash_failed: bool,
        soft_nudge: Option<String>,
        workspace_root: &Path,
        eval_events_path: Option<&Path>,
    ) -> String {
        if !self.is_enabled() {
            return raw_result;
        }

        // Record failure state for Pre-Tool Guard
        if tool_name == "Bash" {
            let looks_failed = bash_failed || output_looks_like_failure(&raw_result);
            if looks_failed {
                self.edited_since_last_failure = false;
                let action = format_proposed_action(tool_name, arguments);
                let err_type = detect_error_type(&raw_result);
                let err_msg = extract_error_tail(&raw_result, 240);
                let files = extract_target_files(arguments, workspace_root);
                self.failed_attempts.push(FailedAttemptPayload {
                    action: action.clone(),
                    error_type: err_type.clone(),
                    error_message: err_msg.clone(),
                    target_files: files.clone(),
                });
                if self.failed_attempts.len() > 12 {
                    self.failed_attempts.remove(0);
                }
                self.post_session_event("failure", &action, &err_type, &err_msg, files);
            } else {
                // Successful Bash run resets strike count!
                self.repeat_strike = 0;
            }
        }

        let est_tokens = estimate_tokens(&raw_result);
        let mut final_output = if est_tokens <= self.config.bypass_tokens {
            // Short-text bypass: send lightweight summary event only, keep raw text verbatim
            let summary_text = format!(
                "{tool_name}: {}",
                raw_result.lines().take(3).collect::<Vec<_>>().join(" ")
            );
            self.post_session_event(
                "observation",
                &truncate_chars(&summary_text, 240),
                "",
                "",
                Vec::new(),
            );
            raw_result
        } else {
            self.compress_with_blob_pointer(
                tool_name,
                arguments,
                &raw_result,
                est_tokens,
                eval_events_path,
            )
            .unwrap_or_else(|| fail_open_cap_result(raw_result))
        };

        if let Some(notice) = soft_nudge {
            final_output.push_str(&notice);
        }
        final_output
    }

    fn compress_with_blob_pointer(
        &mut self,
        tool_name: &str,
        arguments: &Value,
        raw_result: &str,
        tokens_in: usize,
        eval_events_path: Option<&Path>,
    ) -> Option<String> {
        let chunks = split_into_line_chunks(raw_result, tool_name);
        if chunks.len() <= 2 {
            return None;
        }

        // Step A: Save full UTF-8 output to session blob file (1-based line numbers align with `sed -n`)
        self.blob_counter += 1;
        let blob_id = format!("blob_{:02}", self.blob_counter);
        let blob_path = self.write_blob_file(&blob_id, raw_result)?;

        // Step B: Call POST /v1/kev/score_spans with budget=1200
        let source_type = infer_source_type(tool_name, raw_result);
        let action_hint = format_proposed_action(tool_name, arguments);
        let intent = format!(
            "{} | Recent action: {}",
            self.intent_summary,
            truncate_chars(&action_hint, 160)
        );
        let payload = ScoreSpansRequestPayload {
            session_id: self.config.session_id.clone(),
            intent,
            spans: chunks
                .iter()
                .map(|c| ScoreSpanItemPayload {
                    span_id: c.span_id.clone(),
                    // Keep each span payload compact (~250 tok) for bounded Fast Signal Lane latency
                    // while preserving full verbatim chunk text locally for output assembly & Blob.
                    text: truncate_chars(&c.text, 1000),
                    source_type: source_type.to_string(),
                    protected: c.protected,
                    token_count: c.token_count,
                })
                .collect(),
            token_budget: self.config.budget_tokens,
            update_session: true,
        };

        self.telemetry.score_calls += 1;
        let started = Instant::now();
        let Some(resp) = self.post_json::<ScoreSpansRequestPayload, ScoreSpansResponsePayload>(
            "/v1/kev/score_spans",
            &payload,
        ) else {
            self.telemetry.client_fallbacks += 1;
            return None; // Fail-Open: return raw output untouched
        };
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;

        let mut keep_ids: HashSet<String> = HashSet::new();
        let mut prob_map: std::collections::HashMap<String, f64> = std::collections::HashMap::new();
        for s in &resp.spans {
            prob_map.insert(s.span_id.clone(), s.calibrated_prob);
            if s.selected || s.protected {
                keep_ids.insert(s.span_id.clone());
            }
        }
        // Belt-and-suspenders: never omit locally marked protected chunks
        for c in &chunks {
            if c.protected {
                keep_ids.insert(c.span_id.clone());
            }
        }

        // Step C: Reassemble in strict original line order; collapse contiguous omitted runs
        let mut out_parts: Vec<String> = Vec::new();
        let mut omitted_run: Vec<&LineSpanChunk> = Vec::new();

        let flush_omitted =
            |run: &mut Vec<&LineSpanChunk>,
             out: &mut Vec<String>,
             blob_path: &Path,
             prob_map: &std::collections::HashMap<String, f64>| {
                if run.is_empty() {
                    return;
                }
                let start_line = run.first().map(|c| c.start_line).unwrap_or(1);
                let end_line = run.last().map(|c| c.end_line).unwrap_or(start_line);
                let n_lines = end_line.saturating_sub(start_line) + 1;
                let omitted_tokens: usize = run.iter().map(|c| c.token_count).sum();
                let max_rel = run
                    .iter()
                    .filter_map(|c| prob_map.get(&c.span_id).copied())
                    .fold(0.0_f64, f64::max);
                let summary = summarize_omitted_run(run);
                let peek_end = end_line.min(start_line + 199);
                out.push(format!(
                "... [CommandKev omitted lines {start_line}-{end_line} ({n_lines} lines, ~{omitted_tokens} tokens, max_rel={max_rel:.2}; summary: {summary}) -> inspect via `sed -n '{start_line},{peek_end}p' {}` (max 200 lines/call)] ...",
                blob_path.display()
            ));
                run.clear();
            };

        for chunk in &chunks {
            if keep_ids.contains(&chunk.span_id) {
                flush_omitted(&mut omitted_run, &mut out_parts, &blob_path, &prob_map);
                out_parts.push(chunk.text.clone());
            } else {
                omitted_run.push(chunk);
            }
        }
        flush_omitted(&mut omitted_run, &mut out_parts, &blob_path, &prob_map);

        let compressed = out_parts.join("\n");
        let tokens_out = estimate_tokens(&compressed);
        self.telemetry.compressed_turns += 1;
        self.telemetry.total_tokens_in += tokens_in;
        self.telemetry.total_tokens_out += tokens_out;
        let ratio = if tokens_in > 0 {
            1.0 - (tokens_out as f64 / tokens_in as f64)
        } else {
            0.0
        };

        eval_events::emit(
            eval_events_path,
            json!({
                "event": "kev_context_gate",
                "tool": tool_name,
                "tokens_in": tokens_in,
                "tokens_out": tokens_out,
                "reduction_ratio": (ratio * 10000.0).round() / 10000.0,
                "chunks_total": chunks.len(),
                "chunks_kept": keep_ids.len(),
                "blob_path": blob_path.to_string_lossy(),
                "fallback_used": resp.fallback_used,
                "server_latency_ms": resp.latency_ms,
                "client_latency_ms": (elapsed_ms * 100.0).round() / 100.0,
            }),
        );

        Some(compressed)
    }

    fn write_blob_file(&self, blob_id: &str, raw_result: &str) -> Option<PathBuf> {
        let safe_sess: String = self
            .config
            .session_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                    c
                } else {
                    '_'
                }
            })
            .take(96)
            .collect();
        let dir = self.config.blob_root.join(if safe_sess.is_empty() {
            "default".to_string()
        } else {
            safe_sess
        });
        fs::create_dir_all(&dir).ok()?;
        let path = dir.join(format!("{blob_id}.log"));
        fs::write(&path, raw_result.as_bytes()).ok()?;
        Some(path)
    }

    fn post_session_event(
        &self,
        event_type: &str,
        text: &str,
        error_type: &str,
        error_message: &str,
        target_files: Vec<String>,
    ) {
        let safe_sess: String = self
            .config
            .session_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            .take(120)
            .collect();
        if safe_sess.is_empty() {
            return;
        }
        let path = format!("/v1/kev/sessions/{safe_sess}/events");
        let payload = SessionEventPayload {
            event_type: event_type.to_string(),
            text: truncate_chars(text, 400),
            error_type: error_type.to_string(),
            error_message: truncate_chars(error_message, 300),
            target_files,
        };
        let _ = self.post_json::<SessionEventPayload, Value>(&path, &payload);
    }

    fn post_json<Req: Serialize, Resp: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        body: &Req,
    ) -> Option<Resp> {
        let client = self.client.as_ref()?;
        let url = format!("{}{}", self.config.base_url, path);
        let resp = client.post(url).json(body).send().ok()?;
        let resp = resp.error_for_status().ok()?;
        resp.json::<Resp>().ok()
    }
}

pub fn estimate_tokens(text: &str) -> usize {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return 0;
    }
    let words = trimmed.split_whitespace().count();
    let chars = trimmed.chars().count().div_ceil(4);
    ((words + chars) / 2).max(1)
}

fn contains_protected_marker(text: &str) -> bool {
    text.contains("Traceback (most recent call last):")
        || text.contains("FAILED ")
        || text.contains("FAIL ")
        || text.contains("AssertionError")
        || text.contains("panicked at")
        || text.contains("error[E")
        || text.contains("error TS")
        || text.lines().any(|ln| {
            let t = ln.trim_start();
            t.starts_with("E   ")
                || t.starts_with("FAILED ")
                || t.starts_with("ERROR ")
                || t.starts_with("TypeError:")
                || t.starts_with("ValueError:")
                || t.starts_with("AttributeError:")
                || t.starts_with("ImportError:")
                || t.starts_with("KeyError:")
                || t.starts_with("RuntimeError:")
        })
}

fn is_boundary_line(line: &str) -> bool {
    let t = line.trim();
    t.starts_with("Traceback (most recent call last):")
        || t.starts_with("===")
        || t.starts_with("___")
        || t.starts_with("FAILED ")
        || t.starts_with("ERROR ")
        || t.starts_with("PASSED ")
        || t.starts_with("error[E")
}

fn fail_open_cap_result(raw_result: String) -> String {
    if raw_result.len() <= KEV_FAIL_OPEN_CAP_BYTES {
        return raw_result;
    }
    crate::util::excerpt_with_newline_marker(
        &raw_result,
        KEV_FAIL_OPEN_CAP_BYTES,
        &format!(
            "[commandagent: output truncated at {KEV_FAIL_OPEN_CAP_BYTES} bytes (kev fail-open)]"
        ),
    )
}

fn is_code_boundary_line(line: &str) -> bool {
    // Strip optional `123: ` line-number prefix produced by Read
    let body = match line.split_once(": ") {
        Some((prefix, rest))
            if !prefix.is_empty() && prefix.bytes().all(|b| b.is_ascii_digit()) =>
        {
            rest
        }
        _ => line,
    };
    body.starts_with("def ")
        || body.starts_with("async def ")
        || body.starts_with("class ")
        || body.starts_with("fn ")
        || body.starts_with("pub fn ")
        || body.starts_with("pub async fn ")
        || body.starts_with("struct ")
        || body.starts_with("pub struct ")
        || body.starts_with("impl ")
        || body.starts_with("enum ")
        || body.starts_with("pub enum ")
        || body.starts_with("function ")
        || body.starts_with("export ")
}

fn split_into_line_chunks(raw: &str, tool_name: &str) -> Vec<LineSpanChunk> {
    let lines: Vec<&str> = raw.lines().collect();
    if lines.is_empty() {
        return Vec::new();
    }
    let base_lines = if tool_name == "Grep" { 20 } else { 28 };
    // Adaptive chunk sizing: keep total chunk count strictly bounded (<= 28 chunks) even on
    // 128 KB inputs so `/v1/kev/score_spans` stays well within the 200ms p95 Fast Signal Lane SLA.
    let target_chunks = 18usize;
    let max_lines_per_chunk = base_lines.max(lines.len().div_ceil(target_chunks));
    let min_split_offset = (max_lines_per_chunk * 2 / 3).max(8);
    let mut chunks = Vec::new();
    let mut start_idx = 0usize;

    while start_idx < lines.len() {
        let mut end_idx = (start_idx + max_lines_per_chunk).min(lines.len());
        // Split early at natural section/symbol boundaries while chunk budget remains
        if chunks.len() < 16 && end_idx > start_idx + min_split_offset {
            for (idx, line) in lines
                .iter()
                .enumerate()
                .take(end_idx)
                .skip(start_idx + min_split_offset)
            {
                let boundary = if tool_name == "Read" {
                    is_code_boundary_line(line)
                } else {
                    is_boundary_line(line)
                };
                if boundary {
                    end_idx = idx;
                    break;
                }
            }
        }
        let slice = &lines[start_idx..end_idx];
        let text = slice.join("\n");
        let protected = contains_protected_marker(&text);
        let token_count = estimate_tokens(&text).max(1);
        chunks.push(LineSpanChunk {
            span_id: format!("c-{:04}", chunks.len()),
            start_line: start_idx + 1,
            end_line: end_idx,
            text,
            protected,
            token_count,
        });
        start_idx = end_idx;
    }

    // Cap protected chunks (keep first 1 + last 3 error blocks) so massive failure dumps
    // cannot bypass the token budget; middle error blocks remain scored neurally by Kev.
    let protected_indices: Vec<usize> = chunks
        .iter()
        .enumerate()
        .filter_map(|(i, c)| if c.protected { Some(i) } else { None })
        .collect();
    if protected_indices.len() > 4 {
        let keep_first = protected_indices[0];
        let keep_tail_start = protected_indices[protected_indices.len() - 3];
        for &idx in &protected_indices {
            if idx != keep_first && idx < keep_tail_start {
                chunks[idx].protected = false;
            }
        }
    }

    chunks
}

fn summarize_omitted_run(run: &[&LineSpanChunk]) -> String {
    let mut passed = 0usize;
    let mut warnings = 0usize;
    let mut other = 0usize;
    for chunk in run {
        for ln in chunk.text.lines() {
            if ln.contains("PASSED") || ln.contains("... ok") || ln.contains("✓ ") {
                passed += 1;
            } else if ln.contains("Warning") || ln.contains("warning:") {
                warnings += 1;
            } else if !ln.trim().is_empty() {
                other += 1;
            }
        }
    }
    let mut parts = Vec::new();
    if passed > 0 {
        parts.push(format!("{passed} passed lines"));
    }
    if warnings > 0 {
        parts.push(format!("{warnings} warnings"));
    }
    if parts.is_empty() {
        parts.push(format!("{other} non-critical output lines"));
    }
    parts.join(" / ")
}

fn infer_source_type(tool_name: &str, raw: &str) -> &'static str {
    if tool_name == "Grep" {
        return "grep_output";
    }
    if tool_name == "Bash"
        && (raw.contains("PASSED")
            || raw.contains("FAILED")
            || raw.contains("Traceback")
            || raw.contains("test result:"))
    {
        return "test_log";
    }
    "generic"
}

fn output_looks_like_failure(raw: &str) -> bool {
    raw.contains("Exit code: ") && !raw.contains("Exit code: 0")
        || raw.contains("Traceback (most recent call last):")
        || raw.contains("FAILED ")
        || raw.contains("error[E")
        || raw.contains("error TS")
}

fn detect_error_type(raw: &str) -> String {
    for marker in [
        "AssertionError",
        "TypeError",
        "ValueError",
        "AttributeError",
        "ImportError",
        "ModuleNotFoundError",
        "KeyError",
        "IndexError",
        "SyntaxError",
        "RuntimeError",
        "ZeroDivisionError",
    ] {
        if raw.contains(marker) {
            return marker.to_string();
        }
    }
    if raw.contains("FAILED") {
        return "TestFailure".to_string();
    }
    if raw.contains("error[E") || raw.contains("error TS") {
        return "CompileError".to_string();
    }
    "CommandError".to_string()
}

fn extract_error_tail(raw: &str, max_chars: usize) -> String {
    let tail: Vec<&str> = raw
        .lines()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(4)
        .collect();
    let joined = tail.into_iter().rev().collect::<Vec<_>>().join(" | ");
    truncate_chars(&joined, max_chars)
}

fn format_proposed_action(tool_name: &str, arguments: &Value) -> String {
    if tool_name == "Bash"
        && let Some(cmd) = arguments.get("command").and_then(Value::as_str)
    {
        return truncate_chars(cmd.trim(), 220);
    }
    if let Some(path) = arguments
        .get("path")
        .or_else(|| arguments.get("file_path"))
        .and_then(Value::as_str)
    {
        return format!("{tool_name} {path}");
    }
    format!(
        "{tool_name} {}",
        truncate_chars(&arguments.to_string(), 180)
    )
}

fn extract_target_files(arguments: &Value, workspace_root: &Path) -> Vec<String> {
    let mut files = Vec::new();
    for key in ["path", "file_path", "target"] {
        if let Some(raw) = arguments.get(key).and_then(Value::as_str) {
            let p = Path::new(raw);
            let rel = p
                .strip_prefix(workspace_root)
                .unwrap_or(p)
                .to_string_lossy()
                .to_string();
            if !rel.is_empty() && !files.contains(&rel) {
                files.push(rel);
            }
        }
    }
    files
}

fn summarize_intent(prompt: &str, max_chars: usize) -> String {
    let compact: String = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&compact, max_chars)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

fn compute_git_diff_hash(workspace_root: &Path) -> Option<String> {
    let mut cmd = Command::new("git");
    cmd.args([
        "-C",
        &workspace_root.to_string_lossy(),
        "diff",
        "--no-color",
    ])
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped());
    let out = crate::bounded_process::run_with_timeout(&mut cmd, Duration::from_secs(2)).ok()?;
    if !out.success() {
        return None;
    }
    let mut hasher = Sha256::new();
    hasher.update(&out.stdout);
    Some(format!("{:x}", hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    fn spawn_mock_kev_server(
        guard_blocked: bool,
        delay_ms: u64,
    ) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock kev");
        let addr = listener.local_addr().expect("addr");
        let handle = thread::spawn(move || {
            for stream in listener.incoming().flatten().take(12) {
                let mut s = stream;
                let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = vec![0u8; 65536];
                let n = s.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    continue;
                }
                if delay_ms > 0 {
                    thread::sleep(Duration::from_millis(delay_ms));
                }
                let req_text = String::from_utf8_lossy(&buf[..n]);
                let first_line = req_text.lines().next().unwrap_or("");
                let body = if first_line.contains("/v1/kev/score_spans") {
                    // Select only spans marked protected=true (simulating strict 1200-token pruning)
                    let json_start = req_text.find("\r\n\r\n").map(|i| i + 4).unwrap_or(0);
                    let parsed: Value =
                        serde_json::from_str(&req_text[json_start..]).unwrap_or_else(|_| json!({}));
                    let spans_out: Vec<Value> = parsed["spans"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|sp| {
                            let prot = sp["protected"].as_bool().unwrap_or(false);
                            json!({
                                "span_id": sp["span_id"],
                                "calibrated_prob": if prot { 0.94 } else { 0.12 },
                                "selected": prot,
                                "protected": prot,
                            })
                        })
                        .collect();
                    json!({
                        "fallback_used": false,
                        "latency_ms": 18.5,
                        "spans": spans_out,
                    })
                    .to_string()
                } else if first_line.contains("/v1/kev/guard") {
                    json!({
                        "fallback_used": false,
                        "blocked": guard_blocked,
                        "latency_ms": 6.2,
                        "signal": {
                            "repeat_failure_prob": if guard_blocked { 0.91 } else { 0.12 },
                            "scope_drift_prob": 0.08,
                            "repeat_failure_triggered": guard_blocked,
                            "scope_drift_triggered": false,
                        }
                    })
                    .to_string()
                } else {
                    json!({"ok": true}).to_string()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = s.write_all(resp.as_bytes());
                let _ = s.flush();
            }
        });
        (format!("http://{addr}"), handle)
    }

    #[test]
    fn context_gate_compresses_long_log_with_reversible_line_aligned_blob() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (base_url, _srv) = spawn_mock_kev_server(false, 0);
        let cfg = KevConfig {
            enabled: true,
            base_url,
            session_id: "test-sess-blob".to_string(),
            budget_tokens: 1200,
            bypass_tokens: 200, // low threshold to trigger in test
            timeout_ms: 500,
            blob_root: tmp.path().join("blobs"),
        };
        let mut gate = KevGate::with_config(cfg, "Fix AssertionError in src/calc.py", tmp.path());

        let mut lines = Vec::new();
        for i in 1..=120 {
            lines.push(format!(
                "tests/test_ok.py::test_pass_{i:03} PASSED in 0.01s"
            ));
        }
        lines.push("Traceback (most recent call last):".to_string());
        lines.push("  File \"src/calc.py\", line 42, in divide".to_string());
        lines.push("AssertionError: expected 0 got None".to_string());
        lines.push("FAILED tests/test_calc.py::test_divide".to_string());
        for i in 121..=220 {
            lines.push(format!(
                "DeprecationWarning: legacy option #{i} is deprecated"
            ));
        }
        let raw = lines.join("\n");
        let raw_tokens = estimate_tokens(&raw);

        let compressed = gate.after_tool_result(
            "Bash",
            &json!({"command": "pytest tests/"}),
            raw.clone(),
            true,
            None,
            tmp.path(),
            None,
        );

        // 1. Protected Traceback / FAILED lines MUST be preserved verbatim
        assert!(compressed.contains("Traceback (most recent call last):"));
        assert!(compressed.contains("FAILED tests/test_calc.py::test_divide"));
        // 2. Omitted runs replaced with one-line reversible pointer referencing real blob
        assert!(compressed.contains("CommandKev omitted lines"));
        assert!(compressed.contains("sed -n '"));
        // 3. Token reduction > 70%
        let comp_tokens = estimate_tokens(&compressed);
        assert!(
            comp_tokens * 100 <= raw_tokens * 30,
            "expected >70% reduction, got {comp_tokens}/{raw_tokens}"
        );
        // 4. Saved blob matches exact line numbers of original raw output
        let blob_path = tmp.path().join("blobs/test-sess-blob/blob_01.log");
        assert!(blob_path.is_file());
        let saved = fs::read_to_string(&blob_path).expect("read blob");
        assert_eq!(saved, raw);
        let saved_lines: Vec<&str> = saved.lines().collect();
        assert_eq!(saved_lines[120], "Traceback (most recent call last):");
    }

    #[test]
    fn guard_two_stage_soft_nudge_then_hard_block_and_edit_reset() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (base_url, _srv) = spawn_mock_kev_server(true, 0);
        let cfg = KevConfig {
            enabled: true,
            base_url,
            session_id: "test-sess-guard".to_string(),
            budget_tokens: 1200,
            bypass_tokens: 1400,
            timeout_ms: 500,
            blob_root: tmp.path().join("blobs"),
        };
        let mut gate = KevGate::with_config(cfg, "Fix bug", tmp.path());

        // Seed one failed attempt
        let _ = gate.after_tool_result(
            "Bash",
            &json!({"command": "pytest tests/test_a.py"}),
            "FAILED tests/test_a.py\nAssertionError: bad".to_string(),
            true,
            None,
            tmp.path(),
            None,
        );

        // Strike 1 (no edit) -> SoftNudge (allows execution!)
        let d1 = gate.before_tool_call(
            "Bash",
            &json!({"command": "pytest tests/test_a.py"}),
            tmp.path(),
            None,
        );
        assert!(matches!(d1, KevGuardDecision::SoftNudge(_)));

        // Write / Edit must NEVER be falsely nudged or blocked by Pre-Tool Guard
        let d_edit = gate.before_tool_call(
            "Edit",
            &json!({"path": "src/a.py", "old_string": "x", "new_string": "y"}),
            tmp.path(),
            None,
        );
        assert_eq!(d_edit, KevGuardDecision::Allow);

        // Re-escalate: Strike 1 -> Strike 2 (still no edit) -> HardBlock (0ms skip!)
        let d1b = gate.before_tool_call(
            "Bash",
            &json!({"command": "pytest tests/test_a.py"}),
            tmp.path(),
            None,
        );
        assert!(matches!(d1b, KevGuardDecision::SoftNudge(_)));
        let d2 = gate.before_tool_call(
            "Bash",
            &json!({"command": "pytest tests/test_a.py"}),
            tmp.path(),
            None,
        );
        assert!(matches!(d2, KevGuardDecision::HardBlock(_)));

        // After valid file edit -> strike MUST reset to 0 and Allow re-running test!
        gate.note_successful_edit(&[tmp.path().join("src/a.py")], tmp.path());
        let d3 = gate.before_tool_call(
            "Bash",
            &json!({"command": "pytest tests/test_a.py"}),
            tmp.path(),
            None,
        );
        assert_eq!(d3, KevGuardDecision::Allow);
    }

    #[test]
    fn fail_open_continues_cleanly_on_timeout() {
        let tmp = tempfile::tempdir().expect("tempdir");
        // Mock server delays 450ms while client timeout is 120ms -> MUST Fail-Open without panic
        let (base_url, _srv) = spawn_mock_kev_server(true, 450);
        let cfg = KevConfig {
            enabled: true,
            base_url,
            session_id: "test-sess-timeout".to_string(),
            budget_tokens: 1200,
            bypass_tokens: 20,
            timeout_ms: 120,
            blob_root: tmp.path().join("blobs"),
        };
        let mut gate = KevGate::with_config(cfg, "Fix bug", tmp.path());
        let raw = "line1\nline2\n".repeat(40);
        let out = gate.after_tool_result(
            "Bash",
            &json!({"command": "pytest"}),
            raw.clone(),
            true,
            None,
            tmp.path(),
            None,
        );
        assert_eq!(out, raw);
        let decision =
            gate.before_tool_call("Bash", &json!({"command": "pytest"}), tmp.path(), None);
        assert_eq!(decision, KevGuardDecision::Allow);
        assert!(gate.telemetry.client_fallbacks >= 1);
    }

    #[test]
    fn adaptive_chunking_bounds_chunk_and_protected_counts_on_large_input() {
        let mut lines = Vec::new();
        for i in 1..=2400 {
            if i % 100 == 0 {
                lines.push(format!("FAILED tests/test_big.py::test_case_{i}"));
            } else {
                lines.push(format!(
                    "{i}: def helper_{i}(x): return x + {i} # padding text here"
                ));
            }
        }
        let raw = lines.join("\n");
        assert!(raw.len() > 100_000);
        let chunks = split_into_line_chunks(&raw, "Read");
        assert!(
            chunks.len() <= 32,
            "expected <= 32 chunks for 2400-line input, got {}",
            chunks.len()
        );
        let protected_cnt = chunks.iter().filter(|c| c.protected).count();
        assert!(
            protected_cnt <= 4,
            "expected <= 4 protected chunks, got {protected_cnt}"
        );
        assert_eq!(chunks.first().unwrap().start_line, 1);
        assert_eq!(chunks.last().unwrap().end_line, 2400);
    }

    #[test]
    fn fail_open_caps_delegated_large_output_to_24kb() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (base_url, _srv) = spawn_mock_kev_server(false, 350);
        let cfg = KevConfig {
            enabled: true,
            base_url,
            session_id: "test-sess-cap".to_string(),
            budget_tokens: 800,
            bypass_tokens: 900,
            timeout_ms: 100,
            blob_root: tmp.path().join("blobs"),
        };
        let mut gate = KevGate::with_config(cfg, "Fix bug", tmp.path());
        let big = "0123456789abcdef0123456789abcdef0123456789abcdef\n".repeat(1500);
        assert!(big.len() > 60_000);
        let out = gate.after_tool_result(
            "Read",
            &json!({"path": "big.py"}),
            big,
            false,
            None,
            tmp.path(),
            None,
        );
        assert!(
            out.len() <= 25_000,
            "Fail-Open must cap delegated >24KB output safely, got {} bytes",
            out.len()
        );
        assert!(out.contains("kev fail-open"));
    }
}
