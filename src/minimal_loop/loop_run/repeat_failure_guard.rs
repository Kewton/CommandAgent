//! Issue #1419: harness-side guard for a command that keeps failing without
//! any change in between.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::json;

use crate::config::Config;
use crate::eval_events;
use crate::state::{ConversationMessage, SessionSnapshot, ToolCall};

mod normalize;

#[cfg(test)]
mod tests;

pub(super) const DISABLE_ENV: &str = "COMMANDAGENT_REPEAT_FAILURE_GUARD";

const MAX_HISTORY: usize = 6;
const BLOCK_STRIKE: usize = 2;
const REPEAT_ERROR_THRESHOLD: usize = 3;

pub(super) const NOTICE_MESSAGE: &str = "[CommandAgent Guard Notice] The same command failed before and nothing has changed since (no edit, no workspace change, no successful command). Before retrying the same command, inspect root cause lines or modify code hypothesis.";

pub(super) const BLOCK_MESSAGE: &str = "[CommandAgent Guard BLOCKED] The same command failed before and nothing has changed since. Execution skipped to save time budget. You MUST either (1) inspect the failing output or source files or (2) apply a concrete code edit before re-running it.";

#[derive(Clone, PartialEq, Eq)]
pub(super) struct ErrorSignature(String);

impl fmt::Debug for ErrorSignature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ErrorSignature {{ chars: {} }}", self.0.chars().count())
    }
}

struct FailureEntry {
    key: normalize::CommandKey,
    signature: Option<ErrorSignature>,
    snapshot: Option<BTreeMap<String, String>>,
    turn: usize,
    strike: usize,
}

struct PendingNotice {
    index: usize,
    strike: usize,
}

struct CurrentBash {
    key: Option<normalize::CommandKey>,
    command: String,
    turn: usize,
    substituted: bool,
    pending_notice: Option<PendingNotice>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Success,
    CommandFailed,
    Other,
}

pub(super) struct RepeatFailureGuard {
    root: PathBuf,
    events_path: Option<PathBuf>,
    history: Vec<FailureEntry>,
    signature: Option<ErrorSignature>,
    signature_count: usize,
    current: Option<CurrentBash>,
    notice_turn: Option<usize>,
}

pub(super) fn disabled_by(value: Option<&str>) -> bool {
    value.is_some_and(|value| value.trim().eq_ignore_ascii_case("off"))
}

pub(super) fn enabled_from_env(kev_enabled: bool) -> bool {
    !kev_enabled && !disabled_by(std::env::var(DISABLE_ENV).ok().as_deref())
}

pub(super) fn push_blocked(session: &mut SessionSnapshot, call: &ToolCall, message: &str) {
    session.messages.push(ConversationMessage::tool_result(
        call.name.clone(),
        Some(call.id.clone()),
        message.to_string(),
    ));
}

impl RepeatFailureGuard {
    pub(super) fn start(config: &Config) -> Self {
        Self::with_paths(&config.workspace_root, config.eval_events_path.as_deref())
    }

    fn with_paths(root: &Path, events_path: Option<&Path>) -> Self {
        Self {
            root: root.to_path_buf(),
            events_path: events_path.map(Path::to_path_buf),
            history: Vec::new(),
            signature: None,
            signature_count: 0,
            current: None,
            notice_turn: None,
        }
    }

    pub(super) fn reset(&mut self) {
        self.history.clear();
        self.signature = None;
        self.signature_count = 0;
        self.notice_turn = None;
    }

    pub(super) fn before(
        &mut self,
        enabled: bool,
        call: &ToolCall,
        substituted: bool,
        turn: usize,
    ) -> Option<&'static str> {
        self.current = None;
        if !enabled || call.name != "Bash" {
            return None;
        }
        let command = super::recovered_bash_command(&call.name, &call.arguments)?;
        if substituted {
            self.current = Some(CurrentBash {
                key: None,
                command,
                turn,
                substituted: true,
                pending_notice: None,
            });
            return None;
        }
        let key = normalize::command_key(&command, &self.root);
        let mut pending_notice = None;
        if let Some(index) = self.history.iter().position(|entry| entry.key == key) {
            let current_snapshot = super::workspace_progress::workspace_fingerprint(&self.root);
            if snapshot_reset(&self.history[index].snapshot, &current_snapshot) {
                self.reset();
            } else {
                let strike = self.history[index].strike.saturating_add(1);
                if strike >= BLOCK_STRIKE {
                    self.history[index].strike = strike;
                    self.emit_guard("blocked", strike);
                    return Some(BLOCK_MESSAGE);
                }
                pending_notice = Some(PendingNotice { index, strike });
            }
        }
        self.current = Some(CurrentBash {
            key: Some(key),
            command,
            turn,
            substituted: false,
            pending_notice,
        });
        None
    }

    pub(super) fn after(
        &mut self,
        enabled: bool,
        call: &ToolCall,
        result: String,
        advisory: &mut super::stagnation_advisory::StagnationAdvisory,
    ) -> String {
        if !enabled {
            return result;
        }
        if call.name != "Bash" {
            for entry in &mut self.history {
                entry.strike = entry.strike.saturating_sub(1);
            }
            return result;
        }
        let Some(current) = self.current.take() else {
            return result;
        };
        if !super::post_edit_wrap_up::is_executed_outcome(&result) {
            return result;
        }
        let first_line = result.lines().next().unwrap_or_default();
        let outcome = match first_line
            .strip_prefix("outcome: ")
            .or_else(|| first_line.strip_prefix("combined_outcome: "))
            .unwrap_or_default()
        {
            "Success" => Outcome::Success,
            "CommandFailed" => Outcome::CommandFailed,
            _ => Outcome::Other,
        };
        if current.substituted {
            if outcome == Outcome::Success {
                self.reset();
            }
            return result;
        }
        let signature = (outcome == Outcome::CommandFailed)
            .then(|| error_signature(&result))
            .flatten();
        let mut result = result;
        let mut notice_appended = false;
        if let Some(pending) = current.pending_notice.as_ref() {
            let applied = match self.history.get_mut(pending.index) {
                Some(entry) => {
                    entry.strike = pending.strike;
                    true
                }
                None => false,
            };
            if applied {
                self.notice_turn = Some(current.turn);
                self.emit_guard("notice", pending.strike);
                result.push('\n');
                result.push_str(NOTICE_MESSAGE);
                notice_appended = true;
            }
        }
        match outcome {
            Outcome::Success => {
                self.reset();
                result
            }
            Outcome::CommandFailed => {
                self.record_failure(current, signature, result, notice_appended, advisory)
            }
            Outcome::Other => result,
        }
    }

    fn emit_guard(&self, stage: &str, strike: usize) {
        eval_events::emit(
            self.events_path.as_deref(),
            json!({
                "event": "repeat_failure_guard",
                "stage": stage,
                "strike": strike,
                "history_len": self.history.len(),
                "reason": "same_command",
            }),
        );
    }

    fn record_failure(
        &mut self,
        current: CurrentBash,
        signature: Option<ErrorSignature>,
        mut result: String,
        notice_appended: bool,
        advisory: &mut super::stagnation_advisory::StagnationAdvisory,
    ) -> String {
        let Some(key) = current.key else {
            return result;
        };
        let current_snapshot = super::workspace_progress::workspace_fingerprint(&self.root);
        if !self.history.is_empty() {
            let recorded = self.history.last().and_then(|entry| entry.snapshot.clone());
            if snapshot_reset(&recorded, &current_snapshot) {
                self.reset();
            }
        }
        if current_snapshot.is_none()
            && crate::tools::bash_write_guard::verifier_mutation::find(&current.command, true)
                .is_some()
        {
            self.reset();
        }
        if let Some(index) = self.history.iter().position(|entry| entry.key == key) {
            let entry = &mut self.history[index];
            entry.snapshot = current_snapshot;
            entry.turn = current.turn;
            entry.signature = signature.clone();
        } else {
            if self.history.len() >= MAX_HISTORY {
                self.history.remove(0);
            }
            self.history.push(FailureEntry {
                key,
                signature: signature.clone(),
                snapshot: current_snapshot,
                turn: current.turn,
                strike: 0,
            });
        }
        match &signature {
            Some(signature) => {
                if self.signature.as_ref() == Some(signature) {
                    self.signature_count = self.signature_count.saturating_add(1);
                } else {
                    self.signature = Some(signature.clone());
                    self.signature_count = 1;
                }
            }
            None => {
                self.signature = None;
                self.signature_count = 0;
            }
        }
        if self.signature_count >= REPEAT_ERROR_THRESHOLD {
            let same_turn_notice = notice_appended || self.notice_turn == Some(current.turn);
            if same_turn_notice {
                advisory.advisory_cooldown(true);
            } else if advisory.advisory_cooldown(false) {
                let count = self.signature_count;
                eval_events::emit(
                    self.events_path.as_deref(),
                    json!({
                        "event": "repeat_error_advisory",
                        "count": count,
                    }),
                );
                advisory.advisory_cooldown(true);
                result.push('\n');
                result.push_str(&advisory_message(count));
            }
        }
        result
    }
}

fn advisory_message(count: usize) -> String {
    format!(
        "[CommandAgent Advisory] Same error pattern repeated {count}x. Your current hypothesis \
         is not resolving the root cause. Pause patching and inspect the failing call site or \
         switch strategy."
    )
}

fn snapshot_reset(
    recorded: &Option<BTreeMap<String, String>>,
    current: &Option<BTreeMap<String, String>>,
) -> bool {
    match (recorded, current) {
        (Some(recorded), Some(current)) => recorded != current,
        (Some(_), None) | (None, Some(_)) => true,
        (None, None) => false,
    }
}

struct ParsedOutput {
    summaries: Vec<String>,
    stdout_sections: Vec<Vec<String>>,
    stderr_sections: Vec<Vec<String>>,
}

fn parse_output(formatted: &str) -> ParsedOutput {
    let mut parsed = ParsedOutput {
        summaries: Vec::new(),
        stdout_sections: Vec::new(),
        stderr_sections: Vec::new(),
    };
    let mut current: Option<(bool, Vec<String>)> = None;
    let flush = |current: &mut Option<(bool, Vec<String>)>, parsed: &mut ParsedOutput| {
        if let Some((is_stderr, lines)) = current.take() {
            if is_stderr {
                parsed.stderr_sections.push(lines);
            } else {
                parsed.stdout_sections.push(lines);
            }
        }
    };
    for line in formatted.lines() {
        if line == "stdout:" {
            flush(&mut current, &mut parsed);
            current = Some((false, Vec::new()));
            continue;
        }
        if line == "stderr:" {
            flush(&mut current, &mut parsed);
            current = Some((true, Vec::new()));
            continue;
        }
        if line.starts_with("segment ") || line.starts_with("combined_outcome:") {
            flush(&mut current, &mut parsed);
            continue;
        }
        if let Some((_, lines)) = &mut current {
            lines.push(line.to_string());
        } else if let Some(summary) = line.strip_prefix("summary: ") {
            parsed.summaries.push(summary.to_string());
        }
    }
    flush(&mut current, &mut parsed);
    parsed
}

fn error_signature(formatted: &str) -> Option<ErrorSignature> {
    let parsed = parse_output(formatted);
    let candidate = diagnostic_line(&parsed)
        .or_else(|| summary_line(&parsed))
        .or_else(|| last_meaningful_line(&parsed.stderr_sections))
        .or_else(|| last_meaningful_line(&parsed.stdout_sections))?;
    let normalized = normalize_signature_line(&candidate);
    if normalized
        .chars()
        .filter(|ch| ch.is_ascii_alphabetic())
        .count()
        < 8
    {
        return None;
    }
    Some(ErrorSignature(normalized))
}

fn diagnostic_line(parsed: &ParsedOutput) -> Option<String> {
    for sections in [&parsed.stderr_sections, &parsed.stdout_sections] {
        for section in sections {
            for (index, line) in section.iter().enumerate() {
                if is_summary_line(line) || !is_diagnostic_line(line) {
                    continue;
                }
                if line.contains("Traceback")
                    && let Some(last) = section[index + 1..]
                        .iter()
                        .rev()
                        .find(|line| !line.trim().is_empty() && !is_summary_line(line))
                {
                    return Some(last.trim().to_string());
                }
                return Some(line.trim().to_string());
            }
        }
    }
    None
}

fn is_diagnostic_line(line: &str) -> bool {
    line.contains("error[E")
        || line.contains("error:")
        || line.contains("Error:")
        || line.contains("AssertionError")
        || line.contains("Traceback")
        || line.trim_start().starts_with("FAILED ")
        || line.starts_with("E   ")
        || line.contains("panicked at")
}

fn summary_line(parsed: &ParsedOutput) -> Option<String> {
    parsed
        .summaries
        .iter()
        .find(|line| !line.trim().is_empty() && !is_summary_line(line))
        .map(|line| line.trim().to_string())
}

fn last_meaningful_line(sections: &[Vec<String>]) -> Option<String> {
    sections
        .iter()
        .rev()
        .flat_map(|section| section.iter().rev())
        .find(|line| !line.trim().is_empty() && !is_summary_line(line))
        .map(|line| line.trim().to_string())
}

fn is_summary_line(line: &str) -> bool {
    static BANNER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^=+ .* =+$").unwrap());
    let trimmed = line.trim();
    trimmed == "FAILED"
        || trimmed.starts_with("test result: ")
        || trimmed.starts_with("error: test failed")
        || trimmed.contains("command did not succeed")
        || BANNER.is_match(trimmed)
}

fn normalize_signature_line(line: &str) -> String {
    static ISO_TIME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?Z?").unwrap()
    });
    static HMS_TIME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\b\d{1,2}:\d{2}:\d{2}(?:\.\d+)?\b").unwrap());
    static WINDOWS_PATH: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[A-Za-z]:\\[^\s]+").unwrap());
    static SLASH_PATH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"[A-Za-z0-9_.~+\-]*/[A-Za-z0-9_.~+@/\-]+(?:::[A-Za-z0-9_:]+)?").unwrap()
    });
    static FILE_PATH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"\b[A-Za-z0-9_\-]+(?:\.[A-Za-z0-9_\-]+)*\.(?:rs|py|js|jsx|ts|tsx|json|toml|ya?ml|md|txt|sh|c|h|cc|cpp|java|go|rb|php|html|css|lock|log|out)\b(?:::[A-Za-z0-9_:]+)?",
        )
        .unwrap()
    });
    static HEX_0X: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"0x[0-9a-fA-F_]+").unwrap());
    static HEX_RUN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b[0-9a-fA-F]{8,}\b").unwrap());
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+(?:\.\d+)?").unwrap());
    let mut normalized = line.trim().to_string();
    for pattern in [
        &*ISO_TIME,
        &*HMS_TIME,
        &*WINDOWS_PATH,
        &*SLASH_PATH,
        &*FILE_PATH,
        &*HEX_0X,
        &*HEX_RUN,
        &*NUMBER,
    ] {
        normalized = pattern.replace_all(&normalized, "#").into_owned();
    }
    normalized
}
