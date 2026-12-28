//! Keeps the REPL open when a request or its records cannot be accepted
//! (Issue #1617).
//!
//! Guard (1) refuses a request that is too short to be a request by shape only,
//! on screen, before `next_request.begin` and before route classification. Guard
//! (2) and the record-write notices return to a snapshot or report the failure
//! without hiding a run that has already started.

use std::path::{Path, PathBuf};

use unicode_segmentation::UnicodeSegmentation;

use crate::config::Config;
use crate::tui::boundary_shell::BoundaryShell;
use crate::tui::boundary_shell::BoundaryState;
use crate::tui::boundary_shell::confirmation::ConfirmationIdentity;
use crate::tui::boundary_shell::locale::GateOneLocale;
use crate::tui::boundary_shell::route_refusal::{self, ShortRequestAwaiting};
use crate::tui::boundary_shell::sheet::GeneratedSheet;

use super::next_request::{self, RestoreOutcome};
use super::pack_selection::ReplPackContext;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShortRequestShape {
    NoLetterOrDigit,
    OneShortWord,
}

pub(crate) fn short_request_shape(request: &str) -> Option<ShortRequestShape> {
    let trimmed = request.trim();
    if trimmed.is_empty() || !trimmed.chars().any(char::is_alphanumeric) {
        return Some(ShortRequestShape::NoLetterOrDigit);
    }
    let mut words = trimmed.split_whitespace();
    let first = words.next()?;
    if words.next().is_none() && first.graphemes(true).count() <= 3 {
        return Some(ShortRequestShape::OneShortWord);
    }
    None
}

fn awaiting_context(state: &BoundaryState) -> ShortRequestAwaiting {
    match state {
        BoundaryState::AwaitingConfirmation { .. } => ShortRequestAwaiting::GateOneCard,
        BoundaryState::AwaitingDirectiveConfirmation { directive, .. } => {
            ShortRequestAwaiting::Directive {
                hash: directive.hash().to_string(),
            }
        }
        _ => ShortRequestAwaiting::None,
    }
}

/// Guard (1): the screen-only refusal for a request too short to be a request.
/// It reads the parsed request text and the current state, and writes no event.
pub(crate) fn short_request_refusal(
    request: &str,
    state: &BoundaryState,
    locale: GateOneLocale,
    strict: bool,
    interactive_tty: bool,
) -> Option<String> {
    short_request_shape(request)?;
    Some(route_refusal::render_short_request_refusal(
        locale,
        &awaiting_context(state),
        strict,
        interactive_tty,
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProposalKind {
    GateOnePackChange,
    Directive,
    GateOne,
    RequestRefusal,
}

pub(crate) fn proposal_record_notice(
    locale: GateOneLocale,
    kind: ProposalKind,
    error: &str,
) -> String {
    let (en, ja) = match kind {
        ProposalKind::GateOnePackChange => {
            ("Gate 1 pack change proposal", "Gate 1 の pack 変更提案")
        }
        ProposalKind::Directive => ("directive proposal", "directive の提案"),
        ProposalKind::GateOne => ("Gate 1 proposal", "Gate 1 の提案"),
        ProposalKind::RequestRefusal => ("Gate 1 request refusal", "Gate 1 依頼の拒否"),
    };
    match locale {
        GateOneLocale::En => format!(
            "Warning: could not write the {en} to the boundary transcript ({error}); continuing without that record."
        ),
        GateOneLocale::Ja => format!(
            "警告: {ja}を boundary transcript に書き込めませんでした（{error}）。その記録なしで続けます。"
        ),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConfirmationKind {
    GateOne,
    Directive,
}

fn rollback_failure_suffix(locale: GateOneLocale, outcome: &RestoreOutcome) -> String {
    match &outcome.error {
        None => String::new(),
        Some(error) => match locale {
            GateOneLocale::En => format!(" Rolling back failed: {error}."),
            GateOneLocale::Ja => format!(" 元に戻す操作に失敗しました: {error}。"),
        },
    }
}

pub(crate) fn confirmation_transcript_notice(
    locale: GateOneLocale,
    kind: ConfirmationKind,
    error: &str,
    outcome: &RestoreOutcome,
) -> String {
    let base = match (kind, locale) {
        (ConfirmationKind::GateOne, GateOneLocale::En) if outcome.restored => format!(
            "Warning: the Gate 1 confirmation could not be recorded in the boundary transcript ({error}); the run was not started and the request was rolled back."
        ),
        (ConfirmationKind::GateOne, GateOneLocale::En) => format!(
            "Warning: the Gate 1 confirmation could not be recorded in the boundary transcript ({error}); the run was not started."
        ),
        (ConfirmationKind::GateOne, GateOneLocale::Ja) if outcome.restored => format!(
            "警告: Gate 1 の確認を boundary transcript に記録できませんでした（{error}）。実行は開始されておらず、依頼を元に戻しました。"
        ),
        (ConfirmationKind::GateOne, GateOneLocale::Ja) => format!(
            "警告: Gate 1 の確認を boundary transcript に記録できませんでした（{error}）。実行は開始されていません。"
        ),
        (ConfirmationKind::Directive, GateOneLocale::En) if outcome.restored => format!(
            "Warning: the directive confirmation could not be recorded in the boundary transcript ({error}); the directive was not dispatched and the REPL returned to the state before the directive."
        ),
        (ConfirmationKind::Directive, GateOneLocale::En) => format!(
            "Warning: the directive confirmation could not be recorded in the boundary transcript ({error}); the directive was not dispatched."
        ),
        (ConfirmationKind::Directive, GateOneLocale::Ja) if outcome.restored => format!(
            "警告: directive の確認を boundary transcript に記録できませんでした（{error}）。directive は実行されておらず、directive の前の状態に戻りました。"
        ),
        (ConfirmationKind::Directive, GateOneLocale::Ja) => format!(
            "警告: directive の確認を boundary transcript に記録できませんでした（{error}）。directive は実行されていません。"
        ),
    };
    format!("{base}{}", rollback_failure_suffix(locale, outcome))
}

pub(crate) fn dispatch_not_started_notice(
    locale: GateOneLocale,
    error: &str,
    outcome: &RestoreOutcome,
) -> String {
    let base = match (locale, outcome.restored) {
        (GateOneLocale::En, true) => format!(
            "Warning: the run was not started ({error}); the request was rolled back and the REPL stays open."
        ),
        (GateOneLocale::En, false) => {
            format!("Warning: the run was not started ({error}); the REPL stays open.")
        }
        (GateOneLocale::Ja, true) => format!(
            "警告: 実行は開始されていません（{error}）。依頼を元に戻し、REPL は開いたままです。"
        ),
        (GateOneLocale::Ja, false) => {
            format!("警告: 実行は開始されていません（{error}）。REPL は開いたままです。")
        }
    };
    format!("{base}{}", rollback_failure_suffix(locale, outcome))
}

pub(crate) fn directive_continuation_refusal(
    locale: GateOneLocale,
    refusal: &str,
    outcome: &RestoreOutcome,
) -> String {
    let notice = match (locale, outcome.restored) {
        (GateOneLocale::En, true) => {
            "Warning: the directive was not dispatched and the REPL returned to the state before the directive."
        }
        (GateOneLocale::En, false) => "Warning: the directive was not dispatched.",
        (GateOneLocale::Ja, true) => {
            "警告: directive は実行されておらず、directive の前の状態に戻りました。"
        }
        (GateOneLocale::Ja, false) => "警告: directive は実行されていません。",
    };
    format!(
        "{refusal}\n{notice}{}",
        rollback_failure_suffix(locale, outcome)
    )
}

fn gate_one_answer_line(
    locale: GateOneLocale,
    strict: bool,
    interactive_tty: bool,
    card_hash: &str,
) -> String {
    match (locale, strict, interactive_tty) {
        (GateOneLocale::En, true, _) => format!(
            "Enter `/confirm {card_hash}` (the full Gate 1 confirmation hash) to run it, or `n`, `no`, or `/cancel` to discard it."
        ),
        (GateOneLocale::En, false, false) => format!(
            "Enter `/confirm {card_hash}` (the explicit Gate 1 hash) to run it, or `n`, `no`, or `/cancel` to discard it."
        ),
        (GateOneLocale::En, false, true) => format!(
            "Enter `y`, `yes`, or `/confirm {card_hash}` to run it, or `n`, `no`, or `/cancel` to discard it."
        ),
        (GateOneLocale::Ja, true, _) => format!(
            "実行するには `/confirm {card_hash}`（Gate 1 確認ハッシュの全体）を、破棄するには `n`・`no`・`/cancel` を入力してください。"
        ),
        (GateOneLocale::Ja, false, false) => format!(
            "実行するには `/confirm {card_hash}`（明示した Gate 1 ハッシュ）を、破棄するには `n`・`no`・`/cancel` を入力してください。"
        ),
        (GateOneLocale::Ja, false, true) => format!(
            "実行するには `y`・`yes`・`/confirm {card_hash}`、破棄するには `n`・`no`・`/cancel` を入力してください。"
        ),
    }
}

pub(crate) fn card_failure_notice(
    config: &Config,
    pack_context: &ReplPackContext,
    strict: bool,
    interactive_tty: bool,
    error: &str,
    outcome: &RestoreOutcome,
    state: &BoundaryState,
) -> String {
    let locale = pack_context.locale();
    if !outcome.restored {
        let mut text = match locale {
            GateOneLocale::En => format!(
                "Warning: the Gate 1 card could not be rendered or validated ({error}); the REPL stays open."
            ),
            GateOneLocale::Ja => format!(
                "警告: Gate 1 カードを表示または検証できませんでした（{error}）。REPL は開いたままです。"
            ),
        };
        let suffix = rollback_failure_suffix(locale, outcome);
        if !suffix.is_empty() {
            text.push_str(&suffix);
        }
        if next_request::is_settled(state) {
            text.push(' ');
            text.push_str(match locale {
                GateOneLocale::En => "Fix the request and send it again.",
                GateOneLocale::Ja => "依頼を直して送り直してください。",
            });
        }
        return text;
    }
    match state {
        BoundaryState::AwaitingConfirmation {
            identity,
            card_hash,
        } => {
            let answer = gate_one_answer_line(locale, strict, interactive_tty, card_hash);
            let note = match locale {
                GateOneLocale::En => format!(
                    "Warning: the Gate 1 card for this request could not be rendered or validated ({error}); this request was rolled back. The previous Gate 1 card still waits (card hash {card_hash}).\n{answer}\nFix the request and send it again if this was a new request."
                ),
                GateOneLocale::Ja => format!(
                    "警告: この依頼の Gate 1 カードを表示または検証できませんでした（{error}）。この依頼は元に戻しました。前の Gate 1 カードはまだ待機中です（カードハッシュ {card_hash}）。\n{answer}\n新しい依頼だった場合は、依頼を直して送り直してください。"
                ),
            };
            match next_request::render_gate_one_card(
                config,
                identity,
                pack_context,
                interactive_tty,
                strict,
                Some(&note),
            ) {
                Ok(card) => card,
                Err(_) => match locale {
                    GateOneLocale::En => format!(
                        "Warning: the Gate 1 card for this request could not be rendered or validated; this request was rolled back. The previous Gate 1 card still waits (card hash {card_hash}), but it could not be rendered either. The details are not shown because they could not be masked.\n{answer}\nFix the request and send it again if this was a new request."
                    ),
                    GateOneLocale::Ja => format!(
                        "警告: この依頼の Gate 1 カードを表示または検証できませんでした。この依頼は元に戻しました。前の Gate 1 カードはまだ待機中です（カードハッシュ {card_hash}）が、そのカードも表示できませんでした。詳細は伏せ字にできないため表示しません。\n{answer}\n新しい依頼だった場合は、依頼を直して送り直してください。"
                    ),
                },
            }
        }
        BoundaryState::AwaitingDirectiveConfirmation { directive, .. } => match locale {
            GateOneLocale::En => format!(
                "Warning: the Gate 1 card could not be rendered or validated ({error}); this request was rolled back. The directive confirmation is still waiting. Enter `/confirm-directive {}` to confirm it. Fix the request and send it again if this was a new request.",
                directive.hash()
            ),
            GateOneLocale::Ja => format!(
                "警告: この依頼の Gate 1 カードを表示または検証できませんでした（{error}）。この依頼は元に戻しました。directive の確認はまだ待機中です。確認するには `/confirm-directive {}` を入力してください。新しい依頼だった場合は、依頼を直して送り直してください。",
                directive.hash()
            ),
        },
        _ => match locale {
            GateOneLocale::En => format!(
                "Warning: the Gate 1 card could not be rendered or validated ({error}); the request was rolled back and the REPL stays open. Fix the request and send it again."
            ),
            GateOneLocale::Ja => format!(
                "警告: Gate 1 カードを表示または検証できませんでした（{error}）。依頼を元に戻し、REPL は開いたままです。依頼を直して送り直してください。"
            ),
        },
    }
}

pub(crate) fn sheet_unsaved_notice(locale: GateOneLocale, error: &str) -> String {
    match locale {
        GateOneLocale::En => format!("The acceptance sheet could not be saved: {error}"),
        GateOneLocale::Ja => format!("受け入れシートを保存できませんでした: {error}"),
    }
}

pub(crate) fn terminal_record_notice(locale: GateOneLocale, error: &str) -> String {
    match locale {
        GateOneLocale::En => format!(
            "Warning: the terminal result could not be recorded in the boundary transcript ({error}); that transcript entry is missing."
        ),
        GateOneLocale::Ja => format!(
            "警告: 最終結果を boundary transcript に記録できませんでした（{error}）。その記録が欠けています。"
        ),
    }
}

fn events_display(locale: GateOneLocale, config: &Config) -> String {
    config
        .eval_events_path
        .as_deref()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| match locale {
            GateOneLocale::En => "not recorded".to_string(),
            GateOneLocale::Ja => "記録なし".to_string(),
        })
}

fn post_dispatch_present_notice(
    locale: GateOneLocale,
    succeeded: bool,
    events: &str,
    error: &str,
) -> String {
    match locale {
        GateOneLocale::En => format!(
            "Warning: the run has already started; files may have changed. Command: {}. Events: {events}. The result could not be shown ({error}); showing a failure presentation naming the reason instead.",
            if succeeded { "succeeded" } else { "failed" }
        ),
        GateOneLocale::Ja => format!(
            "警告: 実行はすでに始まっており、ファイルが変更されている可能性があります。コマンド: {}。イベント: {events}。結果を表示できませんでした（{error}）。理由を示す失敗表示を代わりに表示します。",
            if succeeded { "成功" } else { "失敗" }
        ),
    }
}

fn post_dispatch_present_double_failure_notice(
    locale: GateOneLocale,
    succeeded: bool,
    events: &str,
    error: &str,
    fallback_error: &str,
) -> String {
    match locale {
        GateOneLocale::En => format!(
            "Warning: the run has already started; files may have changed. Command: {}. Events: {events}. The result could not be shown ({error}); the failure presentation could not be shown either ({fallback_error}).",
            if succeeded { "succeeded" } else { "failed" }
        ),
        GateOneLocale::Ja => format!(
            "警告: 実行はすでに始まっており、ファイルが変更されている可能性があります。コマンド: {}。イベント: {events}。結果を表示できませんでした（{error}）。失敗表示も表示できませんでした（{fallback_error}）。",
            if succeeded { "成功" } else { "失敗" }
        ),
    }
}

fn fallback_failure_sheet(reason: &str) -> GeneratedSheet {
    GeneratedSheet {
        markdown: format!(
            "# D-3c acceptance sheet\n\n## 2. Terminal projection\n\n- Status: failed\n\n## 5. Stop reason\n\n{reason}\n"
        ),
        full: false,
        section5: Some(reason.to_string()),
    }
}

pub(crate) enum SheetOutcome {
    Ready {
        sheet: GeneratedSheet,
        unmeasured_complete: bool,
        persisted: Result<PathBuf, String>,
    },
    BuildFailed(String),
}

fn present_fallback_failure(
    boundary_shell: &mut BoundaryShell,
    config: &Config,
    identity: &ConfirmationIdentity,
    pack_context: &ReplPackContext,
    result: &anyhow::Result<String>,
    error: &str,
) -> String {
    let locale = pack_context.locale();
    let reason = if error.trim().is_empty() {
        match locale {
            GateOneLocale::En => "the result could not be shown".to_string(),
            GateOneLocale::Ja => "結果を表示できませんでした".to_string(),
        }
    } else {
        format!("{error:#}")
    };
    let events = events_display(locale, config);
    let notice = post_dispatch_present_notice(locale, result.is_ok(), &events, &reason);
    let sheet = fallback_failure_sheet(&reason);
    match boundary_shell.present_terminal_with_unmeasured_complete(
        sheet.markdown.clone(),
        false,
        sheet.section5.clone(),
        false,
    ) {
        Ok(terminal) => match super::present_and_record_terminal(
            config,
            identity,
            terminal,
            pack_context,
            SheetRecord::Unsaved {
                error: reason.clone(),
            },
        ) {
            Ok(display) => format!("{notice}\n\n{display}"),
            Err(record_error) => {
                format!(
                    "{notice}\n\n{}",
                    terminal_record_notice(locale, &format!("{record_error:#}"))
                )
            }
        },
        Err(fallback_error) => post_dispatch_present_double_failure_notice(
            locale,
            result.is_ok(),
            &events,
            &reason,
            &format!("{fallback_error:#}"),
        ),
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "post-dispatch presentation keeps the run, sheet and result explicit"
)]
fn present_with_sheet(
    boundary_shell: &mut BoundaryShell,
    config: &Config,
    identity: &ConfirmationIdentity,
    pack_context: &ReplPackContext,
    result: &anyhow::Result<String>,
    sheet: &GeneratedSheet,
    unmeasured_complete: bool,
    persisted: Result<PathBuf, String>,
) -> String {
    let locale = pack_context.locale();
    match persisted {
        Ok(path) => match boundary_shell.present_terminal_with_unmeasured_complete(
            sheet.markdown.clone(),
            sheet.full,
            sheet.section5.clone(),
            unmeasured_complete,
        ) {
            Ok(terminal) => match super::present_and_record_terminal(
                config,
                identity,
                terminal,
                pack_context,
                SheetRecord::Saved(path),
            ) {
                Ok(display) => display,
                Err(error) => terminal_record_notice(locale, &format!("{error:#}")),
            },
            Err(error) => present_fallback_failure(
                boundary_shell,
                config,
                identity,
                pack_context,
                result,
                &format!("{error:#}"),
            ),
        },
        Err(sheet_error) => {
            let notice = sheet_unsaved_notice(locale, &sheet_error);
            match boundary_shell.present_terminal_with_unmeasured_complete(
                sheet.markdown.clone(),
                sheet.full,
                sheet.section5.clone(),
                unmeasured_complete,
            ) {
                Ok(terminal) => match super::present_and_record_terminal(
                    config,
                    identity,
                    terminal,
                    pack_context,
                    SheetRecord::Unsaved {
                        error: sheet_error.clone(),
                    },
                ) {
                    Ok(display) => format!("{notice}\n\n{display}"),
                    Err(error) => {
                        format!(
                            "{notice}\n\n{}",
                            terminal_record_notice(locale, &format!("{error:#}"))
                        )
                    }
                },
                Err(error) => {
                    let fallback = present_fallback_failure(
                        boundary_shell,
                        config,
                        identity,
                        pack_context,
                        result,
                        &format!("{error:#}"),
                    );
                    format!("{notice}\n\n{fallback}")
                }
            }
        }
    }
}

pub(crate) fn present_dispatched_outcome(
    boundary_shell: &mut BoundaryShell,
    config: &Config,
    identity: &ConfirmationIdentity,
    pack_context: &ReplPackContext,
    result: &anyhow::Result<String>,
    outcome: SheetOutcome,
) -> String {
    match outcome {
        SheetOutcome::Ready {
            sheet,
            unmeasured_complete,
            persisted,
        } => present_with_sheet(
            boundary_shell,
            config,
            identity,
            pack_context,
            result,
            &sheet,
            unmeasured_complete,
            persisted,
        ),
        SheetOutcome::BuildFailed(error) => present_fallback_failure(
            boundary_shell,
            config,
            identity,
            pack_context,
            result,
            &error,
        ),
    }
}

pub(crate) fn result_error_text(result: &anyhow::Result<String>) -> String {
    result
        .as_ref()
        .err()
        .map(|error| format!("{error:#}"))
        .unwrap_or_else(|| "the run did not start".to_string())
}

/// Protect the current event stream so a process exit after a failed
/// confirmation closes it with the recorded failure instead of a completed run.
pub(crate) fn protect_current_stream(config: &Config) {
    if let Some(path) = config.eval_events_path.clone() {
        super::run_exit::protect_rotation(None, config, &path, config);
    }
}

#[derive(Debug, Clone)]
pub(crate) enum SheetRecord {
    Saved(PathBuf),
    Unsaved { error: String },
}

impl From<&Path> for SheetRecord {
    fn from(path: &Path) -> Self {
        Self::Saved(path.to_path_buf())
    }
}

impl From<&PathBuf> for SheetRecord {
    fn from(path: &PathBuf) -> Self {
        Self::Saved(path.clone())
    }
}

impl From<PathBuf> for SheetRecord {
    fn from(path: PathBuf) -> Self {
        Self::Saved(path)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::planner::adjudication::contract::IntentId;
    use crate::planner::profile::ProfileId;
    use crate::providers::{AssistantReply, ChatClient};
    use crate::state::ConversationMessage;
    use crate::tools::registry::ToolSpec;
    use crate::tui::boundary_shell::ambiguity::{
        ClassifierProvenance, ProposalStatus, RouteProposal,
    };
    use crate::tui::boundary_shell::confirmation::{ExecutionPins, PackSelection};
    use crate::tui::boundary_shell::family_catalog::TaskFamilyId;
    use crate::tui::boundary_shell::route::{RouteBasis, RouteCandidate};
    use clap::Parser;

    use super::super::pack_selection::ReplPackContext;

    fn proposal() -> RouteProposal {
        RouteProposal {
            selected: Some(RouteCandidate {
                profile: ProfileId::PythonCli,
                intent: IntentId::Create,
                family: TaskFamilyId::Filter,
                bases: vec![RouteBasis {
                    rule: "fixture",
                    observation: "python CLI filter".to_string(),
                }],
                contract_ref: "docs/python-cli-profile-contract.md",
            }),
            alternatives: Vec::new(),
            classifier: ClassifierProvenance {
                used: false,
                provider: "ollama".to_string(),
                model: "planner".to_string(),
                prompt_version: "fixture",
                candidate_keys: Vec::new(),
                raw_response_hash: None,
                parse_reason: "deterministic_unique".to_string(),
            },
            status: ProposalStatus::AwaitingConfirmation,
            confirmation_required: true,
        }
    }

    fn pins() -> ExecutionPins {
        ExecutionPins {
            planner_provider: "ollama".to_string(),
            planner_model: "planner".to_string(),
            executor_provider: "ollama".to_string(),
            executor_model: "executor".to_string(),
            preset: "profile".to_string(),
            think: None,
            openai_compatible_base_url: None,
            openai_compatible_context_budget: None,
        }
    }

    #[derive(Clone)]
    struct CountingPlanner {
        calls: Arc<AtomicUsize>,
    }

    impl CountingPlanner {
        fn new() -> Self {
            Self {
                calls: Arc::new(AtomicUsize::new(0)),
            }
        }
    }

    impl ChatClient for CountingPlanner {
        fn label(&self) -> &str {
            "counting-planner"
        }

        fn boxed_clone(&self) -> Box<dyn ChatClient> {
            Box::new(Self {
                calls: Arc::clone(&self.calls),
            })
        }

        fn chat(
            &mut self,
            _model: &str,
            _messages: &[ConversationMessage],
            _tools: &[ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(AssistantReply::text("unexpected"))
        }
    }

    fn test_config(root: &Path) -> Config {
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let workspace = workspace.canonicalize().unwrap();
        let mut config = Config::from_cli(crate::cli::Cli::parse_from([
            "commandagent",
            "--cwd",
            workspace.to_str().unwrap(),
            "--state-dir",
            root.join("state").to_str().unwrap(),
            "--provider",
            "ollama",
            "--model",
            "executor",
            "--planner-provider",
            "ollama",
            "--planner-model",
            "planner",
            "--no-preset",
        ]))
        .unwrap();
        config.eval_events_path = Some(workspace.join(".commandagent/runs/run-1/events.jsonl"));
        config
    }

    fn finished_shell(config: &Config) -> BoundaryShell {
        let mut shell = BoundaryShell::new(
            config.state_dir.join("boundary-confirmations"),
            config.eval_events_path.clone(),
        )
        .with_workspace_root(config.workspace_root.clone());
        let identity = shell
            .begin_gate_one(
                proposal(),
                "create the report",
                &config.workspace_root,
                pins(),
                PackSelection::None,
            )
            .unwrap()
            .clone();
        let hash = identity.card_hash().unwrap();
        shell.confirm(&hash).unwrap();
        shell.dispatch(|_| Ok("done".to_string())).unwrap();
        shell
            .present_terminal(
                "# sheet\n\n## 5. Stop reason\nfixture failure".to_string(),
                false,
                Some("fixture failure".to_string()),
            )
            .unwrap();
        shell
    }

    fn failed_shell_with_directive(config: &Config) -> (BoundaryShell, String) {
        let mut shell = finished_shell(config);
        let directive = shell
            .begin_directive("repair the report", "run-1", 1)
            .unwrap()
            .clone();
        (shell, directive.hash().to_string())
    }

    #[test]
    fn short_request_shape_follows_the_shape_table() {
        use ShortRequestShape::{NoLetterOrDigit, OneShortWord};
        for request in ["y", "ok", "yes", "fix", "はい", "了解", "作って"] {
            assert_eq!(
                short_request_shape(request),
                Some(OneShortWord),
                "{request:?}"
            );
        }
        for request in [
            "please",
            "fix bug",
            "a b",
            "y please",
            "修正して",
            "éééé",
            "12345",
            "Create a CLI tool that filters a list of files by name",
            "ファイル一覧を名前で絞り込む CLI ツールを作って",
        ] {
            assert_eq!(short_request_shape(request), None, "{request:?}");
        }
        for request in ["👍", "👍🏽", "👨‍👩‍👧", "!!!", "????????", "   ", ""] {
            assert_eq!(
                short_request_shape(request),
                Some(NoLetterOrDigit),
                "{request:?}"
            );
        }
        assert_eq!(short_request_shape("123"), Some(OneShortWord));
        assert_eq!(short_request_shape("  y  "), Some(OneShortWord));
        assert_eq!(short_request_shape(" y "), Some(OneShortWord));
        // Three decomposed graphemes are six code points: counting code points
        // would let this short non-request through.
        assert_eq!(
            short_request_shape("e\u{301}x\u{301}y\u{301}"),
            Some(OneShortWord)
        );
        assert_eq!(
            short_request_shape("e\u{301}x\u{301}y\u{301}z\u{301}"),
            None
        );
        // Decomposed dakuten/accents count as graphemes too.
        assert_eq!(
            short_request_shape("か\u{3099}き\u{3099}く\u{3099}"),
            Some(OneShortWord)
        );
        assert_eq!(
            short_request_shape("か\u{3099}き\u{3099}く\u{3099}け\u{3099}"),
            None
        );
        // Decomposed accents (é = e + combining acute): three visible refused.
        assert_eq!(
            short_request_shape("e\u{301}e\u{301}e\u{301}"),
            Some(OneShortWord)
        );
        assert_eq!(
            short_request_shape("e\u{301}e\u{301}e\u{301}e\u{301}"),
            None
        );
        // Emoji are refused for having no letter or digit regardless of their
        // grapheme or code-point count.
        assert_eq!(short_request_shape("👍👍👍👍"), Some(NoLetterOrDigit));
        // `--pack` is stripped by the parser before this rule.
        let parsed = crate::tui::slash::parse_inline_request("y --pack foo@1").unwrap();
        assert_eq!(short_request_shape(&parsed.request), Some(OneShortWord));
        assert!(
            crate::tui::slash::parse_inline_request("\"\"").is_err(),
            "empty quotes stay on the existing parse-refusal branch"
        );
    }

    #[test]
    fn short_request_shape_is_shape_only_and_has_no_word_list() {
        let source = source_of_keep_open();
        let body = extract_function_body(&source, "pub(crate) fn short_request_shape(")
            .expect("shape function body must be extractable");
        for needle in [
            "matches!",
            "\"y\"",
            "\"ok\"",
            "\"yes\"",
            "\"はい\"",
            "\"了解\"",
        ] {
            assert!(
                !body.contains(needle),
                "the shape rule must not key on words: {needle}"
            );
        }
        // Equal shape inputs give equal results, distinct shape classes differ.
        assert_eq!(
            short_request_shape("y"),
            short_request_shape("ok"),
            "same shape"
        );
        assert_ne!(
            short_request_shape("y"),
            short_request_shape("!!!"),
            "letters versus no letter"
        );
    }

    #[test]
    fn guard_one_refuses_without_writing_events_or_records() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(temp.path());
        let shell = finished_shell(&config);
        assert!(matches!(shell.state(), BoundaryState::FailureReady(_)));
        let events = config.eval_events_path.clone().unwrap();
        let original = std::fs::read(&events).unwrap();
        assert!(
            !original.is_empty(),
            "the finished run has a recorded stream"
        );
        let entries_before = std::fs::read_dir(events.parent().unwrap()).unwrap().count();

        for request in ["y", "ok", "はい", "   "] {
            let refusal =
                short_request_refusal(request, shell.state(), GateOneLocale::En, false, true)
                    .expect("short request refused");
            assert!(refusal.contains("not a request"), "{refusal}");
        }
        assert_eq!(std::fs::read(&events).unwrap(), original);
        assert_eq!(
            std::fs::read_dir(events.parent().unwrap()).unwrap().count(),
            entries_before
        );
        assert!(!String::from_utf8_lossy(&original).contains("\"route_refused\""));
        assert_eq!(
            short_request_refusal("fix bug", shell.state(), GateOneLocale::En, false, true),
            None
        );
    }

    #[test]
    fn guard_one_function_has_no_event_emit_or_events_path() {
        let source = source_of_keep_open();
        let body = extract_function_body(&source, "pub(crate) fn short_request_refusal(")
            .expect("guard (1) function body must be extractable");
        for needle in ["emit_route_refused", "eval_events", "events_path"] {
            assert!(
                !body.contains(needle),
                "guard (1) must not touch events: {needle}\n{body}"
            );
        }
    }

    #[test]
    fn guard_one_keeps_awaiting_states_and_does_not_create_cards() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(temp.path());

        // Awaiting Gate 1 card: state identical, card still confirmable.
        let mut shell = BoundaryShell::new(
            config.state_dir.join("boundary-confirmations"),
            config.eval_events_path.clone(),
        )
        .with_workspace_root(config.workspace_root.clone());
        shell
            .begin_gate_one(
                proposal(),
                "create the report",
                &config.workspace_root,
                pins(),
                PackSelection::None,
            )
            .unwrap();
        let before = format!("{:?}", shell.state());
        let card_hash =
            crate::tui::boundary_shell::interactive_confirm::awaiting_confirmation_hash(
                shell.state(),
            )
            .unwrap()
            .to_string();
        for locale in [GateOneLocale::En, GateOneLocale::Ja] {
            let refusal = short_request_refusal("ok", shell.state(), locale, false, true).unwrap();
            assert!(refusal.contains("/confirm <hash>"), "{refusal}");
            match locale {
                GateOneLocale::En => {
                    assert!(
                        refusal.contains("Gate 1 card is still waiting"),
                        "{refusal}"
                    );
                }
                GateOneLocale::Ja => {
                    assert!(
                        refusal.contains("Gate 1 の確認カードはまだ待機中です"),
                        "{refusal}"
                    );
                }
            }
        }
        assert_eq!(format!("{:?}", shell.state()), before);
        shell.confirm(&card_hash).unwrap();
        assert!(matches!(shell.state(), BoundaryState::Confirmed(_)));
    }

    #[test]
    fn guard_one_keeps_directive_awaiting_and_shows_the_actual_hash() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(temp.path());
        let (shell, directive_hash) = failed_shell_with_directive(&config);
        assert!(matches!(
            shell.state(),
            BoundaryState::AwaitingDirectiveConfirmation { .. }
        ));
        let before = format!("{:?}", shell.state());
        for locale in [GateOneLocale::En, GateOneLocale::Ja] {
            let refusal =
                short_request_refusal("はい", shell.state(), locale, false, true).unwrap();
            assert!(
                refusal.contains(&format!("/confirm-directive {directive_hash}")),
                "{refusal}"
            );
        }
        assert_eq!(format!("{:?}", shell.state()), before);
        let mut shell = shell;
        shell.confirm_directive(&directive_hash).unwrap();
        assert!(matches!(
            shell.state(),
            BoundaryState::DirectiveConfirmed { .. }
        ));
    }

    #[test]
    fn guard_one_refuses_generic_profile_short_input_before_any_card() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let config = Config::from_cli(crate::cli::Cli::parse_from([
            "commandagent",
            "--cwd",
            workspace.to_str().unwrap(),
            "--profile",
            "generic",
            "--state-dir",
            temp.path().join("state").to_str().unwrap(),
            "--provider",
            "ollama",
            "--model",
            "executor",
            "--planner-model",
            "planner",
            "--no-preset",
        ]))
        .unwrap();
        let state = BoundaryState::Collecting;
        for _ in 0..2 {
            assert!(short_request_refusal("y", &state, GateOneLocale::En, false, true).is_some());
            assert!(
                crate::tui::boundary_shell::interactive_confirm::awaiting_confirmation_hash(&state)
                    .is_none()
            );
        }
        assert!(config.profile_explicit);
    }

    #[test]
    fn rephrased_request_passes_the_guard_and_reaches_gate_one_in_both_locales() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(temp.path());
        let cases = [
            (
                GateOneLocale::En,
                "作って",
                "Create a CLI tool that filters a list of files by name",
            ),
            (
                GateOneLocale::Ja,
                "作って",
                "ファイル一覧を名前で絞り込む CLI ツールを作って",
            ),
        ];
        for (locale, too_short, rephrased) in cases {
            let first =
                short_request_refusal(too_short, &BoundaryState::Collecting, locale, false, true)
                    .expect("first input refused");
            match locale {
                GateOneLocale::En => {
                    assert!(
                        first.contains("what to create, fix, or investigate"),
                        "{first}"
                    );
                    assert!(
                        first.contains("Create a CLI tool that filters a list of files by name"),
                        "{first}"
                    );
                }
                GateOneLocale::Ja => {
                    assert!(first.contains("作る・直す・調べたい内容"), "{first}");
                    assert!(
                        first.contains("ファイル一覧を名前で絞り込む CLI ツールを作って"),
                        "{first}"
                    );
                }
            }
            let context =
                ReplPackContext::new(config.workspace_root.clone(), None).with_locale(locale);
            let parsed = crate::tui::slash::parse_inline_request(rephrased).unwrap();
            assert_eq!(short_request_shape(&parsed.request), None);
            let planner = CountingPlanner::new();
            let routed = super::super::route_gate_one(
                &config,
                &context,
                &parsed,
                &mut planner.clone(),
                &|| false,
            );
            assert!(
                routed.is_ok(),
                "{locale:?}: rephrased request must reach Gate 1: {routed:?}"
            );
            let (route_proposal, _pack) = routed.unwrap();
            assert!(route_proposal.selected.is_some());
        }
    }

    #[test]
    fn notices_are_localized_and_say_what_happened() {
        let restored = RestoreOutcome {
            restored: true,
            error: None,
        };
        let missing = RestoreOutcome {
            restored: false,
            error: None,
        };
        let failed = RestoreOutcome {
            restored: false,
            error: Some("rebuild failed".to_string()),
        };
        for locale in [GateOneLocale::En, GateOneLocale::Ja] {
            let gate = confirmation_transcript_notice(
                locale,
                ConfirmationKind::GateOne,
                "disk",
                &restored,
            );
            let directive = confirmation_transcript_notice(
                locale,
                ConfirmationKind::Directive,
                "disk",
                &restored,
            );
            let no_claim =
                confirmation_transcript_notice(locale, ConfirmationKind::GateOne, "disk", &missing);
            let dispatch = dispatch_not_started_notice(locale, "refused", &restored);
            let dispatch_no_claim = dispatch_not_started_notice(locale, "refused", &missing);
            let sheet = sheet_unsaved_notice(locale, "read-only");
            let terminal = terminal_record_notice(locale, "is a directory");
            let proposal = proposal_record_notice(locale, ProposalKind::GateOne, "is a directory");
            let continuation = directive_continuation_refusal(locale, "refusal text", &restored);
            let rollback_failed = dispatch_not_started_notice(locale, "refused", &failed);
            match locale {
                GateOneLocale::En => {
                    assert!(gate.contains("the run was not started"), "{gate}");
                    assert!(gate.contains("request was rolled back"), "{gate}");
                    assert!(
                        directive.contains("directive was not dispatched"),
                        "{directive}"
                    );
                    assert!(!no_claim.contains("rolled back"), "{no_claim}");
                    assert!(dispatch.contains("the run was not started"), "{dispatch}");
                    assert!(dispatch.contains("request was rolled back"), "{dispatch}");
                    assert!(
                        !dispatch_no_claim.contains("rolled back"),
                        "{dispatch_no_claim}"
                    );
                    assert!(
                        sheet.contains("acceptance sheet could not be saved"),
                        "{sheet}"
                    );
                    assert!(
                        terminal.contains("terminal result could not be recorded"),
                        "{terminal}"
                    );
                    assert!(
                        terminal.contains("that transcript entry is missing"),
                        "{terminal}"
                    );
                    assert!(
                        proposal.contains("continuing without that record"),
                        "{proposal}"
                    );
                    assert!(continuation.contains("refusal text"), "{continuation}");
                    assert!(
                        rollback_failed.contains("Rolling back failed"),
                        "{rollback_failed}"
                    );
                    assert!(
                        !rollback_failed.contains("rolled back"),
                        "{rollback_failed}"
                    );
                    assert!(
                        post_dispatch_present_notice(locale, true, "events.jsonl", "bad")
                            .contains("the run has already started; files may have changed"),
                        "EN PRESENT-N wording"
                    );
                }
                GateOneLocale::Ja => {
                    assert!(gate.contains("実行は開始されておらず"), "{gate}");
                    assert!(gate.contains("依頼を元に戻しました"), "{gate}");
                    assert!(
                        directive.contains("directive は実行されておらず"),
                        "{directive}"
                    );
                    assert!(!no_claim.contains("元に戻"), "{no_claim}");
                    assert!(dispatch.contains("実行は開始されていません"), "{dispatch}");
                    assert!(!dispatch_no_claim.contains("元に戻"), "{dispatch_no_claim}");
                    assert!(
                        sheet.contains("受け入れシートを保存できませんでした"),
                        "{sheet}"
                    );
                    assert!(
                        terminal.contains("最終結果を boundary transcript に記録できませんでした"),
                        "{terminal}"
                    );
                    assert!(terminal.contains("その記録が欠けています"), "{terminal}");
                    assert!(!terminal.contains("上に表示"), "{terminal}");
                    assert!(
                        proposal.contains("Gate 1 の提案を boundary transcript"),
                        "{proposal}"
                    );
                    assert!(!proposal.contains("提案 を"), "{proposal}");
                    assert!(proposal.contains("その記録なしで続けます"), "{proposal}");
                    assert!(continuation.contains("refusal text"), "{continuation}");
                    assert!(
                        rollback_failed.contains("元に戻す操作に失敗しました"),
                        "{rollback_failed}"
                    );
                    assert!(
                        post_dispatch_present_notice(locale, false, "events.jsonl", "bad")
                            .contains(
                                "実行はすでに始まっており、ファイルが変更されている可能性があります"
                            ),
                        "JA PRESENT-N wording"
                    );
                }
            }
        }
    }

    #[test]
    fn card_failure_notice_masks_the_previous_card_request_text() {
        for locale in [GateOneLocale::En, GateOneLocale::Ja] {
            crate::sensitive_data::reset_scopes_for_tests();
            let temp = tempfile::tempdir().unwrap();
            let config = test_config(temp.path());
            let mut shell = BoundaryShell::new(
                config.state_dir.join("boundary-confirmations"),
                config.eval_events_path.clone(),
            )
            .with_workspace_root(config.workspace_root.clone());
            let request_marker = "SYNTHETIC_REQUEST_MARKER_1617";
            let cause_marker = "SYNTHETIC_CAUSE_MARKER_1617";
            let mut catalog = crate::sensitive_data::SecretCatalog::new();
            catalog
                .register_credential("SYNTHETIC_REQUEST_KEY", request_marker)
                .unwrap();
            catalog
                .register_credential("SYNTHETIC_CAUSE_KEY", cause_marker)
                .unwrap();
            let scope = crate::sensitive_data::install_scope(
                catalog,
                Some(&config.workspace_root),
                config.eval_events_path.as_deref(),
            );
            shell
                .begin_gate_one(
                    proposal(),
                    format!("create the {request_marker} report"),
                    &config.workspace_root,
                    pins(),
                    PackSelection::None,
                )
                .unwrap();
            let state = shell.state().clone();
            let card_hash = match &state {
                BoundaryState::AwaitingConfirmation { card_hash, .. } => card_hash.clone(),
                other => panic!("unexpected state: {other:?}"),
            };
            let outcome = RestoreOutcome {
                restored: true,
                error: None,
            };
            let cause = format!("bad card ({cause_marker})");
            let modes = [
                (true, false, true),   // compact terminal card
                (true, true, false),   // full strict card
                (false, false, false), // full non-terminal card
            ];
            for (interactive_tty, strict, compact) in modes {
                let context = localized_context(&config, locale);
                let notice = card_failure_notice(
                    &config,
                    &context,
                    strict,
                    interactive_tty,
                    &cause,
                    &outcome,
                    &state,
                );
                assert!(
                    !notice.contains(request_marker),
                    "the request text leaked: {notice}"
                );
                assert!(
                    !notice.contains(cause_marker),
                    "the cause text leaked: {notice}"
                );
                assert!(notice.contains(&card_hash), "{notice}");
                let answer = gate_one_answer_line(locale, strict, interactive_tty, &card_hash);
                assert!(notice.contains(&answer), "{notice}");
                let expected_title = if compact {
                    locale.copy().compact_title
                } else {
                    locale.copy().title
                };
                assert_eq!(notice.lines().next(), Some(expected_title), "{notice}");
                if compact {
                    assert!(
                        !notice.contains(locale.copy().confirmation_id_heading),
                        "{notice}"
                    );
                } else {
                    assert!(
                        notice.contains(locale.copy().confirmation_id_heading),
                        "{notice}"
                    );
                }
                match locale {
                    GateOneLocale::En => {
                        assert!(notice.contains("this request was rolled back"), "{notice}");
                        assert!(
                            notice.contains("previous Gate 1 card still waits"),
                            "{notice}"
                        );
                        assert!(
                            notice.contains(
                                "Fix the request and send it again if this was a new request"
                            ),
                            "{notice}"
                        );
                        assert!(notice.contains("bad card"), "{notice}");
                    }
                    GateOneLocale::Ja => {
                        assert!(notice.contains("この依頼は元に戻しました"), "{notice}");
                        assert!(
                            notice.contains("前の Gate 1 カードはまだ待機中です"),
                            "{notice}"
                        );
                        assert!(
                            notice
                                .contains("新しい依頼だった場合は、依頼を直して送り直してください"),
                            "{notice}"
                        );
                        assert!(notice.contains("bad card"), "{notice}");
                    }
                }
            }
            // After the notice, `y` still confirms card A with the same hash.
            // Drop the test's registered values first so the confirmation
            // record's own secret guard accepts the fixture request.
            drop(scope);
            crate::sensitive_data::reset_scopes_for_tests();
            let input = crate::tui::boundary_shell::interactive_confirm::handle_gate_one_input(
                "y",
                "y",
                Some(&card_hash),
                false,
                true,
                false,
            );
            let crate::tui::boundary_shell::interactive_confirm::GateOneInput::Confirm {
                supplied_hash,
            } = input
            else {
                panic!("y must confirm the awaiting card, got {input:?}");
            };
            let resolved =
                super::super::resolve_confirmation_hash(shell.state(), &supplied_hash, false)
                    .unwrap();
            assert_eq!(resolved, card_hash);
            let confirmed = shell.confirm(&resolved).unwrap();
            assert_eq!(confirmed.card_hash(), card_hash);
            crate::sensitive_data::reset_scopes_for_tests();
        }
    }

    #[test]
    fn card_failure_notice_masks_unregistered_secret_like_value() {
        for locale in [GateOneLocale::En, GateOneLocale::Ja] {
            crate::sensitive_data::reset_scopes_for_tests();
            let temp = tempfile::tempdir().unwrap();
            let config = test_config(temp.path());
            let mut shell = BoundaryShell::new(
                config.state_dir.join("boundary-confirmations"),
                config.eval_events_path.clone(),
            )
            .with_workspace_root(config.workspace_root.clone());
            let body = "x".repeat(16);
            let unregistered = format!("{}{}{}", "s", "k", format!("-runtime-{body}"));
            assert!(unregistered.starts_with(&["s", "k", "-"].concat()));
            shell
                .begin_gate_one(
                    proposal(),
                    format!("create the {unregistered} report"),
                    &config.workspace_root,
                    pins(),
                    PackSelection::None,
                )
                .unwrap();
            let state = shell.state().clone();
            let outcome = RestoreOutcome {
                restored: true,
                error: None,
            };
            let context = localized_context(&config, locale);
            let notice =
                card_failure_notice(&config, &context, false, true, "bad card", &outcome, &state);
            assert!(
                !notice.contains(&unregistered),
                "the unregistered value leaked: {notice}"
            );
            assert!(notice.contains(crate::sensitive_data::REDACTED), "{notice}");
        }
    }

    #[test]
    fn card_failure_notice_without_previous_card_render_keeps_no_request_text() {
        for locale in [GateOneLocale::En, GateOneLocale::Ja] {
            crate::sensitive_data::reset_scopes_for_tests();
            let temp = tempfile::tempdir().unwrap();
            let config = test_config(temp.path());
            let mut shell = BoundaryShell::new(
                config.state_dir.join("boundary-confirmations"),
                config.eval_events_path.clone(),
            )
            .with_workspace_root(config.workspace_root.clone());
            let withheld_request = "create the withheld request sentinel";
            shell
                .begin_gate_one(
                    proposal(),
                    withheld_request,
                    &config.workspace_root,
                    pins(),
                    PackSelection::None,
                )
                .unwrap();
            let mut broken = shell.state().clone();
            let BoundaryState::AwaitingConfirmation {
                identity,
                card_hash,
            } = &mut broken
            else {
                panic!("unexpected state: {broken:?}");
            };
            let card_hash = card_hash.clone();
            assert_eq!(identity.request, withheld_request);
            identity.pins.planner_model.clear();
            let outcome = RestoreOutcome {
                restored: true,
                error: None,
            };
            let cause_marker = "SYNTHETIC_CAUSE_MARKER_1617";
            let mut catalog = crate::sensitive_data::SecretCatalog::new();
            catalog
                .register_credential("SYNTHETIC_CAUSE_KEY", cause_marker)
                .unwrap();
            let _scope = crate::sensitive_data::install_scope(
                catalog,
                Some(&config.workspace_root),
                config.eval_events_path.as_deref(),
            );
            let body = "x".repeat(16);
            let unregistered = format!("{}{}{}", "s", "k", format!("-runtime-{body}"));
            let first_cause = format!("first cause ({cause_marker}) ({unregistered})");
            let context = localized_context(&config, locale);
            let notice = card_failure_notice(
                &config,
                &context,
                false,
                true,
                &first_cause,
                &outcome,
                &broken,
            );
            assert!(
                !notice.contains(withheld_request),
                "the request text leaked: {notice}"
            );
            assert!(!notice.contains("create the"), "{notice}");
            assert!(!notice.contains("first cause"), "{notice}");
            assert!(!notice.contains(cause_marker), "{notice}");
            assert!(!notice.contains(&unregistered), "{notice}");
            assert!(!notice.contains("planner_model"), "{notice}");
            assert!(!notice.contains("conversational omission"), "{notice}");
            assert!(notice.contains(&card_hash), "{notice}");
            let answer = gate_one_answer_line(locale, false, true, &card_hash);
            assert!(notice.contains(&answer), "{notice}");
            match locale {
                GateOneLocale::En => {
                    assert!(
                        notice.contains("previous Gate 1 card still waits"),
                        "{notice}"
                    );
                    assert!(
                        notice.contains("it could not be rendered either"),
                        "{notice}"
                    );
                    assert!(
                        notice.contains("details are not shown because they could not be masked"),
                        "{notice}"
                    );
                }
                GateOneLocale::Ja => {
                    assert!(
                        notice.contains("前の Gate 1 カードはまだ待機中です"),
                        "{notice}"
                    );
                    assert!(
                        notice.contains("そのカードも表示できませんでした"),
                        "{notice}"
                    );
                    assert!(
                        notice.contains("詳細は伏せ字にできないため表示しません"),
                        "{notice}"
                    );
                }
            }
            crate::sensitive_data::reset_scopes_for_tests();
        }
    }

    #[test]
    fn card_failure_notice_covers_settled_and_missing_snapshots() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(temp.path());
        let restored = RestoreOutcome {
            restored: true,
            error: None,
        };
        let missing = RestoreOutcome {
            restored: false,
            error: None,
        };
        let failed = RestoreOutcome {
            restored: false,
            error: Some("rebuild failed".to_string()),
        };
        let settled = BoundaryState::Collecting;
        let en_context = localized_context(&config, GateOneLocale::En);
        let en = card_failure_notice(
            &config,
            &en_context,
            false,
            true,
            "bad card",
            &restored,
            &settled,
        );
        assert!(en.contains("request was rolled back"), "{en}");
        assert!(en.contains("Fix the request and send it again"), "{en}");
        let no_claim = card_failure_notice(
            &config,
            &en_context,
            false,
            true,
            "bad card",
            &missing,
            &settled,
        );
        assert!(!no_claim.contains("rolled back"), "{no_claim}");
        assert!(
            no_claim.contains("Fix the request and send it again"),
            "{no_claim}"
        );
        let rollback_failed = card_failure_notice(
            &config,
            &en_context,
            false,
            true,
            "bad card",
            &failed,
            &settled,
        );
        assert!(
            rollback_failed.contains("Rolling back failed"),
            "{rollback_failed}"
        );
        let ja_context = localized_context(&config, GateOneLocale::Ja);
        let ja = card_failure_notice(
            &config,
            &ja_context,
            false,
            true,
            "bad card",
            &restored,
            &settled,
        );
        assert!(ja.contains("依頼を元に戻し"), "{ja}");
        assert!(ja.contains("依頼を直して送り直してください"), "{ja}");
    }

    fn source_of_repl() -> String {
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tui/repl.rs"))
            .expect("read src/tui/repl.rs")
    }

    fn source_of_keep_open() -> String {
        std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tui/repl/keep_open.rs"),
        )
        .expect("read src/tui/repl/keep_open.rs")
    }

    fn strip_strings_and_comments(source: &str) -> String {
        let mut out = String::with_capacity(source.len());
        let mut chars = source.chars().peekable();
        let mut state = LexState::Code;
        let blank = |out: &mut String, ch: char| {
            if ch == '\n' {
                out.push('\n');
            } else {
                out.extend(std::iter::repeat_n(' ', ch.len_utf8()));
            }
        };
        while let Some(ch) = chars.next() {
            match state {
                LexState::Code => match ch {
                    '/' if chars.peek() == Some(&'/') => {
                        let next = chars.next().unwrap();
                        blank(&mut out, ch);
                        blank(&mut out, next);
                        state = LexState::LineComment;
                    }
                    '/' if chars.peek() == Some(&'*') => {
                        let next = chars.next().unwrap();
                        blank(&mut out, ch);
                        blank(&mut out, next);
                        state = LexState::BlockComment;
                    }
                    '"' => {
                        blank(&mut out, ch);
                        state = LexState::String;
                    }
                    '\'' => {
                        blank(&mut out, ch);
                        state = LexState::Char;
                    }
                    _ => out.push(ch),
                },
                LexState::LineComment => {
                    if ch == '\n' {
                        state = LexState::Code;
                        out.push('\n');
                    } else {
                        blank(&mut out, ch);
                    }
                }
                LexState::BlockComment => {
                    if ch == '*' && chars.peek() == Some(&'/') {
                        let next = chars.next().unwrap();
                        blank(&mut out, ch);
                        blank(&mut out, next);
                        state = LexState::Code;
                    } else {
                        blank(&mut out, ch);
                    }
                }
                LexState::String => {
                    if ch == '\\' {
                        blank(&mut out, ch);
                        if let Some(next) = chars.next() {
                            blank(&mut out, next);
                        }
                    } else if ch == '"' {
                        blank(&mut out, ch);
                        state = LexState::Code;
                    } else {
                        blank(&mut out, ch);
                    }
                }
                LexState::Char => {
                    if ch == '\\' {
                        blank(&mut out, ch);
                        if let Some(next) = chars.next() {
                            blank(&mut out, next);
                        }
                    } else if ch == '\'' {
                        blank(&mut out, ch);
                        state = LexState::Code;
                    } else {
                        blank(&mut out, ch);
                    }
                }
            }
        }
        out
    }

    enum LexState {
        Code,
        LineComment,
        BlockComment,
        String,
        Char,
    }

    /// Extract a function body by finding the named function and matching braces.
    /// The braces are matched in stripped code (same byte length as the source),
    /// then the same byte offsets are used on the original source.
    fn extract_function_body(source: &str, signature_prefix: &str) -> Option<String> {
        let start = source.find(signature_prefix)?;
        let stripped = strip_strings_and_comments(source);
        assert_eq!(stripped.len(), source.len(), "placeholders preserve bytes");
        let open_rel = stripped[start..].find('{')?;
        let open = start + open_rel;
        let mut depth = 0usize;
        for (index, ch) in stripped.char_indices() {
            if index < open {
                continue;
            }
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(source[open..=index].to_string());
                    }
                }
                _ => {}
            }
        }
        None
    }

    #[test]
    fn guard_one_is_called_before_begin_and_route_in_the_plain_request_branch() {
        let source = source_of_repl();
        let function = extract_function_body(&source, "pub(crate) fn run_with_pack_context(")
            .expect("run_with_pack_context body must be extractable");
        let guard = function
            .find("keep_open::short_request_refusal(")
            .expect("plain request guard must be called");
        let begin = function
            .find("next_request::BeginKind::PlainRequest")
            .expect("PlainRequest begin must exist");
        let route = function
            .find("route_gate_one_with_profile_and_note(")
            .expect("route call must exist");
        assert!(guard < begin, "guard must run before begin");
        assert!(guard < route, "guard must run before route steering");
        assert!(
            function.find("parse_inline_request(line)").unwrap() < guard,
            "guard must run after parse_inline_request"
        );
    }

    #[test]
    fn repl_loop_question_marks_are_only_terminal_output_or_readline() {
        let source = source_of_repl();
        let function = extract_function_body(&source, "pub(crate) fn run_with_pack_context(")
            .expect("run_with_pack_context body must be extractable");
        let stripped_full = strip_strings_and_comments(&function);
        let loop_start = stripped_full.find("loop {").expect("loop present");
        let loop_code = &stripped_full[loop_start..];
        let loop_source = &function[loop_start..];

        // Verify same lengths so offsets line up; strings were replaced 1:1.
        assert_eq!(loop_code.len(), loop_source.len());

        let bytes = loop_code.as_bytes();
        let mut question_positions = Vec::new();
        for (index, byte) in bytes.iter().enumerate() {
            if *byte == b'?' {
                question_positions.push(index);
            }
        }
        assert!(!question_positions.is_empty(), "the loop has output calls");
        for pos in question_positions {
            let statement = enclosing_statement(loop_code, pos);
            assert!(
                allowed_question_statement(&statement),
                "unexpected `?` in REPL loop: {statement}"
            );
        }
        for needle in ["return Err", "bail!", "unwrap()", "expect("] {
            for offset in loop_code.match_indices(needle).map(|(index, _)| index) {
                let snippet = line_at(loop_code, offset);
                assert!(
                    allowed_non_output_site(needle, snippet),
                    "unexpected `{needle}` in REPL loop: {snippet}"
                );
            }
        }
    }

    fn line_at(code: &str, offset: usize) -> &str {
        let start = code[..offset]
            .rfind('\n')
            .map(|index| index + 1)
            .unwrap_or(0);
        let end = code[offset..]
            .find('\n')
            .map(|index| offset + index)
            .unwrap_or(code.len());
        &code[start..end]
    }

    fn enclosing_statement(code: &str, pos: usize) -> String {
        let bytes = code.as_bytes();
        let mut depth = 0i32;
        let mut start = 0usize;
        for index in (0..pos).rev() {
            match bytes[index] {
                b')' | b']' => depth += 1,
                b'(' | b'[' => {
                    if depth == 0 {
                        // If a paren opens the statement, keep scanning to its head.
                        continue;
                    }
                    depth -= 1;
                }
                b';' | b'{' | b'}' if depth == 0 => {
                    start = index + 1;
                    break;
                }
                _ => {}
            }
        }
        let statement = &code[start..pos];
        // Keep only the call head; the head tells us which function is queried.
        statement.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn allowed_question_statement(statement: &str) -> bool {
        [
            "render_and_remember(",
            "render_command_result(",
            "renderer.render_assistant(",
        ]
        .iter()
        .any(|allowed| statement.contains(allowed))
    }

    fn allowed_non_output_site(needle: &str, snippet: &str) -> bool {
        match needle {
            "return Err" => snippet.contains("Err(err) => return Err(err.into())"),
            other => panic!("unexpected `{other}` in REPL loop: {snippet}"),
        }
    }

    #[test]
    fn repl_startup_question_marks_are_only_the_listed_sites() {
        let source = source_of_repl();
        let function = extract_function_body(&source, "pub(crate) fn run_with_pack_context(")
            .expect("run_with_pack_context body must be extractable");
        let stripped = strip_strings_and_comments(&function);
        let loop_start = stripped.find("loop {").expect("loop present");
        let startup = &stripped[..loop_start];
        let allowed = [
            "resolve_from_env(",
            "validate_saved_session_resume(",
            "bail!(",
            "print_startup_banner(",
            "build_run(",
            "ReplEditor::new(",
        ];
        for (offset, _) in startup.match_indices('?') {
            let statement = enclosing_statement(startup, offset);
            assert!(
                allowed.iter().any(|item| statement.contains(item)),
                "unexpected startup `?`: {statement}"
            );
        }
        for (offset, _) in startup.match_indices("bail!(") {
            let snippet = line_at(startup, offset);
            assert!(
                snippet.trim_start().starts_with("bail!("),
                "unexpected startup bail: {snippet}"
            );
        }
        for (offset, _) in startup.match_indices("return Err") {
            let snippet = line_at(startup, offset);
            assert!(
                allowed.iter().any(|item| snippet.contains(item)),
                "unexpected startup return Err: {snippet}"
            );
        }
    }

    #[test]
    fn post_dispatch_messages_never_say_cancelled_or_rolled_back() {
        for locale in [GateOneLocale::En, GateOneLocale::Ja] {
            for succeeded in [true, false] {
                let notice =
                    post_dispatch_present_notice(locale, succeeded, "events.jsonl", "boom");
                let double = post_dispatch_present_double_failure_notice(
                    locale,
                    succeeded,
                    "events.jsonl",
                    "boom",
                    "fallback failed",
                );
                for text in [notice, double] {
                    assert!(!text.contains("cancelled"), "{text}");
                    assert!(!text.contains("rolled back"), "{text}");
                    assert!(!text.contains("canceled"), "{text}");
                    match locale {
                        GateOneLocale::En => {
                            assert!(text.contains("already started"), "{text}");
                            assert!(text.contains("files may have changed"), "{text}");
                        }
                        GateOneLocale::Ja => {
                            assert!(text.contains("実行はすでに始まっており"), "{text}");
                            assert!(
                                text.contains("ファイルが変更されている可能性があります"),
                                "{text}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn fallback_failure_sheet_is_not_full_and_names_the_reason() {
        let sheet = fallback_failure_sheet("the result was not shown");
        assert!(!sheet.full);
        assert_eq!(sheet.section5.as_deref(), Some("the result was not shown"));
        assert!(sheet.markdown.contains("## 5. Stop reason"));
        assert!(sheet.markdown.contains("the result was not shown"));
    }

    fn running_shell(config: &Config) -> (BoundaryShell, ConfirmationIdentity) {
        let mut shell = BoundaryShell::new(
            config.state_dir.join("boundary-confirmations"),
            config.eval_events_path.clone(),
        )
        .with_workspace_root(config.workspace_root.clone());
        let identity = shell
            .begin_gate_one(
                proposal(),
                "create the report",
                &config.workspace_root,
                pins(),
                PackSelection::None,
            )
            .unwrap()
            .clone();
        let hash = identity.card_hash().unwrap();
        shell.confirm(&hash).unwrap();
        shell.dispatch(|_| Ok("run result".to_string())).unwrap();
        assert!(matches!(
            shell.state(),
            crate::tui::boundary_shell::BoundaryState::Running { .. }
        ));
        (shell, identity)
    }

    fn localized_context(config: &Config, locale: GateOneLocale) -> ReplPackContext {
        ReplPackContext::new(config.workspace_root.clone(), None).with_locale(locale)
    }

    #[test]
    fn post_dispatch_sheet_build_failure_shows_reason_without_rollback() {
        for locale in [GateOneLocale::En, GateOneLocale::Ja] {
            let temp = tempfile::tempdir().unwrap();
            let config = test_config(temp.path());
            let (mut shell, identity) = running_shell(&config);
            let context = localized_context(&config, locale);
            let result: anyhow::Result<String> = Err(anyhow::anyhow!("run failed"));
            let display = present_dispatched_outcome(
                &mut shell,
                &config,
                &identity,
                &context,
                &result,
                SheetOutcome::BuildFailed("sheet generation failed".to_string()),
            );
            match locale {
                GateOneLocale::En => {
                    assert!(display.contains("the run has already started"), "{display}");
                    assert!(display.contains("files may have changed"), "{display}");
                    assert!(display.contains("Command: failed"), "{display}");
                    assert!(display.contains("sheet generation failed"), "{display}");
                    assert!(!display.contains("cancelled"), "{display}");
                    assert!(!display.contains("rolled back"), "{display}");
                }
                GateOneLocale::Ja => {
                    assert!(display.contains("実行はすでに始まっており"), "{display}");
                    assert!(
                        display.contains("ファイルが変更されている可能性があります"),
                        "{display}"
                    );
                    assert!(display.contains("コマンド: 失敗"), "{display}");
                    assert!(display.contains("sheet generation failed"), "{display}");
                    assert!(!display.contains("キャンセル"), "{display}");
                    assert!(!display.contains("元に戻"), "{display}");
                }
            }
            let events = config
                .eval_events_path
                .as_ref()
                .unwrap()
                .display()
                .to_string();
            assert!(display.contains(&events), "{display}");
            assert!(
                matches!(
                    shell.state(),
                    crate::tui::boundary_shell::BoundaryState::FailureReady(_)
                ),
                "{:?}",
                shell.state()
            );
            let transcript =
                std::fs::read_to_string(config.state_dir.join("boundary-transcript.md"))
                    .unwrap_or_default();
            assert!(!transcript.contains("Sheet path:"), "{transcript}");
            assert!(
                transcript.contains("Sheet: could not be saved"),
                "{transcript}"
            );
        }
    }

    #[test]
    fn post_dispatch_sheet_write_failure_shows_the_in_memory_result() {
        for (full, expect_acceptance) in [(false, false), (true, true)] {
            let temp = tempfile::tempdir().unwrap();
            let config = test_config(temp.path());
            let (mut shell, identity) = running_shell(&config);
            let context = localized_context(&config, GateOneLocale::En);
            let result: anyhow::Result<String> = Ok("run result".to_string());
            let sheet = GeneratedSheet {
                markdown: format!(
                    "# D-3c acceptance sheet\n\n## 2. Terminal projection\n\n- Status: {}\n\n## 5. Stop reason\n\nrun outcome\n",
                    if full { "passed" } else { "failed" }
                ),
                full,
                section5: Some("run outcome".to_string()),
            };
            let outcome = SheetOutcome::Ready {
                sheet,
                unmeasured_complete: false,
                persisted: Err("disk full".to_string()),
            };
            let display = present_dispatched_outcome(
                &mut shell, &config, &identity, &context, &result, outcome,
            );
            assert!(
                display.contains("acceptance sheet could not be saved"),
                "{display}"
            );
            assert!(display.contains("disk full"), "{display}");
            assert!(
                display.contains("Gate 3") || display.contains("Gate 4"),
                "{display}"
            );
            assert!(!display.contains("blank"), "{display}");
            if expect_acceptance {
                assert!(matches!(
                    shell.state(),
                    crate::tui::boundary_shell::BoundaryState::AcceptanceReady(_)
                ));
            } else {
                assert!(matches!(
                    shell.state(),
                    crate::tui::boundary_shell::BoundaryState::FailureReady(_)
                ));
            }
            let transcript =
                std::fs::read_to_string(config.state_dir.join("boundary-transcript.md"))
                    .unwrap_or_default();
            assert!(!transcript.contains("Sheet path:"), "{transcript}");
            assert!(
                transcript.contains("Sheet: could not be saved"),
                "{transcript}"
            );
            assert!(!transcript.contains("non-existent"), "{transcript}");
        }
    }

    fn generic_proposal() -> RouteProposal {
        RouteProposal {
            selected: Some(RouteCandidate {
                profile: ProfileId::Generic,
                intent: IntentId::Create,
                family: TaskFamilyId::Unknown,
                bases: vec![RouteBasis {
                    rule:
                        crate::tui::boundary_shell::generic_route::GENERIC_UNMEASURED_FALLBACK_RULE,
                    observation: "generic".to_string(),
                }],
                contract_ref:
                    crate::tui::boundary_shell::generic_route::GENERIC_UNMEASURED_CONTRACT_REF,
            }),
            alternatives: Vec::new(),
            classifier: ClassifierProvenance {
                used: false,
                provider: "ollama".to_string(),
                model: "planner".to_string(),
                prompt_version: "fixture",
                candidate_keys: Vec::new(),
                raw_response_hash: None,
                parse_reason: "generic_fallback:no_profile_or_family_evidence".to_string(),
            },
            status: ProposalStatus::AwaitingConfirmation,
            confirmation_required: true,
        }
    }

    #[test]
    fn post_dispatch_presentation_failure_shows_failure_presentation_and_keeps_run() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(temp.path());
        let context = localized_context(&config, GateOneLocale::En);
        let result: anyhow::Result<String> = Ok("run result".to_string());
        let sheet = GeneratedSheet {
            markdown: "# D-3c acceptance sheet\n\n## 5. Stop reason\n\nok\n".to_string(),
            full: true,
            section5: Some("ok".to_string()),
        };
        // A generic profile refuses a full presentation; the fallback must show a
        // failure presentation instead of rolling back or hiding the run.
        let mut generic_shell = BoundaryShell::new(
            config.state_dir.join("boundary-confirmations"),
            config.eval_events_path.clone(),
        )
        .with_workspace_root(config.workspace_root.clone());
        let generic_identity = generic_shell
            .begin_gate_one(
                generic_proposal(),
                "create the report",
                &config.workspace_root,
                pins(),
                PackSelection::None,
            )
            .unwrap()
            .clone();
        let generic_hash = generic_identity.card_hash().unwrap();
        generic_shell.confirm(&generic_hash).unwrap();
        generic_shell
            .dispatch(|_| Ok("run result".to_string()))
            .unwrap();
        let outcome = SheetOutcome::Ready {
            sheet,
            unmeasured_complete: false,
            persisted: Ok(temp.path().join("sheet.md")),
        };
        let display = present_dispatched_outcome(
            &mut generic_shell,
            &config,
            &generic_identity,
            &context,
            &result,
            outcome,
        );
        assert!(display.contains("the run has already started"), "{display}");
        assert!(display.contains("files may have changed"), "{display}");
        assert!(
            display.contains("cannot be presented as a full acceptance"),
            "{display}"
        );
        assert!(!display.contains("cancelled"), "{display}");
        assert!(!display.contains("rolled back"), "{display}");
        assert!(matches!(
            generic_shell.state(),
            crate::tui::boundary_shell::BoundaryState::FailureReady(_)
        ));
    }

    #[test]
    fn terminal_record_failure_returns_display_and_notice_and_keeps_state() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(temp.path());
        let mut shell = BoundaryShell::new(
            config.state_dir.join("boundary-confirmations"),
            config.eval_events_path.clone(),
        )
        .with_workspace_root(config.workspace_root.clone());
        let identity = shell
            .begin_gate_one(
                proposal(),
                "create the report",
                &config.workspace_root,
                pins(),
                PackSelection::None,
            )
            .unwrap()
            .clone();
        let hash = identity.card_hash().unwrap();
        shell.confirm(&hash).unwrap();
        shell.dispatch(|_| Ok("run result".to_string())).unwrap();
        shell
            .present_terminal(
                "# sheet\n\n## 5. Stop reason\nfailed".to_string(),
                false,
                Some("failed".to_string()),
            )
            .unwrap();
        let terminal = match shell.state() {
            crate::tui::boundary_shell::BoundaryState::FailureReady(presentation) => {
                presentation.clone()
            }
            state => panic!("unexpected state: {state:?}"),
        };
        let context = localized_context(&config, GateOneLocale::En);
        let sheet_path = config.state_dir.join("sheet.md");
        let transcript_path = config.state_dir.join("boundary-transcript.md");
        std::fs::create_dir_all(&transcript_path).unwrap();
        let os_reason = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript_path)
            .unwrap_err()
            .to_string();
        assert!(!os_reason.is_empty());
        let display = super::super::present_and_record_terminal_for_test(
            &config,
            &identity,
            &terminal,
            &context,
            &sheet_path,
        )
        .unwrap();
        assert!(
            display.contains("terminal result could not be recorded"),
            "{display}"
        );
        assert!(
            display.contains("that transcript entry is missing"),
            "{display}"
        );
        assert!(
            display.contains(&transcript_path.display().to_string()),
            "{display}"
        );
        assert!(display.contains(&os_reason), "{display} / {os_reason}");
        assert!(matches!(
            shell.state(),
            crate::tui::boundary_shell::BoundaryState::FailureReady(_)
        ));
    }

    #[test]
    fn directory_transcript_notice_carries_path_and_os_reason() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(temp.path());
        let transcript_path = config.state_dir.join("boundary-transcript.md");
        std::fs::create_dir_all(&transcript_path).unwrap();
        let os_reason = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript_path)
            .unwrap_err()
            .to_string();
        let error = crate::tui::boundary_shell::transcript::append(
            &config.state_dir,
            "Gate 1 confirmation",
            "body",
        )
        .unwrap_err();
        let reason = format!("{error:#}");
        let restored = RestoreOutcome {
            restored: true,
            error: None,
        };
        for locale in [GateOneLocale::En, GateOneLocale::Ja] {
            let notice = confirmation_transcript_notice(
                locale,
                ConfirmationKind::GateOne,
                &reason,
                &restored,
            );
            assert!(
                notice.contains(&transcript_path.display().to_string()),
                "{notice}"
            );
            assert!(notice.contains(&os_reason), "{notice} / {os_reason}");
        }
    }

    #[test]
    fn result_error_text_keeps_the_full_error_chain() {
        let result: anyhow::Result<String> =
            Err(anyhow::anyhow!("inner cause").context("outer context"));
        let text = result_error_text(&result);
        assert!(text.contains("outer context"), "{text}");
        assert!(text.contains("inner cause"), "{text}");
        assert_eq!(text, "outer context: inner cause");
    }

    #[test]
    fn protect_current_stream_closes_first_request_as_failed_on_exit() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(temp.path());
        let events = config.eval_events_path.clone().unwrap();
        std::fs::create_dir_all(events.parent().unwrap()).unwrap();
        std::fs::write(
            &events,
            format!(
                "{}\n{}\n",
                serde_json::json!({"event": "run_start"}),
                serde_json::json!({"event": "route_confirmed", "profile": "python-cli"}),
            ),
        )
        .unwrap();
        let _scope = crate::tui::repl::run_exit::SessionScope::enter(&config);
        crate::tui::repl::run_exit::record_dispatch_start(
            Some(&events),
            &config,
            "/ultra-plan-run --profile python-cli first request",
        );
        let failure: anyhow::Result<String> = Err(anyhow::anyhow!(
            "the Gate 1 confirmation could not be recorded"
        ));
        crate::tui::repl::run_exit::record_dispatch_result(Some(&events), &failure);
        protect_current_stream(&config);
        assert!(crate::tui::repl::run_exit::is_protected_path(Some(&events)));
        crate::tui::repl::run_exit::finish_process(crate::tui::repl::run_exit::EndKind::Exit);
        let events_text = std::fs::read_to_string(&events).unwrap();
        let latest = events_text
            .lines()
            .rev()
            .find_map(|line| {
                let value: serde_json::Value = serde_json::from_str(line).ok()?;
                (value.get("event").and_then(serde_json::Value::as_str) == Some("tui_command_stop"))
                    .then_some(value)
            })
            .expect("tui_command_stop is recorded on exit");
        assert_eq!(latest["status"], "failed", "{latest}");
        assert!(
            latest["stop_reason"].as_str().is_some_and(
                |reason| reason.contains("the Gate 1 confirmation could not be recorded")
            ),
            "{latest}"
        );
        assert!(
            !events_text.contains("\"event\":\"run_stop\""),
            "{events_text}"
        );
    }

    #[test]
    fn unsaved_sheet_record_omits_the_nonexistent_sheet_path() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(temp.path());
        let mut shell = BoundaryShell::new(
            config.state_dir.join("boundary-confirmations"),
            config.eval_events_path.clone(),
        )
        .with_workspace_root(config.workspace_root.clone());
        let identity = shell
            .begin_gate_one(
                proposal(),
                "create the report",
                &config.workspace_root,
                pins(),
                PackSelection::None,
            )
            .unwrap()
            .clone();
        let hash = identity.card_hash().unwrap();
        shell.confirm(&hash).unwrap();
        shell.dispatch(|_| Ok("run result".to_string())).unwrap();
        shell
            .present_terminal(
                "# sheet\n\n## 5. Stop reason\nfailed".to_string(),
                false,
                Some("failed".to_string()),
            )
            .unwrap();
        let terminal = match shell.state() {
            crate::tui::boundary_shell::BoundaryState::FailureReady(presentation) => {
                presentation.clone()
            }
            state => panic!("unexpected state: {state:?}"),
        };
        let context = localized_context(&config, GateOneLocale::En);
        super::super::present_and_record_terminal(
            &config,
            &identity,
            &terminal,
            &context,
            SheetRecord::Unsaved {
                error: "disk full".to_string(),
            },
        )
        .unwrap();
        let transcript =
            std::fs::read_to_string(config.state_dir.join("boundary-transcript.md")).unwrap();
        assert!(
            transcript.contains("Sheet: could not be saved (disk full)"),
            "{transcript}"
        );
        assert!(!transcript.contains("Sheet path:"), "{transcript}");
    }

    #[test]
    fn confirmation_paths_write_the_transcript_before_the_persisted_text() {
        let source = source_of_repl();
        let function = extract_function_body(&source, "pub(crate) fn run_with_pack_context(")
            .expect("run_with_pack_context body must be extractable");
        for label in ["Gate 1 confirmation", "Gate 4 directive confirmation"] {
            let transcript_pos = function
                .find(label)
                .unwrap_or_else(|| panic!("missing transcript label {label}"));
            let render_pos = function[transcript_pos..]
                .find("render_and_remember(&renderer, &mut last_result, confirmed_text)?;")
                .map(|index| transcript_pos + index)
                .expect("confirmed text is rendered after the transcript");
            assert!(transcript_pos < render_pos, "{label}");
            let start_pos = function[..transcript_pos]
                .rfind("record_dispatch_start(")
                .expect("record_dispatch_start is before the transcript");
            let branch = &function[start_pos..render_pos];
            assert!(
                branch.contains("anyhow::Error::msg(reason.clone())"),
                "{label}: transcript failure keeps the real reason: {branch}"
            );
            assert!(
                branch.contains("run_exit::record_dispatch_result("),
                "{label}: the transcript error reaches record_dispatch_result: {branch}"
            );
        }
    }

    #[test]
    fn repl_loop_keeps_run_started_transcript_failure_and_settle_guards() {
        let source = source_of_repl();
        let function = extract_function_body(&source, "pub(crate) fn run_with_pack_context(")
            .expect("run_with_pack_context body must be extractable");

        let sheet_positions: Vec<_> = function
            .match_indices("sheet_for_result(")
            .map(|(index, _)| index)
            .collect();
        assert_eq!(sheet_positions.len(), 2, "two post-dispatch sheet builds");
        let run_started_positions: Vec<_> = function
            .match_indices("if !run_started {")
            .map(|(index, _)| index)
            .collect();
        assert_eq!(run_started_positions.len(), 2, "two run_started guards");
        for (index, pos) in run_started_positions.iter().enumerate() {
            assert!(
                *pos < sheet_positions[index],
                "if !run_started must come before sheet_for_result"
            );
            let block = &function[*pos..sheet_positions[index]];
            for needle in [
                "next_request.settle(",
                "dispatch_not_started_notice(",
                "continue;",
            ] {
                assert!(
                    block.contains(needle),
                    "if !run_started block lacks {needle}: {block}"
                );
            }
        }

        let transcript_block_positions: Vec<_> = function
            .match_indices("if let Err(error) = crate::tui::boundary_shell::transcript::append(")
            .map(|(index, _)| index)
            .collect();
        assert_eq!(
            transcript_block_positions.len(),
            2,
            "two confirmation transcript writes"
        );
        let confirmation_render_positions: Vec<_> = function
            .match_indices("render_and_remember(&renderer, &mut last_result, confirmed_text)?;")
            .map(|(index, _)| index)
            .collect();
        assert_eq!(
            confirmation_render_positions.len(),
            2,
            "two confirmed-text renders"
        );
        let mut dispatch_positions: Vec<_> = [
            "boundary_shell.dispatch(",
            "boundary_shell.dispatch_directive(",
        ]
        .iter()
        .flat_map(|needle| function.match_indices(needle).map(|(index, _)| index))
        .collect();
        dispatch_positions.sort_unstable();
        assert_eq!(dispatch_positions.len(), 2, "two dispatch calls");
        for (index, pos) in transcript_block_positions.iter().enumerate() {
            let render = confirmation_render_positions[index];
            assert!(
                *pos < render,
                "the confirmation transcript precedes the text"
            );
            let block = &function[*pos..render];
            for needle in [
                "record_dispatch_result(",
                "next_request.settle(",
                "confirmation_transcript_notice(",
                "continue;",
            ] {
                assert!(
                    block.contains(needle),
                    "confirmation transcript failure block lacks {needle}: {block}"
                );
            }
            assert!(
                render < dispatch_positions[index],
                "confirmation transcript failure must stay before dispatch"
            );
        }

        let confirm_start = function
            .find("if let Some(card_hash) = pending_confirm.as_deref() {")
            .expect("the /confirm block exists");
        let confirm_end = function[confirm_start..]
            .find(
                "if let Some(refused) = crate::tui::slash::declared_verify_command_refusal(line, &config) {",
            )
            .map(|offset| confirm_start + offset)
            .expect("the /confirm block ends before the later slash checks");
        let protect_positions: Vec<_> = function
            .match_indices("keep_open::protect_current_stream(&config)")
            .map(|(index, _)| index)
            .collect();
        assert_eq!(
            protect_positions.len(),
            2,
            "protect_current_stream is called in the two /confirm failure blocks"
        );
        assert!(
            protect_positions
                .iter()
                .all(|pos| *pos > confirm_start && *pos < confirm_end),
            "both protect_current_stream calls are inside the /confirm block"
        );
        let confirm_transcript_block =
            &function[transcript_block_positions[1]..confirmation_render_positions[1]];
        assert!(confirm_transcript_block.contains("keep_open::protect_current_stream(&config)"));
        let confirm_run_started_block = &function[run_started_positions[1]..sheet_positions[1]];
        assert!(confirm_run_started_block.contains("keep_open::protect_current_stream(&config)"));
    }

    #[test]
    fn repl_loop_cleans_up_after_present_sheet_and_terminal_failures() {
        let source = source_of_repl();
        let function = extract_function_body(&source, "pub(crate) fn run_with_pack_context(")
            .expect("run_with_pack_context body must be extractable");
        let present_positions: Vec<_> = function
            .match_indices("present_dispatched_outcome(")
            .map(|(index, _)| index)
            .collect();
        assert_eq!(
            present_positions.len(),
            2,
            "both confirm paths use the helper"
        );
        let discard_positions: Vec<_> = function
            .match_indices("next_request.discard()")
            .map(|(index, _)| index)
            .collect();
        assert_eq!(
            discard_positions.len(),
            2,
            "post-dispatch cleanup is explicit"
        );
        assert!(discard_positions[0] > present_positions[0]);
        assert!(discard_positions[1] > present_positions[1]);
        let identity_pos = function
            .find("active_identity = Some(identity);")
            .expect("Gate 1 path must keep the run identity");
        assert!(identity_pos > present_positions[1]);
        assert!(identity_pos < discard_positions[1]);
        let round_pos = function
            .find("directive_round = continuation.directive_round;")
            .expect("directive path must record the directive round");
        assert!(round_pos > present_positions[0]);
        assert!(round_pos < discard_positions[0]);
        let started_positions: Vec<_> = function
            .match_indices("run_started = true;")
            .map(|(index, _)| index)
            .collect();
        assert_eq!(started_positions.len(), 2);
        for pos in started_positions {
            let pack_pos = function[pos..]
                .find("with_confirmed_pack_in(")
                .expect("the closure sets run_started outside the pack check");
            let prefix = &function[pos..pos + pack_pos];
            assert_eq!(
                prefix.matches("run_started = true;").count(),
                1,
                "run_started is set at the closure head"
            );
        }
    }
}
