//! Issue #1123: the `once_fresh` completion obligation review.
//!
//! This leaf owns the isolated fresh review turn. The host assembles the only
//! message a fresh [`SessionSnapshot::new()`] ever holds, sends the same model
//! exactly one provider call, runs at most a few `Read` checks the reply asked
//! for, and returns a bounded, scrubbed advisory to the main session. The fresh
//! request never sees the implementation conversation, and nothing this module
//! reads is written to an eval event: the advisory goes back through the
//! existing pending-feedback slot, so the Issue #940 privacy rules still hold.
//!
//! The initial version's tool authority is `Read` only. A review that could run
//! `Bash` would have to either hand the command to a shell (where `sed -i`,
//! `awk system(...)`, pipes, redirections, substitutions, and environment
//! prefixes escape any read-only intent) or verify every argument exhaustively;
//! neither can be guaranteed inside this leaf. The contract allows the first
//! version to refuse every `Bash` and report it as unverified, so a review never
//! mutates the workspace. `Bash`, `Write`, and `Edit` requests are recorded as
//! "確かめていない" (unverified) and never executed.

use std::path::Path;
use std::time::Duration;

use crate::bounded_process::{self, BoundedProcessOutcomeKind};
use crate::config::Config;
use crate::minimal_loop::prompt::{PromptGuidance, ToolPromptMode, build_guided_request_messages};
use crate::mode::ExecutionMode;
use crate::provider_call::{self, ProviderCallScope, ProviderChatRequest};
use crate::providers::ChatClient;
use crate::sensitive_data::{RedactionContext, active_for};
use crate::state::{ConversationMessage, SessionSnapshot, ToolCall};
use crate::tools::registry::{ToolContext, ToolRegistry};
use crate::tools::workspace_policy::WorkspacePolicy;
use crate::tui::InteractionUi;

/// Version of the host-assembled request and the advisory header.
pub(crate) const FRESH_PROMPT_VERSION: u32 = 1;
/// A stable phrase marking the fresh request, so a test can find it without
/// copying the whole prompt.
pub(crate) const FRESH_MARKER: &str = "独立した新しい session の完了前レビューです。";
/// Upper bound of changed-file paths the host lists.
pub(crate) const MAX_CHANGED_FILES: usize = 24;
/// Upper bound of the whole assembled request, in UTF-8 bytes.
pub(crate) const MAX_REQUEST_BYTES: usize = 16 * 1024;
/// Upper bound of one changed-file excerpt, in UTF-8 bytes.
pub(crate) const MAX_EXCERPT_BYTES: usize = 4 * 1024;
/// Upper bound of the advisory returned to the main session, in Unicode
/// scalar values.
pub(crate) const MAX_ADVISORY_CHARS: usize = 2 * 1024;
/// Upper bound of tool calls the fresh reply may ask the host to run.
pub(crate) const MAX_TOOL_CALLS: usize = 4;
/// Upper bound of one executed check's output, in UTF-8 bytes.
pub(crate) const MAX_TOOL_OUTPUT_BYTES: usize = 2 * 1024;
/// Upper bound of the `git diff` the host runs to take a changed excerpt.
const GIT_DIFF_TIMEOUT: Duration = Duration::from_secs(3);

/// Tool-call markers of the XML fallback. A reply that carries any of them ran
/// no structured call, so the host could not execute what it asked for.
const XML_TOOL_MARKERS: &[&str] = &["<anvil_tool_call", "<tool_call", "<function_call"];

/// The fixed header of the advisory returned to the main session. It says the
/// review is advisory and that anything not actually run stays unverified.
fn advisory_header() -> String {
    format!(
        "[fresh completion obligation review v{FRESH_PROMPT_VERSION}: advisory only, never evidence. Anything this review could not run stays unverified.]"
    )
}

/// A registry that displays and accepts only `Read`. `Bash`, `Write`, `Edit`,
/// extensions, proposals, and profile tools are absent, so no execution path of
/// the fresh session can reach them or a shell. The parent `authorize_current`
/// policy still applies on every accepted call; nothing here re-grants one.
pub(crate) fn restricted_registry() -> anyhow::Result<ToolRegistry> {
    ToolRegistry::with_profile_tools_and_proposals(Vec::new(), Vec::new(), &["Read".to_string()])
}

/// One check the fresh reply asked for, kept for the advisory.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CheckObservation {
    name: String,
    unverified: bool,
    outcome: String,
}

/// The bounded result of one fresh review turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FreshReview {
    pub advisory: String,
    pub provider_calls: u32,
    pub executed_checks: usize,
    pub refused_checks: usize,
    pub unverified: bool,
}

/// The host-assembled input of the fresh review.
pub(crate) struct FreshInput<'a> {
    pub original_request: &'a str,
    pub changed_paths: &'a [String],
    pub root: &'a Path,
    pub session_messages: &'a [ConversationMessage],
}

/// Runs the isolated fresh review: one provider call on a fresh session, at most
/// [`MAX_TOOL_CALLS`] host-run `Read` checks, and one bounded advisory. A wallet
/// failure or cancellation propagates to the existing run gate; a timeout, a
/// refused check, or an XML tool request is reported unverified.
pub(crate) fn run(
    client: &mut dyn ChatClient,
    config: &Config,
    ui: &dyn InteractionUi,
    input: &FreshInput<'_>,
) -> anyhow::Result<FreshReview> {
    let registry = restricted_registry()?;
    let scrub = active_for(config.eval_events_path.as_deref());
    let request_text = assemble_request(input, scrub.as_ref());
    let mut session = SessionSnapshot::new();
    session
        .messages
        .push(ConversationMessage::user(request_text));
    let mode = if crate::minimal_loop::tool_protocol::native_tools_enabled(
        config.tool_protocol,
        client.supports_native_tools(&config.model),
        false,
    ) {
        ToolPromptMode::Native
    } else {
        ToolPromptMode::XmlFallback
    };
    let specs = registry.specs().to_vec();
    let messages = build_guided_request_messages(
        &session.messages,
        &specs,
        input.root,
        None,
        PromptGuidance::default(),
        mode,
    );
    let request_tools = if mode == ToolPromptMode::Native {
        specs
    } else {
        Vec::new()
    };
    let label = format!("{} {} (fresh review)", client.label(), config.model);
    let guard = ui.before_model_call(&label);
    let outcome = provider_call::chat_with_cancel(
        client,
        config,
        ProviderChatRequest {
            scope: ProviderCallScope::Executor,
            model: &config.model,
            messages: &messages,
            tools: &request_tools,
            native_tools_enabled: mode == ToolPromptMode::Native,
        },
        || ui.interrupted(),
    );
    drop(guard);
    // A cancellation goes back to the existing gate: the run's own cancel path
    // must observe it, not a review that pretends to have finished.
    if outcome.aborted_by_user {
        return Err(outcome
            .result
            .err()
            .unwrap_or_else(|| anyhow::anyhow!("aborted_by_user: interrupted by user")));
    }
    let mut unverified = outcome.timed_out;
    let (reply_text, tool_calls) = match outcome.result {
        Ok(reply) => (reply.content, reply.tool_calls),
        Err(error) => {
            if is_wallet_refusal(&error) {
                return Err(error);
            }
            unverified = true;
            (String::new(), Vec::new())
        }
    };
    // A structured tool call is the only thing the host can execute. An XML
    // fallback request stays in the reply text, so it is reported unverified
    // rather than silently treated as done.
    if mode == ToolPromptMode::XmlFallback
        && XML_TOOL_MARKERS
            .iter()
            .any(|marker| reply_text.contains(marker))
    {
        unverified = true;
    }
    let observations = run_checks(&registry, config, ui, input, &tool_calls, &mut unverified);
    let refused_checks = tool_calls.len().saturating_sub(observations.len());
    let executed_checks = observations
        .iter()
        .filter(|check| !check.unverified)
        .count();
    let advisory = compose_advisory(&reply_text, &observations, unverified, scrub.as_ref());
    Ok(FreshReview {
        advisory,
        provider_calls: 1,
        executed_checks,
        refused_checks,
        unverified,
    })
}

/// Runs the host checks the reply asked for. Only `Read` runs; every other
/// tool — `Bash` in particular — is refused and recorded as unverified, so a
/// review can never reach a shell or mutate the workspace.
fn run_checks(
    registry: &ToolRegistry,
    config: &Config,
    ui: &dyn InteractionUi,
    input: &FreshInput<'_>,
    tool_calls: &[ToolCall],
    unverified: &mut bool,
) -> Vec<CheckObservation> {
    let context = ToolContext {
        root: config.workspace_root.clone(),
        mode: ExecutionMode::Act,
        auto_approve: config.yes,
        interactive_approval: false,
        offline: config.offline,
        workspace_policy: WorkspacePolicy::for_task_request(),
        // No eval-events sink: the review must not write a command body (or any
        // tool excerpt) to events. The provider trace is still written by
        // `provider_call` from the run's own config, as the user decided.
        eval_events_path: None,
        expected_paths: input.changed_paths.to_vec(),
        protected_paths: Vec::new(),
    };
    let mut observations = Vec::new();
    let mut executed = 0usize;
    for call in tool_calls.iter() {
        // Anything but `Read` is refused. Only the first MAX_TOOL_CALLS allowed
        // reads actually run; every refused call is still reported so the
        // advisory names what the review did not verify.
        if call.name != "Read" {
            *unverified = true;
            observations.push(CheckObservation {
                name: call.name.clone(),
                unverified: true,
                outcome: "not_run".to_string(),
            });
            continue;
        }
        if executed >= MAX_TOOL_CALLS {
            *unverified = true;
            observations.push(CheckObservation {
                name: call.name.clone(),
                unverified: true,
                outcome: "not_run".to_string(),
            });
            continue;
        }
        executed += 1;
        let _guard = ui.before_tool_call(&call.name);
        match registry.execute_with_cancel(
            &call.name,
            &call.arguments,
            &context,
            || ui.interrupted(),
            || ui.force_interrupted(),
        ) {
            Ok(output) => observations.push(CheckObservation {
                name: call.name.clone(),
                unverified: false,
                outcome: bound_bytes(output.trim(), MAX_TOOL_OUTPUT_BYTES),
            }),
            Err(_) => {
                *unverified = true;
                observations.push(CheckObservation {
                    name: call.name.clone(),
                    unverified: true,
                    outcome: "not_run".to_string(),
                });
            }
        }
    }
    observations
}

/// Assembles the whole fresh request from the original request, the changed
/// file paths, bounded excerpts, and the observed-successful-command summary.
/// Sensitive paths are dropped before anything is read. Every piece is scrubbed
/// before it is truncated, and the finished text is scrubbed once more.
fn assemble_request(input: &FreshInput<'_>, scrub: Option<&RedactionContext>) -> String {
    let mut text = String::new();
    text.push_str(FRESH_MARKER);
    text.push_str("\nこの review は実装の会話履歴を持たず、以下だけを見ます。\n");
    text.push_str("\n元の依頼:\n");
    text.push_str(&scrub_then_bytes(
        input.original_request,
        MAX_EXCERPT_BYTES,
        scrub,
    ));
    text.push_str("\n\n変更したファイル:\n");
    let mut listed = 0usize;
    for path in input.changed_paths.iter().take(MAX_CHANGED_FILES) {
        if is_sensitive(input.root, path) {
            continue;
        }
        text.push_str(&format!("- {path}\n"));
        listed += 1;
    }
    if listed == 0 {
        text.push_str("- (none)\n");
    }
    text.push_str("\n変更したファイルの抜粋:\n");
    for path in input.changed_paths.iter().take(MAX_CHANGED_FILES) {
        if text.len() >= MAX_REQUEST_BYTES {
            break;
        }
        if is_sensitive(input.root, path) {
            continue;
        }
        if let Some(excerpt) = changed_excerpt(input.root, path, scrub) {
            text.push_str(&format!("--- {path}\n{excerpt}\n"));
        }
    }
    let (total, since_edit) = successful_bash_summary(input.session_messages);
    text.push_str(&format!(
        "\n観測した成功したコマンドの要約: 成功した Bash は {total} 件、最後に成功した編集以降は {since_edit} 件です。コマンドの本文は控えません。\n"
    ));
    text.push_str(
        "\nこの session で使えるのは Read だけです。Bash・build・test・workspace の script・書き込みは許されていないので、確かめられなかった点は「確かめていない」と明記してください。矛盾を観測した場合だけ、その根拠と再現手順を短く述べてください。助言だけを返してください。",
    );
    scrub_then_bytes(&text, MAX_REQUEST_BYTES, scrub)
}

/// The bounded advisory. The model text and every check outcome are scrubbed
/// before they are truncated, then capped, before they reach the main session's
/// pending-feedback slot.
fn compose_advisory(
    reply_text: &str,
    observations: &[CheckObservation],
    unverified: bool,
    scrub: Option<&RedactionContext>,
) -> String {
    let mut text = advisory_header();
    if unverified {
        text.push_str(
            "\n確かめていない: review は time out・拒否・失敗のいずれかで完了しませんでした。",
        );
    }
    let reply = scrub_text(reply_text.trim(), scrub);
    if !reply.is_empty() {
        text.push_str("\n見つけたこと:\n");
        text.push_str(&bound_chars(&reply, MAX_ADVISORY_CHARS));
    }
    for observation in observations {
        let marker = if observation.unverified {
            "確かめていない"
        } else {
            "実行した"
        };
        text.push_str(&format!(
            "\n- {} ({marker}): {}",
            observation.name, observation.outcome
        ));
    }
    let scrubbed = scrub_text(&text, scrub);
    bound_chars(&scrubbed, MAX_ADVISORY_CHARS)
}

/// Whether an error is the run wallet refusing the send. Such a failure goes
/// back to the existing run gate instead of becoming an unverified advisory.
fn is_wallet_refusal(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<crate::structured_budget::transport::SendRefusal>()
        .is_some()
        || error
            .downcast_ref::<crate::structured_budget::outcome::CommandRefusal>()
            .is_some()
        || error
            .downcast_ref::<crate::structured_budget::entry::EntryRefusal>()
            .is_some()
}

/// A bounded excerpt of one changed file taken from the changed region, not the
/// file head: the host runs `git diff` for that path and keeps its hunks. When
/// the workspace is not a Git repository, or the path is not tracked, it falls
/// back to a bounded read of the current file. The result is scrubbed before it
/// is truncated; a sensitive path is dropped before anything is read.
fn changed_excerpt(
    root: &Path,
    relative: &str,
    scrub: Option<&RedactionContext>,
) -> Option<String> {
    if let Some(diff) = git_diff_hunks(root, relative) {
        let trimmed = diff.trim();
        if !trimmed.is_empty() {
            return Some(scrub_then_bytes(trimmed, MAX_EXCERPT_BYTES, scrub));
        }
    }
    let output = crate::tools::read::run(
        root,
        &root.join(relative),
        None,
        None,
        WorkspacePolicy::for_task_request(),
    )
    .ok()?;
    Some(scrub_then_bytes(&output, MAX_EXCERPT_BYTES, scrub))
}

/// The changed hunks of one path from `git diff`, or `None` when Git is
/// unavailable or the path has no tracked change. Only the review host runs
/// this; it never reaches the review's tools.
fn git_diff_hunks(root: &Path, relative: &str) -> Option<String> {
    let mut command = std::process::Command::new("git");
    command
        .arg("-C")
        .arg(root)
        .args(["diff", "--no-color", "--unified=2", "--", relative])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let output = bounded_process::run_with_timeout(&mut command, GIT_DIFF_TIMEOUT).ok()?;
    if output.kind != BoundedProcessOutcomeKind::Exited || !output.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Whether a changed path is a credential path the host must not copy.
fn is_sensitive(root: &Path, relative: &str) -> bool {
    crate::tools::sensitive_path::credential_refusal(root, &root.join(relative)).is_some()
}

/// Counts successful `Bash` tool results, and how many of them came after the
/// latest successful Write/Edit. It keeps counts only, never a command or an
/// output, and a non-Bash tool result is not a command. With no edit at all,
/// every success is after the (empty) editing history and counts as such.
fn successful_bash_summary(messages: &[ConversationMessage]) -> (usize, usize) {
    let last_edit = messages.iter().rposition(is_successful_edit);
    let mut total = 0usize;
    let mut since_edit = 0usize;
    for (index, message) in messages.iter().enumerate() {
        if message.role != "tool"
            || message.name.as_deref() != Some("Bash")
            || !bash_result_succeeded(&message.content)
        {
            continue;
        }
        total += 1;
        if last_edit.is_none_or(|edit| index > edit) {
            since_edit += 1;
        }
    }
    (total, since_edit)
}

fn bash_result_succeeded(content: &str) -> bool {
    matches!(
        content.lines().next(),
        Some("outcome: Success" | "combined_outcome: Success")
    )
}

fn is_successful_edit(message: &ConversationMessage) -> bool {
    message
        .tool_calls
        .iter()
        .any(|call| matches!(call.name.as_str(), "Write" | "Edit"))
}

fn scrub_text(text: &str, scrub: Option<&RedactionContext>) -> String {
    match scrub {
        Some(context) => context.scrub_text(text),
        None => text.to_string(),
    }
}

/// Scrub first, then take a UTF-8-bounded prefix. Truncating before the scrub
/// could cut a registered value in half and leave its tail behind.
fn scrub_then_bytes(text: &str, max_bytes: usize, scrub: Option<&RedactionContext>) -> String {
    bound_bytes(&scrub_text(text, scrub), max_bytes)
}

/// A UTF-8-bounded prefix of `text`, never splitting a scalar value.
fn bound_bytes(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

/// A Unicode-scalar-bounded prefix of `text`.
fn bound_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::{
        FRESH_MARKER, FreshInput, MAX_ADVISORY_CHARS, MAX_REQUEST_BYTES, MAX_TOOL_CALLS,
        advisory_header, assemble_request, compose_advisory, restricted_registry,
        successful_bash_summary,
    };
    use crate::state::{ConversationMessage, ToolCall};

    fn tool_context() -> crate::tools::registry::ToolContext {
        crate::tools::registry::ToolContext {
            root: std::path::PathBuf::from("/nonexistent"),
            mode: crate::mode::ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: true,
            workspace_policy: crate::tools::workspace_policy::WorkspacePolicy::for_task_request(),
            eval_events_path: None,
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        }
    }

    #[test]
    fn registry_displays_and_accepts_only_read() {
        let registry = restricted_registry().unwrap();
        let names = registry
            .specs()
            .iter()
            .map(|spec| spec.function.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, ["Read"]);
        for removed in ["Bash", "Write", "Edit", "Glob", "Grep"] {
            assert!(!registry.allows(removed), "{removed}");
            assert!(
                registry
                    .execute_with_cancel(
                        removed,
                        &serde_json::json!({"command": "sed -i s/a/b/ f", "path": "f", "content": "x"}),
                        &tool_context(),
                        || false,
                        || false,
                    )
                    .is_err(),
                "{removed} must not run"
            );
        }
    }

    #[test]
    fn advisory_is_bounded_and_marks_unverified() {
        let long = "あ".repeat(MAX_ADVISORY_CHARS);
        let advisory = compose_advisory(
            &long,
            &[super::CheckObservation {
                name: "Bash".to_string(),
                unverified: true,
                outcome: "not_run".to_string(),
            }],
            true,
            None,
        );
        assert!(advisory.starts_with(&advisory_header()));
        assert!(advisory.contains("確かめていない"));
        assert!(advisory.chars().count() <= MAX_ADVISORY_CHARS);
        assert_eq!(MAX_TOOL_CALLS, 4);
    }

    #[test]
    fn successful_bash_summary_counts_only_bash_and_respects_the_latest_edit() {
        let bash_success = |command: &str| {
            vec![
                ConversationMessage::assistant(
                    "",
                    vec![ToolCall::new(
                        "Bash",
                        serde_json::json!({"command": command}),
                    )],
                ),
                ConversationMessage::tool("Bash", "outcome: Success\nstatus: 0\nelapsed_ms: 1"),
            ]
        };
        let mut messages = vec![ConversationMessage::user("the original request")];
        // One Bash success before any edit.
        messages.extend(bash_success("cat greeting.txt"));
        // The Write and its result.
        messages.push(ConversationMessage::assistant(
            "",
            vec![ToolCall::new(
                "Write",
                serde_json::json!({"path": "greeting.txt", "content": "hi"}),
            )],
        ));
        messages.push(ConversationMessage::tool("Write", "wrote greeting.txt"));
        // A failed Bash is not counted.
        messages.push(ConversationMessage::assistant(
            "",
            vec![ToolCall::new(
                "Bash",
                serde_json::json!({"command": "false"}),
            )],
        ));
        messages.push(ConversationMessage::tool(
            "Bash",
            "outcome: CommandFailed\nstatus: 1\nelapsed_ms: 1",
        ));
        // Two Bash successes after the latest edit.
        messages.extend(bash_success("grep -q hi greeting.txt"));
        messages.extend(bash_success("wc -l greeting.txt"));
        // A non-Bash success is not a command.
        messages.push(ConversationMessage::assistant(
            "",
            vec![ToolCall::new(
                "Read",
                serde_json::json!({"path": "greeting.txt"}),
            )],
        ));
        messages.push(ConversationMessage::tool("Read", "outcome: Success"));
        // Three Bash successes total; the two after the latest edit count in the
        // since-edit figure, and the Read success is never a command.
        assert_eq!(successful_bash_summary(&messages), (3, 2));
    }

    #[test]
    fn the_fresh_request_is_host_assembled_and_bounded() {
        let input = FreshInput {
            original_request: "Write a short greeting file.",
            changed_paths: &[],
            root: std::path::Path::new("/nonexistent"),
            session_messages: &[],
        };
        let text = assemble_request(&input, None);
        assert!(text.contains(FRESH_MARKER));
        assert!(text.contains("Write a short greeting file."));
        assert!(text.contains("Read だけ"));
        assert!(text.len() <= MAX_REQUEST_BYTES);
    }
}
