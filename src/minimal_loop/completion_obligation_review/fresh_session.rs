//! Issue #1123: the `once_fresh` completion obligation review.
//!
//! This leaf owns the isolated fresh review turn. The host assembles the only
//! message a fresh [`SessionSnapshot::new()`] ever holds, sends the same model
//! exactly one provider request, executes at most a few read-only checks the
//! reply asked for, and returns a bounded, scrubbed advisory to the main
//! session. The fresh request never sees the implementation conversation, no
//! second model call is made here, and nothing this module reads is written to
//! an eval event: the advisory goes back through the existing pending-feedback
//! slot, so the Issue #940 privacy rules still hold.

use std::path::Path;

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

/// The fixed header of the advisory returned to the main session. It says the
/// review is advisory and that anything not actually run stays unverified.
fn advisory_header() -> String {
    format!(
        "[fresh completion obligation review v{FRESH_PROMPT_VERSION}: advisory only, never evidence. Anything this review could not run stays unverified.]"
    )
}

/// Programs the host lets the fresh check run. Every other program (build,
/// test, workspace scripts, interpreters) is refused and reported unverified.
const READ_ONLY_PROGRAMS: &[&str] = &[
    "ls", "cat", "head", "tail", "wc", "grep", "rg", "sed", "awk", "cut", "sort", "uniq", "tr",
    "diff", "cmp", "stat", "file", "jq", "pwd", "echo",
];

/// Shell metacharacters that would let one allowed program fan out into more
/// than the host bounded, or reach a subcommand. Any of them refuses it.
const FORBIDDEN_SHELL_CHARS: &[&str] = &[";", "&&", "||", "|", ">", "<", "`", "$(", "${", "\\"];

/// What the host will do with a `Bash` command the fresh reply asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BashDecision {
    /// A single, read-only inspection command the host will run.
    Allowed,
    /// Refused before it ran; the advisory reports it as unverified.
    Refused,
}

/// Decides whether a command is a read-only check the host can bound. A command
/// with a control operator, a recognized workspace mutation, or a program
/// outside [`READ_ONLY_PROGRAMS`] (build, test, workspace script, interpreter)
/// is refused.
pub(crate) fn classify_bash(command: &str) -> BashDecision {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return BashDecision::Refused;
    }
    if FORBIDDEN_SHELL_CHARS
        .iter()
        .any(|marker| trimmed.contains(marker))
    {
        return BashDecision::Refused;
    }
    let Some(program) = trimmed.split_whitespace().next() else {
        return BashDecision::Refused;
    };
    if !READ_ONLY_PROGRAMS.contains(&program) {
        return BashDecision::Refused;
    }
    if crate::tools::bash::has_recognized_workspace_mutation(trimmed)
        || crate::minimal_loop::build_verifier::is_build_verifier_command(trimmed)
        || crate::minimal_loop::test_command_evidence::missing_artifact_reason(trimmed).is_some()
    {
        return BashDecision::Refused;
    }
    BashDecision::Allowed
}

/// A registry that displays and accepts only `Read` and `Bash`. Write, Edit,
/// extensions, proposals, and profile tools are absent, so no execution path
/// of the fresh session can reach them. The parent `authorize_current` policy
/// still applies on every accepted call; nothing here re-grants a permission.
pub(crate) fn restricted_registry() -> anyhow::Result<ToolRegistry> {
    ToolRegistry::with_profile_tools_and_proposals(
        Vec::new(),
        Vec::new(),
        &["Read".to_string(), "Bash".to_string()],
    )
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

/// Runs the isolated fresh review: one provider request on a fresh session, at
/// most [`MAX_TOOL_CALLS`] host-bounded read-only checks, and one bounded
/// advisory. A wallet failure propagates to the existing run gate; a timeout,
/// a refusal, or a check the host will not run is reported unverified.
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

/// Runs the host-bounded checks the reply asked for. A `Read` runs through the
/// restricted registry; a `Bash` runs only when [`classify_bash`] admits it.
/// Anything else (Write, Edit, an extension, a build or test command) is
/// recorded as unverified rather than executed.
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
        eval_events_path: config.eval_events_path.clone(),
        expected_paths: input.changed_paths.to_vec(),
        protected_paths: Vec::new(),
    };
    let mut observations = Vec::new();
    for call in tool_calls.iter().take(MAX_TOOL_CALLS) {
        let runs = match call.name.as_str() {
            "Read" => true,
            "Bash" => {
                let command = call
                    .arguments
                    .get("command")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                classify_bash(command) == BashDecision::Allowed
            }
            _ => false,
        };
        if !runs {
            *unverified = true;
            observations.push(CheckObservation {
                name: call.name.clone(),
                unverified: true,
                outcome: "not_run".to_string(),
            });
            continue;
        }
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
                outcome: bound_text(output.trim(), MAX_TOOL_OUTPUT_BYTES),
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
    if tool_calls.len() > MAX_TOOL_CALLS {
        *unverified = true;
    }
    observations
}

/// Assembles the whole fresh request from the original request, the changed
/// file paths, bounded excerpts, and the observed-successful-command summary.
/// Sensitive paths are dropped before anything is read, and the run's scrub is
/// applied to the finished text.
fn assemble_request(input: &FreshInput<'_>, scrub: Option<&RedactionContext>) -> String {
    let mut text = String::new();
    text.push_str(FRESH_MARKER);
    text.push_str("\nこの review は実装の会話履歴を持たず、以下だけを見ます。\n");
    text.push_str("\n元の依頼:\n");
    text.push_str(&bound_text(input.original_request, MAX_EXCERPT_BYTES));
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
        if let Some(excerpt) = bounded_file_excerpt(input.root, path) {
            text.push_str(&format!("--- {path}\n{excerpt}\n"));
        }
    }
    let (total, since_edit) = successful_tool_summary(input.session_messages);
    text.push_str(&format!(
        "\n観測した成功したコマンドの要約: 成功した tool の結果は {total} 件、最後に成功した編集以降は {since_edit} 件です。コマンドの本文は控えません。\n"
    ));
    text.push_str(
        "\nこの session で使えるのは Read と読み取り専用の Bash だけです。build・test・workspace の script・書き込みは許されていないので、確かめられなかった点は「確かめていない」と明記してください。矛盾を観測した場合だけ、その根拠と再現手順を短く述べてください。助言だけを返してください。",
    );
    let bounded = bound_text(&text, MAX_REQUEST_BYTES);
    match scrub {
        Some(context) => context.scrub_text(&bounded),
        None => bounded,
    }
}

/// The bounded advisory. The model text and every check outcome are scrubbed
/// and capped before they reach the main session's pending-feedback slot.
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
    let reply = reply_text.trim();
    if !reply.is_empty() {
        text.push_str("\n見つけたこと:\n");
        text.push_str(&bound_text(reply, MAX_ADVISORY_CHARS));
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
    let bounded = bound_text(&text, MAX_ADVISORY_CHARS);
    match scrub {
        Some(context) => context.scrub_text(&bounded),
        None => bounded,
    }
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

/// A bounded excerpt of one changed file. A sensitive path is dropped before
/// the read, and the read itself refuses a credential path.
fn bounded_file_excerpt(root: &Path, relative: &str) -> Option<String> {
    let output = crate::tools::read::run(
        root,
        &root.join(relative),
        None,
        None,
        WorkspacePolicy::for_task_request(),
    )
    .ok()?;
    Some(bound_text(&output, MAX_EXCERPT_BYTES))
}

/// Whether a changed path is a credential path the host must not copy.
fn is_sensitive(root: &Path, relative: &str) -> bool {
    crate::tools::sensitive_path::credential_refusal(root, &root.join(relative)).is_some()
}

/// Counts tool results that report success and how many came after the latest
/// successful Write/Edit. It keeps counts only, never a command or an output.
fn successful_tool_summary(messages: &[ConversationMessage]) -> (usize, usize) {
    let mut total = 0usize;
    let mut since_edit = 0usize;
    for (index, message) in messages.iter().enumerate() {
        if message.role != "tool" || !tool_result_succeeded(&message.content) {
            continue;
        }
        total += 1;
        if !messages[..index].iter().any(is_successful_edit) {
            since_edit += 1;
        }
    }
    (total, since_edit)
}

fn tool_result_succeeded(content: &str) -> bool {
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

/// A UTF-8-bounded prefix of `text`, never splitting a scalar value.
fn bound_text(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

#[cfg(test)]
mod tests {
    use super::{
        BashDecision, FRESH_MARKER, FreshInput, MAX_ADVISORY_CHARS, MAX_REQUEST_BYTES,
        MAX_TOOL_CALLS, advisory_header, assemble_request, classify_bash, compose_advisory,
        restricted_registry, successful_tool_summary,
    };
    use crate::state::{ConversationMessage, ToolCall};

    #[test]
    fn registry_displays_and_accepts_only_read_and_bash() {
        let registry = restricted_registry().unwrap();
        let names = registry
            .specs()
            .iter()
            .map(|spec| spec.function.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, ["Bash", "Read"]);
        for removed in ["Write", "Edit", "Glob", "Grep"] {
            assert!(!registry.allows(removed), "{removed}");
            assert!(
                registry
                    .execute_with_cancel(
                        removed,
                        &serde_json::json!({}),
                        &crate::tools::registry::ToolContext {
                            root: std::path::PathBuf::from("/nonexistent"),
                            mode: crate::mode::ExecutionMode::Act,
                            auto_approve: true,
                            interactive_approval: false,
                            offline: true,
                            workspace_policy:
                                crate::tools::workspace_policy::WorkspacePolicy::for_task_request(),
                            eval_events_path: None,
                            expected_paths: Vec::new(),
                            protected_paths: Vec::new(),
                        },
                        || false,
                        || false,
                    )
                    .is_err(),
                "{removed} must not run"
            );
        }
    }

    #[test]
    fn read_only_checks_are_allowed_and_runners_are_refused() {
        for command in [
            "ls",
            "cat greeting.txt",
            "grep -q hello greeting.txt",
            "wc -l greeting.txt",
            "head -n 5 greeting.txt",
        ] {
            assert_eq!(classify_bash(command), BashDecision::Allowed, "{command}");
        }
        for command in [
            "git status",
            "npm test",
            "npm run build",
            "cargo build",
            "cargo test",
            "pytest -q",
            "node check.js",
            "python3 -m pytest",
            "sh script.sh",
            "rm greeting.txt",
            "touch new.txt",
            "ls > out.txt",
            "cat a | wc -l",
            "ls; rm greeting.txt",
            "echo $(touch x)",
        ] {
            assert_eq!(classify_bash(command), BashDecision::Refused, "{command}");
        }
    }

    #[test]
    fn advisory_is_bounded_and_marks_unverified() {
        let long = "あ".repeat(MAX_ADVISORY_CHARS);
        let advisory = compose_advisory(
            &long,
            &[super::CheckObservation {
                name: "Write".to_string(),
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
    fn successful_tool_summary_counts_never_copies_text() {
        let messages = vec![
            ConversationMessage::user("the original request"),
            ConversationMessage::assistant(
                "",
                vec![ToolCall::new(
                    "Write",
                    serde_json::json!({"path": "greeting.txt", "content": "hi"}),
                )],
            ),
            ConversationMessage::tool("Write", "wrote greeting.txt"),
            ConversationMessage::assistant(
                "",
                vec![ToolCall::new(
                    "Bash",
                    serde_json::json!({"command": "grep -q hi greeting.txt"}),
                )],
            ),
            ConversationMessage::tool("Bash", "outcome: Success\nstatus: 0\nelapsed_ms: 1"),
            ConversationMessage::tool("Bash", "outcome: CommandFailed\nstatus: 1\nelapsed_ms: 1"),
        ];
        assert_eq!(successful_tool_summary(&messages), (1, 0));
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
        assert!(text.len() <= MAX_REQUEST_BYTES);
    }
}
