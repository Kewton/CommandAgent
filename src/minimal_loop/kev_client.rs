//! CommandKev Fast Signal Lane integration:
//! - Post-Tool Context Gate: 1,200-token budget compression + one-line reversible Blob pointers
//! - Pre-Tool 2-Stage Guard: edit-reset safety valve -> Strike 1 Soft Nudge -> Strike 2 Hard Block
//! - Strict Fail-Open: any network/timeout error leaves existing CommandAgent behavior untouched.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::eval_events;
use crate::tools::output_spill::{SpillHandle, SpillStore, quote_spill_path};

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
/// Issue #1415: of the 24,000-byte fail-open cap, keep 8,000 at the head and
/// 16,000 at the tail.
const KEV_FAIL_OPEN_HEAD_BYTES: usize = 8_000;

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
        let blob_root = crate::tools::output_spill::spill_root_from_env();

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
    tool_name: String,
    is_error: bool,
    target_files: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct ScoredSpanResponseItem {
    span_id: String,
    calibrated_prob: f64,
    selected: bool,
    protected: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct GuardAdvisoryPayload {
    #[serde(default)]
    trigger: String,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    consecutive_same_error: usize,
    #[serde(default)]
    last_error_cosine_sim: f64,
    #[serde(default)]
    last_error_hybrid_sim: f64,
    #[serde(default)]
    read_only_streak: usize,
    #[serde(default)]
    cold_read_streak: usize,
    #[serde(default)]
    edit_count: usize,
    #[serde(default)]
    recommended_nudge: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ScoreSpansResponsePayload {
    #[serde(default)]
    fallback_used: bool,
    #[serde(default)]
    latency_ms: f64,
    #[serde(default)]
    spans: Vec<ScoredSpanResponseItem>,
    #[serde(default)]
    advisory: Option<GuardAdvisoryPayload>,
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
    tool_name: String,
    is_error: bool,
}

#[derive(Debug, Deserialize)]
struct SessionEventResponsePayload {
    #[serde(default)]
    advisory: Option<GuardAdvisoryPayload>,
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
    pub advisory_semantic_repeats: usize,
    pub advisory_stagnations: usize,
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
    initial_git_diff_hash: Option<String>,
    last_git_diff_hash: Option<String>,
    last_tool_name: Option<String>,
    failed_attempts: Vec<FailedAttemptPayload>,
    allowed_scope: Vec<String>,
    spill: Option<SpillStore>,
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
            initial_git_diff_hash: diff_hash.clone(),
            last_git_diff_hash: diff_hash,
            last_tool_name: None,
            failed_attempts: Vec::new(),
            allowed_scope: Vec::new(),
            spill: None,
            telemetry: KevTelemetry::default(),
        }
    }

    /// Issue #1416: uses the session's shared spill store instead of the
    /// `blob_root` fallback. The loop calls this once per run.
    pub fn set_spill_handle(&mut self, handle: SpillHandle) {
        self.spill = Some(handle.store().clone());
    }

    fn ensure_spill(&mut self) -> &SpillStore {
        if self.spill.is_none() {
            let store = SpillStore::with_root(
                &self.config.blob_root,
                &self.config.session_id,
                false,
                SystemTime::now(),
                None,
            );
            self.spill = Some(store);
        }
        self.spill
            .as_ref()
            .expect("the spill store was just initialized")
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
        let reinspect_matches = self.ensure_spill().kev_reinspect_matches(&arg_str);
        if reinspect_matches {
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

        let target_files = extract_target_files(arguments, workspace_root);
        let looks_failed =
            tool_name == "Bash" && (bash_failed || output_looks_like_failure(&raw_result));
        let is_read_only_bash =
            tool_name == "Bash" && !looks_failed && is_read_only_bash_command(arguments);
        let effective_tool_name = if is_read_only_bash {
            "read_only_bash"
        } else {
            tool_name
        };

        // Record local failure state for Pre-Tool Guard safety valve
        let mut bash_err_type = String::new();
        let mut bash_err_msg = String::new();
        if tool_name == "Bash" {
            if looks_failed {
                self.edited_since_last_failure = false;
                let action = format_proposed_action(tool_name, arguments);
                bash_err_type = detect_error_type(&raw_result);
                bash_err_msg = extract_error_tail(&raw_result, 240);
                self.failed_attempts.push(FailedAttemptPayload {
                    action,
                    error_type: bash_err_type.clone(),
                    error_message: bash_err_msg.clone(),
                    target_files: target_files.clone(),
                });
                if self.failed_attempts.len() > 12 {
                    self.failed_attempts.remove(0);
                }
            } else {
                // Successful Bash run resets strike count!
                self.repeat_strike = 0;
            }
        }

        let est_tokens = estimate_tokens(&raw_result);
        let mut post_tool_advisory: Option<GuardAdvisoryPayload> = None;
        let mut final_output = if est_tokens <= self.config.bypass_tokens {
            // Short-text bypass: keep raw text verbatim and send one Guard v2 state event.
            if looks_failed {
                let err_excerpt = extract_error_excerpt(&raw_result, 900);
                post_tool_advisory = self.post_session_event(
                    "failure",
                    &err_excerpt,
                    &bash_err_type,
                    &bash_err_msg,
                    target_files,
                    "Bash",
                    true,
                );
            } else if matches!(tool_name, "Edit" | "Write") {
                let is_tracked_edit = if tool_name == "Edit" {
                    true
                } else {
                    match (
                        &self.initial_git_diff_hash,
                        compute_git_diff_hash(workspace_root),
                    ) {
                        (Some(init), Some(cur)) => cur != *init,
                        _ => true,
                    }
                };
                if is_tracked_edit {
                    post_tool_advisory =
                        self.post_session_event("edit", "", "", "", target_files, tool_name, false);
                } else {
                    // Untracked scratch file creation (e.g., exp1.py, repro.py) leaves git diff
                    // empty and must not reset exploration_stagnation tracking.
                    post_tool_advisory = self.post_session_event(
                        "read_only",
                        "",
                        "",
                        "",
                        target_files,
                        tool_name,
                        false,
                    );
                }
            } else if matches!(
                effective_tool_name,
                "Read" | "Grep" | "Glob" | "read_only_bash"
            ) {
                post_tool_advisory = self.post_session_event(
                    "read_only",
                    "",
                    "",
                    "",
                    target_files,
                    effective_tool_name,
                    false,
                );
            } else if tool_name == "Bash" {
                post_tool_advisory =
                    self.post_session_event("bash_ok", "", "", "", target_files, "Bash", false);
            } else {
                let summary_text = format!(
                    "{tool_name}: {}",
                    raw_result.lines().take(3).collect::<Vec<_>>().join(" ")
                );
                let _ = self.post_session_event(
                    "observation",
                    &truncate_chars(&summary_text, 240),
                    "",
                    "",
                    Vec::new(),
                    tool_name,
                    false,
                );
            }
            raw_result
        } else {
            let (scrubbed, marker) = scrub_with_active_scope(&raw_result, workspace_root);
            let compressed_res = self.compress_scrubbed_with_blob_pointer(
                effective_tool_name,
                tool_name,
                arguments,
                &scrubbed,
                looks_failed,
                target_files,
                est_tokens,
                eval_events_path,
            );
            match compressed_res {
                Some((compressed, advisory)) => {
                    post_tool_advisory = advisory;
                    compressed
                }
                None => fail_open_cap_result(&scrubbed, &marker),
            }
        };

        if let Some(notice) = soft_nudge {
            final_output.push_str(&notice);
        }
        if let Some(adv) = post_tool_advisory {
            self.apply_post_tool_advisory(&mut final_output, tool_name, &adv, eval_events_path);
        }
        final_output
    }

    fn apply_post_tool_advisory(
        &mut self,
        output: &mut String,
        tool_name: &str,
        advisory: &GuardAdvisoryPayload,
        eval_events_path: Option<&Path>,
    ) {
        if advisory.trigger == "none" || advisory.trigger.is_empty() {
            return;
        }
        let Some(nudge) = advisory
            .recommended_nudge
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return;
        };

        let event_name = match advisory.trigger.as_str() {
            "semantic_error_repeat" => {
                self.telemetry.advisory_semantic_repeats += 1;
                "kev_advisory_semantic_repeat"
            }
            "exploration_stagnation" => {
                self.telemetry.advisory_stagnations += 1;
                "kev_advisory_stagnation"
            }
            _ => return,
        };
        self.telemetry.soft_nudges += 1;
        output.push('\n');
        output.push_str(nudge);

        eval_events::emit(
            eval_events_path,
            json!({
                "event": event_name,
                "tool": tool_name,
                "trigger": advisory.trigger,
                "reason": advisory.reason,
                "consecutive_same_error": advisory.consecutive_same_error,
                "last_error_cosine_sim": advisory.last_error_cosine_sim,
                "last_error_hybrid_sim": advisory.last_error_hybrid_sim,
                "read_only_streak": advisory.read_only_streak,
                "cold_read_streak": advisory.cold_read_streak,
                "edit_count": advisory.edit_count,
            }),
        );
    }

    #[cfg(test)]
    #[allow(
        clippy::too_many_arguments,
        reason = "compression passes effective and raw tool names, error state, targets, token count, workspace root, and telemetry path"
    )]
    fn compress_with_blob_pointer(
        &mut self,
        effective_tool_name: &str,
        tool_name: &str,
        arguments: &Value,
        raw_result: &str,
        is_error: bool,
        target_files: Vec<String>,
        tokens_in: usize,
        eval_events_path: Option<&Path>,
        workspace_root: &Path,
    ) -> Option<(String, Option<GuardAdvisoryPayload>)> {
        let (scrubbed, _marker) = scrub_with_active_scope(raw_result, workspace_root);
        self.compress_scrubbed_with_blob_pointer(
            effective_tool_name,
            tool_name,
            arguments,
            &scrubbed,
            is_error,
            target_files,
            tokens_in,
            eval_events_path,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "compression passes effective and raw tool names, error state, targets, token count, workspace root, and telemetry path"
    )]
    fn compress_scrubbed_with_blob_pointer(
        &mut self,
        effective_tool_name: &str,
        tool_name: &str,
        arguments: &Value,
        scrubbed: &str,
        is_error: bool,
        target_files: Vec<String>,
        tokens_in: usize,
        eval_events_path: Option<&Path>,
    ) -> Option<(String, Option<GuardAdvisoryPayload>)> {
        let raw_result = scrubbed;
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
            tool_name: effective_tool_name.to_string(),
            is_error,
            target_files,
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
        let blob_quoted = quote_spill_path(&blob_path.to_string_lossy());

        let flush_omitted =
            |run: &mut Vec<&LineSpanChunk>,
             out: &mut Vec<String>,
             blob_quoted: &str,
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
                "... [CommandKev omitted lines {start_line}-{end_line} ({n_lines} lines, ~{omitted_tokens} tokens, max_rel={max_rel:.2}; summary: {summary}) -> inspect via `sed -n '{start_line},{peek_end}p' {blob_quoted}` (max 200 lines/call)] ...",
            ));
                run.clear();
            };

        for chunk in &chunks {
            if keep_ids.contains(&chunk.span_id) {
                flush_omitted(&mut omitted_run, &mut out_parts, &blob_quoted, &prob_map);
                out_parts.push(chunk.text.clone());
            } else {
                omitted_run.push(chunk);
            }
        }
        flush_omitted(&mut omitted_run, &mut out_parts, &blob_quoted, &prob_map);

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

        Some((compressed, resp.advisory))
    }

    fn write_blob_file(&mut self, blob_id: &str, raw_result: &str) -> Option<PathBuf> {
        self.ensure_spill().save_kev_blob(blob_id, raw_result)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "session event helper maps directly to /v1/kev/sessions/{id}/events JSON fields"
    )]
    fn post_session_event(
        &self,
        event_type: &str,
        text: &str,
        error_type: &str,
        error_message: &str,
        target_files: Vec<String>,
        tool_name: &str,
        is_error: bool,
    ) -> Option<GuardAdvisoryPayload> {
        let safe_sess: String = self
            .config
            .session_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            .take(120)
            .collect();
        if safe_sess.is_empty() {
            return None;
        }
        let path = format!("/v1/kev/sessions/{safe_sess}/events");
        let max_text_chars = if event_type == "failure" { 900 } else { 400 };
        let payload = SessionEventPayload {
            event_type: event_type.to_string(),
            text: truncate_chars(text, max_text_chars),
            error_type: error_type.to_string(),
            error_message: truncate_chars(error_message, 300),
            target_files,
            tool_name: tool_name.to_string(),
            is_error,
        };
        let resp =
            self.post_json::<SessionEventPayload, SessionEventResponsePayload>(&path, &payload)?;
        resp.advisory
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

fn scrub_with_active_scope(raw_result: &str, workspace_root: &Path) -> (String, String) {
    match crate::sensitive_data::active_for(Some(workspace_root)) {
        Some(context) => (context.scrub_text(raw_result), context.marker().to_string()),
        None => (
            raw_result.to_string(),
            crate::sensitive_data::active_marker(),
        ),
    }
}

fn fail_open_cap_result(raw_result: &str, marker: &str) -> String {
    if raw_result.len() <= KEV_FAIL_OPEN_CAP_BYTES {
        return raw_result.to_string();
    }
    crate::util::HeadTailExcerpt::text_with_marker(
        raw_result,
        KEV_FAIL_OPEN_CAP_BYTES,
        KEV_FAIL_OPEN_HEAD_BYTES,
        "output truncated (kev fail-open)",
        marker,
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

fn extract_error_excerpt(raw: &str, max_chars: usize) -> String {
    if let Some(pos) = raw.rfind("Traceback (most recent call last):") {
        return truncate_chars(&raw[pos..], max_chars);
    }
    let tail: Vec<&str> = raw
        .lines()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(18)
        .collect();
    let joined = tail.into_iter().rev().collect::<Vec<_>>().join("\n");
    truncate_chars(&joined, max_chars)
}

fn is_read_only_bash_command(arguments: &Value) -> bool {
    let Some(raw_cmd) = arguments.get("command").and_then(Value::as_str) else {
        return false;
    };
    let mut cmd = raw_cmd.trim();
    if cmd.is_empty() {
        return false;
    }
    // Strip leading `cd <dir> && ` wrapper
    if let Some(rest) = cmd.strip_prefix("cd ")
        && let Some((_, after)) = rest.split_once("&&")
    {
        cmd = after.trim();
    }
    let lower = cmd
        .to_ascii_lowercase()
        .replace("2>/dev/null", "")
        .replace("1>/dev/null", "")
        .replace("&>/dev/null", "")
        .replace(">/dev/null", "")
        .replace("2>&1", "");
    for mutating in [
        ">",
        "tee ",
        "sed -i",
        "rm ",
        "mv ",
        "cp ",
        "mkdir ",
        "touch ",
        "chmod ",
        "git commit",
        "git checkout",
        "git reset",
        "git apply",
        "git stash",
        "patch ",
        "pip ",
        "pytest",
        "python",
        "cargo ",
        "npm ",
        "yarn ",
        "make ",
        "go test",
        "runtests.py",
    ] {
        if lower.contains(mutating) {
            return false;
        }
    }
    let lower_trimmed = lower.trim();
    if lower_trimmed.starts_with("git ") {
        let sub = lower_trimmed.split_whitespace().nth(1).unwrap_or("");
        return matches!(
            sub,
            "status" | "diff" | "log" | "show" | "branch" | "grep" | "rev-parse"
        );
    }
    let first = lower_trimmed.split_whitespace().next().unwrap_or("");
    matches!(
        first,
        "cat"
            | "head"
            | "tail"
            | "sed"
            | "awk"
            | "nl"
            | "wc"
            | "ls"
            | "ll"
            | "pwd"
            | "find"
            | "fd"
            | "rg"
            | "grep"
            | "egrep"
            | "fgrep"
            | "ag"
            | "tree"
            | "file"
            | "stat"
            | "which"
            | "whereis"
    )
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
    git_diff_hash_from_output(&out)
}

fn git_diff_hash_from_output(out: &crate::bounded_process::BoundedProcessOutput) -> Option<String> {
    if !out.success() || out.stdout_dropped_bytes > 0 {
        return None;
    }
    let mut hasher = Sha256::new();
    hasher.update(&out.stdout);
    Some(format!("{:x}", hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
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
        let blob_path = blob_path_from_guidance(&compressed);
        assert!(blob_path.is_file(), "{}", blob_path.display());
        assert!(
            blob_path.starts_with(tmp.path().join("blobs/s")),
            "{}",
            blob_path.display()
        );
        assert!(
            blob_path
                .components()
                .any(|component| component.as_os_str() == "kev"),
            "{}",
            blob_path.display()
        );
        assert_eq!(
            blob_path.file_name().and_then(|name| name.to_str()),
            Some("blob_01.log")
        );
        let saved = fs::read_to_string(&blob_path).expect("read blob");
        assert_eq!(saved, raw);
        let saved_lines: Vec<&str> = saved.lines().collect();
        assert_eq!(saved_lines[120], "Traceback (most recent call last):");
    }

    fn blob_path_from_guidance(compressed: &str) -> PathBuf {
        let marker = "sed -n '";
        let start = compressed.find(marker).expect("blob guidance") + marker.len();
        let after_range = &compressed[start..];
        let range_end = after_range.find("p' ").expect("range end") + 3;
        let rest = &after_range[range_end..];
        let end = rest.find('`').expect("guidance end");
        PathBuf::from(rest[..end].trim())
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

    #[test]
    fn fail_open_cap_keeps_head_and_tail_with_line_marker() {
        let big: String = (1..=4_000)
            .map(|n| format!("fail-open line {n}\n"))
            .collect();
        assert!(big.len() > KEV_FAIL_OPEN_CAP_BYTES);
        let out = fail_open_cap_result(&big, &crate::sensitive_data::active_marker());
        assert!(out.contains("kev fail-open"), "{out}");
        assert!(out.contains("omitted lines"), "{out}");
        assert!(out.starts_with("fail-open line 1\n"), "{out}");
        assert!(out.ends_with("fail-open line 4000\n"), "{out}");
    }

    #[test]
    fn post_tool_advisory_appends_single_line_nudge_and_emits_telemetry() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let events_path = tmp.path().join("events.jsonl");
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind advisory mock");
        let addr = listener.local_addr().expect("addr");
        let _srv = thread::spawn(move || {
            for stream in listener.incoming().flatten().take(4) {
                let mut s = stream;
                let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = vec![0u8; 65536];
                let n = s.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let req_text = String::from_utf8_lossy(&buf[..n]);
                let first_line = req_text.lines().next().unwrap_or("");
                let body = if first_line.contains("/events") {
                    let trigger = if req_text.contains("\"failure\"") {
                        "semantic_error_repeat"
                    } else {
                        "exploration_stagnation"
                    };
                    let nudge = if trigger == "semantic_error_repeat" {
                        "[Kev Advisory] Same error pattern repeated 3x (sim=0.92). Switch strategy."
                    } else {
                        "[Kev Advisory] 14 consecutive read-only turns with 0 source edits. Edit a file now."
                    };
                    json!({
                        "session_id": "test-adv",
                        "turn_count": 3,
                        "failed_attempt_count": 3,
                        "drift_score": 0.01,
                        "backend_used": "mlx",
                        "advisory": {
                            "trigger": trigger,
                            "reason": "test_trigger",
                            "consecutive_same_error": 3,
                            "last_error_cosine_sim": 0.98,
                            "last_error_hybrid_sim": 0.92,
                            "read_only_streak": 14,
                            "cold_read_streak": 0,
                            "edit_count": 0,
                            "recommended_nudge": nudge,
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

        let cfg = KevConfig {
            enabled: true,
            base_url: format!("http://{addr}"),
            session_id: "test-adv".to_string(),
            budget_tokens: 800,
            bypass_tokens: 900,
            timeout_ms: 500,
            blob_root: tmp.path().join("blobs"),
        };
        let mut gate = KevGate::with_config(cfg, "Fix bug", tmp.path());

        let out_err = gate.after_tool_result(
            "Bash",
            &json!({"command": "pytest tests/test_a.py"}),
            "Traceback (most recent call last):\nAssertionError: bad".to_string(),
            true,
            None,
            tmp.path(),
            Some(&events_path),
        );
        assert!(out_err.ends_with(
            "[Kev Advisory] Same error pattern repeated 3x (sim=0.92). Switch strategy."
        ));
        assert_eq!(gate.telemetry.advisory_semantic_repeats, 1);

        let out_read = gate.after_tool_result(
            "Read",
            &json!({"path": "src/a.py"}),
            "1: def f(): pass".to_string(),
            false,
            None,
            tmp.path(),
            Some(&events_path),
        );
        assert!(out_read.ends_with(
            "[Kev Advisory] 14 consecutive read-only turns with 0 source edits. Edit a file now."
        ));
        assert_eq!(gate.telemetry.advisory_stagnations, 1);

        let emitted = fs::read_to_string(&events_path).expect("read events");
        assert!(emitted.contains("kev_advisory_semantic_repeat"));
        assert!(emitted.contains("kev_advisory_stagnation"));
    }

    #[test]
    fn read_only_bash_detection_distinguishes_inspection_from_tests() {
        assert!(is_read_only_bash_command(&json!({"command": "git diff"})));
        assert!(is_read_only_bash_command(
            &json!({"command": "cd /testbed && sed -n '1,50p' foo.py"})
        ));
        assert!(is_read_only_bash_command(
            &json!({"command": "cd /testbed && git log -1 && git branch -a 2>/dev/null | head"})
        ));
        assert!(is_read_only_bash_command(
            &json!({"command": "cd /testbed && ls tests/ 2>&1 | head -20"})
        ));
        assert!(is_read_only_bash_command(
            &json!({"command": "rg -n foo src/"})
        ));
        assert!(!is_read_only_bash_command(
            &json!({"command": "cat foo > bar.py"})
        ));
        assert!(!is_read_only_bash_command(
            &json!({"command": "pytest tests/"})
        ));
        assert!(!is_read_only_bash_command(
            &json!({"command": "python repro.py"})
        ));
        assert!(!is_read_only_bash_command(
            &json!({"command": "sed -i 's/a/b/' foo.py"})
        ));
    }

    fn issue1416_kev_root(name: &str) -> tempfile::TempDir {
        let base = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/issue1416-kev-tests")
            .join(name);
        fs::create_dir_all(&base).unwrap();
        tempfile::tempdir_in(base).unwrap()
    }

    struct ScopeReset;

    impl Drop for ScopeReset {
        fn drop(&mut self) {
            crate::sensitive_data::reset_scopes_for_tests();
        }
    }

    #[test]
    fn issue1416_kev_blob_is_scrubbed_and_line_aligned_without_a_server() {
        let temp = issue1416_kev_root("scrub");
        let workspace = temp.path().join("ws");
        fs::create_dir_all(&workspace).unwrap();
        let workspace = workspace.canonicalize().unwrap();
        let secret = "SYNTHETIC_KEV_SECRET_LINE_ONE\nSYNTHETIC_KEV_SECRET_LINE_TWO";
        let mut lines = Vec::new();
        for index in 1..=120 {
            if index == 60 {
                lines.push(secret.to_string());
            } else {
                lines.push(format!(
                    "source line {index:03} with enough padding text for chunks"
                ));
            }
        }
        let raw = lines.join("\n");
        let expected = raw.replace(secret, crate::sensitive_data::REDACTED);
        assert_ne!(expected, raw);
        assert!(!expected.contains("SYNTHETIC_KEV_SECRET"));

        let _reset = ScopeReset;
        crate::sensitive_data::reset_scopes_for_tests();
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog
            .register_credential("SYNTHETIC_API_KEY", secret)
            .unwrap();
        crate::sensitive_data::install_scope(catalog, Some(&workspace), None);

        let store_root = temp.path().join("spill");
        let store = crate::tools::output_spill::SpillStore::with_root(
            &store_root,
            "sess-kev",
            false,
            SystemTime::now(),
            None,
        );
        let cfg = KevConfig {
            enabled: false,
            base_url: "http://127.0.0.1:9".to_string(),
            session_id: "sess-kev".to_string(),
            budget_tokens: 1200,
            bypass_tokens: 200,
            timeout_ms: 500,
            blob_root: temp.path().join("blobs"),
        };
        let mut gate = KevGate::with_config(cfg, "Fix bug", &workspace);
        gate.set_spill_handle(store.handle());
        let result = gate.compress_with_blob_pointer(
            "Read",
            "Read",
            &json!({"path": "src/big.py"}),
            &raw,
            false,
            Vec::new(),
            estimate_tokens(&raw),
            None,
            &workspace,
        );
        assert!(result.is_none(), "no client means fail-open after saving");
        let kev_dir = store.kev_dir().expect("kev dir");
        let saved_path = kev_dir.join("blob_01.log");
        assert!(saved_path.is_file(), "{}", saved_path.display());
        let saved = fs::read_to_string(&saved_path).unwrap();
        assert_eq!(saved, expected);
        assert!(!saved.contains("SYNTHETIC_KEV_SECRET"));
        assert!(saved.contains(crate::sensitive_data::REDACTED));
        let chunks = split_into_line_chunks(&saved, "Read");
        assert!(chunks.len() > 2, "chunks: {}", chunks.len());
        assert_eq!(chunks.first().unwrap().start_line, 1);
        assert_eq!(chunks.last().unwrap().end_line, saved.lines().count());
    }

    #[test]
    fn issue1416_kev_reinspect_detects_kev_dir_only_and_keeps_fields() {
        let temp = issue1416_kev_root("reinspect");
        let workspace = temp.path().join("ws");
        fs::create_dir_all(&workspace).unwrap();
        let workspace = workspace.canonicalize().unwrap();
        let events = temp.path().join("events.jsonl");
        let store_root = temp.path().join("spill");
        let store = crate::tools::output_spill::SpillStore::with_root(
            &store_root,
            "sess-reinspect",
            false,
            SystemTime::now(),
            None,
        );
        let crate::tools::output_spill::SpillSave::Saved(bash_saved) =
            store.save_bash(crate::tools::output_spill::StreamKind::Stdout, "bash\n")
        else {
            panic!("save bash");
        };
        let kev_file = store.save_kev_blob("blob_01", "kev\n").unwrap();
        let cfg = KevConfig {
            enabled: true,
            base_url: "http://127.0.0.1:9".to_string(),
            session_id: "sess-reinspect".to_string(),
            budget_tokens: 1200,
            bypass_tokens: 1400,
            timeout_ms: 500,
            blob_root: temp.path().join("blobs"),
        };
        let mut gate = KevGate::with_config(cfg, "Fix bug", &workspace);
        assert!(
            gate.is_enabled(),
            "gate must be enabled for reinspect detection"
        );
        gate.set_spill_handle(store.handle());

        let bash_decision = gate.before_tool_call(
            "Bash",
            &json!({"command": format!("cat {}", bash_saved.path.display())}),
            &workspace,
            Some(&events),
        );
        assert_eq!(bash_decision, KevGuardDecision::Allow);
        let emitted = fs::read_to_string(&events).unwrap_or_default();
        assert!(
            !emitted.contains("kev_blob_reinspect"),
            "bash path must not count as kev reinspect: {emitted}"
        );

        let kev_display = format!("cat {}", kev_file.display());
        let canonical_kev =
            store.allowed_read_dirs()[1].join(kev_file.file_name().expect("blob name"));
        let kev_canonical = format!("cat {}", canonical_kev.display());
        for command in [&kev_display, &kev_canonical] {
            let decision = gate.before_tool_call(
                "Bash",
                &json!({"command": command}),
                &workspace,
                Some(&events),
            );
            assert_eq!(decision, KevGuardDecision::Allow);
        }
        let emitted: Vec<Value> = fs::read_to_string(&events)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let reinspects: Vec<&Value> = emitted
            .iter()
            .filter(|event| event["event"] == "kev_blob_reinspect")
            .collect();
        assert_eq!(reinspects.len(), 2, "{emitted:?}");
        for (index, event) in reinspects.iter().enumerate() {
            assert_eq!(event["tool"], "Bash");
            assert_eq!(event["session_id"], "sess-reinspect");
            assert_eq!(event["reinspect_count"], index + 1);
            assert!(event.get("reason").is_none(), "{event}");
        }
    }

    #[test]
    fn issue1416_kev_mock_compression_keeps_scrubbed_blob_line_numbers() {
        let temp = issue1416_kev_root("mock-compress");
        let workspace = temp.path().join("ws");
        fs::create_dir_all(&workspace).unwrap();
        let workspace = workspace.canonicalize().unwrap();
        let secret = "SYNTHETIC_KEV_SECRET_LINE_ONE\nSYNTHETIC_KEV_SECRET_LINE_TWO";
        let mut raw_lines = Vec::new();
        for index in 1..=5 {
            raw_lines.push(format!(
                "tests/test_ok.py::test_pass_{index:03} PASSED in 0.01s"
            ));
        }
        raw_lines.push(secret.to_string());
        raw_lines.push("UNIQUE_AFTER_SECRET_LINE_MARKER".to_string());
        for index in 6..=115 {
            raw_lines.push(format!(
                "tests/test_ok.py::test_pass_{index:03} PASSED in 0.01s"
            ));
        }
        raw_lines.push("Traceback (most recent call last):".to_string());
        raw_lines.push("  File \"src/calc.py\", line 42, in divide".to_string());
        raw_lines.push("AssertionError: expected 0 got None".to_string());
        raw_lines.push("FAILED tests/test_calc.py::test_divide".to_string());
        for index in 1..=149 {
            raw_lines.push(format!(
                "DeprecationWarning: legacy option #{index} is deprecated"
            ));
        }
        raw_lines.push("UNIQUE_SECOND_OMITTED_MARKER".to_string());
        let raw = raw_lines.join("\n");
        let expected = raw.replace(secret, crate::sensitive_data::REDACTED);
        assert!(!expected.contains("SYNTHETIC_KEV_SECRET"));
        assert_ne!(expected, raw);

        let _reset = ScopeReset;
        crate::sensitive_data::reset_scopes_for_tests();
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog
            .register_credential("SYNTHETIC_API_KEY", secret)
            .unwrap();
        crate::sensitive_data::install_scope(catalog, Some(&workspace), None);

        let (base_url, _srv) = spawn_mock_kev_server(false, 0);
        let cfg = KevConfig {
            enabled: true,
            base_url,
            session_id: "sess-issue1416-mock".to_string(),
            budget_tokens: 1200,
            bypass_tokens: 200,
            timeout_ms: 500,
            blob_root: temp.path().join("blobs"),
        };
        let mut gate = KevGate::with_config(cfg, "Fix bug", &workspace);
        let compressed = gate.after_tool_result(
            "Read",
            &json!({"path": "src/big.py"}),
            raw.clone(),
            false,
            None,
            &workspace,
            None,
        );
        assert!(!compressed.contains("SYNTHETIC_KEV_SECRET"), "{compressed}");
        assert!(compressed.contains("Traceback (most recent call last):"));
        assert!(compressed.contains("FAILED tests/test_calc.py::test_divide"));

        let blob_path = blob_path_from_guidance(&compressed);
        assert!(blob_path.is_file(), "{}", blob_path.display());
        let saved = fs::read_to_string(&blob_path).expect("read blob");
        assert_eq!(saved, expected);
        assert!(!saved.contains("SYNTHETIC_KEV_SECRET"));
        assert!(saved.contains(crate::sensitive_data::REDACTED));
        let scrubbed_lines: Vec<&str> = expected.lines().collect();
        let blob_lines: Vec<&str> = saved.lines().collect();
        assert_eq!(scrubbed_lines, blob_lines);
        let redacted_line = scrubbed_lines
            .iter()
            .position(|line| *line == crate::sensitive_data::REDACTED)
            .expect("redacted line")
            + 1;
        let unique_line = scrubbed_lines
            .iter()
            .position(|line| *line == "UNIQUE_AFTER_SECRET_LINE_MARKER")
            .expect("unique marker after secret")
            + 1;
        let second_unique_line = scrubbed_lines
            .iter()
            .position(|line| *line == "UNIQUE_SECOND_OMITTED_MARKER")
            .expect("second unique marker")
            + 1;
        assert!(unique_line > redacted_line);
        assert!(second_unique_line > redacted_line);

        let first_pointer = compressed
            .find("CommandKev omitted lines ")
            .expect("first omitted pointer");
        let protected_at = compressed
            .find("Traceback (most recent call last):")
            .expect("protected line");
        let last_pointer = compressed
            .rfind("CommandKev omitted lines ")
            .expect("second omitted pointer");
        assert!(
            first_pointer < protected_at && protected_at < last_pointer,
            "expected omitted section, protected section, then a second omitted section: {compressed}"
        );

        let mut expected_line = 1usize;
        let mut pointer_ranges = Vec::new();
        for line in compressed.lines() {
            if let Some(segment) = line.strip_prefix("... [CommandKev omitted lines ") {
                let range_token = segment.split_whitespace().next().expect("omitted range");
                let (start, end) = range_token.split_once('-').expect("range separator");
                let start: usize = start.parse().expect("start line");
                let end: usize = end.parse().expect("end line");
                assert_eq!(
                    start, expected_line,
                    "omitted range must start at the next blob line: {line}"
                );
                let after = segment
                    .split_once("sed -n '")
                    .unwrap_or_else(|| panic!("no sed range in {segment}"))
                    .1;
                let (sed_range, rest) = after.split_once("p' ").expect("sed range end");
                let (sed_start, sed_end) = sed_range.split_once(',').expect("sed range");
                let sed_start: usize = sed_start.parse().unwrap();
                let sed_end: usize = sed_end.parse().unwrap();
                assert_eq!(sed_start, start);
                assert_eq!(sed_end, end.min(start + 199));
                let path_token = rest.split('`').next().expect("pointer end").trim();
                assert_eq!(PathBuf::from(path_token), blob_path);
                pointer_ranges.push((start, end));
                expected_line = end + 1;
            } else {
                assert!(
                    expected_line <= blob_lines.len(),
                    "kept line past the blob: {line}"
                );
                assert_eq!(
                    line,
                    blob_lines[expected_line - 1],
                    "kept line must match blob line {expected_line}"
                );
                expected_line += 1;
            }
        }
        assert_eq!(
            expected_line - 1,
            blob_lines.len(),
            "compressed lines and pointers must cover every blob line: {compressed}"
        );
        assert!(
            pointer_ranges.len() >= 2,
            "expected at least two omitted sections: {compressed}"
        );
        assert_eq!(
            blob_lines[unique_line - 1],
            "UNIQUE_AFTER_SECRET_LINE_MARKER"
        );
        assert_eq!(
            blob_lines[second_unique_line - 1],
            "UNIQUE_SECOND_OMITTED_MARKER"
        );
        let (second_start, second_end) = pointer_ranges
            .iter()
            .copied()
            .find(|(start, _)| *start > redacted_line)
            .expect("an omitted section after the secret");
        assert!(
            second_start <= second_unique_line && second_unique_line <= second_end,
            "second omitted section {second_start}-{second_end} must cover line {second_unique_line}"
        );
        assert!(
            second_start > unique_line,
            "second omitted section must follow the first post-secret marker"
        );
        assert!(
            pointer_ranges
                .iter()
                .any(|(start, end)| *start <= unique_line && unique_line <= *end),
            "the first post-secret marker must fall in an omitted range: {pointer_ranges:?}"
        );
    }

    fn diff_output(
        stdout: &[u8],
        stdout_dropped_bytes: u64,
    ) -> crate::bounded_process::BoundedProcessOutput {
        let status = Command::new("sh").arg("-c").arg("exit 0").status().unwrap();
        crate::bounded_process::BoundedProcessOutput {
            kind: crate::bounded_process::BoundedProcessOutcomeKind::Exited,
            status: Some(status),
            stdout: stdout.to_vec(),
            stderr: Vec::new(),
            elapsed: Duration::ZERO,
            stdout_dropped_bytes,
            stderr_dropped_bytes: 0,
            stdout_seam: None,
            stderr_seam: None,
        }
    }

    #[test]
    fn git_diff_hash_is_none_when_stdout_dropped_bytes() {
        let complete = diff_output(b"diff --git a/x b/x\n", 0);
        let hash = git_diff_hash_from_output(&complete).expect("hash for complete output");
        let mut expected = Sha256::new();
        expected.update(b"diff --git a/x b/x\n");
        assert_eq!(hash, format!("{:x}", expected.finalize()));

        let dropped = diff_output(b"diff --git a/x b/x\n", 1);
        assert!(git_diff_hash_from_output(&dropped).is_none());
    }
}
