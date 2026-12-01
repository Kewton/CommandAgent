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
    /// Successful Bash results the loop observed, and how many came after the
    /// latest successful edit. Passed as counts so a failed edit never shifts
    /// them and no command body is ever derived.
    pub successful_bash: usize,
    pub successful_bash_since_edit: usize,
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
    // One call, and only one send: the review uses a clone whose retry budget
    // is zeroed, so a provider that answers 503 cannot make it POST twice.
    let outcome = provider_call::chat_with_cancel_single_shot(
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
    let observations = run_checks(
        &registry,
        config,
        ui,
        input,
        &tool_calls,
        &mut unverified,
        scrub.as_ref(),
    );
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
/// review can never reach a shell or mutate the workspace. A `Read` result is
/// scrubbed before it is truncated, so a registered secret never survives in
/// the advisory's tail.
fn run_checks(
    registry: &ToolRegistry,
    config: &Config,
    ui: &dyn InteractionUi,
    input: &FreshInput<'_>,
    tool_calls: &[ToolCall],
    unverified: &mut bool,
    scrub: Option<&RedactionContext>,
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
                outcome: scrub_then_bytes(output.trim(), MAX_TOOL_OUTPUT_BYTES, scrub),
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
    let mut prefix = String::new();
    prefix.push_str(FRESH_MARKER);
    prefix.push_str("\nこの review は実装の会話履歴を持たず、以下だけを見ます。\n");
    prefix.push_str("\n元の依頼:\n");
    prefix.push_str(&scrub_then_bytes(
        input.original_request,
        MAX_EXCERPT_BYTES,
        scrub,
    ));

    // Issue #1123: reserve the tail (the observed-command summary and the fixed
    // instruction) by its POST-scrub byte length first, so a scrub that makes a
    // value longer (for example an 8-byte value to a 10-byte marker) still
    // leaves the tail intact instead of cutting it off. The changed-path list and
    // the excerpts are then fitted into what remains, measured on the scrubbed
    // text, and the whole request is still cut after its final scrub at the same
    // 16 KiB cap.
    let summary = format!(
        "\n観測した成功したコマンドの要約: 成功した Bash は {} 件、最後に成功した編集以降は {} 件です。コマンドの本文は控えません。\n",
        input.successful_bash, input.successful_bash_since_edit
    );
    let instruction = "\nこの session で使えるのは Read だけです。Bash・build・test・workspace の script・書き込みは許されていないので、確かめられなかった点は「確かめていない」と明記してください。矛盾を観測した場合だけ、その根拠と再現手順を短く述べてください。助言だけを返してください。";
    let suffix = scrub_text(&format!("{summary}{instruction}"), scrub);
    let reserved = suffix.len();
    // The scrubbed length of `candidate` must leave room for the whole tail.
    let fits = |candidate: &str| {
        scrub_text(candidate, scrub).len().saturating_add(reserved) <= MAX_REQUEST_BYTES
    };

    let mut head = prefix;
    head.push_str("\n\n変更したファイル:\n");
    let mut listed = 0usize;
    for path in input.changed_paths.iter().take(MAX_CHANGED_FILES) {
        if is_sensitive(input.root, path) {
            continue;
        }
        let entry = format!("- {path}\n");
        if !fits(&format!("{head}{entry}")) {
            break;
        }
        head.push_str(&entry);
        listed += 1;
    }
    if listed == 0 && fits(&format!("{head}- (none)\n")) {
        head.push_str("- (none)\n");
    }
    // Issue #1123 (2): the excerpt heading is part of the budget, checked before
    // the path list is allowed to spend it. `fits` already reserves the tail, so
    // the heading only goes in when it fits beside the tail; if it does not, the
    // heading is absent and no excerpt is added. Listing the excerpts first and
    // appending the heading afterwards left the heading outside the budget and
    // cut the tail.
    let heading = "\n変更したファイルの抜粋:\n";
    if fits(&format!("{head}{heading}")) {
        head.push_str(heading);
        for path in input.changed_paths.iter().take(MAX_CHANGED_FILES) {
            if is_sensitive(input.root, path) {
                continue;
            }
            if let Some(excerpt) = changed_excerpt(input.root, path, scrub) {
                let block = format!("--- {path}\n{excerpt}\n");
                if !fits(&format!("{head}{block}")) {
                    break;
                }
                head.push_str(&block);
            }
        }
    }
    head.push_str(&suffix);
    scrub_then_bytes(&head, MAX_REQUEST_BYTES, scrub)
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

/// The changed hunks of one path from `git diff HEAD`, or `None` when Git is
/// unavailable or the path has no tracked change. `HEAD` means both unstaged
/// and staged changes are included (the index is not consulted, so a run that
/// staged nothing still sees its edits). External diff drivers and textconv are
/// disabled, so no external program runs and no filter rewrites the bytes; the
/// path is passed as one literal pathspec after `--`, so nothing in the name is
/// read as an option or a glob. Only the review host runs this; it never reaches
/// the review's tools. An untracked path yields no diff, and the caller falls
/// back to a bounded read of the file.
fn git_diff_hunks(root: &Path, relative: &str) -> Option<String> {
    let mut command = std::process::Command::new("git");
    command
        .arg("-C")
        .arg(root)
        .args([
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--unified=2",
            "HEAD",
            "--",
        ])
        // The `:(literal)` magic makes the whole argument one literal path: no
        // glob, no leading dash read as an option, and no reliance on an env
        // variable the child's env allowlist might drop.
        .arg(format!(":(literal){relative}"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let output = bounded_process::run_with_timeout(&mut command, GIT_DIFF_TIMEOUT).ok()?;
    if output.kind != BoundedProcessOutcomeKind::Exited || !output.success() {
        return None;
    }
    let diff = String::from_utf8_lossy(&output.stdout).into_owned();
    // An untracked or unchanged path yields no hunks; report `None` so the
    // caller falls back to a bounded read instead of an empty excerpt.
    (!diff.trim().is_empty()).then_some(diff)
}

/// Whether a changed path is a credential path the host must not copy.
fn is_sensitive(root: &Path, relative: &str) -> bool {
    crate::tools::sensitive_path::credential_refusal(root, &root.join(relative)).is_some()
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
        FRESH_MARKER, FreshInput, MAX_ADVISORY_CHARS, MAX_CHANGED_FILES, MAX_EXCERPT_BYTES,
        MAX_REQUEST_BYTES, MAX_TOOL_CALLS, advisory_header, assemble_request, compose_advisory,
        restricted_registry,
    };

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

    /// A fresh, uniquely named scratch directory under the worktree's
    /// git-ignored `target/`, never `/tmp`. It is never deleted: each test run
    /// gets its own name, so there is no prior directory to clear.
    fn scratch_dir(name: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let unique = NEXT.fetch_add(1, Ordering::Relaxed);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("evidence")
            .join(format!("{name}-{}-{stamp}-{unique}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn git_diff_hunks_takes_the_changed_region_and_handles_staged_and_untracked() {
        use std::process::Command;

        let repo = scratch_dir("issue-1123-excerpt");
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["-c", "user.email=t@t", "-c", "user.name=t"])
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        git(&["init", "-q"]);
        // A file whose head is unchanged and whose change is far below it.
        let head = "line 1\nline 2\nline 3\nline 4\nline 5\nline 6\n";
        std::fs::write(repo.join("edited.txt"), head).unwrap();
        // A file that will be staged only.
        std::fs::write(repo.join("staged.txt"), "old\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "base"]);

        // Unstaged change to edited.txt, well after the head.
        std::fs::write(
            repo.join("edited.txt"),
            format!("{head}CHANGED TAIL LINE\n"),
        )
        .unwrap();
        // Staged change to staged.txt: `git diff` (index) would not show it, but
        // `git diff HEAD` does.
        std::fs::write(repo.join("staged.txt"), "staged-new\n").unwrap();
        git(&["add", "staged.txt"]);
        // An untracked file.
        std::fs::write(repo.join("untracked.txt"), "untracked\n").unwrap();

        let unstaged = super::git_diff_hunks(&repo, "edited.txt").expect("unstaged diff");
        assert!(unstaged.contains("CHANGED TAIL LINE"), "{unstaged}");

        let staged = super::git_diff_hunks(&repo, "staged.txt").expect("staged diff");
        assert!(staged.contains("staged-new"), "{staged}");

        // An untracked path has no tracked change, so the caller falls back to a
        // bounded read of the file rather than reporting a false diff.
        assert!(super::git_diff_hunks(&repo, "untracked.txt").is_none());
    }

    #[test]
    fn the_fresh_request_is_host_assembled_and_bounded() {
        let input = FreshInput {
            original_request: "Write a short greeting file.",
            changed_paths: &[],
            root: std::path::Path::new("/nonexistent"),
            successful_bash: 2,
            successful_bash_since_edit: 1,
        };
        let text = assemble_request(&input, None);
        assert!(text.contains(FRESH_MARKER));
        assert!(text.contains("Write a short greeting file."));
        assert!(text.contains("Read だけ"));
        // The observed-command summary is the counts the loop passed in, and it
        // carries no command body.
        assert!(text.contains("成功した Bash は 2 件"), "{text}");
        assert!(text.contains("最後に成功した編集以降は 1 件"), "{text}");
        assert!(text.len() <= MAX_REQUEST_BYTES);
    }

    #[test]
    fn a_full_load_of_excerpts_keeps_the_summary_and_the_instruction() {
        // Five changed files, each excerpt bounded at MAX_EXCERPT_BYTES, fill the
        // 16 KiB request. The observed-command summary and the fixed instruction
        // must still be present after the whole-request cut.
        let repo = scratch_dir("issue-1123-full-excerpts");
        let big = "x".repeat(MAX_EXCERPT_BYTES + 512);
        let mut paths = Vec::new();
        for index in 0..5 {
            let name = format!("big{index}.txt");
            std::fs::write(repo.join(&name), &big).unwrap();
            paths.push(name);
        }
        let input = FreshInput {
            original_request: "Review the changed files.",
            changed_paths: &paths,
            root: &repo,
            successful_bash: 3,
            successful_bash_since_edit: 1,
        };
        let text = assemble_request(&input, None);
        assert!(text.len() <= MAX_REQUEST_BYTES, "the cap is kept");
        assert!(
            text.contains("成功した Bash は 3 件"),
            "the summary was cut: {}",
            &text[text.len().saturating_sub(200)..]
        );
        assert!(
            text.contains("最後に成功した編集以降は 1 件"),
            "the summary was cut"
        );
        assert!(
            text.contains("この session で使えるのは Read だけです。"),
            "the fixed instruction was cut"
        );
        // The excerpts did not consume the reserved tail: the request ends with
        // the fixed instruction.
        assert!(
            text.trim_end().ends_with("助言だけを返してください。"),
            "{text}"
        );
    }

    /// Issue #1123 (i): 24 changed paths of ~800 bytes each — more than the whole
    /// request holds — still leave the request within 16 KiB with both the Bash
    /// summary and the fixed instruction present. The unbudgeted path list used
    /// to push them past the cap.
    #[test]
    fn many_long_paths_keep_the_summary_and_the_instruction() {
        let paths: Vec<String> = (0..MAX_CHANGED_FILES)
            .map(|index| {
                let base = format!("some/deep/dir{index:02}/file_{index:02}.rs");
                format!("{base}{}", "p".repeat(800usize.saturating_sub(base.len())))
            })
            .collect();
        let input = FreshInput {
            original_request: "Review the changed files.",
            changed_paths: &paths,
            root: std::path::Path::new("/nonexistent"),
            successful_bash: 4,
            successful_bash_since_edit: 2,
        };
        let text = assemble_request(&input, None);
        assert!(text.len() <= MAX_REQUEST_BYTES, "the cap is kept");
        assert!(
            text.contains("成功した Bash は 4 件"),
            "the summary was cut"
        );
        assert!(
            text.contains("最後に成功した編集以降は 2 件"),
            "the summary was cut"
        );
        assert!(
            text.contains("この session で使えるのは Read だけです。"),
            "the fixed instruction was cut"
        );
        assert!(
            text.trim_end().ends_with("助言だけを返してください。"),
            "the request does not end with the fixed instruction"
        );
    }

    /// Issue #1123 (ii): the changed-path list fits in 16 KiB only BEFORE the
    /// scrub; scrubbing repeats of an 8-byte registered value into the 10-byte
    /// `<redacted>` marker makes the list overflow. The tail must still survive,
    /// and the value must not appear. Budgeting on the raw lengths cut the tail.
    #[test]
    fn a_lengthening_scrub_keeps_the_instruction_and_hides_the_value() {
        const SECRET: &str = "abcd1234"; // 8 bytes -> "<redacted>" is 10 bytes.
        let mut catalog = crate::sensitive_data::SecretCatalog::default();
        catalog.register(SECRET);
        let scrub = crate::sensitive_data::RedactionContext::from_catalog(catalog);
        assert_eq!(scrub.scrub_text(SECRET).len(), "<redacted>".len());

        // Paths under /nonexistent read no excerpt, so only the path list and the
        // tail count. Each component repeats the secret every 9 bytes so no two
        // occurrences overlap; raw the list + tail fits, scrubbed it overflows.
        let mut paths = Vec::new();
        for index in 0..MAX_CHANGED_FILES {
            let a = format!("a{index:02}_{}", secret_component(SECRET, 210));
            let b = format!("b_{}", secret_component(SECRET, 210));
            let c = format!("c_{}_{index:02}.txt", secret_component(SECRET, 200));
            paths.push(format!("{a}/{b}/{c}"));
        }
        let input = FreshInput {
            original_request: "Review the changed files.",
            changed_paths: &paths,
            root: std::path::Path::new("/nonexistent"),
            successful_bash: 1,
            successful_bash_since_edit: 0,
        };
        let text = assemble_request(&input, Some(&scrub));
        assert!(text.len() <= MAX_REQUEST_BYTES, "the cap is kept");
        assert!(!text.contains(SECRET), "the registered value leaked");
        assert!(
            text.contains("この session で使えるのは Read だけです。"),
            "the fixed instruction was cut"
        );
        assert!(
            text.contains("成功した Bash は 1 件"),
            "the summary was cut"
        );
        assert!(
            text.trim_end().ends_with("助言だけを返してください。"),
            "the tail was cut"
        );
    }

    /// A component of `length` bytes that repeats `secret` every 9 bytes, so no
    /// two occurrences overlap and each grows by 2 bytes when scrubbed.
    fn secret_component(secret: &str, length: usize) -> String {
        let unit = format!("{secret}_");
        let mut out = unit.repeat(length / unit.len() + 1);
        out.truncate(length);
        out
    }

    /// The fixed instruction's closing sentence; the request must end with it.
    const INSTRUCTION_END: &str = "助言だけを返してください。";
    /// The excerpt heading (36 bytes), budgeted since Issue #1123 (2).
    const EXCERPT_HEADING: &str = "\n変更したファイルの抜粋:\n";

    /// The bytes of the request before the changed-path list, for a fixed
    /// `original_request`: the marker, the intro, the request label, and the
    /// request itself (none of which any test here varies).
    fn request_prefix_bytes(original_request: &str) -> usize {
        let input = FreshInput {
            original_request,
            changed_paths: &[],
            root: std::path::Path::new("/nonexistent"),
            successful_bash: 0,
            successful_bash_since_edit: 0,
        };
        // An empty path list still writes the path heading, the `- (none)` entry,
        // the excerpt heading, and the tail; subtract those to isolate the prefix.
        let text = assemble_request(&input, None);
        text.len()
            - "\n\n変更したファイル:\n- (none)\n".len()
            - EXCERPT_HEADING.len()
            - tail_bytes(0, 0)
    }

    /// The POST-scrub byte length of the observed-command summary plus the fixed
    /// instruction, for the given counts and no scrub.
    fn tail_bytes(successful_bash: usize, since_edit: usize) -> usize {
        let summary = format!(
            "\n観測した成功したコマンドの要約: 成功した Bash は {successful_bash} 件、最後に成功した編集以降は {since_edit} 件です。コマンドの本文は控えません。\n"
        );
        let instruction = "\nこの session で使えるのは Read だけです。Bash・build・test・workspace の script・書き込みは許されていないので、確かめられなかった点は「確かめていない」と明記してください。矛盾を観測した場合だけ、その根拠と再現手順を短く述べてください。助言だけを返してください。";
        summary.len() + instruction.len()
    }

    /// 22 existing relative paths, each exactly `path_len` bytes, created under
    /// `root`. Each path is split into components no longer than 255 bytes (the
    /// NAME_MAX every supported filesystem holds), so the files really exist and
    /// could be read, even though this budget leaves no room for an excerpt.
    fn create_real_paths(root: &std::path::Path, path_len: usize) -> Vec<String> {
        const DIRS: usize = 4;
        const DIR_LEN: usize = 139;
        let name_len = path_len - DIRS * (DIR_LEN + 1);
        assert!(name_len > 3 && name_len <= 255, "name length {name_len}");
        let dirs: Vec<String> = (0..DIRS)
            .map(|index| format!("d{index}{}", "a".repeat(DIR_LEN - 2)))
            .collect();
        let mut dir = root.to_path_buf();
        for part in &dirs {
            dir.push(part);
        }
        std::fs::create_dir_all(&dir).unwrap();
        (0..22)
            .map(|index| {
                let name = format!("f{index:02}{}", "z".repeat(name_len - 3));
                std::fs::write(dir.join(&name), "x\n").unwrap();
                let mut parts = dirs.clone();
                parts.push(name);
                parts.join("/")
            })
            .collect()
    }

    /// The per-entry byte budget for 22 entries that fill the request, with the
    /// given slack left unspent. `MAX - prefix - path heading - tail - slack`,
    /// split over 22 entries.
    fn entry_len(prefix: usize, path_heading: usize, slack: usize) -> usize {
        (MAX_REQUEST_BYTES - prefix - path_heading - tail_bytes(4, 2) - slack) / 22
    }

    /// Issue #1123 (i): 22 real, existing relative paths whose entries exhaust
    /// the list budget, so the request is within 16 KiB and both the Bash
    /// summary and the fixed instruction's tail remain — with and without a
    /// scrub in effect. The entries leave only 9 bytes of slack, less than the
    /// 36-byte excerpt heading.
    ///
    /// On the pre-fix tree (e34e8a32) the heading was appended after the list and
    /// outside the budget, pushing the request 27 bytes past 16 KiB; the final
    /// UTF-8 cut then removed the end of the instruction. On this tree the
    /// heading does not fit and is dropped, so the tail survives intact.
    #[test]
    fn a_full_path_list_keeps_the_summary_and_the_instruction() {
        const PREFIX: usize = 185;
        const PATH_HEADING: usize = 28;
        const SLACK: usize = 9;
        let original_request = "Review the changed files.";
        assert_eq!(
            request_prefix_bytes(original_request),
            PREFIX,
            "the prefix the arithmetic assumes moved"
        );
        let repo = scratch_dir("issue-1123-full-path-list");
        // Each entry is `- ` + the path + `\n`; the path fills the per-entry
        // budget minus those 3 decoration bytes.
        let paths = create_real_paths(&repo, entry_len(PREFIX, PATH_HEADING, SLACK) - 3);
        let input = FreshInput {
            original_request,
            changed_paths: &paths,
            root: &repo,
            successful_bash: 4,
            successful_bash_since_edit: 2,
        };
        // A registered value the request never contains: a scrub context is
        // active, yet it cannot lengthen this input, so the same holds.
        let mut catalog = crate::sensitive_data::SecretCatalog::default();
        catalog.register("not-present-anywhere");
        let scrub = crate::sensitive_data::RedactionContext::from_catalog(catalog);
        for (case, text) in [
            ("no scrub", assemble_request(&input, None)),
            ("scrub on", assemble_request(&input, Some(&scrub))),
        ] {
            assert!(text.len() <= MAX_REQUEST_BYTES, "{case}: the cap is kept");
            assert!(
                text.contains("成功した Bash は 4 件"),
                "{case}: the summary was cut: {}",
                &text[text.len().saturating_sub(200)..]
            );
            assert!(
                text.contains("最後に成功した編集以降は 2 件"),
                "{case}: the summary was cut"
            );
            assert!(
                text.contains("この session で使えるのは Read だけです。"),
                "{case}: the fixed instruction was cut"
            );
            assert!(
                text.trim_end().ends_with(INSTRUCTION_END),
                "{case}: the tail was cut: {}",
                &text[text.len().saturating_sub(200)..]
            );
        }
    }

    /// Issue #1123 (ii): at the boundary the path list leaves less room than the
    /// 36-byte excerpt heading needs (9 bytes), so the heading is not added at
    /// all, no excerpt is attempted, and the fixed tail still ends the request.
    #[test]
    fn a_list_that_leaves_no_room_for_the_heading_drops_it_and_keeps_the_tail() {
        const PREFIX: usize = 185;
        const PATH_HEADING: usize = 28;
        const SLACK: usize = 9;
        let repo = scratch_dir("issue-1123-heading-drop");
        let paths = create_real_paths(&repo, entry_len(PREFIX, PATH_HEADING, SLACK) - 3);
        let input = FreshInput {
            original_request: "Review the changed files.",
            changed_paths: &paths,
            root: &repo,
            successful_bash: 4,
            successful_bash_since_edit: 2,
        };
        let text = assemble_request(&input, None);
        assert!(text.len() <= MAX_REQUEST_BYTES, "the cap is kept");
        assert!(
            !text.contains(EXCERPT_HEADING),
            "the heading was added although the budget cannot hold it"
        );
        assert!(
            text.contains("成功した Bash は 4 件"),
            "the summary was cut"
        );
        assert!(
            text.trim_end().ends_with(INSTRUCTION_END),
            "the tail was cut"
        );
    }
}
