//! Structured route refusals (Issue #1622).
//!
//! Fixed reason labels only: no provider/parser raw text, no request text and no secrets ever
//! reach the screen or the event. `words_read.word` is a rule-table token, never a slice cut
//! from the request.

use std::collections::BTreeSet;
use std::path::Path;

use crate::config::{Config, OpenAiApi, ProviderRole};
use crate::planner::adjudication::contract::IntentId;

use super::locale::GateOneLocale;
use super::route::RouteWord;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteRefusalReason {
    Empty,
    EmptyLength,
    OutsideList,
    None,
    InvalidShape,
    ProviderError,
    ProviderTimeout,
    ResponseLimit,
    Cancelled,
    Contradiction,
    Unsettled,
    UnsupportedPair,
}

impl RouteRefusalReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::EmptyLength => "empty_length",
            Self::OutsideList => "outside_list",
            Self::None => "none",
            Self::InvalidShape => "invalid_shape",
            Self::ProviderError | Self::ProviderTimeout => "provider_error",
            Self::ResponseLimit => "response_limit",
            Self::Cancelled => "cancelled",
            Self::Contradiction => "contradiction",
            Self::Unsettled => "unsettled",
            Self::UnsupportedPair => "unsupported_pair",
        }
    }

    pub fn from_label(label: &str) -> Option<Self> {
        Some(match label {
            "empty" => Self::Empty,
            "empty_length" => Self::EmptyLength,
            "outside_list" => Self::OutsideList,
            "none" => Self::None,
            "invalid_shape" => Self::InvalidShape,
            "provider_error" => Self::ProviderError,
            "response_limit" => Self::ResponseLimit,
            "cancelled" => Self::Cancelled,
            "contradiction" => Self::Contradiction,
            "unsettled" => Self::Unsettled,
            "unsupported_pair" => Self::UnsupportedPair,
            _ => return None,
        })
    }

    pub fn is_empty_answer(self) -> bool {
        matches!(self, Self::Empty | Self::EmptyLength)
    }

    pub fn next_step_code(self) -> &'static str {
        match self {
            Self::Empty | Self::EmptyLength => "set_classifier_disable_thinking_or_rephrase",
            Self::OutsideList | Self::None | Self::InvalidShape => {
                "rephrase_or_choose_profile_and_intent"
            }
            Self::ProviderError | Self::ProviderTimeout | Self::ResponseLimit | Self::Cancelled => {
                "retry_or_choose_profile"
            }
            Self::Contradiction => "correct_conflicting_wording_or_profile",
            Self::Unsettled => "choose_profile_and_intent",
            Self::UnsupportedPair => "choose_supported_profile_intent_pair",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkingRestartSteps {
    pub profiles: Vec<String>,
    pub pairs: Vec<(String, IntentId)>,
    pub intent_override: Option<IntentId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteRefusal {
    pub reason: RouteRefusalReason,
    pub words_read: Vec<RouteWord>,
    pub choices: Vec<String>,
    pub profile: Option<String>,
    pub intent: Option<String>,
    pub task_family: Option<String>,
    pub classifier_length_retry: bool,
}

fn reason_text(reason: RouteRefusalReason, locale: GateOneLocale) -> &'static str {
    match (reason, locale) {
        (RouteRefusalReason::Empty, GateOneLocale::En) => "model answer was empty",
        (RouteRefusalReason::Empty, GateOneLocale::Ja) => "モデルの応答が空でした",
        (RouteRefusalReason::EmptyLength, GateOneLocale::En) => {
            "model answer was cut off before returning text"
        }
        (RouteRefusalReason::EmptyLength, GateOneLocale::Ja) => {
            "モデルの応答が途中で切れて本文が空でした"
        }
        (RouteRefusalReason::OutsideList, GateOneLocale::En) => {
            "model answer was not one of the choices"
        }
        (RouteRefusalReason::OutsideList, GateOneLocale::Ja) => {
            "モデルの応答が選択肢にありませんでした"
        }
        (RouteRefusalReason::None, GateOneLocale::En) => "model answered none of these",
        (RouteRefusalReason::None, GateOneLocale::Ja) => "モデルが「どれでもない」と応答しました",
        (RouteRefusalReason::InvalidShape, GateOneLocale::En) => {
            "model answer had an invalid shape"
        }
        (RouteRefusalReason::InvalidShape, GateOneLocale::Ja) => "モデルの応答の形が不正でした",
        (RouteRefusalReason::ProviderError, GateOneLocale::En) => "classifier provider error",
        (RouteRefusalReason::ProviderError, GateOneLocale::Ja) => "分類器のプロバイダーエラー",
        (RouteRefusalReason::ProviderTimeout, GateOneLocale::En) => "classifier timed out",
        (RouteRefusalReason::ProviderTimeout, GateOneLocale::Ja) => "分類器がタイムアウトしました",
        (RouteRefusalReason::ResponseLimit, GateOneLocale::En) => {
            "model answer exceeded the response limit"
        }
        (RouteRefusalReason::ResponseLimit, GateOneLocale::Ja) => {
            "モデルの応答が応答上限を超えました"
        }
        (RouteRefusalReason::Cancelled, GateOneLocale::En) => "classification was cancelled",
        (RouteRefusalReason::Cancelled, GateOneLocale::Ja) => "分類がキャンセルされました",
        (RouteRefusalReason::Contradiction, GateOneLocale::En) => {
            "explicit profile or intent contradicts the request or workspace"
        }
        (RouteRefusalReason::Contradiction, GateOneLocale::Ja) => {
            "明示した profile / intent が依頼または作業フォルダと矛盾しています"
        }
        (RouteRefusalReason::Unsettled, GateOneLocale::En) => {
            "profile and intent are not both settled"
        }
        (RouteRefusalReason::Unsettled, GateOneLocale::Ja) => {
            "profile と intent が両方には定まっていません"
        }
        (RouteRefusalReason::UnsupportedPair, GateOneLocale::En) => {
            "this profile and intent pair has no route"
        }
        (RouteRefusalReason::UnsupportedPair, GateOneLocale::Ja) => {
            "この profile × intent にはルートがありません"
        }
    }
}

pub fn classifier_disable_thinking_available(config: &Config) -> bool {
    config.openai_api == OpenAiApi::ChatCompletions
        && config
            .openai_compatible
            .as_ref()
            .is_some_and(|compatible| compatible.applies_to(ProviderRole::Classifier))
}

fn parse_intent_label(label: &str) -> Option<IntentId> {
    match label.trim() {
        "create" => Some(IntentId::Create),
        "fix" => Some(IntentId::Fix),
        "investigate" => Some(IntentId::Investigate),
        _ => None,
    }
}

#[derive(Debug, Clone, Default)]
struct RefusalProfiles {
    workspace: BTreeSet<String>,
    explicit: Option<String>,
    request: BTreeSet<String>,
}

fn refusal_profile_evidence(refusal: &RouteRefusal) -> RefusalProfiles {
    let mut profiles = RefusalProfiles::default();
    for word in &refusal.words_read {
        let Some(profile) = word.as_binding.strip_prefix("profile:") else {
            continue;
        };
        if word.word == "explicit.profile" {
            profiles.explicit = Some(profile.to_string());
        } else if word.word.starts_with("workspace.") {
            profiles.workspace.insert(profile.to_string());
        } else {
            profiles.request.insert(profile.to_string());
        }
    }
    profiles
}

fn contradiction_reason_text(refusal: &RouteRefusal, locale: GateOneLocale) -> Option<String> {
    if refusal.reason != RouteRefusalReason::Contradiction {
        return None;
    }
    let profiles = refusal_profile_evidence(refusal);
    if profiles.explicit.is_some() {
        return None;
    }
    if profiles.request.len() > 1 {
        if profiles.request.len() == 2 {
            return Some(match locale {
                GateOneLocale::En => {
                    "the request words point to two profiles; the request wording contradicts itself"
                        .to_string()
                }
                GateOneLocale::Ja => {
                    "依頼の語が2つの profile を示しており、依頼の表現が矛盾しています".to_string()
                }
            });
        }
        let names = profiles
            .request
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        return Some(match locale {
            GateOneLocale::En => format!(
                "the request words point to more than one profile ({names}); the request wording contradicts itself"
            ),
            GateOneLocale::Ja => format!(
                "依頼の語が複数の profile（{names}）を示しており、依頼の表現が矛盾しています"
            ),
        });
    }
    if !profiles.workspace.is_empty()
        && !profiles.request.is_empty()
        && profiles.workspace.is_disjoint(&profiles.request)
    {
        let workspace = profiles
            .workspace
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        let request = profiles
            .request
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        return Some(match locale {
            GateOneLocale::En => format!(
                "the request words point to {request}, but the work folder looks like {workspace}; the request wording contradicts the work folder"
            ),
            GateOneLocale::Ja => format!(
                "依頼の語は {request} を示していますが、作業フォルダは {workspace} のようです。依頼の表現は作業フォルダと矛盾しています"
            ),
        });
    }
    Some(match locale {
        GateOneLocale::En => {
            "the request or workspace wording contradicts the route wording".to_string()
        }
        GateOneLocale::Ja => {
            "依頼または作業フォルダの表現がルートの表現と矛盾しています".to_string()
        }
    })
}

fn supported_candidate_profiles(refusal: &RouteRefusal) -> Vec<String> {
    let mut profiles = Vec::new();
    for choice in &refusal.choices {
        let mut parts = choice.split(" × ");
        let (Some(profile), Some(intent), Some(_family)) =
            (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let profile = profile.trim();
        let Some(intent) = parse_intent_label(intent) else {
            continue;
        };
        if super::unmeasured_route::is_supported_unmeasured_pair(profile, intent) {
            let profile = profile.to_string();
            if !profiles.contains(&profile) {
                profiles.push(profile);
            }
        }
    }
    profiles
}

fn refusal_intent(refusal: &RouteRefusal) -> Option<IntentId> {
    parse_intent_label(refusal.intent.as_deref()?)
}

/// The workspace profile guidance is shown only when the workspace gives exactly one profile
/// and that profile with this request's intent is a supported pair.
fn workspace_matching_profile(
    refusal: &RouteRefusal,
    profiles: &RefusalProfiles,
) -> Option<String> {
    if refusal.reason != RouteRefusalReason::Contradiction || profiles.workspace.len() != 1 {
        return None;
    }
    let intent = refusal_intent(refusal)?;
    let profile = profiles.workspace.iter().next()?;
    super::unmeasured_route::is_supported_unmeasured_pair(profile, intent).then(|| profile.clone())
}

fn profile_examples(
    refusal: &RouteRefusal,
    profiles: &RefusalProfiles,
    supported_profiles: &[String],
    workspace_match: Option<&str>,
) -> Vec<String> {
    if refusal.reason != RouteRefusalReason::Contradiction {
        return Vec::new();
    }
    if !profiles.workspace.is_empty() {
        return workspace_match.map(str::to_string).into_iter().collect();
    }
    if profiles.explicit.is_some() {
        return Vec::new();
    }
    supported_profiles.to_vec()
}

/// `start in another work folder` is shown only when the explicit profile does not contradict
/// the request words and that profile with the request intent is a supported pair. With no
/// explicit profile the previous workspace-contradiction behavior is kept.
fn start_another_work_folder(
    refusal: &RouteRefusal,
    profiles: &RefusalProfiles,
    supported_profiles: &[String],
) -> bool {
    if refusal.reason != RouteRefusalReason::Contradiction {
        return false;
    }
    if let Some(explicit) = &profiles.explicit {
        let explicit_contradicts_workspace = profiles
            .workspace
            .iter()
            .any(|workspace_profile| workspace_profile != explicit);
        let intent = refusal_intent(refusal);
        let explicit_matches_request =
            profiles.request.is_empty() || profiles.request.contains(explicit);
        let pair_supported = intent.is_some_and(|intent| {
            super::unmeasured_route::is_supported_unmeasured_pair(explicit, intent)
        });
        explicit_contradicts_workspace && explicit_matches_request && pair_supported
    } else {
        !profiles.workspace.is_empty()
            && supported_profiles.iter().any(|profile| {
                profiles
                    .workspace
                    .iter()
                    .any(|workspace_profile| workspace_profile != profile)
            })
    }
}

fn profile_restart_label(profile: &str, intent_override: Option<IntentId>) -> String {
    match intent_override {
        Some(intent) => format!("`--profile {profile} --intent {}`", intent.as_str()),
        None => format!("`--profile {profile}`"),
    }
}

fn restart_pair_label(pair: &(String, IntentId)) -> String {
    format!("`--profile {} --intent {}`", pair.0, pair.1.as_str())
}

fn join_restart_pairs_en(pairs: &[(String, IntentId)]) -> String {
    let labels = pairs.iter().map(restart_pair_label).collect::<Vec<_>>();
    match labels.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
    }
}

fn join_restart_pairs_ja(pairs: &[(String, IntentId)]) -> String {
    pairs
        .iter()
        .map(restart_pair_label)
        .collect::<Vec<_>>()
        .join("、または ")
}

fn rephrase_or_restart_en(pairs: &[(String, IntentId)]) -> String {
    if pairs.is_empty() {
        "Rephrase the request, then resend.".to_string()
    } else {
        format!(
            "Rephrase the request, or restart with {} and resend.",
            join_restart_pairs_en(pairs)
        )
    }
}

fn rephrase_or_restart_ja(pairs: &[(String, IntentId)]) -> String {
    if pairs.is_empty() {
        "依頼を言い直して再送してください。".to_string()
    } else {
        format!(
            "依頼を言い直すか、起動時に {} を指定して再送してください。",
            join_restart_pairs_ja(pairs)
        )
    }
}

struct RefusalGuidance<'a> {
    reason: RouteRefusalReason,
    locale: GateOneLocale,
    disable_thinking_available: bool,
    profile_examples: &'a [String],
    workspace_match: Option<&'a str>,
    start_another_folder: bool,
    restart_pairs: &'a [(String, IntentId)],
    intent_settled: bool,
    intent_override: Option<IntentId>,
}

struct ResolvedRestartGuidance {
    workspace_match: Option<String>,
    examples: Vec<String>,
    restart_pairs: Vec<(String, IntentId)>,
    intent_override: Option<IntentId>,
}

fn next_step_text(guidance: &RefusalGuidance<'_>) -> String {
    let &RefusalGuidance {
        reason,
        locale,
        disable_thinking_available,
        profile_examples,
        workspace_match,
        start_another_folder,
        restart_pairs,
        intent_settled,
        intent_override,
    } = guidance;
    match (reason, locale) {
        (RouteRefusalReason::Empty | RouteRefusalReason::EmptyLength, GateOneLocale::En)
            if disable_thinking_available =>
        {
            let next = if restart_pairs.is_empty() {
                "rephrase the request, then resend.".to_string()
            } else {
                format!(
                    "rephrase the request, or restart with {} and resend.",
                    join_restart_pairs_en(restart_pairs)
                )
            };
            format!(
                "If the answer is again empty, set classifier_disable_thinking = true in the selected preset, or choose a non-thinking model for the route/classifier role; otherwise {next}"
            )
        }
        (RouteRefusalReason::Empty | RouteRefusalReason::EmptyLength, GateOneLocale::En) => {
            let next = if restart_pairs.is_empty() {
                "rephrase the request, then resend.".to_string()
            } else {
                format!(
                    "rephrase the request, or restart with {} and resend.",
                    join_restart_pairs_en(restart_pairs)
                )
            };
            format!(
                "If the answer is again empty, choose a non-thinking model for the route/classifier role; otherwise {next}"
            )
        }
        (RouteRefusalReason::Empty | RouteRefusalReason::EmptyLength, GateOneLocale::Ja)
            if disable_thinking_available =>
        {
            let next = if restart_pairs.is_empty() {
                "依頼を言い直して再送してください。".to_string()
            } else {
                format!(
                    "依頼を言い直すか、起動時に {} を指定して再送してください。",
                    join_restart_pairs_ja(restart_pairs)
                )
            };
            format!(
                "再び空になる場合は、選択した preset に classifier_disable_thinking = true を設定するか、ルート分類器の役割に思考しないモデルを選んでください。{next}"
            )
        }
        (RouteRefusalReason::Empty | RouteRefusalReason::EmptyLength, GateOneLocale::Ja) => {
            let next = if restart_pairs.is_empty() {
                "依頼を言い直して再送してください。".to_string()
            } else {
                format!(
                    "依頼を言い直すか、起動時に {} を指定して再送してください。",
                    join_restart_pairs_ja(restart_pairs)
                )
            };
            format!(
                "再び空になる場合は、ルート分類器の役割に思考しないモデルを選んでください。{next}"
            )
        }
        (RouteRefusalReason::Contradiction, GateOneLocale::En)
            if !intent_settled && !restart_pairs.is_empty() =>
        {
            format!(
                "Remove the conflicting wording, or restart with {} and resend.",
                join_restart_pairs_en(restart_pairs)
            )
        }
        (RouteRefusalReason::Contradiction, GateOneLocale::Ja)
            if !intent_settled && !restart_pairs.is_empty() =>
        {
            format!(
                "矛盾する語を除くか、起動時に {} を指定して再送してください。",
                join_restart_pairs_ja(restart_pairs)
            )
        }
        (RouteRefusalReason::Contradiction, GateOneLocale::En)
            if workspace_match.is_some() && !profile_examples.is_empty() =>
        {
            let profile = workspace_match.expect("guarded by workspace_match");
            let restart = profile_restart_label(profile, intent_override);
            let mut text = format!(
                "Remove the conflicting wording, or ask with the profile that matches the work folder: type `/profile {profile}` and resend the request, or restart with {restart}."
            );
            if start_another_folder {
                text.push_str(" You can also start in another work folder.");
            }
            text
        }
        (RouteRefusalReason::Contradiction, GateOneLocale::Ja)
            if workspace_match.is_some() && !profile_examples.is_empty() =>
        {
            let profile = workspace_match.expect("guarded by workspace_match");
            let restart = profile_restart_label(profile, intent_override);
            let mut text = format!(
                "矛盾する語を除いてください。作業フォルダに合う profile で依頼するには、`/profile {profile}` を入力して依頼を再送するか、起動時に {restart} を指定してください。"
            );
            if start_another_folder {
                text.push_str("別の作業フォルダで始めることもできます。");
            }
            text
        }
        (RouteRefusalReason::Contradiction, GateOneLocale::En) if !profile_examples.is_empty() => {
            let items = profile_examples
                .iter()
                .map(|profile| {
                    let restart = profile_restart_label(profile, intent_override);
                    format!(
                        "type `/profile {profile}` and resend the request, or restart with {restart}"
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            format!("Remove the conflicting wording, or proceed with one profile: {items}.")
        }
        (RouteRefusalReason::Contradiction, GateOneLocale::Ja) if !profile_examples.is_empty() => {
            let items = profile_examples
                .iter()
                .map(|profile| {
                    let restart = profile_restart_label(profile, intent_override);
                    format!(
                        "`/profile {profile}` を入力して依頼を再送するか、起動時に {restart} を指定する"
                    )
                })
                .collect::<Vec<_>>()
                .join("、または ");
            format!("矛盾する語を除くか、プロファイルを1つ選んで進めてください（{items}）。")
        }
        (RouteRefusalReason::Contradiction, GateOneLocale::En) if start_another_folder => {
            "Remove the conflicting wording, or correct --profile/--intent to match the request or workspace. To proceed instead, you can start in another work folder.".to_string()
        }
        (RouteRefusalReason::Contradiction, GateOneLocale::Ja) if start_another_folder => {
            "矛盾する語を除くか、依頼・作業フォルダに合う --profile/--intent に直して再送してください。代わりに進めるには、別の作業フォルダで始めることもできます。".to_string()
        }
        (RouteRefusalReason::Contradiction, GateOneLocale::En) => {
            "Remove the conflicting wording, or correct --profile/--intent to match the request or workspace, then resend.".to_string()
        }
        (RouteRefusalReason::Contradiction, GateOneLocale::Ja) => {
            "矛盾する語を除くか、依頼・作業フォルダに合う --profile/--intent に直して再送してください。".to_string()
        }
        (RouteRefusalReason::UnsupportedPair, GateOneLocale::En) => {
            format!(
                "This profile and intent pair has no route. {}",
                rephrase_or_restart_en(restart_pairs)
            )
        }
        (RouteRefusalReason::UnsupportedPair, GateOneLocale::Ja) => {
            format!(
                "この profile × intent にはルートがありません。{}",
                rephrase_or_restart_ja(restart_pairs)
            )
        }
        (RouteRefusalReason::Unsettled, GateOneLocale::En) => {
            rephrase_or_restart_en(restart_pairs)
        }
        (RouteRefusalReason::Unsettled, GateOneLocale::Ja) => {
            rephrase_or_restart_ja(restart_pairs)
        }
        (_, GateOneLocale::En) => rephrase_or_restart_en(restart_pairs),
        (_, GateOneLocale::Ja) => rephrase_or_restart_ja(restart_pairs),
    }
}

pub fn retry_notice(locale: GateOneLocale) -> &'static str {
    match locale {
        GateOneLocale::En => {
            "The classifier answer was cut off before returning text; checked once more with a larger limit."
        }
        GateOneLocale::Ja => {
            "分類器の応答が途中で切れて本文が空だったため、上限を広げてもう一度確認しました。"
        }
    }
}

pub fn render_route_refusal(
    refusal: &RouteRefusal,
    locale: GateOneLocale,
    events_path: Option<&Path>,
) -> String {
    render_route_refusal_inner(refusal, locale, events_path, false, None)
}

pub fn render_route_refusal_with_thinking_advice(
    refusal: &RouteRefusal,
    locale: GateOneLocale,
    events_path: Option<&Path>,
    disable_thinking_available: bool,
) -> String {
    render_route_refusal_inner(
        refusal,
        locale,
        events_path,
        disable_thinking_available,
        None,
    )
}

pub fn render_route_refusal_with_working_restart_steps(
    refusal: &RouteRefusal,
    locale: GateOneLocale,
    events_path: Option<&Path>,
    disable_thinking_available: bool,
    working: &WorkingRestartSteps,
) -> String {
    render_route_refusal_inner(
        refusal,
        locale,
        events_path,
        disable_thinking_available,
        Some(working),
    )
}

fn render_route_refusal_inner(
    refusal: &RouteRefusal,
    locale: GateOneLocale,
    _events_path: Option<&Path>,
    disable_thinking_available: bool,
    working_restart: Option<&WorkingRestartSteps>,
) -> String {
    let mut lines = vec![match locale {
        GateOneLocale::En => "Route remains typed unknown before Gate 1.".to_string(),
        GateOneLocale::Ja => {
            "Route remains typed unknown — Gate 1 の前にルートは確定していません。".to_string()
        }
    }];
    let reason_label = match locale {
        GateOneLocale::En => "Reason: ",
        GateOneLocale::Ja => "理由: ",
    };
    let reason = contradiction_reason_text(refusal, locale)
        .unwrap_or_else(|| reason_text(refusal.reason, locale).to_string());
    lines.push(format!("{reason_label}{reason}"));
    if refusal.classifier_length_retry {
        lines.push(retry_notice(locale).to_string());
    }
    if !refusal.words_read.is_empty() {
        let prefix = match locale {
            GateOneLocale::En => "Read: ",
            GateOneLocale::Ja => "読み取り: ",
        };
        let words = refusal
            .words_read
            .iter()
            .map(|word| match locale {
                GateOneLocale::En => format!("\"{}\" as {}", word.word, word.as_binding),
                GateOneLocale::Ja => format!("「{}」→ {}", word.word, word.as_binding),
            })
            .collect::<Vec<_>>()
            .join("; ");
        lines.push(format!("{prefix}{words}"));
    }
    let choices_label = match locale {
        GateOneLocale::En => "Choices: ",
        GateOneLocale::Ja => "選択肢: ",
    };
    lines.push(format!(
        "{choices_label}{}",
        if refusal.choices.is_empty() {
            match locale {
                GateOneLocale::En => "rephrase the request".to_string(),
                GateOneLocale::Ja => "依頼を言い直す".to_string(),
            }
        } else {
            refusal.choices.join("; ")
        }
    ));
    let next_label = match locale {
        GateOneLocale::En => "Next step: ",
        GateOneLocale::Ja => "次の手順: ",
    };
    let profiles = refusal_profile_evidence(refusal);
    let supported = supported_candidate_profiles(refusal);
    let legacy_workspace_match = workspace_matching_profile(refusal, &profiles);
    let ResolvedRestartGuidance {
        workspace_match,
        examples,
        restart_pairs,
        intent_override,
    } = if let Some(working) = working_restart {
        let workspace_match = legacy_workspace_match
            .filter(|profile| working.profiles.iter().any(|known| known == profile));
        let examples = if refusal.reason == RouteRefusalReason::Contradiction {
            working.profiles.clone()
        } else {
            Vec::new()
        };
        ResolvedRestartGuidance {
            workspace_match,
            examples,
            restart_pairs: working.pairs.clone(),
            intent_override: working.intent_override,
        }
    } else {
        let workspace_match = legacy_workspace_match;
        let examples = profile_examples(refusal, &profiles, &supported, workspace_match.as_deref());
        ResolvedRestartGuidance {
            workspace_match,
            examples,
            restart_pairs: Vec::new(),
            intent_override: None,
        }
    };
    let start_another_folder = start_another_work_folder(refusal, &profiles, &supported);
    let intent_settled = refusal_intent(refusal).is_some();
    lines.push(format!(
        "{next_label}{}",
        next_step_text(&RefusalGuidance {
            reason: refusal.reason,
            locale,
            disable_thinking_available,
            profile_examples: &examples,
            workspace_match: workspace_match.as_deref(),
            start_another_folder,
            restart_pairs: &restart_pairs,
            intent_settled,
            intent_override,
        })
    ));
    lines.join("\n")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShortRequestAwaiting {
    None,
    GateOneCard,
    Directive { hash: String },
}

fn short_request_next_step(
    locale: GateOneLocale,
    awaiting: &ShortRequestAwaiting,
    strict: bool,
    is_tty: bool,
) -> String {
    match awaiting {
        ShortRequestAwaiting::None => match locale {
            GateOneLocale::En => "Type a complete request that adds what to create, fix, or investigate, then send it again (for example: Create a CLI tool that filters a list of files by name).".to_string(),
            GateOneLocale::Ja => "作る・直す・調べたい内容を書き足した依頼を入力して、もう一度送ってください（例: ファイル一覧を名前で絞り込む CLI ツールを作って）。".to_string(),
        },
        ShortRequestAwaiting::GateOneCard => {
            let approval = if strict {
                "`/confirm sha256:<full hash>`"
            } else if !is_tty {
                "`/confirm sha256:<hash>`"
            } else {
                match locale {
                    GateOneLocale::En => "`y`, `yes`, or `/confirm <hash>`",
                    GateOneLocale::Ja => "`y`・`yes`・`/confirm <hash>`",
                }
            };
            match locale {
                GateOneLocale::En => format!(
                    "The Gate 1 card is still waiting. To approve it, enter {approval}; to discard it, enter `n`, `no`, or `/cancel`. To ask something else, type a complete request and send it."
                ),
                GateOneLocale::Ja => format!(
                    "Gate 1 の確認カードはまだ待機中です。承認するには {approval}、破棄するには `n`・`no`・`/cancel` を入力してください。別の依頼をするには、内容を書いた依頼を入力して送ってください。"
                ),
            }
        }
        ShortRequestAwaiting::Directive { hash } => match locale {
            GateOneLocale::En => format!(
                "The directive confirmation is still waiting. Enter `/confirm-directive {hash}` to confirm it."
            ),
            GateOneLocale::Ja => format!(
                "directive の確認はまだ待機中です。確認するには `/confirm-directive {hash}` を入力してください。"
            ),
        },
    }
}

/// Screen-only refusal for a request too short to be a real request. It shares the
/// `Reason:` / `Next step:` line structure of route refusals and writes no event.
pub fn render_short_request_refusal(
    locale: GateOneLocale,
    awaiting: &ShortRequestAwaiting,
    strict: bool,
    is_tty: bool,
) -> String {
    let heading = match locale {
        GateOneLocale::En => "This input is not a request; Gate 1 has not started.",
        GateOneLocale::Ja => "この入力は依頼ではないため、Gate 1 は開始していません。",
    };
    let reason_label = match locale {
        GateOneLocale::En => "Reason: ",
        GateOneLocale::Ja => "理由: ",
    };
    let reason = match locale {
        GateOneLocale::En => {
            "too short to be a request (a single word of 3 visible characters or fewer, or no letters or digits)"
        }
        GateOneLocale::Ja => {
            "依頼として短すぎます（1 語で表示 3 文字以下、または文字・数字を含まない）"
        }
    };
    let next_label = match locale {
        GateOneLocale::En => "Next step: ",
        GateOneLocale::Ja => "次の手順: ",
    };
    format!(
        "{heading}\n{reason_label}{reason}\n{next_label}{}",
        short_request_next_step(locale, awaiting, strict, is_tty)
    )
}

pub fn emit_route_refused(events_path: Option<&Path>, refusal: &RouteRefusal) {
    let words = refusal
        .words_read
        .iter()
        .map(|word| {
            serde_json::json!({
                "word": word.word,
                "as": word.as_binding,
            })
        })
        .collect::<Vec<_>>();
    let choices = refusal.choices.clone();
    let mut event = serde_json::json!({
        "event": "route_refused",
        "reason": refusal.reason.as_str(),
        "words_read": words,
        "choices": choices,
        "next_step": refusal.reason.next_step_code(),
    });
    if let Some(profile) = &refusal.profile {
        event["profile"] = serde_json::json!(profile);
    }
    if let Some(intent) = &refusal.intent {
        event["intent"] = serde_json::json!(intent);
    }
    if let Some(family) = &refusal.task_family {
        event["task_family"] = serde_json::json!(family);
    }
    if refusal.classifier_length_retry {
        event["classifier_length_retry"] = serde_json::json!(true);
    }
    crate::eval_events::emit(events_path, event);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::boundary_shell::locale::GateOneLocale;

    fn refusal(reason: RouteRefusalReason) -> RouteRefusal {
        RouteRefusal {
            reason,
            words_read: vec![RouteWord {
                word: "cli".to_string(),
                as_binding: "profile:python-cli".to_string(),
            }],
            choices: vec!["python-cli × create × filter".to_string()],
            profile: Some("python-cli".to_string()),
            intent: Some("create".to_string()),
            task_family: Some("unknown".to_string()),
            classifier_length_retry: false,
        }
    }

    #[test]
    fn refusal_screen_is_localized_and_uses_only_fixed_reasons() {
        let body = refusal(RouteRefusalReason::EmptyLength);
        let en_default = render_route_refusal(&body, GateOneLocale::En, None);
        assert!(
            !en_default.contains("classifier_disable_thinking = true"),
            "without a compatible classifier the setting must be omitted: {en_default}"
        );
        assert!(
            en_default.contains("choose a non-thinking model for the route/classifier role"),
            "{en_default}"
        );
        let en = render_route_refusal_with_thinking_advice(&body, GateOneLocale::En, None, true);
        assert!(
            en.contains("Route remains typed unknown before Gate 1."),
            "{en}"
        );
        assert!(en.contains("Reason: model answer was cut off"), "{en}");
        assert!(en.contains("Read: \"cli\" as profile:python-cli"), "{en}");
        assert!(en.contains("Choices: python-cli × create × filter"), "{en}");
        assert!(en.contains("Next step:"), "{en}");
        assert!(en.contains("classifier_disable_thinking = true"), "{en}");
        let ja = render_route_refusal_with_thinking_advice(&body, GateOneLocale::Ja, None, true);
        assert!(ja.contains("Route remains typed unknown"), "{ja}");
        assert!(ja.contains("理由:"), "{ja}");
        assert!(ja.contains("選択肢:"), "{ja}");
        assert!(ja.contains("次の手順:"), "{ja}");
        assert!(ja.contains("classifier_disable_thinking = true"), "{ja}");
        let ja_default = render_route_refusal(&body, GateOneLocale::Ja, None);
        assert!(
            !ja_default.contains("classifier_disable_thinking = true"),
            "{ja_default}"
        );
        assert!(ja_default.contains("思考しないモデル"), "{ja_default}");
    }

    #[test]
    fn refusal_redacts_secret_provider_text_from_screen_and_event() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        const CANARY: &str = "SYNTHETIC_PROVIDER_ERROR_1622";
        let request_text = "private request text";
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog
            .register_credential("SYNTHETIC_API_KEY", CANARY)
            .unwrap();
        let _scope = crate::sensitive_data::install_scope(catalog, Some(dir.path()), Some(&events));
        let body = refusal(RouteRefusalReason::ProviderError);
        let screen = render_route_refusal(&body, GateOneLocale::En, Some(&events));
        assert!(!screen.contains(CANARY), "{screen}");
        assert!(!screen.contains(request_text), "{screen}");
        assert!(screen.contains("classifier provider error"), "{screen}");
        emit_route_refused(Some(&events), &body);
        let events_text = std::fs::read_to_string(&events).unwrap();
        assert!(!events_text.contains(CANARY), "{events_text}");
        assert!(!events_text.contains(request_text), "{events_text}");
        let event: serde_json::Value =
            serde_json::from_str(events_text.lines().last().unwrap()).unwrap();
        assert_eq!(event["event"], "route_refused");
        assert_eq!(event["reason"], "provider_error");
        assert_eq!(event["words_read"][0]["word"], "cli");
        assert!(event.get("classifier_length_retry").is_none());
    }

    #[test]
    fn retry_line_is_localized_and_only_present_when_retried() {
        let mut body = refusal(RouteRefusalReason::EmptyLength);
        let plain = render_route_refusal(&body, GateOneLocale::En, None);
        assert!(!plain.contains("checked once more"), "{plain}");
        body.classifier_length_retry = true;
        let en = render_route_refusal(&body, GateOneLocale::En, None);
        assert!(
            en.contains(
                "The classifier answer was cut off before returning text; checked once more with a larger limit."
            ),
            "{en}"
        );
        let ja = render_route_refusal(&body, GateOneLocale::Ja, None);
        assert!(
            ja.contains(
                "分類器の応答が途中で切れて本文が空だったため、上限を広げてもう一度確認しました。"
            ),
            "{ja}"
        );
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        emit_route_refused(Some(&events), &body);
        let event: serde_json::Value =
            serde_json::from_str(std::fs::read_to_string(&events).unwrap().trim()).unwrap();
        assert_eq!(event["classifier_length_retry"], true);
    }

    #[test]
    fn provider_timeout_screen_is_localized_and_keeps_provider_error_event_code() {
        let body = refusal(RouteRefusalReason::ProviderTimeout);
        let en = render_route_refusal(&body, GateOneLocale::En, None);
        assert!(en.contains("classifier timed out"), "{en}");
        assert!(!en.contains("classifier provider error"), "{en}");
        let ja = render_route_refusal(&body, GateOneLocale::Ja, None);
        assert!(ja.contains("タイムアウト"), "{ja}");
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        emit_route_refused(Some(&events), &body);
        let event: serde_json::Value =
            serde_json::from_str(std::fs::read_to_string(&events).unwrap().trim()).unwrap();
        assert_eq!(event["reason"], "provider_error");
        assert_eq!(event["next_step"], "retry_or_choose_profile");
    }

    #[test]
    fn two_profile_request_screen_states_the_fact_and_keeps_contradiction_event_code() {
        let body = RouteRefusal {
            reason: RouteRefusalReason::Contradiction,
            words_read: vec![
                RouteWord {
                    word: "nextjs".to_string(),
                    as_binding: "profile:nextjs".to_string(),
                },
                RouteWord {
                    word: "cli".to_string(),
                    as_binding: "profile:python-cli".to_string(),
                },
            ],
            choices: vec!["nextjs × create × Quiz".to_string()],
            profile: None,
            intent: Some("create".to_string()),
            task_family: Some("unknown".to_string()),
            classifier_length_retry: false,
        };
        let en = render_route_refusal(&body, GateOneLocale::En, None);
        assert!(
            en.contains("the request words point to two profiles"),
            "{en}"
        );
        assert!(
            !en.contains("explicit profile or intent contradicts"),
            "{en}"
        );
        assert!(en.contains("contradicts"), "{en}");
        let ja = render_route_refusal(&body, GateOneLocale::Ja, None);
        assert!(ja.contains("依頼の語が2つの profile を示して"), "{ja}");
        assert!(!ja.contains("明示した profile"), "{ja}");
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        emit_route_refused(Some(&events), &body);
        let event: serde_json::Value =
            serde_json::from_str(std::fs::read_to_string(&events).unwrap().trim()).unwrap();
        assert_eq!(event["reason"], "contradiction");
    }

    #[test]
    fn short_request_refusal_is_localized_and_shows_a_usable_example() {
        for locale in [GateOneLocale::En, GateOneLocale::Ja] {
            let none =
                render_short_request_refusal(locale, &ShortRequestAwaiting::None, false, true);
            match locale {
                GateOneLocale::En => {
                    assert!(
                        none.contains("This input is not a request; Gate 1 has not started."),
                        "{none}"
                    );
                    assert!(
                        none.contains(
                            "Reason: too short to be a request (a single word of 3 visible characters or fewer, or no letters or digits)"
                        ),
                        "{none}"
                    );
                    assert!(none.contains("Next step:"), "{none}");
                    assert!(
                        none.contains("what to create, fix, or investigate"),
                        "{none}"
                    );
                    assert!(
                        none.contains("Create a CLI tool that filters a list of files by name"),
                        "{none}"
                    );
                }
                GateOneLocale::Ja => {
                    assert!(
                        none.contains("この入力は依頼ではないため、Gate 1 は開始していません。"),
                        "{none}"
                    );
                    assert!(
                        none.contains(
                            "理由: 依頼として短すぎます（1 語で表示 3 文字以下、または文字・数字を含まない）"
                        ),
                        "{none}"
                    );
                    assert!(none.contains("次の手順:"), "{none}");
                    assert!(none.contains("作る・直す・調べたい内容"), "{none}");
                    assert!(
                        none.contains("ファイル一覧を名前で絞り込む CLI ツールを作って"),
                        "{none}"
                    );
                }
            }
        }
    }

    #[test]
    fn short_request_refusal_keeps_awaiting_hints_in_both_locales() {
        let card = ShortRequestAwaiting::GateOneCard;
        let en = render_short_request_refusal(GateOneLocale::En, &card, false, true);
        assert!(en.contains("Gate 1 card is still waiting"), "{en}");
        assert!(en.contains("`y`, `yes`, or `/confirm <hash>`"), "{en}");
        assert!(en.contains("`n`, `no`, or `/cancel`"), "{en}");
        let en_strict = render_short_request_refusal(GateOneLocale::En, &card, true, true);
        assert!(
            en_strict.contains("`/confirm sha256:<full hash>`"),
            "{en_strict}"
        );
        assert!(!en_strict.contains("`y`, `yes`"), "{en_strict}");
        let en_non_tty = render_short_request_refusal(GateOneLocale::En, &card, false, false);
        assert!(
            en_non_tty.contains("`/confirm sha256:<hash>`"),
            "{en_non_tty}"
        );
        let ja = render_short_request_refusal(GateOneLocale::Ja, &card, false, true);
        assert!(ja.contains("Gate 1 の確認カードはまだ待機中です"), "{ja}");
        assert!(ja.contains("`y`・`yes`・`/confirm <hash>`"), "{ja}");
        assert!(ja.contains("`n`・`no`・`/cancel`"), "{ja}");
        let ja_strict = render_short_request_refusal(GateOneLocale::Ja, &card, true, true);
        assert!(
            ja_strict.contains("`/confirm sha256:<full hash>`"),
            "{ja_strict}"
        );

        let directive = ShortRequestAwaiting::Directive {
            hash: "sha256:abc123".to_string(),
        };
        for locale in [GateOneLocale::En, GateOneLocale::Ja] {
            let text = render_short_request_refusal(locale, &directive, false, true);
            assert!(
                text.contains("/confirm-directive sha256:abc123"),
                "{locale:?}: {text}"
            );
        }
    }

    #[test]
    fn corpus_fixture_carries_route_refused_shape() {
        let fixture = include_str!(
            "../../../tests/corpus/apps/issue1622-route-refused/fixtures/route-refused-events.jsonl"
        );
        let event: serde_json::Value =
            serde_json::from_str(fixture.lines().next().expect("fixture line")).unwrap();
        assert_eq!(event["event"], "route_refused");
        assert!(event["reason"].is_string());
        assert!(event["words_read"].is_array());
        assert!(event["choices"].is_array());
        assert!(event["next_step"].is_string());
        assert!(!fixture.contains("private request"));
        assert!(!fixture.contains("SECRET-"));
    }
}
